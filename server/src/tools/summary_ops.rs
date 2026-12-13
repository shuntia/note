use super::{ToolCtx, ToolError};
use rusqlite::Connection;
use schemars::JsonSchema;
use serde::Deserialize;

pub const MAX_SUMMARY: usize = 1200;
pub const MAX_NOTES: usize = 3;

/// `notes` is asked for every time, so the model decides on it, and taken as
/// `[]` when left out, so a summary is never lost over it.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("required" = ["summary", "notes"]))]
pub struct WriteArgs {
    pub summary: String,
    /// What to call the thread: 3 to 6 words naming its subject.
    #[serde(default)]
    pub title: Option<String>,
    /// Facts later sessions need that the conversation set: dates, schedules,
    /// how the user is, what they asked to be reminded of. At most 3; [] only
    /// when it set none.
    #[serde(default)]
    pub notes: Vec<NoteArg>,
    /// Ids of current notes this conversation showed are no longer true.
    #[serde(default)]
    pub done: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoteArg {
    /// One line that stands alone, dates written out.
    pub text: String,
    /// When it stops mattering: a date or time. Three days when left out.
    #[serde(default)]
    pub until: Option<String>,
    /// The id of the current note this one corrects.
    #[serde(default)]
    pub replaces: Option<String>,
}

/// Validates the summary and hands it back; the caller owns the conversation
/// it belongs to and stores it once the session ends.
pub fn write(
    conn: &Connection,
    ctx: &ToolCtx,
    args: &WriteArgs,
) -> Result<serde_json::Value, ToolError> {
    let summary = args.summary.trim();
    if summary.is_empty() || summary.len() > MAX_SUMMARY {
        return Err(ToolError::rejected(format!(
            "summary must be 1..={MAX_SUMMARY} bytes"
        )));
    }
    if summary.lines().any(|l| l.trim_start().starts_with('#')) {
        return Err(ToolError::rejected("summary is plain text: no markdown headers"));
    }
    let title = match args.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        None => None,
        Some(raw) => Some(crate::talk::normalize_title(raw).ok_or_else(|| {
            ToolError::rejected("title is a name of 3 to 6 words on one line, no quotes")
        })?),
    };
    if args.notes.len() > MAX_NOTES {
        return Err(ToolError::rejected(format!("at most {MAX_NOTES} notes: keep the ones later sessions need most")));
    }
    let tz = super::task_ops::user_tz(ctx);
    let mut notes = Vec::new();
    for n in &args.notes {
        let text = crate::notes::checked_title(&n.text).map_err(|e| ToolError::rejected(format!("note text: {e}")))?;
        let until = match n.until.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            None => None,
            Some(raw) => Some(super::memory_ops::note_when(raw, &tz, &tz).flatten().ok_or_else(|| {
                ToolError::rejected(format!("note until {raw:?}: give a date like 2026-12-18 or a time like 2026-12-18T15:00"))
            })?),
        };
        let replaces = match n.replaces.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
            None => None,
            Some(id) => note_id(conn, ctx, id, "replaces")?,
        };
                notes.push(serde_json::json!({ "text": text, "until": until, "replaces": replaces }));
    }
    let mut done = Vec::new();
    for id in &args.done {
        done.extend(note_id(conn, ctx, id.trim(), "done")?);
    }
    Ok(serde_json::json!({ "summary": summary, "title": title, "notes": notes, "done": done }))
}

/// A note's full id; `None` when it names no note, which is no reason to
/// refuse the summary.
fn note_id(conn: &Connection, ctx: &ToolCtx, id: &str, field: &str) -> Result<Option<String>, ToolError> {
    match crate::notes::resolve(conn, ctx.data_dir, ctx.username, id) {
        Ok(full) => Ok(Some(full)),
        Err(crate::notes::NoteError::NotFound(_)) => Ok(None),
        Err(crate::notes::NoteError::Invalid(why)) => Err(ToolError::rejected(format!("{field}: {why}"))),
        Err(crate::notes::NoteError::Other(e)) => Err(ToolError::internal(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use crate::tools::{dispatch, PreparedVectors, SessionKind, ToolCtx};

    fn env() -> (rusqlite::Connection, tempfile::TempDir) {
        let conn = crate::db::open_memory().unwrap();
        conn.execute(
            "INSERT INTO users (username, pass_hash, role) VALUES ('aki', 'x', 'member')",
            [],
        )
        .unwrap();
        (conn, tempfile::tempdir().unwrap())
    }

    fn ctx(tmp: &tempfile::TempDir) -> ToolCtx<'_> {
        ToolCtx {
            config_dir: tmp.path(),
            data_dir: tmp.path(),
            user_id: 1,
            username: "aki",
            vectors: PreparedVectors::default(),
            task_scope: None,
            inbox_source: None,
            memory_source: None,
            share: None,
            share_thread: None,
        }
    }

    #[test]
    fn a_summary_comes_back_trimmed() {
        let (conn, tmp) = env();
        let out = dispatch(
            &conn,
            &ctx(&tmp),
            SessionKind::Summarize,
            "summary_write",
            r#"{"summary":"  Aki asked about the essay.  "}"#,
        )
        .unwrap();
        assert_eq!(out["summary"], "Aki asked about the essay.");
    }

    #[test]
    fn a_title_comes_back_normalised_and_prose_is_refused() {
        let (conn, tmp) = env();
        let out = dispatch(
            &conn,
            &ctx(&tmp),
            SessionKind::Summarize,
            "summary_write",
            r#"{"summary":"Aki asked about the essay.","title":"  \"Essay due on Friday\".  "}"#,
        )
        .unwrap();
        assert_eq!(out["title"], "Essay due on Friday");

        let out = dispatch(
            &conn,
            &ctx(&tmp),
            SessionKind::Summarize,
            "summary_write",
            r#"{"summary":"Aki asked about the essay."}"#,
        )
        .unwrap();
        assert!(out["title"].is_null(), "a summary without a title is still a summary");

        let e = dispatch(
            &conn,
            &ctx(&tmp),
            SessionKind::Summarize,
            "summary_write",
            r#"{"summary":"Aki asked.","title":"Aki asked what to do about the essay that is due"}"#,
        )
        .unwrap_err();
        assert_eq!(e.kind, "rejected");
    }

    #[test]
    fn blank_over_long_and_marked_up_summaries_are_rejected() {
        let (conn, tmp) = env();
        let long = "a".repeat(super::MAX_SUMMARY + 1);
        for raw in [
            r#"{"summary":"   "}"#.to_string(),
            format!(r#"{{"summary":"{long}"}}"#),
            "{\"summary\":\"## What happened\\nAki asked.\"}".to_string(),
        ] {
            let e = dispatch(&conn, &ctx(&tmp), SessionKind::Summarize, "summary_write", &raw)
                .unwrap_err();
            assert_eq!(e.kind, "rejected", "{raw}");
        }
    }

    #[test]
    fn notes_come_back_read_and_too_many_or_unreadable_ones_are_refused() {
        let (conn, tmp) = env();
        let out = dispatch(
            &conn,
            &ctx(&tmp),
            SessionKind::Summarize,
            "summary_write",
            r#"{"summary":"Aki gave the finals dates.","notes":[{"text":"  Finals   Dec 16-18 ","until":"2026-12-18"},{"text":"Sick today"}],"done":["0123abcd"]}"#,
        )
        .unwrap();
        assert_eq!(out["notes"][0]["text"], "Finals Dec 16-18");
        assert!(out["notes"][0]["until"].as_str().unwrap().starts_with("2026-12-18"));
        assert!(out["notes"][1]["until"].is_null());
        assert_eq!(out["done"], serde_json::json!([]), "an id that names no note is dropped");

        let four = r#"{"summary":"x","notes":[{"text":"a"},{"text":"b"},{"text":"c"},{"text":"d"}]}"#;
        let bad_when = r#"{"summary":"x","notes":[{"text":"a","until":"whenever"}]}"#;
        for raw in [four, bad_when] {
            let e = dispatch(&conn, &ctx(&tmp), SessionKind::Summarize, "summary_write", raw).unwrap_err();
            assert_eq!(e.kind, "rejected", "{raw}");
        }
    }
}
