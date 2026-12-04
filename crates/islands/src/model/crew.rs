//! The `crew` part ("a crew island … on the left, the crew, and then just a short explanation:
//! what do they do, what are they responsible for. They should have a name."): Heimdall's crewmates, each by its name
//! with the one line it owns and its state, drawn in the left-dock lists' grammar (`mac/crew.rs`). This is the data,
//! without AppKit.
//! `{"type": "crew", "mates": [{"name", "role", "state", "next", "last", "icon"}]}`: `state` working | waiting |
//! failed | idle | paused (anything else is idle); `next` its next schedule (epoch s); `last` its last result, shown
//! when the row is opened; `icon` an SF Symbol, else one from the name.

use super::due::Cal;
use super::{j, Json, PLAN_SYMBOLS};

/// The island's id (Heimdall writes `islands/crew.json`).
pub const ISLAND: &str = "crew";
/// At most this many crewmates are drawn.
pub const MAX_MATES: usize = 24;
/// The island's own symbol, also its empty sign.
pub const SYMBOL: &str = "person.3";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MateState {
    /// Its thread runs, or it waits on its own sub-jobs.
    Working,
    /// Waits on the user.
    Waiting,
    Failed,
    Idle,
    Paused,
}

impl MateState {
    pub fn parse(s: Option<&str>) -> MateState {
        match s.map(str::trim).map(str::to_lowercase).as_deref() {
            Some("working" | "running") => MateState::Working,
            Some("waiting") => MateState::Waiting,
            Some("failed") => MateState::Failed,
            Some("paused") => MateState::Paused,
            _ => MateState::Idle,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            MateState::Working => "working",
            MateState::Waiting => "waiting",
            MateState::Failed => "failed",
            MateState::Idle => "idle",
            MateState::Paused => "paused",
        }
    }
    /// Asks for the user's eyes: its row comes first.
    pub fn calls(self) -> bool {
        matches!(self, MateState::Waiting | MateState::Failed)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mate {
    pub name: String,
    pub role: Option<String>,
    pub state: MateState,
    pub next: Option<f64>,
    pub last: Option<String>,
    pub icon: Option<String>,
}

/// Words in a crewmate's name (then its role) and the symbol its row shows; checked before the plan lists' table, the
/// first that a word starts or ends with wins ("HeimdallPhone" is the phone, not the app).
pub const CREW_SYMBOLS: [(&str, &str); 15] = [
    ("youtube", "play.rectangle"),
    ("video", "play.rectangle"),
    ("phone", "iphone"),
    ("remote", "iphone"),
    ("social", "bubble.left.and.bubble.right"),
    ("library", "books.vertical"),
    ("training", "chart.line.uptrend.xyaxis"),
    ("trainer", "chart.line.uptrend.xyaxis"),
    ("3d", "cube"),
    ("space", "cube"),
    ("mail", "envelope"),
    ("feedback", "tray"),
    ("skill", "wrench.and.screwdriver"),
    ("builder", "hammer"),
    ("heimdall", "eye"),
];

impl Mate {
    /// The row's key for opening it.
    pub fn key(&self) -> String {
        format!("crew:{}", self.name.to_lowercase())
    }
    pub fn discloses(&self) -> bool {
        self.last.is_some()
    }
    /// Its own `icon`, else the first `CREW_SYMBOLS` word in its name, then in its role, then the plan lists' table on
    /// both, else a person.
    pub fn symbol(&self) -> String {
        if let Some(i) = &self.icon {
            return i.clone();
        }
        let words = |s: &str| -> Vec<String> { s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_owned).collect() };
        let texts = [Some(self.name.as_str()), self.role.as_deref()];
        for t in texts.iter().flatten() {
            let ws = words(t);
            if let Some((_, s)) = CREW_SYMBOLS.iter().find(|(k, _)| ws.iter().any(|w| w.starts_with(k) || w.ends_with(k))) {
                return (*s).to_owned();
            }
        }
        for t in texts.iter().flatten() {
            let ws = words(t);
            if let Some((_, s)) = PLAN_SYMBOLS.iter().find(|(k, _)| ws.iter().any(|w| w == k || w.strip_suffix('s') == Some(*k))) {
                return (*s).to_owned();
            }
        }
        "person".into()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Crew {
    /// In crew order (the file's).
    pub mates: Vec<Mate>,
}

/// The graphic's bands: working, waiting on the user, failed, idle (paused counts as idle), in that order.
pub const BANDS: [MateState; 4] = [MateState::Working, MateState::Waiting, MateState::Failed, MateState::Idle];

impl Crew {
    /// The part, or `None` when it is not a crew part. Mates without a name are left out, and a name met again
    /// (any case) keeps its first entry.
    pub fn parse(p: &Json) -> Option<Crew> {
        if j::str(p.get("type")) != Some("crew") {
            return None;
        }
        let mut mates: Vec<Mate> = vec![];
        for m in j::objs(p.get("mates")).unwrap_or_default() {
            let Some(name) = j::nonempty(m.get("name")).map(|n| n.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|n| !n.is_empty()) else { continue };
            if mates.iter().any(|x| x.name.eq_ignore_ascii_case(&name)) {
                continue;
            }
            let text = |k: &str| j::nonempty(m.get(k)).map(|v| v.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|v| !v.is_empty());
            mates.push(Mate {
                name,
                role: text("role"),
                state: MateState::parse(j::str(m.get("state"))),
                next: super::Due::seconds(m.get("next")).map(|t| if t > 1e11 { t / 1000.0 } else { t }),
                last: j::nonempty(m.get("last")).map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()),
                icon: text("icon"),
            });
            if mates.len() == MAX_MATES {
                break;
            }
        }
        Some(Crew { mates })
    }

    /// Display order: whoever waits on the user or failed first, then everyone else, each group in crew order (a row
    /// keeps its place while its state only moves between working, idle and paused).
    pub fn rows(&self) -> Vec<&Mate> {
        self.mates.iter().filter(|m| m.state.calls()).chain(self.mates.iter().filter(|m| !m.state.calls())).collect()
    }

    /// How many are in each of `BANDS`.
    pub fn counts(&self) -> [usize; 4] {
        let mut c = [0; 4];
        for m in &self.mates {
            let k = match m.state {
                MateState::Working => 0,
                MateState::Waiting => 1,
                MateState::Failed => 2,
                MateState::Idle | MateState::Paused => 3,
            };
            c[k] += 1;
        }
        c
    }

    /// The states by name, for the hidden-islands flash: a crewmate newly waiting or failed is news, nothing else is.
    pub fn calling(&self) -> Vec<(String, MateState)> {
        self.mates.iter().filter(|m| m.state.calls()).map(|m| (m.name.to_lowercase(), m.state)).collect()
    }
}

/// A crew part's news against its previous version: `Some(true)` someone newly failed, `Some(false)` someone newly
/// waits on the user, `None` nothing worth showing (working, idle and paused come and go quietly).
pub fn news(old: &[Json], new: &[Json]) -> Option<bool> {
    let pick = |ps: &[Json]| ps.iter().find_map(Crew::parse);
    let new = pick(new)?;
    let before = pick(old).map(|c| c.calling()).unwrap_or_default();
    let fresh: Vec<_> = new.calling().into_iter().filter(|c| !before.contains(c)).collect();
    if fresh.iter().any(|c| c.1 == MateState::Failed) {
        Some(true)
    } else if fresh.is_empty() {
        None
    } else {
        Some(false)
    }
}

/// A next schedule as a fixed clock that never needs redrawing: "18:30" today, "Sun 07:00" within the week, "26 Nov"
/// later. Past times read as today's.
pub fn next_label(t: f64, now: f64, cal: &Cal) -> String {
    let (h, m) = cal.hour_minute(t);
    let days = cal.days(now, t);
    if days <= 0 {
        format!("{h:02}:{m:02}")
    } else if days < 7 {
        format!("{} {h:02}:{m:02}", cal.weekday(t))
    } else {
        cal.day_month(t)
    }
}
