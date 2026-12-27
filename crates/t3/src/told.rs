//! What Toby was told of each task result (bug notes 2026-11-14T09-16-42 and 2026-12-15T02-53-07).
//!
//! 14 Nov 09:15: the relay took over at 08:51 from a context file, and a task's final reply that restated the night's
//! Keychain story reached it as news; Toby had heard it that morning. 15 Dec 02:51:59: the reverse. The Bugnotes
//! investigation's formal result (five issues still open) reached the relay with "Toby already heard about this task at
//! 02:48 (…)": that was an unrelated progress line of an earlier turn, matched to the task by shared words. The relay
//! answered NO_REPLY at 02:52:02, and the completion was never said. Toby, 15 Dec: "Workers that we've started, when
//! they finish, you Fucking tell me about it." Every task and crew assignment Heimdall started directly is told once;
//! a receipt belongs only to the same worker and exact outcome (hearing one worker finish never counts for another).
//!
//! The rule now: a result is one milestone, its exact notice (`terminal:{thread}:{run}:{state}`). Only that milestone's
//! own reply attests that it reached Toby, named by the delivery it answers (the relay input, `delivery_key`):
//! - its speech played to its end (`Reached::Played`), or it took the route his own settings chose: Speaking off, his
//!   Stop on the run, another Heimdall as the voice (`Reached::ByChoice`). A reply cut part-way, shown as text in a
//!   speaking session, only queued or submitted, an earlier turn's progress, another milestone's or another worker's
//!   reply, the task's title or shared words attest nothing.
//! - only an explicit miss brings a result back: its reply was NO_REPLY, failed, or was cut or dropped unheard
//!   (`told_unheard`). Then it is offered to Heimdall once more (`told_due`, workers' `told_reoffers`), as a notice to
//!   the relay, never as raw speech, at most `REOFFERS` times. No clock ever offers a result again: a reply nobody
//!   attested (a turn that answered several inputs at once, a reply still on its way) is not a miss, and a result
//!   followed past `PENDING_MS` without a signal is left as delivered, silently. Review of the first fix, 15 Dec: a
//!   60-minute timer offered results again that the relay had answered inside a multi-input turn.
//! - a result is registered before its notice goes out (`told_result_offered`, `told_reoffer_offered`), so a reply
//!   that comes back during the delivery itself, or from the outbox's later drain of a delivery that failed at first,
//!   always finds it. A signal for a delivery not registered yet is kept (`told_early`) and applied at registration.
//! - a result still not heard after its re-offer is carried forward, never dropped: the relay's context lists it as
//!   not heard yet (`told_summary`), and the restart notice names its task as unreported, until a reply to one of
//!   its offers is attested or `UNHEARD_KEEP_MS` passes. The quiet while another Heimdall listens ends it silently;
//!   the task closing itself, or the relay closing it with task_cancel, does not.
//! - only a worker's own end is a milestone (integrated review, 15 Dec). A turn released at its sub-agent hold limit
//!   while its own sub-agents still run, reporting no finished part, is progress (`progress_id`: an event, no result
//!   directive); the turn that reads them is the result, or, when none comes, that turn's own end once they close. A
//!   turn a viewer's Report Refresh started (`refresh_op`, by operation id, never by words) is the refresh's work
//!   (`refresh_id`: context); a Refresh steered into a running turn leaves that turn's result the task's.
//! - an earlier milestone of the same task never marks a later one as heard: each notice of a new result goes out as
//!   news. What Toby heard stays history: the restart notice's task lines and the relay's context list it
//!   (`told_suffix`, `told_summary`), and say that a later result is still news.
use crate::workers::Workers;
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

/// How long the record is kept.
pub const KEEP_MS: u64 = 48 * 3600 * 1000;
/// A delivered result is followed this long for the reply that tells it; past it with no signal, it is left as
/// delivered (no re-offer, no "not heard" line: nothing showed it was missed).
pub const PENDING_MS: u64 = 2 * 3600 * 1000;
/// A result still not heard after its re-offer is carried forward this long (the relay's context, the restart notice).
pub const UNHEARD_KEEP_MS: u64 = 24 * 3600 * 1000;
/// The words kept of each reply.
pub const SAID_CHARS: usize = 400;
/// The replies of today the context file lists, newest last.
pub const TODAY_REPLIES: usize = 30;
/// The unheard results the context file lists, newest last.
pub const UNHEARD_LISTED: usize = 10;
/// Kept for the app's switch (`Workers::set_reoffers`): any value turns re-offers on. Review of the first fix (15 Dec):
/// no result is offered again by the clock any more; only an explicit miss (`told_unheard`) brings one back.
pub const REOFFER_AFTER_MS: u64 = 60 * 60 * 1000;
/// Re-offers of one milestone, at most.
pub const REOFFERS: i64 = 1;
/// The characters of a result kept for its re-offer and its "not heard yet" line: the start of what its notice gave
/// the relay, never more. Cleared once the result is settled (heard, quiet or given up).
pub const RESULT_CHARS: usize = 2000;
/// The suffix of a re-offer's notice id: `terminal:{thread}:{run}:{state}:reoffer` (a result to the agent, as the
/// milestone's own notice).
pub const REOFFER: &str = ":reoffer";
/// `due_ms` of a result nothing has shown to be missed: never offered again.
const NOT_DUE: i64 = i64::MAX;
/// An unregistered delivery's signal is kept this long for its registration (`told_early`).
const EARLY_MS: u64 = 10 * 60 * 1000;

pub(crate) fn schema(db: &Connection) -> Result<()> {
    // `told_pending` is no longer written (its rows were matched to replies by shared words); kept so an older store
    // opens unchanged.
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS told_pending(thread TEXT PRIMARY KEY,title TEXT,result TEXT NOT NULL,at_ms INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS told(thread TEXT NOT NULL,title TEXT,at_ms INTEGER NOT NULL,said TEXT NOT NULL,result TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS told_replies(at_ms INTEGER NOT NULL,said TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS told_milestones(milestone TEXT PRIMARY KEY,thread TEXT NOT NULL,run TEXT NOT NULL,ended TEXT NOT NULL,title TEXT,result TEXT NOT NULL,state TEXT NOT NULL,at_ms INTEGER NOT NULL,due_ms INTEGER NOT NULL,offers INTEGER NOT NULL DEFAULT 0);
         CREATE TEMP TABLE IF NOT EXISTS told_admissions(milestone TEXT PRIMARY KEY, sent INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS told_offers(delivery TEXT PRIMARY KEY,milestone TEXT NOT NULL,n INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE IF NOT EXISTS told_early(delivery TEXT PRIMARY KEY,how TEXT NOT NULL,said TEXT NOT NULL,at_ms INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS told_progress(thread TEXT NOT NULL,run TEXT NOT NULL,at_ms INTEGER NOT NULL,PRIMARY KEY(thread,run));
         CREATE TABLE IF NOT EXISTS told_refresh(thread TEXT NOT NULL,run TEXT NOT NULL,at_ms INTEGER NOT NULL,PRIMARY KEY(thread,run));
         CREATE TABLE IF NOT EXISTS told_refresh_reports(thread TEXT NOT NULL,run TEXT NOT NULL,at_ms INTEGER NOT NULL,PRIMARY KEY(thread,run));",
    )?;
    Ok(())
}

/// A result's milestone: the id of its own notice.
pub fn milestone(thread: &str, run: &str, ended: &str) -> String {
    format!("terminal:{thread}:{run}:{ended}")
}
/// The notice of a turn released at its sub-agent hold limit while its own sub-agents still run (`told_progress`):
/// progress, never a result. Its id is not a `terminal:` one, so the agent takes it as an event (no result directive)
/// and the chat shows no task row for it; the run's own milestone stays free for its real result.
pub fn progress_id(thread: &str, run: &str, ended: &str) -> String {
    format!("progress:{thread}:{run}:{ended}")
}
/// The operation ids of the app's Report Refresh sends (`islands::refresh`: `report-refresh:{island}:{request}`, and a
/// steer's usual-way fallback `…:auto`). A refresh is known by its operation, never by its message's words.
pub const REFRESH_OP: &str = "report-refresh:";
/// Whether operation `op` is a Report Refresh send (`REFRESH_OP`).
pub fn refresh_op(op: &str) -> bool {
    op.starts_with(REFRESH_OP)
}
/// The notice of a turn that a Report Refresh message started in a task (`told_refresh`): the refresh's own work,
/// context for the agent (`agent::notice::NoticeKind::classify`), never the task's result or a told-once milestone.
pub fn refresh_id(thread: &str, run: &str, ended: &str) -> String {
    format!("refresh-turn:{thread}:{run}:{ended}")
}
/// The delivery id the agent gives notice `id` (the app's supervisor: `notice-` and the SHA-256 of the id, in hex): what
/// the relay's input and its reply are named by.
pub fn delivery_key(id: &str) -> String {
    use sha2::Digest;
    format!("notice-{:x}", sha2::Sha256::digest(id.as_bytes()))
}

/// How a reply that answers a result reached Toby.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reached {
    /// Its speech played to its end.
    Played,
    /// It went where his own settings put replies: shown with Speaking off, held back by his Stop on the run, shown
    /// while another Heimdall is the voice. His choice, not a miss: never offered again.
    ByChoice,
}

/// A delivered result due for its re-offer (`told_due`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Due {
    pub milestone: String,
    pub thread: String,
    pub run: String,
    pub ended: String,
    pub title: Option<String>,
    pub result: String,
}

/// `text` trimmed to at most `max` characters, line breaks kept (the re-offer shows it as its notice did).
fn clip_kept(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max { text.to_owned() } else { format!("{}…", text.chars().take(max).collect::<String>().trim_end()) }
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
/// A relay input re-filed after a failed send (`<id>:held`) is the same delivery.
fn plain(answered: &str) -> &str {
    answered.strip_suffix(":held").unwrap_or(answered)
}
/// The milestone a delivery is an offer of (its own notice and its `:again` resend: offer 0; its re-offer: 1), and
/// which offer.
fn milestone_of(db: &Connection, answered: &str) -> Result<Option<(String, i64)>> {
    Ok(db.query_row("SELECT milestone,n FROM told_offers WHERE delivery=?", [plain(answered)], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
}
/// The SQL condition of a result shown to be missed and not heard since: still owed to Toby.
const UNHEARD: &str = "(state='unheard' OR (state='pending' AND due_ms!=9223372036854775807))";
/// The re-offer of a result Toby has not heard: the words that make the relay say it, then the result as its notice
/// gave it (`budget`: the notice budget; 0 for the short form).
pub fn reoffer_text(task: &str, title: Option<&str>, ended: &str, result: &str, budget: usize) -> String {
    let user = agent::identity::user();
    let notice = crate::text::finished_with(task, title, ended, Some(result).filter(|r| !r.trim().is_empty()), budget, None);
    format!(
        "Not heard yet: {user} has not heard this result. Your reply to it was silent, or it did not play to its end. \
Tell {user} now, once, what this worker did, its result or what blocked it, and what remains, even if issues remain \
open; this is the one time it comes back. {}\n\n{notice}",
        agent::relay_envelope::hold_back_rule(&user)
    )
}

impl Workers {
    /// A task's result is about to reach Heimdall as notice `offer` (its milestone's own id, or the heartbeat's `:again`
    /// resend): registered before it goes, so a reply to it (attested, `told_answer`, or missed, `told_unheard`) always
    /// finds it, also one that arrives while the delivery runs or after the outbox delivers it later. Nothing is due:
    /// only an explicit miss brings it back.
    pub(crate) fn told_result_offered(&self, thread: &str, run: &str, ended: &str, title: Option<&str>, result: Option<&str>, offer: &str) -> Result<()> {
        let id = milestone(thread, run, ended);
        let now = crate::now_ms();
        let result = result.map(|r| clip_kept(r, RESULT_CHARS)).unwrap_or_default();
        // The title as said: T3's internal ` [heimdall:…]` binding never reaches the relay's context or speech.
        let title = title.map(crate::text::title).filter(|t| !t.is_empty());
        let keys = [delivery_key(&id), delivery_key(offer)];
        {
            let db = self.db.lock().unwrap();
            let tx = db.unchecked_transaction()?;
            tx.execute("DELETE FROM told_milestones WHERE at_ms<?", [now.saturating_sub(KEEP_MS) as i64])?;
            tx.execute("DELETE FROM told_admissions WHERE milestone NOT IN (SELECT milestone FROM told_milestones)", [])?;
            tx.execute("DELETE FROM told_offers WHERE milestone NOT IN (SELECT milestone FROM told_milestones)", [])?;
            tx.execute("DELETE FROM told_early WHERE at_ms<?", [now.saturating_sub(EARLY_MS) as i64])?;
            tx.execute(
                "INSERT OR IGNORE INTO told_milestones VALUES(?1,?2,?3,?4,?5,?6,'pending',?7,?8,0)",
                params![id, thread, run, ended, title, result, now as i64, NOT_DUE],
            )?;
            for key in &keys {
                tx.execute("INSERT OR IGNORE INTO told_offers VALUES(?,?,0)", params![key, id])?;
            }
            tx.commit()?;
        }
        self.told_apply_early(&keys)
    }
    /// Integrated review, 15 Dec: `thread`'s run `run` is released at its sub-agent hold limit while its own sub-agents
    /// still run, and its reply reports no finished part: its notice is progress (`progress_id`), never a result, and
    /// is registered as no milestone. The run's own milestone stays free: told when its sub-agents close with no turn
    /// to read them (`told_progress_done`); a later turn that reads them brings its own result.
    pub(crate) fn told_progress_mark(&self, thread: &str, run: &str) -> Result<()> {
        let now = crate::now_ms();
        let db = self.db.lock().unwrap();
        db.execute("DELETE FROM told_progress WHERE at_ms<?", [now.saturating_sub(KEEP_MS) as i64])?;
        db.execute("INSERT OR IGNORE INTO told_progress VALUES(?,?,?)", params![thread, run, now as i64])?;
        Ok(())
    }
    /// Whether `thread`'s run `run` was released as progress (`told_progress_mark`) and not told as a result since.
    pub(crate) fn told_progress(&self, thread: &str, run: &str) -> Result<bool> {
        Ok(self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM told_progress WHERE thread=? AND run=?)", params![thread, run], |r| r.get(0))?)
    }
    /// `thread`'s run `run`, released as progress, is about to be told as its result after all (its sub-agents closed and
    /// no turn came to read them). True when it was such a run.
    pub(crate) fn told_progress_done(&self, thread: &str, run: &str) -> Result<bool> {
        Ok(self.db.lock().unwrap().execute("DELETE FROM told_progress WHERE thread=? AND run=?", params![thread, run])? > 0)
    }
    /// Integrated review, 15 Dec: a Report Refresh message (`refresh_op`) started run `run` of `thread`, a turn of its
    /// own (not a steer into a running turn, whose own result stays the task's): that turn is the refresh's work. Its end
    /// goes to the agent as context (`refresh_id`), never as a worker's completion to say.
    pub(crate) fn told_refresh_mark(&self, thread: &str, run: &str) -> Result<()> {
        let now = crate::now_ms();
        let db = self.db.lock().unwrap();
        db.execute("DELETE FROM told_refresh WHERE at_ms<?", [now.saturating_sub(KEEP_MS) as i64])?;
        db.execute("INSERT OR IGNORE INTO told_refresh VALUES(?,?,?)", params![thread, run, now as i64])?;
        Ok(())
    }
    /// Whether run `run` of `thread` is a Report Refresh's own turn (`told_refresh_mark`).
    pub(crate) fn told_refresh(&self, thread: &str, run: &str) -> Result<bool> {
        Ok(self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM told_refresh WHERE thread=? AND run=?)", params![thread, run], |r| r.get(0))?)
    }
    /// Integrated review, 15 Dec: run `run` of `thread`, a Report Refresh's own turn (`told_refresh`), carries earlier
    /// withheld outcomes of the task into its notice, so that notice is told as the task's result (`milestone`), never
    /// as the refresh's context. Its purpose is unchanged: still the refresh's turn, never retried, moved or resumed.
    /// Decided once, before its first notice.
    pub(crate) fn told_refresh_reports_mark(&self, thread: &str, run: &str) -> Result<()> {
        let now = crate::now_ms();
        let db = self.db.lock().unwrap();
        db.execute("DELETE FROM told_refresh_reports WHERE at_ms<?", [now.saturating_sub(KEEP_MS) as i64])?;
        db.execute("INSERT OR IGNORE INTO told_refresh_reports VALUES(?,?,?)", params![thread, run, now as i64])?;
        Ok(())
    }
    /// Whether the Refresh turn `run` of `thread` reports earlier outcomes as the task's result (`told_refresh_reports_mark`).
    pub(crate) fn told_refresh_reports(&self, thread: &str, run: &str) -> Result<bool> {
        Ok(self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM told_refresh_reports WHERE thread=? AND run=?)", params![thread, run], |r| r.get(0))?)
    }
    /// `milestone`'s re-offer is about to go as notice `offer`: registered as its next offer before it goes (as
    /// `told_result_offered`). Counted as offered once it is in the outbox (`told_reoffered`).
    pub(crate) fn told_reoffer_offered(&self, milestone: &str, offer: &str) -> Result<()> {
        let key = delivery_key(offer);
        self.db.lock().unwrap().execute("INSERT OR IGNORE INTO told_offers SELECT ?1,?2,offers+1 FROM told_milestones WHERE milestone=?2", params![key, milestone])?;
        self.told_apply_early(&[key])
    }
    /// `milestone` was offered again (its re-offer is in the outbox): nothing more is due unless that offer is missed
    /// too. A reply to the re-offer that already settled it (heard, quiet, or missed again: `unheard`) stands.
    pub(crate) fn told_reoffered(&self, milestone: &str) -> Result<()> {
        self.db.lock().unwrap().execute("UPDATE told_milestones SET offers=offers+1,due_ms=?1 WHERE milestone=?2 AND state='pending' AND due_ms!=?1", params![NOT_DUE, milestone])?;
        Ok(())
    }
    /// Signals that came for deliveries `keys` before they were registered, applied now (`told_early`).
    fn told_apply_early(&self, keys: &[String]) -> Result<()> {
        for key in keys {
            let early: Option<(String, String, i64)> = {
                let db = self.db.lock().unwrap();
                let row = db.query_row("SELECT how,said,at_ms FROM told_early WHERE delivery=?", [key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
                db.execute("DELETE FROM told_early WHERE delivery=?", [key])?;
                row
            };
            let Some((how, said, at)) = early else { continue };
            match how.as_str() {
                "played" => {
                    self.told_answer(key, &said, at as u64, Reached::Played)?;
                }
                "quiet" => {
                    self.told_answer(key, &said, at as u64, Reached::ByChoice)?;
                }
                _ => {
                    self.told_unheard(key)?;
                }
            }
        }
        Ok(())
    }
    /// A signal for delivery `answered` that names no registered result: kept a short while for its registration. Only
    /// the app's task-result replies send these, so an unknown one is a race, never another notice's.
    fn told_keep_early(db: &Connection, answered: &str, how: &str, said: &str) -> Result<()> {
        db.execute("INSERT OR REPLACE INTO told_early VALUES(?,?,?,?)", params![plain(answered), how, clip(said, SAID_CHARS), crate::now_ms() as i64])?;
        Ok(())
    }
    /// A reply that answers delivery `answered` reached Toby (`how`) at `at_ms`: the result it answers is told and never
    /// offered again. Only that delivery's own milestone: a reply to anything else tells it nothing. Returns the task's
    /// thread when a result still followed (or carried forward as unheard) was settled by it.
    pub fn told_answer(&self, answered: &str, said: &str, at_ms: u64, how: Reached) -> Result<Option<String>> {
        let db = self.db.lock().unwrap();
        let Some((id, _)) = milestone_of(&db, answered)? else {
            Self::told_keep_early(&db, answered, match how { Reached::Played => "played", Reached::ByChoice => "quiet" }, said)?;
            return Ok(None);
        };
        let row: Option<(String, Option<String>)> = db
            .query_row("SELECT thread,title FROM told_milestones WHERE milestone=? AND state IN ('pending','unheard')", [&id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((thread, title)) = row else { return Ok(None) };
        let state = match how { Reached::Played => "heard", Reached::ByChoice => "quiet" };
        // Settled: its kept words are no longer needed.
        db.execute("UPDATE told_milestones SET state=?,result='' WHERE milestone=?", params![state, id])?;
        // Only what played is what he heard: a result held back by his quiet is never listed as told.
        let said = said.trim();
        if how == Reached::Played && !said.is_empty() {
            db.execute("INSERT INTO told VALUES(?,?,?,?,'')", params![thread, title, at_ms as i64, clip(said, SAID_CHARS)])?;
        }
        Ok(Some(thread))
    }
    /// A reply to delivery `answered` is on its way to Toby (written, queued, or held for his silence or a call): how
    /// it ends decides. Nothing is due meanwhile, and nothing becomes due by the clock either (review of the first fix:
    /// no timer re-offers). True when it answers a result still followed.
    pub fn told_in_flight(&self, answered: &str) -> Result<bool> {
        let db = self.db.lock().unwrap();
        let Some((id, _)) = milestone_of(&db, answered)? else { return Ok(false) };
        Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM told_milestones WHERE milestone=? AND state='pending')", [&id], |r| r.get(0))?)
    }
    /// The reply to delivery `answered` was silent (NO_REPLY), or its speech failed, was cut part-way or dropped
    /// unheard: an explicit miss. A result's first offer missed is due for its re-offer at once; a re-offer missed too is
    /// carried forward as unheard (`told_summary`, the restart notice), never offered by notice again. Only the latest
    /// offer's reply counts: a late signal of the first offer after its re-offer went changes nothing. True when the
    /// result's state changed.
    pub fn told_unheard(&self, answered: &str) -> Result<bool> {
        let (changed, due) = {
            let db = self.db.lock().unwrap();
            let Some((id, n)) = milestone_of(&db, answered)? else {
                Self::told_keep_early(&db, answered, "unheard", "")?;
                return Ok(false);
            };
            if n >= REOFFERS {
                (db.execute("UPDATE told_milestones SET state='unheard' WHERE milestone=? AND state='pending' AND offers<=?", params![id, n])? > 0, false)
            } else {
                let n = db.execute("UPDATE told_milestones SET due_ms=? WHERE milestone=? AND state='pending' AND offers=? AND due_ms=?", params![crate::now_ms() as i64, id, n, NOT_DUE])?;
                (n > 0, n > 0)
            }
        };
        // The watcher's next pass offers it (`told_reoffers`), now rather than at its tick.
        if due {
            self.changed.notify_one();
        }
        Ok(changed)
    }
    /// The results due for their re-offer now (each was missed explicitly), oldest first. A result followed past
    /// `PENDING_MS` with no signal is left as delivered, silently: nothing showed it was missed.
    pub(crate) fn told_due(&self, now_ms: u64) -> Result<Vec<Due>> {
        let db = self.db.lock().unwrap();
        db.execute(
            "UPDATE told_milestones SET state='spent',result='' WHERE state='pending' AND due_ms=?1 AND at_ms<?2",
            params![NOT_DUE, now_ms.saturating_sub(PENDING_MS) as i64],
        )?;
        let rows = db
            .prepare("SELECT milestone,thread,run,ended,title,result FROM told_milestones WHERE state='pending' AND due_ms<=? ORDER BY at_ms")?
            .query_map([now_ms as i64], |r| Ok(Due { milestone: r.get(0)?, thread: r.get(1)?, run: r.get(2)?, ended: r.get(3)?, title: r.get(4)?, result: r.get(5)? }))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }
    /// `milestone` is not offered again: another Heimdall is the voice now.
    pub(crate) fn told_quiet(&self, milestone: &str) -> Result<()> {
        self.db.lock().unwrap().execute("UPDATE told_milestones SET state='quiet',result='' WHERE milestone=? AND state='pending'", [milestone])?;
        Ok(())
    }
    /// Whether the result of `thread`'s run `run` was missed and not heard since (the restart notice lists it as news).
    pub(crate) fn told_owed(&self, thread: &str, run: &str) -> Result<bool> {
        let since = crate::now_ms().saturating_sub(UNHEARD_KEEP_MS) as i64;
        Ok(self.db.lock().unwrap().query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM told_milestones WHERE thread=? AND run=? AND at_ms>=? AND {UNHEARD})"),
            params![thread, run, since],
            |r| r.get(0),
        )?)
    }

    /// The conditional insert admits one retry under the same lock as told_answer
    /// and told_quiet. Settlement before admission consumes the row. After it,
    /// settlement still stands but cannot recall the admitted callback. Never
    /// hold the connection across send (it can synchronously report a receipt).
    /// Claims are connection-local so a crash leaves durable outbox recovery intact.
    pub fn told_send_retry(&self, milestone: &str, send: impl FnOnce() -> Result<()>) -> Result<bool> {
        {
            let db = self.db.lock().unwrap();
            let claimed = db.execute(
                "INSERT OR IGNORE INTO told_admissions SELECT milestone,0 FROM told_milestones
                 WHERE milestone=? AND state NOT IN ('heard','quiet')",
                [milestone],
            )?;
            if claimed == 0 {
                // A concurrent drain must not acknowledge a send that can still fail.
                // A missing milestone is an error too: leave the outbox row queued.
                let consumed: bool = db.query_row(
                    "SELECT state IN ('heard','quiet') OR coalesce(sent,0)
                     FROM told_milestones LEFT JOIN told_admissions USING(milestone) WHERE milestone=?",
                    [milestone], |r| r.get(0),
                )?;
                anyhow::ensure!(consumed, "Task retry delivery already in progress");
                return Ok(false);
            }
        }
        let result = send();
        let db = self.db.lock().unwrap();
        if result.is_err() {
            db.execute("DELETE FROM told_admissions WHERE milestone=?", [milestone])?;
        } else {
            // Another drain may already have selected this row before outbox acknowledgement.
            db.execute("UPDATE told_admissions SET sent=1 WHERE milestone=?", [milestone])?;
        }
        result.map(|()| true)
    }

    /// Where a result's milestone stands: `pending`, `heard`, `quiet`, `unheard` or `spent` (tests and diagnostics).
    pub fn told_state(&self, milestone: &str) -> Result<Option<String>> {
        Ok(self.db.lock().unwrap().query_row("SELECT state FROM told_milestones WHERE milestone=?", [milestone], |r| r.get(0)).optional()?)
    }
    /// A reply reached Toby (said, or shown as text) at `at_ms`: kept for the relay's context list of what he heard
    /// today (`told_summary`). It attests no task result: that is `told_answer`'s, by the delivery the reply answers.
    pub fn told_reply(&self, said: &str, at_ms: u64) -> Result<()> {
        let said = said.trim();
        if said.is_empty() || agent::reply::is_silent(said) {
            return Ok(());
        }
        let db = self.db.lock().unwrap();
        let tx = db.unchecked_transaction()?;
        let cutoff = at_ms.saturating_sub(KEEP_MS) as i64;
        tx.execute("DELETE FROM told WHERE at_ms<?", [cutoff])?;
        tx.execute("DELETE FROM told_replies WHERE at_ms<?", [cutoff])?;
        tx.execute("DELETE FROM told_pending", [])?;
        tx.execute("INSERT INTO told_replies VALUES(?,?)", params![at_ms as i64, clip(said, SAID_CHARS)])?;
        tx.commit()?;
        Ok(())
    }
    /// What Toby heard of a task's results, oldest first: (when, the words).
    fn told_rows(&self, thread: &str) -> Result<Vec<(u64, String)>> {
        Ok(self
            .db
            .lock()
            .unwrap()
            .prepare("SELECT at_ms,said FROM told WHERE thread=? ORDER BY at_ms")?
            .query_map([thread], |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }
    /// One task's "heard" suffix for the restart notice and the context file's task lines; empty when nothing was told.
    /// History only: a later result of the task is still news.
    pub(crate) fn told_suffix(&self, thread: &str) -> Result<String> {
        let rows = self.told_rows(thread)?;
        Ok(match rows.last() {
            None => String::new(),
            Some((at, said)) => format!(" · an earlier result of it was told {} at {}: \"{}\"", agent::identity::user(), clock(*at), clip(said, 160)),
        })
    }
    /// The results Toby has not heard yet, oldest first: each was missed explicitly (its reply silent, cut or unplayed)
    /// and no reply to it was attested since. (when, the task's notice line, its result.)
    fn told_unheard_rows(&self, now_ms: u64) -> Result<Vec<(u64, String, String)>> {
        let rows: Vec<(i64, String, Option<String>, String, String)> = self
            .db
            .lock()
            .unwrap()
            .prepare(&format!(
                "SELECT at_ms,thread,title,ended,result FROM (SELECT * FROM told_milestones WHERE at_ms>=? AND {UNHEARD} ORDER BY at_ms DESC LIMIT ?) ORDER BY at_ms"
            ))?
            .query_map(params![now_ms.saturating_sub(UNHEARD_KEEP_MS) as i64, UNHEARD_LISTED as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows
            .into_iter()
            .map(|(at, thread, title, ended, result)| {
                // Cleaned again for a row an earlier build kept raw.
                let name = title.map(|t| crate::text::title(&t)).filter(|t| !t.is_empty()).map(|t| format!("'{t}' ({thread})")).unwrap_or(thread);
                (at as u64, format!("Task {name} {ended}"), result)
            })
            .collect())
    }
    /// What the relay's context file carries of Toby's hearing: the replies he heard today, oldest first (what not to
    /// repeat as news; a task result that arrives after them is never covered by them), and the results he has not
    /// heard yet (carried forward until a reply to them is attested). None when there is neither.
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
        let unheard = self.told_unheard_rows(now_ms)?;
        if rows.is_empty() && unheard.is_empty() {
            return Ok(None);
        }
        let user = agent::identity::user();
        let mut lines = vec![];
        if !rows.is_empty() {
            lines.push(format!(
                "Already told {user} today (their delivered replies, newest last): do not repeat these as news. They never show that a task result arriving after them reached {user}; tell each new result once."
            ));
            lines.extend(rows.into_iter().map(|(at, said)| format!("- {} {}", clock(at as u64), clip(&said, 240))));
        }
        if !unheard.is_empty() {
            if !lines.is_empty() {
                lines.push(String::new());
            }
            lines.push(format!(
                "Not heard yet by {user} (the reply to each was silent, cut or did not play): tell each once at the next suitable opening, unless you have told {user} since. {}",
                agent::relay_envelope::hold_back_rule(&user)
            ));
            lines.extend(unheard.into_iter().map(|(at, what, result)| {
                let result = clip(&result, 240);
                if result.is_empty() { format!("- {} {what}.", clock(at)) } else { format!("- {} {what}: {result}", clock(at)) }
            }));
        }
        Ok(Some(lines.join("\n")))
    }
    /// The last time Toby was told one of a task's results, for tests and diagnostics.
    pub fn told_last_ms(&self, thread: &str) -> Result<Option<u64>> {
        Ok(self.db.lock().unwrap().query_row("SELECT MAX(at_ms) FROM told WHERE thread=?", [thread], |r| r.get::<_, Option<i64>>(0)).optional()?.flatten().map(|v| v as u64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The relay's input for a notice is named `notice-<sha256 hex of its id>` (app supervisor); a re-filed input adds
    /// `:held`. Each is the same delivery.
    #[test]
    fn a_delivery_key_is_the_supervisors() {
        assert_eq!(delivery_key("abc"), "notice-ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(milestone("mcp:t", "r1", "completed"), "terminal:mcp:t:r1:completed");
        assert_eq!(plain("notice-x:held"), "notice-x");
        assert_eq!(UNHEARD, format!("(state='unheard' OR (state='pending' AND due_ms!={NOT_DUE}))"), "the SQL names the same sentinel");
    }

    /// Toby, 15 Dec 2026: the re-offer says to tell it once, even with issues open, and what alone holds it back: his
    /// own quiet request on the topic (the voice-refusal silence is one), his sleep or call (later, not never). Low
    /// memory, other work and earlier progress never do; a sub-agent's completion stays its worker's.
    #[test]
    fn a_reoffer_says_it_was_not_heard_and_carries_the_result() {
        let user = agent::identity::user();
        let text = reoffer_text("mcp:b", Some("Bugnotes investigation"), "completed", "Five issues still open; three fixed.", 4000);
        assert!(text.starts_with(&format!("Not heard yet: {user} has not heard this result.")), "{text}");
        assert!(text.contains("even if issues remain open") && text.contains("Task 'Bugnotes investigation' (mcp:b) completed.") && text.contains("Five issues still open"), "{text}");
        assert!(text.contains("what blocked it, and what remains"), "{text}");
        assert!(text.contains(&format!("only for a quiet request of {user}'s that covers it")) && text.contains("asleep, on a call or talking, keep it for their next opening"), "{text}");
        assert!(text.contains("Without such a request, low memory, a voice switch, other work still running or an earlier progress line are never a reason"), "{text}");
        assert!(text.contains("that request always wins, whatever its topic"), "a specific quiet request wins: {text}");
        assert!(text.contains(&format!("A sub-agent's own completion inside a worker stays the worker's unless {user} asked to hear it")), "{text}");
        assert!(!text.contains("NO_REPLY") && !text.contains("already heard"), "{text}");
    }
}
