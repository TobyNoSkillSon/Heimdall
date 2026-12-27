//! Per-word attribution; separator text is evidence only.
mod replay;
mod microphone;
use super::*;
use heimdall_night::correction::{Input, Output};
pub(crate) use replay::run as replay;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Run {
    pub speaker: String,
    pub track: Option<TrackId>,
    pub words: Vec<Word>,
}
impl Run {
    pub fn text(&self) -> String {
        listen::Transcript::from_words(self.words.clone()).text
    }
}
#[derive(Default)]
pub(super) struct State {
    originals: HashMap<String,microphone::Original>,
    timelines: HashMap<(String, u64), Timeline>,
    finals: BTreeMap<u64, Final>,
    submitted: HashSet<String>,
    runtime: Option<crate::speech_split::Runtime>,
    inflight: HashMap<u64, (String, usize)>,
    decoded: HashMap<String, Decoding>,
    active: HashSet<(String, u64)>,
    outstanding: usize,
    pending: BTreeMap<String, Pending>,
    reserved_bytes: usize,
    reservations: HashMap<String, usize>,
    dirty: HashSet<u64>,
    names: BTreeMap<TrackId, String>,
    job_calls: HashMap<String, (String, u64)>,
    call_cpu: HashMap<(String, u64), f64>,
    call_asr_cpu: HashMap<(String, u64), f64>,
    /// The correction work's shape at the last tick it changed, and when (review 1202 #5: `correction_tick`).
    progress: Option<(Progress, Instant)>,
}
/// Outstanding, pending, decoded, in flight, decoded slots transcribed, submitted.
type Progress = (usize, usize, usize, usize, usize, usize);
#[derive(Default)]
struct Timeline {
    scanned: u64,
    segments: Vec<speakers::diar::SpeakerSegment>,
    finalized: Vec<speakers::diar::SpeakerSegment>,
}
struct Final {
    source: String,
    origin: u64,
    start: u64,
    end: u64,
    words: Vec<Word>,
    notes: Vec<String>,
    last: String,
    projected: Vec<Run>,
    revision: u64,
}
struct Decoding {
    input: Input,
    output: Output,
    words: [Option<Vec<Word>>; 2],
    admitted: Instant,
}

/// Only a strict majority of exclusive time can own a word. Any simultaneous
/// speech makes that portion unowned; ties, zero-duration and missing data stay Unknown.
pub(super) fn owner(
    segments: &[speakers::diar::SpeakerSegment],
    origin: u64,
    word: &Word,
) -> Option<i32> {
    if word.end_ns <= word.start_ns {
        return None;
    }
    let a = word.start_ns.saturating_sub(origin) as f64 / 1e9;
    let b = word.end_ns.saturating_sub(origin) as f64 / 1e9;
    let mut edges = vec![a, b];
    for s in segments {
        if s.end_time > a && s.start_time < b {
            edges.push(s.start_time.max(a));
            edges.push(s.end_time.min(b));
        }
    }
    edges.sort_by(f64::total_cmp);
    edges.dedup();
    let mut totals = HashMap::<i32, f64>::new();
    for span in edges.windows(2) {
        let mid = (span[0] + span[1]) / 2.;
        let active: BTreeSet<_> = segments
            .iter()
            .filter(|s| s.start_time <= mid && s.end_time > mid)
            .map(|s| s.speaker)
            .collect();
        if active.len() == 1 {
            *totals.entry(*active.first().unwrap()).or_default() += span[1] - span[0];
        }
    }
    // A restart clips the evidence, never the duration that needs a majority.
    let duration = (word.end_ns - word.start_ns) as f64 / 1e9;
    totals
        .into_iter()
        .find(|(_, seconds)| *seconds > duration / 2. + 1e-9)
        .map(|(track, _)| track)
}
struct WordRun {
    start: usize,
    end: usize,
    track: Option<i32>,
}

fn sentence_end(word: &Word) -> bool {
    word.text
        .trim_end_matches(|c: char| {
            c.is_whitespace() || matches!(c, '\"' | '\'' | '”' | '’' | ')' | ']')
        })
        .ends_with(['.', '?', '!', '…'])
}

/// Compare gaps at the two boundaries of a contiguous run. A sentence ending
/// immediately before it breaks an equal-distance tie in favour of the next run.
fn neighbour(
    words: &[Word],
    run: &WordRun,
    left: Option<&WordRun>,
    right: Option<&WordRun>,
) -> Option<usize> {
    let left=left.filter(|l| !sentence_end(&words[l.end-1]) &&
        words[run.start].start_ns.saturating_sub(words[l.end-1].end_ns)<300_000_000);
    let right=right.filter(|r| !sentence_end(&words[run.end-1]) &&
        words[r.start].start_ns.saturating_sub(words[run.end-1].end_ns)<300_000_000);
    match (left, right) {
        (Some(l), Some(r)) => {
            let before = words[run.start]
                .start_ns
                .saturating_sub(words[l.end - 1].end_ns);
            let after = words[r.start]
                .start_ns
                .saturating_sub(words[run.end - 1].end_ns);
            Some(
                if after < before || (after == before && sentence_end(&words[l.end - 1])) {
                    r.start
                } else {
                    l.start
                },
            )
        }
        (Some(l), None) => Some(l.start),
        (None, Some(r)) => Some(r.start),
        (None, None) => None,
    }
}

fn grouped(owners: &[Option<i32>]) -> Vec<WordRun> {
    let mut runs: Vec<WordRun> = vec![];
    for (i, track) in owners.iter().enumerate() {
        if let Some(last) = runs.last_mut().filter(|r| r.track == *track) {
            last.end = i + 1;
        } else {
            runs.push(WordRun {
                start: i,
                end: i + 1,
                track: *track,
            });
        }
    }
    runs
}

/// Union of actual exclusive speech intersecting the original owned words.
/// Overlapping ASR timestamps and duplicate diarizer segments count only once.
#[cfg(test)]
fn exclusive_seconds(
    words: &[&Word],
    track: i32,
    origin: u64,
    segments: &[speakers::diar::SpeakerSegment],
) -> f64 {
    let mut edges: Vec<_> = words
        .iter()
        .flat_map(|w| {
            [
                w.start_ns.saturating_sub(origin) as f64 / 1e9,
                w.end_ns.saturating_sub(origin) as f64 / 1e9,
            ]
        })
        .collect();
    for segment in segments {
        edges.extend([segment.start_time, segment.end_time]);
    }
    edges.sort_by(f64::total_cmp);
    edges.dedup();
    edges
        .windows(2)
        .filter_map(|span| {
            let mid = (span[0] + span[1]) / 2.;
            let in_word = words.iter().any(|w| {
                w.start_ns.saturating_sub(origin) as f64 / 1e9 <= mid
                    && w.end_ns.saturating_sub(origin) as f64 / 1e9 > mid
            });
            let active: BTreeSet<_> = segments
                .iter()
                .filter(|s| s.start_time <= mid && s.end_time > mid)
                .map(|s| s.speaker)
                .collect();
            (in_word && active.len() == 1 && active.contains(&track)).then_some(span[1] - span[0])
        })
        .sum()
}

pub(super) fn word_runs(
    words: &[Word],
    source: &str,
    origin: u64,
    segments: &[speakers::diar::SpeakerSegment],
    names: &BTreeMap<TrackId, String>,
) -> Vec<Run> {
    attributed_runs(words,source,origin,segments,names,true)
}
fn attributed_runs(
    words: &[Word],
    source: &str,
    origin: u64,
    segments: &[speakers::diar::SpeakerSegment],
    names: &BTreeMap<TrackId, String>,
    display: bool,
) -> Vec<Run> {
    let owners: Vec<_> = words
        .iter()
        .map(|word| owner(segments, origin, word))
        .collect();
    let mut labels = owners.clone();
    let raw = grouped(&owners);
    // Bridge missing evidence for display only. A competing voice or a
    // session boundary must never be smoothed into a neighbour's name.
    for (i, run) in raw.iter().enumerate().filter(|(_, r)| display && r.track.is_none()) {
        if let Some(at) = neighbour(
            words,
            run,
            i.checked_sub(1).map(|i| &raw[i]),
            raw.get(i + 1),
        ) {
            let disputed = words[run.start..run.end].iter().any(|w| {
                w.start_ns < origin || segments.iter().any(|s| {
                    Some(s.speaker) != owners[at]
                        && origin_ns(origin, s.start_time) < w.end_ns
                        && origin_ns(origin, s.end_time) > w.start_ns
                })
            });
            if !disputed {
                labels[run.start..run.end].fill(owners[at]);
            }
        }
    }
    // Group for display only. Even a single owned word can be a complete reply.
    grouped(&labels)
        .iter()
        .map(|run| {
            let track = run.track.map(|speaker| TrackId {
                source: source.into(),
                session: origin,
                speaker,
            });
            let speaker = track
                .as_ref()
                .and_then(|t| names.get(t))
                // Anonymous track names ("Speaker 2", "Speaker ?") say nothing; a coded voice's label is its name.
                .filter(|name| !name.is_empty() && name.as_str() != "Speaker ?" && super::transcript_naming::unidentified_speaker(name).is_none())
                .cloned()
                .unwrap_or_else(|| "Unknown".into());
            Run {
                speaker,
                track,
                words: words[run.start..run.end].to_vec(),
            }
        })
        .collect()
}
pub(super) fn context_text(runs: &[Run]) -> (String, String) {
    if let [run] = runs {
        (run.speaker.clone(), run.text())
    } else {
        (
            "Call".into(),
            runs.iter()
                .map(|r| format!("{}: {}", r.speaker, r.text()))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }
}
fn origin_ns(origin: u64, seconds: f64) -> u64 {
    origin + (seconds * 1e9).round() as u64
}
fn stable_switch(
    segments: &[speakers::diar::SpeakerSegment],
    origin: u64,
    previous: u64,
    horizon: u64,
) -> Option<u64> {
    let mut ordered: Vec<_> = segments.iter().collect();
    ordered.sort_by(|a, b| a.start_time.total_cmp(&b.start_time));
    ordered.windows(2).find_map(|pair| {
        let (a, b) = (pair[0], pair[1]);
        let at = origin_ns(origin, a.end_time);
        if at <= previous || at > horizon || a.speaker == b.speaker || b.start_time < a.end_time
            || b.start_time - a.end_time > 0.3 || b.end_time - b.start_time < 0.4
        {
            return None;
        }
        // A shared end or start is ambiguous too, even if nobody spans the cut.
        // Require an exclusive outgoing edge and a clean incoming confirmation.
        if ordered.iter().any(|s| {
            (s.speaker != a.speaker && s.start_time < a.end_time && s.end_time >= a.end_time)
                || (s.speaker != b.speaker && s.start_time < b.start_time + 0.4 && s.end_time > b.start_time)
        }) {
            return None;
        }
        Some(at)
    })
}

/// A revised segment may move later, disappear, or be inserted before the
/// previous tail ends. Revisit words covered by either version of the suffix.
fn changed_from(
    old: &[speakers::diar::SpeakerSegment],
    new: &[speakers::diar::SpeakerSegment],
    origin: u64,
) -> Option<u64> {
    let common = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    old[common..].iter().chain(&new[common..]).map(|s| origin_ns(origin, s.start_time)).min()
}

/// Stable two-track regions. Pair changes and >=3-way spans split ownership;
/// right context is required before admission. No clock holes are filled.
fn overlaps(
    segments: &[speakers::diar::SpeakerSegment],
    origin: u64,
    until: u64,
) -> Vec<(u64, u64, Vec<i32>)> {
    let mut edges = vec![];
    for s in segments {
        if s.speaker < 0 || !s.start_time.is_finite() || !s.end_time.is_finite()
            || s.start_time < 0. || s.start_time >= s.end_time { return vec![]; }
        edges.push(origin.saturating_add((s.start_time * 1e9).round() as u64));
        edges.push(origin.saturating_add((s.end_time * 1e9).round() as u64));
    }
    edges.sort();
    edges.dedup();
    let mut out: Vec<(u64, u64, Vec<i32>)> = vec![];
    for span in edges.windows(2) {
        let finish = span[1].min(until);
        if span[0] >= finish {
            continue;
        }
        let mid = (span[0] - origin) as f64 / 1e9 + (finish - span[0]) as f64 / 2e9;
        let active: Vec<_> = segments
            .iter()
            .filter(|s| s.start_time <= mid && s.end_time > mid)
            .map(|s| s.speaker)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if active.len() != 2 {
            continue;
        }
        if let Some(last) = out.last_mut().filter(|r| r.1 == span[0] && r.2 == active) {
            last.1 = finish;
        } else {
            out.push((span[0], finish, active));
        }
    }
    out
}
// At most two CPU/ASR jobs may retain PCM anywhere in the parent/worker lanes.
const MAX_RETAINED_JOBS: usize = 2;
/// Review 1202 #5: the separation helper (about 1.3 GB with its models kept loaded) is unloaded when its work has not
/// moved for this long, whatever is still waiting.
const CORRECTION_IDLE: std::time::Duration = std::time::Duration::from_secs(120);
const JOB_BYTES: usize = 3 * 128000 * std::mem::size_of::<f32>();
const MAX_RETAINED_BYTES: usize = 4 * 1024 * 1024;
#[derive(Clone)]
struct Pending {
    source: String,
    origin: u64,
    start: u64,
    end: u64,
}
fn normalized(word: &str) -> String {
    word.trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}
fn evidence_tracks(
    words: &[Option<Vec<Word>>; 2],
    output: &Output,
    a: u64,
    b: u64,
    originals: &[Word],
) -> Vec<serde_json::Value> {
    let owned: Vec<Vec<Word>> = words
        .iter()
        .map(|words| {
            words
                .as_deref()
                .unwrap_or_default()
                .iter()
                .filter(|w| {
                    let mid = w.start_ns + w.end_ns.saturating_sub(w.start_ns) / 2;
                    mid >= a && mid < b
                })
                .cloned()
                .collect()
        })
        .collect();
    owned.iter().enumerate().map(|(slot, words)| {
        let mean = if words.is_empty() { 0. } else { words.iter().map(|w|w.confidence as f64).sum::<f64>() / words.len() as f64 };
        let tokens: Vec<_> = words.iter().flat_map(|w| w.text.split_whitespace()).map(normalized).filter(|w| !w.is_empty()).collect();
        let mut reasons = vec![];
        if words.len() < 2 { reasons.push("fewer_than_two_owned_words"); }
        if mean < 0.85 || !mean.is_finite() { reasons.push("mean_confidence_below_0.85"); }
        if words.iter().any(|w| !w.confidence.is_finite() || w.confidence < 0.5) { reasons.push("word_confidence_below_0.5"); }
        if tokens.windows(2).any(|p|p[0]==p[1]) { reasons.push("identical_word_repetition"); }
        let other: Vec<_> = owned[1-slot].iter().flat_map(|w|w.text.split_whitespace()).map(normalized).filter(|w|!w.is_empty()).collect();
        if !tokens.is_empty() && tokens == other { reasons.push("duplicate_recovered_track"); }
        let original_owned: Vec<_> = originals.iter().filter(|w| { let mid=w.start_ns+w.end_ns.saturating_sub(w.start_ns)/2; mid>=a&&mid<b }).cloned().collect();
        let original_text=listen::Transcript::from_words(original_owned.clone()).text;
        let candidate_text=listen::Transcript::from_words(words.clone()).text;
        let edit_distance=heimdall_night::metrics::wer(&original_text,&candidate_text);
        let mut proposed_final: Vec<_> = originals.iter().filter(|w| { let mid=w.start_ns+w.end_ns.saturating_sub(w.start_ns)/2; mid<a||mid>=b }).cloned().collect();
        proposed_final.extend(words.clone());proposed_final.sort_by_key(|w|w.start_ns);
        serde_json::json!({"candidate_edit":{"start_ns":a,"end_ns":b,"original_owned_words":original_owned,"word_edits":edit_distance.errors,"proposed_final":listen::Transcript::from_words(proposed_final),"applied":false},"slot":slot,"owned_words":words,"owned_text":listen::Transcript::from_words(words.clone()).text,"identity":output.tracks[slot].identity,"mean_confidence":mean,"would_publish":reasons.is_empty(),"reasons":reasons,"gate":"diagnostic_v1_unvalidated","original_context_words":originals,"identity_is_not_text_quality":true,"speech_support":"not_measured; output_RMS_normalized","published":false})
    }).collect()
}
// Process IDs encode PID, birth and generation. Helpers inherit the owner's
// bundle, just as in context_policy::is_call.
pub(super) fn discord_audio(info: &capture::SourceInfo) -> bool {
    let capture::SourceKind::Process { owner, bundle_id, .. } = &info.kind else {
        return false;
    };
    matches!(
        owner.as_ref().and_then(|o| o.bundle_id.as_deref()).or(bundle_id.as_deref()),
        Some("com.hnc.Discord" | "com.hnc.DiscordPTB" | "com.hnc.DiscordCanary")
    )
}

/// Evidence can release a final without identifying one owner for the entire turn.
pub(super) enum Handoff {
    Pending,
    Neutral { named: bool },
    Owned(TrackId),
}

fn handoff(runs: &[Run]) -> Handoff {
    match runs {
        [Run { track: Some(track), .. }] => Handoff::Owned(track.clone()),
        // One named participant makes the call live without owning the whole quote.
        _ => Handoff::Neutral {
            named: runs.iter().any(|run| {
                run.track.is_some() && run.speaker != "Unknown" && !run.speaker.starts_with("Speaker ")
                    && !run.text().trim().is_empty()
            }),
        },
    }
}

fn owned_quotes(runs: &[Run]) -> impl Iterator<Item = (TrackId, String)> + '_ {
    runs.iter().filter_map(|run| Some((run.track.clone()?, run.text())))
}

impl Pipeline {
    pub(super) fn call_final(
        &mut self,
        id: u64,
        source: &str,
        start: u64,
        end: u64,
        words: &[Word],
        notes: &[String],
    ) {
        if let Some(d) = self.discord.get(source) {
            self.speech_split.finals.insert(
                id,
                Final {
                    source: source.into(),
                    origin: d.origin,
                    start,
                    end,
                    words: words.to_vec(),
                    notes: notes.to_vec(),
                    last: String::new(),
                    projected: vec![],
                    revision: 0,
                },
            );
            self.speech_split.dirty.insert(id);
            while self.speech_split.finals.len() > 2048 {
                self.speech_split.finals.pop_first();
            }
        }
    }
    pub(super) fn stable_speech(
        &mut self,
        source: &str,
        origin: u64,
        until: u64,
        segments: Vec<speakers::diar::SpeakerSegment>,
        finalized: bool,
    ) -> Result<()> {
        let key = (source.to_owned(), origin);
        let timeline = self.speech_split.timelines.entry(key.clone()).or_default();
        let old = if finalized { &[][..] } else { timeline.segments.as_slice() };
        if let Some(changed) = changed_from(old, &segments, origin) {
            for (id, f) in &self.speech_split.finals {
                if f.source == source && f.origin == origin && f.end >= changed {
                    self.speech_split.dirty.insert(*id);
                }
            }
        }
        let scanned = timeline.scanned;
        if finalized {
            timeline.finalized.extend(segments);
        } else {
            timeline.segments = segments;
        }
        timeline.scanned = timeline.scanned.max(until.saturating_sub(1_000_000_000));
        let mut all = timeline.finalized.clone();
        all.extend(timeline.segments.clone());
        let scan_start = scanned.saturating_sub(8_000_000_000);
        all.retain(|segment| origin_ns(origin, segment.end_time) >= scan_start);
        // The stable horizon passes a speaker change only once. Never cut
        // inside overlapping speech or an old call after reconnect.
        if self.discord.get(source).is_some_and(|d| d.origin==origin) {
            if let Some(worker)=&self.live_worker {
                let mut previous = scanned;
                while let Some(cut) = stable_switch(&all, origin, previous, timeline.scanned) {
                    worker.commit_before(source, cut);
                    previous = cut;
                }
            }
        }
        self.speech_split.active.insert(key);
        for (mut a, end, pair) in overlaps(&all, origin, until) {
            while a < end {
                let b = (a + 6_000_000_000).min(end);
                if b.saturating_add(1_000_000_000) > until {
                    break;
                }
                if b <= scanned {
                    a = b;
                    continue;
                }
                let identity = format!("{source}:{origin}:{a}:{b}:{pair:?}");
                if !self.speech_split.submitted.contains(&identity)
                    && !self.speech_split.pending.contains_key(&identity)
                {
                    let pending = Pending {
                        source: source.into(),
                        origin,
                        start: a,
                        end: b,
                    };
                    // Metadata only: waveform retention starts after reserving a bounded slot.
                    self.index.evidence.event("speech_split_pending",source,&[],a,serde_json::json!({"job":identity,"owned_start_ns":a,"owned_end_ns":b,"call_origin_ns":origin}))?;
                    self.speech_split.pending.insert(identity, pending);
                }
                a = b;
            }
        }
        self.correction_admit()?;
        self.project_call(source)
    }
    fn release_correction(&mut self, key: &str) {
        if let Some(bytes) = self.speech_split.reservations.remove(key) {
            self.speech_split.reserved_bytes =
                self.speech_split.reserved_bytes.saturating_sub(bytes);
        }
        self.speech_split.originals.remove(key);
        self.speech_split.job_calls.remove(key);
    }
    /// Bug note 2026-11-08T11-30-09: the helper ran at 127% CPU during Toby's Discord call and the call's audio
    /// glitched. While any call is live (its speaker tracking has not gone quiet or closed), no separation starts and
    /// no separated track goes to side ASR; a job already running finishes at background priority. Pending regions
    /// keep their metadata and run on the 2-second ticks once the call ends. Separator words never publish, so
    /// nothing on screen waits for it.
    pub(super) fn correction_yields_to_call(&self) -> bool {
        !self.speech_split.active.is_empty()
    }
    fn correction_admit(&mut self) -> Result<()> {
        if self.correction_yields_to_call() {
            return Ok(());
        }
        // Reserve input + both maximum-sized outputs, including work inside the
        // event channel, before asking the CPU helper for anything.
        while self.speech_split.reservations.len() < MAX_RETAINED_JOBS
            && self.speech_split.reserved_bytes + JOB_BYTES <= MAX_RETAINED_BYTES
        {
            let Some((identity, pending)) = self.speech_split.pending.first_key_value() else {
                break;
            };
            let identity = identity.clone();
            let pending = pending.clone();
            if self.speech_split.runtime.is_none() {
                self.speech_split.runtime = Some(crate::speech_split::Runtime::start(
                    self.models.clone(),
                    self.internal.0.clone(),
                    self.session.clone(),
                    self.data.join("night/calls"),
                    self.tools.archive_floor.clone(),
                )?);
            }
            let input = Input {
                region: heimdall_night::dataset::Region {
                    session: self.session.file_name().unwrap().to_string_lossy().into(),
                    source: pending.source.clone(),
                    start_ns: pending.start,
                    end_ns: pending.end,
                    speakers: 2,
                    utterance_ids: vec![],
                    audio: vec![],
                },
                start_ns: pending.start.saturating_sub(1_000_000_000),
                samples: vec![],
                enrollments: self.load_store()?,
            };
            let result = self.speech_split.runtime.as_ref().unwrap().submit(
                identity.clone(),
                input,
                Instant::now(),
            );
            self.index.evidence.event("speech_split_admission",&pending.source,&[],pending.start,serde_json::json!({"job":identity,"admitted":result.is_ok(),"policy":"after_call; battery/input/speech allowed","reason":result.as_ref().err().map(|e|e.to_string())}))?;
            if result.is_err() {
                break;
            } // remains pending; next tick retries even after expiry
            self.speech_split.submitted.insert(identity.clone());
            self.speech_split.pending.remove(&identity);
            self.speech_split.outstanding += 1;
            self.speech_split.reserved_bytes += JOB_BYTES;
            self.speech_split
                .reservations
                .insert(identity.clone(), JOB_BYTES);
            self.speech_split
                .job_calls
                .insert(identity, (pending.source, pending.origin));
        }
        Ok(())
    }
    pub(crate) fn correction_ready(
        &mut self,
        key: String,
        mut input: Input,
        result: Result<Output, String>,
        admitted: Instant,
    ) -> Result<()> {
        self.speech_split.outstanding = self.speech_split.outstanding.saturating_sub(1);
        match result {
            Ok(output) => {
                if input.region.speakers == heimdall_night::correction::DETECT_MIC && output.tracks.is_empty() {
                    self.release_correction(&key);
                    return Ok(());
                }
                anyhow::ensure!(
                    output.tracks.len() == 2
                        && output.tracks.iter().all(|t| t.samples.len() <= 128000),
                    "invalid correction output bounds"
                );
                let retained_pcm = self
                    .speech_split
                    .decoded
                    .values()
                    .map(|job| {
                        job.output
                            .tracks
                            .iter()
                            .map(|t| t.samples.len() * 4)
                            .sum::<usize>()
                    })
                    .sum::<usize>();
                anyhow::ensure!(
                    self.speech_split.decoded.len() < MAX_RETAINED_JOBS
                        && retained_pcm
                            + output
                                .tracks
                                .iter()
                                .map(|t| t.samples.len() * 4)
                                .sum::<usize>()
                            <= MAX_RETAINED_BYTES,
                    "correction retained PCM bound"
                );
                input.samples = vec![]; // mixture is already archived; do not retain another PCM copy
                if let Some(call) = self.speech_split.job_calls.get(&key).cloned() {
                    let total = self.speech_split.call_cpu.entry(call.clone()).or_default();
                    *total += output.cpu_seconds;
                    self.index.evidence.event("speech_split_call_cpu",&call.0,&[],input.region.end_ns,serde_json::json!({"call_origin_ns":call.1,"cpu_helper_seconds":*total,"includes_model_loading":true,"excludes_live_asr_cpu":true,"call_active":self.speech_split.active.contains(&call)}))?;
                }
                self.index.evidence.event("speech_split_progress",&input.region.source,&[],input.region.start_ns,serde_json::json!({"job":key,"stage":"separated","cpu_seconds":output.cpu_seconds,"service_seconds":output.total_seconds,"separator_seconds":output.separation_seconds,"separator":heimdall_night::separator::MODEL_ID,"identity_model":speakers::embedding::MODEL_ID,"identities":output.tracks.iter().map(|t|&t.identity).collect::<Vec<_>>()}))?;
                self.speech_split.decoded.insert(
                    key,
                    Decoding {
                        input,
                        output,
                        words: [None, None],
                        admitted,
                    },
                );
                self.correction_tick()?;
            }
            Err(error) => {
                if input.region.speakers == heimdall_night::correction::DETECT_MIC
                    && (error.contains(heimdall_night::correction::AMBIGUOUS_MIC)
                        || error.contains(heimdall_night::correction::FAILED_MIC_PAIR)) {
                    self.render_mic_evidence(&key, &input, None);
                }
                self.release_correction(&key);
                self.index.evidence.event(
                    "speech_split_failure",
                    &input.region.source,
                    &[],
                    input.region.start_ns,
                    serde_json::json!({"job":key,"stage":"cpu_helper","reason":error}),
                )?;
            }
        }
        Ok(())
    }
    pub(super) fn correction_transcript(
        &mut self,
        id: u64,
        result: Result<listen::Transcript, String>,
        decode_ms: f64,
        cpu_seconds: f64,
    ) -> Result<bool> {
        let Some((key, slot)) = self.speech_split.inflight.remove(&id) else {
            return Ok(false);
        };
        let Some(job) = self.speech_split.decoded.get_mut(&key) else {
            return Ok(true);
        };
        if let Some(call) = self.speech_split.job_calls.get(&key).cloned() {
            let asr = self
                .speech_split
                .call_asr_cpu
                .entry(call.clone())
                .or_default();
            *asr += cpu_seconds;
            self.index.evidence.event("speech_split_call_cpu",&call.0,&[],job.input.region.end_ns,serde_json::json!({"call_origin_ns":call.1,"cpu_helper_seconds":self.speech_split.call_cpu.get(&call).copied().unwrap_or(0.),"side_asr_process_cpu_delta_seconds":*asr,"asr_counter_includes_concurrent_host_work":true}))?;
        }
        match result {
            Ok(t) => {
                if !self.speech_split.originals.contains_key(&key) { self.index.evidence.event("speech_split_asr_output",&job.input.region.source,&[],job.input.start_ns,
                    serde_json::json!({"job":key,"slot":slot,"model":"moondream/parakeet-ultra","lane":"correction","window_transcript":t,"actionable":false}))?; }
                job.words[slot] = Some(t.words);
            }
            Err(error) => {
                let input = job.input.clone();
                // The helper already found two voices. A failed side decode
                // cannot restore the pooled owner attribution.
                if job.input.region.speakers == heimdall_night::correction::DETECT_MIC {
                    self.render_mic_evidence(&key, &input, None);
                }
                self.speech_split.decoded.remove(&key);
                self.release_correction(&key);
                self.index.evidence.event(
                    "speech_split_failure",
                    &input.region.source,
                    &[],
                    input.region.start_ns,
                    serde_json::json!({"job":key,"stage":"side_asr","reason":error}),
                )?;
                return Ok(true);
            }
        }
        self.index.evidence.event(
            "speech_split_progress",
            &job.input.region.source,
            &[],
            job.input.region.start_ns,
            serde_json::json!({"job":key,"stage":"asr","slot":slot,"decode_ms":decode_ms}),
        )?;
        if job.words.iter().all(Option::is_some) {
            let job = self.speech_split.decoded.remove(&key).unwrap();
            if job.input.region.speakers == heimdall_night::correction::DETECT_MIC {
                let shown = self.show_mic_partition(&key,&job);
                self.release_correction(&key);
                self.index.evidence.event("mic_split_completed",&job.input.region.source,&[],job.input.region.start_ns,
                    serde_json::json!({"job":key,"displayed":shown,"words":job.words.each_ref().map(|w|w.as_ref().map(Vec::len)),"actionable":false}))?;
                self.correction_tick()?;
                return Ok(true);
            }
            let a = job.input.region.start_ns;
            let b = job.input.region.end_ns;
            let originals: Vec<_> = self
                .speech_split
                .finals
                .values()
                .filter(|f| f.source == job.input.region.source && f.start < b && f.end > a)
                .flat_map(|f| f.words.iter().cloned())
                .collect();
            let tracks = evidence_tracks(&job.words, &job.output, a, b, &originals);
            self.index.evidence.event("speech_split_completed",&job.input.region.source,&[],a,serde_json::json!({"job":key,"owned_start_ns":a,"owned_end_ns":b,"tracks":tracks,"lag_from_admission_seconds":job.admitted.elapsed().as_secs_f64(),"lag_from_overlap_end_seconds":if self.replay {None}else{Some(capture::host_now_ns().saturating_sub(b) as f64/1e9)},"model_recovery":false,"published":false,"policy":"attribution_only; diagnostic_gate_v1_unvalidated"}))?;
            self.release_correction(&key);
        }
        self.correction_tick()?;
        Ok(true)
    }
    pub(super) fn correction_tick(&mut self) -> Result<()> {
        // The live call tick also runs while the diarizer is loading or
        // unavailable. Reapply to replacement workers and new capture slots.
        if let Some(worker) = &self.live_worker {
            for (id, info) in &self.sources {
                if discord_audio(info) {
                    worker.enable_partials(id);
                }
            }
        }
        self.correction_admit()?;
        let yields = self.correction_yields_to_call();
        if let Some(worker) = self.live_worker.as_ref().filter(|_| !yields) {
            for (key, job) in &self.speech_split.decoded {
                for slot in 0..2 {
                    if job.words[slot].is_some()
                        || self
                            .speech_split
                            .inflight
                            .values()
                            .any(|(k, s)| k == key && *s == slot)
                    {
                        continue;
                    }
                    let id = self.next_side_id;
                    self.next_side_id += 1;
                    if worker
                        .transcribe_correction(
                            id,
                            job.input.start_ns,
                            job.output.tracks[slot].samples.clone(),
                        )
                        .is_ok()
                    {
                        self.speech_split.inflight.insert(id, (key.clone(), slot));
                    }
                }
            }
        }
        // A live call leaves the helper nothing to do until it ends: unload it rather than hold its memory.
        // Review 1202 #5: since the helper keeps its models loaded (energy audit, 1 Dec), it is unloaded too whenever
        // no job can move: no live listening worker to transcribe the separated tracks (Listening off, or none
        // started), or nothing changed for `CORRECTION_IDLE`. Separated jobs stay parked (their reservations bound
        // them) and go to side ASR when a worker is back (`correction_worker_ended`).
        let can_decode = !yields && self.live_worker.as_ref().is_some_and(|w| !w.is_finished());
        let state = &self.speech_split;
        let shape: Progress = (
            state.outstanding,
            state.pending.len(),
            state.decoded.len(),
            state.inflight.len(),
            state.decoded.values().map(|j| j.words.iter().filter(|w| w.is_some()).count()).sum(),
            state.submitted.len(),
        );
        if state.progress.as_ref().is_none_or(|(was, _)| *was != shape) {
            self.speech_split.progress = Some((shape, Instant::now()));
        }
        let idle = self.speech_split.progress.as_ref().is_some_and(|(_, at)| at.elapsed() >= CORRECTION_IDLE);
        if self.speech_split.outstanding == 0
            && (yields
                || !can_decode
                || idle
                || (self.speech_split.pending.is_empty()
                    && self.speech_split.decoded.is_empty()
                    && self.speech_split.inflight.is_empty()))
        {
            if let Some(runtime) = &self.speech_split.runtime {
                runtime.unload();
            }
        }
        Ok(())
    }
    pub(super) fn correction_worker_ended(&mut self) {
        // A replacement listen worker has no knowledge of requests held by the
        // old one. Retain decoded PCM and let the new owner's lane resubmit it.
        self.speech_split.inflight.clear();
    }
    pub(super) fn correction_end(&mut self, source: &str, origin: u64) {
        let _ = origin;
        self.speech_split.active.retain(|(s, _)| s != source);
    }
    pub(super) fn update_call_attribution(
        &mut self,
        source: &str,
        origin: u64,
        segments: Vec<speakers::diar::SpeakerSegment>,
    ) {
        let timeline = self
            .speech_split
            .timelines
            .entry((source.into(), origin))
            .or_default();
        if timeline.segments.len() == segments.len()
            && timeline.segments.iter().zip(&segments).all(|(a, b)| {
                a.speaker == b.speaker && a.start_time == b.start_time && a.end_time == b.end_time
            })
        {
            return;
        }
        timeline.segments = segments;
        self.invalidate_call_labels(source);
    }
    pub(super) fn call_final_ids(&self) -> HashSet<u64> {
        self.speech_split.finals.keys().copied().collect()
    }
    pub(super) fn remember_call_name(&mut self, track: &TrackId, name: &str) {
        self.speech_split.names.insert(track.clone(), name.into());
    }
    pub(super) fn rename_recovered(&mut self, old: &str, new: &str) -> Result<()> {
        for name in self.speech_split.names.values_mut() {
            if name == old {
                *name = new.into();
            }
        }
        self.speech_split
            .dirty
            .extend(self.speech_split.finals.keys());
        let sources: HashSet<_> = self
            .speech_split
            .finals
            .values()
            .map(|f| f.source.clone())
            .collect();
        for source in sources {
            self.project_call(&source)?;
        }
        Ok(())
    }
    pub(super) fn invalidate_call_labels(&mut self, source: &str) {
        for (id, f) in &self.speech_split.finals {
            if f.source == source {
                self.speech_split.dirty.insert(*id);
            }
        }
    }
    /// Never pass a different speaker's words or an ambiguous greeting to
    /// the naming actor. Use the current segment only, never the whole prefix.
    pub(super) fn observe_owned(&self,source:&str,words:&[Word])->Result<()> {
        let Some(d)=self.discord.get(source) else {return Ok(())};
        let runs = self.attributed_call(words, source, d.origin, false);
        for (track, quote) in owned_quotes(&runs) {
            d.actor.send(crate::speakers_runtime::Work::Observe(track, quote))?;
        }
        Ok(())
    }
    pub(super) fn call_final_runs(
        &self,
        id: &str,
        words: &[Word],
        source: &str,
    ) -> Option<Vec<Run>> {
        // A delayed final may belong to the previous call, even if this source
        // already has a new diarizer origin.
        let origin = id
            .rsplit(':')
            .next()
            .and_then(|id| id.parse::<u64>().ok())
            .and_then(|id| self.speech_split.finals.get(&id))
            .filter(|f| f.source == source)
            .map(|f| f.origin)
            .or_else(|| self.discord.get(source).map(|d| d.origin))?;
        Some(self.attributed_call(words, source, origin, false))
    }
    pub(super) fn call_word_runs(&self, words: &[Word], source: &str, origin: u64) -> Vec<Run> {
        self.attributed_call(words,source,origin,true)
    }
    fn attributed_call(&self, words: &[Word], source: &str, origin: u64, display:bool) -> Vec<Run> {
        let mut names = self.speech_split.names.clone();
        names.extend(self.speaker_names.clone());
        let segments = self.call_segments(words, source, origin);
        attributed_runs(words, source, origin, &segments, &names, display)
    }
    pub(super) fn discord_handoff(&self, source: &str, words: &[Word], pending: Option<u64>) -> Result<Handoff> {
        let Some(d) = self.discord.get(source) else { return Ok(Handoff::Pending) };
        let saved = pending.and_then(|id| self.speech_split.finals.get(&id)).filter(|f| f.source == source);
        let origin = saved.map_or(d.origin, |f| f.origin);
        let words = saved.map_or(words, |f| f.words.as_slice());
        if words.is_empty() { return Ok(Handoff::Pending); }
        let segments = self.call_segments(words, source, origin);
        if segments.is_empty() { return Ok(Handoff::Pending); }
        let runs = attributed_runs(words, source, origin, &segments, &self.speaker_names, false);
        // Current segments already go through observe_owned. Late evidence is
        // new, but the actor keys quotes by number alone across restarts.
        if pending.is_some() && !d.closed && origin == d.origin {
            for (track, quote) in owned_quotes(&runs) {
                d.actor.send(crate::speakers_runtime::Work::Observe(track, quote))?;
            }
        }
        Ok(handoff(&runs))
    }
    fn call_segments(&self, words: &[Word], source: &str, origin: u64) -> Vec<speakers::diar::SpeakerSegment> {
        let mut segments =
            if let Some(timeline) = self.speech_split.timelines.get(&(source.into(), origin)) {
                let mut segments = timeline.finalized.clone();
                segments.extend(timeline.segments.clone());
                segments
            } else {
                self.discord
                    .get(source)
                    .filter(|d| d.origin == origin)
                    .map(|d| d.segments.clone())
                    .unwrap_or_default()
            };
        if let (Some(start), Some(end)) = (
            words.iter().map(|w| w.start_ns).min(),
            words.iter().map(|w| w.end_ns).max(),
        ) {
            segments.retain(|s| {
                origin_ns(origin, s.end_time) > start && origin_ns(origin, s.start_time) < end
            });
        }
        segments
    }
    pub(super) fn project_call(&mut self, source: &str) -> Result<()> {
        let ids: Vec<_> = self
            .speech_split
            .finals
            .iter()
            .filter(|(_, f)| f.source == source)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            let final_ = &self.speech_split.finals[&id];
            if !final_.last.is_empty() && !self.speech_split.dirty.contains(&id) {
                let (speaker, text) = context_text(&final_.projected);
                let observation_id = format!(
                    "{}:{id}",
                    self.session.file_name().unwrap().to_string_lossy()
                );
                let mut context = self.tools.send_context.lock().unwrap();
                if context.revise_observation(&observation_id, &speaker, &text, final_.revision) {
                    self.tools.persist_send_context(&context)?;
                }
                continue;
            }
            if !self
                .speech_split
                .timelines
                .contains_key(&(source.into(), final_.origin)) {
                continue;
            }
            let runs = self.call_word_runs(&final_.words, source, final_.origin);
            let serialized = serde_json::to_string(&runs)?;
            self.speech_split.dirty.remove(&id);
            if serialized == final_.last {
                let (speaker, text) = context_text(&runs);
                let observation_id = format!(
                    "{}:{id}",
                    self.session.file_name().unwrap().to_string_lossy()
                );
                let mut context = self.tools.send_context.lock().unwrap();
                if context.revise_observation(&observation_id, &speaker, &text, final_.revision) {
                    self.tools.persist_send_context(&context)?;
                }
                continue;
            }
            let observation_id = format!(
                "{}:{id}",
                self.session.file_name().unwrap().to_string_lossy()
            );
            let revision = final_.revision + 1;
            // Night 8 Nov log sweep, finding 4: a final revised before was found archived then, so its next revision
            // (a rename re-projects every final of every call) never waits on the live loop for its commit.
            let revise = if final_.revision > 0 { crate::index::Index::revise_projected_transcript } else { crate::index::Index::revise_transcript };
            if !revise(
                &self.index,
                &observation_id,
                source,
                revision,
                &final_.words,
                &runs,
                false,
            )? {
                continue;
            }
            let label = self
                .sources
                .get(source)
                .map_or_else(|| display_name_from_id(source), display_name);
            let mut lines: Vec<_> = runs
                .iter()
                .map(|r| ui::TranscriptLine {
                    id,
                    label: Some(ui::Label {
                        source: label.clone(),
                        speaker: r.speaker.clone(),
                    }),
                    segments: vec![ui::Segment::Words(r.text())],
                    is_final: true,
                })
                .collect();
            if let Some(line) = lines.last_mut() {
                line.segments.extend(
                    final_
                        .notes
                        .iter()
                        .map(|s| ui::Segment::Note(s.trim_matches(['[', ']']).into())),
                );
            }
            self.ui(ui::UiUpdate::TranscriptRuns { id, lines });
            let (speaker, text) = context_text(&runs);
            let mut context = self.tools.send_context.lock().unwrap();
            context.revise_observation(&observation_id, &speaker, &text, revision);
            self.tools.persist_send_context(&context)?;
            drop(context);
            let final_ = self.speech_split.finals.get_mut(&id).unwrap();
            final_.last = serialized;
            final_.projected = runs;
            final_.revision = revision;
        }
        Ok(())
    }
}

#[cfg(test)]
mod switch_tests {
    use super::*;
    use speakers::diar::SpeakerSegment;

    fn segment(speaker: i32, start_time: f64, end_time: f64) -> SpeakerSegment {
        SpeakerSegment { speaker, start_time, end_time }
    }

    #[test]
    fn rapid_discord_turns_in_one_snapshot_are_ordered_and_exclusive() {
        let segments = [segment(1, 1., 1.5), segment(1, 0., 0.5), segment(2, 0.5, 1.)];
        let origin = 9_000_000_000;
        let horizon = origin + 1_000_000_000;
        let first = stable_switch(&segments, origin, origin, horizon).unwrap();
        assert_eq!(first, origin + 500_000_000);
        assert_eq!(stable_switch(&segments, origin, first, horizon), Some(horizon));
        assert_eq!(stable_switch(&segments, origin, horizon, horizon), None);
    }

    #[test]
    fn discord_overlap_at_either_edge_blocks_a_switch() {
        for other in [segment(3, 0.5, 1.), segment(3, 1., 1.5), segment(3, 1.1, 1.3)] {
            let segments = [segment(1, 0., 1.), segment(2, 1., 2.), other];
            assert_eq!(stable_switch(&segments, 0, 0, 1_000_000_000), None);
            let word = Word {
                text: "yes".into(), start_ns: (other.start_time * 1e9) as u64,
                end_ns: (other.end_time * 1e9) as u64, confidence: 1.,
            };
            assert_eq!(owner(&segments, 0, &word), None);
        }
    }

    #[test]
    fn discord_overlap_revisions_revisit_old_and_new_word_times() {
        let base = segment(1, 0., 4.);
        let early = [base, segment(2, 1., 3.)];
        let late = [base, segment(2, 2., 3.)];
        for (old, new) in [(&early[..], &late[..]), (&early[..], &early[..1]), (&early[..1], &early[..])] {
            assert_eq!(changed_from(old, new, 7), Some(1_000_000_007));
        }
        assert_eq!(changed_from(&early, &early, 7), None);
    }
}

#[cfg(test)]
#[path = "speech_split_tests/tests.rs"]
mod tests;

#[cfg(test)]
mod discord_handoff_tests {
    use super::*;
    use super::super::plumbing_tests::{rig, timed};
    use speakers::diar::SpeakerSegment;

    fn segment(speaker: i32, start_time: f64, end_time: f64) -> SpeakerSegment {
        SpeakerSegment { speaker, start_time, end_time }
    }

    #[test]
    fn only_owned_words_become_quotes() {
        let words = timed("first disputed last", 0);
        let runs = |segments: &[SpeakerSegment]| {
            attributed_runs(&words, "call", 0, segments, &BTreeMap::new(), false)
        };
        let clean = runs(&[segment(1, 0., 1.)]);
        assert!(matches!(handoff(&clean), Handoff::Owned(t) if t.speaker == 1));
        for segments in [
            vec![segment(1, 0., 1.), segment(2, 0.3, 0.55)],
            vec![segment(1, 0., 0.425), segment(2, 0.425, 0.55), segment(1, 0.6, 1.)],
            vec![segment(1, 0., 0.25), segment(1, 0.6, 1.)],
        ] {
            let disputed = runs(&segments);
            assert!(matches!(handoff(&disputed), Handoff::Neutral { named: false }));
            let quotes: Vec<_> = owned_quotes(&disputed).map(|(t, q)| (t.speaker, q)).collect();
            assert_eq!(quotes, vec![(1, "first".to_owned()), (1, "last".to_owned())]);
        }
        let overlap = runs(&[segment(1, 0., 1.), segment(2, 0., 1.)]);
        assert!(matches!(handoff(&overlap), Handoff::Neutral { named: false }));
        assert_eq!(owned_quotes(&overlap).count(), 0);
    }

    #[test]
    fn mixed_or_overlapping_final_delivers_once_without_a_whole_line_owner() {
        for (late, overlap, first, last, live) in [
            (false, false, "Ada", "Bob", true),
            (true, false, "Ada", "Bob", true),
            (false, false, "Ada", "Unknown", true),
            (true, false, "Unknown", "Bob", true),
            (false, false, "Speaker 1", "Unknown", false),
            (true, false, "Unknown", "Speaker 2", false),
            (false, true, "Ada", "Bob", false),
            (true, true, "Ada", "Bob", false),
        ] {
            let (_temp, mut p, _) = rig(false);
            let source = p.sources.keys().find(|s| p.is_call(s)).unwrap().clone();
            let start = 2_000_000_000;
            p.audio.insert(source.clone(), AudioRing {
                start: 0, samples: vec![0.01; 16000 * 5].into(),
            });
            p.listen(ListenEvent::SpeechStart { source: source.clone(), host_time_ns: start }).unwrap();
            let origin = p.discord[&source].origin;
            let words = timed("first second third", start);
            let cut = (words[1].end_ns - origin) as f64 / 1e9;
            let segments = if overlap {
                vec![segment(1, 0., 4.), segment(2, 0., 4.)]
            } else {
                vec![segment(1, 0., cut), segment(2, cut, 4.)]
            };
            for (speaker, name) in [(1, first), (2, last)] {
                p.speaker_names.insert(TrackId { source: source.clone(), session: origin, speaker }, name.into());
            }
            if !late {
                p.discord.get_mut(&source).unwrap().segments = segments.clone();
            }
            p.listen(ListenEvent::TranscriptSegment {
                source: source.clone(), text: "first second".into(), words: words[..2].to_vec(),
                start_ns: start, end_ns: words[1].end_ns,
            }).unwrap();
            // An open voice alone can hold speech. Check the final after it closes.
            let end = words[2].end_ns;
            p.listen(ListenEvent::SpeechEnd { source: source.clone(), host_time_ns: end }).unwrap();
            assert!(!p.tools.speech_policy.in_conversation(end));
            let id = p.active[&source].id;
            p.hooks.send_choices.push_back(decide::send::Choice::Wait);
            p.listen(ListenEvent::FinalUtterance {
                source: source.clone(), text: "third".into(), words: words[2..].to_vec(),
                start_ns: words[2].start_ns, end_ns: words[2].end_ns,
                forced: false, end_of_turn_probability: 0.9,
            }).unwrap();
            assert_eq!(p.tools.speech_policy.in_conversation(end), !late && live);
            assert_eq!(p.awaiting_speaker.contains_key(&id), late);
            if late {
                p.relabel_discord(&source).unwrap();
                assert!(p.awaiting_speaker.contains_key(&id));
                assert!(!p.tools.speech_policy.in_conversation(end));
                p.discord.get_mut(&source).unwrap().segments = segments;
            }
            p.relabel_discord(&source).unwrap();
            assert_eq!(p.tools.speech_policy.in_conversation(end), live);
            p.relabel_discord(&source).unwrap();
            assert_eq!(p.tools.speech_policy.in_conversation(end), live);
            assert!(!p.awaiting_speaker.contains_key(&id));
            assert!(p.discord[&source].unlabelled.is_empty());
            assert!(p.labels[&id].1.is_none());
            assert!(matches!(&p.context.back().unwrap().role, decide::Role::Other(n) if n == "Unknown"));
            let records = p.index.evidence.records().unwrap();
            let delivered: Vec<_> = records.iter().filter(|r| r.kind == "agent_context_routing"
                && r.payload["given_to_agent"] == true).collect();
            assert_eq!(delivered.len(), 1);
            let observation = &delivered[0].payload["observation"];
            if overlap {
                assert_eq!(observation["speaker"], "Unknown");
                assert_eq!(observation["text"], "first second third");
            } else {
                assert_eq!(observation["speaker"], "Call");
                let label = |name| if name == "Speaker 1" || name == "Speaker 2" { "Unknown" } else { name };
                assert_eq!(observation["text"], format!("{}: first second\n{}: third", label(first), label(last)));
            }
        }
    }
}
