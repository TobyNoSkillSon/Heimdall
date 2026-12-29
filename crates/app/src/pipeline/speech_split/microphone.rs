//! Side recognition can partition original words in the display only. Never
//! turn a separator hypothesis into text, an enrollment or a command.
use super::*;
use heimdall_night::correction::DETECT_MIC;

pub(super) struct Original {
    id: u64,
    words: Vec<Word>,
    label: String,
    generation: u64,
}

fn matches_word(original: &Word, candidate: &Word) -> bool {
    let clean = |s: &str| {
        s.trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase()
    };
    candidate.confidence >= 0.8
        && candidate.confidence.is_finite()
        && original.start_ns < original.end_ns
        && candidate.start_ns < candidate.end_ns
        && candidate.start_ns < original.end_ns
        && original.start_ns < candidate.end_ns
        && original.end_ns.min(candidate.end_ns) - original.start_ns.max(candidate.start_ns)
            >= (original.end_ns - original.start_ns)
                .max(candidate.end_ns - candidate.start_ns)
                .div_ceil(2)
        && !clean(&original.text).is_empty()
        && clean(&original.text) == clean(&candidate.text)
}

// A side token is evidence for at most one original. Ambiguous repeats
// and competing tracks cannot vote for a name.
fn partition(
    words: &[Word],
    tracks: [&[Word]; 2],
    names: [&str; 2],
    window: (u64, u64),
    prior: &str,
) -> Vec<Run> {
    let (lo, hi) = window;
    let mut votes = vec![Vec::new(); words.len()];
    let held: Vec<_> = words
        .iter()
        .enumerate()
        .filter(|(_, w)| w.start_ns < hi && w.end_ns > lo)
        .collect();
    for (slot, track) in tracks.iter().enumerate() {
        for q in *track {
            if q.start_ns < lo || q.end_ns > hi {
                continue;
            }
            let mut candidates = held.iter().filter(|(_, w)| matches_word(w, q));
            if let Some(&(i, _)) = candidates.next() {
                if candidates.next().is_none() {
                    votes[i].push(slot);
                }
            }
        }
    }
    let paired = names[0] != names[1]
        && [0, 1].iter().all(|slot| {
            votes
                .iter()
                .any(|v| v.as_slice() == std::slice::from_ref(slot))
        });
    let mut runs: Vec<Run> = vec![];
    for (w, v) in words.iter().zip(votes) {
        let name = if w.end_ns <= lo || w.start_ns >= hi {
            prior
        } else if paired && v.len() == 1 && w.start_ns >= lo && w.end_ns <= hi {
            names[v[0]]
        } else {
            mic_label::UNVERIFIED
        };
        if let Some(run) = runs.last_mut().filter(|r| r.speaker == name) {
            run.words.push(w.clone())
        } else {
            runs.push(Run {
                speaker: name.to_owned(),
                words: vec![w.clone()],
                track: None,
            });
        }
    }
    runs
}

impl Pipeline {
    pub(in crate::pipeline) fn probe_mic(
        &mut self,
        source: &str,
        id: u64,
        end: u64,
        words: &[Word],
        pcm: &[f32],
    ) -> Result<()> {
        if self.replay
            || self.live_worker.is_none()
            || !source.starts_with("mic:")
            || !self.primary_mic(source)
            || self.correction_yields_to_call()
            || words.len() < 2
            || pcm.len() < 8000
            || self.speech_split.reservations.len() >= MAX_RETAINED_JOBS
            || self.speech_split.reserved_bytes + JOB_BYTES > MAX_RETAINED_BYTES
        {
            return Ok(());
        }
        // Inspect the most word-dense held interval, not an arbitrary tail.
        let ring_start = end.saturating_sub(pcm.len() as u64 * 62500);
        let held: Vec<_> = words
            .iter()
            .filter(|w| w.start_ns >= ring_start && w.end_ns <= end)
            .cloned()
            .collect();
        let Some((lo, hi)) = mic_voice::spoken_window(&held) else {
            return Ok(());
        };
        let end = ring_start + (hi - ring_start) / 62500 * 62500;
        let lo = (lo - ring_start).div_ceil(62500) as usize;
        let Some(pcm) = pcm.get(lo..((end - ring_start) / 62500) as usize) else {
            return Ok(());
        };
        if !(8000..=96000).contains(&pcm.len()) {
            return Ok(());
        }
        let Some(start) = end.checked_sub(pcm.len() as u64 * 62500) else {
            return Ok(());
        };
        let Some(label) = self.labels.get(&id).and_then(|(l, _)| l.label.as_ref()) else {
            return Ok(());
        };
        let original = Original {
            generation: heimdall_archive::video::forget_generation(&archive::store_root(
                &self.session,
            )),
            id,
            words: words.to_vec(),
            label: label.speaker.clone(),
        };
        // A private, memory-only snapshot of the two relevant profiles.
        // Never load the call roster or append owner prints to its store.
        let mut store = speakers::identity::EnrollmentStore::default();
        store.heimdall = self.heimdall_voice.profiles.clone();
        for e in &self.heimdall_voice.user.anchors {
            store.enroll("User", e.clone())?;
        }
        for e in &self.heimdall_voice.user.embeddings {
            store.enroll("User", e.clone())?;
        }
        let device = self
            .sources
            .get(source)
            .map(|i| i.label.trim())
            .unwrap_or("");
        if let Some(dev) = self
            .heimdall_voice
            .user
            .devices
            .get(device)
            .filter(|d| !device.is_empty() && d.embeddings.len() >= heimdall_voice::USER_MIN_SAMPLES)
        {
            for e in &dev.embeddings {
                store.enroll("User", e.clone())?;
            }
        }
        let key = format!("mic-{id}-{end}");
        let input = Input {
            region: heimdall_night::dataset::Region {
                session: self
                    .session
                    .file_name()
                    .context("missing session")?
                    .to_string_lossy()
                    .into(),
                source: source.to_owned(),
                start_ns: start,
                end_ns: end,
                speakers: DETECT_MIC,
                utterance_ids: vec![id.to_string()],
                audio: vec![],
            },
            start_ns: start,
            samples: pcm.to_vec(),
            enrollments: store,
        };
        if self.speech_split.runtime.is_none() {
            self.speech_split.runtime = Some(crate::speech_split::Runtime::start(
                self.models.clone(),
                self.internal.0.clone(),
                self.session.clone(),
                self.data.join("night/calls"),
                self.tools.archive_floor.clone(),
            )?);
        }
        self.speech_split
            .runtime
            .as_ref()
            .unwrap()
            .submit(key.clone(), input, Instant::now())?;
        self.speech_split.outstanding += 1;
        self.speech_split.reserved_bytes += JOB_BYTES;
        self.speech_split
            .reservations
            .insert(key.clone(), JOB_BYTES);
        self.speech_split.originals.insert(key, original);
        Ok(())
    }

    pub(super) fn show_mic_partition(&self, key: &str, job: &Decoding) -> bool {
        self.render_mic_evidence(key, &job.input, Some(job))
    }

    pub(super) fn render_mic_evidence(
        &self,
        key: &str,
        input: &Input,
        result: Option<&Decoding>,
    ) -> bool {
        let Some(o) = self.speech_split.originals.get(key) else {
            return false;
        };
        let source = &input.region.source;
        if !self.primary_mic(source)
            || !self.voice_identity_on()
            || !self.print_identified()
            || self
                .source_cutoffs
                .get(source)
                .is_some_and(|t| *t > input.start_ns)
            || heimdall_archive::video::forget_generation(&archive::store_root(&self.session))
                != o.generation
        {
            return false;
        }
        let Some((line, None)) = self.labels.get(&o.id) else {
            return false;
        };
        let Some(label) = line.label.as_ref().filter(|l| l.speaker == o.label) else {
            return false;
        };
        let names = [0, 1].map(|i| {
            let Some(job) = result else {
                return mic_label::UNVERIFIED;
            };
            let v = &job.output.tracks[i].identity["Known"];
            match v["name"].as_str() {
                Some("User") if v["cosine"].as_f64().unwrap_or_default() >= 0.60 => "User",
                Some("Heimdall") => "Heimdall",
                _ if i == 0 => "Speaker 1",
                _ => "Speaker 2",
            }
        });
        let runs = partition(
            &o.words,
            [0, 1].map(|i| {
                result
                    .and_then(|job| job.words[i].as_deref())
                    .unwrap_or_default()
            }),
            names,
            (input.region.start_ns, input.region.end_ns),
            &o.label,
        );
        let mut lines: Vec<_> = runs
            .iter()
            .map(|r| ui::TranscriptLine {
                id: o.id,
                label: Some(ui::Label {
                    source: label.source.clone(),
                    speaker: r.speaker.clone(),
                }),
                segments: vec![ui::Segment::Words(r.text())],
                is_final: true,
            })
            .collect();
        if let Some(last) = lines.last_mut() {
            last.segments.extend(
                line.segments
                    .iter()
                    .filter(|s| matches!(s, ui::Segment::Note(_)))
                    .cloned(),
            );
        }
        self.ui(ui::UiUpdate::TranscriptRuns { id: o.id, lines });
        true
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn word(t: &str, n: u64) -> Word {
        Word {
            text: t.into(),
            start_ns: n,
            end_ns: n + 1,
            confidence: 1.,
        }
    }
    #[test]
    fn no_insertions_and_no_labels_from_competing_or_missing_tracks() {
        let a = word("First,", 1);
        let b = word("both", 2);
        let c = word("last", 3);
        let original = [a.clone(), b.clone(), c.clone()];
        let l = [word("first", 1), b.clone(), word("invented", 4)];
        let r = [b, c];
        let names = ["User", "Speaker 2"];
        let runs = partition(&original, [&l, &r], names, (0, 4), "User");
        assert_eq!(
            runs.iter().map(|r| r.speaker.as_str()).collect::<Vec<_>>(),
            ["User", mic_label::UNVERIFIED, "Speaker 2"]
        );
        assert_eq!(
            runs.iter()
                .flat_map(|r| r.words.iter().map(|w| w.text.as_str()))
                .collect::<Vec<_>>(),
            ["First,", "both", "last"]
        );
        for runs in [
            partition(&original, [&l, &[]], names, (0, 4), "User"),
            partition(&original, [&l, &r], ["User", "User"], (0, 4), "User"),
        ] {
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].speaker, mic_label::UNVERIFIED);
            assert_eq!(runs[0].words.len(), 3);
        }
        assert!(!matches_word(&a, &word("first", 7)));
        let mut long = word("first", 1);
        long.end_ns = 11;
        assert!(!matches_word(&long, &word("first", 10)));
    }

    #[test]
    fn failed_polish_overlap_preserves_sentence_edges() {
        let sentence: Vec<_> = (0..14).map(|i| word("tak", i)).collect();
        let runs = partition(
            &sentence,
            [&sentence[1..13], &[]],
            ["User", "Speaker 2"],
            (1, 13),
            "User",
        );
        assert_eq!(
            runs.iter()
                .map(|r| (r.speaker.as_str(), r.words.len()))
                .collect::<Vec<_>>(),
            [("User", 1), (mic_label::UNVERIFIED, 12), ("User", 1)]
        );
    }
    #[test]
    fn repeated_tokens_cannot_reuse_one_side_word() {
        let words = [
            word("Tak", 0),
            word("tak", 1),
            word("nie", 2),
            word("dalej", 3),
        ];
        let mut wide = word("TAK", 0);
        wide.end_ns = 2;
        let runs = partition(
            &words,
            [&[wide, word("dalej", 3)], &[word("nie", 2)]],
            ["User", "Speaker 2"],
            (0, 4),
            "User",
        );
        assert_eq!(runs[0].speaker, mic_label::UNVERIFIED);
        assert_eq!(runs[0].words.len(), 2);
        assert_eq!(runs[1].speaker, "Speaker 2");
        assert_eq!(runs[2].speaker, "User");
    }
}
