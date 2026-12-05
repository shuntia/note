use crate::agent::{AgentEvent, SessionDeps, SessionStep};
use crate::providers::{ChatRequest, LLMProvider, Message};
use crate::AppState;
use crate::model_text as mt;
use crate::text::Lang;
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};
use std::fmt::Write as _;

const MAX_TITLE_CHARS: usize = 60;
const MAX_TITLE_WORDS: usize = 8;
/// How much of each opening turn the titler reads.
const TITLE_EXCHANGE_CHARS: usize = 1500;
const MAX_REASONING_BYTES: usize = 32 * 1024;
// History windows stay user-first/assistant-last: a turn writes its user row as it
// starts and its assistant row as it ends, and a failed turn takes its rows back.
/// A talk turn's window starts on a multiple of this, so it holds between the
/// user's `history_limit` and `history_limit + HISTORY_STEP - 1` turns and its first
/// rows stay put for `HISTORY_STEP` turns: the provider's prompt cache serves
/// them instead of billing the replay again. Even, so a window opens on a user row.
pub const HISTORY_STEP: usize = 16;

pub fn create(conn: &Connection, user_id: i64, title: &str, now: jiff::Timestamp) -> Result<i64> {
    conn.execute(
        "INSERT INTO conversations (user_id, title, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?3)",
        (user_id, title, now.to_string()),
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn owned(conn: &Connection, user_id: i64, id: i64) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM conversations WHERE id = ?1 AND user_id = ?2",
        (id, user_id),
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

pub fn touch(conn: &Connection, id: i64, now: jiff::Timestamp) -> Result<()> {
    conn.execute(
        "UPDATE conversations SET updated_at = ?1 WHERE id = ?2",
        (now.to_string(), id),
    )?;
    Ok(())
}

/// Where the user last spoke to a thread from, and so where Note answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    Web,
    Matrix,
    Voice,
}

impl Via {
    pub fn as_str(&self) -> &'static str {
        match self {
            Via::Web => "web",
            Via::Matrix => "matrix",
            Via::Voice => "voice",
        }
    }
}

/// A turn from Matrix also stamps the thread, so the next message from the DM
/// lands back in it.
pub fn mark_via(conn: &Connection, id: i64, via: Via, now: jiff::Timestamp) -> Result<()> {
    conn.execute("UPDATE conversations SET via = ?1 WHERE id = ?2", (via.as_str(), id))?;
    if via == Via::Matrix {
        stamp_matrix(conn, id, now)?;
    }
    Ok(())
}

/// When this thread last crossed the Matrix DM, whichever way the message went.
pub fn stamp_matrix(conn: &Connection, id: i64, now: jiff::Timestamp) -> Result<()> {
    conn.execute("UPDATE conversations SET matrix_at = ?1 WHERE id = ?2", (now.to_string(), id))?;
    Ok(())
}

/// A check-in thread of the user's they have not written in: `laid_on` when it
/// is one, else the newest of the plan date's.
pub fn unanswered_checkin(conn: &Connection, user_id: i64, laid_on: Option<i64>, date: &str) -> Result<Option<i64>> {
    const UNANSWERED: &str = "user_id = ?1 AND checkin_date IS NOT NULL
        AND NOT EXISTS (SELECT 1 FROM talk_messages m WHERE m.conversation_id = c.id AND m.role = 'user')";
    let found = match laid_on {
        Some(id) => conn
            .query_row(&format!("SELECT id FROM conversations c WHERE {UNANSWERED} AND id = ?2"), (user_id, id), |r| r.get(0))
            .optional()?,
        None => conn
            .query_row(
                &format!("SELECT id FROM conversations c WHERE {UNANSWERED} AND checkin_date = ?2 ORDER BY id DESC LIMIT 1"),
                (user_id, date),
                |r| r.get(0),
            )
            .optional()?,
    };
    Ok(found)
}

/// What Note said in thread `id`, each line with its local time.
pub fn said_in(conn: &Connection, id: i64, tz: &jiff::tz::TimeZone) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT created_at, content FROM talk_messages
         WHERE conversation_id = ?1 AND role = 'assistant' AND content != '' ORDER BY id",
    )?;
    let rows = stmt.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (at, text) = row?;
        let at = at.parse::<jiff::Timestamp>().map_or(at, |t| t.to_zoned(tz.clone()).strftime("%H:%M").to_string());
        out.push((at, text));
    }
    Ok(out)
}

/// The thread a check-in's question lands in: the plan date's check-in thread
/// the user left unanswered, asking again in place, else a new one. A thread
/// the user writes in becomes their conversation.
pub fn checkin_thread(
    conn: &Connection,
    user_id: i64,
    date: &str,
    at: &str,
    question: &str,
    lang: crate::text::Lang,
    now: jiff::Timestamp,
) -> Result<i64> {
    match unanswered_checkin(conn, user_id, None, date)? {
        Some(id) => {
            renew_checkin(conn, user_id, id, at, question, lang, now)?;
            Ok(id)
        }
        None => open_checkin(conn, user_id, date, at, question, lang, now),
    }
}

/// Puts `line`, which asks nothing, after what the plan date's unanswered
/// check-in thread already says, or opens one with it.
pub fn join_checkin(
    conn: &Connection,
    user_id: i64,
    date: &str,
    at: &str,
    line: &str,
    lang: crate::text::Lang,
    now: jiff::Timestamp,
) -> Result<i64> {
    match unanswered_checkin(conn, user_id, None, date)? {
        Some(id) => {
            append_text(conn, id, "assistant", line, now)?;
            touch(conn, id, now)?;
            Ok(id)
        }
        None => open_checkin(conn, user_id, date, at, line, lang, now),
    }
}

fn open_checkin(
    conn: &Connection,
    user_id: i64,
    date: &str,
    at: &str,
    question: &str,
    lang: crate::text::Lang,
    now: jiff::Timestamp,
) -> Result<i64> {
    conn.execute(
        "INSERT INTO conversations (user_id, title, created_at, updated_at, checkin_date)
         VALUES (?1, ?2, ?3, ?3, ?4)",
        (user_id, crate::text::checkin_thread_title(lang, date.parse().ok(), at), now.to_string(), date),
    )?;
    let id = conn.last_insert_rowid();
    append_text(conn, id, "assistant", question, now)?;
    touch(conn, id, now)?;
    Ok(id)
}

/// Makes `question` all that unanswered check-in thread `id` says: what it
/// said before is taken out and the thread keeps its id, so whatever names it
/// still reaches it. A thread the user wrote in is never cleared, nor one a
/// call is on or about to be, whose transcript rows the call writes back to by id.
pub fn renew_checkin(
    conn: &Connection,
    user_id: i64,
    id: i64,
    at: &str,
    question: &str,
    lang: crate::text::Lang,
    now: jiff::Timestamp,
) -> Result<()> {
    let called: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM voice_calls WHERE state != 'ended'
           AND (conversation_id = ?1 OR thread_id = ?1 OR json_extract(message, '$.conversation_id') = ?1))",
        [id],
        |r| r.get(0),
    )?;
    conn.execute_batch("SAVEPOINT renew_checkin")?;
    let renewed = (|| -> Result<()> {
        if !called {
            let cleared = conn.execute(
                "DELETE FROM talk_messages WHERE conversation_id = ?1
                   AND NOT EXISTS (SELECT 1 FROM talk_messages u WHERE u.conversation_id = ?1 AND u.role = 'user')
                   AND EXISTS (SELECT 1 FROM conversations c WHERE c.id = ?1 AND c.user_id = ?2 AND c.checkin_date IS NOT NULL)",
                (id, user_id),
            )?;
            if cleared > 0 {
                let day = checkin_date(conn, id)?.and_then(|d| d.parse().ok());
                conn.execute(
                    "UPDATE conversations SET summary = NULL, summarized_at = NULL, summary_through = NULL,
                         title = CASE WHEN title_kind = 'draft' THEN ?2 ELSE title END
                     WHERE id = ?1",
                    (id, crate::text::checkin_thread_title(lang, day, at)),
                )?;
                crate::log::record(conn, Some(user_id), "checkin_renewed", &format!("thread {id} went unanswered and asks again"))?;
            }
        }
        append_text(conn, id, "assistant", question, now)?;
        touch(conn, id, now)
    })();
    match renewed {
        Ok(()) => {
            conn.execute_batch("RELEASE renew_checkin")?;
            Ok(())
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK TO renew_checkin; RELEASE renew_checkin");
            Err(e)
        }
    }
}

/// The plan date whose check-in opened the conversation; None for a thread the
/// user started.
pub fn checkin_date(conn: &Connection, id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT checkin_date FROM conversations WHERE id = ?1", [id], |r| r.get(0))
        .optional()?
        .flatten())
}

/// `role` is `"user"` or `"assistant"`; the table's CHECK rejects anything else.
pub fn append_text(
    conn: &Connection,
    conversation_id: i64,
    role: &str,
    content: &str,
    now: jiff::Timestamp,
) -> Result<()> {
    conn.execute(
        "INSERT INTO talk_messages (conversation_id, role, content, created_at)
         VALUES (?1, ?2, ?3, ?4)",
        (conversation_id, role, content, now.to_string()),
    )?;
    Ok(())
}

/// The assistant row, carrying the final round's thinking text and how long the
/// session took. Blank reasoning is stored as NULL, so a provider that returns
/// none reads the same as a row written before the columns existed.
pub fn append_assistant(
    conn: &Connection,
    conversation_id: i64,
    content: &str,
    reasoning: &str,
    thought_ms: u64,
    now: jiff::Timestamp,
) -> Result<()> {
    let reasoning = match reasoning.trim() {
        "" => None,
        text => Some(clip(text, MAX_REASONING_BYTES)),
    };
    conn.execute(
        "INSERT INTO talk_messages
            (conversation_id, role, content, reasoning, thought_ms, created_at)
         VALUES (?1, 'assistant', ?2, ?3, ?4, ?5)",
        (conversation_id, content, reasoning, thought_ms as i64, now.to_string()),
    )?;
    Ok(())
}

/// At most `limit` bytes, cut on a char boundary and marked with an ellipsis.
pub(crate) fn clip(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit - '…'.len_utf8();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// `result` is the tool output as it went back to the model, and lands in
/// `content` so every row carries its displayable text in the same column.
/// `thinking` is the reasoning of the round that made this call, held by the
/// round's first call only.
#[allow(clippy::too_many_arguments)]
pub fn append_tool(
    conn: &Connection,
    conversation_id: i64,
    tool_name: &str,
    tool_args: &str,
    result: &str,
    is_error: bool,
    thinking: Option<&str>,
    now: jiff::Timestamp,
) -> Result<()> {
    let reasoning = match thinking.unwrap_or("").trim() {
        "" => None,
        text => Some(clip(text, MAX_REASONING_BYTES)),
    };
    conn.execute(
        "INSERT INTO talk_messages
            (conversation_id, role, content, tool_name, tool_args, is_error, reasoning, created_at)
         VALUES (?1, 'tool', ?2, ?3, ?4, ?5, ?6, ?7)",
        (conversation_id, result, tool_name, tool_args, is_error, reasoning, now.to_string()),
    )?;
    Ok(())
}

/// Every row of a conversation as the API presents it, oldest-first.
pub fn messages_json(conn: &Connection, conversation_id: i64) -> Result<Vec<serde_json::Value>> {
    let mut stmt = conn.prepare(
        "SELECT id, role, content, tool_name, tool_args, is_error, created_at,
                reasoning, thought_ms
         FROM talk_messages WHERE conversation_id = ?1 ORDER BY id",
    )?;
    let rows = stmt.query_map([conversation_id], |r| {
        Ok(serde_json::json!({
            "id": r.get::<_, i64>(0)?,
            "role": r.get::<_, String>(1)?,
            "content": r.get::<_, String>(2)?,
            "tool_name": r.get::<_, Option<String>>(3)?,
            "tool_args": r.get::<_, Option<String>>(4)?,
            "is_error": r.get::<_, bool>(5)?,
            "created_at": r.get::<_, String>(6)?,
            "reasoning": r.get::<_, Option<String>>(7)?,
            "thought_ms": r.get::<_, Option<i64>>(8)?,
        }))
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// The last `limit` text turns, oldest-first. Tool rows are dropped because a
/// replayed transcript has no live call ids to pair its results against.
pub fn history(conn: &Connection, conversation_id: i64, limit: usize) -> Result<Vec<Message>> {
    let mut stmt = conn.prepare(
        "SELECT role, content FROM talk_messages
         WHERE conversation_id = ?1 AND role IN ('user','assistant')
         ORDER BY id DESC LIMIT ?2",
    )?;
    let mut msgs = stmt
        .query_map((conversation_id, limit as i64), |r| {
            let role: String = r.get(0)?;
            let content: String = r.get(1)?;
            Ok(match role.as_str() {
                "user" => Message::User(content),
                _ => Message::Assistant { text: content, tool_calls: vec![] },
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    msgs.reverse();
    Ok(msgs)
}

/// `history` restricted to the rows a summary has not covered yet, so a
/// re-summary replays only what is new.
pub fn history_after(
    conn: &Connection,
    conversation_id: i64,
    after_id: i64,
    limit: usize,
) -> Result<Vec<Message>> {
    let mut stmt = conn.prepare(
        "SELECT role, content FROM talk_messages
         WHERE conversation_id = ?1 AND role IN ('user','assistant') AND id > ?2
         ORDER BY id DESC LIMIT ?3",
    )?;
    let mut msgs = stmt
        .query_map((conversation_id, after_id, limit as i64), |r| {
            let role: String = r.get(0)?;
            let content: String = r.get(1)?;
            Ok(match role.as_str() {
                "user" => Message::User(content),
                _ => Message::Assistant { text: content, tool_calls: vec![] },
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    msgs.reverse();
    Ok(msgs)
}

/// The first of `turns` text turns a talk turn's window of `limit` replays.
pub fn window_start(turns: usize, limit: usize) -> usize {
    turns.saturating_sub(limit) / HISTORY_STEP * HISTORY_STEP
}

/// A talk turn's history: the text turns from `window_start` on, oldest-first.
pub fn talk_history(conn: &Connection, conversation_id: i64, limit: usize) -> Result<Vec<Message>> {
    let turns = text_turns(conn, conversation_id)?;
    history(conn, conversation_id, turns - window_start(turns, limit))
}

/// How many turns `history` has to choose from: past the window the oldest
/// ones are dropped, and only the summary still carries them.
pub fn text_turns(conn: &Connection, conversation_id: i64) -> Result<usize> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM talk_messages
         WHERE conversation_id = ?1 AND role IN ('user','assistant')",
        [conversation_id],
        |r| r.get(0),
    )?;
    Ok(n as usize)
}

/// The summary a conversation carries, with the row it covers up to.
pub fn summary(conn: &Connection, conversation_id: i64) -> Result<Option<(String, i64)>> {
    Ok(conn
        .query_row(
            "SELECT summary, COALESCE(summary_through, 0) FROM conversations WHERE id = ?1",
            [conversation_id],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?
        .and_then(|(s, through)| s.map(|s| (s, through))))
}

/// Stores a summary and the last row it covers; `summarized_at` says when the
/// pass last ran.
pub fn store_summary(
    conn: &Connection,
    conversation_id: i64,
    summary: &str,
    through: i64,
    now: jiff::Timestamp,
) -> Result<()> {
    conn.execute(
        "UPDATE conversations SET summary = ?1, summarized_at = ?2, summary_through = ?3
         WHERE id = ?4",
        (summary, now.to_string(), through, conversation_id),
    )?;
    Ok(())
}

/// A conversation title derived from its opening message: whitespace collapsed
/// to single spaces and at most `MAX_TITLE_CHARS` chars, ellipsis included.
pub fn title_from(message: &str) -> String {
    let collapsed = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= MAX_TITLE_CHARS {
        return collapsed;
    }
    let mut title: String = collapsed.chars().take(MAX_TITLE_CHARS - 1).collect();
    title.push('…');
    title
}

/// A model's answer as a title, or `None` when what came back is prose rather
/// than a name: empty, long-winded, spread over lines, or parenthetical.
pub fn normalize_title(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.contains('\n') || raw.contains('(') || raw.contains('（') {
        return None;
    }
    let mut stripped = raw;
    loop {
        let next = stripped
            .trim_end_matches(['.', '。'])
            .trim_matches(|c| matches!(c, '"' | '\'' | '\u{201c}' | '\u{201d}' | '「' | '」' | '『' | '』'))
            .trim();
        if next == stripped {
            break;
        }
        stripped = next;
    }
    let title = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    let fits = !title.is_empty()
        && title.chars().count() <= MAX_TITLE_CHARS
        && title.split_whitespace().count() <= MAX_TITLE_WORDS;
    fits.then_some(title)
}

fn clip_chars(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

pub fn title_is_draft(conn: &Connection, conversation_id: i64) -> Result<bool> {
    let kind: Option<String> = conn
        .query_row("SELECT title_kind FROM conversations WHERE id = ?1", [conversation_id], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(kind.as_deref() == Some("draft"))
}

/// The opening of a thread as the titler reads it: what the user first said and
/// the first answer it drew. `None` where the user has not spoken yet.
fn opening_exchange(conn: &Connection, conversation_id: i64, l: Lang) -> Result<Option<String>> {
    let first = |role: &str| -> rusqlite::Result<Option<String>> {
        conn.query_row(
            "SELECT content FROM talk_messages WHERE conversation_id = ?1 AND role = ?2
             ORDER BY id LIMIT 1",
            (conversation_id, role),
            |r| r.get(0),
        )
        .optional()
    };
    let Some(user) = first("user")? else { return Ok(None) };
    let mut exchange = format!("{}: {}", mt::title_user(l), clip_chars(&user, TITLE_EXCHANGE_CHARS));
    if let Some(assistant) = first("assistant")? {
        let _ = write!(exchange, "\n{}: {}", mt::title_assistant(l), clip_chars(&assistant, TITLE_EXCHANGE_CHARS));
    }
    Ok(Some(exchange))
}

/// One tool-less call that names the thread.
fn ask_for_title(llm: &dyn LLMProvider, system: &str, exchange: &str) -> Result<String> {
    let messages = [Message::User(exchange.to_string())];
    let req = ChatRequest { system, messages: &messages, tools: &[], background: true, plain: true, must_call: None, model: None, effort: None };
    let reply = llm.chat(&req)?.text;
    normalize_title(&reply)
        .ok_or_else(|| anyhow::anyhow!("not a title: {:?}", clip_chars(&reply, 80)))
}

/// Stores a generated title; false where the user renamed the thread or another
/// pass named it first.
pub fn set_title_if_draft(conn: &Connection, conversation_id: i64, title: &str) -> Result<bool> {
    let rows = conn.execute(
        "UPDATE conversations SET title = ?1, title_kind = 'generated'
         WHERE id = ?2 AND title_kind = 'draft'",
        (title, conversation_id),
    )?;
    Ok(rows > 0)
}

/// The summary pass's title: it may better an earlier generated one, but never
/// replaces a name the user typed.
pub fn set_title_unless_renamed(
    conn: &Connection,
    conversation_id: i64,
    title: &str,
) -> Result<bool> {
    let rows = conn.execute(
        "UPDATE conversations SET title = ?1, title_kind = 'generated'
         WHERE id = ?2 AND title_kind != 'user'",
        (title, conversation_id),
    )?;
    Ok(rows > 0)
}

/// Names a thread from its opening exchange. Blocking, and meant to run off the
/// turn that triggered it: the DB lock is taken for the reads and the write, and
/// never held across the provider call. Without a real LLM there is nothing to
/// ask, so the draft title stands.
pub fn generate_title(state: &AppState, user_id: i64, username: &str, conversation_id: i64) {
    if state.providers_info.llm.is_none() || state.skip_keyless(user_id, "title") {
        return;
    }
    let llm = state.llm_for(user_id);
    let lang = Lang::for_user(&state.config_dir, username);
    let exchange = {
        let conn = state.db();
        match title_is_draft(&conn, conversation_id) {
            Ok(true) => opening_exchange(&conn, conversation_id, lang),
            Ok(false) => return,
            Err(e) => Err(e),
        }
    };
    let named = match exchange {
        Ok(None) => return,
        Ok(Some(exchange)) => crate::prompts::load_in(&state.config_dir, "title", lang)
            .map(|system| crate::agent::with_language_line(system, &state.config_dir, username))
            .and_then(|system| {
                crate::usage::metered(&state.db, user_id, "Title", || ask_for_title(llm.as_ref(), &system, &exchange))
            })
            .and_then(|title| {
                let conn = state.db();
                set_title_if_draft(&conn, conversation_id, &title)
            }),
        Err(e) => Err(e),
    };
    match named {
        Ok(true) => state.hub.broadcast_changed(user_id),
        Ok(false) => {}
        Err(e) => {
            let conn = state.db();
            let _ = crate::log::record(
                &conn,
                Some(user_id),
                "title_error",
                &format!("conversation {conversation_id}: {e:#}"),
            );
        }
    }
}

type StopFlag = std::sync::Arc<std::sync::atomic::AtomicBool>;

/// Each user's turn in flight: its thread and every agent frame sent so far, so a
/// client that opens the thread mid-turn can catch up. The entry holds the user's
/// talk slot; taking it out frees it.
#[derive(Default)]
pub struct LiveTurns(std::sync::Mutex<std::collections::HashMap<i64, LiveTurn>>);

struct LiveTurn {
    conversation_id: i64,
    turn: i64,
    lang: Lang,
    frames: Vec<String>,
    /// The run of streamed pieces since the last other frame, kept as one.
    run: Option<Run>,
    /// The reply streamed since the last tool call.
    said: String,
    /// The tool calls under way, by index; each one's row is written when its result comes.
    steps: std::collections::BTreeMap<usize, LiveStep>,
    stop: StopFlag,
    _permit: crate::TalkPermit,
}

struct LiveStep {
    name: String,
    args: String,
}

struct Run {
    thinking: bool,
    text: String,
    seq: u64,
}

impl LiveTurn {
    fn run_frame(&self, run: &Run) -> String {
        let text = &run.text;
        let event = if run.thinking { AgentEvent::ThinkingDelta { text } } else { AgentEvent::ReplyDelta { text } };
        crate::channels::ws::agent_frame(Some(self.conversation_id), run.seq, &event)
    }

    fn close_run(&mut self) {
        if let Some(run) = self.run.take() {
            let frame = self.run_frame(&run);
            self.frames.push(frame);
        }
    }
}

impl LiveTurns {
    fn begin(&self, user_id: i64, conversation_id: i64, turn: i64, lang: Lang, stop: StopFlag, permit: crate::TalkPermit) {
        let entry = LiveTurn {
            conversation_id,
            turn,
            lang,
            frames: Vec::new(),
            run: None,
            said: String::new(),
            steps: Default::default(),
            stop,
            _permit: permit,
        };
        let replaced = self.lock().insert(user_id, entry);
        drop(replaced);
    }

    /// Asks the user's turn to stop, in `conversation_id` when given; `None`
    /// when no such turn runs.
    fn stop(&self, user_id: i64, conversation_id: Option<i64>) -> Option<StopFlag> {
        let turns = self.lock();
        let turn = turns.get(&user_id).filter(|t| conversation_id.is_none_or(|id| id == t.conversation_id))?;
        turn.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        Some(turn.stop.clone())
    }

    fn owns(&self, user_id: i64, stop: &StopFlag) -> bool {
        self.lock().get(&user_id).is_some_and(|t| std::sync::Arc::ptr_eq(&t.stop, stop))
    }

    /// Takes the user's entry out while it is still the one `stop` belongs to.
    fn take(&self, user_id: i64, stop: &StopFlag) -> Option<LiveTurn> {
        let mut turns = self.lock();
        if !turns.get(&user_id).is_some_and(|t| std::sync::Arc::ptr_eq(&t.stop, stop)) {
            return None;
        }
        turns.remove(&user_id)
    }

    /// Keeps `event` for a client that opens the thread later; a streamed piece
    /// joins the run before it, up to what one frame carries. False once the
    /// turn is no longer the live one.
    fn record(&self, user_id: i64, stop: &StopFlag, seq: u64, event: &AgentEvent, frame: &str) -> bool {
        let mut turns = self.lock();
        let Some(turn) = turns.get_mut(&user_id).filter(|t| std::sync::Arc::ptr_eq(&t.stop, stop)) else {
            return false;
        };
        let (thinking, text) = match *event {
            AgentEvent::ThinkingDelta { text } => (true, text),
            AgentEvent::ReplyDelta { text } => {
                turn.said.push_str(text);
                (false, text)
            }
            _ => {
                match *event {
                    AgentEvent::ToolCall { index, name, args } => {
                        turn.steps.insert(index, LiveStep { name: name.to_string(), args: args.to_string() });
                        turn.said.clear();
                    }
                    AgentEvent::ToolResult { index, .. } => {
                        turn.steps.remove(&index);
                    }
                    _ => {}
                }
                turn.close_run();
                turn.frames.push(frame.to_string());
                return true;
            }
        };
        let joins = turn.run.as_ref().is_some_and(|r| {
            r.thinking == thinking && r.text.len() + text.len() <= crate::channels::ws::MAX_FRAME_TEXT
        });
        if !joins {
            turn.close_run();
        }
        let run = turn.run.get_or_insert_with(|| Run { thinking, text: String::new(), seq });
        run.text.push_str(text);
        run.seq = seq;
        true
    }

    /// `{"conversation_id": …, "frames": [...]}` for the user's turn in flight, or `null`.
    pub fn snapshot_json(&self, user_id: i64) -> String {
        match self.lock().get(&user_id) {
            Some(turn) => {
                let tail = turn.run.as_ref().map(|run| turn.run_frame(run));
                format!(
                    r#"{{"conversation_id":{},"frames":[{}]}}"#,
                    turn.conversation_id,
                    turn.frames.iter().chain(&tail).map(String::as_str).collect::<Vec<_>>().join(",")
                )
            }
            None => "null".to_string(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<i64, LiveTurn>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Stops the user's turn, in `conversation_id` when given, and returns once it
/// has ended. A turn still held up after `talk_stop_grace`, in a provider call
/// or a tool, is let go: its tool calls and the reply streamed so far are kept
/// as stopped, its slot is freed, and nothing the session does after that is
/// kept in the thread; its trace is still written once the session returns.
pub async fn stop_turn(state: &AppState, user_id: i64, conversation_id: Option<i64>) {
    let Some(stop) = state.live_turns.stop(user_id, conversation_id) else { return };
    let until = tokio::time::Instant::now() + state.talk_stop_grace;
    while state.live_turns.owns(user_id, &stop) {
        if tokio::time::Instant::now() >= until {
            let st = state.clone();
            let _ = tokio::task::spawn_blocking(move || let_go(&st, user_id, &stop)).await;
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

fn let_go(state: &AppState, user_id: i64, stop: &StopFlag) {
    let conn = state.db();
    let Some(turn) = state.live_turns.take(user_id, stop) else { return };
    let now = jiff::Timestamp::now();
    let kept = owned(&conn, user_id, turn.conversation_id).and_then(|mine| {
        if mine {
            let cut = crate::text::step_stopped(turn.lang);
            for step in turn.steps.values() {
                append_tool(&conn, turn.conversation_id, &step.name, &step.args, &cut, false, None, now)?;
            }
            let reply = crate::text::stopped_after(turn.lang, &turn.said);
            append_assistant(&conn, turn.conversation_id, &reply, "", 0, now)?;
            touch(&conn, turn.conversation_id, now)?;
        }
        Ok(())
    });
    if let Err(e) = kept {
        let _ = crate::log::record(&conn, Some(user_id), "talk_error", &format!("keeping a stopped turn: {e:#}"));
    }
    drop(conn);
    let done = serde_json::json!({"type": "talk_done", "conversation_id": turn.conversation_id, "turn": turn.turn});
    drop(turn);
    state.hub.send(user_id, &done.to_string());
}

/// Ends the live turn when the turn's work is over, however it ended, and tells
/// the user's clients to read the thread again, or why the turn failed. A turn
/// a stop already let go says nothing more.
struct LiveGuard<'a> {
    state: &'a AppState,
    user_id: i64,
    conversation_id: i64,
    turn: i64,
    lang: Lang,
    stop: StopFlag,
    let_go: &'a std::cell::Cell<bool>,
    /// Why the turn failed, for a client no longer waiting on its request.
    failure: Option<crate::failure::Reason>,
}

impl Drop for LiveGuard<'_> {
    fn drop(&mut self) {
        let ended = self.state.live_turns.take(self.user_id, &self.stop);
        if self.let_go.get() {
            return;
        }
        let mut done =
            serde_json::json!({"type": "talk_done", "conversation_id": self.conversation_id, "turn": self.turn});
        if let Some(reason) = self.failure {
            done["failure"] = serde_json::json!({"reason": reason, "error": crate::text::failure_reason(self.lang, reason)});
        }
        drop(ended);
        self.state.hub.send(self.user_id, &done.to_string());
    }
}

pub struct Turn {
    pub conversation_id: i64,
    pub reply: String,
    pub steps: Vec<SessionStep>,
    pub reasoning: String,
    pub thought_ms: u64,
}

/// A turn under way: its thread, and the row of the message it answers.
pub struct Started {
    pub conversation_id: i64,
    pub turn: i64,
}

#[derive(Debug)]
pub enum TurnError {
    Blank,
    /// Longer than the user's `message_max_bytes`, which it carries.
    TooLong(usize),
    NotFound,
    DailyCap,
    Busy(crate::TalkBusy),
    /// A stop let the turn go; what it did is in its thread already.
    Stopped,
    /// The session did not finish; nothing it began stays persisted.
    Unavailable(crate::failure::Failure),
    Internal,
}

/// One turn of a conversation, wherever the user spoke from: the same session,
/// the same thread notes, the same rows in the same order. `conversation` is
/// `None` to open a thread, titled from the message. The thread and the user's
/// message are written before the session runs, so the turn shows wherever the
/// thread is opened; a session that fails takes both back. A new thread keeps
/// `opens_with` as its model pick.
#[allow(clippy::too_many_arguments)]
pub async fn run_turn(
    state: &AppState,
    user_id: i64,
    username: &str,
    conversation: Option<i64>,
    message: &str,
    via: Via,
    started: Option<tokio::sync::oneshot::Sender<Started>>,
    opens_with: crate::models::Pick,
) -> Result<Turn, TurnError> {
    turn(state, user_id, username, conversation, message, via, started, false, opens_with).await
}

/// `run_turn` that waits for the user's other session, or a free slot, rather
/// than refusing with `Busy`.
pub async fn run_turn_when_free(
    state: &AppState,
    user_id: i64,
    username: &str,
    conversation: Option<i64>,
    message: &str,
    via: Via,
) -> Result<Turn, TurnError> {
    turn(state, user_id, username, conversation, message, via, None, true, crate::models::Pick::default()).await
}

#[allow(clippy::too_many_arguments)]
async fn turn(
    state: &AppState,
    user_id: i64,
    username: &str,
    conversation: Option<i64>,
    message: &str,
    via: Via,
    started: Option<tokio::sync::oneshot::Sender<Started>>,
    wait: bool,
    opens_with: crate::models::Pick,
) -> Result<Turn, TurnError> {
    let message = message.trim().to_string();
    if message.is_empty() {
        return Err(TurnError::Blank);
    }
    let max = crate::tuning::of(&state.config_dir, username).message_max_bytes() as usize;
    if message.len() > max {
        return Err(TurnError::TooLong(max));
    }
    {
        let conn = state.db();
        let _ = crate::presence::touch(&conn, user_id, jiff::Timestamp::now());
    }
    let mut notes: Vec<String> = Vec::new();
    let lang = Lang::for_user(&state.config_dir, username);
    let history_limit = crate::tuning::of(&state.config_dir, username).history_limit() as usize;
    if let Some(id) = conversation {
        let conn = state.db();
        match owned(&conn, user_id, id) {
            Ok(true) => {}
            Ok(false) => return Err(TurnError::NotFound),
            Err(_) => return Err(TurnError::Internal),
        }
        match checkin_date(&conn, id) {
            Ok(Some(date)) => notes.push(mt::checkin_thread_note(lang, &date)),
            Ok(None) => {}
            Err(_) => return Err(TurnError::Internal),
        }
        if window_start(text_turns(&conn, id).unwrap_or(0), history_limit) > 0 {
            if let Ok(Some((summary, _))) = summary(&conn, id) {
                notes.push(mt::summary_thread_note(lang, &summary));
            }
        }
    }
    let thread_note = (!notes.is_empty()).then(|| notes.join("\n\n"));
    if crate::api::daily_cap_reached(state, user_id) {
        return Err(TurnError::DailyCap);
    }
    let permit = if wait {
        state.talk_gate.enter(user_id).await
    } else {
        state.talk_gate.try_enter(user_id).map_err(TurnError::Busy)?
    };

    let st = state.clone();
    let session_user = username.to_string();
    let said = message.clone();
    let result = tokio::task::spawn_blocking(move || {
        let llm = st.llm_for(user_id);
        let mut deps = SessionDeps {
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
            thread_note,
            share: None,
            caller: Some(&st),
            conversation_id: None,
        };
        let now = jiff::Timestamp::now();
        let (past, conv_id, user_row) = {
            let conn = st.db();
            if let Some(id) = conversation {
                anyhow::ensure!(owned(&conn, user_id, id)?, "the conversation was deleted before the turn began");
            }
            let past = match conversation {
                Some(id) => talk_history(&conn, id, history_limit)?,
                None => Vec::new(),
            };
            let conv_id = if let Some(id) = conversation {
                id
            } else {
                let id = create(&conn, user_id, &title_from(&said), now)?;
                let pick = crate::models::Pick {
                    model: crate::models::still_offered(llm.as_ref(), opens_with.model),
                    effort: opens_with.effort,
                };
                if pick != crate::models::Pick::default() {
                    crate::models::set_conversation_pick(&conn, user_id, id, &pick)?;
                }
                id
            };
            append_text(&conn, conv_id, "user", &said, now)?;
            let user_row = conn.last_insert_rowid();
            touch(&conn, conv_id, now)?;
            (past, conv_id, user_row)
        };
        deps.conversation_id = Some(conv_id);
        let stop = StopFlag::default();
        let lang = Lang::for_user(&st.config_dir, &session_user);
        // the user's slot goes with the live turn, freed when it ends or is let go;
        // the global one stays with this session until it returns
        let mut slot = permit;
        st.live_turns.begin(user_id, conv_id, user_row, lang, stop.clone(), slot.split_user());
        let let_go = std::cell::Cell::new(false);
        let mut live = LiveGuard {
            state: &st,
            user_id,
            conversation_id: conv_id,
            turn: user_row,
            lang,
            stop: stop.clone(),
            let_go: &let_go,
            failure: None,
        };
        if let Some(started) = started {
            let _ = started.send(Started { conversation_id: conv_id, turn: user_row });
        }
        let outcome = (|| {
            st.hub.broadcast_changed(user_id);
            let seq = std::cell::Cell::new(0u64);
            // each call's row is written as its result comes, so a turn that never ends still shows what it did
            let thought = std::cell::RefCell::new(String::new());
            let calls = std::cell::RefCell::new(std::collections::HashMap::<usize, (String, Option<String>)>::new());
            let written = std::cell::RefCell::new(Vec::<i64>::new());
            let on_event = |ev: AgentEvent| {
                let n = seq.replace(seq.get() + 1);
                let frame = crate::channels::ws::agent_frame(Some(conv_id), n, &ev);
                match ev {
                    AgentEvent::Thinking { text } | AgentEvent::ThinkingDelta { text } => thought.borrow_mut().push_str(text),
                    AgentEvent::ToolCall { index, args, .. } => {
                        let taken = std::mem::take(&mut *thought.borrow_mut());
                        let thinking = Some(taken.trim().to_string()).filter(|t| !t.is_empty());
                        calls.borrow_mut().insert(index, (args.to_string(), thinking));
                    }
                    _ => {}
                }
                let live = if let AgentEvent::ToolResult { index, name, result, is_error } = ev {
                    let conn = st.db();
                    let live = st.live_turns.record(user_id, &stop, n, &ev, &frame);
                    if live && owned(&conn, user_id, conv_id).unwrap_or(false) {
                        let (args, thinking) = calls.borrow_mut().remove(&index).unwrap_or_default();
                        match append_tool(&conn, conv_id, name, &args, result, is_error, thinking.as_deref(), now) {
                            Ok(()) => written.borrow_mut().push(conn.last_insert_rowid()),
                            Err(e) => {
                                let _ = crate::log::record(&conn, Some(user_id), "talk_error", &format!("writing a step: {e:#}"));
                            }
                        }
                    }
                    live
                } else {
                    st.live_turns.record(user_id, &stop, n, &ev, &frame)
                };
                if live {
                    st.hub.send(user_id, &frame);
                }
            };
            let out = match crate::agent::run_session_stoppable(
                &deps,
                user_id,
                &session_user,
                crate::tools::SessionKind::Talk,
                now,
                &past,
                &said,
                &on_event,
                Some(&stop),
            ) {
                Ok(out) => out,
                Err(e) => {
                    let conn = st.db();
                    let Some(_held) = st.live_turns.take(user_id, &stop) else {
                        let_go.set(true);
                        return Ok(None);
                    };
                    let undone = if conversation.is_some() {
                        std::iter::once(user_row).chain(written.borrow().iter().copied()).try_for_each(|row| {
                            conn.execute(
                                "DELETE FROM talk_messages WHERE id = ?1 AND conversation_id IN
                                    (SELECT id FROM conversations WHERE id = ?2 AND user_id = ?3)",
                                (row, conv_id, user_id),
                            )
                            .map(drop)
                        })
                    } else {
                        conn.execute("DELETE FROM conversations WHERE id = ?1 AND user_id = ?2", (conv_id, user_id)).map(drop)
                    };
                    if let Err(undo) = undone {
                        let _ = crate::log::record(&conn, Some(user_id), "talk_error", &format!("undoing the turn: {undo:#}"));
                    }
                    return Err(e);
                }
            };
            let reply = if out.reply.trim().is_empty() {
                let lang = crate::text::Lang::for_user(&st.config_dir, &session_user);
                if st.has_assistant() {
                    crate::text::unwritten_reply(lang, crate::agent::changed_anything(&out.steps))
                } else {
                    crate::text::empty_reply(lang)
                }
            } else {
                out.reply.clone()
            };
            let conn = st.db();
            let Some(_held) = st.live_turns.take(user_id, &stop) else {
                let_go.set(true);
                return Ok(None);
            };
            anyhow::ensure!(owned(&conn, user_id, conv_id)?, "the conversation was deleted mid-turn");
            append_assistant(&conn, conv_id, &reply, &out.reasoning, out.thought_ms, now)?;
            touch(&conn, conv_id, now)?;
            mark_via(&conn, conv_id, via, now)?;
            Ok::<_, anyhow::Error>(Some(Turn {
                conversation_id: conv_id,
                reply,
                steps: out.steps,
                reasoning: out.reasoning,
                thought_ms: out.thought_ms,
            }))
        })();
        if let Err(e) = &outcome {
            live.failure = Some(crate::failure::Failure::of(e).reason);
        }
        outcome
    })
    .await;
    match result {
        Ok(Ok(None)) => Err(TurnError::Stopped),
        Ok(Ok(Some(turn))) => {
            let st = state.clone();
            let titled_user = username.to_string();
            let conv_id = turn.conversation_id;
            tokio::task::spawn_blocking(move || {
                generate_title(&st, user_id, &titled_user, conv_id);
            });
            Ok(turn)
        }
        Ok(Err(e)) => {
            let conn = state.db();
            let _ = crate::log::record(&conn, Some(user_id), "talk_error", &format!("{e:#}"));
            Err(TurnError::Unavailable(crate::failure::Failure::of(&e)))
        }
        Err(e) => {
            let conn = state.db();
            let _ =
                crate::log::record(&conn, Some(user_id), "talk_error", &format!("talk task failed: {e}"));
            Err(TurnError::Internal)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn_with_conversation() -> Connection {
        let conn = crate::db::open_memory().unwrap();
        conn.execute(
            "INSERT INTO users (username, pass_hash, role) VALUES ('aki', 'x', 'member')",
            [],
        )
        .unwrap();
        create(&conn, 1, "chat", jiff::Timestamp::now()).unwrap();
        conn
    }

    fn now() -> jiff::Timestamp {
        jiff::Timestamp::now()
    }

    #[test]
    fn a_call_under_way_when_its_turn_is_let_go_is_kept_as_maybe_done() {
        let conn = conn_with_conversation();
        let tmp = tempfile::tempdir().unwrap();
        let state = AppState::new(conn, tmp.path().to_path_buf(), tmp.path().to_path_buf());
        let stop = StopFlag::default();
        let permit = state.talk_gate.try_enter(1).unwrap();
        state.live_turns.begin(1, 1, 1, Lang::En, stop.clone(), permit);
        let call = AgentEvent::ToolCall { index: 0, name: "task_save", args: "{}" };
        state.live_turns.record(1, &stop, 0, &call, "{}");
        let_go(&state, 1, &stop);
        let (content, is_error): (String, bool) = state
            .db()
            .query_row("SELECT content, is_error FROM talk_messages WHERE role = 'tool'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((content, is_error), (crate::text::step_stopped(Lang::En), false));
        assert!(state.talk_gate.try_enter(1).is_ok(), "the user's slot is free again");
    }

    #[test]
    fn streamed_pieces_are_kept_as_runs() {
        let live = LiveTurns::default();
        let stop = StopFlag::default();
        let permit = std::sync::Arc::new(crate::TalkGate::new()).try_enter(1).unwrap();
        live.begin(1, 9, 3, Lang::En, stop.clone(), permit);
        let mut seq = 0;
        let mut record = |ev: AgentEvent| {
            live.record(1, &stop, seq, &ev, &crate::channels::ws::agent_frame(Some(9), seq, &ev));
            seq += 1;
        };
        record(AgentEvent::ThinkingDelta { text: "a " });
        record(AgentEvent::ThinkingDelta { text: "plan" });
        record(AgentEvent::ToolCall { index: 0, name: "task_list", args: "{}" });
        record(AgentEvent::ReplyDelta { text: "Do" });
        record(AgentEvent::ReplyDelta { text: "ne" });
        let snap: serde_json::Value = serde_json::from_str(&live.snapshot_json(1)).unwrap();
        let frames: Vec<_> =
            snap["frames"].as_array().unwrap().iter().map(|f| (f["seq"].as_u64().unwrap(), f["event"].clone())).collect();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0], (1, serde_json::json!({"kind": "thinking_delta", "text": "a plan"})));
        assert_eq!(frames[1].0, 2);
        assert_eq!(frames[2], (4, serde_json::json!({"kind": "reply_delta", "text": "Done"})));
    }

    #[test]
    fn the_window_start_moves_only_every_step() {
        const LIMIT: usize = 32;
        assert_eq!(window_start(0, LIMIT), 0);
        assert_eq!(window_start(LIMIT + HISTORY_STEP - 1, LIMIT), 0);
        assert_eq!(window_start(LIMIT + HISTORY_STEP, LIMIT), HISTORY_STEP);
        assert_eq!(window_start(LIMIT + 2 * HISTORY_STEP - 1, LIMIT), HISTORY_STEP);
        for turns in 0..200 {
            let kept = turns - window_start(turns, LIMIT);
            assert!(kept == turns || (LIMIT..LIMIT + HISTORY_STEP).contains(&kept), "{turns}");
        }
    }

    #[test]
    fn an_unanswered_checkin_asks_again_in_its_own_thread_and_what_named_it_still_does() {
        let conn = conn_with_conversation();
        let morning: jiff::Timestamp = "2026-09-17T00:00:00Z".parse().unwrap();
        let noon: jiff::Timestamp = "2026-09-17T03:00:00Z".parse().unwrap();
        let first =
            checkin_thread(&conn, 1, "2026-09-17", "08:00", "Morning — how did you sleep?", crate::text::Lang::En, morning)
                .unwrap();
        assert_ne!(first, 1, "the user's own thread is never reused");
        conn.execute(
            "UPDATE conversations SET summary = 'slept badly', summary_through = 1 WHERE id = ?1",
            [first],
        )
        .unwrap();
        conn.execute_batch(&format!(
            "INSERT INTO plans (user_id, date, created_at) VALUES (1, '2026-09-17', 'x');
             INSERT INTO events (plan_id, kind, wall_time, status, conversation_id) VALUES (1, 'trigger', '08:15', 'done', {first});
             INSERT INTO events (plan_id, kind, wall_time, status, conversation_id) VALUES (1, 'trigger', '08:30', 'pending', {first});
             INSERT INTO work_sessions (user_id, title, started_at, conversation_id) VALUES (1, 'essay', 'x', {first});
             INSERT INTO voice_calls (id, user_id, direction, state, ring_by, created_at, conversation_id, thread_id)
                 VALUES ('ended', 1, 'outbound', 'ended', 'x', 'x', {first}, {first});"
        ))
        .unwrap();
        let next =
            checkin_thread(&conn, 1, "2026-09-17", "11:00", "Midday. How is it going?", crate::text::Lang::En, noon)
                .unwrap();
        assert_eq!(next, first, "the thread keeps its id");
        let rows = messages_json(&conn, next).unwrap();
        assert_eq!(rows.len(), 1, "the ignored question is taken out");
        assert_eq!(rows[0]["content"], "Midday. How is it going?");
        assert_eq!(summary(&conn, next).unwrap(), None, "a summary of what was taken out goes with it");
        let pointing: i64 = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM events WHERE conversation_id = ?1)
                      + (SELECT COUNT(*) FROM work_sessions WHERE conversation_id = ?1)
                      + (SELECT COUNT(*) FROM voice_calls WHERE conversation_id = ?1 AND thread_id = ?1)",
                [next],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pointing, 4, "everything that named the thread still does");

        let (title, updated): (String, String) = conn
            .query_row("SELECT title, updated_at FROM conversations WHERE id = ?1", [next], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(title, "Thursday's 11:00 check-in", "the opener names the day, not the question");
        assert_eq!(updated, noon.to_string());
        assert_eq!(checkin_date(&conn, next).unwrap().as_deref(), Some("2026-09-17"));
        assert_eq!(checkin_date(&conn, 1).unwrap(), None);
        assert_eq!(checkin_date(&conn, 99).unwrap(), None);

        let tomorrow = checkin_thread(&conn, 1, "2026-09-18", "08:00", "Morning again", crate::text::Lang::En, noon).unwrap();
        assert!(owned(&conn, 1, next).unwrap(), "another day's check-in leaves this one be");
        assert_ne!(tomorrow, next);
    }

    #[test]
    fn a_checkin_with_a_call_on_its_thread_keeps_the_thread() {
        let conn = conn_with_conversation();
        let at: jiff::Timestamp = "2026-09-17T00:00:00Z".parse().unwrap();
        let first = checkin_thread(&conn, 1, "2026-09-17", "08:00", "How did you sleep?", crate::text::Lang::En, at).unwrap();
        conn.execute(
            "INSERT INTO voice_calls (id, user_id, direction, state, ring_by, created_at, message)
             VALUES ('c', 1, 'outbound', 'ringing', 'x', 'x', ?1)",
            [format!(r#"{{"conversation_id":{first}}}"#)],
        )
        .unwrap();
        let next = checkin_thread(&conn, 1, "2026-09-17", "11:00", "Midday?", crate::text::Lang::En, at).unwrap();
        assert_eq!(next, first);
        assert_eq!(messages_json(&conn, first).unwrap().len(), 2);
    }

    #[test]
    fn a_checkin_the_user_answered_is_left_to_them_and_the_next_opens_another() {
        let conn = conn_with_conversation();
        let at: jiff::Timestamp = "2026-09-17T00:00:00Z".parse().unwrap();
        let first = checkin_thread(&conn, 1, "2026-09-17", "08:00", "How did you sleep?", crate::text::Lang::En, at).unwrap();
        append_text(&conn, first, "user", "badly, let's talk", at).unwrap();
        let next = checkin_thread(&conn, 1, "2026-09-17", "11:00", "Midday. How is it going?", crate::text::Lang::En, at).unwrap();
        assert_ne!(next, first, "a check-in never lands in the middle of a conversation");
        let again = checkin_thread(&conn, 1, "2026-09-17", "14:00", "Afternoon.", crate::text::Lang::En, at).unwrap();
        assert_eq!(again, next, "an unanswered one asks again in place");
        let rows = messages_json(&conn, next).unwrap();
        assert_eq!(rows.iter().map(|r| r["content"].as_str().unwrap()).collect::<Vec<_>>(), ["Afternoon."]);
        let kept = messages_json(&conn, first).unwrap();
        assert_eq!(
            kept.iter().map(|r| r["content"].as_str().unwrap()).collect::<Vec<_>>(),
            ["How did you sleep?", "badly, let's talk"],
            "a thread the user wrote in is never touched"
        );
    }

    #[test]
    fn a_checkin_thread_belongs_to_its_user_alone() {
        let conn = conn_with_conversation();
        conn.execute(
            "INSERT INTO users (username, pass_hash, role) VALUES ('bo', 'x', 'member')",
            [],
        )
        .unwrap();
        let mine = checkin_thread(&conn, 1, "2026-09-17", "09:00", "hi", crate::text::Lang::En, now()).unwrap();
        let theirs = checkin_thread(&conn, 2, "2026-09-17", "09:00", "hi", crate::text::Lang::En, now()).unwrap();
        assert_ne!(mine, theirs);
        assert!(owned(&conn, 2, theirs).unwrap());
        assert!(!owned(&conn, 2, mine).unwrap());
    }

    #[test]
    fn history_after_replays_only_the_rows_a_summary_missed() {
        let conn = conn_with_conversation();
        for i in 0..4 {
            append_text(&conn, 1, "user", &format!("m{i}"), now()).unwrap();
            append_tool(&conn, 1, "task_create", "{}", "{}", false, None, now()).unwrap();
        }
        let after: i64 = conn
            .query_row("SELECT id FROM talk_messages WHERE content = 'm1'", [], |r| r.get(0))
            .unwrap();
        let msgs = history_after(&conn, 1, after, 10).unwrap();
        assert_eq!(msgs.len(), 2);
        assert!(matches!(&msgs[0], Message::User(t) if t == "m2"));
        assert!(matches!(&msgs[1], Message::User(t) if t == "m3"));

        let msgs = history_after(&conn, 1, after, 1).unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(matches!(&msgs[0], Message::User(t) if t == "m3"));
        assert_eq!(history_after(&conn, 1, 0, 10).unwrap().len(), 4);
        assert_eq!(text_turns(&conn, 1).unwrap(), 4);
    }

    #[test]
    fn a_stored_summary_reads_back_with_the_row_it_covers() {
        let conn = conn_with_conversation();
        assert_eq!(summary(&conn, 1).unwrap(), None);
        append_text(&conn, 1, "user", "hi", now()).unwrap();
        let at: jiff::Timestamp = "2026-09-17T09:00:00Z".parse().unwrap();
        store_summary(&conn, 1, "Aki said hello.", 1, at).unwrap();
        assert_eq!(summary(&conn, 1).unwrap(), Some(("Aki said hello.".to_string(), 1)));
        let when: String = conn
            .query_row("SELECT summarized_at FROM conversations WHERE id = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(when, at.to_string());
        assert_eq!(summary(&conn, 99).unwrap(), None);
    }

    #[test]
    fn title_from_passes_short_messages_through() {
        assert_eq!(title_from("call mom"), "call mom");
    }

    #[test]
    fn title_from_collapses_whitespace_runs() {
        assert_eq!(title_from("  call\n\n  mom   today \t"), "call mom today");
    }

    #[test]
    fn title_from_truncates_on_a_char_boundary() {
        let title = title_from(&"日".repeat(100));
        assert!(title.ends_with('…'));
        assert_eq!(title.chars().count(), MAX_TITLE_CHARS);
        assert!(title.chars().take(MAX_TITLE_CHARS - 1).all(|c| c == '日'));

        let exact = "a".repeat(MAX_TITLE_CHARS);
        assert_eq!(title_from(&exact), exact);
    }

    #[test]
    fn a_title_is_kept_only_when_it_reads_as_a_name() {
        for (raw, want) in [
            ("AP Physics test on Friday", Some("AP Physics test on Friday")),
            ("  \"Dentist on Tuesday\".  ", Some("Dentist on Tuesday")),
            ("\u{201c}Grandma's birthday\u{201d}", Some("Grandma's birthday")),
            ("Essay   plan\tfor Monday", Some("Essay plan for Monday")),
            ("金曜日の物理のテスト", Some("金曜日の物理のテスト")),
            ("「金曜の物理のテスト」。", Some("金曜の物理のテスト")),
            ("物理のテスト（金曜）", None),
            ("   ", None),
            ("Title: a thread about\nthe essay", None),
            ("A title (about the essay)", None),
            ("a b c d e f g h i", None),
            ("x the user asked what to do about the physics test that is set for Friday", None),
        ] {
            assert_eq!(normalize_title(raw).as_deref(), want, "{raw:?}");
        }
    }

    #[test]
    fn a_generated_title_replaces_a_draft_and_never_a_rename() {
        use crate::providers::{mock::MockLLM, ChatResponse};
        let conn = conn_with_conversation();
        assert!(opening_exchange(&conn, 1, Lang::En).unwrap().is_none());
        append_text(&conn, 1, "user", &"の".repeat(TITLE_EXCHANGE_CHARS + 50), now()).unwrap();
        append_text(&conn, 1, "assistant", "I put it in Now.", now()).unwrap();

        let exchange = opening_exchange(&conn, 1, Lang::En).unwrap().unwrap();
        assert_eq!(
            exchange.lines().next().unwrap().chars().count(),
            TITLE_EXCHANGE_CHARS + "User: ".len(),
            "each turn is clipped"
        );
        assert!(exchange.ends_with("Assistant: I put it in Now."));

        let llm = MockLLM::scripted(vec![
            ChatResponse { text: " \"Physics test on Friday\" ".into(), tool_calls: vec![] },
            ChatResponse { text: "Second thoughts".into(), tool_calls: vec![] },
        ]);
        assert!(title_is_draft(&conn, 1).unwrap());
        let title = ask_for_title(&llm, "name it", &exchange).unwrap();
        assert_eq!(title, "Physics test on Friday");
        assert!(set_title_if_draft(&conn, 1, &title).unwrap());
        assert!(!title_is_draft(&conn, 1).unwrap());

        let again = ask_for_title(&llm, "name it", &exchange).unwrap();
        assert!(!set_title_if_draft(&conn, 1, &again).unwrap(), "a named thread is left alone");
        assert!(set_title_unless_renamed(&conn, 1, &again).unwrap());

        conn.execute("UPDATE conversations SET title_kind = 'user' WHERE id = 1", []).unwrap();
        assert!(!set_title_unless_renamed(&conn, 1, "something else").unwrap());
        let (title, kind): (String, String) = conn
            .query_row("SELECT title, title_kind FROM conversations WHERE id = 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((title.as_str(), kind.as_str()), ("Second thoughts", "user"));
    }

    #[test]
    fn a_reply_that_is_not_a_title_is_an_error_rather_than_a_name() {
        use crate::providers::{mock::MockLLM, ChatResponse};
        let llm = MockLLM::scripted(vec![ChatResponse {
            text: "The user asked about their physics test, which is on Friday.".into(),
            tool_calls: vec![],
        }]);
        let err = ask_for_title(&llm, "name it", "User: hi").unwrap_err().to_string();
        assert!(err.contains("not a title"), "{err}");
    }

    #[test]
    fn the_role_check_rejects_unknown_roles() {
        let conn = conn_with_conversation();
        assert!(append_text(&conn, 1, "system", "x", now()).is_err());
    }

    #[test]
    fn history_excludes_tool_rows_and_maps_roles_oldest_first() {
        let conn = conn_with_conversation();
        append_text(&conn, 1, "user", "hi", now()).unwrap();
        append_tool(&conn, 1, "task_create", r#"{"title":"x"}"#, "{}", false, None, now()).unwrap();
        append_text(&conn, 1, "assistant", "done", now()).unwrap();

        let msgs = history(&conn, 1, 10).unwrap();
        assert_eq!(msgs.len(), 2);
        assert!(matches!(&msgs[0], Message::User(t) if t == "hi"));
        assert!(
            matches!(&msgs[1], Message::Assistant { text, tool_calls } if text == "done" && tool_calls.is_empty())
        );
    }

    #[test]
    fn history_limit_takes_the_last_rows() {
        let conn = conn_with_conversation();
        for i in 0..5 {
            append_text(&conn, 1, "user", &format!("m{i}"), now()).unwrap();
        }
        let msgs = history(&conn, 1, 2).unwrap();
        assert_eq!(msgs.len(), 2);
        assert!(matches!(&msgs[0], Message::User(t) if t == "m3"));
        assert!(matches!(&msgs[1], Message::User(t) if t == "m4"));
    }

    #[test]
    fn history_is_scoped_to_its_conversation() {
        let conn = conn_with_conversation();
        create(&conn, 1, "other", now()).unwrap();
        append_text(&conn, 1, "user", "mine", now()).unwrap();
        append_text(&conn, 2, "user", "theirs", now()).unwrap();
        let msgs = history(&conn, 1, 10).unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(matches!(&msgs[0], Message::User(t) if t == "mine"));
    }

    #[test]
    fn owned_is_false_for_another_user_and_for_absent_ids() {
        let conn = conn_with_conversation();
        conn.execute(
            "INSERT INTO users (username, pass_hash, role) VALUES ('bo', 'x', 'member')",
            [],
        )
        .unwrap();
        assert!(owned(&conn, 1, 1).unwrap());
        assert!(!owned(&conn, 2, 1).unwrap());
        assert!(!owned(&conn, 1, 99).unwrap());
    }

    #[test]
    fn touch_bumps_updated_at_without_moving_created_at() {
        let conn = crate::db::open_memory().unwrap();
        conn.execute(
            "INSERT INTO users (username, pass_hash, role) VALUES ('aki', 'x', 'member')",
            [],
        )
        .unwrap();
        let start: jiff::Timestamp = "2026-08-30T09:00:00Z".parse().unwrap();
        let id = create(&conn, 1, "chat", start).unwrap();
        let later: jiff::Timestamp = "2026-08-30T10:00:00Z".parse().unwrap();
        touch(&conn, id, later).unwrap();
        let (created, updated): (String, String) = conn
            .query_row("SELECT created_at, updated_at FROM conversations WHERE id = ?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(created, start.to_string());
        assert_eq!(updated, later.to_string());
    }

    #[test]
    fn deleting_a_conversation_cascades_to_its_messages() {
        let conn = conn_with_conversation();
        append_text(&conn, 1, "user", "hi", now()).unwrap();
        append_tool(&conn, 1, "task_create", "{}", "{}", true, None, now()).unwrap();
        conn.execute("DELETE FROM conversations WHERE id = 1", []).unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM talk_messages WHERE conversation_id = 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn append_tool_stores_the_call_beside_its_result() {
        let conn = conn_with_conversation();
        append_tool(&conn, 1, "task_create", r#"{"title":"x"}"#, r#"{"id":1}"#, true, None, now())
            .unwrap();
        let (role, content, name, args, is_error): (String, String, String, String, bool) = conn
            .query_row(
                "SELECT role, content, tool_name, tool_args, is_error FROM talk_messages WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(role, "tool");
        assert_eq!(content, r#"{"id":1}"#);
        assert_eq!(name, "task_create");
        assert_eq!(args, r#"{"title":"x"}"#);
        assert!(is_error);
    }

    #[test]
    fn append_assistant_stores_the_trace_and_messages_json_returns_it() {
        let conn = conn_with_conversation();
        append_text(&conn, 1, "user", "hi", now()).unwrap();
        append_tool(&conn, 1, "task_create", "{}", "{}", false, Some("  a task  "), now()).unwrap();
        append_assistant(&conn, 1, "done", "  first\n\nsecond  ", 2400, now()).unwrap();

        let rows = messages_json(&conn, 1).unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows[0]["reasoning"].is_null() && rows[0]["thought_ms"].is_null());
        assert_eq!(rows[1]["reasoning"], "a task");
        assert!(rows[1]["thought_ms"].is_null());
        assert_eq!(rows[2]["role"], "assistant");
        assert_eq!(rows[2]["reasoning"], "first\n\nsecond");
        assert_eq!(rows[2]["thought_ms"], 2400);
    }

    #[test]
    fn a_call_no_thinking_led_to_stores_none() {
        let conn = conn_with_conversation();
        append_tool(&conn, 1, "task_create", "{}", "{}", false, Some("   "), now()).unwrap();
        append_tool(&conn, 1, "memory_query", "{}", "{}", false, None, now()).unwrap();
        let rows = messages_json(&conn, 1).unwrap();
        assert!(rows[0]["reasoning"].is_null());
        assert!(rows[1]["reasoning"].is_null());
    }

    #[test]
    fn over_long_thinking_on_a_call_is_clipped_too() {
        let conn = conn_with_conversation();
        let long = "日".repeat(MAX_REASONING_BYTES);
        append_tool(&conn, 1, "task_create", "{}", "{}", false, Some(&long), now()).unwrap();
        let stored = messages_json(&conn, 1).unwrap()[0]["reasoning"].as_str().unwrap().to_string();
        assert!(stored.len() <= MAX_REASONING_BYTES);
        assert!(stored.ends_with('…'));
    }

    #[test]
    fn blank_reasoning_is_null_and_the_timing_is_kept() {
        let conn = conn_with_conversation();
        append_assistant(&conn, 1, "done", "   \n ", 0, now()).unwrap();
        let rows = messages_json(&conn, 1).unwrap();
        assert!(rows[0]["reasoning"].is_null());
        assert_eq!(rows[0]["thought_ms"], 0);
    }

    #[test]
    fn a_row_written_before_the_columns_existed_reads_as_null() {
        let conn = conn_with_conversation();
        append_text(&conn, 1, "assistant", "old", now()).unwrap();
        let rows = messages_json(&conn, 1).unwrap();
        assert!(rows[0]["reasoning"].is_null());
        assert!(rows[0]["thought_ms"].is_null());
    }

    #[test]
    fn over_long_reasoning_is_clipped_on_a_char_boundary() {
        let conn = conn_with_conversation();
        append_assistant(&conn, 1, "done", &"日".repeat(MAX_REASONING_BYTES), 10, now()).unwrap();
        let stored = messages_json(&conn, 1).unwrap()[0]["reasoning"].as_str().unwrap().to_string();
        assert!(stored.len() <= MAX_REASONING_BYTES);
        assert!(stored.ends_with('…'));
        assert!(stored.trim_end_matches('…').chars().all(|c| c == '日'));
    }

    #[test]
    fn append_text_leaves_the_tool_columns_null() {
        let conn = conn_with_conversation();
        append_text(&conn, 1, "user", "hi", now()).unwrap();
        let (name, args): (Option<String>, Option<String>) = conn
            .query_row("SELECT tool_name, tool_args FROM talk_messages WHERE id = 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert!(name.is_none());
        assert!(args.is_none());
    }
}
