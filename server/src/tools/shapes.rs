//! The input schemas of the `_find`, `_save` and `_remove` tools, written out
//! by hand: canonical names, plain types, and only what a model needs.

use serde_json::{json, Value};

const DAY: &str = "YYYY-MM-DD, M/D, today, tomorrow or a weekday.";
const DUE: &str = "A day (YYYY-MM-DD, M/D, friday) or a moment (YYYY-MM-DDTHH:MM, HH:MM); \"\" clears it.";

/// An id, or the exact title the forgiving reader resolves.
fn id_or_title() -> Value {
    json!(["integer", "string"])
}

fn ids(what: Option<&str>) -> Value {
    let mut v = json!({ "type": "array", "items": { "type": id_or_title() } });
    if let Some(what) = what {
        v["description"] = what.into();
    }
    v
}

fn node() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": id_or_title(), "description": "Updates this task; an exact title also works." },
            "parent": { "type": id_or_title(), "description": "Attach or move under this task; 0 makes it top-level." },
            "before": { "type": id_or_title(), "description": "The sibling it goes before." },
            "title": { "type": "string" },
            "description": { "type": "string" },
            "notes": { "type": "string" },
            "minutes": { "type": "integer", "description": "Its size; \"1h30\" works too." },
            "due": { "type": "string", "description": DUE },
            "progress": { "type": "integer", "description": "0-100." },
            "state": { "type": "string", "enum": ["open", "in_progress", "done", "dropped"] },
            "urgency": { "type": "string", "enum": ["low", "normal", "high"] },
            "notify": { "type": "string", "enum": ["none", "chat", "notify"], "description": "How its block announces itself." },
            "now": { "type": "boolean", "description": "In Now, at most 3." },
            "category": { "type": "string", "description": "Top-level only: a course, project or area of life." },
            "goal_id": { "type": "integer", "description": "Top-level only." },
            "url": { "type": "string" },
            "new": { "type": "boolean", "description": "Create it even if an open sibling has this title." },
            "children": { "type": "array", "items": { "type": ["object", "string"] }, "description": "Tasks of this same shape, or titles." },
            "done": { "type": "array", "items": { "type": "string" }, "description": "Titles of parts already finished." }
        }
    })
}

pub fn find() -> Value {
    json!({
        "type": "object",
        "properties": {
            "query": { "type": "string", "description": "Words to search for; leave out to list a span or a source." },
            "from": { "type": "string", "description": DAY },
            "to": { "type": "string", "description": "Last day, inclusive; up to 14 days." },
            "on": { "type": "string", "description": "One day: from and to at once." },
            "in": {
                "type": ["string", "array"],
                "items": { "type": "string", "enum": ["task", "goal", "calendar", "day", "memory", "chat"] }
            },
            "state": { "type": "string", "description": "Listing tasks or goals: open (default), done, dropped or any." },
            "limit": { "type": "integer", "description": "1-20; default 8." }
        }
    })
}

pub fn open() -> Value {
    json!({
        "type": "object",
        "properties": {
            "ref": { "type": ["string", "array"], "items": { "type": "string" }, "description": "Up to 10." }
        },
        "required": ["ref"]
    })
}

pub fn task_find() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": ["integer", "string", "array"], "items": { "type": id_or_title() }, "description": "A list works too." },
            "query": { "type": "string", "description": "All words must match." },
            "state": { "type": "string", "enum": ["open", "in_progress", "done", "dropped", "any"], "description": "Default: open and in_progress." },
            "now": { "type": "boolean" },
            "category": { "type": "string" },
            "goal_id": { "type": "integer" },
            "due": { "type": "string", "description": DAY },
            "due_before": { "type": "string", "description": "Due before this day." },
            "due_after": { "type": "string", "description": "Due on or after this day." },
            "overdue": { "type": "boolean" },
            "urgency": { "type": "string", "enum": ["low", "normal", "high"] },
            "sort": { "type": "string", "enum": ["added", "due", "urgency"] },
            "depth": { "type": "integer", "description": "Levels of children shown, 0-4; default 1." },
            "limit": { "type": "integer", "description": "1-200; default 50." }
        }
    })
}

pub fn task_save() -> Value {
    json!({
        "type": "object",
        "properties": { "tasks": { "type": "array", "items": node() } },
        "required": ["tasks"]
    })
}

pub fn task_remove() -> Value {
    json!({
        "type": "object",
        "properties": {
            "ids": ids(Some("Each goes with its subtree.")),
            "all": { "type": "boolean", "description": "Needed when more than 20 tasks would go." }
        },
        "required": ["ids"]
    })
}

pub fn goal_find() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "integer" },
            "state": { "type": "string", "enum": ["open", "done", "dropped", "any"], "description": "Default: open." }
        }
    })
}

pub fn goal_save() -> Value {
    json!({
        "type": "object",
        "properties": {
            "goals": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": id_or_title(), "description": "Updates this goal; an exact title also works." },
                        "title": { "type": "string" },
                        "description": { "type": "string" },
                        "due": { "type": "string", "description": DUE },
                        "state": { "type": "string", "enum": ["open", "done", "dropped"] },
                        "tasks": { "type": "array", "items": { "type": ["object", "string"] }, "description": "task_save nodes under this goal." }
                    }
                }
            }
        },
        "required": ["goals"]
    })
}

pub fn goal_remove() -> Value {
    json!({ "type": "object", "properties": { "ids": ids(None) }, "required": ["ids"] })
}

pub fn calendar_find() -> Value {
    json!({
        "type": "object",
        "properties": {
            "date": { "type": "string", "description": "First day to show; default today." },
            "days": { "type": "integer", "description": "How many days, 1-14; default 1." }
        }
    })
}

pub fn calendar_save() -> Value {
    json!({
        "type": "object",
        "properties": {
            "entries": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": id_or_title(), "description": "Changes this entry." },
                        "title": { "type": "string" },
                        "kind": { "type": "string", "enum": ["fixed", "busy", "note", "free"] },
                        "start": { "type": "string", "description": "HH:MM." },
                        "end": { "type": "string", "description": "HH:MM." },
                        "days": { "type": "array", "items": { "type": "string", "enum": ["mon", "tue", "wed", "thu", "fri", "sat", "sun"] } },
                        "on": { "type": "string", "description": "The one day of a one-off." },
                        "from": { "type": "string", "description": "First day it holds." },
                        "until": { "type": "string", "description": "Last day it holds." },
                        "quiet": { "type": "boolean", "description": "Hold deliveries until it ends; default true, never for note or free." },
                        "tz": { "type": "string", "description": "IANA zone of a one-off's day and times." },
                        "skip": { "type": "array", "items": { "type": "string" }, "description": "Days it does not happen." },
                        "unskip": { "type": "array", "items": { "type": "string" }, "description": "Skipped days to restore." },
                        "new": { "type": "boolean", "description": "Add it even if one of this title overlaps." }
                    }
                }
            }
        },
        "required": ["entries"]
    })
}

pub fn calendar_remove() -> Value {
    json!({ "type": "object", "properties": { "ids": ids(None) }, "required": ["ids"] })
}

pub fn day_find() -> Value {
    json!({
        "type": "object",
        "properties": {
            "date": { "type": "string", "description": DAY },
            "days": { "type": "integer", "description": "How many days, 1-7; default 1." }
        }
    })
}

pub fn day_save() -> Value {
    json!({
        "type": "object",
        "properties": {
            "date": { "type": "string", "description": "Default today; in the nightly run, the day it plans." },
            "items": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "As find lists a day (t412, e88)." },
                        "task": { "type": id_or_title() },
                        "at": { "type": "string", "description": "HH:MM or 9am; \"\" untimes a task." },
                        "minutes": { "type": "integer", "description": "A block's length; default the task's size." },
                        "before": { "type": id_or_title(), "description": "The item it goes before; \"end\" puts it last." },
                        "routine": { "type": "string", "description": "Add a routine of this name at at." },
                        "flexibility": { "type": "string", "enum": ["fixed", "slide", "drop"], "description": "A new routine's; default slide." },
                        "snooze_min": { "type": "integer", "description": "Hold back a routine's delivery this long." }
                    }
                }
            },
            "replace": { "type": "boolean", "description": "The task items given become the day's whole task list, in order." },
            "carry": { "type": "boolean", "description": "Move what is left of the day to the next." },
            "tz": { "type": "string", "description": "IANA zone of the times, when not the user's." }
        }
    })
}

pub fn day_remove() -> Value {
    json!({
        "type": "object",
        "properties": {
            "date": { "type": "string", "description": DAY },
            "ids": ids(Some("t412, e88, or a task's exact title."))
        },
        "required": ["ids"]
    })
}

pub fn wake_find() -> Value {
    json!({ "type": "object", "properties": {} })
}

pub fn wake_save() -> Value {
    json!({
        "type": "object",
        "properties": {
            "at": { "type": "string", "description": "HH:MM, 9am or +20min." },
            "date": { "type": "string" },
            "note": { "type": "string", "description": "What to check then." },
            "id": { "type": "string", "description": "Rewords or moves this one." },
            "ring": { "type": "boolean", "description": "Call the user." },
            "cancel_on": { "type": "string", "enum": ["reply", "task", "event"] },
            "task": { "type": id_or_title() },
            "event": { "type": "string" },
            "session_check": { "type": "boolean" },
            "thread": { "type": "integer" },
            "tz": { "type": "string" },
            "extra_wakes": {
                "type": "object",
                "properties": { "n": { "type": "integer" }, "reason": { "type": "string" } },
                "description": "Once the user agreed."
            }
        }
    })
}

pub fn wake_remove() -> Value {
    json!({ "type": "object", "properties": { "ids": ids(None) }, "required": ["ids"] })
}

pub fn note_save() -> Value {
    json!({
        "type": "object",
        "properties": {
            "title": { "type": "string" },
            "from": { "type": "string", "description": "YYYY-MM-DDTHH:MM." },
            "until": { "type": "string", "description": "A day or moment; \"\" clears it." },
            "id": { "type": "string" }
        }
    })
}

pub fn note_remove() -> Value {
    json!({ "type": "object", "properties": { "ids": ids(None) }, "required": ["ids"] })
}

pub fn task_brief() -> Value {
    json!({
        "type": "object",
        "properties": {
            "task_id": { "type": "integer" },
            "homework": { "type": "boolean", "description": "False drops it as not work; true writes the brief." },
            "reason": { "type": "string", "description": "Why it is not work, under 100 characters." },
            "description": { "type": "string", "description": "At most 6 short plain lines." },
            "minutes": { "type": "integer", "description": "Focused minutes." },
            "category": { "type": "string", "description": "The course or source it came from." },
            "children": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": { "title": { "type": "string" }, "minutes": { "type": "integer" } },
                    "required": ["title"]
                },
                "description": "Its parts in order, while it has none yet."
            }
        },
        "required": ["task_id", "homework"]
    })
}

pub fn memory_save() -> Value {
    json!({
        "type": "object",
        "properties": {
            "items": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "Changes this memory." },
                        "kind": { "type": "string", "enum": ["semantic", "episodic", "procedural"], "description": "Default semantic." },
                        "title": { "type": "string", "description": "One line." },
                        "body": { "type": "string" },
                        "until": { "type": "string", "description": "The day it stops mattering; \"\" clears it." },
                        "supersedes": { "type": "string", "description": "A memory this replaces, archived." }
                    }
                }
            }
        },
        "required": ["items"]
    })
}

pub fn memory_remove() -> Value {
    json!({
        "type": "object",
        "properties": { "ids": { "type": "array", "items": { "type": "string" }, "description": "An exact title works too." } },
        "required": ["ids"]
    })
}
