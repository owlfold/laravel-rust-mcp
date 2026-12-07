//! PHP's `json_encode()`, byte for byte, for the flag sets a Laravel MCP server uses.
//!
//! `serde_json` and PHP disagree on a few bytes: PHP escapes U+2028 and U+2029 even with
//! `JSON_UNESCAPED_UNICODE`, escapes `/` unless told not to, writes `é` in lowercase hex
//! without `JSON_UNESCAPED_UNICODE`, prints `1.0` as `1` and `1e25` as `1.0e+25`, and indents
//! pretty output with four spaces. An MCP client does not care, but a byte-for-byte comparison
//! with the PHP server does, and so does any cache or signature keyed on the body.
//!
//! The value is taken as it is: a [`Value::Array`] is a JSON list and a [`Value::Object`] a JSON
//! object. (PHP decides by the keys: an array with keys `0..n-1` is a list. Build a list where
//! PHP would have one.) Keep `serde_json`'s `preserve_order` feature on, as this crate does, or
//! objects come out sorted.

use std::fmt::Write as _;

use serde_json::Value;

/// The `json_encode()` flags this module reproduces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Flags {
    /// `JSON_UNESCAPED_UNICODE`.
    pub unescaped_unicode: bool,
    /// `JSON_UNESCAPED_SLASHES`.
    pub unescaped_slashes: bool,
    /// `JSON_PRETTY_PRINT`.
    pub pretty_print: bool,
}

impl Flags {
    /// No flags: PHP's default, and Laravel's `response()->json($data, $status)`.
    pub const DEFAULT: Self = Self {
        unescaped_unicode: false,
        unescaped_slashes: false,
        pretty_print: false,
    };

    /// `JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES`: the usual flags of an MCP answer.
    pub const UNESCAPED: Self = Self {
        unescaped_unicode: true,
        unescaped_slashes: true,
        pretty_print: false,
    };

    /// `JSON_PRETTY_PRINT | JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES`: the text of a tool
    /// result.
    pub const PRETTY: Self = Self {
        unescaped_unicode: true,
        unescaped_slashes: true,
        pretty_print: true,
    };
}

/// `json_encode($value, $flags)`.
pub fn encode(value: &Value, flags: Flags) -> String {
    let mut out = String::new();
    write_value(&mut out, value, flags, 0);
    out
}

/// `json_encode($value, JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES)`.
pub fn to_string(value: &Value) -> String {
    encode(value, Flags::UNESCAPED)
}

/// `json_encode($value, JSON_PRETTY_PRINT | JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES)`.
pub fn to_string_pretty(value: &Value) -> String {
    encode(value, Flags::PRETTY)
}

fn write_value(out: &mut String, value: &Value, flags: Flags, depth: usize) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => {
            if let Some(i) = number.as_i64() {
                let _ = write!(out, "{i}");
            } else if let Some(u) = number.as_u64() {
                // Above PHP_INT_MAX PHP would hold a float; keep the digits.
                let _ = write!(out, "{u}");
            } else if let Some(f) = number.as_f64() {
                out.push_str(&double(f));
            }
        }
        Value::String(s) => write_string(out, s, flags),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(out, flags, depth + 1);
                write_value(out, item, flags, depth + 1);
            }
            newline(out, flags, depth);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (i, (key, item)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(out, flags, depth + 1);
                write_string(out, key, flags);
                out.push(':');
                if flags.pretty_print {
                    out.push(' ');
                }
                write_value(out, item, flags, depth + 1);
            }
            newline(out, flags, depth);
            out.push('}');
        }
    }
}

fn newline(out: &mut String, flags: Flags, depth: usize) {
    if flags.pretty_print {
        out.push('\n');
        for _ in 0..depth {
            out.push_str("    ");
        }
    }
}

fn write_string(out: &mut String, s: &str, flags: Flags) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '/' if !flags.unescaped_slashes => out.push_str("\\/"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            // PHP escapes the JavaScript line terminators unless JSON_UNESCAPED_LINE_TERMINATORS.
            '\u{2028}' | '\u{2029}' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c if c.is_ascii() || flags.unescaped_unicode => out.push(c),
            c => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
    }
    out.push('"');
}

/// A float as `json_encode()` writes it with `serialize_precision = -1` (PHP's default): the
/// shortest digits that read back the same, exponent form below 1e-4 and from 1e17 up, no `.0` on
/// whole numbers (no `JSON_PRESERVE_ZERO_FRACTION`). PHP cannot encode INF or NAN; it writes `0`.
pub fn double(f: f64) -> String {
    if !f.is_finite() {
        return "0".to_owned();
    }
    // `{:e}` gives the shortest round-trip digits: "-1.2345e-7".
    let sci = format!("{f:e}");
    let (mantissa, exponent) = sci.split_once('e').unwrap_or((&sci, "0"));
    let negative = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let digits = digits.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let decpt = exponent.parse::<i32>().unwrap_or(0) + 1;

    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if !(-3..=17).contains(&decpt) {
        // php_gcvt's exponent form: d.ddd, at least one digit after the point, signed exponent.
        out.push_str(&digits[..1]);
        out.push('.');
        out.push_str(if digits.len() > 1 { &digits[1..] } else { "0" });
        let e = decpt - 1;
        let _ = write!(out, "e{}{}", if e < 0 { '-' } else { '+' }, e.abs());
    } else if decpt <= 0 {
        out.push_str("0.");
        for _ in 0..(-decpt) {
            out.push('0');
        }
        out.push_str(digits);
    } else {
        let point = usize::try_from(decpt).unwrap_or(0);
        if digits.len() <= point {
            out.push_str(digits);
            for _ in digits.len()..point {
                out.push('0');
            }
        } else {
            out.push_str(&digits[..point]);
            out.push('.');
            out.push_str(&digits[point..]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn escapes_like_php() {
        let v = json!("a/b \"q\" \\ é ✓ \u{2028}\u{2029} \u{1f} \u{7f} 😀");
        assert_eq!(
            to_string(&v),
            "\"a/b \\\"q\\\" \\\\ é ✓ \\u2028\\u2029 \\u001f \u{7f} 😀\""
        );
        assert_eq!(
            encode(&v, Flags::DEFAULT),
            "\"a\\/b \\\"q\\\" \\\\ \\u00e9 \\u2713 \\u2028\\u2029 \\u001f \u{7f} \\ud83d\\ude00\""
        );
        assert_eq!(to_string(&json!("\u{8}\u{c}\n\r\t")), "\"\\b\\f\\n\\r\\t\"");
    }

    #[test]
    fn pretty_prints_like_php() {
        let v = json!({"a": [], "b": {}, "c": [1, {"d": null}], "e": "x"});
        assert_eq!(
            to_string_pretty(&v),
            "{\n    \"a\": [],\n    \"b\": {},\n    \"c\": [\n        1,\n        {\n            \"d\": null\n        }\n    ],\n    \"e\": \"x\"\n}"
        );
        assert_eq!(to_string_pretty(&json!([])), "[]");
        assert_eq!(to_string_pretty(&json!({})), "{}");
    }

    #[test]
    fn writes_floats_like_php() {
        for (f, php) in [
            (1.0, "1"),
            (-0.0, "-0"),
            (0.1, "0.1"),
            (1.5, "1.5"),
            (100.0, "100"),
            (0.0001, "0.0001"),
            (0.00001, "1.0e-5"),
            (1e16, "10000000000000000"),
            (1e17, "1.0e+17"),
            (1e18, "1.0e+18"),
            (0.5, "0.5"),
            (-2.5e-7, "-2.5e-7"),
            (1.25e25, "1.25e+25"),
            (123_456.789, "123456.789"),
            (f64::NAN, "0"),
        ] {
            assert_eq!(double(f), php, "{f}");
        }
    }
}
