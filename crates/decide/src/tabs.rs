//! Tab switching by the decider (bug note 2026-11-07T04-49-37, Toby 04:49: "switch to the office hardware map", "show
//! me the map"): the open tabs of Ego Lite's main window become the options of one more question, `tab_switch`, and a
//! picked tab is switched to directly, with no agent turn.
//!
//! The question is the training rows' question byte for byte (Projects/Heimdall/training-material/d1/datasets/v7/
//! scripts/tabs.py, `INSTR`, `NONE`, `question`): "none" plus `tab_1` … `tab_N`, each described as "<title> (<site>)",
//! asked over the same conversation state as the wake question (`send::Snapshot::fit_v5`). Decider V7 and V8 learned
//! it from synthetic rows, but only a model that declares it (`precision::DeciderModel::reads_tabs`) is ever asked:
//! for every shipped model the wake request stays byte-identical and no tab is read.
use crate::send::{Fitted, Snapshot};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// The request's question key (the engine reads each question alone; the key is not part of the prompt).
pub const KEY: &str = "tab_switch";
/// The question's instructions, as the training rows carry them.
pub const INSTRUCTIONS: &str =
    "Did the user, right now, ask the assistant to switch to one of the open browser tabs below? Pick that tab, or none.";
/// The "none" option, as the training rows carry it.
pub const NONE: &str = "No switch to one of these open tabs is asked for right now: another request, opening something new, closing or reading a tab, talk about tabs, a tab that is not open, or speech not for the assistant.";
/// At most this many tabs become options. Nine keeps `tab_1` … `tab_9` in the same order whether the request's JSON
/// map is sorted or insertion-ordered (the workspace can turn serde_json's `preserve_order` on), and the engine reads
/// options in the JSON's order; the rows had 3 to 10 tabs.
pub const MAX_TABS: usize = 9;
/// A title longer than this is cut (on a character boundary), as browsers truncate them in the tab strip.
pub const MAX_TITLE_CHARS: usize = 90;
/// The picked tab's probability needed to switch without the agent. Below it the line goes to the agent as before.
pub const SWITCH_BAR: f32 = 0.6;

/// One open tab: the browser's own id (stable while the tab lives, unlike its index), its title and URL. No page content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tab {
    pub id: String,
    pub title: String,
    pub url: String,
}
/// The tabs of one browser window, in strip order; `active` is the 1-based index of the selected tab (0 if unknown).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabList {
    pub window_id: String,
    pub active: usize,
    pub tabs: Vec<Tab>,
}
impl TabList {
    /// The tabs offered as options: the first `MAX_TABS`.
    pub fn offered(&self) -> &[Tab] {
        &self.tabs[..self.tabs.len().min(MAX_TABS)]
    }
}

/// The site a tab is described by: the URL's host without "www." ("discussions.apple.com"), with its port for a local
/// server ("localhost:8080"), the file's name for a file URL, else the URL itself.
pub fn site(url: &str) -> String {
    let url = url.trim();
    if let Some(path) = url.strip_prefix("file://") {
        return path.rsplit('/').find(|s| !s.is_empty()).unwrap_or(path).to_owned();
    }
    let Some((_, rest)) = url.split_once("://") else { return url.to_owned() };
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = host.rsplit('@').next().unwrap_or(host);
    host.strip_prefix("www.").unwrap_or(host).to_owned()
}

/// A title as one line, cut to `MAX_TITLE_CHARS`.
pub(crate) fn clean_title(title: &str) -> String {
    let one: String = title.split_whitespace().collect::<Vec<_>>().join(" ");
    match one.char_indices().nth(MAX_TITLE_CHARS) {
        Some((cut, _)) => one[..cut].trim_end().to_owned(),
        None => one,
    }
}

/// The `tab_switch` question for these tabs, as the training rows ask it; None with no tabs.
pub fn question(list: &TabList) -> Option<Value> {
    let tabs = list.offered();
    if tabs.is_empty() {
        return None;
    }
    let mut criteria = Map::new();
    criteria.insert("none".into(), json!(NONE));
    for (i, t) in tabs.iter().enumerate() {
        let title = clean_title(&t.title);
        let title = if title.is_empty() { "Untitled".to_owned() } else { title };
        criteria.insert(format!("tab_{}", i + 1), json!(format!("{title} ({})", site(&t.url))));
    }
    Some(json!({"type": "choice", "instructions": INSTRUCTIONS, "criteria": criteria}))
}

/// The fitted `tab_switch` request: the wake question's conversation state (fitted to this question's size), the tab
/// question under `KEY`.
pub fn fit(snapshot: &Snapshot, list: &TabList, tokens: impl FnMut(&str) -> Result<usize>) -> Result<Fitted> {
    let q = question(list).context("no open tabs to offer")?;
    let mut fitted = snapshot.fit_v5(&crate::names::current(), &q, tokens)?;
    fitted.request["questions"] = json!({ KEY: q });
    Ok(fitted)
}

/// The decider's answer: the tab it picked (1-based in the list it saw; None for "none"), with its probability.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TabAnswer {
    pub tab: Option<usize>,
    pub probability: f32,
    pub probabilities: BTreeMap<String, f32>,
    pub input_tokens: u64,
}
impl TabAnswer {
    /// The tab to switch to without the agent: a picked tab at or above `SWITCH_BAR`.
    pub fn switch(&self) -> Option<usize> {
        self.tab.filter(|_| self.probability >= SWITCH_BAR)
    }
}

/// Parses the engine's answer to a `tab_switch` request offering `offered` tabs.
pub fn parse(value: &Value, offered: usize) -> Result<TabAnswer> {
    ensure!(value["usage"]["output_tokens"].as_u64() == Some(0), "tab switch generated tokens");
    let a = &value["answers"][KEY];
    let keys: Vec<String> = std::iter::once("none".to_owned()).chain((1..=offered).map(|i| format!("tab_{i}"))).collect();
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    let probabilities = crate::d1::distribution(a, &keys)?;
    let chosen = a["choice"].as_str().context("missing tab choice")?;
    crate::d1::ensure_max(chosen, &probabilities)?;
    let tab = match chosen {
        "none" => None,
        t => Some(t.strip_prefix("tab_").and_then(|n| n.parse::<usize>().ok()).filter(|n| (1..=offered).contains(n)).context("unknown tab choice")?),
    };
    let input_tokens = value["usage"]["input_tokens"].as_u64().context("missing tab token count")?;
    ensure!(input_tokens <= crate::send::WINDOW as u64, "native tab switch exceeded 2000 tokens");
    Ok(TabAnswer { tab, probability: probabilities[chosen], probabilities, input_tokens })
}

/// Where the tabs come from and how one is selected: Ego Lite through its AppleScript dictionary in the app
/// (`app::pipeline::tab_switch`), a fake in the tests.
pub trait TabSource {
    /// The main window's tabs (titles and URLs, never page content); None when the browser is not running or has no
    /// window.
    fn read(&self) -> Result<Option<TabList>>;
    /// Selects the tab with this id in this window and returns the id of the tab now active ("" if the tab is gone).
    fn activate(&self, window_id: &str, tab_id: &str) -> Result<String>;
}
/// What a switch did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Switched {
    /// The tab is now the active one (read back from the browser).
    Switched,
    /// It was already the active tab in the list the decider saw: nothing was sent to the browser.
    AlreadyActive,
}
/// Switches to tab `index` (1-based) of the list the decider saw. The tab is found by its id, not its index, so a tab
/// opened or closed since the read cannot shift the switch onto another tab, and the result is read back: a tab that
/// closed meanwhile, or any other active tab afterwards, is an error, and the caller hands the line to the agent.
pub fn switch_to(source: &dyn TabSource, seen: &TabList, index: usize) -> Result<Switched> {
    ensure!((1..=seen.offered().len()).contains(&index), "tab {index} was not offered");
    let target = &seen.tabs[index - 1];
    if seen.active == index {
        return Ok(Switched::AlreadyActive);
    }
    let now = source.activate(&seen.window_id, &target.id)?;
    ensure!(!now.is_empty(), "the tab \"{}\" is no longer open", clean_title(&target.title));
    ensure!(now == target.id, "another tab is active after the switch");
    Ok(Switched::Switched)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: &str, title: &str, url: &str) -> Tab {
        Tab { id: id.into(), title: title.into(), url: url.into() }
    }
    fn list(n: usize) -> TabList {
        TabList { window_id: "w1".into(), active: 1, tabs: (1..=n).map(|i| tab(&i.to_string(), &format!("Tab {i}"), &format!("https://site{i}.com/x"))).collect() }
    }

    #[test]
    fn sites_are_hosts_without_www() {
        assert_eq!(site("https://www.google.com/maps/@52.4,16.9,3a"), "google.com");
        assert_eq!(site("https://discussions.apple.com/thread/1?x=1#y"), "discussions.apple.com");
        assert_eq!(site("http://localhost:8080/report/"), "localhost:8080");
        assert_eq!(site("file:///Users/ada/Reports/report/index.html"), "index.html");
        assert_eq!(site("about:blank"), "about:blank");
        assert_eq!(site("https://user@example.com/a"), "example.com");
    }

    /// The question is the training rows' question (datasets/v8 row `tabs:tabs-train-000:0`, from v7's tabs.py).
    #[test]
    fn the_question_is_the_training_rows_question() {
        let row: Value = serde_json::from_str(include_str!("../tests/fixtures/tab_switch_row.json")).unwrap();
        let tabs = TabList {
            window_id: "w".into(),
            active: 3,
            tabs: vec![
                tab("a", "Fan spins up at idle, MacBook Pro - Apple Community", "https://discussions.apple.com/thread/255"),
                tab("b", "Laptop cooling pads tested: 9 picks | CoolDesk", "https://www.cooldeskreview.com/pads"),
                tab("c", "Q1 launch plan - Craft", "https://www.craft.do/s/abc"),
                tab("d", "Inbox (3) - Fastmail", "https://www.fastmail.com/mail/Inbox"),
                tab("e", "Used Giant Escape 3, 2019, $340 - Bikemart", "https://bikemart.co.uk/ad/9"),
            ],
        };
        let q = question(&tabs).unwrap();
        assert_eq!(q, row["question"]);
        // Byte for byte as the request carries it, either key order of serde_json.
        let keys: Vec<_> = q["criteria"].as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["none", "tab_1", "tab_2", "tab_3", "tab_4", "tab_5"]);
        // The state is the wake question's state: the row's conversation, fitted the app's way.
        let mut c = crate::send::Conversation::default();
        c.append("Ruby", "my laptop is sounding like a jet again", false);
        c.append("Vin", "Want me to pull up what you had open about it?", false);
        c.append("Ruby", "yeah ok so go back to the fan thing, the apple community one", true);
        let mut s = c.snapshot();
        s.working = false;
        let fitted = s.fit_v5(&crate::names::Names::new("Vin", "Ruby"), &q, |t| Ok(t.len() / 3)).unwrap();
        assert_eq!(fitted.request["state"], row["state"]);
    }

    #[test]
    fn at_most_nine_tabs_titles_cleaned() {
        let q = question(&list(14)).unwrap();
        let c = q["criteria"].as_object().unwrap();
        assert_eq!(c.len(), 10, "none + 9");
        assert!(c.contains_key("tab_9") && !c.contains_key("tab_10"));
        assert!(question(&TabList::default()).is_none());
        let mut l = list(1);
        l.tabs[0].title = format!("Line one\nline\ttwo {}", "x".repeat(200));
        let d = question(&l).unwrap()["criteria"]["tab_1"].as_str().unwrap().to_owned();
        assert!(d.starts_with("Line one line two x") && d.ends_with(" (site1.com)") && !d.contains('\n'));
        assert_eq!(d.trim_end_matches(" (site1.com)").chars().count(), MAX_TITLE_CHARS);
        l.tabs[0].title = "   ".into();
        assert_eq!(question(&l).unwrap()["criteria"]["tab_1"], "Untitled (site1.com)");
    }

    fn answer(choice: &str, top: f64, offered: usize) -> Value {
        let keys: Vec<String> = std::iter::once("none".to_owned()).chain((1..=offered).map(|i| format!("tab_{i}"))).collect();
        let rest = (1. - top) / (keys.len() - 1) as f64;
        let p: Map<String, Value> = keys.iter().map(|k| (k.clone(), json!(if k == choice { top } else { rest }))).collect();
        json!({"usage":{"input_tokens":400,"output_tokens":0},"answers":{KEY:{"choice":choice,"probabilities":p}}})
    }

    #[test]
    fn answers_parse_to_a_tab_or_none_and_switch_only_above_the_bar() {
        let a = parse(&answer("tab_3", 0.9, 5), 5).unwrap();
        assert_eq!((a.tab, a.switch()), (Some(3), Some(3)));
        let a = parse(&answer("tab_3", 0.5, 5), 5).unwrap();
        assert_eq!((a.tab, a.switch()), (Some(3), None), "below the bar the agent decides");
        let a = parse(&answer("none", 0.8, 5), 5).unwrap();
        assert_eq!((a.tab, a.switch()), (None, None));
        assert!(parse(&answer("tab_3", 0.9, 5), 4).is_err(), "option set changed");
        let mut v = answer("tab_3", 0.9, 5);
        v["answers"][KEY]["choice"] = json!("tab_2");
        assert!(parse(&v, 5).is_err(), "choice is not the argmax");
        let mut v = answer("tab_3", 0.9, 5);
        v["usage"]["output_tokens"] = json!(1);
        assert!(parse(&v, 5).is_err());
    }

    /// A browser that records what it was asked; `activate` answers from `active_after` (None: the tab is gone).
    struct FakeBrowser {
        list: Option<TabList>,
        activated: std::cell::RefCell<Vec<(String, String)>>,
        answer: Option<String>,
    }
    impl TabSource for FakeBrowser {
        fn read(&self) -> Result<Option<TabList>> {
            Ok(self.list.clone())
        }
        fn activate(&self, window_id: &str, tab_id: &str) -> Result<String> {
            self.activated.borrow_mut().push((window_id.into(), tab_id.into()));
            Ok(self.answer.clone().unwrap_or_else(|| tab_id.into()))
        }
    }
    fn fake(answer: Option<&str>) -> FakeBrowser {
        FakeBrowser { list: Some(list(4)), activated: Default::default(), answer: answer.map(Into::into) }
    }

    #[test]
    fn a_switch_selects_the_tab_by_id_and_reads_it_back() {
        let b = fake(None);
        let seen = b.read().unwrap().unwrap();
        assert_eq!(switch_to(&b, &seen, 3).unwrap(), Switched::Switched);
        assert_eq!(*b.activated.borrow(), [("w1".to_owned(), "3".to_owned())], "by window and tab id, not index");
        // The active tab: nothing is sent.
        let b = fake(None);
        assert_eq!(switch_to(&b, &seen, 1).unwrap(), Switched::AlreadyActive);
        assert!(b.activated.borrow().is_empty());
    }

    #[test]
    fn a_closed_tab_another_active_tab_or_an_unoffered_index_is_an_error() {
        let seen = list(4);
        let e = switch_to(&fake(Some("")), &seen, 2).unwrap_err();
        assert_eq!(e.to_string(), "the tab \"Tab 2\" is no longer open");
        assert!(switch_to(&fake(Some("4")), &seen, 2).is_err(), "read back another tab");
        let b = fake(None);
        assert!(switch_to(&b, &seen, 0).is_err() && switch_to(&b, &seen, 5).is_err());
        let many = list(12);
        assert!(switch_to(&b, &many, 10).is_err(), "only the nine offered tabs");
        assert!(b.activated.borrow().is_empty());
    }

    /// A switched line leaves the pending speech (no later wake carries it) but stays in the conversation, and the
    /// agent is not marked working.
    #[test]
    fn a_handled_line_leaves_pending_speech_only() {
        let mut c = crate::send::Conversation::default();
        let seq = c.append("User", "show me the map", true);
        c.handled(seq);
        let s = c.snapshot();
        assert!(s.pending.is_empty() && !s.working);
        assert_eq!(s.turns.last().unwrap().text, "show me the map");
    }

    #[test]
    fn the_fit_carries_only_the_tab_question() {
        let mut c = crate::send::Conversation::default();
        c.append("User", "show me the map", true);
        let f = fit(&c.snapshot(), &list(3), |t| Ok(t.len() / 3)).unwrap();
        let qs = f.request["questions"].as_object().unwrap();
        assert_eq!(qs.keys().collect::<Vec<_>>(), [KEY]);
        assert!(f.request["state"].as_str().unwrap().ends_with("\nUser: show me the map"));
        assert!(fit(&c.snapshot(), &TabList::default(), |t| Ok(t.len())).is_err());
    }
}
