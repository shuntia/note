use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use crate::text::{self, Lang};
use std::path::Path;

pub const MAX_TITLE_BYTES: usize = 200;
pub const MAX_PLANNED_MIN: i64 = 12 * 60;
pub const MAX_NOTES_BYTES: usize = 4000;
/// How many work rounds a pomodoro session runs before it stops on its own.
pub const MAX_ROUNDS: i64 = 16;

const COLS: &str = "id, task_id, event_id, title, planned_min, started_at, paused_at, \
                    paused_ms, mode, work_min, break_min, phase, phase_started_at, \
                    phase_paused_ms, round, notes, conversation_id, leaf_id, leaf_from_ms";

const COLS_W: &str = "w.id, w.task_id, w.event_id, w.title, w.planned_min, w.started_at, \
                      w.paused_at, w.paused_ms, w.mode, w.work_min, w.break_min, w.phase, \
                      w.phase_started_at, w.phase_paused_ms, w.round, w.notes, \
                      w.conversation_id, w.leaf_id, w.leaf_from_ms";

/// How many columns `COLS` reads; a query selects its own after them.
const NCOLS: usize = 19;

#[derive(Debug, Serialize)]
pub struct Session {
    pub id: i64,
    pub task_id: Option<i64>,
    pub event_id: Option<i64>,
    pub title: String,
    pub planned_min: Option<i64>,
    pub started_at: String,
    pub paused_at: Option<String>,
    pub paused_ms: i64,
    pub mode: String,
    pub work_min: Option<i64>,
    pub break_min: Option<i64>,
    pub phase: String,
    pub phase_started_at: String,
    pub phase_paused_ms: i64,
    pub round: i64,
    pub notes: String,
    pub conversation_id: Option<i64>,
    /// The leaf under `task_id` the session is on now.
    pub leaf_id: Option<i64>,
    pub leaf_title: Option<String>,
    /// Titles from `task_id` down to the leaf.
    pub leaf_path: Vec<String>,
    /// The leaf's place among the live leaves under `task_id`, 1-based, and
    /// their count; absent when the leaf is `task_id` itself.
    pub leaf_index: Option<i64>,
    pub leaf_count: Option<i64>,
    /// How far into the session's clock the current segment began.
    #[serde(rename = "task_from_ms")]
    pub leaf_from_ms: i64,
    /// The session's segment log, oldest first; the last one is open.
    pub segments: Vec<Segment>,
    /// Whether `undo` would take back the last Done.
    pub undoable: bool,
}

/// One stretch of the session's clock on one pointer. `to_ms` is `None` on the
/// open one; `outcome` says how it closed.
#[derive(Debug, Clone, Serialize)]
pub struct Segment {
    pub id: i64,
    pub task_id: Option<i64>,
    pub leaf_id: Option<i64>,
    pub title: String,
    pub planned_min: Option<i64>,
    pub from_ms: i64,
    pub to_ms: Option<i64>,
    pub outcome: Option<String>,
    #[serde(skip)]
    event_id: Option<i64>,
    #[serde(skip)]
    prior_state: Option<String>,
    #[serde(skip)]
    prior_event_status: Option<String>,
    #[serde(skip)]
    booked_min: i64,
}

const SEG_COLS: &str = "id, task_id, leaf_id, title, planned_min, from_ms, to_ms, outcome, event_id, \
                        prior_state, prior_event_status, booked_min";

fn row_to_segment(r: &rusqlite::Row) -> rusqlite::Result<Segment> {
    Ok(Segment {
        id: r.get(0)?,
        task_id: r.get(1)?,
        leaf_id: r.get(2)?,
        title: r.get(3)?,
        planned_min: r.get(4)?,
        from_ms: r.get(5)?,
        to_ms: r.get(6)?,
        outcome: r.get(7)?,
        event_id: r.get(8)?,
        prior_state: r.get(9)?,
        prior_event_status: r.get(10)?,
        booked_min: r.get(11)?,
    })
}

fn segments(conn: &Connection, session_id: i64) -> rusqlite::Result<Vec<Segment>> {
    let mut stmt = conn.prepare(&format!("SELECT {SEG_COLS} FROM work_segments WHERE session_id = ?1 ORDER BY id"))?;
    let rows = stmt.query_map([session_id], row_to_segment)?.collect();
    rows
}

/// The last Done, when nothing has moved the pointer since: the segment it
/// closed and the one it opened.
fn last_done(log: &[Segment]) -> Option<(&Segment, &Segment)> {
    let [.., done, open] = log else { return None };
    (done.outcome.as_deref() == Some("done") && open.to_ms.is_none() && done.to_ms == Some(open.from_ms))
        .then_some((done, open))
}

/// Where the session's pointer rests: a task (and its leaf), or nothing in
/// particular.
#[derive(Debug, Clone, Default)]
pub struct Pointer {
    pub task_id: Option<i64>,
    pub leaf_id: Option<i64>,
    pub event_id: Option<i64>,
    pub title: String,
    pub planned_min: Option<i64>,
}

fn open_segment_at(conn: &Connection, session_id: i64, at: &Pointer, from_ms: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO work_segments (session_id, task_id, leaf_id, event_id, title, planned_min, from_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![session_id, at.task_id, at.leaf_id, at.event_id, at.title, at.planned_min, from_ms],
    )?;
    Ok(())
}

/// The session's columns follow its pointer; a new plan clears the notices
/// the old one had already given.
fn set_pointer(conn: &Connection, session_id: i64, at: &Pointer, from_ms: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE work_sessions SET task_id = ?1, leaf_id = ?2, event_id = ?3, title = ?4, planned_min = ?5,
             leaf_from_ms = ?6, end_notified_at = NULL, overrun_asked_at = NULL
         WHERE id = ?7",
        rusqlite::params![at.task_id, at.leaf_id, at.event_id, at.title, at.planned_min, from_ms, session_id],
    )?;
    Ok(())
}

/// Closes the open segment at `to_ms` and books its minutes to its node.
fn close_segment(
    conn: &Connection,
    session_id: i64,
    to_ms: i64,
    outcome: &str,
    prior: (Option<&str>, Option<&str>),
) -> rusqlite::Result<Option<Segment>> {
    let open: Option<Segment> = conn
        .query_row(
            &format!("SELECT {SEG_COLS} FROM work_segments WHERE session_id = ?1 AND to_ms IS NULL ORDER BY id DESC LIMIT 1"),
            [session_id],
            row_to_segment,
        )
        .optional()?;
    let Some(seg) = open else { return Ok(None) };
    let to_ms = to_ms.max(seg.from_ms);
    let minutes = (to_ms - seg.from_ms) / 60_000;
    if let Some(node) = seg.leaf_id.or(seg.task_id) {
        book_minutes(conn, node, minutes)?;
    }
    conn.execute(
        "UPDATE work_segments SET to_ms = ?1, outcome = ?2, prior_state = ?3, prior_event_status = ?4, booked_min = ?5
         WHERE id = ?6",
        rusqlite::params![to_ms, outcome, prior.0, prior.1, minutes, seg.id],
    )?;
    Ok(Some(seg))
}

fn row_to_session(r: &rusqlite::Row) -> rusqlite::Result<Session> {
    let started_at: String = r.get(5)?;
    let phase_started_at: Option<String> = r.get(12)?;
    Ok(Session {
        id: r.get(0)?,
        task_id: r.get(1)?,
        event_id: r.get(2)?,
        title: r.get(3)?,
        planned_min: r.get(4)?,
        paused_at: r.get(6)?,
        paused_ms: r.get(7)?,
        mode: r.get(8)?,
        work_min: r.get(9)?,
        break_min: r.get(10)?,
        phase: r.get(11)?,
        phase_started_at: phase_started_at.unwrap_or_else(|| started_at.clone()),
        started_at,
        phase_paused_ms: r.get(13)?,
        round: r.get(14)?,
        notes: r.get(15)?,
        conversation_id: r.get(16)?,
        leaf_id: r.get(17)?,
        leaf_from_ms: r.get(18)?,
        segments: Vec::new(),
        undoable: false,
        leaf_title: None,
        leaf_path: Vec::new(),
        leaf_index: None,
        leaf_count: None,
    })
}

/// The tree the session runs, read without the caller's id: the session row
/// already proved whose it is.
fn session_tree(conn: &Connection, task_id: i64) -> rusqlite::Result<Option<crate::tasks::TaskNode>> {
    let owner: Option<i64> =
        conn.query_row("SELECT user_id FROM tasks WHERE id = ?1", [task_id], |r| r.get(0)).optional()?;
    match owner {
        Some(user_id) => crate::tasks::node(conn, user_id, task_id),
        None => Ok(None),
    }
}

fn with_leaf(conn: &Connection, mut s: Session) -> rusqlite::Result<Session> {
    s.segments = segments(conn, s.id)?;
    s.undoable = last_done(&s.segments).is_some();
    let Some(leaf) = s.leaf_id else { return Ok(s) };
    s.leaf_title = conn
        .query_row("SELECT title FROM tasks WHERE id = ?1", [leaf], |r| r.get(0))
        .optional()?;
    let tree = match s.task_id {
        Some(t) => session_tree(conn, t)?,
        None => None,
    };
    let Some(tree) = tree else {
        s.leaf_path = s.leaf_title.iter().cloned().collect();
        return Ok(s);
    };
    s.leaf_path = tree.path_to(leaf).unwrap_or_else(|| s.leaf_title.iter().cloned().collect());
    if leaf != tree.task.id {
        let leaves = tree.leaves();
        s.leaf_count = Some(leaves.len() as i64);
        s.leaf_index = leaves.iter().position(|l| l.id == leaf).map(|i| i as i64 + 1);
    }
    Ok(s)
}

/// The leaf a session on `task_id` runs: `leaf_id` when it lies under it (its
/// first open leaf when it has parts), else the first open one. A leaf alone
/// runs under its root.
fn resolve_leaf(
    conn: &Connection,
    user_id: i64,
    task_id: Option<i64>,
    leaf_id: Option<i64>,
) -> Result<(Option<i64>, Option<i64>), StartError> {
    let task_id = match (task_id, leaf_id) {
        (None, None) => return Ok((None, None)),
        (Some(t), _) => t,
        (None, Some(l)) => match crate::tasks::get(conn, user_id, l)? {
            Some(leaf) => leaf.root_id,
            None => return Err(StartError::Invalid(format!("no task {l}"))),
        },
    };
    let Some(tree) = crate::tasks::node(conn, user_id, task_id)? else {
        return Err(StartError::Invalid(format!("no task {task_id}")));
    };
    let leaf = match leaf_id {
        Some(l) => {
            let Some(at) = tree.find(l) else {
                return Err(StartError::Invalid(format!("task {l} is not under task {task_id}")));
            };
            at.first_open_leaf().map_or(l, |t| t.id)
        }
        None => tree.first_open_leaf().map_or(task_id, |t| t.id),
    };
    Ok((Some(task_id), Some(leaf)))
}

fn since(at: &str, now: jiff::Timestamp) -> i64 {
    at.parse::<jiff::Timestamp>()
        .ok()
        .map_or(0, |t| now.as_millisecond() - t.as_millisecond())
        .max(0)
}

impl Session {
    /// How long the current pause has run, zero while the session is going.
    fn paused_for_ms(&self, now: jiff::Timestamp) -> i64 {
        self.paused_at.as_deref().map_or(0, |at| since(at, now))
    }

    pub fn elapsed_ms(&self, now: jiff::Timestamp) -> i64 {
        (since(&self.started_at, now) - self.paused_ms - self.paused_for_ms(now)).max(0)
    }

    /// Time on the pointer's current task: the open segment's share of the clock.
    pub fn task_elapsed_ms(&self, now: jiff::Timestamp) -> i64 {
        (self.elapsed_ms(now) - self.leaf_from_ms).max(0)
    }

    pub fn phase_elapsed_ms(&self, now: jiff::Timestamp) -> i64 {
        (since(&self.phase_started_at, now) - self.phase_paused_ms - self.paused_for_ms(now)).max(0)
    }

    /// How long this phase is meant to run; `None` outside pomodoro mode, where
    /// nothing flips on its own.
    fn phase_len_ms(&self) -> Option<i64> {
        if self.mode != "pomodoro" {
            return None;
        }
        let min = if self.phase == "break" { self.break_min } else { self.work_min }?;
        Some(min * 60_000)
    }
}

#[derive(Debug, Default)]
pub struct NewSession {
    pub task_id: Option<i64>,
    pub leaf_id: Option<i64>,
    pub event_id: Option<i64>,
    pub title: String,
    pub planned_min: Option<i64>,
    pub notes: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Db(#[from] rusqlite::Error),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// The session the user is in, if any.
pub fn open(conn: &Connection, user_id: i64) -> rusqlite::Result<Option<Session>> {
    conn.query_row(
        &format!(
            "SELECT {COLS} FROM work_sessions
             WHERE user_id = ?1 AND ended_at IS NULL ORDER BY id DESC LIMIT 1"
        ),
        [user_id],
        row_to_session,
    )
    .optional()?
    .map(|s| with_leaf(conn, s))
    .transpose()
}

/// The user's open session, only when it is the one the client named.
fn open_named(conn: &Connection, user_id: i64, id: i64) -> rusqlite::Result<Option<Session>> {
    Ok(open(conn, user_id)?.filter(|s| s.id == id))
}

/// Opens a session — stopping whatever was still running — and lays its first
/// progress check itself, so accountability does not wait on the agent's next
/// turn. A task or event named by someone else is refused.
pub fn start(
    conn: &Connection,
    config_dir: &Path,
    user_id: i64,
    username: &str,
    new: NewSession,
    now: jiff::Timestamp,
) -> Result<Session, StartError> {
    let title = new.title.trim();
    if title.is_empty() || title.len() > MAX_TITLE_BYTES {
        return Err(StartError::Invalid(format!(
            "title must be 1 to {MAX_TITLE_BYTES} bytes"
        )));
    }
    if let Some(min) = new.planned_min {
        if !(1..=MAX_PLANNED_MIN).contains(&min) {
            return Err(StartError::Invalid(format!(
                "planned_min must be 1 to {MAX_PLANNED_MIN}"
            )));
        }
    }
    let notes = new.notes.unwrap_or_default();
    if notes.len() > MAX_NOTES_BYTES {
        return Err(StartError::Invalid(format!("notes must be at most {MAX_NOTES_BYTES} bytes")));
    }
    let (task_id, leaf_id) = resolve_leaf(conn, user_id, new.task_id, new.leaf_id)?;
    if let Some(id) = new.event_id {
        if crate::plan::event_gate(conn, user_id, id).map_err(StartError::Other)?.is_none() {
            return Err(StartError::Invalid(format!("no event {id}")));
        }
    }
    let cfg = crate::config::UserConfig::load(config_dir, username).ok();
    let pomodoro = cfg.as_ref().is_some_and(super::config::UserConfig::pomodoro_enabled);
    let work_min = i64::from(cfg.as_ref().map_or(crate::config::DEFAULT_POMODORO_WORK_MIN, |c| {
        c.pomodoro_work_min()
    }));
    let break_min = i64::from(cfg.as_ref().map_or(crate::config::DEFAULT_POMODORO_BREAK_MIN, |c| {
        c.pomodoro_break_min()
    }));
    let tx = conn.unchecked_transaction()?;
    end(conn, config_dir, user_id, username, None, "stopped", now).map_err(StartError::Other)?;
    let conversation_id =
        crate::talk::create(conn, user_id, &crate::text::session_thread_title(crate::text::Lang::for_user(config_dir, username), title), now)
            .map_err(StartError::Other)?;
    conn.execute(
        "INSERT INTO work_sessions
            (user_id, task_id, event_id, title, planned_min, started_at, mode, work_min,
             break_min, phase, phase_started_at, round, notes, conversation_id, leaf_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'work', ?6, 1, ?10, ?11, ?12)",
        rusqlite::params![
            user_id,
            task_id,
            new.event_id,
            title,
            new.planned_min,
            now.to_string(),
            if pomodoro { "pomodoro" } else { "single" },
            work_min,
            break_min,
            notes,
            conversation_id,
            leaf_id,
        ],
    )?;
    let id = conn.last_insert_rowid();
    let pointer = Pointer { task_id, leaf_id, event_id: new.event_id, title: title.to_string(), planned_min: new.planned_min };
    open_segment_at(conn, id, &pointer, 0)?;
    if !pomodoro {
        lay_opening_checks(conn, config_dir, user_id, username, id, title, new.planned_min, cfg.as_ref(), now)
            .map_err(StartError::Other)?;
    }
    crate::log::record(conn, Some(user_id), "work_session_started", &format!("session {id} {title:?}"))
        .map_err(StartError::Other)?;
    tx.commit()?;
    let session = conn.query_row(&format!("SELECT {COLS} FROM work_sessions WHERE id = ?1"), [id], row_to_session)?;
    Ok(with_leaf(conn, session)?)
}

/// The checks a session opens with: the midpoint, and — where the session named
/// a length and "Time's up." is not wanted in its place — one at the planned end.
#[allow(clippy::too_many_arguments)]
fn lay_opening_checks(
    conn: &Connection,
    config_dir: &Path,
    user_id: i64,
    username: &str,
    session_id: i64,
    title: &str,
    planned_min: Option<i64>,
    cfg: Option<&crate::config::UserConfig>,
    now: jiff::Timestamp,
) -> Result<()> {
    lay_session_check(
        conn,
        config_dir,
        user_id,
        username,
        session_id,
        cfg.map(|c| c.tuning.clone()).unwrap_or_default().first_check(planned_min),
        &format!("Progress check on {title}."),
        now,
    )?;
    let times_up = cfg.is_none_or(super::config::UserConfig::session_end_notify);
    if let Some(min) = planned_min.filter(|_| !times_up) {
        lay_session_check(
            conn,
            config_dir,
            user_id,
            username,
            session_id,
            min,
            &format!(
                "The session on {title} has run its planned {min} minutes: ask in one line \
                 whether it is done or they want to keep going."
            ),
            now,
        )?;
    }
    Ok(())
}

/// One check of the session's own, `after` minutes from now: tied to the
/// session, so it never counts against the day's budget and dies with it.
#[allow(clippy::too_many_arguments)]
fn lay_session_check(
    conn: &Connection,
    config_dir: &Path,
    user_id: i64,
    username: &str,
    session_id: i64,
    after: i64,
    prompt: &str,
    now: jiff::Timestamp,
) -> Result<()> {
    let tz = crate::triggers::timezone(config_dir, username);
    let at = (now + jiff::Span::new().minutes(after)).to_zoned(tz);
    let plan_id = crate::plan::ensure(conn, config_dir, username, user_id, at.date())?;
    let wall = format!("{:02}:{:02}", at.hour(), at.minute());
    let event_id =
        crate::triggers::insert(conn, plan_id, &wall, prompt, "agent", None, None, Some(session_id), now)?;
    crate::log::record(
        conn,
        Some(user_id),
        "trigger_laid",
        &format!("event {event_id} at {} {wall}: {prompt}", at.date()),
    )
}

/// Closes the user's open session and drops the checks it had waiting; ending
/// nothing is success, so a client that lost track can always say stop.
/// `id` restricts the close to one session, for a client naming the one it
/// started. The farewell is laid once the session is closed, so it reads the
/// whole of it.
#[allow(clippy::too_many_arguments)]
pub fn end(
    conn: &Connection,
    config_dir: &Path,
    user_id: i64,
    username: &str,
    id: Option<i64>,
    outcome: &str,
    now: jiff::Timestamp,
) -> Result<Option<i64>> {
    end_with(conn, config_dir, user_id, username, id, outcome, Farewell::Ask, now)
}

/// What Note says once a session closes.
#[derive(Clone, Copy, PartialEq)]
pub enum Farewell {
    /// A wake-up in the session's thread asks how it went.
    Ask,
    /// The same, saying Note stopped it far past its plan.
    Overran,
    /// Nothing: whoever closed it is already speaking.
    None,
}

/// `end`, with the farewell chosen by the caller.
#[allow(clippy::too_many_arguments)]
pub fn end_with(
    conn: &Connection,
    config_dir: &Path,
    user_id: i64,
    username: &str,
    id: Option<i64>,
    outcome: &str,
    farewell: Farewell,
    now: jiff::Timestamp,
) -> Result<Option<i64>> {
    anyhow::ensure!(outcome == "done" || outcome == "stopped", "invalid outcome: {outcome}");
    if let Some(session) = open(conn, user_id)? {
        catch_up(conn, config_dir, &session, now)?;
    }
    close(conn, config_dir, user_id, username, id, outcome, farewell, now)
}

#[allow(clippy::too_many_arguments)]
fn close(
    conn: &Connection,
    config_dir: &Path,
    user_id: i64,
    username: &str,
    id: Option<i64>,
    outcome: &str,
    farewell: Farewell,
    now: jiff::Timestamp,
) -> Result<Option<i64>> {
    let Some(session) = open(conn, user_id)? else {
        return Ok(None);
    };
    if id.is_some_and(|wanted| wanted != session.id) {
        return Ok(None);
    }
    let tx = conn.is_autocommit().then(|| conn.unchecked_transaction()).transpose()?;
    conn.execute(
        "UPDATE work_sessions SET ended_at = ?1, outcome = ?2 WHERE id = ?3",
        (now.to_string(), outcome, session.id),
    )?;
    close_segment(conn, session.id, session.elapsed_ms(now), "ended", (None, None))?;
    let dropped = conn.execute(
        "UPDATE events SET status = 'dropped', decided_at = ?1
         WHERE work_session_id = ?2 AND status IN ('pending','snoozed')",
        (now.to_string(), session.id),
    )?;
    if dropped > 0 {
        crate::log::record(
            conn,
            Some(user_id),
            "trigger_cancelled",
            &format!("{dropped} check{} left with work session {}",
                if dropped == 1 { "" } else { "s" }, session.id),
        )?;
    }
    if farewell != Farewell::None {
        lay_farewell(conn, config_dir, user_id, username, &session, outcome, farewell == Farewell::Overran, now)?;
    }
    crate::log::record(
        conn,
        Some(user_id),
        "work_session_ended",
        &format!("session {} {outcome}", session.id),
    )?;
    if let Some(tx) = tx {
        tx.commit()?;
    }
    Ok(Some(session.id))
}

/// Rounds of work in sessions that started today and have ended: `round` for
/// a pomodoro, and for a single session each task it finished, one at least.
pub fn rounds_today(
    conn: &Connection,
    user_id: i64,
    clock: &crate::zone::Clock,
    now: jiff::Timestamp,
) -> Result<u32> {
    let (from, to) = clock.bounds(clock.today(now))?;
    let n: i64 = conn.query_row(
        "SELECT COALESCE(SUM(CASE WHEN mode = 'pomodoro' THEN round ELSE MAX(1,
             (SELECT COUNT(*) FROM work_segments g WHERE g.session_id = work_sessions.id AND g.outcome = 'done'))
         END), 0)
         FROM work_sessions
         WHERE user_id = ?1 AND ended_at IS NOT NULL AND started_at >= ?2 AND started_at < ?3",
        rusqlite::params![user_id, from.to_string(), to.to_string()],
        |r| r.get(0),
    )?;
    Ok(n as u32)
}

/// A session abandoned within its first minute leaves nothing behind: its row,
/// its thread and its waiting checks go. Answers whether it did.
pub fn discard(
    conn: &Connection,
    user_id: i64,
    id: i64,
    now: jiff::Timestamp,
) -> Result<bool> {
    let Some(session) = open_named(conn, user_id, id)? else { return Ok(false) };
    if since(&session.started_at, now) >= 60_000 {
        return Ok(false);
    }
    let tx = conn.unchecked_transaction()?;
    conn.execute(
        "UPDATE events SET status = 'dropped', decided_at = ?1
         WHERE work_session_id = ?2 AND status IN ('pending','snoozed')",
        (now.to_string(), id),
    )?;
    conn.execute("UPDATE events SET work_session_id = NULL WHERE work_session_id = ?1", [id])?;
    conn.execute("DELETE FROM work_segments WHERE session_id = ?1", [id])?;
    conn.execute("DELETE FROM work_sessions WHERE id = ?1", [id])?;
    crate::log::record(conn, Some(user_id), "work_session_discarded", &format!("session {id}"))?;
    if let Some(thread) = session.conversation_id {
        conn.execute("UPDATE events SET conversation_id = NULL WHERE conversation_id = ?1", [thread])?;
        conn.execute(
            "DELETE FROM conversations WHERE id = ?1 AND user_id = ?2",
            (thread, user_id),
        )?;
    }
    tx.commit()?;
    Ok(true)
}

/// Books the minutes worked against the node and every node above it; a
/// negative count takes back what an undone segment booked.
fn book_minutes(conn: &Connection, task_id: i64, minutes: i64) -> rusqlite::Result<()> {
    if minutes == 0 {
        return Ok(());
    }
    conn.execute(
        "WITH RECURSIVE up(id) AS (
             SELECT ?1 UNION ALL SELECT t.parent_id FROM tasks t JOIN up ON t.id = up.id
             WHERE t.parent_id IS NOT NULL)
         UPDATE tasks SET actual_min = MAX(0, COALESCE(actual_min, 0) + ?2) WHERE id IN up",
        (task_id, minutes),
    )?;
    Ok(())
}

/// The one check that outlives the session, laid into its own thread.
#[allow(clippy::too_many_arguments)]
fn lay_farewell(
    conn: &Connection,
    config_dir: &Path,
    user_id: i64,
    username: &str,
    session: &Session,
    outcome: &str,
    overran: bool,
    now: jiff::Timestamp,
) -> Result<()> {
    let elapsed = session.elapsed_ms(now) / 60_000;
    let prompt = match session.planned_min.filter(|_| overran) {
        Some(planned) => format!(
            "Note stopped the session on {} after {elapsed} min, far past its planned {planned} \
             min (round {}): say in one line that it was stopped, ask how it went, name what is \
             left, and offer the next step.",
            session.title, session.round
        ),
        None => format!(
            "The session on {} just ended ({outcome}, {elapsed} min, round {}): ask how it went in \
             one line, name what is left, and offer the next step.",
            session.title, session.round
        ),
    };
    lay_session_wake(conn, config_dir, user_id, username, session, &prompt, "farewell", now)
}

/// Wakes the agent now in the session's own thread: tied to the session, so it
/// never counts against the day's budget. A refusal is recorded rather than
/// raised, since nothing waits on it.
#[allow(clippy::too_many_arguments)]
fn lay_session_wake(
    conn: &Connection,
    config_dir: &Path,
    user_id: i64,
    username: &str,
    session: &Session,
    prompt: &str,
    what: &str,
    now: jiff::Timestamp,
) -> Result<()> {
    let laid = crate::triggers::lay(
        conn,
        &crate::triggers::Lay {
            config_dir,
            user_id,
            username,
            at: "+0min",
            prompt,
            date: now.to_zoned(crate::triggers::timezone(config_dir, username)).date(),
            cancel: None,
            conversation_id: session.conversation_id,
            work_session_id: Some(session.id),
            session_check: false,
            system: false,
            now,
        },
    );
    if let Err(refusal) = laid {
        crate::log::record(
            conn,
            Some(user_id),
            "trigger_error",
            &format!("session {}: the {what} was refused ({refusal:?})", session.id),
        )?;
    }
    Ok(())
}

/// Holds the clock where it stands; pausing a session already paused changes
/// nothing.
pub fn pause(
    conn: &Connection,
    config_dir: &Path,
    user_id: i64,
    id: i64,
    now: jiff::Timestamp,
) -> Result<Option<Session>> {
    let Some(session) = open_named(conn, user_id, id)? else { return Ok(None) };
    catch_up(conn, config_dir, &session, now)?;
    let Some(session) = open_named(conn, user_id, id)? else { return Ok(None) };
    if session.paused_at.is_none() {
        conn.execute(
            "UPDATE work_sessions SET paused_at = ?1 WHERE id = ?2",
            (now.to_string(), id),
        )?;
    }
    Ok(open_named(conn, user_id, id)?)
}

/// Starts the clock again, adding the pause to both the session's total and the
/// round's; resuming a session that is running changes nothing.
pub fn resume(
    conn: &Connection,
    config_dir: &Path,
    user_id: i64,
    id: i64,
    now: jiff::Timestamp,
) -> Result<Option<Session>> {
    let Some(session) = open_named(conn, user_id, id)? else { return Ok(None) };
    catch_up(conn, config_dir, &session, now)?;
    let Some(session) = open_named(conn, user_id, id)? else { return Ok(None) };
    if let Some(at) = session.paused_at.as_deref() {
        let held = since(at, now);
        conn.execute(
            "UPDATE work_sessions
             SET paused_at = NULL, paused_ms = paused_ms + ?1, phase_paused_ms = phase_paused_ms + ?1
             WHERE id = ?2",
            (held, id),
        )?;
    }
    Ok(open_named(conn, user_id, id)?)
}

/// Moves the session to `leaf_id`, or to the next open leaf after the current
/// one under the session's task, never past it. The segment on the leaf it
/// leaves closes and is booked to that leaf. With nothing open after it, the
/// session stays where it is.
pub fn advance_leaf(
    conn: &Connection,
    user_id: i64,
    id: i64,
    leaf_id: Option<i64>,
    now: jiff::Timestamp,
) -> Result<Option<Session>, StartError> {
    let Some(session) = open_named(conn, user_id, id)? else { return Ok(None) };
    let Some(task_id) = session.task_id else {
        return match leaf_id {
            Some(_) => Err(StartError::Invalid("this session runs no task".into())),
            None => Ok(Some(session)),
        };
    };
    let Some(tree) = crate::tasks::node(conn, user_id, task_id)? else { return Ok(Some(session)) };
    let target = if let Some(l) = leaf_id {
        let Some(at) = tree.find(l) else {
            return Err(StartError::Invalid(format!("task {l} is not under task {task_id}")));
        };
        at.first_open_leaf().map_or(l, |t| t.id)
    } else {
        let leaves = tree.leaves();
        let after = session
            .leaf_id
            .and_then(|cur| leaves.iter().position(|l| l.id == cur))
            .map_or(0, |at| at + 1);
        let Some(next) = leaves[after.min(leaves.len())..].iter().find(|t| is_live(&t.state)) else {
            return Ok(Some(session));
        };
        next.id
    };
    if Some(target) == session.leaf_id {
        return Ok(Some(session));
    }
    let planned = tree.find(target).and_then(|t| t.task.duration_min).map(i64::from);
    let pointer = Pointer {
        task_id: Some(task_id),
        leaf_id: Some(target),
        event_id: session.event_id,
        title: session.title.clone(),
        planned_min: planned,
    };
    move_pointer(conn, &session, &pointer, "moved", (None, None), now)?;
    Ok(open_named(conn, user_id, id)?)
}

fn is_live(state: &str) -> bool {
    matches!(state, "open" | "in_progress")
}

/// Closes the open segment with `outcome`, rests the pointer on `to` and opens
/// its segment where the last one ended.
fn move_pointer(
    conn: &Connection,
    session: &Session,
    to: &Pointer,
    outcome: &str,
    prior: (Option<&str>, Option<&str>),
    now: jiff::Timestamp,
) -> rusqlite::Result<()> {
    let tx = conn.is_autocommit().then(|| conn.unchecked_transaction()).transpose()?;
    let at = session.elapsed_ms(now);
    close_segment(conn, session.id, at, outcome, prior)?;
    open_segment_at(conn, session.id, to, at)?;
    set_pointer(conn, session.id, to, at)?;
    if let Some(tx) = tx {
        tx.commit()?;
    }
    Ok(())
}

/// Rests the running session's pointer on another task, or on nothing in
/// particular, keeping its clock. A task or event named by someone else is
/// refused.
pub fn point(
    conn: &Connection,
    user_id: i64,
    id: i64,
    to: &NewSession,
    now: jiff::Timestamp,
) -> Result<Option<Session>, StartError> {
    let Some(session) = open_named(conn, user_id, id)? else { return Ok(None) };
    let title = to.title.trim();
    if title.is_empty() || title.len() > MAX_TITLE_BYTES {
        return Err(StartError::Invalid(format!("title must be 1 to {MAX_TITLE_BYTES} bytes")));
    }
    if let Some(min) = to.planned_min {
        if !(1..=MAX_PLANNED_MIN).contains(&min) {
            return Err(StartError::Invalid(format!("planned_min must be 1 to {MAX_PLANNED_MIN}")));
        }
    }
    let (task_id, leaf_id) = resolve_leaf(conn, user_id, to.task_id, to.leaf_id)?;
    if let Some(ev) = to.event_id {
        if crate::plan::event_gate(conn, user_id, ev).map_err(StartError::Other)?.is_none() {
            return Err(StartError::Invalid(format!("no event {ev}")));
        }
    }
    if task_id == session.task_id && leaf_id == session.leaf_id && title == session.title {
        return Ok(Some(session));
    }
    let pointer = Pointer { task_id, leaf_id, event_id: to.event_id, title: title.to_string(), planned_min: to.planned_min };
    move_pointer(conn, &session, &pointer, "moved", (None, None), now)?;
    crate::log::record(conn, Some(user_id), "work_session_pointed", &format!("session {id} {title:?}"))
        .map_err(StartError::Other)?;
    Ok(open_named(conn, user_id, id)?)
}

/// A title that opens with the task's own category says the course twice over.
fn without_category(title: &str, category: &str) -> String {
    let rest = title.strip_prefix(&format!("{category} — ")).map(str::trim).unwrap_or_default();
    if category.is_empty() || rest.is_empty() { title.to_string() } else { rest.to_string() }
}

/// Where Done goes next: the next open leaf of the session's task, else the
/// first candidate that is another task, else nothing in particular.
fn next_pointer(
    conn: &Connection,
    config_dir: &Path,
    user_id: i64,
    username: &str,
    session: &Session,
    now: jiff::Timestamp,
) -> Result<Pointer> {
    if let Some(task_id) = session.task_id {
        if let Some(tree) = crate::tasks::node(conn, user_id, task_id)? {
            if let Some(leaf) = tree.first_open_leaf().filter(|l| l.id != task_id) {
                return Ok(Pointer {
                    task_id: Some(task_id),
                    leaf_id: Some(leaf.id),
                    event_id: session.event_id,
                    title: session.title.clone(),
                    planned_min: leaf.duration_min.map(i64::from),
                });
            }
        }
    }
    let cfg = crate::config::UserConfig::load(config_dir, username).ok();
    let clock = cfg.as_ref().map_or_else(crate::zone::Clock::utc, crate::zone::Clock::of);
    let lead_min = i64::from(cfg.map(|c| c.tuning).unwrap_or_default().lead_min());
    let next = crate::order::candidates(conn, user_id, &clock, lead_min, now, 5)?
        .into_iter()
        .find(|e| Some(e.task.task.id) != session.task_id);
    Ok(match next {
        Some(e) => Pointer {
            task_id: Some(e.task.task.id),
            leaf_id: Some(e.leaf.as_ref().map_or(e.task.task.id, |l| l.id)),
            event_id: e.event_id,
            title: without_category(&e.task.task.title, &e.task.task.category),
            planned_min: e.planned_min.map(i64::from),
        },
        None => Pointer { title: text::work_time(Lang::for_user(config_dir, username)), ..Pointer::default() },
    })
}

/// Done: the open segment closes as done, its task (or leaf) and block are
/// marked done, and the pointer moves on so the next task starts on the same
/// clock. What it changed is kept on the segment for `undo`.
pub fn done(
    conn: &Connection,
    config_dir: &Path,
    user_id: i64,
    username: &str,
    id: i64,
    now: jiff::Timestamp,
) -> Result<Option<Session>> {
    let Some(session) = open_named(conn, user_id, id)? else { return Ok(None) };
    catch_up(conn, config_dir, &session, now)?;
    let Some(session) = open_named(conn, user_id, id)? else { return Ok(None) };
    let tx = conn.unchecked_transaction()?;
    let node = session.leaf_id.or(session.task_id);
    let prior_state = match node {
        Some(n) => crate::tasks::get(conn, user_id, n)?.map(|t| t.state),
        None => None,
    };
    let prior_event: Option<String> = match session.event_id {
        Some(ev) => conn.query_row("SELECT status FROM events WHERE id = ?1", [ev], |r| r.get(0)).optional()?,
        None => None,
    };
    if let (Some(n), Some(state)) = (node, prior_state.as_deref()) {
        if state != "done" {
            let patch = crate::tasks::TaskPatch { state: Some("done".into()), ..Default::default() };
            crate::tasks::update(conn, user_id, n, &patch).map_err(|e| anyhow::anyhow!("{e}"))?;
        }
    }
    if let Some(ev) = session.event_id.filter(|_| prior_event.as_deref() != Some("done")) {
        crate::plan::set_status(conn, user_id, ev, "done")?;
    }
    let next = next_pointer(conn, config_dir, user_id, username, &session, now)?;
    move_pointer(conn, &session, &next, "done", (prior_state.as_deref(), prior_event.as_deref()), now)?;
    crate::log::record(conn, Some(user_id), "work_segment_done", &format!("session {id} {:?}", session.title))?;
    tx.commit()?;
    Ok(open_named(conn, user_id, id)?)
}

/// Takes back the last Done while nothing has moved since: the segment it
/// opened folds back into the one it closed, which runs on as if never
/// closed, and the task, its block and its booked minutes are put back.
pub fn undo(conn: &Connection, user_id: i64, id: i64) -> Result<Option<Session>, StartError> {
    let Some(session) = open_named(conn, user_id, id)? else { return Ok(None) };
    let Some((done, opened)) = last_done(&session.segments) else {
        return Err(StartError::Invalid("there is no Done to take back".into()));
    };
    let (done, opened) = (done.clone(), opened.clone());
    let tx = conn.unchecked_transaction()?;
    conn.execute("DELETE FROM work_segments WHERE id = ?1", [opened.id])?;
    conn.execute(
        "UPDATE work_segments SET to_ms = NULL, outcome = NULL, prior_state = NULL, prior_event_status = NULL,
             booked_min = 0
         WHERE id = ?1",
        [done.id],
    )?;
    let node = done.leaf_id.or(done.task_id);
    if let Some(n) = node {
        book_minutes(conn, n, -done.booked_min)?;
    }
    if let (Some(n), Some(state)) = (node, done.prior_state.as_deref().filter(|s| *s != "done")) {
        let patch = crate::tasks::TaskPatch { state: Some(state.to_string()), ..Default::default() };
        crate::tasks::update(conn, user_id, n, &patch).map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    if let (Some(ev), Some(status)) = (done.event_id, done.prior_event_status.as_deref().filter(|s| *s != "done")) {
        conn.execute("UPDATE events SET status = ?1, decided_at = NULL WHERE id = ?2", (status, ev))?;
    }
    let back = Pointer {
        task_id: done.task_id,
        leaf_id: done.leaf_id,
        event_id: done.event_id,
        title: done.title.clone(),
        planned_min: done.planned_min,
    };
    set_pointer(conn, id, &back, done.from_ms)?;
    crate::log::record(conn, Some(user_id), "work_segment_undone", &format!("session {id} {:?}", done.title))
        .map_err(StartError::Other)?;
    tx.commit()?;
    Ok(open_named(conn, user_id, id)?)
}

/// Cuts a break short and starts the next round now; outside a break there is
/// nothing to cut.
pub fn skip_break(
    conn: &Connection,
    config_dir: &Path,
    user_id: i64,
    id: i64,
    now: jiff::Timestamp,
) -> Result<Option<Session>> {
    let Some(session) = open_named(conn, user_id, id)? else { return Ok(None) };
    catch_up(conn, config_dir, &session, now)?;
    let Some(session) = open_named(conn, user_id, id)? else { return Ok(None) };
    if session.phase == "break" {
        flip(conn, &session, "work", session.round + 1, now)?;
    }
    Ok(open_named(conn, user_id, id)?)
}

fn flip(
    conn: &Connection,
    session: &Session,
    phase: &str,
    round: i64,
    now: jiff::Timestamp,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE work_sessions
         SET phase = ?1, round = ?2, phase_started_at = ?3, phase_paused_ms = 0
         WHERE id = ?4",
        (phase, round, now.to_string(), session.id),
    )?;
    Ok(())
}

/// A phase that has run its length, and what the user is told about it. The
/// message is delivered off the runner's lock.
#[derive(Debug)]
pub struct Flip {
    pub user_id: i64,
    pub username: String,
    pub message: Option<crate::channels::OutboundMessage>,
}

/// Turns every open pomodoro session that has reached the end of its phase.
/// A paused session never flips, and the round after the last one ends the
/// session instead.
pub fn tick(conn: &Connection, config_dir: &Path, now: jiff::Timestamp) -> Result<Vec<Flip>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS_W}, w.user_id, u.username FROM work_sessions w
         JOIN users u ON u.id = w.user_id
         WHERE w.ended_at IS NULL AND w.mode = 'pomodoro' AND w.paused_at IS NULL"
    ))?;
    let running: Vec<(Session, i64, String)> = stmt
        .query_map([], |r| Ok((row_to_session(r)?, r.get(NCOLS)?, r.get(NCOLS + 1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);

    let mut flips = Vec::new();
    for (session, user_id, username) in running {
        flips.extend(advance(conn, config_dir, &session, user_id, &username, true, now)?);
    }
    flips.extend(overrun(conn, config_dir, now)?);
    Ok(flips)
}

/// Applies a phase change the sweep has not reached yet, so a move the user
/// makes acts on the phase their clock already shows. Its notice is dropped:
/// the user is looking at the face.
fn catch_up(
    conn: &Connection,
    config_dir: &Path,
    session: &Session,
    now: jiff::Timestamp,
) -> Result<()> {
    let (user_id, username): (i64, String) = conn.query_row(
        "SELECT u.id, u.username FROM work_sessions w JOIN users u ON u.id = w.user_id
         WHERE w.id = ?1",
        [session.id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    advance(conn, config_dir, session, user_id, &username, false, now)?;
    Ok(())
}

/// When a phase of `len_ms` ran out: its start plus its pauses plus its length,
/// or `now` when that is more than a phase ago and nobody was there to see it.
fn phase_end(session: &Session, len_ms: i64, now: jiff::Timestamp) -> jiff::Timestamp {
    let end = session.phase_started_at.parse::<jiff::Timestamp>().ok().and_then(|t| {
        t.checked_add(jiff::SignedDuration::from_millis(session.phase_paused_ms + len_ms)).ok()
    });
    match end {
        Some(end) if now.duration_since(end).as_millis() <= i128::from(len_ms) => end,
        _ => now,
    }
}

/// Moves one session on if its phase has run out; the next phase starts at the
/// moment the last one ended. Without `auto_close` a last round that has run out
/// is left open for the caller to close.
#[allow(clippy::too_many_arguments)]
fn advance(
    conn: &Connection,
    config_dir: &Path,
    session: &Session,
    user_id: i64,
    username: &str,
    auto_close: bool,
    now: jiff::Timestamp,
) -> Result<Option<Flip>> {
    if session.paused_at.is_some() {
        return Ok(None);
    }
    let Some(len) = session.phase_len_ms() else { return Ok(None) };
    if session.phase_elapsed_ms(now) < len {
        return Ok(None);
    }
    let at = phase_end(session, len, now);
    let notify = wants_end_notice(config_dir, username);
    let lang = Lang::for_user(config_dir, username);
    let message = if session.phase == "work" {
        if session.round >= MAX_ROUNDS {
            if !auto_close {
                return Ok(None);
            }
            close(conn, config_dir, user_id, username, Some(session.id), "stopped", Farewell::Ask, now)?;
            crate::log::record(
                conn,
                Some(user_id),
                "session_ended",
                &format!("session {} ran its {MAX_ROUNDS} rounds", session.id),
            )?;
            None
        } else {
            flip(conn, session, "break", session.round, at)?;
            crate::log::record(
                conn,
                Some(user_id),
                "session_break",
                &format!("session {} round {}", session.id, session.round),
            )?;
            notify.then(|| crate::channels::OutboundMessage {
                title: text::break_title(lang),
                reason: None,
                brief: None,
                body: text::break_body(lang, session.break_min.unwrap_or_default(), session.round, &session.title),
                urgency: crate::channels::Urgency::Normal,
                checkin: false,
                event_id: None,
                conversation_id: session.conversation_id,
                actions: Vec::new(),
                wait: None,
                shown_in_app: false,
            })
        }
    } else {
        let round = session.round + 1;
        flip(conn, session, "work", round, at)?;
        crate::log::record(
            conn,
            Some(user_id),
            "session_round",
            &format!("session {} round {round}", session.id),
        )?;
        notify.then(|| crate::channels::OutboundMessage {
            title: text::round_title(lang, round),
            reason: None,
            brief: None,
            body: text::round_body(lang, &session.title),
            urgency: crate::channels::Urgency::Normal,
            checkin: false,
            event_id: None,
            conversation_id: session.conversation_id,
            actions: Vec::new(),
            wait: None,
            shown_in_app: false,
        })
    };
    Ok(Some(Flip { user_id, username: username.to_string(), message }))
}

fn wants_end_notice(config_dir: &Path, username: &str) -> bool {
    crate::config::UserConfig::load(config_dir, username)
        .map_or(true, |c| c.session_end_notify())
}

/// Marks every running single session that has reached its planned length, once,
/// and says "Time's up." where the user wants to hear it.
pub fn planned_end(conn: &Connection, config_dir: &Path, now: jiff::Timestamp) -> Result<Vec<Flip>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS_W}, w.user_id, u.username FROM work_sessions w
         JOIN users u ON u.id = w.user_id
         WHERE w.ended_at IS NULL AND w.paused_at IS NULL AND w.planned_min IS NOT NULL
           AND w.mode = 'single' AND w.end_notified_at IS NULL"
    ))?;
    let due: Vec<(Session, i64, String)> = stmt
        .query_map([], |r| Ok((row_to_session(r)?, r.get(NCOLS)?, r.get(NCOLS + 1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter(|(s, _, _)| s.task_elapsed_ms(now) >= s.planned_min.unwrap_or_default() * 60_000)
        .collect();
    drop(stmt);

    let mut flips = Vec::new();
    for (session, user_id, username) in due {
        conn.execute(
            "UPDATE work_sessions SET end_notified_at = ?1 WHERE id = ?2",
            (now.to_string(), session.id),
        )?;
        let message = wants_end_notice(config_dir, &username).then(|| crate::channels::OutboundMessage {
            title: session.title.clone(),
            reason: None,
            brief: None,
            body: text::times_up(Lang::for_user(config_dir, &username)),
            urgency: crate::channels::Urgency::Normal,
            checkin: false,
            event_id: None,
            conversation_id: session.conversation_id,
            actions: Vec::new(),
            wait: None,
            shown_in_app: false,
        });
        flips.push(Flip { user_id, username, message });
    }
    Ok(flips)
}

/// Looks after every open session that has run past its plan: at the user's
/// `overrun_ask_pct` it asks once, in plain words; at `overrun_end_pct` it ends
/// the session and says so, unless they turned the ending off. Each line lands in the session's thread and goes out
/// through the ladder. Where the user has `overrun_wakes` on, the agent is woken
/// to say each in its own words instead. A paused session is not running.
pub fn overrun(conn: &Connection, config_dir: &Path, now: jiff::Timestamp) -> Result<Vec<Flip>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS_W}, w.user_id, u.username, w.overrun_asked_at FROM work_sessions w
         JOIN users u ON u.id = w.user_id
         WHERE w.ended_at IS NULL AND w.paused_at IS NULL AND w.planned_min IS NOT NULL"
    ))?;
    let open: Vec<(Session, i64, String, Option<String>)> = stmt
        .query_map([], |r| Ok((row_to_session(r)?, r.get(NCOLS)?, r.get(NCOLS + 1)?, r.get(NCOLS + 2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);

    let mut asks = Vec::new();
    for (session, user_id, username, asked) in open {
        let planned = session.planned_min.unwrap_or_default();
        let elapsed_ms = session.task_elapsed_ms(now);
        let past = |pct: i64| elapsed_ms >= planned * 60_000 * pct / 100;
        let elapsed = elapsed_ms / 60_000;
        let lang = Lang::for_user(config_dir, &username);
        let cfg = crate::config::UserConfig::load(config_dir, &username).ok();
        let wakes = cfg.as_ref().is_some_and(crate::config::UserConfig::overrun_wakes);
        let tuning = cfg.map(|c| c.tuning).unwrap_or_default();
        let (ask_pct, end_pct) = (i64::from(tuning.overrun_ask_pct()), i64::from(tuning.overrun_end_pct()));
        let (title, body, kind) = if tuning.overrun_auto_end() && past(end_pct) {
            if wakes {
                catch_up(conn, config_dir, &session, now)?;
                close(conn, config_dir, user_id, &username, Some(session.id), "stopped", Farewell::Overran, now)?;
                log_overrun(conn, user_id, "session_force_ended", &session, elapsed)?;
                asks.push(Flip { user_id, username, message: None });
                continue;
            }
            end(conn, config_dir, user_id, &username, Some(session.id), "stopped", now)?;
            (
                text::overrun_ended_title(lang),
                text::overrun_ended_body(lang, &session.title, elapsed, planned),
                "session_force_ended",
            )
        } else if asked.is_none() && past(ask_pct) {
            let extra = ((planned / 2).max(5) + 4) / 5 * 5;
            conn.execute(
                "UPDATE work_sessions SET overrun_asked_at = ?1 WHERE id = ?2",
                (now.to_string(), session.id),
            )?;
            if wakes {
                let prompt = format!(
                    "The session on {} has run {elapsed} min against its planned {planned}: ask in \
                     one line whether it is done or they want to keep going.{}",
                    session.title,
                    if tuning.overrun_auto_end() { format!(" Note stops it at {} min.", planned * end_pct / 100) } else { String::new() }
                );
                lay_session_wake(conn, config_dir, user_id, &username, &session, &prompt, "overrun wake", now)?;
                log_overrun(conn, user_id, "session_overrun", &session, elapsed)?;
                continue;
            }
            (
                text::overrun_ask_title(lang),
                text::overrun_ask_body(lang, &session.title, elapsed, planned, extra),
                "session_overrun",
            )
        } else {
            continue;
        };
        if let Some(thread) = session.conversation_id {
            crate::talk::append_assistant(conn, thread, &text::titled(lang, &title, &body), "", 0, now)?;
        }
        log_overrun(conn, user_id, kind, &session, elapsed)?;
        asks.push(Flip {
            user_id,
            username,
            message: Some(crate::channels::OutboundMessage {
                title,
                reason: None,
                brief: None,
                body,
                urgency: crate::channels::Urgency::High,
                checkin: false,
                event_id: None,
                conversation_id: session.conversation_id,
                actions: Vec::new(),
                wait: None,
                shown_in_app: false,
            }),
        });
    }
    Ok(asks)
}

fn log_overrun(conn: &Connection, user_id: i64, kind: &str, session: &Session, elapsed: i64) -> Result<()> {
    crate::log::record(
        conn,
        Some(user_id),
        kind,
        &format!("session {} at {elapsed} of {} min", session.id, session.planned_min.unwrap_or_default()),
    )
}

/// The longest any session stays open by the wall clock, whatever its plan.
pub const MAX_OPEN_MIN: i64 = MAX_PLANNED_MIN + 4 * 60;

/// Stops every session nobody is keeping: one paused past the user's
/// `max_pause_min`, one open past `MAX_OPEN_MIN`, and one paused, open-ended or
/// past its plan once the user has had no client open for `gone_grace_min`,
/// closed as of
/// the moment they were last there, or its plan's end when that is later.
/// `gone_since` answers since when a user has had no client open, `None`
/// while one is.
pub fn close_abandoned(
    conn: &Connection,
    config_dir: &Path,
    gone_since: &dyn Fn(i64) -> Option<jiff::Timestamp>,
    now: jiff::Timestamp,
) -> Result<Vec<Flip>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS_W}, w.user_id, u.username FROM work_sessions w
         JOIN users u ON u.id = w.user_id WHERE w.ended_at IS NULL"
    ))?;
    let open: Vec<(Session, i64, String)> = stmt
        .query_map([], |r| Ok((row_to_session(r)?, r.get(NCOLS)?, r.get(NCOLS + 1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);

    let mut closed = Vec::new();
    for (session, user_id, username) in open {
        let tuning = crate::config::UserConfig::load(config_dir, &username).map(|c| c.tuning).unwrap_or_default();
        let (max_pause, grace) = (i64::from(tuning.max_pause_min()), i64::from(tuning.gone_grace_min()));
        let (why, at) = if session.paused_for_ms(now) >= max_pause * 60_000 {
            ("paused too long", now)
        } else if since(&session.started_at, now) >= MAX_OPEN_MIN * 60_000 {
            ("open too long", now)
        } else {
            let Some(left) = gone_since(user_id) else { continue };
            let unattended = session.paused_at.is_some()
                || session.planned_min.is_none_or(|min| session.task_elapsed_ms(now) >= min * 60_000);
            let started = session.started_at.parse::<jiff::Timestamp>().unwrap_or(now);
            let last = crate::presence::last_active(conn, user_id)?
                .map_or(left.max(started), |seen| seen.max(left).max(started));
            if !unattended || now.as_second() - last.as_second() < grace * 60 {
                continue;
            }
            let plan_end = session.planned_min.filter(|_| session.paused_at.is_none()).map(|min| {
                now - jiff::SignedDuration::from_millis(session.task_elapsed_ms(now) - min * 60_000)
            });
            ("every client gone", plan_end.map_or(last, |end| end.max(last)))
        };
        end(conn, config_dir, user_id, &username, Some(session.id), "stopped", at)?;
        crate::log::record(conn, Some(user_id), "work_session_abandoned", &format!("session {}: {why}", session.id))?;
        closed.push(Flip { user_id, username, message: None });
    }
    Ok(closed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_with(extra: &str) -> (Connection, tempfile::TempDir, i64) {
        let conn = crate::db::open_memory().unwrap();
        let uid = crate::auth::create_user(&conn, "aki", "p", false).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("defaults/user.toml");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(
            p,
            format!("display_name = \"X\"\ntimezone = \"UTC\"\ntemplate = \"default\"\n{extra}"),
        )
        .unwrap();
        (conn, tmp, uid)
    }

    fn env() -> (Connection, tempfile::TempDir, i64) {
        env_with("")
    }

    /// The planned-end check is laid only where "Time's up." is turned off.
    fn checked_env() -> (Connection, tempfile::TempDir, i64) {
        env_with("session_end_notify = false\n")
    }

    /// 25 minutes of work, 5 of break, as the defaults have it.
    fn pomodoro_env() -> (Connection, tempfile::TempDir, i64) {
        env_with("pomodoro_enabled = true\n")
    }

    fn at(ts: &str) -> jiff::Timestamp {
        ts.parse().unwrap()
    }

    fn start_one(
        conn: &Connection,
        tmp: &tempfile::TempDir,
        uid: i64,
        planned_min: Option<i64>,
    ) -> Session {
        start(
            conn,
            tmp.path(),
            uid,
            "aki",
            NewSession { title: "read the chapter".into(), planned_min, ..Default::default() },
            at("2026-09-17T09:00:00Z"),
        )
        .unwrap()
    }

    fn end_one(
        conn: &Connection,
        tmp: &tempfile::TempDir,
        uid: i64,
        id: Option<i64>,
        outcome: &str,
        now: &str,
    ) -> Option<i64> {
        end(conn, tmp.path(), uid, "aki", id, outcome, at(now)).unwrap()
    }

    fn checks(conn: &Connection) -> Vec<(i64, String, String, String)> {
        let mut stmt = conn
            .prepare(
                "SELECT work_session_id, wall_time, status, prompt FROM events
                 WHERE kind = 'trigger' ORDER BY id",
            )
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn reload(conn: &Connection, uid: i64) -> Session {
        open(conn, uid).unwrap().unwrap()
    }

    fn actual(conn: &Connection, task_id: i64) -> Option<i64> {
        conn.query_row("SELECT actual_min FROM tasks WHERE id = ?1", [task_id], |r| r.get(0))
            .unwrap()
    }

    fn new_task(conn: &Connection, uid: i64, title: &str, parent: Option<i64>) -> i64 {
        crate::tasks::create(
            conn,
            uid,
            crate::tasks::NewTask { title: title.into(), parent_id: parent, ..Default::default() },
            "manual",
            crate::tasks::Actor::User,
        )
        .unwrap()
        .id
    }

    fn work_on(conn: &Connection, tmp: &tempfile::TempDir, uid: i64, task_id: i64, until: &str) {
        start(
            conn,
            tmp.path(),
            uid,
            "aki",
            NewSession {
                title: "read the chapter".into(),
                task_id: Some(task_id),
                planned_min: Some(30),
                ..Default::default()
            },
            at("2026-09-17T09:00:00Z"),
        )
        .unwrap();
        end_one(conn, tmp, uid, None, "done", until);
    }

    #[test]
    fn the_minutes_worked_are_booked_against_the_task() {
        let (conn, tmp, uid) = env();
        let task = new_task(&conn, uid, "the chapter", None);
        assert!(actual(&conn, task).is_none());
        work_on(&conn, &tmp, uid, task, "2026-09-17T09:40:00Z");
        assert_eq!(actual(&conn, task), Some(40));
        work_on(&conn, &tmp, uid, task, "2026-09-17T09:15:00Z");
        assert_eq!(actual(&conn, task), Some(55), "a second sitting adds to the first");
    }

    #[test]
    fn a_step_books_its_minutes_to_the_task_over_it_as_well() {
        let (conn, tmp, uid) = env();
        let essay = new_task(&conn, uid, "the essay", None);
        let outline = new_task(&conn, uid, "outline", Some(essay));
        work_on(&conn, &tmp, uid, outline, "2026-09-17T09:20:00Z");
        assert_eq!((actual(&conn, outline), actual(&conn, essay)), (Some(20), Some(20)));
    }

    fn start_on(conn: &Connection, tmp: &tempfile::TempDir, uid: i64, task_id: i64, leaf_id: Option<i64>) -> Session {
        start(
            conn,
            tmp.path(),
            uid,
            "aki",
            NewSession { title: "course".into(), task_id: Some(task_id), leaf_id, ..Default::default() },
            at("2026-09-17T09:00:00Z"),
        )
        .unwrap()
    }

    /// course > [unit 1 > [a, b], unit 2 > [c > [d]]], with `a` done.
    fn course(conn: &Connection, uid: i64) -> [i64; 7] {
        let course = new_task(conn, uid, "course", None);
        let u1 = new_task(conn, uid, "unit 1", Some(course));
        let a = new_task(conn, uid, "a", Some(u1));
        let b = new_task(conn, uid, "b", Some(u1));
        let u2 = new_task(conn, uid, "unit 2", Some(course));
        let c = new_task(conn, uid, "c", Some(u2));
        let d = new_task(conn, uid, "d", Some(c));
        crate::tasks::update(
            conn,
            uid,
            a,
            &crate::tasks::TaskPatch { state: Some("done".into()), ..Default::default() },
        )
        .unwrap();
        [course, u1, a, b, u2, c, d]
    }

    #[test]
    fn a_session_starts_on_the_first_open_leaf_and_reports_where_it_is() {
        let (conn, tmp, uid) = env();
        let [course, u1, a, b, _, _, d] = course(&conn, uid);
        let s = start_on(&conn, &tmp, uid, course, None);
        assert_eq!(s.leaf_id, Some(b));
        assert_eq!(s.leaf_title.as_deref(), Some("b"));
        assert_eq!(s.leaf_path, ["course", "unit 1", "b"]);
        assert_eq!((s.leaf_index, s.leaf_count), (Some(2), Some(3)), "a, b, d are the leaves");

        let s = start_on(&conn, &tmp, uid, course, Some(d));
        assert_eq!((s.leaf_id, s.leaf_index), (Some(d), Some(3)));
        let s = start_on(&conn, &tmp, uid, u1, Some(a));
        assert_eq!(s.leaf_path, ["unit 1", "a"]);
        let other = new_task(&conn, uid, "other", None);
        let refused = start(
            &conn,
            tmp.path(),
            uid,
            "aki",
            NewSession { title: "x".into(), task_id: Some(other), leaf_id: Some(b), ..Default::default() },
            at("2026-09-17T09:00:00Z"),
        );
        assert!(matches!(refused, Err(StartError::Invalid(_))), "a leaf outside the task is refused");
        let s = start_on(&conn, &tmp, uid, other, None);
        assert_eq!((s.leaf_id, s.leaf_index, s.leaf_path.clone()), (Some(other), None, vec!["other".to_string()]));
    }

    #[test]
    fn advance_walks_to_the_next_open_leaf_and_never_past_the_started_node() {
        let (conn, tmp, uid) = env();
        let [course, u1, _, b, _, _, d] = course(&conn, uid);
        let s = start_on(&conn, &tmp, uid, course, None);
        let s = advance_leaf(&conn, uid, s.id, None, at("2026-09-17T09:10:00Z")).unwrap().unwrap();
        assert_eq!(s.leaf_id, Some(d), "past unit 1, into unit 2 and down to its leaf");
        assert_eq!(s.leaf_path, ["course", "unit 2", "c", "d"]);
        let same = advance_leaf(&conn, uid, s.id, None, at("2026-09-17T09:12:00Z")).unwrap().unwrap();
        assert_eq!(same.leaf_id, Some(d), "nothing open follows the last leaf");
        let back = advance_leaf(&conn, uid, s.id, Some(b), at("2026-09-17T09:15:00Z")).unwrap().unwrap();
        assert_eq!(back.leaf_id, Some(b));
        end(&conn, tmp.path(), uid, "aki", None, "stopped", at("2026-09-17T09:20:00Z")).unwrap();
        assert_eq!(actual(&conn, b), Some(15), "b held 09:00-09:10 and 09:15-09:20");
        assert_eq!(actual(&conn, d), Some(5));
        assert_eq!(actual(&conn, u1), Some(15));
        assert_eq!(actual(&conn, course), Some(20), "every minute reaches the root once");

        let s = start_on(&conn, &tmp, uid, u1, None);
        assert_eq!(s.leaf_id, Some(b));
        let stay = advance_leaf(&conn, uid, s.id, None, at("2026-09-17T09:30:00Z")).unwrap().unwrap();
        assert_eq!(stay.leaf_id, Some(b), "a session on unit 1 never walks into unit 2");
        assert!(matches!(advance_leaf(&conn, uid, s.id, Some(d), at("2026-09-17T09:31:00Z")), Err(StartError::Invalid(_))));
        assert!(advance_leaf(&conn, uid, s.id + 9, None, at("2026-09-17T09:31:00Z")).unwrap().is_none());
    }

    #[test]
    fn a_session_shorter_than_a_minute_books_nothing() {
        let (conn, tmp, uid) = env();
        let task = new_task(&conn, uid, "the chapter", None);
        work_on(&conn, &tmp, uid, task, "2026-09-17T09:00:30Z");
        assert!(actual(&conn, task).is_none());
    }

    #[test]
    fn the_first_check_lands_halfway_in_or_at_twenty_five_minutes() {
        let (conn, tmp, uid) = env();
        start_one(&conn, &tmp, uid, Some(30));
        assert_eq!(checks(&conn)[0].1, "09:15");

        let (conn, tmp, uid) = env();
        start_one(&conn, &tmp, uid, Some(120));
        assert_eq!(checks(&conn)[0].1, "09:25");

        let (conn, tmp, uid) = env();
        start_one(&conn, &tmp, uid, None);
        let first = &checks(&conn)[0];
        assert_eq!((first.0, first.1.as_str()), (1, "09:25"));
        assert_eq!(first.3, "Progress check on read the chapter.");
    }

    #[test]
    fn a_session_that_named_a_length_is_asked_about_it_at_the_end() {
        let (conn, tmp, uid) = checked_env();
        start_one(&conn, &tmp, uid, Some(50));
        let rows = checks(&conn);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].1, "09:50");
        assert!(rows[1].3.starts_with("The session on read the chapter has run its planned 50"),
                "{}", rows[1].3);

        let (conn, tmp, uid) = env();
        start_one(&conn, &tmp, uid, None);
        assert_eq!(checks(&conn).len(), 1, "with no length there is no planned end to ask about");

        let (conn, tmp, uid) = pomodoro_env();
        start_one(&conn, &tmp, uid, Some(50));
        assert!(checks(&conn).is_empty(), "a pomodoro session keeps its own time in rounds");
    }

    #[test]
    fn a_session_opens_a_thread_of_its_own() {
        let (conn, tmp, uid) = env();
        let session = start_one(&conn, &tmp, uid, Some(30));
        let id = session.conversation_id.expect("a session has a thread");
        let (title, via): (String, String) = conn
            .query_row("SELECT title, via FROM conversations WHERE id = ?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((title.as_str(), via.as_str()), ("Session: read the chapter", "web"));
    }

    #[test]
    fn a_new_session_stops_the_one_still_running() {
        let (conn, tmp, uid) = checked_env();
        let first = start_one(&conn, &tmp, uid, Some(30));
        let second = start_one(&conn, &tmp, uid, Some(30));
        assert_ne!(first.id, second.id);
        assert_eq!(open(&conn, uid).unwrap().unwrap().id, second.id);
        let outcome: String = conn
            .query_row("SELECT outcome FROM work_sessions WHERE id = ?1", [first.id], |r| r.get(0))
            .unwrap();
        assert_eq!(outcome, "stopped");

        let rows = checks(&conn);
        let left: Vec<(i64, &str, &str)> =
            rows.iter().map(|r| (r.0, r.2.as_str(), r.3.as_str())).collect();
        assert!(
            left.iter().filter(|(s, st, _)| *s == first.id && *st == "dropped").count() == 2,
            "the stopped session took both its checks with it: {left:?}"
        );
        let farewell = left
            .iter()
            .find(|(s, _, p)| *s == first.id && p.contains("just ended"))
            .expect("the session it stopped says goodbye");
        assert_eq!(farewell.1, "pending");
        assert_eq!(
            left.iter().filter(|(s, st, _)| *s == second.id && *st == "pending").count(),
            2
        );
    }

    #[test]
    fn the_farewell_names_the_outcome_and_waits_in_the_sessions_own_thread() {
        let (conn, tmp, uid) = env();
        let session = start_one(&conn, &tmp, uid, Some(60));
        assert_eq!(end_one(&conn, &tmp, uid, Some(session.id), "done", "2026-09-17T09:35:00Z"),
                   Some(session.id));
        let (prompt, thread, status): (String, Option<i64>, String) = conn
            .query_row(
                "SELECT prompt, conversation_id, status FROM events
                 WHERE work_session_id = ?1 AND prompt LIKE '%just ended%'",
                [session.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            prompt,
            "The session on read the chapter just ended (done, 35 min, round 1): ask how it \
             went in one line, name what is left, and offer the next step."
        );
        assert_eq!(thread, session.conversation_id);
        assert_eq!(status, "pending", "it is laid for now, not for ten minutes from now");
    }

    #[test]
    fn ending_a_session_drops_its_waiting_checks_and_leaves_the_rest_alone() {
        let (conn, tmp, uid) = checked_env();
        let session = start_one(&conn, &tmp, uid, Some(60));
        crate::triggers::lay(
            &conn,
            &crate::triggers::Lay {
                config_dir: tmp.path(),
                user_id: uid,
                username: "aki",
                at: "09:40",
                prompt: "still going?",
                date: "2026-09-17".parse().unwrap(),
                cancel: None,
                conversation_id: None,
                work_session_id: None,
                session_check: true,
                system: false,
                now: at("2026-09-17T09:00:00Z"),
            },
        )
        .unwrap();
        conn.execute("UPDATE events SET status = 'fired' WHERE wall_time = '09:25'", []).unwrap();

        assert_eq!(end_one(&conn, &tmp, uid, Some(session.id), "done", "2026-09-17T09:35:00Z"),
                   Some(session.id));
        let rows = checks(&conn);
        assert_eq!(rows[0].2, "fired", "a check already sent stays as it went");
        assert!(rows[1..3].iter().all(|r| r.2 == "dropped"));
        assert!(open(&conn, uid).unwrap().is_none());
        assert_eq!(end_one(&conn, &tmp, uid, None, "done", "2026-09-17T09:36:00Z"), None);
    }

    fn abandon(conn: &Connection, tmp: &tempfile::TempDir, gone: Option<&str>, now: &str) -> usize {
        let gone = gone.map(at);
        close_abandoned(conn, tmp.path(), &|_| gone, at(now)).unwrap().len()
    }

    fn ending(conn: &Connection, id: i64) -> (Option<String>, Option<String>) {
        conn.query_row("SELECT ended_at, outcome FROM work_sessions WHERE id = ?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap()
    }

    #[test]
    fn an_open_ended_session_closes_once_the_app_has_been_closed_a_while() {
        let (conn, tmp, uid) = env();
        let session = start_one(&conn, &tmp, uid, None);
        crate::presence::touch(&conn, uid, at("2026-09-17T09:20:00Z")).unwrap();
        assert_eq!(abandon(&conn, &tmp, None, "2026-09-17T12:00:00Z"), 0, "an open app keeps it");
        assert_eq!(abandon(&conn, &tmp, Some("2026-09-17T09:30:00Z"), "2026-09-17T09:34:59Z"), 0,
            "a reload is not leaving");
        assert_eq!(abandon(&conn, &tmp, Some("2026-09-17T09:30:00Z"), "2026-09-17T09:35:00Z"), 1);
        assert_eq!(ending(&conn, session.id),
            (Some("2026-09-17T09:30:00Z".into()), Some("stopped".into())), "closed as of leaving");
        assert!(open(&conn, uid).unwrap().is_none());
    }

    #[test]
    fn activity_after_the_app_closed_holds_the_session_open() {
        let (conn, tmp, uid) = env();
        start_one(&conn, &tmp, uid, None);
        crate::presence::touch(&conn, uid, at("2026-09-17T09:40:00Z")).unwrap();
        assert_eq!(abandon(&conn, &tmp, Some("2026-09-17T09:30:00Z"), "2026-09-17T09:44:00Z"), 0);
        assert_eq!(abandon(&conn, &tmp, Some("2026-09-17T09:30:00Z"), "2026-09-17T09:45:00Z"), 1);
    }

    #[test]
    fn a_planned_session_outlasts_a_closed_app_until_its_plan_runs_out() {
        let (conn, tmp, uid) = env();
        let session = start_one(&conn, &tmp, uid, Some(60));
        assert_eq!(abandon(&conn, &tmp, Some("2026-09-17T09:05:00Z"), "2026-09-17T09:59:00Z"), 0);
        assert_eq!(abandon(&conn, &tmp, Some("2026-09-17T09:05:00Z"), "2026-09-17T10:00:30Z"), 1);
        assert_eq!(ending(&conn, session.id).0.as_deref(), Some("2026-09-17T10:00:00Z"),
            "the plan is taken as worked");
    }

    #[test]
    fn a_paused_session_closes_with_the_app_or_after_a_long_pause() {
        let (conn, tmp, uid) = env();
        let session = start_one(&conn, &tmp, uid, Some(60));
        pause(&conn, tmp.path(), uid, session.id, at("2026-09-17T09:10:00Z")).unwrap();
        assert_eq!(abandon(&conn, &tmp, Some("2026-09-17T09:12:00Z"), "2026-09-17T09:17:00Z"), 1,
            "paused, it is not kept by its plan");

        let (conn, tmp, uid) = env();
        let session = start_one(&conn, &tmp, uid, Some(60));
        pause(&conn, tmp.path(), uid, session.id, at("2026-09-17T09:10:00Z")).unwrap();
        assert_eq!(abandon(&conn, &tmp, None, "2026-09-17T11:09:00Z"), 0);
        assert_eq!(abandon(&conn, &tmp, None, "2026-09-17T11:10:00Z"), 1, "two hours paused");
        assert_eq!(ending(&conn, session.id).0.as_deref(), Some("2026-09-17T11:10:00Z"));
    }

    #[test]
    fn no_session_stays_open_past_the_hard_cap_even_with_the_app_open() {
        let (conn, tmp, uid) = env();
        start_one(&conn, &tmp, uid, None);
        assert_eq!(abandon(&conn, &tmp, None, "2026-09-18T00:59:00Z"), 0);
        assert_eq!(abandon(&conn, &tmp, None, "2026-09-18T01:00:00Z"), 1, "sixteen hours");
        let kinds: i64 = conn
            .query_row("SELECT COUNT(*) FROM event_log WHERE kind = 'work_session_abandoned'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kinds, 1);
    }

    #[test]
    fn a_reminder_laid_in_an_open_ended_session_outlives_it() {
        let (conn, tmp, uid) = env();
        let session = start_one(&conn, &tmp, uid, None);
        let laid = crate::triggers::lay(
            &conn,
            &crate::triggers::Lay {
                config_dir: tmp.path(),
                user_id: uid,
                username: "aki",
                at: "18:00",
                prompt: "remind them to submit",
                date: "2026-09-17".parse().unwrap(),
                cancel: None,
                conversation_id: None,
                work_session_id: None,
                session_check: false,
                system: false,
                now: at("2026-09-17T09:10:00Z"),
            },
        )
        .unwrap();
        end_one(&conn, &tmp, uid, Some(session.id), "done", "2026-09-17T15:00:00Z").unwrap();
        let (tied, status): (Option<i64>, String) = conn
            .query_row("SELECT work_session_id, status FROM events WHERE id = ?1", [laid.event_id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((tied, status.as_str()), (None, "pending"));
    }

    #[test]
    fn ending_by_a_stale_id_leaves_the_running_session_alone() {
        let (conn, tmp, uid) = env();
        let session = start_one(&conn, &tmp, uid, Some(60));
        assert_eq!(
            end_one(&conn, &tmp, uid, Some(session.id + 99), "done", "2026-09-17T09:35:00Z"),
            None
        );
        assert_eq!(open(&conn, uid).unwrap().unwrap().id, session.id);
    }

    #[test]
    fn a_session_refuses_a_blank_title_a_silly_length_and_a_foreign_reference() {
        let (conn, tmp, uid) = env();
        let bad = |new: NewSession| {
            start(&conn, tmp.path(), uid, "aki", new, at("2026-09-17T09:00:00Z")).unwrap_err()
        };
        assert!(matches!(bad(NewSession { title: "  ".into(), ..Default::default() }), StartError::Invalid(_)));
        assert!(matches!(
            bad(NewSession { title: "x".into(), planned_min: Some(0), ..Default::default() }),
            StartError::Invalid(_)
        ));
        assert!(matches!(
            bad(NewSession { title: "x".into(), task_id: Some(404), ..Default::default() }),
            StartError::Invalid(_)
        ));
        assert!(matches!(
            bad(NewSession { title: "x".into(), event_id: Some(404), ..Default::default() }),
            StartError::Invalid(_)
        ));
        assert!(open(&conn, uid).unwrap().is_none());
        let events: i64 = conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0)).unwrap();
        assert_eq!(events, 0);
    }

    #[test]
    fn the_clock_stops_while_the_session_is_paused() {
        let (conn, tmp, uid) = pomodoro_env();
        let session = start_one(&conn, &tmp, uid, Some(60));
        assert_eq!(session.elapsed_ms(at("2026-09-17T09:10:00Z")), 600_000);

        let paused = pause(&conn, tmp.path(), uid, session.id, at("2026-09-17T09:10:00Z")).unwrap().unwrap();
        assert_eq!(paused.paused_at.as_deref(), Some("2026-09-17T09:10:00Z"));
        assert_eq!(paused.elapsed_ms(at("2026-09-17T09:12:00Z")), 600_000, "a pause holds the clock");
        assert_eq!(paused.phase_elapsed_ms(at("2026-09-17T09:12:00Z")), 600_000);

        let again = pause(&conn, tmp.path(), uid, session.id, at("2026-09-17T09:12:00Z")).unwrap().unwrap();
        assert_eq!(again.paused_at, paused.paused_at, "pausing twice changes nothing");

        let running = resume(&conn, tmp.path(), uid, session.id, at("2026-09-17T09:12:00Z")).unwrap().unwrap();
        assert_eq!((running.paused_ms, running.phase_paused_ms), (120_000, 120_000));
        assert!(running.paused_at.is_none());
        assert_eq!(running.elapsed_ms(at("2026-09-17T09:13:00Z")), 660_000);
        let untouched = resume(&conn, tmp.path(), uid, session.id, at("2026-09-17T09:14:00Z")).unwrap().unwrap();
        assert_eq!(untouched.paused_ms, 120_000, "resuming a running session changes nothing");

        assert!(pause(&conn, tmp.path(), uid, session.id + 9, at("2026-09-17T09:15:00Z")).unwrap().is_none());
    }

    #[test]
    fn a_round_runs_its_length_whatever_the_session_spent_paused() {
        let (conn, tmp, uid) = pomodoro_env();
        let session = start_one(&conn, &tmp, uid, None);
        assert_eq!((session.mode.as_str(), session.work_min, session.break_min),
                   ("pomodoro", Some(25), Some(5)));

        pause(&conn, tmp.path(), uid, session.id, at("2026-09-17T09:10:00Z")).unwrap();
        resume(&conn, tmp.path(), uid, session.id, at("2026-09-17T09:20:00Z")).unwrap();
        assert!(tick(&conn, tmp.path(), at("2026-09-17T09:30:00Z")).unwrap().is_empty(),
                "ten of those minutes were a pause");

        let flips = tick(&conn, tmp.path(), at("2026-09-17T09:35:00Z")).unwrap();
        assert_eq!(flips.len(), 1);
        let msg = flips[0].message.as_ref().unwrap();
        assert_eq!(msg.title, "Break");
        assert_eq!(msg.body, "5 min. Round 1 of read the chapter done.");
        assert_eq!(msg.conversation_id, session.conversation_id);
        let session = reload(&conn, uid);
        assert_eq!((session.phase.as_str(), session.round, session.phase_paused_ms),
                   ("break", 1, 0));
        assert_eq!(session.phase_elapsed_ms(at("2026-09-17T09:35:00Z")), 0);

        let flips = tick(&conn, tmp.path(), at("2026-09-17T09:40:00Z")).unwrap();
        let msg = flips[0].message.as_ref().unwrap();
        assert_eq!(msg.title, "Round 2");
        assert_eq!(msg.body, "Back to read the chapter.");
        let session = reload(&conn, uid);
        assert_eq!((session.phase.as_str(), session.round), ("work", 2));
    }

    #[test]
    fn a_paused_session_and_a_session_running_straight_through_never_flip() {
        let (conn, tmp, uid) = pomodoro_env();
        let session = start_one(&conn, &tmp, uid, None);
        pause(&conn, tmp.path(), uid, session.id, at("2026-09-17T09:05:00Z")).unwrap();
        assert!(tick(&conn, tmp.path(), at("2026-09-17T10:00:00Z")).unwrap().is_empty());

        let (conn, tmp, uid) = env();
        start_one(&conn, &tmp, uid, None);
        assert!(tick(&conn, tmp.path(), at("2026-09-17T10:00:00Z")).unwrap().is_empty());
    }

    #[test]
    fn a_break_cut_short_starts_the_next_round_now() {
        let (conn, tmp, uid) = pomodoro_env();
        let session = start_one(&conn, &tmp, uid, None);
        tick(&conn, tmp.path(), at("2026-09-17T09:25:00Z")).unwrap();

        let back = skip_break(&conn, tmp.path(), uid, session.id, at("2026-09-17T09:27:00Z")).unwrap().unwrap();
        assert_eq!((back.phase.as_str(), back.round), ("work", 2));
        assert_eq!(back.phase_started_at, "2026-09-17T09:27:00Z");

        let unchanged =
            skip_break(&conn, tmp.path(), uid, session.id, at("2026-09-17T09:28:00Z")).unwrap().unwrap();
        assert_eq!((unchanged.phase.as_str(), unchanged.round), ("work", 2),
                   "outside a break there is nothing to cut");
        assert!(skip_break(&conn, tmp.path(), uid, session.id + 9, at("2026-09-17T09:29:00Z")).unwrap().is_none());
    }

    #[test]
    fn a_phase_flips_at_its_real_end_not_at_the_sweep() {
        let (conn, tmp, uid) = pomodoro_env();
        start_one(&conn, &tmp, uid, None);
        tick(&conn, tmp.path(), at("2026-09-17T09:25:20Z")).unwrap();
        let session = reload(&conn, uid);
        assert_eq!(session.phase, "break");
        assert_eq!(session.phase_started_at, "2026-09-17T09:25:00Z");

        tick(&conn, tmp.path(), at("2026-09-17T09:30:10Z")).unwrap();
        let session = reload(&conn, uid);
        assert_eq!((session.phase.as_str(), session.round), ("work", 2));
        assert_eq!(session.phase_started_at, "2026-09-17T09:30:00Z");
    }

    #[test]
    fn a_phase_that_ran_out_long_before_the_sweep_flips_now() {
        let (conn, tmp, uid) = pomodoro_env();
        start_one(&conn, &tmp, uid, None);
        tick(&conn, tmp.path(), at("2026-09-17T10:00:00Z")).unwrap();
        assert_eq!(reload(&conn, uid).phase_started_at, "2026-09-17T10:00:00Z");
    }

    #[test]
    fn a_break_cut_short_before_the_sweep_saw_it_starts_the_next_round() {
        let (conn, tmp, uid) = pomodoro_env();
        let session = start_one(&conn, &tmp, uid, None);
        let back = skip_break(&conn, tmp.path(), uid, session.id, at("2026-09-17T09:25:10Z"))
            .unwrap()
            .unwrap();
        assert_eq!((back.phase.as_str(), back.round), ("work", 2));
        assert!(back.paused_at.is_none());
        assert_eq!(back.phase_started_at, "2026-09-17T09:25:10Z");
    }

    #[test]
    fn a_pause_in_a_break_the_sweep_has_not_reached_holds_the_break() {
        let (conn, tmp, uid) = pomodoro_env();
        let session = start_one(&conn, &tmp, uid, None);
        let held = pause(&conn, tmp.path(), uid, session.id, at("2026-09-17T09:25:10Z"))
            .unwrap()
            .unwrap();
        assert_eq!((held.phase.as_str(), held.round), ("break", 1));
        assert_eq!(held.phase_started_at, "2026-09-17T09:25:00Z");
        assert!(held.paused_at.is_some());
    }

    #[test]
    fn ending_a_last_round_the_sweep_has_not_reached_keeps_the_users_outcome() {
        let (conn, tmp, uid) = pomodoro_env();
        let session = start_one(&conn, &tmp, uid, None);
        conn.execute(
            "UPDATE work_sessions SET round = ?1, phase_started_at = '2026-09-17T09:00:00Z'
             WHERE id = ?2",
            (MAX_ROUNDS, session.id),
        )
        .unwrap();

        let ended = end_one(&conn, &tmp, uid, Some(session.id), "done", "2026-09-17T09:25:10Z");
        assert_eq!(ended, Some(session.id));
        let outcome: String = conn
            .query_row("SELECT outcome FROM work_sessions WHERE id = ?1", [session.id], |r| r.get(0))
            .unwrap();
        assert_eq!(outcome, "done");
    }

    #[test]
    fn a_pause_on_a_last_round_run_out_still_finds_the_session() {
        let (conn, tmp, uid) = pomodoro_env();
        let session = start_one(&conn, &tmp, uid, None);
        conn.execute(
            "UPDATE work_sessions SET round = ?1, phase_started_at = '2026-09-17T09:00:00Z'
             WHERE id = ?2",
            (MAX_ROUNDS, session.id),
        )
        .unwrap();
        let held = pause(&conn, tmp.path(), uid, session.id, at("2026-09-17T09:25:10Z")).unwrap();
        assert!(held.is_some_and(|s| s.paused_at.is_some()));
    }

    #[test]
    fn the_last_round_ends_the_session_rather_than_starting_another_break() {
        let (conn, tmp, uid) = pomodoro_env();
        let session = start_one(&conn, &tmp, uid, None);
        conn.execute(
            "UPDATE work_sessions SET round = ?1, phase_started_at = '2026-09-17T09:00:00Z'
             WHERE id = ?2",
            (MAX_ROUNDS, session.id),
        )
        .unwrap();

        let flips = tick(&conn, tmp.path(), at("2026-09-17T09:25:00Z")).unwrap();
        assert_eq!(flips.len(), 1);
        assert!(flips[0].message.is_none());
        assert!(open(&conn, uid).unwrap().is_none());
        let outcome: String = conn
            .query_row("SELECT outcome FROM work_sessions WHERE id = ?1", [session.id], |r| r.get(0))
            .unwrap();
        assert_eq!(outcome, "stopped");
        let farewell: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM events WHERE work_session_id = ?1 AND prompt LIKE '%just ended%'",
                [session.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(farewell, 1);
    }

    #[test]
    fn a_session_far_past_its_plan_is_asked_after_once() {
        let (conn, tmp, uid) = env();
        let session = start_one(&conn, &tmp, uid, Some(20));
        assert!(overrun(&conn, tmp.path(), at("2026-09-17T09:29:00Z")).unwrap().is_empty(), "under 1.5x");
        let asks = overrun(&conn, tmp.path(), at("2026-09-17T09:31:00Z")).unwrap();
        assert_eq!(asks.len(), 1);
        let msg = asks[0].message.as_ref().unwrap();
        assert_eq!(msg.title, "Are you OK?");
        assert!(msg.body.contains("31 min against 20 planned"), "{}", msg.body);
        assert!(msg.body.contains("give it 10 more minutes"), "{}", msg.body);
        assert_eq!(msg.conversation_id, session.conversation_id);
        let thread: String = conn
            .query_row(
                "SELECT content FROM talk_messages WHERE conversation_id = ?1 ORDER BY id DESC LIMIT 1",
                [session.conversation_id.unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(thread.starts_with("Are you OK?"));
        assert!(!checks(&conn).iter().any(|(_, _, _, prompt)| prompt.contains("has run")), "no wake is laid");
        assert!(overrun(&conn, tmp.path(), at("2026-09-17T09:45:00Z")).unwrap().is_empty(), "asked once");

        let ended = overrun(&conn, tmp.path(), at("2026-09-17T10:00:00Z")).unwrap();
        assert_eq!(ended.len(), 1, "3x the plan ends it");
        let msg = ended[0].message.as_ref().unwrap();
        assert_eq!(msg.title, "Force-terminating");
        assert!(msg.body.contains("60 min against 20 planned"), "{}", msg.body);
        assert!(open(&conn, uid).unwrap().is_none(), "the session is over");
        assert!(
            checks(&conn).iter().any(|(_, _, status, prompt)| status == "pending" && prompt.contains("just ended")),
            "the farewell is laid"
        );
        assert!(overrun(&conn, tmp.path(), at("2026-09-17T11:00:00Z")).unwrap().is_empty());
    }

    #[test]
    fn with_overrun_wakes_on_the_agent_answers_once_per_threshold_and_is_told_of_the_stop() {
        let (conn, tmp, uid) = env_with("overrun_wakes = true\n");
        let session = start_one(&conn, &tmp, uid, Some(20));
        let said = || -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM talk_messages WHERE conversation_id = ?1",
                [session.conversation_id.unwrap()],
                |r| r.get(0),
            )
            .unwrap()
        };
        let before = said();
        let wakes = |conn: &Connection| -> Vec<String> {
            checks(conn)
                .into_iter()
                .filter(|(sid, _, _, prompt)| *sid == session.id && prompt.contains("has run"))
                .map(|(_, _, status, prompt)| format!("{status}: {prompt}"))
                .collect()
        };

        assert!(overrun(&conn, tmp.path(), at("2026-09-17T09:31:00Z")).unwrap().is_empty(), "nothing canned goes out");
        let laid = wakes(&conn);
        assert_eq!(laid.len(), 1, "{laid:?}");
        assert!(laid[0].starts_with("pending: "), "{laid:?}");
        assert!(laid[0].contains("31 min against its planned 20") && laid[0].contains("stops it at 60 min"), "{laid:?}");
        assert_eq!(said(), before, "the thread waits for the agent's own words");
        assert_eq!(crate::triggers::spent(&conn, uid, "2026-09-17".parse().unwrap()).unwrap(), 0, "the session's wake is not the day's");

        assert!(overrun(&conn, tmp.path(), at("2026-09-17T09:45:00Z")).unwrap().is_empty());
        assert_eq!(wakes(&conn).len(), 1, "one wake for the threshold, however many ticks pass");
        conn.execute("UPDATE events SET status = 'fired' WHERE prompt LIKE '%has run%'", []).unwrap();

        let ended = overrun(&conn, tmp.path(), at("2026-09-17T10:00:00Z")).unwrap();
        assert_eq!(ended.len(), 1);
        assert!(ended[0].message.is_none(), "the stop is the agent's to tell");
        assert!(open(&conn, uid).unwrap().is_none(), "the session ends regardless");
        let farewells: Vec<String> = checks(&conn)
            .into_iter()
            .filter(|(sid, _, status, _)| *sid == session.id && status == "pending")
            .map(|(_, _, _, prompt)| prompt)
            .collect();
        assert_eq!(farewells.len(), 1, "{farewells:?}");
        assert!(farewells[0].contains("Note stopped the session") && farewells[0].contains("planned 20"), "{farewells:?}");
        assert_eq!(said(), before);
        assert!(overrun(&conn, tmp.path(), at("2026-09-17T11:00:00Z")).unwrap().is_empty());
    }

    #[test]
    fn a_paused_or_unplanned_session_is_never_asked_after() {
        let (conn, tmp, uid) = env();
        start_one(&conn, &tmp, uid, None);
        assert!(overrun(&conn, tmp.path(), at("2026-09-17T12:00:00Z")).unwrap().is_empty());
        end_one(&conn, &tmp, uid, None, "stopped", "2026-09-17T12:00:00Z");
        let s = start_one(&conn, &tmp, uid, Some(10));
        pause(&conn, tmp.path(), uid, s.id, at("2026-09-17T09:05:00Z")).unwrap();
        assert!(overrun(&conn, tmp.path(), at("2026-09-17T09:30:00Z")).unwrap().is_empty());
    }

    #[test]
    fn rounds_today_counts_singles_once_and_pomodoros_by_round() {
        let (conn, _tmp, uid) = env();
        let insert = |mode: &str, round: i64, started: &str, ended: Option<&str>| {
            conn.execute(
                "INSERT INTO work_sessions
                    (user_id, title, started_at, ended_at, mode, phase, phase_started_at, round)
                 VALUES (?1, 'x', ?2, ?3, ?4, 'work', ?2, ?5)",
                rusqlite::params![uid, started, ended, mode, round],
            )
            .unwrap();
        };
        insert("single", 1, "2026-09-17T08:00:00Z", Some("2026-09-17T08:30:00Z"));
        insert("pomodoro", 3, "2026-09-17T09:00:00Z", Some("2026-09-17T10:30:00Z"));
        insert("pomodoro", 2, "2026-09-16T09:00:00Z", Some("2026-09-16T10:00:00Z"));
        insert("single", 1, "2026-09-17T11:00:00Z", None);
        let utc = crate::zone::Clock::utc();
        assert_eq!(rounds_today(&conn, uid, &utc, at("2026-09-17T12:00:00Z")).unwrap(), 4);
        assert_eq!(rounds_today(&conn, uid, &utc, at("2026-09-18T12:00:00Z")).unwrap(), 0);
        let late = crate::zone::Clock { tz: jiff::tz::TimeZone::UTC, day_end: "08:30".into() };
        assert_eq!(rounds_today(&conn, uid, &late, at("2026-09-18T08:00:00Z")).unwrap(), 3, "the 17th's day runs 08:30 to 08:30");
    }

    #[test]
    fn discard_removes_only_a_young_session() {
        let (conn, tmp, uid) = env();
        let young = start_one(&conn, &tmp, uid, Some(25));
        let thread = young.conversation_id.unwrap();
        assert!(discard(&conn, uid, young.id, at("2026-09-17T09:00:30Z")).unwrap());
        assert!(open(&conn, uid).unwrap().is_none());
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM conversations WHERE id = ?1", [thread], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let waiting: i64 = conn
            .query_row("SELECT COUNT(*) FROM events WHERE status IN ('pending','snoozed')", [], |r| r.get(0))
            .unwrap();
        assert_eq!(waiting, 0, "the discarded session's checks never fire");

        let old = start_one(&conn, &tmp, uid, Some(25));
        assert!(!discard(&conn, uid, old.id, at("2026-09-17T09:05:00Z")).unwrap());
        assert_eq!(reload(&conn, uid).id, old.id);
        assert!(!discard(&conn, uid + 1, old.id, at("2026-09-17T09:00:10Z")).unwrap());
        let logged: i64 = conn
            .query_row("SELECT COUNT(*) FROM event_log WHERE kind = 'work_session_discarded'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(logged, 1);
    }

    #[test]
    fn planned_end_notifies_once_and_only_when_wanted() {
        let (conn, tmp, uid) = env();
        start_one(&conn, &tmp, uid, Some(25));
        assert!(planned_end(&conn, tmp.path(), at("2026-09-17T09:24:00Z")).unwrap().is_empty());
        let flips = planned_end(&conn, tmp.path(), at("2026-09-17T09:25:00Z")).unwrap();
        assert_eq!(flips.len(), 1);
        let msg = flips[0].message.as_ref().unwrap();
        assert_eq!(msg.title, "read the chapter");
        assert_eq!(msg.body, "Time's up.");
        assert_eq!(msg.conversation_id, reload(&conn, uid).conversation_id);
        assert!(planned_end(&conn, tmp.path(), at("2026-09-17T09:26:00Z")).unwrap().is_empty());

        let (conn, tmp, uid) = env_with("session_end_notify = false\n");
        start_one(&conn, &tmp, uid, Some(25));
        let flips = planned_end(&conn, tmp.path(), at("2026-09-17T09:25:00Z")).unwrap();
        assert_eq!(flips.len(), 1);
        assert!(flips[0].message.is_none());
        assert!(planned_end(&conn, tmp.path(), at("2026-09-17T09:26:00Z")).unwrap().is_empty());
    }

    #[test]
    fn planned_end_waits_out_a_pause() {
        let (conn, tmp, uid) = env();
        let s = start_one(&conn, &tmp, uid, Some(25));
        pause(&conn, tmp.path(), uid, s.id, at("2026-09-17T09:10:00Z")).unwrap();
        assert!(planned_end(&conn, tmp.path(), at("2026-09-17T09:30:00Z")).unwrap().is_empty());
        resume(&conn, tmp.path(), uid, s.id, at("2026-09-17T09:20:00Z")).unwrap();
        assert!(planned_end(&conn, tmp.path(), at("2026-09-17T09:34:00Z")).unwrap().is_empty());
        assert_eq!(planned_end(&conn, tmp.path(), at("2026-09-17T09:35:00Z")).unwrap().len(), 1);
    }

    #[test]
    fn work_time_never_gets_a_notice() {
        let (conn, tmp, uid) = env();
        start_one(&conn, &tmp, uid, None);
        assert!(planned_end(&conn, tmp.path(), at("2026-09-17T11:00:00Z")).unwrap().is_empty());
    }

    #[test]
    fn tick_flip_messages_follow_the_setting() {
        let (conn, tmp, uid) = env_with("pomodoro_enabled = true\nsession_end_notify = false\n");
        start_one(&conn, &tmp, uid, None);
        let flips = tick(&conn, tmp.path(), at("2026-09-17T09:25:00Z")).unwrap();
        assert_eq!(flips.len(), 1);
        assert!(flips[0].message.is_none());
        assert_eq!(reload(&conn, uid).phase, "break");
        let flips = tick(&conn, tmp.path(), at("2026-09-17T09:30:00Z")).unwrap();
        assert_eq!(flips.len(), 1);
        assert!(flips[0].message.is_none());
        assert_eq!(reload(&conn, uid).phase, "work");
    }

    #[test]
    fn times_up_stands_in_for_the_planned_end_check() {
        let (conn, tmp, uid) = env();
        start_one(&conn, &tmp, uid, Some(25));
        let prompts: Vec<String> = checks(&conn).into_iter().map(|c| c.3).collect();
        assert_eq!(prompts, ["Progress check on read the chapter."]);

        let (conn, tmp, uid) = checked_env();
        start_one(&conn, &tmp, uid, Some(25));
        let prompts: Vec<String> = checks(&conn).into_iter().map(|c| c.3).collect();
        assert_eq!(prompts.len(), 2);
        assert!(prompts[1].contains("has run its planned 25 minutes"), "{prompts:?}");
    }
}
