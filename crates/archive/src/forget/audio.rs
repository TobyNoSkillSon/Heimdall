//! Split capture blocks inside the archive writer transaction. The old object
//! can hold unrelated blocks on both sides. Rebuild every surviving slice
//! before retiring its bytes. Never remove a bank take or a packed reference.
use super::*;
use crate::audio;
use anyhow::Context;

pub(super) fn cut(
    db: &Connection,
    root: &Path,
    from: u64,
    to: u64,
    publish: bool,
    report: &mut Report,
) -> Result<()> {
    ensure!(!db.is_autocommit(), "audio cut requires writer transaction");
    let mut objects = BTreeSet::new();
    let mut cache = audio::ObjectCache::default();
    let mut rows = db.prepare(
        "WITH hit AS (SELECT id,object_id FROM main.blocks WHERE wall_ns<?2 AND wall_ns+(frames*1000000000+rate-1)/rate>?1)
         SELECT id,object_id,wall_ns,rate,frames FROM main.blocks WHERE id IN (SELECT id FROM hit)
         OR object_id IN (SELECT object_id FROM hit WHERE object_id IS NOT NULL) ORDER BY id")?;
    let blocks = rows
        .query_map(params![from as i64, to as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, i64>(2)? as u64,
                r.get::<_, u32>(3)?,
                r.get::<_, i64>(4)? as u64,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, object, wall, rate, frames) in blocks {
        if let Some(old) = &object {
            ensure!(
                !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM packed_audio_refs WHERE object_id=?)",
                    [old],
                    |r| r.get::<_, bool>(0)
                )?,
                "Audio object still has packed references"
            );
            objects.insert(old.clone());
        }
        ensure!(rate > 0, "Invalid block rate");
        let frame = |t: u64| {
            ((t.saturating_sub(wall) as u128 * rate as u128).div_ceil(1_000_000_000))
                .min(frames as u128) as u64
        };
        let (a, b) = (frame(from), frame(to));
        let pcm = if object.is_some() && (a > 0 || b < frames) {
            Some(audio::read_block_cached(db, id, &mut cache)?)
        } else {
            None
        };
        for (start, end) in [(0, a), (b, frames)] {
            if end <= start {
                continue;
            }
            let delta = (start * 1_000_000_000 / rate as u64) as i64;
            let mut key = None;
            if let Some(p) = &pcm {
                ensure!(
                    p.rate == rate,
                    "Resampled block needs its original fractional offset"
                );
                let samples = p
                    .samples
                    .get(start as usize * p.channels as usize..end as usize * p.channels as usize)
                    .context("Short audio slice")?;
                let encoded = audio::encode_lossless(p.rate, p.channels, samples)?;
                if publish {
                    audio::publish(db, root, store::HOT, std::slice::from_ref(&encoded))?;
                }
                key = Some(encoded.id);
            }
            db.execute("INSERT INTO main.blocks(segment,source_id,host_ns,rate,channels,frames,codec,discontinuity,object_id,offset_frames,gain,wall_ns)
                SELECT segment,source_id,host_ns+?2,rate,?3,?4,CASE WHEN ?5 IS NULL THEN 'zero' ELSE 'f32-zstd' END,
                CASE WHEN ?2=0 THEN discontinuity ELSE 1 END,?5,0,1,wall_ns+?2 FROM main.blocks WHERE id=?1",
                params![id,delta,pcm.as_ref().map_or_else(|| db.query_row("SELECT channels FROM blocks WHERE id=?",[id],|r|r.get::<_,u16>(0)), |p|Ok(p.channels))?,(end-start) as i64,key])?;
        }
        db.execute("DELETE FROM main.blocks WHERE id=?", [id])?;
        if a < b {
            report.count("blocks", 1, 0);
        }
    }
    for old in objects {
        db.execute("DELETE FROM main.audio_spans WHERE object_id=?", [&old])?;
        let pack: Option<String> = db.query_row("SELECT pack FROM main.audio_objects WHERE id=?1 AND NOT EXISTS(SELECT 1 FROM main.blocks WHERE object_id=?1) AND NOT EXISTS(SELECT 1 FROM main.clips WHERE object_id=?1)",[&old], |r| r.get(0)).optional()?;
        if let Some(pack) = pack {
            store::queue_gc(db, &pack, &store::audio_key(&old))?;
            report.packs.insert(pack);
            db.execute("DELETE FROM main.audio_objects WHERE id=?", [&old])?;
            report.count("audio_objects", 1, 0);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mixed_legacy_gaze_cleanup_keeps_unknown_and_retries() -> Result<()> {
        use crate::gaze::{CALIBRATION_FILE, TRAINING_CLICKS, TRAINING_DIR, TRAINING_MANIFEST};
        use std::fs;
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let db = store::open(root)?;
        let dir = root.join(TRAINING_DIR);
        let outside = r#"{"wall_from":200,"wall_to":220}"#;
        for (name, dots) in [("cut", r#"{"wall_from":125,"wall_to":160}"#), ("keep", outside), ("broken", "{")] {
            let folder = dir.join(name);
            fs::create_dir_all(&folder)?;
            fs::write(folder.join("dots.json"), dots)?;
            fs::write(folder.join("camera.hevc"), name)?;
        }
        let manifest = root.join(TRAINING_MANIFEST);
        fs::create_dir(dir.join("orphan"))?;
        let retained = b"{\"run\":\"broken\"}\n{\"run\":\"keep\"}\n";
        fs::write(&manifest, [retained.as_slice(), b"{\"run\":\"cut\"}\n{\"run\":\"orphan\",\"wall_from\":130,\"wall_to\":140}\n", b"\xff{"].concat())?;
        let clicks = root.join(TRAINING_CLICKS);
        let keep = b"{\"wall_ns\":200}\n";
        fs::write(&clicks, [keep.as_slice(), b"{\"wall_ns\":210,\"host_ns\":100,\"frames\":[{\"host_ns\":50}]}\n", b"\xff{"].concat())?;
        let calibration = root.join(CALIBRATION_FILE);
        fs::write(&calibration, r#"{"displays":{"CUT":{"taken_wall_ns":[110,140]},"UNKNOWN":{"taken_wall_ns":[210,12]}}}"#)?;
        let req = Request::new(100, 200, &[Kind::Screen], "fixture")?;
        let preview = dry_run(root, &req)?;
        assert_eq!(preview.rows("gaze_training"), 2);
        assert!(dir.join("cut/camera.hevc").exists());
        assert!(fs::read_to_string(&calibration)?.contains("CUT"));
        let report = run(root, &req, true)?;
        assert!(report.line().starts_with("Partly forgotten"));
        assert!(!dir.join("cut").exists());
        assert!(!fs::read_to_string(&calibration)?.contains("CUT"));
        assert!(fs::read_to_string(&calibration)?.contains("UNKNOWN"));
        drop(db);
        let _db = store::open(root)?;
        assert!(resume_cleanup(root).is_err());
        assert_eq!(fs::read(&manifest)?, [retained.as_slice(), b"\xff{"].concat());
        assert_eq!(fs::read(&clicks)?, [keep.as_slice(), b"\xff{"].concat());
        for name in ["broken", "keep"] {
            assert_eq!(fs::read_to_string(dir.join(name).join("camera.hevc"))?, name);
        }
        // Restore only the synthetic damaged metadata. Recovery should now settle.
        fs::write(dir.join("broken/dots.json"), outside)?;
        fs::write(&manifest, retained)?;
        fs::write(&clicks, keep)?;
        fs::write(&calibration, r#"{"displays":{"UNKNOWN":{"taken_wall_ns":[210,212]}}}"#)?;
        assert_eq!(resume_cleanup(root)?, 1);
        assert_eq!(resume_cleanup(root)?, 0);
        assert_eq!(fs::read(&manifest)?, retained);
        assert_eq!(fs::read(&clicks)?, keep);
        Ok(())
    }

    #[test]
    fn unknown_gaze_marker_reopen_independent_gc_1213() -> Result<()> {
        use crate::gaze::{CALIBRATION_FILE, TRAINING_CLICKS, TRAINING_DIR};
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let db = store::open(root)?;
        std::fs::create_dir_all(root.join(TRAINING_DIR))?;
        let calibration = root.join(CALIBRATION_FILE);
        let clicks = root.join(TRAINING_CLICKS);
        let unknown = b"UNKNOWN-CALIBRATION-\xff";
        let untimed = br#"{"wall_ns":150,"frames":[{"measurement":"UNKNOWN-FRAME"}]}"#;
        std::fs::write(&calibration, unknown)?;
        std::fs::write(&clicks, untimed)?;
        db.execute("INSERT INTO gaze_gaps(host_ns,wall_ns,reason) VALUES(1,150,'CUT'),(2,200,'KEEP')", [])?;
        let key = "v/queued-marker";
        store::put(root, store::HOT, &[(key.into(), b"QUEUED-MARKER")])?;
        store::queue_gc(&db, store::HOT, key)?;
        let req = Request::new(100, 200, &[Kind::Screen], "fixture")?;
        let preview = dry_run(root, &req)?;
        assert_eq!(preview.rows("gaze_gaps"), 1);
        assert!(preview.line().contains("gaze training"));
        assert!(store::get(root, store::HOT, key)?.is_some());
        let report = run(root, &req, true)?;
        assert_eq!(report.rows("gaze_gaps"), 1);
        assert!(report.line().starts_with("Partly forgotten"));
        assert!(report.line().contains("gaze calibration"));
        assert!(store::get(root, store::HOT, key)?.is_none());
        let key = "v/recovery-marker";
        store::put(root, store::HOT, &[(key.into(), b"RECOVERY-MARKER")])?;
        store::queue_gc(&db, store::HOT, key)?;
        drop(db);

        let db = store::open(root)?;
        assert!(resume_cleanup(root).unwrap_err().to_string().contains("gaze training"));
        assert!(store::get(root, store::HOT, key)?.is_none());
        assert_eq!(db.query_row("SELECT group_concat(reason) FROM gaze_gaps", [], |r| r.get::<_, String>(0))?, "KEEP");
        let counts: String = db.query_row("SELECT counts FROM forgotten_ranges WHERE done_wall_ns IS NULL", [], |r| r.get(0))?;
        assert!(counts.contains("gaze calibration") && counts.contains("gaze training"));
        assert_eq!(std::fs::read(&calibration)?, unknown);
        assert_eq!(std::fs::read(&clicks)?, untimed);
        // Repair one store at a time. The other cannot block a known cut.
        std::fs::write(&clicks, "{\"wall_ns\":150}\n{\"wall_ns\":200}\n")?;
        assert!(resume_cleanup(root).unwrap_err().to_string().contains("gaze calibration"));
        assert_eq!(std::fs::read_to_string(&clicks)?, "{\"wall_ns\":200}\n");
        assert_eq!(std::fs::read(&calibration)?, unknown);
        std::fs::write(&calibration, r#"{"displays":{"CUT":{"taken_wall_ns":[120,130]}}}"#)?;
        assert_eq!(resume_cleanup(root)?, 1);
        assert!(!std::fs::read_to_string(calibration)?.contains("CUT"));
        assert_eq!(resume_cleanup(root)?, 0);
        Ok(())
    }

    #[test]
    fn legacy_calibration_preserved_and_reported_after_reopen() -> Result<()> {
        let tmp=tempfile::tempdir()?;
        let root=tmp.path();
        let db=store::open(root)?;
        std::fs::create_dir_all(root.join("gaze"))?;
        std::fs::write(root.join(crate::gaze::CALIBRATION_FILE),r#"{"displays":{"old":{"readout":{"wall_ns":500}}}}"#)?;
        for kind in [Kind::Screen,Kind::All] {
            let req = Request::new(100, 200, &[kind], "fixture")?;
            for report in [dry_run(root, &req)?, run(root, &req, true)?] {
                assert!(report.line().contains("without capture dates"));
                assert!(report.limitation.is_some());
            }
        }
        drop(db);
        let reopened = store::open(root)?;
        assert_eq!(reopened.query_row("SELECT count(*) FROM forgotten_ranges",[],|r|r.get::<_,i64>(0))?,2);
        assert!(std::fs::read_to_string(root.join(crate::gaze::CALIBRATION_FILE))?.contains("readout"));
        Ok(())
    }
    #[test]
    fn forgotten_command_and_line_markers_stay_gone_after_reopen_1213() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let db = store::open(root)?;
        db.execute_batch("INSERT INTO utterances(session,id,wall_ms,text) VALUES
            (1,'same',2,'cut-marker'),(2,'same',12,'keep-marker')")?;
        let insert = "INSERT OR REPLACE INTO embed_items
            (id,kind,session,source,start_ns,end_ns,start_wall_ns,end_wall_ns,anchor,title,state,embed_key)
            VALUES(?1,?2,?3,'mic',10,11,12000000,12000001,?4,?5,'ready','fixture')";
        let mut projections = Vec::new();
        for (session, marker) in [(1, "cut-marker"), (2, "keep-marker")] {
            crate::records::insert_event(&db, root, session, &crate::Record {
                kind: "command_decision".into(), source: "mic".into(),
                utterance_ids: vec!["same".into()], host_ns: 11, wall_ns: 12000000,
                payload: serde_json::json!({"phrase_start_ns":10,"transcript":marker}),
            })?;
            let eid: i64 = db.query_row("SELECT id FROM evidence WHERE session=? AND kind='command_decision'",
                [session], |r| r.get(0))?;
            for (kind, anchor) in [
                ("command_text", serde_json::json!({"evidence_id":eid})),
                ("line_text", serde_json::json!({"session":session,"utterance":"same"})),
            ] {
                let key = format!("{session}-{kind}");
                let raw = anchor.to_string();
                assert_eq!(db.execute(insert, params![key,kind,session,raw,marker])?, 1);
                projections.push((key,kind,session,raw,marker));
            }
        }
        db.execute(insert, params!["unknown","line_text",1,"{","unknown-marker"])?;
        db.execute(insert, params!["conflict","line_text",1,r#"{"session":2,"utterance":"same"}"#,"unknown-marker"])?;
        let q = crate::live::Queue::shared(root)?;
        for _ in 0..2 {
            assert_eq!(crate::chunks::pack_evidence(&db, &q, root, 13000000)?, 1);
        }
        run(root, &Request::new(2000000, 3000000, &[Kind::All], "fixture")?, true)?;
        drop(db);
        let db = store::open(root)?;
        assert_eq!(db.execute("INSERT OR REPLACE INTO utterances(session,id,wall_ms,text)
            VALUES(1,'same',12,'cut-marker')", [])?, 0);
        assert_eq!(db.query_row("SELECT count(*) FROM embed_items WHERE title='cut-marker'",
            [], |r| r.get::<_, i64>(0))?, 0);
        for (key,kind,session,raw,marker) in projections {
            assert_eq!(db.execute(insert, params![key,kind,session,raw,marker])?, usize::from(session == 2));
        }
        drop(db);
        let db = store::open(root)?;
        for sql in [
            "SELECT count(*) FROM timeline_chunks WHERE instr(text,'cut-marker') OR instr(details,'cut-marker')",
            "SELECT count(*) FROM embed_items WHERE title='cut-marker'",
            "SELECT count(*) FROM utterances WHERE text='cut-marker'",
            "SELECT count(*) FROM evidence WHERE session=1",
        ] {
            assert_eq!(db.query_row(sql, [], |r| r.get::<_, i64>(0))?, 0, "{sql}");
        }
        assert_eq!(db.query_row("SELECT count(*) FROM embed_items WHERE title IN ('keep-marker','unknown-marker')",
            [], |r| r.get::<_, i64>(0))?, 4);
        assert_eq!(db.query_row("SELECT text FROM timeline_chunks WHERE role='command'",
            [], |r| r.get::<_, String>(0))?, "keep-marker");
        Ok(())
    }

    #[test]
    fn stored_unbound_speech_hot_and_packed_after_reopen_1213() -> Result<()> {
        use serde_json::json;
        for packed in [false, true] {
            let tmp = tempfile::tempdir()?;
            let root = tmp.path();
            let db = store::open(root)?;
            db.execute_batch("INSERT INTO segments VALUES(1,1,'early',3,100,10,'zero'),(2,1,'later',3,500,40,'zero')")?;
            let mut keep = BTreeSet::new();
            for (kind, payload, cut) in [
                ("listen_event", json!({"event":"final_utterance","start_ns":49,"end_ns":61,"text":"cut-final"}), true),
                ("listen_event", json!({"event":"partial_transcript","words":[{"start_ns":49,"end_ns":51,"text":"cut-partial"}]}), true),
                ("obsolete_worker_event", json!({"event":{"event":"transcript_segment","start_ns":50,"end_ns":51,"text":"cut-segment"}}), true),
                ("deferred_final_cancelled", json!({"start_ns":49,"text":"cut-deferred"}), true),
                ("speech_line", json!({"outcome":"played","output_end_wall_ns":512,"text":"cut-played"}), true),
                ("speech_line", json!({"outcome":"stopped","output_end_wall_ns":520,"text":"keep-next"}), false),
                ("command_decision", json!({"phrase_start_ns":49,"transcript":"cut-command"}), true),
                ("command_decision", json!({"phrase_start_ns":60,"transcript":"cut-context","decider_text":{"words":[{"start_ns":50,"end_ns":51},{"start_ns":60,"end_ns":61}]}}), true),
                ("command_decision", json!({"phrase_start_ns":60,"transcript":"keep-command","decider_text":{"words":[{"start_ns":41,"end_ns":42},{"start_ns":60,"end_ns":61}]}}), false),
                ("listen_event", json!({"event":"final_utterance","start_ns":40,"end_ns":50,"text":"keep-before"}), false),
                ("listen_event", json!({"event":"unknown","start_ns":50,"end_ns":51,"text":"keep-unknown"}), false),
                ("listen_event", json!({"event":"final_utterance","start_ns":1,"end_ns":2,"text":"keep-unmapped"}), false),
                ("unrelated", json!({"event":"final_utterance","start_ns":50,"end_ns":51,"text":"keep-unrelated"}), false),
            ] {
                crate::records::insert_event(&db, root, 1, &crate::Record {
                    kind: kind.into(), source: "mic".into(), utterance_ids: vec![],
                    host_ns: 61, wall_ns: 900, payload,
                })?;
                if !cut {
                    keep.insert(db.query_row("SELECT payload_id FROM evidence ORDER BY id DESC LIMIT 1",
                        [], |r| r.get::<_, String>(0))?);
                }
            }
            if packed {
                let queue = crate::live::Queue::shared(root)?;
                assert_eq!(crate::chunks::pack_evidence(&db, &queue, root, 900)?, 13);
            }
            drop(db);
            let request = Request::new(510, 520, &[Kind::All], "fixture")?;
            assert_eq!(dry_run(root, &request)?.rows("evidence"), 7);
            assert_eq!(run(root, &request, true)?.rows("evidence"), 7);
            let db = store::open(root)?;
            for sql in ["SELECT payload_id FROM evidence", "SELECT id FROM payloads"] {
                let actual = db.prepare(sql)?.query_map([], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<BTreeSet<_>>>()?;
                assert_eq!(actual, keep, "{sql}, packed={packed}");
            }
            assert_eq!(db.query_row("SELECT count(*) FROM packed_payloads", [], |r| r.get::<_, i64>(0))?, 0);
            assert_eq!(db.query_row("SELECT count(*) FROM timeline_chunks WHERE instr(details,'cut-command') OR instr(text,'cut-command')",
                [], |r| r.get::<_, i64>(0))?, 0);
            assert_eq!(db.query_row("SELECT text FROM timeline_chunks WHERE role='command'", [], |r| r.get::<_, String>(0))?, "keep-command");
        }
        Ok(())
    }

    #[test]
    fn refresh_after_long_scan_accepts_new_capture_and_shared_packed_body() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let db = store::open(root)?;
        db.execute_batch("INSERT INTO segments VALUES(1,1,'mic',3,500,40,'zero')")?;
        let event = crate::Record {
            kind:"listen_event".into(), source:"mic".into(), utterance_ids:vec![], host_ns:81, wall_ns:900,
            payload:serde_json::json!({"event":"final_utterance","start_ns":70,"end_ns":81,"text":"kept"}),
        };
        crate::records::insert_event(&db, root, 1, &event)?;
        let q = crate::live::Queue::shared(root)?;
        assert_eq!(crate::chunks::pack_evidence(&db, &q, root, 901)?, 1);
        let mut plan = super::plan(root, &Request::new(510,520,&[Kind::All],"fixture")?, 510,520)?;
        let tx = db.unchecked_transaction()?;
        for _ in 0..257 { crate::records::insert_event(&tx, root, 1, &event)?; }
        tx.commit()?;
        refresh_callbacks(&db, root, &mut plan)?;
        assert_eq!(plan.hot.len(), 257);
        assert!(plan.callbacks.is_empty());
        let tx = db.unchecked_transaction()?;
        thaw(&tx, root, &plan, &mut Report::default())?;
        tx.rollback()?;
        Ok(())
    }

    #[test]
    fn stored_speech_rejects_stale_preparation_1213() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let db = store::open(root)?;
        db.execute_batch("INSERT INTO segments VALUES(1,1,'mic',3,500,40,'zero')")?;
        let request = Request::new(510, 520, &[Kind::All], "fixture")?;
        let stale = super::plan(root, &request, 510, 520)?;
        crate::records::insert_event(&db, root, 1, &crate::Record {
            kind: "listen_event".into(), source: "mic".into(), utterance_ids: vec![],
            host_ns: 81, wall_ns: 900,
            payload: serde_json::json!({"event":"final_utterance","start_ns":70,"end_ns":81,"text":"unrelated"}),
        })?;
        let tx = db.unchecked_transaction()?;
        thaw(&tx, root, &stale, &mut Report::default())?;
        tx.rollback()?;
        crate::records::insert_event(&db, root, 1, &crate::Record {
            kind: "listen_event".into(), source: "mic".into(), utterance_ids: vec![],
            host_ns: 61, wall_ns: 900,
            payload: serde_json::json!({"event":"final_utterance","start_ns":49,"end_ns":61,"text":"late"}),
        })?;
        let tx = db.unchecked_transaction()?;
        let err = thaw(&tx, root, &stale, &mut Report::default()).unwrap_err();
        assert!(err.to_string().contains("Retry this Forget"));
        tx.rollback()?;
        assert_eq!(run(root, &request, true)?.rows("evidence"), 1);
        Ok(())
    }

    #[test]
    fn delayed_unbound_speech_markers_use_capture_span_after_reopen_1213() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let db = store::open(root)?;
        db.execute_batch("INSERT INTO segments VALUES(1,1,'early',3,100,10,'zero'),(2,1,'later',3,500,40,'zero')")?;
        run(root, &Request::new(510, 520, &[Kind::All], "fixture")?, true)?;
        drop(db);
        let db = store::open(root)?;
        for (kind, payload) in [
            ("listen_event", serde_json::json!({"event":"final_utterance","start_ns":49,"end_ns":61,"text":"cut-marker"})),
            ("listen_event", serde_json::json!({"event":"partial_transcript","words":[{"start_ns":49,"end_ns":51,"text":"cut-marker"}]})),
            ("obsolete_worker_event", serde_json::json!({"event":{"event":"transcript_segment","start_ns":50,"end_ns":51,"text":"cut-marker"}})),
            ("deferred_final_cancelled", serde_json::json!({"start_ns":49,"text":"cut-marker"})),
            ("speech_line", serde_json::json!({"outcome":"played","output_end_wall_ns":515,"text":"cut-played"})),
            ("command_decision", serde_json::json!({"phrase_start_ns":49,"transcript":"cut-marker"})),
            ("command_decision", serde_json::json!({"phrase_start_ns":60,"transcript":"cut-context","decider_text":{"words":[{"start_ns":50,"end_ns":51}]}})),
            ("listen_event", serde_json::json!({"event":"final_utterance","start_ns":60,"end_ns":61,"text":"keep-marker"})),
            ("listen_event", serde_json::json!({"event":"unknown","start_ns":50,"end_ns":51,"text":"unknown-marker"})),
        ] {
            crate::records::insert_event(&db, root, 1, &crate::Record {
                kind: kind.into(), source: "mic".into(), utterance_ids: vec![],
                host_ns: 61, wall_ns: 900, payload,
            })?;
        }
        drop(db);
        let db = store::open(root)?;
        assert_eq!(db.query_row("SELECT count(*) FROM evidence", [], |r| r.get::<_, i64>(0))?, 2);
        let mut dec = zstd::bulk::Decompressor::with_dictionary(crate::records::DICTIONARY)?;
        let mut markers = BTreeSet::new();
        let mut stmt = db.prepare("SELECT id,raw_bytes,codec,data FROM payloads")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let bytes = crate::records::payload_body(&db, root, &row.get::<_, String>(0)?,
                row.get::<_, i64>(1)? as usize, &row.get::<_, String>(2)?, row.get(3)?, &mut dec)?;
            let payload: serde_json::Value = serde_json::from_slice(&bytes)?;
            markers.insert(payload["text"].as_str().context("missing marker")?.to_owned());
        }
        assert_eq!(markers, BTreeSet::from(["keep-marker".to_owned(), "unknown-marker".to_owned()]));
        assert_eq!(db.query_row("SELECT count(*) FROM timeline_chunks", [], |r| r.get::<_, i64>(0))?, 0);
        Ok(())
    }

    #[test]
    fn delayed_projections_use_the_source_segment_after_reopen() -> Result<()> {
        let tmp=tempfile::tempdir()?;
        let root=tmp.path();
        let db=store::open(root)?;
        db.execute_batch("INSERT INTO segments VALUES(1,1,'early',3,100,10,'zero'),(2,1,'after-sleep',3,500,40,'zero');")?;
        run(root,&Request::new(510,520,&[Kind::All],"fixture")?,true)?;
        drop(db);
        let db=store::open(root)?;
        for host in [50,60] {
            for sql in ["INSERT INTO transcript_events(session,host_ns,payload) VALUES(1,?,'marker')","INSERT INTO timeline_finals VALUES(1,'mic',?,0)","INSERT INTO audio_activity VALUES(1,'mic',?1,?1+1,1)","INSERT INTO audio_activity_levels VALUES(1,'mic',?,1,1,1)","INSERT INTO gaps(segment,host_ns,detail) VALUES(2,?,'marker')"] {
                assert_eq!(db.execute(sql,[host])?,usize::from(host==60),"{sql}");
            }
        }
        Ok(())
    }
    #[test]
    fn interrupted_file_cleanup_is_replayed_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let db = store::open(root)?;
        db.execute("INSERT INTO forgotten_ranges(start_wall_ns,end_wall_ns,kinds,asked_by,asked_wall_ns,counts) VALUES(10,20,?1,'fixture',30,'{}')",[r#"["screen","all"]"#])?;
        std::fs::create_dir_all(root.join(crate::gaze::TRAINING_DIR))?;
        let path = root.join(crate::gaze::TRAINING_CLICKS);
        std::fs::write(&path, "{\"wall_ns\":15}\n{\"wall_ns\":25}\n")?;
        drop(db);
        assert_eq!(resume_cleanup(root)?, 1);
        assert_eq!(std::fs::read_to_string(path)?, "{\"wall_ns\":25}\n");
        assert_eq!(resume_cleanup(root)?, 0);
        Ok(())
    }
    #[test]
    fn pinned_payload_is_retired_only_after_last_packed_reference() -> Result<()> {
        let tmp=tempfile::tempdir()?;
        let root=tmp.path();
        let db=store::open(root)?;
        let q=crate::live::Queue::shared(root)?;
        for wall_ns in [100,200,300] {
            crate::records::insert_event(&db,root,1,&crate::Record{kind:"heard".into(),source:"mic".into(),host_ns:0,wall_ns,utterance_ids:vec![],payload:serde_json::json!({"word":"shared-marker"})})?;
        }
        assert_eq!(crate::chunks::pack_evidence(&db,&q,root,150)?,1);
        assert_eq!(crate::chunks::pack_evidence(&db,&q,root,250)?,1);
        run(root,&Request::new(200,301,&[Kind::All],"fixture")?,true)?;
        drop(db);
        let db=store::open(root)?;
        assert_eq!(db.query_row("SELECT count(*) FROM payloads",[],|r|r.get::<_,i64>(0))?,1);
        run(root,&Request::new(100,101,&[Kind::All],"fixture")?,true)?;
        drop(db);
        let db=store::open(root)?;
        assert_eq!(db.query_row("SELECT count(*) FROM payloads",[],|r|r.get::<_,i64>(0))?,0);
        Ok(())
    }
    #[test]
    fn later_packed_copy_of_forgotten_line_is_removed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let db = store::open(root)?;
        let queue = crate::live::Queue::shared(root)?;
        db.execute(
            "INSERT INTO main.utterances(session,id,wall_ms,text) VALUES(1,'id',2,'secret')",
            [],
        )?;
        for (line, word) in [("id", "secret"), ("other", "keep")] {
            crate::records::insert_event(
                &db,
                root,
                1,
                &crate::Record {
                    kind: "agent_send".into(),
                    source: "mic".into(),
                    utterance_ids: vec![line.into()],
                    host_ns: 0,
                    wall_ns: 10000000,
                    payload: serde_json::json!({"word":word}),
                },
            )?;
        }
        assert_eq!(
            crate::chunks::pack_evidence(&db, &queue, root, 11000000)?,
            2
        );
        run(
            root,
            &Request::new(2000000, 3000000, &[Kind::All], "fixture")?,
            false,
        )?;
        assert_eq!(
            db.query_row(
                "SELECT group_concat(utterance_ids) FROM evidence",
                [],
                |r| r.get::<_, String>(0)
            )?,
            r#"["other"]"#
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM payloads", [], |r| r.get::<_, i64>(0))?,
            1
        );
        Ok(())
    }
    #[test]
    fn missing_word_times_roll_back_the_cut() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = store::open(dir.path())?;
        db.execute("INSERT INTO utterances(session,id,wall_ms,start_ns,end_ns,text) VALUES(1,'u',4,0,3000000,'keep')",[])?;
        assert!(
            run(
                dir.path(),
                &Request::new(2000000, 3000000, &[Kind::All], "fixture")?,
                false
            )
            .is_err()
        );
        assert_eq!(
            db.query_row("SELECT text FROM utterances", [], |r| r.get::<_, String>(0))?,
            "keep"
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM forgotten_ranges", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        Ok(())
    }
    #[test]
    fn timed_transcript_keeps_both_edges() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = store::open(dir.path())?;
        let words = serde_json::json!([{"text":"before","start_ns":0,"end_ns":1000000},{"text":"secret","start_ns":1000000,"end_ns":2000000},{"text":"after","start_ns":2000000,"end_ns":3000000}]);
        db.execute("INSERT INTO utterances(session,id,source_id,wall_ms,start_ns,end_ns,text,words) VALUES(1,'u','mic',4,0,3000000,'before secret after',?)",[words.to_string()])?;
        timeline::utterance(&db, 1, "u")?;
        run(
            dir.path(),
            &Request::new(2000000, 3000000, &[Kind::All], "fixture")?,
            false,
        )?;
        for table in ["utterances", "timeline_chunks"] {
            let texts = db.query_row(
                &format!("SELECT group_concat(text) FROM {table}"),
                [],
                |r| r.get::<_, String>(0),
            )?;
            assert!(
                texts.contains("before") && texts.contains("after") && !texts.contains("secret"),
                "{texts}"
            );
        }
        Ok(())
    }
    #[test]
    fn continuous_cut_is_half_open_and_dry_run_rolls_back() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = store::open(dir.path())?;
        for ms in [1, 2, 3] {
            db.execute(
                "INSERT INTO main.utterances(session,id,wall_ms,text) VALUES(1,?1,?1,'marker')",
                [ms],
            )?;
        }
        let req = Request::new(2000000, 3000000, &[Kind::All], "fixture")?;
        assert_eq!(dry_run(dir.path(), &req)?.rows("utterances"), 1);
        assert_eq!(
            db.query_row("SELECT count(*) FROM utterances", [], |r| r
                .get::<_, i64>(0))?,
            3
        );
        assert_eq!(run(dir.path(), &req, false)?.rows("utterances"), 1);
        db.execute(
            "INSERT INTO main.utterances(session,id,wall_ms,text) VALUES(1,'late',2,'late')",
            [],
        )?;
        assert_eq!(
            db.query_row("SELECT sum(wall_ms) FROM utterances", [], |r| r
                .get::<_, i64>(0))?,
            4
        );
        Ok(())
    }
    #[test]
    fn forget_between_pack_snapshot_and_commit_cannot_resurrect_input() -> Result<()> {
        for evidence in [false,true] {
            let tmp=tempfile::tempdir()?;
            let root=tmp.path();
            let db=store::open(root)?;
            let q=crate::live::Queue::shared(root)?;
            db.execute("INSERT INTO main.blocks(segment,source_id,host_ns,rate,channels,frames,codec,discontinuity,wall_ns) VALUES(1,'mic',1,16000,1,16,'zero',0,2000000)",[])?;
            crate::records::insert_event(&db,root,1,&crate::Record{kind:"tts_error".into(),source:"synthesis".into(),utterance_ids:vec![],host_ns:0,wall_ns:2000000,payload:serde_json::json!({"text":"marker-cut"})})?;
            let path=root.to_path_buf();
            crate::chunks::BEFORE_PACK_COMMIT.with(|slot|slot.set(Some(Box::new(move ||{
                run(&path,&Request::new(2000000,3000000,&[Kind::All],"fixture").unwrap(),false).unwrap();
            }))));
            let pack=if evidence {crate::chunks::pack_evidence}else{crate::chunks::pack_blocks};
            assert!(format!("{:#}",pack(&db,&q,root,5000000).unwrap_err()).contains("invalidated pack snapshot"));
            drop(db);
            let db=store::open(root)?;
            for table in ["cold_chunks","blocks","evidence"] {
                assert_eq!(db.query_row(&format!("SELECT count(*) FROM {table}"),[],|r|r.get::<_,i64>(0))?,0,"{table}");
            }
        }
        Ok(())
    }
    #[test]
    fn packed_capture_is_cut_without_losing_its_neighbours() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let db = store::open(root)?;
        let q = crate::live::Queue::shared(root)?;
        for ms in [1, 2, 3] {
            db.execute("INSERT INTO main.blocks(segment,source_id,host_ns,rate,channels,frames,codec,discontinuity,wall_ns) VALUES(1,'mic',?1,16000,1,16,'zero',0,?1)",[ms*1000000])?;
        }
        assert_eq!(crate::chunks::pack_blocks(&db, &q, root, 5000000)?, 3);
        let req = Request::new(2000000, 3000000, &[Kind::All], "fixture")?;
        assert_eq!(dry_run(root, &req)?.rows("blocks"), 1);
        assert_eq!(
            db.query_row("SELECT count(*) FROM cold_chunks", [], |r| r
                .get::<_, i64>(0))?,
            1
        );
        assert_eq!(run(root, &req, false)?.rows("blocks"), 1);
        assert_eq!(
            db.query_row("SELECT sum(wall_ns) FROM blocks", [], |r| r
                .get::<_, i64>(0))?,
            4000000
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM cold_chunks", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        Ok(())
    }
    #[test]
    fn shared_object_in_separate_packs_preserves_neighbour_on_reopen() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = store::open(dir.path())?;
        let tx = db.unchecked_transaction()?;
        let samples: Vec<_> = (0..32).map(|i| i as f32 / 32.).collect();
        let key = audio::put_lossless(&tx, dir.path(), store::HOT, 16000, 1, &samples)?;
        for (offset, wall) in [(0, 1000000), (16, 3000000)] {
            tx.execute("INSERT INTO blocks(segment,source_id,host_ns,rate,channels,frames,codec,discontinuity,object_id,offset_frames,wall_ns)
                VALUES(1,'mic',?1,16000,1,16,'cold-ref',0,?2,?3,?1)",params![wall,key,offset])?;
        }
        tx.commit()?;
        let q=crate::live::Queue::shared(dir.path())?;
        assert_eq!(crate::chunks::pack_blocks(&db,&q,dir.path(),2000000)?,1);
        assert_eq!(crate::chunks::pack_blocks(&db,&q,dir.path(),4000000)?,1);
        run(dir.path(),&Request::new(1250000,1750000,&[Kind::All],"fixture")?,true)?;
        drop(db);
        let tx=store::open(dir.path())?;
        let ids = tx
            .prepare("SELECT id FROM blocks ORDER BY wall_ns")?
            .query_map([], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(ids.len(), 3);
        for (id, expected) in ids
            .into_iter()
            .zip([&samples[..4], &samples[12..16], &samples[16..]])
        {
            assert_eq!(audio::read_block(&tx, id)?.samples, expected);
        }
        assert!(!audio::catalogued(&tx, &key)?);
        Ok(())
    }
    #[test]
    fn exact_middle_of_shared_object_keeps_both_edges_and_sibling() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = store::open(dir.path())?;
        let tx = db.unchecked_transaction()?;
        let samples: Vec<_> = (0..32).map(|i| i as f32 / 32.).collect();
        let key = audio::put_lossless(&tx, dir.path(), store::HOT, 16000, 1, &samples)?;
        for (offset, wall) in [(0, 1000000), (16, 3000000)] {
            tx.execute("INSERT INTO blocks(segment,source_id,host_ns,rate,channels,frames,codec,discontinuity,object_id,offset_frames,wall_ns)
                VALUES(1,'mic',?1,16000,1,16,'f32-zstd',0,?2,?3,?1)",params![wall,key,offset])?;
        }
        cut(
            &tx,
            dir.path(),
            1250000,
            1750000,
            true,
            &mut Report::default(),
        )?;
        let ids = tx
            .prepare("SELECT id FROM blocks ORDER BY wall_ns")?
            .query_map([], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(ids.len(), 3);
        for (id, expected) in ids
            .into_iter()
            .zip([&samples[..4], &samples[12..16], &samples[16..]])
        {
            assert_eq!(audio::read_block(&tx, id)?.samples, expected);
        }
        assert!(!audio::catalogued(&tx, &key)?);
        Ok(())
    }
    /// 15 Dec 22:18 lossless policy: forget slicing on both hot and cold (including non-speech age tier)
    /// audio blocks preserves exact native rate, channels, and float32 bits (quiet, `-0.0`, 24-bit,
    /// stereo, above full scale) on surviving prefix, suffix, and untouched sibling blocks while
    /// removing the forgotten span and securely retiring the shared object.
    #[test]
    fn forget_slicing_preserves_native_bits_across_hot_and_cold_tiers() -> Result<()> {
        for compact_first in [false, true] {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let db = store::open(root)?;
            let sid = store::ensure_session(&db, "session-forget-lossless")?;
            let seg = store::create_segment(&db, sid, "cap", 1_000_000_000, 0, "native")?;
            db.execute("INSERT INTO sources VALUES(?1,'mic','{\"kind\":{\"InputDevice\":{}},\"id\":\"mic\"}',0,NULL)", [seg])?;
            // 96 frames stereo @ 48 kHz (2 ms total): two 48-frame (1 ms) blocks sharing one object.
            // Every region (prefix, cut middle, suffix, untouched sibling) carries quiet, -0.0,
            // subnormal, 24-bit precision, and above-full-scale stereo values.
            let special: [f32; 8] = [
                1e-9,
                -0.0,
                f32::from_bits(1),
                1.0 / 16_777_216.0,
                ((1u32 << 23) - 1) as f32 / (1u32 << 23) as f32,
                -1.0 / 16_777_216.0,
                1.5,
                -2.25,
            ];
            let samples: Vec<f32> = (0..192)
                .map(|i| {
                    if i % 12 < 8 {
                        special[i % 12]
                    } else {
                        ((i as f32 * 0.037).sin() * 0.4) + (i as f32 * 1e-7)
                    }
                })
                .collect();
            let hot_obj = audio::encode_hot(48_000, 2, &samples)?;
            assert_eq!(hot_obj.codec, "f32-zstd-planar-v1");
            audio::publish(&db, root, store::HOT, std::slice::from_ref(&hot_obj))?;
            // Block 0: wall [1_000_000, 2_000_000) ns (48 frames); Block 1: wall [2_000_000, 3_000_000) ns (48 frames).
            // Contiguous host_ns so compaction groups both blocks into one shared cold object too.
            for (offset, host, wall) in [(0i64, 0i64, 1_000_000i64), (48, 1_000_000, 2_000_000)] {
                db.execute(
                    "INSERT INTO blocks(segment,source_id,host_ns,rate,channels,frames,codec,discontinuity,object_id,offset_frames,wall_ns)
                     VALUES(?1,'mic',?2,48000,2,48,'f32-zstd',0,?3,?4,?5)",
                    params![seg, host, hot_obj.id, offset, wall],
                )?;
            }
            if compact_first {
                // Mark the span non-speech via silero VAD to verify cold non-speech stays lossless too.
                let journal = crate::Journal::open(&store::session_path(root, "session-forget-lossless"))?;
                journal.append(&crate::Record {
                    kind: "model_output".into(),
                    source: "mic".into(),
                    utterance_ids: vec![],
                    host_ns: 0,
                    wall_ns: 1,
                    payload: serde_json::json!({
                        "model": "silero",
                        "input": {"source": "mic", "start_ns": 0, "end_ns": 10_000_000},
                        "probability": 0.01
                    }),
                })?;
                drop(journal);
                let receipt = crate::compact::compact_audio(root, crate::DAY_NS + 10_000_000_000, 32000, 10)?;
                assert_eq!(receipt.audio_groups, 1, "{receipt:?}");
                assert!(receipt.errors.is_empty(), "{receipt:?}");
            }
            let shared_obj: String = db.query_row("SELECT object_id FROM blocks WHERE host_ns=0", [], |r| r.get(0))?;
            let sibling_obj: String = db.query_row("SELECT object_id FROM blocks WHERE host_ns=1000000", [], |r| r.get(0))?;
            assert_eq!(shared_obj, sibling_obj, "compact_first={compact_first}: both blocks share one object");
            drop(db);
            // Forget the middle half of Block 0: [1_250_000, 1_750_000) ns -> frames [12, 36) of Block 0.
            run(root, &Request::new(1_250_000, 1_750_000, &[Kind::All], "fixture")?, true)?;
            let reopened = store::open(root)?;
            let ids: Vec<i64> = {
                let mut stmt = reopened.prepare("SELECT id FROM blocks ORDER BY wall_ns")?;
                let rows = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            assert_eq!(ids.len(), 3, "compact_first={compact_first}: prefix, suffix, and untouched sibling");
            let expected_slices = [
                &samples[0..12 * 2],       // Block 0 prefix: frames 0..12
                &samples[36 * 2..48 * 2],  // Block 0 suffix: frames 36..48
                &samples[48 * 2..96 * 2],  // Block 1 sibling: frames 0..48
            ];
            for (id, expected) in ids.into_iter().zip(expected_slices) {
                let got = audio::read_block(&reopened, id)?;
                assert_eq!((got.rate, got.channels), (48_000, 2), "compact_first={compact_first}");
                assert_eq!(
                    audio::pcm_bytes(&got.samples),
                    audio::pcm_bytes(expected),
                    "compact_first={compact_first}: surviving forget slice must be bit-exact"
                );
            }
            // The original shared object holding the forgotten middle of Block 0 must be retired and gone.
            assert!(!audio::catalogued(&reopened, &shared_obj)?, "compact_first={compact_first}: cut object retired");
        }
        Ok(())
    }
}

// A checksum identifies immutable contents. Resolve old, unindexed chunks
// outside the capture writer. A concurrent publication invalidates the plan.
#[derive(Default, Clone)]
pub(super) struct ColdPlan {
    catalog: BTreeMap<i64, String>,
    range: std::ops::Range<u64>,
    hot: Vec<Callback>,
    clocks: Vec<(i64, i64, i64, i64)>,
    callbacks: BTreeSet<i64>,
    lines:BTreeSet<(i64,String)>,
    legacy_payloads:Vec<(String,i64)>,
    legacy_lines:BTreeSet<(i64,String)>,
    selected: BTreeSet<i64>,
    affected: BTreeSet<String>,
}
// Delivery-time bounds cannot exclude speech captured earlier. Inspect immutable
// bodies on the reader, then validate only row identities and clocks on the writer.
#[derive(Clone, PartialEq)]
struct Callback {
    id: i64,
    session: i64,
    kind: String,
    host: i64,
    body: String,
}

fn hot_callbacks(db: &Connection) -> Result<Vec<Callback>> {
    Ok(db.prepare("SELECT id,session,kind,host_ns,payload_id FROM main.evidence
        WHERE kind IN ('listen_event','obsolete_worker_event','deferred_final_cancelled','command_decision','speech_line')
        ORDER BY id")?.query_map([], |r| Ok(Callback {
            id: r.get(0)?, session: r.get(1)?, kind: r.get(2)?, host: r.get(3)?, body: r.get(4)?,
        }))?.collect::<rusqlite::Result<_>>()?)
}

fn clocks(db: &Connection) -> Result<Vec<(i64, i64, i64, i64)>> {
    Ok(db.prepare("SELECT id,session,host_origin_ns,wall_unix_ns FROM main.segments
        UNION ALL SELECT -id,session,start_ns,wall_ns FROM main.video_segments WHERE wall_ns>0
        ORDER BY 1")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

impl Callback {
    fn hit(&self, db: &Connection, root: &Path, range: std::ops::Range<u64>,
           local: Option<&[u8]>, dec: &mut zstd::bulk::Decompressor<'_>,
           selected: &mut BTreeSet<i64>) -> Result<bool> {
        let external;
        let mut owner = None;
        let bytes = if let Some(bytes) = local {
            bytes
        } else {
            external = if let Some((raw, codec, data)) = db.prepare_cached(
                "SELECT raw_bytes,codec,data FROM main.payloads WHERE id=?")?
                .query_row([&self.body], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get(2)?))).optional()? {
                crate::records::payload_body(db, root, &self.body, raw as usize, &codec, data, dec)?
            } else {
                owner = Some(db.query_row("SELECT chunk FROM main.packed_payloads WHERE id=?",
                    [&self.body], |r| r.get::<_, i64>(0))?);
                crate::chunks::packed_body(db, root, &self.body)?
            };
            external.as_slice()
        };
        ensure!(crate::hash(bytes) == self.body, "Speech callback checksum mismatch");
        let payload = serde_json::from_slice(bytes)?;
        let hit = command_words(db, self.session, &self.kind, &payload, |lo,hi| Ok(lo < range.end && hi > range.start))?
            || callback_span(db, self.session, &self.kind, self.host as u64, &payload)?
            .is_some_and(|(lo, hi)| lo < range.end && hi > range.start);
        if hit {
            // A shared body may live in a different chunk from its last reference.
            selected.extend(owner);
        }
        Ok(hit)
    }
}

fn catalog(db: &Connection) -> Result<BTreeMap<i64, String>> {
    Ok(db
        .prepare("SELECT id,sha256 FROM cold_chunks WHERE kind IN ('blocks','evidence')")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}
pub(super) fn plan(root: &Path, request: &Request, from: u64, to: u64) -> Result<ColdPlan> {
    use rusqlite::types::Value;
    let mut plan = ColdPlan::default();
    if !request.kinds.contains(&Kind::All) {
        return Ok(plan);
    }
    let db = store::read_index(root)?;
    let (a, b) = (from as i64, to as i64);
    db.execute_batch("BEGIN")?;
    plan.catalog = catalog(&db)?;
    plan.clocks = clocks(&db)?;
    plan.range = from..to;
    plan.hot = hot_callbacks(&db)?;
    let mut dec = zstd::bulk::Decompressor::with_dictionary(crate::records::DICTIONARY)?;
    for event in &plan.hot {
        if event.hit(&db, root, from..to, None, &mut dec, &mut plan.selected)? {
            plan.callbacks.insert(event.id);
        }
    }
    let evidence = db.prepare("SELECT id FROM cold_chunks WHERE kind='evidence'")?
        .query_map([], |r| r.get::<_, i64>(0))?.collect::<rusqlite::Result<BTreeSet<_>>>()?;
    let lines:BTreeSet<(i64,String)>=db.prepare("SELECT session,id FROM utterances WHERE (wall_ms*1000000>?1 OR (wall_ms*1000000=?1 AND coalesce(end_ns-start_ns,0)<=0)) AND wall_ms*1000000-max(0,coalesce(end_ns-start_ns,0))<?2")?
        .query_map(params![a,b],|r|Ok((r.get(0)?,r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    let mut refs = db.prepare("SELECT chunk_id FROM cold_lines WHERE session=? AND line=?")?;
    for (session, line) in &lines {
        for id in refs.query_map(params![session, line], |r| r.get::<_, i64>(0))? {
            plan.selected.insert(id?);
        }
    }
    plan.affected=db.prepare("SELECT DISTINCT object_id FROM blocks WHERE object_id IS NOT NULL AND wall_ns<?2 AND wall_ns+(frames*1000000000+rate-1)/rate>?1")?
        .query_map(params![a,b],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let mut owners = BTreeMap::<String, Vec<i64>>::new();
    let mut bounds =
        db.prepare("SELECT start_ns,end_ns FROM cold_wall WHERE chunk_id=?1 AND digest=?2")?;
    for (&id, sha) in &plan.catalog {
        let span: Option<(i64, i64)> = bounds
            .query_row(params![id, sha], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        if !evidence.contains(&id) && span.is_some_and(|(lo, hi)| hi <= a || lo >= b) {
            continue;
        }
        let tables = crate::chunks::load(&db, root, id)?;
        let mut bodies = std::collections::HashMap::new();
        for (_, cols, rows) in tables.iter().filter(|t| t.0 == "payloads") {
            let data = cols.iter().position(|c| c == "data").context("Missing cold data")?;
            for row in rows {
                if let (Value::Text(key), Value::Blob(bytes)) = (&row[0], &row[data]) {
                    bodies.insert(key.as_str(), bytes.as_slice());
                }
            }
        }
        for (kind, cols, rows) in &tables {
            if kind == "payloads" {
                continue;
            }
            let col = |name: &str| {
                cols.iter()
                    .position(|v| v == name)
                    .context("Missing cold column")
            };
            let wall = col("wall_ns")?;
            for row in rows {
                let number = |i: usize| match row.get(i) {
                    Some(Value::Integer(n)) => Ok(*n),
                    _ => anyhow::bail!("Invalid cold time"),
                };
                let start = number(wall)?;
                let end = if kind == "blocks" {
                    let rate = number(col("rate")?)?;
                    ensure!(rate > 0, "Invalid cold rate");
                    start + (number(col("frames")?)? * 1_000_000_000 + rate - 1) / rate
                } else {
                    start + 1
                };
                if kind == "evidence" {
                    let Value::Text(name) = &row[col("kind")?] else { anyhow::bail!("Invalid evidence kind") };
                    if matches!(name.as_str(), "listen_event" | "obsolete_worker_event" | "deferred_final_cancelled" | "command_decision" | "speech_line") {
                        let Value::Text(key) = &row[col("payload_id")?] else { anyhow::bail!("Missing callback body") };
                        let event = Callback {
                            id: number(col("id")?)?, session: number(col("session")?)?,
                            host: number(col("host_ns")?)?, kind: name.clone(), body: key.clone(),
                        };
                        if event.hit(&db, root, from..to, bodies.get(key.as_str()).copied(), &mut dec, &mut plan.selected)? {
                            plan.selected.insert(id);
                            plan.callbacks.insert(event.id);
                        }
                    }
                }
                if kind == "evidence" && span.is_none() {
                    let session = number(col("session")?)?;
                    if let Value::Text(body)=&row[col("payload_id")?] {plan.legacy_payloads.push((body.clone(),id));}
                    if let Value::Text(raw) = &row[col("utterance_ids")?] {
                        plan.legacy_lines.extend(serde_json::from_str::<Vec<String>>(raw)?.into_iter().map(|line|(session,line)));
                        if serde_json::from_str::<Vec<String>>(raw)?
                            .into_iter()
                            .any(|line| lines.contains(&(session, line)))
                        {
                            plan.selected.insert(id);
                        }
                    }
                }
                let hit = start < b && end > a;
                if hit {
                    plan.selected.insert(id);
                }
                if kind == "blocks" {
                    if let Value::Text(key) = &row[col("object_id")?] {
                        if span.is_none() {
                            owners.entry(key.clone()).or_default().push(id);
                        }
                        if hit {
                            plan.affected.insert(key.clone());
                        }
                    }
                }
            }
        }
    }
    let mut indexed = db.prepare("SELECT chunk_id FROM cold_objects WHERE object_id=?")?;
    for object in &plan.affected {
        if let Some(ids) = owners.get(object) {
            plan.selected.extend(ids);
        }
        for id in indexed.query_map([object], |r| r.get::<_, i64>(0))? {
            plan.selected.insert(id?);
        }
    }
    plan.lines=lines;
    db.execute_batch("COMMIT")?;
    refresh_callbacks(&db, root, &mut plan)?;
    Ok(plan)
}
// The scan may take much longer than a capture batch. Catch up on a
// fresh reader snapshot (including shared packed bodies), keeping only
// the short handoff to the writer subject to the bounded delta check.
fn refresh_callbacks(db: &Connection, root: &Path, plan: &mut ColdPlan) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    let now = hot_callbacks(&tx)?;
    ensure!(now.starts_with(&plan.hot) && plan.catalog == catalog(&tx)? && plan.clocks == clocks(&tx)?,
        "Archive changed during preparation. Retry this Forget.");
    let mut dec = zstd::bulk::Decompressor::with_dictionary(crate::records::DICTIONARY)?;
    for event in &now[plan.hot.len()..] {
        if event.hit(&tx, root, plan.range.clone(), None, &mut dec, &mut plan.selected)? {
            plan.callbacks.insert(event.id);
        }
    }
    plan.hot = now;
    tx.commit()?;
    Ok(())
}

fn thaw(db: &Connection, root: &Path, plan: &ColdPlan, report: &mut Report) -> Result<()> {
    use crate::chunks;
    ensure!(
        plan.catalog == catalog(db)? && plan.clocks == clocks(db)?,
        "Archive changed during preparation. Retry this Forget."
    );
    // Ordinary capture appends while we scan packs. Accept unrelated hot
    // additions, but never trust replaced rows or decompress a pack here.
    let now = hot_callbacks(db)?;
    let retry = "Archive changed during preparation. Retry this Forget.";
    ensure!(now.starts_with(&plan.hot), "{retry}");
    let additions = &now[plan.hot.len()..];
    if !additions.is_empty() {
        ensure!(additions.len() <= 256, "{retry}");
        let mut dec = zstd::bulk::Decompressor::with_dictionary(crate::records::DICTIONARY)?;
        let mut owners = BTreeSet::new();
        for event in additions {
            ensure!(db.query_row("SELECT EXISTS(SELECT 1 FROM main.payloads WHERE id=? AND data IS NOT NULL AND codec!='json-packed-v1' AND raw_bytes BETWEEN 0 AND 1048576)",
                [&event.body], |r| r.get::<_,bool>(0))?, "{retry}");
            ensure!(!event.hit(db, root, plan.range.clone(), None, &mut dec, &mut owners)?, "{retry}");
        }
    }
    for (body,id) in &plan.legacy_payloads {
        db.execute("INSERT OR IGNORE INTO cold_payload_refs VALUES(?,?)",params![body,id])?;
    }
    for &id in &plan.selected {
        let (kind, pack, sha): (String, String, String) = db.query_row(
            "SELECT kind,pack,sha256 FROM cold_chunks WHERE id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let tables = chunks::load(db, root, id)?;
        let (_, _, rows) = tables
            .iter()
            .find(|t| t.0 == kind)
            .context("Missing cold table")?;
        let before = db.total_changes();
        chunks::insert_rows(db, &tables, &kind, &format!("main.{kind}"))?;
        ensure!(
            db.total_changes() - before == rows.len() as u64,
            "Cold rows collide with live data"
        );
        if kind == "evidence" {
            chunks::insert_rows(db, &tables, "payloads", "main.payloads")?;
            db.execute("DELETE FROM packed_payloads WHERE chunk=?", [id])?;
        }
        for table in [
            "cold_capture_spans",
            "cold_capture_indexed",
            "cold_wall",
            "cold_objects",
            "cold_lines",
            "cold_payload_refs",
        ] {
            db.execute(&format!("DELETE FROM {table} WHERE chunk_id=?"), [id])?;
        }
        db.execute("DELETE FROM cold_chunks WHERE id=?", [id])?;
        store::queue_gc(db, &pack, &store::chunk_key(&sha))?;
        report.packs.insert(pack);
        report.count("cold_chunks", 1, 0);
    }
    for object in &plan.affected {
        db.execute("DELETE FROM packed_audio_refs WHERE object_id=?", [object])?;
    }
    Ok(())
}

// Preserve both neighbours of a crossing final. Keep only independently
// timed tokens. Notes and decisions belong to the original whole final.
fn retain_words(db: &Connection, a: i64, b: i64) -> Result<()> {
    let mut stmt=db.prepare("SELECT u.session,u.id,u.wall_ms*1000000,u.start_ns,u.end_ns,u.words
        FROM main.utterances u JOIN temp.cut_lines l USING(session,id)
        WHERE u.end_ns>u.start_ns AND (u.wall_ms*1000000-(u.end_ns-u.start_ns)<?1 OR u.wall_ms*1000000>?2)")?;
    let mut rows = stmt.query(params![a, b])?;
    while let Some(row) = rows.next()? {
        let (session, id, wall, start, end, raw): (i64, String, i64, i64, i64, Option<String>) = (
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
        );
        let tokens: Vec<serde_json::Value> = serde_json::from_str(raw.as_deref().unwrap_or("[]"))?;
        ensure!(
            !tokens.is_empty(),
            "Cannot safely split an untimed transcript at this boundary"
        );
        let mut sides = [vec![], vec![]];
        for w in tokens {
            let x = w["start_ns"].as_i64().context("missing word start")?;
            let y = w["end_ns"].as_i64().context("missing word end")?;
            ensure!(
                start <= x && x <= y && y <= end && w["text"].is_string(),
                "invalid transcript timing"
            );
            if wall - (end - y) <= a && wall - (end - x) < a {
                sides[0].push(w)
            } else if wall - (end - x) >= b {
                sides[1].push(w)
            }
        }
        for (side, words) in sides.into_iter().enumerate() {
            if words.is_empty() {
                continue;
            }
            let x = words[0]["start_ns"].as_i64().unwrap();
            let y = words.last().unwrap()["end_ns"].as_i64().unwrap();
            let text = words
                .iter()
                .map(|w| w["text"].as_str().unwrap())
                .collect::<Vec<_>>()
                .join(" ");
            let child = format!("{id}:retain:{a}:{side}");
            let ms = (wall - (end - y) + if side == 1 { 999999 } else { 0 }) / 1000000;
            ensure!(db.execute("INSERT INTO main.utterances(session,id,wall_ms,source_id,source,speaker,start_ns,end_ns,text,words,notes)
                SELECT session,?3,?4,source_id,source,speaker,?5,?6,?7,?8,'[]' FROM main.utterances WHERE session=?1 AND id=?2",
                params![session,id,child,ms,x,y,text,serde_json::to_string(&words)?])?==1,"could not preserve transcript edge");
            db.execute(
                "INSERT INTO temp.retained_lines VALUES(?,?)",
                params![session, child],
            )?;
        }
    }
    Ok(())
}

pub(super) fn continuous(
    db: &Connection,
    root: &Path,
    from: u64,
    to: u64,
    publish: bool,
    plan: &ColdPlan,
    report: &mut Report,
) -> Result<()> {
    let (a, b) = (from as i64, to as i64);
    thaw(db, root, plan, report)?;
    let affected=db.prepare("SELECT DISTINCT c.id,c.object_id FROM clips c JOIN agent_clip_spans s ON c.id=s.clip_id WHERE c.origin='agent' AND s.start_ns<?2 AND s.end_ns>?1")?
        .query_map(params![a,b],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, object) in affected {
        db.execute("DELETE FROM agent_clip_spans WHERE clip_id=?3 AND start_ns<?2 AND end_ns>?1",params![a,b,id])?;
        if db.execute("DELETE FROM clips WHERE id=?1 AND NOT EXISTS(SELECT 1 FROM agent_clip_spans WHERE clip_id=?1)",[id])?==0 {
            db.execute("UPDATE clips SET created_wall_ns=(SELECT min(start_ns) FROM agent_clip_spans WHERE clip_id=?1) WHERE id=?1",[id])?;
            continue;
        }
        report.count("clips",1,0);
        let pack:Option<String>=db.query_row("SELECT pack FROM audio_objects WHERE id=?1 AND NOT EXISTS(SELECT 1 FROM clips WHERE object_id=?1) AND NOT EXISTS(SELECT 1 FROM blocks WHERE object_id=?1) AND NOT EXISTS(SELECT 1 FROM packed_audio_refs WHERE object_id=?1) AND NOT EXISTS(SELECT 1 FROM audio_spans WHERE object_id=?1)",[&object],|r|r.get(0)).optional()?;
        if let Some(pack)=pack {
            store::queue_gc(db,&pack,&store::audio_key(&object))?;
            report.packs.insert(pack);
            db.execute("DELETE FROM audio_objects WHERE id=?",[object])?;
            report.count("audio_objects",1,0);
        }
    }
    cut(db, root, from, to, publish, report)?;
    db.execute_batch("CREATE TEMP TABLE retained_lines(session INTEGER,id TEXT); CREATE TEMP TABLE IF NOT EXISTS cut_payloads(id TEXT PRIMARY KEY); DELETE FROM temp.cut_payloads;
        CREATE TEMP TABLE IF NOT EXISTS cut_lines(session INTEGER,id TEXT,PRIMARY KEY(session,id)); DELETE FROM temp.cut_lines;")?;
    db.execute("INSERT INTO temp.cut_lines SELECT session,id FROM main.utterances WHERE (wall_ms*1000000>?1 OR (wall_ms*1000000=?1 AND coalesce(end_ns-start_ns,0)<=0)) AND wall_ms*1000000-max(0,coalesce(end_ns-start_ns,0))<?2",params![a,b])?;
    let current=db.prepare("SELECT session,id FROM temp.cut_lines")?.query_map([],|r|Ok((r.get(0)?,r.get(1)?)))?.collect::<rusqlite::Result<BTreeSet<_>>>()?;
    for line in current.difference(&plan.lines) {
        ensure!(!plan.legacy_lines.contains(line) && !db.query_row("SELECT EXISTS(SELECT 1 FROM cold_lines WHERE session=? AND line=?)",params![line.0,line.1],|r|r.get::<_,bool>(0))?,"Packed transcript link changed. Retry this Forget.");
    }
    retain_words(db, a, b)?;
    db.execute(
        "INSERT OR IGNORE INTO main.forgotten_lines SELECT session,id FROM temp.cut_lines",
        [],
    )?;
    db.execute_batch("CREATE TEMP TABLE cut_callbacks(id INTEGER PRIMARY KEY)")?;
    {
        let mut insert = db.prepare("INSERT INTO temp.cut_callbacks VALUES(?)")?;
        for id in &plan.callbacks {
            insert.execute([id])?;
        }
    }
    let predicate = "evidence.id IN (SELECT id FROM temp.cut_callbacks) OR (wall_ns>=?1 AND wall_ns<?2 AND kind IN ('tts_model_output','tts_error','heard','said','transcript','utterance','vad','send_context','agent_send','speak_back','silero','utterance_binding','transcript_segment','listen','asr','final_utterance')) OR EXISTS(SELECT 1 FROM json_each(CASE WHEN json_valid(utterance_ids) THEN utterance_ids ELSE '[]' END) j JOIN temp.cut_lines l ON l.id=j.value AND l.session=evidence.session)";
    db.execute(
        &format!("INSERT OR IGNORE INTO forgotten_commands
                  SELECT session,id FROM main.evidence WHERE kind='command_decision' AND ({predicate})"),
        params![a, b],
    )?;
    db.execute(&format!("INSERT OR IGNORE INTO temp.cut_payloads SELECT payload_id FROM main.evidence WHERE {predicate}"),params![a,b])?;
    let n = db.execute(
        &format!("DELETE FROM main.evidence WHERE {predicate}"),
        params![a, b],
    )?;
    report.count("evidence", n as u64, 0);
    let n=db.execute("DELETE FROM main.payloads WHERE id IN (SELECT id FROM temp.cut_payloads) AND (chunk IS NULL OR chunk=0) AND NOT EXISTS(SELECT 1 FROM cold_payload_refs WHERE payload_id=payloads.id) AND NOT EXISTS(SELECT 1 FROM main.evidence WHERE payload_id=payloads.id)",[])?;
    report.count("payloads", n as u64, 0);
    for (table, pred) in [
        (
            "utterances",
            "(session,id) IN (SELECT session,id FROM temp.cut_lines)",
        ),
        ("vad_blocks", "wall_start_ns<?2 AND wall_end_ns>?1"),
        (
            "transcript_events",
            "EXISTS(SELECT 1 FROM segments s WHERE s.id=(SELECT id FROM segments WHERE session=transcript_events.session AND host_origin_ns<=transcript_events.host_ns ORDER BY host_origin_ns DESC,id DESC LIMIT 1) AND s.wall_unix_ns+transcript_events.host_ns-s.host_origin_ns>=?1 AND s.wall_unix_ns+transcript_events.host_ns-s.host_origin_ns<?2)",
        ),
        (
            "timeline_finals",
            "EXISTS(SELECT 1 FROM segments s WHERE s.id=(SELECT id FROM segments WHERE session=timeline_finals.session AND host_origin_ns<=timeline_finals.end_ns ORDER BY host_origin_ns DESC,id DESC LIMIT 1) AND s.wall_unix_ns+timeline_finals.end_ns-s.host_origin_ns>=?1 AND s.wall_unix_ns+timeline_finals.end_ns-s.host_origin_ns<?2)",
        ),
        (
            "audio_activity",
            "EXISTS(SELECT 1 FROM segments s WHERE s.id=(SELECT id FROM segments WHERE session=audio_activity.session AND host_origin_ns<=audio_activity.start_ns ORDER BY host_origin_ns DESC,id DESC LIMIT 1) AND s.wall_unix_ns+audio_activity.end_ns-s.host_origin_ns>?1 AND s.wall_unix_ns+audio_activity.start_ns-s.host_origin_ns<?2)",
        ),
        (
            "audio_activity_levels",
            "EXISTS(SELECT 1 FROM segments s WHERE s.id=(SELECT id FROM segments WHERE session=audio_activity_levels.session AND host_origin_ns<=audio_activity_levels.start_ns ORDER BY host_origin_ns DESC,id DESC LIMIT 1) AND s.wall_unix_ns+audio_activity_levels.start_ns-s.host_origin_ns>=?1 AND s.wall_unix_ns+audio_activity_levels.start_ns-s.host_origin_ns<?2)",
        ),
        (
            "gaps",
            "EXISTS(SELECT 1 FROM segments s WHERE s.id=gaps.segment AND s.wall_unix_ns+gaps.host_ns-s.host_origin_ns>=?1 AND s.wall_unix_ns+gaps.host_ns-s.host_origin_ns<?2)",
        ),
    ] {
        let n = db.execute(
            &format!("DELETE FROM main.{table} WHERE ?1<?2 AND ({pred})"),
            params![a, b],
        )?;
        report.count(table, n as u64, 0);
    }
    db.execute_batch("DROP TABLE temp.cut_callbacks; DROP TABLE temp.cut_payloads; DROP TABLE temp.cut_lines;")?;
    Ok(())
}
