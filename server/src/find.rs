//! One ranked search over everything a user keeps here: tasks, goals, the
//! calendar, the next week's day plans, memories and past conversations.
//!
//! Words are matched whole or by prefix after a light English stemming; runs of
//! kanji and katakana are matched by character pairs, so Japanese needs no
//! word splitting. A few school words carry their English or Japanese twin. A
//! hit must cover at least half of what the query asks for, weighted by how
//! rare each part is, so a search for something absent comes back empty rather
//! than padded with near misses.

use anyhow::Result;
use jiff::civil::Date;
use rusqlite::Connection;
use std::collections::{BTreeMap, HashMap, HashSet};

pub const DEFAULT_LIMIT: usize = 8;
pub const MAX_LIMIT: usize = 20;
/// The least share of a query's weight a hit must match.
const MIN_COVERAGE: f64 = 0.5;
/// A memory this close in meaning is a hit whatever its words.
const MIN_COSINE: f32 = 0.6;
const SNIPPET_CHARS: usize = 160;
const DAY_PLAN_DAYS: i64 = 7;
const NEXT_WITHIN_DAYS: i64 = 120;
const CHATS: i64 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    Task,
    Goal,
    Calendar,
    Day,
    Memory,
    Chat,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Source::Task => "task",
            Source::Goal => "goal",
            Source::Calendar => "calendar",
            Source::Day => "day",
            Source::Memory => "memory",
            Source::Chat => "chat",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_lowercase().trim_end_matches('s') {
            "task" => Source::Task,
            "goal" => Source::Goal,
            "calendar" | "class" | "event" | "schedule" => Source::Calendar,
            "day" | "plan" => Source::Day,
            "memory" | "memorie" | "fact" => Source::Memory,
            "chat" | "conversation" | "talk" => Source::Chat,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub source: Source,
    /// A number for every source but memories, whose ids are strings.
    pub id: String,
    pub title: String,
    /// When it happens or is due, in the user's own dates.
    pub when: Option<String>,
    pub state: Option<String>,
    pub snippet: String,
    pub score: f64,
    /// The date it next lands on, which breaks ties between equal hits.
    pub date: Option<Date>,
}

struct Doc {
    hit: Hit,
    title: Vec<String>,
    body: Vec<String>,
    /// Above 1 for what is still ahead, below for what is over.
    boost: f64,
    vector: Option<Vec<f32>>,
}

// ── terms ───────────────────────────────────────────────────────

fn is_kana_or_kanji(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF | 0x31F0..=0x31FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xFF66..=0xFF9F)
}

fn is_hiragana(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x309F)
}

fn stem(word: &str) -> String {
    let w = word.trim_end_matches("'s").trim_end_matches('\'');
    let n = w.chars().count();
    if n > 4 && w.ends_with("ies") {
        return format!("{}y", &w[..w.len() - 3]);
    }
    if n > 4 && ["ches", "shes", "sses", "xes"].iter().any(|s| w.ends_with(s)) {
        return w[..w.len() - 2].to_string();
    }
    if n > 3 && w.ends_with('s') && !w.ends_with("ss") && !w.ends_with("us") && !w.ends_with("is") {
        return w[..w.len() - 1].to_string();
    }
    w.to_string()
}

fn pairs(run: &[char]) -> Vec<String> {
    if run.len() == 1 {
        return vec![run[0].to_string()];
    }
    run.windows(2).map(|w| w.iter().collect()).collect()
}

/// A text's searchable terms: stemmed lower-case words, and character pairs
/// of each run of Japanese script.
pub fn terms(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut run: Vec<char> = Vec::new();
    let flush_word = |word: &mut String, out: &mut Vec<String>| {
        if !word.is_empty() {
            out.push(stem(word));
            word.clear();
        }
    };
    for c in text.chars().flat_map(char::to_lowercase) {
        if is_kana_or_kanji(c) {
            flush_word(&mut word, &mut out);
            run.push(c);
        } else {
            if !run.is_empty() {
                out.extend(pairs(&run));
                run.clear();
            }
            if c.is_alphanumeric() || (c == '\'' && !word.is_empty()) {
                word.push(c);
            } else {
                flush_word(&mut word, &mut out);
            }
        }
    }
    flush_word(&mut word, &mut out);
    if !run.is_empty() {
        out.extend(pairs(&run));
    }
    out
}

const STOP: &[&str] = &[
    "a", "about", "an", "and", "any", "anything", "are", "at", "be", "can", "could", "did", "do", "doe", "for",
    "from", "have", "how", "i", "i'm", "in", "is", "it", "know", "me", "my", "of", "on", "or", "please", "show",
    "tell", "that", "the", "there", "thi", "to", "wa", "we", "were", "what", "what'", "when", "when'", "where",
    "which", "who", "will", "with", "you", "your", "find", "look", "search", "get",
];

/// Twins across languages and a few near synonyms, matched at a discount.
const ALIKE: &[(&str, &[&str])] = &[
    ("final", &["exam", "期末"]),
    ("exam", &["test", "final", "試験"]),
    ("test", &["exam", "quiz", "テスト"]),
    ("quiz", &["test", "小テスト"]),
    ("midterm", &["exam", "中間"]),
    ("homework", &["assignment", "宿題"]),
    ("assignment", &["homework", "課題"]),
    ("deadline", &["due", "締切"]),
    ("due", &["deadline"]),
    ("class", &["period", "授業"]),
    ("period", &["class", "時限"]),
    ("essay", &["エッセイ", "小論文"]),
    ("interview", &["面接"]),
    ("schedule", &["予定"]),
    ("期末", &["final"]),
    ("試験", &["exam", "test"]),
    ("テスト", &["test", "exam"]),
    ("小テスト", &["quiz"]),
    ("中間", &["midterm"]),
    ("宿題", &["homework", "assignment"]),
    ("課題", &["assignment", "homework"]),
    ("締切", &["deadline", "due"]),
    ("締め切り", &["deadline", "due"]),
    ("授業", &["class", "period"]),
    ("時限", &["period"]),
    ("エッセイ", &["essay"]),
    ("小論文", &["essay"]),
    ("面接", &["interview"]),
    ("予定", &["schedule"]),
];
const ALIKE_WEIGHT: f64 = 0.7;
const PREFIX_WEIGHT: f64 = 0.7;
const BODY_WEIGHT: f64 = 0.6;

/// One thing the query asks for: its own terms, all of which must be found,
/// and the alternatives that stand in for it at a discount.
#[derive(Debug, Clone)]
struct Part {
    own: Vec<String>,
    alike: Vec<Vec<String>>,
    /// A Japanese run is found when most of its pairs are, not all of them.
    partial: bool,
}

fn alike_of(key: &str) -> Vec<Vec<String>> {
    ALIKE.iter().filter(|(k, _)| *k == key).flat_map(|(_, v)| v.iter()).map(|w| terms(w)).collect()
}

fn parts(query: &str) -> Vec<Part> {
    let mut out: Vec<Part> = Vec::new();
    let mut word = String::new();
    let mut run: Vec<char> = Vec::new();
    let push_word = |word: &mut String, out: &mut Vec<Part>| {
        if word.is_empty() {
            return;
        }
        let w = stem(word);
        word.clear();
        if w.chars().count() < 2 || STOP.contains(&w.as_str()) {
            return;
        }
        let alike = alike_of(&w);
        out.push(Part { own: vec![w], alike, partial: false });
    };
    // Hiragana splits a run: what is left between particles is the content.
    let push_run = |run: &mut Vec<char>, out: &mut Vec<Part>| {
        let text: String = run.iter().collect();
        run.clear();
        let mut seg: Vec<char> = Vec::new();
        let mut segs: Vec<String> = Vec::new();
        for c in text.chars() {
            if is_hiragana(c) {
                if !seg.is_empty() {
                    segs.push(seg.iter().collect());
                    seg.clear();
                }
            } else {
                seg.push(c);
            }
        }
        if !seg.is_empty() {
            segs.push(seg.iter().collect());
        }
        for (key, _) in ALIKE.iter().filter(|(k, _)| k.chars().any(is_hiragana) && text.contains(k)) {
            out.push(Part { own: terms(key), alike: alike_of(key), partial: false });
            segs.retain(|s| !key.contains(s.as_str()));
        }
        for s in segs {
            let chars: Vec<char> = s.chars().collect();
            let alike = ALIKE
                .iter()
                .filter(|(k, _)| !k.is_empty() && s.contains(k))
                .flat_map(|(_, v)| v.iter())
                .map(|w| terms(w))
                .collect();
            out.push(Part { own: pairs(&chars), alike, partial: chars.len() > 2 });
        }
    };
    for c in query.chars().flat_map(char::to_lowercase) {
        if is_kana_or_kanji(c) {
            push_word(&mut word, &mut out);
            run.push(c);
        } else {
            if !run.is_empty() {
                push_run(&mut run, &mut out);
            }
            if c.is_alphanumeric() || (c == '\'' && !word.is_empty()) {
                word.push(c);
            } else {
                push_word(&mut word, &mut out);
            }
        }
    }
    push_word(&mut word, &mut out);
    if !run.is_empty() {
        push_run(&mut run, &mut out);
    }
    out
}

/// How well a doc's terms hold one term: whole in the title, whole in the
/// body, or as the start of a longer word.
fn holds(doc: &Doc, term: &str) -> f64 {
    let whole = |list: &[String]| list.iter().any(|t| t == term);
    let prefix = |list: &[String]| term.chars().count() >= 4 && list.iter().any(|t| t.starts_with(term));
    if whole(&doc.title) {
        1.0
    } else if whole(&doc.body) {
        BODY_WEIGHT
    } else if prefix(&doc.title) {
        PREFIX_WEIGHT
    } else if prefix(&doc.body) {
        PREFIX_WEIGHT * BODY_WEIGHT
    } else {
        0.0
    }
}

/// How much of a group of terms a doc holds, 0 to 1.
fn holds_all(doc: &Doc, group: &[String], partial: bool) -> f64 {
    if group.is_empty() {
        return 0.0;
    }
    let found: Vec<f64> = group.iter().map(|t| holds(doc, t)).collect();
    let hit = found.iter().filter(|v| **v > 0.0).count();
    if hit == group.len() || (partial && hit * 3 >= group.len() * 2) {
        found.iter().sum::<f64>() / group.len() as f64
    } else {
        0.0
    }
}

// ── classes ─────────────────────────────────────────────────────

/// Which class meets in which period, read off the calendar's own entries
/// titled like `P3 · Commercial Music Production` that still run.
#[derive(Debug, Default, Clone)]
pub struct Classes(BTreeMap<u32, String>);

fn period_of(word: &str) -> Option<u32> {
    let rest = word.strip_prefix(['P', 'p'])?;
    if rest.is_empty() || rest.len() > 2 || !rest.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

impl Classes {
    pub fn of(entries: &[crate::calendar::Entry], today: Date) -> Self {
        let mut map = BTreeMap::new();
        let today = today.to_string();
        for e in entries {
            if e.days == 0 || e.until_date.as_deref().is_some_and(|u| u < today.as_str()) {
                continue;
            }
            let Some((head, name)) = e.title.split_once(" · ") else { continue };
            if let Some(p) = period_of(head.trim()) {
                let name = name.trim();
                if !name.is_empty() {
                    map.entry(p).or_insert_with(|| name.to_string());
                }
            }
        }
        Self(map)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// `P2 AP Physics C · P3 …`, for the context.
    pub fn line(&self) -> String {
        self.0.iter().map(|(p, n)| format!("P{p} {n}")).collect::<Vec<_>>().join(" · ")
    }

    /// The classes a title names only by period, as `P6 AP Microeconomics, P7
    /// AP Latin`; `None` for a class's own entry or a title naming none.
    pub fn named_in(&self, title: &str) -> Option<String> {
        if title.contains(" · ") {
            return None;
        }
        let mut seen = Vec::new();
        for w in title.split(|c: char| !c.is_alphanumeric()) {
            if let Some(p) = period_of(w) {
                if let Some(name) = self.0.get(&p) {
                    if !seen.iter().any(|(q, _)| *q == p) {
                        seen.push((p, name));
                    }
                }
            }
        }
        (!seen.is_empty()).then(|| seen.iter().map(|(p, n)| format!("P{p} {n}")).collect::<Vec<_>>().join(", "))
    }
}

// ── sources ─────────────────────────────────────────────────────

fn excerpt(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= SNIPPET_CHARS {
        return flat;
    }
    let mut s: String = flat.chars().take(SNIPPET_CHARS - 1).collect();
    s.push('…');
    s
}

fn doc(hit: Hit, title: &str, body: &str, boost: f64) -> Doc {
    Doc { title: terms(title), body: terms(body), hit, boost, vector: None }
}

fn hit(source: Source, id: impl ToString, title: &str) -> Hit {
    Hit {
        source,
        id: id.to_string(),
        title: title.to_string(),
        when: None,
        state: None,
        snippet: String::new(),
        score: 0.0,
        date: None,
    }
}

fn tasks(conn: &Connection, user_id: i64, out: &mut Vec<Doc>) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT t.id, t.title, t.description, t.notes, t.state, COALESCE(t.due_on, t.due_at),
                COALESCE(r.title, ''), r.id
         FROM tasks t LEFT JOIN tasks r ON r.id = t.root_id AND r.id != t.id
         WHERE t.user_id = ?1 AND t.state != 'dropped'",
    )?;
    let rows = stmt.query_map([user_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, String>(6)?,
        ))
    })?;
    for row in rows {
        let (id, title, description, notes, state, due, root) = row?;
        let mut h = hit(Source::Task, id, &title);
        if !root.is_empty() {
            h.title = format!("{root} › {title}");
        }
        h.when = due.map(|d| format!("due {}", d.get(..10).unwrap_or(&d)));
        h.date = h.when.as_deref().and_then(|w| w.get(4..14)).and_then(|d| d.parse().ok());
        h.snippet = excerpt(if description.is_empty() { &notes } else { &description });
        let boost = if state == "done" { 0.6 } else { 1.0 };
        h.state = Some(state);
        out.push(doc(h, &title, &format!("{root} {description} {notes}"), boost));
    }
    Ok(())
}

fn goals(conn: &Connection, user_id: i64, out: &mut Vec<Doc>) -> Result<()> {
    let mut stmt =
        conn.prepare("SELECT id, title, description, state, due_at FROM goals WHERE user_id = ?1 AND state != 'dropped'")?;
    let rows = stmt.query_map([user_id], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?))
    })?;
    for row in rows {
        let (id, title, description, state, due) = row?;
        let mut h = hit(Source::Goal, id, &title);
        h.when = due.map(|d| format!("due {}", d.get(..10).unwrap_or(&d)));
        h.snippet = excerpt(&description);
        let boost = if state == "done" { 0.6 } else { 1.0 };
        h.state = Some(state);
        out.push(doc(h, &title, &description, boost));
    }
    Ok(())
}

fn weekday(d: Date) -> &'static str {
    ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][d.weekday().to_monday_zero_offset() as usize]
}

/// The first date on or after `today` a recurring entry lands on, within a
/// few months.
fn next_date(e: &crate::calendar::Entry, today: Date) -> Option<Date> {
    let mut d = today;
    for _ in 0..NEXT_WITHIN_DAYS {
        let s = d.to_string();
        let bit = 1i64 << d.weekday().to_monday_zero_offset();
        if e.days & bit != 0
            && e.from_date.as_deref().is_none_or(|f| f <= s.as_str())
            && e.until_date.as_deref().is_none_or(|u| u >= s.as_str())
            && !e.exceptions.contains(&s)
        {
            return Some(d);
        }
        d = d.tomorrow().ok()?;
    }
    None
}

fn calendar(entries: &[crate::calendar::Entry], classes: &Classes, today: Date, out: &mut Vec<Doc>) {
    for e in entries {
        let mut h = hit(Source::Calendar, e.id, &e.title);
        let span = format!("{}-{}", e.start_time, e.end_time);
        let (date, boost) = match &e.on_date {
            Some(on) => {
                let d: Option<Date> = on.parse().ok();
                h.when = Some(match d {
                    Some(d) => format!("{} {on} {span}", weekday(d)),
                    None => format!("{on} {span}"),
                });
                (d, if d.is_some_and(|d| d < today) { 0.5 } else { 1.15 })
            }
            None => {
                let next = next_date(e, today);
                let days = e.day_names.join(",");
                h.when = Some(match next {
                    Some(n) => format!("{days} {span}, next {} {n}", weekday(n)),
                    None => format!("{days} {span}, no date ahead"),
                });
                (next, if next.is_some() { 1.0 } else { 0.4 })
            }
        };
        h.date = date;
        let named = classes.named_in(&e.title);
        if let Some(n) = &named {
            h.snippet = n.clone();
        }
        let body = format!("{} {} {}", e.kind, e.day_names.join(" "), named.unwrap_or_default());
        out.push(doc(h, &e.title, &body, boost));
    }
}

fn day_plans(conn: &Connection, user_id: i64, today: Date, out: &mut Vec<Doc>) -> Result<()> {
    let mut d = today;
    for _ in 0..DAY_PLAN_DAYS {
        for e in crate::plan::events_for(conn, user_id, d)? {
            if e.kind == "trigger" || e.status == "dropped" || e.entry.trim().is_empty() {
                continue;
            }
            let mut h = hit(Source::Day, e.id, &e.entry);
            h.when = Some(format!("{} {d} {}", weekday(d), e.wall_time));
            h.date = Some(d);
            h.state = Some(e.status.clone());
            out.push(doc(h, &e.entry, &e.kind, 0.9));
        }
        d = d.tomorrow()?;
    }
    Ok(())
}

fn memories(conn: &Connection, username: &str, out: &mut Vec<Doc>) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT f.id, i.category, f.summary, f.body, v.vector
         FROM memory_fts f
         JOIN memory_index i ON i.user = f.user AND i.id = f.id
         LEFT JOIN memory_vectors v ON v.user = f.user AND v.id = f.id
         WHERE f.user = ?1 AND i.archived = 0 AND i.category != 'note'",
    )?;
    let rows = stmt.query_map([username], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<Vec<u8>>>(4)?))
    })?;
    for row in rows {
        let (id, category, summary, body, vector) = row?;
        let mut h = hit(Source::Memory, &id, &summary);
        h.state = Some(category);
        h.snippet = excerpt(&body);
        let mut d = doc(h, &summary, &body, 1.0);
        d.vector = vector.map(|b| crate::memory::blob_to_vec(&b));
        out.push(d);
    }
    Ok(())
}

fn chats(conn: &Connection, user_id: i64, out: &mut Vec<Doc>) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT id, title, summary, substr(updated_at, 1, 10) FROM conversations
         WHERE user_id = ?1 AND summary IS NOT NULL AND summary != ''
         ORDER BY updated_at DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map((user_id, CHATS), |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
    })?;
    for row in rows {
        let (id, title, summary, day) = row?;
        let mut h = hit(Source::Chat, id, &title);
        h.when = Some(day);
        h.snippet = excerpt(&summary);
        out.push(doc(h, &title, &summary, 0.8));
    }
    Ok(())
}

// ── ranking ─────────────────────────────────────────────────────

fn idf(n: usize, df: usize) -> f64 {
    let (n, df) = (n as f64, df as f64);
    (1.0 + (n - df + 0.5) / (df + 0.5)).ln()
}

/// Ranks `docs` against `query`: each part scores its rarity times how well
/// the doc holds it, or holds a stand-in for it; a doc covering less than
/// `MIN_COVERAGE` of the query's weight is no hit, unless its meaning is
/// close to the query's.
fn rank(docs: Vec<Doc>, query: &str, query_vec: Option<&[f32]>, limit: usize) -> Vec<Hit> {
    let parts = parts(query);
    if parts.is_empty() && query_vec.is_none() {
        return Vec::new();
    }
    let mut df: HashMap<&str, usize> = HashMap::new();
    for d in &docs {
        let mut seen: HashSet<&str> = HashSet::new();
        for t in d.title.iter().chain(&d.body) {
            if seen.insert(t.as_str()) {
                *df.entry(t.as_str()).or_default() += 1;
            }
        }
    }
    let n = docs.len().max(1);
    let weight_of = |group: &[String]| -> f64 {
        if group.is_empty() {
            return 0.0;
        }
        group.iter().map(|t| idf(n, df.get(t.as_str()).copied().unwrap_or(0))).sum::<f64>() / group.len() as f64
    };
    // A word found nowhere weighs no more than the found ones, so one stray
    // word cannot sink an otherwise good match.
    let seen = |p: &Part| p.own.iter().any(|t| df.contains_key(t.as_str()));
    let found: Vec<f64> = parts.iter().filter(|p| seen(p)).map(|p| weight_of(&p.own)).collect();
    let usual = if found.is_empty() { 1.0 } else { found.iter().sum::<f64>() / found.len() as f64 };
    let weights: Vec<f64> = parts.iter().map(|p| if seen(p) { weight_of(&p.own) } else { usual }).collect();
    let total: f64 = weights.iter().sum();
    let mut hits = Vec::new();
    for d in docs {
        let mut score = 0.0;
        let mut covered = 0.0;
        for (p, w) in parts.iter().zip(&weights) {
            let own = holds_all(&d, &p.own, p.partial);
            let alike = p
                .alike
                .iter()
                .map(|g| holds_all(&d, g, false) * ALIKE_WEIGHT)
                .fold(0.0, f64::max);
            let best = own.max(alike);
            if best > 0.0 {
                score += w * best;
                covered += w;
            }
        }
        let coverage = if total > 0.0 { covered / total } else { 0.0 };
        let near = match (query_vec, &d.vector) {
            (Some(q), Some(v)) => crate::memory::cosine(q, v),
            _ => 0.0,
        };
        let lexical = coverage >= MIN_COVERAGE && score > 0.0;
        if !lexical && near < MIN_COSINE {
            continue;
        }
        let meaning = if near >= MIN_COSINE { f64::from(near) * total.max(1.0) } else { 0.0 };
        let mut h = d.hit;
        h.score = (score * coverage).max(meaning) * d.boost;
        hits.push(h);
    }
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| match (a.date, b.date) {
                (Some(x), Some(y)) => x.cmp(&y),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            })
            .then_with(|| a.id.cmp(&b.id))
    });
    hits.truncate(limit);
    hits
}

/// The user's best matches for `query` across `sources` (all when empty).
#[allow(clippy::too_many_arguments)]
pub fn search(
    conn: &Connection,
    user_id: i64,
    username: &str,
    today: Date,
    query: &str,
    query_vec: Option<&[f32]>,
    sources: &[Source],
    limit: usize,
) -> Result<Vec<Hit>> {
    let wants = |s: Source| sources.is_empty() || sources.contains(&s);
    let mut docs = Vec::new();
    if wants(Source::Task) {
        tasks(conn, user_id, &mut docs)?;
    }
    if wants(Source::Goal) {
        goals(conn, user_id, &mut docs)?;
    }
    if wants(Source::Calendar) {
        let entries = crate::calendar::list(conn, user_id)?;
        let classes = Classes::of(&entries, today);
        calendar(&entries, &classes, today, &mut docs);
    }
    if wants(Source::Day) {
        day_plans(conn, user_id, today, &mut docs)?;
    }
    if wants(Source::Memory) {
        memories(conn, username, &mut docs)?;
    }
    if wants(Source::Chat) {
        chats(conn, user_id, &mut docs)?;
    }
    Ok(rank(docs, query, query_vec, limit.clamp(1, MAX_LIMIT)))
}

/// Tasks alone, ranked, for `task_find` when no task holds every word.
pub fn tasks_ranked(conn: &Connection, user_id: i64, query: &str, limit: usize) -> Result<Vec<i64>> {
    let mut docs = Vec::new();
    tasks(conn, user_id, &mut docs)?;
    Ok(rank(docs, query, None, limit).into_iter().filter_map(|h| h.id.parse().ok()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(title: &str, body: &str) -> Doc {
        doc(hit(Source::Task, title.len(), title), title, body, 1.0)
    }

    fn titles(hits: &[Hit]) -> Vec<&str> {
        hits.iter().map(|h| h.title.as_str()).collect()
    }

    #[test]
    fn words_are_stemmed_and_japanese_is_paired() {
        assert_eq!(terms("Finals — P7, classes"), ["final", "p7", "class"]);
        assert_eq!(terms("期末試験"), ["期末", "末試", "試験"]);
        assert_eq!(terms("Latin 宿題"), ["latin", "宿題"]);
    }

    #[test]
    fn a_question_keeps_only_what_it_asks_about() {
        let p = parts("When are my finals?");
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].own, ["final"]);
        let p = parts("期末試験はいつ？");
        assert_eq!(p.len(), 1, "{p:?}");
        assert_eq!(p[0].own, ["期末", "末試", "試験"]);
    }

    #[test]
    fn nothing_relevant_comes_back_empty() {
        let docs = vec![d("Physics problem set", ""), d("Grocery run", "")];
        assert!(rank(docs, "when is the dentist", None, 8).is_empty());
    }

    #[test]
    fn half_a_query_is_the_least_a_hit_matches() {
        let docs = vec![d("AP Latin final", ""), d("Physics final", ""), d("Latin reading", "")];
        let hits = rank(docs, "latin final", None, 8);
        assert_eq!(titles(&hits)[0], "AP Latin final");
        assert_eq!(hits.len(), 3, "each matches one of two equally rare words");
    }

    #[test]
    fn twins_cross_languages() {
        let docs = vec![d("Finals — P1", ""), d("Lunch", "")];
        assert_eq!(titles(&rank(docs, "期末はいつ", None, 8)), ["Finals — P1"]);
        let docs = vec![d("数学の宿題", ""), d("Lunch", "")];
        assert_eq!(titles(&rank(docs, "math homework", None, 8)), ["数学の宿題"]);
    }

    #[test]
    fn a_prefix_finds_the_longer_word() {
        let docs = vec![d("Calculus review", ""), d("Lunch", "")];
        assert_eq!(titles(&rank(docs, "cal", None, 8)), Vec::<&str>::new(), "too short to stand for a word");
        let docs = vec![d("Calculus review", ""), d("Lunch", "")];
        assert_eq!(titles(&rank(docs, "calc", None, 8)), ["Calculus review"]);
    }

    #[test]
    fn periods_take_their_class_names() {
        let entry = |title: &str, days: i64| crate::calendar::Entry {
            id: 1,
            external_id: None,
            title: title.into(),
            kind: "fixed".into(),
            quiet: true,
            start_time: "08:30".into(),
            end_time: "10:00".into(),
            days,
            day_names: vec![],
            on_date: None,
            from_date: None,
            until_date: None,
            created_at: String::new(),
            updated_at: String::new(),
            exceptions: vec![],
        };
        let today: Date = "2026-12-12".parse().unwrap();
        let classes = Classes::of(&[entry("P6 · AP Microeconomics", 20), entry("P7 · AP Latin", 1), entry("Finals — P7", 0)], today);
        assert_eq!(classes.line(), "P6 AP Microeconomics · P7 AP Latin");
        assert_eq!(classes.named_in("Finals — P1, P6, P7").as_deref(), Some("P6 AP Microeconomics, P7 AP Latin"));
        assert_eq!(classes.named_in("P7 · AP Latin"), None);
        assert_eq!(classes.named_in("Lunch"), None);
    }
}
