//! ---- night1201 network ---- The relay while the internet is down (bug note 2026-11-30T16-06-00).
//!
//! 30 Nov 15:47-16:02: every relay run failed with "Can't reach the API server (ENOTFOUND)". Heimdall checked every
//! account, showed switch cards and said "did not answer", while nothing was wrong with any account; Toby switched models
//! by hand and asked why. Toby's expectation, in the note: Heimdall knows it is the network, holds his words, says so
//! once, and the moment api.anthropic.com answers again puts the held words into the same relay thread within seconds,
//! with their context, with no switch and no card.
//!
//! The harness engine holds the relay (`t3::harness::NetHold`: no retry, no outage, no account check) and says after
//! every pass where the hold stands (`Emergency::relay_net`). Here, the controller:
//! - on a hold, says one line ("The network is down; I'll carry on when it's back.") and keeps every input, Toby's words
//!   and the wakes, in order. The same happens when an input arrives while the relay's own provider's host is known
//!   down (`agent::net::for_name` of its instance; review 1201 #1) before any relay run failed;
//! - once the host answers, sends one message into the same thread: what happened with its times, then every held input
//!   with its time, the failed run's own input first. That message is the failed run's one resume. The engine hears it
//!   (`t3::harness::network_resumed`). A failure that reads as a drop while the host answers (a timeout, a reset) is
//!   never held: the engine handles it as any failure (review 1201 #3).
use super::*;
use t3::harness::NetHold;

/// The one line said when the relay starts waiting for the network (the brief's words).
pub const DOWN_LINE: &str = "The network is down; I'll carry on when it's back.";
/// The held input's kind once the network is back: everything held, in one message (`label`, `from_user`).
pub const HELD_KIND: &str = "held";

/// The controller's side of a wait for the network.
#[derive(Default)]
pub struct NetLive {
    hold: Option<Held>,
    /// The failed run the last wait ended with: the engine's word on it that crosses this controller's resume (its next
    /// pass may come before it heard) changes nothing, so the run is resumed once.
    resumed_run: Option<String>,
    /// ---- fix1203 net ---- A start of the chosen relay waits for its host (`start_waits_for_network`); said once.
    start_told: bool,
    /// ---- fix1203 review (opus #1) ---- The relay whose start failed as the network would make it fail: the start
    /// waits for its host too, whichever account relay mode names.
    start_host: Option<String>,
    /// ---- fix1203 review (opus #5) ---- The stuck DNS cache (its `Episode::stuck_ms`) the clear was offered for.
    dns_offered: Option<u64>,
    /// ---- fix1203 review 2 (#1) ---- The chosen relay's starts failing with no account reason while its host answers:
    /// retried on the same harness and thread with the engine's backoff (`start_retry_later`).
    start_failing: Option<StartFailing>,
}
/// ---- fix1203 review 2 (#1) ---- One streak of failed starts: whose, since when, the last one, how many retries.
struct StartFailing { instance: String, since_ms: u64, last_ms: u64, tries: u32 }
/// The engine's backoff for a failing start (`t3::harness::FAILING_*`), shorter in tests.
const START_FAIL_FIRST_MS: u64 = if cfg!(test) { 100 } else { t3::harness::FAILING_FIRST_MS };
const START_FAIL_MAX_MS: u64 = if cfg!(test) { 400 } else { t3::harness::FAILING_MAX_MS };
pub const START_FAIL_LIMIT_MS: u64 = if cfg!(test) { 1_500 } else { t3::harness::FAILING_LIMIT_MS };
const START_FAIL_GAP_MS: u64 = if cfg!(test) { 1_000 } else { t3::harness::FAILING_GAP_MS };
// ---- fix1203 net ----
/// How often a relay start that waits for its host looks again (a read of the watcher's state, nothing on the network).
pub const START_POLL_MS: u64 = if cfg!(test) { 50 } else { 2_000 };
/// ---- fix1203 review (opus #1) ---- How long a failed start waits for the watcher's word on its host, and how often it
/// looks (a read of the watcher's state).
pub const VERDICT_MS: u64 = if cfg!(test) { 300 } else { 15_000 };
const VERDICT_POLL_MS: u64 = if cfg!(test) { 20 } else { 250 };
struct Held {
    /// Since when the network is down.
    since_ms: u64,
    /// The relay's run that failed on it, when one did (the engine's hold); `None`: held because the network was known
    /// down before anything went in.
    run: Option<String>,
}

impl Emergency {
    /// The engine's word on the relay's wait for the network after each pass (`Msg::Net`).
    pub fn relay_net(&self, thread: String, hold: Option<NetHold>) { self.send(Msg::Net(thread, hold)); }
    // ---- fix1203 net ----
    /// The network as `instance`'s provider host sees it; `None` for a provider with no host of its own.
    pub(super) fn net_state_for(&self, instance: &str) -> Option<agent::net::State> {
        let provider = agent::net::Provider::of(instance)?;
        // Tests set each provider's state here; the process-wide one is left to the watcher's own tests (another test's
        // job may have suspected it, with no watcher to settle it).
        #[cfg(test)]
        return Some(self.test_nets.lock().unwrap().get(&provider).copied().unwrap_or_default());
        #[cfg(not(test))]
        Some(agent::net::of(provider).state())
    }
    // ---- fix1203 review (opus #1, neon #2) ----
    /// What the watcher says of `instance`'s host for a failure at `failed_ms` (it is asked to look when nothing passed
    /// since); `None`: a provider with no host of its own.
    fn net_seen(&self, instance: &str, failed_ms: u64) -> Option<agent::net::Seen> {
        let provider = agent::net::Provider::of(instance)?;
        #[cfg(test)]
        {
            let _ = provider;
            let s = self.net_state_for(instance)?;
            return Some(match s.phase {
                agent::net::Phase::Up => agent::net::Seen::Up,
                agent::net::Phase::Checking => agent::net::Seen::Checking,
                _ => agent::net::Seen::Down(s.since_ms.unwrap_or(failed_ms)),
            });
        }
        #[cfg(not(test))]
        Some(agent::net::of(provider).seen(failed_ms, agent::now_ms()))
    }
    /// Whether `instance`'s host answered after a failure at `failed_ms`, the Mac online: waits up to `VERDICT_MS` for
    /// the watcher's word; still being checked then is not up.
    pub(super) async fn host_up_after(&self, instance: &str, failed_ms: u64) -> bool {
        let until = agent::now_ms() + VERDICT_MS;
        loop {
            if agent::net::mac_offline() { return false; }
            match self.net_seen(instance, failed_ms) {
                None | Some(agent::net::Seen::Up) => return true,
                Some(agent::net::Seen::Down(_)) => return false,
                Some(agent::net::Seen::Checking) => {}
            }
            if agent::now_ms() >= until { return false; }
            tokio::time::sleep(Duration::from_millis(VERDICT_POLL_MS)).await;
        }
    }
    // ---- end fix1203 review ----
    /// Whether a relay failure with text `text` is the network's to answer, never its account's (bug notes
    /// 2026-12-03T18-42-21, 2026-12-03T13-16-21): its text reads as a drop, or the Mac is offline, or the relay's
    /// provider host is being checked, is down or the Mac's DNS cache is stuck on it.
    pub(super) fn network_suspect(&self, text: &str) -> bool {
        let instance = self.state.lock().unwrap().route.as_ref().map(|r| r.instance.clone());
        agent::net::is_network_drop(text) || agent::net::mac_offline()
            || instance.and_then(|i| self.net_state_for(&i)).is_some_and(|s| s.phase != agent::net::Phase::Up)
    }
    // ---- end fix1203 net ----
}

impl Running {
    /// The relay waits for the network now: nothing goes into it.
    pub(super) fn net_held(&self) -> bool { self.net.hold.is_some() }
    /// Starts (or joins) a wait for the network since `since_ms`; said once per wait.
    pub(super) fn net_enter(&mut self, since_ms: u64, run: Option<String>) {
        match self.net.hold.as_mut() {
            Some(h) => {
                h.since_ms = h.since_ms.min(since_ms);
                if run.is_some() { h.run = run; }
            }
            None => {
                eprintln!("emergency: the network is down; the relay waits for it and every input is kept");
                self.net.hold = Some(Held { since_ms, run });
                self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: "Network down · your words are kept".into() });
                self.side.say(DOWN_LINE);
            }
        }
    }
    /// The engine's word on the relay's wait for the network (`t3::harness::Harness::net_hold`), after every pass.
    pub(super) async fn relay_net(&mut self, thread: String, hold: Option<NetHold>) {
        let s = self.em.state.lock().unwrap().clone();
        if s.phase != Phase::Covering || s.thread.as_deref() != Some(thread.as_str()) { return; }
        if hold.as_ref().is_some_and(|h| self.net.resumed_run.as_ref() == Some(&h.run)) { return; }
        // ---- fix1203 net ---- an outage still open becomes this wait: its card and countdown go.
        if let Some(h) = hold.as_ref().filter(|_| s.outage.is_some()) { self.outage_to_net_hold(h.since_ms); }
        if hold.is_some() { self.offer_dns_clear(None); }
        match hold {
            // ---- fix1203 review (neon #1) ---- the host already answered after the failed run (the network came back
            // between the engine's pass and this word): no "network is down" is said for a drop that is over.
            Some(h) if h.back_ms.is_none() && self.net.hold.is_none() && self.relay_host_back_since(h.seen_ms) => {
                self.net.hold = Some(Held { since_ms: h.since_ms, run: Some(h.run) });
                self.net_back(&thread, agent::now_ms(), true).await;
            }
            Some(h) if h.back_ms.is_none() => self.net_enter(h.since_ms, Some(h.run)),
            Some(h) => {
                self.net_enter(h.since_ms, Some(h.run.clone()));
                self.net_back(&thread, h.back_ms.unwrap_or_else(agent::now_ms), true).await;
            }
            // Held with no failed run (the network was known down), and it answers again; or the engine's hold ended
            // without this controller (a newer run went on in T3): what was held goes in now. ---- fix1203 review (neon
            // #1) ---- only with the Mac online and the relay's host up: an outage turned hold in the same pass (the Mac
            // offline before the watcher marked the host down) met no engine hold yet, and sent into the dead network.
            None => match &self.net.hold {
                Some(_) if self.relay_host_answers() => self.net_back(&thread, agent::now_ms(), false).await,
                // ---- fix1203 review 2 (#2) ---- only his words held (no failed run): the clear is offered all the same.
                Some(_) => self.offer_dns_clear(None),
                None => {}
            },
        }
    }
    /// An input that arrives while the relay waits for the network, or while the network is known down: kept in order.
    /// True when it was kept.
    pub(super) fn net_input(&mut self, r: &Relayed) -> bool {
        if !self.net_held() {
            // Review 1201 #1: the relay's own provider's host, never Anthropic's for a relay on Codex.
            let Some(net) = self.relay_net_state() else { return false };
            // ---- fix1203 net ---- down, or the Mac's DNS cache stuck on its host.
            if !net.phase.holds() { return false; }
            self.net_enter(net.since_ms.unwrap_or_else(agent::now_ms), None);
        } else if from_user(&r.kind) {
            // Shown, never said again: his words never meet silence, and the wait was said once.
            self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: "Network down · your words are kept".into() });
        }
        true
    }
    /// ---- review 1201 #1 ---- The network as the relay's own provider's host sees it (its route's instance); `None`
    /// when the relay runs on no known provider (nothing is held for the network then).
    pub(super) fn relay_net_state(&self) -> Option<agent::net::State> {
        let instance = self.em.state.lock().unwrap().route.as_ref().map(|r| r.instance.clone())?;
        self.em.net_state_for(&instance)
    }
    /// Whether the relay's own provider's host is confirmed down (or the Mac's DNS cache stuck on it).
    pub(super) fn relay_offline(&self) -> bool { self.relay_net_state().is_some_and(|s| s.phase.holds()) }
    // ---- fix1203 review (neon #1) ----
    /// Whether held words may go in: the Mac is online and the relay's host is up (not down, stuck or being checked).
    pub(super) fn relay_host_answers(&self) -> bool {
        !agent::net::mac_offline() && self.relay_net_state().is_none_or(|s| s.phase == agent::net::Phase::Up)
    }
    /// Whether the relay's host answered a probe at or after `failed_ms` (and the Mac is online).
    fn relay_host_back_since(&self, failed_ms: u64) -> bool {
        !agent::net::mac_offline() && self.relay_net_state().is_some_and(|s| s.phase == agent::net::Phase::Up && s.ok_ms.is_some_and(|ok| ok >= failed_ms))
    }
    // ---- fix1203 net (bug note 2026-12-03T13-16-21) ----
    /// Relay mode starts (Agent on) while the chosen relay's host does not answer (being checked, down, its name stuck
    /// in the Mac's DNS cache) or the Mac is offline: nothing is launched and no other account or app is tried (13:02 on
    /// 3 Dec: off and on during the drop tried a new Claude thread, then Codex, then Antigravity). Words are kept; the
    /// start is tried again every `START_POLL_MS`, and once the host answers it goes back to the same thread (`start`
    /// reuses the chosen account's last thread). True: it waits.
    /// ---- fix1203 review (opus #1, neon #2) ---- With no account named and no last route, the first of the order
    /// ("claude"); a relay whose start failed on the network (`start_failure_waits`) is waited for too.
    pub(super) fn start_waits_for_network(&mut self, options: &Options) -> bool {
        let last = self.em.state.lock().unwrap().last_route.as_ref().map(|r| r.instance.clone());
        let chosen = options.relay_account.clone().or(last).or_else(|| options.order.first().cloned());
        let instance = self.net.start_host.iter().cloned().chain(chosen).find(|i| self.em.net_state_for(i).is_some_and(|s| s.phase != agent::net::Phase::Up))
            .or_else(|| self.net.start_host.clone().or_else(|| options.relay_account.clone()));
        let waits = agent::net::mac_offline() || instance.as_deref().and_then(|i| self.em.net_state_for(i)).is_some_and(|s| s.phase != agent::net::Phase::Up);
        if !waits { self.net.start_told = false; self.net.start_host = None; return false; }
        if !std::mem::replace(&mut self.net.start_told, true) {
            eprintln!("emergency: the relay's host does not answer; relay mode starts on {} in its own thread once it does, with no other account tried", instance.as_deref().unwrap_or("its account"));
            self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: "Network down · your words are kept".into() });
            self.side.say(DOWN_LINE);
        }
        self.em.set(|s| { s.phase = Phase::NoCover; s.trying = None; });
        self.relaunch_ms = Some(agent::now_ms() + START_POLL_MS);
        self.offer_dns_clear(instance.as_deref());
        true
    }
    /// ---- fix1203 review (opus #5) ---- The relay waits on a host the Mac's DNS cache has failed for `dns_clear::OFFER_MS`:
    /// said once, and the one-tap clear offered on the island, once per stuck cache. `instance`: the relay a start waits
    /// for; `None`: the relay's own route.
    fn offer_dns_clear(&mut self, instance: Option<&str>) {
        let route = self.em.state.lock().unwrap().route.as_ref().map(|r| r.instance.clone());
        let Some(instance) = instance.map(str::to_owned).or(route) else { return };
        let Some(state) = self.em.net_state_for(&instance) else { return };
        let Some(stuck) = state.episode.and_then(|e| e.stuck_ms).filter(|_| state.phase == agent::net::Phase::DnsStuck) else { return };
        let now = agent::now_ms();
        if now.saturating_sub(stuck) < crate::dns_clear::OFFER_MS || self.net.dns_offered == Some(stuck) { return; }
        self.net.dns_offered = Some(stuck);
        let host = agent::net::for_name(&instance).map_or(agent::net::HOST, |n| n.host());
        eprintln!("emergency: the Mac's DNS cache has failed {host} for {} min; the clear is offered", now.saturating_sub(stuck) / 60_000);
        self.side.notice(crate::dns_clear::card(host, now));
        self.side.say(&crate::dns_clear::line());
    }
    /// ---- fix1203 review (opus #1, neon #2) ---- The start of `instance` failed at `failed_ms` with `text`: a drop, or a
    /// failure with no account reason ("Provider error: Claude API unknown.", "did not answer"), asks the watcher about
    /// its host; while the Mac is offline or the host is down, stuck in the DNS cache or still being checked, no other
    /// account or app is tried and the start waits (`start_waits_for_network`). True: it waits. A host verified up
    /// after the failure leaves the start as it was (the next on the list).
    /// ---- fix1203 review 2 (#1) ---- With the host verified up, a failure with no account reason is one provider's
    /// transient error: the same harness, and the same thread when there is one (`keep`: thread, its label, its route),
    /// is tried again with the engine's backoff; only after `START_FAIL_LIMIT_MS` of such failures does the start go on
    /// down the list. An account reason (quota, sign-in, payment, ended) goes on at once, as before.
    pub(super) async fn start_failure_waits(&mut self, options: &Options, instance: &str, text: &str, failed_ms: u64, keep: Option<(String, String, Option<Route>)>) -> bool {
        if !agent::net::mac_offline() {
            if !matches!(t3::text::down(text), t3::text::Down::Network | t3::text::Down::Failing) { return false; }
            if self.em.host_up_after(instance, failed_ms).await { return self.start_retry_later(instance, text, keep); }
        }
        eprintln!("emergency: {instance} failed to start as the network would make it fail ({}); no other account is tried", em::bounded(text, 200));
        self.net.start_host = Some(instance.to_owned());
        if !self.start_waits_for_network(options) { return self.start_retry_later(instance, text, keep); }
        self.keep_start_thread(keep);
        true
    }
    /// ---- fix1203 review 2 (#1) ---- The failed start's thread stays the one the next start reuses.
    fn keep_start_thread(&mut self, keep: Option<(String, String, Option<Route>)>) {
        let Some((thread, harness, route)) = keep else { return };
        let now = agent::now_ms();
        self.em.set(|s| { s.last_thread = Some((thread, harness, now)); if route.is_some() { s.last_route = route; } });
    }
    /// ---- fix1203 review 2 (#1) ---- The chosen relay failed to start with no account reason, its host up: tried again
    /// after the engine's backoff, on the same harness and thread. False once it kept failing `START_FAIL_LIMIT_MS`.
    fn start_retry_later(&mut self, instance: &str, text: &str, keep: Option<(String, String, Option<Route>)>) -> bool {
        let now = agent::now_ms();
        let stale = self.net.start_failing.as_ref().is_none_or(|f| f.instance != instance || now.saturating_sub(f.last_ms) > START_FAIL_GAP_MS);
        if stale { self.net.start_failing = Some(StartFailing { instance: instance.to_owned(), since_ms: now, last_ms: now, tries: 0 }); }
        let Some(f) = self.net.start_failing.as_mut() else { return false };
        if now.saturating_sub(f.since_ms) >= START_FAIL_LIMIT_MS {
            // Kept (not cleared): every failure of this start goes on down the list until a gap ends the streak.
            eprintln!("emergency: {instance} kept failing to start for {} min with its host up; the next on the list", now.saturating_sub(f.since_ms) / 60_000);
            return false;
        }
        f.tries += 1;
        f.last_ms = now;
        let wait = (START_FAIL_FIRST_MS << (f.tries - 1).min(8)).min(START_FAIL_MAX_MS);
        let first = f.tries == 1;
        eprintln!("emergency: {instance} failed to start with no account reason ({}); the same relay again in {} s, nothing else tried", em::bounded(text, 200), wait / 1000);
        if first { self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: format!("{} did not start · trying again", t3::harness::name(instance)) }); }
        self.keep_start_thread(keep);
        self.em.set(|s| { s.phase = Phase::NoCover; s.trying = None; });
        self.relaunch_ms = Some(now + wait);
        true
    }
    /// ---- fix1203 review 2 (#1) ---- A start that took over ends the streak of failed starts.
    pub(super) fn start_worked(&mut self) { self.net.start_failing = None; }
    /// The drop the hold from `since_ms` to `back_ms` was part of, with the relay's provider host (`held_message`).
    fn relay_episode(&self, since_ms: u64, back_ms: u64) -> Option<(String, agent::net::Episode)> {
        let instance = self.em.state.lock().unwrap().route.as_ref().map(|r| r.instance.clone())?;
        let host = agent::net::for_name(&instance)?.host().to_owned();
        self.em.net_state_for(&instance)?.episode.filter(|e| e.from_ms <= back_ms && e.back_ms.is_none_or(|b| b + 60_000 >= since_ms)).map(|e| (host, e))
    }
    // ---- end fix1203 net ----
    /// The network is back at `back_ms`: one message into the same thread, then the queue as usual. `failed`: a relay
    /// run failed on the drop, and this message is its resume.
    async fn net_back(&mut self, thread: &str, back_ms: u64, failed: bool) {
        let Some(h) = self.net.hold.take() else { return };
        if h.run.is_some() { self.net.resumed_run = h.run.clone(); }
        eprintln!("emergency: the network is back; the relay goes on in the same thread");
        // What went into runs that failed on the drop comes first, then what was held, in the order it came.
        let lost = std::mem::take(&mut *self.em.stranded.lock().unwrap());
        let unanswered: Vec<Relayed> = {
            let mut open = self.em.open.lock().unwrap();
            let (back, rest): (Vec<Relayed>, Vec<Relayed>) = std::mem::take(&mut *open).into_iter().partition(|r| lost.contains(&r.id));
            *open = rest;
            back
        };
        let mut items: Vec<Relayed> = vec![];
        for r in unanswered.into_iter().chain(self.pending.drain(..)) {
            if r.kind != "stop" && !items.iter().any(|x| x.id == r.id) { items.push(r); }
        }
        let arrived = self.em.arrived.lock().unwrap().clone();
        // ---- fix1203 net ---- the drop's real times (bug note 2026-12-03T13-16-20).
        let episode = self.relay_episode(h.since_ms, back_ms);
        let one = held_message(&items, &arrived, h.since_ms, back_ms, failed, episode.as_ref());
        // Its phone images keep their provenance (emergency_phone_images.rs `carry`).
        if let Some(one) = &one { crate::emergency::phone_images::carry(&self.em.data, &items, one); }
        // Bug note 2026-12-15T02-53-07 (review of the second fix): the task results it carries, kept for it.
        if let Some(one) = &one { self.em.note_folded(&one.id, &items); }
        t3::harness::network_resumed(thread, back_ms);
        crate::harness_t3n::wake();
        self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: "Network back · carrying on".into() });
        let Some(one) = one else { return self.save_held() };
        for r in &items { self.live.replay.remove(&r.id); }
        if let Err(r) = self.deliver(one).await { self.pending.push_front(r); self.retry_ms = Some(self.retry_at()); }
        self.save_held();
    }
}

/// The one message that carries the relay on after a drop from `since_ms` to `back_ms`: what happened (`failed`: a run
/// failed on it, and this resumes it), then each held input with its time, in order. `None`: nothing failed and nothing
/// was held. Its id is the newest input's, so a phone turn's answer is still found by it.
/// ---- fix1203 net ---- `episode`: the drop as the watcher kept it (`agent::net::Episode`), so its real times are given,
/// not the first check's (bug note 2026-12-03T13-16-20).
pub fn held_message(items: &[Relayed], arrived: &std::collections::HashMap<String, u64>, since_ms: u64, back_ms: u64, failed: bool, episode: Option<&(String, agent::net::Episode)>) -> Option<Relayed> {
    if items.is_empty() && !failed { return None; }
    let at = |t: u64| agent::limits::when(t, t);
    let mut text = if failed { t3::harness::network_back_line_with(episode, since_ms, back_ms) }
        else { format!("[Heimdall] {}; it is back now.", t3::harness::network_words(episode, since_ms, back_ms)) };
    if !items.is_empty() {
        text.push_str(if items.len() == 1 { "\n\nKept while it was down:" } else { "\n\nKept while it was down, oldest first:" });
        for r in items {
            let when = arrived.get(&r.id).map(|t| format!(" at {}", at(*t))).unwrap_or_default();
            let line = agent::relay_envelope::text(&format!("[{}{when}]", label(&r.kind)), &r.kind, &r.text);
            // A voice turn is its transcript lines alone, each with its own time.
            text.push_str(&format!("\n\n{line}"));
        }
    }
    let newest = items.last();
    Some(Relayed {
        id: newest.map_or_else(|| format!("network-back-{since_ms}"), |r| r.id.clone()),
        kind: HELD_KIND.into(),
        text,
        images: items.iter().flat_map(|r| r.images.iter().cloned()).collect(),
    })
}

#[cfg(test)]
#[path = "emergency_network_tests.rs"]
mod tests;
