//! Resources, resource templates, prompts and argument completion (standard mode).
//!
//! Each primitive is a definition (what the list methods show) plus a handler (what the read
//! or get method runs). Like tools, every primitive may require a scope: a caller without it
//! neither sees it listed nor can read or get it.

use std::collections::BTreeMap;

use base64::Engine as _;
use serde_json::{Map, Value, json};

use crate::tool::{BoxFuture, ToolError};

/// A resource with a fixed URI (`resources/list`, `resources/read`).
#[derive(Debug, Clone, PartialEq)]
pub struct Resource {
    /// The URI, such as `board://project/42/brief`.
    pub uri: String,
    /// A short identifier.
    pub name: String,
    /// A human title.
    pub title: Option<String>,
    /// What it holds, for the model.
    pub description: Option<String>,
    /// Its MIME type.
    pub mime_type: Option<String>,
    /// The scope a caller needs; `None` for every caller.
    pub scope: Option<String>,
}

impl Resource {
    /// A resource at `uri` called `name`.
    pub fn new(uri: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            uri: uri.into(),
            name: name.into(),
            title: None,
            description: None,
            mime_type: None,
            scope: None,
        }
    }

    /// A human title.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// What it holds.
    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Its MIME type.
    #[must_use]
    pub fn mime_type(mut self, mime_type: impl Into<String>) -> Self {
        self.mime_type = Some(mime_type.into());
        self
    }

    /// The scope a caller needs.
    #[must_use]
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    pub(crate) fn listing(&self) -> Value {
        let mut out = Map::new();
        out.insert("uri".into(), self.uri.clone().into());
        out.insert("name".into(), self.name.clone().into());
        insert_opt(&mut out, "title", self.title.as_ref());
        insert_opt(&mut out, "description", self.description.as_ref());
        insert_opt(&mut out, "mimeType", self.mime_type.as_ref());
        Value::Object(out)
    }
}

/// A family of resources described by a URI template (`resources/templates/list`), such as
/// `board://project/{project}/post/{post}`. Only simple `{name}` variables are matched; each
/// one stands for one or more characters other than `/`, `?` and `#`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceTemplate {
    /// The RFC 6570 template.
    pub uri_template: String,
    /// A short identifier.
    pub name: String,
    /// A human title.
    pub title: Option<String>,
    /// What the resources hold.
    pub description: Option<String>,
    /// Their MIME type.
    pub mime_type: Option<String>,
    /// The scope a caller needs; `None` for every caller.
    pub scope: Option<String>,
}

impl ResourceTemplate {
    /// A template called `name`.
    pub fn new(uri_template: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            uri_template: uri_template.into(),
            name: name.into(),
            title: None,
            description: None,
            mime_type: None,
            scope: None,
        }
    }

    /// A human title.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// What the resources hold.
    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Their MIME type.
    #[must_use]
    pub fn mime_type(mut self, mime_type: impl Into<String>) -> Self {
        self.mime_type = Some(mime_type.into());
        self
    }

    /// The scope a caller needs.
    #[must_use]
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    pub(crate) fn listing(&self) -> Value {
        let mut out = Map::new();
        out.insert("uriTemplate".into(), self.uri_template.clone().into());
        out.insert("name".into(), self.name.clone().into());
        insert_opt(&mut out, "title", self.title.as_ref());
        insert_opt(&mut out, "description", self.description.as_ref());
        insert_opt(&mut out, "mimeType", self.mime_type.as_ref());
        Value::Object(out)
    }

    /// The variables of `uri` when it matches the template.
    ///
    /// ```
    /// use owlfold_laravel_mcp::ResourceTemplate;
    ///
    /// let t = ResourceTemplate::new("board://project/{project}/post/{post}", "post");
    /// let vars = t.matches("board://project/7/post/12").unwrap();
    /// assert_eq!(vars["project"], "7");
    /// assert_eq!(vars["post"], "12");
    /// assert!(t.matches("board://project/7/post/12/x").is_none());
    /// ```
    pub fn matches(&self, uri: &str) -> Option<BTreeMap<String, String>> {
        let mut vars = BTreeMap::new();
        let mut rest = uri;
        let mut template = self.uri_template.as_str();
        loop {
            let Some(open) = template.find('{') else {
                return (rest == template).then_some(vars);
            };
            let literal = &template[..open];
            rest = rest.strip_prefix(literal)?;
            let close = template[open..].find('}')? + open;
            let name = &template[open + 1..close];
            if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return None;
            }
            template = &template[close + 1..];
            // The variable runs to the next literal character of the template (or the end).
            let stop = template.chars().next();
            let end = rest
                .char_indices()
                .find(|&(_, c)| Some(c) == stop || matches!(c, '/' | '?' | '#'))
                .map_or(rest.len(), |(i, _)| i);
            if end == 0 {
                return None;
            }
            vars.insert(name.to_owned(), rest[..end].to_owned());
            rest = &rest[end..];
        }
    }
}

/// One item of a `resources/read` result.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceContents(pub Value);

impl ResourceContents {
    /// Text contents.
    pub fn text(uri: impl Into<String>, mime_type: Option<&str>, text: impl Into<String>) -> Self {
        let mut out = Map::new();
        out.insert("uri".into(), uri.into().into());
        if let Some(mime) = mime_type {
            out.insert("mimeType".into(), mime.into());
        }
        out.insert("text".into(), text.into().into());
        Self(Value::Object(out))
    }

    /// Binary contents (sent as base64).
    pub fn blob(uri: impl Into<String>, mime_type: Option<&str>, bytes: &[u8]) -> Self {
        let mut out = Map::new();
        out.insert("uri".into(), uri.into().into());
        if let Some(mime) = mime_type {
            out.insert("mimeType".into(), mime.into());
        }
        out.insert(
            "blob".into(),
            base64::engine::general_purpose::STANDARD
                .encode(bytes)
                .into(),
        );
        Self(Value::Object(out))
    }
}

/// The code behind a resource or a resource template.
///
/// Errors: [`ToolError::Input`] answers `-32602` with its text (say, "No such post.");
/// [`ToolError::Internal`] answers a generic `-32603` (the details are never sent);
/// [`ToolError::Defer`] leaves the request to another server.
pub trait ResourceHandler<C>: Send + Sync {
    /// Read the resource at `uri`; `vars` holds a template's variables (empty for a fixed
    /// resource). Return `Ok(None)` when there is no such resource (`Resource not found`).
    fn read<'a>(
        &'a self,
        context: &'a C,
        uri: &'a str,
        vars: &'a BTreeMap<String, String>,
    ) -> BoxFuture<'a, Result<Option<Vec<ResourceContents>>, ToolError>>;
}

/// A resource whose contents never change (a guide, a policy, an onboarding text).
#[derive(Debug, Clone)]
pub struct StaticResource {
    mime_type: Option<String>,
    text: String,
}

impl StaticResource {
    /// Fixed text of a MIME type.
    pub fn text(mime_type: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            mime_type: Some(mime_type.into()),
            text: text.into(),
        }
    }
}

impl<C: Sync> ResourceHandler<C> for StaticResource {
    fn read<'a>(
        &'a self,
        _: &'a C,
        uri: &'a str,
        _: &'a BTreeMap<String, String>,
    ) -> BoxFuture<'a, Result<Option<Vec<ResourceContents>>, ToolError>> {
        Box::pin(async move {
            Ok(Some(vec![ResourceContents::text(
                uri,
                self.mime_type.as_deref(),
                self.text.clone(),
            )]))
        })
    }
}

/// An argument of a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptArgument {
    /// Its name.
    pub name: String,
    /// What to pass.
    pub description: Option<String>,
    /// Whether `prompts/get` refuses a call without it.
    pub required: bool,
}

/// A prompt (`prompts/list`, `prompts/get`): a reusable message template, such as an
/// onboarding text an agent reads before it starts working.
#[derive(Debug, Clone, PartialEq)]
pub struct Prompt {
    /// Its name.
    pub name: String,
    /// A human title.
    pub title: Option<String>,
    /// What it is for.
    pub description: Option<String>,
    /// Its arguments.
    pub arguments: Vec<PromptArgument>,
    /// The scope a caller needs; `None` for every caller.
    pub scope: Option<String>,
}

impl Prompt {
    /// A prompt without arguments.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            title: None,
            description: None,
            arguments: Vec::new(),
            scope: None,
        }
    }

    /// A human title.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// What it is for.
    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Add an argument.
    #[must_use]
    pub fn argument(mut self, name: impl Into<String>, description: &str, required: bool) -> Self {
        self.arguments.push(PromptArgument {
            name: name.into(),
            description: (!description.is_empty()).then(|| description.to_owned()),
            required,
        });
        self
    }

    /// The scope a caller needs.
    #[must_use]
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    pub(crate) fn listing(&self) -> Value {
        let mut out = Map::new();
        out.insert("name".into(), self.name.clone().into());
        insert_opt(&mut out, "title", self.title.as_ref());
        insert_opt(&mut out, "description", self.description.as_ref());
        if !self.arguments.is_empty() {
            let arguments: Vec<Value> = self
                .arguments
                .iter()
                .map(|a| {
                    let mut arg = Map::new();
                    arg.insert("name".into(), a.name.clone().into());
                    insert_opt(&mut arg, "description", a.description.as_ref());
                    arg.insert("required".into(), a.required.into());
                    Value::Object(arg)
                })
                .collect();
            out.insert("arguments".into(), arguments.into());
        }
        Value::Object(out)
    }
}

/// What `prompts/get` answers.
#[derive(Debug, Clone, PartialEq)]
pub struct PromptResult {
    /// An optional description.
    pub description: Option<String>,
    /// The messages, as MCP `PromptMessage` objects.
    pub messages: Vec<Value>,
}

impl PromptResult {
    /// One user message with text.
    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            description: None,
            messages: vec![json!({
                "role": "user",
                "content": {"type": "text", "text": text.into()},
            })],
        }
    }

    pub(crate) fn to_value(&self) -> Value {
        let mut out = Map::new();
        insert_opt(&mut out, "description", self.description.as_ref());
        out.insert("messages".into(), self.messages.clone().into());
        Value::Object(out)
    }
}

/// The code behind a prompt. Required arguments are checked before it runs; every argument
/// arrives as a string. Errors as for [`ResourceHandler`].
pub trait PromptHandler<C>: Send + Sync {
    /// The messages for these arguments.
    fn get<'a>(
        &'a self,
        context: &'a C,
        arguments: &'a BTreeMap<String, String>,
    ) -> BoxFuture<'a, Result<PromptResult, ToolError>>;
}

/// A prompt whose text is fixed, with `{argument}` placeholders replaced by the arguments.
#[derive(Debug, Clone)]
pub struct TextPrompt(pub String);

impl<C: Sync> PromptHandler<C> for TextPrompt {
    fn get<'a>(
        &'a self,
        _: &'a C,
        arguments: &'a BTreeMap<String, String>,
    ) -> BoxFuture<'a, Result<PromptResult, ToolError>> {
        Box::pin(async move {
            let mut text = self.0.clone();
            for (name, value) in arguments {
                text = text.replace(&format!("{{{name}}}"), value);
            }
            Ok(PromptResult::user_text(text))
        })
    }
}

/// `completion/complete`: suggestions for a prompt argument or a template variable.
pub trait Completer<C>: Send + Sync {
    /// Values for `argument` starting from `value`. `reference` is the request's `ref`:
    /// `{"type": "ref/prompt", "name": …}` or `{"type": "ref/resource", "uri": …}`. At most 100
    /// values are sent.
    fn complete<'a>(
        &'a self,
        context: &'a C,
        reference: &'a Value,
        argument: &'a str,
        value: &'a str,
    ) -> BoxFuture<'a, Vec<String>>;
}

fn insert_opt(out: &mut Map<String, Value>, key: &str, value: Option<&String>) {
    if let Some(value) = value {
        out.insert(key.into(), value.clone().into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_simple_templates() {
        let t = ResourceTemplate::new("file:///{name}.md", "doc");
        assert_eq!(t.matches("file:///readme.md").unwrap()["name"], "readme");
        assert!(t.matches("file:///a/b.md").is_none());
        assert!(t.matches("file:///.md").is_none());
        let fixed = ResourceTemplate::new("x://a", "a");
        assert!(fixed.matches("x://a").is_some());
        assert!(fixed.matches("x://ab").is_none());
        let broken = ResourceTemplate::new("x://{a", "a");
        assert!(broken.matches("x://b").is_none());
    }
}
