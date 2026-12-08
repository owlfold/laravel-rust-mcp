//! No input panics: arbitrary JSON messages through both modes, arbitrary bytes and headers
//! through the endpoint. Every answer is a well-formed HTTP reply.

use std::collections::BTreeMap;

use owlfold_laravel_mcp::{Anonymous, Incoming};
use owlfold_laravel_mcp::{
    BoxFuture, Endpoint, HttpRequest, NoAuth, Prompt, Resource, ResourceContents, ResourceHandler,
    ResourceTemplate, Server, ServerInfo, StaticResource, TextPrompt, Tool, ToolDefinition,
    ToolError, ToolResult, Transport,
};
use proptest::prelude::*;
use serde_json::{Map, Value, json};

struct Echo;

impl Tool<Anonymous> for Echo {
    fn call<'a>(
        &'a self,
        _: &'a Anonymous,
        args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolResult, ToolError>> {
        Box::pin(async move { Ok(ToolResult::structured(Value::Object(args))) })
    }
}

struct Any;

impl ResourceHandler<Anonymous> for Any {
    fn read<'a>(
        &'a self,
        _: &'a Anonymous,
        uri: &'a str,
        _: &'a BTreeMap<String, String>,
    ) -> BoxFuture<'a, Result<Option<Vec<ResourceContents>>, ToolError>> {
        Box::pin(async move { Ok(Some(vec![ResourceContents::text(uri, None, "x")])) })
    }
}

fn standard() -> Server<Anonymous> {
    Server::builder("fuzz", "1")
        .tool(
            ToolDefinition::new("echo").input_schema(json!({
                "type": "object",
                "properties": {"a": {"type": "string", "x-mcp-header": "A"},
                               "o": {"properties": {"b": {"x-mcp-header": "B"}}}},
            })),
            Echo,
        )
        .resource(
            Resource::new("r://a", "a"),
            StaticResource::text("text/plain", "a"),
        )
        .resource_template(ResourceTemplate::new("r://{x}/{y}", "t"), Any)
        .prompt(
            Prompt::new("p").argument("a", "", true),
            TextPrompt("{a}".into()),
        )
        .page_size(1)
        .build()
}

fn php() -> Server<Anonymous> {
    Server::new(ServerInfo::new("fuzz", "Fuzz", "1"))
        .tool(ToolDefinition::new("echo"))
        .handler("echo", Echo)
}

fn run<F: Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(f)
}

fn json_value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        any::<f64>()
            .prop_map(|f| serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number)),
        "[a-z/_{}:=?\\.\\-]{0,12}".prop_map(Value::from),
        prop_oneof![
            Just("tools/call"),
            Just("tools/list"),
            Just("initialize"),
            Just("server/discover"),
            Just("resources/read"),
            Just("prompts/get"),
            Just("completion/complete"),
            Just("2026-07-28"),
            Just("2025-11-25"),
            Just("echo"),
            Just("r://a/b"),
            Just("p"),
            Just("io.modelcontextprotocol/protocolVersion"),
            Just("2.0"),
        ]
        .prop_map(Value::from),
    ];
    leaf.prop_recursive(5, 48, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
            prop::collection::vec(
                (
                    prop_oneof![
                        Just("jsonrpc".to_owned()),
                        Just("id".to_owned()),
                        Just("method".to_owned()),
                        Just("params".to_owned()),
                        Just("name".to_owned()),
                        Just("arguments".to_owned()),
                        Just("_meta".to_owned()),
                        Just("uri".to_owned()),
                        Just("cursor".to_owned()),
                        Just("ref".to_owned()),
                        Just("argument".to_owned()),
                        Just("value".to_owned()),
                        Just("io.modelcontextprotocol/protocolVersion".to_owned()),
                        Just("io.modelcontextprotocol/clientCapabilities".to_owned()),
                        "[a-z]{1,4}",
                    ],
                    inner,
                ),
                0..6,
            )
            .prop_map(|pairs| Value::Object(pairs.into_iter().collect())),
        ]
    })
}

/// A message that looks like a request often enough to reach deep code.
fn message() -> impl Strategy<Value = Map<String, Value>> {
    (
        prop_oneof![Just(json!("2.0")), json_value()],
        prop_oneof![Just(json!(1)), Just(json!("x")), json_value()],
        json_value(),
        json_value(),
        any::<u8>(),
    )
        .prop_map(|(jsonrpc, id, method, params, mask)| {
            let mut m = Map::new();
            if mask & 1 == 0 {
                m.insert("jsonrpc".into(), jsonrpc);
            }
            if mask & 2 == 0 {
                m.insert("id".into(), id);
            }
            if mask & 4 == 0 {
                let method = match method {
                    Value::String(_) => method,
                    _ if mask & 8 == 0 => json!("tools/call"),
                    other => other,
                };
                m.insert("method".into(), method);
            }
            if mask & 16 == 0 {
                m.insert("params".into(), params);
            }
            m
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, ..ProptestConfig::default() })]

    #[test]
    fn servers_never_panic(message in message()) {
        let standard = standard();
        let php = php();
        for server in [&standard, &php] {
            let _ = server.route(&message);
            let outcome = run(server.handle(&message, &Anonymous));
            if let Some(reply) = outcome.reply() {
                prop_assert!((200..600).contains(&reply.status));
                let _ = reply.into_http();
            }
        }
    }

    #[test]
    fn the_endpoint_never_panics(
        body in prop_oneof![
            message().prop_map(|m| Value::Object(m).to_string().into_bytes()),
            prop::collection::vec(any::<u8>(), 0..300),
        ],
        headers in prop::collection::vec(
            (
                prop_oneof![
                    Just("mcp-protocol-version"), Just("mcp-method"), Just("mcp-name"),
                    Just("mcp-param-a"), Just("mcp-param-b"), Just("origin"), Just("accept"),
                    Just("content-type"), Just("content-length"), Just("authorization"),
                ],
                "[ -~]{0,24}",
            ),
            0..6,
        ),
        post in any::<bool>(),
    ) {
        let endpoint = Endpoint::new(standard(), NoAuth).max_body_bytes(256);
        let mut map = http::HeaderMap::new();
        for (name, value) in headers {
            if let Ok(value) = value.parse() {
                map.append(name, value);
            }
        }
        let method = if post { http::Method::POST } else { http::Method::PUT };
        let reply = run(endpoint.handle(HttpRequest { method: &method, headers: &map, body: &body }));
        prop_assert!((200..600).contains(&reply.status));
        let _ = reply.into_http();

        let transport = Transport::new("https://example.com", 256);
        let incoming = Incoming { method: "POST", origin: None, content_length: None, body: &body };
        let _ = transport.read(&incoming);
    }
}

#[test]
fn deep_nesting_is_refused_not_overflowed() {
    let endpoint = Endpoint::new(standard(), NoAuth).max_body_bytes(10_000_000);
    for depth in [65, 200, 100_000] {
        let body = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        let reply = run(endpoint.handle(HttpRequest {
            method: &http::Method::POST,
            headers: &http::HeaderMap::new(),
            body: body.as_bytes(),
        }));
        assert_eq!(reply.status, 400, "depth {depth}");
    }
}
