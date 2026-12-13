use super::loose::{self, Obj};
use super::{SessionKind, ToolCtx, ToolError};
use crate::find::{self, Source};
use jiff::civil::Date;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

const MAX_QUERY_CHARS: usize = 300;
/// The longest range a listing spans; a day's plan is read a week at a time.
const MAX_RANGE_DAYS: i64 = 14;
const MAX_DAY_DAYS: i64 = 7;
const MAX_REFS: usize = 10;
const CHAT_MESSAGES: usize = 12;
const CHATS_LISTED: usize = 8;

/// The ref `open` takes back for a hit.
pub fn ref_of(h: &find::Hit) -> String {
    match (h.source, h.date) {
        (Source::Day, Some(d)) => format!("day:{d}"),
        (source, _) => format!("{}:{}", source.name(), h.id),
    }
}

fn row(h: &find::Hit) -> Value {
    let mut v = json!({ "ref": ref_of(h), "source": h.source.name(), "title": h.title });
    if let Some(w) = &h.when {
        v["when"] = w.clone().into();
    }
    if let Some(s) = &h.state {
        v["state"] = s.clone().into();
    }
    if !h.snippet.is_empty() {
        v[if h.source == Source::Calendar { "classes" } else { "snippet" }] = h.snippet.clone().into();
    }
    v
}

fn internal(e: impl std::fmt::Display) -> ToolError {
    ToolError::internal(e.to_string())
}

struct Range {
    from: Date,
    to: Date,
}

impl Range {
    fn days(&self) -> i64 {
        i64::from((self.to - self.from).get_days()) + 1
    }

    fn holds(&self, d: Date) -> bool {
        self.from <= d && d <= self.to
    }
}

/// `from` and `to`, either alone: one names a single day, and `to` alone runs
/// from today.
fn range(o: &mut Obj, today: Date, warnings: &mut Vec<String>) -> Option<Range> {
    let mut day = |names: &[&str]| {
        let raw = o.take(names).and_then(|v| loose::text(&v))?;
        let d = loose::day(&raw, today);
        if d.is_none() {
            warnings.push(format!("{} {raw:?} was ignored: a day is {}", names[0], loose::DAY_FORMS));
        }
        d
    };
    let on = day(&["on", "date", "day"]);
    let from = day(&["from", "after", "since", "start"]).or(on);
    let to = day(&["to", "until", "before", "end"]).or(on);
    let (from, to) = match (from, to) {
        (None, None) => return None,
        (Some(f), None) => (f, f),
        (None, Some(t)) => (today.min(t), t),
        (Some(f), Some(t)) if t < f => {
            warnings.push(format!("to {t} was before from {f}; read as {t} to {f}"));
            (t, f)
        }
        (Some(f), Some(t)) => (f, t),
    };
    let r = Range { from, to };
    if r.days() > MAX_RANGE_DAYS {
        let to = from.checked_add(jiff::Span::new().days(MAX_RANGE_DAYS - 1)).unwrap_or(to);
        warnings.push(format!("a range spans at most {MAX_RANGE_DAYS} days; read {from} to {to}"));
        return Some(Range { from, to });
    }
    Some(r)
}

fn sources_of(o: &mut Obj, warnings: &mut Vec<String>) -> Vec<Source> {
    let mut sources = Vec::new();
    for v in o.take(&["in", "sources", "source", "only", "kind"]).map(loose::list).unwrap_or_default() {
        match loose::text(&v).as_deref().and_then(Source::parse) {
            Some(s) if !sources.contains(&s) => sources.push(s),
            Some(_) => {}
            None => warnings.push(format!("in {v} was ignored: it is task, goal, calendar, day, memory or chat")),
        }
    }
    sources
}

/// `find`: with a query, the best matches across everything Note keeps; with
/// only a range or `in`, what each source holds there.
pub fn find(conn: &Connection, ctx: &ToolCtx, kind: SessionKind, raw: &str) -> Result<Value, ToolError> {
    super::task_query::unscoped(ctx)?;
    let mut o = Obj::new(loose::args(raw)?);
    let mut warnings = Vec::new();
    let query = o
        .take(&["query", "q", "search", "text", "question", "words"])
        .and_then(|v| loose::text(&v))
        .map(|q| q.trim().to_string())
        .unwrap_or_default();
    if query.chars().count() > MAX_QUERY_CHARS {
        return Err(ToolError::invalid_args(format!("query is at most {MAX_QUERY_CHARS} characters: the words to look for")));
    }
    let sources = sources_of(&mut o, &mut warnings);
    let today = crate::zone::today(ctx.config_dir, ctx.username, jiff::Timestamp::now());
    let range = range(&mut o, today, &mut warnings);
    let state = o.take(&["state", "status"]).and_then(|v| loose::text(&v));
    let limit = match o.take(&["limit", "n", "count"]).and_then(|v| loose::integer(&v)) {
        Some(n) if !(1..=find::MAX_LIMIT as i64).contains(&n) => {
            let read = n.clamp(1, find::MAX_LIMIT as i64);
            warnings.push(format!("limit {n} was read as {read}: it is 1 to {}", find::MAX_LIMIT));
            read as usize
        }
        Some(n) => n as usize,
        None => find::DEFAULT_LIMIT,
    };
    for field in o.rest() {
        warnings.push(format!("{field} was ignored: not a find field"));
    }
    let mut out = if query.is_empty() {
        if range.is_none() && sources.is_empty() {
            return Err(ToolError::invalid_args(
                "give query (the words to look for), a range (from, to, or on: a date), or in (what to list)",
            ));
        }
        list(conn, ctx, kind, &sources, range.as_ref(), state.as_deref(), limit, today, &mut warnings)?
    } else {
        if state.is_some() {
            warnings.push("state was ignored: it narrows a listing, not a search".into());
        }
        let wide = if range.is_some() { find::MAX_LIMIT } else { limit };
        let mut hits = find::search(conn, ctx.user_id, ctx.username, today, &query, ctx.vectors.query.as_deref(), &sources, wide)
            .map_err(internal)?;
        if let Some(r) = &range {
            hits.retain(|h| h.date.is_some_and(|d| r.holds(d)));
            hits.truncate(limit);
        }
        if hits.is_empty() {
            warnings.push(format!("nothing matched {query:?}; try other words, or the one thing you are after"));
        }
        json!({ "total": hits.len(), "items": hits.iter().map(row).collect::<Vec<_>>() })
    };
    if !warnings.is_empty() {
        out["warnings"] = warnings.into();
    }
    Ok(out)
}

/// Each source's own read over the range, keyed by source: tasks due in it,
/// the days themselves (calendar, placed tasks, routines, free time).
#[allow(clippy::too_many_arguments)]
fn list(
    conn: &Connection,
    ctx: &ToolCtx,
    kind: SessionKind,
    sources: &[Source],
    range: Option<&Range>,
    state: Option<&str>,
    limit: usize,
    today: Date,
    warnings: &mut Vec<String>,
) -> Result<Value, ToolError> {
    let chosen: Vec<Source> = if sources.is_empty() { vec![Source::Day, Source::Task] } else { sources.to_vec() };
    let mut out = json!({});
    let take = |v: Value, warnings: &mut Vec<String>| -> Value {
        let mut v = v;
        if let Some(w) = v.as_object_mut().and_then(|m| m.remove("warnings")) {
            warnings.extend(w.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)));
        }
        v
    };
    for source in chosen {
        let read = match source {
            Source::Task => {
                let mut a = json!({ "limit": limit });
                if let Some(s) = state {
                    a["state"] = s.into();
                }
                if let Some(r) = range {
                    a["due_after"] = r.from.to_string().into();
                    a["due_before"] = r.to.tomorrow().map_err(internal)?.to_string().into();
                }
                super::task_query::find(conn, ctx, &a.to_string())?
            }
            Source::Goal => {
                let mut a = json!({});
                if let Some(s) = state {
                    a["state"] = s.into();
                }
                let mut v = super::goal_ops::find(conn, ctx, &a.to_string())?;
                if let (Some(r), Some(items)) = (range, v["items"].as_array_mut()) {
                    items.retain(|g| {
                        g["due"].as_str().and_then(|d| d.get(..10)?.parse().ok()).is_some_and(|d| r.holds(d))
                    });
                }
                v
            }
            Source::Calendar => {
                let (from, days) = range.map_or((today, 1), |r| (r.from, r.days()));
                super::calendar_ops::find(conn, ctx, &json!({ "date": from.to_string(), "days": days }).to_string())?
            }
            Source::Day => {
                let (from, days) = range.map_or((today, 1), |r| (r.from, r.days()));
                if days > MAX_DAY_DAYS {
                    warnings.push(format!("day plans are listed {MAX_DAY_DAYS} days at a time; the calendar covers the rest"));
                    let rest = from.checked_add(jiff::Span::new().days(MAX_DAY_DAYS)).map_err(internal)?;
                    out["calendar"] = take(
                        super::calendar_ops::find(conn, ctx, &json!({ "date": rest.to_string(), "days": days - MAX_DAY_DAYS }).to_string())?,
                        warnings,
                    );
                }
                super::day_ops::find(conn, ctx, kind, &json!({ "date": from.to_string(), "days": days.min(MAX_DAY_DAYS) }).to_string())?
            }
            Source::Memory => super::memory_ops::find(conn, ctx, &json!({ "limit": limit }).to_string())?,
            Source::Chat => chats(conn, ctx.user_id, range)?,
        };
        let mut read = take(read, warnings);
        if matches!(source, Source::Task | Source::Goal | Source::Memory) {
            for item in read["items"].as_array_mut().into_iter().flatten() {
                let id = match &item["id"] {
                    Value::Number(n) => n.to_string(),
                    Value::String(s) => s.clone(),
                    _ => continue,
                };
                item["ref"] = format!("{}:{id}", source.name()).into();
            }
        }
        out[source.name()] = read;
    }
    Ok(out)
}

fn chats(conn: &Connection, user_id: i64, range: Option<&Range>) -> Result<Value, ToolError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, title, summary, updated_at FROM conversations
             WHERE user_id = ?1 AND summary IS NOT NULL ORDER BY updated_at DESC LIMIT 64",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map([user_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))
        .map_err(internal)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(internal)?;
    let items: Vec<Value> = rows
        .into_iter()
        .filter(|(_, _, _, at)| range.is_none_or(|r| at.get(..10).and_then(|d| d.parse().ok()).is_some_and(|d| r.holds(d))))
        .take(CHATS_LISTED)
        .map(|(id, title, summary, at)| json!({ "ref": format!("chat:{id}"), "title": title, "when": at.get(..10), "summary": summary }))
        .collect();
    Ok(json!({ "total": items.len(), "items": items }))
}

/// `open`: one or more refs read in full.
pub fn open(conn: &Connection, ctx: &ToolCtx, kind: SessionKind, raw: &str) -> Result<Value, ToolError> {
    let mut o = Obj::new(loose::args(raw)?);
    let mut warnings = Vec::new();
    let refs: Vec<String> = o
        .take(&["ref", "refs", "id", "ids", "item", "items"])
        .map(loose::list)
        .unwrap_or_default()
        .iter()
        .filter_map(|v| loose::text(v).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()))
        .collect();
    for field in o.rest() {
        warnings.push(format!("{field} was ignored: not an open field"));
    }
    if refs.is_empty() {
        return Err(ToolError::invalid_args("ref is what find gave, like task:12, goal:3, calendar:45, day:2026-12-17, memory:<id> or chat:8"));
    }
    if refs.len() > MAX_REFS {
        return Err(ToolError::invalid_args(format!("at most {MAX_REFS} refs at once")));
    }
    let mut items = Vec::new();
    for r in &refs {
        match read(conn, ctx, kind, r) {
            Ok(mut v) => {
                if let Some(w) = v.as_object_mut().and_then(|m| m.remove("warnings")) {
                    warnings.extend(w.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(|s| format!("{r}: {s}"))));
                }
                items.push(json!({ "ref": r, "item": v }));
            }
            Err(e) if refs.len() == 1 => return Err(e),
            Err(e) => warnings.push(format!("{r}: {}", e.message)),
        }
    }
    let mut out = json!({ "items": items });
    if !warnings.is_empty() {
        out["warnings"] = warnings.into();
    }
    Ok(out)
}

/// An engine reading a missing id answers with no items and a warning; open
/// refuses it instead.
fn read(conn: &Connection, ctx: &ToolCtx, kind: SessionKind, r: &str) -> Result<Value, ToolError> {
    let v = read_one(conn, ctx, kind, r)?;
    if v.get("items").and_then(Value::as_array).is_some_and(Vec::is_empty) {
        let why = v["warnings"][0].as_str().map_or_else(|| format!("nothing at {r}"), str::to_string);
        return Err(ToolError::not_found(why));
    }
    Ok(v)
}

fn read_one(conn: &Connection, ctx: &ToolCtx, kind: SessionKind, r: &str) -> Result<Value, ToolError> {
    let (head, rest) = r.split_once(':').map_or_else(|| bare(r), |(h, t)| (h.trim().to_lowercase(), t.trim().to_string()));
    let id = || rest.trim_start_matches(['t', 'g', 'c', '#']).parse::<i64>().map_err(|_| ToolError::invalid_args(format!("{r}: {head} takes a number")));
    match Source::parse(&head) {
        Some(Source::Task) => super::task_query::find(conn, ctx, &json!({ "id": id()? }).to_string()),
        Some(Source::Goal) => super::goal_ops::find(conn, ctx, &json!({ "id": id()? }).to_string()),
        Some(Source::Calendar) => calendar_entry(conn, ctx, id()?),
        Some(Source::Day) => super::day_ops::find(conn, ctx, kind, &json!({ "date": rest }).to_string()),
        Some(Source::Memory) => super::memory_ops::find(conn, ctx, &json!({ "id": rest }).to_string()),
        Some(Source::Chat) => chat(conn, ctx.user_id, id()?),
        None => Err(ToolError::invalid_args(format!("{r}: a ref starts with task, goal, calendar, day, memory or chat"))),
    }
}

/// A ref given as the ids the other tools print: t12, g3, c45, a date.
fn bare(r: &str) -> (String, String) {
    let lead = r.chars().next().unwrap_or(' ');
    let digits = r.len() > 1 && r[1..].chars().all(|c| c.is_ascii_digit());
    match lead {
        't' if digits => ("task".into(), r[1..].into()),
        'g' if digits => ("goal".into(), r[1..].into()),
        'c' if digits => ("calendar".into(), r[1..].into()),
        _ if r.parse::<Date>().is_ok() => ("day".into(), r.into()),
        _ => (String::new(), r.into()),
    }
}

fn calendar_entry(conn: &Connection, ctx: &ToolCtx, id: i64) -> Result<Value, ToolError> {
    super::task_query::unscoped(ctx)?;
    let e = crate::calendar::get(conn, ctx.user_id, id).map_err(internal)?.ok_or_else(|| ToolError::not_found(format!("no calendar entry {id}")))?;
    let today = crate::zone::today(ctx.config_dir, ctx.username, jiff::Timestamp::now());
    let entries = crate::calendar::list(conn, ctx.user_id).map_err(internal)?;
    let classes = find::Classes::of(&entries, today);
    let mut v = serde_json::to_value(&e).map_err(internal)?;
    if let Some(n) = classes.named_in(&e.title) {
        v["classes"] = n.into();
    }
    Ok(v)
}

fn chat(conn: &Connection, user_id: i64, id: i64) -> Result<Value, ToolError> {
    let head: Option<(String, Option<String>)> = conn
        .query_row("SELECT title, summary FROM conversations WHERE id = ?1 AND user_id = ?2", (id, user_id), |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
        .map_err(internal)?;
    let (title, summary) = head.ok_or_else(|| ToolError::not_found(format!("no chat {id}")))?;
    let mut stmt = conn
        .prepare("SELECT role, content, created_at FROM talk_messages WHERE conversation_id = ?1 AND role IN ('user', 'assistant') ORDER BY id DESC LIMIT ?2")
        .map_err(internal)?;
    let mut last: Vec<Value> = stmt
        .query_map((id, CHAT_MESSAGES as i64), |r| Ok(json!({ "role": r.get::<_, String>(0)?, "text": r.get::<_, String>(1)?, "at": r.get::<_, String>(2)? })))
        .map_err(internal)?
        .collect::<rusqlite::Result<_>>()
        .map_err(internal)?;
    last.reverse();
    Ok(json!({ "title": title, "summary": summary, "last_messages": last }))
}

#[cfg(test)]
mod tests {
    use super::super::testkit;
    use serde_json::json;

    fn entry(conn: &rusqlite::Connection, tmp: &tempfile::TempDir, fields: serde_json::Value) {
        testkit::talk(conn, tmp, "calendar_save", json!({ "items": [fields] }));
    }

    #[test]
    fn a_final_is_found_by_its_class_and_absent_things_by_nothing() {
        let (conn, tmp) = testkit::env("America/Los_Angeles");
        let today = crate::zone::today(tmp.path(), "aki", jiff::Timestamp::now());
        let on = |n: i64| today.checked_add(jiff::Span::new().days(n)).unwrap().to_string();
        entry(&conn, &tmp, json!({ "title": "P7 · AP Latin", "kind": "fixed", "start": "14:09", "end": "15:39", "days": ["tue", "thu"] }));
        entry(&conn, &tmp, json!({ "title": "P6 · AP Microeconomics", "kind": "fixed", "start": "13:32", "end": "15:02", "days": ["wed"] }));
        entry(&conn, &tmp, json!({ "title": "Finals — P6, P7", "kind": "note", "start": "08:30", "end": "15:37", "on": on(4) }));
        entry(&conn, &tmp, json!({ "title": "Finals — P2", "kind": "note", "start": "08:30", "end": "12:50", "on": on(5) }));
        testkit::talk(&conn, &tmp, "task_save", json!({ "tasks": [{ "title": "Latin vocab review" }] }));

        let out = testkit::talk(&conn, &tmp, "find", json!({ "query": "when's my Latin final?" }));
        let first = &out["items"][0];
        assert_eq!(first["title"], "Finals — P6, P7", "{out}");
        assert_eq!(first["classes"], "P6 AP Microeconomics, P7 AP Latin", "{out}");
        assert!(first["when"].as_str().unwrap().contains(&on(4)), "{out}");

        let out = testkit::talk(&conn, &tmp, "find", json!({ "query": "finals" }));
        let titles: Vec<&str> = out["items"].as_array().unwrap().iter().filter_map(|i| i["title"].as_str()).collect();
        assert_eq!(titles, ["Finals — P6, P7", "Finals — P2"], "the sooner first: {out}");

        let out = testkit::talk(&conn, &tmp, "find", json!({ "query": "期末はいつ" }));
        assert_eq!(out["total"], 2, "{out}");

        let out = testkit::talk(&conn, &tmp, "find", json!({ "query": "dentist appointment" }));
        assert_eq!(out["total"], 0, "{out}");
        assert!(out["warnings"][0].as_str().unwrap().starts_with("nothing matched"), "{out}");

        let cal = testkit::read(&conn, &tmp, "calendar_find", json!({ "date": on(4) }));
        let occ = &cal["days"][0]["occurrences"][0];
        assert_eq!(occ["classes"], "P6 AP Microeconomics, P7 AP Latin", "{cal}");
    }

    #[test]
    fn a_task_search_missing_one_word_falls_back_to_the_closest() {
        let (conn, tmp) = testkit::env("America/Los_Angeles");
        testkit::talk(&conn, &tmp, "task_save", json!({ "tasks": [{ "title": "Physics springs worksheet" }, { "title": "Grocery run" }] }));
        let out = testkit::read(&conn, &tmp, "task_find", json!({ "query": "physics spring homework" }));
        assert_eq!(out["items"][0]["title"], "Physics springs worksheet", "{out}");
        assert!(out["warnings"][0].as_str().unwrap().contains("closest"), "{out}");
    }

    #[test]
    fn a_range_lists_days_and_tasks_due_and_in_narrows_it() {
        let (conn, tmp) = testkit::env(&testkit::noon_zone());
        let today = crate::zone::today(tmp.path(), "aki", jiff::Timestamp::now());
        let on = |n: i64| today.checked_add(jiff::Span::new().days(n)).unwrap().to_string();
        testkit::talk(&conn, &tmp, "task_save", json!({ "tasks": [
            { "title": "Essay draft", "due": on(2) },
            { "title": "Lab report", "due": on(20) },
        ] }));
        entry(&conn, &tmp, json!({ "title": "Dentist", "kind": "fixed", "start": "09:00", "end": "10:00", "on": on(1) }));

        let out = testkit::talk(&conn, &tmp, "find", json!({ "from": on(0), "to": on(3) }));
        let tasks: Vec<&str> = out["task"]["items"].as_array().unwrap().iter().filter_map(|t| t["title"].as_str()).collect();
        assert_eq!(tasks, ["Essay draft"], "{out}");
        assert!(out["task"]["items"][0]["ref"].as_str().unwrap().starts_with("task:"), "{out}");
        assert_eq!(out["day"]["days"].as_array().unwrap().len(), 4, "{out}");
        assert!(out["day"].to_string().contains("Dentist"), "{out}");

        let out = testkit::talk(&conn, &tmp, "find", json!({ "in": "task" }));
        assert_eq!(out["task"]["total"], 2, "{out}");
        assert!(out.get("day").is_none(), "{out}");

        let out = testkit::talk(&conn, &tmp, "find", json!({ "from": on(0), "to": on(10) }));
        assert!(out.get("calendar").is_some(), "past a week the calendar covers the rest: {out}");
        assert!(out["warnings"].to_string().contains("7 days"), "{out}");

        let err = testkit::call(&conn, &tmp, crate::tools::SessionKind::Talk, "find", "{}").unwrap_err();
        assert!(err.message.contains("query"), "{}", err.message);
    }

    #[test]
    fn open_reads_every_kind_of_ref_and_bare_ids() {
        let (conn, tmp) = testkit::env(&testkit::noon_zone());
        let today = crate::zone::today(tmp.path(), "aki", jiff::Timestamp::now()).to_string();
        let task = testkit::saved(&testkit::talk(&conn, &tmp, "task_save", json!({ "tasks": [{ "title": "Essay", "children": [{ "title": "Outline" }] }] })), "0");
        testkit::talk(&conn, &tmp, "goal_save", json!({ "goals": [{ "title": "Pass finals" }] }));
        entry(&conn, &tmp, json!({ "title": "Finals — P2", "kind": "note", "start": "08:30", "end": "12:50", "on": today }));
        testkit::talk(&conn, &tmp, "memory_save", json!({ "memories": [{ "summary": "Prefers mornings", "body": "Studies best before noon." }] }));

        let hit = testkit::talk(&conn, &tmp, "find", json!({ "query": "finals P2", "in": "calendar" }));
        let cal = hit["items"][0]["ref"].as_str().unwrap().to_string();
        let mem = testkit::talk(&conn, &tmp, "find", json!({ "in": "memory" }));
        let mem = mem["memory"]["items"][0]["ref"].as_str().unwrap().to_string();

        let refs = [format!("task:{task}"), "goal:1".into(), cal, format!("day:{today}"), mem];
        let out = testkit::talk(&conn, &tmp, "open", json!({ "ref": refs }));
        assert_eq!(out["items"].as_array().unwrap().len(), 5, "{out}");
        assert!(out["items"][0]["item"].to_string().contains("Outline"), "a task opens with its subtree: {out}");
        assert!(out["items"][1]["item"].to_string().contains("Pass finals"), "{out}");
        assert!(out["items"][2]["item"].to_string().contains("Finals — P2"), "{out}");
        assert!(out["items"][4]["item"].to_string().contains("before noon"), "{out}");
        assert!(out.get("warnings").is_none(), "{out}");

        let out = testkit::talk(&conn, &tmp, "open", json!({ "ref": format!("t{task}") }));
        assert!(out["items"][0]["item"].to_string().contains("Essay"), "{out}");

        let out = testkit::talk(&conn, &tmp, "open", json!({ "ref": [format!("task:{task}"), "task:999"] }));
        assert_eq!(out["items"].as_array().unwrap().len(), 1, "{out}");
        assert!(out["warnings"][0].as_str().unwrap().starts_with("task:999"), "{out}");

        let err = testkit::call(&conn, &tmp, crate::tools::SessionKind::Talk, "open", r#"{"ref":"task:999"}"#).unwrap_err();
        assert!(err.message.contains("999"), "{}", err.message);
        for missing in ["goal:999", "memory:nope", "chat:999", "calendar:999"] {
            let err = testkit::call(&conn, &tmp, crate::tools::SessionKind::Talk, "open", &json!({ "ref": missing }).to_string());
            assert!(err.is_err(), "{missing}: {err:?}");
        }
        let err = testkit::call(&conn, &tmp, crate::tools::SessionKind::Talk, "open", r#"{"ref":"widget:1"}"#).unwrap_err();
        assert!(err.message.contains("starts with"), "{}", err.message);
    }

    #[derive(serde::Deserialize)]
    struct Bench {
        calendar: Vec<toml::Value>,
        tasks: Vec<toml::Value>,
        goals: Vec<toml::Value>,
        memories: Vec<toml::Value>,
        chats: Vec<toml::Value>,
        question: Vec<Question>,
    }

    #[derive(serde::Deserialize)]
    struct Question {
        ask: String,
        #[serde(default)]
        want: Vec<String>,
        #[serde(default)]
        all: bool,
    }

    #[derive(Default)]
    struct Score {
        answered: usize,
        complete: usize,
        rr: f64,
        quiet: usize,
    }

    fn json_of(v: &toml::Value) -> serde_json::Value {
        serde_json::to_value(v).unwrap()
    }

    fn titles(out: &serde_json::Value) -> Vec<String> {
        out["items"].as_array().into_iter().flatten().filter_map(|i| i["title"].as_str().map(str::to_string)).collect()
    }

    fn score(s: &mut Score, q: &Question, lists: &[Vec<String>]) {
        if q.want.is_empty() {
            if lists.iter().all(Vec::is_empty) {
                s.quiet += 1;
            }
            return;
        }
        let rank = |t: &String| lists.iter().filter_map(|l| l.iter().take(5).position(|x| x == t)).min();
        let ranks: Vec<Option<usize>> = q.want.iter().map(rank).collect();
        if let Some(best) = ranks.iter().flatten().min() {
            s.answered += 1;
            s.rr += 1.0 / (*best as f64 + 1.0);
        }
        if q.all && ranks.iter().all(Option::is_some) {
            s.complete += 1;
        }
    }

    /// The old tools a text query could reach (task_find's every-word match and
    /// memory_find) against `find`, over `eval/cases/retrieval.toml`.
    #[test]
    fn retrieval_benchmark() {
        let raw = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../eval/cases/retrieval.toml")).unwrap();
        let bench: Bench = toml::from_str(&raw).unwrap();
        let (conn, tmp) = testkit::env("America/Los_Angeles");
        let today = crate::zone::today(tmp.path(), "aki", jiff::Timestamp::now());
        for c in &bench.calendar {
            let mut v = json_of(c);
            if let Some(n) = v["on"].as_i64() {
                v["on"] = today.checked_add(jiff::Span::new().days(n)).unwrap().to_string().into();
            }
            entry(&conn, &tmp, v);
        }
        testkit::talk(&conn, &tmp, "task_save", json!({ "tasks": bench.tasks.iter().map(json_of).collect::<Vec<_>>() }));
        testkit::talk(&conn, &tmp, "goal_save", json!({ "goals": bench.goals.iter().map(json_of).collect::<Vec<_>>() }));
        testkit::talk(&conn, &tmp, "memory_save", json!({ "items": bench.memories.iter().map(json_of).collect::<Vec<_>>() }));
        for c in &bench.chats {
            conn.execute(
                "INSERT INTO conversations (user_id, title, created_at, updated_at, summary) VALUES (1, ?1, 'x', 'x', ?2)",
                (c["title"].as_str().unwrap(), c["summary"].as_str().unwrap()),
            )
            .unwrap();
        }

        let (mut before, mut after) = (Score::default(), Score::default());
        let mut misses = Vec::new();
        for q in &bench.question {
            let tasks = testkit::read(&conn, &tmp, "task_find", json!({ "query": q.ask }));
            let strict = if tasks["warnings"].to_string().contains("closest") { Vec::new() } else { titles(&tasks) };
            let memories = titles(&testkit::read(&conn, &tmp, "memory_find", json!({ "query": q.ask })));
            score(&mut before, q, &[strict, memories]);
            let found = titles(&testkit::talk(&conn, &tmp, "find", json!({ "query": q.ask })));
            let was = (after.answered, after.quiet);
            score(&mut after, q, std::slice::from_ref(&found));
            if (after.answered, after.quiet) == was {
                misses.push(format!("{:?} -> {found:?}", q.ask));
            }
        }
        let asked = bench.question.iter().filter(|q| !q.want.is_empty()).count();
        let whole = bench.question.iter().filter(|q| q.all).count();
        let absent = bench.question.len() - asked;
        let line = |name: &str, s: &Score| {
            format!(
                "{name:<7} answered {}/{asked} · all found {}/{whole} · MRR {:.2} · empty when absent {}/{absent}",
                s.answered,
                s.complete,
                s.rr / asked as f64,
                s.quiet
            )
        };
        println!("{}\n{}", line("before", &before), line("after", &after));
        for m in &misses {
            println!("miss: {m}");
        }
        assert!(after.answered > before.answered && after.answered + 1 >= asked, "{misses:?}");
        assert_eq!(after.quiet, absent, "{misses:?}");
    }
}

