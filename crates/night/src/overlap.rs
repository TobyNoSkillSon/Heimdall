//! Evidence for a two-output separator. Never infer a pair from duplicate
//! revisions, a handoff, invalid timestamps or three simultaneous voices.
use speakers::diar::SpeakerSegment;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, PartialEq)]
pub enum Plan {
    Single,
    Turns([i32; 2]),
    Separate,
    Ambiguous,
}
/// Simultaneous support and exclusive support are unions, not sums of
/// possibly duplicated segments. A single native 80 ms frame at a turn
/// boundary is not enough to launch a two-source neural separation.
pub fn plan(segments: &[SpeakerSegment], duration: f64) -> Plan {
    if !duration.is_finite() || duration <= 0. {
        return Plan::Ambiguous;
    }
    let mut edges = Vec::new();
    for s in segments {
        if !s.start_time.is_finite()
            || !s.end_time.is_finite()
            || s.start_time < 0.
            || s.speaker < 0
            || s.start_time >= s.end_time
        {
            return Plan::Ambiguous;
        }
        if s.start_time < duration {
            edges.extend([s.start_time, s.end_time.min(duration)])
        }
    }
    edges.sort_by(f64::total_cmp);
    edges.dedup();
    // Do not concatenate scattered fragments to manufacture a viable
    // turn. At least one continuous half-second must belong to each voice.
    let mut clean = BTreeMap::<i32, (f64, f64, f64)>::new();
    let mut joint = BTreeMap::<(i32, i32), (f64, f64)>::new();
    for w in edges.windows(2) {
        let active = segments
            .iter()
            .filter(|s| s.start_time <= w[0] && s.end_time > w[0])
            .map(|s| s.speaker)
            .collect::<BTreeSet<_>>();
        match active.len() {
            0 => (),
            1 => {
                let (last, run, longest) = clean.entry(*active.first().unwrap()).or_default();
                if *last != w[0] {
                    *run = 0.;
                }
                *last = w[1];
                *run += w[1] - w[0];
                *longest = longest.max(*run);
            }
            2 => {
                let (total, interior) = joint
                    .entry((*active.first().unwrap(), *active.last().unwrap()))
                    .or_default();
                *total += w[1] - w[0];
                // Nemotron sometimes duplicates a single voice up to a clipped
                // edge. Require evidence inside the clip or half a second total.
                *interior += (w[1].min(duration - 0.4) - w[0].max(0.4)).max(0.);
            }
            _ => return Plan::Ambiguous,
        }
    }
    let mut pairs = joint
        .iter()
        .filter(|(_, (total, inside))| *inside + 1e-8 >= 0.12 || *total >= 0.5);
    if let Some((&(a, b), _)) = pairs.next() {
        // A two-output model cannot maintain a pair across another turn.
        // Include voices that never got half a second on their own.
        if segments
            .iter()
            .any(|s| s.start_time < duration && s.speaker != a && s.speaker != b)
        {
            return Plan::Ambiguous;
        }
        return if let Some((&(a, b), _)) = pairs.next() {
            // A two-output model cannot maintain a pair across another turn.
            // Include voices that never got half a second on their own.
            if segments
                .iter()
                .any(|s| s.start_time < duration && s.speaker != a && s.speaker != b)
            {
                return Plan::Ambiguous;
            }
            Plan::Ambiguous
        } else {
            Plan::Separate
        };
    }
    let speakers = clean
        .into_iter()
        .filter(|(_, (_, _, longest))| *longest + 1e-8 >= 0.5)
        .map(|(k, _)| k)
        .collect::<Vec<_>>();
    match speakers.as_slice() {
        [a, b] => Plan::Turns([*a, *b]),
        [] | [_] => Plan::Single,
        _ => Plan::Ambiguous,
    }
}
/// Keep the clock and original length for Parakeet. Never copy a shared
/// sample onto both tracks when alternating speakers need no separator.
pub fn turns(x: &[f32], segments: &[SpeakerSegment], pair: [i32; 2]) -> [Vec<f32>; 2] {
    let mut mask = vec![0u8; x.len()];
    for s in segments {
        let from = ((s.start_time * 16000.).round() as usize).min(x.len());
        let to = ((s.end_time * 16000.).round() as usize).min(x.len());
        let bit = if s.speaker == pair[0] {
            1
        } else if s.speaker == pair[1] {
            2
        } else {
            4
        };
        for m in &mut mask[from..to] {
            *m |= bit
        }
    }
    [1, 2].map(|bit| {
        x.iter()
            .zip(&mask)
            .map(|(&v, &m)| if m == bit { v } else { 0. })
            .collect()
    })
}
// Silence inserted by a turn mask is timing context, never enrollment
// evidence. Count only complete 20 ms frames with measurable signal.
// A necessary support check, not an assertion that leakage is speech.
pub(crate) fn enough_signal(x: &[f32]) -> bool {
    x.chunks_exact(320)
        .filter(|frame| frame.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() >= 320. * 1e-8)
        .map(|frame| frame.iter().filter(|v| **v != 0.).count())
        .sum::<usize>()
        >= 32000
}

#[cfg(test)]
mod tests {
    use super::*;
    fn s(speaker: i32, start_time: f64, end_time: f64) -> SpeakerSegment {
        SpeakerSegment {
            speaker,
            start_time,
            end_time,
        }
    }
    #[test]
    fn one_voice_and_duplicate_revisions_skip_the_separator() {
        assert_eq!(plan(&[s(1, 0., 2.), s(1, 0.2, 1.9)], 2.), Plan::Single);
        assert_eq!(
            plan(&[s(1, 0., 1.), s(2, 0.93, 2.)], 2.),
            Plan::Turns([1, 2])
        );
        assert_eq!(
            plan(&[s(1, 0., 1.), s(2, 0.9, 1.5), s(2, 0.9, 1.5)], 2.),
            Plan::Turns([1, 2])
        );
    }
    #[test]
    fn distinct_overlap_and_invalid_or_third_voices() {
        let pair = [s(7, 0., 2.), s(4, 1.3, 2.1)];
        assert_eq!(plan(&pair, 2.), Plan::Separate);
        assert_eq!(
            plan(&[pair[0], pair[1], s(2, 1.9, 2.)], 2.),
            Plan::Ambiguous
        );
        assert_eq!(plan(&[s(1, f64::NAN, 1.)], 2.), Plan::Ambiguous);
    }
    #[test]
    fn boundary_duplicate_is_not_enough_but_a_sustained_pair_is() {
        let single = [s(1, 0., 3.), s(2, 2.64, 3.01)];
        assert_eq!(
            plan(
                &[
                    s(1, 0., 0.69),
                    s(2, 1.14, 1.21),
                    s(1, 1.2, 1.44),
                    s(2, 1.44, 1.92),
                    s(1, 1.92, 3.01),
                    s(2, 2.64, 3.01)
                ],
                3.
            ),
            Plan::Single
        );
        assert_eq!(plan(&single, 3.), Plan::Single);
        assert_eq!(plan(&[s(1, 0., 3.), s(2, 2.4, 3.)], 3.), Plan::Separate);
    }
    #[test]
    fn turns_keep_clock_without_cross_talk() {
        let t = turns(&[1.; 32000], &[s(1, 0., 1.), s(2, 0.95, 2.)], [1, 2]);
        assert_eq!(t[0].len(), 32000);
        assert_eq!(t[0][15199], 1.);
        assert_eq!(t[1][16000], 1.);
        assert!(t.iter().all(|v| v[15200..16000].iter().all(|&x| x == 0.)));
    }

    #[test]
    fn archived_turn_clock_does_not_make_a_short_voice_known() {
        let t = turns(
            &[0.01; 96000],
            &[
                s(1, 0., 0.77),
                s(2, 1.7, 2.13),
                s(2, 3.48, 4.01),
                s(2, 4.56, 4.98),
                s(2, 5.41, 6.01),
            ],
            [1, 2],
        );
        assert!(t.iter().all(|x| !enough_signal(x)));
        assert!(enough_signal(&[0.01; 32000]));
        assert!(!enough_signal(&[0.01; 31999]));
    }
    #[test]
    fn interruption_and_unrelated_earlier_voice() {
        let pair = [
            s(1, 0., 0.67),
            s(2, 0.51, 0.74),
            s(1, 1.4, 3.65),
            s(1, 4.74, 5.98),
        ];
        assert_eq!(plan(&pair, 6.), Plan::Separate);
        assert_eq!(
            plan(
                &[
                    s(1, 0., 0.96),
                    s(2, 0.96, 1.82),
                    s(3, 3.12, 3.87),
                    s(2, 3.59, 3.85)
                ],
                6.
            ),
            Plan::Ambiguous
        );
    }
}
