//! ---- night1201 network ---- The internet as Heimdall sees it (bug note 2026-11-30T16-06-00).
//!
//! From 15:47 to 16:02 on 30 Nov the internet dropped and every relay run failed with "Can't reach the API server
//! (ENOTFOUND)". Heimdall read it as the relay's account failing: it checked every account, put up switch cards, sent
//! "Your last run failed…" into a dead network, and only came back because Toby switched models by hand. Toby asked
//! why. Expected (the note): Heimdall knows it is the network, not the account, holds his words, says so once, and the
//! moment api.anthropic.com is reachable again puts the held words into the same relay thread within seconds.
//!
//! Two parts, shared by the relay's harness engine (`t3::harness`), its controller (`app::emergency`), the crew
//! (`t3::crew`) and the background jobs (`app::background_gate`):
//! - `is_network_drop`: a failure's own text says the network dropped (DNS, refused or reset connections, timeouts,
//!   offline). Never an account's fault: `accounts::gone_reason` answers `None` for it.
//! - `Net`: one process-wide reachability state per provider (`of`, `for_name`; review 1201 #1), each watched by one
//!   task (`Net::watch`). A failure that reads as a drop makes that provider's state `suspect`; its watcher then
//!   resolves the provider's host and opens a TCP connection to it (no model call), at once and then with a backoff up
//!   to `MAX_WAIT`, until it answers. Everyone else only reads the state or waits for its changes (`subscribe`). Only a
//!   confirmed `Down` holds or pauses anything (review 1201 #3): words alone, a timeout or a reset, never do.
//! - ---- fix1203 net ---- (bug notes 2026-12-03T18-42-22, 2026-12-03T13-16-20) The Mac's own link, from the system
//!   (`Path`, `mac`, `watch_mac`), never from DNS: while it is offline no name is resolved (an 8-second getaddrinfo
//!   poller through the 3 Dec hotspot drops left api.anthropic.com failing in the Mac's DNS cache for 4 and 15 minutes
//!   after the link was back); once back, the host is resolved by a direct DNS query (`dns`) and connected to, and the
//!   Mac's resolver is asked only then: a host that answers while it fails is `Phase::DnsStuck`, held like `Down`.
//! - ---- fix1203 review ---- Heimdall's own query failing is not the host down: the Mac's resolver and a connection to
//!   what it gave are asked too, and only both failing is `Down`. Both families (A and AAAA) are asked and dialled; a
//!   link-local resolver keeps its scope; a refused query ends at once; a new interface or resolver list settles again.
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::watch;

/// Claude Code's API. Codex or Grok answering proves nothing of it (30 Nov 15:58:38 they passed while api.anthropic.com
/// still did not resolve for 3.5 minutes), and it proves nothing of them: each provider's own host is probed.
pub const HOST: &str = "api.anthropic.com";

// ---- review 1201 #1 ----
/// A model provider whose host is probed on its own. Until review 1201 only api.anthropic.com was watched, so once it
/// was down every relay input was held and every background job paused, whichever provider they were on: on 30 Nov
/// Anthropic's DNS failed while Codex and Grok answered, and Toby moved the relay to Codex by hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Provider { Anthropic, OpenAi, Google, Xai }
impl Provider {
    pub const ALL: [Provider; 4] = [Provider::Anthropic, Provider::OpenAi, Provider::Google, Provider::Xai];
    /// The host probed for it: Claude Code's API; Codex on a ChatGPT sign-in (its `chatgpt.com/backend-api/codex`);
    /// Antigravity's Cloud Code API; xAI's API for Grok.
    pub fn host(self) -> &'static str {
        match self {
            Provider::Anthropic => HOST,
            Provider::OpenAi => "chatgpt.com",
            Provider::Google => "cloudcode-pa.googleapis.com",
            Provider::Xai => "api.x.ai",
        }
    }
    /// The provider of a T3 harness instance ("claudeAgent_claude_code_2", "codex", "antigravity", "grok"), a
    /// background provider id ("anthropic", "chatgpt", "t3:codex") or an endpoint's URL or host. `None`: a local
    /// engine, a host on this Mac's own network, or a provider with no host of its own here (OpenCode, Cursor, a custom
    /// server): nothing of it is ever held or paused for the network.
    pub fn of(name: &str) -> Option<Provider> {
        let low = name.trim().to_ascii_lowercase();
        let low = low.strip_prefix("t3:").unwrap_or(&low);
        let host = low.split("://").nth(1).map(|r| r.split(['/', ':', '?']).next().unwrap_or(""));
        if let Some(h) = host.or_else(|| low.contains('.').then_some(low)) {
            let on = |d: &str| h == d || h.ends_with(&format!(".{d}"));
            return if on("anthropic.com") || on("claude.ai") { Some(Provider::Anthropic) }
                else if on("openai.com") || on("chatgpt.com") { Some(Provider::OpenAi) }
                else if on("googleapis.com") { Some(Provider::Google) }
                else if on("x.ai") { Some(Provider::Xai) }
                else { None };
        }
        let app = low.split('_').next().unwrap_or(low);
        match app {
            "claudeagent" | "claude" | "anthropic" | "claude-code" | "claudecode" => Some(Provider::Anthropic),
            "codex" | "openai" | "chatgpt" => Some(Provider::OpenAi),
            "antigravity" | "gemini" | "google" => Some(Provider::Google),
            "grok" | "xai" => Some(Provider::Xai),
            _ => None,
        }
    }
}
/// The network as `p`'s host sees it: one state and one watcher per provider.
pub fn of(p: Provider) -> &'static Net {
    static NETS: std::sync::LazyLock<[Net; 4]> = std::sync::LazyLock::new(|| Provider::ALL.map(|p| Net::new(p.host())));
    &NETS[Provider::ALL.iter().position(|x| *x == p).unwrap_or(0)]
}
/// The network of the provider `name` runs on (`Provider::of`); `None` for a local or unknown one.
pub fn for_name(name: &str) -> Option<&'static Net> { Provider::of(name).map(of) }
/// Whether `name`'s provider host is confirmed down. A local engine or an unknown provider never is.
pub fn down_for(name: &str) -> bool { for_name(name).is_some_and(Net::is_down) }
// ---- end review 1201 #1 ----
/// The first wait after a failed probe, doubling to `MAX_WAIT`: the note's target is the relay answering within 15 s of
/// the host resolving again.
pub const FIRST_WAIT: Duration = Duration::from_secs(1);
pub const MAX_WAIT: Duration = Duration::from_secs(8);
/// One probe's limit for each of its two steps (the name, then the connection).
pub const PROBE_LIMIT: Duration = Duration::from_secs(3);

/// Whether a failed run's, call's or check's own text says the network dropped: no route to the provider's host,
/// whatever the account. Claude Code, 30 Nov 15:50: "API Error: Can't reach the API server (ENOTFOUND)" and
/// "getaddrinfo ENOTFOUND api.anthropic.com" (`isNetworkDown: true`). T3 Code's own errors ("T3_TIMEOUT: no answer
/// within 15000 ms") are about T3 on this Mac, never the internet.
pub fn is_network_drop(text: &str) -> bool {
    let low = text.to_lowercase().replace('\u{2019}', "'");
    if low.trim_start().starts_with("t3_") { return false; }
    const WORDS: &[&str] = &[
        // Node's and libc's codes.
        "enotfound", "eai_again", "eai_noname", "eai_fail", "econnrefused", "econnreset", "etimedout", "enetunreach", "enetdown",
        "ehostunreach", "ehostdown", "econnaborted", "epipe", "isnetworkdown",
        // Claude Code, Codex and the HTTP clients in words.
        "can't reach the api server", "cannot reach the api server", "unable to reach the api", "could not reach the api",
        "unable to connect to api", "unable to connect to the api", "connection error", "connection refused", "connection reset",
        "connection timed out", "connect timeout", "request timed out", "operation timed out", "timed out connecting",
        "network is unreachable", "network is down", "no route to host", "getaddrinfo", "dns error", "dns lookup failed",
        "failed to lookup address", "could not resolve host", "name resolution", "nodename nor servname", "temporary failure in name resolution",
        "you appear to be offline", "appears to be offline", "internet connection appears to be offline", "no internet connection",
        "network connection was lost", "socket hang up", "fetch failed", "stream disconnected", "error sending request",
        // ---- fix1203 net (bug note 2026-12-03T18-42-21) ---- T3 Code's wrappers of Claude Code's failed retries: on 3 Dec
        // 17:27 and 17:37 "Provider error: Claude API unknown." (no ENOTFOUND in it) opened an account outage while the
        // Mac was offline. Words alone never hold anything: the watcher probes the host first (`Net::seen`).
        "claude api unknown", "provider retry:", "api error: can't reach", "api error: cannot reach", "can't reach the api",
        "cannot reach the api", "apiconnectionerror", "api connection error", "network error", "network request failed",
        "failed to fetch", "err_network", "err_internet_disconnected", "err_name_not_resolved", "gateway in front of it is not responding",
    ];
    WORDS.iter().any(|w| low.contains(w))
}

// ---- review 1201 #3 ----
/// Whether a failure's text names the host itself as unreachable: its name did not resolve, or no route to it, or the
/// machine is offline. A timeout, a refused or reset connection, a hung-up socket or a dropped stream may be the
/// provider's own trouble with the network fine: those only ask the watcher to look (`is_network_drop`), and never mark
/// a background job's fault as the network's (`app::background_gate::fault`).
pub fn is_unreachable(text: &str) -> bool {
    let low = text.to_lowercase().replace('\u{2019}', "'");
    if low.trim_start().starts_with("t3_") { return false; }
    const WORDS: &[&str] = &[
        "enotfound", "eai_again", "eai_noname", "eai_fail", "enetunreach", "enetdown", "ehostunreach", "ehostdown", "isnetworkdown",
        "can't reach the api server", "cannot reach the api server", "network is unreachable", "network is down", "no route to host",
        "getaddrinfo", "dns error", "dns lookup failed", "failed to lookup address", "could not resolve host", "name resolution",
        "nodename nor servname", "you appear to be offline", "appears to be offline", "no internet connection",
        // ---- fix1203 net ----
        "api error: can't reach", "can't reach the api", "err_internet_disconnected", "err_name_not_resolved",
    ];
    WORDS.iter().any(|w| low.contains(w))
}
// ---- end review 1201 #3 ----

/// Where the network stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The host answered last, or nothing has failed.
    Up,
    /// A call failed as a drop; the watcher is looking now.
    Checking,
    /// The host did not answer since `State::since_ms` (`State::offline`: the Mac itself has no network path).
    Down,
    /// ---- fix1203 net ---- The Mac is online, the host's name resolves through a direct DNS query and the host takes a
    /// connection, but the Mac's own resolver (getaddrinfo, which Claude Code uses) still fails for it: the Mac's DNS cache
    /// holds a failure for the host (3 Dec 13:00-13:04 and 17:51-18:06). Held like `Down`: nothing switches.
    DnsStuck,
}
impl Phase {
    /// ---- fix1203 net ---- Whether the relay and the background jobs wait for the network now.
    pub fn holds(self) -> bool { matches!(self, Phase::Down | Phase::DnsStuck) }
}

// ---- fix1203 net ----
/// One drop as it really happened (bug note 2026-12-03T13-16-20: "the internet was down from 12:54 to 13:03" was the
/// watcher's first check, not the outage): when it began, when the Mac had no network path and when it had one again,
/// when the Mac's DNS cache was found stuck, and when the host answered again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Episode {
    pub from_ms: u64,
    /// When the Mac lost its network path in this drop, and when it had one again.
    pub offline_ms: Option<u64>,
    pub online_ms: Option<u64>,
    /// When the Mac's resolver was first found failing while the host answered a direct query.
    pub stuck_ms: Option<u64>,
    pub back_ms: Option<u64>,
}
impl Episode {
    /// The drop in words, for the relay: what was down, from when to when.
    pub fn words(&self, host: &str, back_ms: u64) -> String {
        let at = |t: u64| crate::limits::when(t, t);
        let back = self.back_ms.unwrap_or(back_ms);
        match (self.offline_ms, self.online_ms, self.stuck_ms) {
            (Some(off), Some(on), Some(_)) => format!("The Mac was offline from {} to {}, and its DNS cache kept failing {host} until {}", at(off), at(on), at(back)),
            (Some(off), Some(on), None) if back.saturating_sub(on) > 60_000 => format!("The Mac was offline from {} to {}, and {host} answered again at {}", at(off), at(on), at(back)),
            (Some(off), _, _) => format!("The Mac was offline from {} to {}", at(off.min(self.from_ms)), at(back)),
            (None, _, Some(_)) => format!("The Mac's DNS cache kept failing {host} from {} to {}, though the internet worked", at(self.from_ms), at(back)),
            (None, _, None) => format!("The internet was down from {} to {}", at(self.from_ms), at(back)),
        }
    }
}
// ---- end fix1203 net ----

/// The network's state and its history in times.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    pub phase: Phase,
    /// When the drop now open was first seen (`Checking` or `Down`).
    pub since_ms: Option<u64>,
    /// When a probe last passed (the host resolved and took a connection).
    pub ok_ms: Option<u64>,
    /// How many drops were confirmed so far (each `Down`).
    pub drops: u64,
    /// ---- fix1203 net ---- The Mac itself has no network path now (from the system, never from DNS).
    pub offline: bool,
    /// The drop now open, or the last one once it is over (its times for the relay).
    pub episode: Option<Episode>,
}
impl Default for State {
    fn default() -> Self { State { phase: Phase::Up, since_ms: None, ok_ms: None, drops: 0, offline: false, episode: None } }
}

/// What a thread's failed run seen at `failed_ms` says now (`Net::seen`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// Not known yet: the watcher is looking (and wakes whoever waits on `subscribe` when it knows).
    Checking,
    /// The host does not answer: the network is down, since then.
    Down(u64),
    /// The host answered after the failure: the network is up.
    Up,
}

// ---- fix1203 net (bug notes 2026-12-03T18-42-22, 2026-12-03T13-16-20) ----
/// The Mac's own connectivity, from the system (configd), never from DNS: whether a primary interface carries a
/// default route, which one, and the default resolver's servers (`scutil --dns`, resolver #1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// The system could be read; `false`: nothing is known, and the watcher acts as if online with public resolvers.
    pub known: bool,
    pub online: bool,
    pub interface: Option<String>,
    /// ---- fix1203 review #3 ---- On port 53, a link-local one with its scope (`resolver_addr`).
    pub resolvers: Vec<SocketAddr>,
}
impl Default for Link {
    fn default() -> Self { Link { known: false, online: true, interface: None, resolvers: vec![] } }
}
impl Link {
    /// Online with a resolver configured (or nothing known): a probe may run.
    pub fn ready(&self) -> bool { self.online && (!self.known || !self.resolvers.is_empty()) }
}
/// The Mac's connectivity as the system reports it. A fake in tests.
pub trait Path: Send + Sync {
    fn link(&self) -> Link;
    /// ---- fix1203 review #7 ---- The same for `watch_mac`, off the async runtime where the read can block.
    fn read(&self) -> Pin<Box<dyn Future<Output = Link> + Send + '_>> {
        let link = self.link();
        Box::pin(async move { link })
    }
    // ---- night1208 power ----
    /// Resolves when the link may have changed: after `LINK_POLL` by default (the fakes in tests); the system's path
    /// waits for configd's change notice instead (`SystemPath`).
    fn changed(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(tokio::time::sleep(LINK_POLL))
    }
    // ---- end night1208 power ----
}
/// The real one: configd's `State:/Network/Global/IPv4` and `IPv6` (the primary interface) and `State:/Network/Global/DNS`
/// (the default resolver). A local read, no network traffic.
pub struct SystemPath;
impl Path for SystemPath {
    fn link(&self) -> Link { sc::link() }
    /// ---- fix1203 review #7 ---- On a blocking thread (the app's runtime is current_thread), with that thread's one store.
    fn read(&self) -> Pin<Box<dyn Future<Output = Link> + Send + '_>> {
        Box::pin(async { tokio::task::spawn_blocking(sc::link).await.unwrap_or_default() })
    }
    // ---- night1208 power ---- (bug note 2026-12-05T15-54-06: idle wakeups) The link was read every second: a wakeup,
    // a blocking-thread hop and three configd requests a second for the life of the app. configd now tells us when one
    // of the three keys changes (`sc::watch`), so it is read on that notice, and every `LINK_FALLBACK` in case a notice
    // is lost. Where the notice cannot be registered, the one-second poll stays.
    fn changed(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {
            match sc::watch() {
                Some(notice) => { let _ = tokio::time::timeout(LINK_FALLBACK, notice.notified()).await; }
                None => tokio::time::sleep(LINK_POLL).await,
            }
        })
    }
    // ---- end night1208 power ----
}

// ---- fix1203 review #3 ----
/// A resolver as configd names it ("192.168.1.1", "fe80::1%en0", "fe80::1%4") on port 53, its scope kept: without it a
/// link-local resolver cannot be asked. `None`: not an address, or a link-local one whose interface is not known.
pub fn resolver_addr(s: &str) -> Option<SocketAddr> {
    parse_resolver(s, |name| std::ffi::CString::new(name).map(|c| unsafe { libc::if_nametoindex(c.as_ptr()) }).unwrap_or(0))
}
fn parse_resolver(s: &str, index: impl Fn(&str) -> u32) -> Option<SocketAddr> {
    let (ip, scope) = match s.trim().split_once('%') { Some((ip, z)) => (ip, Some(z)), None => (s.trim(), None) };
    match ip.parse::<IpAddr>().ok()? {
        IpAddr::V4(v4) => Some(SocketAddr::new(IpAddr::V4(v4), 53)),
        IpAddr::V6(v6) => {
            let id = scope.map_or(0, |z| z.parse::<u32>().unwrap_or_else(|_| index(z)));
            let link_local = v6.segments()[0] & 0xffc0 == 0xfe80;
            if link_local && id == 0 { return None; }
            Some(SocketAddr::V6(std::net::SocketAddrV6::new(v6, 53, 0, id)))
        }
    }
}
// ---- end fix1203 review ----
/// How often the Mac's link is read, and how long after it is back (with a resolver) before the first probe: on 3 Dec at
/// 17:51:32.285 a lookup landed 307 ms before en0 came up and 596 ms before the default resolver was published.
pub const LINK_POLL: Duration = Duration::from_secs(1);
/// ---- night1208 power ---- With configd's change notices, the link is still read this often in case one is lost.
pub const LINK_FALLBACK: Duration = Duration::from_secs(10);
pub const SETTLE: Duration = Duration::from_secs(2);
/// While the Mac's DNS cache is stuck, its resolver is asked again this often (each ask is answered from the cache on
/// this Mac, no packet goes out).
pub const STUCK_WAIT: Duration = Duration::from_secs(8);
/// Online with no default resolver named this long: probed anyway, with the public resolvers.
pub const NO_RESOLVER_WAIT: Duration = Duration::from_secs(10);
/// Public resolvers asked after the Mac's own, so a broken hotspot resolver is not taken for an unreachable host.
/// ---- fix1203 review #2 ---- Their IPv6 addresses last, for a network with no IPv4 route.
pub const PUBLIC_RESOLVERS: [SocketAddr; 4] = {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};
    [
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(1, 1, 1, 1), 53)),
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 53)),
        SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111), 53, 0, 0)),
        SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888), 53, 0, 0)),
    ]
};

/// The Mac's link for every watcher: one reader of the system (`watch_mac`), every `Net::watch` subscribed.
pub fn mac() -> &'static watch::Sender<Link> {
    static MAC: std::sync::LazyLock<watch::Sender<Link>> = std::sync::LazyLock::new(|| watch::Sender::new(Link::default()));
    &MAC
}
/// Whether the Mac itself has no network path now (as last read; `false` while nothing is known).
pub fn mac_offline() -> bool { let l = mac().borrow(); l.known && !l.online }
/// Reads the Mac's link into `mac()` whenever it may have changed (`Path::changed`) until its task ends.
pub async fn watch_mac(path: &dyn Path) {
    watch_into(path, mac()).await
}
async fn watch_into(path: &dyn Path, into: &watch::Sender<Link>) {
    loop {
        let link = path.read().await;
        into.send_if_modified(|l| {
            if *l == link { return false; }
            if l.online != link.online || l.resolvers.is_empty() != link.resolvers.is_empty() {
                eprintln!("network: the Mac is {} (interface {}, {} resolver(s))", if link.online { "online" } else { "offline" }, link.interface.as_deref().unwrap_or("none"), link.resolvers.len());
            }
            *l = link;
            true
        });
        path.changed().await;
    }
}

/// The label of the one action that clears a DNS cache stuck on a failure: macOS lets only an administrator flush
/// mDNSResponder. Offered on the island after a few minutes stuck (`app::dns_clear`), run only on his tap.
pub const CLEAR_DNS_CACHE: &str = "Clear the Mac's DNS cache";
/// The command behind `CLEAR_DNS_CACHE`: macOS asks for an administrator's password itself. Never run without Toby's
/// own click.
pub fn clear_dns_cache_command() -> std::process::Command {
    let mut c = std::process::Command::new("/usr/bin/osascript");
    c.args(["-e", "do shell script \"/usr/bin/dscacheutil -flushcache; /usr/bin/killall -HUP mDNSResponder\" with administrator privileges"]);
    c
}
// ---- end fix1203 net ----

// ---- fix1203 review #1 ----
/// What the Mac's own resolver gave for a host, and whether an address of it took a connection (`Probe::system`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// No address: an error, nothing, or no answer within `PROBE_LIMIT`.
    Fails,
    /// Addresses, and none took a connection.
    Resolves,
    /// An address it gave took a connection on port 443.
    Connects,
}
/// ---- fix1203 review #2, #5 ---- The longest a whole direct probe takes, every resolver and connection in it.
pub const DIRECT_LIMIT: Duration = Duration::from_secs(10);
/// After one family's answer, how long the other's is waited for.
pub const FAMILY_GRACE: Duration = Duration::from_millis(300);
// ---- end fix1203 review ----

/// One probe of a host. No model call, nothing sent to the provider.
pub trait Probe: Send + Sync {
    /// ---- fix1203 net ---- The host's name through a direct DNS query to `resolvers` (then the public ones), never
    /// the Mac's resolver cache, and a TCP connection to an address it gave on port 443. ---- fix1203 review ---- A and
    /// AAAA, both families dialled, every resolver tried in turn, all within `DIRECT_LIMIT`.
    fn direct<'a>(&'a self, host: &'a str, resolvers: &'a [SocketAddr]) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>>;
    /// The Mac's own resolver (getaddrinfo, the one Claude Code uses) and a connection to what it gave. Asked only once
    /// online and settled, after `direct`. ---- fix1203 review #1 ---- Also when `direct` failed: on a network where
    /// Heimdall's own queries never get through (IPv6-only, a firewall app, encrypted DNS) it is the only way in.
    fn system<'a>(&'a self, host: &'a str) -> Pin<Box<dyn Future<Output = Lookup> + Send + 'a>>;
}
/// The real probe.
pub struct TcpProbe;
impl Probe for TcpProbe {
    fn direct<'a>(&'a self, host: &'a str, resolvers: &'a [SocketAddr]) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(direct_via(resolvers, move |server| dns::query_ips(server, host, PROBE_LIMIT), |ips| connect_any(ips, PROBE_LIMIT)))
    }
    fn system<'a>(&'a self, host: &'a str) -> Pin<Box<dyn Future<Output = Lookup> + Send + 'a>> {
        Box::pin(async move {
            let Ok(Ok(addrs)) = tokio::time::timeout(PROBE_LIMIT, tokio::net::lookup_host((host, 443))).await else { return Lookup::Fails };
            let ips = pick(addrs.map(|a| a.ip()));
            if ips.is_empty() { Lookup::Fails } else if connect_any(ips, PROBE_LIMIT).await { Lookup::Connects } else { Lookup::Resolves }
        })
    }
}

// ---- fix1203 review ----
/// The direct probe with its query and its dial given: the Mac's first two resolvers, then the public ones, each asked
/// once; the first address that takes a connection ends it. Review #5: a resolver whose answers do not connect (a
/// captive or local one) never ends it, the next is asked; addresses already dialled are not dialled again. Everything
/// within `DIRECT_LIMIT`.
async fn direct_via<Q, C>(resolvers: &[SocketAddr], query: impl Fn(SocketAddr) -> Q, dial: impl Fn(Vec<IpAddr>) -> C) -> bool
where Q: Future<Output = Option<Vec<IpAddr>>>, C: Future<Output = bool> {
    let all = async {
        let (mut asked, mut dialled) = (Vec::<SocketAddr>::new(), Vec::<IpAddr>::new());
        for server in resolvers.iter().take(2).chain(PUBLIC_RESOLVERS.iter()) {
            if asked.contains(server) { continue; }
            asked.push(*server);
            let Some(addrs) = query(*server).await else { continue };
            let fresh: Vec<IpAddr> = pick(addrs).into_iter().filter(|a| !dialled.contains(a)).collect();
            if fresh.is_empty() { continue; }
            dialled.extend(&fresh);
            if dial(fresh).await { return true; }
        }
        false
    };
    tokio::time::timeout(DIRECT_LIMIT, all).await.unwrap_or(false)
}
/// Review #2: up to two addresses of each family, IPv6 first; both families are dialled at once (`connect_any`).
pub fn pick(addrs: impl IntoIterator<Item = IpAddr>) -> Vec<IpAddr> {
    let all: Vec<IpAddr> = addrs.into_iter().collect();
    let mut out: Vec<IpAddr> = all.iter().filter(|a| a.is_ipv6()).take(2).copied().collect();
    out.extend(all.iter().filter(|a| a.is_ipv4()).take(2));
    out
}
/// Whether any of `ips` takes a TCP connection on port 443 within `limit`, all dialled at once.
async fn connect_any(ips: Vec<IpAddr>, limit: Duration) -> bool {
    let mut dials = tokio::task::JoinSet::new();
    for ip in ips {
        dials.spawn(async move { tokio::net::TcpStream::connect(SocketAddr::new(ip, 443)).await.is_ok() });
    }
    let first = async {
        while let Some(r) = dials.join_next().await { if r.unwrap_or(false) { return true; } }
        false
    };
    tokio::time::timeout(limit, first).await.unwrap_or(false)
}
/// Review #1: one look's verdict from the direct probe and the Mac's resolver. Down only when both fail; a host the
/// Mac's resolver reaches is up whatever Heimdall's own query found; a host that answers directly while the Mac's
/// resolver gives nothing is `DnsStuck`.
pub fn verdict(direct: bool, system: Lookup) -> Verdict {
    match (direct, system) {
        (true, Lookup::Fails) => Verdict::DnsStuck,
        (true, _) | (false, Lookup::Connects) => Verdict::Up,
        (false, _) => Verdict::Unreachable,
    }
}
// ---- end fix1203 review ----

/// What one look found (`Net::observe`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The host resolved through the Mac's resolver and took a connection (directly found, or reached through the Mac's
    /// resolver alone).
    Up,
    /// The host answered neither a direct query and connection nor the Mac's resolver and a connection.
    Unreachable,
    /// The host answers, the Mac's resolver still fails for it (`Phase::DnsStuck`).
    DnsStuck,
}

/// The reachability state and its one watcher.
pub struct Net {
    host: String,
    tx: watch::Sender<State>,
    kick: tokio::sync::Notify,
    watching: AtomicBool,
}
impl Net {
    pub fn new(host: &str) -> Net {
        Net { host: host.to_owned(), tx: watch::Sender::new(State::default()), kick: tokio::sync::Notify::new(), watching: AtomicBool::new(false) }
    }
    pub fn host(&self) -> &str { &self.host }
    pub fn state(&self) -> State { *self.tx.borrow() }
    /// Whether the relay and the jobs on this host wait for it: confirmed down, or the Mac's DNS cache stuck on it.
    pub fn is_down(&self) -> bool { self.state().phase.holds() }
    /// Every change of the state, newest first seen.
    pub fn subscribe(&self) -> watch::Receiver<State> { self.tx.subscribe() }
    /// A call failed and its text reads as a drop (`is_network_drop`): the watcher looks at once. Nothing changes while
    /// a drop is already open.
    pub fn suspect(&self, now_ms: u64) {
        let opened = self.tx.send_if_modified(|s| {
            if s.phase != Phase::Up { return false; }
            s.phase = Phase::Checking;
            s.since_ms = Some(now_ms);
            true
        });
        if opened { eprintln!("network: a call failed as a network drop; checking {}", self.host); }
        self.kick.notify_one();
    }
    /// A thread's run failed as a drop at `failed_ms`: what is known of the network for it now. A probe that passed
    /// after the failure is `Up`; otherwise it is suspected (`suspect`) and stays `Checking` until the watcher knows.
    pub fn seen(&self, failed_ms: u64, now_ms: u64) -> Seen {
        let s = self.state();
        match s.phase {
            Phase::Down | Phase::DnsStuck => Seen::Down(s.since_ms.unwrap_or(failed_ms)),
            Phase::Up if s.ok_ms.is_some_and(|ok| ok >= failed_ms) => Seen::Up,
            Phase::Up => { self.suspect(now_ms); Seen::Checking }
            Phase::Checking => Seen::Checking,
        }
    }
    /// The watcher's word on one probe at `now_ms`: the host answered (`ok`) or not. Public for the app's scenario
    /// tests, which set a provider's state without a network.
    pub fn probed(&self, ok: bool, now_ms: u64) { self.observe(if ok { Verdict::Up } else { Verdict::Unreachable }, now_ms) }
    /// ---- fix1203 net ---- One look's verdict at `now_ms`.
    pub fn observe(&self, verdict: Verdict, now_ms: u64) {
        let host = &self.host;
        self.tx.send_if_modified(|s| {
            let before = *s;
            match verdict {
                Verdict::Up => {
                    if s.phase.holds() { eprintln!("network: {host} answers again; the drop is over"); }
                    if s.phase != Phase::Up { if let Some(e) = s.episode.as_mut().filter(|e| e.back_ms.is_none()) { e.back_ms = Some(now_ms); } }
                    s.phase = Phase::Up;
                    s.since_ms = None;
                    s.ok_ms = Some(now_ms);
                    s.offline = false;
                }
                Verdict::Unreachable if matches!(s.phase, Phase::Checking | Phase::DnsStuck) => {
                    if s.phase == Phase::Checking {
                        eprintln!("network: {host} does not answer; the network is down");
                        s.drops += 1;
                        s.episode = Some(Episode { from_ms: s.since_ms.unwrap_or(now_ms), ..Episode::default() });
                    }
                    s.phase = Phase::Down;
                }
                Verdict::DnsStuck if s.phase != Phase::Up => {
                    if s.phase != Phase::DnsStuck { eprintln!("network: {host} answers, but the Mac's DNS cache still holds a failure for it; the relay waits"); }
                    if s.phase == Phase::Checking {
                        s.drops += 1;
                        s.episode = Some(Episode { from_ms: s.since_ms.unwrap_or(now_ms), ..Episode::default() });
                    }
                    if let Some(e) = s.episode.as_mut() { e.stuck_ms.get_or_insert(now_ms); }
                    s.phase = Phase::DnsStuck;
                }
                _ => {}
            }
            *s != before
        });
    }
    /// ---- fix1203 net ---- The Mac has no network path at `now_ms`: down with nothing asked (a lookup now is what leaves
    /// a failure in the Mac's DNS cache), since then.
    pub fn offline(&self, now_ms: u64) {
        let host = &self.host;
        self.tx.send_if_modified(|s| {
            let before = *s;
            if !s.phase.holds() {
                if s.phase == Phase::Up || s.since_ms.is_none() { s.since_ms = Some(now_ms); }
                s.drops += 1;
                s.episode = Some(Episode { from_ms: s.since_ms.unwrap_or(now_ms).min(now_ms), ..Episode::default() });
                eprintln!("network: the Mac is offline; {host} waits for it");
            }
            s.phase = Phase::Down;
            s.offline = true;
            if let Some(e) = s.episode.as_mut() { e.offline_ms.get_or_insert(now_ms); e.online_ms = None; }
            *s != before
        });
    }
    /// ---- fix1203 net ---- The Mac has a network path again at `now_ms` (the host is probed after `SETTLE`).
    fn online(&self, now_ms: u64) {
        self.tx.send_if_modified(|s| {
            if !s.offline { return false; }
            s.offline = false;
            if let Some(e) = s.episode.as_mut() { e.online_ms = Some(now_ms); }
            true
        });
    }
    /// The one watcher, until its task ends. ---- fix1203 net ---- It never resolves while the Mac is offline: it follows
    /// the Mac's link (`mac`), marks the host down the moment the link goes, and once the link is back with a resolver
    /// waits `SETTLE`, then probes the host directly (`Probe::direct`), and only then asks the Mac's resolver
    /// (`Probe::system`): a host that answers while the Mac's resolver fails is `DnsStuck`; ---- fix1203 review ---- one
    /// that neither reaches is `Down` (`verdict`). A new interface or resolver list settles again, and a look the link
    /// moved under counts for nothing. While the network is up it
    /// is idle until a drop is suspected or the link goes; then it probes at once, after `FIRST_WAIT` doubling to
    /// `MAX_WAIT`, until the host answers. Only one runs at a time; a second call returns at once.
    pub async fn watch(&self, mut link: watch::Receiver<Link>, probe: &dyn Probe, clock: &dyn crate::clock::Clock) {
        if self.watching.swap(true, Ordering::AcqRel) { return; }
        struct Done<'a>(&'a AtomicBool);
        impl Drop for Done<'_> { fn drop(&mut self) { self.0.store(false, Ordering::Release); } }
        let _done = Done(&self.watching);
        // A link that is ready when the watcher starts has settled.
        let mut ready_at: Option<tokio::time::Instant> = link.borrow().ready().then(|| tokio::time::Instant::now() - SETTLE);
        // ---- fix1203 review #6 ---- The interface and resolvers the settle was counted for.
        let mut settled_on = route(&link.borrow());
        let mut wait = FIRST_WAIT;
        let mut closed = false;
        let mut no_resolver: Option<tokio::time::Instant> = None;
        loop {
            let now_link = link.borrow_and_update().clone();
            if !now_link.online {
                ready_at = None;
                no_resolver = None;
                self.offline(clock.now_ms());
                wait = FIRST_WAIT;
                closed = changed(&mut link, None, closed).await;
                continue;
            }
            self.online(clock.now_ms());
            // ---- fix1203 review #6 ---- Another interface or resolver list while online (Wi-Fi to the hotspot, Tailscale
            // adding 100.100.100.100 1.7 s after the link): the settle starts again.
            let on = route(&now_link);
            if on != settled_on { settled_on = on; ready_at = None; }
            if !now_link.ready() {
                // Online with no resolver yet: nothing is asked, for `NO_RESOLVER_WAIT` (17:51:32 on 3 Dec it came 289 ms
                // after the link). Review of fix1203 #2: a network that never names one (an encrypted-DNS profile, a
                // DHCP with no DNS server) is probed after that with the public resolvers, never left `Checking`.
                let since = *no_resolver.get_or_insert_with(tokio::time::Instant::now);
                if tokio::time::Instant::now() < since + NO_RESOLVER_WAIT {
                    ready_at = None;
                    closed = changed(&mut link, Some(since + NO_RESOLVER_WAIT), closed).await;
                    continue;
                }
            } else {
                no_resolver = None;
            }
            let at = *ready_at.get_or_insert_with(tokio::time::Instant::now);
            if self.state().phase == Phase::Up {
                wait = FIRST_WAIT;
                tokio::select! {
                    _ = self.kick.notified() => {}
                    c = changed(&mut link, None, closed) => closed = c,
                }
                continue;
            }
            let settled = at + SETTLE;
            if tokio::time::Instant::now() < settled {
                closed = changed(&mut link, Some(settled), closed).await;
                continue;
            }
            let resolvers = if now_link.known { now_link.resolvers.clone() } else { vec![] };
            let direct = probe.direct(&self.host, &resolvers).await;
            // ---- fix1203 review #6 ---- The link moved meanwhile (after either step): what the probe found says
            // nothing, and the settle starts again for the new link.
            if *link.borrow() != now_link { continue; }
            let system = probe.system(&self.host).await;
            if *link.borrow() != now_link { continue; }
            match verdict(direct, system) {
                Verdict::Up => self.observe(Verdict::Up, clock.now_ms()),
                Verdict::Unreachable => {
                    self.observe(Verdict::Unreachable, clock.now_ms());
                    closed = changed(&mut link, Some(tokio::time::Instant::now() + wait), closed).await;
                    wait = (wait * 2).min(MAX_WAIT);
                }
                Verdict::DnsStuck => {
                    self.observe(Verdict::DnsStuck, clock.now_ms());
                    wait = FIRST_WAIT;
                    closed = changed(&mut link, Some(tokio::time::Instant::now() + STUCK_WAIT), closed).await;
                }
            }
        }
    }
}
/// ---- fix1203 review #6 ---- What a settle is counted for: the interface and its resolvers.
fn route(l: &Link) -> (Option<String>, Vec<SocketAddr>) { (l.interface.clone(), l.resolvers.clone()) }
/// Waits for the link to change, or until `until`. A link whose sender is gone never changes again: then only the
/// time passes (or `LINK_POLL` without one). Returns whether the sender is gone.
async fn changed(link: &mut watch::Receiver<Link>, until: Option<tokio::time::Instant>, closed: bool) -> bool {
    let deadline = until.unwrap_or_else(|| tokio::time::Instant::now() + if closed { LINK_POLL } else { Duration::from_secs(24 * 3600) });
    if closed { tokio::time::sleep_until(deadline).await; return true; }
    tokio::select! {
        r = link.changed() => r.is_err(),
        _ = tokio::time::sleep_until(deadline) => false,
    }
}

// ---- fix1203 net ----
/// A direct DNS query: one question over UDP to one server, so the answer never comes from the Mac's resolver cache.
/// ---- fix1203 review ---- A and AAAA (`query_ips`), and a refused query ends at once (`reply`).
pub mod dns {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    use std::time::Duration;
    /// The record kinds asked.
    pub const A: u16 = 1;
    pub const AAAA: u16 = 28;
    /// The query for `host`'s records of `kind` with id `id` (recursion desired).
    pub fn query(id: u16, host: &str, kind: u16) -> Option<Vec<u8>> {
        let mut q = Vec::with_capacity(32 + host.len());
        q.extend_from_slice(&id.to_be_bytes());
        q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
        for label in host.trim_end_matches('.').split('.') {
            if label.is_empty() || label.len() > 63 { return None; }
            q.push(label.len() as u8);
            q.extend_from_slice(label.as_bytes());
        }
        q.push(0);
        q.extend_from_slice(&kind.to_be_bytes());
        q.extend_from_slice(&[0, 1]);
        Some(q)
    }
    fn skip_name(b: &[u8], mut i: usize) -> Option<usize> {
        loop {
            let len = *b.get(i)? as usize;
            if len == 0 { return Some(i + 1); }
            if len & 0xC0 == 0xC0 { return (i + 2 <= b.len()).then_some(i + 2); }
            i += 1 + len;
        }
    }
    // ---- fix1203 review #4 ----
    /// What one datagram says to query `id`.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Reply {
        /// Not a reply to it (another id, not a response, too short): wait on.
        Other,
        /// Its reply, refused (SERVFAIL, NXDOMAIN or any error code; a MagicDNS or hotspot resolver) or unreadable:
        /// nothing from this server, and the next one is asked at once.
        Failed,
        /// Its addresses (A and AAAA; none for a name with no record of the kind asked).
        Answers(Vec<IpAddr>),
    }
    /// One datagram read as a reply to query `id`.
    pub fn reply(id: u16, b: &[u8]) -> Reply {
        if b.len() < 12 || u16::from_be_bytes([b[0], b[1]]) != id || b[2] & 0x80 == 0 { return Reply::Other; }
        if b[3] & 0x0F != 0 { return Reply::Failed; }
        records(b).map_or(Reply::Failed, Reply::Answers)
    }
    fn records(b: &[u8]) -> Option<Vec<IpAddr>> {
        let (qd, an) = (u16::from_be_bytes([b[4], b[5]]), u16::from_be_bytes([b[6], b[7]]));
        let mut i = 12;
        for _ in 0..qd { i = skip_name(b, i)? + 4; }
        let mut out = vec![];
        for _ in 0..an {
            i = skip_name(b, i)?;
            let head = b.get(i..i + 10)?;
            let (kind, len) = (u16::from_be_bytes([head[0], head[1]]), u16::from_be_bytes([head[8], head[9]]) as usize);
            let data = b.get(i + 10..i + 10 + len)?;
            match (kind, len) {
                (A, 4) => out.push(IpAddr::V4(Ipv4Addr::new(data[0], data[1], data[2], data[3]))),
                (AAAA, 16) => out.push(IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(data).ok()?))),
                _ => {}
            }
            i += 10 + len;
        }
        Some(out)
    }
    /// The addresses in a reply to query `id`; `None` for anything but its readable, unrefused reply.
    pub fn answers(id: u16, b: &[u8]) -> Option<Vec<IpAddr>> {
        match reply(id, b) { Reply::Answers(a) => Some(a), _ => None }
    }
    /// `host`'s records of `kind` from `server`, within `limit`; `None` when it did not answer, refused, or named none.
    pub async fn ask(server: SocketAddr, host: &str, kind: u16, limit: Duration) -> Option<Vec<IpAddr>> {
        let id = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.subsec_nanos() as u16) ^ kind;
        let packet = query(id, host, kind)?;
        let bind: SocketAddr = if server.is_ipv4() { "0.0.0.0:0".parse().ok()? } else { "[::]:0".parse().ok()? };
        let socket = tokio::net::UdpSocket::bind(bind).await.ok()?;
        // A link-local server's scope rides in its address (`super::resolver_addr`).
        socket.connect(server).await.ok()?;
        let wait = async {
            socket.send(&packet).await.ok()?;
            let mut buf = [0u8; 1500];
            loop {
                let n = socket.recv(&mut buf).await.ok()?;
                match reply(id, &buf[..n]) {
                    Reply::Other => continue,
                    Reply::Failed => return None,
                    Reply::Answers(a) => return Some(a),
                }
            }
        };
        tokio::time::timeout(limit, wait).await.ok().flatten().filter(|a| !a.is_empty())
    }
    // ---- fix1203 review #2 ----
    /// `host`'s A and AAAA addresses from `server`, both asked at once within `limit`; once one family answers, the
    /// other is waited for `FAMILY_GRACE` more (a resolver that drops AAAA questions costs no full limit).
    pub async fn query_ips(server: SocketAddr, host: &str, limit: Duration) -> Option<Vec<IpAddr>> {
        let (v4, v6) = (ask(server, host, A, limit), ask(server, host, AAAA, limit));
        tokio::pin!(v4, v6);
        let (first, v4_first) = tokio::select! { r = &mut v4 => (r, true), r = &mut v6 => (r, false) };
        let grace = if first.is_some() { super::FAMILY_GRACE } else { limit };
        let rest = async { if v4_first { (&mut v6).await } else { (&mut v4).await } };
        let second = tokio::time::timeout(grace, rest).await.ok().flatten();
        let mut out = first.unwrap_or_default();
        out.extend(second.unwrap_or_default());
        (!out.is_empty()).then_some(out)
    }
    // ---- end fix1203 review ----
}

/// configd, read through SystemConfiguration (no crate links it; the few calls are declared here).
#[cfg(target_os = "macos")]
mod sc {
    use super::Link;
    use std::ffi::{c_char, c_void, CString};
    type Ref = *const c_void;
    const UTF8: u32 = 0x0800_0100;
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(alloc: Ref, s: *const c_char, encoding: u32) -> Ref;
        fn CFStringGetCString(s: Ref, buf: *mut c_char, size: isize, encoding: u32) -> u8;
        fn CFDictionaryGetValue(d: Ref, key: Ref) -> Ref;
        fn CFArrayGetCount(a: Ref) -> isize;
        fn CFArrayGetValueAtIndex(a: Ref, i: isize) -> Ref;
        fn CFGetTypeID(v: Ref) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFArrayGetTypeID() -> usize;
        fn CFDictionaryGetTypeID() -> usize;
        fn CFRelease(v: Ref);
    }
    #[link(name = "SystemConfiguration", kind = "framework")]
    unsafe extern "C" {
        fn SCDynamicStoreCreate(alloc: Ref, name: Ref, callout: *const c_void, context: *const c_void) -> Ref;
        fn SCDynamicStoreCopyValue(store: Ref, key: Ref) -> Ref;
    }
    /// An owned CF object, released once.
    struct Owned(Ref);
    impl Drop for Owned { fn drop(&mut self) { if !self.0.is_null() { unsafe { CFRelease(self.0) } } } }
    fn cfstr(s: &str) -> Owned {
        let c = CString::new(s).unwrap_or_default();
        Owned(unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), UTF8) })
    }
    fn string(v: Ref) -> Option<String> {
        if v.is_null() || unsafe { CFGetTypeID(v) != CFStringGetTypeID() } { return None; }
        let mut buf = [0 as c_char; 256];
        (unsafe { CFStringGetCString(v, buf.as_mut_ptr(), buf.len() as isize, UTF8) } != 0)
            .then(|| unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned())
    }
    /// A dictionary value of the store by key, and one field of it (borrowed from the dictionary).
    fn field<T>(store: Ref, key: &str, name: &str, read: impl FnOnce(Ref) -> Option<T>) -> Option<T> {
        let k = cfstr(key);
        let dict = Owned(unsafe { SCDynamicStoreCopyValue(store, k.0) });
        if dict.0.is_null() || unsafe { CFGetTypeID(dict.0) != CFDictionaryGetTypeID() } { return None; }
        let n = cfstr(name);
        read(unsafe { CFDictionaryGetValue(dict.0, n.0) })
    }
    // ---- fix1203 review #7 ----
    thread_local! {
        /// This thread's one store, made on its first read and kept (CF objects never leave their thread); and how many
        /// were made here.
        static STORE: std::cell::RefCell<Option<Owned>> = const { std::cell::RefCell::new(None) };
        pub static MADE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    pub fn link() -> Link {
        STORE.with_borrow_mut(|store| {
            if store.is_none() {
                let name = cfstr("heimdall-net");
                let made = Owned(unsafe { SCDynamicStoreCreate(std::ptr::null(), name.0, std::ptr::null(), std::ptr::null()) });
                if made.0.is_null() { return Link::default(); }
                MADE.set(MADE.get() + 1);
                *store = Some(made);
            }
            store.as_ref().map_or_else(Link::default, |s| read(s.0))
        })
    }
    // ---- end fix1203 review ----
    // ---- night1208 power ----
    unsafe extern "C" {
        static kCFTypeArrayCallBacks: c_void;
        fn CFArrayCreate(alloc: Ref, values: *const Ref, count: isize, callbacks: *const c_void) -> Ref;
        fn dispatch_queue_create(label: *const c_char, attr: Ref) -> Ref;
    }
    #[link(name = "SystemConfiguration", kind = "framework")]
    unsafe extern "C" {
        fn SCDynamicStoreSetNotificationKeys(store: Ref, keys: Ref, patterns: Ref) -> u8;
        fn SCDynamicStoreSetDispatchQueue(store: Ref, queue: Ref) -> u8;
    }
    /// The keys `read` reads.
    pub const KEYS: [&str; 3] = ["State:/Network/Global/IPv4", "State:/Network/Global/IPv6", "State:/Network/Global/DNS"];
    static NOTICE: tokio::sync::Notify = tokio::sync::Notify::const_new();
    extern "C" fn changed(_store: Ref, _keys: Ref, _info: *mut c_void) {
        // A stored permit when nobody waits yet: a change between a read and the next wait is not missed.
        NOTICE.notify_one();
    }
    /// configd's change notice for `KEYS`, registered once for the process on its own dispatch queue (the store and
    /// queue live as long as the process). None when it cannot be registered.
    pub fn watch() -> Option<&'static tokio::sync::Notify> {
        struct Registered(bool);
        static ONCE: std::sync::OnceLock<Registered> = std::sync::OnceLock::new();
        ONCE.get_or_init(|| Registered(unsafe { register() })).0.then_some(&NOTICE)
    }
    unsafe fn register() -> bool {
        unsafe {
            let name = cfstr("heimdall-net-watch");
            let store = SCDynamicStoreCreate(std::ptr::null(), name.0, changed as *const c_void, std::ptr::null());
            if store.is_null() { return false; }
            let keys: Vec<Owned> = KEYS.iter().map(|k| cfstr(k)).collect();
            let refs: Vec<Ref> = keys.iter().map(|k| k.0).collect();
            let array = Owned(CFArrayCreate(std::ptr::null(), refs.as_ptr(), refs.len() as isize, (&raw const kCFTypeArrayCallBacks).cast()));
            let label = CString::new("heimdall.net.watch").unwrap_or_default();
            let queue = dispatch_queue_create(label.as_ptr(), std::ptr::null());
            let ok = !array.0.is_null() && !queue.is_null()
                && SCDynamicStoreSetNotificationKeys(store, array.0, std::ptr::null()) != 0
                && SCDynamicStoreSetDispatchQueue(store, queue) != 0;
            if !ok { CFRelease(store); }
            ok
        }
    }
    // ---- end night1208 power ----
    fn read(store: Ref) -> Link {
        let interface = field(store, "State:/Network/Global/IPv4", "PrimaryInterface", string)
            .or_else(|| field(store, "State:/Network/Global/IPv6", "PrimaryInterface", string));
        let resolvers = field(store, "State:/Network/Global/DNS", "ServerAddresses", |a| {
            if a.is_null() || unsafe { CFGetTypeID(a) != CFArrayGetTypeID() } { return None; }
            // ---- fix1203 review #3 ---- "fe80::1%en0" keeps its scope.
            Some((0..unsafe { CFArrayGetCount(a) }).filter_map(|i| super::resolver_addr(&string(unsafe { CFArrayGetValueAtIndex(a, i) })?)).collect::<Vec<_>>())
        }).unwrap_or_default();
        Link { known: true, online: interface.is_some(), interface, resolvers }
    }
}
#[cfg(not(target_os = "macos"))]
mod sc {
    pub fn link() -> super::Link { super::Link::default() }
    pub fn watch() -> Option<&'static tokio::sync::Notify> { None }
}
// ---- end fix1203 net ----

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{Clock, SimClock};
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    /// A host that answers only once `up` is set; counts its probes. The Mac's resolver answers as the host does.
    struct Flag { up: Arc<AtomicBool>, probes: Arc<AtomicUsize> }
    impl Probe for Flag {
        fn direct<'a>(&'a self, _: &'a str, _: &'a [SocketAddr]) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
            self.probes.fetch_add(1, Ordering::SeqCst);
            let up = self.up.load(Ordering::SeqCst);
            Box::pin(async move { up })
        }
        fn system<'a>(&'a self, _: &'a str) -> Pin<Box<dyn Future<Output = Lookup> + Send + 'a>> {
            let up = self.up.load(Ordering::SeqCst);
            Box::pin(async move { if up { Lookup::Connects } else { Lookup::Fails } })
        }
    }
    // ---- night1208 power ----
    /// A path that says when it changed, as configd's notice does.
    struct Noticed { link: std::sync::Mutex<Link>, notice: Arc<tokio::sync::Notify>, reads: AtomicUsize }
    impl Path for Noticed {
        fn link(&self) -> Link { self.reads.fetch_add(1, Ordering::SeqCst); self.link.lock().unwrap().clone() }
        fn changed(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            let n = self.notice.clone();
            Box::pin(async move { n.notified().await })
        }
    }
    /// Bug note 2026-12-05T15-54-06 (idle wakeups): the link is read once and then only on a change notice, not every
    /// second; a change is in the watch at once.
    #[tokio::test(start_paused = true)]
    async fn the_link_is_read_on_a_change_notice_not_every_second() {
        let path = Arc::new(Noticed { link: std::sync::Mutex::new(ready_link()), notice: Arc::new(tokio::sync::Notify::new()), reads: AtomicUsize::new(0) });
        let into = Arc::new(watch::Sender::new(Link::default()));
        let (p, i) = (path.clone(), into.clone());
        let task = tokio::spawn(async move { watch_into(p.as_ref(), &i).await });
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(*into.borrow(), ready_link());
        tokio::time::sleep(Duration::from_secs(120)).await;
        assert_eq!(path.reads.load(Ordering::SeqCst), 1, "no reads without a notice");
        let offline = Link { known: true, online: false, interface: None, resolvers: vec![] };
        *path.link.lock().unwrap() = offline.clone();
        path.notice.notify_one();
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(*into.borrow(), offline);
        assert_eq!(path.reads.load(Ordering::SeqCst), 2);
        task.abort();
    }
    /// configd takes the registration for the three keys (a local, read-only request; no prompt).
    #[cfg(target_os = "macos")]
    #[test]
    fn configd_change_notices_register() {
        assert!(sc::watch().is_some());
        assert!(sc::watch().is_some(), "registered once, then reused");
    }
    // ---- end night1208 power ----
    /// A link that is online with a resolver.
    fn ready_link() -> Link { Link { known: true, online: true, interface: Some("en0".into()), resolvers: vec!["172.20.10.1:53".parse().unwrap()] } }

    /// Bug note 2026-11-30T16-06-00: the drop's own words are a drop; an account's, a glitch of T3 on this Mac, or a
    /// reply are not.
    #[test]
    fn a_network_drop_is_known_by_its_words_and_nothing_else_is() {
        for drop in [
            "API Error: Can't reach the API server (ENOTFOUND)",
            "getaddrinfo ENOTFOUND api.anthropic.com",
            "Error: connect ECONNREFUSED 160.79.104.10:443",
            "read ECONNRESET",
            "Request timed out.",
            "error sending request for url (https://api.openai.com/v1/responses): dns error: failed to lookup address information",
            "getaddrinfo EAI_AGAIN api.anthropic.com",
            "The Internet connection appears to be offline.",
            "{\"type\":\"api_error\",\"isNetworkDown\":true}",
            "connect ETIMEDOUT 160.79.104.10:443",
            "Network is unreachable (os error 51)",
        ] {
            assert!(is_network_drop(drop), "{drop}");
        }
        for not in [
            "Claude Code can't use your Claude subscription, usually because a payment is past due",
            "You've hit your weekly limit · resets Dec 3, 1pm",
            "Failed to authenticate: this login reached its time limit and cannot be renewed.",
            "API Error: 529 Overloaded",
            "T3_TIMEOUT: no answer within 15000 ms. A mutation may have been accepted",
            "it failed twice in a row",
            "Process exited with code 1",
        ] {
            assert!(!is_network_drop(not), "{not}");
        }
    }

    /// Review 1201 #3: DNS failures and "Can't reach the API server" name the host unreachable; a timeout, a reset or a
    /// dropped stream reads as a drop to look into, never as the host gone.
    #[test]
    fn only_dns_and_unreachable_words_name_the_host_unreachable() {
        for strong in ["API Error: Can't reach the API server (ENOTFOUND)", "getaddrinfo EAI_AGAIN api.anthropic.com", "Network is unreachable (os error 51)",
                       "dns error: failed to lookup address information", "The Internet connection appears to be offline."] {
            assert!(is_unreachable(strong) && is_network_drop(strong), "{strong}");
        }
        for weak in ["Request timed out.", "Connection error.", "stream disconnected before completion", "socket hang up", "TypeError: fetch failed", "write EPIPE", "read ECONNRESET"] {
            assert!(is_network_drop(weak) && !is_unreachable(weak), "{weak}");
        }
    }

    /// Review 1201 #1: each provider is known by its own host, from a T3 instance, a background provider id or an
    /// endpoint's URL; a local engine or a server on this Mac's network is none, so nothing of it waits for the network.
    #[test]
    fn each_provider_is_known_by_its_own_host_and_a_local_engine_by_none() {
        for (name, p) in [
            ("claudeAgent", Provider::Anthropic), ("claudeAgent_claude_code_2", Provider::Anthropic), ("anthropic", Provider::Anthropic),
            ("https://api.anthropic.com", Provider::Anthropic), ("t3:claudeAgent", Provider::Anthropic),
            ("codex", Provider::OpenAi), ("t3:codex", Provider::OpenAi), ("chatgpt", Provider::OpenAi), ("https://api.openai.com/v1", Provider::OpenAi),
            ("antigravity", Provider::Google), ("grok", Provider::Xai), ("https://api.x.ai/v1", Provider::Xai),
        ] {
            assert_eq!(Provider::of(name), Some(p), "{name}");
        }
        for local in ["local", "http://127.0.0.1:8080/v1", "http://localhost:11434", "opencode", "cursor", "https://opencode.ai/inference/go/openai/v1", ""] {
            assert_eq!(Provider::of(local), None, "{local}");
        }
        let hosts: std::collections::HashSet<&str> = Provider::ALL.iter().map(|p| p.host()).collect();
        assert_eq!(hosts.len(), 4, "one host per provider");
        assert_eq!(of(Provider::Anthropic).host(), HOST);
        assert_eq!(for_name("grok").map(Net::host), Some("api.x.ai"));
    }

    /// Review 1201 #1: Anthropic's host down says nothing of Codex's: 30 Nov, Anthropic's DNS failed while Codex and
    /// Grok answered.
    #[test]
    fn one_providers_drop_leaves_the_others_up() {
        let anthropic = of(Provider::Anthropic);
        anthropic.suspect(1_000);
        anthropic.probed(false, 1_001);
        assert!(down_for("claudeAgent") && down_for("anthropic"));
        assert!(!down_for("codex") && !down_for("grok") && !down_for("antigravity") && !down_for("local"));
        anthropic.probed(true, 1_002);
        assert!(!down_for("claudeAgent"));
    }

    /// One watcher: a suspected drop is probed at once; a failed probe makes it down; it is probed again with a
    /// backoff that never waits more than `MAX_WAIT`, and the first probe that passes ends the drop.
    #[tokio::test(start_paused = true)]
    async fn the_watcher_finds_the_drop_then_the_return_within_its_longest_wait() {
        let net = Arc::new(Net::new(HOST));
        let clock = SimClock::at(1_000);
        let (up, probes) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
        let probe = Flag { up: up.clone(), probes: probes.clone() };
        let (w, c) = (net.clone(), clock.clone());
        let (_link, rx) = watch::channel(ready_link());
        let task = tokio::spawn(async move { w.watch(rx, &probe, &c).await });
        let mut changes = net.subscribe();
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(probes.load(Ordering::SeqCst), 0, "nothing is probed while nothing failed");
        assert_eq!(net.seen(900, 1_000), Seen::Checking, "a failure with no probe since is suspected");
        changes.changed().await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(net.state().phase, Phase::Down);
        assert_eq!(net.seen(900, 1_000), Seen::Down(1_000));
        assert!(net.is_down());
        // A long drop: the waits grow but stay at `MAX_WAIT`.
        tokio::time::sleep(Duration::from_secs(120)).await;
        let during = probes.load(Ordering::SeqCst);
        assert!(during <= 2 + 120 / MAX_WAIT.as_secs() as usize + 2, "a backoff, not a busy loop: {during} probes");
        // The host answers: seen within one `MAX_WAIT`.
        clock.set(200_000);
        up.store(true, Ordering::SeqCst);
        tokio::time::sleep(MAX_WAIT + Duration::from_millis(10)).await;
        let s = net.state();
        assert_eq!((s.phase, s.ok_ms, s.drops), (Phase::Up, Some(200_000), 1));
        assert_eq!(net.seen(900, 200_001), Seen::Up, "a run that failed before the return is past the drop");
        // A second watcher does nothing beside the first.
        let again = Flag { up, probes: probes.clone() };
        tokio::time::timeout(Duration::from_secs(1), net.watch(watch::channel(ready_link()).1, &again, &clock)).await.expect("a second watcher returns at once");
        task.abort();
        let _ = clock.now_ms();
    }

    // ---- fix1203 net ----
    /// A host and a Mac resolver set by hand; counts each kind of ask.
    struct Two { direct: Arc<AtomicBool>, system: Arc<std::sync::Mutex<Lookup>>, directs: Arc<AtomicUsize>, systems: Arc<AtomicUsize> }
    impl Two {
        fn new() -> Two { Two { direct: Arc::new(AtomicBool::new(false)), system: Arc::new(std::sync::Mutex::new(Lookup::Fails)), directs: Arc::default(), systems: Arc::default() } }
        fn set_system(&self, l: Lookup) { *self.system.lock().unwrap() = l; }
        fn share(&self) -> Two { Two { direct: self.direct.clone(), system: self.system.clone(), directs: self.directs.clone(), systems: self.systems.clone() } }
        fn asks(&self) -> (usize, usize) { (self.directs.load(Ordering::SeqCst), self.systems.load(Ordering::SeqCst)) }
    }
    impl Probe for Two {
        fn direct<'a>(&'a self, _: &'a str, _: &'a [SocketAddr]) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
            self.directs.fetch_add(1, Ordering::SeqCst);
            let ok = self.direct.load(Ordering::SeqCst);
            Box::pin(async move { ok })
        }
        fn system<'a>(&'a self, _: &'a str) -> Pin<Box<dyn Future<Output = Lookup> + Send + 'a>> {
            self.systems.fetch_add(1, Ordering::SeqCst);
            let ok = *self.system.lock().unwrap();
            Box::pin(async move { ok })
        }
    }

    /// Bug note 2026-12-03T18-42-22: through the 3 Dec hotspot drops the watcher asked getaddrinfo for
    /// api.anthropic.com every 8 s, and at 17:51:32.285 one ask landed 307 ms before en0 came up; the name then failed
    /// from the Mac's DNS cache for 15 minutes. Now: the link goes, the host is down at once and nothing is asked, however
    /// long and however many calls fail; the link comes back with no resolver, still nothing; the resolver comes, and
    /// only after `SETTLE` one direct probe, then one ask of the Mac's resolver, and it is up.
    #[tokio::test(start_paused = true)]
    async fn nothing_is_resolved_while_the_mac_is_offline_and_one_probe_after_link_up_and_settle_brings_it_back() {
        let net = Arc::new(Net::new(HOST));
        let clock = SimClock::at(1_000);
        let probe = Two::new();
        let seen = probe.share();
        let (link, rx) = watch::channel(ready_link());
        let (w, c) = (net.clone(), clock.clone());
        let task = tokio::spawn(async move { w.watch(rx, &probe, &c).await });
        tokio::time::sleep(Duration::from_millis(10)).await;
        // The hotspot drops.
        clock.set(10_000);
        link.send_replace(Link { known: true, online: false, interface: None, resolvers: vec![] });
        tokio::time::sleep(Duration::from_millis(10)).await;
        let s = net.state();
        assert_eq!((s.phase, s.offline, s.since_ms), (Phase::Down, true, Some(10_000)), "down the moment the link goes");
        assert!(net.is_down());
        for i in 0..40 {
            net.suspect(20_000 + i);
            assert!(matches!(net.seen(20_000 + i, 20_000 + i), Seen::Down(10_000)));
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
        assert_eq!(seen.asks(), (0, 0), "ten minutes offline: no name resolved, by any means");
        // en0 comes up before the resolver is published (17:51:32.592 vs 32.881).
        clock.set(700_000);
        link.send_replace(Link { known: true, online: true, interface: Some("en0".into()), resolvers: vec![] });
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(seen.asks(), (0, 0), "online with no resolver: nothing asked");
        assert!(!net.state().offline && net.is_down());
        seen.direct.store(true, Ordering::SeqCst);
        seen.set_system(Lookup::Connects);
        clock.set(705_000);
        link.send_replace(ready_link());
        tokio::time::sleep(SETTLE - Duration::from_millis(100)).await;
        assert_eq!(seen.asks(), (0, 0), "nothing before the settle");
        clock.set(707_000);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(seen.asks(), (1, 1), "one direct probe, then one ask of the Mac's resolver");
        let s = net.state();
        assert_eq!((s.phase, s.offline, s.ok_ms), (Phase::Up, false, Some(707_000)));
        let e = s.episode.expect("the drop's times are kept");
        assert_eq!((e.from_ms, e.offline_ms, e.online_ms, e.stuck_ms, e.back_ms), (10_000, Some(10_000), Some(700_000), None, Some(707_000)));
        task.abort();
    }

    /// 3 Dec 13:00-13:04: the Mac was online and YouTube worked, but getaddrinfo failed for api.anthropic.com in 4 ms.
    /// A host that answers a direct query and a connection while the Mac's resolver fails is `DnsStuck`: held like a
    /// drop (never an account's fault), said by its own name, and up the first time the Mac's resolver works again.
    #[tokio::test(start_paused = true)]
    async fn a_host_that_answers_while_the_macs_resolver_fails_is_dns_stuck_and_held() {
        let net = Arc::new(Net::new(HOST));
        let clock = SimClock::at(1_000);
        let probe = Two::new();
        let seen = probe.share();
        seen.direct.store(true, Ordering::SeqCst);
        let (_link, rx) = watch::channel(ready_link());
        let (w, c) = (net.clone(), clock.clone());
        let task = tokio::spawn(async move { w.watch(rx, &probe, &c).await });
        assert_eq!(net.seen(900, 1_000), Seen::Checking);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let s = net.state();
        assert_eq!(s.phase, Phase::DnsStuck);
        assert!(net.is_down() && s.phase.holds(), "held like a drop");
        assert_eq!(net.seen(900, 1_100), Seen::Down(1_000));
        assert!(s.episode.is_some_and(|e| e.stuck_ms == Some(1_000)));
        // Asked again only every `STUCK_WAIT`, never a busy loop.
        tokio::time::sleep(Duration::from_secs(60)).await;
        let (_, systems) = seen.asks();
        assert!(systems <= 2 + 60 / STUCK_WAIT.as_secs() as usize, "{systems} asks in a minute");
        clock.set(250_000);
        seen.set_system(Lookup::Connects);
        tokio::time::sleep(STUCK_WAIT + Duration::from_millis(50)).await;
        let s = net.state();
        assert_eq!((s.phase, s.ok_ms), (Phase::Up, Some(250_000)));
        assert!(s.episode.is_some_and(|e| e.back_ms == Some(250_000) && e.offline_ms.is_none()));
        task.abort();
    }

    /// Bug note 2026-12-03T18-42-21: T3 Code's wrappers of Claude Code's failed retries read as a drop (so the host is
    /// probed before anything else), never as a dead account.
    #[test]
    fn the_provider_wrappers_of_a_failed_retry_read_as_a_drop() {
        for text in ["Provider error: Claude API unknown.", "Provider retry: Claude API unknown. [turn-item:provider:claudeAgent]",
                     "Provider error: API Error: Can't reach the API server — check your internet or DNS (ENOTFOUND)",
                     "Provider error: Claude sent nothing for 10 minutes. The API or a gateway in front of it is not responding.",
                     "APIConnectionError: Connection error.", "TypeError: Failed to fetch"] {
            assert!(is_network_drop(text), "{text}");
            assert_eq!(crate::accounts::gone_reason(text), None, "{text}");
        }
        assert!(!is_network_drop("Provider error: Claude Code can't use your Claude subscription, usually because a payment is past due"));
        assert!(!is_unreachable("Provider error: Claude API unknown."), "a wrapper alone never names the host unreachable");
    }

    /// The direct query and its reply, byte by byte (a compressed answer name, a CNAME before the address).
    #[test]
    fn a_direct_dns_query_is_built_and_its_reply_read() {
        let q = dns::query(0xBEEF, "api.anthropic.com", dns::A).unwrap();
        assert_eq!(&q[..4], &[0xBE, 0xEF, 0x01, 0x00]);
        assert_eq!(&q[12..], b"\x03api\x09anthropic\x03com\x00\x00\x01\x00\x01");
        let mut r = q.clone();
        r[2] = 0x81; r[3] = 0x80; r[7] = 2;
        // CNAME api.anthropic.com -> x.example (pointer to the question name), then its A record.
        r.extend_from_slice(&[0xC0, 12, 0, 5, 0, 1, 0, 0, 0, 60, 0, 11, 1, b'x', 7, b'e', b'x', b'a', b'm', b'p', b'l', b'e', 0]);
        r.extend_from_slice(&[0xC0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 160, 79, 104, 10]);
        assert_eq!(dns::answers(0xBEEF, &r), Some(vec![IpAddr::V4(std::net::Ipv4Addr::new(160, 79, 104, 10))]));
        assert_eq!(dns::answers(0xBEEE, &r), None, "another query's reply");
        let mut nx = q.clone();
        nx[2] = 0x81; nx[3] = 0x83;
        assert_eq!(dns::answers(0xBEEF, &nx), None, "NXDOMAIN");
        assert_eq!(dns::answers(0xBEEF, &r[..r.len() - 2]), None, "cut short");
        assert!(dns::query(1, "bad..host", dns::A).is_none());
    }

    /// Bug note 2026-12-03T13-16-20: the relay was told "the internet was down from 12:54 to 13:03"; the link was down
    /// 12:51:34-12:59:55 and the host answered at 13:04:04. The words carry the real times.
    #[test]
    fn a_drop_is_told_with_its_real_times() {
        use chrono::TimeZone;
        let at = |h: u32, m: u32, s: u32| chrono::Local.with_ymd_and_hms(2026, 12, 3, h, m, s).single().unwrap().timestamp_millis() as u64;
        let e = Episode { from_ms: at(12, 51, 34), offline_ms: Some(at(12, 51, 34)), online_ms: Some(at(12, 59, 55)), stuck_ms: Some(at(13, 0, 1)), back_ms: Some(at(13, 4, 4)) };
        let line = e.words(HOST, at(13, 4, 10));
        assert!(line.contains("12:51") && line.contains("12:59") && line.contains("13:04") && line.contains("DNS cache"), "{line}");
        let lost = Episode { from_ms: at(12, 54, 45), offline_ms: None, online_ms: None, stuck_ms: None, back_ms: Some(at(13, 4, 4)) };
        assert!(lost.words(HOST, 0).starts_with("The internet was down from 12:54 to 13:04"));
    }

    /// The Mac's link is read from configd (no network traffic): known on a Mac, with an interface whenever online.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_macs_link_is_read_from_the_system() {
        let link = SystemPath.link();
        assert!(link.known, "configd answers");
        assert_eq!(link.online, link.interface.is_some());
    }

    /// The one way found to clear a DNS cache stuck on a failure needs an administrator; it is only exposed, never run.
    #[test]
    fn the_dns_cache_clear_is_an_administrator_command_nobody_runs_by_itself() {
        let c = clear_dns_cache_command();
        let args: Vec<String> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(c.get_program(), "/usr/bin/osascript");
        assert!(args[1].contains("killall -HUP mDNSResponder") && args[1].ends_with("with administrator privileges"));
        assert_eq!(CLEAR_DNS_CACHE, "Clear the Mac's DNS cache");
    }

    /// Lab, on the live network (opt-in, `--ignored`): the direct probe resolves api.anthropic.com through the Mac's own
    /// resolver servers and a public one, and connects. Nothing is sent to the API.
    #[tokio::test]
    #[ignore]
    async fn lab_the_direct_probe_reaches_the_live_host() {
        let link = SystemPath.link();
        for server in link.resolvers.iter().chain(PUBLIC_RESOLVERS.iter()) {
            eprintln!("{server}: {:?}", dns::query_ips(*server, HOST, PROBE_LIMIT).await);
        }
        assert!(TcpProbe.direct(HOST, &link.resolvers).await, "direct: {link:?}");
        assert_eq!(TcpProbe.system(HOST).await, Lookup::Connects);
    }

    /// Review of fix1203 #2: online, and no default resolver is ever named: after `NO_RESOLVER_WAIT` the host is probed
    /// anyway (public resolvers), so a suspected drop never stays `Checking`.
    #[tokio::test(start_paused = true)]
    async fn a_network_that_never_names_a_resolver_is_still_probed() {
        let net = Arc::new(Net::new(HOST));
        let clock = SimClock::at(1_000);
        let probe = Two::new();
        let seen = probe.share();
        seen.direct.store(true, Ordering::SeqCst);
        seen.set_system(Lookup::Connects);
        let (_link, rx) = watch::channel(Link { known: true, online: true, interface: Some("en0".into()), resolvers: vec![] });
        let (w, c) = (net.clone(), clock.clone());
        let task = tokio::spawn(async move { w.watch(rx, &probe, &c).await });
        net.suspect(1_000);
        tokio::time::sleep(NO_RESOLVER_WAIT - Duration::from_secs(1)).await;
        assert_eq!((seen.asks(), net.state().phase), ((0, 0), Phase::Checking), "nothing asked at first");
        tokio::time::sleep(SETTLE + Duration::from_secs(2)).await;
        assert_eq!((seen.asks(), net.state().phase), ((1, 1), Phase::Up));
        task.abort();
    }

    // ---- fix1203 review ----
    /// Review #1: Heimdall's own query failing (IPv6-only, a firewall app, encrypted DNS) is not the host down: the Mac's
    /// resolver and a connection to what it gave are asked too, and only both failing is `Down`.
    #[tokio::test(start_paused = true)]
    async fn a_host_heimdalls_own_query_misses_is_up_when_the_macs_resolver_reaches_it() {
        assert_eq!(verdict(false, Lookup::Connects), Verdict::Up);
        assert_eq!(verdict(false, Lookup::Resolves), Verdict::Unreachable, "a name with no connection is no way in");
        assert_eq!(verdict(false, Lookup::Fails), Verdict::Unreachable);
        assert_eq!(verdict(true, Lookup::Fails), Verdict::DnsStuck);
        assert_eq!((verdict(true, Lookup::Resolves), verdict(true, Lookup::Connects)), (Verdict::Up, Verdict::Up));
        let net = Arc::new(Net::new(HOST));
        let clock = SimClock::at(1_000);
        let probe = Two::new();
        let seen = probe.share();
        seen.set_system(Lookup::Connects);
        let (_link, rx) = watch::channel(ready_link());
        let (w, c) = (net.clone(), clock.clone());
        let task = tokio::spawn(async move { w.watch(rx, &probe, &c).await });
        net.suspect(1_000);
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!((seen.asks(), net.state().phase), ((1, 1), Phase::Up), "the direct probe failed, the Mac's way in works");
        // Neither way reaches it: down.
        seen.set_system(Lookup::Resolves);
        clock.set(5_000);
        net.suspect(5_000);
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!((seen.asks(), net.state().phase), ((2, 2), Phase::Down));
        task.abort();
    }

    /// A reply with a question and the given answer records (kind, data) to query `q`, with `rcode`.
    fn reply_to(q: &[u8], rcode: u8, records: &[(u16, &[u8])]) -> Vec<u8> {
        let mut r = q.to_vec();
        r[2] = 0x81; r[3] = 0x80 | rcode; r[7] = records.len() as u8;
        for (kind, data) in records {
            r.extend_from_slice(&[0xC0, 12]);
            r.extend_from_slice(&kind.to_be_bytes());
            r.extend_from_slice(&[0, 1, 0, 0, 0, 60, 0, data.len() as u8]);
            r.extend_from_slice(data);
        }
        r
    }

    /// Review #2: AAAA is asked and read beside A, and both families are dialled (two of each, IPv6 first).
    #[test]
    fn an_aaaa_reply_is_read_and_both_families_are_dialled() {
        let q = dns::query(0x1234, "api.anthropic.com", dns::AAAA).unwrap();
        assert_eq!(&q[q.len() - 4..], &[0, 28, 0, 1], "an AAAA question");
        let v6: std::net::Ipv6Addr = "2607:6bc0::10".parse().unwrap();
        let r = reply_to(&q, 0, &[(dns::AAAA, &v6.octets()), (dns::A, &[160, 79, 104, 10])]);
        assert_eq!(dns::answers(0x1234, &r), Some(vec![IpAddr::V6(v6), IpAddr::V4([160, 79, 104, 10].into())]));
        let ips: Vec<IpAddr> = ["1.0.0.1", "2001:db8::1", "1.0.0.2", "2001:db8::2", "1.0.0.3", "2001:db8::3"].iter().map(|s| s.parse().unwrap()).collect();
        let picked: Vec<String> = pick(ips).iter().map(|a| a.to_string()).collect();
        assert_eq!(picked, ["2001:db8::1", "2001:db8::2", "1.0.0.1", "1.0.0.2"]);
        assert!(PUBLIC_RESOLVERS.iter().any(|s| s.is_ipv6()), "a public resolver for a network with no IPv4 route");
    }

    /// Review #3: a link-local resolver keeps its scope (by interface name or number); one with no known scope cannot be
    /// asked, so it is left out.
    #[test]
    fn a_link_local_resolver_keeps_its_scope() {
        let index = |name: &str| if name == "en0" { 7 } else { 0 };
        let scope = |s: &str| match parse_resolver(s, index) { Some(SocketAddr::V6(a)) => Some((a.port(), a.scope_id())), _ => None };
        assert_eq!(scope("fe80::1%en0"), Some((53, 7)));
        assert_eq!(scope("fe80::1%4"), Some((53, 4)));
        assert_eq!(parse_resolver("fe80::1", index), None, "link-local with no scope");
        assert_eq!(parse_resolver("fe80::1%nosuch", index), None);
        assert_eq!(scope("2001:db8::53"), Some((53, 0)));
        assert_eq!(parse_resolver("192.168.1.1", index), Some("192.168.1.1:53".parse().unwrap()));
        assert_eq!(parse_resolver("not an address", index), None);
        #[cfg(target_os = "macos")]
        assert!(matches!(resolver_addr("fe80::1%lo0"), Some(SocketAddr::V6(a)) if a.scope_id() != 0), "lo0 by its name");
    }

    /// A resolver on loopback that answers A with `a`, and AAAA with nothing at all; `rcode` refuses both.
    async fn loopback_resolver(rcode: u8) -> SocketAddr {
        let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let at = socket.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            while let Ok((n, from)) = socket.recv_from(&mut buf).await {
                let q = &buf[..n];
                let kind = u16::from_be_bytes([q[n - 4], q[n - 3]]);
                if rcode == 0 && kind == dns::AAAA { continue; }
                let records: &[(u16, &[u8])] = if rcode == 0 { &[(dns::A, &[160, 79, 104, 10])] } else { &[] };
                let _ = socket.send_to(&reply_to(q, rcode, records), from).await;
            }
        });
        at
    }

    /// Review #4: a MagicDNS or hotspot resolver's SERVFAIL or NXDOMAIN ends that resolver's query at once, never after
    /// the whole `PROBE_LIMIT`; another query's reply or a non-reply is waited past.
    #[tokio::test]
    async fn a_refused_reply_ends_that_resolvers_query_at_once() {
        let q = dns::query(0xBEEF, HOST, dns::A).unwrap();
        for rcode in [2, 3, 5] { assert_eq!(dns::reply(0xBEEF, &reply_to(&q, rcode, &[])), dns::Reply::Failed, "rcode {rcode}"); }
        assert_eq!(dns::reply(0xBEEE, &reply_to(&q, 2, &[])), dns::Reply::Other, "another query's");
        assert_eq!(dns::reply(0xBEEF, &q), dns::Reply::Other, "a question, not a reply");
        assert_eq!(dns::reply(0xBEEF, &reply_to(&q, 0, &[])), dns::Reply::Answers(vec![]), "no record of the kind");
        // ---- fix1203 review 2 (#5) ---- real UDP on loopback and wall-clock time: the limit is made long (10 s) and the
        // bounds sit far under it, so a loaded Mac never fails it, while waiting out the limit still would.
        let limit = Duration::from_secs(10);
        let refused = loopback_resolver(2).await;
        let started = std::time::Instant::now();
        assert_eq!(dns::query_ips(refused, HOST, limit).await, None);
        assert!(started.elapsed() < limit / 2, "SERVFAIL waited {:?}", started.elapsed());
        // Review #2: a resolver that drops AAAA questions costs `FAMILY_GRACE` after the A answer, not the limit.
        let no_aaaa = loopback_resolver(0).await;
        let started = std::time::Instant::now();
        assert_eq!(dns::query_ips(no_aaaa, HOST, limit).await, Some(vec![IpAddr::V4([160, 79, 104, 10].into())]));
        let waited = started.elapsed();
        assert!(waited >= FAMILY_GRACE && waited < limit / 2, "waited {waited:?}");
    }

    /// Review #5: a local resolver's answer that takes no connection (captive, unconnectable) hands on to the next
    /// resolver, never ends the probe; an address already dialled is not dialled again; a resolver named twice is asked
    /// once; and the whole probe stays within `DIRECT_LIMIT`.
    #[tokio::test(start_paused = true)]
    async fn a_resolver_whose_answers_do_not_connect_hands_on_to_the_next() {
        let local: SocketAddr = "192.168.1.1:53".parse().unwrap();
        let (captive, real): (IpAddr, IpAddr) = ("10.0.0.1".parse().unwrap(), "160.79.104.10".parse().unwrap());
        let (asked, dialled) = (std::sync::Mutex::new(vec![]), std::sync::Mutex::new(vec![]));
        let query = |s: SocketAddr| {
            asked.lock().unwrap().push(s);
            let a = if s == local { vec![captive] } else { vec![captive, real] };
            async move { Some(a) }
        };
        let dial = |ips: Vec<IpAddr>| {
            dialled.lock().unwrap().push(ips.clone());
            async move { ips.contains(&real) }
        };
        assert!(direct_via(&[local, PUBLIC_RESOLVERS[0]], query, dial).await);
        assert_eq!(*dialled.lock().unwrap(), vec![vec![captive], vec![real]]);
        assert_eq!(*asked.lock().unwrap(), vec![local, PUBLIC_RESOLVERS[0]], "1.1.1.1 named by the Mac is asked once");
        // Every resolver slow, every answer new, nothing connects: bounded all the same.
        let n = AtomicUsize::new(0);
        let slow = |_: SocketAddr| {
            let i = n.fetch_add(1, Ordering::SeqCst) as u8;
            async move { tokio::time::sleep(PROBE_LIMIT).await; Some(vec![IpAddr::V4([10, 0, 1, i].into())]) }
        };
        let never = |_: Vec<IpAddr>| async { tokio::time::sleep(PROBE_LIMIT).await; false };
        let started = tokio::time::Instant::now();
        assert!(!direct_via(&[local, "192.168.1.2:53".parse().unwrap()], slow, never).await);
        assert!(started.elapsed() <= DIRECT_LIMIT, "{:?}", started.elapsed());
    }

    /// Review #6: online, a new resolver (Tailscale's 100.100.100.100 1.7 s after the link) or a new interface (Wi-Fi to
    /// the hotspot) starts the settle again before the next probe.
    #[tokio::test(start_paused = true)]
    async fn a_new_interface_or_resolver_while_online_settles_again() {
        let net = Arc::new(Net::new(HOST));
        let clock = SimClock::at(1_000);
        let probe = Two::new();
        let seen = probe.share();
        let (link, rx) = watch::channel(ready_link());
        let (w, c) = (net.clone(), clock.clone());
        net.suspect(1_000);
        let t0 = tokio::time::Instant::now();
        let task = tokio::spawn(async move { w.watch(rx, &probe, &c).await });
        let at = |ms: u64| tokio::time::sleep_until(t0 + Duration::from_millis(ms));
        at(500).await;
        assert_eq!((seen.asks(), net.state().phase), ((1, 1), Phase::Down));
        let mut tailscale = ready_link();
        tailscale.resolvers.push("100.100.100.100:53".parse().unwrap());
        link.send_replace(tailscale.clone());
        at(2_400).await;
        assert_eq!(seen.asks(), (1, 1), "nothing before the new resolver settles (before the fix: a probe at once)");
        at(2_600).await;
        assert_eq!(seen.asks(), (2, 2));
        link.send_replace(Link { interface: Some("en7".into()), ..tailscale });
        at(4_500).await;
        assert_eq!(seen.asks(), (2, 2), "nothing before the new interface settles (before the fix: a probe at once)");
        at(4_700).await;
        assert_eq!(seen.asks(), (3, 3));
        task.abort();
    }

    /// A host that answers directly, whose Mac resolver fails only on the first look, and which moves the link during
    /// that look's direct or system step.
    struct Mover { link: watch::Sender<Link>, at_direct: bool, systems: Arc<AtomicUsize> }
    impl Mover {
        fn hotspot() -> Link { Link { interface: Some("en7".into()), resolvers: vec!["172.20.10.1:53".parse().unwrap()], ..ready_link() } }
    }
    impl Probe for Mover {
        fn direct<'a>(&'a self, _: &'a str, _: &'a [SocketAddr]) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
            if self.at_direct && self.systems.load(Ordering::SeqCst) == 0 { self.link.send_replace(Mover::hotspot()); }
            Box::pin(async { true })
        }
        fn system<'a>(&'a self, _: &'a str) -> Pin<Box<dyn Future<Output = Lookup> + Send + 'a>> {
            let first = self.systems.fetch_add(1, Ordering::SeqCst) == 0 && (!self.at_direct || *self.link.borrow() != Mover::hotspot());
            if first && !self.at_direct { self.link.send_replace(Mover::hotspot()); }
            Box::pin(async move { if first { Lookup::Fails } else { Lookup::Connects } })
        }
    }

    /// Review #6: a link change during either step of a look is never read as the Mac's DNS cache stuck: the look counts
    /// for nothing, and the next one comes after the new link settles.
    #[tokio::test(start_paused = true)]
    async fn a_look_the_link_moved_under_counts_for_nothing() {
        for at_direct in [false, true] {
            let net = Arc::new(Net::new(HOST));
            let clock = SimClock::at(1_000);
            let (link, rx) = watch::channel(ready_link());
            let systems = Arc::new(AtomicUsize::new(0));
            let probe = Mover { link, at_direct, systems: systems.clone() };
            let (w, c) = (net.clone(), clock.clone());
            net.suspect(1_000);
            let task = tokio::spawn(async move { w.watch(rx, &probe, &c).await });
            tokio::time::sleep(Duration::from_millis(10)).await;
            let s = net.state();
            assert_eq!((s.phase, s.episode), (Phase::Checking, None), "at_direct {at_direct}: not DnsStuck");
            tokio::time::sleep(SETTLE).await;
            assert_eq!(net.state().phase, Phase::Up, "at_direct {at_direct}");
            assert_eq!(systems.load(Ordering::SeqCst), if at_direct { 1 } else { 2 }, "at_direct {at_direct}");
            task.abort();
        }
    }

    /// Review #7: the Mac's link is read with one store per thread, never a new one each second, and off the async
    /// runtime (`Path::read`).
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn the_macs_link_is_read_with_one_store_and_off_the_runtime() {
        for _ in 0..5 { assert!(sc::link().known); }
        assert_eq!(sc::MADE.get(), 1, "one store on this thread for five reads");
        let link = SystemPath.read().await;
        assert!(link.known && link.online == link.interface.is_some());
        assert_eq!(sc::MADE.get(), 1, "the runtime's own thread made no other");
    }
    // ---- end fix1203 review ----
}
