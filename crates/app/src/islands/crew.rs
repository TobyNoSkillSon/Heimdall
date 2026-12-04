//! The Crew island, Heimdall's side ("it would be nice to have a crew island. It doesn't have to
//! be big, probably on the left, the crew, and then just a short explanation: what do they do, what are they
//! responsible for. They should have a name."). `crew.json` on the left dock after Today: `preset: note`, title
//! "Crew", one `crew` part the islands app draws (`crates/islands/src/model/crew.rs`, `mac/crew.rs`). Its rows come
//! from the crew store (`t3::crew::Crew::glance`) after each control-plane pass, written only when they changed.
//! The user's place, whether it is open and whether he closed it are his; with no crew it is hidden, and it comes back with
//! the first crewmate.

use super::files::Root;
use anyhow::Result;
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub const ISLAND: &str = "crew";
pub const TITLE: &str = "Crew";
pub const ICON: &str = "person.3.fill";
/// After Goals 0, Scheduled 1, Settled 2 and Today 3.
pub const ORDER: f64 = 4.0;
/// Set while the island is hidden because the crew is empty (not because the user closed it).
const EMPTY_KEY: &str = "crewEmpty";

/// The `crew` part for these crewmates, in crew order (the islands app puts whoever needs the user first).
pub fn part(crew: &[t3::crew::Glance]) -> Value {
    let mates: Vec<Value> = crew
        .iter()
        .map(|g| {
            let mut o = json!({"name": g.name, "role": g.role, "state": g.state});
            if let Some(n) = g.next_ms { o["next"] = json!(n / 1000) }
            if let Some(l) = &g.last { o["last"] = json!(l) }
            o
        })
        .collect();
    json!({"type": "crew", "mates": mates})
}

/// What to write over the island's file (`Root::put` merges it), or `None` when nothing changed. A first write places
/// it on the left dock, closed; an empty crew hides it; the first crewmate after that shows it again. A hide of
/// The user's own (he closed it) is left alone.
pub fn update(crew: &[t3::crew::Glance], existing: Option<&Map<String, Value>>, now: i64) -> Option<Map<String, Value>> {
    update_with(crew, None, existing, now)
}

/// `update` with the persona the user is talking with (persona agents, 23 Nov): his row after the crew, and a Back to
/// Heimdall button that ends persona mode (`islands::responses`, `persona::END_ACTION`).
pub fn update_with(crew: &[t3::crew::Glance], persona: Option<&t3::crew::Glance>, existing: Option<&Map<String, Value>>, now: i64) -> Option<Map<String, Value>> {
    let all: Vec<t3::crew::Glance> = crew.iter().cloned().chain(persona.cloned()).collect();
    let crew = all.as_slice();
    let mut parts = vec![part(crew)];
    if persona.is_some() {
        parts.push(json!({"type": "button", "label": format!("Back to {}", decide::names::current().assistant), "action": PERSONA_END}));
    }
    let parts = Value::Array(parts);
    let mut o = Map::new();
    match existing {
        None if crew.is_empty() => return None,
        None => {
            for (k, v) in [("preset", json!("note")), ("title", json!(TITLE)), ("icon", json!(ICON)), ("side", json!("left")), ("order", json!(ORDER)), ("expanded", json!(false)), ("started", json!(now))] {
                o.insert(k.into(), v);
            }
        }
        Some(e) => {
            let hidden_empty = e.get(EMPTY_KEY).and_then(Value::as_bool) == Some(true);
            let hidden = e.get("hidden").and_then(Value::as_bool) == Some(true);
            if crew.is_empty() && !hidden_empty && !hidden {
                o.insert("hidden".into(), json!(true));
                o.insert(EMPTY_KEY.into(), json!(true));
            } else if !crew.is_empty() && hidden_empty {
                o.insert("hidden".into(), Value::Null);
                o.insert(EMPTY_KEY.into(), Value::Null);
            }
            if o.is_empty() && e.get("parts") == Some(&parts) {
                return None;
            }
        }
    }
    o.insert("parts".into(), parts);
    o.insert("updated".into(), json!(now));
    Some(o)
}

/// Write the island for `crew` if it changed. Returns whether it wrote.
pub fn show(root: &Root, crew: &[t3::crew::Glance], now: i64) -> Result<bool> {
    show_with(root, crew, None, now)
}

/// `show` with the persona row (persona agents, 23 Nov).
pub fn show_with(root: &Root, crew: &[t3::crew::Glance], persona: Option<&t3::crew::Glance>, now: i64) -> Result<bool> {
    let Some(o) = update_with(crew, persona, root.read(ISLAND).as_ref(), now) else { return Ok(false) };
    root.put(ISLAND, &o)?;
    Ok(true)
}

// ---- persona agents (23 Nov, personal edition): the row of the persona the user is talking with ----
/// The Back to Heimdall button's action.
#[cfg(not(feature = "public"))]
const PERSONA_END: &str = crate::persona::END_ACTION;
#[cfg(feature = "public")]
const PERSONA_END: &str = "persona-end";
/// The crew as the last pass saw it, so a persona starting or ending redraws the island at once.
static LAST: std::sync::Mutex<Vec<t3::crew::Glance>> = std::sync::Mutex::new(Vec::new());
#[cfg(not(feature = "public"))]
fn persona_row() -> Option<t3::crew::Glance> { crate::persona::glance() }
#[cfg(feature = "public")]
fn persona_row() -> Option<t3::crew::Glance> { None }
/// Redraws the island with the persona's row (or without it, once the mode ended).
pub fn refresh_persona() {
    // The notch wears the persona too (persona/notch.rs), with or without Floating Islands.
    #[cfg(not(feature = "public"))]
    crate::persona::notch::push();
    let Some(host) = super::host() else { return };
    let crew = LAST.lock().unwrap().clone();
    if let Err(e) = show_with(&host.root, &crew, persona_row().as_ref(), super::tools::now_s() as i64) { eprintln!("islands: crew island not written: {e:#}") }
}
// ---- end persona agents ----

/// Follows the crew while this agent start lasts: after each control-plane pass (`Workers::passes`), the crew at a
/// glance into the island. No crew store attached (it failed to open): nothing.
pub async fn follow(root: Root, workers: Arc<t3::Workers>, mut passes: tokio::sync::watch::Receiver<u64>, mut stop: tokio::sync::watch::Receiver<bool>) {
    loop {
        if let Some(crew) = workers.crew() {
            match crew.glance() {
                Ok(g) => {
                    *LAST.lock().unwrap() = g.clone();
                    if let Err(e) = show_with(&root, &g, persona_row().as_ref(), super::tools::now_s() as i64) { eprintln!("islands: crew island not written: {e:#}") }
                }
                Err(e) => eprintln!("islands: crew not read: {e:#}"),
            }
        }
        tokio::select! {
            r = passes.changed() => if r.is_err() { return },
            _ = stop.changed() => return,
        }
        if *stop.borrow() { return }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use t3::crew::Glance;

    fn g(name: &str, role: &str, state: &str) -> Glance {
        Glance { name: name.into(), role: role.into(), state: state.into(), next_ms: None, last: None }
    }

    /// Tonight's crew (15 Nov) as the registry has it.
    fn tonight() -> Vec<Glance> {
        let mut v = vec![
            g("Heimdall app", "The app, its islands and voice", "working"),
            g("MediaDesk", "Notes, becoming the one social manager", "idle"),
            g("MediaDesk builder", "Folding into MediaDesk", "paused"),
            g("YouTube channel", "Shorts; folding into MediaDesk", "idle"),
            g("ModelLab", "Decider v7; Tiny Jarvis and taste models fold in", "working"),
            g("Library", "The library, filed and searched", "waiting"),
            g("HeimdallPhone", "The phone app", "idle"),
            g("3D spaces", "Rooms rebuilt from photos", "idle"),
        ];
        v[1].next_ms = Some(1_800_000_000_123);
        v[5].last = Some("Should I re-index the arXiv shelf?".into());
        v
    }

    #[test]
    fn the_crew_becomes_one_part_in_crew_order() {
        let p = part(&tonight());
        assert_eq!(p["type"], "crew");
        let mates = p["mates"].as_array().unwrap();
        assert_eq!(mates.len(), 8);
        assert_eq!(mates.iter().map(|m| m["name"].as_str().unwrap()).collect::<Vec<_>>()[..3], ["Heimdall app", "MediaDesk", "MediaDesk builder"]);
        assert_eq!(mates[1]["next"], json!(1_800_000_000), "seconds");
        assert!(mates[0].get("next").is_none() && mates[0].get("last").is_none());
        assert_eq!(mates[5]["state"], "waiting");
        assert_eq!(mates[5]["last"], "Should I re-index the arXiv shelf?");
    }

    #[test]
    fn the_first_write_docks_it_left_and_later_writes_leave_owner_s_place_alone() {
        let first = update(&tonight(), None, 100).expect("written");
        assert_eq!((first["preset"].as_str(), first["title"].as_str(), first["icon"].as_str()), (Some("note"), Some(TITLE), Some(ICON)));
        assert_eq!((first["side"].as_str(), first["order"].as_f64(), first["expanded"].as_bool()), (Some("left"), Some(ORDER), Some(false)));
        let mut on_disk = first.clone();
        on_disk.insert("edgeY".into(), json!(500));
        on_disk.insert("expanded".into(), json!(true));
        assert_eq!(update(&tonight(), Some(&on_disk), 200), None, "nothing changed, nothing written");
        let mut now = tonight();
        now[0].state = "idle".into();
        let next = update(&now, Some(&on_disk), 200).expect("a state changed");
        for k in ["side", "order", "expanded", "edgeY", "position", "hidden", "title"] {
            assert!(!next.contains_key(k), "{k} is not rewritten");
        }
        assert_eq!(next["parts"][0]["mates"][0]["state"], "idle");
    }

    #[test]
    fn an_empty_crew_hides_it_and_the_first_crewmate_brings_it_back_but_owner_s_close_stays() {
        assert_eq!(update(&[], None, 1), None, "no crew, no island");
        let mut on_disk = update(&tonight(), None, 1).unwrap();
        let hide = update(&[], Some(&on_disk), 2).unwrap();
        assert_eq!((hide["hidden"].as_bool(), hide[EMPTY_KEY].as_bool()), (Some(true), Some(true)));
        on_disk.extend(hide);
        assert_eq!(update(&[], Some(&on_disk), 3), None);
        let back = update(&tonight()[..1], Some(&on_disk), 4).unwrap();
        assert!(back["hidden"].is_null() && back[EMPTY_KEY].is_null());
        // The user closed it (the islands app hides it, `PlanList::closed`): a change in the crew does not show it.
        let mut closed = update(&tonight(), None, 1).unwrap();
        closed.insert("hidden".into(), json!(true));
        let mut now = tonight();
        now[2].state = "working".into();
        assert!(!update(&now, Some(&closed), 5).unwrap().contains_key("hidden"));
        // Closed by the user, then the crew empties and fills again: still closed.
        let emptied = update(&[], Some(&closed), 6).unwrap();
        assert!(!emptied.contains_key("hidden") && !emptied.contains_key(EMPTY_KEY));
        closed.extend(emptied);
        assert!(!update(&tonight(), Some(&closed), 7).unwrap().contains_key("hidden"));
    }

    /// Persona agents (23 Nov): the persona the user talks with is a row after the crew, with a Back button; when the mode
    /// ends both go and the crew stays as it was.
    #[test]
    fn a_persona_adds_his_row_and_a_back_button_and_ending_takes_both_away() {
        let him = g("Rowan Marlowe", "In conversation", "working");
        let first = update_with(&tonight(), Some(&him), None, 1).expect("written");
        let parts = first["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        let mates = parts[0]["mates"].as_array().unwrap();
        assert_eq!((mates.len(), mates[8]["name"].as_str()), (9, Some("Rowan Marlowe")));
        assert_eq!(parts[1]["type"], "button");
        assert_eq!(parts[1]["action"], PERSONA_END);
        assert!(parts[1]["label"].as_str().unwrap().starts_with("Back to "));
        let back = update_with(&tonight(), None, Some(&first), 2).expect("the row goes");
        assert_eq!(back["parts"].as_array().unwrap().len(), 1);
        assert_eq!(back["parts"][0]["mates"].as_array().unwrap().len(), 8);
        // With no crew at all, his row alone still shows the island.
        let alone = update_with(&[], Some(&him), None, 3).expect("shown for him");
        assert_eq!(alone["parts"][0]["mates"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn show_writes_the_file_once_per_change() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root(dir.path().to_path_buf());
        assert!(show(&root, &tonight(), 1).unwrap());
        assert!(!show(&root, &tonight(), 2).unwrap());
        let o = root.read(ISLAND).unwrap();
        assert_eq!(o["id"], ISLAND);
        assert_eq!(o["parts"][0]["mates"].as_array().unwrap().len(), 8);
    }
}
