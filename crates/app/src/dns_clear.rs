//! ---- fix1203 review (opus #5) ---- The way out of a Mac DNS cache stuck on a failure (`agent::net::Phase::DnsStuck`).
//!
//! 3 Dec 13:00-13:04 and 17:51-18:06: the Mac was online, yet getaddrinfo kept failing for api.anthropic.com from its
//! cache, and the relay waited (rightly: nothing switches). Nothing ends such a wait but the cache itself, and macOS lets
//! only an administrator flush it. After `OFFER_MS` stuck, the relay's controller (`emergency::network`) says once that
//! it is still holding his words and puts this card on the island: one tap on "Clear the Mac's DNS cache" runs
//! `agent::net::clear_dns_cache_command` through osascript, and macOS asks for his password or Touch ID, which is his
//! consent. No ceremony beyond that prompt. Never run by itself, and never in tests.
// Only the relay-only app's relay (Heimdall T3, the public edition) offers the card; the others only route its answer.
#![cfg_attr(not(feature = "relay-only"), allow(dead_code))]
use ui::agent_notice::{AgentNotice, AskOption, AskQuestion, NoticeAction, NoticeKind};

pub const CARD_PREFIX: &str = "dns-clear:";
pub const NOT_NOW: &str = "Not now";
/// How long the Mac's DNS cache has been stuck before the card is offered.
pub const OFFER_MS: u64 = 3 * 60_000;
/// How long the card stays open.
const CARD_MS: u64 = 30 * 60_000;

/// The one line said when the card is offered.
pub fn line() -> String {
    "The Mac's DNS cache is stuck, so I'm still holding your words. One tap on the island clears it.".into()
}

/// The island card for a cache stuck on `host` since `stuck_ms`, offered at `now_ms`.
pub fn card(host: &str, now_ms: u64) -> AgentNotice {
    let id = format!("{CARD_PREFIX}{now_ms}");
    let text = format!("The Mac's DNS cache is stuck on {host}");
    AgentNotice {
        id: id.clone(),
        text: text.clone(),
        kind: NoticeKind::Warning,
        action: Some(NoticeAction::Ask {
            request_id: id,
            questions: vec![AskQuestion { id: "q1".into(), header: None, text, multi_select: false, allow_other: false, context: None, field: None,
                options: vec![AskOption::label(agent::net::CLEAR_DNS_CACHE), AskOption::label(NOT_NOW)] }],
            expires_ms: now_ms + CARD_MS,
            countdown: false,
        }),
        outcome: None,
        expires_ms: None,
        detail: None,
    }
}

/// Whether the card's answer `choice` asks for the clear.
pub fn wants_clear(choice: &str) -> bool { choice == agent::net::CLEAR_DNS_CACHE }

/// Runs the clear on its own thread (osascript waits for the administrator prompt). Its outcome is logged; the watcher
/// sees the cache answer again at its next look (`agent::net::STUCK_WAIT`).
pub fn clear() {
    if cfg!(test) { return; }
    std::thread::spawn(|| match agent::net::clear_dns_cache_command().status() {
        Ok(s) if s.success() => eprintln!("network: the Mac's DNS cache was cleared"),
        Ok(s) => eprintln!("network: the DNS cache was not cleared ({s}; the prompt was cancelled or refused)"),
        Err(e) => eprintln!("network: the DNS cache clear could not run: {e:#}"),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One tap: the card's first choice is the clear itself, the other only puts it away; it is the app's own card.
    #[test]
    fn the_card_offers_the_clear_as_one_tap_and_is_the_apps_own() {
        let c = card("api.anthropic.com", 1_000);
        assert!(c.id.starts_with(CARD_PREFIX) && c.text.contains("api.anthropic.com"));
        let Some(NoticeAction::Ask { request_id, questions, countdown, .. }) = &c.action else { panic!("a card") };
        assert_eq!(request_id, &c.id);
        assert!(!countdown);
        let labels: Vec<&str> = questions[0].options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, [agent::net::CLEAR_DNS_CACHE, NOT_NOW]);
        assert!(!questions[0].allow_other);
        assert!(wants_clear(agent::net::CLEAR_DNS_CACHE) && !wants_clear(NOT_NOW) && !wants_clear(""));
        assert!(crate::pipeline::app_owns_card(&c.id), "answered by the app, never sent to the agent");
    }
}
