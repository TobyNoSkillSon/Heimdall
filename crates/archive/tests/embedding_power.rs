#![cfg(target_os = "macos")]
use anyhow::Result;
use heimdall_archive::{
    embed_v2::{self, Embedder as V2Embedder, Kind},
    embedding::{Input, MlxEmbedder, MODEL_VERSION},
    embedding_power::{Backend, EFFICIENCY, LIVE_AC, PowerMode, SPEED, Shape},
};
use serde_json::Value;
use std::path::{Path, PathBuf};

const WORKER: &str = r#"import json, os, sys, time
here = os.path.dirname(os.path.abspath(__file__))
version = open(os.path.join(here, "version.txt")).read()
refuse = os.path.exists(os.path.join(here, "refuse-mode"))
has_ane = os.path.exists(os.path.join(here, "enable-ane"))
crash = os.path.exists(os.path.join(here, "crash-on-embed"))
delay_ms = int(open(os.path.join(here, "delay-ms")).read()) if os.path.exists(os.path.join(here, "delay-ms")) else 0
log = open(os.path.join(here, "log.jsonl"), "a")
shape = {"rows": 8, "tokens": 8192, "vision_rows": 4, "pipelined": False}
cache_mb = 256
backend = "gpu"
stdin = sys.stdin.buffer
while True:
    line = stdin.readline()
    if not line:
        break
    r = json.loads(line)
    [stdin.read(n) for n in r.get("blobs", [])]
    op = r.get("op", "embed")
    t_in = time.monotonic()
    v = [0.0] * 768; v[1] = 1.0
    o = {"id": r["id"], "model_id": "google/embeddinggemma-2", "model_version": version, "runtime": "power-fake"}
    if os.path.exists(os.path.join(here, "pause-" + op)):
        log.write(json.dumps({"op": op, "items": len(r.get("items") or [0])}) + "\n"); log.flush()
        sys.exit(75)
    if op == "mode" and refuse:
        o["error"] = "unsupported op"
    elif op == "mode":
        shape.update({k: r[k] for k in shape if k in r})
        if "cache_mb" in r:
            cache_mb = r["cache_mb"]
        if "backend" in r:
            backend = "ane" if (r["backend"] == "ane" and has_ane) else "gpu"
        o["throughput"] = shape
        o["cache_limit_bytes"] = cache_mb << 20
        o["backend"] = backend
    elif crash:
        os.kill(os.getpid(), 9)
    elif op == "batch":
        if delay_ms:
            time.sleep(delay_ms / 1000.0)
        if len(r["items"]) > shape["rows"]:
            o["error"] = "too many items"
        else:
            o["vectors"] = [v for _ in r["items"]]; o["errors"] = [None for _ in r["items"]]
    else:
        if delay_ms:
            time.sleep(delay_ms / 1000.0)
        o["vector"] = v
    t_out = time.monotonic()
    log.write(json.dumps({"op": op, "items": len(r.get("items") or [0]), "shape": dict(shape), "cache_mb": cache_mb, "backend": backend, "t_in": t_in, "t_out": t_out}) + "\n"); log.flush()
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
"#;

const TEST_SPEED: Shape = Shape { rows: 3, tokens: 16384, vision_rows: 8, pipelined: true, cache_mb: 2048, backend: Backend::Gpu, half_duty: false };
const GPU_EFFICIENCY: Shape = Shape { half_duty: true, ..Shape::DEFAULT };

fn python() -> PathBuf {
    if let Some(p) = std::env::var_os("HEIMDALL_TEST_PYTHON").map(PathBuf::from) {
        assert!(p.is_file(), "fake embedding worker needs a Python: set HEIMDALL_TEST_PYTHON (looked for {})", p.display());
        return p;
    }
    for cand in ["/opt/homebrew/bin/python3", "/usr/local/bin/python3", "/usr/bin/python3"] {
        let p = PathBuf::from(cand);
        if p.is_file() { return p; }
    }
    panic!("fake embedding worker needs a Python: set HEIMDALL_TEST_PYTHON");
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
    std::fs::write(&worker, format!("#!{} -I\n{WORKER}", python().display())).unwrap();
    std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o755)).unwrap();
    models
}
fn log(models: &Path) -> Vec<(String, u64)> {
    let text = std::fs::read_to_string(models.join("embeddinggemma2/native/log.jsonl")).unwrap_or_default();
    // Truncate, not remove: the running worker keeps the file open for appending.
    std::fs::write(models.join("embeddinggemma2/native/log.jsonl"), b"").unwrap();
    text.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).map(|r| (r["op"].as_str().unwrap().to_owned(), r["items"].as_u64().unwrap())).collect()
}
fn texts(n: usize) -> Vec<Vec<Input>> { (0..n).map(|i| vec![Input::text(&format!("line {i}"), false)]).collect() }
fn ok(results: Vec<Result<heimdall_archive::embedding::Embedded>>) -> Vec<String> {
    results.into_iter().map(|r| r.unwrap().runtime).collect()
}
fn op(name: &str, items: u64) -> (String, u64) { (name.to_owned(), items) }

#[test]
fn live_work_uses_ane_on_both_ac_and_battery_and_gpu_fast_is_for_bulk_only() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let models = fake_models(dir.path());
    std::fs::write(models.join("embeddinggemma2/native/enable-ane"), b"")?;

    // Live on AC: ANE default (rows=8 for b8_l64, unpaced GPU fallback).
    let mut provider = MlxEmbedder::new(&models).with_power(|| PowerMode::Speed, EFFICIENCY, TEST_SPEED);
    ok(provider.embed_batch(texts(8), &mut || true));
    assert_eq!(log(&models), vec![op("mode", 1), op("batch", 8)]);
    assert_eq!(provider.shape(), LIVE_AC);
    assert_eq!(provider.power_mode(), Some(PowerMode::Speed));

    // Bulk on AC (backfill / re-index): switches to GPU fast mode (TEST_SPEED: 3 rows/call -> 3 + 3 + 1).
    provider.set_bulk(true);
    let runtimes = ok(provider.embed_batch(texts(7), &mut || true));
    assert_eq!(log(&models), vec![op("mode", 1), op("batch", 3), op("batch", 3), op("embed", 1)]);
    assert_eq!(runtimes[0], "power-fake:batch3:media-none");
    assert_eq!(provider.shape(), TEST_SPEED);
    // Same bulk mode again: no second mode request.
    ok(provider.embed_batch(texts(3), &mut || true));
    assert_eq!(log(&models), vec![op("batch", 3)]);

    // Leaving bulk returns to live ANE on AC.
    provider.set_bulk(false);
    ok(provider.embed_batch(texts(8), &mut || true));
    assert_eq!(log(&models), vec![op("mode", 1), op("batch", 8)]);
    assert_eq!(provider.shape(), LIVE_AC);

    // Unplugged (live on battery): worker-side ANE fields match LIVE_AC, so NO extra mode request is needed!
    let mut provider = provider.with_power(|| PowerMode::Efficiency, EFFICIENCY, TEST_SPEED);
    ok(provider.embed_batch(texts(8), &mut || true));
    assert_eq!(log(&models), vec![op("batch", 8)]);
    assert_eq!(provider.shape(), EFFICIENCY);

    // Restarted worker in bulk mode gets the GPU fast shape anew.
    provider.unload();
    let mut provider = provider.with_power(|| PowerMode::Speed, EFFICIENCY, TEST_SPEED);
    provider.set_bulk(true);
    ok(provider.embed_batch(texts(2), &mut || true));
    assert_eq!(log(&models), vec![op("mode", 1), op("batch", 2)]);
    provider.unload();
    Ok(())
}

#[test]
fn an_unloaded_worker_gets_the_bulk_shape_again() {
    // Review of 12 Dec: `stop` kept the old shape, so the host sent 32 rows to a fresh 8-row worker.
    let dir = tempfile::tempdir().unwrap();
    let models = fake_models(dir.path());
    let mut provider = MlxEmbedder::new(&models).with_power(|| PowerMode::Speed, Shape::DEFAULT, TEST_SPEED);
    provider.set_bulk(true);
    ok(provider.embed_batch(texts(3), &mut || true));
    assert_eq!(log(&models), vec![op("mode", 1), op("batch", 3)]);
    provider.unload();
    assert_eq!(provider.shape(), Shape::DEFAULT);
    ok(provider.embed_batch(texts(3), &mut || true));
    assert_eq!(log(&models), vec![op("mode", 1), op("batch", 3)]);
    provider.unload();
}

#[test]
fn a_mode_reply_does_not_reset_the_crash_count() {
    // Review of 12 Dec: a fresh worker answers the mode request without model work; counting that as a success kept
    // a worker that crashes on every batch out of safe mode for good.
    let dir = tempfile::tempdir().unwrap();
    let models = fake_models(dir.path());
    std::fs::write(models.join("embeddinggemma2/native/crash-on-embed"), b"").unwrap();
    let mut provider = MlxEmbedder::new(&models).with_power(|| PowerMode::Speed, Shape::DEFAULT, TEST_SPEED);
    provider.set_bulk(true);
    for _ in 0..2 {
        assert!(provider.embed_batch(texts(3), &mut || true).iter().all(|r| r.is_err()));
    }
    assert!(provider.safe_mode(), "two crashed batches in a row start safe mode");
}

#[test]
fn single_items_also_leave_bulk_mode() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let models = fake_models(dir.path());
    let mut provider = MlxEmbedder::new(&models).with_power(|| PowerMode::Speed, GPU_EFFICIENCY, TEST_SPEED);
    provider.set_bulk(true);
    ok(provider.embed_batch(texts(1), &mut || true));
    assert_eq!(log(&models), vec![op("mode", 1), op("embed", 1)]);
    provider.set_bulk(false);
    let mut provider = provider.with_power(|| PowerMode::Efficiency, GPU_EFFICIENCY, TEST_SPEED);
    ok(provider.embed_batch(texts(8), &mut || true));
    assert_eq!(log(&models), vec![op("mode", 1), op("batch", 8)]);
    assert_eq!(provider.shape(), GPU_EFFICIENCY);
    provider.unload();
    Ok(())
}

#[test]
fn an_older_worker_that_refuses_the_mode_keeps_its_default() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let models = fake_models(dir.path());
    std::fs::write(models.join("embeddinggemma2/native/refuse-mode"), b"")?;
    let mut provider = MlxEmbedder::new(&models).with_power(|| PowerMode::Speed, Shape::DEFAULT, Shape { rows: 32, ..TEST_SPEED });
    provider.set_bulk(true);
    let runtimes = ok(provider.embed_batch(texts(10), &mut || true));
    assert_eq!(log(&models), vec![op("mode", 1), op("batch", 8), op("batch", 2)]);
    assert_eq!(runtimes[0], "power-fake:batch8:media-none");
    assert_eq!(provider.shape(), Shape::DEFAULT);
    // Asked once per worker, not before every batch.
    ok(provider.embed_batch(texts(2), &mut || true));
    assert_eq!(log(&models), vec![op("batch", 2)]);
    provider.unload();
    Ok(())
}

#[test]
fn missing_ane_assets_fall_back_to_gpu_paced_on_battery_and_unpaced_on_ac() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let models = fake_models(dir.path());
    // Note: no `enable-ane` file, so the worker accepts the shape fields but answers `backend: "gpu"`.
    let mut provider = MlxEmbedder::new(&models).with_power(|| PowerMode::Efficiency, EFFICIENCY, TEST_SPEED);
    ok(provider.embed_batch(texts(4), &mut || true));
    assert_eq!(log(&models), vec![op("mode", 1), op("batch", 4)]);
    assert_eq!(provider.shape().backend, Backend::Gpu);
    assert!(provider.shape().paces_gpu(), "battery GPU fallback must engage half-duty pacing");
    // Next batch on battery does not spam `op:"mode"` trying ANE again.
    ok(provider.embed_batch(texts(4), &mut || true));
    assert_eq!(log(&models), vec![op("batch", 4)]);
    // Live on AC with missing ANE: unpaced GPU fallback (no sleep, no extra mode request).
    let mut provider = provider.with_power(|| PowerMode::Speed, EFFICIENCY, TEST_SPEED);
    ok(provider.embed_batch(texts(4), &mut || true));
    assert_eq!(log(&models), vec![op("batch", 4)]);
    assert!(!provider.shape().paces_gpu(), "AC GPU fallback must not sleep");
    // Entering bulk on AC still switches cleanly to SPEED (was not marked `shape_refused`).
    provider.set_bulk(true);
    ok(provider.embed_batch(texts(3), &mut || true));
    assert_eq!(log(&models), vec![op("mode", 1), op("batch", 3)]);
    assert_eq!(provider.shape(), TEST_SPEED);
    provider.unload();
    Ok(())
}

#[test]
fn battery_gpu_fallback_paces_to_half_duty_while_ane_runs_unpaced() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let models = fake_models(dir.path());
    std::fs::write(models.join("embeddinggemma2/native/delay-ms"), b"60")?;
    // 1. Without ANE assets -> GPU half-duty pacing paces consecutive background requests.
    let mut provider = MlxEmbedder::new(&models).with_power(|| PowerMode::Efficiency, GPU_EFFICIENCY, SPEED);
    ok(provider.embed_batch(texts(1), &mut || true));
    let _ = log(&models);
    ok(provider.embed_batch(texts(16), &mut || true));
    ok(provider.embed_batch(texts(1), &mut || true));
    let raw = std::fs::read_to_string(models.join("embeddinggemma2/native/log.jsonl"))?;
    let rows: Vec<Value> = raw.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(rows.len(), 3);
    assert_eq!((rows[0]["op"].as_str(), rows[1]["op"].as_str(), rows[2]["op"].as_str()), (Some("batch"), Some("batch"), Some("embed")));
    let b1_dur = rows[0]["t_out"].as_f64().unwrap() - rows[0]["t_in"].as_f64().unwrap();
    // Each pause tracks the immediately preceding batch. Scheduler delay can differ between them.
    let b2_dur = rows[1]["t_out"].as_f64().unwrap() - rows[1]["t_in"].as_f64().unwrap();
    let batch_gap = rows[1]["t_in"].as_f64().unwrap() - rows[0]["t_out"].as_f64().unwrap();
    let single_gap = rows[2]["t_in"].as_f64().unwrap() - rows[1]["t_out"].as_f64().unwrap();
    assert!(batch_gap >= b1_dur * 0.8, "expected ~half-duty pause ({b1_dur:.3}s) between GPU fallback batches, got {batch_gap:.3}s");
    assert!(single_gap >= b2_dur * 0.8, "background single item should wait for a duty pause, got {single_gap:.3}s");
    provider.unload();

    // 2. With ANE assets enabled -> ANE runs unpaced (~10 W race-to-idle, no artificial sleep between batches).
    std::fs::write(models.join("embeddinggemma2/native/enable-ane"), b"")?;
    let mut provider = MlxEmbedder::new(&models).with_power(|| PowerMode::Efficiency, EFFICIENCY, SPEED);
    ok(provider.embed_batch(texts(1), &mut || true));
    let _ = log(&models);
    ok(provider.embed_batch(texts(16), &mut || true));
    let raw = std::fs::read_to_string(models.join("embeddinggemma2/native/log.jsonl"))?;
    let rows: Vec<Value> = raw.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["backend"].as_str(), Some("ane"));
    let ane_gap = rows[1]["t_in"].as_f64().unwrap() - rows[0]["t_out"].as_f64().unwrap();
    assert!(ane_gap < 0.04, "ANE live mode should not sleep between batches, got {ane_gap:.3}s");
    provider.unload();
    Ok(())
}

#[test]
fn unplugging_between_batches_disables_bulk_and_keeps_queries() -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static AC: AtomicBool = AtomicBool::new(true);
    let dir = tempfile::tempdir()?;
    let models = fake_models(dir.path());
    let mut p = MlxEmbedder::new(&models).with_power(
        || if AC.load(Ordering::Relaxed) {PowerMode::Speed} else {PowerMode::Efficiency}, EFFICIENCY, SPEED);
    p.set_bulk(true);
    ok(p.embed_batch(texts(2), &mut ||true));
    assert_eq!(p.shape(), SPEED);
    AC.store(false, Ordering::Relaxed);
    assert!(!embed_v2::source::MemoryMediaAdapter(&mut p).bulk_allowed());
    p.set_bulk(false);
    assert_eq!(p.query("query",&mut ||true)?.values.len(),768);
    assert!(!p.shape().pipelined);
    Ok(())
}

#[test]
fn v2_adapter_picks_per_modality_batch_limits_for_ane_live_vs_gpu_bulk() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let models = fake_models(dir.path());
    std::fs::write(models.join("embeddinggemma2/native/enable-ane"), b"")?;

    // Live on AC (ANE default): text=8 (b8_l64), screens=1 (279 ms chunked ANE), audio=1 (0.85 J ANE).
    let mut provider = MlxEmbedder::new(&models).with_power(|| PowerMode::Speed, EFFICIENCY, SPEED);
    {
        let mut adapter = embed_v2::source::MemoryMediaAdapter(&mut provider);
        assert_eq!(adapter.batch_limit(Kind::LineText), 8);
        assert_eq!(adapter.batch_limit(Kind::CommandText), 8);
        assert_eq!(adapter.batch_limit(Kind::ScreenSpan), 1);
        assert_eq!(adapter.batch_limit(Kind::AudioChunk), 1);
        // Single audio chunk triggers ANE switch once, then runs alone.
        let out = adapter.embed_batch(Kind::AudioChunk, &[embed_v2::Input::text("audio-chunk")], &mut || true);
        assert!(out[0].is_ok());
        assert_eq!(log(&models), vec![op("mode", 1), op("embed", 1)]);

        // Entering bulk mode (backfill / re-index) lifts text to GPU bulk 128 and screens to 32; audio stays 1.
        adapter.set_bulk(true);
        assert_eq!(adapter.batch_limit(Kind::LineText), 128);
        assert_eq!(adapter.batch_limit(Kind::ScreenSpan), 32);
        assert_eq!(adapter.batch_limit(Kind::AudioChunk), 1);
        let inputs = vec![embed_v2::Input::text("a"), embed_v2::Input::text("b")];
        let out = adapter.embed_batch(Kind::AudioChunk, &inputs, &mut || true);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|r| r.is_ok()));
        // Leaving bulk returns to live ANE limits (text=8, screens=1, audio=1).
        adapter.set_bulk(false);
        assert_eq!(adapter.batch_limit(Kind::LineText), 8);
        assert_eq!(adapter.batch_limit(Kind::ScreenSpan), 1);
        assert_eq!(adapter.batch_limit(Kind::AudioChunk), 1);

    }
    provider.unload();
    Ok(())
}

#[test]
fn backfill_enables_gpu_bulk_mode_and_restores_live_ane_on_exit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let models = fake_models(dir.path());
    std::fs::write(models.join("embeddinggemma2/native/enable-ane"), b"")?;
    let db = heimdall_archive::store::open(dir.path())?;
    let mut provider = MlxEmbedder::new(&models).with_power(|| PowerMode::Speed, EFFICIENCY, SPEED);
    assert_eq!(provider.active_shape(), LIVE_AC);

    // Queue 2 backfill line items and run backfill_for: it must switch into GPU SPEED while running, then restore LIVE_AC!
    let now = 1_795_000_000_000_000_000u64;
    for i in 0..2 {
        let id = embed_v2::line_id(1, "u1", i, i as u64);
        let key = embed_v2::line_key("u1", i, &format!("backfill line {i}"));
        db.execute(
            "INSERT INTO embed_items(id,kind,session,source,start_ns,end_ns,start_wall_ns,end_wall_ns,anchor,title,presence_rule,words_missing,state,embed_key) VALUES(?1,'line_text',1,'mic',?2,?2,?3,?3,NULL,NULL,NULL,0,'ready',?4)",
            rusqlite::params![id, i as i64, now as i64, key],
        )?;
        embed_v2::queue::enqueue(&db, &id, now, embed_v2::queue::BACKFILL)?;
    }
    struct StubSource;
    impl embed_v2::queue::Source for StubSource {
        fn plan(&mut self, _db: &rusqlite::Connection, item: &embed_v2::Item) -> Result<embed_v2::queue::Plan> {
            Ok(embed_v2::queue::Plan::Embed {
                input: embed_v2::Input::text(&item.id),
                input_span: None,
                words_missing: false,
            })
        }
    }
    // A live burst on AC must leave historical work for the authorized operation.
    let live = embed_v2::queue::run_burst(&db, &embed_v2::queue::Direct(&db),
        &mut embed_v2::source::MemoryMediaAdapter(&mut provider), &mut StubSource,
        &mut || now + 1, true, &mut || true)?;
    assert_eq!(live.embedded, 0);
    assert!(!provider.running());
    let mut battery = MlxEmbedder::new(&models).with_power(|| PowerMode::Efficiency, EFFICIENCY, SPEED);
    let paused = embed_v2::backfill::backfill_for(
        &db, &embed_v2::queue::Direct(&db), &mut embed_v2::source::MemoryMediaAdapter(&mut battery),
        &mut StubSource, &mut || true, std::time::Duration::from_secs(10), &mut || now + 1,
    )?;
    assert_eq!((paused.queued_left, paused.embedded, paused.done), (2, 0, false));
    assert!(!battery.running());
    let stats = {
        let mut adapter = embed_v2::source::MemoryMediaAdapter(&mut provider);
        embed_v2::backfill::backfill_for(
            &db,
            &embed_v2::queue::Direct(&db),
            &mut adapter,
            &mut StubSource,
            &mut || true,
            std::time::Duration::from_secs(10),
            &mut || now + 1,
        )?
    };
    assert_eq!(stats.embedded, 2);
    assert!(stats.done);
    // Worker ran the backfill batch in GPU SPEED mode...
    assert_eq!(provider.shape(), SPEED);
    // ...and backfill_for restored Workload::Live on exit so the next live batch switches right back to ANE!
    assert_eq!(provider.active_shape(), LIVE_AC);
    ok(provider.embed_batch(texts(2), &mut || true));
    assert_eq!(provider.shape(), LIVE_AC);
    provider.unload();
    Ok(())
}

#[test]
fn memory_admission_stops_the_whole_request_and_recovers_next_pass() -> Result<()> {
    for stage in ["mode", "batch"] {
        let dir = tempfile::tempdir()?;
        let models = fake_models(dir.path());
        let flag = models.join(format!("embeddinggemma2/native/pause-{stage}"));
        std::fs::write(&flag, b"")?;
        let mut provider = MlxEmbedder::new(&models).with_power(|| PowerMode::Speed, EFFICIENCY, TEST_SPEED);
        provider.set_bulk(true);
        let results = provider.embed_batch(texts(17), &mut || true);
        assert_eq!(results.len(), 17);
        for result in results {
            let error = result.unwrap_err();
            assert!(embed_v2::queue::outage(&error), "{error:#}");
        }
        let mut expected = vec![op("mode", 1)];
        if stage == "batch" { expected.push(op("batch", 3)); }
        assert_eq!(log(&models), expected);
        std::fs::remove_file(flag)?;
        assert_eq!(ok(provider.embed_batch(texts(2), &mut || true)).len(), 2);
    }
    Ok(())
}
