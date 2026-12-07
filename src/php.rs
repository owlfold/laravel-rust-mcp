//! How PHP sees a request decoded with `json_decode($raw, true)`, for the checks a PHP MCP server
//! makes on it.
//!
//! In PHP a JSON object and a JSON list both become an array: `is_array()` is true for both,
//! `$params['name']` is simply missing on a list, and `array_is_list()` is true for `[]`, `{}`
//! and an object whose keys are `"0"`, `"1"`, … in that order.

use serde_json::{Map, Value};

/// PHP's `is_array()` of the decoded value: a JSON object or list.
pub fn is_array(value: &Value) -> bool {
    matches!(value, Value::Array(_) | Value::Object(_))
}

/// PHP's `array_is_list()` of the decoded value (`false` for scalars).
pub fn is_list(value: &Value) -> bool {
    match value {
        Value::Array(_) => true,
        Value::Object(map) => map.keys().enumerate().all(|(i, key)| *key == i.to_string()),
        _ => false,
    }
}

/// `$array[$key] ?? null` with a string key: only an object has one, and `null` counts as missing.
pub fn get<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => map.get(key).filter(|v| !v.is_null()),
        _ => None,
    }
}

/// The decoded array as a map of its keys (a list's keys are `"0"`, `"1"`, …); `None` for
/// scalars.
pub fn to_map(value: &Value) -> Option<Map<String, Value>> {
    match value {
        Value::Object(map) => Some(map.clone()),
        Value::Array(items) => Some(
            items
                .iter()
                .enumerate()
                .map(|(i, v)| (i.to_string(), v.clone()))
                .collect(),
        ),
        _ => None,
    }
}

/// True when every character of `s` is one column wide for mbstring (`mb_strwidth()`), so that
/// [`str_limit`] gives exactly Laravel's `Str::limit()`: everything below U+1100 (Latin, Greek,
/// Cyrillic, Hebrew, Arabic, …) and U+1160–U+2319 (punctuation such as `—` and `…`, currency,
/// arrows, maths). Other characters may be wide in mbstring's table (Hangul jamo, CJK, emoji);
/// for such text, let PHP answer instead.
pub fn is_narrow(s: &str) -> bool {
    s.chars()
        .all(|c| matches!(c as u32, 0..0x1100 | 0x1160..0x231A))
}

/// Laravel's `Str::limit($value, $limit, $end)` for [narrow](is_narrow) text: the text as it is
/// when it fits, otherwise its first `limit` characters with trailing whitespace removed
/// (`rtrim`) and `end` added.
pub fn str_limit(value: &str, limit: usize, end: &str) -> String {
    if value.chars().count() <= limit {
        return value.to_owned();
    }
    let cut: String = value.chars().take(limit).collect();
    let trimmed = cut.trim_end_matches([' ', '\t', '\n', '\r', '\0', '\x0B']);
    format!("{trimmed}{end}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lists_are_what_php_calls_lists() {
        assert!(is_list(&json!([])));
        assert!(is_list(&json!({})));
        assert!(is_list(&json!([1, 2])));
        assert!(is_list(&json!({"0": "a", "1": "b"})));
        assert!(!is_list(&json!({"1": "a"})));
        assert!(!is_list(&json!({"1": "a", "0": "b"})));
        assert!(!is_list(&json!({"00": "a"})));
        assert!(!is_list(&json!({"name": "x"})));
        assert!(!is_list(&json!("x")));
    }

    #[test]
    fn reads_keys_like_php() {
        assert_eq!(get(&json!({"a": 1}), "a"), Some(&json!(1)));
        assert_eq!(get(&json!({"a": null}), "a"), None);
        assert_eq!(get(&json!(["a"]), "a"), None);
        assert_eq!(to_map(&json!(["x"])).unwrap().get("0"), Some(&json!("x")));
    }

    #[test]
    fn limits_like_laravel() {
        assert_eq!(str_limit("short", 10, "..."), "short");
        assert_eq!(str_limit("abcdef", 3, "..."), "abc...");
        assert_eq!(str_limit("ab   cdef", 4, ""), "ab");
        assert_eq!(str_limit("привет мир", 7, "..."), "привет...");
        assert!(is_narrow("привет, мир — ok"));
        assert!(!is_narrow("漢字"));
    }
}
