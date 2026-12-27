//! ---- t3native ---- The relay's outage (bug note 2026-11-29T07-16-27; docs/claude-relay.md, "Relay outage"): its
//! account cannot serve it, so Heimdall the program, never the agent, asks where it goes. The harness engine detects it
//! and makes the move (`t3::harness::RelayDown`, `ask_move`); this part of the controller checks what works now, shows
//! the recovery card and says it, takes the pick (a click, spoken words, or the countdown), keeps every input, and
//! replays what nobody answered once the relay works again.
use super::*;
use std::collections::BTreeMap;
use t3::harness::RelayDown;
use t3::text::Down;

/// Each check's time, from its own launch; T3's list and the live quotas are read before, with their own limits.
pub const CHECK_LIMIT: Duration = if cfg!(test) { Duration::from_millis(1_500) } else { Duration::from_secs(60) };
const LIST_LIMIT: Duration = if cfg!(test) { Duration::from_millis(500) } else { Duration::from_secs(20) };
const QUOTA_LIMIT: Duration = if cfg!(test) { Duration::from_millis(500) } else { Duration::from_secs(5) };
/// After a failure: the line that it looks for something else (unless the account answers its check by then), and the
/// card with what has passed. "Nothing works" waits for every check.
const SAY_MS: u64 = if cfg!(test) { 300 } else { 4_000 };
const SHOW_MS: u64 = if cfg!(test) { 700 } else { 20_000 };
/// A scan is believed this long within its outage.
const CHECK_TTL_MS: u64 = 4 * 60_000;
/// His words start another scan at most this often; by itself Heimdall looks again after this, doubling to 30 minutes.
const RECHECK_MS: u64 = if cfg!(test) { 400 } else { 3 * 60_000 };
const RECHECK_MAX_MS: u64 = 30 * 60_000;
/// An account that failed (not on its quota) is left out of every automatic switch this long, and an account whose
/// check passed is resumed in place by itself at most `RESUMES` times in it.
const FAILED_MS: u64 = t3::harness::FAILED_SPENT_MS;
const RESUMES: usize = 2;
/// A pick the engine neither works on nor failed within this long was lost (a crash between the two).
const PICK_LOST_MS: u64 = 90_000;
/// A pick the engine still works on after this long, with nothing holding it, failed (its check takes five minutes).
const PICK_STUCK_MS: u64 = 10 * 60_000;
/// How long a move waits for live work: his own pick, then the countdown's, which never ends that work.
const HELD_MS: u64 = if cfg!(test) { 600 } else { 5 * 60_000 };
const HELD_ALONE_MS: u64 = if cfg!(test) { 900 } else { 2 * 60 * 60_000 };
/// After "Move anyway" the engine's earlier word that it was held is ignored this long.
const FORCED_MS: u64 = if cfg!(test) { 200 } else { 45_000 };
/// A standing card's expiry (it has no countdown and stays).
const STANDING_MS: u64 = 30 * 24 * 60 * 60_000;
/// Archiving a check's thread: at once, with these retries; then `sweep`, after these waits and at every scan.
const TIDY: [Duration; 2] = if cfg!(test) { [Duration::from_millis(10); 2] } else { [Duration::from_secs(1), Duration::from_secs(4)] };
const SWEEP: [Duration; 3] = if cfg!(test) { [Duration::from_millis(200); 3] } else { [Duration::from_secs(60), Duration::from_secs(600), Duration::from_secs(3600)] };
/// A check's thread older than this is nobody's (`sweep`).
const STRAY_MS: u64 = if cfg!(test) { 100 } else { 4 * 60_000 };
const CHECK_MESSAGE: &str = "[Heimdall] Account check: reply with just OK. Use no tools and do nothing else.";
pub const MORE: &str = "More choices";
pub const RECHECK: &str = "Check again";
pub const CANCEL: &str = "Cancel sign-in";
pub const FORCE: &str = "Move anyway";
pub const OTHERS: &str = "Other choices";
pub const CANCELLED: &str = "cancelled";
/// What a card holds.
const OPTIONS: usize = 4;

/// What a check found (never the provider's own text).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict { Checking, Passed, Down(Down) }
#[derive(Clone, Debug, PartialEq)]
pub struct Check { pub route: Route, pub verdict: Verdict, pub back_ms: Option<u64>, pub at_ms: u64 }
/// Every instance considered; `reached` false when T3's list could not be read, so nothing is known.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scan { pub reached: bool, pub checks: Vec<Check> }
/// A scan's news: first every instance (the known spent ones settled), then each check's end.
#[derive(Clone, Debug)]
pub enum Found { Listed(Scan), Done(String, Verdict) }
/// What became of a check's thread. `Unknown`: its launch failed and T3 could not say whether it made one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Thread { None, Archived, Open, Unknown }

/// What outlives an outage, so a new one does not start from nothing.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Memory {
    /// When each account last failed, its quota aside: the relay's own failures and the picks that failed.
    failures: BTreeMap<String, u64>,
    /// The automatic resumes in place: the account, and when.
    resumes: Vec<(String, u64)>,
    /// ---- night1130 relay-switch ---- Where the relay was sent and did not take over, and when: not offered again on a
    /// blank check within `FAILED_MS` (bug note 2026-11-30T07-24-00 item 3: Antigravity failed the handover twice, then
    /// an empty "reply OK" check put it on the card a third time).
    #[serde(default)]
    handover_failed: BTreeMap<String, u64>,
}

// ---- fix1203 net ----
impl Memory {
    /// When `instance` was last marked failed (its quota aside).
    #[cfg(test)]
    pub(super) fn failed_at(&self, instance: &str) -> Option<u64> { self.failures.get(instance).copied() }
}
// ---- end fix1203 net ----

/// The open outage, in the controller's saved state.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Outage {
    pub thread: String,
    pub down: RelayDown,
    /// The card on screen; its `order` holds where the countdown goes (empty: a standing card).
    #[serde(default)]
    card: Option<rec::Open>,
    /// Everything that can be picked, also what another page of the card holds: spoken names reach it.
    #[serde(default)]
    all: Vec<rec::Choice>,
    #[serde(default)]
    page: usize,
    /// The pick being made, and since when (the ask's time).
    #[serde(default)]
    moving: Option<(Route, u64)>,
    /// He made that pick himself (else the countdown, or a resume by itself).
    #[serde(default)]
    by_hand: bool,
    /// Since when that pick waits as it does now: from the ask, then from when live work began or stopped holding it.
    #[serde(default)]
    since_ms: u64,
    /// What holds it, as its card says.
    #[serde(default)]
    held: Option<String>,
    /// He said "Move anyway" then.
    #[serde(default)]
    forced_ms: Option<u64>,
    /// He moved it in the Agent menu: its run may be long, and only its end or failure counts.
    #[serde(default)]
    menu: bool,
    /// The countdown waited out its limit for live work: nothing moves by itself until he picks or speaks.
    #[serde(default)]
    stopped: bool,
    /// He chose to wait for the failed account: nothing moves by itself.
    #[serde(default)]
    waiting: bool,
    /// Anything was said: a resume before that stays silent.
    #[serde(default)]
    spoke: bool,
    /// The choices last said: the same ones are not said again.
    #[serde(default)]
    told: Option<String>,
    /// The resume needs no word: nothing was said of the outage.
    #[serde(default)]
    quiet: bool,
    #[serde(default)]
    scans: u32,
    #[serde(default)]
    next_scan_ms: Option<u64>,
}

/// What the controller holds of an outage in memory only.
#[derive(Default)]
pub struct Live {
    scan: Scan,
    /// The scan in progress, and its checks still running.
    scan_id: u64,
    scanning: bool,
    left: HashSet<String>,
    scanned_ms: u64,
    say_at: Option<u64>,
    /// When the card may show before every check has ended; `early`: that time has come.
    show_at: Option<u64>,
    early: bool,
    /// He asked (a click, or his words): the next result is said, also when it is the same.
    asked: bool,
    /// The outage was looked at by this process (a restart shows its card again).
    seen: bool,
    /// Check threads an earlier process left were looked for.
    swept: bool,
    /// The sign-in running: which one (its start), the account, and its cancel.
    signing: Option<(u64, Route, Arc<std::sync::atomic::AtomicBool>)>,
    /// Warnings ahead shown on the island by this process.
    warned: HashSet<String>,
    /// Inputs to mark as said while the agent was down when they go in.
    pub replay: HashSet<String>,
    /// ---- fix1203 ux ---- Card notices put on the island: an input's own notice never goes in front of one.
    cued: u64,
    /// ---- fix1203 final check ---- The failed account's own check failed with no account reason during this outage
    /// (`Down::gone` false): what passed is offered, never counted down to, until that account passes a check again.
    unreachable: bool,
}
impl Drop for Live {
    /// However the controller ends, its sign-in ends too: it blocks a runtime thread, and the runtime's end waits for it.
    fn drop(&mut self) { if let Some((_, _, cancel)) = &self.signing { cancel.store(true, Ordering::Release); } }
}

fn said(d: Down) -> &'static str {
    match d {
        Down::Quota => "out of quota",
        Down::SignIn => "sign-in failed",
        Down::Ended => "its subscription ended",
        Down::CannotStart => "could not start",
        Down::Failing => "did not answer",
        // ---- night1130 relay-switch ---- the real reason (bug note 2026-11-30T07-24-00 item 1).
        Down::Billing => agent::accounts::GoneReason::Billing.said(),
        // ---- night1201 network ---- never the account's (bug note 2026-11-30T16-06-00).
        Down::Network => "can't reach the internet",
    }
}
/// `Check` in words, for the lab command and the log.
pub fn result(c: &Check) -> String {
    match c.verdict { Verdict::Passed => "passed".to_owned(), Verdict::Checking => "still checking".into(), Verdict::Down(d) => format!("failed: {}", said(d)) }
}

/// T3's narrowest runtime mode the instance offers: the check only has to say OK. Unknown: the narrowest there is.
fn narrowest(catalog: &Value, instance: &str) -> &'static str {
    let modes = catalog["providers"].as_array().into_iter().flatten().find(|p| p["providerInstanceId"] == instance).and_then(|p| p["runtimeModes"].as_array());
    ["approval-required", "auto-accept-edits", "auto", "full-access"].into_iter().find(|m| modes.is_none_or(|list| list.iter().any(|x| x == m))).unwrap_or("full-access")
}
/// Archives `thread` (stopped first when its run may still work), with a few tries.
async fn tidy(port: &dyn CoverT3, thread: &str, working: bool) -> Thread {
    if working { let _ = port.interrupt(thread).await; }
    let mut tries = TIDY.iter();
    loop {
        match port.archive(thread).await {
            Ok(()) => return Thread::Archived,
            Err(e) => {
                let Some(wait) = tries.next() else {
                    eprintln!("emergency: the account check thread {thread} was not archived ({}); tried again later", bounded(&format!("{e:#}"), 120));
                    return Thread::Open;
                };
                tokio::time::sleep(*wait).await;
            }
        }
    }
}
/// Archives the check threads an earlier scan (or process) left open. False: some may still be.
async fn sweep(port: &dyn CoverT3) -> bool {
    let Ok(open) = port.check_threads(ACCOUNT_CHECK_TITLE).await else { return false };
    let mut all = true;
    for (thread, title) in open {
        // Only a title this module made, and old enough that its check is over.
        let made = title.strip_prefix(ACCOUNT_CHECK_TITLE).and_then(|r| r.trim_start().split_once('-')?.0.parse::<u64>().ok());
        if made.is_none_or(|at| agent::now_ms().saturating_sub(at) < STRAY_MS) { continue; }
        all &= tidy(port, &thread, true).await == Thread::Archived;
    }
    all
}
/// One throwaway run on `h`, stopped and archived after, whatever happened. It passes only when it ended with a reply of
/// its own within `limit`; `done` hears as soon as that is known. A launch that failed may still have made its thread:
/// it is found by its title.
async fn check_one(port: Arc<dyn CoverT3>, h: Harness, mode: &'static str, limit: Duration, done: oneshot::Sender<Verdict>) -> Thread {
    let began = std::time::Instant::now();
    let title = format!("{ACCOUNT_CHECK_TITLE} {}-{}", agent::now_ms(), &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let (thread, run) = match port.launch_check(&title, CHECK_MESSAGE, &h, mode).await {
        Ok(t) => t,
        Err(e) => {
            let _ = done.send(Verdict::Down(t3::text::down(&format!("{e:#}"))));
            let Ok(made) = port.check_threads(&title).await else { return Thread::Unknown };
            let mut end = Thread::None;
            for (thread, _) in made { end = tidy(&*port, &thread, true).await; }
            return end;
        }
    };
    let mut working = true;
    let mut verdict = Verdict::Down(Down::Failing);
    while let Some(left) = limit.checked_sub(began.elapsed()).filter(|l| !l.is_zero()) {
        match tokio::time::timeout(left, port.outcome(&thread, run.as_deref(), left.min(Duration::from_secs(2)))).await {
            Ok(Ok(Run::Completed(reply))) => {
                working = false;
                let reply = reply.unwrap_or_default();
                let kind = t3::text::down(&reply);
                verdict = if reply.trim().is_empty() || em::harness_error_reply(&reply) || kind != Down::Failing { Verdict::Down(kind) } else { Verdict::Passed };
                break;
            }
            Ok(Ok(Run::Failed(e))) => { working = false; verdict = Verdict::Down(t3::text::down(&e)); break; }
            Ok(Ok(Run::Working)) | Ok(Err(_)) => tokio::time::sleep(ANSWER_POLL.min(Duration::from_millis(500))).await,
            Err(_) => break,
        }
    }
    let _ = done.send(verdict);
    tidy(&*port, &thread, working).await
}
/// `check_one`, its verdict in at most `limit` whatever its launch does, and its thread's end to wait for.
async fn check(port: Arc<dyn CoverT3>, h: Harness, mode: &'static str, limit: Duration) -> (Verdict, tokio::task::JoinHandle<Thread>) {
    let (tx, rx) = oneshot::channel();
    let end = tokio::spawn(check_one(port, h, mode, limit, tx));
    let verdict = tokio::time::timeout(limit, rx).await.ok().and_then(|v| v.ok()).unwrap_or(Verdict::Down(Down::Failing));
    (verdict, end)
}

/// Considers every enabled instance with a model but `failed.instance`, best first (`routing::failover`'s order): known
/// spent (`spent`, until when, and T3's live quotas), else checked, all at once. `found` hears each result as it comes;
/// the handles end with each check's thread.
pub async fn scan(port: Arc<dyn CoverT3>, pinned: Option<&str>, failed: routing::Failed, order: Vec<String>, spent: BTreeMap<String, u64>, ended: BTreeMap<String, u64>, limit: Duration, found: Arc<dyn Fn(Found) + Send + Sync>) -> Vec<(String, tokio::task::JoinHandle<Thread>)> {
    let (catalog, quotas) = tokio::join!(tokio::time::timeout(LIST_LIMIT, port.catalog()), tokio::time::timeout(QUOTA_LIMIT, port.quotas()));
    let Ok(Ok(catalog)) = catalog else { found(Found::Listed(Scan::default())); return vec![] };
    let quotas = quotas.unwrap_or_default();
    let now = agent::now_ms();
    // No quota filter here: each instance is accounted for, spent or checked.
    let mut all = match pinned {
        Some(a) if failed.instance.as_deref() == Some(a) => vec![],
        Some(a) => routing::initial(&catalog, &Quotas::new(), &order, failed.model.as_deref(), Some(a))
            .into_iter().filter(|h| h.instance == a).collect(),
        None => routing::failover(&catalog, &Quotas::new(), &failed, &order, true),
    };
    // An account past its subscription's end comes last, and only if it passes now.
    all.sort_by_key(|h| ended.get(&h.instance).is_some_and(|end| *end <= now));
    let mut checks = vec![];
    let mut running = vec![];
    for h in all {
        let live = quotas.get(&h.instance).filter(|q| q.exhausted() && q.back_ms().is_none_or(|b| b > now)).map(|q| q.back_ms());
        let known = live.or_else(|| spent.get(&h.instance).filter(|u| **u > now).map(|u| Some(*u)));
        let verdict = if known.is_some() { Verdict::Down(Down::Quota) } else { Verdict::Checking };
        checks.push(Check { route: Route::from(&h), verdict, back_ms: known.flatten().filter(|u| *u != u64::MAX), at_ms: now });
        if known.is_none() { running.push(h); }
    }
    found(Found::Listed(Scan { reached: true, checks }));
    let started = running.into_iter().map(|h| {
        let (port, found, mode, instance) = (port.clone(), found.clone(), narrowest(&catalog, &h.instance), h.instance.clone());
        (instance.clone(), tokio::spawn(async move {
            let (verdict, end) = check(port, h, mode, limit).await;
            found(Found::Done(instance, verdict));
            end.await.unwrap_or(Thread::Unknown)
        }))
    });
    started.collect()
}

/// His words when the whole turn is one line of his own, with no image: only such a turn can be a pick. Anything more
/// is kept whole.
fn words_of(r: &Relayed) -> Option<String> {
    if !r.images.is_empty() || !matches!(r.kind.as_str(), "typed" | "wake") { return None; }
    let text = agent::relay_envelope::text("", &r.kind, &r.text);
    let line = text.trim();
    if line.is_empty() || line.lines().count() != 1 { return None; }
    if r.kind == "typed" { return Some(line.to_owned()); }
    let (head, words) = line.strip_prefix('[')?.split_once(']')?;
    head.ends_with(&format!("\u{b7} {}", agent::identity::DEFAULT_USER)).then(|| words.trim().to_owned())
}
fn plain(words: &str) -> String {
    words.to_lowercase().replace('\u{2019}', "'").split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| !w.is_empty())
        .map(|w| if w == "two" { "2" } else { w }).collect::<Vec<_>>().join(" ")
}
/// The one choice `words` pick. An account: the whole utterance is its name, or a clear pick of it ("switch to Grok",
/// "use Codex", "Grok please", "przełącz na Groka", "weź Codex"); any other choice: its whole label ("wait for it" too).
/// A sign-in is never spoken, and two choices by one name ("Claude" with two Claude accounts) are none.
pub fn named(words: &str, choices: &[rec::Choice]) -> Option<String> {
    const ENGLISH: &[&str] = &["switch to", "switch over to", "move to", "change to", "go with", "use", "pick", "choose", "take"];
    const POLISH: &[&str] = &["przełącz na", "przełącz się na", "przejdź na", "zmień na", "weź", "użyj", "wybierz"];
    let mut said = plain(words);
    for word in ["hey", "hej", "okay", "ok"] { if let Some(rest) = said.strip_prefix(&format!("{word} ")) { said = rest.to_owned(); } }
    for word in ["heimdall".to_owned(), plain(&decide::names::current().assistant)] { if let Some(rest) = said.strip_prefix(&format!("{word} ")) { said = rest.to_owned(); } }
    let bare = |x: &str| {
        let x = x.strip_prefix("the ").or(x.strip_prefix("konto ")).unwrap_or(x);
        x.strip_suffix(" account").or(x.strip_suffix(" konto")).unwrap_or(x).to_owned()
    };
    let mut asked = said.as_str();
    for word in ["please ", "proszę "] { asked = asked.strip_prefix(word).unwrap_or(asked); }
    for word in [" please", " proszę"] { asked = asked.strip_suffix(word).unwrap_or(asked); }
    let verb = |list: &[&str]| list.iter().find_map(|v| asked.strip_prefix(v)?.strip_prefix(' ')).map(bare);
    let polish = verb(POLISH);
    let name = verb(ENGLISH).or(polish.clone()).unwrap_or_else(|| bare(asked));
    let is = |c: &rec::Choice| match &c.pick {
        Pick::Route(r) => {
            let mut names = vec![c.label.clone(), r.name.clone(), t3::harness::name(&r.instance), format!("{} {}", r.name, rec::model_name(&r.model))];
            if t3::harness::is_claude(&r.instance) { names.push("claude".into()); }
            // The Polish object form of a one-word name ("Groka", "Codexa", "Claude'a").
            names.iter().map(|n| bare(&plain(n))).any(|n| n == name || (polish.is_some() && !n.contains(' ') && (name == format!("{n}a") || name == format!("{n}'a"))))
        }
        Pick::SignIn(_) => false,
        Pick::Wait => said == "wait for it" || said == plain(&c.label),
        _ => said == plain(&c.label),
    };
    let mut hit = choices.iter().filter(|c| is(c));
    let first = hit.next()?;
    hit.next().is_none().then(|| first.label.clone())
}

impl Emergency {
    /// The engine's word on the relay after each pass (`Msg::Down`): its outage, or none.
    pub fn relay_down(&self, thread: String, down: Option<RelayDown>) { self.send(Msg::Down(thread, Box::new(down))); }
    /// An account runs out soon (`account_watch`): said once, kept on the island.
    pub fn warn(&self, id: String, text: String) { self.send(Msg::Warn(id, text)); }
    /// His words when they name a choice on the open outage card (`named`): the pick is made here, with no agent.
    pub fn spoken(&self, words: &str) -> bool {
        let hit = {
            let s = self.state.lock().unwrap();
            s.outage.as_ref().and_then(|o| Some((o.card.as_ref()?.request_id.clone(), named(words, &o.all)?)))
        };
        let Some((id, label)) = hit else { return false };
        eprintln!("emergency: a spoken pick: {label}");
        self.send(Msg::Answer(id, label));
        true
    }
    pub(super) fn outage(&self) -> Option<Outage> { self.state.lock().unwrap().outage.clone() }
    fn set_outage(&self, f: impl FnOnce(&mut Outage)) { self.set(|s| if let Some(o) = s.outage.as_mut() { f(o) }); }
}

impl Running {
    /// When the controller next acts on the outage by itself.
    pub(super) fn outage_due(&self, s: &State) -> Option<u64> {
        let o = s.outage.as_ref()?;
        let held = o.moving.as_ref().filter(|_| !o.menu).map(|_| o.since_ms + self.patience(o));
        let card = o.card.as_ref().filter(|c| !c.order.is_empty()).map(|c| c.until_ms);
        [card, o.next_scan_ms, self.live.say_at, self.live.show_at, held].into_iter().flatten().min()
    }
    /// How long the pick being made may wait as it does now.
    fn patience(&self, o: &Outage) -> u64 {
        match (&o.held, o.by_hand) { (None, _) => PICK_STUCK_MS, (Some(_), true) => HELD_MS, (Some(_), false) => HELD_ALONE_MS }
    }
    /// The engine's word on the relay thread (`t3::harness::Harness::relay_down`), after every pass.
    pub(super) async fn relay_down(&mut self, thread: String, down: Option<RelayDown>) {
        if !std::mem::replace(&mut self.live.swept, true) { self.sweep_later(); }
        let s = self.em.state.lock().unwrap().clone();
        if s.phase != Phase::Covering || s.thread.as_deref() != Some(thread.as_str()) { return; }
        let now = agent::now_ms();
        // ---- fix1203 net (bug notes 2026-12-03T18-42-21, 2026-12-03T13-16-21) ---- the relay's host is down (or the
        // Mac offline, or its DNS cache stuck on the host): an outage of no account reason is the network's. None is
        // opened, one open becomes the network hold (its card and countdown go), and nothing goes into the dead network.
        let network = self.relay_offline() || agent::net::mac_offline();
        let Some(down) = down else {
            if s.outage.is_some() && network { return self.outage_to_net_hold(s.outage.as_ref().map_or(now, |o| o.down.at_ms)); }
            if s.outage.is_some() { self.outage_over().await; }
            return;
        };
        // ---- fix1203 review (neon #6) ---- a sign-in or start failure seen during the drop (Antigravity's authenticate
        // failing offline at 17:37:32 on 3 Dec, no ENOTFOUND in it) is the network's too; one from before it is not.
        let in_drop = agent::net::mac_offline() || self.relay_net_state().and_then(|n| n.since_ms).is_some_and(|since| since <= down.at_ms);
        if network && (matches!(down.kind, Down::Failing | Down::Network) || (in_drop && matches!(down.kind, Down::SignIn | Down::CannotStart))) && !down.busy {
            if s.outage.is_some() { self.outage_to_net_hold(down.at_ms); } else { self.net_enter(down.at_ms, Some(down.run.clone())); }
            return;
        }
        // ---- end fix1203 net ----
        let first = !std::mem::replace(&mut self.live.seen, true);
        let Some(o) = s.outage.clone().filter(|o| o.down.at_ms == down.at_ms && o.thread == thread) else {
            self.close_outage();
            if self.em.relay_fail_streak.swap(0, Ordering::AcqRel) > 0 {
                self.em.last_fail_notify_ms.store(0, Ordering::Release);
                self.side.dismiss(super::RELAY_FAIL_NOTICE_ID);
            }
            self.live.seen = true;
            let route = self.route_for(&down, &s);
            eprintln!("emergency: the relay is down on {} ({}); checking what works", down.from.instance, said(down.kind));
            if down.kind == Down::Quota {
                self.side.account_spent(&down.from.instance, down.until_ms);
                let spent = Spent { instance: down.from.instance.clone(), reset_ms: down.until_ms, line: down.why.clone(), at_ms: now, billing: false };
                self.em.set(|s| { s.spent.retain(|x| x.instance != spent.instance); s.spent.push(spent); });
            } else {
                self.failed_now(&down.from.instance, now);
            }
            self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: format!("{} {} · checking", route.label(), said(down.kind)) });
            self.em.set(|s| s.outage = Some(Outage { thread, down, card: None, all: vec![], page: 0, moving: None, by_hand: false, since_ms: now, held: None, forced_ms: None, menu: false, stopped: false,
                waiting: false, spoke: false, told: None, quiet: false, scans: 0, next_scan_ms: None }));
            self.side.indicator(self.em.indicator());
            // Its own scan: an earlier outage's says nothing of what works now, the account that has just failed first.
            (self.live.scan, self.live.scanned_ms, self.live.scanning, self.live.asked) = (Scan::default(), 0, false, false);
            self.live.unreachable = false;
            self.live.say_at = Some(now + SAY_MS);
            return self.rescan();
        };
        self.em.set_outage(|o| o.down = down);
        match &o.moving {
            Some(_) => self.watch_move(),
            None if first => self.consider(),
            None => {}
        }
    }
    // ---- fix1203 net ----
    /// The open outage is the network's: it closes with no word of a switch (its card, countdown and pending notices go),
    /// its account's failed mark goes (`Memory::failures`), and the relay waits for the network from `since_ms`, its
    /// failed run resumed by the held words once the host answers (`network::net_back`).
    pub(super) fn outage_to_net_hold(&mut self, since_ms: u64) {
        let Some(o) = self.em.outage() else { return };
        eprintln!("emergency: the relay's outage on {} is the network's, not its account's; it waits for the network in the same thread", o.down.from.instance);
        self.close_outage();
        // ---- fix1203 review (neon #8) ---- a switch notice still waiting its turn never shows after "Network down".
        self.side.cue(ui::HealthCue::Clear { key: ui::island::AGENT_NOTICES.into() });
        self.em.set(|s| { s.relay_memory.failures.remove(&o.down.from.instance); });
        self.side.indicator(self.em.indicator());
        self.net_enter(since_ms.min(o.down.at_ms), Some(o.down.run.clone()));
    }
    // ---- end fix1203 net ----
    /// ---- night1130 relay-switch ---- `instance` did not take over the relay (`Memory::handover_failed`).
    fn handover_failed(&self, instance: &str, now: u64) {
        self.em.set(|s| {
            s.relay_memory.handover_failed.retain(|_, at| now.saturating_sub(*at) < FAILED_MS);
            s.relay_memory.handover_failed.insert(instance.to_owned(), now);
        });
    }
    fn failed_now(&self, instance: &str, now: u64) {
        self.em.set(|s| {
            s.relay_memory.failures.retain(|_, at| now.saturating_sub(*at) < FAILED_MS);
            s.relay_memory.failures.insert(instance.to_owned(), now);
        });
    }
    /// The pick being made: failed, lost, held by live work (said, on a card, and only so long), or on its way.
    fn watch_move(&mut self) {
        let Some(o) = self.em.outage() else { return };
        let Some((route, at)) = o.moving.clone() else { return };
        let now = agent::now_ms();
        let blocked = o.down.blocked.clone().filter(|_| o.forced_ms.is_none_or(|t| now.saturating_sub(t) >= FORCED_MS));
        let down = &o.down;
        let failed = down.failed.get(&route.instance).is_some_and(|t| *t >= at);
        let lost = !down.busy && now.saturating_sub(at) > PICK_LOST_MS;
        if blocked != o.held {
            // Held, held by something else, or free again: the time counts from here only when that changes.
            let changed = blocked.is_some() != o.held.is_some();
            let held = blocked;
            self.em.set_outage(|o| { o.held = held.clone(); if changed { o.since_ms = now; } });
            match &held {
                Some(work) if !failed => return self.show_held(&route, work, changed),
                _ => if o.held.is_some() { self.put_away(); },
            }
        }
        let Some(o) = self.em.outage() else { return };
        let late = !o.menu && now >= o.since_ms + self.patience(&o);
        if !failed && !lost && !late { return; }
        if !failed { self.side.drop_move(&o.thread); }
        self.put_away();
        match o.held.clone().filter(|_| !failed && !lost) {
            Some(work) => {
                eprintln!("emergency: the move to {} waited long enough for {work}", route.label());
                // His own pick: the choices again. The countdown's: nothing more by itself, and no live work is ended.
                self.em.set_outage(|o| { o.moving = None; o.held = None; o.stopped = !o.by_hand; });
                self.speak(&format!("I didn't switch to {}: {} is still running. Pick on the card.", route.name, bounded(&work, 100)));
            }
            None => {
                eprintln!("emergency: the move to {} failed; asking again without it", route.label());
                self.failed_now(&route.instance, now);
                self.handover_failed(&route.instance, now);
                self.em.set_outage(|o| { o.moving = None; o.held = None; o.waiting = false; o.quiet = false; o.down.failed.entry(route.instance.clone()).or_insert(now); });
                self.speak(&format!("{} didn't take over.", route.name));
            }
        }
        self.consider();
    }
    /// A pick that waits: what for, with "Move anyway" (his only). `aloud`: it has just begun to wait.
    fn show_held(&mut self, route: &Route, work: &str, aloud: bool) {
        let choice = |label: &str, pick: Pick| rec::Choice { label: label.into(), description: None, pick };
        let choices = vec![choice(FORCE, Pick::Force), choice(OTHERS, Pick::Others)];
        let by_hand = self.em.outage().is_some_and(|o| o.by_hand);
        let then = if by_hand { "Pick Move anyway on the card to stop it." } else { "I switch when it ends, within two hours." };
        let line = format!("The switch to {} waits for {}. {then}", route.name, bounded(work, 100));
        let notice = format!("The switch to {} waits", route.label());
        self.show(&format!("{} waits for {work}", route.name), Some("Move anyway stops it."), choices.clone(), choices, vec![], false, aloud.then_some((line, notice)));
    }
    fn speak(&mut self, line: &str) {
        self.live.say_at = None;
        self.em.set_outage(|o| { o.spoke = true; o.quiet = false; });
        self.side.say(line);
    }
    /// The failed account as a route, named as T3's window names it when the controller knows.
    fn route_for(&self, down: &RelayDown, s: &State) -> Route {
        let known = [s.route.as_ref(), s.last_route.as_ref()].into_iter().flatten().find(|r| r.instance == down.from.instance);
        let driver = if t3::harness::is_claude(&down.from.instance) { "claudeAgent".to_owned() } else { down.from.instance.clone() };
        known.map(|r| Route { model: down.from.model.clone(), ..r.clone() })
            .unwrap_or_else(|| Route { instance: down.from.instance.clone(), driver, name: t3::harness::name(&down.from.instance), model: down.from.model.clone() })
    }
    /// Shows what can take over: from the scan while it holds (or runs), else after a new one.
    fn consider(&mut self) {
        let Some(o) = self.em.outage() else { return };
        if self.live.signing.is_some() || o.moving.is_some() { return; }
        if self.live.scanning { return self.progress(); }
        let now = agent::now_ms();
        let ends = crate::account_watch::ends(&self.em.data);
        let fresh = self.live.scan.reached && now.saturating_sub(self.live.scanned_ms) < CHECK_TTL_MS
            && !self.live.scan.checks.iter().any(|c| c.verdict == Verdict::Passed && ends.get(&c.route.instance).is_some_and(|end| c.at_ms < *end && *end <= now));
        if fresh { self.present() } else { self.rescan() }
    }
    fn rescan(&mut self) {
        let Some(o) = self.em.outage() else { return };
        self.em.set_outage(|o| o.next_scan_ms = None);
        if std::mem::replace(&mut self.live.scanning, true) { return; }
        let now = agent::now_ms();
        self.live.scan_id += 1;
        self.live.left.clear();
        (self.live.early, self.live.show_at) = (false, Some(now + SHOW_MS));
        let s = self.em.state.lock().unwrap().clone();
        let route = self.route_for(&o.down, &s);
        // The failed account is checked too (one passing error must not move the relay), unless it is gone.
        // night1130 relay-switch (bug note 2026-11-30T07-24-00 item 1): a payment past due, a dead sign-in or a spent
        // quota or subscription is not checked on the first scan (no retry there); a later scan looks again, as he
        // may have fixed it meanwhile, and then offers it on the card, never resumes it by itself.
        let spent_now = o.scans == 0 && o.down.kind.gone();
        let failed = routing::Failed { instance: spent_now.then(|| route.instance.clone()), driver: Some(route.driver), model: Some(route.model), pi_provider: None };
        // What failed runs reported spent, here and on any other thread (the engine's).
        let mut spent: BTreeMap<String, u64> = s.spent_now(now).map(|x| (x.instance.clone(), x.reset_ms.unwrap_or(u64::MAX))).collect();
        for (i, until) in &o.down.limits { spent.entry(i.clone()).or_insert(*until); }
        let options = self.em.options.lock().unwrap().clone();
        let pinned = options.pinned_account().map(str::to_owned);
        let order = options.order;
        // ---- night1206 fallback ---- a local relay without the yes checks only its own app: no cloud check, no switch.
        let order = if self.local_hold(&o) { vec![failed.driver.clone().unwrap_or_default()] } else { order };
        // ---- end ----
        let (port, em, id, ends) = (self.t3.clone(), self.em.clone(), self.live.scan_id, crate::account_watch::ends(&self.em.data));
        self.em.set_outage(|o| o.scans += 1);
        tokio::spawn(async move {
            let stray = port.clone();
            tokio::spawn(async move { sweep(&*stray).await });
            let tell = em.clone();
            let ends = scan(port.clone(), pinned.as_deref(), failed, order, spent, ends, CHECK_LIMIT, Arc::new(move |f| tell.send(Msg::Checked(id, f)))).await;
            let mut open = false;
            for (_, end) in ends { open |= matches!(end.await, Ok(Thread::Open | Thread::Unknown) | Err(_)); }
            if open { sweep_until_done(port).await; }
        });
    }
    /// Threads a check of an earlier process left are archived too.
    fn sweep_later(&self) {
        let port = self.t3.clone();
        tokio::spawn(async move { if !sweep(&*port).await { sweep_until_done(port).await; } });
    }
    pub(super) fn checked(&mut self, id: u64, found: Found) {
        if id != self.live.scan_id || !self.live.scanning { return; }
        let now = agent::now_ms();
        match found {
            Found::Listed(mut scan) => {
                self.live.left = scan.checks.iter().filter(|c| c.verdict == Verdict::Checking).map(|c| c.route.instance.clone()).collect();
                // What passed a moment ago stays a choice while it is checked again.
                for c in scan.checks.iter_mut().filter(|c| c.verdict == Verdict::Checking) {
                    if let Some(old) = self.live.scan.checks.iter().find(|x| x.route == c.route && x.verdict == Verdict::Passed && now.saturating_sub(x.at_ms) < CHECK_TTL_MS) { *c = old.clone(); }
                }
                if !scan.reached { self.live.left.clear(); }
                self.live.scan = scan;
            }
            Found::Done(instance, verdict) => {
                self.live.left.remove(&instance);
                if let Some(c) = self.live.scan.checks.iter_mut().find(|c| c.route.instance == instance) {
                    (c.verdict, c.at_ms) = (verdict, now);
                    if let Some(o) = self.em.outage().filter(|o| o.down.from.instance == instance) {
                        match verdict { Verdict::Down(d) if !d.gone() => self.live.unreachable = true, Verdict::Passed if now > o.down.at_ms => self.live.unreachable = false, _ => {} }
                    }
                    eprintln!("emergency: account check: {instance} {}", result(c));
                }
            }
        }
        if self.live.left.is_empty() {
            (self.live.scanning, self.live.scanned_ms, self.live.show_at) = (false, now, None);
            if !self.live.scan.reached { eprintln!("emergency: account checks: T3's list could not be read"); }
        }
        self.progress();
    }
    /// After each result: the failed account resumed, or the card as soon as it may show.
    fn progress(&mut self) {
        let Some(o) = self.em.outage() else { return };
        if o.moving.is_some() || self.live.signing.is_some() { return; }
        if self.resume_in_place(&o) { return; }
        if !self.live.scanning || (!self.passed(&o).is_empty() && (self.live.early || o.card.is_some())) { self.present(); }
    }
    /// The failed account answered its check, so the failure was passing: the relay goes on where it is, at most
    /// `RESUMES` times in `FAILED_MS`, then it is an outage. Never after a spent quota or once a pick was tried.
    fn resume_in_place(&mut self, o: &Outage) -> bool {
        let now = agent::now_ms();
        let from = &o.down.from.instance;
        let works = self.live.scan.checks.iter().any(|c| c.route.instance == *from && c.verdict == Verdict::Passed && c.at_ms > o.down.at_ms);
        if !works || o.down.kind.gone() || !o.down.failed.is_empty() || o.waiting { return false; }
        let mut resumes = self.em.state.lock().unwrap().relay_memory.resumes.clone();
        resumes.retain(|(_, at)| now.saturating_sub(*at) < FAILED_MS);
        if resumes.iter().filter(|(i, _)| i == from).count() >= RESUMES { return false; }
        resumes.push((from.clone(), now));
        self.em.set(|s| s.relay_memory.resumes = resumes);
        let quiet = !o.spoke && o.card.is_none();
        eprintln!("emergency: {from} answers its check; the relay goes on there");
        self.em.set_outage(|o| o.quiet = quiet);
        let s = self.em.state.lock().unwrap().clone();
        self.go(self.route_for(&o.down, &s), false);
        true
    }
    /// The checks that passed and may be picked, and whether the countdown may go there: never an account that failed
    /// within `FAILED_MS` (no ping-pong), and nowhere once it gave up on live work. A failed pick needs a newer check.
    fn passed(&self, o: &Outage) -> Vec<(Route, bool)> {
        let now = agent::now_ms();
        let failures = self.em.state.lock().unwrap().relay_memory.failures.clone();
        let handover_failed = self.em.state.lock().unwrap().relay_memory.handover_failed.clone();
        let options = self.em.options.lock().unwrap().clone();
        let mut list: Vec<(Route, bool)> = self.live.scan.checks.iter().filter(|c| c.verdict == Verdict::Passed)
            .filter(|c| options.permits_recovery(&c.route.instance, &c.route.model))
            .filter(|c| c.route.instance != o.down.from.instance || c.at_ms > o.down.at_ms)
            .filter(|c| o.down.failed.get(&c.route.instance).is_none_or(|t| c.at_ms > *t))
            // night1130 relay-switch: a blank check proves nothing of a handover that just failed there.
            .filter(|c| handover_failed.get(&c.route.instance).is_none_or(|at| now.saturating_sub(*at) >= FAILED_MS))
            // ---- night1206 fallback ---- a local relay without the yes is offered only local models.
            .filter(|c| !self.local_hold(o) || crate::local_fallback::is_local(&c.route.instance, &c.route.model))
            .map(|c| (c.route.clone(), !o.stopped && failures.get(&c.route.instance).is_none_or(|at| now.saturating_sub(*at) >= FAILED_MS))).collect();
        list.sort_by_key(|(_, auto)| !auto);
        list
    }
    /// ---- fix1203 review ---- No countdown to a switch while the failed account's own check of this outage is still
    /// running, or once it failed with no account reason (it could not reach its host, timed out, or failed with no
    /// quota, sign-in or billing in its words) and has not passed since (`Live::unreachable`): a slow or swallowed
    /// connection is the network's, never a reason to switch. What passed is offered on a standing card.
    fn holds_countdown(&self, o: &Outage) -> bool {
        self.live.unreachable || self.live.scan.checks.iter().any(|c| c.route.instance == o.down.from.instance && c.verdict == Verdict::Checking)
    }
    /// The card for what is known now. Said only when the choices changed, or when he asked.
    fn present(&mut self) {
        let Some(o) = self.em.outage() else { return };
        if o.moving.is_some() || self.live.signing.is_some() { return; }
        let now = agent::now_ms();
        let s = self.em.state.lock().unwrap().clone();
        let from = self.route_for(&o.down, &s);
        // ---- fix1203 final check ---- the failed account's check could not reach its host (3 Dec, under load: "In a
        // minute I'll switch to codex-a" said just before the host was confirmed down): no countdown.
        let mut passed = self.passed(&o);
        if self.holds_countdown(&o) { for p in passed.iter_mut() { p.1 = false; } }
        let from_works = passed.iter().any(|(r, _)| r.instance == from.instance);
        // He waits for this account, and it works again.
        if o.waiting && from_works { return self.go(from, false); }
        if o.waiting { return self.later(&o, now); }
        // ---- night1206 fallback ---- (bug note 2026-12-06T13-26-58 point 3) a local relay: its own model when it
        // answers its check; else, without the yes, one ask and a standing wait; with it, the first that works, no card.
        if crate::local_fallback::is_local(&from.instance, &from.model) {
            if self.local_hold(&o) {
                if from_works { return self.go(from, false); }
                if !self.live.scanning {
                    let next = self.em.local_hold.lock().unwrap().stalled(now, true, vec![]);
                    if let crate::local_fallback::Next::Ask(id) = next {
                        eprintln!("emergency: the local relay model is down; asking whether a cloud model stands in");
                        self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: "Your local model isn't answering".into() });
                        self.speak(crate::local_fallback::LINE);
                        self.side.notice(crate::local_fallback::card(&id, now));
                    }
                }
                return self.later(&o, now);
            }
            // The yes is remembered: the first that works, even while the local model's own check is out.
            if let Some((r, _)) = self.passed(&o).into_iter().find(|(_, auto)| *auto) { return self.go(r, false); }
        }
        // ---- end ----
        let clock = |t: u64| agent::limits::when(t, now);
        let sign_in = |r: &Route, label: String| rec::Choice { label, description: None, pick: Pick::SignIn(r.clone()) };
        let dead_sign_in = o.down.kind == Down::SignIn;
        let claude = t3::harness::is_claude(&from.instance);
        let mut tail: Vec<rec::Choice> = vec![];
        if dead_sign_in && claude { tail.push(sign_in(&from, "Sign in again".into())); }
        let original = Original::Relay(from.clone());
        let until = o.down.until_ms.filter(|u| *u > now);
        let wait = rec::Choice { label: rec::wait_label(&original), description: until.map(|t| format!("back at {}", clock(t))), pick: Pick::Wait };
        if !passed.is_empty() {
            // A countdown that runs keeps its time and where it goes; what passed since joins the same card, unsaid.
            let running = o.card.as_ref().filter(|c| c.until_ms > now).and_then(|c| c.order.first()).filter(|r| passed.iter().any(|(p, auto)| p == *r && *auto)).cloned();
            if let Some(r) = &running { passed.sort_by_key(|(p, auto)| (p != r, !auto)); }
            let routes: Vec<rec::Choice> = passed.iter().map(|(r, _)| rec::Choice { label: r.label(), description: Some("works now".into()), pick: Pick::Route(r.clone()) }).collect();
            let more = rec::Choice { label: MORE.into(), description: None, pick: Pick::More };
            let mut shown: Vec<rec::Choice> = if routes.len() + tail.len() <= OPTIONS {
                let room = routes.len() + tail.len() < OPTIONS && !from_works;
                routes.iter().chain(&tail).cloned().chain(room.then(|| wait.clone())).collect()
            } else {
                let pages: Vec<&[rec::Choice]> = routes.chunks(OPTIONS - 1 - tail.len()).collect();
                pages[o.page % pages.len()].iter().chain(&tail).cloned().chain([more]).collect()
            };
            // A card needs a second option.
            if shown.len() < 2 { shown.push(rec::Choice { label: RECHECK.into(), description: None, pick: Pick::Recheck }); }
            let order: Vec<Route> = passed.iter().filter(|(_, auto)| *auto).map(|(r, _)| r.clone()).collect();
            let told = self.choices_key(if order.is_empty() { "pick" } else { "auto" }, &routes);
            let mut all = routes;
            all.extend(shown.iter().filter(|c| !matches!(c.pick, Pick::Route(_))).cloned());
            let quota = o.down.kind == Down::Quota;
            let back = until.filter(|_| quota).map(clock);
            let why = (!quota).then(|| said(o.down.kind));
            let headline = match (&back, why) {
                (Some(t), _) => format!("{} is out until {t}.", from.label()),
                (None, Some(w)) => format!("{}: {w}.", from.label()),
                (None, None) => format!("{} is out of quota.", from.label()),
            };
            let mut line = if order.is_empty() { format!("{}: {}. Pick where I go on the card.", rec::spoken_route(&from), said(o.down.kind)) }
                else { rec::card_line(&original, quota, back.as_deref(), &all, why) };
            if dead_sign_in && !claude { line.push_str(&format!(" To keep it, sign in to the {} app.", from.name)); }
            let notice = rec::card_notice(&original, quota, back.as_deref(), !order.is_empty(), why);
            let standing = order.is_empty();
            let aloud = running.is_none() && (std::mem::take(&mut self.live.asked) || o.told.as_ref() != Some(&told));
            self.em.set_outage(|o| o.told = Some(told));
            let same = standing && !aloud && o.card.as_ref().is_some_and(|c| c.order.is_empty() && c.choices == shown);
            if !same { self.show(&headline, None, shown, all, order, running.is_some(), aloud.then_some((line, notice))); }
            // Only a standing card looks again by itself; the countdown settles the other one.
            if standing { self.later(&o, now); }
            return;
        }
        // Nothing has passed yet: only what is certain is offered, and nothing is claimed.
        if self.live.scanning {
            if o.card.is_none() || o.card.as_ref().is_some_and(|c| !c.order.is_empty()) {
                let mut choices = tail;
                choices.push(wait);
                if choices.len() < 2 { choices.push(rec::Choice { label: RECHECK.into(), description: None, pick: Pick::Recheck }); }
                self.show("Still checking what works. Your words are kept.", None, choices.clone(), choices, vec![], false, None);
            }
            return;
        }
        let Scan { reached, checks } = self.live.scan.clone();
        let mut choices = tail;
        let mut line = if !reached { format!("{}: {}. I can't read T3 Code's list, so I don't know yet what else works. I keep what you say and look again.", rec::spoken_route(&from), said(o.down.kind)) } else {
            let others: Vec<String> = checks.iter().filter(|c| c.route.instance != from.instance).map(|c| {
                let why = match c.verdict { Verdict::Down(d) => said(d), _ => "didn't take over" };
                match c.back_ms.filter(|b| *b > now && c.verdict == Verdict::Down(Down::Quota)) { Some(b) => format!("{} {why} until {}", c.route.name, clock(b)), None => format!("{} {why}", c.route.name) }
            }).collect();
            let rest = if others.is_empty() { "T3 Code lists nothing else".to_owned() } else { format!("Nothing else works: {}", others.join(", ")) };
            for c in checks.iter().filter(|c| c.verdict == Verdict::Down(Down::SignIn) && c.route.instance != from.instance && t3::harness::is_claude(&c.route.instance)) {
                if choices.len() < OPTIONS - 1 { choices.push(sign_in(&c.route, rec::short_label(&format!("Sign in to {}", c.route.name)))); }
            }
            format!("{}: {}. {rest}.", rec::spoken_route(&from), said(o.down.kind))
        };
        // The card's two short lines: what is so, and what to do; the reasons are in what is said.
        let mut title = if reached { "Nothing works now. Your words are kept.".to_owned() } else { "T3's list can't be read. Your words are kept.".to_owned() };
        let mut advice: Option<String> = None;
        if reached {
            let first = checks.iter().filter(|c| c.verdict == Verdict::Down(Down::Quota)).filter_map(|c| c.back_ms).chain(until).filter(|b| *b > now && *b != u64::MAX).min();
            let mut apps: Vec<&str> = vec![];
            for (r, dead) in checks.iter().map(|c| (&c.route, c.verdict == Verdict::Down(Down::SignIn))).chain([(&from, dead_sign_in)]) {
                if dead && !t3::harness::is_claude(&r.instance) && !apps.contains(&r.name.as_str()) { apps.push(&r.name); }
            }
            let mut todo: Vec<String> = vec![];
            if !choices.is_empty() { todo.push("sign in again on the card".into()); }
            if !apps.is_empty() { todo.push(format!("sign in to the {} app", apps.join(" or "))); }
            if let Some(t) = first { title.push_str(&format!(" First quota back at {}.", clock(t))); }
            advice = match (choices.is_empty(), apps.is_empty()) {
                (false, true) => Some("Sign in again below.".into()),
                (true, false) => Some(format!("Or sign in to {}.", apps.join(" or "))),
                (false, false) => Some(format!("Sign in again below, or to {}.", apps.join(" or "))),
                (true, true) => None,
            };
            if let Some(t) = first { todo.push(format!("wait: the first quota is back at {}", clock(t))); }
            if !todo.is_empty() { line.push_str(&format!(" You can {}.", todo.join(", or "))); }
            line.push_str(" I keep everything you say until one works.");
        }
        choices.push(rec::Choice { label: RECHECK.into(), description: None, pick: Pick::Recheck });
        // An unread list changes no choice: it is said only when nothing else has been.
        let told = if reached { Some(self.choices_key("none", &choices)) } else { o.told.clone().or(Some("unread".into())) };
        let aloud = std::mem::take(&mut self.live.asked) || o.told != told;
        self.em.set_outage(|o| o.told = told);
        if aloud || o.card.as_ref().is_none_or(|c| c.choices != choices) {
            let why = if reached { "nothing else works yet" } else { "T3's list can't be read" };
            let notice = format!("{} {} · {why}", from.label(), said(o.down.kind));
            self.show(&title, advice.as_deref(), choices.clone(), choices, vec![], false, aloud.then_some((line, notice)));
        }
        self.later(&o, now);
    }
    /// The set of choices, whatever their order.
    fn choices_key(&self, kind: &str, choices: &[rec::Choice]) -> String {
        let mut labels: Vec<&str> = choices.iter().map(|c| c.label.as_str()).collect();
        labels.sort_unstable();
        format!("{kind}: {}", labels.join(" | "))
    }
    /// The next scan by itself: a backoff, or just after the first reset.
    fn later(&mut self, o: &Outage, now: u64) {
        if self.live.scanning { return; }
        let wait = (RECHECK_MS << o.scans.saturating_sub(1).min(5)).min(RECHECK_MAX_MS);
        let reset = self.live.scan.checks.iter().filter_map(|c| c.back_ms).chain(o.down.until_ms).filter(|b| *b > now && *b != u64::MAX).min().map(|b| b + 60_000);
        self.em.set_outage(|o| o.next_scan_ms = Some((now + wait).min(reset.unwrap_or(u64::MAX))));
    }
    /// The card: a new one in place of the last, or (`update`) the running countdown's own with more choices. `order`
    /// empty: no countdown, and it stays. `aloud`: the line and the notice.
    #[allow(clippy::too_many_arguments)]
    fn show(&mut self, headline: &str, context: Option<&str>, shown: Vec<rec::Choice>, all: Vec<rec::Choice>, order: Vec<Route>, update: bool, aloud: Option<(String, String)>) {
        let now = agent::now_ms();
        let old = self.em.outage().and_then(|o| o.card);
        let standing = order.is_empty();
        let (id, until_ms, old) = match old {
            Some(c) if update => (c.request_id, c.until_ms, None),
            // A fresh id otherwise: a late click on the card it replaces answers nothing.
            old => (format!("{}{}", rec::PREFIX, uuid::Uuid::new_v4()), now + if standing { STANDING_MS } else { rec::COUNTDOWN_MS }, old),
        };
        let card = if standing { rec::standing_card(&id, headline, context, &shown, until_ms) } else { rec::card(&id, headline, &shown, until_ms) };
        eprintln!("emergency: relay choice card: {}", shown.iter().map(|c| c.label.as_str()).collect::<Vec<_>>().join(" | "));
        self.em.set_outage(|o| { o.card = Some(rec::Open { request_id: id, until_ms, choices: shown, order }); o.all = all; });
        if let Some(c) = old { self.side.dismiss(&c.request_id); }
        if let Some((line, notice)) = aloud {
            self.live.cued += 1;
            self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: notice });
            self.speak(&line);
        }
        self.side.notice(card);
    }
    fn put_away(&mut self) {
        if let Some(c) = self.em.outage().and_then(|o| o.card) { self.side.dismiss(&c.request_id); }
        self.em.set_outage(|o| { o.card = None; o.all.clear(); });
    }
    /// The relay goes to `route`: the engine makes the move (or resumes it in place) and checks it.
    fn go(&mut self, route: Route, by_hand: bool) {
        let Some(o) = self.em.outage() else { return };
        if !by_hand && !self.em.options.lock().unwrap().permits_recovery(&route.instance, &route.model) {
            self.put_away();
            return self.later(&o, agent::now_ms());
        }
        self.stop_sign_in();
        self.put_away();
        let now = agent::now_ms();
        eprintln!("emergency: the relay goes to {}", route.label());
        (self.live.say_at, self.live.show_at) = (None, None);
        self.em.set_outage(|o| { o.moving = Some((route.clone(), now)); (o.by_hand, o.since_ms, o.held) = (by_hand, now, None); (o.forced_ms, o.menu) = (None, false); o.waiting = false; o.stopped = false; o.next_scan_ms = None; });
        if !o.quiet { self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: format!("Switching to {}", route.label()) }); }
        // ---- night1130 relay-switch (bug note 2026-11-30T07-36-39) ---- another app: a new relay thread, made by the
        // controller itself (`Msg::Hop`); the same app: the engine moves the thread in place.
        if !t3::harness::same_app(&o.down.from.instance, &route.instance) {
            self.side.hopping(&o.thread, &route);
            return self.em.send(Msg::Hop(route, now));
        }
        self.side.move_relay(&o.thread, &route, now);
    }
    /// ---- night1130 relay-switch ---- The pick made at `at` goes to another app: a new relay thread with a handover
    /// (`Running::hop`). One that does not take over goes back to the card without it.
    pub(super) async fn outage_hop(&mut self, route: Route, at: u64) {
        let Some(o) = self.em.outage() else { return };
        if o.moving.as_ref() != Some(&(route.clone(), at)) { return; }
        let why = o.down.why.clone();
        if let Err(e) = self.hop(route.harness(), &why, o.by_hand).await {
            eprintln!("emergency: {} did not take over in a new thread ({}); asking again without it", route.label(), bounded(&e, 300));
            if e == super::MISSING_CODEX_HOST { self.speak(super::MISSING_CODEX_HOST); }
            self.hop_failed(&route);
        }
    }
    /// ---- night1130 relay-switch ---- A new thread on `route` did not take over: said, and the card again without it.
    pub(super) fn hop_failed(&mut self, route: &Route) {
        let now = agent::now_ms();
        self.failed_now(&route.instance, now);
        self.handover_failed(&route.instance, now);
        self.em.set_outage(|o| { o.moving = None; o.held = None; o.waiting = false; o.quiet = false; });
        self.speak(&format!("{} didn't take over.", route.name));
        self.consider();
    }
    /// ---- night1130 relay-switch ---- A new relay thread took over during the outage: it is over, said, and what
    /// nobody answered goes in first, marked as said while the agent was down.
    pub(super) fn outage_hopped(&mut self, route: &Route) {
        let Some(o) = self.em.outage() else { return };
        self.close_outage();
        if !o.quiet {
            self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: format!("Now on {}", route.label()) });
            self.side.say(&rec::switched_line(route));
        }
        self.live.replay.extend(self.pending.iter().map(|r| r.id.clone()));
    }
    /// His pick in the Agent menu moved the thread during the outage (`move_in_place`): the engine's check of its run
    /// decides, not the countdown.
    pub(super) fn moved_by_hand(&mut self, route: Route) {
        let Some(o) = self.em.outage() else { return };
        self.stop_sign_in();
        self.put_away();
        self.side.drop_move(&o.thread);
        let now = agent::now_ms();
        (self.live.say_at, self.live.show_at) = (None, None);
        self.em.set_outage(|o| { o.moving = Some((route, now)); (o.by_hand, o.since_ms, o.held) = (true, now, None); (o.forced_ms, o.menu) = (None, true); o.next_scan_ms = None; });
    }
    /// An answer to the outage's card, a spoken one included; true when it was one.
    pub(super) fn outage_answer(&mut self, request_id: &str, label: &str) -> bool {
        let Some(o) = self.em.outage() else { return false };
        let Some(card) = o.card.clone().filter(|c| c.request_id == request_id) else { return false };
        let pick = card.choices.iter().chain(&o.all).find(|c| c.label == label).map(|c| c.pick.clone());
        eprintln!("emergency: relay choice answered: {}", if label.is_empty() { "closed" } else { label });
        match pick {
            Some(Pick::Route(r)) => { self.em.set_outage(|o| o.quiet = false); self.go(r, true) }
            Some(Pick::SignIn(r)) => self.sign_in(r),
            // The same countdown goes on, on the next page.
            Some(Pick::More) => { self.em.set_outage(|o| o.page += 1); self.present(); }
            Some(Pick::Recheck) => {
                self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: "Checking what works".into() });
                self.live.asked = true;
                self.em.set_outage(|o| o.stopped = false);
                self.rescan();
            }
            Some(Pick::Cancel) => { self.stop_sign_in(); self.put_away(); self.consider(); }
            Some(Pick::Force) => {
                let Some((_, at)) = o.moving else { return true };
                self.put_away();
                self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: "Stopping it and switching".into() });
                self.side.force_move(&o.thread, at);
                // If T3 still holds it, the card comes back.
                self.em.set_outage(|o| { o.by_hand = true; o.since_ms = agent::now_ms(); o.held = None; o.forced_ms = Some(o.since_ms); });
            }
            Some(Pick::Others) => {
                self.side.drop_move(&o.thread);
                self.put_away();
                self.em.set_outage(|o| { o.moving = None; o.held = None; });
                self.consider();
            }
            Some(Pick::Wait) => {
                // ---- fix1203 ux ---- (bug note 2026-12-03T18-42-23) the countdown's notice, on screen or still
                // waiting its turn behind another, goes with the card.
                self.side.cue(ui::HealthCue::Clear { key: ui::island::AGENT_NOTICES.into() });
                self.put_away();
                (self.live.say_at, self.live.show_at) = (None, None);
                self.em.set_outage(|o| o.waiting = true);
                let s = self.em.state.lock().unwrap().clone();
                self.side.notice(crate::emergency_local::waiting_for(&self.route_for(&o.down, &s).label(), said(o.down.kind)));
                self.later(&o, agent::now_ms());
            }
            // Closed without a choice: a sign-in ends and the choices come back, as "Cancel sign-in"; a countdown goes
            // to its first choice now, as the recovery card; a standing card just goes.
            _ if label.is_empty() => {
                if self.live.signing.is_some() { self.stop_sign_in(); self.put_away(); self.consider(); return true; }
                match card.order.first() { Some(r) => self.go(r.clone(), true), None => self.put_away() }
            }
            _ => {}
        }
        true
    }
    /// An input that arrives in the outage: a pick of a choice is made, a Stop has nothing to stop, anything else is
    /// kept; his own words also look again for what works.
    pub(super) fn outage_input(&mut self, r: Relayed) {
        if r.kind == "stop" { return; }
        let his = from_user(&r.kind);
        if let Some(w) = words_of(&r) { if self.em.spoken(&w) || self.waiting_pick(&w) { return; } }
        self.push_pending(r);
        if !his { return; }
        let Some(o) = self.em.outage() else { return };
        // ---- fix1203 ux ---- (bug note 2026-12-03T18-42-24) a move in flight is said as one: never "the agent is
        // down" while it is on its way; only its failure brings the outage's card back (`watch_move`).
        if let Some((route, _)) = &o.moving {
            if let Some(work) = o.held.as_ref().filter(|_| o.card.is_none()) { self.show_held(route, work, true); return; }
            self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: format!("Switching to {} · your words are kept", route.label()) });
            return;
        }
        // ---- fix1203 ux ---- (bug note 2026-12-03T18-42-23) he chose Wait: it holds until the account answers or he
        // picks something else. His words get the quiet waiting line only, never the countdown or the spoken card
        // again; they may look again, silently, at most every `RECHECK_MS`, and a check that passes resumes there.
        if o.waiting {
            let s = self.em.state.lock().unwrap().clone();
            self.side.notice(crate::emergency_local::waiting_for(&self.route_for(&o.down, &s).label(), "your words are kept"));
            if !self.live.scanning && agent::now_ms().saturating_sub(self.live.scanned_ms) >= RECHECK_MS { self.rescan(); }
            return;
        }
        let cued = self.live.cued;
        self.outage_words(&o);
        // Shown whatever goes on: his words never meet silence. After a card's own notice, which says more, none: it
        // would only hold that one back.
        if self.live.cued == cued { self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: "The agent is down · your words are kept".into() }); }
    }
    /// ---- fix1203 ux ---- (bug note 2026-12-03T18-42-23) While he waits the card is put away, yet naming what
    /// works ("switch to Codex") still moves there.
    fn waiting_pick(&mut self, words: &str) -> bool {
        let Some(o) = self.em.outage().filter(|o| o.waiting && o.moving.is_none()) else { return false };
        let routes: Vec<rec::Choice> = self.passed(&o).into_iter().map(|(r, _)| rec::Choice { label: r.label(), description: None, pick: Pick::Route(r) }).collect();
        let Some(Pick::Route(route)) = named(words, &routes).and_then(|l| routes.into_iter().find(|c| c.label == l)).map(|c| c.pick) else { return false };
        eprintln!("emergency: a spoken pick while waiting: {}", route.label());
        self.em.set_outage(|o| o.quiet = false);
        self.go(route, true);
        true
    }
    /// His words in an outage with no move and no wait: the card again, or a new look at what works.
    fn outage_words(&mut self, o: &Outage) {
        if self.live.signing.is_some() { return; }
        if o.stopped { self.em.set_outage(|o| o.stopped = false); }
        if self.live.scanning { self.live.asked |= o.scans > 1; return; }
        if o.card.as_ref().is_some_and(|c| !c.order.is_empty()) { return; }
        if agent::now_ms().saturating_sub(self.live.scanned_ms) >= RECHECK_MS {
            self.live.asked = true;
            self.rescan();
        } else if o.card.is_none() || o.stopped {
            self.live.asked = true;
            self.present();
        }
    }
    pub(super) fn outage_timer(&mut self) {
        let now = agent::now_ms();
        if self.em.outage().is_none() { (self.live.say_at, self.live.show_at) = (None, None); return; }
        if self.live.say_at.is_some_and(|t| t <= now) {
            let (o, s) = (self.em.outage().unwrap(), self.em.state.lock().unwrap().clone());
            let from = self.route_for(&o.down, &s);
            // ---- night1206 fallback ---- a local relay without the yes is checked alone.
            let what = if self.local_hold(&o) { "I'm checking it again" } else { "I'm checking what else works" };
            self.speak(&format!("{} can't answer: {}. {what}.", rec::spoken_route(&from), said(o.down.kind)));
        }
        if self.live.show_at.is_some_and(|t| t <= now) {
            (self.live.show_at, self.live.early) = (None, true);
            // A card already up, or his wait, is not replaced by "still checking".
            let o = self.em.outage().unwrap();
            if o.card.is_none() && !o.waiting { self.present(); } else { self.progress(); }
        }
        let Some(o) = self.em.outage() else { return };
        if o.moving.is_some() { return self.watch_move(); }
        if let Some(r) = o.card.as_ref().filter(|c| c.until_ms <= now).and_then(|c| c.order.first()) {
            eprintln!("emergency: no choice on the relay's card");
            // Only where a check of this run says it works now.
            if !self.holds_countdown(&o) && self.passed(&o).iter().any(|(p, auto)| p == r && *auto) { return self.go(r.clone(), false); }
            self.put_away();
            return self.consider();
        }
        if o.next_scan_ms.is_some_and(|t| t <= now) { self.rescan(); }
    }
    /// The controller starts: the last one's card says nothing of what works now, so no click, word or countdown of it
    /// counts. The engine's next word starts a new scan.
    pub(super) fn outage_restart(&mut self) {
        self.put_away();
        self.em.set_outage(|o| { o.next_scan_ms = None; o.held = None; o.since_ms = agent::now_ms(); });
    }
    /// Sign in again, on his click only: the failed account's own page, then one check of it.
    fn sign_in(&mut self, route: Route) {
        self.stop_sign_in();
        let Some(o) = self.em.outage() else { return };
        let (at, cancel) = (agent::now_ms(), Arc::new(std::sync::atomic::AtomicBool::new(false)));
        self.live.signing = Some((at, route.clone(), cancel.clone()));
        let mut choices = vec![rec::Choice { label: "Open the page again".into(), description: None, pick: Pick::SignIn(route.clone()) }];
        choices.extend(self.passed(&o).into_iter().filter(|(r, _)| r.instance != route.instance).take(OPTIONS - 2)
            .map(|(r, _)| rec::Choice { label: r.label(), description: None, pick: Pick::Route(r) }));
        choices.push(rec::Choice { label: CANCEL.into(), description: None, pick: Pick::Cancel });
        self.em.set_outage(|o| { o.next_scan_ms = None; o.waiting = false; o.stopped = false; });
        self.show(&format!("Sign in to {} in your browser.", route.name), None, choices.clone(), choices, vec![], false, None);
        self.speak(&format!("Sign in to {} in your browser. I carry on when it works.", route.name));
        let (accounts, port, em) = (self.side.accounts(), self.t3.clone(), self.em.clone());
        tokio::spawn(async move {
            let instance = route.instance.clone();
            let login = tokio::task::spawn_blocking(move || accounts.login(&instance, &cancel)).await.unwrap_or_else(|_| Err("the sign-in could not run".into()));
            let checked = match login {
                Ok(()) => {
                    let catalog = tokio::time::timeout(LIST_LIMIT, port.catalog()).await.ok().and_then(|c| c.ok()).unwrap_or_default();
                    let (verdict, end) = check(port.clone(), route.harness(), narrowest(&catalog, &route.instance), CHECK_LIMIT).await;
                    tokio::spawn(async move { if !matches!(end.await, Ok(Thread::Archived | Thread::None)) { sweep_until_done(port).await; } });
                    Ok(Check { verdict, route, back_ms: None, at_ms: agent::now_ms() })
                }
                Err(e) => Err(e),
            };
            em.send(Msg::SignedIn(at, checked));
        });
    }
    pub(super) fn stop_sign_in(&mut self) { if let Some((_, _, cancel)) = self.live.signing.take() { cancel.store(true, Ordering::Release); } }
    pub(super) fn signed_in(&mut self, at: u64, checked: std::result::Result<Check, String>) {
        let Some((_, route, _)) = self.live.signing.take_if(|(started, _, _)| *started == at) else {
            // Cancelled: whoever cancelled it shows what comes next; an outage left with nothing shown or due goes on.
            if checked.is_err() && self.em.outage().is_some_and(|o| o.card.is_none() && o.moving.is_none() && !o.waiting && o.next_scan_ms.is_none()) { self.consider(); }
            return;
        };
        match checked {
            Ok(c) if c.verdict == Verdict::Passed => {
                eprintln!("emergency: {} is signed in again and works", route.instance);
                self.live.scan.checks.retain(|x| x.route.instance != route.instance);
                self.live.scan.checks.push(c);
                return self.go(route, true);
            }
            Ok(c) => {
                eprintln!("emergency: {} signed in, but its check failed: {}", route.instance, result(&c));
                let why = match c.verdict { Verdict::Down(d) => said(d), _ => "it did not answer" };
                self.speak(&format!("{} signed in, but it still doesn't work: {why}.", route.name));
            }
            Err(e) if e == CANCELLED => eprintln!("emergency: the sign-in to {} was cancelled", route.instance),
            Err(e) => {
                eprintln!("emergency: the sign-in to {} failed: {}", route.instance, bounded(&e, 120));
                self.speak(&format!("The sign-in to {} didn't work.", route.name));
            }
        }
        self.put_away();
        self.consider();
    }
    // ---- night1206 fallback ----
    /// The outage's relay runs a local model and he has not said yes to a cloud model.
    fn local_hold(&self, o: &Outage) -> bool {
        crate::local_fallback::is_local(&o.down.from.instance, &o.down.from.model) && !self.em.local_hold.lock().unwrap().cloud_ok()
    }
    /// His answer to the local card during an outage: yes looks at everything now (and goes to the first that works),
    /// wait holds for the local model. False: no outage is open.
    pub(super) fn local_outage_answer(&mut self, cloud: bool) -> bool {
        let Some(o) = self.em.outage() else { return false };
        if cloud {
            self.em.set_outage(|o| { o.waiting = false; o.stopped = false; });
            self.live.scanning = false;
            self.rescan();
        } else {
            (self.live.say_at, self.live.show_at) = (None, None);
            self.em.set_outage(|o| o.waiting = true);
            self.side.notice(crate::local_fallback::waiting());
            self.later(&o, agent::now_ms());
        }
        true
    }
    // ---- end ----
    fn close_outage(&mut self) {
        self.stop_sign_in();
        self.put_away();
        self.em.set(|s| s.outage = None);
        (self.live.seen, self.live.scanning, self.live.say_at, self.live.show_at) = (false, false, None, None);
        self.side.dismiss(&format!("{}waiting", crate::emergency_local::CARD_PREFIX));
    }
    /// The relay ended or moved to another thread another way: the outage is over, and the new one takes the input.
    pub(super) fn outage_left(&mut self) {
        let s = self.em.state.lock().unwrap().clone();
        if s.outage.as_ref().is_some_and(|o| s.phase != Phase::Covering || s.thread.as_deref() != Some(o.thread.as_str())) {
            self.close_outage();
            self.side.indicator(self.em.indicator());
        }
    }
    /// The relay works again: said (unless the outage never was), then everything nobody answered goes in once, in
    /// order, marked with its time.
    async fn outage_over(&mut self) {
        let Some(o) = self.em.outage() else { return };
        self.close_outage();
        self.local_answered(); // ---- night1206 fallback ----
        self.side.indicator(self.em.indicator());
        eprintln!("emergency: the relay works again");
        match o.moving {
            _ if o.quiet => {}
            Some((r, _)) if r.instance != o.down.from.instance => {
                self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: format!("Now on {}", r.label()) });
                self.side.say(&rec::switched_line(&r));
            }
            Some((r, _)) => self.side.say(&format!("{} works again; carrying on.", rec::spoken_route(&r))),
            None => self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: "The agent works again".into() }),
        }
        // What went into runs that failed and no continued run took over (`moved_in_place`) comes before what was held.
        let lost = std::mem::take(&mut *self.em.stranded.lock().unwrap());
        let unanswered: Vec<Relayed> = {
            let mut open = self.em.open.lock().unwrap();
            let (back, rest) = std::mem::take(&mut *open).into_iter().partition(|r| lost.contains(&r.id));
            *open = rest;
            back
        };
        for r in unanswered.into_iter().rev() { if !self.pending.iter().any(|p| p.id == r.id) { self.pending.push_front(r); } }
        self.live.replay.extend(self.pending.iter().map(|r| r.id.clone()));
        self.save_held();
        if !self.pending.is_empty() { eprintln!("emergency: {} input(s) from the outage go in now", self.pending.len()); }
        // ---- fix1203 ux ---- (bug notes 2026-12-03T18-42-24-2, 2026-12-03T13-41-05) as one message, not a turn each.
        self.fold_pending();
        while let Some(r) = self.pending.pop_front() {
            if let Err(r) = self.deliver(r).await { if !self.requeue(r) { break; } }
            self.save_held();
        }
    }
    /// The line in front of an input said (or arrived) while the relay was down.
    pub(super) fn down_mark(&self, r: &Relayed) -> Option<String> {
        if !self.live.replay.contains(&r.id) { return None; }
        let at = self.em.arrived.lock().unwrap().get(&r.id).copied().map(|t| format!(" at {}", em::clock(t))).unwrap_or_default();
        let verb = if from_user(&r.kind) { "Said" } else { "Arrived" };
        Some(format!("[Heimdall] {verb}{at}, while you were down; nobody has answered it yet."))
    }
    /// A warning ahead: spoken once ever (`State::warned`), on the island again after each start.
    pub(super) fn warn(&mut self, id: String, text: String) {
        if !self.live.warned.insert(id.clone()) { return; }
        self.side.notice(ui::agent_notice::AgentNotice::line(format!("relay-warning:{id}"), text.clone(), ui::agent_notice::NoticeKind::Warning));
        if self.em.state.lock().unwrap().warned.contains(&id) { return; }
        self.em.set(|s| { s.warned.push(id); let over = s.warned.len().saturating_sub(32); s.warned.drain(..over); });
        self.side.say(&text);
    }
}
/// `sweep` again after each wait of `SWEEP`, until nothing is left; the next scan's process looks again too.
async fn sweep_until_done(port: Arc<dyn CoverT3>) {
    for wait in SWEEP {
        tokio::time::sleep(wait).await;
        if sweep(&*port).await { return; }
    }
    eprintln!("emergency: some account check threads are still not archived");
}

/// `--relay-choices`: every enabled instance and whether its check passed. It changes nothing, and every check's thread
/// is archived before it returns.
pub fn choices_cli(data: &Path) -> Result<String> {
    let home = std::env::var_os("HOME").context("home directory unavailable")?;
    let client = t3::Client::new(PathBuf::from(home).join(".t3/userdata/server-runtime.json"), Arc::new(t3::Keychain))?;
    let model = std::fs::read(data.join(em::DIR).join("state.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v["route"]["model"].as_str().map(str::to_owned));
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    rt.block_on(choices_report(Arc::new(T3Cover(Arc::new(client))), model, CHECK_LIMIT))
}
async fn choices_report(port: Arc<dyn CoverT3>, model: Option<String>, limit: Duration) -> Result<String> {
    let failed = routing::Failed { model, ..routing::Failed::default() };
    let seen: Arc<Mutex<Scan>> = Default::default();
    let into = seen.clone();
    let found = Arc::new(move |f: Found| {
        let mut scan = into.lock().unwrap();
        match f {
            Found::Listed(s) => *scan = s,
            Found::Done(i, v) => if let Some(c) = scan.checks.iter_mut().find(|c| c.route.instance == i) { c.verdict = v },
        }
    });
    let ends = scan(port, None, failed, em::default_order(), BTreeMap::new(), BTreeMap::new(), limit, found).await;
    let mut threads = vec![];
    for (instance, end) in ends {
        threads.push(format!("{instance} {}", match end.await.unwrap_or(Thread::Unknown) {
            Thread::Archived => "archived",
            Thread::None => "no thread was made",
            Thread::Open => "NOT archived (Heimdall archives it at its next start or outage)",
            Thread::Unknown => "NOT known: its launch failed and T3 could not be asked",
        }));
    }
    let scan = seen.lock().unwrap().clone();
    anyhow::ensure!(scan.reached, "T3 Code's list of providers could not be read");
    let checks = scan.checks.iter().map(|c| format!("{} {}", c.route.instance, result(c))).collect::<Vec<_>>().join("\n");
    Ok(format!("{checks}\n\nCheck threads:\n{}", threads.join("\n")))
}

#[cfg(test)]
#[path = "emergency_outage_tests.rs"]
pub(super) mod tests;
