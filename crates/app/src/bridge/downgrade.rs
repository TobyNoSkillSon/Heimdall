//! The built-in agent's side of bug note 2026-11-14T17-22-39: each assistant message Pi settles is compared with the
//! model it asked for (`agent::downgrade`). The first difference is said once; the trigger is dropped from the session
//! at the reload that follows (`agent::downgrade::apply_pending`, under the session lock); a second difference within
//! a few turns asks the user instead. The relay's side is in `crate::emergency` (`relay_served`).
use super::Tools;
use agent::downgrade::{self as dg, Step};
use serde_json::Value;
use std::{path::Path, sync::Mutex};

/// One guard for the built-in agent per process: its turns are one conversation.
static GUARD: Mutex<dg::Guard> = Mutex::new(dg::Guard::new());

fn say(tools: &Tools, line: &str, op: &str) {
    let Ok(permit) = tools.agent_enabled.permit() else { eprintln!("downgrade: not said: the agent is off"); return };
    if let Err(e) = tools.mcp_actions.say(tools, line, "en", op, &permit) { eprintln!("downgrade: not said: {e:#}"); }
}

/// What one settled assistant message asks for: `Recover` arms the recovery and asks for the reload.
pub(super) fn step(guard: &Mutex<dg::Guard>, message: &Value, session: &Path) -> Option<(Step, String, String, String)> {
    if message["role"] != "assistant" || !matches!(message["stopReason"].as_str(), Some("stop" | "length" | "toolUse")) { return None; }
    let mut guard = guard.lock().unwrap();
    match dg::pi_served(message) {
        None => {
            if message["stopReason"] != "toolUse" { guard.matched(); }
            None
        }
        Some((asked, served)) => {
            // Review 19 Nov (S7): only a lower tier recovers; another answering model is a turn like any other.
            let step = guard.served(&asked, &served, dg::armed(session));
            if dg::judge(&asked, &served) != dg::Served::Lower && message["stopReason"] != "toolUse" { guard.matched(); }
            Some((step, message["provider"].as_str().unwrap_or_default().to_owned(), asked, served))
        }
    }
}

/// The supervisor's hook for Pi's `message_end` (never while the relay acts: Pi is only the record then).
pub(super) fn pi_message(tools: &Tools, message: &Value, session: &Path) {
    let Some((step, provider, asked, served)) = step(&GUARD, message, session) else { return };
    eprintln!("downgrade: {} served {served} for {asked} ({step:?})", dg::provider_name(&provider));
    match step {
        Step::Nothing => {}
        Step::Recover => {
            let dropped = dg::trigger_text(session);
            if let Err(e) = dg::arm(session, &dg::recovery_note(&provider, &asked, &served)) {
                eprintln!("downgrade: recovery not armed: {e:#}");
                return;
            }
            say(tools, &dg::announcement(&provider, &asked, &served, dropped.as_deref()), &format!("downgrade:{}", agent::now_ms()));
            match tools.agent_enabled.permit() {
                Ok(permit) => if let Err(e) = tools.reload(dg::RELOAD_REASON, &permit) { eprintln!("downgrade: reload not queued: {e:#}"); },
                // Agent off: its next start applies the armed recovery.
                Err(_) => {}
            }
        }
        Step::Ask => say(tools, &dg::again(&provider, &asked, &served), &format!("downgrade-again:{}", agent::now_ms())),
        Step::Note => say(tools, &dg::other_model(&provider, &asked, &served), &format!("downgrade-other:{}", agent::now_ms())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_rerouted_message_recovers_once_and_its_own_turn_does_not_count_twice() {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join("session.jsonl");
        let guard = Mutex::new(dg::Guard::new());
        let fable = json!({"role":"assistant","model":"claude-fable-5-2","stopReason":"stop","provider":"anthropic"});
        assert_eq!(step(&guard, &fable, &session), None);
        let opus = json!({"role":"assistant","model":"claude-fable-5-2","responseModel":"claude-opus-5-5","stopReason":"toolUse","provider":"anthropic"});
        let (s, provider, asked, served) = step(&guard, &opus, &session).unwrap();
        assert_eq!((s, provider.as_str(), asked.as_str(), served.as_str()), (Step::Recover, "anthropic", "claude-fable-5-2", "claude-opus-5-5"));
        dg::arm(&session, "note").unwrap();
        // The same turn goes on rerouted before the reload: the same trigger, nothing more.
        assert_eq!(step(&guard, &opus, &session).unwrap().0, Step::Nothing);
        std::fs::remove_file(dir.path().join(dg::PENDING_FILE)).unwrap();
        // After the fresh start, rerouted again at once: the user is asked.
        assert_eq!(step(&guard, &opus, &session).unwrap().0, Step::Ask);
        // Review 19 Nov (S7): a local server's own id, or a higher tier, never recovers. An unranked pair is said once;
        // a ranked one that is not lower is only logged.
        let fresh = Mutex::new(dg::Guard::new());
        let local = json!({"role":"assistant","model":"qwen3.8-27b","responseModel":"/Users/me/models/qwen3.8-27b-mlx","stopReason":"stop","provider":"omlx"});
        assert_eq!(step(&fresh, &local, &session).unwrap().0, Step::Note);
        assert_eq!(step(&fresh, &local, &session).unwrap().0, Step::Nothing, "said once");
        let higher = json!({"role":"assistant","model":"claude-sonnet-5-5","responseModel":"claude-opus-5-5","stopReason":"stop","provider":"anthropic"});
        assert_eq!(step(&fresh, &higher, &session).unwrap().0, Step::Nothing);
        let older = json!({"role":"assistant","model":"claude-opus-5-5","responseModel":"claude-opus-5","stopReason":"stop","provider":"anthropic"});
        assert_eq!(step(&fresh, &older, &session).unwrap().0, Step::Nothing, "the same tier is not a lower tier");
        // Those turns count as ordinary ones: a lower tier afterwards is a first recovery, not "again".
        let lower = json!({"role":"assistant","model":"claude-fable-5-2","responseModel":"claude-haiku-5-5","stopReason":"stop","provider":"anthropic"});
        assert_eq!(step(&fresh, &lower, &session).unwrap().0, Step::Recover);
        assert!(!dg::armed(&session));
        // An error or aborted message is no evidence either way.
        assert_eq!(step(&guard, &json!({"role":"assistant","model":"a","responseModel":"b","stopReason":"error"}), &session), None);
    }
}
