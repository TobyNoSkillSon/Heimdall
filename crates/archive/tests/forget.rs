//! Forgetting a range (`forget.rs`, 17 Nov: "delete the last five minutes of seeing footage without looking at it"),
//! on synthetic footage only: three one-minute epochs of PNG frames (the last still open), screen states and moments
//! projected by the recorder, screenshots with a payload that names one, embeddings with a vector copy on disk, and
//! audio and a transcript line that must stay as they are.
use anyhow::Result;
use heimdall_archive::{
    forget::{self, Kind, Request},
    live::Queue,
    records, store,
    timeline::{
        self,
        recording::{Context, Observation},
        ScreenChange,
    },
    vector_index, video, Journal,
};
use rusqlite::{params, Connection};
use serde_json::json;
use std::{collections::BTreeSet, path::Path};

mod support { pub mod fixtures; }

const S: u64 = 1_000_000_000;
/// The wall time of host 0: a whole number of 45 s moments, so moment windows fall on 0, 45, 90, 135 s; in the past
/// (Aug 2025), since a forget reads an end after now as now and refuses a range that starts in the future.
const W: u64 = 1_755_000_000 * S;
const SESSION: &str = "session-forget-fixture";
const MODEL: &str = "test-model";

fn png(value: u8) -> Result<Vec<u8>> { support::fixtures::solid_png(8, value) }
fn key() -> vector_index::Key {
    vector_index::Key { model_id: MODEL.into(), model_version: "1".into(), dimensions: 768, scheme: vector_index::Scheme::Chunks }
}
fn settle(root: &Path) -> Result<()> {
    Queue::shared(root)?.call(|_| Ok(()))
}

struct Fixture {
    dir: tempfile::TempDir,
    session: i64,
    epochs: [i64; 3],
    inside: String,
    outside: String,
}
impl Fixture {
    fn root(&self) -> &Path {
        self.dir.path()
    }
}

/// Three epochs of display 1, host 0-60 s, 60-120 s and 120-180 s at wall W + host, one PNG frame a second (each frame
/// its own bytes), a new window title every 20 s; the last epoch stays open. `closed_last` closes it too.
fn fixture(closed_last: bool) -> Result<Fixture> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().to_path_buf();
    let w = video::Writer::open(&root.join(SESSION))?;
    let geometry = video::Geometry { display: 1, x: 0., y: 0., width: 8, height: 8 };
    let format = video::Format { width: 8, height: 8, hvcc: vec![], parameters: vec![] };
    let mut epochs = [0; 3];
    for e in 0..3u64 {
        let start = e * 60 * S;
        let id = w.begin(&geometry, &format, start, W + start, 5)?;
        for i in 0..60u64 {
            let host = start + i * S;
            let context = Context { app: Some("browser".into()), window_title: format!("window {}", host / (20 * S)), window_id: Some(1) };
            let change = if i % 20 == 0 { ScreenChange::PageLoad } else { ScreenChange::Unchanged };
            let sample = video::Sample { host_ns: host, end_ns: host + S, key: true, data: png((e * 60 + i) as u8)? };
            w.append_screen(id, &sample, Some(&Observation { context, change }))?;
        }
        if e < 2 || closed_last {
            w.close(id)?;
        }
        epochs[e as usize] = id;
    }
    settle(&root)?;
    let db = store::open(&root)?;
    let session = store::find_session(&db, SESSION)?.unwrap();
    // Audio: one capture segment anchored at W, one hot object, one block inside the range; a transcript line inside it.
    let segment = store::create_segment(&db, session, "capture", W, 0, "f32-zstd-planar-v1")?;
    let pcm = vec![7u8; 64];
    store::put(&root, store::HOT, &[(store::audio_key("fixture-object"), &pcm)])?;
    db.execute("INSERT INTO audio_objects VALUES('fixture-object',48000,1,16,'f32-zstd','hot',?1)", [heimdall_archive::hash(&pcm)])?;
    db.execute(
        "INSERT INTO blocks(segment,source_id,host_ns,rate,channels,frames,codec,discontinuity,object_id,wall_ns) VALUES(?1,'mic',?2,48000,1,16,'f32-zstd',0,'fixture-object',?3)",
        params![segment, (100 * S) as i64, (W + 100 * S) as i64],
    )?;
    db.execute(
        "INSERT INTO utterances(session,id,wall_ms,source_id,source,speaker,start_ns,end_ns,text,words) VALUES(?1,'u1',?2,'mic','mic','Speaker 1',?3,?4,'hello there','[]')",
        params![session, ((W + 105 * S) / 1_000_000) as i64, (100 * S) as i64, (105 * S) as i64],
    )?;
    timeline::transaction(&db, || timeline::utterance(&db, session, "u1"))?;
    // Screenshots: one stored inside the range and named by a payload, one before it.
    let journal = Journal::open(&root.join(SESSION))?;
    let inside = journal.image(&png(201)?, "image/png")?;
    let outside = journal.image(&png(202)?, "image/png")?;
    journal.event("screenshot", "mic", &[], 100 * S, json!({"image_id": inside}))?;
    settle(&root)?;
    db.execute("UPDATE images SET wall_ns=?2 WHERE id=?1", params![inside, (W + 100 * S) as i64])?;
    db.execute("UPDATE images SET wall_ns=?2 WHERE id=?1", params![outside, (W + 10 * S) as i64])?;
    db.execute("UPDATE image_first_stored SET wall_ns=(SELECT wall_ns FROM images WHERE images.id=image_first_stored.id)", [])?;
    db.execute("UPDATE evidence SET wall_ns=?1 WHERE kind='screenshot'", [(W + 100 * S) as i64])?;
    // A detector state analysed through frames of the range.
    db.execute("INSERT INTO timeline_screen_detector VALUES(?1,1,?2,'{}')", params![session, (130 * S) as i64])?;
    // An embedding for every chunk, each its own vector: 768 wide and of unit norm, as search vectors are (a forget
    // deletes a vector only under the embedding v2 rule: 768 wide, unit, named by nothing).
    let chunks: Vec<(String, String)> = db
        .prepare("SELECT id,content_hash FROM timeline_chunks ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (i, (id, hash)) in chunks.iter().enumerate() {
        let values = heimdall_archive::embed_v2::unit_from_seed(format!("forget fixture {i}").as_bytes());
        let bytes = heimdall_archive::audio::pcm_bytes(&values);
        let vector = heimdall_archive::hash(&bytes);
        db.execute("INSERT OR IGNORE INTO vectors VALUES(?1,768,?2)", params![vector, zstd::bulk::compress(&bytes, 1)?])?;
        db.execute("INSERT OR REPLACE INTO chunk_embeddings VALUES(?1,?2,'1',768,?3,?4,0)", params![id, MODEL, vector, hash])?;
    }
    Ok(Fixture { dir, session, epochs, inside, outside })
}

/// Every row of the audio and transcript tables and the non-screen chunks, as text: equal before and after.
fn audio_and_transcript(db: &Connection) -> Result<String> {
    let mut out = String::new();
    for sql in [
        "SELECT * FROM audio_objects ORDER BY 1",
        "SELECT * FROM blocks ORDER BY 1",
        "SELECT * FROM segments ORDER BY 1",
        "SELECT * FROM utterances ORDER BY 1,2",
        "SELECT * FROM evidence ORDER BY 1",
        "SELECT * FROM payloads ORDER BY 1",
        "SELECT * FROM transcript_events ORDER BY 1",
        "SELECT id,start_wall_ns,end_wall_ns,text,content_hash FROM timeline_chunks WHERE kind NOT IN ('screen','moment') ORDER BY id",
    ] {
        let mut stmt = db.prepare(sql)?;
        let n = stmt.column_count();
        let rows = stmt
            .query_map([], |r| (0..n).map(|i| r.get::<_, rusqlite::types::Value>(i)).collect::<rusqlite::Result<Vec<_>>>())?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        out.push_str(&format!("{sql}\n{rows:?}\n"));
    }
    Ok(out)
}
/// (pack, key) of every frame whose coverage overlaps `[from, to)` by wall time.
fn frames_in(db: &Connection, from: u64, to: u64) -> Result<Vec<(String, String)>> {
    Ok(db
        .prepare("SELECT v.pack,v.sha256 FROM video_samples v JOIN video_segments s ON s.id=v.segment WHERE s.wall_ns+(v.host_ns-s.start_ns)<?2 AND s.wall_ns+(v.end_ns-s.start_ns)>?1")?
        .query_map(params![from as i64, to as i64], |r| Ok((r.get::<_, String>(0)?, video::key(&r.get::<_, String>(1)?))))?
        .collect::<rusqlite::Result<_>>()?)
}
fn screen_chunks(db: &Connection) -> Result<Vec<timeline::Chunk>> {
    let ids: Vec<String> = db.prepare("SELECT id FROM timeline_chunks WHERE kind='screen' ORDER BY start_wall_ns")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    ids.iter().map(|id| timeline::load(db, id)).collect()
}
fn moment(db: &Connection, start_s: u64) -> Result<Option<timeline::Chunk>> {
    let session: i64 = db.query_row("SELECT id FROM sessions WHERE name=?1", [SESSION], |r| r.get(0))?;
    timeline::find(db, &format!("{session}:moment:window:{}", (W + start_s * S) / timeline::MOMENT_NS))
}
/// A frame of epoch `id` at `host` decodes (PNG epochs decode alone).
fn decodes(f: &Fixture, id: i64, host: u64) -> Result<()> {
    let out = f.root().join(format!("frame-{id}-{host}.png"));
    video::representative_png(f.root(), f.session, id, host, &out, &mut || true)?;
    image::open(&out)?;
    Ok(())
}

/// Every row of every table, as text: a dry run leaves it exactly as it was.
fn everything(db: &Connection) -> Result<String> {
    let tables: Vec<String> = db.prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let mut out = String::new();
    for t in tables {
        let mut stmt = db.prepare(&format!("SELECT * FROM \"{t}\" ORDER BY 1"))?;
        let n = stmt.column_count();
        let rows = stmt
            .query_map([], |r| (0..n).map(|i| r.get::<_, rusqlite::types::Value>(i)).collect::<rusqlite::Result<Vec<_>>>())?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        out.push_str(&format!("{t}\n{rows:?}\n"));
    }
    Ok(out)
}

/// The middle of the footage (70-150 s) is forgotten: nothing of the screen is left in it, the footage before and
/// after it plays (the open epoch's part after the range as an epoch of its own), audio and the transcript are as they
/// were, one journal row holds the counts, the dry run counted exactly that, the vector copy is gone and is built
/// again without the forgotten rows, and a second run finds nothing.
#[test]
fn forgetting_the_middle_leaves_no_screen_content_and_keeps_the_rest() -> Result<()> {
    std::env::remove_var("HEIMDALL_VECTOR_CACHE");
    let f = fixture(false)?;
    let root = f.root();
    let db = store::open(root)?;
    let (from, to) = (W + 70 * S, W + 150 * S);
    let [e1, e2, e3] = f.epochs;
    let kept_audio = audio_and_transcript(&db)?;
    let doomed = frames_in(&db, from, to)?;
    assert_eq!(doomed.len(), 80, "50 frames of the second epoch, 30 of the third");
    let vector_count: i64 = db.query_row("SELECT count(*) FROM vectors", [], |r| r.get(0))?;
    // The vector copy on disk, as the app's search leaves it.
    vector_index::warm(&root.join(store::INDEX), &key())?;
    let side_files = || -> usize { std::fs::read_dir(root.join("vector-cache")).map_or(0, |d| d.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "hvx")).count()) };
    assert_eq!(side_files(), 1);
    let generation = video::forget_generation(root);

    let request = Request::new(from, to, &[Kind::Screen], "test")?;
    let untouched = everything(&db)?;
    let before = forget::dry_run(root, &request)?;
    assert!(before.dry_run && before.range_id.is_none());
    assert_eq!((before.rows("video_samples"), before.rows("video_samples_after")), (80, 0), "{before:?}");
    assert_eq!((before.epochs_cut, before.epochs_removed, before.epochs_split, before.open_epochs_closed), (2, 0, 1, 1));
    assert!(before.bytes("video_samples") > 0 && before.bytes("images") > 0);
    assert_eq!(everything(&db)?, untouched, "a dry run changes nothing");
    assert_eq!(video::forget_generation(root), generation, "a dry run tells no recorder anything");
    assert_eq!(forget::dry_run(root, &request)?.tables, before.tables);

    let report = forget::run(root, &request, true)?;
    assert!(!report.dry_run && report.range_id.is_some());
    assert_eq!(report.tables, before.tables, "the dry run counted exactly what went");
    assert_eq!(
        (report.epochs_cut, report.epochs_removed, report.epochs_split, report.open_epochs_closed, report.blobs_queued),
        (before.epochs_cut, before.epochs_removed, before.epochs_split, before.open_epochs_closed, before.blobs_queued)
    );
    assert_eq!(report.rows("images"), 1);
    // The four states in the range, and the one after it whose frames moved to a new epoch; the one crossing 70 s ends
    // there.
    assert_eq!((report.rows("timeline_chunks"), report.rows("timeline_chunks_trimmed")), (5, 1), "{report:?}");
    assert_eq!(report.rows("timeline_screen_detector"), 1);
    assert_eq!(report.blobs_waiting, 0);
    assert!(report.blobs_collected >= 81, "80 frames and a screenshot: {report:?}");
    assert_eq!(report.vector_copies_dropped, 1);

    // Nothing of the screen is left in the range, and its blobs are gone from the packs.
    assert!(frames_in(&db, from, to)?.is_empty());
    for (pack, key) in &doomed {
        assert!(!store::has(root, pack, key)?, "{pack}/{key} was collected");
    }
    let screens = screen_chunks(&db)?;
    assert!(screens.iter().all(|c| c.end_wall_ns <= from || c.start_wall_ns >= to), "no screen state in the range");
    assert!(screens.iter().all(|c| c.start_wall_ns < from), "the state after the range went with its epoch (indexed again below)");
    let trimmed = screens.iter().find(|c| c.start_wall_ns == W + 60 * S).expect("the state that began before the range");
    assert_eq!((trimmed.end_wall_ns, trimmed.details["closed"].clone()), (from, json!(true)));
    let events: i64 = db.query_row("SELECT count(*) FROM video_screen_events WHERE segment IN (?1,?2) AND host_ns>=?3", params![e2, e3, (70 * S) as i64], |r| r.get(0))?;
    assert_eq!(events, 0);
    let detector: i64 = db.query_row("SELECT count(*) FROM timeline_screen_detector", [], |r| r.get(0))?;
    assert_eq!(detector, 0);

    // Epochs: the first intact and playing, the second ending where the range begins, the open third's part after the
    // range a closed epoch of its own that plays, and its recorder told to begin a new one.
    let segments = video::segments(root, f.session)?;
    let tail = segments.iter().find(|s| s.start_ns == 150 * S).expect("the open epoch's part after the range");
    assert!(tail.id != e3 && tail.wall_ns == W + 150 * S);
    assert_eq!(
        segments.iter().map(|s| (s.id, s.start_ns, s.end_ns, s.closed)).collect::<Vec<_>>(),
        vec![(e1, 0, 60 * S, true), (e2, 60 * S, 70 * S, true), (tail.id, 150 * S, 180 * S, true)]
    );
    decodes(&f, e1, 30 * S)?;
    decodes(&f, e2, 65 * S)?;
    decodes(&f, tail.id, 150 * S)?;
    decodes(&f, tail.id, 179 * S)?;
    assert!(decodes(&f, e2, 75 * S).is_err(), "nothing after 70 s in the second epoch");
    assert!(video::forget_generation(root) > generation);
    let w = video::Writer::open(&root.join(SESSION))?;
    assert!(w.append(e3, &video::Sample { host_ns: 181 * S, end_ns: 182 * S, key: true, data: png(250)? }).is_err(), "the forgotten epoch takes no more frames");

    // Moments: rebuilt without their screen part, the one holding only screen states gone; the text stays.
    let middle = moment(&db, 90)?.expect("the moment holding the transcript line");
    assert!(middle.tags.iter().all(|t| t.key != "window_title"), "{:?}", middle.tags);
    assert!(middle.text.contains("hello there"));
    assert!(moment(&db, 135)?.is_none(), "a moment of screen states only");
    assert!(moment(&db, 0)?.is_some_and(|m| m.tags.iter().any(|t| t.key == "window_title")), "the first moment is untouched");

    // Screenshots: the one in the range gone, its reference answering "forgotten"; the other readable.
    let e = records::image_bytes(&db, root, &f.inside).unwrap_err().to_string();
    assert!(e.starts_with(forget::IMAGE_FORGOTTEN), "{e}");
    assert_eq!(records::image_bytes(&db, root, &f.outside)?.1, png(202)?);

    // Embeddings and vectors of removed or changed chunks are gone; the copy is built again without them.
    let stale: i64 = db.query_row("SELECT count(*) FROM chunk_embeddings e LEFT JOIN timeline_chunks c ON c.id=e.chunk_id WHERE c.id IS NULL OR c.content_hash<>e.content_hash", [], |r| r.get(0))?;
    assert_eq!(stale, 0);
    let orphans: i64 = db.query_row("SELECT count(*) FROM vectors WHERE id NOT IN (SELECT vector_id FROM chunk_embeddings)", [], |r| r.get(0))?;
    assert_eq!(orphans, 0);
    let vectors_left: i64 = db.query_row("SELECT count(*) FROM vectors", [], |r| r.get(0))?;
    assert_eq!(vectors_left as u64 + report.rows("vectors"), vector_count as u64);
    assert_eq!(report.rows("chunk_embeddings"), report.rows("vectors"));
    assert_eq!(side_files(), 0, "the 8-bit copy on disk is deleted");
    let embedded: i64 = db.query_row("SELECT count(*) FROM chunk_embeddings", [], |r| r.get(0))?;
    let (entries, event) = vector_index::with(&db, &key(), |index, prepared| Ok((index.entries(), prepared.event.clone())))?.unwrap();
    assert_eq!(entries as i64, embedded);
    assert!(event.is_some_and(|e| e.starts_with("built")), "built afresh from SQLite");

    // Audio and the transcript are exactly as they were, the audio blob included.
    assert_eq!(audio_and_transcript(&db)?, kept_audio);
    assert!(store::has(root, store::HOT, &store::audio_key("fixture-object"))?);

    // One journal row: the range, the kinds, who asked and the counts; no content.
    let (rows, kinds, asked_by, counts, done): (i64, String, String, String, Option<i64>) = db.query_row(
        "SELECT count(*),kinds,asked_by,counts,done_wall_ns FROM forgotten_ranges",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    assert_eq!((rows, kinds.as_str(), asked_by.as_str()), (1, "[\"screen\"]", "test"));
    assert!(done.is_some());
    let journal: forget::Report = serde_json::from_str(&counts)?;
    assert_eq!(journal.tables, report.tables);
    assert!(!counts.contains("window") && !counts.contains(&f.inside), "counts only");

    // The backfill indexes the part after the range again; nothing of the range comes back.
    while timeline::recording::backfill(root, &mut || true)? > 0 {}
    let screens = screen_chunks(&db)?;
    assert!(screens.iter().all(|c| c.end_wall_ns <= from || c.start_wall_ns >= to), "no screen state in the range");
    assert!(screens.iter().any(|c| c.start_wall_ns >= to), "the part after the range is indexed again");
    assert!(frames_in(&db, from, to)?.is_empty());

    // Again: nothing left to forget, nothing else changes, one more journal row.
    let video_rows = |db: &Connection| -> Result<(i64, i64, i64)> {
        Ok(db.query_row("SELECT (SELECT count(*) FROM video_samples),(SELECT count(*) FROM video_segments),(SELECT count(*) FROM timeline_chunks)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)
    };
    let kept = video_rows(&db)?;
    let again = forget::run(root, &request, true)?;
    assert_eq!((again.total_rows(), again.epochs_cut, again.blobs_queued), (0, 0, 0), "{again:?}");
    assert_eq!(video_rows(&db)?, kept);
    assert_eq!(db.query_row("SELECT count(*) FROM forgotten_ranges", [], |r| r.get::<_, i64>(0))?, 2);
    let after = forget::dry_run(root, &request)?;
    assert_eq!((after.total_rows(), after.epochs_cut, after.blobs_waiting), (0, 0, 0), "{after:?}");
    Ok(())
}

/// A range inside one closed epoch of frames that decode alone: the part after the range becomes an epoch of its own
/// with its events, plays, and is indexed again by the backfill; nothing of the range comes back.
#[test]
fn a_range_inside_an_epoch_splits_it_and_the_part_after_plays_and_is_indexed_again() -> Result<()> {
    let f = fixture(true)?;
    let root = f.root();
    let db = store::open(root)?;
    let (from, to) = (W + 70 * S, W + 100 * S);
    let e2 = f.epochs[1];
    let report = forget::run(root, &Request::new(from, to, &[], "test")?, true)?;
    assert_eq!((report.rows("video_samples"), report.rows("video_samples_after")), (30, 0), "{report:?}");
    assert_eq!((report.epochs_cut, report.epochs_split, report.epochs_removed), (1, 1, 0));
    let segments = video::segments(root, f.session)?;
    let tail = segments.iter().find(|s| s.start_ns == 100 * S).expect("the part after the range");
    assert!(tail.closed && tail.id != e2 && tail.wall_ns == W + 100 * S && tail.end_ns == 120 * S);
    assert!(segments.iter().any(|s| s.id == e2 && s.end_ns == 70 * S));
    decodes(&f, tail.id, 110 * S)?;
    decodes(&f, e2, 65 * S)?;
    let moved: i64 = db.query_row("SELECT count(*) FROM video_screen_events WHERE segment=?1", [tail.id], |r| r.get(0))?;
    assert!(moved >= 1, "the window change at 100 s moved with its frames");
    // The backfill projects the new epoch from its own events and frames.
    while timeline::recording::backfill(root, &mut || true)? > 0 {}
    let screens = screen_chunks(&db)?;
    assert!(screens.iter().all(|c| c.end_wall_ns <= from || c.start_wall_ns >= to), "no screen state in the range");
    let again = screens.iter().find(|c| c.start_wall_ns == W + 100 * S).expect("the state at 100 s, indexed again");
    assert_eq!(again.details["representative"]["segment"], json!(tail.id));
    assert!(frames_in(&db, from, to)?.is_empty());
    assert_eq!(forget::dry_run(root, &Request::new(from, to, &[], "test")?)?.total_rows(), 0);
    Ok(())
}

/// Screen samples live once, in their epoch's file (`video_file`, 8 Dec): a forget zeroes the forgotten samples' bytes
/// in place, keeps the file while a part split off it still plays from it, and removes the file once nothing names it.
#[test]
fn a_forget_zeroes_file_samples_in_place_and_the_file_goes_once_nothing_names_it() -> Result<()> {
    let f = fixture(true)?;
    let root = f.root();
    let db = store::open(root)?;
    let e2 = f.epochs[1];
    let file = heimdall_archive::video_file::path(root, &heimdall_archive::video_file::of_epoch(root, e2).expect("the epoch's file"));
    let mine = |db: &Connection, from: u64, to: u64| -> Result<Vec<(String, String)>> {
        Ok(db
            .prepare("SELECT v.pack,v.sha256 FROM video_samples v JOIN video_segments s ON s.id=v.segment WHERE s.wall_ns+(v.host_ns-s.start_ns)>=?1 AND s.wall_ns+(v.host_ns-s.start_ns)<?2")?
            .query_map(params![from as i64, to as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    };
    let all = mine(&db, W + 60 * S, W + 120 * S)?;
    assert_eq!(all.len(), 60);
    assert!(all.iter().all(|(p, _)| p.starts_with(&format!("hvs:{e2}-"))), "every frame of the epoch in its file: {:?}", &all[..2]);
    let hot_frames: i64 = store::with_pack(root, store::HOT, |p| Ok(p.query_row("SELECT count(*) FROM blobs WHERE key LIKE 'v/%'", [], |r| r.get(0))?))?;
    assert_eq!(hot_frames, 0, "no frame written a second time into the hot pack");
    let (from, to) = (W + 70 * S, W + 100 * S);
    let gone = mine(&db, from, to)?;
    forget::run(root, &Request::new(from, to, &[], "test")?, true)?;
    let bytes = std::fs::read(&file)?;
    for (pack, _) in &gone {
        let (_, offset, len) = heimdall_archive::video_file::parse(pack)?;
        assert!(bytes[offset as usize..(offset + len) as usize].iter().all(|b| *b == 0), "forgotten frame {pack} zeroed");
    }
    let tail = video::segments(root, f.session)?.into_iter().find(|s| s.start_ns == 100 * S).expect("the part after the range");
    decodes(&f, tail.id, 110 * S)?;
    decodes(&f, e2, 65 * S)?;
    // The rest of the epoch, both parts: the file goes.
    forget::run(root, &Request::new(W + 60 * S, W + 120 * S, &[], "test")?, true)?;
    assert!(!file.exists(), "the file of a wholly forgotten epoch is removed");
    assert!(heimdall_archive::video_file::of_epoch(root, f.epochs[0]).is_some() && heimdall_archive::video_file::of_epoch(root, f.epochs[2]).is_some());
    decodes(&f, f.epochs[2], 150 * S)?;
    Ok(())
}

/// A crash after the catalogue step and before collection: no row references a removed blob, every reference still
/// in the archive resolves (a screenshot's to "forgotten"), and the queued blobs are collected later.
#[test]
fn a_crash_between_catalogue_and_collection_leaves_no_dangling_reference() -> Result<()> {
    let f = fixture(false)?;
    let root = f.root();
    let db = store::open(root)?;
    let (from, to) = (W + 70 * S, W + 150 * S);
    let doomed = frames_in(&db, from, to)?;
    let report = forget::run(root, &Request::new(from, to, &[Kind::Screen], "test")?, false)?;
    assert!(report.blobs_waiting > 0 && report.blobs_collected == 0);
    // The blobs are still in the packs, and nothing references them.
    for (pack, key) in &doomed {
        assert!(store::has(root, pack, key)? && !store::referenced(&db, pack, key)?, "{pack}/{key}");
    }
    // Every frame row has its blob; every screen state's representative resolves; the payload's image answers.
    let rows: Vec<(String, String)> = db.prepare("SELECT pack,sha256 FROM video_samples")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    for (pack, sha) in rows {
        assert!(store::has(root, &pack, &video::key(&sha))?);
    }
    for c in screen_chunks(&db)? {
        let rep = &c.details["representative"];
        let found: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM video_samples WHERE segment=?1 AND host_ns<=?2 AND end_ns>?2)",
            params![rep["segment"].as_i64().unwrap(), rep["host_ns"].as_u64().unwrap() as i64],
            |r| r.get(0),
        )?;
        assert!(found, "{} has its frame", c.id);
    }
    assert!(records::image_bytes(&db, root, &f.inside).unwrap_err().to_string().starts_with(forget::IMAGE_FORGOTTEN));
    let members: BTreeSet<String> = db.prepare("SELECT target FROM chunk_links WHERE relation='member'")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    for id in members {
        assert!(timeline::find(&db, &id)?.is_some(), "moment member {id} exists");
    }
    // Later (the next forget, or the compactor's pass) the queue is collected.
    let (collected, waiting) = forget::collect(root)?;
    assert!(collected >= doomed.len() as u64 && waiting == 0);
    for (pack, key) in &doomed {
        assert!(!store::has(root, pack, key)?);
    }
    Ok(())
}

/// Audio and the transcript are refused, not half done; a dry run of an empty archive folder finds nothing.
#[test]
fn only_the_screen_can_be_forgotten_and_a_missing_archive_has_nothing() -> Result<()> {
    assert!(Kind::parse_list("screen,audio").is_err());
    assert!(Kind::parse_list("transcript").is_err());
    let t = tempfile::tempdir()?;
    let request = Request::new(W, W + 60 * S, &[], "test")?;
    assert_eq!(forget::dry_run(t.path(), &request)?.total_rows(), 0);
    assert!(forget::run(t.path(), &request, true).is_err(), "no archive, nothing created");
    assert!(!store::exists(t.path()));
    Ok(())
}

/// One open epoch of display 1, host 0-60 s at wall W, a frame a second, a keyframe every 10 s. `hevc` gives it HEVC
/// parameter sets, so its frames decode only from a keyframe (their bytes are stand-ins, never decoded here); without,
/// PNG frames that decode alone. Returns (store, session, epoch).
fn open_epoch(hevc: bool) -> Result<(tempfile::TempDir, i64, i64)> {
    let dir = tempfile::tempdir()?;
    let w = video::Writer::open(&dir.path().join(SESSION))?;
    let geometry = video::Geometry { display: 1, x: 0., y: 0., width: 8, height: 8 };
    let parameters = if hevc { vec![vec![0x40, 0x01], vec![0x42, 0x01], vec![0x44, 0x01]] } else { vec![] };
    let format = video::Format { width: 8, height: 8, hvcc: vec![], parameters };
    let id = w.begin(&geometry, &format, 0, W, 5)?;
    for i in 0..60u64 {
        let data = if hevc { format!("stand-in frame {i}").into_bytes() } else { png(i as u8)? };
        w.append(id, &video::Sample { host_ns: i * S, end_ns: (i + 1) * S, key: i % 10 == 0, data })?;
    }
    settle(dir.path())?;
    let db = store::open(dir.path())?;
    let session = store::find_session(&db, SESSION)?.unwrap();
    Ok((dir, session, id))
}

/// The epoch being recorded, cut by a range inside it (25-43 s): the part before ends at 25 s, the part after plays from
/// its first keyframe as a closed epoch of its own (43 s for frames that decode alone, 50 s for HEVC, whose frames 43-49
/// cannot decode without the forgotten ones and go too), the recorder is told to begin a new epoch, and every frame
/// kept still decodes: each kept epoch begins with a keyframe and has every blob it names.
#[test]
fn an_open_epoch_is_split_at_the_range_edges_and_what_is_outside_still_decodes() -> Result<()> {
    for hevc in [false, true] {
        let (dir, session, id) = open_epoch(hevc)?;
        let root = dir.path();
        let db = store::open(root)?;
        let (from, to) = (W + 25 * S, W + 43 * S);
        let doomed = frames_in(&db, from, to)?;
        assert_eq!(doomed.len(), 18);
        let generation = video::forget_generation(root);
        let request = Request::new(from, to, &[], "test")?;
        let dry = forget::dry_run(root, &request)?;
        let report = forget::run(root, &request, true)?;
        assert_eq!(report.tables, dry.tables, "hevc {hevc}: the dry run counted what went");
        let (after, tail_start) = if hevc { (7, 50 * S) } else { (0, 43 * S) };
        assert_eq!((report.rows("video_samples"), report.rows("video_samples_after")), (18, after), "hevc {hevc}: {report:?}");
        assert_eq!((report.epochs_cut, report.epochs_split, report.epochs_removed, report.open_epochs_closed), (1, 1, 0, 1));
        assert!(video::forget_generation(root) > generation, "the recorder begins a new epoch at its next frame");
        let w = video::Writer::open(&root.join(SESSION))?;
        assert!(w.append(id, &video::Sample { host_ns: 61 * S, end_ns: 62 * S, key: true, data: vec![9; 4] }).is_err(), "the cut epoch takes no more frames");

        let segments = video::segments(root, session)?;
        let tail = segments.iter().find(|s| s.id != id).expect("the part after the range");
        assert_eq!(
            segments.iter().map(|s| (s.id, s.start_ns, s.end_ns, s.wall_ns, s.closed)).collect::<Vec<_>>(),
            vec![(id, 0, 25 * S, W, true), (tail.id, tail_start, 60 * S, W + tail_start, true)],
            "hevc {hevc}"
        );
        assert!(frames_in(&db, from, W + tail_start)?.is_empty(), "nothing between the range's start and the kept part");
        for (pack, key) in &doomed {
            assert!(!store::has(root, pack, key)?, "{pack}/{key} was collected");
        }
        // What is outside still decodes: every kept epoch starts on a keyframe, its frames are contiguous and every
        // blob is there (read back and checked against its hash).
        for (epoch, first, last) in [(id, 0, 24 * S), (tail.id, tail_start, 59 * S)] {
            let kept = video::samples(root, epoch, u64::MAX >> 1)?;
            assert!(kept.first().is_some_and(|s| s.key && s.host_ns == first), "hevc {hevc}: epoch {epoch} begins on a keyframe");
            assert_eq!(kept.last().map(|s| s.host_ns), Some(last));
            assert!(kept.windows(2).all(|p| p[0].end_ns == p[1].host_ns), "contiguous");
            assert_eq!(kept.len() as u64, (last - first) / S + 1);
        }
        if !hevc {
            let f = Fixture { dir, session, epochs: [id, tail.id, 0], inside: String::new(), outside: String::new() };
            for (epoch, host) in [(id, 0), (id, 24 * S), (tail.id, 43 * S), (tail.id, 59 * S)] {
                decodes(&f, epoch, host)?;
            }
            assert!(decodes(&f, id, 30 * S).is_err(), "nothing of the range");
        }
    }
    Ok(())
}

/// The timeline backfill that read an epoch before a forget cut it writes nothing analysed from it (events, screen
/// states, the detector's state); its next passes index only what is left. The forget lands between the backfill's
/// read of the epoch and its write, through the backfill's own `more` callback.
#[test]
fn a_backfill_that_read_an_epoch_before_a_forget_cut_it_brings_nothing_back() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let w = video::Writer::open(&root.join(SESSION))?;
    let geometry = video::Geometry { display: 1, x: 0., y: 0., width: 8, height: 8 };
    let format = video::Format { width: 8, height: 8, hvcc: vec![], parameters: vec![] };
    let id = w.begin(&geometry, &format, 0, W, 5)?;
    for i in 0..60u64 {
        // A new picture every 10 s, so the detector sees screen states change.
        w.append(id, &video::Sample { host_ns: i * S, end_ns: (i + 1) * S, key: true, data: png((i / 10 * 40) as u8)? })?;
    }
    w.close(id)?;
    settle(root)?;
    let db = store::open(root)?;
    let unindexed: i64 = db.query_row("SELECT count(*) FROM video_screen_events", [], |r| r.get(0))?;
    assert_eq!(unindexed, 0, "recorded without observations: only the backfill indexes it");
    let (from, to) = (W + 20 * S, W + 40 * S);
    let request = Request::new(from, to, &[], "test")?;
    let doomed = frames_in(&db, from, to)?;
    let mut calls = 0;
    let mut forgotten = None;
    let n = timeline::recording::backfill(root, &mut || {
        calls += 1;
        if calls == 2 {
            // The epoch and its frames are read; the forget lands now (collection waits for this reader, so later).
            forgotten = Some(forget::run(root, &request, false).unwrap());
        }
        true
    })?;
    assert_eq!(n, 1);
    assert!(forgotten.is_some_and(|r| r.rows("video_samples") == 20 && r.epochs_split == 1));
    let written: i64 = db.query_row(
        "SELECT (SELECT count(*) FROM video_screen_events)+(SELECT count(*) FROM timeline_screen_detector)+(SELECT count(*) FROM timeline_chunks WHERE kind IN ('screen','moment'))",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(written, 0, "nothing analysed from the epoch as it was read is written");
    // The next passes index the two parts left, and nothing of the range.
    while timeline::recording::backfill(root, &mut || true)? > 0 {}
    let screens = screen_chunks(&db)?;
    assert!(!screens.is_empty());
    assert!(screens.iter().all(|c| c.end_wall_ns <= from || c.start_wall_ns >= to), "no screen state in the range: {:?}", screens.iter().map(|c| (c.start_wall_ns - W, c.end_wall_ns - W)).collect::<Vec<_>>());
    let events_in: i64 = db.query_row(
        "SELECT count(*) FROM video_screen_events e JOIN video_segments s ON s.id=e.segment WHERE s.wall_ns+(e.host_ns-s.start_ns)>=?1 AND s.wall_ns+(e.host_ns-s.start_ns)<?2",
        params![from as i64, to as i64],
        |r| r.get(0),
    )?;
    assert_eq!(events_in, 0);
    assert_eq!(forget::dry_run(root, &request)?.total_rows(), 0);
    // Two pictures in the range (frames with the same bytes share a blob): collected once the backfill let go.
    let (collected, waiting) = forget::collect(root)?;
    assert!(collected >= 2 && waiting == 0, "{collected} {waiting}");
    for (pack, key) in &doomed {
        assert!(!store::has(root, pack, key)?, "{pack}/{key} was collected");
    }
    Ok(())
}

/// Evidence `kind` written at wall time `at` (the journal stamps now).
fn event_at(root: &Path, kind: &str, at: u64, payload: serde_json::Value) -> Result<()> {
    let journal = Journal::open(&root.join(SESSION))?;
    journal.event(kind, "agent", &[], 0, payload)?;
    settle(root)?;
    store::open(root)?.execute("UPDATE evidence SET wall_ns=?1 WHERE id=(SELECT max(id) FROM evidence)", [at as i64])?;
    Ok(())
}
/// Images: only the screen's (a screenshot, a marked screenshot, the agent's look) stored in the range go. An image
/// handed to the agent in the range stays; so does a screenshot of the range that is in use outside it, whether its
/// first store is known (before the range) or not (an image catalogued before 18 Nov, found named by evidence outside
/// the range), or a screen state outside the range links it.
#[test]
fn only_the_screens_images_go_and_never_one_in_use_outside_the_range() -> Result<()> {
    let f = fixture(true)?;
    let root = f.root();
    let db = store::open(root)?;
    let journal = Journal::open(&root.join(SESSION))?;
    let in_range = W + 100 * S;
    let attached = journal.image(&png(210)?, "image/png")?;
    let named_before = journal.image(&png(211)?, "image/png")?;
    let first_before = journal.image(&png(212)?, "image/png")?;
    let marked = journal.image(&png(213)?, "image/png")?;
    let look = journal.image(&png(214)?, "image/png")?;
    settle(root)?;
    // A picture handed to the agent in the range: not the screen.
    event_at(root, "agent_wake", in_range, json!({"image_ids": [attached]}))?;
    // A screenshot of the range sent to the agent before it too, its first store unknown (a legacy row).
    event_at(root, "screenshot", in_range, json!({"image_id": named_before}))?;
    event_at(root, "agent_send", W + 5 * S, json!({"payload": {"message": {"content": [{"type": "image", "source": {"archive_image_id": named_before}}]}}}))?;
    db.execute("DELETE FROM image_first_stored WHERE id=?1", [&named_before])?;
    // A screenshot of the range first stored before it.
    event_at(root, "screenshot", in_range, json!({"image_id": first_before}))?;
    // The screen's own: a marked screenshot (first store unknown, named nowhere else) and the agent's look.
    event_at(root, "marked_screenshot", in_range, json!({"image_id": marked}))?;
    db.execute("DELETE FROM image_first_stored WHERE id=?1", [&marked])?;
    event_at(root, "agent_look", in_range, json!({"image_id": look}))?;
    for id in [&attached, &named_before, &first_before, &marked, &look] {
        db.execute("UPDATE images SET wall_ns=?2 WHERE id=?1", params![id, in_range as i64])?;
        db.execute("UPDATE image_first_stored SET wall_ns=?2 WHERE id=?1", params![id, in_range as i64])?;
    }
    db.execute("UPDATE image_first_stored SET wall_ns=?2 WHERE id=?1", params![first_before, (W + 5 * S) as i64])?;
    let audio = audio_and_transcript(&db)?;

    let request = Request::new(W + 70 * S, W + 150 * S, &[], "test")?;
    let dry = forget::dry_run(root, &request)?;
    let report = forget::run(root, &request, true)?;
    assert_eq!(report.tables, dry.tables);
    assert_eq!(report.rows("images"), 3, "the fixture's screenshot, the marked one and the look: {report:?}");
    for kept in [&attached, &named_before, &first_before, &f.outside] {
        assert!(records::image_bytes(&db, root, kept).is_ok(), "{kept} stays");
    }
    for gone in [&f.inside, &marked, &look] {
        assert!(records::image_bytes(&db, root, gone).unwrap_err().to_string().starts_with(forget::IMAGE_FORGOTTEN), "{gone} goes");
    }
    assert_eq!(audio_and_transcript(&db)?, audio, "evidence and payloads as they were");
    Ok(())
}

/// Seeing's input journal (`input.rs`): a screen forget removes the pointer, click, scroll and active-window records of
/// its range, a dry run counts them first, and those outside the range stay.
#[test]
fn a_screen_forget_removes_the_input_journal_of_its_range() -> Result<()> {
    use heimdall_archive::input::{self, Event, Record};
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let writer = input::Writer::open(&root.join(SESSION))?;
    let window = input::Window { app: Some("com.apple.Safari".into()), window_id: Some(3), title: "Docs".into(), frame: Some([0., 25., 800., 600.]) };
    let mut records = vec![];
    for i in 0..60u64 {
        let event = match i % 4 {
            0 => Event::Pointer { x: i as f64, y: 10., display: Some(1), drag: false },
            1 => Event::Click { x: i as f64, y: 10., display: Some(1), button: 0, clicks: 1, target: Some(window.clone()) },
            2 => Event::Scroll { x: i as f64, y: 10., display: Some(1), dx: 0., dy: -3., precise: true, momentum: false, target: None },
            _ => Event::Window { window: window.clone() },
        };
        records.push(Record { host_ns: i * S, wall_ns: W + i * S, event });
    }
    writer.append(records.clone())?;
    writer.settle()?;
    let (from, to) = (W + 20 * S, W + 40 * S);
    let request = Request::new(from, to, &[Kind::Screen], "test")?;
    let dry = forget::dry_run(root, &request)?;
    assert_eq!(dry.rows("input_events"), 20, "{dry:?}");
    assert!(dry.line().contains("20 pointer, click, scroll and active-window records"), "{}", dry.line());
    let db = store::open(root)?;
    assert_eq!(input::range(&db, W, W + 60 * S, &[])?.len(), 60, "a dry run changes nothing");
    let report = forget::run(root, &request, true)?;
    assert_eq!(report.rows("input_events"), 20);
    assert!(input::range(&db, from, to, &[])?.is_empty());
    let kept = input::range(&db, W, W + 60 * S, &[])?;
    assert_eq!(kept, [&records[..20], &records[40..]].concat(), "outside the range stays, in order");
    assert_eq!(forget::dry_run(root, &request)?.rows("input_events"), 0, "nothing left to forget");
    Ok(())
}

/// Review 19 Nov (S5): the journal batches for up to a second and its writer queues without waiting, so records stamped
/// inside a forgotten range can reach the store after the forget's catalogue step. They are dropped; records outside
/// the range in the same batch are kept, and a dry run (rolled back) forgets nothing ahead.
#[test]
fn input_records_in_flight_during_a_forget_leave_none_in_its_range() -> Result<()> {
    use heimdall_archive::input::{self, Event, Record};
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let writer = input::Writer::open(&root.join(SESSION))?;
    let pointer = |i: u64| Record { host_ns: i * S, wall_ns: W + i * S, event: Event::Pointer { x: i as f64, y: 1., display: Some(1), drag: false } };
    writer.append((0..30).map(pointer).collect())?;
    writer.settle()?;
    let (from, to) = (W + 20 * S, W + 40 * S);
    let request = Request::new(from, to, &[Kind::Screen], "test")?;
    // A dry run leaves no range behind: what comes next is kept.
    forget::dry_run(root, &request)?;
    writer.append(vec![pointer(30)])?;
    writer.settle()?;
    let db = store::open(root)?;
    assert_eq!(input::range(&db, from, to, &[])?.len(), 11, "20..=30 before the forget");
    let report = forget::run(root, &request, true)?;
    assert_eq!(report.rows("input_events"), 11);
    // The batch the journal held during the forget, and a later one, both straddling the range's end.
    writer.append((31..45).map(pointer).collect())?;
    writer.append(vec![pointer(39), pointer(40)])?;
    writer.settle()?;
    assert!(input::range(&db, from, to, &[])?.is_empty(), "none of the forgotten range lands after the forget");
    let after: Vec<u64> = input::range(&db, to, W + 60 * S, &[])?.iter().map(|r| (r.wall_ns - W) / S).collect();
    assert_eq!(after, [40, 40, 41, 42, 43, 44], "outside the range is kept");
    assert_eq!(input::range(&db, W, from, &[])?.len(), 20, "before the range is kept");
    Ok(())
}

/// The camera lives under Seeing (Toby, 17 Nov): one `screen` forget takes its footage (epochs of the camera display,
/// cut like the screen's), the gaze samples, gaps, calibration clicks and face counts in the range, and gaze rows
/// still in flight when it runs are dropped when they land. The screen's own footage beside it is counted apart.
#[test]
fn a_screen_forget_takes_camera_footage_and_the_gaze_track_rows_in_flight_too() -> Result<()> {
    use heimdall_archive::gaze::{self as track, Anchor, FaceCount, Gap, GapReason, Measurement, Row, Sample};
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    // Sixty seconds of camera frames that decode alone, one a second, wall W.. on host 0..
    let videos = video::Writer::open(&root.join(SESSION))?;
    let format = video::Format { width: 64, height: 36, hvcc: vec![], parameters: vec![] };
    let geometry = video::Geometry { display: video::CAMERA_DISPLAY, x: 0., y: 0., width: 64, height: 36 };
    let epoch = videos.begin(&geometry, &format, 0, W, 30)?;
    for i in 0..60u64 {
        videos.append(epoch, &video::Sample { host_ns: i * S, end_ns: (i + 1) * S, key: true, data: vec![i as u8, 7, 7] })?;
    }
    videos.close(epoch)?;
    let writer = track::Writer::open(&root.join(SESSION), "vision", "1", "clicks")?;
    let sample = |i: u64| Row::Sample(Sample { host_ns: i * S, wall_ns: W + i * S, display: Some(1), point: Some([0.5, 0.5]), radius_pt: Some(150.), confidence: 0.8, measurement: Measurement::default() });
    let mut rows: Vec<Row> = (0..60).map(sample).collect();
    rows.push(Row::Gap(Gap { host_ns: 25 * S, wall_ns: W + 25 * S, reason: GapReason::NoFace }));
    rows.push(Row::Anchor(Anchor { host_ns: 26 * S, wall_ns: W + 26 * S, display: Some(1), x: 10., y: 10., kind: "click".into(), held_out: false }));
    rows.push(Row::Faces(FaceCount { host_ns: 27 * S, wall_ns: W + 27 * S, faces: 2 }));
    writer.append(rows)?;
    writer.settle()?;
    let (from, to) = (W + 20 * S, W + 40 * S);
    let request = Request::new(from, to, &[Kind::Screen], "test")?;
    let dry = forget::dry_run(root, &request)?;
    assert_eq!((dry.rows("camera_samples"), dry.rows("gaze_samples")), (20, 20), "{dry:?}");
    assert_eq!(dry.rows("video_samples"), 0, "camera frames are not counted as the screen's");
    let report = forget::run(root, &request, true)?;
    assert_eq!((report.rows("camera_samples"), report.rows("gaze_samples"), report.rows("gaze_gaps"), report.rows("gaze_anchors"), report.rows("face_counts")), (20, 20, 1, 1, 1));
    assert!(report.line().contains("20 camera frames"), "{}", report.line());
    // Rows the recorder still held during the forget, straddling the range's end.
    writer.append((35..45).map(sample).collect())?;
    writer.settle()?;
    let db = store::open(root)?;
    assert!(track::samples(&db, from, to)?.is_empty(), "none of the forgotten range lands after the forget");
    assert_eq!(track::samples(&db, to, W + 60 * S)?.len(), 20 + 5, "after the range is kept (and the late rows past it)");
    assert_eq!(track::samples(&db, W, from)?.len(), 20, "before the range is kept");
    let frames: Vec<i64> = db.prepare("SELECT v.host_ns FROM video_samples v JOIN video_segments s ON s.id=v.segment WHERE s.display=?1 ORDER BY v.host_ns")?.query_map([video::CAMERA_DISPLAY], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    assert_eq!(frames.len(), 40, "the frames before and after the range stay");
    assert!(frames.iter().all(|h| (*h as u64) < 20 * S || (*h as u64) >= 40 * S), "no camera frame inside the range");
    Ok(())
}

/// ---- t3native ---- Round 3 review (sol B2, opus B1, neon B1.1): a screenshot Heimdall T3's journal kept in the image
/// store (named by no evidence) goes when only forgotten journal records named it: row, blob and a tombstone; one first
/// stored before the range, and one named by evidence outside it, stay. A dry run counts and changes nothing.
#[test]
fn a_journal_screenshot_goes_with_the_forget_unless_used_outside_the_range() -> Result<()> {
    let f = fixture(true)?;
    let root = f.root();
    let db = store::open(root)?;
    let journal = Journal::open(&root.join(SESSION))?;
    let in_range = W + 100 * S;
    let shot = journal.image(&png(220)?, "image/jpeg")?;
    let earlier = journal.image(&png(221)?, "image/jpeg")?;
    let named = journal.image(&png(222)?, "image/jpeg")?;
    settle(root)?;
    for id in [&shot, &earlier, &named] {
        db.execute("UPDATE images SET wall_ns=?2 WHERE id=?1", params![id, in_range as i64])?;
        db.execute("UPDATE image_first_stored SET wall_ns=?2 WHERE id=?1", params![id, in_range as i64])?;
    }
    db.execute("UPDATE image_first_stored SET wall_ns=?2 WHERE id=?1", params![earlier, (W + 5 * S) as i64])?;
    event_at(root, "agent_wake", W + 170 * S, json!({"image_ids": [named]}))?;
    let request = Request::new(W + 70 * S, W + 150 * S, &[], "test")?;
    let report = forget::run(root, &request, true)?;
    let ids = vec![shot.clone(), earlier.clone(), named.clone(), "0".repeat(64)];
    let dry = forget::forget_images(root, &ids, W + 70 * S, W + 150 * S, report.range_id, true)?;
    assert_eq!(dry.rows, 1);
    assert!(records::image_bytes(&db, root, &shot).is_ok(), "a dry run keeps it");
    let done = forget::forget_images(root, &ids, W + 70 * S, W + 150 * S, report.range_id, false)?;
    assert_eq!((done.rows, done.bytes > 0), (1, true));
    assert!(records::image_bytes(&db, root, &shot).unwrap_err().to_string().starts_with(forget::IMAGE_FORGOTTEN), "the journal's screenshot goes");
    for kept in [&earlier, &named] {
        assert!(records::image_bytes(&db, root, kept).is_ok(), "{kept} stays");
    }
    let waiting: i64 = db.query_row("SELECT count(*) FROM gc_blobs", [], |r| r.get(0))?;
    assert_eq!(waiting, 0, "its blob was collected");
    assert_eq!(forget::screen_ranges(root)?, [(W + 70 * S, W + 150 * S)]);
    Ok(())
}

/// The camera's frames (host times) left in the store, and the blobs still queued for collection.
fn camera_frames(root: &Path) -> Result<(Vec<u64>, i64)> {
    let db = store::open(root)?;
    let frames: Vec<i64> = db
        .prepare("SELECT v.host_ns FROM video_samples v JOIN video_segments s ON s.id=v.segment WHERE s.display=?1 ORDER BY v.host_ns")?
        .query_map([video::CAMERA_DISPLAY], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let waiting: i64 = db.query_row("SELECT count(*) FROM gc_blobs", [], |r| r.get(0))?;
    Ok((frames.into_iter().map(|h| h as u64).collect(), waiting))
}
fn camera_frame(i: u64, key: bool) -> video::Sample {
    video::Sample { host_ns: i * S, end_ns: (i + 1) * S, key, data: vec![i as u8, 9, 9] }
}

/// Review of note 2026-12-13T20-27-27 (14 Dec): a camera frame taken inside the range but handed to the writer only after
/// the forget committed (still in the footage thread's channel or encoder) begins a new epoch at its own time, as the
/// footage thread does when the forget generation moves. None of the forgotten time is kept, its blobs wait for
/// collection, and the frames after the range stay. Frames that decode alone.
#[test]
fn a_late_camera_frame_beginning_a_new_epoch_inside_the_range_is_not_kept() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let videos = video::Writer::open(&root.join(SESSION))?;
    let format = video::Format { width: 64, height: 36, hvcc: vec![], parameters: vec![] };
    let geometry = video::Geometry { display: video::CAMERA_DISPLAY, x: 0., y: 0., width: 64, height: 36 };
    let first = videos.begin(&geometry, &format, 0, W, 10)?;
    for i in 0..20u64 {
        videos.append(first, &camera_frame(i, true))?;
    }
    let (from, to) = (W + 10 * S, W + 30 * S);
    let report = forget::run(root, &Request::new(from, to, &[Kind::Screen], "test")?, true)?;
    assert_eq!(report.rows("camera_samples"), 10, "{report:?}");
    let late = videos.begin(&geometry, &format, 20 * S, W + 20 * S, 10)?;
    for i in 20..40u64 {
        videos.append(late, &camera_frame(i, i == 20))?;
    }
    videos.close(late)?;
    let db = store::open(root)?;
    let key: bool = db.query_row("SELECT keyframe FROM video_samples WHERE segment=?1 ORDER BY host_ns LIMIT 1", [late], |r| r.get(0))?;
    assert!(key, "the late epoch begins at its first kept frame");
    let (frames, waiting) = camera_frames(root)?;
    assert!(frames.iter().all(|h| *h < 10 * S || *h >= 30 * S), "a frame of the forgotten time landed late: {frames:?}");
    assert_eq!(frames.iter().filter(|h| **h >= 30 * S).count(), 10, "the frames after the range stay: {frames:?}");
    assert_eq!(waiting, 10, "the late frames' blobs wait for collection");
    assert_eq!(forget::collect(root)?.1, 0, "and are collected");
    Ok(())
}

/// The same with frames that decode only from their keyframe (HEVC): the late epoch's keyframe lies in the range, so the
/// frames after the range in that epoch cannot decode and go too; the next epoch, from its own keyframe, stays.
#[test]
fn a_late_dependent_camera_epoch_inside_the_range_keeps_nothing_until_its_next_keyframe() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let videos = video::Writer::open(&root.join(SESSION))?;
    let format = video::Format { width: 64, height: 36, hvcc: vec![1], parameters: vec![vec![0x40, 1], vec![0x42, 1], vec![0x44, 1]] };
    let geometry = video::Geometry { display: video::CAMERA_DISPLAY, x: 0., y: 0., width: 64, height: 36 };
    let first = videos.begin(&geometry, &format, 0, W, 10)?;
    for i in 0..20u64 {
        videos.append(first, &camera_frame(i, i == 0))?;
    }
    let (from, to) = (W + 10 * S, W + 30 * S);
    forget::run(root, &Request::new(from, to, &[Kind::Screen], "test")?, true)?;
    let late = videos.begin(&geometry, &format, 20 * S, W + 20 * S, 10)?;
    for i in 20..40u64 {
        // Refused once the guard closed the epoch: the footage thread then begins a new one.
        let _ = videos.append(late, &camera_frame(i, i == 20));
    }
    let _ = videos.close(late);
    let next = videos.begin(&geometry, &format, 40 * S, W + 40 * S, 10)?;
    for i in 40..45u64 {
        videos.append(next, &camera_frame(i, i == 40))?;
    }
    videos.close(next)?;
    let (frames, _) = camera_frames(root)?;
    assert_eq!(frames, (0..10).chain(40..45).map(|i| i * S).collect::<Vec<_>>(), "nothing of the late epoch is kept");
    assert_eq!(forget::collect(root)?.1, 0);
    Ok(())
}

/// The samples of `segment` as (host, end), and the hosts of its screen observations.
fn epoch_cover(root: &Path, segment: i64) -> Result<(Vec<(u64, u64)>, u64, Vec<u64>)> {
    let db = store::open(root)?;
    let samples: Vec<(i64, i64)> = db
        .prepare("SELECT host_ns,end_ns FROM video_samples WHERE segment=?1 ORDER BY host_ns")?
        .query_map([segment], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let end: i64 = db.query_row("SELECT end_ns FROM video_segments WHERE id=?1", [segment], |r| r.get(0))?;
    let events: Vec<i64> = db
        .prepare("SELECT host_ns FROM video_screen_events WHERE segment=?1 ORDER BY host_ns")?
        .query_map([segment], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok((samples.into_iter().map(|(h, e)| (h as u64, e as u64)).collect(), end as u64, events.into_iter().map(|h| h as u64).collect()))
}
fn seen(app: &str) -> Observation {
    Observation { context: Context { app: Some(app.into()), window_title: "seen".into(), window_id: Some(1) }, change: ScreenChange::VisualChange }
}

/// An open screen epoch whose last frame ends where a forget's range begins is not cut by it, so it stays open. Its
/// recorder then sees an idle screen and only extends the last frame: that frame's old pixels never stretch into or
/// across the forgotten time, and the next frame after the range is kept. Frames that decode only from their keyframe.
#[test]
fn an_idle_extension_never_stretches_the_last_frame_across_a_forgotten_range() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let videos = video::Writer::open(&root.join(SESSION))?;
    let format = video::Format { width: 8, height: 8, hvcc: vec![1], parameters: vec![vec![0x40, 1], vec![0x42, 1], vec![0x44, 1]] };
    let geometry = video::Geometry { display: 1, x: 0., y: 0., width: 8, height: 8 };
    // Session timing: host 0 of this epoch is wall W + 100 s, so the range is dated by the epoch's own wall origin.
    let id = videos.begin(&geometry, &format, 0, W + 100 * S, 10)?;
    for i in 0..10u64 {
        videos.append(id, &video::Sample { host_ns: i * S, end_ns: (i + 1) * S, key: i == 0, data: vec![i as u8, 7] })?;
    }
    settle(root)?;
    let report = forget::run(root, &Request::new(W + 110 * S, W + 130 * S, &[Kind::Screen], "test")?, true)?;
    assert_eq!(report.open_epochs_closed, 0, "the epoch ends where the range begins: {report:?}");
    videos.extend(id, 20 * S)?;
    videos.extend(id, 40 * S)?;
    videos.append(id, &video::Sample { host_ns: 40 * S, end_ns: 41 * S, key: false, data: vec![40, 7] })?;
    videos.close(id)?;
    let (samples, end, _) = epoch_cover(root, id)?;
    assert!(samples.iter().all(|(h, e)| *e <= 10 * S || *h >= 30 * S), "a frame covers forgotten time: {samples:?}");
    assert_eq!(samples[9], (9 * S, 10 * S), "the last frame before the range ends at it");
    assert_eq!(samples.last(), Some(&(40 * S, 41 * S)), "the frame after the range stays");
    assert_eq!(end, 41 * S);
    Ok(())
}

/// Frames taken inside the range but written late are refused (`append_screen`), and the idle extensions and screen
/// observations that come with them are bounded the same way: the kept frame before the range does not cover it, no
/// observation of the forgotten time is written, and an observation after the range is kept. Frames that decode alone.
#[test]
fn late_extensions_and_observations_inside_a_forgotten_range_are_not_kept() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let videos = video::Writer::open(&root.join(SESSION))?;
    let format = video::Format { width: 8, height: 8, hvcc: vec![], parameters: vec![] };
    let geometry = video::Geometry { display: 1, x: 0., y: 0., width: 8, height: 8 };
    let id = videos.begin(&geometry, &format, 0, W, 10)?;
    for i in 0..10u64 {
        videos.append_screen(id, &video::Sample { host_ns: i * S, end_ns: (i + 1) * S, key: true, data: png(i as u8)? }, Some(&seen("before")))?;
    }
    settle(root)?;
    forget::run(root, &Request::new(W + 10 * S, W + 30 * S, &[Kind::Screen], "test")?, true)?;
    for i in 10..15u64 {
        videos.append_screen(id, &video::Sample { host_ns: i * S, end_ns: (i + 1) * S, key: true, data: png(i as u8)? }, Some(&seen("inside")))?;
    }
    videos.extend_screen_at(id, 25 * S, Some(&seen("inside")), Some(24 * S))?;
    videos.extend_screen(id, 26 * S, Some(&seen("inside")))?;
    videos.extend_screen_at(id, 36 * S, Some(&seen("after")), Some(35 * S))?;
    videos.close(id)?;
    let (samples, end, events) = epoch_cover(root, id)?;
    assert_eq!(samples, (0..10).map(|i| (i * S, (i + 1) * S)).collect::<Vec<_>>(), "nothing stretches into the range");
    assert_eq!(end, 10 * S);
    assert!(events.iter().all(|h| *h < 10 * S || *h >= 30 * S), "an observation of forgotten time landed: {events:?}");
    assert!(events.contains(&(35 * S)), "the observation after the range stays: {events:?}");
    Ok(())
}

/// The chat's write counters (`store::CHAT_CHANGES`) as (bucket, count), epoch first.
fn chat_counts(db: &Connection) -> Result<Vec<(i64, i64)>> {
    let mut q = db.prepare(&format!("SELECT bucket, n FROM {} ORDER BY bucket", store::CHAT_CHANGES))?;
    let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}
/// A line of `speaker` on the mic ending at wall `ms`; with `span_ms`, it began that long before and holds one timed
/// word at its end (so a forget can keep that edge).
fn line(db: &Connection, id: &str, speaker: &str, ms: i64, span_ms: i64) -> Result<()> {
    let end_ns = span_ms * 1_000_000;
    let words = json!([{ "text": "edge", "start_ns": end_ns - 50_000_000, "end_ns": end_ns }]);
    db.execute(
        "INSERT INTO utterances(session,id,wall_ms,source_id,speaker,start_ns,end_ns,text,words) VALUES (1,?1,?2,'mic:shure',?3,0,?4,'words',?5)",
        params![id, ms, speaker, end_ns, if span_ms > 0 { words.to_string() } else { "[]".into() }],
    )?;
    Ok(())
}

/// Review of chat_sync (14 Dec): after a Forget of everything, the chat's per-quarter-hour write counters kept saying
/// when Toby had spoken in the forgotten time, the Forget's own deletes included. They go with it: every quarter hour
/// the range touches and the one where each of his deleted lines ended (a line ending after the range too), whole.
/// Other quarter hours, other voices and a screen-only forget leave them alone; a dry run changes nothing; edits after
/// the forget, a same-length one included, are counted again.
#[test]
fn a_forget_of_everything_takes_tobys_chat_counters_over_the_range_with_it() -> Result<()> {
    const B: i64 = store::CHAT_BUCKET_MS;
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = store::open(root)?;
    let m = (W / 1_000_000) as i64;
    let b = m / B;
    assert_eq!(m % B, 0, "the fixture starts on a quarter hour");
    let (from, to) = ((m + 2 * B + 300_000) as u64 * 1_000_000, (m + 3 * B + 600_000) as u64 * 1_000_000);
    line(&db, "before", "Toby", m + 100_000, 0)?; // bucket b: kept
    line(&db, "edge", "Toby", m + 2 * B + 100_000, 0)?; // bucket b+2, before the range: kept, its bucket dropped
    line(&db, "inside", "Toby", m + 2 * B + 400_000, 0)?; // bucket b+2: forgotten
    line(&db, "edited", "Toby", m + 3 * B + 100_000, 0)?; // bucket b+3: forgotten after a same-length edit
    db.execute("UPDATE utterances SET text='sword' WHERE id='edited'", [])?;
    line(&db, "long", "Toby", m + 4 * B + 100_000, B)?; // ends in b+4, began in the range: forgotten, its edge kept
    line(&db, "kuba", "Kuba", m + 5 * B + 100_000, 3 * B)?; // another voice ending in b+5, began in the range
    line(&db, "near", "Toby", m + 5 * B + 200_000, 0)?; // bucket b+5: kept
    line(&db, "after", "Toby", m + 6 * B, 0)?; // bucket b+6: kept
    let before = chat_counts(&db)?;
    let epoch = before[0];
    assert_eq!(epoch.0, store::CHAT_EPOCH);
    assert_eq!(&before[1..], [(b, 1), (b + 2, 2), (b + 3, 3), (b + 4, 1), (b + 5, 1), (b + 6, 1)]);

    let all = Request::new(from, to, &[Kind::All], "test")?;
    assert!(forget::dry_run(root, &all)?.rows("utterances") >= 3);
    assert_eq!(chat_counts(&db)?, before, "a dry run changes no counter");
    forget::run(root, &Request::new(from, to, &[Kind::Screen], "test")?, true)?;
    assert_eq!(chat_counts(&db)?, before, "a screen-only forget leaves the voice counters alone");

    let report = forget::run(root, &all, true)?;
    assert!(report.rows("utterances") >= 4, "{report:?}");
    let kept: BTreeSet<String> = db.prepare("SELECT id FROM utterances")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    for id in ["before", "edge", "near", "after"] { assert!(kept.contains(id), "{id} stays: {kept:?}"); }
    for id in ["inside", "edited", "long", "kuba"] { assert!(!kept.contains(id), "{id} is forgotten: {kept:?}"); }
    assert_eq!(chat_counts(&db)?, [epoch, (b, 1), (b + 5, 1), (b + 6, 1)], "nothing of b+2..b+4 is left, the epoch is unchanged");
    let ranges: i64 = db.query_row(
        "SELECT count(*) FROM forgotten_ranges WHERE start_wall_ns=?1 AND end_wall_ns=?2 AND instr(kinds,'\"all\"')>0",
        params![from as i64, to as i64], |r| r.get(0),
    )?;
    assert_eq!(ranges, 1, "the range row that stamps the day stays");

    // Writes after the forget count again, a same-length edit included.
    db.execute("UPDATE utterances SET text='sdrow' WHERE id='edge'", [])?;
    db.execute("UPDATE utterances SET text='sdrow' WHERE id='after'", [])?;
    assert_eq!(chat_counts(&db)?, [epoch, (b, 1), (b + 2, 2), (b + 5, 1), (b + 6, 3)]);
    // Running it again forgets nothing more and drops the range's buckets again.
    forget::run(root, &all, true)?;
    assert_eq!(chat_counts(&db)?, [epoch, (b, 1), (b + 5, 1), (b + 6, 3)]);
    Ok(())
}
