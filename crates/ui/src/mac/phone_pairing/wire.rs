//! Only this window holds the connected descriptor. No reader thread, duplicate fd,
//! half-close, retry queue, debug representation or serialized UI update.
use serde_json::{json, Value};
use std::{
    io::{ErrorKind, Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::{Duration, Instant},
};

pub(super) enum Request {
    Status,
    Open,
    Replace(String),
    Revoke(String),
}
pub(super) enum Event {
    Devices(Vec<String>),
    Revoked,
    Code(String),
    Paired,
}
pub(super) struct Lease {
    socket: UnixStream,
    input: Vec<u8>,
    deadline: Instant,
    request: Request,
    shown: bool,
}

impl Lease {
    pub(super) fn start(path: &Path, request: Request) -> Option<Self> {
        Self::send(UnixStream::connect(path).ok()?, request)
    }
    fn send(mut socket: UnixStream, request: Request) -> Option<Self> {
        let msg = match &request {
            Request::Status => json!({"op":"status"}),
            Request::Open => json!({"op":"open"}),
            Request::Replace(d) => json!({"op":"replace","device":d}),
            Request::Revoke(d) => json!({"op":"revoke","device":d}),
        };
        socket.set_nonblocking(true).ok()?;
        socket.write_all(format!("{msg}\n").as_bytes()).ok()?;
        Some(Self {
            socket,
            request,
            input: Vec::new(),
            shown: false,
            deadline: Instant::now() + Duration::from_secs(3),
        })
    }

    pub(super) fn poll(&mut self, now: Instant) -> Result<Option<Event>, ()> {
        if now >= self.deadline {
            return Err(());
        }
        let mut buf = [0; 4096];
        if !self.input.contains(&b'\n') {
            match self.socket.read(&mut buf) {
                Ok(0) => return Err(()),
                Ok(n) => self.input.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(None),
                Err(_) => return Err(()),
            }
        }
        if self.input.len() > 16384 {
            return Err(());
        }
        let Some(end) = self.input.iter().position(|b| *b == b'\n') else {
            return Ok(None);
        };
        let v: Value = serde_json::from_slice(&self.input[..end]).map_err(|_| ())?;
        self.input.drain(..=end);
        match (&self.request, v["status"].as_str(), self.shown) {
            (Request::Status | Request::Revoke(_), Some("ok"), false) => {
                let devices: Vec<String> =
                    serde_json::from_value(v["devices"].clone()).map_err(|_| ())?;
                if devices.iter().any(|d| {
                    d.trim().is_empty() || d.len() > 256 || d.chars().any(char::is_control)
                }) {
                    return Err(());
                }
                if let Request::Revoke(old) = &self.request {
                    if devices.contains(old) {
                        return Err(());
                    }
                    if devices.is_empty() {
                        return Ok(Some(Event::Revoked));
                    }
                }
                Ok(Some(Event::Devices(devices)))
            }
            (Request::Open | Request::Replace(_), Some("open"), false) => {
                let uri = v["uri"].as_str().ok_or(())?;
                let seconds = v["expires_in"]
                    .as_u64()
                    .filter(|s| (1..=60).contains(s))
                    .ok_or(())?;
                let query = uri.strip_prefix("heimdall://pair?").ok_or(())?;
                if uri.len() > 2048 || uri.chars().any(char::is_whitespace) || uri.contains('#') {
                    return Err(());
                }
                if !valid_query(query) {
                    return Err(());
                }
                self.shown = true;
                self.deadline = now + Duration::from_secs(seconds);
                Ok(Some(Event::Code(uri.into())))
            }
            (Request::Open | Request::Replace(_), Some("paired"), true)
                if v["device"].as_str().is_some_and(|s| !s.is_empty()) =>
            {
                Ok(Some(Event::Paired))
            }
            _ => Err(()),
        }
    }
}

// Production accepts only the private host forms emitted by TailnetDoor.
// Loopback is reserved for the separate synthetic bridge and never displayed here.
fn pairing_host(value: &str) -> bool {
    let host = value.replace("%3A", ":").replace("%3a", ":");
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v) => v.octets()[0] == 100 && (64..=127).contains(&v.octets()[1]),
            std::net::IpAddr::V6(v) => v.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        };
    }
    let lower = host.to_ascii_lowercase();
    let Some(prefix) = lower.strip_suffix(".ts.net") else {
        return false;
    };
    host.len() <= 253
        && prefix.split('.').count() == 2
        && prefix.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

fn valid_query(query: &str) -> bool {
    let mut keys = std::collections::BTreeSet::new();
    for field in query.split('&') {
        let Some((name, v)) = field.split_once('=') else {
            return false;
        };
        if !keys.insert(name) {
            return false;
        }
        let digits = || v.bytes().all(|c| c.is_ascii_digit());
        let valid = match name {
            "host" => pairing_host(v),
            "port" => digits() && v.len() <= 5 && v.parse::<u16>().is_ok_and(|p| p > 0),
            "code" => v.len() == 6 && digits(),
            // 16 bytes encode to 22 unpadded characters, with four zero trailing bits.
            "k" => {
                v.len() == 22
                    && v.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                    && matches!(v.as_bytes()[21], b'A' | b'Q' | b'g' | b'w')
            }
            _ => false,
        };
        if !valid {
            return false;
        }
    }
    keys.len() == 4
}

pub(super) fn store_url(id: Option<&str>) -> Option<String> {
    let id = id?;
    ((9..=10).contains(&id.len()) && !id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit()))
        .then(|| format!("https://apps.apple.com/app/id{id}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(req: Request, expected: Value) -> (Lease, UnixStream) {
        let (a, mut b) = UnixStream::pair().unwrap();
        let lease = Lease::send(a, req).unwrap();
        let mut s = [0; 512];
        let n = b.read(&mut s).unwrap();
        assert_eq!(s[n - 1], b'\n');
        assert_eq!(serde_json::from_slice::<Value>(&s[..n]).unwrap(), expected);
        (lease, b)
    }
    const OPEN:&[u8]=b"{\"status\":\"open\",\"expires_in\":60,\"uri\":\"heimdall://pair?host=mac.example-name.ts.net&port=1&code=123456&k=AAAAAAAAAAAAAAAAAAAAAA\"}\n";
    #[test]
    fn focus_loss_drops_even_a_delayed_request() {
        for shown in [false, true] {
            let (mut lease, mut peer) = fixture(Request::Open, json!({"op":"open"}));
            if shown {
                peer.write_all(OPEN).unwrap();
                assert!(matches!(
                    lease.poll(Instant::now()),
                    Ok(Some(Event::Code(_)))
                ));
            }
            drop(lease);
            assert_eq!(peer.read(&mut [0]).unwrap(), 0);
            assert!(peer.write_all(OPEN).is_err());
        }
    }
    #[test]
    fn replacement_waits_for_commit_and_expires() {
        for expired in [true, false] {
            let (mut lease, mut peer) = fixture(
                Request::Replace("old".into()),
                json!({"op":"replace","device":"old"}),
            );
            peer.write_all(&OPEN[..15]).unwrap();
            assert!(matches!(lease.poll(Instant::now()), Ok(None)));
            peer.write_all(&OPEN[15..]).unwrap();
            peer.write_all(b"{\"status\":\"paired\",\"device\":\"new\"}\n")
                .unwrap();
            let now = Instant::now();
            assert!(matches!(lease.poll(now), Ok(Some(Event::Code(_)))));
            assert_eq!(
                matches!(
                    lease.poll(now + Duration::from_secs(if expired { 60 } else { 1 })),
                    Ok(Some(Event::Paired))
                ),
                !expired
            );
        }
    }
    #[test]
    fn status_never_accepts_a_code_and_revoke_requires_removal() {
        let (mut l, mut b) = fixture(Request::Status, json!({"op":"status"}));
        b.write_all(OPEN).unwrap();
        assert!(l.poll(Instant::now()).is_err());
        for devices in [json!([]), json!(["old"])] {
            let (mut l, mut b) = fixture(
                Request::Revoke("old".into()),
                json!({"op":"revoke","device":"old"}),
            );
            writeln!(b, "{}", json!({"status":"ok","devices":devices})).unwrap();
            assert_eq!(
                matches!(l.poll(Instant::now()), Ok(Some(Event::Revoked))),
                devices == json!([])
            );
        }
    }
    #[test]
    fn rejects_foreign_malformed_busy_and_repeated_open() {
        for line in [
            json!({"status":"open","uri":"other://pair?host=fixture&port=1&code=x&k=y","expires_in":60}),
            json!({"status":"open","uri":"heimdall://pair?host=fixture&port=1&code=x","expires_in":60}),
            json!({"status":"open","uri":"heimdall://pair?host=fixture&port=1&code=x&k=y","expires_in":61}),
            json!({"status":"error","reason":"busy"}),
            json!({"status":"paired","device":"unrequested"}),
        ] {
            let (mut lease, mut peer) = fixture(Request::Open, json!({"op":"open"}));
            writeln!(peer, "{line}").unwrap();
            assert!(lease.poll(Instant::now()).is_err());
        }
        let (mut lease, mut peer) = fixture(Request::Open, json!({"op":"open"}));
        peer.write_all(OPEN).unwrap();
        peer.write_all(OPEN).unwrap();
        assert!(matches!(
            lease.poll(Instant::now()),
            Ok(Some(Event::Code(_)))
        ));
        assert!(lease.poll(Instant::now()).is_err());
    }
    #[test]
    fn only_a_complete_private_qr_is_displayed() {
        let q = "host=100.64.0.1&port=65535&code=001234&k=AAAAAAAAAAAAAAAAAAAAAA";
        for h in [
            "100.127.255.255",
            "mac.example-name.ts.net",
            "fd7a:115c:a1e0::1",
            "fd7a%3A115c%3Aa1e0%3A%3A1",
        ] {
            assert!(valid_query(&q.replace("100.64.0.1", h)));
        }
        for h in [
            "127.0.0.1",
            "100.63.255.255",
            "100.128.0.0",
            "example.org",
            "bare",
            "mac.ts.net",
            "a.b.ts.net.evil",
            "-mac.a.ts.net",
            "::1",
            "fd7a:115c:a1e1::1",
        ] {
            assert!(!valid_query(&q.replace("100.64.0.1", h)));
        }
        for bad in [
            q.replace("65535", "0"),
            q.replace("65535", "65536"),
            q.replace("001234", "abc123"),
            q.replace("001234", "12345"),
            q.replace("AAAA", "fake="),
            format!("{q}&k=fake"),
            format!("{q}&other=x"),
            format!("{}B", &q[..q.len() - 1]),
        ] {
            assert!(!valid_query(&bad));
        }
    }

    #[test]
    fn store_link_is_pinned() {
        for id in [
            None,
            Some(""),
            Some("0000000000"),
            Some("123456789?"),
            Some("https://example.com"),
        ] {
            assert!(store_url(id).is_none());
        }
        assert_eq!(
            store_url(Some("1234567890")).unwrap(),
            "https://apps.apple.com/app/id1234567890"
        );
    }
}
