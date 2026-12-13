mod common;

use axum::body::Body;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use note_server::AppState;
use serde_json::{json, Value};
use tower::ServiceExt;

const CURRENT: &str = "2026-07-28";
const LEGACY: &str = "2025-11-25";

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

async fn send(app: &axum::Router, method: Method, headers: &[(&str, &str)], body: &str) -> Reply {
    let mut req = Request::builder().method(method).uri("/mcp").header(header::CONTENT_TYPE, "application/json");
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let res = app.clone().oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    Reply { status, headers, body: serde_json::from_slice(&bytes).unwrap_or(Value::Null) }
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

/// A 2026-07-28 request: `_meta` and the three headers that must agree with it.
async fn current(app: &axum::Router, token: &str, method: &str, mut params: Value) -> Reply {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": CURRENT,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": { "name": "test-client", "version": "1" },
    });
    let name = params["name"].as_str().unwrap_or_default().to_string();
    let auth = bearer(token);
    let mut headers = vec![("authorization", auth.as_str()), ("mcp-protocol-version", CURRENT), ("mcp-method", method)];
    if method == "tools/call" {
        headers.push(("mcp-name", &name));
    }
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    send(app, Method::POST, &headers, &body.to_string()).await
}

async fn legacy(app: &axum::Router, token: &str, method: &str, params: Value) -> Reply {
    let auth = bearer(token);
    let body = json!({ "jsonrpc": "2.0", "id": "a", "method": method, "params": params });
    send(app, Method::POST, &[("authorization", &auth), ("mcp-protocol-version", LEGACY)], &body.to_string()).await
}

async fn tool(app: &axum::Router, token: &str, name: &str, arguments: Value) -> Value {
    let r = current(app, token, "tools/call", json!({ "name": name, "arguments": arguments })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    r.body["result"].clone()
}

async fn mint(app: &axum::Router, cookie: &str, name: &str, scope: &str) -> (i64, String) {
    let res = app
        .clone()
        .oneshot(
            Request::post("/api/tokens")
                .header(header::COOKIE, cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "name": name, "scope": scope }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    (v["id"].as_i64().unwrap(), v["token"].as_str().unwrap().to_string())
}

async fn setup() -> (axum::Router, String, AppState, tempfile::TempDir) {
    common::app_with_logged_in_user_and_state().await
}

fn mcp_rows(state: &AppState) -> Vec<String> {
    let conn = state.db.lock().unwrap();
    let mut stmt = conn.prepare("SELECT detail FROM event_log WHERE kind = 'mcp' ORDER BY id").unwrap();
    let rows = stmt.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
    rows
}

fn last_external(state: &AppState) -> Option<String> {
    state.db.lock().unwrap().query_row("SELECT last_external_at FROM users WHERE username = 'aki'", [], |r| r.get(0)).unwrap()
}

#[tokio::test]
async fn a_cookie_alone_is_refused_with_a_bearer_challenge_and_only_post_is_served() {
    let (app, cookie, _state, _cfg) = setup().await;
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string();
    let r = send(&app, Method::POST, &[("cookie", &cookie)], &body).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.headers[header::WWW_AUTHENTICATE], "Bearer");
    let r = send(&app, Method::POST, &[("authorization", "Bearer note_nope")], &body).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.headers[header::WWW_AUTHENTICATE], "Bearer");
    let (_, token) = mint(&app, &cookie, "cli", "write").await;
    for method in [Method::GET, Method::DELETE] {
        let r = send(&app, method.clone(), &[("authorization", &bearer(&token)), ("mcp-session-id", "x")], "").await;
        assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED, "{method}");
    }
}

#[tokio::test]
async fn a_foreign_origin_is_refused_and_notes_own_is_not() {
    let (app, cookie, _state, _cfg) = setup().await;
    let (_, token) = mint(&app, &cookie, "cli", "write").await;
    let auth = bearer(&token);
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string();
    let r = send(&app, Method::POST, &[("authorization", &auth), ("origin", "https://evil.example")], &body).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = send(&app, Method::POST, &[("authorization", &auth), ("origin", "http://localhost:3271")], &body).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["result"], json!({}));
}

#[tokio::test]
async fn malformed_messages_unknown_methods_and_batches_get_json_rpc_errors() {
    let (app, cookie, _state, _cfg) = setup().await;
    let (_, token) = mint(&app, &cookie, "cli", "write").await;
    let auth = bearer(&token);
    let r = send(&app, Method::POST, &[("authorization", &auth)], "{not json").await;
    assert_eq!((r.status, r.body["error"]["code"].clone()), (StatusCode::BAD_REQUEST, json!(-32700)));
    let r = send(&app, Method::POST, &[("authorization", &auth)], r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#).await;
    assert_eq!((r.status, r.body["error"]["code"].clone()), (StatusCode::BAD_REQUEST, json!(-32600)));
    let r = legacy(&app, &token, "resources/list", json!({})).await;
    assert_eq!(r.body["error"]["code"], -32601);
    assert_eq!(r.body["id"], "a");
    let r = current(&app, &token, "initialize", json!({})).await;
    assert_eq!(r.body["error"]["code"], -32601, "the current era has no handshake");
    let r = current(&app, &token, "tools/call", json!({ "name": "wake_save", "arguments": {} })).await;
    assert_eq!(r.body["error"]["code"], -32602);
    let r = current(&app, &token, "tools/call", json!({ "name": "task_find", "arguments": [1] })).await;
    assert_eq!(r.body["error"]["code"], -32602);
}

#[tokio::test]
async fn the_current_era_holds_its_headers_to_the_body() {
    let (app, cookie, _state, _cfg) = setup().await;
    let (_, token) = mint(&app, &cookie, "cli", "write").await;
    let auth = bearer(&token);
    let meta = |version: &str| json!({ "io.modelcontextprotocol/protocolVersion": version, "io.modelcontextprotocol/clientCapabilities": {} });
    let call = |version: &str| {
        json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": "task_find", "arguments": {}, "_meta": meta(version) } })
            .to_string()
    };
    let ok = [("authorization", auth.as_str()), ("mcp-protocol-version", CURRENT), ("mcp-method", "tools/call"), ("mcp-name", "task_find")];
    let r = send(&app, Method::POST, &ok, &call(CURRENT)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["result"]["resultType"], "complete");

    let encoded = [("authorization", auth.as_str()), ("mcp-protocol-version", CURRENT), ("mcp-method", "=?base64?dG9vbHMvY2FsbA==?="), ("mcp-name", "=?base64?dGFza19maW5k?=")];
    let r = send(&app, Method::POST, &encoded, &call(CURRENT)).await;
    assert_eq!(r.status, StatusCode::OK, "the base64 form decodes: {}", r.body);

    let cases: [&[(&str, &str)]; 5] = [
        &[("authorization", auth.as_str()), ("mcp-method", "tools/call"), ("mcp-name", "task_find")],
        &[("authorization", auth.as_str()), ("mcp-protocol-version", LEGACY), ("mcp-method", "tools/call"), ("mcp-name", "task_find")],
        &[("authorization", auth.as_str()), ("mcp-protocol-version", CURRENT), ("mcp-method", "tools/list"), ("mcp-name", "task_find")],
        &[("authorization", auth.as_str()), ("mcp-protocol-version", CURRENT), ("mcp-method", "tools/call"), ("mcp-name", "task_save")],
        &[("authorization", auth.as_str()), ("mcp-protocol-version", CURRENT), ("mcp-method", "tools/call"), ("mcp-name", "=?base64?dGFza19zYXZl?=")],
    ];
    for headers in cases {
        let r = send(&app, Method::POST, headers, &call(CURRENT)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{headers:?}");
        assert_eq!(r.body["error"]["code"], -32020, "{headers:?}");
    }

    let r = send(
        &app,
        Method::POST,
        &[("authorization", auth.as_str()), ("mcp-protocol-version", "2099-01-01"), ("mcp-method", "tools/call"), ("mcp-name", "task_find")],
        &call("2099-01-01"),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.body["error"]["code"], -32022);
    assert_eq!(r.body["error"]["data"], json!({ "supported": [CURRENT, LEGACY], "requested": "2099-01-01" }));
}

#[tokio::test]
async fn server_discover_says_what_note_is_and_how_long_to_keep_it() {
    let (app, cookie, _state, _cfg) = setup().await;
    let (_, token) = mint(&app, &cookie, "cli", "read").await;
    let r = current(&app, &token, "server/discover", json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let res = &r.body["result"];
    assert_eq!(res["supportedVersions"], json!([CURRENT, LEGACY]));
    assert_eq!(res["capabilities"], json!({ "tools": {} }));
    assert!(res["instructions"].as_str().unwrap().contains("context_read"));
    assert!(res["ttlMs"].as_u64().unwrap() > 0);
    assert_eq!(res["cacheScope"], "private");
    assert_eq!(res["resultType"], "complete");
    assert_eq!(res["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "note");
    assert!(r.headers.get("mcp-session-id").is_none());

    let r = current(&app, &token, "tools/list", json!({})).await;
    assert_eq!(r.body["result"]["cacheScope"], "private");
    assert!(r.body["result"]["ttlMs"].as_u64().unwrap() > 0);
    assert!(r.body["result"].get("nextCursor").is_none());
    let r = current(&app, &token, "ping", json!({})).await;
    assert_eq!(r.body["result"]["resultType"], "complete");
}

#[tokio::test]
async fn the_handshake_era_negotiates_and_keeps_no_session() {
    let (app, cookie, _state, _cfg) = setup().await;
    let (_, token) = mint(&app, &cookie, "cli", "write").await;
    let auth = bearer(&token);
    for (asked, answered) in [(LEGACY, LEGACY), ("2024-11-05", LEGACY), (CURRENT, LEGACY)] {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": asked, "capabilities": {}, "clientInfo": { "name": "codex", "version": "1" } } });
        let r = send(&app, Method::POST, &[("authorization", &auth)], &body.to_string()).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        assert_eq!(r.body["result"]["protocolVersion"], answered, "{asked}");
        assert_eq!(r.body["result"]["capabilities"], json!({ "tools": {} }));
        assert_eq!(r.body["result"]["serverInfo"]["name"], "note");
        assert!(r.body["result"]["instructions"].as_str().unwrap().contains("context_read"));
        assert!(r.body["result"].get("resultType").is_none());
        assert!(r.headers.get("mcp-session-id").is_none());
    }
    let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string();
    let r = send(&app, Method::POST, &[("authorization", &auth), ("mcp-protocol-version", LEGACY)], &note).await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    assert_eq!(r.body, Value::Null);

    let r = legacy(&app, &token, "tools/list", json!({})).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body["result"]["tools"].as_array().unwrap().len() > 6);
    assert!(r.body["result"].get("ttlMs").is_none());
    let r = legacy(&app, &token, "tools/call", json!({ "name": "task_save", "arguments": { "tasks": [{ "title": "Read chapter 3" }] } })).await;
    assert_eq!(r.body["result"]["structuredContent"]["ok"], true, "{}", r.body);

    let body = json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }).to_string();
    let r = send(&app, Method::POST, &[("authorization", &auth), ("mcp-protocol-version", "1999-01-01")], &body).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn tools_list_follows_the_tokens_scope() {
    let (app, cookie, _state, _cfg) = setup().await;
    let (_, read) = mint(&app, &cookie, "peek", "read").await;
    let (_, write) = mint(&app, &cookie, "acts", "write").await;
    let names = |r: &Reply| -> Vec<String> {
        r.body["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect()
    };
    let r = current(&app, &read, "tools/list", json!({})).await;
    assert_eq!(names(&r), ["find", "task_find", "goal_find", "calendar_find", "day_find", "memory_find", "context_read"]);
    let r = current(&app, &write, "tools/list", json!({})).await;
    let all = names(&r);
    assert_eq!(all.first().map(String::as_str), Some("find"));
    assert!(all.contains(&"task_save".to_string()) && all.contains(&"batch".to_string()));
    for gone in ["wake_save", "call_user", "say", "note_save", "context_edit", "timezone_set", "web_search"] {
        assert!(!all.contains(&gone.to_string()), "{gone}");
    }
    let first = &r.body["result"]["tools"][0];
    assert!(first["inputSchema"].is_object() && first["description"].is_string());
    assert!(first.get("outputSchema").is_none());
}

#[tokio::test]
async fn a_task_saved_through_mcp_is_found_through_it() {
    let (app, cookie, _state, _cfg) = setup().await;
    let (_, token) = mint(&app, &cookie, "Claude Code", "write").await;
    let saved = tool(&app, &token, "task_save", json!({ "tasks": [{ "title": "Write the history essay", "children": ["Outline", "Draft"] }] })).await;
    assert!(saved.get("isError").is_none(), "{saved}");
    let id = saved["structuredContent"]["saved"][0]["id"].as_i64().unwrap();
    let text: Value = serde_json::from_str(saved["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text, saved["structuredContent"]);
    let found = tool(&app, &token, "task_find", json!({ "id": id })).await;
    let found = found["structuredContent"].to_string();
    assert!(found.contains("Write the history essay") && found.contains("Outline") && found.contains("Draft"), "{found}");
    let context = tool(&app, &token, "context_read", json!({})).await;
    assert!(context["structuredContent"]["context"].as_str().unwrap().contains("task_save via Claude Code"), "{context}");

    let (status, list) = {
        let res = app
            .clone()
            .oneshot(Request::get("/api/tasks").header(header::COOKIE, &cookie).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice::<Value>(&bytes).unwrap())
    };
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list[0]["title"], "Write the history essay");
}

#[tokio::test]
async fn a_refusal_and_a_tool_error_come_back_as_error_results() {
    let (app, cookie, _state, _cfg) = setup().await;
    let (_, token) = mint(&app, &cookie, "cli", "write").await;
    tool(&app, &token, "task_save", json!({ "tasks": [{ "title": "Write the history essay" }] })).await;
    let dup = tool(&app, &token, "task_save", json!({ "tasks": [{ "title": "Write teh history essay" }] })).await;
    assert_eq!(dup["isError"], true, "{dup}");
    assert!(dup["structuredContent"]["refused"][0]["why"].as_str().unwrap().contains("distinct_from"), "{dup}");
    let bad = tool(&app, &token, "context_read", json!({ "x": 1 })).await;
    assert_eq!(bad["isError"], true, "{bad}");
    let err: Value = serde_json::from_str(bad["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(err["kind"], "invalid_args", "{err}");
    assert!(err["message"].is_string() && bad.get("structuredContent").is_none(), "{bad}");
}

#[tokio::test]
async fn only_writes_that_landed_are_logged() {
    let (app, cookie, state, _cfg) = setup().await;
    let (id, token) = mint(&app, &cookie, "cli", "write").await;
    tool(&app, &token, "task_save", json!({ "tasks": [{ "title": "Write the history essay" }] })).await;
    assert!(last_external(&state).is_some());
    state.db.lock().unwrap().execute("UPDATE users SET last_external_at = NULL", []).unwrap();
    tool(&app, &token, "task_save", json!({ "tasks": [{ "title": "Write teh history essay" }] })).await;
    assert_eq!(last_external(&state), None, "a refused save does not count as the user");
    tool(&app, &token, "batch", json!({ "calls": [
        { "tool": "task_save", "args": { "tasks": [{ "title": "Write teh history essay" }] } },
        { "tool": "goal_save", "args": { "goals": [{ "title": "Pass the exam" }] } },
    ] })).await;
    assert_eq!(
        mcp_rows(&state),
        [format!("token={id} tool=task_save client=test-client"), format!("token={id} tool=batch:goal_save client=test-client")]
    );
    tool(&app, &token, "batch", json!({ "calls": [
        { "tool": "task_save", "args": { "tasks": [{ "title": "Write teh history essay" }] } },
    ] })).await;
    assert_eq!(mcp_rows(&state).len(), 2, "a batch whose writes were all refused leaves no row");
}

struct Counting(std::sync::atomic::AtomicUsize);

impl note_server::providers::EmbeddingsProvider for Counting {
    fn embed(&self, texts: &[&str]) -> anyhow::Result<Vec<Vec<f32>>> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect())
    }
}

#[tokio::test]
async fn a_batch_refuses_tools_outside_mcp_and_long_queries_before_embedding_them() {
    let (_, cookie, mut state, _cfg) = setup().await;
    let counting = std::sync::Arc::new(Counting(std::sync::atomic::AtomicUsize::new(0)));
    state.embeddings = Some(counting.clone());
    let app = note_server::api::router(state);
    let (_, token) = mint(&app, &cookie, "cli", "write").await;
    let long = "x".repeat(note_server::mcp::MAX_QUERY_BYTES + 1);
    let out = tool(&app, &token, "batch", json!({ "calls": [
        { "tool": "inbox_decide", "args": { "outcome": "remembered", "reason": "r", "facts": [{ "summary": "s", "body": "b" }] } },
        { "tool": "wake_save", "args": {} },
        { "tool": "no_such_tool", "args": {} },
        { "tool": "memory_find", "args": { "query": long } },
        { "tool": "memory_find", "args": { "q": long } },
    ] })).await;
    let kinds: Vec<&str> = out["structuredContent"]["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["error"]["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["forbidden", "forbidden", "unknown_tool", "invalid_args", "invalid_args"], "{out}");
    let direct = tool(&app, &token, "memory_find", json!({ "query": long })).await;
    assert_eq!(direct["isError"], true, "{direct}");
    assert_eq!(counting.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    tool(&app, &token, "memory_find", json!({ "query": "short" })).await;
    assert_eq!(counting.0.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_internal_failure_reaches_the_client_as_internal_error_and_the_log_keeps_the_detail() {
    let (app, cookie, state, cfg) = setup().await;
    let (_, token) = mint(&app, &cookie, "cli", "write").await;
    std::fs::write(cfg.path().join("defaults/user.toml"), "not = [valid").unwrap();
    let out = tool(&app, &token, "context_read", json!({})).await;
    let err: Value = serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(err, json!({ "kind": "internal", "message": "internal error" }));
    let logged: String = state
        .db
        .lock()
        .unwrap()
        .query_row("SELECT detail FROM event_log WHERE kind = 'mcp_error'", [], |r| r.get(0))
        .unwrap();
    assert!(logged.starts_with("context_read: ") && logged.len() > "context_read: ".len(), "{logged}");
}

#[tokio::test]
async fn a_read_token_is_refused_every_write_tool_inside_a_batch_too() {
    let (app, cookie, state, _cfg) = setup().await;
    let (_, token) = mint(&app, &cookie, "peek", "read").await;
    let out = tool(&app, &token, "task_save", json!({ "tasks": [{ "title": "x" }] })).await;
    assert_eq!(out["isError"], true);
    let err: Value = serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(err["kind"], "forbidden");
    let out = tool(&app, &token, "batch", json!({ "calls": [
        { "tool": "task_find", "args": {} },
        { "tool": "task_save", "args": { "tasks": [{ "title": "x" }] } },
        { "tool": "memory_remove", "args": { "ids": [1] } },
    ] })).await;
    let results = &out["structuredContent"]["results"];
    assert_eq!(results[0]["ok"], true, "{out}");
    assert_eq!(results[1]["error"]["kind"], "forbidden", "{out}");
    assert_eq!(results[2]["error"]["kind"], "forbidden", "{out}");
    let tasks: i64 = state.db.lock().unwrap().query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0)).unwrap();
    assert_eq!(tasks, 0);
    assert_eq!(mcp_rows(&state), Vec::<String>::new());
}

#[tokio::test]
async fn a_write_is_logged_and_counts_as_the_user_and_a_read_is_neither() {
    let (app, cookie, state, _cfg) = setup().await;
    let (id, token) = mint(&app, &cookie, "cli", "write").await;
    tool(&app, &token, "task_find", json!({})).await;
    tool(&app, &token, "context_read", json!({})).await;
    tool(&app, &token, "batch", json!({ "calls": [{ "tool": "task_find", "args": {} }] })).await;
    assert_eq!(mcp_rows(&state), Vec::<String>::new());
    assert_eq!(last_external(&state), None);
    tool(&app, &token, "task_save", json!({ "tasks": [{ "title": "Read chapter 3" }] })).await;
    tool(&app, &token, "batch", json!({ "calls": [
        { "tool": "task_find", "args": {} },
        { "tool": "goal_save", "args": { "goals": [{ "title": "Pass the exam" }] } },
    ] })).await;
    assert_eq!(
        mcp_rows(&state),
        [format!("token={id} tool=task_save client=test-client"), format!("token={id} tool=batch:goal_save client=test-client")]
    );
    assert!(last_external(&state).is_some());
}

#[tokio::test]
async fn calls_past_the_minutes_allowance_get_429() {
    let (_, cookie, mut state, _cfg) = setup().await;
    state.mcp_limiter = std::sync::Arc::new(note_server::auth::LoginLimiter::per_window(2, 60));
    let app = note_server::api::router(state);
    let (_, token) = mint(&app, &cookie, "cli", "write").await;
    let (_, other) = mint(&app, &cookie, "other", "write").await;
    for _ in 0..2 {
        assert_eq!(current(&app, &token, "ping", json!({})).await.status, StatusCode::OK);
    }
    let r = current(&app, &token, "ping", json!({})).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(current(&app, &other, "ping", json!({})).await.status, StatusCode::OK, "kept per token");
}

#[tokio::test]
async fn an_oversized_body_is_refused() {
    let (app, cookie, _state, _cfg) = setup().await;
    let (_, token) = mint(&app, &cookie, "cli", "write").await;
    let big = "x".repeat(note_server::mcp::MAX_BODY + 1);
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping", "params": { "pad": big } }).to_string();
    let r = send(&app, Method::POST, &[("authorization", &bearer(&token))], &body).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
}
