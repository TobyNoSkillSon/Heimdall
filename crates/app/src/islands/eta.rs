//! When a running job should end (bug note 2026-12-07T14-32-33; Toby, 7 Dec 14:31: "can you do a little bit more
//! research and prediction, like when would the islands report be done"). A bound job island carries `eta` (epoch
//! seconds) and `etaBasis` while it runs, from one of three bases, the strongest first:
//!
//! 1. `progress`: a measured share moving at a measured rate: a TrainingLab run's steps over its own clock, or the
//!    agent's own counts ("step 2,711 of 4,066", "shard 3 of 8") seen at two moments at least `MIN_SPAN_S` apart.
//! 2. `stated`: the agent's own estimate in its latest message that gives one ("about 5.5 hours", "~20 min left",
//!    "should finish around 15:40"), counted from when it said it.
//! 3. `history`: past runs of the same background commands (`t3::Workers::background_eta`).
//!
//! Honest by rule: no basis, no estimate. A time already passed is no estimate (the job outran it), past tense
//! ("took 5 min", "20 minutes ago") and recurrences ("every 10 min") are no estimate, and nothing is guessed from the
//! job's title or the clock alone.

use super::stages::Signals;
use chrono::{Local, TimeZone};

/// Two progress readings this far apart at least give a rate.
pub const MIN_SPAN_S: f64 = 120.0;
/// A training run gives a rate once it has run this long and done this share.
pub const MIN_TRAIN_S: f64 = 120.0;
pub const MIN_SHARE: f64 = 0.01;
/// The longest estimate shown: a week (anything longer is no plan, and no island waits that long).
pub const MAX_AHEAD_S: f64 = 7.0 * 24.0 * 3600.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Basis { Progress, Stated, History }

impl Basis {
    /// The island's `etaBasis`.
    pub fn word(self) -> &'static str {
        match self { Basis::Progress => "progress", Basis::Stated => "stated", Basis::History => "history" }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Eta {
    pub at: f64,
    pub basis: Basis,
}

/// The estimate for a running job at `now`: progress, else the agent's own words, else past runs (`history`, epoch
/// seconds). Rounded (`round`) so a moving estimate does not rewrite the island every pass.
pub fn estimate(sig: Option<&Signals>, history: Option<f64>, now: f64) -> Option<Eta> {
    let ahead = |t: f64| t > now && t - now <= MAX_AHEAD_S;
    let progress = sig.and_then(|g| g.progress_eta).filter(|t| ahead(*t)).map(|at| Eta { at, basis: Basis::Progress });
    let stated = || sig.and_then(|g| g.stated_eta).filter(|t| ahead(*t)).map(|at| Eta { at, basis: Basis::Stated });
    let past = || history.filter(|t| ahead(*t)).map(|at| Eta { at, basis: Basis::History });
    progress.or_else(stated).or_else(past).map(|e| Eta { at: round(e.at, now), ..e })
}

/// To the minute within the hour, to five minutes beyond it.
pub fn round(at: f64, now: f64) -> f64 {
    let step = if at - now <= 3600.0 { 60.0 } else { 300.0 };
    (at / step).round() * step
}

/// A TrainingLab run's end from its own clock: steps done over the time since it started, while it is live.
pub fn train_end(t: &super::train::Train) -> Option<f64> {
    if t.status != Some(super::train::Status::Live) { return None }
    let (step, total) = (t.step? as f64, t.total? as f64);
    let ran = t.last_t - t.started;
    if total <= 0.0 || step <= 0.0 || step >= total || ran < MIN_TRAIN_S || step / total < MIN_SHARE { return None }
    Some(t.last_t + (total - step) * ran / step)
}

/// The end from progress readings `(at, share)`, oldest first, of one count (a share that went down started a new
/// count; only the readings since count): the rate from the first to the last reading, from the last reading on.
pub fn rate_end(seen: &[(f64, f64)]) -> Option<f64> {
    let from = seen.windows(2).rposition(|w| w[1].1 < w[0].1).map_or(0, |i| i + 1);
    let run = &seen[from..];
    let (&(t0, f0), &(t1, f1)) = (run.first()?, run.last()?);
    if t1 - t0 < MIN_SPAN_S || f1 - f0 < MIN_SHARE || f1 >= 1.0 { return None }
    Some(t1 + (1.0 - f1) * (t1 - t0) / (f1 - f0))
}

/// Words that name what is counted: "step 2,711 of 4,066", "3/8 shards".
const COUNTED: [&str; 40] = ["step", "steps", "shard", "shards", "batch", "batches", "chunk", "chunks", "item", "items",
    "file", "files", "page", "pages", "epoch", "epochs", "row", "rows", "job", "jobs", "sample", "samples", "clip", "clips",
    "offer", "offers", "ad", "ads", "record", "records", "frame", "frames", "task", "tasks", "model", "models", "video",
    "videos", "source", "sources"];

fn number(w: &str) -> Option<f64> {
    let t = w.trim_matches(|c: char| !c.is_ascii_digit() && c != '.');
    if t.is_empty() || !t.chars().next()?.is_ascii_digit() { return None }
    // Thousands separators ("2,711", "4_066") are part of the number; a decimal point too.
    let clean: String = w.chars().filter(|c| c.is_ascii_digit() || *c == '.').collect();
    let clean = clean.trim_matches('.');
    if w.chars().any(|c| c.is_ascii_alphabetic()) { return None }
    clean.parse().ok()
}

fn word(w: &str) -> String { w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase() }

/// A count the agent gave of something countable ("step 2,711 of 4,066", "shard 3 of 8 is running", "3/8 shards"):
/// (done, total), done short of total. Unlike the progress bar's own "N of M" (`stages::n_of_m`, at most 1000), a
/// named count may be large, since the word says what is counted.
pub fn counted(text: &str) -> Option<(f64, f64)> {
    let w: Vec<&str> = text.split_whitespace().collect();
    let named = |i: usize| i < w.len() && COUNTED.contains(&word(w[i]).as_str());
    for i in 0..w.len() {
        // "N of M" with the counted word before N or after M.
        if i + 2 < w.len() && word(w[i + 1]) == "of" && (i > 0 && named(i - 1) || named(i + 3)) {
            if let (Some(a), Some(b)) = (number(w[i]), number(w[i + 2])) {
                if b > 0.0 && a < b { return Some((a, b)) }
            }
        }
        // "N/M" with the counted word around it.
        if let Some((a, b)) = w[i].trim_matches(|c: char| !c.is_ascii_digit()).split_once('/') {
            if i > 0 && named(i - 1) || named(i + 1) {
                if let (Some(a), Some(b)) = (number(a), number(b)) {
                    if b > 0.0 && a < b { return Some((a, b)) }
                }
            }
        }
    }
    None
}

/// Words before a duration that make it an estimate of what is left or how long the work takes.
const CUES: [&str; 22] = ["about", "around", "roughly", "approximately", "approx", "eta", "another", "takes", "take",
    "need", "needs", "estimated", "expect", "expected", "should", "within", "under", "maybe", "~", "est", "probably", "in"];
/// Words after a duration that make it what is left.
const AFTER: [&str; 4] = ["left", "remaining", "more", "to"];
/// Words that make a duration past or recurring, never an estimate.
const PAST: [&str; 8] = ["took", "ago", "after", "spent", "elapsed", "every", "ran", "lasted"];

/// A unit word in seconds ("h", "hours", "min", "m").
fn unit(w: &str) -> Option<f64> {
    match w {
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(3600.0),
        "m" | "min" | "mins" | "minute" | "minutes" => Some(60.0),
        _ => None,
    }
}

/// A duration at word `i`: "5.5 hours", "~20 min", "2h", "1h30", "half an hour", "an hour", "90m". Returns its seconds
/// and how many words it took.
fn duration(w: &[String], i: usize) -> Option<(f64, usize)> {
    let t = w[i].trim_start_matches('~');
    if t == "half" && w.get(i + 1).is_some_and(|x| x == "an" || x == "a") && w.get(i + 2).is_some_and(|x| x == "hour") { return Some((1800.0, 3)) }
    if (t == "an" || t == "a" || t == "one") && w.get(i + 1).is_some_and(|x| x == "hour") { return Some((3600.0, 2)) }
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ',').collect();
    if digits.is_empty() { return None }
    let n: f64 = digits.replace(',', ".").trim_end_matches('.').parse().ok()?;
    let rest = &t[digits.len()..];
    if rest.is_empty() {
        let u = unit(w.get(i + 1)?.as_str())?;
        return Some((n * u, 2));
    }
    // Attached: "2h", "20min", "1h30", "1h30m".
    let letters: String = rest.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    let u = unit(&letters)?;
    let tail = &rest[letters.len()..];
    let extra = if u == 3600.0 && !tail.is_empty() {
        tail.trim_end_matches('m').parse::<f64>().ok().map_or(0.0, |m| m * 60.0)
    } else if tail.is_empty() { 0.0 } else { return None };
    Some((n * u + extra, 1))
}

/// A clock time at word `i` ("15:40", "15:40.", "3:05pm" is not used: Toby's clock is 24-hour): (hour, minute).
fn clock(w: &str) -> Option<(u32, u32)> {
    let t = w.trim_start_matches('~').trim_end_matches(|c: char| !c.is_ascii_digit());
    let (h, m) = t.split_once(':')?;
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60 && t.len() <= 5).then_some((h, m))
}

/// Words before a clock time that make it the work's end.
const CLOCK_CUES: [&str; 9] = ["by", "around", "eta", "until", "at", "about", "~", "before", "till"];
/// Words that make a nearby clock time the end of the work, not just a time mentioned.
const END_WORDS: [&str; 11] = ["done", "finish", "finishes", "finished", "ready", "complete", "completes", "end", "ends", "eta", "back"];

/// The end the agent's own words in `text` (said at `at`, epoch seconds) give: the first estimate of a duration
/// ("about 5.5 hours", "~20 min left", "another 40 minutes", "should take 2h") counted from `at`, or a clock time it
/// names as the end ("done by 15:40", "should finish around 15:40", "ETA 15:40"), today or else tomorrow.
pub fn stated_end(text: &str, at: f64) -> Option<f64> {
    let w: Vec<String> = text.split_whitespace().map(|x| {
        let x = x.to_lowercase();
        // Keep ~ and the clock's colon; drop the sentence's punctuation.
        x.trim_matches(|c: char| !(c.is_alphanumeric() || c == '~' || c == ':' || c == '.' || c == ',')).trim_end_matches(['.', ',', ':']).to_owned()
    }).collect();
    for i in 0..w.len() {
        let before = &w[i.saturating_sub(4)..i];
        let past = before.iter().any(|b| PAST.contains(&b.as_str()));
        if let Some((secs, n)) = duration(&w, i) {
            let after = &w[(i + n).min(w.len())..(i + n + 2).min(w.len())];
            if past || after.iter().any(|a| PAST.contains(&a.as_str())) { continue }
            let cued = w[i].starts_with('~') || before.iter().any(|b| CUES.contains(&b.as_str())) || after.iter().any(|a| AFTER.contains(&a.as_str()));
            if cued && secs > 0.0 { return Some(at + secs) }
            continue;
        }
        if let Some((h, m)) = clock(&w[i]) {
            let near = &w[i.saturating_sub(5)..i];
            let cued = w[i].starts_with('~') || w[i.saturating_sub(1)..i].iter().any(|b| CLOCK_CUES.contains(&b.as_str()));
            if past || !cued || !near.iter().any(|b| END_WORDS.contains(&b.as_str()) || b == "should" || b == "will") { continue }
            let said = Local.timestamp_opt(at as i64, 0).single()?;
            let day = said.date_naive();
            let mut end = Local.from_local_datetime(&day.and_hms_opt(h, m, 0)?).earliest()?.timestamp() as f64;
            if end <= at { end += 24.0 * 3600.0 }
            return Some(end);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agents_own_estimates_are_read_and_past_or_recurring_times_are_not() {
        let at = 1_000_000.0;
        assert_eq!(stated_end("The full refresh takes about 5.5 hours; I'll report when it exits.", at), Some(at + 5.5 * 3600.0));
        assert_eq!(stated_end("Build running, ~20 min left.", at), Some(at + 1200.0));
        assert_eq!(stated_end("Another 40 minutes for the install.", at), Some(at + 2400.0));
        assert_eq!(stated_end("It should run for about 2 hours.", at), Some(at + 7200.0));
        assert_eq!(stated_end("It should take 2h.", at), Some(at + 7200.0));
        assert_eq!(stated_end("ETA 1h30.", at), Some(at + 5400.0));
        assert_eq!(stated_end("About half an hour more.", at), Some(at + 1800.0));
        assert_eq!(stated_end("Downloading 9 GB, roughly 25 minutes remaining", at), Some(at + 1500.0));
        for none in ["The build took 5 min.", "It started 20 minutes ago.", "Checking every 10 min.", "Ran for 2 hours then failed.",
            "I waited 3 minutes", "Version 5.5 is installed.", "Step 2 of 4.", "Done."] {
            assert_eq!(stated_end(none, at), None, "{none}");
        }
    }

    #[test]
    fn a_clock_time_named_as_the_end_counts_today_or_tomorrow() {
        let day = Local::now().date_naive();
        let t = |h, m| Local.from_local_datetime(&day.and_hms_opt(h, m, 0).unwrap()).earliest().unwrap().timestamp() as f64;
        assert_eq!(stated_end("It should finish around 15:40.", t(14, 30)), Some(t(15, 40)));
        assert_eq!(stated_end("Done by 01:10, then I merge.", t(23, 0)), Some(t(1, 10) + 86_400.0), "after midnight: tomorrow");
        assert_eq!(stated_end("ETA ~16:05", t(15, 0)), Some(t(16, 5)));
        assert_eq!(stated_end("Started at 14:02.", t(14, 30)), None, "a start is no end");
        assert_eq!(stated_end("The meeting is at 15:00.", t(14, 30)), None, "a time that is not the work's end");
    }

    #[test]
    fn named_counts_give_a_share_however_large() {
        assert_eq!(counted("Training: step 2,711 of 4,066, loss 0.41"), Some((2711.0, 4066.0)));
        assert_eq!(counted("Shard 3 of 8 is running"), Some((3.0, 8.0)));
        assert_eq!(counted("3/8 shards labelled"), Some((3.0, 8.0)));
        assert_eq!(counted("Scored 1200 of 5400 offers"), Some((1200.0, 5400.0)));
        assert_eq!(counted("13 of 13 helpers done"), None, "a full tally, and helpers are no unit of work here");
        assert_eq!(counted("2 of 2026 things"), None, "nothing named");
        assert_eq!(counted("files 8 of 8"), None, "done is no running share");
    }

    #[test]
    fn a_rate_needs_two_readings_far_enough_apart_and_restarts_with_a_new_count() {
        assert_eq!(rate_end(&[(0.0, 0.1)]), None);
        assert_eq!(rate_end(&[(0.0, 0.1), (60.0, 0.2)]), None, "too close together");
        // 0.1 → 0.3 in 200 s: 0.7 left at 0.001/s = 700 s after the last reading.
        let end = rate_end(&[(0.0, 0.1), (100.0, 0.2), (200.0, 0.3)]).unwrap();
        assert!((end - 900.0).abs() < 1e-6, "{end}");
        assert_eq!(rate_end(&[(0.0, 0.5), (300.0, 0.5)]), None, "no movement, no rate");
        // A new count (shard 2 starts at 0.05): only its readings count.
        assert_eq!(rate_end(&[(0.0, 0.2), (500.0, 0.9), (600.0, 0.05), (650.0, 0.1)]), None);
        let end = rate_end(&[(0.0, 0.2), (500.0, 0.9), (600.0, 0.05), (800.0, 0.25)]).unwrap();
        assert!((end - (800.0 + 0.75 / 0.001)).abs() < 1e-6, "{end}");
    }

    #[test]
    fn a_live_training_run_gives_its_own_end_and_a_paused_one_none() {
        let mut t = super::super::train::Train { status: Some(super::super::train::Status::Live), started: 1000.0, last_t: 1000.0 + 2711.0, step: Some(2711), total: Some(4066), ..Default::default() };
        let end = train_end(&t).unwrap();
        assert!((end - (1000.0 + 4066.0)).abs() < 1e-6, "one step a second: {end}");
        t.status = Some(super::super::train::Status::Paused);
        assert_eq!(train_end(&t), None);
        t.status = Some(super::super::train::Status::Live);
        t.last_t = 1060.0;
        assert_eq!(train_end(&t), None, "a minute in is too early to say");
    }

    #[test]
    fn the_estimate_takes_the_strongest_basis_and_never_a_passed_time() {
        let now = 10_000.0;
        let sig = |p: Option<f64>, s: Option<f64>| Signals { progress_eta: p, stated_eta: s, ..Default::default() };
        assert_eq!(estimate(Some(&sig(Some(now + 600.0), Some(now + 900.0))), Some(now + 1200.0), now), Some(Eta { at: round(now + 600.0, now), basis: Basis::Progress }));
        assert_eq!(estimate(Some(&sig(None, Some(now + 900.0))), Some(now + 1200.0), now).unwrap().basis, Basis::Stated);
        assert_eq!(estimate(Some(&sig(Some(now - 5.0), Some(now - 1.0))), Some(now + 1200.0), now).unwrap().basis, Basis::History, "outrun estimates give way");
        assert_eq!(estimate(Some(&sig(None, None)), None, now), None, "no basis, no estimate");
        assert_eq!(estimate(None, Some(now - 60.0), now), None);
        assert_eq!(estimate(None, Some(now + MAX_AHEAD_S + 60.0), now), None, "beyond a week is no plan");
        assert_eq!(round(3_620.0, 3_000.0), 3_600.0);
        assert_eq!(round(10_000.0, 0.0), 9_900.0);
    }
}
