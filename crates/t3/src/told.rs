//! What the user was already told about each task (bug note 2026-11-14T09-16-42).
//!
//! 14 Nov 09:15: the relay took over at 08:51 from a context file, and a task's final reply that restated the night's
//! Keychain story reached it as news; the user had heard it that morning ("you already told me that today… this needs to
//! be fixed"). Nothing marked the story as told.
//!
//! The record, durable in the workers store:
//! - a task's result delivered to Heimdall waits in `told_pending` (`told_result_delivered`);
//! - each reply Heimdall actually delivered to the user (`told_reply`, Pi's and the relay's alike: a spoken line as it
//!   plays, never when queued or held; a reply as shown when he reads instead, with Speaking off or on the phone) is
//!   kept in `told_replies`, and is what he heard of every pending result it speaks of
//!   (`related`): one `told` row per task, with the time and the words;
//! - each later notice of that task carries the line "the user already heard about this task at 09:02: …"
//!   (`told_annotation`), and a result that only restates what he heard becomes "nothing new" (`Told::NothingNew`);
//! - the restart notice and the relay's context file carry the list per live task and the replies he heard today
//!   (`told_lines`, `told_summary`), so a new relay knows what he has heard.
use crate::workers::Workers;
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;

/// How long the record is kept.
pub const KEEP_MS: u64 = 48 * 3600 * 1000;
/// A delivered result waits this long for the reply that tells it.
pub const PENDING_MS: u64 = 2 * 3600 * 1000;
/// The words kept of each reply.
pub const SAID_CHARS: usize = 400;
/// A result whose content words are this much inside what the user heard of the task is not news.
pub const RESTATED: f64 = 0.85;
/// The replies of today the context file lists, newest last.
pub const TODAY_REPLIES: usize = 30;

pub(crate) fn schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS told_pending(thread TEXT PRIMARY KEY,title TEXT,result TEXT NOT NULL,at_ms INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS told(thread TEXT NOT NULL,title TEXT,at_ms INTEGER NOT NULL,said TEXT NOT NULL,result TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS told_replies(at_ms INTEGER NOT NULL,said TEXT NOT NULL);",
    )?;
    Ok(())
}

/// What a new notice of a task says about what the user already heard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Told {
    /// Nothing told yet.
    New,
    /// A line after the reply: when and what the user already heard of this task.
    Heard(String),
    /// The whole notice: the result only restates what he heard.
    NothingNew(String),
}

const STOP: &[&str] = &[
    "that", "this", "with", "from", "have", "has", "had", "were", "was", "will", "would", "could", "should", "there",
    "their", "they", "them", "then", "than", "what", "when", "where", "which", "while", "about", "into", "your", "you",
    "just", "also", "been", "being", "some", "more", "most", "only", "over", "such", "very", "each", "every", "here",
    "does", "done", "make", "made", "like", "after", "before", "because", "still", "task", "owner", "heimdall", "said",
    "says", "reply", "final", "completed", "now", "it's", "i've", "don't", "didn't", "isn't",
];
/// A text's content words: lower case, at least four letters, common words left out.
pub fn words(text: &str) -> HashSet<String> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '-'))
        .map(|w| w.trim_matches(|c: char| c == '\'' || c == '-').to_lowercase())
        .filter(|w| w.chars().count() >= 4 && !STOP.contains(&w.as_str()))
        .collect()
}
/// A reply speaks of a task's result: it names the task, or shares enough of its content words.
pub fn related(said: &str, title: Option<&str>, result: &str) -> bool {
    let said_lower = said.to_lowercase();
    if title.map(|t| t.trim().to_lowercase()).is_some_and(|t| t.chars().count() >= 6 && said_lower.contains(&t)) {
        return true;
    }
    let s = words(said);
    let shared = s.intersection(&words(&format!("{} {result}", title.unwrap_or_default()))).count();
    shared >= 3 || (s.len() <= 6 && shared >= 2)
}
/// A result only restates what was told: almost all of its content words were in it already.
pub fn restates(result: &str, heard: &[String]) -> bool {
    let r = words(result);
    if r.len() < 5 || heard.is_empty() {
        return false;
    }
    let known: HashSet<String> = heard.iter().flat_map(|h| words(h)).collect();
    r.iter().filter(|w| known.contains(*w)).count() as f64 / r.len() as f64 >= RESTATED
}
fn clip(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max { flat } else { format!("{}…", flat.chars().take(max).collect::<String>().trim_end()) }
}
fn clock(at_ms: u64) -> String {
    use chrono::TimeZone;
    let Some(at) = chrono::Local.timestamp_millis_opt(at_ms as i64).single() else { return "earlier".into() };
    if at.date_naive() == chrono::Local::now().date_naive() { at.format("%H:%M").to_string() } else { at.format("%a %H:%M").to_string() }
}
/// The line a notice carries when the user already heard of the task: the last time and its words, and how often before.
/// Bug note 2026-11-21T20-25-31: it listed every time ("at Thu 13:20 (…) and at Thu 14:27 (…) and …", twelve quotes on
/// one notice of 21 Nov) and repeated "Tell him only what is new" on each; the prompt says that once
/// (prompt/heimdall.md, "## Messages that wake you").
pub fn heard_line(heard: &[(u64, String)]) -> String {
    let user = agent::identity::user();
    let Some((at, said)) = heard.last() else { return String::new() };
    let before = match heard.len() - 1 {
        0 => String::new(),
        1 => ", and once before".to_owned(),
        n => format!(", and {n} times before"),
    };
    format!("{user} already heard about this task at {} (\"{}\"){before}.", clock(*at), clip(said, 160))
}
/// The whole notice of a result that only restates what the user heard.
pub fn nothing_new(task: &str, title: Option<&str>, state: &str, heard: &[(u64, String)]) -> String {
    let who = match title.map(crate::text::title).filter(|t| !t.is_empty()) {
        Some(t) => format!("Task '{t}' ({task})"),
        None => format!("Task {task}"),
    };
    let last = heard.last().map(|(at, _)| clock(*at)).unwrap_or_else(|| "earlier".into());
    format!(
        "{who} {state}. Nothing new: its reply restates what {} already heard at {last}; read it with task_status {{taskId: \"{task}\"}} if needed.",
        agent::identity::user(),
    )
}

impl Workers {
    /// A task's result reached Heimdall: it waits for the reply that tells the user.
    pub(crate) fn told_result_delivered(&self, thread: &str, title: Option<&str>, result: Option<&str>) -> Result<()> {
        let Some(result) = result.map(str::trim).filter(|r| !r.is_empty()) else { return Ok(()) };
        self.db.lock().unwrap().execute("INSERT OR REPLACE INTO told_pending VALUES(?,?,?,?)", params![thread, title, result, crate::now_ms() as i64])?;
        Ok(())
    }
    /// A reply reached the user (said, or shown as text) at `at_ms`: kept, and recorded as told for every delivered result it
    /// speaks of. Returns the threads it told.
    pub fn told_reply(&self, said: &str, at_ms: u64) -> Result<Vec<String>> {
        let said = said.trim();
        if said.is_empty() || agent::reply::is_silent(said) {
            return Ok(vec![]);
        }
        let kept = clip(said, SAID_CHARS);
        let db = self.db.lock().unwrap();
        let tx = db.unchecked_transaction()?;
        let cutoff = at_ms.saturating_sub(KEEP_MS) as i64;
        tx.execute("DELETE FROM told WHERE at_ms<?", [cutoff])?;
        tx.execute("DELETE FROM told_replies WHERE at_ms<?", [cutoff])?;
        tx.execute("DELETE FROM told_pending WHERE at_ms<?", [at_ms.saturating_sub(PENDING_MS) as i64])?;
        tx.execute("INSERT INTO told_replies VALUES(?,?)", params![at_ms as i64, kept])?;
        let pending: Vec<(String, Option<String>, String)> = tx
            .prepare("SELECT thread,title,result FROM told_pending ORDER BY at_ms")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut told = vec![];
        for (thread, title, result) in pending {
            if related(said, title.as_deref(), &result) {
                tx.execute("INSERT INTO told VALUES(?,?,?,?,?)", params![thread, title, at_ms as i64, kept, result])?;
                tx.execute("DELETE FROM told_pending WHERE thread=?", [&thread])?;
                told.push(thread);
            }
        }
        tx.commit()?;
        Ok(told)
    }
    /// What the user heard of a task, oldest first: (when, the words), with the results they told.
    fn told_rows(&self, thread: &str) -> Result<Vec<(u64, String, String)>> {
        Ok(self
            .db
            .lock()
            .unwrap()
            .prepare("SELECT at_ms,said,result FROM told WHERE thread=? ORDER BY at_ms")?
            .query_map([thread], |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }
    /// What a new notice of the task says about what the user heard (`Told`).
    pub(crate) fn told_annotation(&self, thread: &str, title: Option<&str>, state: &str, result: Option<&str>) -> Result<Told> {
        let rows = self.told_rows(thread)?;
        if rows.is_empty() {
            return Ok(Told::New);
        }
        let heard: Vec<(u64, String)> = rows.iter().map(|(at, said, _)| (*at, said.clone())).collect();
        let known: Vec<String> = rows.iter().flat_map(|(_, said, result)| [said.clone(), result.clone()]).collect();
        Ok(match result.map(str::trim).filter(|r| !r.is_empty()) {
            Some(r) if restates(r, &known) => Told::NothingNew(nothing_new(thread, title, state, &heard)),
            _ => Told::Heard(heard_line(&heard)),
        })
    }
    /// One task's "heard" suffix for the restart notice and the context file's task lines; empty when nothing was told.
    pub(crate) fn told_suffix(&self, thread: &str) -> Result<String> {
        let rows = self.told_rows(thread)?;
        Ok(match rows.last() {
            None => String::new(),
            Some((at, said, _)) => format!(" · {} heard at {}: \"{}\"", agent::identity::user(), clock(*at), clip(said, 160)),
        })
    }
    /// The replies the user heard today, oldest first, for the relay's context file: what not to tell him again.
    pub fn told_summary(&self, now_ms: u64) -> Result<Option<String>> {
        use chrono::TimeZone;
        let midnight = chrono::Local
            .timestamp_millis_opt(now_ms as i64)
            .single()
            .and_then(|t| t.date_naive().and_hms_opt(0, 0, 0))
            .and_then(|t| chrono::Local.from_local_datetime(&t).earliest())
            .map_or(now_ms.saturating_sub(24 * 3600 * 1000), |t| t.timestamp_millis().max(0) as u64);
        let rows: Vec<(i64, String)> = self
            .db
            .lock()
            .unwrap()
            .prepare("SELECT at_ms,said FROM (SELECT at_ms,said FROM told_replies WHERE at_ms>=? ORDER BY at_ms DESC LIMIT ?) ORDER BY at_ms")?
            .query_map(params![midnight as i64, TODAY_REPLIES as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        if rows.is_empty() {
            return Ok(None);
        }
        let mut lines = vec![format!("Already told {} today (his delivered replies, newest last; never tell him these again as news):", agent::identity::user())];
        lines.extend(rows.into_iter().map(|(at, said)| format!("- {} {}", clock(at as u64), clip(&said, 240))));
        Ok(Some(lines.join("\n")))
    }
    /// The last time each reply the user heard was delivered, for tests and diagnostics.
    pub fn told_last_ms(&self, thread: &str) -> Result<Option<u64>> {
        Ok(self.db.lock().unwrap().query_row("SELECT MAX(at_ms) FROM told WHERE thread=?", [thread], |r| r.get::<_, Option<i64>>(0)).optional()?.flatten().map(|v| v as u64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYCHAIN: &str = "Overnight the cleanup stalled for about eight hours on a Keychain password prompt nobody could answer; the keychain-safe fix is merged and the night chain now runs without it.";

    /// Bug note 2026-11-21T20-25-31: the 21 Nov notices of 'Prepare the public Heimdall build' listed all twelve times
    /// The user heard of it, each with a quote, then "Tell him only what is new". Now the last one and a count.
    #[test]
    fn the_heard_line_names_the_last_time_and_counts_the_rest() {
        use chrono::TimeZone;
        let at = |d: u32, h: u32, m: u32| chrono::Local.with_ymd_and_hms(2026, 11, d, h, m, 0).unwrap().timestamp_millis() as u64;
        let user = agent::identity::user();
        let heard = vec![
            (at(19, 13, 20), "The branch cleanup is done and its page is open.".to_owned()),
            (at(19, 14, 27), "Welcome back. Two things finished while you were out.".to_owned()),
            (at(20, 23, 57), "Install the gaze calibration update now? Heimdall restarts for a moment.".to_owned()),
        ];
        assert_eq!(heard_line(&heard), format!("{user} already heard about this task at Fri 23:57 (\"Install the gaze calibration update now? Heimdall restarts for a moment.\"), and 2 times before."));
        assert_eq!(heard_line(&heard[..2]), format!("{user} already heard about this task at Thu 14:27 (\"Welcome back. Two things finished while you were out.\"), and once before."));
        assert_eq!(heard_line(&heard[..1]), format!("{user} already heard about this task at Thu 13:20 (\"The branch cleanup is done and its page is open.\")."));
        assert_eq!(
            nothing_new("mcp:w", Some("Report"), "completed", &heard),
            format!("Task 'Report' (mcp:w) completed. Nothing new: its reply restates what {user} already heard at Fri 23:57; read it with task_status {{taskId: \"mcp:w\"}} if needed.")
        );
    }

    #[test]
    fn a_reply_tells_the_results_it_speaks_of_and_a_restatement_is_not_news() {
        assert!(related("One thing from the night: I lost about eight hours on a Keychain prompt; the fix is in.", Some("Night cleanup"), KEYCHAIN));
        assert!(!related("The weather is sunny today.", Some("Night cleanup"), KEYCHAIN));
        assert!(related("The night cleanup is done.", Some("Night cleanup"), "Some unrelated words entirely."), "naming the task is enough");
        let heard = vec!["I lost about eight hours overnight on a Keychain prompt; the keychain-safe fix is merged.".to_owned(), KEYCHAIN.to_owned()];
        assert!(restates("The night chain stalled about eight hours on a Keychain password prompt; the keychain-safe fix is merged, the chain now runs without it.", &heard));
        assert!(!restates("New: the morning build failed its signing step and needs User's certificate renewed before Sunday.", &heard));
        assert!(!restates("ok", &heard), "too short to judge");
    }
}
