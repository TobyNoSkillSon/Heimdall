//! ---- night1206 fallback ---- The local relay's rule, pure (bug note 2026-12-06T13-26-58, point 3).
use super::*;

fn h(instance: &str, model: &str) -> Harness { Harness { instance: instance.into(), driver: instance.into(), name: instance.into(), model: model.into() } }

#[test]
fn a_local_model_is_one_of_opencodes_local_providers_on_an_opencode_instance() {
    assert!(is_local("opencode", "heimdall-custom/qwen-4-35b-8bit"));
    assert!(is_local("opencode_work", "ollama/qwen3:32b"));
    assert!(is_local("opencode", "lmstudio/qwen"));
    assert!(!is_local("opencode", "opencode/big-pickle"), "OpenCode's own free model is the cloud");
    assert!(!is_local("opencode", "opencode-go/kimi-k3"));
    assert!(!is_local("opencode", "anthropic/claude-haiku"));
    assert!(!is_local("claudeAgent", "heimdall-custom/qwen"), "only through OpenCode");
    assert!(!is_local("opencode", "heimdall-custom/"));
    assert!(!is_local("opencode", "qwen"));
    assert_eq!(local_choice(Some("heimdall-custom/qwen"), Some("opencode")), Some("heimdall-custom/qwen"));
    assert_eq!(local_choice(Some("heimdall-custom/qwen"), None), Some("heimdall-custom/qwen"));
    assert_eq!(local_choice(Some("heimdall-custom/qwen"), Some("claudeAgent")), None);
    assert_eq!(local_choice(Some("claude-opus-5-5"), Some("claudeAgent")), None);
    assert_eq!(local_choice(None, Some("opencode")), None);
}

/// The start tries only the chosen local model: never another harness, nor the OpenCode instance on another model
/// (T3 not listing the chosen one gives the instance's first model, which may be a cloud one).
#[test]
fn a_local_start_holds_back_every_other_harness() {
    let list = vec![h("opencode", "heimdall-custom/qwen"), h("claudeAgent", "claude-a"), h("codex", "codex-a")];
    let (now, later) = split(list, "heimdall-custom/qwen");
    assert_eq!(now, [h("opencode", "heimdall-custom/qwen")]);
    assert_eq!(later.iter().map(|h| h.instance.as_str()).collect::<Vec<_>>(), ["claudeAgent", "codex"]);
    let (now, later) = split(vec![h("opencode", "opencode/big-pickle"), h("codex", "codex-a")], "heimdall-custom/qwen");
    assert!(now.is_empty());
    assert_eq!(later.len(), 2);
}

/// One ask per stall; a wait keeps waiting with no second ask; the local model answering ends the stall.
#[test]
fn the_hold_asks_once_per_stall_and_a_wait_is_never_asked_again() {
    let mut hold = Hold::default();
    let Next::Ask(id) = hold.stalled(1, true, vec![h("codex", "codex-a")]) else { panic!("asked") };
    assert!(id.starts_with(PREFIX) && id.starts_with(crate::emergency_recovery::PREFIX), "its answers take the recovery cards' path");
    assert_eq!(hold.open_card(), Some(id.as_str()));
    assert_eq!(hold.stalled(2, true, vec![]), Next::Wait, "the open card is not asked again");
    assert_eq!(hold.answer("relay-recovery:local-0", KEEP_WAITING), None, "a stale card answers nothing");
    assert_eq!(hold.answer(&id, KEEP_WAITING), Some(Answer::Wait));
    assert!(hold.waiting() && !hold.cloud_ok());
    assert_eq!(hold.answer(&id, USE_CLOUD), None, "a wait is the answer for this stall");
    for t in 3..6 { assert_eq!(hold.stalled(t, true, vec![h("codex", "codex-a")]), Next::Wait); }
    assert_eq!(hold.recovered(), None, "nothing open to put away");
    assert!(matches!(hold.stalled(7, true, vec![]), Next::Ask(_)), "a new stall asks again");
    // A closed card is a wait: silence never sends anything to the cloud.
    let mut hold = Hold::default();
    let Next::Ask(id) = hold.stalled(1, true, vec![]) else { panic!() };
    assert_eq!(hold.answer(&id, ""), Some(Answer::Wait));
    // Nothing to offer: no question.
    assert_eq!(Hold::default().stalled(1, false, vec![]), Next::Wait);
    // The local model answers while the card is up: it is put away.
    let mut hold = Hold::default();
    let Next::Ask(id) = hold.stalled(1, true, vec![]) else { panic!() };
    assert_eq!(hold.recovered(), Some(id));
}

/// A yes is remembered: it hands over what the stall held back, and every later stall falls back without asking.
#[test]
fn a_yes_is_remembered_and_later_stalls_fall_back_by_themselves() {
    let mut hold = Hold::default();
    let Next::Ask(id) = hold.stalled(1, true, vec![h("claudeAgent", "claude-a")]) else { panic!() };
    assert_eq!(hold.answer(&id, USE_CLOUD), Some(Answer::Cloud(vec![h("claudeAgent", "claude-a")])));
    assert!(hold.cloud_ok() && hold.open_card().is_none());
    for t in 2..5 { assert_eq!(hold.stalled(t, true, vec![]), Next::Fallback); }
    let mut remembered = Hold::default();
    remembered.set_cloud_ok(true);
    assert_eq!(remembered.stalled(1, true, vec![]), Next::Fallback);
}

#[test]
fn the_card_is_one_standing_question_with_two_answers() {
    let c = card("relay-recovery:local-5", 5);
    let Some(NoticeAction::Ask { request_id, questions, countdown, expires_ms }) = c.action else { panic!("an ask") };
    assert_eq!((request_id.as_str(), countdown), ("relay-recovery:local-5", false));
    assert!(expires_ms > 5 + 24 * 3_600_000);
    assert_eq!(questions[0].text, QUESTION);
    assert!(QUESTION.chars().count() <= agent::mcp_contract::QUESTION_CHARS);
    let labels: Vec<&str> = questions[0].options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(labels, [USE_CLOUD, KEEP_WAITING]);
    assert!(labels.iter().all(|l| l.chars().count() <= agent::mcp_contract::OPTION_CHARS));
    assert!(crate::pipeline::app_owns_card(&c.id), "the app answers it, never the agent's question path");
}
