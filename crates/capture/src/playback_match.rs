//! Is the microphone hearing the Mac's own output? (bug note 2026-11-27T19-36-02.)
//!
//! 27 Nov 19:35: a browser interview playing through the MacBook speakers reached the Shure faintly (RMS 0.0075),
//! the recogniser garbled it ("and we read the creating process that we have equivalent or end gamers don't like"
//! for "and we agree at the beginning of the process that if either of us … don't like"), so the word match of
//! `pipeline/playback.rs` found too few shared runs, and the line woke the agent as the user's. The words can fail; the
//! sound does not: capture already taps every recorded app and Heimdall's own output on the microphone's host clock.
//!
//! `judge` compares the microphone with what was played, in the spectral domain (24 bands, 10 ms frames), so the
//! room's filtering, the speaker's colour and small clock offsets do not matter:
//! 1. **Delay.** The played bands' log energy is correlated with the microphone's over `0..=MAX_LAG` (400 ms): the
//!    output's latency plus the air. The best correlation says whether the microphone hears the output at all
//!    (through headphones it does not).
//! 2. **Echo path.** Per band, the microphone's level over the played level, at a low quantile (`GAIN_QUANTILE`) of
//!    the frames where the output sounds, so frames where someone talks over it do not inflate the path. The played
//!    level is held with a decay (`TAIL`) so the room's reverberation is counted as echo.
//! 3. **Talk the output cannot explain.** A frame is near-end speech when its energy above `MARGIN` times the
//!    predicted echo (and the noise floor) is at least half of it. The user close to his microphone is 10-20 dB over the
//!    echo of the speakers; a mismatch of the model gives single frames, which runs (`MIN_RUN`) filter out.
//!
//! The verdict errs on his side: an underestimated echo path leaves echo as near-end (a line stays his), and any
//! near-end run of `NEAR_MIN_MS` keeps a line his. Only audio entirely explained by the output is `Playback`.
//! Pure computation on 16 kHz mono samples: no device, no allocation outside the call, no model.
use rustfft::{num_complex::Complex32, FftPlanner};

/// Sample rate of every signal (listen's rate).
pub const RATE: usize = 16_000;
/// Frame hop: 10 ms.
const HOP: usize = 160;
/// Frame window: 32 ms.
const WIN: usize = 512;
/// Spectral bands, mel-spaced from `LOW_HZ` to `HIGH_HZ`.
const BANDS: usize = 24;
const LOW_HZ: f32 = 120.;
const HIGH_HZ: f32 = 7_200.;
/// Longest delay from the tap to the microphone, in frames (400 ms: output latency, air, a Bluetooth speaker).
const MAX_LAG: usize = 40;
/// Reverberation hold per frame for the played level (power): 0.85 per 10 ms is about -7 dB per 100 ms.
const TAIL: f32 = 0.85;
/// How much of the played signal a caller gives before the microphone's first sample: the delay plus the tail.
pub const PRE_SAMPLES: usize = (MAX_LAG + 30) * HOP;
/// Echo path gain: this quantile of the microphone-over-played ratios in frames where the output sounds.
const GAIN_QUANTILE: f32 = 0.4;
/// A frame is near-end when its energy above `MARGIN` times the echo is at least `NEAR_SHARE` of it.
const MARGIN: f32 = 6.;
const NEAR_SHARE: f32 = 0.5;
/// The noise floor: this quantile of each band over the window; a voiced frame is `VOICED` times above it.
const NOISE_QUANTILE: f32 = 0.1;
const VOICED: f32 = 4.;
/// A near-end run counts from this many frames (50 ms), gaps up to `BRIDGE` frames joined.
const MIN_RUN: usize = 5;
const BRIDGE: usize = 3;
/// Near-end speech of this much keeps the audio someone's own (a short word is about 150 ms).
pub const NEAR_MIN_MS: u32 = 120;
/// The microphone hears the output: best correlation at least this.
pub const HEARD_MIN: f32 = 0.35;
/// Share of the voiced frames the output must explain for `Playback`.
const EXPLAINED_MIN: f32 = 0.8;
/// Under this many voiced frames (200 ms) nothing is judged.
const VOICED_MIN: usize = 20;
/// A played signal quieter than this (RMS) is silence: taps deliver digital zeros while an app is paused.
const PLAYED_RMS: f32 = 1e-4;

/// What the microphone heard, against what the Mac played.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Nothing was played (or every tap was silent).
    NoReference,
    /// Too little sound on the microphone to judge.
    Silent,
    /// The microphone does not hear the output (headphones, the volume down), or only near-end sound.
    Near,
    /// The output and someone talking over it.
    Mixed,
    /// Only the output: every voiced frame is explained by what was played.
    Playback,
}

/// The judgement with its measures, for evidence records.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Match {
    pub verdict: Verdict,
    /// The best correlation of the band energies, and its delay in ms.
    pub correlation: f32,
    pub lag_ms: u32,
    /// Frames (10 ms) above the microphone's noise floor, explained by the output, and near-end.
    pub voiced: usize,
    pub explained: usize,
    pub near_ms: u32,
    /// The played source that sounded loudest while the microphone heard it (index into the caller's list).
    pub source: Option<usize>,
    /// Near-end runs, as sample ranges of the microphone signal.
    #[serde(skip)]
    pub near: Vec<(usize, usize)>,
}
impl Match {
    fn bare(verdict: Verdict) -> Self {
        Self { verdict, correlation: 0., lag_ms: 0, voiced: 0, explained: 0, near_ms: 0, source: None, near: vec![] }
    }
    /// Only playback, decided with room to spare: the output explains every voiced frame (`EXPLAINED_MIN` aside), no
    /// near-end frame at all, a clear correlation. Strong enough to overrule a voice print (its own voice played back).
    pub fn certain(&self) -> bool {
        self.verdict == Verdict::Playback && self.near_ms == 0 && self.correlation >= 0.5 && self.explained * 20 >= self.voiced * 19
    }
}

/// Band powers per frame: `frames × BANDS`, frame `f` covering samples `[f·HOP, f·HOP + WIN)`.
struct Bands {
    planner_fft: std::sync::Arc<dyn rustfft::Fft<f32>>,
    window: Vec<f32>,
    edges: Vec<usize>,
    buf: Vec<Complex32>,
}
impl Bands {
    fn new() -> Self {
        let planner_fft = FftPlanner::new().plan_fft_forward(WIN);
        let window = (0..WIN).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / WIN as f32).cos()).collect();
        let mel = |hz: f32| 2595. * (1. + hz / 700.).log10();
        let hz = |m: f32| 700. * (10f32.powf(m / 2595.) - 1.);
        let (lo, hi) = (mel(LOW_HZ), mel(HIGH_HZ));
        let mut edges: Vec<usize> = (0..=BANDS).map(|i| (hz(lo + (hi - lo) * i as f32 / BANDS as f32) * WIN as f32 / RATE as f32).round() as usize).collect();
        for i in 1..edges.len() {
            edges[i] = edges[i].max(edges[i - 1] + 1);
        }
        Self { planner_fft, window, edges, buf: vec![Complex32::default(); WIN] }
    }
    fn frames(n: usize) -> usize {
        if n < WIN { 0 } else { (n - WIN) / HOP + 1 }
    }
    fn of(&mut self, x: &[f32]) -> Vec<[f32; BANDS]> {
        let n = Self::frames(x.len());
        let mut out = Vec::with_capacity(n);
        for f in 0..n {
            let s = &x[f * HOP..f * HOP + WIN];
            if s.iter().all(|v| *v == 0.) {
                out.push([0.; BANDS]);
                continue;
            }
            for (i, c) in self.buf.iter_mut().enumerate() {
                *c = Complex32::new(s[i] * self.window[i], 0.);
            }
            self.planner_fft.process(&mut self.buf);
            let mut bands = [0f32; BANDS];
            for (b, band) in bands.iter_mut().enumerate() {
                *band = self.buf[self.edges[b]..self.edges[b + 1]].iter().map(|c| c.norm_sqr()).sum();
            }
            out.push(bands);
        }
        out
    }
}

fn quantile(v: &mut [f32], q: f32) -> f32 {
    if v.is_empty() {
        return 0.;
    }
    let k = ((v.len() - 1) as f32 * q).round() as usize;
    *v.select_nth_unstable_by(k, |a, b| a.total_cmp(b)).1
}
fn rms(x: &[f32]) -> f32 {
    if x.is_empty() { 0. } else { (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt() }
}

/// Judge `mic` (16 kHz mono) against `played`: each played source's samples on the same clock, starting
/// `PRE_SAMPLES` before the microphone's first sample (`played[i].len() == PRE_SAMPLES + mic.len()`; shorter is
/// padded with silence, missing audio given as zeros).
pub fn judge(mic: &[f32], played: &[&[f32]]) -> Match {
    judge_from(mic, played, 0)
}

/// `judge`, counting only the microphone's samples from `judged` on: the audio before is context for the noise floor,
/// the delay and the echo path (a line's own audio may be his throughout; the seconds before it usually are not).
pub fn judge_from(mic: &[f32], played: &[&[f32]], judged: usize) -> Match {
    let sounding: Vec<usize> = (0..played.len()).filter(|i| rms(played[*i]) >= PLAYED_RMS).collect();
    if sounding.is_empty() || judged >= mic.len() {
        return Match::bare(Verdict::NoReference);
    }
    let n = mic.len();
    let total = PRE_SAMPLES + n;
    let mut mix = vec![0f32; total];
    for i in &sounding {
        for (m, v) in mix.iter_mut().zip(played[*i].iter()) {
            *m += *v;
        }
    }
    let mut bands = Bands::new();
    let m = bands.of(mic);
    let r_raw = bands.of(&mix);
    if m.len() < VOICED_MIN {
        return Match::bare(Verdict::Silent);
    }
    // The played level, held through the room's tail.
    let mut r = r_raw.clone();
    for f in 1..r.len() {
        let before = r[f - 1];
        for (now, held) in r[f].iter_mut().zip(before) {
            *now = now.max(TAIL * held);
        }
    }
    let pre = PRE_SAMPLES / HOP;
    // Microphone frame f lines up with played frame pre + f - lag.
    let at = |f: usize, lag: usize| -> Option<&[f32; BANDS]> { r.get((pre + f).checked_sub(lag)?) };
    // Noise floor and voiced frames.
    let noise: [f32; BANDS] = std::array::from_fn(|b| quantile(&mut m.iter().map(|x| x[b]).collect::<Vec<_>>(), NOISE_QUANTILE).max(1e-12));
    let noise_total: f32 = noise.iter().sum();
    let total_of = |x: &[f32; BANDS]| x.iter().sum::<f32>();
    let voiced: Vec<bool> = m.iter().map(|x| total_of(x) > VOICED * noise_total).collect();
    let first = judged / HOP;
    let voiced_n = voiced.iter().skip(first).filter(|v| **v).count();
    if voiced_n < VOICED_MIN {
        return Match { voiced: voiced_n, ..Match::bare(Verdict::Silent) };
    }
    // 1. Delay: correlation of the log broadband energies (the strong bands carry the echo), every frame.
    let peak: [f32; BANDS] = std::array::from_fn(|b| r.iter().map(|x| x[b]).fold(0f32, f32::max));
    let peak_total: f32 = r.iter().map(total_of).fold(0f32, f32::max);
    let mic_log: Vec<f32> = m.iter().map(|x| (total_of(x) + noise_total).ln()).collect();
    // The raw played level: the hold would shift the best delay early.
    let played_log: Vec<f32> = r_raw.iter().map(|x| (total_of(x) + (peak_total * 1e-4).max(1e-12)).ln()).collect();
    let mut best = (f32::MIN, 0usize);
    for lag in 0..=MAX_LAG {
        let pairs: Vec<(f32, f32)> = (0..m.len()).filter_map(|f| Some((mic_log[f], *played_log.get((pre + f).checked_sub(lag)?)?))).collect();
        let k = pairs.len() as f32;
        let (mx, my) = pairs.iter().fold((0., 0.), |(a, c), (x, y)| (a + x / k, c + y / k));
        let (mut sxy, mut sxx, mut syy) = (0., 0., 0.);
        for (x, y) in &pairs {
            sxy += (x - mx) * (y - my);
            sxx += (x - mx) * (x - mx);
            syy += (y - my) * (y - my);
        }
        let c = if sxx > 0. && syy > 0. { sxy / (sxx * syy).sqrt() } else { 0. };
        if c > best.0 {
            best = (c, lag);
        }
    }
    let (correlation, lag) = best;
    let mut out = Match::bare(Verdict::Near);
    out.correlation = correlation;
    out.lag_ms = (lag * HOP * 1000 / RATE) as u32;
    out.voiced = voiced_n;
    if correlation < HEARD_MIN {
        return out;
    }
    // 2. Echo path per band, from frames where the output sounds directly in that band (not only its held tail, whose
    // real decay is faster than the hold's and would pull the path down).
    let raw_at = |f: usize| -> Option<&[f32; BANDS]> { r_raw.get((pre + f).checked_sub(lag)?) };
    let gain: [f32; BANDS] = std::array::from_fn(|b| {
        let mut ratios: Vec<f32> = (0..m.len())
            .filter(|f| voiced[*f] && raw_at(*f).is_some_and(|x| x[b] > peak[b] * 1e-3))
            .filter_map(|f| at(f, lag).map(|x| (m[f][b] - noise[b]).max(0.) / x[b].max(1e-20)))
            .collect();
        quantile(&mut ratios, GAIN_QUANTILE)
    });
    // 3. Near-end frames: energy the echo and the noise cannot explain.
    let mut near = vec![false; m.len()];
    let mut explained = 0;
    for f in first..m.len() {
        if !voiced[f] {
            continue;
        }
        // The echo a frame either side of the delay too: the delay is known to a frame, the room smears it.
        let mut echo = [0f32; BANDS];
        for l in lag.saturating_sub(1)..=(lag + 1) {
            if let Some(x) = at(f, l) {
                for b in 0..BANDS {
                    echo[b] = echo[b].max(x[b]);
                }
            }
        }
        let excess: f32 = (0..BANDS).map(|b| (m[f][b] - MARGIN * gain[b] * echo[b] - 2. * noise[b]).max(0.)).sum();
        let echo_total: f32 = (0..BANDS).map(|b| gain[b] * echo[b]).sum();
        if excess >= NEAR_SHARE * total_of(&m[f]) && excess > VOICED * noise_total {
            near[f] = true;
        } else if echo_total > noise_total {
            explained += 1;
        }
    }
    // Runs: join short gaps, keep runs of MIN_RUN frames.
    let mut runs = vec![];
    let mut f = 0;
    while f < near.len() {
        if !near[f] {
            f += 1;
            continue;
        }
        let start = f;
        let mut end = f + 1;
        let mut k = end;
        while k < near.len() && k <= end + BRIDGE {
            if near[k] {
                end = k + 1;
            }
            k += 1;
        }
        if end - start >= MIN_RUN {
            runs.push((start, end));
        }
        f = end;
    }
    let near_frames: usize = runs.iter().map(|(a, b)| b - a).sum();
    out.near_ms = (near_frames * HOP * 1000 / RATE) as u32;
    out.near = runs.iter().map(|(a, b)| (a * HOP, (b * HOP + WIN).min(n))).collect();
    out.explained = explained;
    // Which source: the loudest played source over the explained stretch.
    let from = (PRE_SAMPLES + first * HOP).saturating_sub(lag * HOP);
    out.source = sounding.iter().copied().max_by(|a, b| {
        let e = |i: usize| rms(&played[i][from.min(played[i].len())..(from + n).min(played[i].len())]);
        e(*a).total_cmp(&e(*b))
    });
    out.verdict = if out.near_ms >= NEAR_MIN_MS {
        if explained * 5 >= voiced_n { Verdict::Mixed } else { Verdict::Near }
    } else if explained as f32 >= EXPLAINED_MIN * voiced_n as f32 {
        Verdict::Playback
    } else {
        // Neither clearly his nor clearly the output: his.
        Verdict::Near
    };
    out
}

/// Synthetic signals for tests here and in the app (a talker, a room, noise). Not used by the judgement.
#[doc(hidden)]
pub mod fixtures {
    use super::RATE;
    /// A small deterministic generator (tests need no crate for randomness).
    pub struct Rng(pub u64);
    impl Rng {
        pub fn unit(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 40) as f32 / (1u64 << 24) as f32
        }
        pub fn noise(&mut self) -> f32 {
            self.unit() * 2. - 1.
        }
    }
    /// A synthetic talker: a pulse train at `f0` (with jitter and drift) through two formant resonators that move per
    /// syllable, syllables of 120-260 ms, pauses of 60-400 ms.
    pub fn voice(seconds: f32, f0: f32, seed: u64) -> Vec<f32> {
        let mut rng = Rng(seed);
        let n = (seconds * RATE as f32) as usize;
        let mut out = vec![0f32; n];
        let mut i = 0;
        let vowels = [(700., 1200.), (300., 2300.), (500., 1800.), (400., 900.), (600., 1000.), (350., 2000.)];
        let mut phase = 0f32;
        while i < n {
            let syl = ((0.12 + 0.14 * rng.unit()) * RATE as f32) as usize;
            let (f1, f2) = vowels[(rng.unit() * vowels.len() as f32) as usize % vowels.len()];
            let pitch = f0 * (0.85 + 0.3 * rng.unit());
            // Two-pole resonators.
            let res = |f: f32, bw: f32| {
                let r = (-std::f32::consts::PI * bw / RATE as f32).exp();
                (2. * r * (std::f32::consts::TAU * f / RATE as f32).cos(), -r * r)
            };
            let (a1, a2) = res(f1, 90.);
            let (b1, b2) = res(f2, 120.);
            let (mut y1, mut y2, mut z1, mut z2) = (0f32, 0f32, 0f32, 0f32);
            for k in 0..syl.min(n - i) {
                phase += pitch / RATE as f32;
                let pulse = if phase >= 1. {
                    phase -= 1.;
                    1.
                } else {
                    0.
                };
                let x = pulse + 0.02 * rng.noise();
                let y = x + a1 * y1 + a2 * y2;
                y2 = y1;
                y1 = y;
                let z = y + b1 * z1 + b2 * z2;
                z2 = z1;
                z1 = z;
                let env = (std::f32::consts::PI * k as f32 / syl as f32).sin();
                out[i + k] = (0.3 * y + 0.2 * z) * env;
            }
            i += syl + ((0.06 + 0.34 * rng.unit()) * RATE as f32) as usize;
        }
        let peak = out.iter().fold(0f32, |a, v| a.max(v.abs())).max(1e-9);
        out.iter_mut().for_each(|v| *v *= 0.5 / peak);
        out
    }
    /// The room from the speakers to the microphone: `delay_ms`, then a decaying noise tail of `tail_ms` whose taps
    /// are `wet` of the direct path (0.12: about as much reverberant energy as direct, a desk at half a metre; 0.35:
    /// nine times as much, a bare room), at `gain`.
    pub fn room(x: &[f32], delay_ms: usize, tail_ms: usize, wet: f32, gain: f32, seed: u64) -> Vec<f32> {
        let mut rng = Rng(seed);
        let d = delay_ms * RATE / 1000;
        let t = tail_ms * RATE / 1000;
        let mut ir = vec![0f32; d + t + 1];
        ir[d] = 1.;
        for k in 1..=t {
            ir[d + k] = wet * rng.noise() * (-6.9 * k as f32 / t as f32).exp();
        }
        // Sparse convolution: every 4th tail tap is enough for a test room and keeps the test fast.
        let taps: Vec<(usize, f32)> = ir.iter().enumerate().filter(|(k, v)| **v != 0. && (*k == d || k % 4 == 0)).map(|(k, v)| (k, *v)).collect();
        let mut y = vec![0f32; x.len()];
        for (k, h) in taps {
            for i in k..x.len() {
                y[i] += x[i - k] * h;
            }
        }
        y.iter_mut().for_each(|v| *v *= gain);
        y
    }
    pub fn add_noise(x: &mut [f32], level: f32, seed: u64) {
        let mut rng = Rng(seed);
        x.iter_mut().for_each(|v| *v += level * rng.noise());
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    /// The microphone's window of `mic_full` and the played signal from `PRE_SAMPLES` before it.
    fn window<'a>(mic_full: &'a [f32], played_full: &'a [f32], from: usize) -> (&'a [f32], &'a [f32]) {
        (&mic_full[from..], &played_full[from - PRE_SAMPLES..])
    }
    fn scene(talker_over: Option<(f32, usize, usize)>, echo_gain: f32, delay_ms: usize) -> (Vec<f32>, Vec<f32>) {
        scene_in(talker_over, echo_gain, delay_ms, 0.12)
    }
    fn scene_in(talker_over: Option<(f32, usize, usize)>, echo_gain: f32, delay_ms: usize, wet: f32) -> (Vec<f32>, Vec<f32>) {
        let secs = 8.;
        let played = voice(secs, 210., 7);
        let mut mic = room(&played, delay_ms, 250, wet, echo_gain, 11);
        if let Some((gain, from_ms, to_ms)) = talker_over {
            // His words start at `from_ms` (the generator starts on a syllable).
            let owner = voice(secs, 115., 23);
            for i in from_ms * 16..(to_ms * 16).min(mic.len()) {
                mic[i] += gain * owner[i - from_ms * 16];
            }
        }
        add_noise(&mut mic, 0.0015, 5);
        (mic, played)
    }

    /// The 19:35 incident's shape: only the speakers' playback on the microphone, faint, 30 ms late.
    #[test]
    fn playback_alone_is_playback() {
        for (gain, delay) in [(0.03, 30), (0.08, 12), (0.02, 180), (0.3, 60)] {
            let (mic, played) = scene(None, gain, delay);
            let (m, p) = window(&mic, &played, RATE);
            let j = judge(m, &[p]);
            assert_eq!(j.verdict, Verdict::Playback, "gain {gain}, delay {delay}: {j:?}");
            assert!(j.lag_ms.abs_diff(delay as u32) <= 20, "lag {} for {delay}: {j:?}", j.lag_ms);
            assert_eq!(j.source, Some(0));
        }
    }
    /// The user talking over the playback is kept: a sentence, and one short word.
    #[test]
    fn his_voice_over_the_playback_is_his() {
        for (over, gain) in [((1500, 4500), 0.25), ((5000, 5300), 0.25), ((2000, 6000), 0.08)] {
            let (mic, played) = scene(Some((gain, over.0, over.1)), 0.05, 30);
            let (m, p) = window(&mic, &played, RATE);
            let j = judge(m, &[p]);
            assert!(matches!(j.verdict, Verdict::Mixed | Verdict::Near), "{over:?} at {gain}: {j:?}");
            assert!(j.verdict == Verdict::Near || j.near_ms >= NEAR_MIN_MS, "{j:?}");
            // The near-end runs lie where he talked.
            // (The window starts a second into the scene.)
            let (from, to) = ((over.0 - 1000) * 16, (over.1 - 1000) * 16);
            assert!(j.near.iter().all(|(a, b)| *b + RATE / 4 > from && *a < to + RATE / 4), "{:?} vs {over:?}", j.near);
        }
    }
    /// He talks the whole window over a video that plays throughout, louder or only a little louder than its echo:
    /// never playback (his talk does not follow the video's energy, and what does is the echo between his words).
    #[test]
    fn his_long_talk_over_a_video_stays_his() {
        for (gain, echo) in [(0.25, 0.05), (0.08, 0.05), (0.12, 0.1), (0.06, 0.03)] {
            let (mic, played) = scene(Some((gain, 1000, 8000)), echo, 30);
            let (m, p) = window(&mic, &played, RATE);
            let j = judge(m, &[p]);
            assert_ne!(j.verdict, Verdict::Playback, "him at {gain} over echo {echo}: {j:?}");
            // The seconds before his line were the video alone: context for the echo path, his line still his.
            let (mic, played) = scene(Some((gain, 4000, 8000)), echo, 30);
            let (m, p) = window(&mic, &played, RATE);
            let j = judge_from(m, &[p], 3 * RATE);
            assert_ne!(j.verdict, Verdict::Playback, "him at {gain} over echo {echo}, after context: {j:?}");
            assert!(j.near_ms >= NEAR_MIN_MS || j.verdict == Verdict::Near, "{j:?}");
        }
    }
    /// Context before the line: a playback-only line after more playback is still playback, and only the judged
    /// stretch counts.
    #[test]
    fn context_before_the_line() {
        let (mic, played) = scene(Some((0.25, 1500, 3000)), 0.05, 30);
        let (m, p) = window(&mic, &played, RATE);
        // His words lie before the judged part: the line after them is the video's.
        let j = judge_from(m, &[p], 3 * RATE);
        assert_eq!(j.verdict, Verdict::Playback, "{j:?}");
        // From the start, his words are in it.
        assert_ne!(judge_from(m, &[p], 0).verdict, Verdict::Playback);
        assert_eq!(judge_from(m, &[p], m.len()).verdict, Verdict::NoReference);
    }
    /// A bare room (nine times more reverberation than direct sound): playback alone is never taken for his speech's
    /// absence the wrong way. Either it is playback, or it stays his (Mixed): the error that keeps a line.
    #[test]
    fn a_bare_room_errs_on_his_side() {
        for (gain, delay) in [(0.03, 30), (0.1, 60)] {
            let (mic, played) = scene_in(None, gain, delay, 0.35);
            let (m, p) = window(&mic, &played, RATE);
            let j = judge(m, &[p]);
            eprintln!("bare room playback {gain} {delay}: {j:?}");
            assert!(matches!(j.verdict, Verdict::Playback | Verdict::Mixed), "{j:?}");
            let (mic, played) = scene_in(Some((0.25, 1500, 4500)), gain, delay, 0.35);
            let (m, p) = window(&mic, &played, RATE);
            let j = judge(m, &[p]);
            assert!(matches!(j.verdict, Verdict::Mixed | Verdict::Near), "{j:?}");
        }
    }
    /// Through headphones the microphone hears none of the output: his speech is near-end, nothing is playback.
    #[test]
    fn headphones_leave_him_alone() {
        let played = voice(8., 210., 7);
        let mut mic = vec![0f32; played.len()];
        let owner = voice(8., 115., 23);
        mic.iter_mut().zip(&owner).for_each(|(m, t)| *m = 0.3 * t);
        add_noise(&mut mic, 0.0015, 5);
        let (m, p) = window(&mic, &played, RATE);
        assert_eq!(judge(m, &[p]).verdict, Verdict::Near);
    }
    /// Nothing played, or a paused app's digital zeros: no reference, whatever the microphone hears.
    #[test]
    fn silent_taps_are_no_reference() {
        let (mic, _) = scene(None, 0.05, 30);
        let zeros = vec![0f32; mic.len()];
        let (m, p) = window(&mic, &zeros, RATE);
        assert_eq!(judge(m, &[p]).verdict, Verdict::NoReference);
        assert_eq!(judge(m, &[]).verdict, Verdict::NoReference);
    }
    /// A quiet microphone (the room's noise only) under loud playback heard through headphones: silent, not playback.
    #[test]
    fn a_quiet_microphone_is_silent() {
        let played = voice(8., 210., 7);
        let mut mic = vec![0f32; played.len()];
        add_noise(&mut mic, 0.0015, 5);
        let (m, p) = window(&mic, &played, RATE);
        assert!(matches!(judge(m, &[p]).verdict, Verdict::Silent | Verdict::Near));
    }
    /// Two apps play; the one the microphone hears is named.
    #[test]
    fn the_heard_source_is_named() {
        let (mic, played) = scene(None, 0.05, 30);
        let quiet = voice(8., 160., 99).iter().map(|v| v * 0.05).collect::<Vec<_>>();
        let (m, p) = window(&mic, &played, RATE);
        let q = &quiet[RATE - PRE_SAMPLES..];
        let j = judge(m, &[q, p]);
        assert_eq!(j.verdict, Verdict::Playback, "{j:?}");
        assert_eq!(j.source, Some(1));
    }
    /// Another talker in the room (not on any tap) while the output plays something else: not playback.
    #[test]
    fn unplayed_speech_is_not_playback() {
        let played = voice(8., 210., 7);
        let mut mic = voice(8., 150., 41).iter().map(|v| v * 0.1).collect::<Vec<_>>();
        add_noise(&mut mic, 0.0015, 5);
        let (m, p) = window(&mic, &played, RATE);
        assert!(matches!(judge(m, &[p]).verdict, Verdict::Near), "{:?}", judge(m, &[p]));
    }
    /// Short input and a played signal shorter than the window are handled.
    #[test]
    fn short_and_ragged_input() {
        let played = voice(2., 210., 7);
        assert_eq!(judge(&[0.1; 100], &[&played]).verdict, Verdict::Silent);
        let (mic, played) = scene(None, 0.05, 30);
        let (m, p) = window(&mic, &played, RATE);
        // The second half has no played audio to explain it: never called playback.
        let j = judge(m, &[&p[..p.len() / 2]]);
        assert_ne!(j.verdict, Verdict::Playback, "{j:?}");
    }
}
