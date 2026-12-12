//! The embedder's in-memory path writes no temporary file (SSD-write bug note 2026-12-08T00-06-09 item 2; until 8 Dec
//! every screen frame was a 4 MB temporary PNG and every audio part a temporary `.f32`). Its own test binary: it points
//! `TMPDIR` at a watched folder before anything else runs. A scripted worker speaks the framed protocol and, at every
//! request, lists that folder while the request is in flight, which is when the old temporary files existed.
#![cfg(target_os = "macos")]
use anyhow::Result;
use heimdall_archive::{
    audio, embedding::{self, MlxEmbedder, MODEL_VERSION}, store,
    timeline::{self, recording::{Context, Observation}, Embedder, ScreenChange, Search},
    video, Journal,
};
use rusqlite::params;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const S: u64 = 1_000_000_000;
const WALL: u64 = 1_800_000_000_000_000_000;

const FRAMED_WORKER: &str = r#"import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
version = open(os.path.join(here, "version.txt")).read()
log = open(os.path.join(here, "log.jsonl"), "a")
stdin = sys.stdin.buffer
while True:
    line = stdin.readline()
    if not line:
        break
    r = json.loads(line)
    blobs = [stdin.read(n) for n in r.get("blobs", [])]
    items = r.get("items") or [r.get("inputs", [])]
    parts = [{k: v for k, v in p.items() if k != "text"} for item in items for i in item for p in i["parts"]]
    log.write(json.dumps({"op": r.get("op", "embed"), "tmp": sorted(os.listdir(os.environ["TMPDIR"])), "parts": parts,
                          "blobs": [len(b) for b in blobs]}) + "\n"); log.flush()
    v = [0.0] * 768; v[1] = 1.0
    o = {"id": r["id"], "model_id": "google/embeddinggemma-2", "model_version": version, "runtime": "framed-fake"}
    if r.get("op") == "batch":
        o["vectors"] = [v for _ in r["items"]]; o["errors"] = [None for _ in r["items"]]
    elif r.get("op") is None:
        o["vector"] = v
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
"#;

fn python() -> PathBuf {
    let path = std::env::var_os("HEIMDALL_TEST_PYTHON").map(PathBuf::from).unwrap_or_else(|| {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .filter(|d| d != std::path::Path::new("/usr/bin"))
            .map(|d| d.join("python3"))
            .find(|p| p.is_file())
            .unwrap_or_default()
    });
    assert!(path.is_file(), "fake embedding worker needs a Python: set HEIMDALL_TEST_PYTHON or put python3 on PATH (found {})", path.display());
    // A wrapper script cannot be a shebang interpreter: use the binary it runs.
    let out = std::process::Command::new(&path).args(["-I", "-c", "import sys; print(sys.executable)"]).output().expect("run the test Python");
    let real = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    assert!(real.is_file(), "{} names no interpreter: {:?}", path.display(), out);
    real
}
fn fake_models(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let models = dir.join("models");
    let native = models.join("embeddinggemma2/native");
    std::fs::create_dir_all(&native).unwrap();
    std::fs::create_dir_all(models.join("embeddinggemma2/weights")).unwrap();
    std::fs::write(models.join("embeddinggemma2/weights/model.safetensors"), b"").unwrap();
    std::fs::write(native.join("mlx.metallib"), b"").unwrap();
    std::fs::write(native.join("version.txt"), MODEL_VERSION).unwrap();
    let worker = native.join("heimdall-embedding-worker");
    std::fs::write(&worker, format!("#!{} -I\n{FRAMED_WORKER}", python().display())).unwrap();
    std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o755)).unwrap();
    models
}

/// A recorded screen (HEVC, two settled states) and a recorded utterance with its audio, in one archive.
fn archive(root: &Path) -> Result<()> {
    // Screen: as `screen_chunks.rs` records it.
    let writer = video::Writer::open(&root.join("session-screen"))?;
    let geometry = video::Geometry { display: 1, x: 0., y: 0., width: 128, height: 72 };
    let mut encoder = video::native::Encoder::new(128, 72, 5, 0.8)?;
    let mut id = 0;
    for (i, ns) in [0, S / 5, 2 * S / 5, 3 * S / 5, 4 * S / 5, S, 3 * S, 3 * S + S / 5].into_iter().enumerate() {
        let rgb: Vec<u8> = (0..128 * 72).flat_map(|p| [(i * 30) as u8, (p % 128 * 2) as u8, (p / 128 * 3) as u8]).collect();
        let (format, sample) = encoder.encode(&rgb, ns, ns + S / 5)?;
        if id == 0 { id = writer.begin(&geometry, &format, ns, 1, 5)?; }
        let context = Context { app: Some("browser".into()), window_title: "page".into(), window_id: Some(1) };
        let observation = matches!(ns, 0 | 400_000_000).then(|| Observation { context, change: ScreenChange::VisualChange });
        writer.append_screen(id, &sample, observation.as_ref())?;
    }
    writer.close(id)?;
    // Audio: as `timeline.rs`'s loader test records it.
    let db = store::open(root)?;
    let journal = Journal::open(&root.join("session-audio"))?;
    let sid = journal.session_id();
    let seg = store::create_segment(&db, sid, "capture", WALL, 0, "native")?;
    db.execute("INSERT INTO sources VALUES(?1,'process:call',?2,0,NULL)", params![seg, json!({"kind":{"Process":{"bundle_id":"helper","owner":{"bundle_id":"com.hnc.Discord"}}}}).to_string()])?;
    let words = ["a", "recorded", "phrase"].iter().enumerate().map(|(i, w)| json!({"text": w, "start_ns": S + i as u64 * 100_000_000, "end_ns": S + (i as u64 + 1) * 100_000_000})).collect::<Vec<_>>();
    db.execute("INSERT OR REPLACE INTO utterances(session,id,wall_ms,source_id,speaker,start_ns,end_ns,text,words) VALUES(?1,'media',?2,'process:call','User',?3,?4,'a recorded phrase',?5)",
        params![sid, ((WALL + 3 * S) / 1_000_000) as i64, S as i64, (3 * S) as i64, serde_json::to_string(&words)?])?;
    timeline::utterance(&db, sid, "media")?;
    let pcm = [0.25f32, 0.75].repeat(2 * 16000);
    let object = audio::put_hot(&db, 16000, 2, &pcm)?;
    db.execute("INSERT INTO blocks(segment,source_id,host_ns,rate,channels,frames,codec,discontinuity,object_id,wall_ns) VALUES(?1,'process:call',?2,16000,2,32000,'native-ref',0,?3,?4)",
        params![seg, S as i64, object, (WALL + S) as i64])?;
    Ok(())
}

#[test]
fn the_in_memory_path_writes_no_temporary_file() -> Result<()> {
    let base = tempfile::tempdir()?;
    let watched = base.path().join("tmpdir");
    std::fs::create_dir_all(&watched)?;
    // SAFETY: first statement after the folders exist, in a test binary with this single test: no other thread reads
    // the environment yet. `tempfile` and the worker (inherited) both follow TMPDIR.
    unsafe { std::env::set_var("TMPDIR", &watched); }
    assert_eq!(std::env::temp_dir(), watched);
    let root = base.path().join("archive");
    std::fs::create_dir_all(&root)?;
    archive(&root)?;
    let models = fake_models(base.path());
    let db = store::open(&root)?;
    let chunks = timeline::search(&db, &Search { limit: 100, ..Default::default() })?;
    let screens: Vec<_> = chunks.iter().filter(|c| c.kind == "screen").cloned().collect();
    let speech: Vec<_> = chunks.iter().filter(|c| c.kind == "speech_audio").cloned().collect();
    assert!(screens.len() >= 2 && !speech.is_empty(), "fixture: {} screens, {} speech", screens.len(), speech.len());
    let mut provider = MlxEmbedder::new(&models);
    // A batch of screens, a single speech chunk, and the v2 batch API with a full-resolution frame and samples.
    for result in provider.embed_many_while(&root, &screens, &mut || true) { result?; }
    provider.embed_while(&root, &speech[0], &mut || true)?;
    let frame: Vec<u8> = (0..3456 * 2234 * 3).map(|i| (i % 249) as u8).collect();
    let items = vec![
        vec![embedding::Input { parts: vec![embedding::Part::frame(3456, 2234, &frame)?], query: false, weight: 1. }],
        vec![embedding::Input { parts: vec![embedding::Part::Pcm { samples: std::sync::Arc::new(vec![0.1; 16000 * 20]) },
            embedding::Part::Text { text: "words timed inside".into() }], query: false, weight: 1. }],
    ];
    let batch = provider.embed_batch(items, &mut || true);
    assert_eq!(batch.len(), 2);
    for item in &batch {
        let item = item.as_ref().unwrap();
        assert_eq!(item.runtime, "framed-fake:batch2:media-memory");
        assert_eq!(item.vector.len(), embedding::DIMENSIONS);
    }
    provider.unload();

    let log: Vec<Value> = std::fs::read_to_string(models.join("embeddinggemma2/native/log.jsonl"))?.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(log.len(), 3, "{log:?}");
    for request in &log {
        assert_eq!(request["tmp"], json!([]), "a file in TMPDIR while the worker read the request: {request}");
        for part in request["parts"].as_array().unwrap() {
            assert!(part.get("path").is_none(), "a file part: {part}");
        }
    }
    let parts = |n: usize| log[n]["parts"].as_array().unwrap().clone();
    // Screens: model-size RGB, the 280-token size of a 128×72 frame (`Media.targetSize`), one blob each.
    let screen_parts: Vec<_> = parts(0).into_iter().filter(|p| p["type"] == "image").collect();
    assert_eq!(screen_parts.len(), screens.len());
    for p in &screen_parts { assert_eq!((p["width"].as_u64(), p["height"].as_u64()), (Some(1056), Some(576))); }
    assert!(log[0]["blobs"].as_array().unwrap().iter().all(|n| n.as_u64() == Some(1056 * 576 * 3)));
    // Speech: mono 16 kHz samples (2 s of stereo at 16 kHz → 32,000 samples, 4 bytes each).
    assert!(parts(1).iter().any(|p| p["type"] == "audio" && p["blob"].is_u64()));
    assert_eq!(log[1]["blobs"], json!([2 * 16000 * 4]));
    // The v2 call: a 3456×2234 frame arrives as 960×624.
    assert_eq!(log[2]["op"], "batch");
    assert_eq!((parts(2)[0]["width"].as_u64(), parts(2)[0]["height"].as_u64()), (Some(960), Some(624)));
    assert_eq!(log[2]["blobs"], json!([960 * 624 * 3, 16000 * 20 * 4]));
    assert!(std::fs::read_dir(&watched)?.next().is_none(), "TMPDIR is empty afterwards");
    Ok(())
}
