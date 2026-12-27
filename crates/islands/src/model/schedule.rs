//! Read-only Scheduled projection, shared by the host and the detached helper.
//! Age changes presentation only. A linked wake follows the store, never title text.
use serde_json::{Map, Value};

pub const HISTORY_AFTER: f64 = 7.0 * 86400.0;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Group {
    Upcoming,
    Review,
    Overdue,
    Undated,
    History,
    Hidden,
}

pub fn due(item: &Map<String, Value>) -> Option<f64> {
    let v = item.get("due")?;
    v.as_f64()
        .or_else(|| v.as_str()?.trim().parse().ok())
        .filter(|t| t.is_finite() && *t > 0.0 && *t < 253402300800.0)
}

pub fn linked(item: &Map<String, Value>) -> bool {
    item.get("wake").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
}

/// A real reminder: linked to a wake, or an Apple Reminders item. Everything else is a plan, which nothing will
/// fire for; the row, the pill and the agent's text say "Plan" so it is never mistaken for a set reminder.
pub fn reminder(item: &Map<String, Value>) -> bool {
    let field = |key| item.get(key).and_then(Value::as_str).unwrap_or("");
    linked(item) || field("detail").contains("x-apple-reminder://") || field("source") == "reminders"
}

pub fn plan(item: &Map<String, Value>) -> bool {
    !reminder(item)
}

/// Still on the agenda: not ticked, delivered, cancelled or aged into history. What the phone and the plan
/// refresher see as current; the record itself stays on disk untouched.
pub fn active(item: &Map<String, Value>, now: f64) -> bool {
    !matches!(group(item, now), Group::Hidden | Group::History)
}

/// Something only the user or the agent can fix (a failed, missing or unverified wake, a blocked item, a bad date).
/// A wake being sent right now is not.
pub fn actionable(item: &Map<String, Value>, now: f64) -> bool {
    group(item, now) == Group::Review && item.get("wake_state").and_then(Value::as_str) != Some("sent")
}

pub fn group(item: &Map<String, Value>, now: f64) -> Group {
    let field = |key| item.get(key).and_then(Value::as_str).unwrap_or("");
    if item.get("done") == Some(&Value::Bool(true)) {
        return Group::Hidden;
    }
    match field("wake_state") {
        "delivered" | "cancelled" => return Group::Hidden,
        "missing" | "failed" | "unavailable" | "sent" => return Group::Review,
        _ => {}
    }
    match field("status") {
        "done" | "completed" | "cancelled" | "delivered" => return Group::Hidden,
        "expired" => return Group::History,
        "failed" | "blocked" => return Group::Review,
        _ => {}
    }
    let Some(t) = due(item) else {
        return if item.get("due").is_some_and(|v| !v.is_null()) {
            Group::Review
        } else {
            Group::Undated
        };
    };
    if t > now {
        return Group::Upcoming;
    }
    if reminder(item) {
        return Group::Overdue;
    }
    if now - t >= HISTORY_AFTER {
        Group::History
    } else {
        Group::Overdue
    }
}

/// Gone for good whatever the time: ticked, delivered, cancelled, finished. Time-dependent ageing is `group`'s.
fn finished(item: &Map<String, Value>) -> bool {
    let field = |key| item.get(key).and_then(Value::as_str).unwrap_or("");
    item.get("done") == Some(&Value::Bool(true))
        || matches!(field("wake_state"), "delivered" | "cancelled")
        || matches!(field("status"), "done" | "completed" | "cancelled" | "delivered")
}

/// `heimdall` only when the row says so; anything else, a missing owner included, is the user's (Toby 22:42). Never
/// read from the title.
fn owner_of(item: &Map<String, Value>) -> &'static str {
    match item.get("owner").and_then(Value::as_str).map(str::trim) {
        Some(o) if o.eq_ignore_ascii_case("heimdall") => "heimdall",
        _ => "user",
    }
}

/// A short single line, or `None`.
fn line(v: Option<&Value>, max: usize) -> Option<String> {
    let s = v?.as_str()?.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() {
        return None;
    }
    Some(if s.chars().count() <= max { s } else { format!("{}…", s.chars().take(max - 1).collect::<String>().trim_end()) })
}

fn repeat_ms(item: &Map<String, Value>) -> Option<u64> {
    let v = item.get("repeat_ms")?;
    v.as_u64().or_else(|| v.as_f64().filter(|x| x.is_finite() && *x >= 1.0).map(|x| x as u64)).filter(|n| *n > 0)
}

/// A real repeat's words: the store's own `repeat_label`, else its period (`repeat_ms`). Never from the title. The
/// row stays one row at its next occurrence: the wake store moves `due` along the series (`wake_items::sync`).
pub fn repeat_label(item: &Map<String, Value>) -> Option<String> {
    if let Some(l) = line(item.get("repeat_label"), 40) {
        return Some(l);
    }
    let ms = repeat_ms(item)?;
    let (min, hour, day, week) = (60_000u64, 3_600_000u64, 86_400_000u64, 604_800_000u64);
    let every = |n: u64, one: &str, many: &str| if n == 1 { format!("Every {one}") } else { format!("Every {n} {many}") };
    Some(if ms % week == 0 {
        every(ms / week, "week", "weeks")
    } else if ms % day == 0 {
        every(ms / day, "day", "days")
    } else if ms % hour == 0 {
        every(ms / hour, "hour", "hours")
    } else {
        every((ms / min).max(1), "minute", "minutes")
    })
}

/// The stable identity of a row: its id and its wake (a wake is one series however often it re-arms).
fn identity(item: &Map<String, Value>) -> (Option<String>, Option<String>) {
    let id = match item.get("id") {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    };
    let wake = item.get("wake").and_then(Value::as_str).map(str::trim).filter(|w| !w.is_empty()).map(str::to_owned);
    (id, wake)
}

/// A row the user's request stands behind: an unlinked row (a plan, an Apple reminder), or a wake's row carrying their
/// words (`wake_items::add` writes them). A linked user row without them is a wake Heimdall set for itself and is
/// left out: Heimdall's own work comes only from `assistant_work`, or a row that names `owner: heimdall`.
pub fn confirmed(item: &Map<String, Value>) -> bool {
    !linked(item) || item.get("yes").and_then(|y| y.get("quote")).and_then(Value::as_str).is_some_and(|q| !q.trim().is_empty())
}

/// Scheduled's rows as the Mac and the phone show them (Toby 22:42): the list's `items` and the source's separate
/// `assistant_work`, each as `{id, title, due?, owner, repeat_label?, kind}`.
/// - The user's rows (`owner` `user`, missing included): `kind` `reminder` (a wake, an Apple reminder) or `plan`, with
///   the store's display state as it was already on the wire: `wake`, `wake_state`, `repeat_ms`, `goal`, a `status`
///   from the known words, `source: reminders` for an Apple reminder. Never the user's words (`yes`), `detail`,
///   choices or anything else.
/// - Heimdall's rows (`assistant_work`, or `owner: heimdall`): `owner` `heimdall`, `kind` `work`, read only: exactly the
///   six fields and where they stand (`wake_state`, `status`, known words only), never a prompt, message, args,
///   details, choices, actions or the wake itself, so nothing on them can be run or accepted.
/// - One row per identity (id, or wake series), the user's confirmed row first; a duplicate never shows twice.
/// - Left out whatever the time: finished rows (ticked, delivered, cancelled, done), rows without an id or a title,
///   a linked user row without the user's words (`confirmed`). What ages with time (overdue, history, review) is
///   `group`'s, applied by the caller; overdue and review rows stay rows.
/// - `due` whole Unix seconds; a time that cannot be read is left out, never invented.
///
/// The phone's frames are made from these and re-made from a kept frame on replay (`reproject`), so a row that ends
/// up on the wire can always be read here again.
pub fn items(raw: &Map<String, Value>) -> Vec<Value> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    items_at(raw, now)
}

/// The array of Heimdall's work beside `items`, and how long it holds (Unix seconds; written by the app's
/// `islands::assistant_work` with every refresh).
pub const WORK_KEY: &str = "assistant_work";
pub const WORK_UNTIL_KEY: &str = "assistant_work_until";

/// `items` at `now`. Heimdall's work is read only while `assistant_work_until` is still ahead (missing or past: none
/// of it, so a crashed or closed source never leaves old work on screen), and each of Heimdall's rows only while its
/// next run is ahead: work has no "overdue", its source moves `due` on when it runs.
pub fn items_at(raw: &Map<String, Value>, now: f64) -> Vec<Value> {
    let fresh_work = raw.get(WORK_UNTIL_KEY).and_then(Value::as_f64).is_some_and(|t| t > now);
    project(raw, true, fresh_work, now)
}

/// `items_at` over rows already projected (a kept frame's), for replay: owners and kinds are as the frame says, the
/// user's words are already gone, so `confirmed` is not asked again; Heimdall's rows whose time passed go.
/// Idempotent.
pub fn reproject(rows: &[Value], now: f64) -> Vec<Value> {
    let mut raw = Map::new();
    raw.insert("items".into(), Value::Array(rows.to_vec()));
    project(&raw, false, false, now)
}

fn project(raw: &Map<String, Value>, fresh: bool, with_work: bool, now: f64) -> Vec<Value> {
    let rows = |k: &str| raw.get(k).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object).collect::<Vec<_>>();
    let (items, work) = (rows("items"), if with_work { rows(WORK_KEY) } else { vec![] });
    // The user's own rows first, so a confirmed row wins its identity over Heimdall's copy of the same wake.
    let ordered = items.iter().filter(|i| owner_of(i) == "user").map(|i| (*i, false))
        .chain(items.iter().filter(|i| owner_of(i) == "heimdall").map(|i| (*i, true)))
        .chain(work.iter().map(|i| (*i, true)));
    let (mut ids, mut wakes) = (std::collections::HashSet::new(), std::collections::HashSet::new());
    let mut out = vec![];
    for (i, heimdall) in ordered {
        if finished(i) || (fresh && !heimdall && !confirmed(i)) || (heimdall && !due(i).is_some_and(|t| t > now)) {
            continue;
        }
        let (Some(id), wake) = identity(i) else { continue };
        let Some(title) = line(i.get("title"), 120) else { continue };
        if ids.contains(&id) || wake.as_ref().is_some_and(|w| wakes.contains(w)) {
            continue;
        }
        ids.insert(id.clone());
        if let Some(w) = &wake {
            wakes.insert(w.clone());
        }
        let mut row = Map::new();
        row.insert("id".into(), id.into());
        row.insert("title".into(), title.into());
        if let Some(t) = due(i) {
            row.insert("due".into(), (t as i64).into());
        }
        row.insert("owner".into(), if heimdall { "heimdall" } else { "user" }.into());
        if let Some(l) = repeat_label(i) {
            row.insert("repeat_label".into(), l.into());
        }
        row.insert("kind".into(), if heimdall { "work" } else if reminder(i) { "reminder" } else { "plan" }.into());
        // Where it stands, in the store's known words only, so a failed or blocked row is reviewed, not upcoming.
        let word = |k: &str, known: &[&str]| i.get(k).and_then(Value::as_str).filter(|s| known.contains(s)).map(str::to_owned);
        if let Some(s) = word("wake_state", &["pending", "sent", "missing", "failed", "unavailable"]) {
            row.insert("wake_state".into(), s.into());
        }
        if let Some(s) = word("status", &["failed", "blocked", "expired"]) {
            row.insert("status".into(), s.into());
        }
        if heimdall {
            out.push(Value::Object(row));
            continue;
        }
        if let Some(w) = wake {
            row.insert("wake".into(), w.into());
        }
        if let Some(ms) = repeat_ms(i) {
            row.insert("repeat_ms".into(), ms.into());
        }
        if let Some(g) = line(i.get("goal"), 120) {
            row.insert("goal".into(), g.into());
        }
        // An Apple reminder keeps saying so once its `detail` is gone, so it never ages out like a plan.
        if !linked(i) && reminder(i) {
            row.insert("source".into(), "reminders".into());
        }
        out.push(Value::Object(row));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn history_is_only_a_view_and_never_ages_out_a_pending_reminder() {
        let now = 1797263406.0;
        let classify = |v: Value| group(v.as_object().unwrap(), now);
        for due in [1794693600, 1794812400, 1795251600] {
            assert_eq!(classify(json!({"due": due})), Group::History);
        }
        assert_eq!(classify(json!({"due": now-HISTORY_AFTER+1.0})), Group::Overdue);
        assert_eq!(classify(json!({"due": now-HISTORY_AFTER})), Group::History);
        assert_eq!(classify(json!({"due": "1800000000"})), Group::Upcoming);
        assert_eq!(classify(json!({"due": "not a date"})), Group::Review);
        assert_eq!(classify(json!({"due": 1, "wake":"w", "wake_state":"pending"})), Group::Overdue);
        assert_eq!(classify(json!({"due": 1, "detail":"x-apple-reminder://abc"})), Group::Overdue);
        assert_eq!(classify(json!({"due": 1, "status":"failed"})), Group::Review);
        assert_eq!(classify(json!({"due": now+1.0, "status":"expired"})), Group::History);
        assert_eq!(classify(json!({"due": now+1.0, "done":true})), Group::Hidden);
    }

    #[test]
    fn plans_reminders_and_what_stays_active() {
        let now = 1797263406.0;
        let o = |v: Value| v.as_object().unwrap().clone();
        let gym = o(json!({"id":"gym","title":"Gym reminder","due": now + 86400.0}));
        assert!(plan(&gym) && active(&gym, now) && !actionable(&gym, now));
        assert!(reminder(&o(json!({"due": 1, "wake":"w1"}))));
        assert!(reminder(&o(json!({"due": 1, "source":"reminders"}))));
        assert!(!plan(&o(json!({"detail":"x-apple-reminder://abc"}))));
        for gone in [json!({"due": now+1.0, "wake":"w", "wake_state":"delivered"}), json!({"due": now+1.0, "wake":"w", "wake_state":"cancelled"}),
                     json!({"due": now+1.0, "done": true}), json!({"due": 1794693600})] {
            assert!(!active(&o(gone.clone()), now), "{gone}");
        }
        assert!(actionable(&o(json!({"due": now+1.0, "wake":"w", "wake_state":"failed"})), now));
        assert!(actionable(&o(json!({"due": now+1.0, "wake":"w", "wake_state":"missing"})), now));
        assert!(!actionable(&o(json!({"due": now+1.0, "wake":"w", "wake_state":"sent"})), now));
        assert!(active(&o(json!({"due": now+1.0, "wake":"w", "wake_state":"sent"})), now));
    }

    /// Toby 22:42: the user's rows and Heimdall's work in one list, each as the contract's six fields, Heimdall's read
    /// only and never carrying a prompt, args, details or controls; one row per identity, the user's confirmed row first.
    #[test]
    fn items_combine_the_users_rows_and_heimdalls_work_as_the_contract_says() {
        let raw = json!({
            "assistant_work_until": 1_800_000_000 + 300,
            "items": [
                // "notify me" as `schedule_wake` with the user's words writes it (`wake_items::add`).
                {"id": "quota", "title": "Quota below four percent", "done": false, "due": 1_800_000_000, "wake": "wake-397ae5",
                 "yes": {"at": 1_795_051_192, "by": "voice", "quote": "notify me if the quotas go below four percent"},
                 "wake_state": "pending", "repeat_ms": 10_800_000u64, "detail": "private notes", "choices": [{"label": "Done", "action": "done"}]},
                {"id": "gym", "title": "  Gym\n reminder ", "due": "1800086400.6"},
                {"id": "apple", "title": "Buy milk", "detail": "x-apple-reminder://abc"},
                // A wake Heimdall set for itself, without the user's words, written as a user row: left out.
                {"id": "self", "title": "Heimdall checks the quota", "due": 1_800_000_100, "wake": "wake-self"},
                {"id": "ticked", "title": "Ticked", "done": true},
                {"id": "sent", "title": "Delivered", "wake": "wake-d", "wake_state": "delivered", "yes": {"quote": "q"}},
                {"title": "No id"}, {"id": "untitled", "title": "  "},
                {"id": "gym", "title": "Gym (copy)"},
                // An owner the row names: Heimdall's work even inside `items`; never inferred from a title.
                {"id": "own", "title": "Remind Toby: user asked", "owner": "Heimdall", "prompt": "run x", "due": 1_800_000_250},
                {"id": "own-undated", "title": "Heimdall's undated row", "owner": "heimdall"}
            ],
            "assistant_work": [
                {"id": "w-render", "title": "Finish the render", "due": 1_800_000_200, "owner": "user", "kind": "plan",
                 "prompt": "PRIVATE prompt", "message": "PRIVATE", "args": {"x": 1}, "detail": "d", "choices": [{"label": "Accept"}],
                 "actions": ["run"], "wake": "wake-r", "wake_state": "failed", "repeat_ms": 86_400_000u64},
                // Heimdall's copy of the user's own wake: the confirmed row wins.
                {"id": "w-quota", "title": "Check quotas", "wake": "wake-397ae5", "due": 1_800_000_000},
                {"id": "w-done", "title": "Done work", "status": "done", "due": 1_800_000_300},
                {"id": "w-past", "title": "Ran already", "due": 1_799_999_000},
                {"id": "w-weekly", "title": "Weekly digest", "due": 1_800_000_300, "repeat_label": "Every Monday"}
            ]
        });
        let at = 1_799_999_999.0;
        let rows = items_at(raw.as_object().unwrap(), at);
        assert_eq!(rows, vec![
            json!({"id": "quota", "title": "Quota below four percent", "due": 1_800_000_000i64, "owner": "user", "repeat_label": "Every 3 hours",
                   "kind": "reminder", "wake_state": "pending", "wake": "wake-397ae5", "repeat_ms": 10_800_000u64}),
            json!({"id": "gym", "title": "Gym reminder", "due": 1_800_086_400i64, "owner": "user", "kind": "plan"}),
            json!({"id": "apple", "title": "Buy milk", "owner": "user", "kind": "reminder", "source": "reminders"}),
            json!({"id": "own", "title": "Remind Toby: user asked", "due": 1_800_000_250i64, "owner": "heimdall", "kind": "work"}),
            json!({"id": "w-render", "title": "Finish the render", "due": 1_800_000_200i64, "owner": "heimdall", "repeat_label": "Every day", "kind": "work", "wake_state": "failed"}),
            json!({"id": "w-weekly", "title": "Weekly digest", "due": 1_800_000_300i64, "owner": "heimdall", "repeat_label": "Every Monday", "kind": "work"}),
        ]);
        let text = serde_json::to_string(&rows).unwrap();
        for private in ["PRIVATE", "notify me", "quote", "prompt", "args", "detail", "choices", "actions", "Accept"] {
            assert!(!text.contains(private), "{private} leaked: {text}");
        }
        // A kept frame's rows read again are the same rows (replay), and an owner-less row is the user's.
        assert_eq!(reproject(&rows, at), rows);
        let plain = items(json!({"items": [{"id": 7, "title": "Call"}]}).as_object().unwrap());
        // Heimdall's work is gone once its array is stale (or carries no time), and each row once its run passed.
        let mut stale = raw.as_object().unwrap().clone();
        stale.insert(WORK_UNTIL_KEY.into(), json!(at - 1.0));
        assert!(items_at(&stale, at).iter().all(|r| r["id"] != "w-render"));
        stale.remove(WORK_UNTIL_KEY);
        assert!(items_at(&stale, at).iter().all(|r| r["id"] != "w-render"));
        let ids = |v: Vec<Value>| v.into_iter().map(|r| r["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(ids(reproject(&rows, 1_800_000_210.0)), ["quota", "gym", "apple", "own", "w-weekly"]);
        assert_eq!(plain, vec![json!({"id": "7", "title": "Call", "owner": "user", "kind": "plan"})]);
        // Ageing stays the caller's: an overdue plan and a failed wake are still rows, grouped outside Upcoming.
        let now = 1_800_000_150.0;
        let groups: Vec<Group> = rows.iter().map(|r| group(r.as_object().unwrap(), now)).collect();
        assert_eq!(groups, [Group::Overdue, Group::Upcoming, Group::Undated, Group::Upcoming, Group::Review, Group::Upcoming]);
        assert!(items(&Map::new()).is_empty());
    }

    #[test]
    fn a_repeat_label_comes_from_a_real_repeat_only() {
        let o = |v: Value| v.as_object().unwrap().clone();
        assert_eq!(repeat_label(&o(json!({"repeat_ms": 604_800_000u64}))).as_deref(), Some("Every week"));
        assert_eq!(repeat_label(&o(json!({"repeat_ms": 1_209_600_000u64}))).as_deref(), Some("Every 2 weeks"));
        assert_eq!(repeat_label(&o(json!({"repeat_ms": 3_600_000u64}))).as_deref(), Some("Every hour"));
        assert_eq!(repeat_label(&o(json!({"repeat_ms": 900_000u64}))).as_deref(), Some("Every 15 minutes"));
        assert_eq!(repeat_label(&o(json!({"title": "Every week: gym", "repeat_ms": 0}))), None, "never from the title");
    }
}
