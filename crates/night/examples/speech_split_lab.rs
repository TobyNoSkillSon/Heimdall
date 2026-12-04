//! Lab replay for the speech-split helper (bug notes 2026-12-01T19-19-42 and 2026-12-01T19-20-47): feeds two-speaker
//! overlaps from recorded audio through the real helper protocol (`correction::Client` -> `correction::helper`, the
//! same code Heimdall's `--speech-split-helper` runs), saves every track and identity for an equivalence check, and
//! reads the helper's own kernel energy and CPU counters (`proc_pid_rusage`, no admin rights) before it exits.
//!
//! ```text
//! speech_split_lab MODELS RECORDING.wav RECORDING.rttm OUT_DIR JOBS
//! ```
//! Jobs mirror production: each owns one stretch where exactly two speakers overlap (at most six seconds) plus one
//! second of context either side. The models directory holds `night/model.int8.onnx` and `speakers/ReDimNet2B6.onnx`.
use anyhow::{ensure, Context, Result};
use heimdall_night::correction::{Client, Input};
use speakers::embedding::VoiceEncoder;
use std::{collections::BTreeMap, path::PathBuf, time::Instant};

const NS: u64 = 1_000_000_000;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let first = args.next().context("usage: MODELS RECORDING.wav RECORDING.rttm OUT_DIR JOBS")?;
    if first == "--speech-split-helper" {
        return heimdall_night::correction::helper(PathBuf::from(args.next().context("models")?));
    }
    let models = PathBuf::from(first);
    let wav = PathBuf::from(args.next().context("recording")?);
    let rttm = PathBuf::from(args.next().context("rttm")?);
    let out = PathBuf::from(args.next().context("out dir")?);
    let jobs: usize = args.next().context("jobs")?.parse()?;
    ensure!(!out.exists(), "out dir must be new");
    std::fs::create_dir_all(&out)?;

    let mut reader = hound::WavReader::open(&wav)?;
    let spec = reader.spec();
    ensure!(spec.sample_rate == 16000 && spec.channels == 1, "16 kHz mono recording needed");
    let audio: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Int => reader.samples::<i32>().map(|s| s.map(|v| v as f32 / (1i64 << (spec.bits_per_sample - 1)) as f32)).collect::<Result<_, _>>()?,
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<_, _>>()?,
    };
    // Speaker turns from the RTTM: (start, end, speaker).
    let mut turns = vec![];
    for line in std::fs::read_to_string(&rttm)?.lines() {
        let f: Vec<_> = line.split_whitespace().collect();
        if f.first() != Some(&"SPEAKER") || f.len() < 8 { continue; }
        let start = (f[3].parse::<f64>()? * 1e9) as u64;
        let end = start + (f[4].parse::<f64>()? * 1e9) as u64;
        turns.push((start, end, f[7].to_owned()));
    }
    // Spans where exactly two speakers are active, merged while the pair holds, cut into six-second jobs.
    let mut edges: Vec<u64> = turns.iter().flat_map(|t| [t.0, t.1]).collect();
    edges.sort();
    edges.dedup();
    let mut spans: Vec<(u64, u64, Vec<String>)> = vec![];
    for w in edges.windows(2) {
        let mid = w[0] + (w[1] - w[0]) / 2;
        let mut active: Vec<_> = turns.iter().filter(|t| t.0 <= mid && t.1 > mid).map(|t| t.2.clone()).collect();
        active.sort();
        active.dedup();
        if active.len() != 2 { continue; }
        match spans.last_mut() {
            Some(last) if last.1 == w[0] && last.2 == active => last.1 = w[1],
            _ => spans.push((w[0], w[1], active)),
        }
    }
    let total = audio.len() as u64 * NS / 16000;
    let mut regions = vec![];
    for (mut a, end, _) in spans {
        while a < end && regions.len() < jobs {
            let b = (a + 6 * NS).min(end);
            if a >= NS && b + NS <= total && b - a >= 40_000_000 { regions.push((a, b)); }
            a = b;
        }
    }
    ensure!(regions.len() == jobs, "only {} overlap regions in the recording", regions.len());

    // Two enrolled voices so identities carry cosines the equivalence check can compare.
    let mut store = speakers::identity::EnrollmentStore::uncalibrated();
    {
        let mut encoder = speakers::embedding::ReDimNet::load(&models.join("speakers/ReDimNet2B6.onnx"))?;
        let mut names = BTreeMap::new();
        for (start, end, who) in &turns {
            if names.len() == 2 { break; }
            if end - start >= 3 * NS && !names.contains_key(who) {
                let s = (*start * 16000 / NS) as usize;
                let e = (*end * 16000 / NS) as usize;
                names.insert(who.clone(), encoder.embed(&audio[s..e])?);
            }
        }
        for (who, embedding) in names { store.enroll(&who, embedding)?; }
    }

    let exe = std::env::current_exe()?;
    let mut client = Client::start(&exe, &models)?;
    let pid = client.pid();
    let began = Instant::now();
    let mut results = vec![];
    for (i, (a, b)) in regions.iter().enumerate() {
        let from = a - NS;
        let samples = audio[(from * 16000 / NS) as usize..((b + NS) * 16000 / NS) as usize].to_vec();
        let input = Input {
            region: heimdall_night::dataset::Region { session: "lab".into(), source: "lab".into(), start_ns: *a, end_ns: *b, speakers: 2, utterance_ids: vec![], audio: vec![] },
            start_ns: from,
            samples,
            enrollments: store.clone(),
        };
        let at = Instant::now();
        let output = client.run(&input)?;
        let mut identities = vec![];
        for (slot, track) in output.tracks.iter().enumerate() {
            let bytes: Vec<u8> = track.samples.iter().flat_map(|v| v.to_le_bytes()).collect();
            std::fs::write(out.join(format!("job{i:02}-slot{slot}.f32")), bytes)?;
            identities.push(track.identity.clone());
        }
        let row = serde_json::json!({"job":i,"owned_start_ns":a,"owned_end_ns":b,"input_samples":input.samples.len(),"identities":identities,"cpu_seconds":output.cpu_seconds,"separation_seconds":output.separation_seconds,"service_seconds":output.total_seconds,"wall_seconds":at.elapsed().as_secs_f64()});
        eprintln!("{row}");
        results.push(row);
    }
    let wall = began.elapsed().as_secs_f64();
    let usage = rusage(pid)?;
    drop(client);
    let report = serde_json::json!({"jobs":results,"wall_seconds":wall,"helper":usage,"owned_seconds":regions.iter().map(|(a,b)|(b-a) as f64/1e9).sum::<f64>()});
    std::fs::write(out.join("report.json"), serde_json::to_vec_pretty(&report)?)?;
    println!("{}", serde_json::to_string(&report["helper"])?);
    Ok(())
}

/// The helper's lifetime counters from the kernel (`rusage_info_v6`, own child, no privileges needed).
fn rusage(pid: u32) -> Result<serde_json::Value> {
    #[repr(C)]
    struct V6 {
        uuid: [u8; 16],
        fields: [u64; 56],
    }
    extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut V6) -> i32;
        fn mach_timebase_info(info: *mut [u32; 2]) -> i32;
    }
    let mut v = V6 { uuid: [0; 16], fields: [0; 56] };
    ensure!(unsafe { proc_pid_rusage(pid as i32, 6, &mut v) } == 0, "proc_pid_rusage failed");
    let mut tb = [0u32; 2];
    unsafe { mach_timebase_info(&mut tb) };
    let secs = |t: u64| t as f64 * tb[0] as f64 / tb[1] as f64 / 1e9;
    // Field order after the uuid, from <sys/resource.h>.
    let f = |i: usize| v.fields[i];
    Ok(serde_json::json!({
        "user_seconds": secs(f(0)), "system_seconds": secs(f(1)),
        "pkg_idle_wakeups": f(2), "interrupt_wakeups": f(3),
        "cpu_seconds_background_qos": secs(f(20)),
        "lifetime_max_footprint_mib": f(28) as f64 / 1048576.0,
        "instructions": f(29), "cycles": f(30),
        "user_ptime_seconds": secs(f(36)), "system_ptime_seconds": secs(f(37)),
        "energy_joules": f(40) as f64 / 1e9, "p_core_energy_joules": f(41) as f64 / 1e9,
    }))
}
