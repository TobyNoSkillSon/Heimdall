//! v2 cutters and projection (SPEC §1, §4): inference-free, on real archive tables in a temp store.
use anyhow::Result;
use heimdall_archive::embed_v2::{
    cut::{self, Word},
    presence::{self, HistoryPresence, Presence},
    project::{self, ProjectStats},
    queue::{self, Direct, Plan, Source},
    FakeEmbedder, Input, Item, Params,
};
use heimdall_archive::{store, Journal, Record};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::BTreeSet;

const S: u64 = 1_000_000_000;
/// Wall ns at host 0 (capture segment origin).
const WALL: u64 = 1_800_000_000_000_000_000;
const MIC: &str = "mic:shure:1";
const MIC_STABLE: &str = "mic:shure";

struct Fx {
    t: tempfile::TempDir,
    db: Connection,
    session: i64,
    seg: i64,
    journal: Journal,
}
fn fixture() -> Fx {
    let t = tempfile::tempdir().unwrap();
    let journal = Journal::open(&t.path().join("session-v2cut")).unwrap();
    let db = store::open(t.path()).unwrap();
    let session = journal.session_id();
    db.execute("UPDATE sessions SET started_wall_ns=?1 WHERE id=?2", params![WALL as i64, session]).unwrap();
    db.execute("INSERT INTO segments(session,name,version,wall_unix_ns,host_origin_ns,codec) VALUES(?1,'capture',3,?2,0,'native')", params![session, WALL as i64]).unwrap();
    let seg = db.last_insert_rowid();
    db.execute("INSERT INTO sources VALUES(?1,?2,?3,0,NULL)", params![seg, MIC, json!({"kind":{"InputDevice":{"name":"Shure","uid":"shure"}}}).to_string()]).unwrap();
    Fx { t, db, session, seg, journal }
}
/// One final: words `(text, start, end)` in host ns; `wall_ms` from `offset` (wall − host) at its end.
fn utter_at(db: &Connection, session: i64, id: &str, source: &str, speaker: &str, words: &[(&str, u64, u64)], offset: u64) {
    let start = words.first().map(|w| w.1).unwrap_or(0);
    let end = words.iter().map(|w| w.2).max().unwrap_or(0);
    let text = words.iter().map(|w| w.0).collect::<Vec<_>>().join(" ");
    let words: Vec<Value> = words.iter().map(|(t, s, e)| json!({"text":t,"start_ns":s,"end_ns":e,"confidence":0.9})).collect();
    db.execute(
        "INSERT OR REPLACE INTO utterances(session,id,wall_ms,source_id,source,speaker,start_ns,end_ns,text,words) VALUES(?1,?2,?3,?4,'mic',?5,?6,?7,?8,?9)",
        params![session, id, ((offset + end) / 1_000_000) as i64, source, speaker, start as i64, end as i64, text, serde_json::to_string(&words).unwrap()],
    )
    .unwrap();
}
fn utter(db: &Connection, session: i64, id: &str, words: &[(&str, u64, u64)]) { utter_at(db, session, id, MIC, "User", words, WALL) }
/// Words spread evenly over `[a, b)`.
fn spread(n: usize, a: u64, b: u64) -> Vec<(&'static str, u64, u64)> {
    let step = (b - a) / n as u64;
    (0..n).map(|i| ("word", a + i as u64 * step, a + i as u64 * step + step * 4 / 5)).collect()
}
/// Mic blocks of 1 s over `[a, b)` with wall = host + offset.
fn blocks(db: &Connection, seg: i64, source: &str, a: u64, b: u64, offset: u64) {
    let mut h = a;
    while h < b {
        db.execute(
            "INSERT INTO blocks(segment,source_id,host_ns,rate,channels,frames,codec,discontinuity,object_id,offset_frames,wall_ns) VALUES(?1,?2,?3,16000,1,16000,'f32-zstd',0,NULL,0,?4)",
            params![seg, source, h as i64, (h + offset) as i64],
        )
        .unwrap();
        h += S;
    }
}
fn video_segment(db: &Connection, session: i64, display: i64, start: u64, end: u64, wall: u64, closed: bool) -> i64 {
    db.execute(
        "INSERT INTO video_segments(session,display,geometry,format,start_ns,end_ns,wall_ns,fps,tier,closed,owner_pid) VALUES(?1,?2,'{}','{}',?3,?4,?5,5,'hot',?6,?7)",
        params![session, display, start as i64, end as i64, wall as i64, closed as i64, std::process::id()],
    )
    .unwrap();
    db.last_insert_rowid()
}
fn screen_event(db: &Connection, seg: i64, host: u64, app: &str, window: u32, change: &str) {
    db.execute(
        "INSERT INTO video_screen_events VALUES(?1,?2,?3,?4)",
        params![seg, host as i64, json!({"app":app,"window_title":format!("{app} window"),"window_id":window}).to_string(), json!(change).to_string()],
    )
    .unwrap();
}
fn items(db: &Connection, kind: &str) -> Vec<Item> {
    db.prepare("SELECT id,kind,session,source,start_ns,end_ns,start_wall_ns,end_wall_ns,anchor,title,presence_rule,words_missing,state,embed_key FROM embed_items WHERE kind=?1 ORDER BY id")
        .unwrap()
        .query_map([kind], Item::from_row)
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}
fn count(db: &Connection, table: &str) -> i64 { db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap() }
fn history(db: &Connection, t_cut: u64) -> ProjectStats {
    let mut more = || true;
    let s = project::project_history(db, &Direct(db), t_cut, &mut more).unwrap();
    assert!(s.done);
    s
}
fn live(db: &Connection, t_cut: u64, now: u64) -> ProjectStats {
    let mut presence = HistoryPresence::new(Params::default());
    project::project_live(db, &Direct(db), t_cut, now, &mut presence, None).unwrap()
}
fn ids(db: &Connection) -> BTreeSet<String> {
    db.prepare("SELECT id FROM embed_items").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
}

// 1. Sleep: a span and a run across a sleep (host stopped, wall ran on) give two items each.
#[test]
fn sleep_cuts_spans_and_runs() -> Result<()> {
    let fx = fixture();
    let db = &fx.db;
    let after = WALL + 3_600 * S; // offset after the sleep: the host clock stopped for an hour
    // Screen: one display, a segment before the sleep and one after, same app, no change at all.
    let a = video_segment(db, fx.session, 1, 0, 100 * S, WALL, true);
    screen_event(db, a, 0, "editor", 7, "visual_change");
    let b = video_segment(db, fx.session, 1, 100 * S, 200 * S, after - 0, true);
    let _ = b;
    screen_event(db, b, 100 * S, "editor", 7, "unchanged");
    // Speech: words right up to the sleep and right after it (0.2 s apart on the host clock).
    utter_at(db, fx.session, "u1", MIC, "User", &spread(20, 90 * S, 99_800_000_000), WALL);
    utter_at(db, fx.session, "u2", MIC, "User", &spread(20, 100 * S, 110 * S), after);
    history(db, u64::MAX / 2);
    let spans = items(db, "screen_span");
    assert_eq!(spans.len(), 2, "{spans:#?}");
    assert_eq!((spans[0].start_ns, spans[0].end_ns), (0, Some(100 * S)));
    assert_eq!(spans[1].start_ns, 100 * S);
    assert!(spans.iter().all(|s| s.state == "closed"));
    let chunks = items(db, "audio_chunk");
    assert_eq!(chunks.len(), 2, "{chunks:#?}");
    assert!(chunks[0].end_ns.unwrap() <= 100 * S && chunks[1].start_ns >= 100 * S);

    // Live: the same across a sleep seen in the audio blocks' own wall stamps.
    let fx = fixture();
    let db = &fx.db;
    blocks(db, fx.seg, MIC, 0, 100 * S, WALL);
    blocks(db, fx.seg, MIC, 100 * S, 110 * S, after);
    utter_at(db, fx.session, "u1", MIC, "User", &spread(20, 90 * S, 99_800_000_000), WALL);
    utter_at(db, fx.session, "u2", MIC, "User", &spread(20, 100 * S, 110 * S), after);
    live(db, WALL, after + 200 * S);
    let chunks = items(db, "audio_chunk");
    assert_eq!(chunks.len(), 2, "{chunks:#?}");
    assert!(chunks.iter().all(|c| c.state == "cut" && c.end_ns.is_some()));
    assert!(chunks[0].end_ns.unwrap() <= 100 * S && chunks[1].start_ns >= 100 * S);
    Ok(())
}

// 2. The seam: a run, a span and a line straddling T_cut each give exactly one item on each side they belong to; no
// span or chunk crosses T_cut; a line belongs to the side holding its first word.
#[test]
fn seam_splits_runs_and_spans_and_keeps_lines_whole() -> Result<()> {
    let fx = fixture();
    let db = &fx.db;
    let t_cut = WALL + 50 * S;
    let seg = video_segment(db, fx.session, 1, 0, 100 * S, WALL, false);
    screen_event(db, seg, 0, "browser", 3, "visual_change");
    blocks(db, fx.seg, MIC, 0, 100 * S, WALL);
    // Line X starts before T_cut and runs past it; line Y starts after it. Together: one presence run 40..60 s.
    utter(db, fx.session, "x", &spread(20, 40 * S, 52 * S));
    utter(db, fx.session, "y", &spread(10, 52_500_000_000, 60 * S));
    history(db, t_cut);
    let before = ids(db);
    live(db, t_cut, WALL + 200 * S);
    let all = ids(db);
    let side = |kind: &str, live_side: bool| -> Vec<Item> {
        items(db, kind).into_iter().filter(|i| before.contains(&i.id) != live_side).collect()
    };
    let (hs, ls) = (side("screen_span", false), side("screen_span", true));
    assert_eq!((hs.len(), ls.len()), (1, 1), "{hs:#?} {ls:#?}");
    assert_eq!((hs[0].start_ns, hs[0].end_ns, hs[0].end_wall_ns), (0, Some(50 * S), Some(t_cut)));
    assert_eq!((ls[0].start_ns, ls[0].start_wall_ns, ls[0].end_ns, ls[0].state.as_str()), (50 * S, t_cut, None, "open"));
    let (hc, lc) = (side("audio_chunk", false), side("audio_chunk", true));
    assert_eq!((hc.len(), lc.len()), (1, 1), "{hc:#?} {lc:#?}");
    assert_eq!((hc[0].start_ns, hc[0].end_ns), (40 * S, Some(50 * S)));
    assert_eq!(lc[0].start_ns, 50 * S);
    assert!(hc[0].end_wall_ns.unwrap() <= t_cut && lc[0].start_wall_ns >= t_cut);
    let (hl, ll) = (side("line_text", false), side("line_text", true));
    assert_eq!(hl.len(), 1);
    assert_eq!(ll.len(), 1);
    assert!(hl[0].anchor.as_ref().unwrap().contains("\"utterance\":\"x\""));
    assert!(ll[0].anchor.as_ref().unwrap().contains("\"utterance\":\"y\""));
    // Line Y's first word lies in the live chunk: linked.
    let linked: i64 = db.query_row("SELECT count(*) FROM embed_item_lines WHERE item_id=?1 AND line_id=?2", params![lc[0].id, ll[0].id], |r| r.get(0))?;
    assert_eq!(linked, 1);
    // Replays write nothing.
    history(db, t_cut);
    live(db, t_cut, WALL + 200 * S);
    assert_eq!(ids(db), all);
    Ok(())
}

/// A tiny test source: a line's text from its utterance words (anchor range), a command's text, nothing else.
struct LineSource;
impl Source for LineSource {
    fn plan(&mut self, db: &Connection, item: &Item) -> Result<Plan> {
        let a: Value = serde_json::from_str(item.anchor.as_deref().unwrap_or("{}"))?;
        let words: String = db.query_row("SELECT words FROM utterances WHERE session=?1 AND id=?2", params![item.session, a["utterance"].as_str().unwrap_or("")], |r| r.get(0))?;
        let words = cut::words_of(&words);
        let r = a["first_word"].as_u64().unwrap() as usize..a["end_word"].as_u64().unwrap() as usize;
        Ok(Plan::Embed { input: Input::text(&cut::text_of(&words, r)), input_span: Some((item.start_ns, item.end_ns.unwrap())), words_missing: false })
    }
}

// 3. One line = one vector; a short line gets no item.
#[test]
fn one_line_one_vector_and_short_lines_none() -> Result<()> {
    let fx = fixture();
    let db = &fx.db;
    utter(db, fx.session, "long", &[("the", 10 * S, 11 * S), ("quick", 11 * S, 12 * S), ("brown", 12 * S, 13 * S), ("fox", 13 * S, 14 * S)]);
    utter(db, fx.session, "short", &[("ok", 20 * S, 21 * S), ("yes", 21 * S, 22 * S)]);
    let s = live(db, WALL, WALL + 30 * S);
    assert_eq!(s.lines, 1);
    let lines = items(db, "line_text");
    assert_eq!(lines.len(), 1);
    assert!(lines[0].anchor.as_ref().unwrap().contains("\"utterance\":\"long\""));
    assert_eq!((lines[0].start_ns, lines[0].end_ns), (10 * S, Some(14 * S)));
    let mut fake = FakeEmbedder::default();
    let mut now = || WALL + 60 * S;
    let mut more = || true;
    let burst = queue::run_burst(db, &Direct(db), &mut fake, &mut LineSource, &mut now, true, &mut more)?;
    assert_eq!(burst.embedded, 1, "{burst:?}");
    assert_eq!(count(db, "embed_vectors"), 1);
    assert_eq!(count(db, "embed_queue"), 0);
    // A second projection and burst change nothing.
    live(db, WALL, WALL + 40 * S);
    let burst = queue::run_burst(db, &Direct(db), &mut fake, &mut LineSource, &mut now, true, &mut more)?;
    assert_eq!(burst.embedded, 0);
    assert_eq!(count(db, "embed_vectors"), 1);
    Ok(())
}

// 4. The streaming chunk cutter equals the batch cutter and never re-cuts.
#[test]
fn streaming_chunks_equal_batch() {
    let p = Params::default();
    for len in [7 * S, 20 * S, 25 * S, 39 * S, 41 * S, 100 * S, 59_900_000_000, 61 * S] {
        for step in [S / 3, S, 4 * S, 19 * S, 50 * S] {
            let start = 5_000 * S;
            let end = start + len;
            let mut c = cut::StreamCutter::new(start);
            let mut got: Vec<(u64, u64)> = vec![];
            let mut at = start;
            while at < end {
                at = (at + step).min(end);
                for f in c.advance(at, &p) {
                    assert!(got.last().is_none_or(|l| l.1 == f.0), "never re-cut, contiguous");
                    assert_eq!(f.1 - f.0, p.chunk_ns, "fixed while running = full pieces");
                    got.push(f);
                }
            }
            got.extend(c.finish(end, &p));
            let batch = cut::chunk_cuts(start, end, &p);
            assert_eq!(got, batch, "len {len} step {step}");
            assert_eq!((batch.first().unwrap().0, batch.last().unwrap().1), (start, end));
        }
    }
    assert_eq!(cut::chunk_cuts(0, 25 * S, &p), vec![(0, 12_500_000_000), (12_500_000_000, 25 * S)], "short tail joins and halves");
    assert_eq!(cut::chunk_cuts(0, 39 * S, &p), vec![(0, 20 * S), (20 * S, 39 * S)], "tail ≥ 10 s stands alone");
    assert_eq!(cut::chunk_cuts(0, 7 * S, &p), vec![(0, 7 * S)]);
}

fn ws(spec: &[(u64, u64)], text: &str) -> Vec<Word> { spec.iter().map(|&(s, e)| Word { text: text.into(), start_ns: s, end_ns: e }).collect() }
fn dur(words: &[Word], r: &std::ops::Range<usize>) -> u64 {
    let t = cut::clamped(words);
    t[r.end - 1].1 - t[r.start].0
}

// 5. Long-line pieces: ≤ 45 s each, cut at the largest gap near the mark, the tail rule, the 1,400-character rule.
#[test]
fn long_line_pieces() {
    let p = Params::default();
    // 120 s of words every 0.5 s, with a long pause at 36 s and at 78 s.
    let mut spec = vec![];
    let mut t = 0;
    while t < 120 * S {
        spec.push((t, t + 400_000_000));
        t += 500_000_000;
        if t == 36 * S || t == 78 * S {
            t += 2 * S;
        }
    }
    let words = ws(&spec, "word");
    let pieces = cut::line_pieces(&words, &p);
    assert!(pieces.len() >= 3, "{pieces:?}");
    assert_eq!(pieces.first().unwrap().start, 0);
    assert_eq!(pieces.last().unwrap().end, words.len());
    for w in pieces.windows(2) {
        assert_eq!(w[0].end, w[1].start, "contiguous");
    }
    for r in &pieces {
        assert!(dur(&words, r) <= 45 * S, "{} s", dur(&words, r) / S);
    }
    assert_eq!(words[pieces[1].start].start_ns, 38 * S, "first cut at the long pause near the 30–45 s mark");
    // Tail rule: a 50 s line would leave a short tail; the pair is halved.
    let words = ws(&(0..100).map(|i| (i * 500_000_000, i * 500_000_000 + 400_000_000)).collect::<Vec<_>>(), "word");
    let pieces = cut::line_pieces(&words, &p);
    assert_eq!(pieces.len(), 2, "{pieces:?}");
    for r in &pieces {
        let d = dur(&words, r);
        assert!((15 * S..=45 * S).contains(&d), "{d}");
    }
    // 1,400 characters: 30 s of long words is cut by characters, not time.
    let long = "x".repeat(30);
    let words = ws(&(0..60).map(|i| (i * 500_000_000, i * 500_000_000 + 400_000_000)).collect::<Vec<_>>(), &long);
    let pieces = cut::line_pieces(&words, &p);
    assert!(pieces.len() >= 2);
    for r in &pieces {
        let chars: usize = words[r.clone()].iter().map(|w| w.text.len()).sum::<usize>() + r.len() - 1;
        assert!(chars <= 1_400, "{chars}");
    }
    // A line within 45 s and 1,400 characters is one piece.
    let words = ws(&[(0, S), (S, 2 * S), (2 * S, 3 * S)], "short");
    assert_eq!(cut::line_pieces(&words, &p), vec![0..3]);
}

// 6. Heimdall's own voice never makes a presence run; runs under 1.5 s are dropped.
#[test]
fn heimdall_voice_is_never_presence() -> Result<()> {
    let fx = fixture();
    let db = &fx.db;
    utter_at(db, fx.session, "echo", MIC, "Heimdall", &spread(30, 10 * S, 20 * S), WALL);
    utter(db, fx.session, "tiny", &[("hi", 30 * S, 30_500_000_000), ("there", 30_500_000_000, 31 * S)]);
    utter(db, fx.session, "real", &spread(10, 40 * S, 43 * S));
    let mut hp = HistoryPresence::new(Params::default());
    let runs = hp.runs(db, fx.session, MIC_STABLE, 0, 100 * S)?;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!((runs[0].start_ns, runs[0].rule), (40 * S, "words"));
    assert!(hp.runs(db, fx.session, presence::HEIMDALL_APP, 0, 100 * S)?.is_empty());
    // Heimdall's own process tap maps to that stable source.
    let meta = json!({"kind":{"Process":{"name":"Heimdall","bundle_id":"dev.heimdall.app","pid":1,"birth_us":1,"owner":null,"output_devices":[]}}}).to_string();
    assert_eq!(presence::stable_source_from("process:1:1:0", Some(&meta)), presence::HEIMDALL_APP);
    history(db, u64::MAX / 2);
    let chunks = items(db, "audio_chunk");
    assert_eq!(chunks.len(), 1, "only the user's 3 s line makes a chunk: {chunks:#?}");
    assert_eq!(chunks[0].presence_rule.as_deref(), Some("words"));
    Ok(())
}

// 7. History projection is idempotent and resumes from its cursor.
#[test]
fn history_is_idempotent_and_resumes() -> Result<()> {
    let build = || -> Fx {
        let fx = fixture();
        let db = &fx.db;
        for i in 0..40u64 {
            utter(db, fx.session, &format!("u{i}"), &spread(8, i * 30 * S, i * 30 * S + 6 * S));
        }
        utter(db, fx.session, "long", &spread(200, 2_000 * S, 2_100 * S));
        let seg = video_segment(db, fx.session, 1, 0, 600 * S, WALL, true);
        for k in 0..20u64 {
            screen_event(db, seg, k * 30 * S, if k % 2 == 0 { "a" } else { "b" }, 1, "app_switch");
        }
        fx.journal
            .append(&Record {
                kind: "command_decision".into(),
                source: MIC.into(),
                utterance_ids: vec![],
                host_ns: 50 * S,
                wall_ns: WALL + 50 * S,
                payload: json!({"schema":1,"kind":"command_decision","phase":"chain","transcript":"take a screenshot","phrase_start_ns":49 * S}),
            })
            .unwrap();
        heimdall_archive::live::settle(fx.t.path(), std::time::Duration::from_secs(10));
        fx
    };
    let snapshot = |db: &Connection| -> (BTreeSet<String>, i64, i64) { (ids(db), count(db, "embed_queue"), count(db, "embed_item_lines")) };
    let a = build();
    let s = history(&a.db, u64::MAX / 2);
    assert!(s.lines >= 40 && s.pieces >= 3 && s.commands == 1 && s.spans >= 10 && s.chunks >= 40, "{s:?}");
    let first = snapshot(&a.db);
    // A second full run (cursor cleared) writes nothing.
    a.db.execute("DELETE FROM embed_v2_state WHERE key='history_cursor'", [])?;
    let again = history(&a.db, u64::MAX / 2);
    assert_eq!((again.spans, again.chunks, again.lines, again.pieces, again.commands, again.closed), (0, 0, 0, 0, 0, 0), "{again:?}");
    assert_eq!(snapshot(&a.db), first);
    // The same archive projected one slice per call (resuming from the cursor each time) gives the same rows.
    let b = build();
    let mut calls = 0;
    loop {
        let mut once = true;
        let mut more = move || std::mem::replace(&mut once, false);
        let s = project::project_history(&b.db, &Direct(&b.db), u64::MAX / 2, &mut more)?;
        calls += 1;
        if s.done {
            break;
        }
        assert!(calls < 10_000);
    }
    assert!(calls > 4, "{calls}");
    let resumed = snapshot(&b.db);
    // Session ids are equal in both stores (one session each), so ids compare directly.
    assert_eq!(resumed, first);
    // Every queue row is a backfill row due now.
    let reasons: Vec<String> = b.db.prepare("SELECT DISTINCT reason FROM embed_queue")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    assert_eq!(reasons, vec!["backfill".to_string()]);
    Ok(())
}

// 8. Open items close once: the held piece is an open chunk until fixed, the watermark makes cut chunks due, and
// `close_at_cut`, `close_orphans` and `flush_tails` close what is still open.
#[test]
fn open_items_close_once() -> Result<()> {
    let fx = fixture();
    let db = &fx.db;
    blocks(db, fx.seg, MIC, 0, 59 * S, WALL);
    utter(db, fx.session, "talk", &spread(100, 5 * S, 60 * S));
    live(db, WALL, WALL + 60 * S);
    let chunks = items(db, "audio_chunk");
    let shape: Vec<(u64, Option<u64>, &str)> = chunks.iter().map(|c| (c.start_ns, c.end_ns, c.state.as_str())).collect();
    assert_eq!(shape, vec![(5 * S, Some(25 * S), "cut"), (25 * S, None, "open")], "the held piece is open");
    let open_id = chunks[1].id.clone();
    let queued: i64 = db.query_row("SELECT count(*) FROM embed_queue q JOIN embed_items i ON i.id=q.item_id WHERE i.kind='audio_chunk'", [], |r| r.get(0))?;
    assert_eq!(queued, 1, "only the fixed chunk is queued, never the open one");
    // The run ends: the held piece closes once (its final key written), the tail stands alone (≥ 10 s).
    blocks(db, fx.seg, MIC, 59 * S, 100 * S, WALL);
    let now = WALL + 101 * S;
    live(db, WALL, now);
    let chunks = items(db, "audio_chunk");
    let shape: Vec<(u64, &str)> = chunks.iter().map(|c| (c.start_ns, c.state.as_str())).collect();
    assert_eq!(shape, vec![(5 * S, "cut"), (25 * S, "cut"), (45 * S, "cut")]);
    let held = chunks.iter().find(|c| c.id == open_id).unwrap();
    assert_eq!(held.end_ns, Some(45 * S));
    assert!(!held.embed_key.ends_with(":open"), "{}", held.embed_key);
    // The words are in and the source fell silent: the watermark passed every chunk, so all are due now.
    let waiting: i64 = db.query_row("SELECT count(*) FROM embed_queue WHERE reason='watermark' AND ready_wall_ns>?1", [now as i64], |r| r.get(0))?;
    assert_eq!(waiting, 0);
    let wm: i64 = db.query_row("SELECT host_ns FROM embed_watermark WHERE source=?1", [MIC_STABLE], |r| r.get(0))?;
    assert!(wm as u64 >= 59 * S, "{wm}");

    // Spans: an open span closes at T_cut; one whose recorder process is gone closes at its last segment's end.
    let seg = video_segment(db, fx.session, 1, 0, 100 * S, WALL, false);
    screen_event(db, seg, 0, "browser", 3, "visual_change");
    let seg2 = video_segment(db, fx.session, 2, 0, 90 * S, WALL, false);
    screen_event(db, seg2, 0, "terminal", 4, "visual_change");
    db.execute("UPDATE video_segments SET owner_pid=999999 WHERE id=?1", [seg2])?;
    let t_cut = WALL + 50 * S;
    db.execute("DELETE FROM embed_v2_state WHERE key LIKE 'live_cursor:screen%'", [])?;
    live(db, t_cut, WALL + 101 * S);
    let open: Vec<Item> = items(db, "screen_span").into_iter().filter(|s| s.state == "open").collect();
    assert_eq!(open.len(), 2);
    assert_eq!(project::close_orphans(db, &Direct(db))?, 1, "the dead owner's span");
    let d2 = items(db, "screen_span").into_iter().find(|s| s.source == "display:2").unwrap();
    assert_eq!((d2.end_ns, d2.state.as_str()), (Some(90 * S), "closed"));
    assert_eq!(project::close_at_cut(db, &Direct(db), WALL + 80 * S)?, 1);
    let d1 = items(db, "screen_span").into_iter().find(|s| s.source == "display:1").unwrap();
    assert_eq!((d1.start_ns, d1.end_ns, d1.end_wall_ns, d1.state.as_str()), (50 * S, Some(80 * S), Some(WALL + 80 * S), "closed"));
    assert_eq!(project::close_at_cut(db, &Direct(db), WALL + 90 * S)?, 0, "closed once");
    let cursors: i64 = db.query_row("SELECT count(*) FROM embed_v2_state WHERE key LIKE 'live_cursor:%'", [], |r| r.get(0))?;
    assert_eq!(cursors, 0, "the live projector starts again from the new cut");

    // flush_tails: a run still going at shutdown is cut and written whole.
    let fx = fixture();
    let db = &fx.db;
    blocks(db, fx.seg, MIC, 0, 59 * S, WALL);
    utter(db, fx.session, "talk", &spread(100, 5 * S, 60 * S));
    live(db, WALL, WALL + 60 * S);
    assert!(project::flush_tails(db, &Direct(db), WALL + 60 * S)? >= 1);
    let chunks = items(db, "audio_chunk");
    assert!(chunks.iter().all(|c| c.state == "cut" && c.end_ns.is_some()), "{chunks:#?}");
    assert_eq!(chunks.last().unwrap().end_ns, Some(59 * S));
    Ok(())
}
