//! ---- night1206 fallback ---- (bug note 2026-12-06T13-26-58, point 3) A local relay never goes to the cloud by
//! itself. morgen, 6 Dec: "its using some random models in open code": when his local Qwen through OpenCode stalled,
//! the relay could quietly start on another T3 harness (Claude, Codex) or on the instance's first model (an OpenCode
//! cloud or free model). Heimdall's background jobs already refuse this for a Custom model
//! (`background_fallback::falls_back`); the relay did not.
//!
//! The user's rule, 6 Dec 13:16–13:26: with a local model chosen, never go to the cloud automatically. Ask once whether to
//! use a cloud model or keep waiting for the local one. A yes is remembered (`Settings::local_cloud_fallback`) and from
//! then on the relay falls back by itself without asking; a wait keeps waiting, with no second ask for the same stall.
//!
//! Pure: what counts as a local choice, which of a start's harnesses it may try, and the one ask per stall (`Hold`).
//! The relay's controller (`emergency.rs` start and offer, `emergency_outage.rs` scan, card and countdown) applies it.
use agent::emergency::Harness;
use ui::agent_notice::{AgentNotice, AskOption, AskQuestion, NoticeAction, NoticeKind};

/// The card's request id prefix: under the recovery cards' own (`emergency_recovery::PREFIX`), so its answers reach
/// the controller by the same path (`pipeline/actions.rs`, `app_owns_card`).
pub const PREFIX: &str = "relay-recovery:local-";
/// The question, its two answers, and the line said with it.
pub const QUESTION: &str = "Your local model isn't answering. Use a cloud model meanwhile, or keep waiting?";
pub const USE_CLOUD: &str = "Use a cloud model";
pub const KEEP_WAITING: &str = "Keep waiting";
pub const LINE: &str = "Your local model isn't answering. Should I use a cloud model meanwhile, or keep waiting? It's on the card.";
/// The card stays until answered or the local model answers (no countdown: silence never sends anything to the cloud).
pub const STANDING_MS: u64 = 30 * 24 * 60 * 60_000;
/// OpenCode providers that run on this Mac or the private network: Heimdall's Custom provider (an endpoint the user
/// pasted, which `background_fallback` already treats as local) and the usual local servers.
pub const LOCAL_PROVIDERS: &[&str] = &[crate::custom_opencode::PROVIDER_ID, "ollama", "lmstudio", "llama.cpp", "llamacpp", "llama-cpp", "mlx", "omlx", "vllm", "local"];

/// Whether a T3 model id is a local one: `<provider>/<model>` with a local OpenCode provider.
pub fn is_local_model(model: &str) -> bool {
    model.split_once('/').is_some_and(|(p, m)| !m.is_empty() && LOCAL_PROVIDERS.contains(&p.to_ascii_lowercase().as_str()))
}
/// Whether a route (T3 instance and model) runs a local model: one of OpenCode's local providers on an OpenCode instance.
pub fn is_local(instance: &str, model: &str) -> bool { t3::harness::app_of(instance) == "opencode" && is_local_model(model) }

/// Relay mode's choice when it is a local model (Agent ▸ Model on an OpenCode local provider): the model id.
pub fn local_choice<'a>(model: Option<&'a str>, account: Option<&str>) -> Option<&'a str> {
    let m = model.filter(|m| is_local_model(m))?;
    account.is_none_or(|a| t3::harness::app_of(a) == "opencode").then_some(m)
}

/// A start's harnesses split for a local choice: the chosen model's own (tried now) and every other (the cloud, or the
/// local instance on another model because T3 did not list the chosen one), which only a yes may start.
pub fn split(list: Vec<Harness>, model: &str) -> (Vec<Harness>, Vec<Harness>) {
    list.into_iter().partition(|h| h.model == model && is_local(&h.instance, &h.model))
}

/// What the controller does when the local relay stalls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// The remembered yes: fall back by itself, as for any other relay.
    Fallback,
    /// Ask now, with this card id.
    Ask(String),
    /// Asked already in this stall (the card is open, or the answer was to wait): keep waiting, say nothing new.
    Wait,
}
/// An answer to the card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Yes, remembered: what the stalled start held back, to start now (empty in an outage: it scans again).
    Cloud(Vec<Harness>),
    /// Keep waiting (or the card was closed): no cloud, and no second ask in this stall.
    Wait,
}

/// The one ask per stall, and the remembered yes.
#[derive(Clone, Debug, Default)]
pub struct Hold {
    cloud_ok: bool,
    stall: Option<Stall>,
}
#[derive(Clone, Debug)]
struct Stall { request_id: String, waiting: bool, cloud: Vec<Harness> }

impl Hold {
    /// The remembered yes (`Settings::local_cloud_fallback`).
    pub fn cloud_ok(&self) -> bool { self.cloud_ok }
    pub fn set_cloud_ok(&mut self, on: bool) { self.cloud_ok = on; }
    /// The local relay stalled; `cloud`: what a yes would start (the stalled start's held-back harnesses, or empty when
    /// the caller finds its own). `can`: there is a cloud model to offer at all (nothing to offer is no question).
    pub fn stalled(&mut self, now_ms: u64, can: bool, cloud: Vec<Harness>) -> Next {
        if self.cloud_ok { return Next::Fallback; }
        if let Some(s) = self.stall.as_mut() {
            if !cloud.is_empty() { s.cloud = cloud; }
            return Next::Wait;
        }
        if !can { return Next::Wait; }
        let request_id = format!("{PREFIX}{now_ms}");
        self.stall = Some(Stall { request_id: request_id.clone(), waiting: false, cloud });
        Next::Ask(request_id)
    }
    /// The card answered (`label` empty: closed). `None`: not this stall's card (a stale one).
    pub fn answer(&mut self, request_id: &str, label: &str) -> Option<Answer> {
        let s = self.stall.as_mut().filter(|s| s.request_id == request_id && !s.waiting)?;
        if label == USE_CLOUD {
            let cloud = std::mem::take(&mut s.cloud);
            self.stall = None;
            self.cloud_ok = true;
            return Some(Answer::Cloud(cloud));
        }
        s.waiting = true;
        s.cloud.clear();
        Some(Answer::Wait)
    }
    /// The local model answered: the stall is over (a later one asks again unless the yes is remembered). The open
    /// card's id, to put away.
    pub fn recovered(&mut self) -> Option<String> {
        self.stall.take().filter(|s| !s.waiting).map(|s| s.request_id)
    }
    /// The card still waiting for an answer.
    pub fn open_card(&self) -> Option<&str> { self.stall.as_ref().filter(|s| !s.waiting).map(|s| s.request_id.as_str()) }
    /// He chose to wait in this stall.
    pub fn waiting(&self) -> bool { self.stall.as_ref().is_some_and(|s| s.waiting) }
}

/// The card: the question and its two answers, standing (no countdown).
pub fn card(request_id: &str, now_ms: u64) -> AgentNotice {
    let option = |label: &str| AskOption { label: label.into(), description: None, grant: vec![] };
    AgentNotice {
        id: request_id.into(),
        text: QUESTION.into(),
        kind: NoticeKind::Warning,
        action: Some(NoticeAction::Ask {
            request_id: request_id.into(),
            questions: vec![AskQuestion { id: "q1".into(), header: None, text: QUESTION.into(), multi_select: false, allow_other: false, context: None, field: None,
                options: vec![option(USE_CLOUD), option(KEEP_WAITING)] }],
            expires_ms: now_ms + STANDING_MS,
            countdown: false,
        }),
        outcome: None,
        expires_ms: None,
        detail: None,
    }
}
/// The waiting line after "Keep waiting" (the controller's waiting line id, so it replaces the quota's).
pub fn waiting() -> AgentNotice { crate::emergency_local::waiting_for("your local model", "it isn't answering yet") }

#[cfg(test)]
#[path = "local_fallback_tests.rs"]
mod tests;
