use anyhow::Result;
use rubato::{FftFixedIn, Resampler};

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

fn downmix_into(dst: &mut Vec<f32>, interleaved: &[f32], channels: usize) {
    match channels {
        1 => dst.extend_from_slice(interleaved),
        2 => {
            dst.reserve(interleaved.len() / 2);
            for f in interleaved.chunks_exact(2) {
                dst.push((f[0] + f[1]) * 0.5);
            }
        }
        _ => {
            dst.reserve(interleaved.len() / channels);
            let denom = channels as f32;
            for f in interleaved.chunks_exact(channels) {
                dst.push(f.iter().sum::<f32>() / denom);
            }
        }
    }
}

struct Fourier {
    dsp: FftFixedIn<f32>,
    scratch: Vec<Vec<f32>>,
    /// Exact output frames per `block` when `block` is an exact multiple of `FftFixedIn`'s FFT unit.
    /// In that geometry `saved_frames` is always 0, so after one all-`+0.0` flush block the overlap
    /// buffer is exact zero and further all-`+0.0` blocks emit zeros without running FFTs.
    fixed_out: Option<usize>,
    quiescent: bool,
}

/// Anti-aliased FFT resampling with fixed blocks. Preserve input remainder across
/// callbacks; output_delay is compensated in the pipeline's timestamp origin.
pub(crate) struct MonoResampler {
    kind: Fourier,
    input: Vec<f32>,
    consumed: usize,
    block: usize,
    pub delay: usize,
    #[cfg(test)]
    fft_calls: usize,
}
impl MonoResampler {
    pub fn new(rate: u32) -> Result<Self> {
        let block = (rate as usize / 50).max(160);
        let dsp = FftFixedIn::<f32>::new(rate as usize, 16000, block, 1, 1)?;
        let delay = dsp.output_delay();
        let scratch = dsp.output_buffer_allocate(true);
        let g = gcd(rate as usize, 16000);
        let min_chunk_in = rate as usize / g;
        let expected_out = block
            .is_multiple_of(min_chunk_in)
            .then(|| (block / min_chunk_in) * (16000 / g));
        let fixed_out =
            expected_out.filter(|&n| n == dsp.output_frames_next() && n == dsp.output_frames_max());
        Ok(Self {
            kind: Fourier {
                dsp,
                scratch,
                fixed_out,
                quiescent: true,
            },
            input: Vec::new(),
            consumed: 0,
            block,
            delay,
            #[cfg(test)]
            fft_calls: 0,
        })
    }
    pub fn reset(&mut self) {
        self.input.clear();
        self.consumed = 0;
        {
            let Fourier { dsp, quiescent, .. } = &mut self.kind;
            dsp.reset();
            *quiescent = true;
        }
    }
    #[cfg(test)]
    pub fn fft_calls(&self) -> usize {
        self.fft_calls
    }
    #[cfg(test)]
    pub fn push(&mut self, interleaved: &[f32], channels: usize) -> Result<Vec<f32>> {
        let mut out = Vec::new();
        self.push_into(interleaved, channels, &mut out)?;
        Ok(out)
    }
    pub fn push_into(
        &mut self,
        interleaved: &[f32],
        channels: usize,
        out: &mut Vec<f32>,
    ) -> Result<()> {
        anyhow::ensure!(
            channels > 0 && interleaved.len().is_multiple_of(channels),
            "invalid channel layout"
        );
        let Fourier {
            dsp,
            scratch,
            fixed_out,
            quiescent,
        } = &mut self.kind;
        downmix_into(&mut self.input, interleaved, channels);
        while self.input.len() - self.consumed >= self.block {
            let samples = &self.input[self.consumed..self.consumed + self.block];
            let all_zero = fixed_out.is_some() && samples.iter().all(|s| s.to_bits() == 0);
            if all_zero && *quiescent {
                out.resize(out.len() + fixed_out.unwrap(), 0.0);
            } else {
                let (_, out_len) = dsp.process_into_buffer(&[samples], scratch, None)?;
                #[cfg(test)]
                {
                    self.fft_calls += 1;
                }
                out.extend_from_slice(&scratch[0][..out_len]);
                *quiescent = all_zero;
            }
            self.consumed += self.block;
        }
        if self.consumed > 0 {
            self.input.drain(..self.consumed);
            self.consumed = 0;
        }
        Ok(())
    }
    pub fn finish(&mut self, needed: usize) -> Result<Vec<f32>> {
        let Fourier {
            dsp,
            scratch,
            fixed_out,
            quiescent,
        } = &mut self.kind;
        let mut out = Vec::with_capacity(needed);
        let all_zero = fixed_out.is_some() && self.input.iter().all(|s| s.to_bits() == 0);
        if all_zero && *quiescent {
            let step = fixed_out.unwrap();
            let rounded = needed.max(step).div_ceil(step) * step;
            out.resize(rounded, 0.0);
        } else {
            let mut padded = vec![0.0f32; self.block];
            padded[..self.input.len()].copy_from_slice(&self.input);
            let (_, out_len) = dsp.process_into_buffer(&[padded.as_slice()], scratch, None)?;
            #[cfg(test)]
            {
                self.fft_calls += 1;
            }
            out.extend_from_slice(&scratch[0][..out_len]);
            *quiescent = all_zero;
            let zeros = vec![0.0f32; self.block];
            while out.len() < needed {
                if let (Some(step), true) = (*fixed_out, *quiescent) {
                    let rem = (needed - out.len()).div_ceil(step) * step;
                    out.resize(out.len() + rem, 0.0);
                    break;
                }
                let (_, out_len) = dsp.process_into_buffer(&[zeros.as_slice()], scratch, None)?;
                #[cfg(test)]
                {
                    self.fft_calls += 1;
                }
                out.extend_from_slice(&scratch[0][..out_len]);
                *quiescent = fixed_out.is_some();
            }
        }
        self.input.clear();
        self.consumed = 0;
        Ok(out)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn tone(rate: u32, hz: f32) -> Vec<f32> {
        (0..rate)
            .map(|i| (i as f32 * hz * std::f32::consts::TAU / rate as f32).sin())
            .collect()
    }
    fn baseline_fft_push(rate: u32, interleaved: &[f32], channels: usize) -> (Vec<f32>, usize) {
        let block = (rate as usize / 50).max(160);
        let mut dsp = FftFixedIn::<f32>::new(rate as usize, 16000, block, 1, 1).unwrap();
        let mono: Vec<f32> = interleaved
            .chunks_exact(channels)
            .map(|f| f.iter().sum::<f32>() / channels as f32)
            .collect();
        let mut out = Vec::new();
        let mut calls = 0usize;
        for chunk in mono.chunks_exact(block) {
            out.extend_from_slice(&dsp.process(&[chunk], None).unwrap()[0]);
            calls += 1;
        }
        (out, calls)
    }
    #[test]
    fn arbitrary_callback_boundaries_and_downmix() {
        let mono = tone(44100, 1000.);
        let stereo: Vec<_> = mono.iter().flat_map(|s| [*s, *s]).collect();
        let mut a = MonoResampler::new(44100).unwrap();
        let mut b = MonoResampler::new(44100).unwrap();
        let expected = a.push(&stereo, 2).unwrap();
        let mut actual = vec![];
        for c in stereo.chunks(254) {
            actual.extend(b.push(c, 2).unwrap());
        }
        assert_eq!(expected, actual);
        assert!((actual.len() as i32 - 16000).abs() < 1000);
        let rms = (actual
            .iter()
            .skip(a.delay + 160)
            .map(|v| v * v)
            .sum::<f32>()
            / (actual.len() - a.delay - 160) as f32)
            .sqrt();
        assert!((rms - 0.707).abs() < 0.02);
    }
    #[test]
    fn alias_is_suppressed_and_silence_stays_silent() {
        let mut r = MonoResampler::new(48000).unwrap();
        let high = r.push(&tone(48000, 12000.), 1).unwrap();
        assert!(
            high.iter().skip(r.delay + 320).map(|v| v * v).sum::<f32>() / (high.len() as f32)
                < 1e-5
        );
        let mut r = MonoResampler::new(16000).unwrap();
        assert!(r.push(&vec![0.; 3200], 1).unwrap().iter().all(|v| *v == 0.));
    }
    #[test]
    fn silence_skips_redundant_ffts_and_native_16k_retains_filter_and_delay() {
        // 1. 500 blocks (10 s) of 48 kHz stereo digital silence: 500 FFTs baseline vs 0 FFTs optimized.
        let silence_48k = vec![0.0f32; 500 * 960 * 2];
        let (base_out, base_ffts) = baseline_fft_push(48000, &silence_48k, 2);
        let mut opt = MonoResampler::new(48000).unwrap();
        let opt_out = opt.push(&silence_48k, 2).unwrap();
        assert_eq!(base_ffts, 500);
        assert_eq!(opt.fft_calls(), 0, "quiescent silence skips all FFTs");
        assert_eq!(opt_out, base_out, "exact output parity on 48 kHz silence");

        // 2. Active tone (2 blocks) -> 500 blocks silence -> active tone (2 blocks): overlap tail flushed exactly once.
        let mut mixed = Vec::new();
        let snippet: Vec<f32> = tone(48000, 440.).into_iter().take(2 * 960).collect();
        for s in &snippet {
            mixed.push(*s);
            mixed.push(*s * 0.5);
        }
        mixed.resize(mixed.len() + 500 * 960 * 2, 0.0);
        for s in &snippet {
            mixed.push(*s * 0.25);
            mixed.push(*s * 0.75);
        }
        let (base_mixed, base_mixed_ffts) = baseline_fft_push(48000, &mixed, 2);
        let mut opt_mixed = MonoResampler::new(48000).unwrap();
        let actual_mixed = opt_mixed.push(&mixed, 2).unwrap();
        assert_eq!(base_mixed_ffts, 504);
        assert_eq!(
            opt_mixed.fft_calls(),
            5,
            "2 active + 1 overlap-flush + 2 active = 5 FFTs vs 504 baseline (>100x)"
        );
        assert_eq!(
            actual_mixed, base_mixed,
            "exact sample-for-sample parity including overlap-add tail"
        );

        // 3. 16 kHz still uses the original filter, callback boundaries and group delay.
        let stereo_16k: Vec<f32> = (0..500 * 320)
            .flat_map(|i| {
                let v = (i as f32 * 0.01).sin();
                [v, v * 0.5]
            })
            .collect();
        let (expected_16k, baseline_calls) = baseline_fft_push(16000, &stereo_16k, 2);
        let mut opt_16k = MonoResampler::new(16000).unwrap();
        let actual_16k = opt_16k.push(&stereo_16k, 2).unwrap();
        assert_eq!(
            opt_16k.delay,
            FftFixedIn::<f32>::new(16000, 16000, 320, 1, 1)
                .unwrap()
                .output_delay()
        );
        assert_eq!(opt_16k.fft_calls(), baseline_calls);
        assert_eq!(actual_16k, expected_16k);

        // 4. reset() produces exact parity with a freshly constructed resampler.
        let mut reused = MonoResampler::new(48000).unwrap();
        let _ = reused.push(&snippet, 1).unwrap();
        reused.reset();
        let mut fresh = MonoResampler::new(48000).unwrap();
        assert_eq!(
            reused.push(&snippet, 1).unwrap(),
            fresh.push(&snippet, 1).unwrap()
        );
    }
}
