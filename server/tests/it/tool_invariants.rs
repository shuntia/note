use note_server::tools::{dispatch, PreparedVectors, SessionKind, ToolCtx};
use proptest::prelude::*;

#[derive(Debug, Clone)]
enum Op {
    TaskCreate(String),
    TaskSetState(i64, String),
    MemAdd(String, String),
    MemUpdate(usize, String),
    MemSupersede(usize, String),
    MemQuery(String),
    Slide(i64, i64),
    Snooze(i64, i64),
    Drop(i64),
    CtxAppend(String),
    CtxReplace(String, String),
    Insert(String, String),
    TaskSplit(i64),
    TaskDuration(i64, u32),
    TaskSetNow(i64, bool),
    Reshape(i64, String, String),
}

fn arb_op() -> impl Strategy<Value = Op> {
    let word = "[a-z]{1,12}";
    prop_oneof![
        word.prop_map(Op::TaskCreate),
        (1..6i64, prop_oneof![
            Just("open".to_string()), Just("done".to_string()),
            Just("dropped".to_string()), Just("bogus".to_string()),
        ]).prop_map(|(id, s)| Op::TaskSetState(id, s)),
        (word, word).prop_map(|(s, b)| Op::MemAdd(s, b)),
        (0..8usize, word).prop_map(|(i, s)| Op::MemUpdate(i, s)),
        (0..8usize, word).prop_map(|(i, s)| Op::MemSupersede(i, s)),
        word.prop_map(Op::MemQuery),
        (1..5i64, -200..200i64).prop_map(|(e, m)| Op::Slide(e, m)),
        (1..5i64, -10..100i64).prop_map(|(e, m)| Op::Snooze(e, m)),
        (1..5i64).prop_map(Op::Drop),
        word.prop_map(Op::CtxAppend),
        (word, word).prop_map(|(f, r)| Op::CtxReplace(f, r)),
        (1..6i64).prop_map(Op::TaskSplit),
        (1..6i64, prop_oneof![Just(5u32), Just(10), Just(23), Just(0)])
            .prop_map(|(id, d)| Op::TaskDuration(id, d)),
        (1..6i64, any::<bool>()).prop_map(|(id, f)| Op::TaskSetNow(id, f)),
        (1..5i64, "([01][0-9]|2[0-3]):[0-5][0-9]", "([01][0-9]|2[0-3]):[0-5][0-9]")
            .prop_map(|(e, s, t)| Op::Reshape(e, s, t)),
        (prop_oneof![Just("2026-08-31".to_string()), Just("2026-09-01".to_string())], "([01][0-9]|2[0-3]):[0-5][0-9]")
            .prop_map(|(d, t)| Op::Insert(d, t)),
    ]
}

fn apply(conn: &rusqlite::Connection, ctx: &ToolCtx, op: &Op, mem_ids: &mut Vec<String>) {
    let pick = |ids: &Vec<String>, i: usize| -> String {
        if ids.is_empty() { "00000000-0000-4000-8000-000000000000".into() }
        else { ids[i % ids.len()].clone() }
    };
    let shifted = |e: i64, m: i64| -> String {
        let wall: String = conn
            .query_row("SELECT wall_time FROM events WHERE id = ?1", [e], |r| r.get(0))
            .unwrap_or_else(|_| "12:00".into());
        let (h, mm) = wall.split_once(':').unwrap();
        let t = (h.parse::<i64>().unwrap() * 60 + mm.parse::<i64>().unwrap() + m).clamp(0, 24 * 60 - 1);
        format!("{:02}:{:02}", t / 60, t % 60)
    };
    let span = |s: &str, t: &str| -> i64 {
        let m = |w: &str| {
            let (h, mm) = w.split_once(':').unwrap();
            h.parse::<i64>().unwrap() * 60 + mm.parse::<i64>().unwrap()
        };
        m(t) - m(s)
    };
    let (name, raw) = match op {
        Op::TaskCreate(t) => ("task_save", format!(r#"{{"tasks":[{{"title":"{t}"}}]}}"#)),
        Op::TaskSetState(id, s) => ("task_save", format!(r#"{{"tasks":[{{"id":{id},"state":"{s}"}}]}}"#)),
        Op::MemAdd(s, b) => ("memory_save",
            format!(r#"{{"items":[{{"kind":"semantic","title":"{s}","body":"{b}"}}]}}"#)),
        Op::MemUpdate(i, s) => ("memory_save",
            format!(r#"{{"items":[{{"id":"{}","title":"{s}","body":"{s}"}}]}}"#, pick(mem_ids, *i))),
        Op::MemSupersede(i, s) => ("memory_save",
            format!(r#"{{"items":[{{"supersedes":"{}","title":"{s}","body":"{s}"}}]}}"#, pick(mem_ids, *i))),
        Op::MemQuery(q) => ("find", format!(r#"{{"query":"{q}","in":"memory"}}"#)),
        Op::Slide(e, m) => ("day_save", format!(r#"{{"date":"2026-08-31","items":[{{"id":"e{e}","at":"{}"}}]}}"#, shifted(*e, *m))),
        Op::Snooze(e, m) => ("day_save", format!(r#"{{"date":"2026-08-31","items":[{{"id":"e{e}","snooze_min":{m}}}]}}"#)),
        Op::Drop(e) => ("day_remove", format!(r#"{{"date":"2026-08-31","ids":["e{e}"]}}"#)),
        Op::CtxAppend(t) => ("context_edit", format!(r#"{{"append":"{t}"}}"#)),
        Op::CtxReplace(f, r) => ("context_edit", format!(r#"{{"find":"{f}","replace":"{r}"}}"#)),
        Op::TaskSplit(id) => ("task_save", format!(
            r#"{{"tasks":[{{"id":{id},"children":[{{"title":"a","minutes":5}},{{"title":"b","minutes":10}}]}}]}}"#)),
        Op::TaskDuration(id, d) => ("task_save", format!(r#"{{"tasks":[{{"id":{id},"minutes":{d}}}]}}"#)),
        Op::TaskSetNow(id, f) => ("task_save", format!(r#"{{"tasks":[{{"id":{id},"now":{f}}}]}}"#)),
        Op::Reshape(e, s, t) => ("day_save",
            format!(r#"{{"date":"2026-08-31","items":[{{"id":"e{e}","at":"{s}","minutes":{}}}]}}"#, span(s, t))),
        Op::Insert(d, t) => ("day_save",
            format!(r#"{{"date":"{d}","items":[{{"routine":"extra","at":"{t}","flexibility":"slide"}}]}}"#)),
    };
    if let Ok(out) = dispatch(conn, ctx, SessionKind::Nightly, name, &raw) {
        if name == "memory_save" {
            if let Some(id) = out["saved"][0]["id"].as_str() {
                mem_ids.push(id.to_string());
            }
        }
    }
}

fn assert_invariants(conn: &rusqlite::Connection, data_dir: &std::path::Path) {
    // 1. Every event's wall_time is well-formed and its status/flexibility valid.
    let mut stmt = conn
        .prepare("SELECT wall_time, orig_wall_time, status, flexibility, slide_window_min FROM events")
        .unwrap();
    let rows: Vec<(String, String, String, String, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let minutes = |w: &str| -> i64 {
        let (h, m) = w.split_once(':').unwrap();
        h.parse::<i64>().unwrap() * 60 + m.parse::<i64>().unwrap()
    };
    for (wall, orig, status, flex, window) in rows {
        assert!(wall.len() == 5 && minutes(&wall) < 24 * 60, "bad wall_time {wall}");
        assert!(["pending", "fired", "snoozed", "dropped", "done"].contains(&status.as_str()));
        assert!(["fixed", "slide", "drop"].contains(&flex.as_str()));
        // window bound: a never-snoozed event within a positive window stays inside it;
        // snoozed events are exempt by design, so only check non-snoozed ones.
        if window > 0 && status != "snoozed" {
            assert!(
                (minutes(&wall) - minutes(&orig)).abs() <= window,
                "event slid outside window: {orig} -> {wall} (window {window})"
            );
        }
    }

    // 2. A block keeps a well-ordered range and never regains its bell; a
    //    routine never grows one.
    let mut stmt = conn.prepare("SELECT id, wall_time, end_wall_time, alert FROM events").unwrap();
    let shapes: Vec<(i64, String, Option<String>, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    for (id, start, end, alert) in shapes {
        match end {
            Some(end) => {
                assert!(minutes(&end) > minutes(&start), "block {id} ends at or before {start}");
                assert_eq!(alert, 0, "block {id} regained its bell");
            }
            None => assert_eq!(alert, 1, "routine {id} lost its bell"),
        }
    }

    // 3. Every node sits where its parent says, at most 4 levels below its
    //    root; every duration is a whole number of 5-minute blocks, and a
    //    derived one is its live children's sum.
    let mut stmt = conn
        .prepare(
            "SELECT c.id FROM tasks c LEFT JOIN tasks p ON c.parent_id = p.id
             WHERE (p.id IS NULL AND (c.root_id != c.id OR c.depth != 0))
                OR (p.id IS NOT NULL AND (c.root_id != p.root_id OR c.depth != p.depth + 1))",
        )
        .unwrap();
    let misplaced: Vec<i64> =
        stmt.query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
    assert!(misplaced.is_empty(), "tasks out of place in their tree: {misplaced:?}");
    let mut stmt = conn
        .prepare(
            "SELECT id, duration_min, duration_source,
                    (SELECT SUM(c.duration_min) FROM tasks c WHERE c.parent_id = t.id AND c.state != 'dropped')
             FROM tasks t WHERE duration_min IS NOT NULL",
        )
        .unwrap();
    let durs: Vec<(i64, i64, String, Option<i64>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    for (id, d, source, sum) in durs {
        assert!(d > 0 && d % 5 == 0, "task {id} has an unusable duration {d}");
        match source.as_str() {
            "agent" => {}
            "derived" => assert_eq!(Some(d), sum, "task {id} is not the sum of its parts"),
            other => panic!("task {id} duration came from nowhere: {other}"),
        }
    }

    // 4. Now holds at most three live tasks, never a task with its own part.
    let live: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tasks
             WHERE user_id = 1 AND is_now = 1 AND state IN ('open','in_progress')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(live <= 3, "Now overflowed with {live} tasks");
    let kin: i64 = conn
        .query_row(
            "WITH RECURSIVE up(id, anc) AS (
                 SELECT id, parent_id FROM tasks WHERE parent_id IS NOT NULL
                 UNION ALL SELECT up.id, t.parent_id FROM up JOIN tasks t ON t.id = up.anc
                 WHERE t.parent_id IS NOT NULL)
             SELECT COUNT(*) FROM up JOIN tasks a ON a.id = up.anc JOIN tasks d ON d.id = up.id
             WHERE a.is_now = 1 AND d.is_now = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kin, 0, "a task and its part sit in Now together");

    // 5. Memory: index rows and files agree; ids unique; supersede chains resolve.
    let mut stmt = conn
        .prepare("SELECT id, archived, path FROM memory_index WHERE user='aitest'")
        .unwrap();
    let index: Vec<(String, i64, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let mut seen = std::collections::HashSet::new();
    for (id, archived, path) in &index {
        assert!(note_server::memory::valid_id(id), "index holds bad id {id}");
        assert!(seen.insert(id.clone()), "duplicate memory id {id}");
        assert!(std::path::Path::new(path).exists(), "index points at missing file {path}");
        let in_archive = path.contains("/archive/");
        assert_eq!(in_archive, *archived == 1, "archived flag disagrees with location: {path}");
    }
    for (id, _, _) in &index {
        let f = note_server::memory::read(data_dir, "aitest", id).unwrap().unwrap();
        if let Some(target) = f.supersedes {
            let t = note_server::memory::read(data_dir, "aitest", &target).unwrap()
                .unwrap_or_else(|| panic!("supersede target {target} vanished"));
            assert!(t.archived, "superseded fact {target} was not archived");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn interleaved_tool_calls_preserve_invariants(ops in proptest::collection::vec(arb_op(), 1..25)) {
        let conn = note_server::db::open_memory().unwrap();
        conn.execute(
            "INSERT INTO users (username, pass_hash, role) VALUES ('aitest', 'x', 'member')",
            [],
        )
        .unwrap();
        let tmpl = note_server::templates::Template {
            events: vec![
                note_server::templates::TemplateEvent {
                    kind: "checkin_call".into(), time: "09:00".into(),
                    days: vec!["mon".into()], flexibility: Some("slide".into()),
                    slide_window_min: Some(60), channel: "push".into(), ..Default::default()
                },
                note_server::templates::TemplateEvent {
                    kind: "nudge".into(), time: "14:00".into(),
                    days: vec!["mon".into()], flexibility: Some("drop".into()),
                    slide_window_min: Some(0), channel: "push".into(), ..Default::default()
                },
                note_server::templates::TemplateEvent {
                    kind: "meds".into(), time: "20:00".into(),
                    days: vec!["mon".into()], flexibility: Some("fixed".into()),
                    slide_window_min: Some(0), channel: "push".into(), ..Default::default()
                },
                note_server::templates::TemplateEvent {
                    kind: "Work time".into(), time: "09:30".into(),
                    days: vec!["mon".into()], entry: note_server::templates::Entry::Block,
                    end_time: Some("12:30".into()), channel: "push".into(), ..Default::default()
                },
            ],
        };
        let date: jiff::civil::Date = "2026-08-31".parse().unwrap();
        note_server::plan::generate(&conn, 1, &tmpl, date).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let ctx = ToolCtx {
            config_dir: tmp.path(), data_dir: tmp.path(),
            user_id: 1, username: "aitest", vectors: PreparedVectors::default(),
            task_scope: None,
            inbox_source: None,
            memory_source: None,
            share: None,
            share_thread: None,
        };

        let mut mem_ids = Vec::new();
        for op in &ops {
            apply(&conn, &ctx, op, &mut mem_ids);
            assert_invariants(&conn, tmp.path());
        }
    }
}
