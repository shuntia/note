use crate::common;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use http_body_util::BodyExt;
use note_server::auth;
use tower::ServiceExt;

async fn read(res: axum::response::Response) -> (StatusCode, serde_json::Value) {
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

async fn with_cookie(
    app: &axum::Router,
    cookie: &str,
    method: Method,
    path: &str,
    body: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, cookie);
    if body.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/json");
    }
    let res = app
        .clone()
        .oneshot(
            req.body(Body::from(body.unwrap_or("").to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    read(res).await
}

async fn with_bearer(
    app: &axum::Router,
    token: &str,
    method: Method,
    path: &str,
    body: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    if body.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/json");
    }
    let res = app
        .clone()
        .oneshot(
            req.body(Body::from(body.unwrap_or("").to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    read(res).await
}

async fn mint(app: &axum::Router, cookie: &str, name: &str) -> (StatusCode, serde_json::Value) {
    with_cookie(
        app,
        cookie,
        Method::POST,
        "/api/tokens",
        Some(&format!(r#"{{"name":"{name}","scope":"write"}}"#)),
    )
    .await
}

async fn minted(app: &axum::Router, cookie: &str, name: &str) -> (i64, String) {
    let (status, v) = mint(app, cookie, name).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    (
        v["id"].as_i64().unwrap(),
        v["token"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn mint_list_revoke_round_trip() {
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_and_state().await;
    let (status, made) = mint(&app, &cookie, "laptop").await;
    assert_eq!(status, StatusCode::OK, "{made}");
    assert_eq!(made["name"], "laptop");
    assert!(made["token"].as_str().unwrap().starts_with("note_"));
    assert!(made["last_used_at"].is_null());
    let id = made["id"].as_i64().unwrap();

    let (status, list) = with_cookie(&app, &cookie, Method::GET, "/api/tokens", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], id);
    assert!(list[0].get("token").is_none());

    let (status, _) = with_cookie(
        &app,
        &cookie,
        Method::DELETE,
        &format!("/api/tokens/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = with_cookie(
        &app,
        &cookie,
        Method::DELETE,
        &format!("/api/tokens/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, list) = with_cookie(&app, &cookie, Method::GET, "/api/tokens", None).await;
    assert!(list.as_array().unwrap().is_empty());

    let kinds: Vec<String> = {
        let conn = state.db.lock().unwrap();
        let mut stmt = conn
            .prepare("SELECT kind FROM event_log ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert!(kinds.contains(&"token_created".to_string()), "{kinds:?}");
    assert!(kinds.contains(&"token_revoked".to_string()), "{kinds:?}");
}

#[tokio::test]
async fn name_and_cap_are_enforced() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let (status, v) = mint(&app, &cookie, "   ").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].is_string());
    let (status, _) = mint(&app, &cookie, &"x".repeat(65)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    for i in 0..20 {
        let (status, _) = mint(&app, &cookie, &format!("t{i}")).await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, v) = mint(&app, &cookie, "one more").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(v["error"].is_string());
}

#[tokio::test]
async fn another_users_token_id_is_404() {
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_and_state().await;
    {
        let conn = state.db.lock().unwrap();
        auth::create_user(&conn, "bo", "pw", false).unwrap();
    }
    let bo = common::login(&app, "bo", "pw").await;
    let (id, _) = minted(&app, &bo, "bos").await;
    let (status, _) = with_cookie(
        &app,
        &cookie,
        Method::DELETE,
        &format!("/api/tokens/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, list) = with_cookie(&app, &bo, Method::GET, "/api/tokens", None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn token_routes_need_the_cookie_not_a_bearer() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let (_, token) = minted(&app, &cookie, "cli").await;
    let (status, _) = with_bearer(&app, &token, Method::GET, "/api/tokens", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn bearer_token_reaches_every_task_route() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let (_, token) = minted(&app, &cookie, "cli").await;

    let (status, t) = with_bearer(
        &app,
        &token,
        Method::POST,
        "/api/tasks",
        Some(r#"{"title":"via token"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{t}");
    let id = t["id"].as_i64().unwrap();

    let (status, list) = with_bearer(&app, &token, Method::GET, "/api/tasks", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list[0]["title"], "via token");

    let (status, t) = with_bearer(
        &app,
        &token,
        Method::PATCH,
        &format!("/api/tasks/{id}"),
        Some(r#"{"duration_min":20}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(t["duration_source"], "user");

    let (status, _) = with_bearer(
        &app,
        &token,
        Method::POST,
        &format!("/api/tasks/{id}/split"),
        Some(r#"{"steps":[{"title":"a","duration_min":5},{"title":"b","duration_min":5}]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = with_bearer(
        &app,
        &token,
        Method::POST,
        &format!("/api/tasks/{id}/flatten"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = with_cookie(&app, &cookie, Method::GET, "/api/tasks", None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn bearer_token_is_refused_outside_tasks() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let (_, token) = minted(&app, &cookie, "cli").await;
    for path in [
        "/api/me",
        "/api/settings",
        "/api/plan/today",
        "/api/conversations",
        "/api/tasks/queue",
        "/api/sessions/today",
    ] {
        let (status, _) = with_bearer(&app, &token, Method::GET, path, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
    }
}

#[tokio::test]
async fn bad_bearer_is_401_even_with_a_valid_cookie() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    for auth_value in ["Bearer note_not_a_real_token", "Basic abc", "Bearer "] {
        let res = app
            .clone()
            .oneshot(
                Request::get("/api/tasks")
                    .header(header::COOKIE, cookie.as_str())
                    .header(header::AUTHORIZATION, auth_value)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{auth_value:?}");
    }
}

#[tokio::test]
async fn disabled_user_token_stops_resolving() {
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_and_state().await;
    let (_, token) = minted(&app, &cookie, "cli").await;
    state
        .db
        .lock()
        .unwrap()
        .execute("UPDATE users SET disabled = 1 WHERE username = 'aki'", [])
        .unwrap();
    let (status, _) = with_bearer(&app, &token, Method::GET, "/api/tasks", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn revoked_token_is_401_on_next_use() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let (id, token) = minted(&app, &cookie, "cli").await;
    let (status, _) = with_bearer(&app, &token, Method::GET, "/api/tasks", None).await;
    assert_eq!(status, StatusCode::OK);
    with_cookie(
        &app,
        &cookie,
        Method::DELETE,
        &format!("/api/tokens/{id}"),
        None,
    )
    .await;
    let (status, _) = with_bearer(&app, &token, Method::GET, "/api/tasks", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn token_writes_are_user_actor() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let (_, token) = minted(&app, &cookie, "cli").await;
    let (_, t) = with_bearer(
        &app,
        &token,
        Method::POST,
        "/api/tasks",
        Some(r#"{"title":"timed","duration_min":15}"#),
    )
    .await;
    assert_eq!(t["duration_source"], "user");
}

#[tokio::test]
async fn a_token_write_counts_as_the_users_activity_and_a_read_does_not() {
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_and_state().await;
    let (_, token) = minted(&app, &cookie, "cli").await;
    let stamp = || -> Option<String> {
        state.db().query_row("SELECT last_external_at FROM users WHERE id = 1", [], |r| r.get(0)).unwrap()
    };
    with_bearer(&app, &token, Method::GET, "/api/tasks", None).await;
    assert_eq!(stamp(), None);
    with_bearer(&app, &token, Method::POST, "/api/tasks", Some(r#"{"title":"from the cli"}"#)).await;
    assert!(stamp().is_some());
}

#[tokio::test]
async fn bearer_token_can_delete_a_task() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let (_, token) = minted(&app, &cookie, "cli").await;
    let (_, t) = with_bearer(
        &app,
        &token,
        Method::POST,
        "/api/tasks",
        Some(r#"{"title":"gone"}"#),
    )
    .await;
    let id = t["id"].as_i64().unwrap();
    let (status, _) = with_bearer(
        &app,
        &token,
        Method::DELETE,
        &format!("/api/tasks/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = with_bearer(
        &app,
        &token,
        Method::DELETE,
        &format!("/api/tasks/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn another_users_token_cannot_touch_my_tasks() {
    let (app, cookie_a, state, _cfg) = common::app_with_logged_in_user_and_state().await;
    {
        let conn = state.db.lock().unwrap();
        auth::create_user(&conn, "bo", "pw", false).unwrap();
    }
    let cookie_b = common::login(&app, "bo", "pw").await;
    let (_, token_b) = minted(&app, &cookie_b, "bos").await;

    let (status, t) = with_cookie(
        &app,
        &cookie_a,
        Method::POST,
        "/api/tasks",
        Some(r#"{"title":"mine"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{t}");
    let id = t["id"].as_i64().unwrap();

    let (status, _) = with_bearer(
        &app,
        &token_b,
        Method::PATCH,
        &format!("/api/tasks/{id}"),
        Some(r#"{"title":"stolen"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = with_bearer(
        &app,
        &token_b,
        Method::POST,
        &format!("/api/tasks/{id}/split"),
        Some(r#"{"steps":[{"title":"a","duration_min":5},{"title":"b","duration_min":5}]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = with_bearer(
        &app,
        &token_b,
        Method::POST,
        &format!("/api/tasks/{id}/flatten"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = with_bearer(
        &app,
        &token_b,
        Method::DELETE,
        &format!("/api/tasks/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, list) = with_bearer(&app, &token_b, Method::GET, "/api/tasks", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(list.as_array().unwrap().is_empty(), "{list}");

    let (status, list) = with_cookie(&app, &cookie_a, Method::GET, "/api/tasks", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list[0]["title"], "mine");
}

#[tokio::test]
async fn a_token_is_read_only_unless_minted_for_writing() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let (status, made) =
        with_cookie(&app, &cookie, Method::POST, "/api/tokens", Some(r#"{"name":"peek"}"#)).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    assert_eq!(made["scope"], "read");
    let (_, wrote) = mint(&app, &cookie, "acts").await;
    assert_eq!(wrote["scope"], "write");
    let (_, list) = with_cookie(&app, &cookie, Method::GET, "/api/tokens", None).await;
    let scopes: Vec<&str> = list.as_array().unwrap().iter().map(|t| t["scope"].as_str().unwrap()).collect();
    assert_eq!(scopes, ["read", "write"]);
    let (status, _) =
        with_cookie(&app, &cookie, Method::POST, "/api/tokens", Some(r#"{"name":"x","scope":"admin"}"#)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn a_read_token_reads_and_is_refused_every_write() {
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_and_state().await;
    let (_, made) =
        with_cookie(&app, &cookie, Method::POST, "/api/tokens", Some(r#"{"name":"peek"}"#)).await;
    let token = made["token"].as_str().unwrap();
    let (status, task) =
        with_cookie(&app, &cookie, Method::POST, "/api/tasks", Some(r#"{"title":"essay"}"#)).await;
    assert_eq!(status, StatusCode::OK, "{task}");
    let id = task["id"].as_i64().unwrap();

    for path in ["/api/tasks", "/api/calendar"] {
        let (status, _) = with_bearer(&app, token, Method::GET, path, None).await;
        assert_eq!(status, StatusCode::OK, "{path}");
    }
    let writes = [
        (Method::POST, "/api/tasks".to_string(), Some(r#"{"title":"x"}"#)),
        (Method::PATCH, format!("/api/tasks/{id}"), Some(r#"{"title":"y"}"#)),
        (Method::DELETE, format!("/api/tasks/{id}"), None),
        (Method::POST, format!("/api/tasks/{id}/agent"), Some("{}")),
        (Method::PUT, "/api/tasks/by-external/x1".to_string(), Some(r#"{"title":"x"}"#)),
        (Method::POST, "/api/agent/inbox".to_string(), Some("{}")),
        (Method::PUT, "/api/calendar/by-external/c1".to_string(), Some("{}")),
        (Method::DELETE, "/api/calendar/by-external/c1".to_string(), None),
    ];
    for (method, path, body) in writes {
        let (status, v) = with_bearer(&app, token, method.clone(), &path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(v["error"], "token is read-only", "{method} {path}");
    }
    let (status, _) =
        with_cookie(&app, &cookie, Method::PATCH, &format!("/api/tasks/{id}"), Some(r#"{"title":"y"}"#)).await;
    assert_eq!(status, StatusCode::OK, "a cookie is unaffected");
    let conn = state.db.lock().unwrap();
    let api_rows: i64 =
        conn.query_row("SELECT COUNT(*) FROM event_log WHERE kind = 'api'", [], |r| r.get(0)).unwrap();
    assert_eq!(api_rows, 0, "a refused write leaves no row");
}

#[tokio::test]
async fn a_token_write_leaves_an_api_row_naming_the_token() {
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_and_state().await;
    let (id, token) = minted(&app, &cookie, "importer").await;
    let (status, _) = with_bearer(&app, &token, Method::GET, "/api/tasks", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) =
        with_bearer(&app, &token, Method::PATCH, "/api/tasks/999", Some(r#"{"title":"x"}"#)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = with_bearer(&app, &token, Method::POST, "/api/tasks", Some(r#"{"title":"#)).await;
    assert!(status.is_client_error());
    let external: Option<String> = state
        .db
        .lock()
        .unwrap()
        .query_row("SELECT last_external_at FROM users WHERE username = 'aki'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(external, None, "a failed write does not count as the user");
    let (status, _) =
        with_bearer(&app, &token, Method::POST, "/api/tasks", Some(r#"{"title":"essay"}"#)).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = with_cookie(&app, &cookie, Method::POST, "/api/tasks", Some(r#"{"title":"mine"}"#)).await;
    assert_eq!(status, StatusCode::OK);
    let conn = state.db.lock().unwrap();
    let rows: Vec<String> = conn
        .prepare("SELECT detail FROM event_log WHERE kind = 'api'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows, [format!("token={id} POST /api/tasks")]);
}

#[tokio::test]
async fn token_writes_share_the_mcp_allowance() {
    let (_, cookie, mut state, _cfg) = common::app_with_logged_in_user_and_state().await;
    state.mcp_limiter = std::sync::Arc::new(auth::LoginLimiter::per_window(2, 60));
    let app = note_server::api::router(state);
    let (_, token) = minted(&app, &cookie, "importer").await;
    let (status, _) = with_bearer(&app, &token, Method::POST, "/api/tasks", Some(r#"{"title":"a"}"#)).await;
    assert_eq!(status, StatusCode::OK);
    let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let (status, _) = with_bearer(&app, &token, Method::POST, "/mcp", Some(ping)).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = with_bearer(&app, &token, Method::POST, "/api/tasks", Some(r#"{"title":"b"}"#)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let (status, _) = with_bearer(&app, &token, Method::GET, "/api/tasks", None).await;
    assert_eq!(status, StatusCode::OK, "reads are not counted");
}

#[tokio::test]
async fn a_token_name_takes_no_control_characters() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let (status, _) = with_cookie(&app, &cookie, Method::POST, "/api/tokens", Some(r#"{"name":"two\nlines"}"#)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}
