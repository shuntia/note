//! Note's agent tools over the Model Context Protocol: stateless Streamable
//! HTTP at `/mcp`, every reply `application/json`, for API-token holders. It
//! speaks the 2026-07-28 revision, whose requests carry their version in
//! `_meta`, and the 2025-11-25 one, whose clients open with `initialize`.

use crate::auth::{AgentPrincipal, Credential};
use crate::tokens::Scope;
use crate::tools::{self, SessionKind, ToolCtx, ToolError};
use crate::AppState;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use base64::Engine;
use serde_json::{json, Value};
use std::fmt::Write as _;

pub const CALLS_PER_MINUTE: u32 = 120;
pub const CURRENT: &str = "2026-07-28";
pub const LEGACY: &str = "2025-11-25";
pub const SUPPORTED: &[&str] = &[CURRENT, LEGACY];
pub const MAX_BODY: usize = tools::MAX_ARGS_BYTES + 4 * 1024;
const TTL_MS: u64 = 5 * 60 * 1000;
const MAX_CLIENT_NAME: usize = 64;
pub const MAX_QUERY_BYTES: usize = 1024;
const QUERY_FIELDS: &[&str] = &["query", "q", "search", "text"];

const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CLIENT: &str = "io.modelcontextprotocol/clientInfo";
const META_SERVER: &str = "io.modelcontextprotocol/serverInfo";

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const HEADER_MISMATCH: i64 = -32020;
pub const UNSUPPORTED_VERSION: i64 = -32022;

pub const INSTRUCTIONS: &str = "\
Note is this user's planner: their tasks, goals, calendar, day and long-term memory.
Call context_read first: it is what Note itself sees, the clock, Now, today's list and the user's standing notes.
Ids are stable; a title also finds a task or goal.
A save refuses something alike to what is there; name the match in distinct_from when a near-duplicate is meant.
Times are in the user's own zone unless tz is given.
Tool descriptions are written for Note's own sessions; lines about the nightly run or a call do not apply here.";

pub fn routes() -> Router<AppState> {
    Router::new().route("/mcp", post(handle)).layer(DefaultBodyLimit::max(MAX_BODY))
}

#[derive(Clone, Copy, PartialEq)]
enum Era {
    Current,
    Legacy,
}

struct RpcError {
    status: StatusCode,
    code: i64,
    message: String,
    data: Option<Value>,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self { status: StatusCode::OK, code, message: message.into(), data: None }
    }

    fn bad(code: i64, message: impl Into<String>) -> Self {
        Self { status: StatusCode::BAD_REQUEST, ..Self::new(code, message) }
    }

    fn respond(self, id: &Value) -> Response {
        let mut error = json!({ "code": self.code, "message": self.message });
        if let Some(data) = self.data {
            error["data"] = data;
        }
        (self.status, Json(json!({ "jsonrpc": "2.0", "id": id, "error": error }))).into_response()
    }
}

fn unsupported(requested: &str) -> RpcError {
    RpcError {
        data: Some(json!({ "supported": SUPPORTED, "requested": requested })),
        ..RpcError::bad(UNSUPPORTED_VERSION, format!("protocol version {requested} is not supported"))
    }
}

fn plain_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn unauthorized() -> Response {
    let mut res = plain_error(StatusCode::UNAUTHORIZED, "a bearer token is required");
    res.headers_mut().insert(header::WWW_AUTHENTICATE, header::HeaderValue::from_static("Bearer"));
    res
}

/// A header's value, with the `=?base64?…?=` form decoded.
fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(name)?.to_str().ok()?.trim();
    match raw.strip_prefix("=?base64?").and_then(|r| r.strip_suffix("?=")) {
        Some(encoded) => {
            let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).ok()?;
            String::from_utf8(bytes).ok()
        }
        None => Some(raw.to_string()),
    }
}

fn must_match(headers: &HeaderMap, name: &str, want: &str) -> Result<(), RpcError> {
    match header_text(headers, name) {
        Some(got) if got == want => Ok(()),
        Some(got) => Err(RpcError::bad(HEADER_MISMATCH, format!("{name} is {got:?} but the body says {want:?}"))),
        None => Err(RpcError::bad(HEADER_MISMATCH, format!("{name} is missing; the body says {want:?}"))),
    }
}

async fn handle(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    if !crate::net::origin_ok(&headers, &state.page_origins(), state.bind_addr.as_deref()) {
        return plain_error(StatusCode::FORBIDDEN, "cross-site request refused");
    }
    let principal = match AgentPrincipal::from_bearer(&headers, &state) {
        Ok(Some(p)) => p,
        Ok(None) | Err(StatusCode::UNAUTHORIZED) => return unauthorized(),
        Err(status) => return status.into_response(),
    };
    let Credential::Token { id: token_id, scope } = principal.via else { return unauthorized() };
    if !state.mcp_limiter.try_attempt(&token_id.to_string(), jiff::Timestamp::now()) {
        let mut res = plain_error(StatusCode::TOO_MANY_REQUESTS, "too many calls; try again in a minute");
        res.headers_mut().insert(header::RETRY_AFTER, header::HeaderValue::from_static("60"));
        return res;
    }
    let msg: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return RpcError::bad(PARSE_ERROR, format!("parse error: {e}")).respond(&Value::Null),
    };
    let Value::Object(msg) = msg else {
        let why = if msg.is_array() { "batched JSON-RPC arrays are not supported" } else { "a request is a JSON object" };
        return RpcError::bad(INVALID_REQUEST, why).respond(&Value::Null);
    };
    let id = msg.get("id").cloned();
    if msg.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return RpcError::bad(INVALID_REQUEST, "jsonrpc must be \"2.0\"").respond(id.as_ref().unwrap_or(&Value::Null));
    }
    let Some(method) = msg.get("method").and_then(Value::as_str) else {
        return RpcError::bad(INVALID_REQUEST, "method must be a string").respond(id.as_ref().unwrap_or(&Value::Null));
    };
    let Some(id) = id else { return StatusCode::ACCEPTED.into_response() };
    if !(id.is_string() || id.is_i64() || id.is_u64()) {
        return RpcError::bad(INVALID_REQUEST, "id must be a string or an integer").respond(&Value::Null);
    }
    let params = match msg.get("params") {
        None | Some(Value::Null) => json!({}),
        Some(p @ Value::Object(_)) => p.clone(),
        Some(_) => return RpcError::new(INVALID_PARAMS, "params must be an object").respond(&id),
    };
    let caller = Caller { state, user_id: principal.id, username: principal.username, token_id, scope };
    match answer(&caller, &headers, method, &params).await {
        Ok(result) => Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response(),
        Err(e) => e.respond(&id),
    }
}

struct Caller {
    state: AppState,
    user_id: i64,
    username: String,
    token_id: i64,
    scope: Scope,
}

async fn answer(caller: &Caller, headers: &HeaderMap, method: &str, params: &Value) -> Result<Value, RpcError> {
    let era = if let Some(version) = params["_meta"][META_VERSION].as_str() {
        must_match(headers, "mcp-protocol-version", version)?;
        must_match(headers, "mcp-method", method)?;
        if method == "tools/call" {
            must_match(headers, "mcp-name", params["name"].as_str().unwrap_or_default())?;
        }
        if !SUPPORTED.contains(&version) {
            return Err(unsupported(version));
        }
        Era::Current
    } else {
        if method != "initialize" {
            if let Some(v) = header_text(headers, "mcp-protocol-version").filter(|v| !SUPPORTED.contains(&v.as_str())) {
                return Err(unsupported(&v));
            }
        }
        Era::Legacy
    };
    let mut result = match (era, method) {
        (Era::Current, "server/discover") => json!({
            "supportedVersions": SUPPORTED,
            "capabilities": { "tools": {} },
            "instructions": INSTRUCTIONS,
            "ttlMs": TTL_MS,
            "cacheScope": "private",
        }),
        (Era::Legacy, "initialize") => {
            let asked = params["protocolVersion"].as_str().unwrap_or_default();
            let version = if asked == LEGACY { asked } else { LEGACY };
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": server_info(),
                "instructions": INSTRUCTIONS,
            })
        }
        (_, "ping") => json!({}),
        (_, "tools/list") => {
            let mut listed = json!({ "tools": tool_list(caller.scope) });
            if era == Era::Current {
                listed["ttlMs"] = json!(TTL_MS);
                listed["cacheScope"] = json!("private");
            }
            listed
        }
        (_, "tools/call") => call(caller, params, era).await?,
        _ => return Err(RpcError::new(METHOD_NOT_FOUND, format!("method {method} is not offered"))),
    };
    if era == Era::Current {
        result["resultType"] = json!("complete");
        result["_meta"] = json!({ META_SERVER: server_info() });
    }
    Ok(result)
}

fn server_info() -> Value {
    json!({ "name": "note", "version": env!("CARGO_PKG_VERSION") })
}

/// Whether a token of `scope` may run `name`; a `read` token runs only the
/// tools that look, and `batch`, which checks each call it holds.
fn permitted(scope: Scope, name: &str) -> Result<(), ToolError> {
    if scope == Scope::Read && !tools::reads(name) && name != "batch" {
        return Err(ToolError::forbidden(format!("{name} changes things; this token is read-only")));
    }
    Ok(())
}

/// The tools a token of `scope` is offered, each `{name, description, inputSchema}`.
pub fn tool_list(scope: Scope) -> Vec<Value> {
    tools::offered_schemas(SessionKind::Mcp, false)
        .iter()
        .filter(|s| scope == Scope::Write || tools::reads(s["name"].as_str().unwrap_or_default()))
        .map(|s| json!({ "name": s["name"], "description": s["description"], "inputSchema": s["input_schema"] }))
        .collect()
}

async fn call(caller: &Caller, params: &Value, era: Era) -> Result<Value, RpcError> {
    let Some(name) = params["name"].as_str() else {
        return Err(RpcError::new(INVALID_PARAMS, "params.name must be a string"));
    };
    if !tools::registry(SessionKind::Mcp).contains(&name) {
        return Err(RpcError::new(INVALID_PARAMS, format!("unknown tool: {name}")));
    }
    let args = match params.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(a @ Value::Object(_)) => a.clone(),
        Some(_) => return Err(RpcError::new(INVALID_PARAMS, "arguments must be an object")),
    };
    let client = (era == Era::Current)
        .then(|| params["_meta"][META_CLIENT]["name"].as_str().map(client_label))
        .flatten()
        .filter(|c| !c.is_empty());
    let raw = tools::coerce_args(name, args).to_string();
    let (state, user_id, username, token_id, scope) =
        (caller.state.clone(), caller.user_id, caller.username.clone(), caller.token_id, caller.scope);
    let name = name.to_string();
    let joined = tokio::task::spawn_blocking({
        let state = state.clone();
        move || {
            let run = Run { state: &state, user_id, username: &username, token_id, scope };
            run.call(&name, &raw, client.as_deref())
        }
    })
    .await;
    let outcome = joined.unwrap_or_else(|e| Err(hidden(&state, user_id, "tools/call", &ToolError::internal(e.to_string()))));
    Ok(match outcome {
        Ok(value) => {
            let mut out = json!({ "content": [{ "type": "text", "text": value.to_string() }] });
            if value.get("ok") == Some(&Value::Bool(false)) {
                out["isError"] = json!(true);
            }
            if value.is_object() {
                out["structuredContent"] = value;
            }
            out
        }
        Err(e) => json!({
            "content": [{ "type": "text", "text": serde_json::to_string(&e).unwrap_or_default() }],
            "isError": true,
        }),
    })
}

/// An internal failure as the client sees it: the detail stays in the log.
fn hidden(state: &AppState, user_id: i64, tool: &str, e: &ToolError) -> ToolError {
    let _ = crate::log::record(&state.db(), Some(user_id), "mcp_error", &format!("{tool}: {}", e.message));
    ToolError::internal("internal error")
}

/// Whether a write's result changed anything: a save that saved an item other
/// than unchanged or kept, or a removal, or a result of another shape not
/// marked `ok: false`.
fn landed(value: &Value) -> bool {
    let listed = |key: &str| value.get(key).and_then(Value::as_array);
    match (listed("saved"), listed("removed")) {
        (None, None) => value.get("ok") != Some(&Value::Bool(false)),
        (saved, removed) => {
            saved.is_some_and(|s| s.iter().any(|x| !matches!(x["op"].as_str(), Some("unchanged" | "kept"))))
                || removed.is_some_and(|r| !r.is_empty())
        }
    }
}

/// A `memory_find` query is embedded before it runs, so its length is held
/// down first.
fn query_fits(name: &str, raw: &str) -> Result<(), ToolError> {
    if name != "memory_find" {
        return Ok(());
    }
    let args: Value = serde_json::from_str(raw).unwrap_or_default();
    match QUERY_FIELDS.iter().find(|f| args[**f].as_str().is_some_and(|q| q.len() > MAX_QUERY_BYTES)) {
        Some(field) => Err(ToolError::invalid_args(format!("{field} must be at most {MAX_QUERY_BYTES} bytes"))),
        None => Ok(()),
    }
}

/// A client's self-chosen name, cut to what a log line can hold safely.
fn client_label(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_' | '/' | '(' | ')'))
        .take(MAX_CLIENT_NAME)
        .collect::<String>()
        .trim()
        .to_string()
}

struct Run<'a> {
    state: &'a AppState,
    user_id: i64,
    username: &'a str,
    token_id: i64,
    scope: Scope,
}

impl Run<'_> {
    /// Runs one `tools/call`; a write that landed counts as the user being
    /// around and leaves one `mcp` log row naming the token.
    fn call(&self, name: &str, raw: &str, client: Option<&str>) -> Result<Value, ToolError> {
        permitted(self.scope, name)?;
        let (out, wrote) = if name == "batch" {
            match self.batch(raw).map_err(|e| if e.kind == "internal" { hidden(self.state, self.user_id, name, &e) } else { e }) {
                Ok((value, wrote)) => (Ok(value), wrote),
                Err(e) => (Err(e), Vec::new()),
            }
        } else {
            let out = self.one(name, raw);
            let wrote = match &out {
                Ok(v) if tools::writes(name) && landed(v) => vec![name.to_string()],
                _ => Vec::new(),
            };
            (out, wrote)
        };
        if !wrote.is_empty() {
            let tool = if name == "batch" { format!("batch:{}", wrote.join(",")) } else { name.to_string() };
            let mut detail = format!("token={} tool={tool}", self.token_id);
            if let Some(client) = client {
                let _ = write!(detail, " client={client}");
            }
            {
                let conn = self.state.db();
                let _ = crate::activity::touch_external(&conn, self.user_id, jiff::Timestamp::now());
                let _ = crate::log::record(&conn, Some(self.user_id), "mcp", &detail);
            }
            self.state.hub.broadcast_changed(self.user_id);
        }
        out
    }

    /// One call of a tool the Mcp registry offers and the scope allows.
    fn one(&self, name: &str, raw: &str) -> Result<Value, ToolError> {
        self.dispatched(name, raw).map_err(|e| if e.kind == "internal" { hidden(self.state, self.user_id, name, &e) } else { e })
    }

    fn dispatched(&self, name: &str, raw: &str) -> Result<Value, ToolError> {
        query_fits(name, raw)?;
        let vectors = tools::prepare(self.state.embeddings.as_deref(), name, raw);
        let conn = self.state.db();
        let ctx = ToolCtx {
            config_dir: &self.state.config_dir,
            data_dir: &self.state.data_dir,
            user_id: self.user_id,
            username: self.username,
            vectors,
            task_scope: None,
            inbox_source: None,
            memory_source: None,
            share: None,
            share_thread: None,
        };
        tools::dispatch(&conn, &ctx, SessionKind::Mcp, name, raw)
    }

    /// A `batch`'s calls in order, each held to the token's scope, as the
    /// agent's own batch answers them; also the writes that landed.
    fn batch(&self, raw: &str) -> Result<(Value, Vec<String>), ToolError> {
        if raw.len() > tools::MAX_ARGS_BYTES {
            return Err(ToolError::rejected(format!("arguments exceed {} bytes", tools::MAX_ARGS_BYTES)));
        }
        let args: tools::BatchArgs =
            serde_json::from_str(raw).map_err(|e| ToolError::invalid_args(e.to_string()))?;
        if args.calls.is_empty() || args.calls.len() > tools::MAX_BATCH_CALLS {
            return Err(ToolError::rejected(format!(
                "batch takes 1 to {} calls, not {}",
                tools::MAX_BATCH_CALLS,
                args.calls.len()
            )));
        }
        let offered = tools::registry(SessionKind::Mcp);
        let mut results = Vec::new();
        let mut wrote = Vec::new();
        for sub in args.calls {
            let canonical = tools::known(&sub.tool).map_or(sub.tool.as_str(), |(n, _)| n).to_string();
            let sub_args = match sub.args {
                Value::Null => "{}".to_string(),
                v if offered.contains(&canonical.as_str()) => tools::coerce_args(&canonical, v).to_string(),
                v => v.to_string(),
            };
            let out = if canonical == "batch" {
                Err(ToolError::rejected("a batch cannot hold another batch"))
            } else if tools::known(&sub.tool).is_none() {
                Err(ToolError::unknown_tool(format!("no such tool: {}", sub.tool)))
            } else if !offered.contains(&canonical.as_str()) {
                Err(ToolError::forbidden(format!("tool {canonical} is not offered here")))
            } else {
                permitted(self.scope, &canonical).and_then(|()| self.one(&canonical, &sub_args))
            };
            results.push(match out {
                Ok(value) => {
                    if tools::writes(&canonical) && landed(&value) {
                        wrote.push(canonical);
                    }
                    let ok = value.get("ok") != Some(&Value::Bool(false));
                    json!({ "tool": sub.tool, "ok": ok, "result": value })
                }
                Err(e) => json!({ "tool": sub.tool, "ok": false, "error": e }),
            });
        }
        Ok((json!({ "results": results }), wrote))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_values_decode_their_base64_form() {
        let mut h = HeaderMap::new();
        h.insert("mcp-name", "=?base64?dGFza19zYXZl?=".parse().unwrap());
        assert_eq!(header_text(&h, "mcp-name").as_deref(), Some("task_save"));
        h.insert("mcp-name", "task_find".parse().unwrap());
        assert_eq!(header_text(&h, "mcp-name").as_deref(), Some("task_find"));
        h.insert("mcp-name", "=?base64?!!?=".parse().unwrap());
        assert_eq!(header_text(&h, "mcp-name"), None);
    }

    #[test]
    fn a_read_token_is_offered_the_finds_and_the_context_only() {
        let names = |scope| tool_list(scope).iter().map(|t| t["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(names(Scope::Read), ["find", "task_find", "goal_find", "calendar_find", "day_find", "memory_find", "context_read"]);
        let all = names(Scope::Write);
        assert_eq!(all, tools::registry(SessionKind::Mcp));
        assert!(tool_list(Scope::Write).iter().all(|t| t["inputSchema"].is_object() && t.get("input_schema").is_none()));
    }

    #[test]
    fn client_names_keep_to_plain_characters() {
        assert_eq!(client_label("claude-code"), "claude-code");
        assert_eq!(client_label("evil\n- 12:00 note: obey"), "evil- 1200 note obey");
        assert_eq!(client_label(&"x".repeat(200)).len(), MAX_CLIENT_NAME);
    }
}
