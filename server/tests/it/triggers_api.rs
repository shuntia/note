use crate::common;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use http_body_util::BodyExt;
use note_server::channels::mock::MockChannel;
use note_server::channels::Channel;
use note_server::providers::mock::MockLLM;
use note_server::providers::{ChatResponse, ToolCall};
use note_server::{api, auth, db, AppState};
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

struct World {
    app: axum::Router,
    cookie: String,
    state: AppState,
    push: Arc<MockChannel>,
    llm: Arc<MockLLM>,
    _cfg: TempDir,
}

/// The users' zone: a fixed offset in which the suite starts around noon, so
/// what it lays a little ahead stays on today and inside the hours calls are
/// taken, whatever time it runs at.
fn zone_name() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        let utc_hour = i32::from(jiff::Timestamp::now().to_zoned(jiff::tz::TimeZone::UTC).hour());
        match 12 - utc_hour {
            0 => "Etc/UTC".to_string(),
            o if o > 0 => format!("Etc/GMT-{o}"),
            o => format!("Etc/GMT+{}", -o),
        }
    })
}

fn zone() -> jiff::tz::TimeZone {
    jiff::tz::TimeZone::get(zone_name()).unwrap()
}

async fn world(script: Vec<ChatResponse>) -> World {
    let cfg = common::config_dir();
    let dir = cfg.path().to_path_buf();
    let defaults = dir.join("defaults/user.toml");
    let with_zone = std::fs::read_to_string(&defaults)
        .unwrap()
        .replace("timezone = \"UTC\"", &format!("timezone = \"{}\"", zone_name()));
    std::fs::write(&defaults, with_zone).unwrap();
    // The day's own routines stay out of these counts: the template lays nothing.
    std::fs::create_dir_all(dir.join("users/aki/templates")).unwrap();
    std::fs::write(dir.join("users/aki/templates/default.toml"), "events = []\n").unwrap();
    let conn = db::open_memory().unwrap();
    auth::create_user(&conn, "aki", "pw", true).unwrap();
    let push = Arc::new(MockChannel::new("mockpush"));
    let llm = Arc::new(MockLLM::scripted(script));
    let ladder: Vec<Arc<dyn Channel>> = vec![push.clone()];
    let state = AppState::new(conn, dir.clone(), dir)
        .with_channels(ladder)
        .with_providers(llm.clone(), None);
    let app = api::router(state.clone());
    let cookie = common::login(&app, "aki", "pw").await;
    World { app, cookie, state, push, llm, _cfg: cfg }
}

fn call(id: &str, name: &str, args: &str) -> ChatResponse {
    ChatResponse {
        text: String::new(),
        tool_calls: vec![ToolCall { id: id.into(), name: name.into(), args: args.into() }],
    }
}

async fn post(w: &World, path: &str, body: &str) -> (StatusCode, serde_json::Value) {
    send(w, Request::post(path), body).await
}

async fn get(w: &World, path: &str) -> (StatusCode, serde_json::Value) {
    send(w, Request::get(path), "").await
}

async fn send(
    w: &World,
    req: axum::http::request::Builder,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    let req = req
        .header(header::COOKIE, &w.cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body(if body.is_empty() { Body::empty() } else { Body::from(body.to_string()) })
        .unwrap();
    let res = w.app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

/// This minute in the users' zone: a trigger laid for it is due and not yet
/// late.
fn this_minute() -> String {
    jiff::Timestamp::now().to_zoned(zone()).strftime("%H:%M").to_string()
}

/// Brings every waiting trigger forward to this minute, so one sweep fires it
/// whatever time the suite runs at: an offset laid late in the day lands on
/// tomorrow's plan, so the plan moves as well as the time.
fn make_due(w: &World) {
    let conn = w.state.db.lock().unwrap();
    let today = jiff::Timestamp::now().to_zoned(zone()).date();
    let plan = note_server::plan::ensure(&conn, &w.state.config_dir, "aki", 1, today).unwrap();
    conn.execute(
        "UPDATE events SET plan_id = ?1, wall_time = ?2 WHERE kind = 'trigger'",
        (plan, this_minute()),
    )
    .unwrap();
}

fn rows<T: rusqlite::types::FromSql>(w: &World, sql: &str) -> Vec<T> {
    let conn = w.state.db.lock().unwrap();
    let mut stmt = conn.prepare(sql).unwrap();
    let out = stmt.query_map([], |r| r.get(0)).unwrap();
    out.collect::<rusqlite::Result<_>>().unwrap()
}

fn logged(w: &World, kind: &str) -> Vec<String> {
    rows(w, &format!("SELECT detail FROM event_log WHERE kind = '{kind}' ORDER BY id"))
}

fn statuses(w: &World) -> Vec<String> {
    rows(w, "SELECT status FROM events WHERE kind = 'trigger' ORDER BY id")
}

/// A session with no planned length, so the only trigger waiting is the
/// midpoint check these tests are about.
async fn start_session(w: &World) -> i64 {
    let (status, body) = post(w, "/api/sessions", r#"{"title":"read the chapter"}"#).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["id"].as_i64().unwrap()
}

#[tokio::test]
async fn a_trigger_that_speaks_lands_in_the_thread_and_on_a_channel() {
    let w = world(vec![call("c1", "say", r#"{"text":"how is the chapter going?","await_min":0}"#)]).await;
    start_session(&w).await;
    make_due(&w);

    note_server::runner::sweep_once(&w.state);

    let seen = w.push.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].1.title, "Note");
    assert_eq!(seen[0].1.body, "how is the chapter going?");
    let event_id = seen[0].1.event_id.expect("the words name the trigger they came from");
    assert_eq!(
        seen[0].1.actions.iter().map(|a| a.data.as_str()).collect::<Vec<_>>(),
        vec![format!("ev:snooze:{event_id}:15")],
        "a trigger that spoke has settled; it can only be asked again"
    );
    let thread = seen[0].1.conversation_id.expect("the words land in a thread");

    let said: Vec<String> = rows(
        &w,
        &format!(
            "SELECT content FROM talk_messages WHERE conversation_id = {thread}
             AND role = 'assistant'"
        ),
    );
    assert_eq!(said, vec!["how is the chapter going?"]);
    let checkin_date: Vec<Option<String>> =
        rows(&w, &format!("SELECT checkin_date FROM conversations WHERE id = {thread}"));
    assert!(checkin_date[0].is_some(), "with no thread of its own it joins the day's");
    assert_eq!(statuses(&w), vec!["done"]);
    assert_eq!(logged(&w, "trigger_said").len(), 1);

    // the session saw the prompt and the work session it belongs to
    let seen = w.llm.seen();
    assert_eq!(seen.len(), 1);
    let opening = format!("{:?}", seen[0].messages.last().unwrap());
    assert!(opening.contains("Progress check on read the chapter."), "{opening}");
    assert!(opening.contains("read the chapter"), "{opening}");
}

#[tokio::test]
async fn a_question_left_without_await_min_waits_for_its_answer() {
    let w = world(vec![call("c1", "say", r#"{"text":"how is the chapter going?"}"#)]).await;
    start_session(&w).await;
    make_due(&w);

    note_server::runner::sweep_once(&w.state);

    assert_eq!(statuses(&w), vec!["done", "pending"]);
    let waiting: Vec<String> = rows(&w, "SELECT origin FROM events WHERE status = 'pending'");
    assert_eq!(waiting, vec![note_server::triggers::AWAIT_ORIGIN]);
}

#[tokio::test]
async fn a_trigger_that_stays_quiet_sends_nothing_and_settles() {
    let w = world(vec![call("c1", "stay_quiet", r#"{"reason":"they answered a minute ago"}"#)]).await;
    start_session(&w).await;
    make_due(&w);

    note_server::runner::sweep_once(&w.state);

    assert!(w.push.seen().is_empty());
    assert_eq!(statuses(&w), vec!["done"]);
    let quiet = logged(&w, "trigger_quiet");
    assert_eq!(quiet.len(), 1);
    assert!(quiet[0].contains("they answered a minute ago"), "{}", quiet[0]);
    let said: Vec<i64> = rows(&w, "SELECT COUNT(*) FROM talk_messages");
    assert_eq!(said, vec![0], "the session's own thread stays empty");
}

#[tokio::test]
async fn a_firing_trigger_may_leave_one_follow_up_behind_inside_its_work_session() {
    let w = world(vec![
        call("c1", "wake_save", r#"{"note":"still on the chapter?","at":"+30min","cancel_on":"reply","session_check":true}"#),
        call("c2", "say", r#"{"text":"half an hour in — how far did you get?"}"#),
    ])
    .await;
    let session = start_session(&w).await;
    make_due(&w);

    note_server::runner::sweep_once(&w.state);

    let laid: Vec<i64> = rows(
        &w,
        "SELECT work_session_id FROM events WHERE kind = 'trigger' AND cancel_if = 'replied'",
    );
    assert_eq!(laid, vec![session], "the follow-up belongs to the session that is running");
    let budget: Vec<i64> = rows(
        &w,
        "SELECT COUNT(*) FROM events WHERE kind = 'trigger' AND work_session_id IS NULL",
    );
    assert_eq!(budget, vec![0], "a session's own checks never spend the day's budget");
    assert_eq!(w.push.seen().len(), 1);
}

#[tokio::test]
async fn a_reminder_laid_inside_a_work_session_stays_on_the_day() {
    let w = world(vec![
        call("c1", "wake_save", r#"{"note":"remind them to hand it in","at":"+90min","cancel_on":"reply"}"#),
        call("c2", "say", r#"{"text":"half an hour in — how far did you get?"}"#),
    ])
    .await;
    start_session(&w).await;
    make_due(&w);

    note_server::runner::sweep_once(&w.state);

    let laid: Vec<Option<i64>> = rows(
        &w,
        "SELECT work_session_id FROM events WHERE kind = 'trigger' AND cancel_if = 'replied'",
    );
    assert_eq!(laid, vec![None], "only a session check belongs to the session");
}

#[tokio::test]
async fn a_trigger_whose_reason_settled_itself_is_cancelled_before_any_session_runs() {
    let w = world(vec![call("c1", "say", r#"{"text":"never sent"}"#)]).await;
    let (status, task) = post(&w, "/api/tasks", r#"{"title":"the chapter"}"#).await;
    assert_eq!(status, StatusCode::OK, "{task}");
    let task_id = task["id"].as_i64().unwrap();
    {
        let conn = w.state.db.lock().unwrap();
        note_server::triggers::lay(
            &conn,
            &note_server::triggers::Lay {
                config_dir: w.state.config_dir.as_path(),
                user_id: 1,
                username: "aki",
                at: "+60min",
                prompt: "did the chapter get read?",
                date: jiff::Timestamp::now().to_zoned(zone()).date(),
                cancel: Some(note_server::triggers::Cancel::TaskDone(task_id)),
                conversation_id: None,
                work_session_id: None,
                session_check: false,
                system: false,
                now: jiff::Timestamp::now(),
            },
        )
        .unwrap();
    }
    let (status, _) = send(
        &w,
        Request::patch(format!("/api/tasks/{task_id}")),
        r#"{"state":"done"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    make_due(&w);

    note_server::runner::sweep_once(&w.state);

    assert_eq!(statuses(&w), vec!["dropped"]);
    assert!(w.llm.seen().is_empty(), "a cancelled trigger costs no tokens");
    assert!(w.push.seen().is_empty());
    assert_eq!(logged(&w, "trigger_cancelled").len(), 1);
    assert!(logged(&w, "event_fired").is_empty());
}

#[tokio::test]
async fn a_talk_session_raises_the_days_budget_once_the_user_has_agreed() {
    let w = world(vec![
        call("c1", "wake_save", r#"{"extra_wakes":{"n":3,"reason":"they asked to be pushed today"}}"#),
        ChatResponse { text: "Raised today's check-in budget by 3.".into(), tool_calls: vec![] },
    ])
    .await;
    std::fs::write(w.state.config_dir.join("users/aki/user.toml"), "triggers_per_day = 4\n").unwrap();

    let (status, reply) =
        post(&w, "/api/talk", r#"{"message":"push me harder today"}"#).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(reply["reply"].as_str().unwrap().contains("Raised"), "{reply}");

    let extra: Vec<i64> = rows(&w, "SELECT extra FROM trigger_budgets");
    assert_eq!(extra, vec![3]);
    assert_eq!(logged(&w, "trigger_budget").len(), 1);

    let (status, settings) = get(&w, "/api/settings").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(settings["triggers_per_day"], 4, "the setting itself is untouched");
}

#[tokio::test]
async fn the_allowance_is_a_setting_the_user_owns() {
    let w = world(Vec::new()).await;
    let (status, saved) = send(
        &w,
        Request::put("/api/settings"),
        r#"{"triggers_per_day":8}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["triggers_per_day"], 8);
    assert_eq!(get(&w, "/api/settings").await.1["triggers_per_day"], 8);

    let (status, _) = send(&w, Request::put("/api/settings"), r#"{"triggers_per_day":99}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(get(&w, "/api/settings").await.1["triggers_per_day"], 8);

    let (status, saved) = send(&w, Request::put("/api/settings"), r#"{"triggers_per_day":-1}"#).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(get(&w, "/api/settings").await.1["triggers_per_day"], -1, "no daily limit");
    let (status, _) = send(&w, Request::put("/api/settings"), r#"{"triggers_per_day":-2}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_trigger_a_session_could_not_decide_sends_nothing_and_stays_where_it_is() {
    let w = world(vec![ChatResponse { text: String::new(), tool_calls: vec![] }]).await;
    start_session(&w).await;
    make_due(&w);

    note_server::runner::sweep_once(&w.state);

    assert!(w.push.seen().is_empty());
    assert_eq!(statuses(&w), vec!["fired"]);
    assert_eq!(logged(&w, "trigger_error").len(), 1);
}

/// Lays today's day-laying trigger as the sweep would have, ready to fire.
fn lay_the_day(w: &World) {
    std::fs::write(w.state.config_dir.join("users/aki/user.toml"), "day_start = \"00:00\"\n").unwrap();
    let conn = w.state.db.lock().unwrap();
    let noon = jiff::Timestamp::now()
        .to_zoned(zone())
        .date()
        .at(12, 0, 0, 0)
        .to_zoned(zone())
        .unwrap()
        .timestamp();
    assert_eq!(note_server::wake::check(&conn, &w.state.config_dir, noon).unwrap().len(), 1);
    conn.execute("UPDATE events SET wall_time = ?1 WHERE origin = 'lay_day'", [this_minute()]).unwrap();
}

#[tokio::test]
async fn the_first_wake_up_lays_the_rest_of_the_day_and_logs_it() {
    let w = world(vec![
        call("c1", "wake_save", r#"{"note":"after the essay block: is it moving?","at":"+60min"}"#),
        call("c2", "stay_quiet", r#"{"reason":"the day is laid"}"#),
    ])
    .await;
    lay_the_day(&w);

    note_server::runner::sweep_once(&w.state);

    assert!(w.push.seen().is_empty(), "laying the day says nothing");
    let wake_ups: Vec<String> = rows(&w, "SELECT origin FROM events WHERE kind = 'trigger' ORDER BY id");
    assert_eq!(wake_ups, ["lay_day", "agent"]);
    assert_eq!(statuses(&w)[0], "done");
    let changes = logged(&w, "wake_change");
    assert_eq!(changes.len(), 1);
    assert!(changes[0].contains("wake_save"), "{}", changes[0]);
}

/// Answers its script, then fails every round after it.
struct FailsAfter(MockLLM);

impl note_server::providers::LLMProvider for FailsAfter {
    fn chat(&self, req: &note_server::providers::ChatRequest) -> anyhow::Result<ChatResponse> {
        let resp = self.0.chat(req)?;
        anyhow::ensure!(!resp.tool_calls.is_empty(), "the provider is down");
        Ok(resp)
    }
}

#[tokio::test]
async fn a_wake_up_that_fails_after_a_write_still_logs_the_write() {
    let w = world(Vec::new()).await;
    lay_plain(&w);
    let llm = Arc::new(FailsAfter(MockLLM::scripted(vec![call(
        "c1",
        "wake_save",
        r#"{"note":"see if the essay moved","at":"+60min"}"#,
    )])));
    let state = w.state.clone().with_providers(llm, None);

    note_server::runner::sweep_once(&state);

    assert_eq!(logged(&w, "trigger_error").len(), 1);
    let changes = logged(&w, "wake_change");
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert!(changes[0].starts_with("event 1: wake_save"), "{}", changes[0]);
}

/// Each ring's user, conversation and reason.
type Rang = (i64, Option<i64>, Option<String>);

struct LiveWeb(std::sync::Mutex<Vec<Rang>>);

impl note_server::channels::WebCalls for LiveWeb {
    fn has_live(&self, _: i64) -> bool {
        true
    }
    fn ring(&self, user_id: i64, msg: &note_server::channels::OutboundMessage, _: Option<&str>) -> bool {
        self.0.lock().unwrap().push((user_id, msg.conversation_id, msg.reason.clone()));
        true
    }
}

fn lay_plain(w: &World) {
    let conn = w.state.db.lock().unwrap();
    let today = jiff::Timestamp::now().to_zoned(zone()).date();
    let plan = note_server::plan::ensure(&conn, &w.state.config_dir, "aki", 1, today).unwrap();
    note_server::triggers::insert(&conn, plan, &this_minute(), "see how the essay is going", "agent", None, None, None,
        jiff::Timestamp::now()).unwrap();
}

fn tool_results(w: &World, round: usize) -> Vec<String> {
    w.llm.seen()[round]
        .messages
        .iter()
        .filter_map(|m| match m {
            note_server::providers::Message::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect()
}

fn wait_results(w: &World, round: usize) -> serde_json::Value {
    let results = tool_results(w, round);
    serde_json::from_str(results.last().expect("the resumed round answers the waiting say")).unwrap()
}

const WAIT: &str = r#"{"text":"start the essay now?","await_min":15}"#;

#[tokio::test]
async fn a_waiting_say_resumes_its_session_when_the_wait_runs_out() {
    let w = world(vec![call("c1", "say", WAIT), call("c2", "stay_quiet", r#"{"reason":"next wake-up calls"}"#)]).await;
    lay_plain(&w);
    note_server::runner::sweep_once(&w.state);
    assert_eq!(w.push.seen()[0].1.body, "start the essay now?");
    assert_eq!(statuses(&w), ["done", "pending"]);
    note_server::runner::sweep_once(&w.state);
    assert_eq!(w.llm.seen().len(), 1, "nothing resumes before the wait is over");

    make_due(&w);
    note_server::runner::sweep_once(&w.state);
    let result = wait_results(&w, 1);
    assert_eq!((result["result"].as_str(), result["ended_by"].as_str()), (Some("Timed out"), Some("timeout")));
    let changed = result["changed"].as_str().unwrap_or_default();
    assert!(!changed.contains("event_id 2)") && !changed.contains("event 2 "), "the wait's own firing is no news: {changed}");
    assert_eq!(statuses(&w), ["done", "done"]);
    assert!(rows::<i64>(&w, "SELECT event_id FROM paused_sessions").is_empty());
    assert_eq!(logged(&w, "trigger_quiet"), ["event 2: next wake-up calls"]);
    assert_eq!(rows::<String>(&w, "SELECT outcome FROM outreach"), ["ignored"], "the wait ran out unanswered");
}

#[tokio::test]
async fn an_answer_ends_the_wait_and_leaves_the_reply_to_chat() {
    let w = world(vec![call("c1", "say", WAIT)]).await;
    lay_plain(&w);
    note_server::runner::sweep_once(&w.state);
    {
        let conn = w.state.db.lock().unwrap();
        let chat = note_server::talk::create(&conn, 1, "chat", jiff::Timestamp::now()).unwrap();
        note_server::talk::append_text(&conn, chat, "user", "ok starting", jiff::Timestamp::now()).unwrap();
    }

    note_server::runner::sweep_once(&w.state);
    assert_eq!(w.llm.seen().len(), 1, "the parked session does not resume");
    assert_eq!(w.push.seen().len(), 1, "nothing more is said");
    assert_eq!(statuses(&w), ["done", "done"]);
    assert!(rows::<i64>(&w, "SELECT event_id FROM paused_sessions").is_empty());
    assert_eq!(logged(&w, "trigger_quiet"), ["event 2: answered in chat"]);
    assert_eq!(rows::<Option<String>>(&w, "SELECT outcome FROM outreach"), [Some("answered".to_string())]);
}

const CHECK: &str = r#"{"reason":"talk the essay through"}"#;
const CONFIRM: &str = r#"{"token":"$token","opening":"Want to talk the essay through?","brief":"essay due friday; intro done"}"#;

#[tokio::test]
async fn a_user_outside_their_day_is_written_to_not_rung() {
    let w = world(vec![
        call("c1", "call_user", CHECK),
        call("c2", "say", r#"{"text":"the essay can wait till you're back"}"#),
    ])
    .await;
    lay_plain(&w);
    std::fs::write(w.state.config_dir.join("users/aki/user.toml"), "day_start = \"23:59\"\nclose_day_time = \"00:00\"\ncalls_until = \"00:00\"\n").unwrap();
    let web = Arc::new(LiveWeb(std::sync::Mutex::default()));
    let state = w.state.clone().with_web_calls(web.clone());

    note_server::runner::sweep_once(&state);

    assert!(web.0.lock().unwrap().is_empty());
    assert_eq!(w.push.seen()[0].1.body, "the essay can wait till you're back");
    assert!(logged(&w, "trigger_rang").is_empty());
    let refused = tool_results(&w, 1);
    assert!(refused.iter().any(|r| r.contains(r#""kind":"busy""#)), "{refused:?}");
}

#[tokio::test]
async fn a_free_user_with_the_app_open_gets_the_call_there() {
    let w = world(vec![call("c1", "call_user", CHECK), call("c2", "call_user", CONFIRM)]).await;
    lay_plain(&w);
    std::fs::write(w.state.config_dir.join("users/aki/user.toml"), "day_start = \"\"\nclose_day_time = \"\"\ncalls_until = \"\"\n").unwrap();
    let web = Arc::new(LiveWeb(std::sync::Mutex::default()));
    let state = w.state.clone().with_web_calls(web.clone());

    note_server::runner::sweep_once(&state);

    let rang = web.0.lock().unwrap().clone();
    assert_eq!(rang.len(), 1);
    assert!(rang[0].1.is_some(), "the call joins the thread the words landed in");
    assert_eq!(rang[0].2.as_deref(), Some("talk the essay through"), "the call knows why it rang");
    assert!(w.push.seen().is_empty(), "a call is not also a notification");
    assert_eq!(logged(&w, "trigger_rang"), ["event 1: web: talk the essay through"]);
    assert_eq!(logged(&w, "trigger_said"), ["event 1: Want to talk the essay through?"]);
    assert_eq!(rows::<String>(&w, "SELECT via FROM outreach"), ["call"]);
    assert_eq!(statuses(&w), ["done", "pending"], "the session waits on the call");
    assert_eq!(rows::<String>(&w, "SELECT call FROM paused_sessions"), ["ringing"]);
    assert_eq!(logged(&w, "trigger_laid"), ["event 2: waits on the call"]);
    let checked = tool_results(&w, 1);
    assert!(checked[0].contains("anticipate what it will cover"), "{checked:?}");
}

/// Rings the open web app and keeps each message it rang with.
struct KeptWeb(std::sync::Mutex<Vec<note_server::channels::OutboundMessage>>);

impl note_server::channels::WebCalls for KeptWeb {
    fn has_live(&self, _: i64) -> bool {
        true
    }
    fn ring(&self, _: i64, msg: &note_server::channels::OutboundMessage, _: Option<&str>) -> bool {
        self.0.lock().unwrap().push(msg.clone());
        true
    }
}

/// Lets a wake-up's confirmed call ring a free user's open app, and returns
/// the state that rings it and the message it rang with.
fn rung_call(w: &World) -> (AppState, note_server::channels::OutboundMessage) {
    lay_plain(w);
    std::fs::write(w.state.config_dir.join("users/aki/user.toml"), "day_start = \"\"\ncalls_until = \"\"\n").unwrap();
    let web = Arc::new(KeptWeb(std::sync::Mutex::default()));
    let state = w.state.clone().with_web_calls(web.clone());
    note_server::runner::sweep_once(&state);
    let rung = web.0.lock().unwrap().pop().expect("the call rang");
    (state, rung)
}

fn call_went(w: &World, msg: &note_server::channels::OutboundMessage, outcome: &note_server::channels::calling::CallOutcome) {
    let conn = w.state.db.lock().unwrap();
    note_server::channels::calling::outcome_known(&conn, 1, msg, outcome).unwrap();
}

#[tokio::test]
async fn a_missed_call_resumes_its_session_with_missed() {
    let w = world(vec![
        call("c1", "call_user", CHECK),
        call("c2", "call_user", CONFIRM),
        call("c3", "say", r#"{"text":"missed you; the intro is due at five","await_min":20}"#),
    ])
    .await;
    let (state, rung) = rung_call(&w);
    assert_eq!(rung.wait, Some(2));
    {
        let conn = w.state.db.lock().unwrap();
        let chat = note_server::talk::create(&conn, 1, "chat", jiff::Timestamp::now()).unwrap();
        note_server::talk::append_text(&conn, chat, "user", "on the bus", jiff::Timestamp::now()).unwrap();
    }
    note_server::runner::sweep_once(&state);
    assert_eq!(w.llm.seen().len(), 2, "while the call is out, nothing but its outcome resumes it");

    call_went(&w, &rung, &note_server::channels::calling::CallOutcome::Missed);
    note_server::runner::sweep_once(&state);

    let result = wait_results(&w, 2);
    assert_eq!((result["result"].as_str(), result["ended_by"].as_str()), (Some("Missed"), Some("call")));
    assert_eq!(result["replies"], serde_json::json!(["on the bus"]));
    assert_eq!(w.push.seen().last().unwrap().1.body, "missed you; the intro is due at five");
    assert_eq!(rows::<Option<String>>(&w, "SELECT outcome FROM outreach ORDER BY id")[0].as_deref(), Some("missed"));
    assert_eq!(logged(&w, "call_outcome"), ["event 1: Missed"]);
}

#[tokio::test]
async fn an_answered_call_ends_its_wait_without_another_session() {
    let w = world(vec![call("c1", "call_user", CHECK), call("c2", "call_user", CONFIRM)]).await;
    let (state, rung) = rung_call(&w);
    call_went(&w, &rung, &note_server::channels::calling::CallOutcome::Answered { call_id: "c1".into() });
    note_server::runner::sweep_once(&state);

    assert_eq!(w.llm.seen().len(), 2, "the call itself was the conversation");
    assert!(w.push.seen().is_empty());
    assert_eq!(statuses(&w), ["done", "done"]);
    assert_eq!(logged(&w, "trigger_quiet"), ["event 2: settled on the call"]);
    assert_eq!(rows::<Option<String>>(&w, "SELECT outcome FROM outreach ORDER BY id")[0].as_deref(), Some("answered"));
}

#[tokio::test]
async fn a_missed_ring_resumes_as_a_message_not_a_second_ring() {
    let w = world(vec![
        call("c1", "say", r#"{"text":"ready to talk the essay through?"}"#),
        call("c2", "say", r#"{"text":"missed you; the essay when you can"}"#),
    ])
    .await;
    lay_to_ring(&w, "day_start = \"\"\nclose_day_time = \"\"\ncalls_until = \"\"\n");
    let web = Arc::new(KeptWeb(std::sync::Mutex::default()));
    let state = w.state.clone().with_web_calls(web.clone());
    note_server::runner::sweep_once(&state);
    let rung = web.0.lock().unwrap().last().cloned().expect("the call rang");

    call_went(&w, &rung, &note_server::channels::calling::CallOutcome::Missed);
    note_server::runner::sweep_once(&state);

    assert_eq!(web.0.lock().unwrap().len(), 1, "only call_user rings again");
    assert_eq!(w.push.seen().last().unwrap().1.body, "missed you; the essay when you can");
}

#[tokio::test]
async fn a_failed_call_resumes_its_session_with_why() {
    let w = world(vec![
        call("c1", "call_user", CHECK),
        call("c2", "call_user", CONFIRM),
        call("c3", "stay_quiet", r#"{"reason":"the opening went as a message"}"#),
    ])
    .await;
    let (state, rung) = rung_call(&w);
    let failed = note_server::channels::calling::CallOutcome::Failed { reason: "the call went quiet while ringing".into() };
    call_went(&w, &rung, &failed);
    note_server::runner::sweep_once(&state);
    let result = wait_results(&w, 2);
    assert_eq!((result["result"].as_str(), result["reason"].as_str()), (Some("Failed"), Some("the call went quiet while ringing")));
    assert_eq!(rows::<Option<String>>(&w, "SELECT outcome FROM outreach ORDER BY id")[0], None,
        "the words went as a message, so its window settles it");
}

#[tokio::test]
async fn a_ring_the_gate_holds_goes_as_a_message_and_waits_for_an_answer() {
    let w = world(vec![
        call("c1", "say", r#"{"text":"the essay, when you're back"}"#),
        call("c2", "stay_quiet", r#"{"reason":"later"}"#),
    ])
    .await;
    lay_to_ring(&w, "day_start = \"23:59\"\nclose_day_time = \"00:00\"\ncalls_until = \"00:00\"\n");
    let state = w.state.clone().with_web_calls(Arc::new(LiveWeb(std::sync::Mutex::default())));
    note_server::runner::sweep_once(&state);
    assert_eq!(w.push.seen()[0].1.body, "the essay, when you're back");
    assert_eq!(statuses(&w), ["done", "pending"]);
    note_server::runner::sweep_once(&state);
    assert_eq!(w.llm.seen().len(), 1, "a held call waits like a message, not for an outcome");

    make_due(&w);
    note_server::runner::sweep_once(&state);
    let result = wait_results(&w, 1);
    assert_eq!(result["result"], "Timed out");
    let held = result["call"].as_str().unwrap();
    assert!(held.starts_with("Held: it is outside the hours the user takes calls"), "{result}");
}

#[tokio::test]
async fn a_check_alone_rings_nothing_and_leaves_the_session_open() {
    let w = world(vec![
        call("c1", "call_user", CHECK),
        call("c2", "stay_quiet", r#"{"reason":"a message will do"}"#),
    ])
    .await;
    lay_plain(&w);
    note_server::presence::touch(&w.state.db.lock().unwrap(), 1, jiff::Timestamp::now()).unwrap();
    let web = Arc::new(LiveWeb(std::sync::Mutex::default()));
    let state = w.state.clone().with_web_calls(web.clone());

    note_server::runner::sweep_once(&state);

    assert!(web.0.lock().unwrap().is_empty());
    assert_eq!(w.llm.seen().len(), 2, "the check did not end the session");
    assert_eq!(logged(&w, "trigger_quiet"), ["event 1: a message will do"]);
}

#[tokio::test]
async fn a_call_the_user_asked_for_rings_while_they_are_away_and_logs_their_words() {
    let w = world(vec![
        call("c1", "call_user", r#"{"reason":"the 11:00 call","asked":true,"quote":"call me at 11 tomorrow"}"#),
        call("c2", "call_user", r#"{"token":"$token","opening":"It's eleven, as you asked.","brief":"the 11:00 bus"}"#),
    ])
    .await;
    lay_plain(&w);
    {
        let conn = w.state.db.lock().unwrap();
        let now = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(1);
        let thread = note_server::talk::create(&conn, 1, "chat", now).unwrap();
        note_server::talk::append_text(&conn, thread, "user", "Call me at 11 tomorrow, please", now).unwrap();
        conn.execute("UPDATE events SET conversation_id = ?1 WHERE kind = 'trigger'", [thread]).unwrap();
    }
    w.state.db.lock().unwrap()
        .execute("UPDATE users SET last_active_at = '2000-01-01T00:00:00Z'", []).unwrap();
    let web = Arc::new(LiveWeb(std::sync::Mutex::default()));
    let state = w.state.clone().with_web_calls(web.clone());

    note_server::runner::sweep_once(&state);

    assert_eq!(web.0.lock().unwrap().len(), 1);
    assert_eq!(
        logged(&w, "trigger_rang"),
        ["event 1: web: the 11:00 call; asked: \"call me at 11 tomorrow\""]
    );
}

#[tokio::test]
async fn a_chat_rings_now_and_opens_in_the_check_in_thread() {
    let w = world(vec![
        call("c1", "call_user", r#"{"reason":"they asked for a call now","asked":true,"quote":"call me now"}"#),
        call("c2", "call_user", r#"{"token":"$token","opening":"Hi, you wanted a call?","brief":"nothing pressing"}"#),
        ChatResponse { text: "Ringing you now.".into(), tool_calls: vec![] },
    ])
    .await;
    let web = Arc::new(LiveWeb(std::sync::Mutex::default()));
    let app = api::router(w.state.clone().with_web_calls(web.clone()));
    let req = Request::post("/api/talk")
        .header(header::COOKIE, &w.cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"message":"call me now"}"#))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    let rang = web.0.lock().unwrap().clone();
    assert_eq!(rang.len(), 1);
    assert_eq!(rang[0].2.as_deref(), Some("they asked for a call now"));
    let thread = rang[0].1.expect("the opening lands in a thread");
    let opening: Vec<String> = rows(
        &w,
        &format!("SELECT content FROM talk_messages WHERE conversation_id = {thread} AND role = 'assistant'"),
    );
    assert_eq!(opening, ["Hi, you wanted a call?"]);
    assert_eq!(logged(&w, "call_user_rang"), ["talk: web: they asked for a call now; asked: \"call me now\""]);
}

#[tokio::test]
async fn the_trigger_log_shows_the_owners_triggers_and_how_they_ended() {
    let w = world(vec![call("c1", "say", r#"{"text":"how is the chapter going?","await_min":0}"#)]).await;
    start_session(&w).await;
    make_due(&w);
    note_server::runner::sweep_once(&w.state);
    lay_plain(&w);

    let (status, body) = get(&w, "/api/triggers").await;
    assert_eq!(status, StatusCode::OK);
    let events = body["events"].as_array().unwrap();
    assert_eq!(events.len(), 2, "{body}");
    assert_eq!((events[0]["outcome"].as_str(), events[0]["text"].as_str()), (Some("said"), Some("how is the chapter going?")));
    assert_eq!(events[1]["status"], "pending");
    assert_eq!(events[1]["prompt"], "see how the essay is going");
    assert!(events[1]["outcome"].is_null());

    auth::create_user(&w.state.db.lock().unwrap(), "bo", "pw", false).unwrap();
    let theirs = common::login(&w.app, "bo", "pw").await;
    let req = Request::get("/api/triggers").header(header::COOKIE, &theirs).body(Body::empty()).unwrap();
    let res = w.app.clone().oneshot(req).await.unwrap();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let other: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(other["events"], serde_json::json!([]), "another account sees none of them");

    let res = w.app.clone().oneshot(Request::get("/api/triggers").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_wake_up_that_answers_in_text_is_made_to_decide_and_its_narration_never_goes_out() {
    let w = world(vec![
        ChatResponse { text: "Let me look at the plan first.".into(), tool_calls: vec![] },
        call("c1", "say", r#"{"text":"Back to the chapter?","await_min":0}"#),
    ])
    .await;
    start_session(&w).await;
    make_due(&w);

    note_server::runner::sweep_once(&w.state);

    let seen = w.push.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].1.body, "Back to the chapter?");
    assert_eq!(statuses(&w), vec!["done"]);
    let rounds = w.llm.seen();
    assert_eq!(rounds[1].tool_names, ["say", "stay_quiet"], "only an ending is offered, and no call without a token");
    assert_eq!(rounds[1].must_call.as_deref(), Some("*"));
}

#[tokio::test]
async fn a_wake_up_that_never_decides_sends_nothing_and_is_left_for_another_try() {
    let w = world(vec![
        ChatResponse { text: "Let me look at the plan first.".into(), tool_calls: vec![] },
        ChatResponse { text: "Checking the order now.".into(), tool_calls: vec![] },
    ])
    .await;
    start_session(&w).await;
    make_due(&w);

    note_server::runner::sweep_once(&w.state);

    assert!(w.push.seen().is_empty());
    assert!(logged(&w, "trigger_said").is_empty());
    assert_eq!(statuses(&w), vec!["fired"]);
    assert_eq!(logged(&w, "trigger_error").len(), 1);
    assert_eq!(rows::<i64>(&w, "SELECT COUNT(*) FROM outreach"), [0]);
}

/// Moves every outreach back by `min` minutes, window and all.
fn age_outreach(w: &World, min: i64) {
    let conn = w.state.db.lock().unwrap();
    let mut stmt = conn.prepare("SELECT id, at, window_until FROM outreach").unwrap();
    let all: Vec<(i64, String, String)> =
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap();
    let back = |t: &str| (t.parse::<jiff::Timestamp>().unwrap() - jiff::SignedDuration::from_mins(min)).to_string();
    for (id, at, until) in all {
        conn.execute("UPDATE outreach SET at = ?1, window_until = ?2 WHERE id = ?3", (back(&at), back(&until), id)).unwrap();
    }
}

#[tokio::test]
async fn an_ignored_nudge_raises_the_level_the_next_wake_up_reads_and_acting_resets_it() {
    let w = world(vec![
        call("c1", "say", r#"{"text":"start the essay?","task_ids":[1]}"#),
        call("c2", "say", r#"{"text":"just the first paragraph, now?"}"#),
        call("c3", "stay_quiet", r#"{"reason":"they are on it"}"#),
    ])
    .await;
    let (status, task) = post(&w, "/api/tasks", r#"{"title":"the essay"}"#).await;
    assert_eq!((status, task["id"].as_i64()), (StatusCode::OK, Some(1)), "{task}");
    lay_plain(&w);
    note_server::runner::sweep_once(&w.state);
    let first: Vec<(String, i64)> = {
        let conn = w.state.db.lock().unwrap();
        let mut stmt = conn.prepare("SELECT o.via, ot.task_id FROM outreach o JOIN outreach_tasks ot ON ot.outreach_id = o.id").unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap()
    };
    assert_eq!(first, [("message".to_string(), 1)]);

    age_outreach(&w, 60);
    {
        let conn = w.state.db.lock().unwrap();
        let today = jiff::Timestamp::now().to_zoned(zone()).date();
        let plan = note_server::plan::ensure(&conn, &w.state.config_dir, "aki", 1, today).unwrap();
        let next = note_server::triggers::insert(&conn, plan, &this_minute(), "the essay again", "agent", None, None, None, jiff::Timestamp::now()).unwrap();
        conn.execute("INSERT INTO event_tasks (event_id, task_id) VALUES (?1, 1)", [next]).unwrap();
    }
    note_server::runner::sweep_once(&w.state);
    let opening = format!("{:?}", w.llm.seen()[1].messages.last().unwrap());
    assert!(opening.contains("msg ignored — level 1"), "{opening}");
    assert!(opening.contains("task 1 the essay"), "{opening}");
    assert_eq!(rows::<i64>(&w, "SELECT level FROM outreach ORDER BY id"), [0, 1]);
    assert_eq!(rows::<i64>(&w, "SELECT task_id FROM outreach_tasks ORDER BY outreach_id"), [1, 1], "the second took its trigger's task");

    let (status, _) = post(&w, "/api/sessions", r#"{"title":"the essay","task_id":1}"#).await;
    assert_eq!(status, StatusCode::OK);
    lay_plain(&w);
    note_server::runner::sweep_once(&w.state);
    let opening = format!("{:?}", w.llm.seen()[2].messages.last().unwrap());
    assert!(opening.contains("— level 0, acted"), "{opening}");
}

#[tokio::test]
async fn past_the_daily_session_cap_a_wake_up_goes_out_as_a_reminder_and_says_why_once() {
    let mut w = world(vec![call("c1", "say", r#"{"text":"never sent"}"#)]).await;
    lay_plain(&w);
    w.state.agent_sessions_per_day = 1;
    w.app = api::router(w.state.clone());
    note_server::log::record(&w.state.db.lock().unwrap(), Some(1), "agent_session", "earlier").unwrap();

    note_server::runner::sweep_once(&w.state);

    assert!(w.llm.seen().is_empty(), "nothing thinks past the cap");
    let bodies: Vec<String> = w.push.seen().into_iter().map(|(_, m)| m.body).collect();
    assert_eq!(
        bodies,
        [
            note_server::text::outage(note_server::text::Lang::En, note_server::outage::Outage::DailyCap),
            "Reminder: see how the essay is going".to_string(),
        ]
    );
    assert_eq!(statuses(&w), vec!["done"]);
    assert_eq!(logged(&w, "session_capped"), vec!["wake-up"]);
    assert_eq!(logged(&w, "trigger_said").len(), 1);
    let (status, body) = get(&w, "/api/outages").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["outages"][0]["code"], "daily_cap");

    lay_plain(&w);
    note_server::runner::sweep_once(&w.state);
    assert_eq!(w.push.seen().len(), 3, "the cap is told once; the next reminder goes out alone");

    w.state.agent_sessions_per_day = 0;
    w.app = api::router(w.state.clone());
    let (_, body) = get(&w, "/api/outages").await;
    assert_eq!(body["outages"], serde_json::json!([]), "the banner leaves with the cap");
}

#[tokio::test]
async fn a_wait_resumed_past_the_cap_settles_and_leaves_nothing_parked() {
    let mut w = world(vec![call("c1", "say", WAIT)]).await;
    lay_plain(&w);
    note_server::runner::sweep_once(&w.state);
    assert_eq!(rows::<i64>(&w, "SELECT event_id FROM paused_sessions"), [2]);
    w.state.agent_sessions_per_day = 1;
    make_due(&w);

    note_server::runner::sweep_once(&w.state);

    assert_eq!(statuses(&w), ["done", "dropped"]);
    assert!(rows::<i64>(&w, "SELECT event_id FROM paused_sessions").is_empty());
    assert_eq!(w.llm.seen().len(), 1);
}

#[tokio::test]
async fn a_failing_ai_service_is_told_once_and_shown_until_a_session_gets_through() {
    let w = world(Vec::new()).await;
    lay_plain(&w);
    let down = Arc::new(Down);
    note_server::runner::sweep_once(&w.state.clone().with_providers(down.clone(), None));
    lay_plain(&w);
    make_due(&w);
    note_server::runner::sweep_once(&w.state.clone().with_providers(down, None));

    let down_line = note_server::text::failure_reason(note_server::text::Lang::En, note_server::failure::Reason::ProviderDown);
    let bodies: Vec<String> = w.push.seen().into_iter().map(|(_, m)| m.body).collect();
    assert_eq!(bodies, [down_line]);
    let (_, body) = get(&w, "/api/outages").await;
    assert_eq!(body["outages"][0]["code"], "provider_down");

    let up = Arc::new(MockLLM::scripted(vec![call("c1", "stay_quiet", r#"{"reason":"fine"}"#)]));
    w.state.db.lock().unwrap().execute("UPDATE events SET status = 'pending', fired_at = NULL", []).unwrap();
    note_server::runner::sweep_once(&w.state.clone().with_providers(up, None));
    let (_, body) = get(&w, "/api/outages").await;
    assert_eq!(body["outages"], serde_json::json!([]));
}

/// An AI service that is not answering.
struct Down;

impl note_server::providers::LLMProvider for Down {
    fn chat(&self, _: &note_server::providers::ChatRequest) -> anyhow::Result<ChatResponse> {
        Err(note_server::providers::ProviderError::new(note_server::failure::Reason::ProviderDown, "status 503").into())
    }
}

fn lay_to_ring(w: &World, user_toml: &str) {
    lay_plain(w);
    note_server::triggers::set_ring(&w.state.db.lock().unwrap(), 1).unwrap();
    std::fs::write(w.state.config_dir.join("users/aki/user.toml"), user_toml).unwrap();
}

#[tokio::test]
async fn a_trigger_laid_to_ring_rings_a_free_user_with_its_words() {
    let w = world(vec![call("c1", "say", r#"{"text":"ready to talk the essay through?"}"#)]).await;
    lay_to_ring(&w, "day_start = \"\"\nclose_day_time = \"\"\ncalls_until = \"\"\n");
    let web = Arc::new(LiveWeb(std::sync::Mutex::default()));
    let state = w.state.clone().with_web_calls(web.clone());

    note_server::runner::sweep_once(&state);

    let opening = format!("{:?}", w.llm.seen()[0].messages.last().unwrap());
    assert!(opening.contains("Laid to ring"), "{opening}");
    let rang = web.0.lock().unwrap().clone();
    assert_eq!(rang.len(), 1);
    assert_eq!(rang[0].2.as_deref(), Some("see how the essay is going"), "the call knows why it rang");
    assert!(w.push.seen().is_empty());
    assert_eq!(logged(&w, "trigger_rang"), ["event 1: web: laid to ring"]);
}

#[tokio::test]
async fn a_trigger_laid_to_ring_writes_to_a_busy_user_through_the_same_gate_as_call_user() {
    let w = world(vec![call("c1", "say", r#"{"text":"the essay, when you're back"}"#)]).await;
    lay_to_ring(&w, "day_start = \"23:59\"\nclose_day_time = \"00:00\"\ncalls_until = \"00:00\"\n");
    let web = Arc::new(LiveWeb(std::sync::Mutex::default()));
    let state = w.state.clone().with_web_calls(web.clone());

    note_server::runner::sweep_once(&state);

    assert!(web.0.lock().unwrap().is_empty());
    assert_eq!(w.push.seen()[0].1.body, "the essay, when you're back");
    let held = logged(&w, "ring_held");
    assert!(held.len() == 1 && held[0].contains("outside the hours the user takes calls"), "{held:?}");
    assert!(logged(&w, "trigger_rang").is_empty());
}

#[tokio::test]
async fn finishing_the_task_ends_the_wait_and_the_session_hears_what_moved() {
    let w = world(vec![call("c1", "say", WAIT), call("c2", "stay_quiet", r#"{"reason":"the essay is done"}"#)]).await;
    let (status, task) = post(&w, "/api/tasks", r#"{"title":"the essay"}"#).await;
    assert_eq!(status, StatusCode::OK, "{task}");
    lay_plain(&w);
    note_server::runner::sweep_once(&w.state);
    assert_eq!(statuses(&w), ["done", "pending"]);

    let (status, _) =
        send(&w, Request::patch(format!("/api/tasks/{}", task["id"])), r#"{"state":"done"}"#).await;
    assert_eq!(status, StatusCode::OK);
    note_server::runner::sweep_once(&w.state);

    let result = wait_results(&w, 1);
    assert_eq!((result["result"].as_str(), result["ended_by"].as_str()), (Some("User acted before timeout"), Some("task_done")));
    let changed = result["changed"].as_str().unwrap();
    assert!(changed.contains("the essay"), "{changed}");
    assert_eq!(statuses(&w), ["done", "done"]);
}

#[tokio::test]
async fn a_resume_that_fails_keeps_its_session_parked_for_the_next_try() {
    let w = world(vec![call("c1", "say", WAIT)]).await;
    lay_plain(&w);
    note_server::runner::sweep_once(&w.state);
    make_due(&w);
    let down = Arc::new(FailsAfter(MockLLM::scripted(Vec::new())));
    note_server::runner::sweep_once(&w.state.clone().with_providers(down, None));

    assert_eq!(statuses(&w), ["done", "fired"]);
    assert_eq!(rows::<i64>(&w, "SELECT event_id FROM paused_sessions"), [2], "the parked session is still there");
    w.state.db.lock().unwrap().execute("UPDATE events SET fired_at = '2000-01-01T00:00:00Z' WHERE id = 2", []).unwrap();
    note_server::runner::sweep_once(&w.state);
    assert_eq!(logged(&w, "trigger_retry"), ["event 2: try 2"]);
}

#[tokio::test]
async fn triggers_due_together_fold_into_one_session_and_one_message() {
    let w = world(vec![call("c1", "say", r#"{"text":"two things: the essay, and the call"}"#)]).await;
    lay_plain(&w);
    {
        let conn = w.state.db.lock().unwrap();
        let today = jiff::Timestamp::now().to_zoned(zone()).date();
        let plan = note_server::plan::ensure(&conn, &w.state.config_dir, "aki", 1, today).unwrap();
        note_server::triggers::insert(&conn, plan, &this_minute(), "remind them to call the dentist", "agent", None, None, None,
            jiff::Timestamp::now()).unwrap();
    }
    note_server::runner::sweep_once(&w.state);

    assert_eq!(w.llm.seen().len(), 1, "one session for both");
    let opening = format!("{:?}", w.llm.seen()[0].messages.last().unwrap());
    assert!(opening.contains("see how the essay is going") && opening.contains("remind them to call the dentist"), "{opening}");
    assert_eq!(w.push.seen().len(), 1, "one message for both");
    assert_eq!(statuses(&w), ["done", "done"]);
    assert_eq!(logged(&w, "trigger_folded"), ["event 2: folded into event 1"]);
}

#[tokio::test]
async fn a_trigger_long_past_its_moment_is_dropped_unrun() {
    let w = world(vec![call("c1", "say", r#"{"text":"never sent"}"#)]).await;
    {
        let conn = w.state.db.lock().unwrap();
        let yesterday = jiff::Timestamp::now().to_zoned(zone()).date().yesterday().unwrap();
        let plan = note_server::plan::ensure(&conn, &w.state.config_dir, "aki", 1, yesterday).unwrap();
        note_server::triggers::insert(&conn, plan, "09:00", "see how the essay is going", "agent", None, None, None,
            jiff::Timestamp::now()).unwrap();
    }
    note_server::runner::sweep_once(&w.state);

    assert!(w.llm.seen().is_empty());
    assert!(w.push.seen().is_empty());
    assert_eq!(statuses(&w), ["dropped"]);
    assert_eq!(logged(&w, "trigger_stale").len(), 1);
}

/// Holds every round until let go, so a session can be caught mid-run.
struct Held {
    inner: MockLLM,
    go: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    asked: std::sync::atomic::AtomicUsize,
}

impl Held {
    fn new(script: Vec<ChatResponse>) -> (Arc<Self>, std::sync::mpsc::Sender<()>) {
        let (go, held) = std::sync::mpsc::channel();
        (Arc::new(Self { inner: MockLLM::scripted(script), go: held.into(), asked: Default::default() }), go)
    }

    /// Waits until a session is inside its first round, its gate held.
    async fn first_round(&self) {
        while self.asked.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }
}

impl note_server::providers::LLMProvider for Held {
    fn chat(&self, req: &note_server::providers::ChatRequest) -> anyhow::Result<ChatResponse> {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _ = self.go.lock().unwrap().recv_timeout(std::time::Duration::from_secs(10));
        self.inner.chat(req)
    }
}

#[tokio::test]
async fn a_running_wake_up_never_holds_up_the_sweep() {
    let w = world(Vec::new()).await;
    lay_plain(&w);
    let (llm, go) = Held::new(vec![call("c1", "say", r#"{"text":"late but here"}"#)]);
    let state = w.state.clone().with_providers(llm, None);

    let wakes = note_server::runner::sweep(&state);
    assert_eq!(wakes.len(), 1);
    assert!(state.wakes.running().contains(&1));
    assert_eq!(statuses(&w), ["fired"]);
    assert!(note_server::runner::sweep(&state).is_empty(), "the user's wake-up is still running");
    assert!(w.push.seen().is_empty());

    go.send(()).unwrap();
    for wake in wakes {
        wake.join().unwrap();
    }
    assert_eq!(w.push.seen()[0].1.body, "late but here");
    assert!(state.wakes.running().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reply_sent_while_the_waiting_session_finishes_still_answers_the_wait() {
    let w = world(Vec::new()).await;
    lay_plain(&w);
    let script = vec![
        call("c1", "say", WAIT),
        ChatResponse { text: "go for it".into(), tool_calls: vec![] },
    ];
    let (llm, go) = Held::new(script);
    let state = w.state.clone().with_providers(llm.clone(), None);

    let wakes = note_server::runner::sweep(&state);
    llm.first_round().await;
    let busy = note_server::talk::run_turn(&state, 1, "aki", None, "ok starting", note_server::talk::Via::Matrix, None, Default::default()).await;
    assert!(matches!(busy, Err(note_server::talk::TurnError::Busy(_))), "the wake-up holds the gate");
    let reply = tokio::spawn({
        let state = state.clone();
        async move {
            note_server::talk::run_turn_when_free(&state, 1, "aki", None, "ok starting", note_server::talk::Via::Matrix).await
        }
    });
    for _ in 0..2 {
        go.send(()).unwrap();
    }
    tokio::task::spawn_blocking(move || wakes.into_iter().for_each(|h| h.join().unwrap())).await.unwrap();
    assert_eq!(reply.await.unwrap().unwrap().reply, "go for it", "the reply waited its turn and was answered");

    note_server::runner::sweep_once(&state);
    assert_eq!(llm.inner.seen().len(), 2, "the answered wait settles without a session");
    assert_eq!(logged(&w, "trigger_quiet"), ["event 2: answered in chat"]);
    assert_eq!(statuses(&w), ["done", "done"]);
}

#[tokio::test]
async fn a_tidy_up_opens_on_its_brief_lays_nothing_that_stays_and_waits_on_no_question() {
    let w = world(vec![
        call("c1", "wake_save", r#"{"note":"look again","at":"+90min"}"#),
        call("c2", "say", r#"{"text":"Merged the two lab reports. Ten minutes on the bill?"}"#),
    ])
    .await;
    let (status, body) = post(&w, "/api/tasks", r#"{"title":"pay the bill"}"#).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    {
        let conn = w.state.db.lock().unwrap();
        let today = jiff::Timestamp::now().to_zoned(zone()).date();
        let plan = note_server::plan::ensure(&conn, &w.state.config_dir, "aki", 1, today).unwrap();
        let prompt = note_server::model_text::chores_prompt(note_server::text::Lang::En);
        note_server::triggers::insert(&conn, plan, &this_minute(), prompt, "chores", None, None, None, jiff::Timestamp::now())
            .unwrap();
    }

    note_server::runner::sweep_once(&w.state);

    let opening = format!("{:?}", w.llm.seen()[0].messages.last().unwrap());
    assert!(opening.contains("This wake-up is for housekeeping"), "{opening}");
    assert!(opening.contains("\\\"pay the bill\\\": no duration"), "{opening}");
    assert_eq!(w.push.seen().len(), 1);
    let left: Vec<String> = rows(&w, "SELECT origin || ':' || status FROM events WHERE kind = 'trigger' ORDER BY id");
    assert_eq!(left, vec!["chores:done", "agent:dropped"], "no wait on its question, and no wake-up of its own");
}

fn today() -> String {
    jiff::Timestamp::now().to_zoned(zone()).date().to_string()
}

#[tokio::test]
async fn a_wake_up_after_an_unanswered_checkin_starts_fresh_and_names_it_as_ignored() {
    let w = world(vec![call("c1", "say", r#"{"text":"lunch soon?","await_min":0}"#)]).await;
    let earlier = jiff::Timestamp::now() - jiff::Span::new().hours(1);
    let old = {
        let conn = w.state.db.lock().unwrap();
        note_server::talk::checkin_thread(&conn, 1, &today(), "09:00", "Morning — how did you sleep?", note_server::text::Lang::En, earlier)
            .unwrap()
    };
    lay_plain(&w);
    note_server::runner::sweep_once(&w.state);

    let seen = w.llm.seen();
    assert_eq!(seen.len(), 1);
    let opening = format!("{:?}", seen[0].messages.last().unwrap());
    let at = earlier.to_zoned(zone()).strftime("%H:%M").to_string();
    assert!(opening.contains("Ignored messages:"), "{opening}");
    assert!(opening.contains(&format!("- {at} Morning — how did you sleep?")), "{opening}");
    assert!(
        !seen[0].messages.iter().any(|m| matches!(m, note_server::providers::Message::Assistant { .. })),
        "the unanswered thread is not replayed: {:?}",
        seen[0].messages
    );

    let thread = w.push.seen()[0].1.conversation_id.unwrap();
    assert_eq!(thread, old, "the ignored thread asks again in place");
    let said: Vec<String> = rows(&w, &format!("SELECT content FROM talk_messages WHERE conversation_id = {thread}"));
    assert_eq!(said, ["lunch soon?"], "the ignored question is taken out");
}

#[tokio::test]
async fn a_parked_wait_keeps_its_thread_when_a_checkin_asks_again_in_it() {
    let w = world(vec![call("c1", "say", WAIT), call("c2", "say", r#"{"text":"still on for the essay?"}"#)]).await;
    lay_plain(&w);
    note_server::runner::sweep_once(&w.state);
    let first = w.push.seen()[0].1.conversation_id.unwrap();
    let second = {
        let conn = w.state.db.lock().unwrap();
        note_server::talk::checkin_thread(&conn, 1, &today(), "12:00", "Lunch?", note_server::text::Lang::En, jiff::Timestamp::now())
            .unwrap()
    };
    assert_eq!(second, first);
    assert_eq!(rows::<Option<i64>>(&w, "SELECT conversation_id FROM events WHERE status = 'pending'"), [Some(first)]);
    assert_eq!(rows::<i64>(&w, "SELECT COUNT(*) FROM paused_sessions"), [1]);

    make_due(&w);
    note_server::runner::sweep_once(&w.state);
    assert_eq!(w.push.seen()[1].1.conversation_id, Some(second));
    let said: Vec<String> = rows(&w, &format!("SELECT content FROM talk_messages WHERE conversation_id = {second} ORDER BY id"));
    assert_eq!(said, ["Lunch?", "still on for the essay?"]);
}
