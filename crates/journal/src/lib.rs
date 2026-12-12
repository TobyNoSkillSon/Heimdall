//! Heimdall T3's journal: everything Heimdall hears, decides, sends, shows and speaks, and everything its agents write
//! back (messages, reasoning, tool calls and their full results), as typed records in one append-only JSONL file per
//! local day, `<data>/journal/YYYY/MM/DD.jsonl`. Never compressed, never pruned ("we want to store
//! everything… tool calls and reasoning… it's okay if we are going to double the data"; "we don't have to compress it").
//!
//! The public surface other lanes code against is in this file: [`Record`], [`Kind`], [`Query`] and the
//! [`JournalRead`] trait (chat history, the Goals and plan-refresher input, start catch-up and relay takeover context
//! are all pure functions over records read through it). [`MemJournal`] implements it in memory for their tests.
//!
//! Layout of a line (one JSON object, `\n`-terminated, field order fixed by [`Record`]):
//! `{"v":1,"key":"t3:<thread>:<item>[:call|:result]" | "hd:<uuid>","t":<wall ms>,"host_ns":<screen recorder clock>,
//!   "kind":"…","actor":"the user|heimdall|agent|crew:<name>|tool|t3","thread":"…","run":"…","pos":<T3 position>,
//!   "harness":"…","account":"…","model":"…","text":"…","data":{…},"refs":[{"img":"<sha256>","mime":"…","bytes":n}]}`
//! Absent optional fields are left out. Base64 images never sit in a line: they go to the archive's image store and
//! the line keeps an `img` ref (see [`images`]). Reasoning a provider only returns encrypted is a `reasoning` record
//! with `data.opaque = true` and no text.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod capture;
pub mod hook;
pub mod images;
pub mod index;
pub mod reader;
pub mod redact;
pub mod salvage;
pub mod screen;
pub mod writer;

pub use reader::Journal;
pub use writer::{Forgot, JournalWriter, SyncPolicy};

/// The record format's version. A reader keeps lines of any version; fields it does not know stay in `data`.
pub const VERSION: u32 = 1;

/// What a record is. Serialized as its snake_case name; a name this build does not know reads as [`Kind::Other`] and
/// is written back unchanged.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A transcript line Heimdall heard (speaker, source, start/end; `refs` may carry the archive utterance id).
    Heard,
    /// The decider's verdict on an utterance (send / ignore / hold, model, score).
    Verdict,
    /// A wake: hotkey, voice, scheduled or self-wake (wake id, instruction).
    Wake,
    /// Anything Heimdall sent into a thread (mode queue/steer, client request id, delivery id).
    Sent,
    /// A user-role message in a T3 thread: the user typing in T3 (actor `the user`), or what Heimdall (`heimdall`) or another
    /// thread (`agent`) put there. What Heimdall sends is also its own `sent` record, from Heimdall's side.
    UserMessage,
    /// An agent's message.
    AgentMessage,
    /// Reasoning text as the provider exposes it (a summary for Claude); `data.opaque` when only encrypted.
    Reasoning,
    /// A tool call with its full input (`data.tool`, `data.input`).
    ToolCall,
    /// A tool's full result (`data.output`, `data.exit_code`, `data.is_error`); images as refs.
    ToolResult,
    /// Text Heimdall spoke aloud (voice, interrupted).
    Spoken,
    /// An island or page Heimdall showed.
    Shown,
    /// A notice delivered to the agent (task results, T3 notices, card answers).
    Notice,
    /// A worker's final answer.
    TaskResult,
    /// A crewmate's reply.
    CrewReply,
    /// A harness, account or model switch, handoff, or usage-limit failure (from, to, reason).
    Harness,
    /// A context compaction summary.
    Compaction,
    /// An error (T3 `error` items, delivery failures).
    Error,
    /// A T3 timeline item of another type (checkpoint, notification, todo list, approval…), kept whole.
    Other(String),
}

impl Kind {
    pub fn as_str(&self) -> &str {
        match self {
            Kind::Heard => "heard",
            Kind::Verdict => "verdict",
            Kind::Wake => "wake",
            Kind::Sent => "sent",
            Kind::UserMessage => "user_message",
            Kind::AgentMessage => "agent_message",
            Kind::Reasoning => "reasoning",
            Kind::ToolCall => "tool_call",
            Kind::ToolResult => "tool_result",
            Kind::Spoken => "spoken",
            Kind::Shown => "shown",
            Kind::Notice => "notice",
            Kind::TaskResult => "task_result",
            Kind::CrewReply => "crew_reply",
            Kind::Harness => "harness",
            Kind::Compaction => "compaction",
            Kind::Error => "error",
            Kind::Other(s) => s,
        }
    }
    pub fn parse(s: &str) -> Kind {
        match s {
            "heard" => Kind::Heard,
            "verdict" => Kind::Verdict,
            "wake" => Kind::Wake,
            "sent" => Kind::Sent,
            "user_message" => Kind::UserMessage,
            "agent_message" => Kind::AgentMessage,
            "reasoning" => Kind::Reasoning,
            "tool_call" => Kind::ToolCall,
            "tool_result" => Kind::ToolResult,
            "spoken" => Kind::Spoken,
            "shown" => Kind::Shown,
            "notice" => Kind::Notice,
            "task_result" => Kind::TaskResult,
            "crew_reply" => Kind::CrewReply,
            "harness" => Kind::Harness,
            "compaction" => Kind::Compaction,
            "error" => Kind::Error,
            other => Kind::Other(other.to_owned()),
        }
    }
}

impl Serialize for Kind {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}
impl<'de> Deserialize<'de> for Kind {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Kind::parse(&String::deserialize(d)?))
    }
}
impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One journal line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    #[serde(default = "version")]
    pub v: u32,
    /// Idempotency key: `t3:<thread>:<itemId>` (with `:call` / `:result` when one T3 item gives two records) for
    /// captured T3 items, `pi:<entry id>` for salvaged Pi entries, `hd:<uuid>` for Heimdall's own events.
    pub key: String,
    /// Wall time, Unix milliseconds. Selects the day file (local date).
    pub t: u64,
    /// The screen recorder's clock (capture's mach host time, ns) at the event, for Heimdall's own events: join
    /// footage by it. Absent for items read back from T3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_ns: Option<u64>,
    pub kind: Kind,
    /// `the user`, `heimdall`, `agent`, `crew:<name>`, `tool`, `t3`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// The item's T3 timeline position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pos: Option<u64>,
    /// Harness (T3 provider driver: claudeAgent, codex, grok…; `pi` for salvaged Pi entries).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The record's words: what was heard, said, sent, spoken, reasoned; a tool's input or output as text.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// Kind-specific fields, complete (full tool input and output, ids, flags).
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub data: Value,
    /// Pointers into other stores: `{"img":sha256,"mime","bytes"}` images in the archive, `{"utt":id}` utterances.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<Value>,
}

fn version() -> u32 {
    VERSION
}

impl Record {
    /// A record of Heimdall's own, keyed `hd:<uuid>`, stamped now on both clocks.
    pub fn now(kind: Kind, actor: &str, text: impl Into<String>) -> Record {
        Record {
            v: VERSION,
            key: format!("hd:{}", uuid::Uuid::new_v4()),
            t: wall_ms(),
            host_ns: Some(host_now_ns()),
            kind,
            actor: actor.to_owned(),
            thread: None,
            run: None,
            pos: None,
            harness: None,
            account: None,
            model: None,
            text: text.into(),
            data: Value::Null,
            refs: Vec::new(),
        }
    }
    /// A bare record with the given key and time (T3 items, salvage).
    pub fn at(key: impl Into<String>, t: u64, kind: Kind, actor: &str) -> Record {
        Record { key: key.into(), t, host_ns: None, ..Record::now(kind, actor, "") }
    }
    pub fn thread(mut self, thread: impl Into<String>) -> Self {
        self.thread = Some(thread.into());
        self
    }
    pub fn data(mut self, data: Value) -> Self {
        self.data = data;
        self
    }
    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.text = text.into();
        self
    }
}

/// What to read. Empty `threads` / `kinds` mean all; times are wall milliseconds, `from` inclusive, `to` exclusive.
#[derive(Clone, Debug, Default)]
pub struct Query {
    pub from: Option<u64>,
    pub to: Option<u64>,
    pub threads: Vec<String>,
    pub kinds: Vec<Kind>,
    /// Keep only the newest `last` matches (still returned oldest first). Readers scan days newest first and stop once
    /// they have them, so a chat history of the last 50 lines reads one or two day files.
    pub last: Option<usize>,
}

impl Query {
    pub fn range(from: u64, to: u64) -> Query {
        Query { from: Some(from), to: Some(to), ..Query::default() }
    }
    pub fn thread(mut self, thread: impl Into<String>) -> Self {
        self.threads.push(thread.into());
        self
    }
    pub fn kinds(mut self, kinds: impl IntoIterator<Item = Kind>) -> Self {
        self.kinds.extend(kinds);
        self
    }
    pub fn last(mut self, n: usize) -> Self {
        self.last = Some(n);
        self
    }
    pub fn matches(&self, r: &Record) -> bool {
        self.from.is_none_or(|f| r.t >= f)
            && self.to.is_none_or(|t| r.t < t)
            && (self.threads.is_empty() || r.thread.as_ref().is_some_and(|t| self.threads.contains(t)))
            && (self.kinds.is_empty() || self.kinds.contains(&r.kind))
    }
}

/// The read side every journal view codes against. Records come back ordered by `t` (ties in file order).
pub trait JournalRead: Send + Sync {
    /// Every record matching `q`, oldest first.
    fn query(&self, q: &Query) -> anyhow::Result<Vec<Record>>;
    /// One thread's records in a time range, oldest first (a per-thread view: takeover context, crew history).
    fn thread_view(&self, thread: &str, from: Option<u64>, to: Option<u64>) -> anyhow::Result<Vec<Record>> {
        self.query(&Query { from, to, threads: vec![thread.to_owned()], ..Query::default() })
    }
    /// The newest `n` records of the given kinds (all kinds when empty), oldest first: chat history, catch-up.
    fn tail(&self, kinds: &[Kind], n: usize) -> anyhow::Result<Vec<Record>> {
        self.query(&Query { kinds: kinds.to_vec(), last: Some(n), ..Query::default() })
    }
    /// How many records this store has taken or dropped so far (appends, forgets), when it counts them: a reader that
    /// saw the same count before has nothing new to read here (`None`: unknown, always read).
    fn changes(&self) -> Option<u64> {
        None
    }
    /// Records since `from_ms` (the Goals and plan-refresher input since their last pass).
    fn since(&self, from_ms: u64) -> anyhow::Result<Vec<Record>> {
        self.query(&Query { from: Some(from_ms), ..Query::default() })
    }
}

/// The write side. `append` never waits on a disk flush (see [`SyncPolicy`]); a record whose key the journal already
/// holds is skipped and `append` returns false. Hooks never call it on their caller's thread (see [`hook`]).
pub trait JournalWrite: Send + Sync {
    fn append(&self, record: Record) -> anyhow::Result<bool>;
    /// Every record appended so far is on the device (capture calls it before saving a thread's cursor, so a cursor
    /// never survives a power loss that its records did not).
    fn sync(&self) -> anyhow::Result<()> {
        Ok(())
    }
    /// ---- t3native ---- Whether `record` lies in a forgotten range and would be dropped (`JournalWriter::forgotten`):
    /// the capture asks before it stores a record's images, so a forgotten screenshot is never stored again.
    fn forgotten(&self, _record: &Record) -> bool {
        false
    }
}

/// An in-memory journal for tests of journal views.
#[derive(Default)]
pub struct MemJournal {
    records: std::sync::Mutex<Vec<Record>>,
}

impl MemJournal {
    pub fn new(records: Vec<Record>) -> MemJournal {
        MemJournal { records: std::sync::Mutex::new(records) }
    }
}

impl JournalRead for MemJournal {
    fn query(&self, q: &Query) -> anyhow::Result<Vec<Record>> {
        let mut out: Vec<Record> = self.records.lock().unwrap().iter().filter(|r| q.matches(r)).cloned().collect();
        out.sort_by_key(|r| r.t);
        if let Some(n) = q.last {
            out.drain(..out.len().saturating_sub(n));
        }
        Ok(out)
    }
    fn changes(&self) -> Option<u64> {
        Some(self.records.lock().unwrap().len() as u64)
    }
}

impl JournalWrite for MemJournal {
    fn append(&self, record: Record) -> anyhow::Result<bool> {
        let mut records = self.records.lock().unwrap();
        if records.iter().any(|r| r.key == record.key) {
            return Ok(false);
        }
        records.push(record);
        Ok(true)
    }
}

/// Unix wall time in milliseconds.
pub fn wall_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// The screen recorder's clock: mach host time in ns, as capture stamps frames and audio (`capture::time`).
pub fn host_now_ns() -> u64 {
    #[cfg(target_os = "macos")]
    {
        #[allow(deprecated)]
        unsafe {
            let mut tb = libc::mach_timebase_info { numer: 0, denom: 0 };
            libc::mach_timebase_info(&mut tb);
            let ticks = libc::mach_absolute_time();
            if tb.denom == 0 {
                return ticks;
            }
            (ticks as u128 * tb.numer as u128 / tb.denom as u128) as u64
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        0
    }
}
