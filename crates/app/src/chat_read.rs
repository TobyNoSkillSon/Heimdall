//! Shared read/heard state for Mac and phone conversations (bug notes 2026-12-17T15-41-25, 2026-12-17T15-45-04).
//!
//! Tracks what the user has already seen or heard so leaving home only summarizes genuinely unread Mac-originated
//! replies:
//! - Opening or clicking the Mac notch marks visible messages read (`source = "mac_notch"`).
//! - Replying on the Mac or phone marks prior messages read (`"mac_reply"`, `"phone_reply"`).
//! - Opening the phone chat marks messages read (`"phone_open"`).
//! - A Mac reply spoken completely (`SpeechEvent::Complete`) is marked heard and never treated as unread.
//! - Leaving home (`presence` transitioning to `away`) collects unread Mac replies not yet summarized and, after SSE flush, advances
//!   `summary_sent_through_ms` so the same messages are never pushed twice.
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

pub const FILE: &str = "chat-read.json";
const MAX_TRACKED: usize = 32;

const MAX_SUMMARY_MESSAGES: usize = 6;
const MAX_SUMMARY_CHARS: usize = 1600;

#[derive(Clone, Debug, PartialEq)]
pub struct TrackedReply {
    pub id: String,
    pub at_ms: u64,
    pub text: String,
    pub heard_whole: bool,
    pub from_phone: bool,
    origin: Vec<String>,
    row_key: Option<String>,
    job: Option<u64>,
    pending: bool,
    summarized: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReadState {
    pub read_through_ms: u64,
    pub summary_sent_through_ms: u64,
    pub replies: VecDeque<TrackedReply>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UnreadSummary {
    pub id: String,
    pub count: usize,
    pub read_through_ms: u64,
    pub latest_at_ms: u64,
    pub messages: Vec<TrackedReply>,
    members: Vec<String>,
}

impl UnreadSummary {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "count": self.count,
            "read_through_ms": self.read_through_ms,
            "latest_at_ms": self.latest_at_ms,
            "messages": self.messages.iter().filter(|m| !m.text.is_empty()).map(|m| json!({
                "id": m.id,
                "at": m.at_ms,
                "text": m.text,
            })).collect::<Vec<_>>(),
        })
    }
}

fn norm(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_clean(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let cut: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    let cut = cut
        .rsplit_once(' ')
        .map_or(cut.as_str(), |(head, _)| head)
        .trim_end_matches([',', ';', ':']);
    format!("{cut}…")
}

fn row_key(id: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(id.as_bytes()))
}

impl ReadState {
    fn persisted_json(&self) -> Value {
        json!({
            "read_through_ms": self.read_through_ms,
            "summary_sent_through_ms": self.summary_sent_through_ms,
            // No bodies, relay origins or process-local speech job numbers on disk.
            "outstanding": self.replies.iter().filter(|r| !r.from_phone && !r.heard_whole
                && !r.summarized && r.at_ms > self.read_through_ms).map(|r| json!({
                    "id":r.id, "at":r.at_ms, "pending":r.pending, "row":r.row_key
                })).collect::<Vec<_>>(),
        })
    }

    fn from_json(v: &Value) -> Self {
        Self {
            read_through_ms: v["read_through_ms"].as_u64().unwrap_or(0),
            summary_sent_through_ms: v["summary_sent_through_ms"].as_u64().unwrap_or(0),
            replies: v["outstanding"]
                .as_array()
                .into_iter()
                .flatten()
                .take(MAX_TRACKED)
                .filter_map(|r| {
                    let id = uuid::Uuid::parse_str(r["id"].as_str()?).ok()?.to_string();
                    let at_ms = r["at"].as_u64()?;
                    Some(TrackedReply {
                        id,
                        at_ms,
                        text: String::new(),
                        heard_whole: false,
                        from_phone: false,
                        origin: Vec::new(),
                        row_key: r["row"]
                            .as_str()
                            .filter(|k| k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit()))
                            .map(str::to_owned),
                        job: None,
                        pending: r["pending"].as_bool()?,
                        summarized: false,
                    })
                })
                .collect(),
        }
    }

    /// Marks everything up to `at_ms` read. Returns true when `read_through_ms` advanced.
    pub fn mark_read(&mut self, at_ms: u64) -> bool {
        if at_ms <= self.read_through_ms {
            return false;
        }
        self.read_through_ms = at_ms;
        true
    }

    fn record(&mut self, text: &str, at_ms: u64, from_phone: bool, origin: &[String]) -> Option<String> {
        if text.trim().is_empty() {
            return None;
        }
        let key = origin.first().map(|o| {
            row_key(&format!(
                "r{}",
                o.strip_prefix(agent::notice::EMERGENCY_COVER).unwrap_or(o)
            ))
        });
        if !origin.is_empty() {
            if let Some(old) = self
                .replies
                .iter_mut()
                .find(|r| r.origin == origin || (r.text.is_empty() && r.row_key == key))
            {
                if old.text.is_empty() {
                    old.text = text.trim().to_owned();
                    old.origin = origin.to_vec();
                }
                return Some(old.id.clone());
            }
        }
        // Preserve publication order even when two replies share a wall-clock tick.
        let at_ms = at_ms.max(self.replies.back().map_or(0, |r| r.at_ms.saturating_add(1)))
            .max(self.read_through_ms.saturating_add(1));
        let id = uuid::Uuid::new_v4().to_string();
        self.replies.push_back(TrackedReply {
            id: id.clone(),
            at_ms,
            text: text.trim().to_owned(),
            heard_whole: false,
            from_phone,
            origin: origin.to_vec(),
            row_key: key,
            job: None,
            pending: false,
            summarized: false,
        });
        while self.replies.len() > MAX_TRACKED {
            // Later traffic must not evict an offline departure before it can be retried.
            let discard = self
                .replies
                .iter()
                .position(|r| r.from_phone || r.heard_whole || r.summarized || r.at_ms <= self.read_through_ms)
                .or_else(|| self.replies.iter().position(|r| !r.pending))
                .unwrap_or(0);
            self.replies.remove(discard);
        }
        Some(id)
    }

    fn bind(&mut self, id: Option<&str>, origin: &[String], job: u64, text: &str) {
        if let Some(r) = self.replies.iter_mut().find(|r| {
            (if origin.is_empty() {
                id == Some(r.id.as_str())
            } else {
                r.origin == origin
            }) && norm(&r.text) == norm(text)
        }) {
            r.job = Some(job);
        }
    }

    fn complete(&mut self, job: u64) {
        for r in &mut self.replies {
            if r.job == Some(job) {
                r.heard_whole = true;
                r.job = None;
            }
        }
    }

    #[cfg(test)]
    fn summary(&mut self, departure: bool) -> Option<UnreadSummary> {
        self.prepare(departure, &[], &[])
    }

    fn prepare(&mut self, departure: bool, busy: &[String], rows: &[Value]) -> Option<UnreadSummary> {
        let floor = self.read_through_ms.max(self.summary_sent_through_ms);
        if departure {
            for r in &mut self.replies {
                if !r.summarized && r.at_ms > self.read_through_ms && !r.from_phone && !r.heard_whole {
                    r.pending = true;
                }
            }
        }
        let unread: Vec<_> = self
            .replies
            .iter()
            .filter(|r| r.pending && !busy.contains(&r.id) && r.at_ms > self.read_through_ms && !r.heard_whole)
            .cloned()
            .collect();
        if unread.is_empty() {
            return None;
        }
        let latest_at_ms = unread.last().map_or(floor, |r| r.at_ms);

        let count = unread.len();
        let members = unread.iter().map(|r| r.id.clone()).collect();
        let skip = unread.len().saturating_sub(MAX_SUMMARY_MESSAGES);
        let mut messages: Vec<TrackedReply> = unread.into_iter().skip(skip).collect();
        let per_msg = if messages.len() <= 1 {
            MAX_SUMMARY_CHARS
        } else {
            (MAX_SUMMARY_CHARS / messages.len()).max(220)
        };
        for m in &mut messages {
            // Restore excerpts only from the current profile's phone-visible projection.
            if m.text.is_empty() {
                if let Some(key) = &m.row_key {
                    if let Some(row) = rows.iter().find(|row| {
                        row["kind"] == "heimdall" && row["id"].as_str().is_some_and(|id| &row_key(id) == key)
                    }) {
                        m.text = row["text"].as_str().unwrap_or_default().to_owned();
                    }
                }
            }
            m.text = truncate_clean(&m.text, per_msg);
        }
        Some(UnreadSummary {
            id: format!("unread-{latest_at_ms}-{}", messages.last()?.id),
            count,
            members,
            read_through_ms: self.read_through_ms,
            latest_at_ms,
            messages,
        })
    }
}

#[derive(Default)]
struct Profile {
    retry: bool,
    file: Option<PathBuf>,
    state: Option<ReadState>,
}

pub fn use_data(data: &Path) {
    with_profile(|p| {
        let file = data.join(FILE);
        if p.file.as_ref() != Some(&file) {
            *p = Profile {
                file: Some(file),
                state: None,
                retry: false,
            };
        }
    });
}

#[cfg(not(test))]
fn with_profile<R>(f: impl FnOnce(&mut Profile) -> R) -> R {
    static PROFILE: std::sync::LazyLock<std::sync::Mutex<Profile>> = std::sync::LazyLock::new(Default::default);
    f(&mut PROFILE.lock().unwrap_or_else(|e| e.into_inner()))
}
#[cfg(test)]
fn with_profile<R>(f: impl FnOnce(&mut Profile) -> R) -> R {
    thread_local! { static PROFILE: std::cell::RefCell<Profile> = Default::default(); }
    PROFILE.with(|c| f(&mut c.borrow_mut()))
}

fn with_state<R>(f: impl FnOnce(&mut ReadState, Option<&Path>) -> R) -> R {
    with_profile(|p| {
        let path = p.file.as_deref();
        let mut writable = path;
        if p.state.is_none() || p.retry {
            let disk = path.map_or(Ok(None), |file| match std::fs::read(file) {
                Ok(bytes) => serde_json::from_slice::<Value>(&bytes).map(|v| Some(ReadState::from_json(&v))).map_err(|_| ()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(_) => Err(()),
            });
            match disk {
                Err(()) => { p.retry = true; writable = None; }
                Ok(old) => {
                    let mut merged = old.unwrap_or_default();
                    if let Some(local) = p.state.take() {
                        merged.mark_read(local.read_through_ms);
                        merged.summary_sent_through_ms = merged.summary_sent_through_ms.max(local.summary_sent_through_ms);
                        for r in local.replies {
                            merged.replies.retain(|d| d.id != r.id && (d.row_key.is_none() || d.row_key != r.row_key));
                            merged.replies.push_back(r);
                        }
                    }
                    if p.retry { persist(path, &merged); }
                    p.state = Some(merged);
                    p.retry = false;
                }
            }
        }
        f(p.state.get_or_insert_with(Default::default), writable)
    })
}

fn save(file: &Path, state: &ReadState) -> std::io::Result<()> {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = file.with_extension(format!("json.{}.{n}.tmp", std::process::id()));
    std::fs::write(&tmp, state.persisted_json().to_string())
        .and_then(|_| std::fs::rename(&tmp, file))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

fn persist(path: Option<&Path>, state: &ReadState) {
    if let Some(file) = path {
        if let Err(e) = save(file, state) {
            eprintln!("remote: chat read state not saved: {e}");
        }
    }
}

pub fn mark_read(at_ms: u64) -> bool {
    with_state(|state, path| {
        let changed = state.mark_read(at_ms);
        if changed {
            persist(path, state);
        }
        changed
    })
}

pub fn visible_time(id: &str) -> Option<u64> {
    with_state(|s, _| s.replies.iter().find(|r| r.id == id).map(|r| r.at_ms))
}

pub fn read_through_ms() -> u64 {
    with_state(|state, _| state.read_through_ms)
}

pub fn record_reply(text: &str, at_ms: u64, from_phone: bool, origin: &[String]) -> Option<String> {
    with_state(|state, path| {
        let id = state.record(text, at_ms, from_phone, origin);
        if id.is_some() {
            persist(path, state);
        }
        id
    })
}

pub fn bind_job(id: Option<&str>, origin: &[String], job: u64, text: &str) {
    with_state(|state, _| state.bind(id, origin, job, text));
}

pub fn mark_heard(job: u64) {
    with_state(|state, path| {
        if state.replies.iter().any(|r| r.job == Some(job)) {
            state.complete(job);
            persist(path, state);
        }
    });
}

// Treat pending and completed journal erasures alike. An unreadable ledger defers delivery.
fn exclude_forgotten(state: &mut ReadState, file: &Path) -> Option<()> {
    let path = file.parent()?.join("journal/forgotten.jsonl");
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(()),
        Err(_) => return None,
    };
    for line in bytes
        .split(|b| *b == b'\n')
        .filter(|l| !l.iter().all(u8::is_ascii_whitespace))
    {
        let v: Value = serde_json::from_slice(line).ok()?;
        let (from, to) = (v["from"].as_u64()?, v["to"].as_u64()?);
        // Do not treat capture timestamps as authoritative message ids.
        // Discard cached bodies after a forget. Only rehydrate from the visible projection.
        for r in &mut state.replies { r.text.clear(); }
        state.replies.retain(|r| r.row_key.is_some() || r.at_ms < from || r.at_ms >= to);
    }
    Some(())
}

pub fn offer_summary(departure: bool, busy: &[String], rows: &[Value], admit: impl FnOnce(Value, Vec<String>)) {
    with_state(|state, path| {
        if path.is_none() && !cfg!(test) { return; }
        if !departure && !state.replies.iter().any(|r| r.pending) {
            return;
        }
        let count = state.replies.len();
        if let Some(file) = path {
            if exclude_forgotten(state, file).is_none() {
                if departure {
                    let _ = state.prepare(true, busy, &[]);
                    persist(path, state);
                }
                return;
            }
        }
        let summary = state.prepare(departure, busy, rows);
        if departure || state.replies.len() != count {
            persist(path, state);
        }
        if let Some(s) = summary {
            admit(s.to_json(), s.members);
        }
    });
}

pub fn flushed(members: &[String]) {
    with_state(|state, path| {
        for r in &mut state.replies {
            if r.pending && members.contains(&r.id) {
                state.summary_sent_through_ms = state.summary_sent_through_ms.max(r.at_ms);
                r.summarized = true;
                r.pending = false;
            }
        }
        persist(path, state);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn individual_replies_keep_long_prefix_and_exact_receipts() {
        let mut s = ReadState::default();
        let long = "word ".repeat(600);
        let a = s.record(&long, 10, false, &["a".into()]).unwrap();
        assert_eq!(s.record(&long, 11, false, &["a".into()]), Some(a.clone()));
        assert_eq!(s.replies[0].text, long.trim());
        s.bind(Some(&a), &["a".into()], 7, &long);
        s.record("B", 20, false, &[]);
        assert_eq!(s.summary(true).unwrap().messages[1].text, "B");
        s.complete(7);
        assert_eq!(s.summary(false).unwrap().messages[0].text, "B");
        assert!(s.mark_read(20));
        assert!(!s.mark_read(15));
        s.record("C", 30, false, &[]);
        assert!(s.summary(false).is_none());
        assert_eq!(s.summary(true).unwrap().messages[0].text, "C");
    }

    #[test]
    fn identical_replies_have_independent_jobs() {
        let mut s = ReadState::default();
        let a = s.record("Same line", 10, false, &[]).unwrap();
        s.bind(Some(&a), &[], 1, " Same   line ");
        let b = s.record("Same line", 20, false, &[]).unwrap();
        s.bind(Some(&b), &[], 2, "Same line");
        s.complete(1);
        s.record("phone", 30, true, &[]);
        let summary = s.summary(true).unwrap();
        assert_eq!(summary.count, 1);
        assert_eq!(summary.messages[0].id, b);
        s.complete(2);
        assert!(s.summary(false).is_none());
    }

    #[test]
    fn restart_preserves_departure_boundary_and_excludes_read_heard_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        use_data(data);
        record_reply("read", 10, false, &[]);
        let heard = record_reply("heard", 20, false, &[]).unwrap();
        bind_job(Some(&heard), &[], 12, "heard");
        record_reply("forgotten", 30, false, &[]);
        record_reply("phone", 40, true, &[]);
        let kept = record_reply("private", 50, false, &[]).unwrap();
        offer_summary(true, &[], &[], |_, _| {});
        mark_read(10);
        mark_heard(12);
        record_reply("later", 60, false, &[]);
        std::fs::create_dir(data.join("journal")).unwrap();
        std::fs::write(
            data.join("journal/forgotten.jsonl"),
            br#"{"from":30,"to":31,"state":"pending"}"#,
        )
        .unwrap();
        with_profile(|p| p.state = None);
        let mut sent = None;
        offer_summary(false, &[], &[], |v, ids| sent = Some((v, ids)));
        let (body, ids) = sent.unwrap();
        assert_eq!(ids, vec![kept]);
        assert_eq!(body["count"], 1);
        assert_eq!(body["read_through_ms"], 10);
        assert_eq!(body["messages"], json!([]));
        flushed(&ids);
        with_profile(|p| p.state = None);
        offer_summary(false, &[], &[], |_, _| panic!("already flushed"));
        let mut last = None;
        offer_summary(true, &[], &[], |v, _| last = Some(v));
        let last = last.unwrap();
        assert_eq!(last["count"], 1);
        assert_eq!(last["latest_at_ms"], 60);
    }

    #[test]
    fn pending_departure_survives_later_traffic() {
        let mut state = ReadState::default();
        let first = state.record("first", 1, false, &[]).unwrap();
        assert_eq!(state.summary(true).unwrap().members, vec![first.clone()]);
        for at in 2..80 {
            state.record("later", at, false, &[]);
        }
        assert_eq!(state.summary(false).unwrap().members, vec![first]);
    }

    #[test]
    fn persistence_round_trips_through_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let mut s = ReadState::default();
        s.mark_read(12_345);
        s.summary_sent_through_ms = 23_456;
        save(&file, &s).unwrap();
        let loaded = ReadState::from_json(&serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap());
        assert_eq!(loaded.read_through_ms, 12_345);
        assert_eq!(loaded.summary_sent_through_ms, 23_456);
    }
}
