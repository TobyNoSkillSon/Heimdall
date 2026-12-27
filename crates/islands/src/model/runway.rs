//! The arithmetic of the left islands' pictures (bug note 2026-11-17T17-25-02, Toby 17 Nov 17:24: "we need some
//! better visual representation of what they actually do"), kept apart from AppKit so it tests in plain `cargo test`:
//! - Scheduled's week: seven day columns from today, the hour as the height down a column, marks stacked when they
//!   share an hour, and which promises the guarantee line already carries.
//! - Settled's mosaic: one tile per finished piece, sized so the busiest day fits its column.
//! - Goals' momentum: finished steps per day over the last two weeks.
//! - Crew: what a crewmate is on, from the start of its latest words.

use std::collections::HashSet;

use super::due::Cal;
use super::{j, Json};

/// Day columns in Scheduled's week and Settled's mosaic.
pub const DAYS: usize = 7;
/// Days in a goal's momentum strip.
pub const MOMENTUM_DAYS: usize = 14;

/// How far through its own day a moment is, 0 at midnight to 1 at the next (a DST day is 23 or 25 hours long).
pub fn day_frac(t: f64, cal: &Cal) -> f64 {
    let s = cal.start_of_day(t);
    let e = cal.add_days(1, s).unwrap_or(s + 86400.0);
    ((t - s) / (e - s).max(1.0)).clamp(0.0, 1.0)
}

/// Where `t` falls between `from` and `to`, 0 to 1 (Today's column runs from now to midnight).
pub fn span_frac(t: f64, from: f64, to: f64) -> f64 {
    ((t - from) / (to - from).max(1.0)).clamp(0.0, 1.0)
}

/// The day column a moment falls in, 0 for today; `None` before today or from the eighth day on.
pub fn day_index(t: f64, now: f64, cal: &Cal) -> Option<usize> {
    let d = cal.days(now, t);
    (0..DAYS as i64).contains(&d).then_some(d as usize)
}

/// Marks that share a column: each wants the centre `ys[k]`; returns the centres in the same order, every two at
/// least `pitch` apart, all inside `top..=bottom` (a run that would pass the bottom is pushed up; one too long for the
/// column is spread evenly over it).
pub fn stack(ys: &[f64], pitch: f64, top: f64, bottom: f64) -> Vec<f64> {
    let mut idx: Vec<usize> = (0..ys.len()).collect();
    idx.sort_by(|a, b| ys[*a].partial_cmp(&ys[*b]).unwrap_or(std::cmp::Ordering::Equal));
    let mut placed: Vec<f64> = Vec::with_capacity(ys.len());
    let mut prev = f64::NEG_INFINITY;
    for &i in &idx {
        let y = ys[i].clamp(top, bottom).max(prev + pitch);
        placed.push(y);
        prev = y;
    }
    let mut lim = bottom;
    for y in placed.iter_mut().rev() {
        if *y > lim {
            *y = lim;
        }
        lim = *y - pitch;
    }
    let n = placed.len();
    if n > 1 && placed[0] < top {
        let p = (bottom - top) / (n - 1) as f64;
        for (k, y) in placed.iter_mut().enumerate() {
            *y = top + p * k as f64;
        }
    }
    let mut out = vec![0.0; n];
    for (k, &i) in idx.iter().enumerate() {
        out[i] = placed[k];
    }
    out
}

/// Marks that share a time sit side by side instead of being pushed to other hours: the wanted centres sorted into
/// rows of marks closer than `pitch` to the row's first (at most `max_per` to a row; more start a row just under it).
/// Returns each row's wanted centre (in time order) and, per input mark, its row, its place in the row and the row's
/// size. The rows' centres then go through `stack` to stay apart and inside the column.
pub fn side_by_side(ys: &[f64], pitch: f64, max_per: usize) -> (Vec<f64>, Vec<(usize, usize, usize)>) {
    let mut idx: Vec<usize> = (0..ys.len()).collect();
    idx.sort_by(|a, b| ys[*a].partial_cmp(&ys[*b]).unwrap_or(std::cmp::Ordering::Equal));
    let mut rows: Vec<(f64, Vec<usize>)> = vec![];
    for &i in &idx {
        match rows.last_mut() {
            Some((y, members)) if ys[i] - *y < pitch && members.len() < max_per.max(1) => members.push(i),
            _ => rows.push((ys[i], vec![i])),
        }
    }
    let mut place = vec![(0, 0, 1); ys.len()];
    for (r, (_, members)) in rows.iter().enumerate() {
        for (k, &i) in members.iter().enumerate() {
            place[i] = (r, k, members.len());
        }
    }
    (rows.into_iter().map(|r| r.0).collect(), place)
}

/// The ids of Scheduled items the guarantee line already asks about (`guarantee.waiting[].source.id`, the missed
/// promises with their Done and Drop): their rows are not drawn twice.
pub fn asked_sources(sched_raw: &Json) -> HashSet<String> {
    let Some(g) = j::obj(sched_raw.get("guarantee")) else { return HashSet::new() };
    j::objs(g.get("waiting"))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|w| j::obj(w.get("source")).and_then(|s| j::nonempty(s.get("id"))).map(str::to_owned))
        .collect()
}

/// A missed promise: due more than this long ago and not done.
pub const MISSED_AFTER: f64 = 3600.0;

/// Settled's mosaic tiles: the side, the gap and how many to a row, the largest side (7 pt down to 2 pt) at which
/// the busiest day's `most` tiles fit a column `cw` wide and `h` tall.
pub fn mosaic(cw: f64, h: f64, most: usize) -> (f64, f64, usize) {
    let mut s: f64 = 7.0;
    loop {
        let g = (s * 0.3).max(1.0);
        let per = (((cw + g) / (s + g)).floor() as usize).max(1);
        let rows = most.div_ceil(per);
        if rows as f64 * (s + g) - g <= h || s <= 2.0 {
            return (s, g, per);
        }
        s -= 0.5;
    }
}

/// The least height of Settled's mosaic (an empty week keeps its baselines and labels).
pub const MOSAIC_MIN_H: f64 = 14.0;

/// The mosaic's height: as tall as the busiest day's tiles, never under `MOSAIC_MIN_H`.
pub fn mosaic_height(s: f64, g: f64, per: usize, most: usize) -> f64 {
    let rows = most.div_ceil(per.max(1)) as f64;
    (rows * (s + g) - g).max(MOSAIC_MIN_H)
}

/// Finished steps per day over the last `days` days, oldest first, the last today, from the steps' finish times.
pub fn per_day(ats: &[f64], now: f64, days: usize, cal: &Cal) -> Vec<usize> {
    let mut v = vec![0; days];
    for &t in ats {
        if t > now + 60.0 {
            continue;
        }
        let d = cal.days(t, now);
        if d >= 0 && (d as usize) < days {
            v[days - 1 - d as usize] += 1;
        }
    }
    v
}

/// What a crewmate is on: the first sentence of its latest words, Markdown marks and list bullets dropped, at most
/// `max` characters (the row cuts it to one line anyway). `None` when nothing is left.
pub fn first_sentence(s: &str, max: usize) -> Option<String> {
    let clean = s.replace("**", "").replace("__", "").replace('`', "");
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let clean = clean.trim_start_matches(|c: char| c == '-' || c == '*' || c == '#' || c == '>' || c.is_whitespace());
    if clean.is_empty() {
        return None;
    }
    let chars: Vec<char> = clean.chars().collect();
    let mut end = chars.len();
    for k in 0..chars.len() {
        if matches!(chars[k], '.' | '!' | '?') && chars.get(k + 1).is_none_or(|c| c.is_whitespace()) {
            end = k + 1;
            break;
        }
    }
    let out: String = chars[..end.min(max)].iter().collect();
    let out = out.trim_end_matches(['.', ' ']).to_owned();
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobj;

    fn cal() -> Cal {
        Cal::fixed("Europe/Warsaw", "en_GB")
    }
    fn at(y: i64, mo: i64, d: i64, h: i64, mi: i64) -> f64 {
        cal().local(y, mo, d, h, mi, 0).unwrap()
    }

    /// Bug note 2026-11-17T17-25-02: Scheduled draws time ahead as seven day columns, the hour down each.
    #[test]
    fn the_week_places_a_promise_by_its_day_and_hour() {
        let now = at(2026, 11, 19, 21, 30);
        assert_eq!(day_index(at(2026, 11, 19, 23, 0), now, &cal()), Some(0), "tonight is today's column");
        assert_eq!(day_index(at(2026, 11, 20, 10, 0), now, &cal()), Some(1));
        assert_eq!(day_index(at(2026, 11, 25, 23, 59), now, &cal()), Some(6));
        assert_eq!(day_index(at(2026, 11, 26, 0, 1), now, &cal()), None, "the eighth day is later");
        assert_eq!(day_index(at(2026, 11, 18, 10, 0), now, &cal()), None, "yesterday is not in the week");
        assert!((day_frac(at(2026, 11, 20, 12, 0), &cal()) - 0.5).abs() < 1e-9);
        assert!((day_frac(at(2026, 11, 20, 6, 0), &cal()) - 0.25).abs() < 1e-9);
        assert_eq!(span_frac(at(2026, 11, 19, 23, 0), now, at(2026, 11, 20, 0, 0)), 0.6, "tonight fills today's column from now (21:30 to midnight)");
        assert_eq!(span_frac(now - 9000.0, now, at(2026, 11, 20, 0, 0)), 0.0, "a missed one sits at the top");
        // 25 Oct 2026 is 25 h long in Warsaw: noon is 13 h in.
        assert!((day_frac(at(2026, 10, 25, 12, 0), &cal()) - 13.0 / 25.0).abs() < 1e-9);
    }

    #[test]
    fn marks_that_share_an_hour_stack_inside_the_column() {
        // Five promises at 23:00 (the night chain): apart by the pitch, the last on the bottom.
        let s = stack(&[80.0; 5], 6.0, 3.0, 81.0);
        let mut sorted = s.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(sorted, [57.0, 63.0, 69.0, 75.0, 81.0]);
        // Apart already: untouched, in input order.
        assert_eq!(stack(&[40.0, 10.0], 6.0, 3.0, 81.0), [40.0, 10.0]);
        // Too many for the column: spread evenly from top to bottom.
        let many = stack(&[50.0; 30], 6.0, 3.0, 81.0);
        assert!(many.iter().all(|y| (3.0..=81.0).contains(y)));
        assert!((many.iter().cloned().fold(f64::MAX, f64::min) - 3.0).abs() < 1e-9);
        assert!(stack(&[], 6.0, 3.0, 81.0).is_empty());
    }

    /// Tonight's 23:00, 23:00 and 23:30 share one row side by side, at their own hour; a fifth at one time starts a
    /// second row.
    #[test]
    fn marks_at_one_time_sit_side_by_side() {
        let (rows, place) = side_by_side(&[80.5, 30.0, 80.5, 82.0], 6.5, 4);
        assert_eq!(rows, [30.0, 80.5]);
        assert_eq!(place, [(1, 0, 3), (0, 0, 1), (1, 1, 3), (1, 2, 3)]);
        let (rows, place) = side_by_side(&[10.0; 5], 6.5, 4);
        assert_eq!(rows.len(), 2);
        assert_eq!(place[4], (1, 0, 1));
        assert!(side_by_side(&[], 6.5, 4).0.is_empty());
    }

    #[test]
    fn promises_the_guarantee_line_asks_about_are_named_by_their_source() {
        let raw = jobj! {"guarantee": {"waiting": [
            {"id": "missed:a", "title": "Missed: A", "source": {"id": "a", "list": "scheduled"}},
            {"id": "w", "title": "Approve"}]}};
        assert_eq!(asked_sources(&raw), ["a".to_owned()].into());
        assert!(asked_sources(&jobj! {}).is_empty());
    }

    /// Settled's real week holds about 300 pieces (40 a day): the tiles shrink until the busiest day fits.
    #[test]
    fn mosaic_tiles_shrink_until_the_busiest_day_fits() {
        let (s, _, per) = mosaic(41.0, 64.0, 3);
        assert_eq!(s, 7.0, "a quiet week keeps the largest tile");
        assert!(per >= 3);
        for most in [40, 80, 160] {
            let (s, g, per) = mosaic(41.0, 64.0, most);
            let rows = most.div_ceil(per) as f64;
            assert!(rows * (s + g) - g <= 64.0 + 1e-9, "{most}: {s} {g} {per}");
            assert!(per as f64 * (s + g) - g <= 41.0 + 1e-9);
        }
        let (s, ..) = mosaic(41.0, 64.0, 5000);
        assert_eq!(s, 2.0, "never below 2 pt");
        // A quiet week's mosaic is as tall as its tiles, not the full 64 pt.
        let (s, g, per) = mosaic(41.0, 64.0, 2);
        assert_eq!(mosaic_height(s, g, per, 2), MOSAIC_MIN_H);
        let (s, g, per) = mosaic(41.0, 64.0, 12);
        assert!((mosaic_height(s, g, per, 12) - (3.0 * (s + g) - g)).abs() < 1e-9);
        assert_eq!(mosaic_height(7.0, 2.1, 4, 0), MOSAIC_MIN_H);
    }

    #[test]
    fn momentum_counts_finished_steps_per_local_day() {
        let now = at(2026, 11, 19, 9, 0);
        let ats = [at(2026, 11, 19, 1, 0), at(2026, 11, 19, 8, 0), at(2026, 11, 18, 23, 59), at(2026, 11, 6, 12, 0), at(2026, 11, 5, 12, 0), now + 7200.0];
        let v = per_day(&ats, now, MOMENTUM_DAYS, &cal());
        assert_eq!(v.len(), 14);
        assert_eq!(v[13], 2, "today");
        assert_eq!(v[12], 1, "yesterday, a minute before midnight");
        assert_eq!(v[0], 1, "13 days ago is the first cell; 14 days ago is out");
        assert_eq!(v.iter().sum::<usize>(), 4, "the future is not counted");
    }

    #[test]
    fn a_crewmate_is_on_the_first_sentence_of_its_latest_words() {
        assert_eq!(first_sentence("Moved: tiny Jarvis now runs first tonight, then Shadow Toby. I changed nothing else.", 200).as_deref(), Some("Moved: tiny Jarvis now runs first tonight, then Shadow Toby"));
        assert_eq!(first_sentence("**Toby's two decisions are in:** the rows are rebuilt", 200).as_deref(), Some("Toby's two decisions are in: the rows are rebuilt"));
        assert_eq!(first_sentence("COLMAP 4.2.1 is installed and runs at 1.6 cm. More.", 200).as_deref(), Some("COLMAP 4.2.1 is installed and runs at 1.6 cm"));
        assert_eq!(first_sentence("- `islands` fixed", 200).as_deref(), Some("islands fixed"));
        assert_eq!(first_sentence("  ", 200), None);
        assert_eq!(first_sentence("abcdef", 3).as_deref(), Some("abc"));
    }
}
