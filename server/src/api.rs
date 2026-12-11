use crate::auth::{self, CurrentUser, AgentPrincipal};
use crate::text::{self, Lang};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use base64::Engine;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use std::fmt::Write as _;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/password", post(password_change))
        .route("/api/me", get(me))
        .route("/api/onboarding/done", post(onboarding_done))
        .route("/api/goals", get(goals_list).post(goals_create))
        .route("/api/goals/{id}", patch(goals_update).delete(goals_delete))
        .route("/api/tasks", get(tasks_list).post(tasks_create))
        .route("/api/tasks/queue", get(task_queue::<false>))
        .route("/api/tasks/candidates", get(task_queue::<true>))
        .route("/api/tasks/{id}", patch(tasks_update).delete(tasks_delete))
        .route(
            "/api/tasks/by-external/{external_id}",
            axum::routing::put(task_upsert).delete(task_delete_by_external),
        )
        .route("/api/tasks/{id}/split", post(task_split))
        .route("/api/tasks/{id}/flatten", post(task_flatten))
        .route("/api/tasks/{id}/agent", post(task_agent))
        .route("/api/agent/inbox", post(agent_inbox))
        .route("/api/tokens", get(tokens_list).post(tokens_create))
        .route("/api/tokens/{id}", axum::routing::delete(tokens_revoke))
        .route("/api/shares", get(shares_list).post(shares_create))
        .route("/api/shares/{id}", patch(shares_update).delete(shares_revoke))
        .route("/api/shares/{id}/threads", get(shares_threads))
        .route("/api/shares/{id}/visits", get(shares_visits))
        .route("/api/talk", post(talk))
        .route("/api/talk/live", get(talk_live))
        .route("/api/talk/stop", post(talk_stop))
        .route("/api/conversations", get(conversations_list))
        .route("/api/triggers", get(triggers_log))
        .route(
            "/api/conversations/{id}",
            patch(conversation_rename).delete(conversation_delete),
        )
        .route("/api/conversations/{id}/messages", get(conversation_messages))
        .route("/api/conversations/{id}/model", put(conversation_model_put))
        .route("/api/models", get(models_get))
        .route("/api/settings", get(settings_get).put(settings_put))
        .route("/api/settings/llm-key", get(llm_key_get).put(llm_key_put).delete(llm_key_delete))
        .route("/api/settings/llm-key/default", get(llm_key_default))
        .route("/api/presence", post(presence))
        .route("/api/voice/link", post(voice_link).delete(voice_unlink))
        .route("/api/voice/test", post(voice_test))
        .route("/api/voice/voices", get(voice_voices))
        .route("/api/voice/preview", get(voice_preview))
        .route("/api/voice/mics", get(voice_mics))
        .route("/api/voice/mics/{client}", put(voice_mic_put))
        .route("/api/notify/test", post(notify_test))
        .route("/api/about", get(about_get).put(about_put))
        .route("/api/debug/prompt", get(debug_prompt))
        .route("/api/memory", get(memory_list))
        .route("/api/memory/{id}", get(memory_read).patch(memory_edit).delete(memory_forget))
        .route("/api/plan/today", get(plan_today))
        .route("/api/plan/range", get(plan_range))
        .route("/api/plan/{date}/carry", post(plan_carry))
        .route("/api/day/{date}", get(day_view))
        .route("/api/day/{date}/order", put(day_order_put))
        .route("/api/debrief", get(debrief))
        .route("/api/events/{id}/shift", post(event_shift))
        .route("/api/events/{id}/snooze", post(event_snooze))
        .route("/api/events/{id}/done", post(event_done))
        .route("/api/events/{id}/drop", post(event_drop))
        .route("/api/events/{id}/alert", post(event_alert))
        .route("/api/events/{id}/move_tomorrow", post(event_move_tomorrow))
        .route("/api/actions", post(action_press))
        .route("/api/outages", get(outages_get))
        .route("/api/sessions", post(work_session_start))
        .route("/api/sessions/open", get(work_session_open))
        .route("/api/sessions/today", get(work_session_today))
        .route("/api/sessions/{id}/end", post(work_session_end))
        .route("/api/sessions/{id}/pause", post(work_session_pause))
        .route("/api/sessions/{id}/resume", post(work_session_resume))
        .route("/api/sessions/{id}/advance", post(work_session_advance))
        .route("/api/sessions/{id}/skip_break", post(work_session_skip_break))
        .route("/api/sessions/{id}/point", post(work_session_point))
        .route("/api/sessions/{id}/done", post(work_session_done))
        .route("/api/sessions/{id}/undo", post(work_session_undo))
        .route("/api/ws", get(ws_connect))
        .route("/api/call/ws", get(call_ws))
        .route("/api/push/subscribe", post(push_subscribe))
        .route("/api/push/unsubscribe", post(push_unsubscribe))
        .route("/api/push/vapid_public_key", get(vapid_public_key))
        .merge(calendar_router())
        .merge(crate::inbox::routes())
        .nest("/api/security", crate::security::routes())
        .nest("/api/admin", crate::admin::routes())
        .merge(share_router(state.clone()))
        .merge(crate::invites::routes())
        .merge(crate::mcp::routes())
        .layer(axum::middleware::from_fn_with_state(state.clone(), token_writes))
        .layer(axum::middleware::from_fn_with_state(state.clone(), same_site_writes))
        .layer(axum::middleware::from_fn_with_state(state.clone(), localized_errors))
        .with_state(state)
}

/// The session cookie rides along on a cross-site form post too, so a write it
/// authenticates must come from Note's own page.
async fn same_site_writes(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let h = req.headers();
    let cookie_write = !req.method().is_safe()
        && axum_extra::extract::CookieJar::from_headers(h).get("session").is_some();
    if cookie_write && !crate::net::write_provenance_ok(h, &state.page_origins(), state.bind_addr.as_deref()) {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": "cross-site request refused" }))).into_response();
    }
    next.run(req).await
}

/// A write a token made counts as the user being around and is logged under
/// `api` with the token's id, once it has succeeded.
async fn token_writes(
    State(state): State<AppState>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if req.method().is_safe() {
        return next.run(req).await;
    }
    let slot = auth::TokenWrite::default();
    req.extensions_mut().insert(slot.clone());
    let line = format!("{} {}", req.method(), req.uri().path());
    let res = next.run(req).await;
    if let (true, Some((user_id, token_id))) = (res.status().is_success(), slot.taken()) {
        let conn = state.db();
        let _ = crate::activity::touch_external(&conn, user_id, jiff::Timestamp::now());
        let _ = crate::log::record(&conn, Some(user_id), "api", &format!("token={token_id} {line}"));
    }
    res
}

/// A body a cookie carried must say it is JSON, which a cross-site form cannot.
fn json_declared(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
}

fn json_required() -> axum::response::Response {
    (StatusCode::UNSUPPORTED_MEDIA_TYPE, Json(serde_json::json!({ "error": "the body must be JSON" }))).into_response()
}

const MAX_ERROR_BODY: usize = 64 * 1024;

/// Puts a JSON error's `error` line into the reader's language: the signed-in
/// user's, or on a share link the visitor's browser's.
async fn localized_errors(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let accept = accept_language(req.headers()).map(str::to_string);
    let session = (!req.uri().path().starts_with("/api/share/"))
        .then(|| axum_extra::extract::CookieJar::from_headers(req.headers()).get("session").map(|c| c.value().to_string()))
        .flatten();
    let res = next.run(req).await;
    let is_json = res
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|v| v.as_bytes().starts_with(b"application/json"));
    if !(res.status().is_client_error() || res.status().is_server_error()) || !is_json {
        return res;
    }
    let username: Option<String> = session.and_then(|token| {
        state
            .db()
            .query_row(
                "SELECT u.username FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.token = ?1",
                [token],
                |r| r.get(0),
            )
            .ok()
    });
    let lang = match &username {
        Some(name) => Lang::for_request(&state.config_dir, name, accept.as_deref()),
        None => Lang::resolve("", accept.as_deref()),
    };
    if lang == Lang::En {
        return res;
    }
    let (mut parts, body) = res.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_ERROR_BODY).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut value: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return axum::response::Response::from_parts(parts, axum::body::Body::from(bytes)),
    };
    if let Some(line) = value.get("error").and_then(|e| e.as_str()) {
        value["error"] = serde_json::Value::String(text::error_line(lang, line));
    }
    parts.headers.remove(header::CONTENT_LENGTH);
    axum::response::Response::from_parts(parts, axum::body::Body::from(value.to_string()))
}

/// Serves the built web client around the API: unknown non-API paths fall back
/// to `index.html` (SPA routing), unknown API paths stay 404, and a missing
/// build directory leaves the API-only router untouched so the server runs
/// without the client ever being built.
pub fn router_with_web(state: AppState, web_dir: &std::path::Path) -> Router {
    let api = router(state);
    if !web_dir.join("index.html").exists() {
        return api;
    }
    let files = tower_http::services::ServeDir::new(web_dir)
        .fallback(tower_http::services::ServeFile::new(web_dir.join("index.html")));
    let shell = std::fs::read_to_string(web_dir.join("index.html")).unwrap_or_default();
    let scripts: std::sync::Arc<str> = crate::csp::script_hashes(&shell).into();
    let private_shell = get(move || async move {
        (
            [
                (header::CACHE_CONTROL, "no-store"),
                (header::HeaderName::from_static("referrer-policy"), "no-referrer"),
                (header::HeaderName::from_static("x-robots-tag"), "noindex"),
            ],
            axum::response::Html(shell.clone()),
        )
    });
    let api = api.route("/s/{token}", private_shell.clone()).route("/join/{token}", private_shell);
    // `{*rest}` needs at least one character, so the bare prefix forms are
    // registered separately or they would fall through to the SPA shell.
    api.route(
        "/api/{*rest}",
        axum::routing::any(|| async { StatusCode::NOT_FOUND }),
    )
    .route("/api", axum::routing::any(|| async { StatusCode::NOT_FOUND }))
    .route("/api/", axum::routing::any(|| async { StatusCode::NOT_FOUND }))
    .nest_service(
        "/assets",
        Router::new()
            .fallback_service(tower_http::services::ServeDir::new(web_dir.join("assets")))
            .layer(axum::middleware::map_response(hashed_asset_headers)),
    )
    .fallback_service(Router::new().fallback_service(files).layer(axum::middleware::from_fn(always_revalidate)))
    .layer(axum::middleware::from_fn(move |req: axum::extract::Request, next: axum::middleware::Next| {
        let scripts = scripts.clone();
        async move {
            let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).map(str::to_string);
            let mut res = next.run(req).await;
            crate::csp::harden(&mut res, &scripts, host.as_deref());
            res
        }
    }))
}

/// The shell and the unhashed files beside it change on every deploy while
/// their Nix-store mtime never does, so `Last-Modified` would vouch for a stale
/// copy forever: drop it both ways and make the browser ask every time.
async fn always_revalidate(mut req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    for h in [header::IF_MODIFIED_SINCE, header::IF_UNMODIFIED_SINCE, header::IF_RANGE] {
        req.headers_mut().remove(h);
    }
    let mut res = next.run(req).await;
    res.headers_mut().remove(header::LAST_MODIFIED);
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    res
}

/// Hashed bundles never change under their name. A miss is a shell from an
/// earlier deploy, so it is told to drop its cache and fetch the shell anew.
async fn hashed_asset_headers(mut res: axum::response::Response) -> axum::response::Response {
    let status = res.status();
    let h = res.headers_mut();
    if status.is_success() {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=31536000, immutable"));
    } else if status == StatusCode::NOT_FOUND {
        h.insert("clear-site-data", HeaderValue::from_static("\"cache\""));
    }
    res
}

/// Every share response is uncacheable, sends no referrer, and asks not to be
/// indexed; the first response a visitor gets also hands them their thread key.
async fn share_envelope(State(state): State<AppState>, mut req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    let jar = axum_extra::extract::CookieJar::from_headers(req.headers());
    let (key, fresh) = match jar.get("share_visitor") {
        Some(c) if is_visitor_key(c.value()) => (c.value().to_string(), false),
        _ => {
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes).expect("os rng");
            (base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes), true)
        }
    };
    req.extensions_mut().insert(crate::shares::VisitorKey(key.clone()));
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    h.insert("x-robots-tag", HeaderValue::from_static("noindex"));
    if fresh {
        let secure = if state.secure_cookies { "; Secure" } else { "" };
        h.append(
            header::SET_COOKIE,
            HeaderValue::from_str(&format!("share_visitor={key}; HttpOnly; SameSite=Lax; Path=/api/share/; Max-Age=10368000{secure}")).expect("ascii"),
        );
    }
    res
}

/// The form `share_envelope` mints: 16 random bytes in unpadded base64url.
fn is_visitor_key(v: &str) -> bool {
    v.len() == 22 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn share_router(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/share/{token}", get(share_info))
        .route("/api/share/{token}/view", get(share_view))
        .route("/api/share/{token}/messages", get(share_messages).post(share_send))
        .route("/api/share/{token}/{*rest}", axum::routing::any(|| async { StatusCode::NOT_FOUND }))
        .layer(axum::middleware::from_fn_with_state(state, share_envelope))
}

fn share_display_name(state: &AppState, username: &str) -> String {
    crate::config::UserConfig::load(&state.config_dir, username).map_or_else(|_| username.to_string(), |c| c.display_name)
}

/// Each page load reads this once, so it is where a visit is counted.
async fn share_info(
    p: auth::SharePrincipal,
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::Extension(key): axum::Extension<crate::shares::VisitorKey>,
) -> impl IntoResponse {
    let _ = crate::shares::record_visit(&state.db(), p.share.id, p.owner_id, &key.0, &crate::net::place(&headers), jiff::Timestamp::now());
    Json(serde_json::json!({
        "owner": share_display_name(&state, &p.owner_username),
        "name": p.share.name,
        "expires_at": p.share.expires_at,
        "scope": p.share.scope,
        "notes": p.share.scope.notes,
    }))
}

async fn share_view(p: auth::SharePrincipal, State(state): State<AppState>) -> impl IntoResponse {
    let conn = state.db();
    match crate::shares::render(&conn, &state.config_dir, p.owner_id, &p.owner_username, &p.share.scope, crate::text::Lang::En, jiff::Timestamp::now()) {
        Ok(r) => Json(r.view).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct ShareThreadQuery {
    thread: i64,
}

async fn share_messages(
    p: auth::SharePrincipal,
    State(state): State<AppState>,
    axum::Extension(key): axum::Extension<crate::shares::VisitorKey>,
    Query(q): Query<ShareThreadQuery>,
) -> impl IntoResponse {
    let conn = state.db();
    match crate::shares::thread_of(&conn, p.share.id, &key.0, q.thread) {
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        Ok(Some(id)) => match crate::shares::messages(&conn, id) {
            Ok(m) => Json(m).into_response(),
            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize)]
struct ShareSendReq {
    message: String,
    #[serde(default)]
    thread: Option<i64>,
}

async fn share_send(
    p: auth::SharePrincipal,
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::Extension(key): axum::Extension<crate::shares::VisitorKey>,
    Json(req): Json<ShareSendReq>,
) -> impl IntoResponse {
    use crate::shares::TurnError as E;
    let now = jiff::Timestamp::now();
    let lang = Lang::resolve("", accept_language(&headers));
    if !state.share_limiter.try_attempt(&crate::net::client_key(&headers), now) {
        return (StatusCode::TOO_MANY_REQUESTS, Json(serde_json::json!({ "error": text::err_share_rate(lang) }))).into_response();
    }
    match crate::shares::run_turn(&state, &p, &key.0, req.thread, &req.message, lang).await {
        Ok(t) => Json(serde_json::json!({ "thread": t.thread, "reply": t.reply, "note": t.note })).into_response(),
        Err(E::NoThread) => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": text::err_share_no_thread(lang) }))).into_response(),
        Err(E::Blank) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "message must be non-blank and at most 2048 bytes" }))).into_response(),
        Err(E::Cap) => (StatusCode::TOO_MANY_REQUESTS, Json(serde_json::json!({ "error": text::err_share_cap(lang) }))).into_response(),
        Err(E::Busy) => session_busy_response(crate::TalkBusy::Full, lang),
        Err(E::Unavailable) => (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": text::err_share_unavailable(lang) }))).into_response(),
        Err(E::Internal) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct LoginReq {
    username: String,
    password: String,
}

/// A locked client address or username is refused before any slot is taken or
/// any hash run, so a lockout holds against the right password too; then the
/// semaphore bounds what an unauthenticated flood can spend. A failure counts
/// against both the username and the address; a success clears the username's.
async fn login(State(state): State<AppState>, headers: HeaderMap, Json(req): Json<LoginReq>) -> impl IntoResponse {
    let client = crate::net::client_key(&headers);
    let now = jiff::Timestamp::now();
    if let Some(wait) = state.login_clients.locked(&client, now).or_else(|| state.login_limiter.locked(&req.username, now)) {
        return locked_out(wait);
    }
    let Ok(slot) = state.login_slots.clone().try_acquire_owned() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "2")],
            Json(serde_json::json!({ "error": "too many sign-ins in flight; try again" })),
        )
            .into_response();
    };
    let db = state.db.clone();
    let (username, password) = (req.username.clone(), req.password);
    let result = tokio::task::spawn_blocking(move || {
        // held inside the closure so a cancelled request still occupies the slot
        // until the hash it started actually finishes
        let _slot = slot;
        auth::login(&db, &username, &password)
    })
    .await;
    match result {
        Ok(Ok(Some(token))) => {
            state.login_limiter.clear(&req.username);
            (
                StatusCode::OK,
                [(
                    header::SET_COOKIE,
                    auth::session_cookie(&token, state.secure_cookies),
                )],
            )
                .into_response()
        }
        Ok(Ok(None)) => {
            let now = jiff::Timestamp::now();
            state.login_limiter.fail(&req.username, now);
            state.login_clients.fail(&client, now);
            StatusCode::UNAUTHORIZED.into_response()
        }
        Ok(Err(e)) => log_login_error(&state, &e.to_string()),
        Err(e) => log_login_error(&state, &format!("login task failed: {e}")),
    }
}

fn locked_out(wait_secs: i64) -> axum::response::Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::RETRY_AFTER, wait_secs.to_string())],
        Json(serde_json::json!({ "error": "too many attempts" })),
    )
        .into_response()
}

fn log_login_error(state: &AppState, detail: &str) -> axum::response::Response {
    let conn = state.db();
    let _ = crate::log::record(&conn, None, "login_error", detail);
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

async fn logout(State(state): State<AppState>, headers: axum::http::HeaderMap) -> impl IntoResponse {
    let jar = axum_extra::extract::CookieJar::from_headers(&headers);
    if let Some(c) = jar.get("session") {
        let conn = state.db();
        let _ = conn.execute("DELETE FROM sessions WHERE token = ?1", [c.value()]);
    }
    (
        StatusCode::OK,
        [(header::SET_COOKIE, auth::clear_cookie(state.secure_cookies))],
    )
        .into_response()
}

/// Also notes where the user is, for measuring share visits against.
async fn me(user: CurrentUser, State(state): State<AppState>, headers: HeaderMap) -> Json<serde_json::Value> {
    if let Some((lat, lon)) = crate::net::place(&headers).coords {
        let _ = state.db().execute("UPDATE users SET seen_lat = ?1, seen_lon = ?2 WHERE id = ?3", (lat, lon, user.id));
    }
    let onboarding: bool = state
        .db()
        .query_row("SELECT onboarding FROM users WHERE id = ?1", [user.id], |r| r.get(0))
        .unwrap_or(false);
    Json(serde_json::json!({
        "username": user.username,
        "admin": user.admin,
        "onboarding": onboarding,
        "voice": state.voice.is_some(),
        "needs_key": needs_key(&state, user.id),
    }))
}

/// Whether the user has to save a key of their own before Note can answer them.
fn needs_key(state: &AppState, user_id: i64) -> bool {
    state.own_keys.required() && !matches!(state.own_keys.info(&state.db(), user_id, state.llm.as_ref()), Ok(Some(_)))
}

/// Refused while the user still has to save a key.
async fn onboarding_done(user: CurrentUser, State(state): State<AppState>) -> impl IntoResponse {
    if needs_key(&state, user.id) {
        return (StatusCode::CONFLICT, Json(serde_json::json!({ "error": "an AI key is needed first" }))).into_response();
    }
    match state.db().execute("UPDATE users SET onboarding = 0 WHERE id = ?1", [user.id]) {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn llm_key_get(user: CurrentUser, State(state): State<AppState>) -> impl IntoResponse {
    match state.own_keys.info(&state.db(), user.id, state.llm.as_ref()) {
        Ok(info) => Json(serde_json::json!(info)).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The model an `OpenRouter` key saved without one runs on; null when such a key must name its own.
async fn llm_key_default(_user: CurrentUser, State(state): State<AppState>) -> impl IntoResponse {
    Json(serde_json::json!({ "model": crate::own_keys::OwnKeys::server_model(state.llm.as_ref()) }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LlmKeyReq {
    kind: String,
    key: String,
    /// Blank on an `openrouter` key follows the admin's model switch.
    #[serde(default)]
    model: String,
    /// An `openai` key's endpoint; blank is `OpenAI`'s own.
    #[serde(default)]
    base_url: Option<String>,
}

/// Saves the key once the provider has taken it and offers the model. The
/// provider's own words never reach the user.
async fn llm_key_put(user: CurrentUser, State(state): State<AppState>, Json(req): Json<LlmKeyReq>) -> impl IntoResponse {
    use crate::own_keys::{NewKey, Refusal, MAX_BASE_LEN, MAX_KEY_LEN, MAX_MODEL_LEN};
    let Some(kind) = crate::own_keys::KeyKind::parse(&req.kind) else {
        return invalid_field("kind", "must be openrouter or openai");
    };
    let key = req.key.trim().to_string();
    if key.is_empty() || key.len() > MAX_KEY_LEN || key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return invalid_field("key", "must be one word");
    }
    let model = Some(req.model.trim().to_string()).filter(|m| !m.is_empty());
    let follows = kind == crate::own_keys::KeyKind::Openrouter && crate::own_keys::OwnKeys::server_model(state.llm.as_ref()).is_some();
    match &model {
        None if !follows => return invalid_field("model", "must be a model id"),
        Some(m) if m.len() > MAX_MODEL_LEN || m.chars().any(|c| c.is_whitespace() || c.is_control()) => {
            return invalid_field("model", "must be a model id");
        }
        _ => {}
    }
    let base_url = req
        .base_url
        .map(|b| b.trim().trim_end_matches('/').to_string())
        .filter(|b| !b.is_empty() && kind == crate::own_keys::KeyKind::Openai);
    if base_url.as_ref().is_some_and(|b| b.len() > MAX_BASE_LEN || b.chars().any(|c| c.is_whitespace() || c.is_control())) {
        return invalid_field("base_url", "must be a URL");
    }
    let keys = state.own_keys.clone();
    let (k, m, b) = (key.clone(), model.clone(), base_url.clone());
    let verified = tokio::task::spawn_blocking(move || keys.verify(kind, &k, m.as_deref(), b.as_deref())).await;
    let models = match verified {
        Ok(Ok(models)) => models,
        Ok(Err(Refusal::Key)) => return unprocessable_field("key", "was refused by the provider"),
        Ok(Err(Refusal::Model)) => return unprocessable_field("model", "is not offered by the provider"),
        Ok(Err(Refusal::Endpoint(why))) => return unprocessable_field("base_url", why),
        Ok(Err(Refusal::Unreachable(_))) | Err(_) => {
            return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": "the provider could not be reached" }))).into_response();
        }
    };
    let conn = state.db();
    let new = NewKey { kind, key: &key, model: model.as_deref(), base_url: base_url.as_deref(), models: &models };
    let saved = state.own_keys.store(&conn, user.id, &new, jiff::Timestamp::now()).and_then(|()| {
        for reason in [crate::failure::Reason::NoKey, crate::failure::Reason::AuthInvalid] {
            crate::outage::clear(&conn, user.id, crate::outage::Outage::Ai(reason))?;
        }
        state.own_keys.info(&conn, user.id, state.llm.as_ref())
    });
    match saved {
        Ok(info) => {
            drop(conn);
            state.hub.broadcast_changed(user.id);
            Json(serde_json::json!(info)).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn llm_key_delete(user: CurrentUser, State(state): State<AppState>) -> StatusCode {
    let removed = state.own_keys.remove(&state.db(), user.id);
    match removed {
        Ok(_) => {
            state.hub.broadcast_changed(user.id);
            StatusCode::NO_CONTENT
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// Short enough to type on a phone, long enough not to be guessed.
const MIN_PASSWORD_LEN: usize = 8;

#[derive(Deserialize)]
struct PasswordChangeReq {
    current: String,
    new: String,
}

/// Changing the password ends every other session the account holds — a
/// password is changed because the old one may be known — while the one making
/// the change stays signed in.
async fn password_change(
    user: CurrentUser,
    State(state): State<AppState>,
    Json(req): Json<PasswordChangeReq>,
) -> impl IntoResponse {
    if req.new.chars().count() < MIN_PASSWORD_LEN {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({
                "error": format!("the new password must be at least {MIN_PASSWORD_LEN} characters")
            })),
        )
            .into_response();
    }
    if let Some(refused) = crate::security::password_refused(&state, &user, req.current).await {
        return refused;
    }
    let written = tokio::task::spawn_blocking(move || {
        let conn = state.db();
        auth::set_password(&conn, user.id, &req.new)?;
        conn.execute(
            "DELETE FROM sessions WHERE user_id = ?1 AND token != ?2",
            (user.id, &user.session_token),
        )?;
        anyhow::Ok(())
    })
    .await;
    match written {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn goals_list(user: CurrentUser, State(state): State<AppState>) -> impl IntoResponse {
    let conn = state.db();
    match crate::goals::list(&conn, user.id, Some("any")) {
        Ok(gs) => Json(gs).into_response(),
        Err(e) => task_error(e),
    }
}

async fn goals_create(
    user: CurrentUser,
    State(state): State<AppState>,
    Json(mut req): Json<crate::goals::NewGoal>,
) -> impl IntoResponse {
    req.zone = Some(user_zone(&state, &user.username));
    let conn = state.db();
    match crate::goals::create(&conn, user.id, req) {
        Ok(g) => (StatusCode::CREATED, Json(g)).into_response(),
        Err(e) => task_error(e),
    }
}

async fn goals_update(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(mut patch): Json<crate::goals::GoalPatch>,
) -> impl IntoResponse {
    patch.zone = Some(user_zone(&state, &user.username));
    let conn = state.db();
    match crate::goals::update(&conn, user.id, id, &patch) {
        Ok(Some(g)) => Json(g).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => task_error(e),
    }
}

async fn goals_delete(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db();
    match crate::goals::delete(&conn, user.id, id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn user_zone(state: &AppState, username: &str) -> jiff::tz::TimeZone {
    crate::triggers::timezone(&state.config_dir, username)
}

async fn tasks_list(user: AgentPrincipal, State(state): State<AppState>) -> impl IntoResponse {
    let tz = user_zone(&state, &user.username);
    let conn = state.db();
    let listed = crate::tasks::list(&conn, user.id).and_then(|mut ts| {
        crate::tasks::stamp_schedule(&conn, user.id, &tz, ts.iter_mut().map(|n| &mut n.task))?;
        Ok(ts)
    });
    match listed {
        Ok(ts) => Json(ts).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct QueueQuery {
    limit: Option<usize>,
}

/// The queue, or with `order::candidates` what Now starts next: today's order,
/// then the queue behind it.
async fn task_queue<const CANDIDATES: bool>(
    user: CurrentUser,
    State(state): State<AppState>,
    Query(q): Query<QueueQuery>,
) -> impl IntoResponse {
    let cfg = crate::config::UserConfig::load(&state.config_dir, &user.username).ok();
    let clock = cfg.as_ref().map_or_else(crate::zone::Clock::utc, crate::zone::Clock::of);
    let lead_min = i64::from(cfg.map(|c| c.tuning).unwrap_or_default().lead_min());
    let tz = clock.tz.clone();
    let conn = state.db();
    let limit = q.limit.unwrap_or(5).clamp(1, 20);
    let now = jiff::Timestamp::now();
    let listed = if CANDIDATES {
        crate::order::candidates(&conn, user.id, &clock, lead_min, now, limit)
    } else {
        crate::tasks::queue(&conn, user.id, &tz, now, limit)
    };
    let listed = listed.and_then(|mut q| {
        crate::tasks::stamp_schedule(&conn, user.id, &tz, q.iter_mut().map(|e| &mut e.task.task))?;
        Ok(q)
    });
    match listed {
        Ok(q) => Json(q).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrderBody {
    task_ids: Vec<i64>,
}

fn order_json(date: jiff::civil::Date, items: &[crate::order::Item]) -> serde_json::Value {
    serde_json::json!({
        "date": date.to_string(),
        "task_ids": items.iter().map(|i| i.task_id).collect::<Vec<_>>(),
    })
}

/// Replaces one day's list of open task items, in the order given.
async fn day_order_put(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(date): Path<String>,
    Json(body): Json<OrderBody>,
) -> axum::response::Response {
    let Some(date) = date.parse::<jiff::civil::Date>().ok().filter(|d| within_a_year(*d)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    put_order(&state, &user, date, &body.task_ids)
}

fn put_order(state: &AppState, user: &CurrentUser, date: jiff::civil::Date, task_ids: &[i64]) -> axum::response::Response {
    let set = {
        let conn = state.db();
        let set = crate::order::set(&conn, user.id, date, task_ids);
        if set.is_ok() {
            let _ = crate::log::record(&conn, Some(user.id), "order_changed", &format!("{date}: by the user"));
        }
        set
    };
    match set {
        Ok(items) => {
            state.hub.broadcast_changed(user.id);
            Json(order_json(date, &items)).into_response()
        }
        Err(crate::order::OrderError::Db(_)) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        Err(e) => (StatusCode::UNPROCESSABLE_ENTITY, Json(serde_json::json!({ "error": e.to_string() })))
            .into_response(),
    }
}

/// A cookie is the user typing; a token is a script mirroring another system,
/// so what it writes is an import and never passes for something the user did.
fn default_source(via: &auth::Credential) -> &'static str {
    match via {
        auth::Credential::Session => "manual",
        auth::Credential::Token { .. } => "import",
    }
}

async fn tasks_create(
    user: AgentPrincipal,
    State(state): State<AppState>,
    Json(mut req): Json<crate::tasks::NewTask>,
) -> impl IntoResponse {
    if matches!(user.via, auth::Credential::Token { .. }) && req.source.as_deref() == Some("manual") {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": "a token cannot write source manual" })),
        )
            .into_response();
    }
    let tz = user_zone(&state, &user.username);
    req.zone = Some(tz.clone());
    let conn = state.db();
    let source = default_source(&user.via);
    match crate::tasks::create_reported(&conn, user.id, req, source, crate::tasks::Actor::User) {
        Ok(mut made) => {
            let _ = crate::tasks::stamp_schedule(&conn, user.id, &tz, std::iter::once(&mut made.node.task));
            Json(made).into_response()
        }
        Err(e) => task_error(e),
    }
}

async fn tasks_update(
    user: AgentPrincipal,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(mut patch): Json<crate::tasks::TaskPatch>,
) -> impl IntoResponse {
    let tz = user_zone(&state, &user.username);
    patch.zone = Some(tz.clone());
    let conn = state.db();
    match crate::tasks::update(&conn, user.id, id, &patch) {
        Ok(Some(mut t)) => {
            let _ = crate::tasks::stamp_schedule(
                &conn,
                user.id,
                &tz,
                std::iter::once(&mut t.task).chain(t.parent.as_mut()),
            );
            Json(t).into_response()
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => task_error(e),
    }
}

#[derive(Deserialize)]
struct SplitReq {
    steps: Vec<crate::tasks::Step>,
}

async fn task_split(
    user: AgentPrincipal,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<SplitReq>,
) -> impl IntoResponse {
    let conn = state.db();
    match crate::tasks::split(&conn, user.id, id, req.steps, crate::tasks::Actor::User) {
        Ok(Some(n)) => Json(n).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => task_error(e),
    }
}

async fn task_flatten(
    user: AgentPrincipal,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db();
    match crate::tasks::flatten(&conn, user.id, id) {
        Ok(Some((task, removed))) => {
            Json(serde_json::json!({ "task": task, "removed": removed })).into_response()
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => task_error(e),
    }
}

/// Mirrors one task from another system. The body is a task without its
/// `external_id`, which the path carries; a task the user deleted is declined
/// rather than made again.
async fn task_upsert(
    user: AgentPrincipal,
    State(state): State<AppState>,
    Path(external_id): Path<String>,
    Json(mut req): Json<crate::tasks::NewTask>,
) -> impl IntoResponse {
    if req.external_id.as_deref().is_some_and(|id| id != external_id) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": "external_id belongs to the path, not the body" })),
        )
            .into_response();
    }
    req.zone = Some(user_zone(&state, &user.username));
    let conn = state.db();
    match crate::tasks::upsert(&conn, user.id, &external_id, req) {
        Ok(crate::tasks::Upsert::Created(n)) => (StatusCode::CREATED, Json(n)).into_response(),
        Ok(crate::tasks::Upsert::Updated(n)) => Json(n).into_response(),
        Ok(crate::tasks::Upsert::Declined { deleted_at }) => (
            StatusCode::GONE,
            Json(serde_json::json!({
                "error": "the user deleted this task; it is not recreated",
                "external_id": external_id,
                "deleted_at": deleted_at,
            })),
        )
            .into_response(),
        Err(e) => task_error(e),
    }
}

async fn task_delete_by_external(
    user: AgentPrincipal,
    State(state): State<AppState>,
    Path(external_id): Path<String>,
) -> impl IntoResponse {
    let conn = state.db();
    match crate::tasks::delete_by_external(&conn, user.id, &external_id) {
        Ok(true) => StatusCode::NO_CONTENT,
        Ok(false) => StatusCode::NOT_FOUND,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn tasks_delete(
    user: AgentPrincipal,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db();
    match crate::tasks::delete(&conn, user.id, id) {
        Ok(true) => StatusCode::NO_CONTENT,
        Ok(false) => StatusCode::NOT_FOUND,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

const MAX_BRIEF_CONTEXT: usize = 32 * 1024;

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct BriefReq {
    context: String,
}

fn brief_error(status: StatusCode, message: &str) -> axum::response::Response {
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}

/// The per-user daily spend ceiling both agent routes sit behind. Sessions are
/// counted from the `agent_session` rows they already write, so the ceiling
/// needs no state of its own; reaching it stands as an outage for the banner.
pub(crate) fn daily_cap_reached(state: &AppState, user_id: i64) -> bool {
    let cap = state.agent_sessions_per_day;
    if cap == 0 {
        return false;
    }
    let now = jiff::Timestamp::now();
    let since = now - jiff::Span::new().hours(24);
    let conn = state.db();
    let reached = crate::log::agent_sessions_since(&conn, user_id, since).unwrap_or(0) >= cap;
    if reached {
        let _ = crate::outage::raise(&conn, user_id, crate::outage::Outage::DailyCap, now);
    }
    reached
}

/// `daily_cap_reached` for a session nobody waits on, logged once a window
/// under `session_capped` with what was skipped.
pub(crate) fn background_capped(state: &AppState, user_id: i64, what: &str) -> bool {
    if !daily_cap_reached(state, user_id) {
        return false;
    }
    let _ = crate::log::record_throttled(
        &state.db(),
        Some(user_id),
        "session_capped",
        what,
        jiff::Timestamp::now(),
        crate::log::ERROR_LOG_WINDOW_MINS,
    );
    true
}

fn daily_cap_response(lang: Lang) -> axum::response::Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        Json(serde_json::json!({ "error": text::err_daily_cap(lang) })),
    )
        .into_response()
}

/// Turns a busy gate into the response both agent routes give: one session per
/// user, `MAX_CONCURRENT_TALKS` across the server.
fn session_busy_response(busy: crate::TalkBusy, lang: Lang) -> axum::response::Response {
    match busy {
        crate::TalkBusy::UserBusy => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({ "error": text::err_session_in_progress(lang) })),
        )
            .into_response(),
        crate::TalkBusy::Full => (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "5")],
            Json(serde_json::json!({ "error": text::err_at_capacity(lang) })),
        )
            .into_response(),
    }
}

fn log_brief_error(state: &AppState, user_id: i64, detail: &str) {
    let conn = state.db();
    let _ = crate::log::record(&conn, Some(user_id), "task_agent_error", detail);
}

/// The task as DATA for the model: everything the importer wrote, plus the
/// children that already exist so a re-brief knows not to add more.
fn brief_message(node: &crate::tasks::TaskNode, context: &str, tz: &jiff::tz::TimeZone) -> String {
    let t = &node.task;
    let mut m = format!(
        "Task id: {}\nTitle: {}\nState: {}\nDescription: {}\nNotes: {}\n",
        t.id, t.title, t.state, t.description, t.notes
    );
    if let Some(due) = t.due_at.as_deref().and_then(|d| crate::due::local_label(d, t.due_on.as_deref(), tz)) {
        let _ = writeln!(m, "Due: {due}");
    }
    if !node.children.is_empty() {
        m.push_str("Children:\n");
        for c in &node.children {
            let _ = writeln!(m, "- {}", c.task.title);
        }
    }
    if !context.trim().is_empty() {
        m.push_str("\nContext:\n");
        m.push_str(context);
        m.push('\n');
    }
    m
}

/// Briefs one imported task in a fresh agent session scoped to that task, with
/// no history and nothing kept as a conversation. Any failure restores the task
/// and its steps exactly as they were, so a caller can retry on the same id.
async fn task_agent(
    user: AgentPrincipal,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    if user.via == auth::Credential::Session && !json_declared(&headers) {
        return json_required();
    }
    let lang = Lang::for_request(&state.config_dir, &user.username, accept_language(&headers));
    let req: BriefReq = if body.iter().all(u8::is_ascii_whitespace) {
        BriefReq::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(_) => return brief_error(StatusCode::BAD_REQUEST, "malformed JSON body"),
        }
    };
    if req.context.len() > MAX_BRIEF_CONTEXT {
        return brief_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("context must be at most {MAX_BRIEF_CONTEXT} bytes"),
        );
    }
    if daily_cap_reached(&state, user.id) {
        return daily_cap_response(lang);
    }
    let permit = match state.talk_gate.try_enter(user.id) {
        Ok(p) => p,
        Err(busy) => return session_busy_response(busy, lang),
    };
    let token_id = user.via.token_id();
    let (opening, snap) = {
        let conn = state.db();
        let failed = |detail: String| {
            let _ = crate::log::record(&conn, Some(user.id), "task_agent_error", &detail);
            brief_error(StatusCode::INTERNAL_SERVER_ERROR, "the task could not be briefed")
        };
        let node = match crate::tasks::node(&conn, user.id, id) {
            Ok(Some(n)) => n,
            Ok(None) => return brief_error(StatusCode::NOT_FOUND, "task not found"),
            Err(e) => return failed(e.to_string()),
        };
        if node.task.parent_id.is_some() {
            return brief_error(
                StatusCode::CONFLICT,
                "only a top-level task can be briefed, not one of its children",
            );
        }
        let tz = user_zone(&state, &user.username);
        match crate::tasks::snapshot(&conn, user.id, id) {
            Ok(snap) => (brief_message(&node, &req.context, &tz), snap),
            Err(e) => return failed(e.to_string()),
        }
    };

    let rollback = snap.clone();
    let err_state = state.clone();
    let result = tokio::task::spawn_blocking(move || {
        // held here, not in the handler future, so a cancelled request still
        // holds the slot until the session it orphaned actually finishes
        let _permit = permit;
        let llm = state.llm_for(user.id);
        let deps = crate::agent::SessionDeps {
            db: &state.db,
            config_dir: &state.config_dir,
            data_dir: &state.data_dir,
            llm: llm.as_ref(),
            embeddings: state.embeddings.as_deref(),
            search: state.search.as_deref(),
            task_scope: Some(id),
            inbox_source: None,
            memory_source: None,
            token_id,
            thread_note: None,
            share: None,
            caller: None,
            conversation_id: None,
        };
        let session = crate::agent::run_session(
            &deps,
            user.id,
            &user.username,
            crate::tools::SessionKind::Import,
            jiff::Timestamp::now(),
            &[],
            &opening,
        );
        let conn = state.db();
        // `None` is a rolled-back session: the caller answers 502.
        match session {
            Ok(out) => match crate::tasks::node(&conn, user.id, id) {
                Ok(Some(node)) => Ok(Some((out.steps, node))),
                Ok(None) => {
                    crate::tasks::restore(&conn, &snap)?;
                    anyhow::bail!("task {id} disappeared during the session")
                }
                Err(e) => {
                    crate::tasks::restore(&conn, &snap)?;
                    Err(e.into())
                }
            },
            Err(e) => {
                crate::tasks::restore(&conn, &snap)?;
                let _ = crate::log::record(
                    &conn,
                    Some(user.id),
                    "task_agent_error",
                    &format!("{e:#}"),
                );
                Ok(None)
            }
        }
    })
    .await;

    match result {
        Ok(Ok(Some((steps, node)))) => {
            let outcome = if node.task.state == "dropped" {
                "dropped"
            } else if steps.iter().any(|s| !s.is_error) {
                "briefed"
            } else {
                "unchanged"
            };
            let steps: Vec<_> = steps
                .iter()
                .map(|s| {
                    serde_json::json!({
                        "name": s.name,
                        "args": s.args,
                        "result": s.result,
                        "is_error": s.is_error,
                    })
                })
                .collect();
            Json(serde_json::json!({
                "task_id": id,
                "outcome": outcome,
                "steps": steps,
                "task": node,
            }))
            .into_response()
        }
        Ok(Ok(None)) => {
            brief_error(StatusCode::BAD_GATEWAY, "the assistant is unavailable; try again")
        }
        Ok(Err(e)) => {
            log_brief_error(&err_state, user.id, &e.to_string());
            brief_error(StatusCode::INTERNAL_SERVER_ERROR, "the task could not be briefed")
        }
        Err(e) => {
            let detail = format!("brief task failed: {e}");
            {
                let conn = err_state.db();
                let _ = crate::tasks::restore(&conn, &rollback);
            }
            log_brief_error(&err_state, user.id, &detail);
            brief_error(StatusCode::INTERNAL_SERVER_ERROR, "the task could not be briefed")
        }
    }
}

const MAX_SOURCE_ID: usize = 200;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InboxReq {
    source_id: String,
    kind: String,
    #[serde(default)]
    context: String,
}

/// Source ids appear in the session's scope check and in the source map, so
/// they are held to a shape a caller cannot smuggle anything through.
fn valid_source_id(id: &str) -> bool {
    (1..=MAX_SOURCE_ID).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'.' | b'_' | b'-'))
}

/// Judges one learning-management item in a fresh agent session scoped to its
/// source id, with no history and nothing kept as a conversation. The item is
/// kept before the session runs; memory is written only by the terminal
/// decision, so any failure before it leaves the source's previous facts
/// exactly as they were.
async fn agent_inbox(
    user: AgentPrincipal,
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    if user.via == auth::Credential::Session && !json_declared(&headers) {
        return json_required();
    }
    let lang = Lang::for_request(&state.config_dir, &user.username, accept_language(&headers));
    let req: InboxReq = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(_) => return brief_error(StatusCode::BAD_REQUEST, "malformed JSON body"),
    };
    if !valid_source_id(&req.source_id) {
        return brief_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("source_id must be 1 to {MAX_SOURCE_ID} characters of A-Za-z0-9:._-"),
        );
    }
    if !crate::inbox::KINDS.contains(&req.kind.as_str()) {
        return brief_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "kind must be \"announcement\" or \"material\"",
        );
    }
    if req.context.len() > MAX_BRIEF_CONTEXT {
        return brief_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("context must be at most {MAX_BRIEF_CONTEXT} bytes"),
        );
    }
    let unchanged = {
        let conn = state.db();
        crate::inbox::decided_unchanged(&conn, user.id, &req.source_id, &req.kind, &req.context)
    };
    match unchanged {
        Ok(Some(d)) => {
            return Json(serde_json::json!({
                "source_id": req.source_id,
                "outcome": d.outcome,
                "reason": d.reason,
                "memory_ids": d.memory_ids,
                "steps": [],
            }))
            .into_response();
        }
        Ok(None) => {}
        Err(e) => {
            log_inbox_error(&state, user.id, &format!("{}: reading the item failed: {e}", req.source_id));
            return brief_error(StatusCode::INTERNAL_SERVER_ERROR, "the item could not be read");
        }
    }
    if daily_cap_reached(&state, user.id) {
        return daily_cap_response(lang);
    }
    let permit = match state.talk_gate.try_enter(user.id) {
        Ok(p) => p,
        Err(busy) => return session_busy_response(busy, lang),
    };
    let recorded = {
        let conn = state.db();
        crate::inbox::upsert(
            &conn,
            user.id,
            &req.source_id,
            &req.kind,
            &req.context,
            jiff::Timestamp::now(),
        )
    };
    if let Err(e) = recorded {
        log_inbox_error(&state, user.id, &format!("{}: keeping the item failed: {e}", req.source_id));
        return brief_error(StatusCode::INTERNAL_SERVER_ERROR, "the item could not be read");
    }
    let token_id = user.via.token_id();
    let source_id = req.source_id.clone();
    let err_state = state.clone();
    let result = tokio::task::spawn_blocking(move || {
        // held here, not in the handler future, so a cancelled request still
        // holds the slot until the session it orphaned actually finishes
        let _permit = permit;
        let related = {
            let conn = state.db();
            let title = crate::inbox::title_of(&req.context, &req.source_id);
            crate::inbox::related_facts(&conn, &state.data_dir, &user.username, user.id, &req.source_id, &title)
                .unwrap_or_else(|e| {
                    let _ = crate::log::record(&conn, Some(user.id), "agent_inbox_error",
                        &format!("{}: related facts: {e}", req.source_id));
                    Vec::new()
                })
        };
        let opening = crate::inbox::opening(&req.source_id, &req.kind, &related, &req.context);
        let llm = state.llm_for(user.id);
        let deps = crate::agent::SessionDeps {
            db: &state.db,
            config_dir: &state.config_dir,
            data_dir: &state.data_dir,
            llm: llm.as_ref(),
            embeddings: state.embeddings.as_deref(),
            search: state.search.as_deref(),
            task_scope: None,
            inbox_source: Some(req.source_id.clone()),
            memory_source: None,
            token_id,
            thread_note: None,
            share: None,
            caller: None,
            conversation_id: None,
        };
        crate::agent::run_session(
            &deps,
            user.id,
            &user.username,
            crate::tools::SessionKind::Inbox,
            jiff::Timestamp::now(),
            &[],
            &opening,
        )
    })
    .await;

    let session = match result {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            log_inbox_error(&err_state, user.id, &e.to_string());
            return brief_error(StatusCode::BAD_GATEWAY, "the assistant is unavailable; try again");
        }
        Err(e) => {
            log_inbox_error(&err_state, user.id, &format!("inbox session failed: {e}"));
            return brief_error(StatusCode::INTERNAL_SERVER_ERROR, "the item could not be read");
        }
    };
    let Some(decision) = session
        .steps
        .iter()
        .rev()
        .find(|s| s.name == "inbox_decide" && !s.is_error)
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s.result).ok())
    else {
        log_inbox_error(&err_state, user.id, &format!("{source_id}: the session never decided"));
        return brief_error(StatusCode::BAD_GATEWAY, "the assistant reached no decision; try again");
    };
    let steps: Vec<_> = session
        .steps
        .iter()
        .map(|s| {
            serde_json::json!({
                "name": s.name,
                "args": s.args,
                "result": s.result,
                "is_error": s.is_error,
            })
        })
        .collect();
    Json(serde_json::json!({
        "source_id": source_id,
        "outcome": decision["outcome"],
        "reason": decision["reason"],
        "memory_ids": decision["memory_ids"],
        "steps": steps,
    }))
    .into_response()
}

fn log_inbox_error(state: &AppState, user_id: i64, detail: &str) {
    let conn = state.db();
    let _ = crate::log::record(&conn, Some(user_id), "agent_inbox_error", detail);
}

fn task_error(e: crate::tasks::UpdateError) -> axum::response::Response {
    use crate::tasks::UpdateError as E;
    match e {
        E::InvalidState(_) => StatusCode::BAD_REQUEST.into_response(),
        E::InvalidDuration(m) | E::InvalidHierarchy(m) | E::Invalid(m) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": m })),
        )
            .into_response(),
        E::NowFull(m) | E::ExternalIdTaken(m) => {
            (StatusCode::CONFLICT, Json(serde_json::json!({ "error": m }))).into_response()
        }
        E::Db(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct NewTokenReq {
    name: String,
    #[serde(default)]
    scope: crate::tokens::Scope,
}

async fn tokens_list(user: CurrentUser, State(state): State<AppState>) -> impl IntoResponse {
    let conn = state.db();
    match crate::tokens::list(&conn, user.id) {
        Ok(ts) => Json(ts).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn tokens_create(
    user: CurrentUser,
    State(state): State<AppState>,
    Json(req): Json<NewTokenReq>,
) -> impl IntoResponse {
    use crate::tokens::CreateError as E;
    let conn = state.db();
    match crate::tokens::create(&conn, user.id, &req.name, req.scope) {
        Ok(made) => {
            let _ = crate::log::record(
                &conn,
                Some(user.id),
                "token_created",
                &format!("token {} {:?} {}", made.info.id, made.info.name, made.info.scope.as_str()),
            );
            Json(made).into_response()
        }
        Err(e @ E::InvalidName) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
        Err(e @ E::TooMany) => {
            (StatusCode::CONFLICT, Json(serde_json::json!({ "error": e.to_string() })))
                .into_response()
        }
        Err(E::Db(_)) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn tokens_revoke(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db();
    match crate::tokens::revoke(&conn, user.id, id) {
        Ok(Some(t)) => {
            let _ = crate::log::record(
                &conn,
                Some(user.id),
                "token_revoked",
                &format!("token {} {:?}", t.id, t.name),
            );
            StatusCode::NO_CONTENT
        }
        Ok(None) => StatusCode::NOT_FOUND,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

#[derive(Deserialize)]
struct TalkReq {
    message: String,
    conversation_id: Option<i64>,
    /// The pick a new thread opens with; ignored for an existing one.
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
}

/// A session makes synchronous provider calls and blocking DB writes, so it
/// runs off the async executor.
async fn talk(
    user: CurrentUser,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<TalkReq>,
) -> impl IntoResponse {
    use crate::talk::TurnError as E;
    let lang = request_lang(&state, &user, &headers);
    let (started, start) = tokio::sync::oneshot::channel();
    let mut task = tokio::spawn({
        let (state, username) = (state.clone(), user.username.clone());
        async move {
            let message = req.message;
            let opens_with = crate::models::Pick {
                model: req.model,
                effort: req.effort.as_deref().and_then(crate::providers::Effort::parse),
            };
            crate::talk::run_turn(&state, user.id, &username, req.conversation_id, &message, crate::talk::Via::Web, Some(started), opens_with)
                .await
        }
    });
    let turn = match tokio::time::timeout(state.talk_hold, &mut task).await {
        Ok(Ok(turn)) => turn,
        Ok(Err(_)) => Err(E::Internal),
        Err(_) => match start.await {
            Ok(s) => {
                let body = serde_json::json!({ "conversation_id": s.conversation_id, "turn": s.turn, "pending": true });
                return (StatusCode::ACCEPTED, Json(body)).into_response();
            }
            Err(_) => task.await.unwrap_or(Err(E::Internal)),
        },
    };
    match turn {
        Ok(turn) => {
            let steps: Vec<_> = turn
                .steps
                .iter()
                .map(|s| {
                    serde_json::json!({
                        "name": s.name,
                        "args": s.args,
                        "result": s.result,
                        "is_error": s.is_error,
                        "thinking": s.thinking,
                    })
                })
                .collect();
            Json(serde_json::json!({
                "conversation_id": turn.conversation_id,
                "reply": turn.reply,
                "steps": steps,
                "reasoning": turn.reasoning,
                "thought_ms": turn.thought_ms,
            }))
            .into_response()
        }
        Err(E::Blank) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "message must be non-blank" }))).into_response(),
        Err(E::TooLong(max)) => (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(serde_json::json!({ "error": text::err_message_too_long(lang, max), "max_bytes": max })),
        )
            .into_response(),
        Err(E::NotFound) => conversation_not_found(),
        Err(E::DailyCap) => daily_cap_response(lang),
        Err(E::Busy(crate::TalkBusy::UserBusy)) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": text::err_reply_in_progress(lang) })),
        )
            .into_response(),
        Err(E::Busy(busy)) => session_busy_response(busy, lang),
        Err(E::Unavailable(failure)) => failed_turn(lang, user.admin, &failure),
        Err(E::Stopped) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": text::stopped_reply(lang), "reason": "stopped" })),
        )
            .into_response(),
        Err(E::Internal) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn talk_live(user: CurrentUser, State(state): State<AppState>) -> impl IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        state.live_turns.snapshot_json(user.id),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TalkStopReq {
    #[serde(default)]
    conversation_id: Option<i64>,
}

/// Stops the user's turn, in `conversation_id` when given, and answers once it
/// has ended; with nothing running it answers the same.
async fn talk_stop(
    user: CurrentUser,
    State(state): State<AppState>,
    Json(req): Json<TalkStopReq>,
) -> StatusCode {
    crate::talk::stop_turn(&state, user.id, req.conversation_id).await;
    StatusCode::NO_CONTENT
}

/// A turn the assistant could not finish: why, in the reader's language, and
/// for an admin the provider's own words with URLs, paths and keys masked.
fn failed_turn(lang: text::Lang, admin: bool, failure: &crate::failure::Failure) -> axum::response::Response {
    let mut body = serde_json::json!({
        "error": text::failure_reason(lang, failure.reason),
        "reason": failure.reason,
    });
    if admin {
        body["detail"] = serde_json::Value::String(crate::failure::redact(&failure.detail));
    }
    (StatusCode::BAD_GATEWAY, Json(body)).into_response()
}

const MAX_CONVERSATION_TITLE: usize = 120;

/// A conversation belonging to someone else is reported as absent, so the API
/// never confirms that an id exists to a user who cannot see it.
fn conversation_not_found() -> axum::response::Response {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": "conversation not found" })),
    )
        .into_response()
}

async fn triggers_log(user: CurrentUser, State(state): State<AppState>) -> impl IntoResponse {
    let today = crate::zone::today(&state.config_dir, &user.username, jiff::Timestamp::now());
    match crate::triggers::log(&state.db(), user.id, today) {
        Ok(events) => Json(serde_json::json!({ "events": events })).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn conversations_list(user: CurrentUser, State(state): State<AppState>) -> impl IntoResponse {
    let llm = state.llm_for(user.id);
    let conn = state.db();
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, title, updated_at, summary, via, title_kind, model, effort FROM conversations
         WHERE user_id = ?1
           AND EXISTS (SELECT 1 FROM talk_messages m WHERE m.conversation_id = conversations.id)
         ORDER BY updated_at DESC, id DESC",
    ) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let rows: Result<Vec<serde_json::Value>, _> = stmt
        .query_map([user.id], |r| {
            Ok(serde_json::json!({
                "id": r.get::<_, i64>(0)?,
                "title": r.get::<_, String>(1)?,
                "updated_at": r.get::<_, String>(2)?,
                "summary": r.get::<_, Option<String>>(3)?,
                "via": r.get::<_, String>(4)?,
                "title_kind": r.get::<_, String>(5)?,
                "model": crate::models::still_offered(llm.as_ref(), r.get(6)?),
                "effort": r.get::<_, Option<String>>(7)?.as_deref().and_then(crate::providers::Effort::parse),
            }))
        })
        .and_then(|m| m.collect());
    match rows {
        Ok(v) => Json(v).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn models_get(user: CurrentUser, State(state): State<AppState>) -> impl IntoResponse {
    let llm = state.llm_for(user.id);
    Json(serde_json::json!({
        "default": llm.model(),
        "models": llm.catalogue(),
        "efforts": crate::providers::Effort::ALL,
        "effort_default": llm.effort(),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelPickReq {
    model: Option<String>,
    effort: Option<String>,
}

/// Null clears either half back to the user's default.
async fn conversation_model_put(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<ModelPickReq>,
) -> impl IntoResponse {
    let pick = match crate::models::parse(state.llm_for(user.id).as_ref(), req.model, req.effort) {
        Ok(pick) => pick,
        Err(field) => return unprocessable_field(field, "is not on offer"),
    };
    let conn = state.db();
    match crate::models::set_conversation_pick(&conn, user.id, id, &pick) {
        Ok(false) => conversation_not_found(),
        Ok(true) => Json(serde_json::json!({ "model": pick.model, "effort": pick.effort })).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct RenameConversationReq {
    title: String,
}

async fn conversation_rename(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<RenameConversationReq>,
) -> impl IntoResponse {
    let title = req.title.trim();
    if title.is_empty() || title.chars().count() > MAX_CONVERSATION_TITLE {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "title must be non-blank and at most 120 characters"
            })),
        )
            .into_response();
    }
    let conn = state.db();
    match conn.execute(
        "UPDATE conversations SET title = ?1, title_kind = 'user'
         WHERE id = ?2 AND user_id = ?3",
        (title, id, user.id),
    ) {
        Ok(0) => conversation_not_found(),
        Ok(_) => StatusCode::OK.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn conversation_delete(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db();
    match conn.execute(
        "DELETE FROM conversations WHERE id = ?1 AND user_id = ?2",
        (id, user.id),
    ) {
        Ok(0) => conversation_not_found(),
        Ok(_) => StatusCode::OK.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn conversation_messages(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db();
    match crate::talk::owned(&conn, user.id, id) {
        Ok(true) => {}
        Ok(false) => return conversation_not_found(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
    match crate::talk::messages_json(&conn, id) {
        Ok(v) => Json(v).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

const MAX_DISPLAY_NAME: usize = 64;
const COUNTERS: [&str; 2] = ["remaining", "elapsed"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AlertPatch {
    index: usize,
    alert: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsPatch {
    display_name: Option<String>,
    timezone: Option<String>,
    timezone_auto: Option<bool>,
    nightly_time: Option<String>,
    close_day_time: Option<String>,
    chores_times: Option<Vec<String>>,
    calls_until: Option<String>,
    morning_until: Option<String>,
    brief_time: Option<String>,
    template: Option<String>,
    show_arc_between_sessions: Option<bool>,
    counter: Option<String>,
    nightly_enabled: Option<bool>,
    checkins_enabled: Option<bool>,
    triggers_per_day: Option<i32>,
    pomodoro_enabled: Option<bool>,
    pomodoro_work_min: Option<u32>,
    pomodoro_break_min: Option<u32>,
    session_end_notify: Option<bool>,
    overrun_wakes: Option<bool>,
    show_triggers: Option<bool>,
    idle_nudge_min: Option<u32>,
    ring_for: Option<String>,
    voice_voice: Option<String>,
    voice_cue: Option<bool>,
    matrix_send: Option<bool>,
    matrix_ping: Option<bool>,
    language: Option<String>,
    #[serde(default, deserialize_with = "crate::tasks::present")]
    model: Option<Option<String>>,
    #[serde(default, deserialize_with = "crate::tasks::present")]
    effort: Option<Option<String>>,
    alerts: Option<Vec<AlertPatch>>,
    day_start: Option<String>,
    tuning: Option<crate::tuning::TuningPatch>,
}

/// A day's worth of check-ins Note may start on its own; more than this and it
/// is not a companion any more.
const MAX_TRIGGERS_PER_DAY: i32 = 20;
const POMODORO_WORK_MIN: std::ops::RangeInclusive<u32> = 5..=120;
const POMODORO_BREAK_MIN: std::ops::RangeInclusive<u32> = 1..=60;
const IDLE_NUDGE_MIN: std::ops::RangeInclusive<u32> = 0..=240;

/// `voice_link` is read by the caller, which already holds the DB guard on the
/// write path.
fn settings_body(
    state: &AppState,
    llm: &dyn crate::providers::LLMProvider,
    cfg: &crate::config::UserConfig,
    user: &CurrentUser,
    schedule: &[crate::templates::ScheduleRow],
    voice_link: Option<crate::voice::links::Link>,
) -> serde_json::Value {
    let category = user.category.as_str();
    let features = cfg.features(category);
    serde_json::json!({
        "display_name": cfg.display_name,
        "timezone": cfg.timezone,
        "timezone_auto": cfg.timezone_auto(),
        "nightly_time": cfg.nightly_time,
        "close_day_time": cfg.close_day_time(),
        "chores_times": cfg.chores_times(),
        "calls_until": cfg.calls_until(),
        "morning_until": cfg.morning_until(),
        "brief_time": cfg.brief_time(),
        "template": cfg.template,
        "show_arc_between_sessions": cfg.show_arc_between_sessions,
        "counter": cfg.counter,
        "category": category,
        "nightly_enabled": features.nightly,
        "checkins_enabled": features.checkins,
        "triggers_per_day": cfg.triggers_per_day().map_or(i64::from(crate::config::UNLIMITED_TRIGGERS), i64::from),
        "pomodoro_enabled": cfg.pomodoro_enabled(),
        "pomodoro_work_min": cfg.pomodoro_work_min(),
        "pomodoro_break_min": cfg.pomodoro_break_min(),
        "session_end_notify": cfg.session_end_notify(),
        "overrun_wakes": cfg.overrun_wakes(),
        "show_triggers": cfg.show_triggers(),
        "idle_nudge_min": cfg.idle_nudge_min(),
        "voice_enabled": state.voice.is_some(),
        "voice_link": voice_link.map(|l| serde_json::json!({ "mxid": l.mxid, "state": l.state })),
        "ring_for": cfg.ring_for(),
        "voice_voice": cfg.voice_voice.clone().unwrap_or_default(),
        "voice_cue": cfg.voice_cue.unwrap_or(true),
        "matrix_enabled": state.matrix.is_some(),
        "matrix_send": cfg.matrix_send(),
        "matrix_ping": cfg.matrix_ping(),
        "language": cfg.language(),
        "model": crate::models::still_offered(llm, cfg.model.clone()),
        "effort": cfg.effort(),
        "schedule": schedule,
        "day_start": cfg.day_start(),
        "tuning": cfg.tuning.view(),
    })
}

/// A template that no longer parses contributes no rows rather than failing the
/// request: the user needs Settings to reach the picker and choose another one.
fn schedule_rows(
    state: &AppState,
    user: &str,
    template: &str,
) -> Vec<crate::templates::ScheduleRow> {
    crate::templates::Template::load(&state.config_dir, user, template)
        .map(|t| t.rows())
        .unwrap_or_default()
}

fn invalid_field(field: &str, requirement: &str) -> axum::response::Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": format!("{field} {requirement}") })),
    )
        .into_response()
}

fn unprocessable_field(field: &str, requirement: &str) -> axum::response::Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(serde_json::json!({ "error": format!("{field} {requirement}") })),
    )
        .into_response()
}

/// The effective settings plus the two closed choice lists the client needs to
/// render them.
/// The extractor has already stamped the user; the route is how a page that
/// only reads says someone is looking at it.
async fn presence(_user: CurrentUser) -> StatusCode {
    StatusCode::NO_CONTENT
}

async fn settings_get(user: CurrentUser, State(state): State<AppState>) -> impl IntoResponse {
    let Ok(cfg) = crate::config::UserConfig::load(&state.config_dir, &user.username) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let templates = crate::templates::available(&state.config_dir, &user.username);
    let schedule = schedule_rows(&state, &user.username, &cfg.template);
    let voice_link = {
        let conn = state.db();
        crate::voice::links::get(&conn, user.id).unwrap_or(None)
    };
    let llm = state.llm_for(user.id);
    let mut body = settings_body(&state, llm.as_ref(), &cfg, &user, &schedule, voice_link);
    body["templates"] = serde_json::json!(templates);
    body["timezones"] = serde_json::json!(*ZONES);
    Json(body).into_response()
}

static ZONES: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| {
    let mut zones: Vec<String> = jiff::tz::db()
        .available()
        .map(|n| n.as_str().to_string())
        .collect();
    zones.sort_unstable();
    zones
});

/// Merges the supplied subset into the effective values and rewrites the user's
/// file, rejecting the first invalid field without touching disk. Bell toggles
/// apply to the template the request leaves selected, and land in the user's own
/// copy of it. The read, merge and write run under the DB lock: settings writes
/// are rare, and the guard is the cheapest serializer that stops two concurrent
/// PUTs from each writing a file built from the values they read before the
/// other landed.
async fn settings_put(
    user: CurrentUser,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SettingsPatch>,
) -> impl IntoResponse {
    let llm = state.llm_for(user.id);
    if let Some(voice) = req.voice_voice.as_deref().filter(|v| !v.is_empty()) {
        let lang = request_lang(&state, &user, &headers);
        if let Err(refused) = check_voice(&state, &user, voice, lang).await {
            return *refused;
        }
    }
    let templates = crate::templates::available(&state.config_dir, &user.username);
    let conn = state.db();
    let Ok(mut cfg) = crate::config::UserConfig::load(&state.config_dir, &user.username) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let old_timezone = cfg.timezone.clone();
    if let Some(name) = req.display_name {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > MAX_DISPLAY_NAME {
            return invalid_field(
                "display_name",
                &format!("must be non-blank and at most {MAX_DISPLAY_NAME} characters"),
            );
        }
        cfg.display_name = name.to_string();
    }
    if let Some(tz) = req.timezone {
        if jiff::tz::TimeZone::get(&tz).is_err() {
            return invalid_field("timezone", "is not a known IANA timezone");
        }
        cfg.timezone = tz;
    }
    if let Some(time) = req.nightly_time {
        if !crate::templates::valid_time(&time) {
            return invalid_field("nightly_time", "must be a zero-padded 24-hour HH:MM");
        }
        cfg.nightly_time = time;
    }
    if let Some(time) = req.close_day_time {
        let time = time.trim();
        if !time.is_empty() && !crate::templates::valid_time(time) {
            return invalid_field(
                "close_day_time",
                "must be a zero-padded 24-hour HH:MM, or blank for no close of day",
            );
        }
        cfg.close_day_time = Some(time.to_string());
    }
    if let Some(times) = req.chores_times {
        let mut times: Vec<String> = times.iter().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
        if times.len() > crate::config::MAX_CHORES_TIMES || !times.iter().all(|t| crate::templates::valid_time(t)) {
            return invalid_field(
                "chores_times",
                &format!("must be up to {} zero-padded 24-hour HH:MM times", crate::config::MAX_CHORES_TIMES),
            );
        }
        times.sort();
        times.dedup();
        cfg.chores_times = Some(times);
    }
    if let Some(time) = req.calls_until {
        let time = time.trim();
        if !time.is_empty() && !crate::templates::valid_time(time) {
            return invalid_field("calls_until", "must be a zero-padded 24-hour HH:MM, or blank for calls until midnight");
        }
        cfg.calls_until = Some(time.to_string());
    }
    if let Some(time) = req.morning_until {
        if !crate::templates::valid_time(&time) {
            return invalid_field("morning_until", "must be a zero-padded 24-hour HH:MM");
        }
        cfg.morning_until = Some(time);
    }
    let brief_named = req.brief_time.is_some();
    if let Some(time) = req.brief_time {
        let time = time.trim();
        if !time.is_empty() && !crate::templates::valid_time(time) {
            return invalid_field("brief_time", "must be a zero-padded 24-hour HH:MM, or blank for no morning brief");
        }
        cfg.brief_time = Some(time.to_string());
    }
    if let Some(template) = req.template {
        if !templates.contains(&template) {
            return invalid_field("template", "is not one of the available templates");
        }
        cfg.template = template;
    }
    if let Some(show) = req.show_arc_between_sessions {
        cfg.show_arc_between_sessions = show;
    }
    if let Some(counter) = req.counter {
        if !COUNTERS.contains(&counter.as_str()) {
            return invalid_field("counter", "must be remaining or elapsed");
        }
        cfg.counter = counter;
    }
    if let Some(on) = req.nightly_enabled {
        cfg.nightly_enabled = Some(on);
    }
    if let Some(on) = req.checkins_enabled {
        cfg.checkins_enabled = Some(on);
    }
    if let Some(n) = req.triggers_per_day {
        if n != crate::config::UNLIMITED_TRIGGERS && !(0..=MAX_TRIGGERS_PER_DAY).contains(&n) {
            return invalid_field(
                "triggers_per_day",
                &format!("must be 0 to {MAX_TRIGGERS_PER_DAY}"),
            );
        }
        cfg.triggers_per_day = Some(n);
    }
    if let Some(on) = req.timezone_auto {
        cfg.timezone_auto = Some(on);
    }
    if let Some(on) = req.pomodoro_enabled {
        cfg.pomodoro_enabled = Some(on);
    }
    if let Some(on) = req.session_end_notify {
        cfg.session_end_notify = Some(on);
    }
    if let Some(on) = req.show_triggers {
        cfg.show_triggers = Some(on);
    }
    if let Some(on) = req.overrun_wakes {
        cfg.overrun_wakes = Some(on);
    }
    if let Some(n) = req.pomodoro_work_min {
        if !POMODORO_WORK_MIN.contains(&n) {
            return invalid_field(
                "pomodoro_work_min",
                &format!("must be {} to {}", POMODORO_WORK_MIN.start(), POMODORO_WORK_MIN.end()),
            );
        }
        cfg.pomodoro_work_min = Some(n);
    }
    if let Some(n) = req.pomodoro_break_min {
        if !POMODORO_BREAK_MIN.contains(&n) {
            return invalid_field(
                "pomodoro_break_min",
                &format!("must be {} to {}", POMODORO_BREAK_MIN.start(), POMODORO_BREAK_MIN.end()),
            );
        }
        cfg.pomodoro_break_min = Some(n);
    }
    if let Some(n) = req.idle_nudge_min {
        if !IDLE_NUDGE_MIN.contains(&n) {
            return invalid_field(
                "idle_nudge_min",
                &format!("must be {} to {}", IDLE_NUDGE_MIN.start(), IDLE_NUDGE_MIN.end()),
            );
        }
        cfg.idle_nudge_min = Some(n);
    }
    if let Some(ring_for) = req.ring_for {
        if !crate::config::RING_FOR.contains(&ring_for.as_str()) {
            return invalid_field("ring_for", "must be allowed or never");
        }
        cfg.ring_for = Some(ring_for);
    }
    if let Some(language) = req.language.as_deref().filter(|l| *l != cfg.language()) {
        if req.voice_voice.is_none() && crate::text::LANGUAGES.contains(&language) {
            cfg.voice_voice = None;
        }
    }
    if let Some(voice) = req.voice_voice {
        cfg.voice_voice = (!voice.is_empty()).then_some(voice);
    }
    if let Some(cue) = req.voice_cue {
        cfg.voice_cue = Some(cue);
    }
    if let Some(on) = req.matrix_send {
        cfg.matrix_send = Some(on);
    }
    if let Some(on) = req.matrix_ping {
        cfg.matrix_ping = Some(on);
    }
    if let Some(language) = req.language {
        if !crate::text::LANGUAGES.contains(&language.as_str()) {
            return invalid_field("language", "must be blank, en or ja");
        }
        cfg.language = (!language.is_empty()).then_some(language);
    }
    if let Some(model) = req.model {
        if crate::models::parse(llm.as_ref(), model.clone(), None).is_err() {
            return invalid_field("model", "is not on offer");
        }
        cfg.model = model;
    }
    if let Some(effort) = req.effort {
        if effort.as_deref().is_some_and(|e| crate::providers::Effort::parse(e).is_none()) {
            return invalid_field("effort", "must be off, low, medium or high");
        }
        cfg.effort = effort;
    }
    if let Some(time) = req.day_start {
        let time = time.trim();
        if !time.is_empty() && !crate::templates::valid_time(time) {
            return invalid_field("day_start", "must be a zero-padded 24-hour HH:MM, or blank for no day-laying");
        }
        cfg.day_start = Some(time.to_string());
    }
    if let Some(patch) = req.tuning {
        if let Err((field, requirement)) = cfg.tuning.apply(patch) {
            return invalid_field(&format!("tuning.{field}"), &requirement);
        }
    }
    if !cfg.brief_time().is_empty() && cfg.brief_time() < cfg.day_end() {
        return if brief_named {
            invalid_field("brief_time", &format!("must not be earlier than the day's end, {}", cfg.day_end()))
        } else {
            invalid_field("tuning.day_end", &format!("must not be later than the morning brief, {}", cfg.brief_time()))
        };
    }
    if let Some(alerts) = req.alerts {
        let changes: Vec<(usize, bool)> = alerts.iter().map(|a| (a.index, a.alert)).collect();
        if let Err(e) =
            crate::templates::set_alerts(&state.config_dir, &user.username, &cfg.template, &changes)
        {
            return invalid_field("alerts", &e.to_string());
        }
    }
    let schedule = schedule_rows(&state, &user.username, &cfg.template);
    let saved = (|| -> anyhow::Result<()> {
        let tx = conn.unchecked_transaction()?;
        if cfg.timezone != old_timezone {
            crate::zone::rezone(
                &tx,
                &state.config_dir,
                &user.username,
                user.id,
                &old_timezone,
                &cfg.timezone,
                jiff::Timestamp::now(),
            )?;
        }
        cfg.save(&state.config_dir, &user.username)?;
        tx.commit()?;
        Ok(())
    })();
    match saved {
        Ok(()) => {
            if cfg.timezone != old_timezone {
                state.hub.broadcast_changed(user.id);
            }
            let voice_link = crate::voice::links::get(&conn, user.id).unwrap_or(None);
            Json(settings_body(&state, llm.as_ref(), &cfg, &user, &schedule, voice_link)).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn valid_mxid(mxid: &str) -> bool {
    let Some(rest) = mxid.strip_prefix('@') else { return false };
    let Some((local, server)) = rest.split_once(':') else { return false };
    !local.is_empty()
        && !server.is_empty()
        && mxid.len() <= 255
        && !mxid.chars().any(|c| c.is_whitespace() || c.is_control())
}

#[derive(Deserialize)]
struct VoiceLinkReq {
    mxid: String,
}

/// Starts or restarts the link and has the voice service invite the account
/// to a fresh DM; the link turns `linked` when the invite is accepted.
async fn voice_link(
    user: CurrentUser,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<VoiceLinkReq>,
) -> impl IntoResponse {
    let lang = request_lang(&state, &user, &headers);
    let Some(voice) = state.voice.clone() else { return calls_not_set_up(lang) };
    let mxid = req.mxid.trim().to_string();
    if !valid_mxid(&mxid) {
        return invalid_field("mxid", "must look like @name:server");
    }
    let link_id = {
        let conn = state.db();
        match crate::voice::links::begin(&conn, user.id, &mxid, jiff::Timestamp::now()) {
            Ok(id) => id,
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    };
    match voice.open_dm(link_id, &mxid).await {
        Ok(room_id) => {
            let conn = state.db();
            match crate::voice::links::set_room(&conn, link_id, &room_id) {
                Ok(true) => {}
                Ok(false) => {
                    return (
                        StatusCode::CONFLICT,
                        Json(serde_json::json!({ "error": "the link was removed" })),
                    )
                        .into_response();
                }
                Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
            Json(serde_json::json!({ "mxid": mxid, "state": "invited", "room_id": room_id }))
                .into_response()
        }
        Err(refusal) => {
            let conn = state.db();
            let _ = crate::voice::links::forget_unsent(&conn, link_id);
            let _ = crate::log::record(&conn, Some(user.id), "voice_link_error", &refusal.to_string());
            voice_unavailable(lang)
        }
    }
}

async fn voice_unlink(user: CurrentUser, State(state): State<AppState>) -> impl IntoResponse {
    let conn = state.db();
    match crate::voice::links::remove(&conn, user.id) {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn voice_unavailable(lang: Lang) -> axum::response::Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({ "error": text::err_call_service_unreachable(lang) })),
    )
        .into_response()
}

fn calls_not_set_up(lang: Lang) -> axum::response::Response {
    (StatusCode::CONFLICT, Json(serde_json::json!({ "error": text::err_calls_not_set_up(lang) })))
        .into_response()
}

fn accept_language(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok())
}

fn request_lang(state: &AppState, user: &CurrentUser, headers: &HeaderMap) -> Lang {
    Lang::for_request(&state.config_dir, &user.username, accept_language(headers))
}


/// A voice side that cannot be reached is 503; one that refused says why, and
/// the refusal is logged. A bad request is reported as `field` failing `requirement`.
fn voice_refused(
    state: &AppState,
    user: &CurrentUser,
    lang: Lang,
    (field, requirement): (&str, &str),
    refusal: &note_voice_proto::Refusal,
) -> axum::response::Response {
    use note_voice_proto::RefusalCode;
    if matches!(refusal.code, RefusalCode::LinkDown | RefusalCode::Timeout) {
        return voice_unavailable(lang);
    }
    let _ = crate::log::record(&state.db(), Some(user.id), "voice_refused", &refusal.to_string());
    match refusal.code {
        RefusalCode::BadRequest => invalid_field(field, requirement),
        _ => (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": refusal.message }))).into_response(),
    }
}

const NO_VOICES: (&str, &str) = ("language", "has no voices");

/// `Err` holds the response that refuses `voice`: not one the voice side offers, or no voice side to ask.
async fn check_voice(state: &AppState, user: &CurrentUser, voice: &str, lang: Lang) -> Result<(), Box<axum::response::Response>> {
    let Some(calls) = state.voice.clone() else { return Err(Box::new(calls_not_set_up(lang))) };
    let voices = calls.voices(lang.code()).await.map_err(|r| Box::new(voice_refused(state, user, lang, NO_VOICES, &r)))?;
    if voices.iter().any(|v| v.id == voice) {
        Ok(())
    } else {
        Err(Box::new(invalid_field("voice_voice", "is not one of the available voices")))
    }
}

async fn voice_voices(user: CurrentUser, State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let lang = request_lang(&state, &user, &headers);
    let Some(voice) = state.voice.clone() else { return calls_not_set_up(lang) };
    match voice.voices(lang.code()).await {
        Ok(voices) => {
            let voices: Vec<_> = voices
                .into_iter()
                .map(|v| {
                    let mut voice = serde_json::json!({ "id": v.id, "label": v.label, "backend": v.backend, "slow": v.slow });
                    if let Some(credit) = v.credit {
                        voice["credit"] = credit.into();
                    }
                    voice
                })
                .collect();
            Json(serde_json::json!({ "voices": voices })).into_response()
        }
        Err(refusal) => voice_refused(&state, &user, lang, NO_VOICES, &refusal),
    }
}

/// The user's own calling clients and the input gain each starts from.
async fn voice_mics(user: CurrentUser, State(state): State<AppState>) -> axum::response::Response {
    match crate::voice::mics::list(&state.db(), user.id) {
        Ok(mics) => Json(serde_json::json!({ "mics": mics })).into_response(),
        Err(e) => {
            eprintln!("voice: listing microphones failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// Sets the gain of one of the user's own clients; a live call on it takes the change at once.
async fn voice_mic_put(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(client): Path<String>,
    Json(patch): Json<crate::voice::mics::MicPatch>,
) -> axum::response::Response {
    use crate::voice::mics::{set, PatchError};
    let saved = set(&state.db(), user.id, &client, patch, jiff::Timestamp::now());
    match saved {
        Ok(Ok(row)) => {
            if let Some(voice) = &state.voice {
                let mic = note_voice_proto::MicGain { gain_db: row.gain_db, auto: row.auto };
                voice.mic_changed(user.id, &row.client, mic);
            }
            Json(row).into_response()
        }
        Ok(Err(PatchError::UnknownClient)) => {
            (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "no such microphone" }))).into_response()
        }
        Ok(Err(PatchError::GainOutOfRange)) => invalid_field("gain_db", "must be 0 to 24"),
        Err(e) => {
            eprintln!("voice: saving a microphone failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[derive(Deserialize)]
struct PreviewQuery {
    voice: String,
}

async fn voice_preview(
    user: CurrentUser,
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<PreviewQuery>,
) -> impl IntoResponse {
    let lang = request_lang(&state, &user, &headers);
    let Some(voice) = state.voice.clone() else { return calls_not_set_up(lang) };
    match voice.preview(lang.code(), &q.voice).await {
        Ok(wav) => (
            [(header::CONTENT_TYPE, "audio/wav"), (header::CACHE_CONTROL, "private, max-age=86400")],
            wav,
        )
            .into_response(),
        Err(refusal) => voice_refused(&state, &user, lang, ("voice", "is not one of the available voices"), &refusal),
    }
}

/// Rings the linked phone now, whatever the gate on calls would say.
async fn voice_test(user: CurrentUser, State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let lang = request_lang(&state, &user, &headers);
    let conflict = |msg: String| {
        (StatusCode::CONFLICT, Json(serde_json::json!({ "error": msg }))).into_response()
    };
    let Some(voice) = state.voice.clone() else {
        return conflict(text::err_calls_not_set_up(lang));
    };
    let link = {
        let conn = state.db();
        crate::voice::links::ringable(&conn, user.id).unwrap_or(None)
    };
    let Some(link) = link else { return conflict(text::err_link_matrix_first(lang)) };
    if !voice.is_up() {
        return conflict(text::err_call_service_disconnected(lang));
    }
    let msg = crate::channels::OutboundMessage {
        title: text::test_call_title(lang),
        reason: None,
        brief: None,
        body: text::test_call_body(lang),
        urgency: crate::channels::Urgency::High,
        checkin: false,
        event_id: None,
        conversation_id: None,
        actions: Vec::new(),
        wait: None,
        shown_in_app: false,
    };
    match voice.start_call(user.id, &link, &msg, jiff::Timestamp::now()) {
        Ok(call_id) => {
            (StatusCode::ACCEPTED, Json(serde_json::json!({ "call_id": call_id }))).into_response()
        }
        Err(e) if e.is::<crate::voice::RingBusy>() => conflict(text::err_already_ringing(lang)),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Runs the delivery ladder the way a fired event does, so the reply names the
/// channel that would actually reach the user right now.
async fn notify_test(user: CurrentUser, State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let lang = request_lang(&state, &user, &headers);
    let msg = crate::channels::OutboundMessage {
        title: "Note".into(),
        reason: None,
        brief: None,
        body: text::test_notification(lang),
        urgency: crate::channels::Urgency::Normal,
        checkin: false,
        event_id: None,
        conversation_id: None,
        actions: Vec::new(),
        wait: None,
        shown_in_app: false,
    };
    let db = state.db.clone();
    let ladder = state.channels.clone();
    let via = tokio::task::spawn_blocking(move || {
        crate::channels::deliver_via(&db, &ladder, user.id, &user.username, &msg)
    })
    .await;
    match via {
        Ok(Some(name)) => Json(serde_json::json!({ "via": name })).into_response(),
        Ok(None) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "error": text::err_no_channel(lang) })),
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AboutPut {
    content: String,
}

fn about_body(state: &AppState, user: &str) -> axum::response::Response {
    Json(serde_json::json!({ "content": crate::prompts::about(&state.config_dir, user).unwrap_or_default() }))
        .into_response()
}

async fn about_get(user: CurrentUser, State(state): State<AppState>) -> impl IntoResponse {
    about_body(&state, &user.username)
}

/// Blank content clears it.
async fn about_put(
    user: CurrentUser,
    State(state): State<AppState>,
    Json(req): Json<AboutPut>,
) -> impl IntoResponse {
    let max = crate::prompts::MAX_ABOUT_BYTES;
    if req.content.len() > max {
        return invalid_field("content", &format!("must be at most {max} bytes"));
    }
    match crate::prompts::save_about(&state.config_dir, &user.username, &req.content) {
        Ok(()) => about_body(&state, &user.username),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct DebugPromptQuery {
    kind: String,
}

/// The system prompt and tool names a session of `kind` would start with now.
async fn debug_prompt(
    user: CurrentUser,
    State(state): State<AppState>,
    Query(q): Query<DebugPromptQuery>,
) -> impl IntoResponse {
    use crate::tools::SessionKind as K;
    let kind = match q.kind.as_str() {
        "talk" => K::Talk,
        "trigger" => K::Trigger,
        "nightly" => K::Nightly,
        "call" => K::Call,
        _ => return invalid_field("kind", "must be talk, trigger, nightly or call"),
    };
    let built = tokio::task::spawn_blocking(move || {
        let llm = state.llm_for(user.id);
        let deps = crate::agent::SessionDeps {
            db: &state.db,
            config_dir: &state.config_dir,
            data_dir: &state.data_dir,
            llm: llm.as_ref(),
            embeddings: None,
            search: state.search.as_deref(),
            task_scope: None,
            inbox_source: None,
            memory_source: None,
            token_id: None,
            thread_note: None,
            share: None,
            caller: None,
            conversation_id: None,
        };
        let prompt = crate::agent::system_prompt(&deps, user.id, &user.username, kind, jiff::Timestamp::now())?;
        let mut tools: Vec<&str> = crate::tools::registry(kind).to_vec();
        if state.search.is_none() {
            tools.retain(|t| *t != "web_search");
        }
        anyhow::Ok(serde_json::json!({ "prompt": prompt, "tools": tools }))
    })
    .await;
    match built {
        Ok(Ok(v)) => Json(v).into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Every field arrives as a string so that a blank value means "absent" for all
/// three alike; `limit` is parsed in the handler to keep that symmetry.
#[derive(Deserialize)]
struct MemoryQuery {
    category: Option<String>,
    q: Option<String>,
    limit: Option<String>,
}

const MEMORY_LIMIT_DEFAULT: usize = 100;
const MEMORY_LIMIT_MAX: usize = 200;

fn blank_as_none(s: Option<&String>) -> Option<&str> {
    s.map(|s| s.trim()).filter(|s| !s.is_empty())
}

fn memory_error(message: &str) -> axum::response::Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": message })),
    )
        .into_response()
}

/// Browses the user's live facts, newest first; a non-blank `q` switches to
/// lexical search instead (no embedding is computed for a browse request, so
/// the vector arm stays out of it) and the category filter no longer applies.
async fn memory_list(
    user: CurrentUser,
    State(state): State<AppState>,
    Query(q): Query<MemoryQuery>,
) -> impl IntoResponse {
    let limit = match blank_as_none(q.limit.as_ref()) {
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) => n,
            Err(_) => return memory_error("limit must be a number"),
        },
        None => MEMORY_LIMIT_DEFAULT,
    }
    .clamp(1, MEMORY_LIMIT_MAX);
    let category = blank_as_none(q.category.as_ref());
    if category.is_some_and(|c| !crate::memory::CATEGORIES.contains(&c)) {
        return memory_error("unknown category");
    }
    let conn = state.db();
    let hits = match blank_as_none(q.q.as_ref()) {
        Some(search) => crate::memory::query(&conn, &user.username, search, limit as i64, None),
        None => crate::memory::list(&conn, &user.username, category, limit),
    };
    match hits {
        Ok(items) => Json(serde_json::json!({ "items": items })).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// A fact of another user is indistinguishable from one that does not exist:
/// the id is only ever looked up under the caller's own memory root.
/// What wrote this fact on the user's behalf — an inbox item —
/// empty for one the user's own sessions wrote.
fn memory_sources(state: &AppState, user_id: i64, memory_id: &str) -> Vec<String> {
    let conn = state.db();
    let Ok(mut stmt) = conn.prepare(
        "SELECT source_id FROM memory_sources WHERE user_id = ?1 AND memory_id = ?2
         ORDER BY source_id",
    ) else {
        return Vec::new();
    };
    stmt.query_map((user_id, memory_id), |r| r.get(0))
        .and_then(|rows| rows.collect::<rusqlite::Result<Vec<String>>>())
        .unwrap_or_default()
}

async fn memory_read(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if !crate::memory::valid_id(&id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    match crate::memory::read(&state.data_dir, &user.username, &id) {
        Ok(Some(f)) => Json(serde_json::json!({
            "id": f.id,
            "category": f.category,
            "summary": f.summary,
            "body": f.body,
            "supersedes": f.supersedes,
            "created": f.created,
            "archived": f.archived,
            "source": f.source,
            "sources": memory_sources(&state, user.id, &id),
        }))
        .into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryEdit {
    summary: Option<String>,
    body: Option<String>,
}

/// Rewrites a live fact in place, the way the model's own update does; the
/// vector is embedded before the lock is taken, and a failed embedding leaves
/// the fact without one for the backfill rather than with the old meaning.
async fn memory_edit(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<MemoryEdit>,
) -> impl IntoResponse {
    if !crate::memory::valid_id(&id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let max = crate::tools::memory_ops::MAX_SUMMARY;
    if req.summary.as_ref().is_some_and(|s| s.trim().is_empty() || s.len() > max) {
        return invalid_field("summary", &format!("must be 1 to {max} bytes"));
    }
    if req.body.as_ref().is_some_and(|b| b.len() > crate::tools::MAX_TEXT_BYTES) {
        return invalid_field("body", &format!("must be at most {} bytes", crate::tools::MAX_TEXT_BYTES));
    }
    let result = tokio::task::spawn_blocking(move || {
        let current = match crate::memory::read(&state.data_dir, &user.username, &id)? {
            Some(f) if f.category != crate::memory::NOTE => f,
            _ => return Ok(None),
        };
        if current.archived {
            return Err(crate::memory::WriteError::Archived(id));
        }
        let summary = req.summary.unwrap_or(current.summary);
        let body = req.body.unwrap_or(current.body);
        let text = crate::memory::embed_text(&summary, &body);
        let vector = state.embeddings.as_ref().and_then(|e| match e.embed(&[&text]) {
            Ok(mut v) => v.pop(),
            Err(err) => {
                let _ = crate::log::record(&state.db(), Some(user.id), "memory_embed_error", &format!("edit: {err}"));
                None
            }
        });
        let conn = state.db();
        crate::memory::update(&conn, &state.data_dir, &user.username, &id, &summary, &body, vector.as_deref())?;
        Ok(crate::memory::read(&state.data_dir, &user.username, &id)?)
    })
    .await;
    match result {
        Ok(Ok(Some(f))) => Json(serde_json::json!({
            "id": f.id,
            "category": f.category,
            "summary": f.summary,
            "body": f.body,
            "created": f.created,
        }))
        .into_response(),
        Ok(Ok(None)) => StatusCode::NOT_FOUND.into_response(),
        Ok(Err(crate::memory::WriteError::Archived(_))) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "an archived memory cannot be edited" })),
        )
            .into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Forgets a live fact and the versions it replaced, with what recorded where
/// they came from.
async fn memory_forget(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if !crate::memory::valid_id(&id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let conn = state.db();
    let gone = crate::memory::forget(&conn, &state.data_dir, &user.username, &id).and_then(|gone| {
        for mid in gone.iter().flatten() {
            conn.execute(
                "DELETE FROM memory_sources WHERE user_id = ?1 AND memory_id = ?2",
                (user.id, mid),
            )?;
        }
        Ok(gone)
    });
    match gone {
        Ok(Some(_)) => StatusCode::NO_CONTENT.into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct PlanQuery {
    date: Option<String>,
    /// Adds the day's calendar occurrences beside the events, so a client can
    /// draw both from one call.
    calendar: Option<String>,
}

/// Generates the plan for `date` (default: today in the user's configured
/// timezone) if it does not exist yet, then returns its events.
async fn plan_today(
    user: CurrentUser,
    State(state): State<AppState>,
    Query(q): Query<PlanQuery>,
) -> impl IntoResponse {
    let Ok(ucfg) = crate::config::UserConfig::load(&state.config_dir, &user.username) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let date = match q.date {
        Some(d) => match d.parse::<jiff::civil::Date>() {
            Ok(d) if within_a_year(d) => d,
            _ => return StatusCode::BAD_REQUEST.into_response(),
        },
        None => match jiff::tz::TimeZone::get(&ucfg.timezone) {
            Ok(_) => ucfg.today(jiff::Timestamp::now()),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
    };
    let Ok(tmpl) = crate::templates::Template::load(&state.config_dir, &user.username, &ucfg.template) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let conn = state.db();
    if crate::plan::generate(&conn, user.id, &tmpl, date).is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let Ok(evs) = crate::plan::events_for(&conn, user.id, date) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if !truthy(q.calendar.as_deref()) {
        return Json(evs).into_response();
    }
    match crate::calendar::occurrences(&conn, user.id, date) {
        Ok(occurrences) => {
            Json(serde_json::json!({ "events": evs, "calendar": occurrences })).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// A query flag a client sets by presence: `?calendar`, `?calendar=1` and
/// `?calendar=true` all mean yes, an explicit `0` or `false` means no.
fn truthy(value: Option<&str>) -> bool {
    matches!(value, Some("" | "1" | "true" | "yes"))
}

const MAX_RANGE_DAYS: i32 = 14;

/// Day routes generate and store plans, so they answer only for a year either side of today.
fn within_a_year(date: jiff::civil::Date) -> bool {
    let today = jiff::Timestamp::now().to_zoned(jiff::tz::TimeZone::UTC).date();
    let year = jiff::Span::new().years(1);
    matches!((today.checked_sub(year), today.checked_add(year)), (Ok(first), Ok(last)) if (first..=last).contains(&date))
}

/// The user's timezone and template, the two things every day-shaped read needs.
fn day_context(
    state: &AppState,
    username: &str,
) -> Result<(jiff::tz::TimeZone, crate::templates::Template), StatusCode> {
    let ucfg = crate::config::UserConfig::load(&state.config_dir, username)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let tz = crate::zone::named(&ucfg.timezone);
    let tmpl = crate::templates::Template::load(&state.config_dir, username, &ucfg.template)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok((tz, tmpl))
}

/// One work day, whole: its plan, its calendar, the free time left in it, and
/// — for today and the days behind it — what has already happened. `today`
/// names the user's current work day, which runs past midnight to `day_end`.
async fn day_view(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(date): Path<String>,
) -> impl IntoResponse {
    let clock = crate::zone::Clock::load(&state.config_dir, &user.username);
    let now = jiff::Timestamp::now();
    let today = clock.today(now);
    let date = if date == "today" { Some(today) } else { date.parse::<jiff::civil::Date>().ok() };
    let Some(date) = date.filter(|d| within_a_year(*d)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let (tz, tmpl) = match day_context(&state, &user.username) {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    let conn = state.db();
    if crate::plan::generate(&conn, user.id, &tmpl, date).is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let (Ok(events), Ok(own_calendar), Ok(occurrences), Ok(items)) = (
        crate::day::work_day_events(&conn, user.id, &clock, date),
        crate::calendar::occurrences(&conn, user.id, date),
        crate::day::work_day_calendar(&conn, user.id, &clock, date),
        crate::tools::day_ops::items(&conn, &state.config_dir, &user.username, user.id, date),
    ) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let free: Vec<serde_json::Value> = crate::calendar::free_windows(&own_calendar)
        .iter()
        .map(|w| serde_json::json!({ "start": w.start_wall(), "end": w.end_wall() }))
        .collect();
    let quiet_now = if today == date {
        match crate::calendar::quiet_window(&conn, user.id, &tz, now) {
            Ok(w) => w.map(|w| w.end),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    } else {
        None
    };
    let history = if date > today {
        Vec::new()
    } else {
        match crate::day::history(&conn, user.id, &clock, date, now) {
            Ok(h) => h,
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    };
    let Ok(brief) = crate::brief::for_date(&conn, user.id, &date.to_string()) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    Json(serde_json::json!({
        "date": date.to_string(),
        "today": today.to_string(),
        "day_end": clock.day_end,
        "items": items,
        "events": events,
        "calendar": occurrences,
        "free": free,
        "quiet_now": quiet_now,
        "history": history,
        "brief": brief,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct RangeQuery {
    from: String,
    to: String,
}

/// The plans that already exist across a span of days; a day with no plan is
/// left out rather than generated, so reading a week never invents one.
async fn plan_range(
    user: CurrentUser,
    State(state): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> impl IntoResponse {
    let (Ok(from), Ok(to)) =
        (q.from.parse::<jiff::civil::Date>(), q.to.parse::<jiff::civil::Date>())
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let span = (to - from).get_days();
    if !(0..MAX_RANGE_DAYS).contains(&span) || !within_a_year(from) || !within_a_year(to) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let conn = state.db();
    let mut days = serde_json::Map::new();
    let mut date = from;
    while date <= to {
        match crate::plan::exists(&conn, user.id, date) {
            Ok(true) => match crate::plan::events_for(&conn, user.id, date) {
                Ok(evs) => {
                    days.insert(date.to_string(), serde_json::to_value(evs).unwrap_or_default());
                }
                Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            },
            Ok(false) => {}
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
        let Ok(next) = date.tomorrow() else { break };
        date = next;
    }
    Json(serde_json::json!({ "days": days })).into_response()
}

/// Moves what is left of a day to tomorrow: the close-the-day ritual's own
/// button, and the route the `plan_carry` tool answers to.
async fn plan_carry(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(date): Path<String>,
) -> impl IntoResponse {
    let Ok(date) = date.parse::<jiff::civil::Date>() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let (tz, _) = match day_context(&state, &user.username) {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    let now = jiff::Timestamp::now();
    if date < crate::zone::work_date(&tz, now, crate::zone::Clock::load(&state.config_dir, &user.username).day_end.as_str()) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": "a day that is over cannot be carried" })),
        )
            .into_response();
    }
    let conn = state.db();
    match crate::plan::carry(&conn, &state.config_dir, &user.username, user.id, date, now) {
        Ok(carried) => Json(serde_json::json!({ "moved": carried.moved() })).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct DebriefQuery {
    date: Option<String>,
}

/// Reads the stored debrief for `date` (default: today in the user's
/// configured timezone); the nightly job is the only writer.
async fn debrief(
    user: CurrentUser,
    State(state): State<AppState>,
    Query(q): Query<DebriefQuery>,
) -> impl IntoResponse {
    let date = if let Some(d) = q.date { match d.parse::<jiff::civil::Date>() {
        Ok(d) => d.to_string(),
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    } } else {
        let Ok(ucfg) = crate::config::UserConfig::load(&state.config_dir, &user.username) else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        if jiff::tz::TimeZone::get(&ucfg.timezone).is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        ucfg.today(jiff::Timestamp::now()).to_string()
    };
    let conn = state.db();
    let row = conn
        .query_row(
            "SELECT date, content FROM debriefs WHERE user_id = ?1 AND date = ?2",
            (user.id, &date),
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional();
    match row {
        Ok(Some((date, content))) => {
            Json(serde_json::json!({ "date": date, "content": content })).into_response()
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct ShiftReq {
    minutes: i64,
}

async fn event_shift(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<ShiftReq>,
) -> impl IntoResponse {
    let conn = state.db();
    match crate::plan::shift(&conn, user.id, id, req.minutes) {
        Ok(Some(())) => StatusCode::OK.into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(crate::plan::ShiftError::OutOfWindow { .. }) => StatusCode::BAD_REQUEST.into_response(),
        Err(crate::plan::ShiftError::Decided { .. }) => StatusCode::CONFLICT.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct SnoozeReq {
    minutes: i64,
}

/// The range is checked here so a bad `minutes` is a 400 while a failure inside
/// `plan::snooze` — which rejects the same range as defense in depth — stays a
/// 500; a settled `done`/`dropped` event is a 409, as on the shift route.
async fn event_snooze(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<SnoozeReq>,
) -> impl IntoResponse {
    if !(1..=24 * 60).contains(&req.minutes) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let conn = state.db();
    match crate::plan::snooze(&conn, user.id, id, req.minutes) {
        Ok(Some(())) => StatusCode::OK.into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(crate::plan::ShiftError::Decided { .. }) => StatusCode::CONFLICT.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn event_done(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    event_set(&state, &user, id, "done")
}

async fn event_drop(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    event_set(&state, &user, id, "dropped")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionPress {
    key: String,
}

/// A notification's button, pressed. The key it carries is the credential, so
/// a service worker can press it with no session behind it.
async fn action_press(State(state): State<AppState>, headers: HeaderMap, Json(req): Json<ActionPress>) -> impl IntoResponse {
    let now = jiff::Timestamp::now();
    if !state.action_limiter.try_attempt(&crate::net::client_key(&headers), now) {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    if !crate::actions::is_push_key(&req.key) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let conn = state.db();
    let Ok(Some((user_id, data))) = crate::actions::take(&conn, &req.key, None, now) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(username) = conn.query_row("SELECT username FROM users WHERE id = ?1", [user_id], |r| r.get::<_, String>(0))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let done = crate::actions::perform(&conn, &state.config_dir, user_id, &username, &data, now);
    drop(conn);
    use crate::actions::Refused;
    match done {
        Ok(_) => {
            state.hub.broadcast_changed(user_id);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(Refused::Unknown | Refused::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(Refused::Settled) => StatusCode::CONFLICT.into_response(),
        Err(Refused::Invalid(m)) => {
            (StatusCode::UNPROCESSABLE_ENTITY, Json(serde_json::json!({ "error": m }))).into_response()
        }
        Err(Refused::Internal(_)) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// What stands against the user now, for the app's banner.
async fn outages_get(user: CurrentUser, State(state): State<AppState>) -> impl IntoResponse {
    let capped = daily_cap_reached(&state, user.id);
    let conn = state.db();
    match crate::outage::standing(&conn, user.id, capped, jiff::Timestamp::now()) {
        Ok(list) => {
            let list: Vec<serde_json::Value> =
                list.into_iter().map(|(o, since)| serde_json::json!({ "code": o.code(), "since": since })).collect();
            Json(serde_json::json!({ "outages": list })).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AlertReq {
    alert: bool,
}

async fn event_alert(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<AlertReq>,
) -> impl IntoResponse {
    let conn = state.db();
    match crate::plan::set_alert(&conn, user.id, id, req.alert) {
        Ok(Some(())) => StatusCode::OK.into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(crate::plan::AlertRefused::Block) => StatusCode::CONFLICT.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn event_move_tomorrow(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let Ok(ucfg) = crate::config::UserConfig::load(&state.config_dir, &user.username) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Ok(tmpl) = crate::templates::Template::load(&state.config_dir, &user.username, &ucfg.template) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let conn = state.db();
    match crate::plan::move_to_tomorrow(&conn, user.id, id, &tmpl) {
        Ok(Some((event_id, date))) => {
            Json(serde_json::json!({ "event_id": event_id, "date": date.to_string() })).into_response()
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(crate::plan::ShiftError::Decided { .. }) => StatusCode::CONFLICT.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewWorkSession {
    #[serde(default)]
    task_id: Option<i64>,
    #[serde(default)]
    leaf_id: Option<i64>,
    #[serde(default)]
    event_id: Option<i64>,
    title: String,
    #[serde(default)]
    planned_min: Option<i64>,
    #[serde(default)]
    notes: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EndWorkSession {
    outcome: String,
    #[serde(default)]
    discard: bool,
}

/// Opens a work session, stopping whatever was still running. The server lays
/// the first progress check itself, so accountability starts with the session
/// rather than with the agent's next turn.
async fn work_session_start(
    user: CurrentUser,
    State(state): State<AppState>,
    Json(req): Json<NewWorkSession>,
) -> impl IntoResponse {
    let conn = state.db();
    let started = crate::work::start(
        &conn,
        &state.config_dir,
        user.id,
        &user.username,
        crate::work::NewSession {
            task_id: req.task_id,
            leaf_id: req.leaf_id,
            event_id: req.event_id,
            title: req.title,
            planned_min: req.planned_min,
            notes: req.notes,
        },
        jiff::Timestamp::now(),
    );
    drop(conn);
    match started {
        Ok(session) => {
            state.hub.broadcast_changed(user.id);
            Json(session).into_response()
        }
        Err(crate::work::StartError::Invalid(m)) => {
            (StatusCode::UNPROCESSABLE_ENTITY, Json(serde_json::json!({ "error": m })))
                .into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Closes the session and takes its waiting checks with it. Ending one that is
/// already over is success: the client says stop once, whatever it lost track of.
async fn work_session_end(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<EndWorkSession>,
) -> impl IntoResponse {
    if req.outcome != "done" && req.outcome != "stopped" {
        return unprocessable_field("outcome", "must be done or stopped");
    }
    let conn = state.db();
    let now = jiff::Timestamp::now();
    if req.discard {
        match crate::work::discard(&conn, user.id, id, now) {
            Ok(true) => {
                drop(conn);
                state.hub.broadcast_changed(user.id);
                return Json(serde_json::json!({ "ended": id })).into_response();
            }
            Ok(false) => {}
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    }
    let ended = crate::work::end(
        &conn,
        &state.config_dir,
        user.id,
        &user.username,
        Some(id),
        &req.outcome,
        now,
    );
    drop(conn);
    match ended {
        Ok(ended) => {
            state.hub.broadcast_changed(user.id);
            Json(serde_json::json!({ "ended": ended })).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The four ways a client moves the session the server holds. Each answers with
/// the whole session, so the face repaints from one reply, and a stale id is a
/// 404 rather than a silent write to whatever is running now.
fn session_reply<E>(
    moved: Result<Option<crate::work::Session>, E>,
) -> axum::response::Response {
    match moved {
        Ok(Some(session)) => Json(session).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// `session_reply`, telling the user's other clients the Now state moved.
fn session_moved<E>(
    state: &AppState,
    user_id: i64,
    moved: Result<Option<crate::work::Session>, E>,
) -> axum::response::Response {
    if matches!(moved, Ok(Some(_))) {
        state.hub.broadcast_changed(user_id);
    }
    session_reply(moved)
}

async fn work_session_pause(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db();
    let moved = crate::work::pause(&conn, &state.config_dir, user.id, id, jiff::Timestamp::now());
    drop(conn);
    session_moved(&state, user.id, moved)
}

async fn work_session_resume(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db();
    let moved = crate::work::resume(&conn, &state.config_dir, user.id, id, jiff::Timestamp::now());
    drop(conn);
    session_moved(&state, user.id, moved)
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct SessionAdvance {
    #[serde(default)]
    leaf_id: Option<i64>,
}

fn leaf_reply(
    state: &AppState,
    user_id: i64,
    moved: Result<Option<crate::work::Session>, crate::work::StartError>,
) -> axum::response::Response {
    match moved {
        Err(crate::work::StartError::Invalid(m)) => {
            (StatusCode::UNPROCESSABLE_ENTITY, Json(serde_json::json!({ "error": m }))).into_response()
        }
        other => session_moved(state, user_id, other),
    }
}

/// Moves the session to the leaf named, or to the next open one; the same
/// session back when nothing open follows.
async fn work_session_advance(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let req: SessionAdvance = if body.iter().all(u8::is_ascii_whitespace) {
        SessionAdvance::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(req) => req,
            Err(e) => return unprocessable_field("leaf_id", &e.to_string()),
        }
    };
    let conn = state.db();
    let moved = crate::work::advance_leaf(&conn, user.id, id, req.leaf_id, jiff::Timestamp::now());
    drop(conn);
    leaf_reply(&state, user.id, moved)
}

/// Rests the running session's pointer on another task, keeping its clock.
async fn work_session_point(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<NewWorkSession>,
) -> impl IntoResponse {
    let conn = state.db();
    let to = crate::work::NewSession {
        task_id: req.task_id,
        leaf_id: req.leaf_id,
        event_id: req.event_id,
        title: req.title,
        planned_min: req.planned_min,
        notes: req.notes,
    };
    let moved = crate::work::point(&conn, user.id, id, &to, jiff::Timestamp::now());
    drop(conn);
    leaf_reply(&state, user.id, moved)
}

/// Done: the current task is finished and the pointer moves on to the next.
async fn work_session_done(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db();
    let moved = crate::work::done(&conn, &state.config_dir, user.id, &user.username, id, jiff::Timestamp::now());
    drop(conn);
    session_moved(&state, user.id, moved)
}

/// Takes back the last Done while nothing has moved since; 422 otherwise.
async fn work_session_undo(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db();
    let moved = crate::work::undo(&conn, user.id, id);
    drop(conn);
    leaf_reply(&state, user.id, moved)
}

async fn work_session_skip_break(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db();
    let skipped = crate::work::skip_break(&conn, &state.config_dir, user.id, id, jiff::Timestamp::now());
    drop(conn);
    session_moved(&state, user.id, skipped)
}

async fn work_session_open(user: CurrentUser, State(state): State<AppState>) -> impl IntoResponse {
    let conn = state.db();
    match crate::work::open(&conn, user.id) {
        Ok(session) => Json(session).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn work_session_today(user: CurrentUser, State(state): State<AppState>) -> impl IntoResponse {
    let clock = crate::zone::Clock::load(&state.config_dir, &user.username);
    let conn = state.db();
    match crate::work::rounds_today(&conn, user.id, &clock, jiff::Timestamp::now()) {
        Ok(rounds) => Json(serde_json::json!({ "rounds": rounds })).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn event_set(state: &AppState, user: &CurrentUser, id: i64, status: &str) -> axum::response::Response {
    let conn = state.db();
    match crate::plan::set_status(&conn, user.id, id, status) {
        Ok(Some(())) => StatusCode::OK.into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct SubKeys {
    p256dh: String,
    auth: String,
}

#[derive(Deserialize)]
struct SubscribeReq {
    endpoint: String,
    keys: SubKeys,
}

const MAX_ENDPOINT_LEN: usize = 2048;
const MAX_P256DH_LEN: usize = 256;
const MAX_AUTH_LEN: usize = 64;

/// The server posts to a stored endpoint on every delivery, so the host is
/// vetted here — once, before it is stored — rather than at delivery time.
async fn push_subscribe(
    user: CurrentUser,
    State(state): State<AppState>,
    Json(req): Json<SubscribeReq>,
) -> impl IntoResponse {
    if req.endpoint.len() > MAX_ENDPOINT_LEN
        || req.keys.p256dh.len() > MAX_P256DH_LEN
        || req.keys.auth.len() > MAX_AUTH_LEN
        || req.keys.p256dh.is_empty()
        || req.keys.auth.is_empty()
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let endpoint = req.endpoint.clone();
    let vetted = tokio::task::spawn_blocking(move || crate::net::push_endpoint_ok(&endpoint)).await;
    match vetted {
        Ok(Ok(())) => {}
        Ok(Err(reason)) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({ "error": reason })),
            )
                .into_response()
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
    let conn = state.db();
    match crate::push_subs::add(&conn, user.id, &req.endpoint, &req.keys.p256dh, &req.keys.auth) {
        Ok(crate::push_subs::Added::Stored) => StatusCode::OK.into_response(),
        Ok(crate::push_subs::Added::Taken) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "that endpoint belongs to another account" })),
        )
            .into_response(),
        Ok(crate::push_subs::Added::TooMany) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!("at most {} devices per account", crate::push_subs::MAX_PER_USER)
            })),
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct UnsubscribeReq {
    endpoint: String,
}

async fn push_unsubscribe(
    user: CurrentUser,
    State(state): State<AppState>,
    Json(req): Json<UnsubscribeReq>,
) -> impl IntoResponse {
    if req.endpoint.len() > MAX_ENDPOINT_LEN {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let conn = state.db();
    match crate::push_subs::remove(&conn, user.id, &req.endpoint) {
        Ok(true) => StatusCode::OK.into_response(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn vapid_public_key(_user: CurrentUser, State(state): State<AppState>) -> impl IntoResponse {
    match &state.vapid_public_key {
        Some(k) => Json(serde_json::json!({ "key": k })).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Bridges hub messages to the socket; inbound frames report the page's
/// visibility and declined rings, and either side closing tears the bridge down.
async fn ws_connect(
    WsAdmission(user): WsAdmission,
    State(state): State<AppState>,
    ws: axum::extract::ws::WebSocketUpgrade,
) -> impl IntoResponse {
    ws.max_message_size(WS_MAX_IN).max_frame_size(WS_MAX_IN).on_upgrade(move |socket| ws_pump(socket, state, user.id))
}

#[derive(Deserialize)]
struct CallQuery {
    conversation_id: Option<i64>,
    ring: Option<String>,
}

async fn call_ws(
    CallAdmission(user, slot): CallAdmission,
    State(state): State<AppState>,
    Query(q): Query<CallQuery>,
    ws: axum::extract::ws::WebSocketUpgrade,
) -> impl IntoResponse {
    ws.max_message_size(crate::voice::web::MAX_IN_BYTES)
        .max_frame_size(crate::voice::web::MAX_IN_BYTES)
        .on_upgrade(move |socket| async move {
            crate::voice::web::serve(socket, state, user.id, q.conversation_id, q.ring).await;
            drop(slot);
        })
}

fn refused_origin(headers: &axum::http::HeaderMap, state: &AppState) -> Option<axum::response::Response> {
    if crate::net::fetch_site_ok(headers) && crate::net::origin_ok(headers, &state.page_origins(), state.bind_addr.as_deref()) {
        return None;
    }
    Some((StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": "cross-site request refused" }))).into_response())
}

/// A session opening a call socket from Note's own page, within its cap of call sockets.
struct CallAdmission(CurrentUser, crate::voice::web::SocketSlot);

impl axum::extract::FromRequestParts<AppState> for CallAdmission {
    type Rejection = axum::response::Response;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if let Some(refused) = refused_origin(&parts.headers, state) {
            return Err(refused);
        }
        let user = CurrentUser::from_request_parts(parts, state)
            .await
            .map_err(axum::response::IntoResponse::into_response)?;
        let Some(slot) = state.call_sockets.take(user.id) else {
            return Err((StatusCode::TOO_MANY_REQUESTS, Json(serde_json::json!({ "error": "too many open calls" })))
                .into_response());
        };
        Ok(CallAdmission(user, slot))
    }
}

/// A session allowed to open a socket: not started by a foreign page, and not
/// already holding the cap. It sits ahead of the upgrade extractor in the
/// handler's arguments so both refusals answer as plain HTTP.
struct WsAdmission(CurrentUser);

impl axum::extract::FromRequestParts<AppState> for WsAdmission {
    type Rejection = axum::response::Response;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if let Some(refused) = refused_origin(&parts.headers, state) {
            return Err(refused);
        }
        let user = CurrentUser::from_request_parts(parts, state)
            .await
            .map_err(axum::response::IntoResponse::into_response)?;
        if state.hub.at_capacity(user.id) {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({ "error": "too many open connections" })),
            )
                .into_response());
        }
        Ok(WsAdmission(user))
    }
}

const WS_PING_EVERY: std::time::Duration = std::time::Duration::from_secs(30);
const WS_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);
const WS_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const WS_MAX_IN: usize = 4 * 1024;
const WS_PRESENCE_EVERY: std::time::Duration = std::time::Duration::from_secs(crate::presence::EVERY_SECS as u64);

/// Half-open connections (NAT drop, lid close) never produce a FIN, and a
/// queued sender only fails once its receiver is dropped, so a silent socket
/// would stay registered and keep absorbing deliveries. Pings force the peer to
/// speak; going `WS_IDLE_TIMEOUT` without any inbound frame tears the bridge
/// down so the dispatcher's ladder can fall through to another channel.
async fn ws_pump(mut socket: axum::extract::ws::WebSocket, state: AppState, user_id: i64) {
    use axum::extract::ws::Message;
    let (hub, db) = (&state.hub, &state.db);

    let Some((conn_id, mut rx)) = hub.register(user_id) else {
        return;
    };
    let mut ping = tokio::time::interval(WS_PING_EVERY);
    ping.tick().await;
    let mut last_inbound = tokio::time::Instant::now();
    let mut last_presence: Option<tokio::time::Instant> = None;
    loop {
        tokio::select! {
            out = rx.recv() => match out {
                Some(text) => {
                    if !matches!(tokio::time::timeout(WS_SEND_TIMEOUT, socket.send(Message::Text(text.into()))).await, Ok(Ok(()))) {
                        break;
                    }
                }
                None => break,
            },
            inbound = socket.recv() => match inbound {
                Some(Ok(Message::Close(_))) => break,
                Some(Ok(msg)) => {
                    last_inbound = tokio::time::Instant::now();
                    if let Some(shown) = crate::channels::ws::window_shown(&msg) {
                        hub.set_shown(user_id, conn_id, shown);
                    }
                    let present = match crate::channels::ws::visibility(&msg) {
                        Some(on) => {
                            hub.set_visible(user_id, conn_id, on);
                            on
                        }
                        None => crate::channels::ws::is_presence(&msg),
                    };
                    if present && last_presence.is_none_or(|at| at.elapsed() >= WS_PRESENCE_EVERY) {
                        last_presence = Some(tokio::time::Instant::now());
                        let conn = crate::db_guard(db);
                        let _ = crate::presence::touch(&conn, user_id, jiff::Timestamp::now());
                    }
                    if let (Some(ring), Some(voice)) = (crate::channels::ws::declined_ring(&msg), &state.voice) {
                        if voice.decline_ring(&ring, user_id) {
                            hub.send(user_id, &serde_json::json!({ "type": "ring_taken", "ring": ring }).to_string());
                        }
                    }
                }
                _ => break,
            },
            _ = ping.tick() => {
                if last_inbound.elapsed() > WS_IDLE_TIMEOUT
                    || !matches!(tokio::time::timeout(WS_SEND_TIMEOUT, socket.send(Message::Ping(Vec::new().into()))).await, Ok(Ok(())))
                {
                    break;
                }
            },
        }
    }
    hub.unregister(user_id, conn_id);
}

fn calendar_router() -> Router<AppState> {
    Router::new()
        .route("/api/calendar", get(calendar_list).post(calendar_create))
        .route(
            "/api/calendar/by-external/{external_id}",
            axum::routing::put(calendar_upsert).delete(calendar_delete_by_external),
        )
        .route("/api/calendar/{id}", patch(calendar_update).delete(calendar_delete))
        .route("/api/calendar/{id}/skip", post(calendar_skip))
        .route("/api/calendar/{id}/skip/{date}", axum::routing::delete(calendar_unskip))
        .route("/api/calendar/day/{date}", get(calendar_day))
}

fn calendar_error(status: StatusCode, message: &str) -> axum::response::Response {
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}

fn calendar_failed(e: crate::calendar::CalendarError) -> axum::response::Response {
    use crate::calendar::CalendarError as E;
    match e {
        E::Invalid(m) => calendar_error(StatusCode::UNPROCESSABLE_ENTITY, &m),
        e @ (E::TooMany | E::Duplicate { .. }) => calendar_error(StatusCode::CONFLICT, &e.to_string()),
        e @ E::NotFound(_) => calendar_error(StatusCode::NOT_FOUND, &e.to_string()),
        E::Db(_) => calendar_error(StatusCode::INTERNAL_SERVER_ERROR, "database error"),
    }
}

/// Unknown fields and wrong types are the caller's mistake to fix, so they read
/// as validation failures rather than as broken syntax.
fn calendar_body<T: serde::de::DeserializeOwned>(
    body: &axum::body::Bytes,
) -> Result<T, (StatusCode, String)> {
    serde_json::from_slice(body).map_err(|e| match e.classify() {
        serde_json::error::Category::Data => (StatusCode::UNPROCESSABLE_ENTITY, e.to_string()),
        _ => (StatusCode::BAD_REQUEST, "malformed JSON body".into()),
    })
}

async fn calendar_list(user: AgentPrincipal, State(state): State<AppState>) -> impl IntoResponse {
    let conn = state.db();
    match crate::calendar::list(&conn, user.id) {
        Ok(entries) => Json(serde_json::json!({ "entries": entries })).into_response(),
        Err(_) => calendar_error(StatusCode::INTERNAL_SERVER_ERROR, "database error"),
    }
}

async fn calendar_create(
    user: CurrentUser,
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    if !json_declared(&headers) {
        return json_required();
    }
    let mut fields = match calendar_body::<crate::calendar::Fields>(&body) {
        Ok(f) => f,
        Err((status, why)) => return calendar_error(status, &why),
    };
    fields.quiet.get_or_insert_with(|| crate::tuning::of(&state.config_dir, &user.username).calendar_quiet());
    let conn = state.db();
    match crate::calendar::create(&conn, user.id, fields) {
        Ok(entry) => (StatusCode::CREATED, Json(entry)).into_response(),
        Err(e) => calendar_failed(e),
    }
}

/// Mirrors one entry from another system. The body is an entry without its
/// `external_id`, which the path carries; the reply is the entry, `201` when
/// this call made it and `200` when it refreshed one.
async fn calendar_upsert(
    user: AgentPrincipal,
    State(state): State<AppState>,
    Path(external_id): Path<String>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let mut fields = match calendar_body::<crate::calendar::Fields>(&body) {
        Ok(f) => f,
        Err((status, why)) => return calendar_error(status, &why),
    };
    fields.quiet.get_or_insert_with(|| crate::tuning::of(&state.config_dir, &user.username).calendar_quiet());
    if fields.external_id.as_deref().is_some_and(|id| id.trim() != external_id.trim()) {
        return calendar_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "external_id belongs to the path, not the body",
        );
    }
    let conn = state.db();
    match crate::calendar::upsert_by_external(&conn, user.id, &external_id, fields) {
        Ok((entry, true)) => (StatusCode::CREATED, Json(entry)).into_response(),
        Ok((entry, false)) => Json(entry).into_response(),
        Err(e) => calendar_failed(e),
    }
}

async fn calendar_delete_by_external(
    user: AgentPrincipal,
    State(state): State<AppState>,
    Path(external_id): Path<String>,
) -> impl IntoResponse {
    let conn = state.db();
    match crate::calendar::delete_by_external(&conn, user.id, &external_id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => calendar_error(StatusCode::NOT_FOUND, "no such calendar entry"),
        Err(_) => calendar_error(StatusCode::INTERNAL_SERVER_ERROR, "database error"),
    }
}

async fn calendar_update(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let patch = match calendar_body::<crate::calendar::Patch>(&body) {
        Ok(p) => p,
        Err((status, why)) => return calendar_error(status, &why),
    };
    let conn = state.db();
    match crate::calendar::update(&conn, user.id, id, patch) {
        Ok(entry) => Json(entry).into_response(),
        Err(e) => calendar_failed(e),
    }
}

async fn calendar_delete(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db();
    match crate::calendar::delete(&conn, user.id, id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => calendar_error(StatusCode::NOT_FOUND, "no such calendar entry"),
        Err(_) => calendar_error(StatusCode::INTERNAL_SERVER_ERROR, "database error"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkipReq {
    date: String,
}

async fn calendar_skip(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    if !json_declared(&headers) {
        return json_required();
    }
    let req = match calendar_body::<SkipReq>(&body) {
        Ok(r) => r,
        Err((status, why)) => return calendar_error(status, &why),
    };
    let conn = state.db();
    match crate::calendar::skip(&conn, user.id, id, &req.date) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => calendar_failed(e),
    }
}

async fn calendar_unskip(
    user: CurrentUser,
    State(state): State<AppState>,
    Path((id, date)): Path<(i64, String)>,
) -> impl IntoResponse {
    let conn = state.db();
    match crate::calendar::unskip(&conn, user.id, id, &date) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => calendar_failed(e),
    }
}

/// One local day of the calendar. `quiet_now` answers only for today, where
/// "now" means anything at all.
async fn calendar_day(
    user: CurrentUser,
    State(state): State<AppState>,
    Path(date): Path<String>,
) -> impl IntoResponse {
    let Ok(date) = date.parse::<jiff::civil::Date>() else {
        return calendar_error(StatusCode::BAD_REQUEST, "date must be YYYY-MM-DD");
    };
    let Ok(ucfg) = crate::config::UserConfig::load(&state.config_dir, &user.username) else {
        return calendar_error(StatusCode::INTERNAL_SERVER_ERROR, "unreadable user config");
    };
    let tz = crate::zone::named(&ucfg.timezone);
    let now = jiff::Timestamp::now();
    let conn = state.db();
    let Ok(occurrences) = crate::calendar::occurrences(&conn, user.id, date) else {
        return calendar_error(StatusCode::INTERNAL_SERVER_ERROR, "database error");
    };
    let quiet_now = if now.to_zoned(tz.clone()).date() == date {
        match crate::calendar::quiet_window(&conn, user.id, &tz, now) {
            Ok(w) => w.map(|w| w.end),
            Err(_) => return calendar_error(StatusCode::INTERNAL_SERVER_ERROR, "database error"),
        }
    } else {
        None
    };
    Json(serde_json::json!({
        "date": date.to_string(),
        "occurrences": occurrences,
        "quiet_now": quiet_now,
    }))
    .into_response()
}

/// The owner-side row: the link with its URL and today's spend.
pub(crate) fn share_info_json(state: &AppState, conn: &rusqlite::Connection, s: &crate::shares::Share) -> serde_json::Value {
    let since = jiff::Timestamp::now() - jiff::Span::new().hours(24);
    let messages_today = crate::shares::messages_today(conn, s.id, since).unwrap_or(0);
    let threads: i64 = conn
        .query_row("SELECT COUNT(*) FROM share_threads WHERE share_id = ?1", [s.id], |r| r.get(0))
        .unwrap_or(0);
    let (visitors, distant) = crate::shares::visit_counts(conn, s.id, state.share_distant_km).unwrap_or((0, 0));
    serde_json::json!({
        "id": s.id,
        "name": s.name,
        "brief": s.brief,
        "scope": s.scope,
        "expires_at": s.expires_at,
        "created_at": s.created_at,
        "last_used_at": s.last_used_at,
        "url": crate::shares::url_for(&state.public_base_url, &s.token),
        "messages_today": messages_today,
        "threads": threads,
        "visitors": visitors,
        "distant_visits": distant,
    })
}

fn share_error(e: crate::shares::ShareError) -> axum::response::Response {
    use crate::shares::ShareError as E;
    match e {
        E::Invalid(m) => (StatusCode::UNPROCESSABLE_ENTITY, Json(serde_json::json!({ "error": m }))).into_response(),
        E::TooMany => (StatusCode::CONFLICT, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
        E::Db(_) | E::Json(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn shares_list(user: CurrentUser, State(state): State<AppState>) -> impl IntoResponse {
    let conn = state.db();
    match crate::shares::list(&conn, user.id) {
        Ok(rows) => Json(rows.iter().map(|s| share_info_json(&state, &conn, s)).collect::<Vec<_>>()).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn shares_create(
    user: CurrentUser,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<crate::shares::NewShare>,
) -> impl IntoResponse {
    if !crate::net::fetch_site_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let conn = state.db();
    match crate::shares::create(&conn, user.id, &req, jiff::Timestamp::now(), &crate::shares::Limits::of(&state)) {
        Ok(s) => {
            let _ = crate::log::record(&conn, Some(user.id), "share_created", &format!("share={} {:?}", s.id, s.name));
            (StatusCode::CREATED, Json(share_info_json(&state, &conn, &s))).into_response()
        }
        Err(e) => share_error(e),
    }
}

async fn shares_update(
    user: CurrentUser,
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(patch): Json<crate::shares::SharePatch>,
) -> impl IntoResponse {
    if !crate::net::fetch_site_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let conn = state.db();
    match crate::shares::update(&conn, user.id, id, &patch, jiff::Timestamp::now(), &crate::shares::Limits::of(&state)) {
        Ok(Some(s)) => {
            let _ = crate::log::record(&conn, Some(user.id), "share_updated", &format!("share={} {:?}", s.id, s.name));
            Json(share_info_json(&state, &conn, &s)).into_response()
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => share_error(e),
    }
}

async fn shares_revoke(user: CurrentUser, State(state): State<AppState>, headers: HeaderMap, Path(id): Path<i64>) -> impl IntoResponse {
    if !crate::net::fetch_site_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let conn = state.db();
    match crate::shares::revoke(&conn, user.id, id) {
        Ok(Some(s)) => {
            let _ = crate::log::record(&conn, Some(user.id), "share_revoked", &format!("share={} {:?}", s.id, s.name));
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn shares_visits(user: CurrentUser, State(state): State<AppState>, Path(id): Path<i64>) -> impl IntoResponse {
    let conn = state.db();
    match crate::shares::get(&conn, user.id, id) {
        Ok(Some(s)) => match crate::shares::visits(&conn, s.id, state.share_distant_km) {
            Ok(v) => Json(v).into_response(),
            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn shares_threads(user: CurrentUser, State(state): State<AppState>, Path(id): Path<i64>) -> impl IntoResponse {
    let conn = state.db();
    match crate::shares::get(&conn, user.id, id) {
        Ok(Some(s)) => match crate::shares::threads(&conn, s.id) {
            Ok(t) => Json(t).into_response(),
            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
