//! The decider switches Ego Lite's tab itself (bug note 2026-11-07T04-49-37, Toby: "switch to the office hardware
//! map", "show me the map"), with no agent turn. Only for a decider that reads tabs (`DeciderModel::reads_tabs`, none
//! shipped yet): for every other one the browser is never read and the wake request is unchanged.
//!
//! On the decider's owner thread, after a wake answer of "send": read the main window's tabs (`heimdall_computer::tabs`,
//! titles and URLs only) and ask the `tab_switch` question (`decide::tabs`). On the live loop, when that line would wake
//! the agent: a picked tab at or above `decide::tabs::SWITCH_BAR` is switched to by its id and read back, and the line
//! is handled; anything else (no pick, below the bar, a failed switch) goes to the agent as before.
use anyhow::Result;
use decide::precision::DeciderModel;
use decide::send::{Choice, Fitted, Prediction};
use decide::tabs::{Switched, Tab, TabAnswer, TabList, TabSource};
use serde_json::{json, Value};

/// Ego Lite through its AppleScript dictionary.
pub(super) struct EgoLite;
impl TabSource for EgoLite {
    fn read(&self) -> Result<Option<TabList>> {
        Ok(heimdall_computer::tabs::read()?.map(|r| TabList {
            window_id: r.window_id,
            active: r.active,
            tabs: r.tabs.into_iter().map(|(id, title, url)| Tab { id, title, url }).collect(),
        }))
    }
    fn activate(&self, window_id: &str, tab_id: &str) -> Result<String> {
        heimdall_computer::tabs::activate(window_id, tab_id)
    }
}

/// The tab question asked after one wake answer: the tabs the decider saw and its answer.
pub struct TabRound {
    pub list: TabList,
    pub result: Result<(Fitted, TabAnswer)>,
}

/// The owner thread's step after the wake answer: the tab round, or None (a decider that does not read tabs, a wake
/// answer that is not "send", the browser not running or without tabs). `ask` asks the decider.
pub(super) fn round(
    model: Option<DeciderModel>,
    wake: &Result<(Fitted, Prediction)>,
    source: &dyn TabSource,
    ask: impl FnOnce(&TabList) -> Result<(Fitted, TabAnswer)>,
) -> Option<TabRound> {
    round_if(model.is_some_and(DeciderModel::reads_tabs), wake, source, ask)
}
fn round_if(
    reads_tabs: bool,
    wake: &Result<(Fitted, Prediction)>,
    source: &dyn TabSource,
    ask: impl FnOnce(&TabList) -> Result<(Fitted, TabAnswer)>,
) -> Option<TabRound> {
    if !reads_tabs {
        return None;
    }
    let Ok((_, prediction)) = wake else { return None };
    if prediction.choice != Choice::Send {
        return None;
    }
    let list = source.read().ok().flatten().filter(|l| !l.offered().is_empty())?;
    let result = ask(&list);
    Some(TabRound { list, result })
}

/// The live loop's step for a line that would wake the agent: switch when the decider picked a tab above the bar.
/// Returns whether the line was handled by the switch, and the decision record's `tab_switch` evidence.
pub(super) fn act(round: &TabRound, source: &dyn TabSource) -> (bool, Value) {
    let offered: Vec<Value> = round.list.offered().iter().map(|t| json!({"id":t.id,"title":t.title,"url":t.url})).collect();
    let mut evidence = json!({"window":round.list.window_id,"active":round.list.active,"tabs":offered});
    let answer = match &round.result {
        Ok((fitted, answer)) => {
            evidence["prompt"] = fitted.request.clone();
            evidence["answer"] = json!(answer.tab);
            evidence["probability"] = json!(answer.probability);
            evidence["probabilities"] = json!(answer.probabilities);
            answer
        }
        Err(e) => {
            evidence["outcome"] = json!("error");
            evidence["error"] = json!(format!("{e:#}"));
            return (false, evidence);
        }
    };
    let Some(index) = answer.switch() else {
        evidence["outcome"] = json!(if answer.tab.is_some() { "below_bar" } else { "none" });
        return (false, evidence);
    };
    match decide::tabs::switch_to(source, &round.list, index) {
        Ok(done) => {
            evidence["outcome"] = json!(match done { Switched::Switched => "switched", Switched::AlreadyActive => "already_active" });
            (true, evidence)
        }
        Err(e) => {
            evidence["outcome"] = json!("switch_failed");
            evidence["error"] = json!(format!("{e:#}"));
            (false, evidence)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    struct Fake {
        list: Option<TabList>,
        reads: Cell<usize>,
        activated: RefCell<Vec<String>>,
        gone: bool,
    }
    impl TabSource for Fake {
        fn read(&self) -> Result<Option<TabList>> {
            self.reads.set(self.reads.get() + 1);
            Ok(self.list.clone())
        }
        fn activate(&self, _window: &str, tab: &str) -> Result<String> {
            self.activated.borrow_mut().push(tab.into());
            Ok(if self.gone { String::new() } else { tab.into() })
        }
    }
    fn fake(gone: bool) -> Fake {
        let tabs = [("t1", "Inbox - Gmail", "https://mail.google.com/"), ("t2", "Office hardware - Google Maps", "https://www.google.com/maps/@52.4,16.9"), ("t3", "PR #812 | GitHub", "https://github.com/x/y/pull/812")];
        Fake {
            list: Some(TabList { window_id: "w".into(), active: 1, tabs: tabs.iter().map(|(i, t, u)| Tab { id: (*i).into(), title: (*t).into(), url: (*u).into() }).collect() }),
            reads: Cell::new(0),
            activated: RefCell::new(vec![]),
            gone,
        }
    }
    fn wake(choice: Choice) -> Result<(Fitted, Prediction)> {
        let mut c = decide::send::Conversation::default();
        c.append("User", "switch to the office hardware map", true);
        let fitted = c.snapshot().fit(|t| Ok(t.len() / 3))?;
        Ok((fitted, Prediction { choice, probabilities: Default::default(), input_tokens: 0, output: json!({}), ack: None }))
    }
    fn answer(tab: Option<usize>, p: f32) -> Result<(Fitted, TabAnswer)> {
        let (fitted, _) = wake(Choice::Send)?;
        Ok((fitted, TabAnswer { tab, probability: p, probabilities: Default::default(), input_tokens: 10 }))
    }

    /// Every shipped decider (V8 the default): the browser is never read and the tab question never asked, so the wake
    /// request it gets is the one it gets without the feature.
    #[test]
    fn a_decider_that_does_not_read_tabs_never_reads_the_browser() {
        for model in DeciderModel::ALL {
            assert!(!model.reads_tabs(), "{model:?}");
            let f = fake(false);
            let r = round(Some(model), &wake(Choice::Send), &f, |_| panic!("asked {model:?} the tab question"));
            assert!(r.is_none() && f.reads.get() == 0, "{model:?}");
        }
        let f = fake(false);
        assert!(round(None, &wake(Choice::Send), &f, |_| panic!("no decider running")).is_none());
        assert_eq!(f.reads.get(), 0);
    }

    #[test]
    fn a_tab_reading_decider_is_asked_only_after_send() {
        let f = fake(false);
        for choice in [Choice::Wait, Choice::NotForHeimdall] {
            assert!(round_if(true, &wake(choice), &f, |_| panic!("asked after {choice:?}")).is_none());
        }
        assert_eq!(f.reads.get(), 0);
        assert!(round_if(true, &Err(anyhow::anyhow!("decider failed")), &f, |_| panic!()).is_none());
        let r = round_if(true, &wake(Choice::Send), &f, |l| { assert_eq!(l.tabs.len(), 3); answer(Some(2), 0.9) }).unwrap();
        assert_eq!(r.list.window_id, "w");
        // No browser or no tabs: not asked.
        let none = Fake { list: None, ..fake(false) };
        assert!(round_if(true, &wake(Choice::Send), &none, |_| panic!()).is_none());
        let empty = Fake { list: Some(TabList::default()), ..fake(false) };
        assert!(round_if(true, &wake(Choice::Send), &empty, |_| panic!()).is_none());
    }

    #[test]
    fn a_confident_pick_switches_and_handles_the_line() {
        let f = fake(false);
        let r = TabRound { list: f.list.clone().unwrap(), result: answer(Some(2), 0.9) };
        let (handled, ev) = act(&r, &f);
        assert!(handled);
        assert_eq!(ev["outcome"], "switched");
        assert_eq!(*f.activated.borrow(), ["t2"]);
        assert_eq!(ev["tabs"][1]["title"], "Office hardware - Google Maps");
        assert!(ev["prompt"]["questions"].is_object());
        // The tab already shown: handled, nothing sent to the browser.
        let f = fake(false);
        let (handled, ev) = act(&TabRound { list: f.list.clone().unwrap(), result: answer(Some(1), 0.9) }, &f);
        assert!(handled && ev["outcome"] == "already_active" && f.activated.borrow().is_empty());
    }

    #[test]
    fn anything_else_goes_to_the_agent() {
        let cases: [(Result<(Fitted, TabAnswer)>, bool, &str); 4] = [
            (answer(None, 0.95), false, "none"),
            (answer(Some(2), 0.4), false, "below_bar"),
            (Err(anyhow::anyhow!("tab switch preempted")), false, "error"),
            (answer(Some(3), 0.9), true, "switch_failed"),
        ];
        for (result, gone, outcome) in cases {
            let f = fake(gone);
            let (handled, ev) = act(&TabRound { list: f.list.clone().unwrap(), result }, &f);
            assert!(!handled, "{outcome}");
            assert_eq!(ev["outcome"], outcome);
        }
    }
}
