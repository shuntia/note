use crate::common;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

async fn json(res: axum::response::Response) -> serde_json::Value {
    let body = res.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
}

fn get(cookie: &str) -> Request<Body> {
    Request::get("/api/settings")
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap()
}

fn put(cookie: &str, body: &str) -> Request<Body> {
    Request::put("/api/settings")
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn write(dir: &std::path::Path, rel: &str, content: &str) {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, content).unwrap();
}

#[tokio::test]
async fn get_returns_effective_values_and_choices() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let res = app.oneshot(get(&cookie)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let v = json(res).await;
    assert_eq!(v["display_name"], "X");
    assert_eq!(v["timezone"], "UTC");
    assert_eq!(v["nightly_time"], "03:00");
    assert_eq!(v["template"], "default");
    assert_eq!(v["templates"], serde_json::json!(["default"]));
    let zones = v["timezones"].as_array().unwrap();
    assert!(zones.len() > 100, "expected a full tzdb, got {}", zones.len());
    assert!(zones.contains(&serde_json::json!("UTC")));
    assert!(zones.contains(&serde_json::json!("Asia/Tokyo")));
    let sorted: Vec<_> = {
        let mut z = zones.clone();
        z.sort_by_key(|v| v.as_str().unwrap().to_string());
        z
    };
    assert_eq!(zones, &sorted);
}

#[tokio::test]
async fn templates_merge_defaults_and_user_overrides() {
    let (app, cookie, cfg) = common::app_with_logged_in_user().await;
    let events = "[[events]]\nkind='focus'\ntime='09:00'\ndays=['mon']\n";
    write(cfg.path(), "defaults/templates/deep-work.toml", events);
    write(cfg.path(), "users/aki/templates/default.toml", events);
    write(cfg.path(), "users/aki/templates/mine.toml", events);
    write(cfg.path(), "users/aki/templates/notes.md", "ignored");
    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(
        v["templates"],
        serde_json::json!(["deep-work", "default", "mine"])
    );
}

#[tokio::test]
async fn put_persists_to_disk_and_is_reflected_by_get() {
    let (app, cookie, cfg) = common::app_with_logged_in_user().await;
    let res = app
        .clone()
        .oneshot(put(
            &cookie,
            r#"{"timezone":"Asia/Tokyo","nightly_time":"22:30"}"#,
        ))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let v = json(res).await;
    assert_eq!(v["timezone"], "Asia/Tokyo");
    assert_eq!(v["nightly_time"], "22:30");
    assert_eq!(v["display_name"], "X");
    assert!(v.get("templates").is_none());
    assert!(v.get("timezones").is_none());

    let raw = std::fs::read_to_string(cfg.path().join("users/aki/user.toml")).unwrap();
    let on_disk: toml::Value = toml::from_str(&raw).unwrap();
    let table = on_disk.as_table().unwrap();
    assert_eq!(table.len(), 8, "unexpected keys in {raw}");
    assert_eq!(table["chores_times"].as_array().map(Vec::len), Some(0));
    assert_eq!(table["display_name"].as_str(), Some("X"));
    assert_eq!(table["timezone"].as_str(), Some("Asia/Tokyo"));
    assert_eq!(table["nightly_time"].as_str(), Some("22:30"));
    assert_eq!(table["template"].as_str(), Some("default"));
    assert_eq!(table["show_arc_between_sessions"].as_bool(), Some(true));
    assert_eq!(table["counter"].as_str(), Some("remaining"));
    assert_eq!(table["day_start"].as_str(), Some(""));

    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["timezone"], "Asia/Tokyo");
    assert_eq!(v["nightly_time"], "22:30");
}

#[tokio::test]
async fn get_lists_one_row_per_template_entry() {
    let (app, cookie, cfg) = common::app_with_logged_in_user().await;
    write(cfg.path(), "defaults/templates/default.toml", concat!(
        "[[events]]\nkind='meds'\ntime='08:00'\ndays=['mon']\n",
        "[[events]]\nentry='block'\nkind='Work time'\ntime='09:30'\nend_time='12:30'\ndays=['mon']\n"));
    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    let rows = v["schedule"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["index"], 0);
    assert_eq!(rows[0]["kind"], "meds");
    assert_eq!(rows[0]["entry"], "routine");
    assert_eq!(rows[0]["alert"], true);
    assert_eq!(rows[0]["end_time"], "08:15");
    assert_eq!(rows[1]["entry"], "block");
    assert_eq!(rows[1]["time"], "09:30");
    assert_eq!(rows[1]["end_time"], "12:30");
    assert_eq!(rows[1]["alert"], false);
}

#[tokio::test]
async fn a_toggled_bell_persists_and_survives_a_nightly_rebuild() {
    let (app, cookie, state, cfg) = common::app_with_logged_in_user_and_state().await;
    let res = app
        .clone()
        .oneshot(put(&cookie, r#"{"alerts":[{"index":0,"alert":false}]}"#))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(json(res).await["schedule"][0]["alert"], false);
    assert!(cfg.path().join("users/aki/templates/default.toml").exists());

    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["schedule"][0]["alert"], false);

    // the nightly job rebuilds tomorrow from the same template file
    let ucfg = note_server::config::UserConfig::load(cfg.path(), "aki").unwrap();
    let tmpl = note_server::templates::Template::load(cfg.path(), "aki", &ucfg.template).unwrap();
    let conn = state.db.lock().unwrap();
    let date: jiff::civil::Date = "2026-09-02".parse().unwrap();
    note_server::plan::generate(&conn, 1, &tmpl, date).unwrap();
    let evs = note_server::plan::events_for(&conn, 1, date).unwrap();
    assert_eq!(evs.len(), 1);
    assert!(!evs[0].alert);
    assert!(note_server::runner::fire_due(
        &conn,
        cfg.path(),
        "2026-09-02T23:00:00Z".parse().unwrap()
    )
    .unwrap()
    .is_empty());
}

#[tokio::test]
async fn a_bell_on_a_block_or_a_missing_row_is_rejected() {
    let (app, cookie, cfg) = common::app_with_logged_in_user().await;
    write(cfg.path(), "defaults/templates/default.toml",
        "[[events]]\nentry='block'\nkind='Work time'\ntime='09:30'\nend_time='12:30'\ndays=['mon']\n");
    for body in [
        r#"{"alerts":[{"index":0,"alert":false}]}"#,
        r#"{"alerts":[{"index":4,"alert":false}]}"#,
    ] {
        let res = app.clone().oneshot(put(&cookie, body)).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "accepted {body}");
        let v = json(res).await;
        assert!(v["error"].as_str().unwrap().contains("alerts"), "{v}");
    }
    assert!(!cfg.path().join("users/aki/templates/default.toml").exists());
}

#[tokio::test]
async fn put_display_name_is_trimmed_and_quotes_survive_a_round_trip() {
    let (app, cookie, cfg) = common::app_with_logged_in_user().await;
    let res = app
        .clone()
        .oneshot(put(&cookie, r#"{"display_name":"  a \"b\" \\ c  "}"#))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(json(res).await["display_name"], r#"a "b" \ c"#);
    let raw = std::fs::read_to_string(cfg.path().join("users/aki/user.toml")).unwrap();
    let on_disk: toml::Value = toml::from_str(&raw).unwrap();
    assert_eq!(
        on_disk["display_name"].as_str(),
        Some(r#"a "b" \ c"#),
        "unparseable or lossy write: {raw}"
    );
    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["display_name"], r#"a "b" \ c"#);
}

#[tokio::test]
async fn invalid_fields_are_rejected_by_name() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let cases = [
        (r#"{"display_name":"   "}"#, "display_name"),
        (
            &format!(r#"{{"display_name":"{}"}}"#, "a".repeat(65)),
            "display_name",
        ),
        (r#"{"timezone":"Not/AZone"}"#, "timezone"),
        (r#"{"nightly_time":"3:00"}"#, "nightly_time"),
        (r#"{"nightly_time":"24:00"}"#, "nightly_time"),
        (r#"{"close_day_time":"9:30"}"#, "close_day_time"),
        (r#"{"close_day_time":"21:60"}"#, "close_day_time"),
        (r#"{"calls_until":"11pm"}"#, "calls_until"),
        (r#"{"brief_time":"7:00"}"#, "brief_time"),
        (r#"{"chores_times":["9:00"]}"#, "chores_times"),
        (r#"{"chores_times":["01:00","02:00","03:00","04:00","05:00","06:00","07:00"]}"#, "chores_times"),
        (r#"{"template":"nope"}"#, "template"),
    ];
    for (body, field) in cases {
        let res = app.clone().oneshot(put(&cookie, body)).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "accepted {body}");
        let v = json(res).await;
        let msg = v["error"].as_str().unwrap_or_default();
        assert!(msg.contains(field), "error {msg:?} does not name {field}");
    }
}

#[tokio::test]
async fn the_close_of_the_day_defaults_to_an_evening_and_blank_turns_it_off() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let v = json(app.clone().oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["close_day_time"], "21:30");

    let v = json(
        app.clone().oneshot(put(&cookie, r#"{"close_day_time":"22:15"}"#)).await.unwrap(),
    )
    .await;
    assert_eq!(v["close_day_time"], "22:15");

    let v = json(app.clone().oneshot(put(&cookie, r#"{"close_day_time":""}"#)).await.unwrap()).await;
    assert_eq!(v["close_day_time"], "");
    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["close_day_time"], "");
}

#[tokio::test]
async fn tidy_up_times_save_sorted_and_distinct_and_empty_turns_them_off() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let v = json(
        app.clone().oneshot(put(&cookie, r#"{"chores_times":["16:00"," 10:30","16:00",""]}"#)).await.unwrap(),
    )
    .await;
    assert_eq!(v["chores_times"], serde_json::json!(["10:30", "16:00"]));
    let v = json(app.clone().oneshot(put(&cookie, r#"{"chores_times":[]}"#)).await.unwrap()).await;
    assert_eq!(v["chores_times"], serde_json::json!([]));
    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["chores_times"], serde_json::json!([]));
}

#[tokio::test]
async fn calls_run_until_eleven_and_blank_runs_them_to_midnight() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let v = json(app.clone().oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["calls_until"], "23:00");
    let v = json(app.clone().oneshot(put(&cookie, r#"{"calls_until":"22:00"}"#)).await.unwrap()).await;
    assert_eq!(v["calls_until"], "22:00");
    let v = json(app.clone().oneshot(put(&cookie, r#"{"calls_until":""}"#)).await.unwrap()).await;
    assert_eq!(v["calls_until"], "");
}

#[tokio::test]
async fn the_morning_brief_is_off_until_given_a_time_and_blank_turns_it_off() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let v = json(app.clone().oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["brief_time"], "");
    let v = json(app.clone().oneshot(put(&cookie, r#"{"brief_time":"07:00"}"#)).await.unwrap()).await;
    assert_eq!(v["brief_time"], "07:00");
    let v = json(app.clone().oneshot(put(&cookie, r#"{"brief_time":""}"#)).await.unwrap()).await;
    assert_eq!(v["brief_time"], "");
}

#[tokio::test]
async fn unknown_fields_are_rejected_not_ignored() {
    let (app, cookie, cfg) = common::app_with_logged_in_user().await;
    let res = app
        .oneshot(put(&cookie, r#"{"tempalte":"default"}"#))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!cfg.path().join("users/aki/user.toml").exists());
}

#[tokio::test]
async fn a_rejected_put_writes_nothing() {
    let (app, cookie, cfg) = common::app_with_logged_in_user().await;
    let res = app
        .oneshot(put(
            &cookie,
            r#"{"display_name":"Aki","timezone":"Not/AZone"}"#,
        ))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert!(!cfg.path().join("users/aki/user.toml").exists());
}

#[tokio::test]
async fn unauthenticated_settings_requests_are_401() {
    let (app, _cookie, _cfg) = common::app_with_logged_in_user().await;
    let res = app
        .clone()
        .oneshot(
            Request::get("/api/settings")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    let res = app
        .oneshot(
            Request::put("/api/settings")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"timezone":"Asia/Tokyo"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn home_settings_default_and_round_trip() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let v = json(app.clone().oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["show_arc_between_sessions"], true);
    assert_eq!(v["counter"], "remaining");

    let res = app
        .clone()
        .oneshot(put(
            &cookie,
            r#"{"show_arc_between_sessions":false,"counter":"elapsed"}"#,
        ))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let v = json(res).await;
    assert_eq!(v["show_arc_between_sessions"], false);
    assert_eq!(v["counter"], "elapsed");

    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["show_arc_between_sessions"], false);
    assert_eq!(v["counter"], "elapsed");
}

#[tokio::test]
async fn counter_only_takes_the_two_words() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let res = app
        .oneshot(put(&cookie, r#"{"counter":"sideways"}"#))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let v = json(res).await;
    assert!(v["error"].as_str().unwrap().starts_with("counter"));
}

#[tokio::test]
async fn background_features_are_visible_and_flippable() {
    let (app, cookie, cfg) = common::app_with_logged_in_user().await;
    let v = json(app.clone().oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["category"], "member");
    assert_eq!(v["nightly_enabled"], true);
    assert_eq!(v["checkins_enabled"], true);

    let res = app
        .clone()
        .oneshot(put(&cookie, r#"{"nightly_enabled":false}"#))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let v = json(res).await;
    assert_eq!(v["nightly_enabled"], false);
    assert_eq!(v["checkins_enabled"], true);

    let raw = std::fs::read_to_string(cfg.path().join("users/aki/user.toml")).unwrap();
    assert!(raw.contains("nightly_enabled = false"), "unexpected file: {raw}");
    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["nightly_enabled"], false);
}

#[tokio::test]
async fn a_test_account_starts_with_its_background_features_off() {
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_and_state().await;
    {
        let conn = state.db.lock().unwrap();
        note_server::auth::set_category(&conn, "aki", "test").unwrap();
    }
    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["category"], "test");
    assert_eq!(v["nightly_enabled"], false);
    assert_eq!(v["checkins_enabled"], false);
}

#[tokio::test]
async fn the_pomodoro_settings_round_trip_and_hold_their_range() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let v = json(app.clone().oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["pomodoro_enabled"], false);
    assert_eq!(v["pomodoro_work_min"], 25);
    assert_eq!(v["pomodoro_break_min"], 5);

    let saved = json(
        app.clone()
            .oneshot(put(
                &cookie,
                r#"{"pomodoro_enabled":true,"pomodoro_work_min":50,"pomodoro_break_min":10}"#,
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(saved["pomodoro_enabled"], true);
    assert_eq!(saved["pomodoro_work_min"], 50);
    assert_eq!(saved["pomodoro_break_min"], 10);

    for bad in [r#"{"pomodoro_work_min":4}"#, r#"{"pomodoro_work_min":121}"#,
                r#"{"pomodoro_break_min":0}"#, r#"{"pomodoro_break_min":61}"#] {
        let res = app.clone().oneshot(put(&cookie, bad)).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{bad}");
    }
    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["pomodoro_work_min"], 50, "a refused write changes nothing");
}

#[tokio::test]
async fn the_device_zone_switch_defaults_on_and_round_trips() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let v = json(app.clone().oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["timezone_auto"], true);

    let res = app.clone().oneshot(put(&cookie, r#"{"timezone_auto":false}"#)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["timezone_auto"], false);
}

#[tokio::test]
async fn the_session_end_notice_is_on_until_turned_off() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let v = json(app.clone().oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["session_end_notify"], true);
    let saved = json(app.clone().oneshot(put(&cookie, r#"{"session_end_notify":false}"#)).await.unwrap()).await;
    assert_eq!(saved["session_end_notify"], false);
    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["session_end_notify"], false);
}

#[tokio::test]
async fn an_overrun_wakes_the_agent_only_once_turned_on() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let v = json(app.clone().oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["overrun_wakes"], false);
    let saved = json(app.clone().oneshot(put(&cookie, r#"{"overrun_wakes":true}"#)).await.unwrap()).await;
    assert_eq!(saved["overrun_wakes"], true);
    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["overrun_wakes"], true);
}

#[tokio::test]
async fn idle_nudges_are_a_setting_that_zero_turns_off() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let v = json(app.clone().oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["idle_nudge_min"], 20);

    let res = app.clone().oneshot(put(&cookie, r#"{"idle_nudge_min":0}"#)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(json(res).await["idle_nudge_min"], 0);

    let res = app.clone().oneshot(put(&cookie, r#"{"idle_nudge_min":241}"#)).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json(res).await["error"], "idle_nudge_min must be 0 to 240");

    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["idle_nudge_min"], 0);
}

#[tokio::test]
async fn the_morning_ends_at_eleven_until_it_is_moved() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let v = json(app.clone().oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["morning_until"], "11:00");

    let res = app.clone().oneshot(put(&cookie, r#"{"morning_until":"09:45"}"#)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(json(res).await["morning_until"], "09:45");

    let res = app.clone().oneshot(put(&cookie, r#"{"morning_until":"9:45"}"#)).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["morning_until"], "09:45");
}

#[tokio::test]
async fn the_language_follows_the_browser_until_it_is_chosen() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let v = json(app.clone().oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["language"], "");

    let res = app.clone().oneshot(put(&cookie, r#"{"language":"ja"}"#)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(json(res).await["language"], "ja");

    let res = app.clone().oneshot(put(&cookie, r#"{"language":"fr"}"#)).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json(res).await["error"], "言語は空欄、en、ja のいずれかにしてください");

    let v = json(app.clone().oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["language"], "ja");

    let res = app.oneshot(put(&cookie, r#"{"language":""}"#)).await.unwrap();
    assert_eq!(json(res).await["language"], "");
}

#[tokio::test]
async fn a_signed_in_request_leaves_its_browser_language_for_background_text() {
    use note_server::text::Lang;
    let (app, cookie, cfg) = common::app_with_logged_in_user().await;
    assert_eq!(Lang::for_user(cfg.path(), "aki"), Lang::En);
    let req = Request::get("/api/settings")
        .header(header::COOKIE, &cookie)
        .header(header::ACCEPT_LANGUAGE, "ja-JP,ja;q=0.9,en;q=0.8")
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.clone().oneshot(req).await.unwrap().status(), StatusCode::OK);
    assert_eq!(Lang::for_user(cfg.path(), "aki"), Lang::Ja);

    app.clone().oneshot(put(&cookie, r#"{"language":"en"}"#)).await.unwrap();
    assert_eq!(Lang::for_user(cfg.path(), "aki"), Lang::En);
}

#[tokio::test]
async fn a_new_language_starts_on_its_default_voice() {
    let (app, cookie, cfg) = common::app_with_logged_in_user().await;
    write(cfg.path(), "users/aki/user.toml", "voice_voice = \"bm_george\"\n");
    let v = json(app.clone().oneshot(put(&cookie, r#"{"language":""}"#)).await.unwrap()).await;
    assert_eq!(v["voice_voice"], "bm_george", "an unchanged language keeps the voice");
    let v = json(app.oneshot(put(&cookie, r#"{"language":"ja"}"#)).await.unwrap()).await;
    assert_eq!(v["voice_voice"], "");
}

#[tokio::test]
async fn an_error_reads_in_the_language_of_its_reader() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let bad = r#"{"nightly_time":"7:30"}"#;
    let res = app.clone().oneshot(put(&cookie, bad)).await.unwrap();
    assert_eq!(json(res).await["error"], "nightly_time must be a zero-padded 24-hour HH:MM");

    let mut req = put(&cookie, bad);
    req.headers_mut().insert(header::ACCEPT_LANGUAGE, "ja-JP,ja;q=0.9".parse().unwrap());
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json(res).await["error"], "夜の処理の時刻は24時間表記のHH:MM（例 07:30）にしてください");

    app.clone().oneshot(put(&cookie, r#"{"language":"en"}"#)).await.unwrap();
    let mut req = put(&cookie, bad);
    req.headers_mut().insert(header::ACCEPT_LANGUAGE, "ja".parse().unwrap());
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(json(res).await["error"], "nightly_time must be a zero-padded 24-hour HH:MM", "the setting outranks the browser");
}

/// Following the user to another zone keeps every check Note laid at the
/// instant it was laid for; the template's own rows keep their clock time.
#[tokio::test]
async fn a_zone_change_keeps_pending_checks_at_their_instant() {
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_and_state().await;
    let day = jiff::Timestamp::now()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date()
        .checked_add(jiff::Span::new().days(2))
        .unwrap()
        .to_string();
    let (agent, template) = {
        let conn = state.db();
        let uid: i64 = conn
            .query_row("SELECT id FROM users WHERE username = 'aki'", [], |r| r.get(0))
            .unwrap();
        conn.execute("INSERT INTO plans (user_id, date, created_at) VALUES (?1, ?2, 'x')", (uid, &day))
            .unwrap();
        let plan = conn.last_insert_rowid();
        let add = |wall: &str, origin: &str| {
            conn.execute(
                "INSERT INTO events (plan_id, kind, wall_time, orig_wall_time, origin)
                 VALUES (?1, 'trigger', ?2, ?2, ?3)",
                (plan, wall, origin),
            )
            .unwrap();
            conn.last_insert_rowid()
        };
        (add("11:00", "agent"), add("21:30", "template"))
    };
    let res = app.oneshot(put(&cookie, r#"{"timezone":"Asia/Tokyo"}"#)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let conn = state.db();
    let placed = |id: i64| -> (String, String) {
        conn.query_row(
            "SELECT p.date, e.wall_time FROM events e JOIN plans p ON p.id = e.plan_id WHERE e.id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };
    assert_eq!(placed(agent), (day.clone(), "20:00".to_string()));
    assert_eq!(placed(template), (day, "21:30".to_string()));
}

#[tokio::test]
async fn tuning_reads_the_shipped_values_and_saves_only_what_is_in_range() {
    let (app, cookie, cfg) = common::app_with_logged_in_user().await;
    let v = json(app.clone().oneshot(get(&cookie)).await.unwrap()).await;
    assert!(v["day_start"].is_string());
    assert_eq!(v["tuning"]["day_end"], "00:00");
    assert_eq!(v["tuning"]["overrun_ask_pct"], 150);
    assert_eq!(v["tuning"]["review_day"], "mon");
    assert_eq!(v["tuning"]["calendar_quiet"], true);

    let body = r#"{"day_start":"07:30","tuning":{"day_end":"03:00","ring_secs":45,"patience":"patient"}}"#;
    let res = app.clone().oneshot(put(&cookie, body)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let v = json(res).await;
    assert_eq!((v["day_start"].as_str(), v["tuning"]["day_end"].as_str()), (Some("07:30"), Some("03:00")));
    assert_eq!(v["tuning"]["ring_secs"], 45);
    let saved = std::fs::read_to_string(cfg.path().join("users/aki/user.toml")).unwrap();
    assert!(saved.contains("[tuning]") && saved.contains("ring_secs = 45"), "{saved}");

    let res = app.clone().oneshot(put(&cookie, r#"{"tuning":{"ring_secs":500}}"#)).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json(res).await["error"], "tuning.ring_secs must be 10 to 120");
    let res = app.clone().oneshot(put(&cookie, r#"{"tuning":{"day_end":"08:00"}}"#)).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let res = app.clone().oneshot(put(&cookie, r#"{"tuning":{"bogus":1}}"#)).await.unwrap();
    assert!(res.status().is_client_error());

    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!(v["tuning"]["ring_secs"], 45);
}

#[tokio::test]
async fn the_morning_brief_cannot_fall_before_the_days_end() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let res = app.clone().oneshot(put(&cookie, r#"{"tuning":{"day_end":"03:00"}}"#)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let res = app.clone().oneshot(put(&cookie, r#"{"brief_time":"02:30"}"#)).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json(res).await["error"], "brief_time must not be earlier than the day's end, 03:00");
    let res = app.clone().oneshot(put(&cookie, r#"{"brief_time":"03:00"}"#)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    let res = app.clone().oneshot(put(&cookie, r#"{"tuning":{"day_end":"04:00"}}"#)).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json(res).await["error"], "tuning.day_end must not be later than the morning brief, 03:00");
    let res = app.clone().oneshot(put(&cookie, r#"{"brief_time":"07:00","tuning":{"day_end":"04:00"}}"#)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let res = app.clone().oneshot(put(&cookie, r#"{"brief_time":"","tuning":{"day_end":"06:00"}}"#)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK, "no brief, no bound");
    let v = json(app.oneshot(get(&cookie)).await.unwrap()).await;
    assert_eq!((v["brief_time"].as_str(), v["tuning"]["day_end"].as_str()), (Some(""), Some("06:00")));
}
