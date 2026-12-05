mod common;
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use http_body_util::BodyExt;
use note_server::providers::{mock::MockLLM, ChatResponse, ToolCall};
use std::sync::Arc;
use tower::ServiceExt;

#[tokio::test]
async fn talk_runs_a_session_and_returns_the_reply() {
    let llm = Arc::new(MockLLM::scripted(vec![
        ChatResponse {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: "c1".into(),
                name: "task_save".into(),
                args: r#"{"tasks":[{"title":"call mom"}]}"#.into(),
            }],
        },
        ChatResponse { text: "done — added call mom".into(), tool_calls: vec![] },
        ChatResponse { text: "anything else?".into(), tool_calls: vec![] },
    ]));
    let (app, cookie, _cfg) = common::app_with_logged_in_user_and_llm(llm).await;

    let res = app
        .clone()
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"message":"remind me to call mom"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["reply"], "done — added call mom");

    // the finished session must have released its gate slot
    let res = app
        .clone()
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"message":"thanks"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    let res = app
        .clone()
        .oneshot(
            Request::get("/api/tasks")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v[0]["title"], "call mom");
}

#[tokio::test]
async fn empty_message_is_400_and_no_cookie_is_401() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let res = app
        .clone()
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"message":"   "}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(v["error"].as_str().unwrap().contains("non-blank"));

    let res = app
        .oneshot(
            Request::post("/api/talk")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"message":"hi"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn concurrent_talk_for_same_user_is_conflict() {
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_and_state().await;
    let user_id: i64 = {
        let conn = state.db.lock().unwrap();
        conn.query_row("SELECT id FROM users LIMIT 1", [], |r| r.get(0)).unwrap()
    };
    let _permit = state.talk_gate.clone().try_enter(user_id).unwrap();
    let res = app
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"message":"hi"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["error"], "a reply is already in progress");
}

#[tokio::test]
async fn talk_at_global_capacity_is_service_unavailable() {
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_and_state().await;
    let permits: Vec<_> = (0..note_server::MAX_CONCURRENT_TALKS)
        .map(|i| state.talk_gate.try_enter(-1 - i as i64).unwrap())
        .collect();
    let res = app
        .clone()
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"message":"hi"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(res.headers()[header::RETRY_AFTER], "5");

    // the rejected user was rolled back out of the active set
    drop(permits);
    let res = app
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"message":"hi"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
}

struct FailingLLM;
impl note_server::providers::LLMProvider for FailingLLM {
    fn chat(
        &self,
        _: &note_server::providers::ChatRequest,
    ) -> anyhow::Result<note_server::providers::ChatResponse> {
        anyhow::bail!("provider down")
    }
}

/// The provider took the configured model down.
struct RetiredModel;
impl note_server::providers::LLMProvider for RetiredModel {
    fn chat(
        &self,
        _: &note_server::providers::ChatRequest,
    ) -> anyhow::Result<note_server::providers::ChatResponse> {
        let body = r#"{"error":{"message":"No endpoints found for stealth/space-bunny-alpha.","code":404}}"#;
        let message = format!("openai request failed: status 404: {body} at https://openrouter.ai/api/v1");
        Err(note_server::providers::ProviderError::status(404, body, message).into())
    }
}

async fn failed_talk(app: &axum::Router, cookie: &str, accept_language: &str) -> serde_json::Value {
    let res = app
        .clone()
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT_LANGUAGE, accept_language)
                .body(Body::from(r#"{"message":"hello"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn a_failed_turn_says_why_in_the_readers_language() {
    let (app, admin, state, _cfg) =
        common::app_with_logged_in_user_llm_and_state(Arc::new(RetiredModel)).await;
    {
        let conn = state.db.lock().unwrap();
        note_server::auth::create_user(&conn, "bo", "pw", false).unwrap();
    }
    let member = common::login(&app, "bo", "pw").await;

    let en = failed_talk(&app, &member, "en-US").await;
    assert_eq!(en["reason"], "model_unavailable");
    assert_eq!(en["error"], "The AI model isn't available. Check the model setting.");
    assert!(en.get("detail").is_none(), "a member never sees the provider's words: {en}");

    let ja = failed_talk(&app, &member, "ja-JP").await;
    assert_eq!(ja["reason"], "model_unavailable");
    assert_eq!(ja["error"], "AIモデルが見つかりません。モデルの設定を確認してください。");

    let detail = failed_talk(&app, &admin, "en").await["detail"].as_str().unwrap().to_string();
    assert!(detail.contains("No endpoints found for stealth/space-bunny-alpha."), "{detail}");
    assert!(!detail.contains("openrouter.ai"), "URLs are masked: {detail}");
}

#[tokio::test]
async fn provider_failure_is_bad_gateway_and_logged() {
    let (app, cookie, state, _cfg) =
        common::app_with_logged_in_user_llm_and_state(Arc::new(FailingLLM)).await;
    let res = app
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"message":"hello"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["reason"], "internal");
    assert_eq!(v["error"], "Something went wrong inside Note.");

    let logged: i64 = {
        let conn = state.db.lock().unwrap();
        conn.query_row("SELECT COUNT(*) FROM event_log WHERE kind='talk_error'", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(logged, 1);
}

#[tokio::test]
async fn a_message_over_the_users_limit_is_too_large_and_the_limit_is_tunable() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    let send = |message: String| {
        Request::post("/api/talk")
            .header(header::COOKIE, &cookie)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::json!({ "message": message }).to_string()))
            .unwrap()
    };
    let big = "a".repeat(16 * 1024 + 1);
    let res = app.clone().oneshot(send(big.clone())).await.unwrap();
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["max_bytes"], 16384);
    assert!(v["error"].as_str().unwrap().contains("16384"));

    let tune = Request::put("/api/settings")
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"tuning":{"message_max_bytes":65535}}"#))
        .unwrap();
    assert_eq!(app.clone().oneshot(tune).await.unwrap().status(), StatusCode::OK);
    let res = app.clone().oneshot(send(big)).await.unwrap();
    assert_ne!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let res = app.oneshot(send("a".repeat(65_536))).await.unwrap();
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn blank_reply_is_replaced_with_the_canned_line_and_persisted_as_such() {
    let blank = ChatResponse { text: "   ".into(), tool_calls: vec![] };
    let llm = Arc::new(MockLLM::scripted(vec![blank.clone(), blank]));
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_llm_and_state(llm).await;
    let res = app
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"message":"hi"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["reply"], note_server::text::empty_reply(note_server::text::Lang::En));

    let persisted: String = {
        let conn = state.db.lock().unwrap();
        conn.query_row(
            "SELECT content FROM talk_messages WHERE role = 'assistant'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(persisted, note_server::text::empty_reply(note_server::text::Lang::En));
}

#[tokio::test]
async fn talk_persists_the_exchange_and_surfaces_tool_steps() {
    type MsgRow = (String, String, Option<String>, Option<String>, bool);
    let llm = Arc::new(MockLLM::scripted(vec![
        ChatResponse {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: "c1".into(),
                name: "task_save".into(),
                args: r#"{"tasks":[{"title":"call mom"}]}"#.into(),
            }],
        },
        ChatResponse { text: "done — added call mom".into(), tool_calls: vec![] },
    ]));
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_llm_and_state(llm).await;

    let res = app
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"message":"remind me to call mom"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let conv_id = v["conversation_id"].as_i64().unwrap();
    assert_eq!(v["reply"], "done — added call mom");
    let steps = v["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0]["name"], "task_save");
    assert_eq!(steps[0]["args"], r#"{"tasks":[{"title":"call mom"}]}"#);
    assert!(steps[0]["result"].as_str().unwrap().contains("saved"));
    assert_eq!(steps[0]["is_error"], false);

    let conn = state.db.lock().unwrap();
    let title: String = conn
        .query_row("SELECT title FROM conversations WHERE id = ?1", [conv_id], |r| r.get(0))
        .unwrap();
    assert_eq!(title, "remind me to call mom");
    let mut stmt = conn
        .prepare(
            "SELECT role, content, tool_name, tool_args, is_error
             FROM talk_messages WHERE conversation_id = ?1 ORDER BY id",
        )
        .unwrap();
    let rows: Vec<MsgRow> = stmt
        .query_map([conv_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].0, "user");
    assert_eq!(rows[0].1, "remind me to call mom");
    assert!(rows[0].2.is_none());
    assert_eq!(rows[1].0, "tool");
    assert!(rows[1].1.contains("saved"));
    assert_eq!(rows[1].2.as_deref(), Some("task_save"));
    assert_eq!(rows[1].3.as_deref(), Some(r#"{"tasks":[{"title":"call mom"}]}"#));
    assert!(!rows[1].4);
    assert_eq!(rows[2].0, "assistant");
    assert_eq!(rows[2].1, "done — added call mom");
}

#[tokio::test]
async fn multiple_tool_calls_keep_call_order_in_steps_and_rows() {
    let llm = Arc::new(MockLLM::scripted(vec![
        ChatResponse {
            text: String::new(),
            tool_calls: vec![
                ToolCall {
                    id: "c1".into(),
                    name: "task_save".into(),
                    args: r#"{"tasks":[{"title":"call mom"}]}"#.into(),
                },
                ToolCall { id: "c2".into(), name: "nightly_notes_write".into(), args: "{}".into() },
            ],
        },
        ChatResponse { text: "one worked, one didn't".into(), tool_calls: vec![] },
    ]));
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_llm_and_state(llm).await;

    let res = app
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"message":"call mom and book it"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let steps = v["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0]["name"], "task_save");
    assert_eq!(steps[0]["is_error"], false);
    // nightly_notes_write is forbidden on the talk surface, so the error reaches the wire
    assert_eq!(steps[1]["name"], "nightly_notes_write");
    assert_eq!(steps[1]["is_error"], true);

    let conn = state.db.lock().unwrap();
    let mut stmt = conn
        .prepare("SELECT role, tool_name FROM talk_messages ORDER BY id")
        .unwrap();
    let rows: Vec<(String, Option<String>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let rows: Vec<(&str, Option<&str>)> =
        rows.iter().map(|(r, t)| (r.as_str(), t.as_deref())).collect();
    assert_eq!(
        rows,
        vec![
            ("user", None),
            ("tool", Some("task_save")),
            ("tool", Some("nightly_notes_write")),
            ("assistant", None),
        ]
    );
}

#[tokio::test]
async fn bad_conversation_at_global_capacity_is_404_not_503() {
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_and_state().await;
    let _permits: Vec<_> = (0..note_server::MAX_CONCURRENT_TALKS)
        .map(|i| state.talk_gate.try_enter(-1 - i as i64).unwrap())
        .collect();
    let res = app
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"message":"hi","conversation_id":9999}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["error"], "conversation not found");
}

#[tokio::test]
async fn second_post_with_the_conversation_id_replays_history() {
    use note_server::providers::Message;
    let llm = Arc::new(MockLLM::scripted(vec![
        ChatResponse { text: "hello aki".into(), tool_calls: vec![] },
        ChatResponse { text: "still here".into(), tool_calls: vec![] },
    ]));
    let (app, cookie, _state, _cfg) =
        common::app_with_logged_in_user_llm_and_state(llm.clone()).await;

    let res = app
        .clone()
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"message":"hi there"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let conv_id = v["conversation_id"].as_i64().unwrap();

    let res = app
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({ "message": "you there?", "conversation_id": conv_id })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["conversation_id"].as_i64().unwrap(), conv_id);
    assert_eq!(v["reply"], "still here");

    let seen = llm.seen();
    assert_eq!(seen[0].n_messages, 2);
    assert_eq!(seen[1].n_messages, 4);
    assert!(matches!(&seen[1].messages[0], Message::User(t) if t == "hi there"));
    assert!(matches!(&seen[1].messages[1], Message::Assistant { text, .. } if text == "hello aki"));
    assert!(matches!(&seen[1].messages[2], Message::User(t) if t.starts_with("<context>")));
    assert!(matches!(&seen[1].messages[3], Message::User(t) if t == "you there?"));
}

#[tokio::test]
async fn a_thread_longer_than_the_window_carries_its_summary_into_the_prompt() {
    use note_server::talk;
    let llm = Arc::new(MockLLM::scripted(vec![ChatResponse {
        text: "still here".into(),
        tool_calls: vec![],
    }]));
    let (app, cookie, state, _cfg) =
        common::app_with_logged_in_user_llm_and_state(llm.clone()).await;
    let at: jiff::Timestamp = "2026-09-17T09:00:00Z".parse().unwrap();
    let id = {
        let conn = state.db();
        let id = talk::create(&conn, 1, "the essay", at).unwrap();
        for i in 0..50 {
            talk::append_text(&conn, id, "user", &format!("turn {i}"), at).unwrap();
        }
        talk::store_summary(&conn, id, "Aki worked through the essay outline.", 10, at).unwrap();
        id
    };

    let res = app
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({ "message": "you there?", "conversation_id": id })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let seen = &llm.seen()[0];
    assert_eq!(seen.n_messages, 34 + 2, "the window starts on a step: turns 16 to 49");
    assert!(matches!(&seen.messages[0], note_server::providers::Message::User(t) if t == "turn 16"));
    let note_server::providers::Message::User(context) = &seen.messages[34] else { panic!("{:?}", seen.messages) };
    assert!(context.contains("Earlier in this conversation: Aki worked through the essay outline."), "{context}");
}

#[tokio::test]
async fn a_short_thread_needs_no_summary_in_the_prompt() {
    use note_server::talk;
    let llm = Arc::new(MockLLM::scripted(vec![ChatResponse {
        text: "still here".into(),
        tool_calls: vec![],
    }]));
    let (app, cookie, state, _cfg) =
        common::app_with_logged_in_user_llm_and_state(llm.clone()).await;
    let at: jiff::Timestamp = "2026-09-17T09:00:00Z".parse().unwrap();
    let id = {
        let conn = state.db();
        let id = talk::create(&conn, 1, "the essay", at).unwrap();
        talk::append_text(&conn, id, "user", "the essay is due friday", at).unwrap();
        talk::store_summary(&conn, id, "Aki brought the Friday essay.", 1, at).unwrap();
        id
    };

    let res = app
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({ "message": "you there?", "conversation_id": id })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(!format!("{:?}", llm.seen()[0].messages).contains("Earlier in this conversation"));
}

#[tokio::test]
async fn absent_or_unowned_conversation_is_404_and_nothing_persisted() {
    let llm = Arc::new(MockLLM::scripted(vec![ChatResponse {
        text: "should never run".into(),
        tool_calls: vec![],
    }]));
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_llm_and_state(llm).await;
    let other_conv: i64 = {
        let conn = state.db.lock().unwrap();
        note_server::auth::create_user(&conn, "bo", "pw", false).unwrap();
        let bo_id: i64 = conn
            .query_row("SELECT id FROM users WHERE username = 'bo'", [], |r| r.get(0))
            .unwrap();
        note_server::talk::create(&conn, bo_id, "bo's chat", jiff::Timestamp::now()).unwrap()
    };

    for conv_id in [9999, other_conv] {
        let res = app
            .clone()
            .oneshot(
                Request::post("/api/talk")
                    .header(header::COOKIE, &cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "message": "hi", "conversation_id": conv_id })
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        let body = res.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["error"], "conversation not found");
    }

    let conn = state.db.lock().unwrap();
    let messages: i64 = conn
        .query_row("SELECT COUNT(*) FROM talk_messages", [], |r| r.get(0))
        .unwrap();
    assert_eq!(messages, 0);
    let conversations: i64 = conn
        .query_row("SELECT COUNT(*) FROM conversations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(conversations, 1);
}

#[tokio::test]
async fn failed_session_persists_nothing() {
    let (app, cookie, state, _cfg) =
        common::app_with_logged_in_user_llm_and_state(Arc::new(FailingLLM)).await;
    let res = app
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"message":"hello"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);

    let conn = state.db.lock().unwrap();
    let conversations: i64 = conn
        .query_row("SELECT COUNT(*) FROM conversations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(conversations, 0);
    let messages: i64 = conn
        .query_row("SELECT COUNT(*) FROM talk_messages", [], |r| r.get(0))
        .unwrap();
    assert_eq!(messages, 0);
}

#[tokio::test]
async fn the_daily_session_cap_refuses_a_talk_turn() {
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_and_state().await;
    {
        let conn = state.db.lock().unwrap();
        for _ in 0..state.agent_sessions_per_day {
            note_server::log::record(&conn, Some(1), "agent_session", "kind=Talk").unwrap();
        }
    }
    let res = app
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"message":"hi"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["error"], "daily session limit reached");
}

async fn talk_status(app: &axum::Router, cookie: &str) -> StatusCode {
    app.clone()
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"message":"hi"}"#))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn a_zero_cap_lifts_the_daily_limit() {
    let (_app, cookie, mut state, _cfg) = common::app_with_logged_in_user_and_state().await;
    {
        let conn = state.db.lock().unwrap();
        note_server::log::record(&conn, Some(1), "agent_session", "kind=Talk").unwrap();
    }
    state.agent_sessions_per_day = 1;
    assert_eq!(
        talk_status(&note_server::api::router(state.clone()), &cookie).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    state.agent_sessions_per_day = 0;
    assert_eq!(talk_status(&note_server::api::router(state), &cookie).await, StatusCode::OK);
}

#[tokio::test]
async fn talk_returns_timing_and_the_transcript_keeps_the_trace() {
    let llm = Arc::new(
        MockLLM::scripted(vec![
            ChatResponse {
                text: String::new(),
                tool_calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "task_save".into(),
                    args: r#"{"tasks":[{"title":"call mom"}]}"#.into(),
                }],
            },
            ChatResponse { text: "done".into(), tool_calls: vec![] },
        ])
        .thinking(vec!["a task first", "now the reply"]),
    );
    let (app, cookie, _cfg) = common::app_with_logged_in_user_and_llm(llm).await;

    let res = app
        .clone()
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"message":"remind me to call mom"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let conv_id = v["conversation_id"].as_i64().unwrap();
    assert!(v["thought_ms"].as_i64().unwrap() >= 0, "{}", v["thought_ms"]);
    assert_eq!(v["steps"][0]["thinking"], "a task first");
    assert_eq!(v["reasoning"], "now the reply", "the outcome keeps the round that answered");

    let res = app
        .oneshot(
            Request::get(format!("/api/conversations/{conv_id}/messages"))
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let rows: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 3);
    // a tool row stays ahead of the assistant row it belongs to
    assert_eq!(rows[0]["role"], "user");
    assert_eq!(rows[1]["role"], "tool");
    assert_eq!(rows[2]["role"], "assistant");
    assert!(rows[0]["reasoning"].is_null());
    assert_eq!(rows[1]["reasoning"], "a task first", "the call carries the round that made it");
    assert_eq!(rows[2]["reasoning"], "now the reply");
    assert_eq!(rows[2]["thought_ms"], v["thought_ms"]);
}

/// Answers once `open` is sent to, so a test can look at a turn mid-flight; `fails` makes the answer an error.
struct GatedLLM(std::sync::Mutex<std::sync::mpsc::Receiver<()>>, bool);
impl note_server::providers::LLMProvider for GatedLLM {
    fn chat(
        &self,
        _: &note_server::providers::ChatRequest,
    ) -> anyhow::Result<note_server::providers::ChatResponse> {
        self.0.lock().unwrap().recv()?;
        anyhow::ensure!(!self.1, "provider down");
        Ok(ChatResponse { text: "on it".into(), tool_calls: vec![] })
    }
}

async fn get_json(app: &axum::Router, cookie: &str, uri: &str) -> serde_json::Value {
    let res = app
        .clone()
        .oneshot(Request::get(uri).header(header::COOKIE, cookie).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK, "{uri}");
    let body = res.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_in_flight_shows_in_its_thread_to_its_user_alone() {
    let (open, gate) = std::sync::mpsc::channel();
    let llm = Arc::new(GatedLLM(std::sync::Mutex::new(gate), false));
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_llm_and_state(llm).await;
    {
        let conn = state.db.lock().unwrap();
        note_server::auth::create_user(&conn, "bo", "pw", false).unwrap();
    }
    let bo = common::login(&app, "bo", "pw").await;
    assert_eq!(get_json(&app, &cookie, "/api/talk/live").await, serde_json::Value::Null);

    let sending = {
        let (app, cookie) = (app.clone(), cookie.clone());
        tokio::spawn(async move {
            app.oneshot(
                Request::post("/api/talk")
                    .header(header::COOKIE, &cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"message":"move my run"}"#))
                    .unwrap(),
            )
            .await
            .unwrap()
        })
    };
    let mut live = serde_json::Value::Null;
    for _ in 0..200 {
        live = get_json(&app, &cookie, "/api/talk/live").await;
        if !live.is_null() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let id = live["conversation_id"].as_i64().expect("the turn is live");
    let listed = get_json(&app, &cookie, "/api/conversations").await;
    assert_eq!(listed[0]["id"], id, "the thread is listed before the reply");
    let rows = get_json(&app, &cookie, &format!("/api/conversations/{id}/messages")).await;
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["role"], "user");
    assert_eq!(rows[0]["content"], "move my run");
    assert_eq!(get_json(&app, &bo, "/api/talk/live").await, serde_json::Value::Null);

    open.send(()).unwrap();
    let res = sending.await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(get_json(&app, &cookie, "/api/talk/live").await, serde_json::Value::Null);
    let rows = get_json(&app, &cookie, &format!("/api/conversations/{id}/messages")).await;
    let roles: Vec<_> = rows.as_array().unwrap().iter().map(|r| r["role"].clone()).collect();
    assert_eq!(roles, ["user", "assistant"]);
}

#[tokio::test]
async fn a_failed_turn_in_a_thread_takes_back_only_its_own_message() {
    let (app, cookie, state, _cfg) =
        common::app_with_logged_in_user_llm_and_state(Arc::new(FailingLLM)).await;
    let id = {
        let conn = state.db.lock().unwrap();
        let id = note_server::talk::create(&conn, 1, "chat", jiff::Timestamp::now()).unwrap();
        note_server::talk::append_text(&conn, id, "user", "hi", jiff::Timestamp::now()).unwrap();
        note_server::talk::append_text(&conn, id, "assistant", "hello", jiff::Timestamp::now()).unwrap();
        id
    };
    let res = app
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::json!({ "message": "again", "conversation_id": id }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
    let conn = state.db.lock().unwrap();
    let kept: Vec<String> = conn
        .prepare("SELECT content FROM talk_messages WHERE conversation_id = ?1 ORDER BY id")
        .unwrap()
        .query_map([id], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(kept, ["hi", "hello"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_whose_thread_was_deleted_and_its_id_reused_leaves_the_new_owner_alone() {
    for fails in [false, true] {
        let (open, gate) = std::sync::mpsc::channel();
        let llm = Arc::new(GatedLLM(std::sync::Mutex::new(gate), fails));
        let (app, cookie, state, _cfg) = common::app_with_logged_in_user_llm_and_state(llm).await;
        let sending = {
            let (app, cookie) = (app.clone(), cookie.clone());
            tokio::spawn(async move {
                app.oneshot(
                    Request::post("/api/talk")
                        .header(header::COOKIE, &cookie)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"message":"hi"}"#))
                        .unwrap(),
                )
                .await
                .unwrap()
            })
        };
        let mut live = serde_json::Value::Null;
        for _ in 0..200 {
            live = get_json(&app, &cookie, "/api/talk/live").await;
            if !live.is_null() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let id = live["conversation_id"].as_i64().expect("the turn is live");
        let res = app
            .clone()
            .oneshot(
                Request::delete(format!("/api/conversations/{id}"))
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(res.status().is_success(), "{}", res.status());
        let theirs = {
            let conn = state.db.lock().unwrap();
            note_server::auth::create_user(&conn, "bo", "pw", false).unwrap();
            let bo: i64 = conn.query_row("SELECT id FROM users WHERE username = 'bo'", [], |r| r.get(0)).unwrap();
            let theirs = note_server::talk::create(&conn, bo, "bo's chat", jiff::Timestamp::now()).unwrap();
            note_server::talk::append_text(&conn, theirs, "user", "mine", jiff::Timestamp::now()).unwrap();
            theirs
        };
        assert_eq!(theirs, id, "the deleted id is reused");
        open.send(()).unwrap();
        sending.await.unwrap();
        let conn = state.db.lock().unwrap();
        let kept: Vec<String> = conn
            .prepare("SELECT content FROM talk_messages WHERE conversation_id = ?1 ORDER BY id")
            .unwrap()
            .query_map([theirs], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(kept, ["mine"], "fails: {fails}");
    }
}

fn find_call() -> ToolCall {
    ToolCall { id: "c".into(), name: "memory_find".into(), args: r#"{"query":"x"}"#.into() }
}

/// Its first round asks for a tool call, its second streams "Half " and then nothing until
/// the stream is halted; every later round answers "Fine.".
struct StallingStreamLLM(std::sync::atomic::AtomicUsize);
impl note_server::providers::LLMProvider for StallingStreamLLM {
    fn chat(
        &self,
        _: &note_server::providers::ChatRequest,
    ) -> anyhow::Result<note_server::providers::ChatResponse> {
        Ok(ChatResponse { text: "Fine.".into(), tool_calls: vec![] })
    }

    fn streams(&self) -> bool {
        true
    }

    fn chat_stream(
        &self,
        req: &note_server::providers::ChatRequest,
        _: &note_server::providers::StreamOpts,
        sink: &mut dyn note_server::providers::StreamSink,
    ) -> anyhow::Result<ChatResponse> {
        match self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
            0 => {
                sink.tool_call(&find_call());
                Ok(ChatResponse { text: String::new(), tool_calls: vec![find_call()] })
            }
            1 => {
                sink.text("Half ");
                let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while !sink.halted() {
                    anyhow::ensure!(std::time::Instant::now() < until, "never halted");
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Ok(ChatResponse { text: "Half ".into(), tool_calls: vec![] })
            }
            _ => {
                let resp = self.chat(req)?;
                sink.text(&resp.text);
                Ok(resp)
            }
        }
    }
}

/// Its first round asks for a tool call, its second waits for `open` and asks for another;
/// every later round answers "Fine.".
struct StuckLLM(std::sync::Mutex<std::sync::mpsc::Receiver<()>>, std::sync::atomic::AtomicUsize);
impl note_server::providers::LLMProvider for StuckLLM {
    fn chat(
        &self,
        _: &note_server::providers::ChatRequest,
    ) -> anyhow::Result<note_server::providers::ChatResponse> {
        match self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
            0 => {}
            1 => {
                self.0.lock().unwrap().recv()?;
            }
            _ => return Ok(ChatResponse { text: "Fine.".into(), tool_calls: vec![] }),
        }
        Ok(ChatResponse { text: String::new(), tool_calls: vec![find_call()] })
    }
}

async fn stop_status(app: &axum::Router, cookie: &str, body: serde_json::Value) -> StatusCode {
    app.clone()
        .oneshot(
            Request::post("/api/talk/stop")
                .header(header::COOKIE, cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

async fn post_talk(app: &axum::Router, cookie: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
    let res = app
        .clone()
        .oneshot(
            Request::post("/api/talk")
                .header(header::COOKIE, cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null))
}

/// The thread of the user's live turn once it has sent a frame of `kind`, or any frame for `None`.
async fn live_conversation(app: &axum::Router, cookie: &str, kind: Option<&str>) -> i64 {
    for _ in 0..400 {
        let live = get_json(app, cookie, "/api/talk/live").await;
        let frames = live["frames"].as_array().cloned().unwrap_or_default();
        let seen = kind.is_none_or(|k| frames.iter().any(|f| f["event"]["kind"] == k));
        if let Some(id) = live["conversation_id"].as_i64().filter(|_| seen) {
            return id;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the turn never went live");
}

fn thread_rows(state: &note_server::AppState, id: i64) -> Vec<(String, String)> {
    state
        .db
        .lock()
        .unwrap()
        .prepare("SELECT role, coalesce(tool_name, content) FROM talk_messages WHERE conversation_id = ?1 ORDER BY id")
        .unwrap()
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// Each Talk trace's outcome, the tool calls it counted, and whether its detail names `memory_find`.
fn talk_traces(state: &note_server::AppState) -> Vec<(String, i64, bool)> {
    state
        .db
        .lock()
        .unwrap()
        .prepare("SELECT outcome, tool_calls, detail FROM agent_traces WHERE kind = 'Talk' ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?.contains("memory_find"))))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn row(role: &str, text: &str) -> (String, String) {
    (role.to_string(), text.to_string())
}

#[tokio::test]
async fn a_stop_with_nothing_running_is_a_no_op() {
    let (app, cookie, _cfg) = common::app_with_logged_in_user().await;
    assert_eq!(stop_status(&app, &cookie, serde_json::json!({})).await, StatusCode::NO_CONTENT);
    assert_eq!(stop_status(&app, &cookie, serde_json::json!({"conversation_id": 7})).await, StatusCode::NO_CONTENT);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_stream_keeps_what_it_did_and_said_and_the_next_turn_proceeds() {
    let llm = Arc::new(StallingStreamLLM(Default::default()));
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_llm_and_state(llm).await;
    let sending = {
        let (app, cookie) = (app.clone(), cookie.clone());
        tokio::spawn(async move { post_talk(&app, &cookie, serde_json::json!({"message": "go"})).await })
    };
    let id = live_conversation(&app, &cookie, Some("reply_delta")).await;

    let stopping = tokio::time::timeout(std::time::Duration::from_secs(2), stop_status(&app, &cookie, serde_json::json!({})));
    assert_eq!(stopping.await.expect("the stream ends at once"), StatusCode::NO_CONTENT);
    assert_eq!(get_json(&app, &cookie, "/api/talk/live").await, serde_json::Value::Null);
    let (status, v) = sending.await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["reply"], "Half\n\n(Stopped)");
    assert_eq!(v["steps"][0]["name"], "memory_find");
    assert_eq!(stop_status(&app, &cookie, serde_json::json!({"conversation_id": id})).await, StatusCode::NO_CONTENT);

    let (status, v) = post_talk(&app, &cookie, serde_json::json!({"message": "again", "conversation_id": id})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["reply"], "Fine.");
    assert_eq!(
        thread_rows(&state, id),
        [
            row("user", "go"),
            row("tool", "memory_find"),
            row("assistant", "Half\n\n(Stopped)"),
            row("user", "again"),
            row("assistant", "Fine."),
        ]
    );
    assert_eq!(talk_traces(&state), [("stopped".to_string(), 1, true), ("ok".to_string(), 0, false)]);
}

/// Asks for a tool call, then fails once `open` is sent to.
struct FailsAfterAStep(std::sync::Mutex<std::sync::mpsc::Receiver<()>>, std::sync::atomic::AtomicUsize);
impl note_server::providers::LLMProvider for FailsAfterAStep {
    fn chat(
        &self,
        _: &note_server::providers::ChatRequest,
    ) -> anyhow::Result<note_server::providers::ChatResponse> {
        if self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            return Ok(ChatResponse { text: String::new(), tool_calls: vec![find_call()] });
        }
        self.0.lock().unwrap().recv()?;
        anyhow::bail!("provider down")
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_turn_takes_back_only_the_rows_it_wrote() {
    let (open, gate) = std::sync::mpsc::channel();
    let llm = Arc::new(FailsAfterAStep(std::sync::Mutex::new(gate), Default::default()));
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_llm_and_state(llm).await;
    let id = {
        let conn = state.db.lock().unwrap();
        let id = note_server::talk::create(&conn, 1, "chat", jiff::Timestamp::now()).unwrap();
        note_server::talk::append_text(&conn, id, "user", "hi", jiff::Timestamp::now()).unwrap();
        id
    };
    let sending = {
        let (app, cookie) = (app.clone(), cookie.clone());
        tokio::spawn(async move { post_talk(&app, &cookie, serde_json::json!({"message": "go", "conversation_id": id})).await })
    };
    live_conversation(&app, &cookie, Some("tool_result")).await;
    {
        let conn = state.db.lock().unwrap();
        note_server::talk::append_text(&conn, id, "assistant", "a session ran long", jiff::Timestamp::now()).unwrap();
    }
    open.send(()).unwrap();
    let (status, _) = sending.await.unwrap();
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(thread_rows(&state, id), [row("user", "hi"), row("assistant", "a session ran long")]);
}

#[tokio::test(flavor = "multi_thread")]
async fn each_step_is_in_the_thread_while_the_turn_still_runs_and_only_once() {
    let (open, gate) = std::sync::mpsc::channel();
    let llm = Arc::new(StuckLLM(std::sync::Mutex::new(gate), Default::default()));
    let (app, cookie, state, _cfg) = common::app_with_logged_in_user_llm_and_state(llm).await;
    let sending = {
        let (app, cookie) = (app.clone(), cookie.clone());
        tokio::spawn(async move { post_talk(&app, &cookie, serde_json::json!({"message": "look"})).await })
    };
    let id = live_conversation(&app, &cookie, Some("tool_result")).await;
    assert_eq!(thread_rows(&state, id), [row("user", "look"), row("tool", "memory_find")]);

    open.send(()).unwrap();
    let (status, v) = sending.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["steps"].as_array().unwrap().len(), 2);
    assert_eq!(
        thread_rows(&state, id),
        [row("user", "look"), row("tool", "memory_find"), row("tool", "memory_find"), row("assistant", "Fine.")]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_stuck_past_the_grace_is_let_go_with_what_it_did_and_frees_its_user() {
    let (open, gate) = std::sync::mpsc::channel();
    let llm = Arc::new(StuckLLM(std::sync::Mutex::new(gate), Default::default()));
    let (app, cookie, state, _cfg) = common::app_with_stop_grace(llm, std::time::Duration::from_millis(200)).await;
    {
        let conn = state.db.lock().unwrap();
        note_server::auth::create_user(&conn, "bo", "pw", false).unwrap();
    }
    let bo = common::login(&app, "bo", "pw").await;
    let (_, mut frames) = state.hub.register(1).unwrap();
    let sending = {
        let (app, cookie) = (app.clone(), cookie.clone());
        tokio::spawn(async move { post_talk(&app, &cookie, serde_json::json!({"message": "loop"})).await })
    };
    let id = live_conversation(&app, &cookie, Some("tool_result")).await;

    assert_eq!(stop_status(&app, &bo, serde_json::json!({})).await, StatusCode::NO_CONTENT);
    assert_eq!(stop_status(&app, &cookie, serde_json::json!({"conversation_id": id + 1})).await, StatusCode::NO_CONTENT);
    assert_eq!(live_conversation(&app, &cookie, None).await, id, "another user's stop, or another thread's, leaves the turn alone");

    assert_eq!(stop_status(&app, &cookie, serde_json::json!({"conversation_id": id})).await, StatusCode::NO_CONTENT);
    assert_eq!(get_json(&app, &cookie, "/api/talk/live").await, serde_json::Value::Null);
    let done = loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), frames.recv())
            .await
            .expect("talk_done arrives")
            .unwrap();
        let frame: serde_json::Value = serde_json::from_str(&frame).unwrap();
        if frame["type"] == "talk_done" {
            break frame;
        }
    };
    assert_eq!(done["conversation_id"], id);
    assert!(done.get("failure").is_none(), "{done}");

    let (status, v) = post_talk(&app, &cookie, serde_json::json!({"message": "again", "conversation_id": id})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["reply"], "Fine.");
    assert_eq!(
        state.talk_gate.available(),
        note_server::MAX_CONCURRENT_TALKS - 1,
        "the session let go still holds its global slot while it runs"
    );

    open.send(()).unwrap();
    let (status, v) = sending.await.unwrap();
    assert_eq!((status, v["reason"].as_str()), (StatusCode::CONFLICT, Some("stopped")), "{v}");
    assert_eq!(state.talk_gate.available(), note_server::MAX_CONCURRENT_TALKS);
    assert_eq!(
        thread_rows(&state, id),
        [
            row("user", "loop"),
            row("tool", "memory_find"),
            row("assistant", "(Stopped)"),
            row("user", "again"),
            row("assistant", "Fine."),
        ],
        "the session let go keeps what it did before and nothing after"
    );
    let traces = talk_traces(&state);
    assert!(traces.contains(&("stopped".to_string(), 1, true)), "{traces:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_outlasting_the_hold_answers_pending_and_ends_on_the_socket() {
    for fails in [false, true] {
        let (open, gate) = std::sync::mpsc::channel();
        let llm = Arc::new(GatedLLM(std::sync::Mutex::new(gate), fails));
        let (app, cookie, state, _cfg) =
            common::app_with_talk_hold(llm, std::time::Duration::from_millis(100)).await;
        let (_, mut frames) = state.hub.register(1).unwrap();
        let res = app
            .clone()
            .oneshot(
                Request::post("/api/talk")
                    .header(header::COOKIE, &cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"message":"a long job"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::ACCEPTED);
        let body: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(body["pending"], true);
        let id = body["conversation_id"].as_i64().unwrap();
        let turn = body["turn"].as_i64().unwrap();

        open.send(()).unwrap();
        let done = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(5), frames.recv())
                .await
                .expect("talk_done arrives")
                .unwrap();
            let frame: serde_json::Value = serde_json::from_str(&frame).unwrap();
            if frame["type"] == "talk_done" {
                break frame;
            }
        };
        assert_eq!(done["conversation_id"], id);
        assert_eq!(done["turn"], turn);
        let rows = state
            .db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM talk_messages WHERE conversation_id = ?1", [id], |r| r.get::<_, i64>(0))
            .unwrap();
        if fails {
            assert!(done["failure"]["error"].as_str().is_some_and(|e| !e.is_empty()), "{done}");
            assert_eq!(rows, 0, "a failed turn takes its message back");
        } else {
            assert!(done.get("failure").is_none(), "{done}");
            assert_eq!(rows, 2);
        }
    }
}
