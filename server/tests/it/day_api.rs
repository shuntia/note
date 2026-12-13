use crate::common;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use http_body_util::BodyExt;
use note_server::AppState;
use tower::ServiceExt;

async fn call(
    app: &axum::Router,
    cookie: &str,
    method: Method,
    path: &str,
    body: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut req = Request::builder().method(method).uri(path).header(header::COOKIE, cookie);
    if body.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/json");
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body.unwrap_or("").to_string())).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

fn today() -> jiff::civil::Date {
    jiff::Timestamp::now().to_zoned(jiff::tz::TimeZone::UTC).date()
}

fn ahead(days: i64) -> jiff::civil::Date {
    today().checked_add(jiff::Span::new().days(days)).unwrap()
}

async fn free_afternoon(app: &axum::Router, cookie: &str, date: jiff::civil::Date) {
    let (status, row) = call(
        app,
        cookie,
        Method::POST,
        "/api/calendar",
        Some(&format!(
            r#"{{"title":"open afternoon","kind":"free","start_time":"16:00",
                 "end_time":"18:30","on_date":"{date}"}}"#
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{row}");
    assert_eq!(row["quiet"], false, "free time never holds a delivery");
}

#[tokio::test]
async fn the_day_carries_the_plan_the_calendar_and_its_free_time() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let date = ahead(2);
    free_afternoon(&app, &cookie, date).await;
    let (status, day) = call(&app, &cookie, Method::GET, &format!("/api/day/{date}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(day["date"], date.to_string());
    assert_eq!(day["events"][0]["kind"], "checkin_call");
    assert_eq!(day["events"][0]["origin"], "template");
    assert_eq!(day["calendar"][0]["kind"], "free");
    assert_eq!(day["free"], serde_json::json!([{ "start": "16:00", "end": "18:30" }]));
    assert!(day["quiet_now"].is_null(), "quiet only answers for today");
    assert_eq!(day["history"], serde_json::json!([]), "a day ahead has no history");
}

#[tokio::test]
async fn free_time_is_what_the_fixed_commitments_leave() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let date = ahead(2);
    free_afternoon(&app, &cookie, date).await;
    let (status, _) = call(
        &app,
        &cookie,
        Method::POST,
        "/api/calendar",
        Some(&format!(
            r#"{{"title":"orchestra","kind":"fixed","start_time":"17:00",
                 "end_time":"18:00","on_date":"{date}"}}"#
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, day) = call(&app, &cookie, Method::GET, &format!("/api/day/{date}"), None).await;
    assert_eq!(
        day["free"],
        serde_json::json!([
            { "start": "16:00", "end": "17:00" },
            { "start": "18:00", "end": "18:30" },
        ])
    );
}

#[tokio::test]
async fn an_unparseable_date_is_400() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let (status, _) = call(&app, &cookie, Method::GET, "/api/day/not-a-date", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn today_reports_what_has_already_happened() {
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_and_state().await;
    let date = today();
    let (_, day) = call(&app, &cookie, Method::GET, &format!("/api/day/{date}"), None).await;
    let event_id = day["events"][0]["id"].as_i64().unwrap();
    assert_eq!(day["history"], serde_json::json!([]));

    let (status, _) =
        call(&app, &cookie, Method::POST, &format!("/api/events/{event_id}/done"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, task) =
        call(&app, &cookie, Method::POST, "/api/tasks", Some(r#"{"title":"read the chapter"}"#)).await;
    assert_eq!(status, StatusCode::OK);
    let task_id = task["id"].as_i64().unwrap();
    let (status, _) = call(
        &app,
        &cookie,
        Method::PATCH,
        &format!("/api/tasks/{task_id}"),
        Some(r#"{"state":"done"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    answered_checkin(&state, date);

    let (_, day) = call(&app, &cookie, Method::GET, &format!("/api/day/{date}"), None).await;
    let history = day["history"].as_array().unwrap();
    let kinds: Vec<&str> = history.iter().map(|r| r["kind"].as_str().unwrap()).collect();
    assert!(kinds.contains(&"event_done"), "{history:?}");
    assert!(kinds.contains(&"task_done"), "{history:?}");
    assert!(kinds.contains(&"checkin"), "{history:?}");
    let done = history.iter().find(|r| r["kind"] == "event_done").unwrap();
    assert_eq!(done["event_id"], event_id);
    assert_eq!(done["label"], "checkin_call");
    assert!(done["time"].as_str().unwrap().len() == 5, "{done}");
    let checkin = history.iter().find(|r| r["kind"] == "checkin").unwrap();
    assert_eq!(checkin["label"], "Check-in answered");
    assert!(checkin["conversation_id"].is_i64());
}

#[tokio::test]
async fn a_moved_event_names_where_it_went() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let date = today();
    let (_, day) = call(&app, &cookie, Method::GET, &format!("/api/day/{date}"), None).await;
    let event_id = day["events"][0]["id"].as_i64().unwrap();
    let (status, _) = call(
        &app,
        &cookie,
        Method::POST,
        &format!("/api/events/{event_id}/move_tomorrow"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, day) = call(&app, &cookie, Method::GET, &format!("/api/day/{date}"), None).await;
    let moved = day["history"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "event_moved")
        .expect("the move is history");
    assert!(
        moved["label"].as_str().unwrap().contains(&ahead(1).to_string()),
        "{moved}"
    );
}

#[tokio::test]
async fn a_range_returns_only_the_days_that_have_a_plan() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let from = today();
    let to = ahead(3);
    call(&app, &cookie, Method::GET, &format!("/api/day/{to}"), None).await;
    let (status, body) = call(
        &app,
        &cookie,
        Method::GET,
        &format!("/api/plan/range?from={from}&to={to}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let days = body["days"].as_object().unwrap();
    assert_eq!(days.len(), 1, "reading a week never invents a plan");
    assert_eq!(days[&to.to_string()][0]["kind"], "checkin_call");
}

#[tokio::test]
async fn a_range_is_bounded_and_ordered() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let from = today();
    for (path, why) in [
        (format!("/api/plan/range?from=nope&to={}", ahead(1)), "unparseable"),
        (format!("/api/plan/range?from={from}&to={}", ahead(-1)), "backwards"),
        (format!("/api/plan/range?from={from}&to={}", ahead(14)), "too wide"),
    ] {
        let (status, _) = call(&app, &cookie, Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{why}");
    }
}

#[tokio::test]
async fn day_routes_answer_only_within_a_year_of_today() {
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_and_state().await;
    for (path, why) in [
        (format!("/api/day/{}", ahead(367)), "a day too far ahead"),
        (format!("/api/day/{}", ahead(-367)), "a day too far back"),
        (format!("/api/plan/today?date={}", ahead(367)), "a plan too far ahead"),
        (format!("/api/plan/today?date={}", ahead(-367)), "a plan too far back"),
        (format!("/api/plan/range?from={}&to={}", ahead(360), ahead(367)), "a range running past the year"),
        ("/api/day/9999-12-31".to_string(), "the end of time"),
    ] {
        let (status, _) = call(&app, &cookie, Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{why}");
    }
    let plans: i64 = state.db().query_row("SELECT COUNT(*) FROM plans", [], |r| r.get(0)).unwrap();
    assert_eq!(plans, 0, "nothing was generated");
    for path in [format!("/api/day/{}", ahead(360)), format!("/api/plan/today?date={}", ahead(-360))] {
        let (status, _) = call(&app, &cookie, Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::OK, "{path}");
    }
}

#[tokio::test]
async fn the_server_no_longer_fills_free_time() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let (status, _) =
        call(&app, &cookie, Method::POST, &format!("/api/plan/{}/allocate", ahead(2)), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn carrying_a_day_moves_its_blocks_and_leaves_the_routines() {
    let (app, cookie, state, cfg) = common::app_with_logged_in_user_and_state().await;
    let date = ahead(2);
    free_afternoon(&app, &cookie, date).await;
    let (status, task) = call(
        &app,
        &cookie,
        Method::POST,
        "/api/tasks",
        Some(r#"{"title":"read the chapter"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    common::lay_block(&state, cfg.path(), task["id"].as_i64().unwrap(), date, "16:00");

    let (status, out) =
        call(&app, &cookie, Method::POST, &format!("/api/plan/{date}/carry"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["moved"], 1);

    let (_, day) = call(&app, &cookie, Method::GET, &format!("/api/day/{date}"), None).await;
    let events = day["events"].as_array().unwrap();
    let block = events.iter().find(|e| e["entry"] == "block").expect("the block is still listed");
    assert_eq!(block["status"], "dropped");
    assert_eq!(block["moved_to"]["date"], ahead(3).to_string());
    let routine = events.iter().find(|e| e["kind"] == "checkin_call").unwrap();
    assert_eq!(routine["status"], "pending", "a routine is not the day's leftovers");

    let (_, tomorrow) = call(&app, &cookie, Method::GET, &format!("/api/day/{}", ahead(3)), None).await;
    let landed = tomorrow["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["entry"] == "block")
        .expect("the block landed tomorrow");
    assert_eq!(landed["task"]["title"], "read the chapter");

    let (_, again) =
        call(&app, &cookie, Method::POST, &format!("/api/plan/{date}/carry"), None).await;
    assert_eq!(again["moved"], 0);
}

#[tokio::test]
async fn a_day_that_is_over_cannot_be_carried() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let (status, _) =
        call(&app, &cookie, Method::POST, &format!("/api/plan/{}/carry", ahead(-1)), None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = call(&app, &cookie, Method::POST, "/api/plan/not-a-date/carry", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

fn answered_checkin(state: &AppState, date: jiff::civil::Date) {
    let conn = state.db();
    let now = jiff::Timestamp::now();
    let id =
        note_server::talk::checkin_thread(&conn, 1, &date.to_string(), "09:00", "How is it going?", note_server::text::Lang::En, now)
            .unwrap();
    note_server::talk::append_text(&conn, id, "user", "fine", now).unwrap();
}

#[tokio::test]
async fn a_days_list_is_set_by_its_date_and_read_back_as_items() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let date = ahead(2);
    let mut ids = Vec::new();
    for title in ["laundry", "essay"] {
        let (_, task) = call(&app, &cookie, Method::POST, "/api/tasks", Some(&format!(r#"{{"title":"{title}"}}"#))).await;
        ids.push(task["id"].as_i64().unwrap());
    }
    let body = format!(r#"{{"task_ids":[{},{}]}}"#, ids[1], ids[0]);
    let (status, set) = call(&app, &cookie, Method::PUT, &format!("/api/day/{date}/order"), Some(&body)).await;
    assert_eq!(status, StatusCode::OK, "{set}");
    assert_eq!(set["task_ids"], serde_json::json!([ids[1], ids[0]]));
    let (_, day) = call(&app, &cookie, Method::GET, &format!("/api/day/{date}"), None).await;
    let tasks: Vec<&serde_json::Value> = day["items"].as_array().unwrap().iter().filter(|i| i["kind"] == "task").collect();
    assert_eq!(tasks.iter().map(|i| i["task"].as_i64().unwrap()).collect::<Vec<_>>(), [ids[1], ids[0]]);
    assert_eq!(tasks[0]["id"], format!("t{}", ids[1]));
    let (status, _) = call(&app, &cookie, Method::PUT, "/api/day/someday/order", Some(&body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_day_that_runs_past_midnight_shows_the_small_hours_of_the_next_date() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let (status, _) =
        call(&app, &cookie, Method::PUT, "/api/settings", Some(r#"{"tuning":{"day_end":"03:00"}}"#)).await;
    assert_eq!(status, StatusCode::OK);
    let (date, next) = (ahead(2), ahead(3));
    for (on, start, end) in [(next, "01:00", "02:00"), (next, "09:00", "10:00"), (date, "02:00", "02:30")] {
        let body = format!(r#"{{"title":"t{start}","kind":"busy","start_time":"{start}","end_time":"{end}","on_date":"{on}"}}"#);
        let (status, row) = call(&app, &cookie, Method::POST, "/api/calendar", Some(&body)).await;
        assert_eq!(status, StatusCode::CREATED, "{row}");
    }
    let (status, day) = call(&app, &cookie, Method::GET, &format!("/api/day/{date}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(day["day_end"], "03:00");
    let spans: Vec<(String, String)> = day["calendar"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| (o["start"].as_str().unwrap().to_string(), o["end"].as_str().unwrap().to_string()))
        .collect();
    assert_eq!(spans, vec![("25:00".to_string(), "26:00".to_string())], "{day}");

    let (status, now) = call(&app, &cookie, Method::GET, "/api/day/today", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(now["date"], now["today"]);
}

#[tokio::test]
async fn the_day_carries_its_morning_brief_once_written() {
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_and_state().await;
    let date = today();
    let (_, day) = call(&app, &cookie, Method::GET, &format!("/api/day/{date}"), None).await;
    assert!(day["brief"].is_null());
    state
        .db()
        .execute(
            "INSERT INTO briefs (user_id, date, content, created_at) VALUES (1, ?1, NULL, 'x'), (1, ?2, '## Today', 'y')",
            (date.to_string(), ahead(1).to_string()),
        )
        .unwrap();
    let (_, day) = call(&app, &cookie, Method::GET, &format!("/api/day/{date}"), None).await;
    assert!(day["brief"].is_null(), "a brief that failed to write is none");
    let (_, day) = call(&app, &cookie, Method::GET, &format!("/api/day/{}", ahead(1)), None).await;
    assert_eq!(day["brief"]["content"], "## Today");
    assert_eq!(day["brief"]["date"], ahead(1).to_string());
}
