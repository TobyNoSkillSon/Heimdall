//! CPU-only replay. Read finite mono16k from a pipe. Never log text, audio or prints.
use anyhow::{ensure, Result};
use listen::Recognizer;
use speakers::diar::Diarizer;
use std::io::{self, Read};
fn main() -> Result<()> {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).unwrap());
    let mode = std::env::args().nth(2).unwrap();
    let mut first_track = None::<String>;
    let mut d = None;
    let mut a = None;
    let mut sep = None;
    let mut input = io::stdin().lock();
    let mut models = heimdall_night::correction::Models::default();
    let mut store = speakers::identity::EnrollmentStore::default();
    let mut encoder = None;
    if matches!(mode.as_str(), "gate" | "direct") {
        let mut size = [0; 4];
        input.read_exact(&mut size)?;
        let n = u32::from_le_bytes(size) as usize;
        ensure!(n < 8 * 1024 * 1024, "profile size");
        let mut data = vec![0; n];
        input.read_exact(&mut data)?;
        let (profiles, owner): (
            speakers::identity::EnrollmentStore,
            Vec<speakers::embedding::Embedding>,
        ) = serde_json::from_slice(&data)?;
        store = profiles;
        for e in owner {
            store.enroll("Toby", e)?;
        }
    }
    loop {
        let mut size = [0; 4];
        input.read_exact(&mut size)?;
        let n = u32::from_le_bytes(size) as usize;
        if n == 0 {
            break;
        }
        ensure!(n <= 16000 * 90, "oversize");
        let mut bytes = vec![0; n * 4];
        input.read_exact(&mut bytes)?;
        let x: Vec<_> = bytes
            .chunks_exact(4)
            .map(|p| f32::from_le_bytes(p.try_into().unwrap()))
            .collect();
        ensure!(x.iter().all(|v| v.is_finite()), "invalid PCM");
        match mode.as_str() {
            "direct" => {
                use speakers::embedding::ReDimNet;
                if encoder.is_none(){encoder=Some(ReDimNet::load(&dir.join("speakers/ReDimNet2B6.onnx"))?);}
                let e=encoder.as_mut().unwrap().embed_short(&x)?;
                let user=store.names["Toby"].embeddings.iter().map(|q|q.cosine(&e)).reduce(f32::max);
                println!("{:?} {:?} {:?}",user,store.heimdall_similarity(&e).map(|p|p.1),store.identify(&e));
            }
            "gate" => {
                use std::io::Write;
                let input = heimdall_night::correction::Input {
                    region: heimdall_night::dataset::Region {
                        session: "fixture".into(),
                        source: "mic:fixture".into(),
                        start_ns: 0,
                        end_ns: n as u64 * 62500,
                        speakers: heimdall_night::correction::DETECT_MIC,
                        utterance_ids: vec!["fixture".into()],
                        audio: vec![],
                    },
                    start_ns: 0,
                    samples: x,
                    enrollments: store.clone(),
                };
                let r = match models.run(&dir, &input) {
                    Ok(r) => r,
                    Err(e) if e.to_string() == heimdall_night::correction::AMBIGUOUS_MIC => {
                        // Zero tracks, reason 2. Keep the next fixture aligned.
                        io::stdout().write_all(&[0,2])?;
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                let mut out = io::stdout().lock();
                out.write_all(&[r.tracks.len() as u8, u8::from(r.separation_seconds > 0.)])?;
                for t in r.tracks {
                    ensure!(t.samples.len() == n, "length mismatch");
                    eprintln!("decision {:?}",t.identity);
                    let name = match t.identity["Known"]["name"].as_str() {
                        Some("Toby")
                            if t.identity["Known"]["cosine"].as_f64().unwrap_or_default()
                                >= 0.60 =>
                        {
                            1
                        }
                        Some("Heimdall") => 2,
                        _ => 0,
                    };
                    out.write_all(&[name])?;
                    let bytes: Vec<_> = t.samples.into_iter().flat_map(f32::to_le_bytes).collect();
                    out.write_all(&bytes)?;
                }
            }
            "diar" => {
                if d.is_none() {
                    d = Some(Diarizer::load(
                        &dir.join("speakers/Nemotron-3-Diarization.q8_0.gguf"),
                        -1,
                    )?);
                }
                let mut stream = d.as_ref().unwrap().stream(16000)?;
                for c in x.chunks(7680) {
                    stream.push_f32(c)?;
                }
                stream.finish()?;
                println!("{}", serde_json::to_string(&stream.segments()?)?);
            }
            "asr" | "score-pair" => {
                if a.is_none() {
                    a = Some(listen::asr::Parakeet::load_backend(
                        &dir.join("parakeet-ultra"),
                        "cpu",
                    )?);
                }
                let transcript = a.as_mut().unwrap().transcribe(&x, 0)?;
                if mode == "asr" {
                    println!("{}", transcript.words.len());
                } else if let Some(first) = first_track.take() {
                    // After each pair, read a bounded length-prefixed JSON
                    // string pair of independently supplied references.
                    input.read_exact(&mut size)?;
                    let len = u32::from_le_bytes(size) as usize;
                    ensure!(len <= 65536, "oversize reference");
                    let mut data = vec![0; len];
                    input.read_exact(&mut data)?;
                    let refs: [String; 2] = serde_json::from_slice(&data)?;
                    ensure!(refs.iter().all(|r| r.chars().any(char::is_alphanumeric)), "missing reference");
                    use heimdall_night::metrics::{cpwer,wer};
                    let hyp = [first.as_str(), transcript.text.as_str()];
                    let matrix = refs.each_ref().map(|r| hyp.map(|h| wer(r,h)));
                    let best = cpwer([&refs[0],&refs[1]],hyp);
                    println!("{}",serde_json::json!({"by_reference_and_slot":matrix,"best":best}));
                } else {
                    first_track = Some(transcript.text);
                }
            }
            "split" => {
                use std::io::Write;
                if sep.is_none() {
                    sep = Some(heimdall_night::separator::Separator::load(
                        &dir.join("night/model.int8.onnx"),
                    )?);
                }
                for track in sep.as_mut().unwrap().separate(&x)? {
                    let bytes: Vec<_> = track.into_iter().flat_map(f32::to_le_bytes).collect();
                    io::stdout().write_all(&bytes)?;
                }
            }
            _ => anyhow::bail!("unknown phase"),
        }
    }
    ensure!(first_track.is_none(), "incomplete track pair");
    Ok(())
}
