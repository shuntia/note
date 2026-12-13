use crate::agent::SessionDeps;
use crate::config::{Features, UserConfig};
use crate::tools::SessionKind;
use anyhow::Result;
use rusqlite::Connection;
use std::collections::HashMap;
use std::path::Path;

/// Conversations summarised per tick, and how many rows the query looks at to
/// find them: a sweep of accounts that summarise nothing must not starve the
/// ones that do.
const BATCH: usize = 4;
const SCAN: usize = 64;
const HISTORY_LIMIT: usize = 64;
/// Consecutive failures after which a conversation is left alone for a while.
const MAX_FAILURES: u32 = 3;
const BACKOFF_MINS: i64 = 60;

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub conversation_id: i64,
    pub user_id: i64,
    pub username: String,
    /// The summary the conversation already carries, if any.
    pub summary: Option<String>,
    pub summary_through: i64,
    /// The last row the new summary will cover.
    pub through: i64,
}

/// Conversations quiet since `cutoff` that hold user turns no summary covers.
/// A user whose nightly is off is skipped, so a test account stays silent.
pub fn due(conn: &Connection, config_dir: &Path, cutoff: jiff::Timestamp) -> Result<Vec<Candidate>> {
    let mut stmt = conn.prepare(
        "SELECT c.id, c.user_id, u.username, u.category, c.summary,
                COALESCE(c.summary_through, 0),
                (SELECT MAX(m.id) FROM talk_messages m WHERE m.conversation_id = c.id)
         FROM conversations c JOIN users u ON u.id = c.user_id
         WHERE c.updated_at <= ?1
           AND EXISTS (SELECT 1 FROM talk_messages m WHERE m.conversation_id = c.id
                       AND m.role = 'user' AND m.id > COALESCE(c.summary_through, 0))
         ORDER BY c.updated_at LIMIT ?2",
    )?;
    let rows = stmt
        .query_map((cutoff.to_string(), SCAN as i64), |r| {
            Ok((
                Candidate {
                    conversation_id: r.get(0)?,
                    user_id: r.get(1)?,
                    username: r.get(2)?,
                    summary: r.get(4)?,
                    summary_through: r.get(5)?,
                    through: r.get(6)?,
                },
                r.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut summarises: HashMap<i64, bool> = HashMap::new();
    let mut out = Vec::new();
    for (candidate, category) in rows {
        let on = *summarises.entry(candidate.user_id).or_insert_with(|| {
            match UserConfig::load(config_dir, &candidate.username) {
                Ok(cfg) => cfg.features(&category).nightly,
                Err(_) => Features::for_category(&category).nightly,
            }
        });
        if on {
            out.push(candidate);
        }
        if out.len() == BATCH {
            break;
        }
    }
    Ok(out)
}

/// Summarises one conversation and stores the result. The session replays only
/// the turns after the summary the conversation already carries.
pub fn run_for_conversation(
    deps: &SessionDeps,
    candidate: &Candidate,
    now: jiff::Timestamp,
) -> Result<()> {
    let history = {
        let conn = crate::db_guard(deps.db);
        crate::talk::history_after(
            &conn,
            candidate.conversation_id,
            candidate.summary_through,
            HISTORY_LIMIT,
        )?
    };
    let lang = crate::text::Lang::for_user(deps.config_dir, &candidate.username);
    let current = {
        let conn = crate::db_guard(deps.db);
        crate::notes::active(&conn, deps.data_dir, &candidate.username, now)?
    };
    let shown: Vec<_> = current
        .iter()
        .map(|n| (crate::notes::short(&n.id), n.title.as_str(), n.until.as_deref().map(|u| u.get(..10).unwrap_or(u))))
        .collect();
    let today = now.to_zoned(crate::triggers::timezone(deps.config_dir, &candidate.username)).date();
    let opening = crate::model_text::summarize_opening(lang, today, candidate.summary.as_deref(), &shown);
    let out = crate::agent::run_session(
        deps,
        candidate.user_id,
        &candidate.username,
        SessionKind::Summarize,
        now,
        &history,
        &opening,
    )?;
    let written = out
        .steps
        .iter()
        .rev()
        .find(|s| s.name == "summary_write" && !s.is_error)
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s.result).ok())
        .ok_or_else(|| anyhow::anyhow!("the session wrote no summary"))?;
    let summary = written["summary"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("the session wrote no summary"))?;
    let conn = crate::db_guard(deps.db);
    crate::talk::store_summary(&conn, candidate.conversation_id, summary, candidate.through, now)?;
    if let Some(title) = written["title"].as_str() {
        crate::talk::set_title_unless_renamed(&conn, candidate.conversation_id, title)?;
    }
    apply_notes(&conn, deps.data_dir, &candidate.username, &written, now)?;
    Ok(())
}

const DEFAULT_NOTE_DAYS: i64 = 3;
const NEAR_PCT: u32 = 70;

/// Applies a summary's `done` and `notes`: a note that names the one it
/// `replaces`, or is alike to one already there, takes over that note. An
/// `until` already past counts as none given.
pub fn apply_notes(
    conn: &Connection,
    data_dir: &Path,
    user: &str,
    written: &serde_json::Value,
    now: jiff::Timestamp,
) -> Result<()> {
    use crate::notes::{self, Change, NoteError};
    for id in written["done"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
        match notes::remove(conn, data_dir, user, id) {
            Ok(()) | Err(NoteError::NotFound(_)) => {}
            Err(e) => return Err(anyhow::anyhow!(e.to_string())),
        }
    }
    let fallback = notes::stamp(now + jiff::SignedDuration::from_hours(DEFAULT_NOTE_DAYS * 24));
    for n in written["notes"].as_array().into_iter().flatten() {
        let Some(text) = n["text"].as_str() else { continue };
        let until = n["until"]
            .as_str()
            .filter(|u| u.parse::<jiff::Timestamp>().is_ok_and(|t| t > now))
            .map_or_else(|| fallback.clone(), str::to_owned);
        let named = n["replaces"].as_str();
        let alike = notes::all(conn, data_dir, user)?.into_iter().find(|old| {
            named == Some(old.id.as_str())
                || crate::tools::same_title(&old.title, text)
                || crate::similar::near(&old.title, text, NEAR_PCT)
        });
        let saved = match alike {
            Some(old) => notes::update(
                conn,
                data_dir,
                user,
                &old.id,
                Change { title: Some(text.to_owned()), from: None, until: Some(Some(until)) },
                now,
            )
            .map(drop),
            None => notes::add(conn, data_dir, user, text, None, Some(until), now).map(drop),
        };
        match saved {
            Ok(()) | Err(NoteError::Invalid(_)) => {}
            Err(e) => return Err(anyhow::anyhow!(e.to_string())),
        }
    }
    Ok(())
}

#[derive(Default)]
struct Failures {
    consecutive: u32,
    until: Option<jiff::Timestamp>,
}

/// Retries a conversation that keeps failing at a slower pace, so a thread the
/// model chokes on cannot spend a session every minute.
fn backed_off(failures: &HashMap<i64, Failures>, id: i64, now: jiff::Timestamp) -> bool {
    failures.get(&id).and_then(|f| f.until).is_some_and(|until| now < until)
}

fn note_failure(failures: &mut HashMap<i64, Failures>, id: i64, now: jiff::Timestamp) {
    let entry = failures.entry(id).or_default();
    entry.consecutive += 1;
    if entry.consecutive >= MAX_FAILURES {
        entry.consecutive = 0;
        entry.until = now.checked_add(jiff::Span::new().minutes(BACKOFF_MINS)).ok();
    }
}

/// The idle-summary pass: every minute, the conversations that have gone quiet
/// get the summary they will be remembered by. A zero threshold turns the pass
/// off entirely.
pub fn spawn(state: crate::AppState) {
    let idle = state.idle_summary_min;
    if idle == 0 {
        return;
    }
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        let mut failures: HashMap<i64, Failures> = HashMap::new();
        loop {
            tick.tick().await;
            let now = jiff::Timestamp::now();
            let Some(cutoff) = now.checked_sub(jiff::Span::new().minutes(i64::from(idle))).ok() else {
                continue;
            };
            let candidates = {
                let conn = state.db();
                due(&conn, &state.config_dir, cutoff)
            };
            let candidates = match candidates {
                Ok(c) => c,
                Err(e) => {
                    let conn = state.db();
                    let _ = crate::log::record_throttled(
                        &conn,
                        None,
                        "summary_error",
                        &e.to_string(),
                        now,
                        crate::log::ERROR_LOG_WINDOW_MINS,
                    );
                    continue;
                }
            };
            for candidate in candidates {
                if backed_off(&failures, candidate.conversation_id, now)
                    || crate::api::background_capped(&state, candidate.user_id, "summary")
                    || state.skip_keyless(candidate.user_id, "summary")
                {
                    continue;
                }
                // A user already in a session keeps it; the conversation is
                // still quiet on the next tick.
                let Ok(permit) = state.talk_gate.try_enter(candidate.user_id) else { continue };
                let st = state.clone();
                let result = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    let llm = st.llm_for(candidate.user_id);
                    let deps = SessionDeps {
                        db: &st.db,
                        config_dir: &st.config_dir,
                        data_dir: &st.data_dir,
                        llm: llm.as_ref(),
                        embeddings: st.embeddings.as_deref(),
                        search: st.search.as_deref(),
                        task_scope: None,
                        inbox_source: None,
                        memory_source: None,
                        token_id: None,
                        thread_note: None,
                        share: None,
                        caller: None,
                        conversation_id: None,
                    };
                    let r = run_for_conversation(&deps, &candidate, now);
                    (r, candidate)
                })
                .await;
                let (id, failure) = match result {
                    Ok((Ok(()), c)) => (c.conversation_id, None),
                    Ok((Err(e), c)) => (c.conversation_id, Some(format!("{}: {e:#}", c.username))),
                    Err(join) => {
                        let conn = state.db();
                        let _ = crate::log::record_throttled(
                            &conn,
                            None,
                            "summary_error",
                            &format!("summary task panicked: {join}"),
                            now,
                            crate::log::ERROR_LOG_WINDOW_MINS,
                        );
                        continue;
                    }
                };
                match failure {
                    None => {
                        failures.remove(&id);
                    }
                    Some(detail) => {
                        note_failure(&mut failures, id, now);
                        let conn = state.db();
                        let _ = crate::log::record_throttled(
                            &conn,
                            None,
                            "summary_error",
                            &detail,
                            now,
                            crate::log::ERROR_LOG_WINDOW_MINS,
                        );
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{mock::MockLLM, ChatResponse, ToolCall};
    use std::sync::Mutex;

    fn env() -> (Mutex<Connection>, tempfile::TempDir) {
        let conn = crate::db::open_memory().unwrap();
        conn.execute(
            "INSERT INTO users (username, pass_hash, role) VALUES ('aki', 'x', 'member')",
            [],
        )
        .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let write = |rel: &str, c: &str| {
            let p = tmp.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, c).unwrap();
        };
        write(
            "defaults/user.toml",
            "display_name = \"X\"\ntimezone = \"UTC\"\ntemplate = \"default\"\n",
        );
        write("defaults/prompts/summarize.md", "summarise it");
        (Mutex::new(conn), tmp)
    }

    fn at(ts: &str) -> jiff::Timestamp {
        ts.parse().unwrap()
    }

    fn talk(conn: &Connection, id: i64, role: &str, text: &str, ts: &str) {
        crate::talk::append_text(conn, id, role, text, at(ts)).unwrap();
        crate::talk::touch(conn, id, at(ts)).unwrap();
    }

    fn deps<'a>(
        db: &'a Mutex<Connection>,
        tmp: &'a tempfile::TempDir,
        llm: &'a dyn crate::providers::LLMProvider,
    ) -> SessionDeps<'a> {
        SessionDeps {
            db,
            config_dir: tmp.path(),
            data_dir: tmp.path(),
            llm,
            embeddings: None,
            search: None,
            task_scope: None,
            inbox_source: None,
            memory_source: None,
            token_id: None,
            thread_note: None,
            share: None,
            caller: None,
            conversation_id: None,
        }
    }

    fn wrote(summary: &str) -> MockLLM {
        named(summary, None)
    }

    fn named(summary: &str, title: Option<&str>) -> MockLLM {
        let mut args = serde_json::json!({ "summary": summary });
        if let Some(title) = title {
            args["title"] = title.into();
        }
        MockLLM::scripted(vec![ChatResponse {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: "1".into(),
                name: "summary_write".into(),
                args: args.to_string(),
            }],
        }])
    }

    #[test]
    fn only_quiet_conversations_with_uncovered_turns_are_due() {
        let (db, tmp) = env();
        let conn = db.lock().unwrap();
        let quiet = crate::talk::create(&conn, 1, "quiet", at("2026-09-17T08:00:00Z")).unwrap();
        talk(&conn, quiet, "user", "about the essay", "2026-09-17T08:00:00Z");
        let live = crate::talk::create(&conn, 1, "live", at("2026-09-17T09:55:00Z")).unwrap();
        talk(&conn, live, "user", "still typing", "2026-09-17T09:55:00Z");
        let assistant_only =
            crate::talk::create(&conn, 1, "checkin", at("2026-09-17T08:00:00Z")).unwrap();
        talk(&conn, assistant_only, "assistant", "how did it go?", "2026-09-17T08:00:00Z");

        let cutoff = at("2026-09-17T09:00:00Z");
        let quiet_only = due(&conn, tmp.path(), cutoff).unwrap();
        assert_eq!(quiet_only.len(), 1);
        assert_eq!(quiet_only[0].conversation_id, quiet);
        assert_eq!(quiet_only[0].summary, None);
        assert_eq!(quiet_only[0].summary_through, 0);
        assert_eq!(quiet_only[0].through, 1);

        crate::talk::store_summary(&conn, quiet, "Aki asked about the essay.", 1, cutoff).unwrap();
        assert!(due(&conn, tmp.path(), cutoff).unwrap().is_empty());

        talk(&conn, quiet, "user", "one more thing", "2026-09-17T08:30:00Z");
        let again = due(&conn, tmp.path(), cutoff).unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].summary.as_deref(), Some("Aki asked about the essay."));
        assert_eq!(again[0].summary_through, 1);
        assert_eq!(again[0].through, 4);
    }

    #[test]
    fn a_test_account_is_never_summarised() {
        let (db, tmp) = env();
        let conn = db.lock().unwrap();
        crate::auth::set_category(&conn, "aki", "test").unwrap();
        let id = crate::talk::create(&conn, 1, "quiet", at("2026-09-17T08:00:00Z")).unwrap();
        talk(&conn, id, "user", "hello", "2026-09-17T08:00:00Z");
        let cutoff = at("2026-09-17T09:00:00Z");
        assert!(due(&conn, tmp.path(), cutoff).unwrap().is_empty());

        std::fs::create_dir_all(tmp.path().join("users/aki")).unwrap();
        std::fs::write(tmp.path().join("users/aki/user.toml"), "nightly_enabled = true\n")
            .unwrap();
        assert_eq!(due(&conn, tmp.path(), cutoff).unwrap().len(), 1);
    }

    #[test]
    fn a_session_stores_the_summary_it_writes() {
        let (db, tmp) = env();
        {
            let conn = db.lock().unwrap();
            let id = crate::talk::create(&conn, 1, "essay", at("2026-09-17T08:00:00Z")).unwrap();
            talk(&conn, id, "user", "the essay is due friday", "2026-09-17T08:00:00Z");
            talk(&conn, id, "assistant", "I put it in Now.", "2026-09-17T08:01:00Z");
        }
        let cutoff = at("2026-09-17T09:00:00Z");
        let candidate = {
            let conn = db.lock().unwrap();
            due(&conn, tmp.path(), cutoff).unwrap().remove(0)
        };
        let llm = wrote("Aki brought the Friday essay and it went into Now.");
        run_for_conversation(&deps(&db, &tmp, &llm), &candidate, cutoff).unwrap();

        let conn = db.lock().unwrap();
        assert_eq!(
            crate::talk::summary(&conn, candidate.conversation_id).unwrap(),
            Some(("Aki brought the Friday essay and it went into Now.".to_string(), 2))
        );
        assert!(due(&conn, tmp.path(), cutoff).unwrap().is_empty());
        let seen = llm.seen();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].system, "summarise it", "a summary carries no standing context");
    }

    #[test]
    fn a_summarys_title_names_the_thread_unless_the_user_named_it() {
        let (db, tmp) = env();
        let id = {
            let conn = db.lock().unwrap();
            let id = crate::talk::create(&conn, 1, "the essay is due", at("2026-09-17T08:00:00Z"))
                .unwrap();
            talk(&conn, id, "user", "the essay is due friday", "2026-09-17T08:00:00Z");
            id
        };
        let candidate = {
            let conn = db.lock().unwrap();
            due(&conn, tmp.path(), cutoff_ts()).unwrap().remove(0)
        };
        let llm = named("Aki brought the Friday essay.", Some("Essay due on Friday"));
        run_for_conversation(&deps(&db, &tmp, &llm), &candidate, cutoff_ts()).unwrap();
        let titled = |conn: &Connection| -> (String, String) {
            conn.query_row("SELECT title, title_kind FROM conversations WHERE id = ?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap()
        };
        {
            let conn = db.lock().unwrap();
            assert_eq!(titled(&conn), ("Essay due on Friday".into(), "generated".into()));
            conn.execute("UPDATE conversations SET title_kind = 'user' WHERE id = ?1", [id])
                .unwrap();
            talk(&conn, id, "user", "moved to monday", "2026-09-17T08:30:00Z");
        }
        let candidate = {
            let conn = db.lock().unwrap();
            due(&conn, tmp.path(), cutoff_ts()).unwrap().remove(0)
        };
        let llm = named("Aki moved the essay to Monday.", Some("Essay due on Monday"));
        run_for_conversation(&deps(&db, &tmp, &llm), &candidate, cutoff_ts()).unwrap();
        let conn = db.lock().unwrap();
        assert_eq!(titled(&conn), ("Essay due on Friday".into(), "user".into()));
        assert_eq!(
            crate::talk::summary(&conn, id).unwrap().unwrap().0,
            "Aki moved the essay to Monday.",
            "the summary lands whatever the thread is called"
        );
    }

    #[test]
    fn a_re_summary_opens_with_the_summary_so_far() {
        let (db, tmp) = env();
        {
            let conn = db.lock().unwrap();
            let id = crate::talk::create(&conn, 1, "essay", at("2026-09-17T08:00:00Z")).unwrap();
            talk(&conn, id, "user", "the essay is due friday", "2026-09-17T08:00:00Z");
            crate::talk::store_summary(&conn, id, "Aki brought the essay.", 1, cutoff_ts()).unwrap();
            talk(&conn, id, "user", "moved to monday", "2026-09-17T08:30:00Z");
        }
        let candidate = {
            let conn = db.lock().unwrap();
            due(&conn, tmp.path(), cutoff_ts()).unwrap().remove(0)
        };
        let llm = wrote("Aki brought the essay, now due Monday.");
        run_for_conversation(&deps(&db, &tmp, &llm), &candidate, cutoff_ts()).unwrap();
        let seen = llm.seen();
        let opening = seen[0].messages.last().unwrap();
        assert!(
            matches!(opening, crate::providers::Message::User(t) if t.contains("Summary so far: Aki brought the essay.")),
            "{opening:?}"
        );
        assert_eq!(seen[0].messages.len(), 2, "only the turns the summary misses are replayed");
    }

    fn cutoff_ts() -> jiff::Timestamp {
        at("2026-09-17T09:00:00Z")
    }

    #[test]
    fn a_session_that_writes_nothing_leaves_the_conversation_alone() {
        let (db, tmp) = env();
        {
            let conn = db.lock().unwrap();
            let id = crate::talk::create(&conn, 1, "essay", at("2026-09-17T08:00:00Z")).unwrap();
            talk(&conn, id, "user", "the essay is due friday", "2026-09-17T08:00:00Z");
        }
        let candidate = {
            let conn = db.lock().unwrap();
            due(&conn, tmp.path(), cutoff_ts()).unwrap().remove(0)
        };
        let llm = MockLLM::scripted(vec![
            ChatResponse { text: "sure".into(), tool_calls: vec![] },
            ChatResponse { text: "sure".into(), tool_calls: vec![] },
        ]);
        assert!(run_for_conversation(&deps(&db, &tmp, &llm), &candidate, cutoff_ts()).is_err());
        let conn = db.lock().unwrap();
        assert_eq!(crate::talk::summary(&conn, candidate.conversation_id).unwrap(), None);
        assert_eq!(due(&conn, tmp.path(), cutoff_ts()).unwrap().len(), 1);
    }

    #[test]
    fn three_failures_in_a_row_stand_a_conversation_down_for_an_hour() {
        let mut failures = HashMap::new();
        let now = at("2026-09-17T09:00:00Z");
        for _ in 0..2 {
            note_failure(&mut failures, 7, now);
            assert!(!backed_off(&failures, 7, now));
        }
        note_failure(&mut failures, 7, now);
        assert!(backed_off(&failures, 7, now));
        assert!(backed_off(&failures, 7, at("2026-09-17T09:59:00Z")));
        assert!(!backed_off(&failures, 7, at("2026-09-17T10:01:00Z")));
        assert!(!backed_off(&failures, 8, now));
    }

    fn scripted(args: serde_json::Value) -> MockLLM {
        MockLLM::scripted(vec![ChatResponse {
            text: String::new(),
            tool_calls: vec![ToolCall { id: "1".into(), name: "summary_write".into(), args: args.to_string() }],
        }])
    }

    fn quiet_candidate(db: &Mutex<Connection>, tmp: &tempfile::TempDir, said: &str) -> Candidate {
        let conn = db.lock().unwrap();
        let id = crate::talk::create(&conn, 1, "t", at("2026-12-07T08:00:00Z")).unwrap();
        talk(&conn, id, "user", said, "2026-12-07T08:00:00Z");
        due(&conn, tmp.path(), at("2026-12-07T09:00:00Z")).unwrap().remove(0)
    }

    #[test]
    fn a_summary_leaves_the_notes_it_writes_and_ends_the_ones_it_names() {
        let (db, tmp) = env();
        let now = at("2026-12-07T09:00:00Z");
        let old = {
            let conn = db.lock().unwrap();
            crate::notes::add(&conn, tmp.path(), "aki", "Has a cold this week", None, None, at("2026-12-06T09:00:00Z")).unwrap()
        };
        let candidate = quiet_candidate(&db, &tmp, "finals are the 16th to 18th, latin on the 16th; I'm better now");
        let llm = scripted(serde_json::json!({
            "summary": "Aki shared the finals dates and is over the cold.",
            "notes": [
                { "text": "Finals Dec 16-18; Latin final Dec 16", "until": "2026-12-18" },
                { "text": "Wants a check-in after the Latin final" }
            ],
            "done": [crate::notes::short(&old.id)]
        }));
        run_for_conversation(&deps(&db, &tmp, &llm), &candidate, now).unwrap();

        let opening = &llm.seen()[0].messages;
        let shown = format!("{opening:?}");
        assert!(shown.contains(crate::notes::short(&old.id)) && shown.contains("Has a cold this week"), "{shown}");

        let conn = db.lock().unwrap();
        let mut left = crate::notes::all(&conn, tmp.path(), "aki").unwrap();
        left.sort_by(|a, b| a.title.cmp(&b.title));
        let lines: Vec<_> = left.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(lines, ["Finals Dec 16-18; Latin final Dec 16", "Wants a check-in after the Latin final"]);
        assert!(left[0].until.as_deref().unwrap().starts_with("2026-12-18"));
        assert_eq!(left[1].until.as_deref(), Some("2026-12-10T09:00:00Z"), "three days when none is given");
    }

    #[test]
    fn a_corrected_note_replaces_the_one_it_corrects() {
        let (db, tmp) = env();
        let now = at("2026-12-07T09:00:00Z");
        let (dated, sick) = {
            let conn = db.lock().unwrap();
            let add = |t: &str| crate::notes::add(&conn, tmp.path(), "aki", t, None, None, at("2026-12-06T09:00:00Z")).unwrap();
            (add("Latin final on Dec 16"), add("Feeling sick and staying home"))
        };
        let candidate = quiet_candidate(&db, &tmp, "actually latin is the 17th, and I'm sick, still home");
        let llm = scripted(serde_json::json!({
            "summary": "Aki corrected the Latin final date.",
            "notes": [
                { "text": "Latin final on Dec 17", "until": "2026-12-17", "replaces": crate::notes::short(&dated.id) },
                { "text": "Feeling sick, staying home" }
            ]
        }));
        run_for_conversation(&deps(&db, &tmp, &llm), &candidate, now).unwrap();

        let conn = db.lock().unwrap();
        let mut left = crate::notes::all(&conn, tmp.path(), "aki").unwrap();
        left.sort_by(|a, b| a.title.cmp(&b.title));
        let kept: Vec<_> = left.iter().map(|n| (n.id.as_str(), n.title.as_str())).collect();
        assert_eq!(kept, [(sick.id.as_str(), "Feeling sick, staying home"), (dated.id.as_str(), "Latin final on Dec 17")]);
    }

    #[test]
    fn small_talk_leaves_no_notes() {
        let (db, tmp) = env();
        let candidate = quiet_candidate(&db, &tmp, "lol nice");
        let llm = wrote("Aki said hello.");
        run_for_conversation(&deps(&db, &tmp, &llm), &candidate, at("2026-12-07T09:00:00Z")).unwrap();
        let conn = db.lock().unwrap();
        assert!(crate::notes::all(&conn, tmp.path(), "aki").unwrap().is_empty());
    }

    #[test]
    fn a_note_whose_end_is_already_past_gets_the_usual_three_days() {
        let (db, tmp) = env();
        let now = at("2026-12-07T09:00:00Z");
        let candidate = quiet_candidate(&db, &tmp, "finals start the 16th");
        let llm = scripted(serde_json::json!({
            "summary": "Aki gave the finals start.",
            "notes": [{ "text": "Finals start Dec 16", "until": "2024-12-16" }]
        }));
        run_for_conversation(&deps(&db, &tmp, &llm), &candidate, now).unwrap();
        let shown = format!("{:?}", llm.seen()[0].messages);
        assert!(shown.contains("Today: Monday 2026-12-07"), "{shown}");
        let conn = db.lock().unwrap();
        let left = crate::notes::all(&conn, tmp.path(), "aki").unwrap();
        assert_eq!(left[0].until.as_deref(), Some("2026-12-10T09:00:00Z"));
    }
}
