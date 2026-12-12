//! Voice-detector frames as blocks (crates/archive/src/vad.rs; bug notes 2026-12-08T00-06-09 item 1,
//! 2026-12-07T23-41-40 item 1, 2026-12-07T23-44-24): the same frames written as per-frame evidence rows (the form before
//! 8 Dec) and as blocks read back identically through every reader, a store holding both forms reads as one, and the
//! rows written per minute drop about 300 times.
use heimdall_archive::{event_timeline, live, records, store, vad, Journal, Record, View};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{path::{Path, PathBuf}, time::Duration};

const FRAME: u64 = 32_000_000;
const WALL0: u64 = 1_765_150_000_000_000_000;

/// The listen engine's frame record (`listen/src/engine.rs` `push_source` + the app's evidence hook).
fn frame(source: &str, generation: u64, start_ns: u64, wall_ns: u64, p: f32, utterance: Option<u64>) -> Record {
    Record {
        kind: "model_output".into(),
        source: source.into(),
        utterance_ids: utterance.map(|s| vec![format!("listen:{source}:{s}")]).unwrap_or_default(),
        host_ns: start_ns,
        wall_ns,
        payload: json!({"model":"silero","input":{"source":source,"start_ns":start_ns,"end_ns":start_ns+32_000_000,"rate":16000,"samples":512,"context_samples":64,"state":"previous source/generation Silero state; zero on reset"},"generation":generation,"probability":p,"utterance_start_ns":utterance}),
    }
}
/// `seconds` of three listening sources, interleaved by strictly increasing wall time: probabilities that cross the
/// speech level often, utterance runs, a new Silero generation on one source, a gap on another, and with `step_back` a
/// wall clock that steps back for one frame of the third.
fn listening(seconds: u64, offset: u64, step_back: bool) -> Vec<Record> {
    let n = seconds * 1_000_000_000 / FRAME;
    let mut out = vec![];
    for i in 0..n {
        for (k, source) in ["mic:BuiltIn:93", "app:com.ego.lite:4711", "app:dev.heimdall.app:1"].iter().enumerate() {
            let k = k as u64;
            let mut start = 900_000_000_000 + (offset + i) * FRAME + k * 1_000;
            let generation = if k == 0 && i >= n / 2 { 3 } else { 2 };
            if k == 1 && i >= n / 3 {
                start += 5 * FRAME; // a capture gap: the engine's frames go on from the later audio
            }
            let mut wall = WALL0 + (offset + i) * 32_000_017 + k * 3_000_001;
            if step_back && k == 2 && i == n / 4 {
                wall -= 2_000_000_000 + 1; // NTP stepped the wall clock back for one frame
            }
            let x = ((offset + i) * 7919 + k * 104_729) % 1000;
            let p = if x < 300 { x as f32 / 3_000_007.0 } else { (x as f32 * 0.000_999_7).min(0.999_99) };
            let utterance = ((offset + i) % 200 > 120).then_some(900_000_000_000 + ((offset + i) / 200) * 200 * FRAME);
            out.push(frame(source, generation, start, wall, p, utterance));
        }
    }
    out
}
fn listen_event(i: u64) -> Record {
    Record { kind: "listen_event".into(), source: "mic:BuiltIn:93".into(), utterance_ids: vec![], host_ns: i, wall_ns: WALL0 + i * 1_000_000_007 + 999, payload: json!({"event":{"SpeechStart":{"n":i}}}) }
}

struct Store {
    _dir: tempfile::TempDir,
    root: PathBuf,
    session: PathBuf,
}
fn store_with(name: &str) -> Store {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("archive");
    let session = store::session_path(&root, name);
    Store { _dir: dir, root, session }
}
/// Writes `records` as evidence rows, the per-frame form every frame had before 8 Dec (one writer transaction).
fn write_rows(s: &Store, records: &[Record]) {
    let session = Journal::open(&s.session).unwrap().session_id();
    let root = s.root.clone();
    let records = records.to_vec();
    live::Queue::shared(&s.root).unwrap().call(move |db| {
        heimdall_archive::timeline::transaction(db, || {
            for r in &records {
                records::insert_event(db, &root, session, r)?;
            }
            Ok(())
        })
    }).unwrap();
}
/// Hands `records` to the evidence writer the listen engine uses (frames become blocks), then flushes it.
fn write_listening(s: &Store, records: &[Record]) {
    let writer = records::Writer::open(&s.session).unwrap();
    for r in records {
        writer.event_quiet(r.clone());
    }
    writer.flush().unwrap();
}
fn all_records(s: &Store) -> Vec<Record> {
    Journal::open_read_only(&s.session).unwrap().records().unwrap()
}
/// A record as a reader gets it back from its evidence row: the payload parsed from the bytes the row stored.
fn as_read(r: &Record) -> Record {
    Record { payload: serde_json::from_slice(&serde_json::to_vec(&r.payload).unwrap()).unwrap(), ..r.clone() }
}
fn read_all(v: &[Record]) -> Vec<Record> {
    v.iter().map(as_read).collect()
}
fn bytes(r: &Record) -> Vec<u8> {
    serde_json::to_vec(r).unwrap()
}
fn assert_same(a: &[Record], b: &[Record], what: &str) {
    assert_eq!(a.len(), b.len(), "{what}: record count");
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        assert!(bytes(x) == bytes(y), "{what}: record {i} differs\n{}\n{}", String::from_utf8_lossy(&bytes(x)), String::from_utf8_lossy(&bytes(y)));
    }
}
fn by_wall(mut v: Vec<Record>) -> Vec<Record> {
    v.sort_by_key(|r| r.wall_ns);
    v
}
/// A total order for comparing content where append order cannot be had back: block frames come in wall-time order, and
/// a wall clock that steps back reorders them against rows written in arrival order.
fn sorted(mut v: Vec<Record>) -> Vec<Record> {
    v.sort_by(|a, b| (a.wall_ns, &a.source, a.host_ns).cmp(&(b.wall_ns, &b.source, b.host_ns)));
    v
}
fn index(s: &Store) -> Connection {
    Connection::open(s.root.join(store::INDEX)).unwrap()
}
fn count(db: &Connection, sql: &str) -> i64 {
    db.query_row(sql, [], |r| r.get(0)).unwrap()
}
fn activity(s: &Store) -> Vec<(String, i64, i64, bool)> {
    index(s)
        .prepare("SELECT source,start_ns,end_ns,speech FROM audio_activity ORDER BY source,start_ns").unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap()
        .collect::<rusqlite::Result<_>>().unwrap()
}
/// `records::record_activity` exactly as it was before 8 Dec, one frame at a time against the table.
fn activity_before(db: &Connection, session: i64, r: &Record) -> rusqlite::Result<()> {
    if r.payload["model"] != "silero" { return Ok(()) }
    let (Some(start), Some(end), Some(p)) = (r.payload["input"]["start_ns"].as_u64(), r.payload["input"]["end_ns"].as_u64(), r.payload["probability"].as_f64()) else { return Ok(()) };
    if !p.is_finite() || end <= start { return Ok(()) }
    let speech = p >= 0.1;
    let prior: Option<(i64, i64, bool)> = db
        .prepare_cached("SELECT start_ns,end_ns,speech FROM main.audio_activity WHERE session=?1 AND source=?2 ORDER BY start_ns DESC LIMIT 1")?
        .query_row(params![session, r.source], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    if let Some((a, b, s)) = prior {
        if s == speech && start.abs_diff(b as u64) <= 62500 {
            db.prepare_cached("UPDATE main.audio_activity SET end_ns=?4 WHERE session=?1 AND source=?2 AND start_ns=?3")?.execute(params![session, r.source, a, end as i64])?;
            return Ok(());
        }
    }
    db.prepare_cached("INSERT OR REPLACE INTO main.audio_activity VALUES(?1,?2,?3,?4,?5)")?.execute(params![session, r.source, start as i64, end as i64, speech])?;
    Ok(())
}
fn timeline(root: &Path, kinds: &[&str]) -> Vec<Value> {
    let opt = event_timeline::Options { since: 0, until: u64::MAX / 2, kinds: kinds.iter().map(|k| k.to_string()).collect(), problems: false };
    let mut out = vec![];
    // The timeline opens the index read-only and refuses a WAL file whose sidecars are gone (the last connection
    // closed): an open connection keeps them, as the running app does.
    let _open = store::open(root).unwrap();
    event_timeline::print(root, &opt, &mut out).unwrap();
    String::from_utf8(out).unwrap().lines().map(|l| {
        let mut v: Value = serde_json::from_str(l).unwrap();
        // Evidence ids are the one thing a block frame cannot have: it gets a synthetic one.
        v.as_object_mut().unwrap().remove("id");
        v
    }).collect()
}

/// Parity: one minute of three sources, as per-frame rows and as blocks, reads back identically: every record (kind,
/// source, utterance ids, host and wall time, payload bytes), the wall-window reader, the event timeline and the
/// `audio_activity` runs, which also match the per-frame code from before 8 Dec run frame by frame.
#[test]
fn blocks_read_back_exactly_as_the_per_frame_rows_did() {
    let frames = listening(60, 0, true);
    let (rows, blocks, reference) = (store_with("session-rows"), store_with("session-blocks"), store_with("session-reference"));
    write_rows(&rows, &frames);
    write_listening(&blocks, &frames);
    assert_eq!(count(&index(&blocks), "SELECT count(*) FROM evidence"), 0, "no frame became an evidence row");
    assert!(count(&index(&blocks), "SELECT count(*) FROM vad_blocks") > 0);

    assert_same(&all_records(&rows), &read_all(&frames), "rows");
    assert_same(&sorted(all_records(&blocks)), &sorted(read_all(&frames)), "blocks");

    let (a, b) = (WALL0 + 13_000_000_000, WALL0 + 41_500_000_000);
    let window_rows = Journal::open(&rows.session).unwrap().records_between_wall(a, b).unwrap();
    let window_blocks = Journal::open(&blocks.session).unwrap().records_between_wall(a, b).unwrap();
    assert!(!window_rows.is_empty());
    assert_same(&sorted(window_rows), &sorted(window_blocks), "wall window");

    let (t_rows, t_blocks) = (timeline(&rows.root, &["model_output"]), timeline(&blocks.root, &["model_output"]));
    assert_eq!(t_rows.len(), frames.len());
    assert_eq!(t_rows, t_blocks, "event timeline");
    assert!(timeline(&blocks.root, &[]).is_empty(), "the default timeline leaves frames out, as before");

    // `audio_activity`: the verbatim per-frame code, frame by frame, in append order.
    let session = Journal::open(&reference.session).unwrap().session_id();
    let db = store::open(&reference.root).unwrap();
    db.execute_batch("BEGIN").unwrap();
    for r in &frames {
        activity_before(&db, session, r).unwrap();
    }
    db.execute_batch("COMMIT").unwrap();
    let want = activity(&reference);
    assert!(want.len() > 20 && want.iter().any(|r| r.3) && want.iter().any(|r| !r.3), "{} runs", want.len());
    assert_eq!(activity(&rows), want, "per-frame rows");
    assert_eq!(activity(&blocks), want, "blocks");
    // Levels for every run the blocks began: frames, peak and mean of the probabilities in it.
    let levels = count(&index(&blocks), "SELECT count(*) FROM audio_activity_levels");
    assert_eq!(levels as usize, want.len());
    let (frames_in_runs, bad): (i64, i64) = index(&blocks).query_row("SELECT sum(frames), sum(peak<mean OR mean<0 OR peak>1) FROM audio_activity_levels", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(frames_in_runs as usize, frames.len());
    assert_eq!(bad, 0);
}

/// A store holding both forms (rows written before the build, blocks after) reads as one stream through the adapter,
/// with other evidence interleaved, and the old rows are left exactly as they were.
#[test]
fn old_rows_and_new_blocks_read_as_one_stream() {
    let first = listening(20, 0, false);
    let second = listening(25, 625, false);
    let events: Vec<Record> = (0..45).map(listen_event).collect();
    let (before, after): (Vec<_>, Vec<_>) = events.iter().cloned().partition(|e| e.wall_ns < second[0].wall_ns);
    let (mixed, all_rows) = (store_with("session-mixed"), store_with("session-all-rows"));
    write_rows(&mixed, &by_wall(first.iter().cloned().chain(before.iter().cloned()).collect()));
    let old_rows: Vec<(i64, String)> = index(&mixed).prepare("SELECT id,payload_id FROM evidence ORDER BY id").unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap();
    write_listening(&mixed, &second);
    write_rows(&mixed, &after);
    write_rows(&all_rows, &by_wall(first.iter().chain(&second).chain(&events).cloned().collect()));

    let expected = read_all(&by_wall(first.iter().chain(&second).chain(&events).cloned().collect()));
    assert_same(&all_records(&mixed), &expected, "mixed");
    assert_same(&all_records(&all_rows), &expected, "all rows");
    let (a, b) = (second[0].wall_ns - 4_000_000_000, second[0].wall_ns + 6_000_000_000);
    assert_same(
        &Journal::open(&mixed.session).unwrap().records_between_wall(a, b).unwrap(),
        &Journal::open(&all_rows.session).unwrap().records_between_wall(a, b).unwrap(),
        "mixed wall window",
    );
    for kinds in [&["model_output", "listen_event"][..], &["listen_event"][..]] {
        assert_eq!(timeline(&mixed.root, kinds), timeline(&all_rows.root, kinds), "timeline {kinds:?}");
    }
    // A kind-filtered scan without frames, and a resumed scan after a row, see what they saw before.
    let view = View::session(&mixed.session).unwrap();
    let mut events_seen = 0;
    view.scan_record_kinds(0, ",listen_event,", |_, r| { assert_eq!(r.kind, "listen_event"); events_seen += 1; Ok(true) }).unwrap();
    assert_eq!(events_seen, events.len());
    let resume_at = old_rows[old_rows.len() / 2].0;
    let resume_wall: u64 = index(&mixed).query_row("SELECT wall_ns FROM evidence WHERE id=?1", [resume_at], |r| r.get::<_, i64>(0)).unwrap() as u64;
    let mut resumed = vec![];
    view.scan_records(resume_at, |_, r| { resumed.push(r); Ok(true) }).unwrap();
    assert_same(&resumed, &expected.iter().filter(|r| r.wall_ns > resume_wall).cloned().collect::<Vec<_>>(), "resumed scan");
    // The rows written before are untouched.
    let still: Vec<(i64, String)> = index(&mixed).prepare("SELECT id,payload_id FROM evidence WHERE id<=?1 ORDER BY id").unwrap()
        .query_map([old_rows.last().unwrap().0], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap();
    assert_eq!(still, old_rows);
}

/// Rows written for one minute of three listening sources: 5,625 evidence rows and as many payload rows before, 21
/// blocks now (seven per source; a full block is 312 frames, 9.98 s).
#[test]
fn a_minute_of_listening_writes_about_300_times_fewer_rows() {
    let frames = listening(60, 0, true);
    assert_eq!(frames.len(), 5625);
    let (rows, blocks) = (store_with("session-rows"), store_with("session-blocks"));
    write_rows(&rows, &frames);
    write_listening(&blocks, &frames);
    let db = index(&rows);
    let before = count(&db, "SELECT count(*) FROM evidence") + count(&db, "SELECT count(*) FROM payloads");
    let db = index(&blocks);
    let after = count(&db, "SELECT count(*) FROM evidence") + count(&db, "SELECT count(*) FROM payloads") + count(&db, "SELECT count(*) FROM vad_blocks");
    // The new Silero generation closes one block early: 8 + 7 + 7.
    assert_eq!(after, 22, "rows after");
    assert_eq!(before, 2 * 5625, "rows before");
    let full: i64 = count(&db, "SELECT count(*) FROM vad_blocks WHERE frames=312");
    assert!(full >= 15, "{full} full blocks");
    let ratio = before as f64 / after as f64;
    eprintln!("rows per minute: {before} before, {after} now ({ratio:.0}x fewer); evidence rows alone {}x", 5625 / after);
    assert!(ratio > 250.0, "{ratio}");
    let bytes: i64 = count(&db, "SELECT sum(length(data)) FROM vad_blocks");
    eprintln!("block bytes for a minute of three sources: {bytes} ({:.1} per frame)", bytes as f64 / 5625.0);
}

/// Frames the block form cannot rebuild byte for byte stay evidence rows, exactly as written.
#[test]
fn a_frame_the_block_form_cannot_rebuild_stays_an_evidence_row() {
    let s = store_with("session-odd");
    let mut odd = frame("mic:x", 1, 32_000_000, WALL0, 0.5, None);
    odd.payload["input"]["end_ns"] = json!(48_000_000);
    let mut nan = frame("mic:x", 1, 64_000_000, WALL0 + 1, 0.5, None);
    nan.payload["probability"] = Value::Null;
    let plain = frame("mic:x", 1, 96_000_000, WALL0 + 2, 0.25, Some(32_000_000));
    write_listening(&s, &[odd.clone(), nan.clone(), plain.clone()]);
    assert_eq!(count(&index(&s), "SELECT count(*) FROM evidence"), 2);
    assert_eq!(count(&index(&s), "SELECT count(*) FROM vad_blocks"), 1);
    assert_same(&all_records(&s), &read_all(&[odd, nan, plain]), "odd frames");
}

/// Open blocks reach the index when the last handle on the writer goes, and when a source falls silent while others go
/// on; compaction keeps `audio_activity` (it used to discard runs once their audio went cold).
#[test]
fn open_blocks_are_written_on_drop_and_when_a_source_stops_and_activity_is_kept() {
    let s = store_with("session-drop");
    let writer = records::Writer::open(&s.session).unwrap();
    let clone = writer.clone();
    writer.event_quiet(frame("mic:a", 1, 0, WALL0, 0.5, None));
    writer.event_quiet(frame("mic:b", 1, 0, WALL0 + 1, 0.01, None));
    for i in 1..600u64 {
        clone.event_quiet(frame("mic:a", 1, i * FRAME, WALL0 + i * FRAME, 0.5, None));
    }
    assert!(live::Queue::shared(&s.root).unwrap().settle(Duration::from_secs(10)));
    // mic:b sent one frame 19 s ago: its block went out; mic:a's first block is full, its second still open.
    let sources: Vec<(String, i64)> = index(&s).prepare("SELECT source,frames FROM vad_blocks ORDER BY id").unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap();
    assert!(sources.contains(&("mic:b".into(), 1)) && sources.contains(&("mic:a".into(), 312)), "{sources:?}");
    drop(writer);
    drop(clone);
    assert!(live::Queue::shared(&s.root).unwrap().settle(Duration::from_secs(10)));
    assert_eq!(count(&index(&s), "SELECT sum(frames) FROM vad_blocks"), 601);
    let session = Journal::open(&s.session).unwrap().session_id();
    let db = store::open(&s.root).unwrap();
    assert_eq!(records::discard_activity_in(&db, session, "mic:a", u64::MAX / 2, 512).unwrap(), 0);
    assert_eq!(count(&index(&s), "SELECT count(*) FROM audio_activity"), 2);
    assert_eq!(all_records(&s).len(), 601);
}

/// The block form against the per-frame rows, one frame value at a time, straight through `vad::encode`/`decode`.
#[test]
fn decoding_a_block_gives_the_frames_its_rows_held() {
    let frames = listening(10, 0, true);
    // One block holds one Silero generation: the microphone's frames before its new generation.
    let mic: Vec<&Record> = frames.iter().filter(|r| r.source == "mic:BuiltIn:93" && r.payload["generation"] == 2).collect();
    let parsed: Vec<(u64, vad::Frame)> = mic.iter().map(|r| vad::frame_of(r).expect("a listen engine frame")).collect();
    let block = vad::Block { source: "mic:BuiltIn:93".into(), generation: parsed[0].0, frames: parsed.iter().map(|(_, f)| f.clone()).collect() };
    let data = vad::encode(&block).unwrap();
    let back = vad::decode("mic:BuiltIn:93", block.generation, block.frames.len(), vad::CODEC, &data).unwrap();
    for (f, r) in back.frames.iter().zip(&mic) {
        assert!(bytes(&vad::record(&back.source, back.generation, f)) == bytes(&as_read(r)));
        assert!(vad::payload_bytes(&back.source, back.generation, f) == serde_json::to_vec(&r.payload).unwrap());
    }
    eprintln!("{} frames: {} bytes as a block, {} bytes of JSON as rows", mic.len(), data.len(), mic.iter().map(|r| serde_json::to_vec(&r.payload).unwrap().len()).sum::<usize>());
}

fn rusage() -> (u64, u64) {
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::proc_pid_rusage(std::process::id() as i32, libc::RUSAGE_INFO_V4, &mut info as *mut _ as *mut libc::rusage_info_t) };
    assert_eq!(r, 0);
    (info.ri_logical_writes, info.ri_diskio_byteswritten)
}

/// Lab (opt-in): this process's own disk writes for listening at its real rate (three sources, 93.75 frames a second),
/// per-frame rows (Journal notes, grouped as the writer groups listening's notes) against blocks, on an index first
/// filled with 400,000 per-frame rows so the hash-keyed trees are large. Each phase is 20 s plus its checkpoint; the two
/// forms alternate twice. `cargo test -p heimdall-archive --test vad_blocks vad_write_volume -- --ignored --nocapture`
#[test]
#[ignore = "lab: about three minutes of disk writes in a temp dir"]
fn vad_write_volume() {
    let s = store_with("session-lab");
    let fill = listening(4300, 0, false);
    for part in fill.chunks(50_000).take(8) {
        write_rows(&s, part);
    }
    let journal = Journal::open(&s.session).unwrap();
    let writer = records::Writer::open(&s.session).unwrap();
    let queue = live::Queue::shared(&s.root).unwrap();
    assert!(queue.settle(Duration::from_secs(300)));
    let mut offset = 200_000u64;
    for form in ["rows", "blocks", "rows", "blocks"] {
        std::thread::sleep(Duration::from_secs(6));
        let frames = listening(20, offset, false);
        offset += 1000;
        let (logical, physical, began) = (rusage().0, rusage().1, std::time::Instant::now());
        for (i, r) in frames.iter().enumerate() {
            let r = Record { wall_ns: heimdall_archive::wall_ns(), ..r.clone() };
            if form == "rows" {
                journal.note(&r.kind, &r.source, &r.utterance_ids, r.host_ns, r.payload.clone()).unwrap();
            } else {
                writer.event_quiet(r);
            }
            let due = Duration::from_nanos((i as u64 + 1) * 32_000_000 / 3);
            if let Some(wait) = due.checked_sub(began.elapsed()) {
                std::thread::sleep(wait);
            }
        }
        writer.flush().unwrap();
        assert!(queue.settle(Duration::from_secs(60)));
        std::thread::sleep(Duration::from_secs(4));
        let (l, p) = rusage();
        let (l, p) = (l - logical, p - physical);
        let secs = began.elapsed().as_secs_f64();
        let per_day = |b: u64| b as f64 / frames.len() as f64 * 93.75 * 86_400.0 / 1e9;
        eprintln!("{form}: {} frames in {secs:.1} s, logical {:.1} MB ({:.0} B/frame, {:.1} GB/day), disk {:.1} MB ({:.1} GB/day)",
            frames.len(), l as f64 / 1e6, l as f64 / frames.len() as f64, per_day(l), p as f64 / 1e6, per_day(p));
    }
}

/// A block's wall times stay within 15 s of each other even when the clock steps back (fresh review, 8 Dec): a frame at
/// T, one at T+14 s and one at T-14 s give two blocks, and a wall window starting just before T+14 s finds its frame.
#[test]
fn a_wall_clock_step_back_never_hides_a_frame_from_a_window() {
    let s = store_with("session-step");
    let frames = [
        frame("mic:a", 1, 0, WALL0, 0.5, None),
        frame("mic:a", 1, FRAME, WALL0 + 14_000_000_000, 0.5, None),
        frame("mic:a", 1, 2 * FRAME, WALL0 - 14_000_000_000, 0.5, None),
    ];
    write_listening(&s, &frames);
    assert_eq!(count(&index(&s), "SELECT count(*) FROM vad_blocks"), 2);
    let got = Journal::open(&s.session).unwrap().records_between_wall(WALL0 + 13_900_000_000, WALL0 + 20_000_000_000).unwrap();
    assert_same(&got, &read_all(&frames[1..2]), "window after the step");
}

/// Readers in the writer's process see the newest frames at once (night review, 8 Dec): a bug note's window built with
/// `records_between_wall` right after an event, a whole-session read and the event timeline include frames whose block
/// is still open, and the writer goes on filling blocks afterwards.
#[test]
fn readers_in_the_same_process_see_frames_whose_block_is_still_open() {
    let s = store_with("session-fresh");
    let writer = records::Writer::open(&s.session).unwrap();
    let frames: Vec<Record> = (0..40u64).map(|i| frame("mic:a", 1, i * FRAME, WALL0 + i * FRAME, 0.3, None)).collect();
    for r in &frames {
        writer.event_quiet(r.clone());
    }
    assert_eq!(count(&index(&s), "SELECT count(*) FROM vad_blocks"), 0, "the block is still open");
    let journal = Journal::open(&s.session).unwrap();
    assert_same(&journal.records_between_wall(WALL0, WALL0 + 60 * FRAME).unwrap(), &read_all(&frames), "bug-note window");
    let more: Vec<Record> = (40..50u64).map(|i| frame("mic:a", 1, i * FRAME, WALL0 + i * FRAME, 0.3, None)).collect();
    for r in &more {
        writer.event_quiet(r.clone());
    }
    let all: Vec<Record> = frames.iter().chain(&more).cloned().collect();
    assert_same(&journal.records().unwrap(), &read_all(&all), "whole session");
    let more: Vec<Record> = (50..55u64).map(|i| frame("mic:a", 1, i * FRAME, WALL0 + i * FRAME, 0.3, None)).collect();
    for r in &more {
        writer.event_quiet(r.clone());
    }
    assert_eq!(timeline(&s.root, &["model_output"]).len(), 55, "event timeline");
    drop(writer);
    assert!(live::Queue::shared(&s.root).unwrap().settle(Duration::from_secs(10)));
    assert_eq!(count(&index(&s), "SELECT sum(frames) FROM vad_blocks"), 55);
}
