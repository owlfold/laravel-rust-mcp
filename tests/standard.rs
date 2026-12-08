//! The standard mode against the MCP specification (revisions 2026-07-28 and 2025-11-25):
//! transport, sign-in, version handling, tools, resources, prompts, completion, pagination.

use std::collections::BTreeMap;
use std::sync::Mutex;

use owlfold_laravel_mcp::{
    BoxFuture, Call, Completer, Context, Endpoint, Event, HttpRequest, Principal, Prompt,
    ProtectedResourceMetadata, RateLimited, RateLimiter, Reply, Resource, ResourceContents,
    ResourceHandler, ResourceTemplate, Server, StaticResource, StaticTokens, TextPrompt, Tool,
    ToolDefinition, ToolError, ToolResult,
};
use serde_json::{Map, Value, json};

const TOKEN: &str = "test-token-0123456789abcdef0123456789";
const READER: &str = "reader-token-0123456789abcdef01234567";
const V: &str = "2026-07-28";

struct Echo;

impl Tool<Principal> for Echo {
    fn call<'a>(
        &'a self,
        _: &'a Principal,
        args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolResult, ToolError>> {
        Box::pin(async move {
            match args.get("fail").and_then(Value::as_str) {
                Some("input") => Err(ToolError::input("Bad text.")),
                Some("internal") => Err(ToolError::Internal("db password=hunter2".into())),
                _ => Ok(ToolResult::structured(Value::Object(args))),
            }
        })
    }
}

struct Posts;

impl ResourceHandler<Principal> for Posts {
    fn read<'a>(
        &'a self,
        _: &'a Principal,
        uri: &'a str,
        vars: &'a BTreeMap<String, String>,
    ) -> BoxFuture<'a, Result<Option<Vec<ResourceContents>>, ToolError>> {
        Box::pin(async move {
            Ok((vars["id"] != "404").then(|| {
                vec![ResourceContents::text(
                    uri,
                    Some("text/plain"),
                    format!("post {}", vars["id"]),
                )]
            }))
        })
    }
}

struct Projects;

impl Completer<Principal> for Projects {
    fn complete<'a>(
        &'a self,
        _: &'a Principal,
        _: &'a Value,
        _: &'a str,
        value: &'a str,
    ) -> BoxFuture<'a, Vec<String>> {
        Box::pin(async move {
            (0..150)
                .map(|i| format!("project-{i}"))
                .filter(|p| p.starts_with(value))
                .collect()
        })
    }
}

fn server() -> Server<Principal> {
    let mut builder = Server::builder("test", "1.2.3")
        .title("Test server")
        .instructions("Be careful.")
        .page_size(2)
        .tool(
            ToolDefinition::new("echo")
                .description("Echoes its arguments.")
                .input_schema(json!({
                    "type": "object",
                    "properties": {
                        "region": {"type": "string", "x-mcp-header": "Region"},
                        "n": {"type": "integer", "x-mcp-header": "N"},
                        "text": {"type": "string"},
                    },
                })),
            Echo,
        )
        .tool(
            ToolDefinition::new("write")
                .scope("board:write")
                .destructive(),
            Echo,
        )
        .listed(ToolDefinition::new("elsewhere"))
        .resource(
            Resource::new("board://readme", "readme").mime_type("text/markdown"),
            StaticResource::text("text/markdown", "# Board"),
        )
        .resource(
            Resource::new("board://secret", "secret").scope("board:admin"),
            StaticResource::text("text/plain", "secret"),
        )
        .resource_template(ResourceTemplate::new("board://post/{id}", "post"), Posts)
        .prompt(
            Prompt::new("setup")
                .description("Onboarding")
                .argument("project", "The project", true)
                .argument("agent", "", false),
            TextPrompt("Join {project} as {agent}.".into()),
        )
        .completer(Projects);
    for i in 0..3 {
        builder = builder.tool(ToolDefinition::new(format!("extra_{i}")), Echo);
    }
    builder.build()
}

fn endpoint() -> Endpoint<StaticTokens> {
    let tokens = StaticTokens::new()
        .token(TOKEN, Principal::new("user-1", ["board"]).token_id("t1"))
        .token(
            READER,
            Principal::new("user-2", ["board:read"]).token_id("t2"),
        );
    Endpoint::new(server(), tokens)
        .allow_origin("https://app.example.com")
        .max_body_bytes(4096)
        .oauth(
            ProtectedResourceMetadata::new("https://mcp.example.com/mcp")
                .authorization_server("https://auth.example.com"),
        )
}

fn run<F: Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(f)
}

struct Req {
    method: http::Method,
    headers: http::HeaderMap,
    body: Vec<u8>,
}

impl Req {
    fn post(body: &Value) -> Self {
        let mut headers = http::HeaderMap::new();
        headers.insert("content-type", "application/json".parse().unwrap());
        headers.insert(
            "accept",
            "application/json, text/event-stream".parse().unwrap(),
        );
        headers.insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
        Self {
            method: http::Method::POST,
            headers,
            body: body.to_string().into_bytes(),
        }
    }

    /// A stateless-era request with matching headers.
    fn modern(id: i64, method: &str, mut params: Value) -> Self {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": V,
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": {"name": "t", "version": "1"},
        });
        let name = params
            .get("name")
            .or_else(|| params.get("uri"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let mut req =
            Self::post(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        req = req
            .header("mcp-protocol-version", V)
            .header("mcp-method", method);
        if let Some(name) = name {
            req = req.header("mcp-name", &name);
        }
        req
    }

    fn header(mut self, name: &'static str, value: &str) -> Self {
        self.headers.insert(name, value.parse().unwrap());
        self
    }

    fn without(mut self, name: &'static str) -> Self {
        self.headers.remove(name);
        self
    }

    fn send(&self, endpoint: &Endpoint<StaticTokens>) -> (Reply, Value) {
        let reply = run(endpoint.handle(HttpRequest {
            method: &self.method,
            headers: &self.headers,
            body: &self.body,
        }));
        let body = serde_json::from_str(&reply.body).unwrap_or(Value::Null);
        (reply, body)
    }
}

fn header<'a>(reply: &'a Reply, name: &str) -> Option<&'a str> {
    reply
        .headers
        .iter()
        .find(|(h, _)| *h == name)
        .map(|(_, v)| v.as_str())
}

#[test]
fn discover_answers_versions_capabilities_and_identity() {
    let e = endpoint();
    let (reply, body) = Req::modern(1, "server/discover", json!({})).send(&e);
    assert_eq!(reply.status, 200);
    let r = &body["result"];
    assert_eq!(r["resultType"], "complete");
    assert_eq!(r["supportedVersions"][0], V);
    assert_eq!(r["capabilities"]["tools"], json!({"listChanged": false}));
    assert!(r["capabilities"]["resources"].is_object());
    assert!(r["capabilities"]["prompts"].is_object());
    assert!(r["capabilities"]["completions"].is_object());
    assert_eq!(r["instructions"], "Be careful.");
    assert_eq!(
        r["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "test"
    );
    assert_eq!(r["ttlMs"], 0);
    assert_eq!(r["cacheScope"], "private");
    assert_eq!(header(&reply, "cache-control"), Some("no-store"));
}

#[test]
fn legacy_initialize_negotiates_without_a_session() {
    let e = endpoint();
    let init = |version: &str| {
        Req::post(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": version, "capabilities": {}, "clientInfo": {"name": "c", "version": "1"}}}))
        .send(&e)
    };
    let (reply, body) = init("2025-06-18");
    assert_eq!(reply.status, 200);
    assert_eq!(body["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(body["result"]["serverInfo"]["title"], "Test server");
    assert!(body["result"].get("resultType").is_none());
    assert!(header(&reply, "mcp-session-id").is_none());
    // An unknown version gets the newest initialize-era version, never the stateless one.
    assert_eq!(
        init("2099-01-01").1["result"]["protocolVersion"],
        "2025-11-25"
    );
    assert_eq!(init(V).1["result"]["protocolVersion"], "2025-11-25");
    // Legacy follow-ups need no session either.
    let (reply, _) = Req::post(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .header("mcp-protocol-version", "2025-06-18")
        .send(&e);
    assert_eq!(reply.status, 202);
    assert_eq!(reply.body, "");
    let (_, body) = Req::post(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
        .header("mcp-protocol-version", "2025-06-18")
        .header("mcp-session-id", "ignored")
        .send(&e);
    assert_eq!(body["result"]["tools"][0]["name"], "echo");
    let (reply, _) = Req::post(&json!({"jsonrpc": "2.0", "id": 3, "method": "ping"}))
        .header("mcp-protocol-version", "1999-01-01")
        .send(&e);
    assert_eq!(reply.status, 400);
}

#[test]
fn unsupported_versions_and_missing_meta_are_400() {
    let e = endpoint();
    let mut req = Req::modern(5, "tools/list", json!({}));
    let mut body: Value = serde_json::from_slice(&req.body).unwrap();
    body["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("1900-01-01");
    req.body = body.to_string().into_bytes();
    let (reply, answer) = req.send(&e);
    assert_eq!(reply.status, 400);
    assert_eq!(answer["id"], 5);
    assert_eq!(answer["error"]["code"], -32022);
    assert_eq!(answer["error"]["data"]["requested"], "1900-01-01");
    assert_eq!(answer["error"]["data"]["supported"][0], V);

    let mut req = Req::modern(6, "tools/list", json!({}));
    let mut body: Value = serde_json::from_slice(&req.body).unwrap();
    body["params"]["_meta"]
        .as_object_mut()
        .unwrap()
        .remove("io.modelcontextprotocol/clientCapabilities");
    req.body = body.to_string().into_bytes();
    let (reply, answer) = req.send(&e);
    assert_eq!(reply.status, 400);
    assert_eq!(answer["error"]["code"], -32602);
}

#[test]
fn headers_must_mirror_the_body() {
    let e = endpoint();
    let call = || {
        Req::modern(
            7,
            "tools/call",
            json!({"name": "echo", "arguments": {"region": "us-west1", "n": 42}}),
        )
        .header("mcp-param-region", "us-west1")
        .header("mcp-param-n", "42")
    };
    let (reply, body) = call().send(&e);
    assert_eq!(reply.status, 200, "{body}");
    assert_eq!(body["result"]["structuredContent"]["region"], "us-west1");
    assert_eq!(body["result"]["resultType"], "complete");

    for broken in [
        call().without("mcp-protocol-version"),
        call().header("mcp-protocol-version", "2025-11-25"),
        call().without("mcp-method"),
        call().header("mcp-method", "tools/list"),
        call().without("mcp-name"),
        call().header("mcp-name", "write"),
        call().without("mcp-param-region"),
        call().header("mcp-param-region", "eu-west1"),
        call().header("mcp-param-n", "43"),
    ] {
        let (reply, body) = broken.send(&e);
        assert_eq!(reply.status, 400, "{body}");
        assert_eq!(body["error"]["code"], -32020);
        assert_eq!(body["id"], 7);
    }
    // Base64-encoded names and parameters are decoded before comparing; 42.0 equals 42.
    let (reply, _) = call()
        .header("mcp-name", "=?base64?ZWNobw==?=")
        .header("mcp-param-n", "42.0")
        .send(&e);
    assert_eq!(reply.status, 200);
    // A parameter absent from the arguments needs no header.
    let (reply, _) =
        Req::modern(8, "tools/call", json!({"name": "echo", "arguments": {}})).send(&e);
    assert_eq!(reply.status, 200);
}

#[test]
fn sign_in_comes_first_and_challenges_point_to_metadata() {
    let e = endpoint();
    let (reply, body) = Req::modern(1, "tools/list", json!({}))
        .without("authorization")
        .send(&e);
    assert_eq!(reply.status, 401);
    assert_eq!(
        header(&reply, "www-authenticate"),
        Some(
            r#"Bearer resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource/mcp""#
        )
    );
    assert!(body["error"].is_object());

    let (reply, _) = Req::modern(1, "tools/list", json!({}))
        .header("authorization", "Bearer wrong-token")
        .send(&e);
    assert_eq!(reply.status, 401);
    assert!(
        header(&reply, "www-authenticate")
            .unwrap()
            .contains(r#"error="invalid_token""#)
    );

    // Unparseable bodies of unauthenticated callers are never parsed.
    let mut garbage = Req::modern(1, "tools/list", json!({})).without("authorization");
    garbage.body = b"{not json".to_vec();
    assert_eq!(garbage.send(&e).0.status, 401);
}

#[test]
fn scopes_hide_tools_and_refuse_calls_with_403() {
    let e = endpoint();
    let reader = |req: Req| req.header("authorization", &format!("Bearer {READER}"));
    let (_, body) = reader(Req::modern(1, "tools/list", json!({}))).send(&e);
    let names: Vec<&str> = body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["echo", "elsewhere"]);

    let (reply, body) = reader(Req::modern(2, "tools/call", json!({"name": "write"}))).send(&e);
    assert_eq!(reply.status, 403);
    let challenge = header(&reply, "www-authenticate").unwrap();
    assert!(challenge.contains(r#"error="insufficient_scope""#));
    assert!(challenge.contains(r#"scope="board:write""#));
    assert!(challenge.contains("resource_metadata="));
    assert_eq!(body["id"], 2);

    // The parent scope `board` grants `board:write`.
    let (reply, _) = Req::modern(3, "tools/call", json!({"name": "write"})).send(&e);
    assert_eq!(reply.status, 200);
    // `board:read` does not grant `board:admin`'s resource, and does not list it.
    let (reply, _) = reader(Req::modern(
        4,
        "resources/read",
        json!({"uri": "board://secret"}),
    ))
    .send(&e);
    assert_eq!(reply.status, 403);
    let (_, body) = reader(Req::modern(5, "resources/list", json!({}))).send(&e);
    assert_eq!(body["result"]["resources"].as_array().unwrap().len(), 1);
}

#[test]
fn tools_list_pages_with_opaque_cursors() {
    let e = endpoint();
    let mut names = Vec::new();
    let mut cursor: Option<String> = None;
    for page in 0..10 {
        let params = cursor.as_ref().map_or(json!({}), |c| json!({"cursor": c}));
        let (reply, body) = Req::modern(page, "tools/list", params).send(&e);
        assert_eq!(reply.status, 200);
        let result = &body["result"];
        assert_eq!(result["cacheScope"], "private");
        for tool in result["tools"].as_array().unwrap() {
            names.push(tool["name"].as_str().unwrap().to_owned());
        }
        match result.get("nextCursor") {
            Some(Value::String(next)) => cursor = Some(next.clone()),
            _ => break,
        }
    }
    assert_eq!(
        names,
        [
            "echo",
            "write",
            "elsewhere",
            "extra_0",
            "extra_1",
            "extra_2"
        ]
    );
    let (_, body) = Req::modern(1, "tools/list", json!({"cursor": "bogus"})).send(&e);
    assert_eq!(body["error"]["code"], -32602);
    let (_, body) = Req::modern(1, "tools/list", json!({"cursor": 5})).send(&e);
    assert_eq!(body["error"]["code"], -32602);
}

#[test]
fn tool_calls_follow_the_specification() {
    let e = endpoint();
    let call = |params: Value| Req::modern(9, "tools/call", params).send(&e);

    let (_, body) = call(json!({"name": "echo", "arguments": {"fail": "input"}}));
    assert_eq!(body["result"]["isError"], true);
    assert_eq!(body["result"]["content"][0]["text"], "Bad text.");

    let (_, body) = call(json!({"name": "echo", "arguments": {"fail": "internal"}}));
    assert_eq!(body["result"]["isError"], true);
    assert!(
        !body.to_string().contains("hunter2"),
        "internal details never leak"
    );

    let (reply, body) = call(json!({"name": "nope"}));
    assert_eq!(reply.status, 200);
    assert_eq!(body["error"]["code"], -32602);

    let long = "x".repeat(3000);
    let mut req = Req::modern(9, "tools/call", json!({"name": long}));
    req.headers.remove("mcp-name");
    req = req.header("mcp-name", &long);
    let (_, body) = req.send(&e);
    assert!(
        body["error"]["message"].as_str().unwrap().len() < 200,
        "echoes are cut"
    );

    let (_, body) = call(json!({"name": "echo", "arguments": [1]}));
    assert_eq!(body["error"]["code"], -32602);
    let (reply, _) = call(json!({"name": "elsewhere"}));
    assert_eq!(reply.status, 503, "a listed tool without code is deferred");
}

#[test]
fn unknown_methods_are_404_in_the_stateless_era_only() {
    let e = endpoint();
    let (reply, body) = Req::modern(1, "subscriptions/listen", json!({})).send(&e);
    assert_eq!(reply.status, 404);
    assert_eq!(body["error"]["code"], -32601);
    let (reply, body) = Req::post(&json!({"jsonrpc": "2.0", "id": 1, "method": "nope"})).send(&e);
    assert_eq!(reply.status, 200);
    assert_eq!(body["error"]["code"], -32601);
}

#[test]
fn resources_list_read_and_templates() {
    let e = endpoint();
    let (_, body) = Req::modern(1, "resources/list", json!({})).send(&e);
    assert_eq!(body["result"]["resources"][0]["uri"], "board://readme");
    assert_eq!(body["result"]["resources"].as_array().unwrap().len(), 2);
    let (_, body) = Req::modern(1, "resources/templates/list", json!({})).send(&e);
    assert_eq!(
        body["result"]["resourceTemplates"][0]["uriTemplate"],
        "board://post/{id}"
    );

    let (_, body) = Req::modern(1, "resources/read", json!({"uri": "board://readme"})).send(&e);
    assert_eq!(body["result"]["contents"][0]["text"], "# Board");
    assert_eq!(body["result"]["ttlMs"], 0);
    let (_, body) = Req::modern(1, "resources/read", json!({"uri": "board://post/12"})).send(&e);
    assert_eq!(body["result"]["contents"][0]["text"], "post 12");

    let (_, body) = Req::modern(1, "resources/read", json!({"uri": "board://post/404"})).send(&e);
    assert_eq!(
        body["error"]["code"], -32602,
        "2026-07-28: not found is Invalid params"
    );
    let (_, body) = Req::post(
        &json!({"jsonrpc": "2.0", "id": 1, "method": "resources/read",
        "params": {"uri": "board://nothing"}}),
    )
    .send(&e);
    assert_eq!(
        body["error"]["code"], -32002,
        "2025-11-25: not found is -32002"
    );
}

#[test]
fn prompts_check_their_arguments() {
    let e = endpoint();
    let (_, body) = Req::modern(1, "prompts/list", json!({})).send(&e);
    assert_eq!(
        body["result"]["prompts"][0]["arguments"][0]["required"],
        true
    );
    let get = |args: Value| {
        Req::modern(
            1,
            "prompts/get",
            json!({"name": "setup", "arguments": args}),
        )
        .send(&e)
    };
    let (_, body) = get(json!({"project": "acme", "agent": "claude"}));
    assert_eq!(
        body["result"]["messages"][0]["content"]["text"],
        "Join acme as claude."
    );
    assert_eq!(get(json!({})).1["error"]["code"], -32602);
    assert_eq!(get(json!({"project": 1})).1["error"]["code"], -32602);
    assert_eq!(
        get(json!({"project": "a", "x": "y"})).1["error"]["code"],
        -32602
    );
}

#[test]
fn completion_is_capped_at_100() {
    let e = endpoint();
    let (_, body) = Req::modern(
        1,
        "completion/complete",
        json!({
            "ref": {"type": "ref/prompt", "name": "setup"},
            "argument": {"name": "project", "value": "project-"},
        }),
    )
    .send(&e);
    let completion = &body["result"]["completion"];
    assert_eq!(completion["values"].as_array().unwrap().len(), 100);
    assert_eq!(completion["total"], 150);
    assert_eq!(completion["hasMore"], true);
    let (_, body) = Req::modern(
        1,
        "completion/complete",
        json!({
            "ref": {"type": "ref/prompt", "name": "unknown"},
            "argument": {"name": "project", "value": ""},
        }),
    )
    .send(&e);
    assert_eq!(body["error"]["code"], -32602);
}

#[test]
fn transport_refusals() {
    let e = endpoint();
    let ping = || Req::post(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}));
    let mut get = ping();
    get.method = http::Method::GET;
    let (reply, _) = get.send(&e);
    assert_eq!(reply.status, 405);
    assert_eq!(header(&reply, "allow"), Some("POST"));
    let mut delete = ping();
    delete.method = http::Method::DELETE;
    assert_eq!(delete.send(&e).0.status, 405);

    assert_eq!(
        ping()
            .header("origin", "https://evil.example")
            .send(&e)
            .0
            .status,
        403
    );
    assert_eq!(ping().header("origin", "null").send(&e).0.status, 403);
    assert_eq!(
        ping()
            .header("origin", "https://APP.example.com:443")
            .send(&e)
            .0
            .status,
        200
    );

    assert_eq!(
        ping().header("content-length", "5000").send(&e).0.status,
        413
    );
    let mut big = ping();
    big.body = vec![b' '; 5000];
    assert_eq!(big.send(&e).0.status, 413);
    assert_eq!(
        ping()
            .header("content-type", "text/plain")
            .send(&e)
            .0
            .status,
        415
    );
    assert_eq!(ping().header("accept", "text/html").send(&e).0.status, 406);

    let mut batch = ping();
    batch.body = br#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#.to_vec();
    let (reply, body) = batch.send(&e);
    assert_eq!(reply.status, 400);
    assert_eq!(body["error"]["code"], -32600);

    let mut deep = ping();
    deep.body = format!("{}1{}", "[".repeat(100), "]".repeat(100)).into_bytes();
    assert_eq!(deep.send(&e).1["error"]["code"], -32700);

    let (reply, body) =
        Req::post(&json!({"jsonrpc": "2.0", "id": null, "method": "ping"})).send(&e);
    assert_eq!(reply.status, 400);
    assert_eq!(body["error"]["code"], -32600);
    let (reply, _) = Req::post(&json!({"jsonrpc": "1.0", "id": 1, "method": "ping"})).send(&e);
    assert_eq!(reply.status, 400);
    let (reply, _) =
        Req::post(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": [1]})).send(&e);
    assert_eq!(reply.status, 400);
}

struct NoMoreThan(Mutex<u32>, u32);

impl RateLimiter<Principal> for NoMoreThan {
    fn check<'a>(
        &'a self,
        caller: &'a Principal,
        call: Call<'a>,
    ) -> BoxFuture<'a, Result<(), RateLimited>> {
        Box::pin(async move {
            assert_eq!(caller.token_id.as_deref(), Some("t1"));
            assert_ne!(call.method, "");
            let mut used = self.0.lock().unwrap();
            *used += 1;
            if *used > self.1 {
                Err(RateLimited {
                    retry_after_secs: 30,
                })
            } else {
                Ok(())
            }
        })
    }
}

#[test]
fn rate_limits_answer_429_with_retry_after() {
    let e = endpoint().rate_limiter(NoMoreThan(Mutex::new(0), 1));
    assert_eq!(
        Req::modern(1, "tools/list", json!({})).send(&e).0.status,
        200
    );
    let (reply, body) = Req::modern(2, "tools/list", json!({})).send(&e);
    assert_eq!(reply.status, 429);
    assert_eq!(header(&reply, "retry-after"), Some("30"));
    assert_eq!(body["id"], 2);
}

/// A context that records audit events.
struct Audited(Principal, Mutex<Vec<String>>);

impl Context for Audited {
    fn has_scope(&self, scope: &str) -> bool {
        self.0.has_scope(scope)
    }

    fn record<'a>(&'a self, event: Event<'a>) -> BoxFuture<'a, ()> {
        self.1.lock().unwrap().push(format!(
            "{} {} {}",
            event.method,
            event.tool.unwrap_or("-"),
            event.status.as_str()
        ));
        Box::pin(async {})
    }
}

struct Ok_;

impl Tool<Audited> for Ok_ {
    fn call<'a>(
        &'a self,
        _: &'a Audited,
        _: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolResult, ToolError>> {
        Box::pin(async { Ok(ToolResult::text("ok")) })
    }
}

#[test]
fn audits_calls_reads_and_refusals() {
    let server = Server::<Audited>::builder("a", "1")
        .tool(ToolDefinition::new("open"), Ok_)
        .tool(ToolDefinition::new("closed").scope("admin"), Ok_)
        .prompt(Prompt::new("p"), TextPrompt("hi".into()))
        .build();
    let caller = Audited(Principal::new("u", ["x"]), Mutex::default());
    let send = |method: &str, params: Value| {
        let Value::Object(m) =
            json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
        else {
            unreachable!()
        };
        run(server.handle(&m, &caller))
    };
    send("initialize", json!({}));
    send("tools/call", json!({"name": "open"}));
    send("tools/call", json!({"name": "closed"}));
    send("tools/call", json!({"name": "missing"}));
    send("prompts/get", json!({"name": "p"}));
    send("tools/list", json!({}));
    assert_eq!(
        *caller.1.lock().unwrap(),
        [
            "initialize - ok",
            "tools/call open ok",
            "tools/call closed denied",
            "tools/call missing error",
            "prompts/get p ok",
        ]
    );
}

#[test]
fn metadata_document() {
    let meta = ProtectedResourceMetadata::new("https://mcp.example.com/mcp")
        .authorization_server("https://auth.example.com")
        .scopes(["board:read"]);
    let response = meta.response();
    assert_eq!(response.status(), 200);
    let doc: Value = serde_json::from_str(response.body()).unwrap();
    assert_eq!(doc["resource"], "https://mcp.example.com/mcp");
    assert_eq!(doc["authorization_servers"][0], "https://auth.example.com");
    assert_eq!(doc["bearer_methods_supported"], json!(["header"]));
}
