//! Lab check of `capture::playback_match` on archived audio (bug note 2026-11-27T19-36-02). Ignored: it needs a
//! read-only copy of an archive store (never the live one) and a cases file.
//!
//! ```sh
//! HEIMDALL_ECHO_LAB_SESSION=<copy of the store>/<session-name> HEIMDALL_ECHO_LAB_CASES=cases.tsv \
//!   cargo test -p capture --test playback_match_lab -- --ignored --nocapture
//! ```
//!
//! `cases.tsv`: `label \t mic source \t played sources (comma-separated) \t context_from_ns \t from_ns \t to_ns`.
//! Prints one JSON line per case: the label, the verdict and its measures.
use capture::playback_match::{judge_from, PRE_SAMPLES, RATE};
use std::path::Path;

/// The source's audio over [from, to) on the host clock as 16 kHz mono, silence where nothing was archived.
fn span(session: &Path, source: &str, from: u64, to: u64) -> anyhow::Result<Vec<f32>> {
    let view = heimdall_archive::View::session(session)?;
    view.capture_span(source, from, to)?;
    let rows: Vec<(i64, i64)> = view
        .db
        .prepare("SELECT id,host_ns FROM temp.blocks WHERE source_id=?1 ORDER BY host_ns")?
        .query_map([source], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut cache = heimdall_archive::audio::ObjectCache::default();
    let mut native: Vec<f32> = vec![];
    let mut rate = 0u32;
    for (row, ns) in rows {
        let pcm = heimdall_archive::audio::read_block_cached(&view.db, row, &mut cache)?;
        if rate == 0 {
            rate = pcm.rate;
            native = vec![0.; ((to - from) as u128 * rate as u128 / 1_000_000_000) as usize];
        }
        anyhow::ensure!(pcm.rate == rate, "rate changed within the span");
        let ch = pcm.channels as usize;
        let at = (ns as i128 - from as i128) * rate as i128 / 1_000_000_000;
        for (k, frame) in pcm.samples.chunks(ch).enumerate() {
            let i = at + k as i128;
            if i >= 0 && (i as usize) < native.len() {
                native[i as usize] = frame.iter().sum::<f32>() / ch as f32;
            }
        }
    }
    let want = ((to - from) / 62_500) as usize;
    if rate == 0 {
        return Ok(vec![0.; want]);
    }
    let mut out = heimdall_archive::audio::mono_16k(&native, rate, 1)?;
    out.resize(want, 0.);
    Ok(out)
}

#[test]
#[ignore = "needs a copy of an archive store and a cases file"]
fn archived_cases() -> anyhow::Result<()> {
    let session = std::env::var("HEIMDALL_ECHO_LAB_SESSION")?;
    let cases = std::fs::read_to_string(std::env::var("HEIMDALL_ECHO_LAB_CASES")?)?;
    let session = Path::new(&session);
    for line in cases.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')) {
        let f: Vec<&str> = line.split('\t').collect();
        anyhow::ensure!(f.len() == 6, "bad case line: {line}");
        let (label, mic_id, played_ids) = (f[0], f[1], f[2]);
        let (context, from, to): (u64, u64, u64) = (f[3].parse()?, f[4].parse()?, f[5].parse()?);
        let pre_ns = PRE_SAMPLES as u64 * 1_000_000_000 / RATE as u64;
        let mic = span(session, mic_id, context, to)?;
        let mut played = vec![];
        for id in played_ids.split(',').filter(|s| !s.is_empty()) {
            let mut p = span(session, id, context - pre_ns, to)?;
            p.resize(PRE_SAMPLES + mic.len(), 0.);
            played.push(p);
        }
        let refs: Vec<&[f32]> = played.iter().map(|p| p.as_slice()).collect();
        let judged = ((from - context) / 62_500) as usize;
        let t = std::time::Instant::now();
        let m = judge_from(&mic, &refs, judged);
        let rms = |x: &[f32]| (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt();
        println!(
            "{}",
            serde_json::json!({"label":label,"verdict":m.verdict,"correlation":m.correlation,"lag_ms":m.lag_ms,"voiced":m.voiced,
                "explained":m.explained,"near_ms":m.near_ms,"certain":m.certain(),"source":m.source.map(|i| played_ids.split(',').nth(i)),
                "mic_rms":rms(&mic[judged.min(mic.len())..]),"played_rms":played.iter().map(|p| rms(p)).collect::<Vec<_>>(),
                "ms":t.elapsed().as_secs_f64() * 1e3})
        );
    }
    Ok(())
}
