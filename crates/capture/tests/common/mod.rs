#![allow(dead_code)]
//! Shared PCM16 WAV reader and cosine similarity helper for `app_audio.rs` and `tap_onset.rs`.
use std::path::Path;

pub fn wav_mono(path: &Path, assert_48k_pcm16: bool) -> Vec<f32> {
    let bytes = std::fs::read(path).unwrap();
    if assert_48k_pcm16 {
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
    }
    let mut pos = 12;
    let mut channels = 0;
    while pos + 8 <= bytes.len() {
        let n = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let data = &bytes[pos + 8..pos + 8 + n];
        match &bytes[pos..pos + 4] {
            b"fmt " => {
                if assert_48k_pcm16 { assert_eq!(u16::from_le_bytes(data[..2].try_into().unwrap()), 1); }
                channels = u16::from_le_bytes(data[2..4].try_into().unwrap()) as usize;
                if assert_48k_pcm16 {
                    assert_eq!(u32::from_le_bytes(data[4..8].try_into().unwrap()), 48000);
                    assert_eq!(u16::from_le_bytes(data[14..16].try_into().unwrap()), 16);
                }
            }
            b"data" => {
                return data.chunks_exact(channels * 2).map(|frame| {
                    frame.as_chunks::<2>().0.iter().map(|s| i16::from_le_bytes(*s) as f32 / 32768.).sum::<f32>() / channels as f32
                }).collect()
            }
            _ => {}
        }
        pos += 8 + n + n % 2;
    }
    panic!("missing PCM");
}

pub fn similarity(a: &[f32], b: &[f32]) -> f64 {
    let (mut dot, mut aa, mut bb) = (0., 0., 0.);
    for (&x, &y) in a.iter().zip(b) {
        let (x, y) = (x as f64, y as f64);
        dot += x * y;
        aa += x * x;
        bb += y * y;
    }
    dot / (aa * bb).sqrt().max(1e-30)
}
