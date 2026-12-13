use super::loose::{self, Obj};
use super::{ToolCtx, ToolError};
use crate::find::{self, Source};
use rusqlite::Connection;
use serde_json::{json, Value};

const MAX_QUERY_CHARS: usize = 300;

fn open_with(h: &find::Hit) -> String {
    match h.source {
        Source::Task => format!("task_find id {}", h.id),
        Source::Goal => format!("goal_find id {}", h.id),
        Source::Calendar => match h.date {
            Some(d) => format!("calendar_find date {d}"),
            None => "calendar_find".into(),
        },
        Source::Day => match h.date {
            Some(d) => format!("day_find date {d}"),
            None => "day_find".into(),
        },
        Source::Memory => format!("memory_find id {}", h.id),
        Source::Chat => "the conversation's summary is the snippet".into(),
    }
}

fn row(h: &find::Hit) -> Value {
    let mut v = json!({ "source": h.source.name(), "title": h.title, "open": open_with(h) });
    v["id"] = match h.id.parse::<i64>() {
        Ok(n) if h.source != Source::Memory => n.into(),
        _ => h.id.clone().into(),
    };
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

/// `find`: the user's best matches across everything Note keeps.
pub fn find(conn: &Connection, ctx: &ToolCtx, raw: &str) -> Result<Value, ToolError> {
    super::task_query::unscoped(ctx)?;
    let mut o = Obj::new(loose::args(raw)?);
    let mut warnings = Vec::new();
    let query = o
        .take(&["query", "q", "search", "text", "question", "words"])
        .and_then(|v| loose::text(&v))
        .map(|q| q.trim().to_string())
        .unwrap_or_default();
    if query.is_empty() || query.chars().count() > MAX_QUERY_CHARS {
        return Err(ToolError::invalid_args(format!("query is 1 to {MAX_QUERY_CHARS} characters: the words to look for")));
    }
    let mut sources = Vec::new();
    for v in o.take(&["in", "sources", "source", "only"]).map(loose::list).unwrap_or_default() {
        match loose::text(&v).as_deref().and_then(Source::parse) {
            Some(s) => sources.push(s),
            None => warnings.push(format!("in {v} was ignored: it is task, goal, calendar, day, memory or chat")),
        }
    }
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
    let today = crate::zone::today(ctx.config_dir, ctx.username, jiff::Timestamp::now());
    let hits = find::search(conn, ctx.user_id, ctx.username, today, &query, ctx.vectors.query.as_deref(), &sources, limit)
        .map_err(|e| ToolError::internal(e.to_string()))?;
    if hits.is_empty() {
        warnings.push(format!("nothing matched {query:?}; try other words, or the one thing you are after"));
    }
    let mut out = json!({ "total": hits.len(), "items": hits.iter().map(row).collect::<Vec<_>>() });
    if !warnings.is_empty() {
        out["warnings"] = warnings.into();
    }
    Ok(out)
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

        let cal = testkit::talk(&conn, &tmp, "calendar_find", json!({ "date": on(4) }));
        let occ = &cal["days"][0]["occurrences"][0];
        assert_eq!(occ["classes"], "P6 AP Microeconomics, P7 AP Latin", "{cal}");
    }

    #[test]
    fn a_task_search_missing_one_word_falls_back_to_the_closest() {
        let (conn, tmp) = testkit::env("America/Los_Angeles");
        testkit::talk(&conn, &tmp, "task_save", json!({ "tasks": [{ "title": "Physics springs worksheet" }, { "title": "Grocery run" }] }));
        let out = testkit::talk(&conn, &tmp, "task_find", json!({ "query": "physics spring homework" }));
        assert_eq!(out["items"][0]["title"], "Physics springs worksheet", "{out}");
        assert!(out["warnings"][0].as_str().unwrap().contains("closest"), "{out}");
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
            let tasks = testkit::talk(&conn, &tmp, "task_find", json!({ "query": q.ask }));
            let strict = if tasks["warnings"].to_string().contains("closest") { Vec::new() } else { titles(&tasks) };
            let memories = titles(&testkit::talk(&conn, &tmp, "memory_find", json!({ "query": q.ask })));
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

