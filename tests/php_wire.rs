//! Wire compatibility with a real PHP Laravel MCP server.
//!
//! `fixtures/php-portfolio.json` holds requests and the answers the DevSense portfolio server
//! (PHP, `POST /api/mcp`) gave to them, and that server's own export of its tools. Here a Rust
//! server is built from the same export and must answer every request with the same status, the
//! same headers that matter and **the same bytes**.

use std::sync::Mutex;

use owlfold_laravel_mcp::{
    BoxFuture, Context, Event, Incoming, Method, MethodOutcome, Outcome, Route, Server, ServerInfo,
    Status, Tool, ToolDefinition, ToolError, ToolResult, Transport,
};
use serde_json::{Map, Value, json};

const FIXTURE: &str = include_str!("fixtures/php-portfolio.json");

struct Caller {
    scopes: Vec<String>,
    events: Mutex<Vec<(String, Option<String>, &'static str)>>,
}

impl Context for Caller {
    fn has_scope(&self, scope: &str) -> bool {
        self.scopes.iter().any(|s| s == scope)
    }

    fn record<'a>(&'a self, event: Event<'a>) -> BoxFuture<'a, ()> {
        self.events.lock().unwrap().push((
            event.method.to_owned(),
            event.tool.map(str::to_owned),
            event.status.as_str(),
        ));
        Box::pin(async {})
    }
}

/// `list_skills` answering what PHP answered (the data is not the point here; the envelope,
/// the argument check and the pretty-printed text are).
struct ListSkills(Value);

impl Tool<Caller> for ListSkills {
    fn call<'a>(
        &'a self,
        _: &'a Caller,
        arguments: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolResult, ToolError>> {
        Box::pin(async move {
            ToolError::reject_unknown(&arguments, &[])?;
            Ok(ToolResult::json(self.0.clone()))
        })
    }
}

/// `prompts/list` and `prompts/get` of the PHP server: its prompts only for zones tokens.
struct Prompts {
    list: Vec<Value>,
    get: bool,
}

impl Method<Caller> for Prompts {
    fn call<'a>(&'a self, caller: &'a Caller, _: &'a Value) -> BoxFuture<'a, MethodOutcome> {
        Box::pin(async move {
            let zones = caller.has_scope("zones:read");
            if self.get {
                return if zones {
                    MethodOutcome::Defer
                } else {
                    MethodOutcome::Error(-32602, "Unknown prompt.".into())
                };
            }
            let prompts = if zones { self.list.clone() } else { Vec::new() };
            MethodOutcome::Result(json!({ "prompts": prompts }))
        })
    }
}

fn fixture() -> Value {
    serde_json::from_str(FIXTURE).unwrap()
}

fn server(fixture: &Value) -> Server<Caller> {
    let export = &fixture["export"];
    let mut info = ServerInfo::new(
        export["server"]["name"].as_str().unwrap(),
        export["server"]["title"].as_str().unwrap(),
        export["server"]["version"].as_str().unwrap(),
    );
    info.website_url = Some(
        fixture["app_url"]
            .as_str()
            .unwrap()
            .trim_end_matches('/')
            .into(),
    );
    info.instructions = export["server"]["instructions"].as_str().map(Into::into);
    info.capabilities = export["capabilities"].clone();
    info.protocol_versions = export["protocol_versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();

    let skills = fixture["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "call_list_skills")
        .map(|c| {
            let body: Value =
                serde_json::from_str(c["response"]["body"].as_str().unwrap()).unwrap();
            body["result"]["structuredContent"].clone()
        })
        .unwrap();
    let prompts: Vec<Value> = export["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            let mut p = p.as_object().unwrap().clone();
            p.remove("text");
            Value::Object(p)
        })
        .collect();

    let mut server = Server::new(info)
        .handler("list_skills", ListSkills(skills))
        .method(
            "prompts/list",
            Prompts {
                list: prompts,
                get: false,
            },
        )
        .method(
            "prompts/get",
            Prompts {
                list: Vec::new(),
                get: true,
            },
        );
    for tool in export["tools"].as_array().unwrap() {
        server = server.tool(ToolDefinition::from_json(tool).unwrap());
    }
    server
}

fn run(future: impl Future<Output = Outcome>) -> Outcome {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(future)
}

#[test]
fn answers_every_recorded_request_byte_for_byte() {
    let fixture = fixture();
    let server = server(&fixture);
    let transport = Transport::new(fixture["app_url"].as_str().unwrap(), 8 * 1024 * 1024);
    let mut checked = 0;

    for case in fixture["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let request = &case["request"];
        let expected = &case["response"];
        let token = request["token"].as_str().unwrap_or("");
        let caller = Caller {
            scopes: fixture["scopes"][token]
                .as_array()
                .map(|s| s.iter().map(|v| v.as_str().unwrap().to_owned()).collect())
                .unwrap_or_default(),
            events: Mutex::default(),
        };
        let body = request["body"].as_str().unwrap();
        let length = body.len().to_string();
        let incoming = Incoming {
            method: request["method"].as_str().unwrap(),
            origin: request["origin"].as_str(),
            content_length: Some(&length),
            body: body.as_bytes(),
        };

        let reply = match transport.read(&incoming) {
            Err(reply) => reply,
            Ok(message) => {
                // A listed tool that runs elsewhere is routed away, but a caller without its
                // permission still gets the refusal from `handle`, as PHP gives it.
                let routed = server.route(&message);
                assert!(
                    routed == Route::Serve || name == "call_denied",
                    "{name}: {routed:?}"
                );
                run(server.handle(&message, &caller))
                    .reply()
                    .unwrap_or_else(|| panic!("{name}: deferred"))
            }
        };

        assert_eq!(
            u64::from(reply.status),
            expected["status"].as_u64().unwrap(),
            "{name}"
        );
        assert_eq!(
            reply.body,
            expected["body"].as_str().unwrap(),
            "{name}: body"
        );
        for header in ["content-type", "allow"] {
            let ours = reply
                .headers
                .iter()
                .find(|(h, _)| *h == header)
                .map(|(_, v)| v.as_str());
            assert_eq!(
                ours,
                expected["headers"][header].as_str(),
                "{name}: {header}"
            );
        }
        let http = reply.into_http();
        assert_eq!(
            u64::from(http.status().as_u16()),
            expected["status"].as_u64().unwrap()
        );
        checked += 1;
    }
    assert!(checked >= 30, "only {checked} cases");
}

#[test]
fn records_calls_as_the_php_audit_log_does() {
    let fixture = fixture();
    let server = server(&fixture);
    let caller = Caller {
        scopes: vec!["profile:read".into()],
        events: Mutex::default(),
    };
    let call = |body: Value| {
        let Value::Object(message) = body else {
            unreachable!()
        };
        run(server.handle(&message, &caller))
    };
    call(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}));
    call(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    call(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "nope"}}));
    call(
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "update_profile"}}),
    );
    call(
        json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "list_skills"}}),
    );
    call(
        json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "list_skills", "arguments": {"x": 1}}}),
    );
    let events = caller.events.lock().unwrap().clone();
    let expect =
        |m: &str, t: Option<&str>, s: Status| (m.to_owned(), t.map(str::to_owned), s.as_str());
    assert_eq!(
        events,
        vec![
            expect("initialize", None, Status::Ok),
            expect("tools/call", Some("nope"), Status::Error),
            expect("tools/call", Some("update_profile"), Status::Denied),
            expect("tools/call", Some("list_skills"), Status::Ok),
            expect("tools/call", Some("list_skills"), Status::Error),
        ]
    );
}

#[test]
fn defers_listed_tools_it_does_not_run() {
    let fixture = fixture();
    let server = server(&fixture);
    let message = |name: &str| {
        let Value::Object(m) =
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name}})
        else {
            unreachable!()
        };
        m
    };
    assert_eq!(server.route(&message("get_profile")), Route::Defer);
    assert_eq!(server.route(&message("list_skills")), Route::Serve);
    assert_eq!(server.route(&message("no_such_tool")), Route::Serve);
    // Laravel's Str::limit($name, 128, ''): a long name is cut, trimmed, then looked up.
    let padded = format!("get_profile{}", " ".repeat(200));
    assert_eq!(server.route(&message(&padded)), Route::Defer);
    let caller = Caller {
        scopes: vec!["profile:read".into()],
        events: Mutex::default(),
    };
    assert_eq!(
        run(server.handle(&message("get_profile"), &caller)),
        Outcome::Defer
    );
    assert!(
        caller.events.lock().unwrap().is_empty(),
        "a deferred call is not recorded"
    );
}
