use crate::archive::DiskGuard;
use anyhow::{ensure, Result};
use async_trait::async_trait;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Loki's switching lines, by utterance id (`Index::unkeep`): the newest few, never recorded again.
static UNKEPT: Mutex<std::collections::VecDeque<String>> = Mutex::new(std::collections::VecDeque::new());

/// The session's final transcript projection (`utterances` in the archive store) and its journal.
/// Both hand their writes to the store's writer (heimdall_archive::live): a write waits for its commit at most
/// `live::COMMIT_WAIT` while the writer keeps up, and none is dropped. Every write job reads what it depends on inside
/// its own transaction, so a queued write still sees every earlier one.
pub struct Index {
    db: Connection,
    guard: DiskGuard,
    session: i64,
    name: String,
    root: PathBuf,
    queue: heimdall_archive::live::Queue,
    pub evidence: heimdall_archive::Journal,
}
impl Index {
    pub fn set_floor_source(&mut self, floor: Arc<std::sync::atomic::AtomicU64>) {
        self.guard.live_floor = Some(floor);
    }
    /// `session` is `<archive>/<session-name>`.
    pub fn open(session: &Path, floor: u64, status: Arc<Mutex<Option<String>>>) -> Result<Self> {
        let root = crate::archive::store_root(session);
        let guard = DiskGuard {
            live_floor: None,
            dir: root.clone(),
            floor,
            status,
        };
        ensure!(
            guard.allows(1024 * 1024),
            "archive index stopped below free-space floor"
        );
        let queue = heimdall_archive::live::Queue::shared(&root)?;
        let evidence = heimdall_archive::Journal::open(session)?;
        let db = heimdall_archive::store::open(&root)?;
        Ok(Self {
            db,
            guard,
            session: evidence.session_id(),
            name: session.file_name().unwrap_or_default().to_string_lossy().into(),
            root: evidence.root().to_path_buf(),
            queue,
            evidence,
        })
    }
    /// Waits until every write handed over so far has landed (tests that read the archive on another connection).
    #[cfg(test)]
    pub(crate) fn settle_for_test(&self) -> bool {
        self.queue.settle(std::time::Duration::from_secs(10))
    }
    /// Live writes still queued behind a held lock.
    #[cfg(test)]
    pub(crate) fn pending_writes(&self) -> usize {
        self.queue.pending()
    }
    #[allow(clippy::too_many_arguments)] // One complete utterance row with its evidence.
    pub fn record(
        &self,
        o: &agent::protocol::Observation,
        source_id: &str,
        start: u64,
        end: u64,
        words: &[listen::Word],
        notes: &[String],
        decision: &Value,
    ) -> Result<()> {
        // Loki's switching line is kept as text nowhere (`unkeep`).
        if UNKEPT.lock().unwrap().iter().any(|i| i == &o.id) { return Ok(()); }
        // Loki's private mode (loki/mod.rs): while Loki is on air Toby's lines (and Loki's own heard back) go to his
        // archive; a line of app audio or a call's guest stays in the main one (`seal::private_source`).
        #[cfg(not(feature = "public"))]
        if heimdall_archive::seal::diverts(&self.root) && heimdall_archive::seal::private_source(source_id) {
            let data = self.root.parent().map(Path::to_path_buf).unwrap_or_default();
            return crate::loki::private_index(&data, |i| i.record(o, source_id, start, end, words, notes, decision));
        }
        ensure!(
            self.guard.allows(1024 * 1024),
            "transcript archive stopped below free-space floor"
        );
        let (session, root, journal) = (self.session, self.root.clone(), self.evidence.session_id());
        let (o, source_id, decision) = (o.clone(), source_id.to_owned(), decision.clone());
        // ---- night1208 voice (bug note 2026-12-07T22-33-56) ---- the row's span is its speech: an onset left open
        // with no words of its own gave the next line a span of minutes to hours (the moments embedded hours of room
        // audio through it). Going forward only: rows already written are never edited. The binding keeps the
        // listen onset it joins on, and names the clamp.
        let (speech_start, speech_end) = listen::onset::speech_span(start, end, words);
        let mut bound = json!({"utterance_id":o.id,"listen_id":format!("listen:{source_id}:{start}"),"start_ns":start,"end_ns":end});
        if (speech_start, speech_end) != (start, end) {
            bound["speech_start_ns"] = json!(speech_start);
            bound["speech_end_ns"] = json!(speech_end);
        }
        let (start, end) = (speech_start, speech_end);
        // ---- end ----
        let (words, notes) = (serde_json::to_string(words)?, serde_json::to_string(notes)?);
        let binding = heimdall_archive::Record {
            kind: "utterance_binding".into(),
            source: source_id.clone(),
            utterance_ids: vec![o.id.clone()],
            host_ns: start,
            wall_ns: heimdall_archive::wall_ns(),
            payload: bound,
        };
        self.queue.write(move |db| {
            heimdall_archive::timeline::transaction(db, || {
                // A revised timestamp cannot turn a forgotten id into a new
                // observation, including the split-child path below.
                if db.query_row("SELECT EXISTS(SELECT 1 FROM forgotten_lines WHERE session=? AND id=?)",
                    params![session,o.id], |r| r.get::<_, bool>(0))? { return Ok(()) }
                let wall=(o.timestamp_ms as u64).saturating_mul(1_000_000);
                let from=wall.saturating_sub(end.saturating_sub(start));
                if heimdall_archive::forget::input_overlap(db,from,if end>start {wall}else{wall.saturating_add(1)})? {
                    db.execute("INSERT OR IGNORE INTO forgotten_lines VALUES(?,?)",params![session,o.id])?;
                    // An in-flight recognizer may have heard both sides of the
                    // cut. Never publish its original text, notes or decision.
                    let tokens:Vec<listen::Word>=serde_json::from_str(&words)?;
                    let mut groups:Vec<Vec<listen::Word>>=vec![];
                    for word in tokens {
                        if word.start_ns<start || word.end_ns<word.start_ns || word.end_ns>end {continue}
                        let a=wall.saturating_sub(end-word.start_ns);
                        let b=wall.saturating_sub(end-word.end_ns).max(a.saturating_add(1));
                        if heimdall_archive::forget::input_overlap(db,a,b)? {continue}
                        let split=match groups.last().and_then(|g|g.first()) {
                            Some(first)=>heimdall_archive::forget::input_overlap(db,wall.saturating_sub(end-first.start_ns),b)?,
                            None=>true,
                        };
                        if split {groups.push(vec![])}
                        groups.last_mut().unwrap().push(word);
                    }
                    for group in groups {
                        let x=group[0].start_ns;
                        let y=group.last().unwrap().end_ns;
                        let child=format!("{}:late:{x}",o.id);
                        let text=group.iter().map(|w|w.text.as_str()).collect::<Vec<_>>().join(" ");
                        let at=wall.saturating_sub(end-y)/1_000_000;
                        if db.execute("INSERT OR IGNORE INTO utterances(session,id,wall_ms,source_id,source,speaker,start_ns,end_ns,text,words,notes,decision) VALUES(?,?,?,?,?,?,?,?,?,?,'[]','{}')",
                            params![session,child,at as i64,source_id,o.source,o.speaker,x as i64,y as i64,text,serde_json::to_string(&group)?])?>0 {
                            heimdall_archive::timeline::utterance(db,session,&child)?;
                            heimdall_archive::timeline::utterance_language(db,session,&child,&o.language)?;
                        }
                    }
                    return Ok(())
                }
                let projected:Option<String>=db.query_row("SELECT decision FROM utterances WHERE id=?1 AND session=?2",params![o.id,session],|r|r.get(0)).optional()?;
                if projected.as_ref().and_then(|s|serde_json::from_str::<Value>(s).ok()).is_some_and(|v|v["transcript_revision"].as_u64().is_some()) {
                    // A late decision owns disposition, not the recovered transcript.
                    return set_decision(db, session, &o.id, &decision);
                }
                // A final may finish its command work after its independently published
                // send answer. Refresh transcript/attachments without erasing that answer.
                let existing=if decision["status"]=="pending_decision" {
                    db.query_row("SELECT decision FROM utterances WHERE id=?1 AND session=?2",params![o.id,session],|r|r.get::<_,String>(0)).optional()?.map(|s|serde_json::from_str::<Value>(&s)).transpose()?
                }else{None};
                let decision=existing.as_ref().unwrap_or(&decision);
                let inserted = db.execute(
                    "INSERT OR REPLACE INTO utterances(session,id,wall_ms,source_id,source,speaker,start_ns,end_ns,text,words,notes,decision) VALUES(?12,?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                    params![
                        o.id,
                        o.timestamp_ms as i64,
                        source_id,
                        o.source,
                        o.speaker,
                        start as i64,
                        end as i64,
                        o.text,
                        words,
                        notes,
                        decision.to_string(),
                        session
                    ],
                )?;
                if inserted == 0 { return Ok(()) }
                heimdall_archive::records::insert_event(db, &root, journal, &binding)?;
                heimdall_archive::timeline::utterance_language(db, session, &o.id, &o.language)
            })
        })?;
        Ok(())
    }
    /// Loki's switching line ("switch to Loki", "back to Heimdall"): kept as text in neither transcript. Its row (a
    /// pending record written before the switch was decided) and its search chunks go; later records of it are skipped.
    #[cfg_attr(feature = "public", allow(dead_code))]
    pub fn unkeep(&self, id: &str, skip_later: bool) -> Result<()> {
        if skip_later {
            let mut unkept = UNKEPT.lock().unwrap();
            unkept.push_back(id.to_owned());
            while unkept.len() > 64 { unkept.pop_front(); }
        }
        let (session, id) = (self.session, id.to_owned());
        self.queue.write(move |db| {
            heimdall_archive::timeline::transaction(db, || {
                db.execute("DELETE FROM utterances WHERE session=?1 AND id=?2", params![session, id])?;
                heimdall_archive::timeline::remove_utterance(db, session, &id)
            })
        })?;
        Ok(())
    }
    /// Preserve each version in evidence; publish the latest per-speaker rows through
    /// the existing transcript/timeline projection. Never changes action ownership.
    /// False when the final is not archived. Queued behind a held lock, the final is assumed archived: it is
    /// normally one of the writes ahead in the queue, and the queued revision itself still checks.
    pub(crate) fn revise_transcript(&self,id:&str,source:&str,revision:u64,original:&[listen::Word],runs:&[crate::pipeline::speech_split::Run],model_recovery:bool) -> Result<bool> {
        self.revise_transcript_with(id, source, revision, original, runs, model_recovery, true)
    }
    /// Night 8 Nov log sweep, finding 4: `revise_transcript` for a final already archived and projected (its earlier
    /// revision found it), handed to the writer without waiting for its commit (a note's durability: committed with
    /// its group, durable with the next full-sync commit). A voice rename re-projects every final of every call on
    /// the live loop; each waited up to `COMMIT_WAIT` while the writer kept up slowly, and their sum silenced the
    /// live loop 2.0 s (7 Nov 11:38:08 hang file). Always true: the final was found before.
    #[allow(clippy::too_many_arguments)] // `revise_transcript`'s arguments.
    pub(crate) fn revise_projected_transcript(&self,id:&str,source:&str,revision:u64,original:&[listen::Word],runs:&[crate::pipeline::speech_split::Run],model_recovery:bool) -> Result<bool> {
        self.revise_transcript_with(id, source, revision, original, runs, model_recovery, false)
    }
    #[allow(clippy::too_many_arguments)] // `revise_transcript`'s arguments and whether it waits.
    fn revise_transcript_with(&self,id:&str,source:&str,revision:u64,original:&[listen::Word],runs:&[crate::pipeline::speech_split::Run],model_recovery:bool,wait:bool) -> Result<bool> {
        ensure!(self.guard.allows(1024*1024),"transcript revision below disk floor");
        let (session, root, journal) = (self.session, self.root.clone(), self.evidence.session_id());
        let (id, source, original, runs) = (id.to_owned(), source.to_owned(), original.to_vec(), runs.to_vec());
        let found = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = found.clone();
        let job = move |db: &Connection| {
            heimdall_archive::timeline::transaction(db, || {
                let row:Option<(i64,i64,String,String,String)>=db.query_row("SELECT wall_ms,end_ns,source,notes,decision FROM utterances WHERE session=?1 AND id=?2",params![session,id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?;
                let Some((wall,parent_end,label,notes,decision))=row else {return Ok(())};
                // Corrections carry the full original, including children no longer projected.
                if db.query_row("SELECT EXISTS(SELECT 1 FROM forgotten_lines WHERE session=?1 AND (id=?2 OR instr(id,?2||':speech:')=1))",params![session,id],|r|r.get::<_,bool>(0))? { return Ok(()) }
                seen.store(true, std::sync::atomic::Ordering::Release);
                let language: String = db.query_row("SELECT value FROM chunk_tags WHERE chunk_id=?1 AND key='language'", [format!("{session}:text:utterance:{id}")], |r| r.get(0)).optional()?.unwrap_or_default();
                let mut decision:Value=serde_json::from_str(&decision)?;decision["transcript_revision"]=json!(revision);
                let decision=decision.to_string();
                let original_final:Option<Value>=if revision==1 {
                    db.query_row("SELECT id,speaker,start_ns,end_ns,text,words,notes,decision FROM utterances WHERE session=?1 AND id=?2",params![session,id],|r|Ok(json!({"id":r.get::<_,String>(0)?,"speaker":r.get::<_,String>(1)?,"start_ns":r.get::<_,i64>(2)?,"end_ns":r.get::<_,i64>(3)?,"text":r.get::<_,String>(4)?,"words":r.get::<_,String>(5)?,"notes":r.get::<_,String>(6)?,"decision":r.get::<_,String>(7)?}))).optional()?
                }else{None};
                let projection_ids:Vec<_>=(0..runs.len()).map(|i|if i==0 {id.clone()}else{format!("{id}:speech:{i}")}).collect();
                heimdall_archive::records::insert_event(db, &root, journal, &heimdall_archive::Record {
                    kind: "transcript_revision".into(), source: source.clone(), utterance_ids: projection_ids.clone(),
                    host_ns: original.first().map_or(0,|w|w.start_ns), wall_ns: heimdall_archive::wall_ns(),
                    payload: json!({"schema":1,"revision":revision,"previous_revision":revision-1,"original_utterance_id":id,"projection_ids":projection_ids,"original_words":original,"original_final":original_final,"runs":runs,"model_recovery":model_recovery,"actionable":false}),
                })?;
                let prefix=format!("{id}:speech:");
                let mut q=db.prepare("SELECT id FROM utterances WHERE session=?1 AND substr(id,1,?2)=?3")?;
                let old=q.query_map(params![session,prefix.len() as i64,prefix],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
                for child in old {db.execute("DELETE FROM utterances WHERE session=?1 AND id=?2",params![session,child])?;heimdall_archive::timeline::remove_utterance(db,session,&child)?;}
                for (i,run) in runs.iter().enumerate() {
                    let Some(first)=run.words.first() else {continue};let end=run.words.iter().map(|w|w.end_ns).max().unwrap();
                    let child=if i==0 {id.clone()}else{format!("{id}:speech:{i}")};
                    db.execute("INSERT OR REPLACE INTO utterances(session,id,wall_ms,source_id,source,speaker,start_ns,end_ns,text,words,notes,decision) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",params![session,child,run_wall_ms(wall,parent_end,end),source,label,run.speaker,first.start_ns as i64,end as i64,run.text(),serde_json::to_string(&run.words)?,if i==0 {notes.as_str()}else{"[]"},decision])?;
                    heimdall_archive::timeline::utterance(db,session,&child)?;
                    heimdall_archive::timeline::utterance_language(db,session,&child,&language)?;
                }
                Ok(())
            })
        };
        if !wait {
            self.queue.enqueue(job)?;
            return Ok(true);
        }
        let written = self.queue.write(job)?;
        Ok(match written {
            heimdall_archive::live::Written::Now => found.load(std::sync::atomic::Ordering::Acquire),
            heimdall_archive::live::Written::Queued => true,
        })
    }
    #[cfg(test)]
    pub(crate) fn languages_for_test(&self) -> Vec<String> {
        self.db.prepare("SELECT value FROM chunk_tags WHERE key='language' AND chunk_id LIKE '%:text:utterance:%' ORDER BY chunk_id").unwrap().query_map([], |r|r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
    }
    /// Complete an already archived final without rebinding its transcript or language.
    pub fn decision(&self, id:&str, decision:&Value) -> Result<()> {
        ensure!(self.guard.allows(1024*1024),"transcript archive stopped below free-space floor");
        let (session, id, decision) = (self.session, id.to_owned(), decision.clone());
        self.queue.write(move |db| heimdall_archive::timeline::transaction(db, || set_decision(db, session, &id, &decision)))?;
        Ok(())
    }
    // ---- night1206 chatmisc ----
    /// Bug note 2026-12-06T21-17-22: the final `id` reached the agent although its decision kept it (Toby's wake key,
    /// ⌃⌘\, pushed it through): `carried` (`by`, e.g. `wake_key`) is merged into its decision, and kept when the
    /// decision lands later (`set_decision`), so the chat shows the line as his turn (`chat_history::utterances`).
    pub fn carried(&self, id:&str, by:&str) -> Result<()> {
        ensure!(self.guard.allows(1024*1024),"transcript archive stopped below free-space floor");
        let (session, id, by) = (self.session, id.to_owned(), by.to_owned());
        self.queue.write(move |db| heimdall_archive::timeline::transaction(db, || {
            let prefix = format!("{id}:speech:");
            db.execute("UPDATE utterances SET decision=json_set(CASE WHEN json_valid(decision) THEN decision ELSE '{}' END,'$.carried',?5) WHERE session=?1 AND (id=?2 OR substr(id,1,?3)=?4)",
                params![session,id,prefix.len() as i64,prefix,by])?;
            let mut query = db.prepare("SELECT id FROM utterances WHERE session=?1 AND (id=?2 OR substr(id,1,?3)=?4)")?;
            let ids = query.query_map(params![session,id,prefix.len() as i64,prefix], |r| r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            for projection in ids { heimdall_archive::timeline::utterance(db,session,&projection)?; }
            Ok(())
        }))?;
        Ok(())
    }
    // ---- end ----
    pub fn event(&self, kind: &str, source: &str, ns: u64, payload: &Value) -> Result<()> {
        self.event_with(kind, source, ns, payload, true)
    }
    /// `event` without its own full disk flush, for the live loop's frequent observations (transcript segments,
    /// capture gaps and discontinuities): see `Journal::note`. State changes (on/off, settings) keep `event`.
    pub fn note(&self, kind: &str, source: &str, ns: u64, payload: &Value) -> Result<()> {
        self.event_with(kind, source, ns, payload, false)
    }
    fn event_with(&self, kind: &str, source: &str, ns: u64, payload: &Value, full_sync: bool) -> Result<()> {
        ensure!(
            self.guard.allows(65536),
            "event archive stopped below free-space floor"
        );
        {
            let ids: Vec<String> = payload
                .get("utterance_id")
                .map(|id| {
                    vec![id.as_str().map(str::to_owned).unwrap_or_else(|| format!("{}:{}", self.name, id))]
                })
                .unwrap_or_default();
            if full_sync {
                self.evidence.event(kind, source, &ids, ns, payload.clone())?;
            } else {
                self.evidence.note(kind, source, &ids, ns, payload.clone())?;
            }
            // The compressed journal owns events; the legacy table remains readable.
        }
        Ok(())
    }
    /// Final utterances overlapping a host-clock window, oldest first, as JSON rows
    /// (words and the decision record parsed).
    pub fn utterances_between(&self, start_ns: u64, end_ns: u64) -> Result<Vec<Value>> {
        // Replay and QA read back what the live loop wrote, including writes queued behind a held lock.
        self.queue.settle(heimdall_archive::store::BUSY);
        let mut stmt = self.db.prepare(
            "SELECT id,wall_ms,source_id,source,speaker,start_ns,end_ns,text,words,notes,decision FROM utterances WHERE session=?3 AND end_ns>=?1 AND start_ns<=?2 ORDER BY start_ns",
        )?;
        let rows = stmt.query_map(params![start_ns as i64, end_ns as i64, self.session], |r| {
            let parse = |s: Option<String>| s.and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or(Value::Null);
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "wall_ms": r.get::<_, i64>(1)?,
                "source_id": r.get::<_, String>(2)?,
                "source": r.get::<_, String>(3)?,
                "speaker": r.get::<_, String>(4)?,
                "start_ns": r.get::<_, i64>(5)?,
                "end_ns": r.get::<_, i64>(6)?,
                "text": r.get::<_, String>(7)?,
                "words": parse(r.get(8)?),
                "notes": parse(r.get(9)?),
                "decision": parse(r.get(10)?),
            }))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    pub fn relabel(&self, source: &str, ids: &[String], name: &str) -> Result<()> {
        ensure!(
            self.guard.allows(65536),
            "speaker label archive stopped below free-space floor"
        );
        let (session, source, ids, name) = (self.session, source.to_owned(), ids.to_vec(), name.to_owned());
        // Night 8 Nov log sweep, finding 4: a label change on the live loop never waits for its commit (see
        // `revise_projected_transcript`); order with every other write is kept.
        self.queue.enqueue(move |db| heimdall_archive::timeline::transaction(db, || {
            for id in &ids {
                db.execute(
                    "UPDATE utterances SET speaker=?1 WHERE session=?4 AND source_id=?2 AND id=?3",
                    params![name, source, id, session],
                )?;
                heimdall_archive::timeline::utterance(db, session, id)?;
            }
            Ok(())
        }))?;
        Ok(())
    }
}
impl Index {
    /// A voice renamed (a code label named, or a name changed): every archived line and call speaker labelled `from`,
    /// in every session, now says `to`, and their timeline chunks are projected again. Returns the lines found.
    pub fn relabel_speaker(&self, from: &str, to: &str) -> Result<usize> {
        ensure!(
            self.guard.allows(65536),
            "speaker label archive stopped below free-space floor"
        );
        let lines: i64 = self.db.query_row("SELECT count(*) FROM utterances WHERE speaker=?1", params![from], |r| r.get(0))?;
        let (from, to) = (from.to_owned(), to.to_owned());
        // Night 8 Nov log sweep, finding 4: the rename runs on the live loop (`Pipeline::rename_voice`), so it is
        // handed to the writer without waiting (it used to wait up to 30 s for its commit there). The writer keeps
        // the job through a held lock and retries until it commits, in order with every later write; a rename cut
        // short anyway is repeated the same way, since the archive's old label still counts as the voice.
        self.queue.enqueue(move |db| heimdall_archive::timeline::transaction(db, || {
            let rows: Vec<(i64, String)> = db
                .prepare("SELECT session, id FROM utterances WHERE speaker=?1")?
                .query_map(params![from], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            db.execute("UPDATE utterances SET speaker=?2 WHERE speaker=?1", params![from, to])?;
            db.execute("UPDATE timeline_speakers SET name=?2 WHERE name=?1", params![from, to])?;
            for (session, id) in &rows {
                heimdall_archive::timeline::utterance(db, *session, id)?;
            }
            heimdall_archive::timeline::rename_speaker_tag(db, &from, &to)
        }).inspect_err(|e| eprintln!("{}", rename_not_archived(&from, &to, e))))
        .map_err(|e| anyhow::anyhow!("the archive is full or stopped; the rename did not start, try again ({e:#})"))?;
        Ok(lines as usize)
    }
}
/// Sets a final's disposition on it and its speech runs, keeping its transcript revision. Inside a transaction.
fn set_decision(db: &Connection, session: i64, id: &str, decision: &Value) -> Result<()> {
    let previous:Option<String>=db.query_row("SELECT decision FROM utterances WHERE session=?1 AND id=?2",params![session,id],|r|r.get(0)).optional()?;
    let previous=previous.and_then(|s|serde_json::from_str::<Value>(&s).ok());
    let revision=previous.as_ref().and_then(|v|v["transcript_revision"].as_u64());
    let mut decision=decision.clone();if let Some(revision)=revision {decision["transcript_revision"]=json!(revision);}
    // Night 1206 (bug note 2026-12-06T21-17-22): a wake key that carried the line before its decision landed (`carried`).
    if let Some(by)=previous.as_ref().map(|v|v["carried"].clone()).filter(|c|!c.is_null()) { if decision["carried"].is_null() { decision["carried"]=by; } }
    let prefix = format!("{id}:speech:");
    db.execute("UPDATE utterances SET decision=?5 WHERE session=?1 AND (id=?2 OR substr(id,1,?3)=?4)",params![session,id,prefix.len() as i64,prefix,decision.to_string()])?;
    let mut query = db.prepare("SELECT id FROM utterances WHERE session=?1 AND (id=?2 OR substr(id,1,?3)=?4)")?;
    let ids = query.query_map(params![session,id,prefix.len() as i64,prefix], |r| r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for projection in ids {
        heimdall_archive::timeline::utterance(db,session,&projection)?;
    }
    Ok(())
}
/// The wall time a speaker run of a split final ended, from the parent row's end on both clocks (review 1202 #1). The
/// timeline trusts `wall_ms` as the end of what a row says (sleep-clock fix, bug note 2026-12-01T15-22-26), so a run
/// that copied its parent's would land at the parent's end: a 0-3 s run of a 20 s final at 17-20 s, runs reversed.
/// A parent without a wall time (0) keeps none, and the timeline falls back to its clock pair.
fn run_wall_ms(parent_wall_ms: i64, parent_end_ns: i64, run_end_ns: u64) -> i64 {
    if parent_wall_ms <= 0 {
        return parent_wall_ms;
    }
    let back_ns = parent_end_ns.saturating_sub(run_end_ns as i64);
    // Rounded to the millisecond, so a revision of a revision keeps the same offset.
    parent_wall_ms - (back_ns + back_ns.signum() * 500_000) / 1_000_000
}
impl Drop for Index {
    fn drop(&mut self) {
        // Quit: give writes queued behind a held lock a bounded chance to land (the Quit limit is 45 s), the live
        // events' writer thread first (`live_event`).
        if !settle_live_events(std::time::Duration::from_secs(5)) {
            eprintln!("Archive live events still queued at exit");
        }
        if !self.queue.settle(std::time::Duration::from_secs(15)) {
            eprintln!("Archive live writes still queued at exit: {}", self.queue.pending());
        }
        let _ = self.db.execute_batch("PRAGMA wal_checkpoint(PASSIVE)");
    }
}
/// Live-loop evidence written outside the `Index` (send context, a typed send decision, speak-back), as
/// `Journal::event`. Bug note 2026-11-05T02-53-27-5: the live loop stood 2.1-2.2 s in `Journal::open` (4 Nov 03:36 and
/// 04:19, a new SQLite connection reading its header behind a struggling disk), and each event also waited for its
/// commit. Now the caller only queues the event: one worker thread keeps the session's journal open and writes the
/// events in the order they were queued (`settle_live_events` lets Quit and tests wait for them). A failed write is
/// logged there. Tests write before returning, as before, so a record is readable at once.
pub(crate) fn live_event(session: &Path, kind: &str, source: &str, ids: &[String], host_ns: u64, payload: serde_json::Value) -> Result<()> {
    queue_live_event(session, kind, source, ids, host_ns, payload)?;
    #[cfg(test)]
    settle_live_events(std::time::Duration::from_secs(10));
    Ok(())
}

struct LiveEvent { session: PathBuf, kind: String, source: String, ids: Vec<String>, host_ns: u64, payload: serde_json::Value }

/// Events queued and events written, with a condvar for `settle_live_events`.
struct LiveEvents { tx: crossbeam_channel::Sender<LiveEvent>, counts: Mutex<(u64, u64)>, done: std::sync::Condvar }

#[cfg(test)]
static LIVE_EVENT_GATE: Mutex<()> = Mutex::new(());

fn live_events() -> Result<&'static LiveEvents> {
    static WORKER: std::sync::OnceLock<std::result::Result<LiveEvents, String>> = std::sync::OnceLock::new();
    WORKER.get_or_init(|| {
        let (tx, rx) = crossbeam_channel::unbounded::<LiveEvent>();
        std::thread::Builder::new().name("heimdall-live-events".into()).spawn(move || {
            let mut open: Option<(PathBuf, heimdall_archive::Journal)> = None;
            for e in rx {
                #[cfg(test)]
                let _gate = LIVE_EVENT_GATE.lock().unwrap_or_else(|e| e.into_inner());
                let written = (|| -> Result<()> {
                    if open.as_ref().is_none_or(|(at, _)| *at != e.session) {
                        open = None;
                        open = Some((e.session.clone(), heimdall_archive::Journal::open(&e.session)?));
                    }
                    open.as_ref().expect("opened above").1.event(&e.kind, &e.source, &e.ids, e.host_ns, e.payload)
                })();
                if let Err(err) = written {
                    eprintln!("{} not archived: {err:#}", e.kind);
                    // The next event opens the journal again.
                    open = None;
                }
                if let Ok(w) = live_events() {
                    w.counts.lock().unwrap_or_else(|e| e.into_inner()).1 += 1;
                    w.done.notify_all();
                }
            }
        }).map_err(|e| format!("the live event writer did not start: {e}"))?;
        Ok(LiveEvents { tx, counts: Mutex::new((0, 0)), done: std::sync::Condvar::new() })
    }).as_ref().map_err(|e| anyhow::anyhow!("{e}"))
}

/// Queues one event for the writer thread; never opens the archive or waits on it.
fn queue_live_event(session: &Path, kind: &str, source: &str, ids: &[String], host_ns: u64, payload: serde_json::Value) -> Result<()> {
    let w = live_events()?;
    // Counted before it is sent, so a settle that starts now waits for it.
    let mut counts = w.counts.lock().unwrap_or_else(|e| e.into_inner());
    counts.0 += 1;
    let e = LiveEvent { session: session.to_path_buf(), kind: kind.into(), source: source.into(), ids: ids.to_vec(), host_ns, payload };
    if w.tx.send(e).is_err() {
        counts.0 -= 1;
        anyhow::bail!("the live event writer stopped");
    }
    Ok(())
}

/// Waits up to `limit` for every event queued so far to be written. Whether they all were.
pub(crate) fn settle_live_events(limit: std::time::Duration) -> bool {
    let Ok(w) = live_events() else { return true };
    let deadline = std::time::Instant::now() + limit;
    let mut counts = w.counts.lock().unwrap_or_else(|e| e.into_inner());
    let target = counts.0;
    while counts.1 < target {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() { return false }
        counts = w.done.wait_timeout(counts, left).unwrap_or_else(|e| e.into_inner()).0;
    }
    true
}
pub struct ArchiveSearch {
    pub root: PathBuf,
    pub embeddings: Arc<heimdall_archive::embedding::Service>,
}
/// Dropping a cancelled search future interrupts the active SQLite query. The
/// blocking worker also checks between rows, so pending work cannot continue
/// scanning the archive after the MCP request is cancelled.
pub(crate) struct SearchCancellation {
    cancelled: std::sync::atomic::AtomicBool,
    pub(crate) active: Mutex<Option<rusqlite::InterruptHandle>>,
}
pub(crate) struct CancelSearch(pub(crate) Arc<SearchCancellation>);
impl SearchCancellation {
    pub(crate) fn new()->Self{Self{cancelled:std::sync::atomic::AtomicBool::new(false),active:Mutex::new(None)}}
    /// The call that asked has stopped waiting (`CancelSearch` dropped).
    pub(crate) fn cancelled(&self)->bool {self.cancelled.load(std::sync::atomic::Ordering::Acquire)}
}
impl Drop for CancelSearch {
    fn drop(&mut self) {
        self.0.cancelled.store(true, std::sync::atomic::Ordering::Release);
        if let Some(handle) = self.0.active.lock().unwrap().as_ref() { handle.interrupt(); }
    }
}
/// Load (or build) the memory-search vector copy (the v2 index's; the old index's copy is never loaded again) on a
/// background thread shortly after start, so the first search does not wait for it. Logs what it did and what it holds.
/// Public edition only. On Toby's personal and T3 builds a speculative full load or build at start is background
/// indexing work outside the sleep gate (Toby, 14 Dec 20:52; docs/personal/indexing-sleep.md), so nothing starts here:
/// the first search loads or builds the copy on demand, exactly as a search does after a forget.
pub fn warm_vector_copy(root: PathBuf) {
    let _ = start_warm(root, crate::edition::PUBLIC, std::time::Duration::from_secs(20));
}
/// `warm_vector_copy`'s decision and thread: `None` (no thread, nothing read) unless `public`.
fn start_warm(root: PathBuf, public: bool, delay: std::time::Duration) -> Option<std::thread::JoinHandle<()>> {
    if !public {
        eprintln!("memory search: vector copy not loaded ahead (background indexing waits for confirmed sleep); the first search loads it");
        return None;
    }
    std::thread::Builder::new().name("heimdall-vector-copy".into()).spawn(move || {
        let _ = heimdall_night::gate::background_thread();
        std::thread::sleep(delay);
        let index = root.join(heimdall_archive::store::INDEX);
        if !index.is_file() { return; }
        let m = heimdall_archive::embedding::model();
        let key = heimdall_archive::vector_index::Key { model_id: m.id, model_version: m.version, dimensions: m.dimensions, scheme: heimdall_archive::vector_index::Scheme::V2 };
        match heimdall_archive::vector_index::warm(&index, &key) {
            Ok(line) => eprintln!("memory search: {line}"),
            Err(e) => eprintln!("memory search: vector copy not loaded ahead ({e:#}); the first search loads it"),
        }
    }).ok()
}
/// Rerank the first `n` worded hits with `service`; every failure keeps the embedding order. Returns the rows and the
/// log's second half.
pub(crate) fn rerank(rows:Vec<heimdall_archive::timeline::Chunk>,query:&str,service:Option<&heimdall_archive::rerank::Service>,n:usize,more:&mut dyn FnMut()->bool)->(Vec<heimdall_archive::timeline::Chunk>,String) {
    use heimdall_archive::rerank;
    if n==0 {return (rows,"rerank off (memory_rerank 0)".into());}
    let Some(service)=service else {return (rows,"rerank skipped: no reranker installed; embedding order".into())};
    if speak::compute_flag::yield_asked() {return (rows,"rerank skipped: Arsenal asked for room; embedding order".into());}
    let scored=rerank::plan(&rows,n);
    if scored.is_empty() {return (rows,"rerank skipped: no hit has words".into());}
    let documents:Vec<String>=scored.iter().map(|&i|rerank::document(&rows[i])).collect();
    match service.score(query,&documents,more) {
        Ok(s)=>{
            let note=format!("reranked {} worded of {} in {:.0} ms{}, model peak {:.2} GB",scored.len(),rows.len(),s.seconds*1e3,
                s.load_seconds.map_or(String::new(),|l|format!(" (model loaded in {:.2} s)",l)),s.peak_bytes as f64/1e9);
            (rerank::apply(rows,&scored,&s.scores),note)
        },
        Err(e)=>(rows,format!("rerank fallback, embedding order: {e:#}")),
    }
}
/// What the agent reads above literal hits that stand in for a paused meaning search.
pub(crate) const MEANING_PAUSED: &str = "Meaning search is paused because this Mac is low on free memory. These hits come from a plain word search of the same archive instead: rows holding words of the question, the most words first, newest first.";
/// `timeline_search` by the words of a semantic query (`mcp_timeline::literal_ranked`), marked as the stand-in.
pub(crate) async fn literal_fallback(root:std::path::PathBuf,mut query:Value,permit:&agent::delivery::DeliveryPermit)->Result<Value> {
    let words=query["vector"]["query"].clone();
    if let Some(o)=query.as_object_mut() {o.remove("vector");}
    query["_words"]=words;
    let mut page=crate::mcp_timeline::search(root,timeline_pages(),query,permit).await?;
    page["search_mode"]=json!("literal_fallback");
    page["notice"]=json!(MEANING_PAUSED);
    Ok(page)
}
pub(crate) fn install_search_cancellation(db: &Connection, cancellation: Arc<SearchCancellation>, permit: agent::delivery::DeliveryPermit) -> Result<()> {
    // InterruptHandle stops an already executing query. The progress hook also
    // covers cancellation just before SQLite starts, when interrupt() is a no-op.
    db.progress_handler(1000, Some(move || cancellation.cancelled.load(std::sync::atomic::Ordering::Acquire) || permit.check().is_err()))?;
    Ok(())
}
#[async_trait]
impl agent::mcp::TranscriptSearch for ArchiveSearch {
    /// `scope` (loki/archive.rs): this session's own archive by default, the other one or both when asked; hits from
    /// the other side are labelled with it, and `both` gives each side's next cursor.
    async fn timeline(&self, mut query:Value, permit:&agent::delivery::DeliveryPermit)->Result<Value>{
        let scope=query.as_object_mut().and_then(|o|o.remove("scope")).and_then(|v|v.as_str().map(str::to_owned));
        #[cfg(not(feature = "public"))]
        {
            use crate::loki::archive::{origin_of, remember_origin, roots, Side};
            // A cursor or handle from another archive's page goes back to that archive without `scope`.
            let scope=scope.or_else(||origin_of(&query).map(|s|s.label().to_owned()));
            let roots=roots(&self.root,scope.as_deref())?;
            if !(roots.len()==1 && roots[0].1==self.root) {
                let own=crate::loki::archive::roots(&self.root,None)?[0].0;
                let name=|side:Side| if side==Side::Loki {"Loki"} else {"Heimdall"};
                let mut pages=vec![];
                for (side,root) in roots {
                    if !heimdall_archive::store::exists(&root) {continue;}
                    let mut page=ArchiveSearch{root,embeddings:self.embeddings.clone()}.timeline_at(query.clone(),permit).await?;
                    for h in page["hits"].as_array_mut().into_iter().flatten() {
                        if side!=own { h["label"]=json!(format!("{}'s archive · {}",name(side),h["label"].as_str().unwrap_or(""))); }
                        h["archive"]=json!(side.label());
                    }
                    remember_origin(&page,side);
                    pages.push((side,page));
                }
                // One archive: its page as it is, its paging (`next_cursor`, `anchor`) kept.
                if pages.len()==1 { return Ok(pages.pop().unwrap().1); }
                // Both: the hits of each, and each side's own paging (`heimdall_next_cursor`, `loki_anchor`, ...): a
                // cursor goes back to its own archive by itself.
                let mut out=json!({"hits":[]});let mut hits=vec![];
                for (side,mut page) in pages {
                    hits.extend(page["hits"].as_array_mut().map(std::mem::take).unwrap_or_default());
                    for k in ["search_mode","notice"] { if page.get(k).is_some() { out[k]=page[k].clone(); } }
                    for k in ["next_cursor","anchor"] { if !page[k].is_null() { out[format!("{}_{k}",side.label())]=page[k].clone(); } }
                }
                out["hits"]=json!(hits);
                if out["search_mode"].is_null() { out["search_mode"]=json!("literal"); }
                return Ok(out);
            }
        }
        #[cfg(feature = "public")]
        let _=&scope;
        self.timeline_at(query,permit).await
    }
    fn resolve_handle(&self, handle: &str) -> Option<String> {
        timeline_pages().resolve(handle).ok()
    }
    async fn chunks(&self, query: Value, permit: &agent::delivery::DeliveryPermit) -> Result<Value> {
        self.chunks_at(query, permit).await
    }
}
impl ArchiveSearch {
    async fn timeline_at(&self, mut query:Value, permit:&agent::delivery::DeliveryPermit)->Result<Value>{
        if query.get("vector").is_some() {
            if query["vector"]["query"].is_string() && !crate::embeddings::available() {
                let mut page = literal_fallback(self.root.clone(), query, permit).await?;
                page["notice"] = json!(crate::embeddings::KEYWORD_ONLY);
                page["search_mode"] = json!("keyword_only");
                return Ok(page);
            }
            // 100 candidates: merging the rows of one moment frees slots for the next distinct moments. With the
            // reranker on, enough more that about `rerank::candidates()` of them have words.
            let n=heimdall_archive::rerank::candidates();
            let limit=if query["vector"]["query"].is_string() && n>0 {heimdall_archive::rerank::fetch_for(n,100)} else {100};
            let mut legacy=json!({"vector":query["vector"],"limit":limit});
            for key in ["kinds","tags"] { if let Some(v)=query.get(key) { legacy[key]=v.clone(); } }
            if let Some(v)=query.get("query") { legacy["text"]=v.clone(); }
            for (key,field) in [("start","start_wall_ns"),("end","end_wall_ns")] { if let Some(v)=query[key].as_str(){legacy[field]=json!(agent::mcp_contract::wall_ns(v)?);} }
            let ranked=match self.chunks_at(legacy,permit).await {
                Ok(ranked)=>ranked,
                // Meaning search paused for memory (14 Nov VM run, 8 GiB Mac): the same archive by its words instead,
                // and the answer says so.
                Err(e) if heimdall_archive::embedding::memory_paused(&format!("{e:#}")) && query["vector"]["query"].is_string() => {
                    eprintln!("memory search: meaning search paused for low memory ({e:#}); literal word search instead");
                    return literal_fallback(self.root.clone(),query,permit).await;
                },
                Err(e)=>return Err(e),
            };
            let rows=ranked.as_array().unwrap();
            // v2 on (T_cut set): each row also names its list and what its line shows (`v2_rows`); dark, today's pairs.
            query["_ranked"]=json!(rows.iter().map(|r|if r.get("list").is_some() {json!([r["id"],r["similarity"],r["list"],r["v2"]])} else {json!([r["id"],r["similarity"]])}).collect::<Vec<_>>());
            if rows.iter().any(|r|r.get("list").is_some()) { query["_worded_keep"]=json!(heimdall_archive::embed_v2::params::current().rerank_keep); }
            // Reranked: similarity no longer falls down the list, so the page's floor reads the best one (mcp_timeline).
            if rows.iter().any(|r|r.get("rerank").is_some()) { query["_reranked"]=json!(true); }
        }
        crate::mcp_timeline::search(self.root.clone(), timeline_pages(),query,permit).await
    }
    async fn chunks_at(&self, query: Value, permit: &agent::delivery::DeliveryPermit) -> Result<Value> {
        permit.check()?;
        let mut query: heimdall_archive::timeline::Search = serde_json::from_value(query)?;
        let embeddings=self.embeddings.clone();
        let root = self.root.clone(); let permit = permit.clone();
        let cancellation = Arc::new(SearchCancellation { cancelled: std::sync::atomic::AtomicBool::new(false), active: Mutex::new(None) });
        let _cancel_on_drop = CancelSearch(cancellation.clone());
        tokio::task::spawn_blocking(move || -> Result<Value> {
            permit.check()?;
            if !heimdall_archive::store::exists(&root) {
                ensure!(query.vector.is_none(),"no archive embeddings available");
                return Ok(json!([]));
            }
            let mut query_text=None;
            if let Some(vector)=query.vector.as_ref().filter(|v|v.get("query").is_some()) {
                ensure!(vector.as_object().is_some_and(|o|o.len()==1),"semantic vector accepts only query");
                let text=vector["query"].as_str().ok_or_else(||anyhow::anyhow!("vector query must be text"))?;
                ensure!(crate::embeddings::available(), "Keyword search only");
                query_text=Some(text.to_owned());
                let values=embeddings.query(text,&mut || !cancellation.cancelled.load(std::sync::atomic::Ordering::Acquire) && permit.check().is_ok())?;
                query.vector=Some(serde_json::to_value(values)?);
            }
            let c = heimdall_archive::store::read_index(&root)?;
            { let mut active=cancellation.active.lock().unwrap();
              ensure!(!cancellation.cancelled.load(std::sync::atomic::Ordering::Acquire), "archive search cancelled");
              permit.check()?; *active=Some(c.get_interrupt_handle()); }
            install_search_cancellation(&c,cancellation.clone(),permit.clone())?;
            // Meaning search reads the v2 index alone (Toby, 9 Dec 01:18: "we are keeping the new way, so we can get rid of
            // the old indexes"): embedding search, then the reranker over the worded list. Literal word search below.
            if query.vector.is_some() {
                let rows=Self::v2_rows(&c,&query,query_text.as_deref(),
                    &mut || !cancellation.cancelled.load(std::sync::atomic::Ordering::Acquire) && permit.check().is_ok() && !speak::compute_flag::yield_asked())?;
                permit.check()?;
                ensure!(!cancellation.cancelled.load(std::sync::atomic::Ordering::Acquire), "archive search cancelled");
                return Ok(Value::Array(rows));
            }
            let rows=heimdall_archive::timeline::search(&c,&query)?;
            permit.check()?;
            ensure!(!cancellation.cancelled.load(std::sync::atomic::Ordering::Acquire), "archive search cancelled");
            Ok(serde_json::to_value(rows)?)
        }).await?
    }
    /// Meaning search (SPEC §2.6, v2 alone since 9 Dec): three lists by raw cosine, worded first: worded (v2 lines and
    /// spoken chunks, reranked), screens (best `screens_returned` over the screen floor), sounds (likewise). Every row
    /// carries `list` and, under `v2`, what the page shows beside it (weak, seen, the lines a screen names, the screen
    /// under a line). Only the current model has v2 vectors: a vector of another model finds nothing.
    fn v2_rows(c:&Connection,query:&heimdall_archive::timeline::Search,query_text:Option<&str>,more:&mut dyn FnMut()->bool)->Result<Vec<Value>> {
        use heimdall_archive::{embed_v2::{params,search as v2},timeline};
        let p=params::current();
        // Session, literal words and tags filter after v2 picks its candidates (they are not columns of its items): with
        // one set, v2 hands back four times as many, so a filtered search still fills its page; the page keeps `p`'s
        // caps (review of 260e5b9d).
        let mut wide=p.clone();
        if query.session.is_some() || query.text.is_some() || !query.tags.is_empty() {
            wide.worded_candidates_lines*=4; wide.worded_candidates_chunks*=4; wide.screen_candidates*=4; wide.sound_candidates*=4;
            wide.screens_returned*=4; wide.sounds_returned*=4;
        }
        let vector:timeline::VectorSearch=serde_json::from_value(query.vector.clone().unwrap_or_default())?;
        let model=heimdall_archive::embedding::model();
        let now=heimdall_archive::wall_ns();
        let mut log="memory search (v2): ".to_owned();
        let mut lists=v2::Lists::default();
        if vector.model_id==model.id && vector.model_version==model.version && query.start_wall_ns.zip(query.end_wall_ns).is_none_or(|(s,e)|s<=e) {
            let q=v2::Query{vector:vector.values.clone(),text:query_text.map(str::to_owned),start_wall_ns:query.start_wall_ns,end_wall_ns:query.end_wall_ns,kinds:query.kinds.clone(),limit:query.limit};
            lists=v2::lists(c,&q,&wide,now)?;
        } else {
            log.push_str("query vector is not the current model's; ");
        }
        // Filters v2 rows cannot answer in SQL: the session, the literal `query` words, speaker and app tags.
        let literal=query.text.as_ref().map(|t|t.to_lowercase());
        let keep=|h:&v2::Hit|->bool {
            query.session.is_none_or(|s|s==h.session)
            && literal.as_ref().is_none_or(|t|h.text.iter().chain(h.line_texts.iter()).any(|x|x.to_lowercase().contains(t.as_str())))
            && query.tags.iter().all(|t|match t.key.as_str() {
                "speaker"=>h.speaker.as_deref()==Some(t.value.as_str()),
                "app"=>h.app.as_deref()==Some(t.value.as_str()),
                "source"=>h.source==t.value,
                "window_title"=>h.screen_title.as_deref()==Some(t.value.as_str()),
                // A tag v2 items do not carry (`language`): not a filter here rather than an empty page.
                _=>true,
            })
        };
        let (mut worded,screens,sounds)=(vec![],lists.screens.into_iter().filter(|h|keep(h)).collect::<Vec<_>>(),lists.sounds.into_iter().filter(|h|keep(h)).collect::<Vec<_>>());
        let mut extra:std::collections::HashMap<String,Value>=std::collections::HashMap::new();
        for h in lists.worded.into_iter().filter(|h|keep(h)) {
            let screen=match (&h.app,&h.screen_title) {
                (Some(a),Some(t)) if !t.is_empty()=>Some(format!("{} — {t}",crate::day_timeline::app_name(a))),
                (Some(a),_)=>Some(crate::day_timeline::app_name(a)),
                (None,Some(t)) if !t.is_empty()=>Some(t.clone()),
                _=>None,
            };
            extra.insert(h.item_id.clone(),json!({"screen":screen,"chunk":h.chunk}));
            worded.push(timeline::Chunk{id:h.item_id.clone(),session:h.session,kind:if h.kind=="audio_chunk" {"speech_audio".into()} else {"text".into()},role:h.kind.clone(),
                source:h.source.clone(),start_ns:0,end_ns:0,start_wall_ns:h.start_wall_ns,end_wall_ns:h.end_wall_ns.unwrap_or(now.max(h.start_wall_ns)),text:h.text.clone().unwrap_or_default(),
                details:json!({}),tags:h.speaker.iter().map(|s|timeline::Tag{key:"speaker".into(),value:s.clone()}).collect(),links:vec![],content_hash:String::new(),
                similarity:Some(h.similarity as f64),rerank:None});
        }
        // Raw cosine, then the reranker reorders the worded list.
        worded.sort_by(|a,b|b.similarity.unwrap_or(0.).total_cmp(&a.similarity.unwrap_or(0.)).then_with(||a.id.cmp(&b.id)));
        worded.truncate(query.limit);
        if let Some(text)=query_text {
            let (reranked,note)=rerank(worded,text,heimdall_archive::rerank::installed().as_deref(),heimdall_archive::rerank::candidates(),more);
            worded=reranked;log.push_str("; ");log.push_str(&note);
        }
        // The best screen and sound always come back, marked weak under their floor (`embed_v2::search` §4).
        let screens=v2::pick(screens,p.screens_returned,p.screen_floor,true);
        let sounds=v2::pick(sounds,p.sounds_returned,p.sound_floor,true);
        log.push_str(&format!("; {} worded, {} screens, {} sounds",worded.len(),screens.len(),sounds.len()));
        eprintln!("{log}");
        let mut out=Vec::with_capacity(worded.len()+screens.len()+sounds.len());
        for r in worded {
            let mut v=serde_json::to_value(&r)?;
            v["list"]=json!(v2::WORDED);
            v["v2"]=extra.remove(&r.id).unwrap_or_else(||json!({}));
            out.push(v);
        }
        for h in screens.into_iter().chain(sounds) {
            out.push(json!({"id":h.item_id,"kind":h.kind,"source":h.source,"start_wall_ns":h.start_wall_ns,"end_wall_ns":h.end_wall_ns,"text":h.text,"similarity":h.similarity as f64,
                "list":h.list,"v2":{"weak":h.weak,"seen":h.seen,"lines":h.line_texts}}));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod warm_tests {
    use super::*;
    use std::time::Duration;
    /// Every file under `dir` with its length and modification time.
    fn snapshot(dir: &Path) -> Vec<(PathBuf, u64, std::time::SystemTime)> {
        let mut out = vec![];
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let m = e.metadata().unwrap();
            if m.is_dir() { out.extend(snapshot(&e.path())); } else { out.push((e.path(), m.len(), m.modified().unwrap())); }
        }
        out.sort();
        out
    }
    fn archive_with_index() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        // Not a database: a load that ran would fail and say so, but it must not even look.
        std::fs::write(dir.path().join(heimdall_archive::store::INDEX), b"not sqlite").unwrap();
        dir
    }
    #[test]
    fn personal_and_t3_builds_start_no_speculative_vector_copy() {
        let dir = archive_with_index();
        let before = snapshot(dir.path());
        assert!(start_warm(dir.path().to_path_buf(), false, Duration::ZERO).is_none());
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(snapshot(dir.path()), before, "nothing in the archive was read into a side file or changed");
    }
    #[test]
    fn this_build_follows_its_edition() {
        // `cargo test` builds the personal edition: the app-start call must not start the thread.
        assert_eq!(crate::edition::PUBLIC, cfg!(feature = "public"));
        let dir = archive_with_index();
        assert_eq!(start_warm(dir.path().to_path_buf(), crate::edition::PUBLIC, Duration::ZERO).is_some(), crate::edition::PUBLIC);
    }
    #[test]
    fn public_build_still_warms_ahead() {
        // No index: the thread starts, finds nothing and ends without building anything.
        let dir = tempfile::tempdir().unwrap();
        let handle = start_warm(dir.path().to_path_buf(), true, Duration::ZERO).expect("the public edition starts its warm thread");
        handle.join().unwrap();
        assert!(snapshot(dir.path()).is_empty());
    }
}
#[cfg(test)]
mod search_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    #[test]
    fn cancellation_before_sqlite_starts_cannot_escape_the_interrupt() -> Result<()> {
        for off_on in [false, true] {
            let gate = Arc::new(agent::delivery::DeliveryGate::new(true));
            let permit = gate.permit()?;
            let db = Connection::open_in_memory()?;
            let cancellation = Arc::new(SearchCancellation { cancelled: AtomicBool::new(false), active: Mutex::new(Some(db.get_interrupt_handle())) });
            install_search_cancellation(&db, cancellation.clone(), permit)?;
            if off_on { gate.store(false, Ordering::Release); gate.store(true, Ordering::Release); }
            else { drop(CancelSearch(cancellation)); }
            let error = db.query_row("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<100000000) SELECT sum(x) FROM n", [], |r| r.get::<_, i64>(0)).unwrap_err();
            assert!(matches!(error, rusqlite::Error::SqliteFailure(e, _) if e.code == rusqlite::ErrorCode::OperationInterrupted));
        }
        Ok(())
    }

    /// Embedding v2 (lab/embedding-map-1207 SPEC §2.3, A1 "relay timeline_search shape"), through the relay's real
    /// `timeline_search` (`TranscriptSearch::timeline`). Meaning search reads v2 alone (9 Dec): rows of the old index
    /// never come back, with or without T_cut, in today's page shape, every hit naming its list, worded first; a v2
    /// handle opens its detail. No inference: a caller's raw vector and fixed unit vectors.
    #[tokio::test]
    async fn relay_timeline_search_reads_v2_alone_with_a_list_per_hit() -> Result<()> {
        use agent::mcp::TranscriptSearch;
        use heimdall_archive::embed_v2::{self, state, Item, Kind};
        use rusqlite::params;
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("archive");
        let db = heimdall_archive::store::open(&root)?;
        let m = heimdall_archive::embedding::model();
        const S: u64 = 1_000_000_000;
        let now = heimdall_archive::wall_ns();
        let t_cut = now - 3_600 * S;
        let qv = embed_v2::unit_from_seed(b"question");
        let at = |c: f32, seed: &str| -> Vec<f32> {
            let mut o = embed_v2::unit_from_seed(seed.as_bytes());
            let d: f32 = o.iter().zip(&qv).map(|(a, b)| a * b).sum();
            o.iter_mut().zip(&qv).for_each(|(x, y)| *x -= d * y);
            embed_v2::normalize(&mut o);
            let mut v: Vec<f32> = qv.iter().zip(&o).map(|(a, b)| c * a + (1. - c * c).sqrt() * b).collect();
            embed_v2::normalize(&mut v);
            v
        };
        let put = |values: &[f32]| -> Result<String> {
            let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
            let id = heimdall_archive::hash(&bytes);
            db.execute("INSERT OR IGNORE INTO vectors VALUES(?1,?2,?3)", params![id, values.len() as i64, heimdall_archive::compress_log(&bytes)?])?;
            Ok(id)
        };
        // The old index: two utterances before T_cut with old embeddings, closer to the question than the v2 line's
        // neighbours. Search never reads them.
        for (i, (id, text, c)) in [("1:text:utterance:old-a", "the budget for next year", 0.82f32), ("1:text:utterance:old-b", "lunch plans with Foster", 0.78)].into_iter().enumerate() {
            let wall = (t_cut - (i as u64 + 2) * 600 * S) as i64;
            db.execute("INSERT INTO timeline_chunks VALUES(?1,1,'text','utterance','mic',0,1,?2,?2,?3,'{}','h')", params![id, wall, text])?;
            let v = put(&at(c, id))?;
            db.execute("INSERT INTO chunk_embeddings VALUES(?1,?2,?3,?4,?5,'h',1)", params![id, m.id, m.version, m.dimensions as i64, v])?;
        }
        // v2 side after T_cut: a line, the screen it was said over, a sound.
        let wall = t_cut + 600 * S;
        let item = |kind: Kind, id: &str, source: &str, start: u64, end: Option<u64>, anchor: String, title: Option<&str>| Item {
            id: id.into(), kind, session: 1, source: source.into(), start_ns: start - t_cut, end_ns: end.map(|e| e - t_cut), start_wall_ns: start, end_wall_ns: end,
            anchor: Some(anchor), title: title.map(str::to_owned), presence_rule: None, words_missing: false, state: "closed".into(), embed_key: id.into(),
        };
        let words = json!([{"text":"the"},{"text":"budget"},{"text":"spreadsheet"},{"text":"is"},{"text":"done"}]).to_string();
        db.execute("INSERT INTO utterances(session,id,wall_ms,source_id,source,speaker,start_ns,end_ns,text,words) VALUES(1,'u1',?1,'mic','mic','Toby',0,1,'the budget spreadsheet is done',?2)", params![(wall / 1_000_000) as i64, words])?;
        let rows = [
            (item(Kind::LineText, "line:1:a", "mic", wall, Some(wall + 3 * S), json!({"session":1,"utterance":"u1","first_word":0,"end_word":5}).to_string(), None), 0.9f32),
            (item(Kind::ScreenSpan, "span:1:a", "display:1", wall - 60 * S, Some(wall + 60 * S), json!({"segment":1,"host_ns":0,"display":1,"app":"com.apple.Safari","window_id":3}).to_string(), Some("Budget sheet")), 0.4),
            (item(Kind::AudioChunk, "chunk:1:snd", "com.spotify.client", wall + 120 * S, Some(wall + 140 * S), json!({"session":1,"source_ids":["x"]}).to_string(), None), 0.3),
        ];
        for (it, c) in &rows {
            it.insert(&db)?;
            let v = put(&at(*c, &it.id))?;
            db.execute("INSERT INTO embed_vectors(item_id,model_id,model_version,dimensions,runtime,embed_key,vector_id,origin_item,created_wall_ns) VALUES(?1,?2,?3,?4,'fake',?1,?5,?1,1)",
                params![it.id, m.id, m.version, m.dimensions as i64, v])?;
            db.execute("INSERT INTO embed_changes(item_id,op) VALUES(?1,'put')", [&it.id])?;
        }
        let search = ArchiveSearch { root: root.clone(), embeddings: Arc::new(heimdall_archive::embedding::Service::new(&dir.path().join("models"))) };
        let gate = Arc::new(agent::delivery::DeliveryGate::new(true));
        let permit = gate.permit()?;
        let query = json!({"vector":{"model_id":m.id,"model_version":m.version,"values":qv},"limit":10});
        // No T_cut: v2 alone, the old rows nowhere.
        let dark = search.timeline(query.clone(), &permit).await?;
        let lists: Vec<&str> = dark["hits"].as_array().unwrap().iter().map(|h| h["list"].as_str().expect("every hit names its list")).collect();
        assert_eq!(lists, ["worded", "screen", "sound"], "{dark}");
        assert!(!dark.to_string().contains("the budget for next year") && !dark.to_string().contains("Foster"), "{dark}");
        // With T_cut: the same.
        state::set(&db, state::T_CUT, &t_cut.to_string())?;
        let page = search.timeline(query.clone(), &permit).await?;
        assert_eq!(page["search_mode"], "semantic", "{page}");
        assert!(page.as_object().unwrap().contains_key("next_cursor"), "{page}");
        let hits = page["hits"].as_array().unwrap();
        let lists: Vec<&str> = hits.iter().map(|h| h["list"].as_str().expect("every hit names its list")).collect();
        assert_eq!(lists, ["worded", "screen", "sound"], "{page}");
        for h in hits {
            assert!(h["h"].as_str().is_some_and(|h| h.starts_with('h')) && h["label"].is_string() && h["start"].is_string() && h["end"].is_string() && h["similarity"].is_number(), "{h}");
        }
        assert_eq!((hits[0]["label"].as_str(), hits[0]["text"].as_str()), (Some("Mic · Toby"), Some("the budget spreadsheet is done")), "{page}");
        assert!(hits[0]["screen"].as_str().is_some_and(|s| s.contains("Budget sheet")), "a worded hit names the screen under it: {page}");
        assert!(!page.to_string().contains("the budget for next year"), "the old index is never read: {page}");
        assert!(hits[1]["lines"][0].as_str().is_some_and(|l| l.contains("budget spreadsheet")), "a screen names its lines: {page}");
        let plain = agent::plain::timeline(&page, &chrono::Utc);
        assert!(plain.contains("screen") && plain.contains("said: Toby: the budget spreadsheet is done"), "{plain}");
        // A v2 handle opens its detail.
        let detail = search.timeline(json!({"id":hits[0]["h"]}), &permit).await?;
        assert_eq!((detail["search_mode"].as_str(), detail["hits"][0]["text"].as_str()), (Some("detail"), Some("the budget spreadsheet is done")), "{detail}");
        // A tag filters v2 hits after their candidates: only the sound's source.
        let tagged = json!({"vector":query["vector"],"limit":10,"tags":[{"key":"source","value":"com.spotify.client"}]});
        let only = search.timeline(tagged, &permit).await?;
        assert_eq!(only["hits"].as_array().unwrap().iter().map(|h| h["list"].as_str().unwrap()).collect::<Vec<_>>(), ["sound"], "{only}");
        // A one-hour range after T_cut: its best screen comes back even under a floor.
        let ranged = json!({"vector":query["vector"],"limit":10,"kinds":["screen"],"start":agent::mcp_contract::utc(t_cut),"end":agent::mcp_contract::utc(t_cut + 3_600 * S)});
        let screens = search.timeline(ranged, &permit).await?;
        assert_eq!(screens["hits"].as_array().unwrap().iter().map(|h| h["list"].as_str().unwrap()).collect::<Vec<_>>(), ["screen"], "{screens}");
        Ok(())
    }
}

fn timeline_pages()->Arc<crate::mcp_timeline::Pages>{static PAGES:std::sync::OnceLock<Arc<crate::mcp_timeline::Pages>>=std::sync::OnceLock::new();PAGES.get_or_init(||Arc::new(crate::mcp_timeline::Pages::default())).clone()}

#[cfg(test)]
mod live_event_tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Bug note 2026-11-05T02-53-27-5: the live loop stood 2.2 s opening the journal for a send-context event. Queuing
    /// returns at once while the writer is stuck (here held at its gate, as behind a slow disk); the events then land
    /// in the order they were queued.
    #[test]
    fn a_live_event_is_queued_without_waiting_on_the_archive_and_lands_in_order() -> Result<()> {
        let t = tempfile::tempdir()?;
        std::fs::create_dir_all(t.path().join("archive"))?;
        let session = t.path().join("archive/session-live");
        let index = Index::open(&session, 0, Arc::new(Mutex::new(None)))?;
        let gate = LIVE_EVENT_GATE.lock().unwrap();
        let at = Instant::now();
        for n in 0..3 {
            queue_live_event(&session, "send_context", "heimdall", &[], n, json!({"n": n}))?;
        }
        assert!(at.elapsed() < Duration::from_millis(50), "queuing waited {:?}", at.elapsed());
        assert!(!settle_live_events(Duration::from_millis(100)), "the writer is held");
        drop(gate);
        assert!(settle_live_events(Duration::from_secs(10)));
        let ns: Vec<Value> = index.evidence.records()?.into_iter().filter(|r| r.kind == "send_context").map(|r| r.payload["n"].clone()).collect();
        assert_eq!(ns, [json!(0), json!(1), json!(2)]);
        Ok(())
    }
}

#[cfg(test)]
mod live_lock_tests {
    //! Review 20 Oct, item 10: the live loop's archive writes under a lock another writer holds for long.
    use super::*;
    use std::time::{Duration, Instant};

    fn words(text: &str, start: u64) -> Vec<listen::Word> {
        text.split(' ').enumerate().map(|(i, w)| listen::Word { text: w.into(), start_ns: start + i as u64 * 300_000_000, end_ns: start + i as u64 * 300_000_000 + 250_000_000, confidence: 0.9 }).collect()
    }
    /// One final's whole life on the live loop: archived pending, decided, split into two speakers, relabelled.
    fn live_sequence(index: &Index) -> Result<Duration> {
        let mut slowest = Duration::ZERO;
        let mut timed = |f: &mut dyn FnMut() -> Result<()>| -> Result<()> { let at = Instant::now(); f()?; slowest = slowest.max(at.elapsed()); Ok(()) };
        let all = words("hey heimdall open the notes", 1_000_000_000);
        let o = agent::protocol::Observation { id: "s:1".into(), timestamp_ms: 1_000, source: "Mic".into(), speaker: "Toby".into(), language: "en".into(), text: "hey heimdall open the notes".into() };
        timed(&mut || index.record(&o, "mic", 1_000_000_000, 2_500_000_000, &all, &[], &json!({"status":"pending_decision"})))?;
        timed(&mut || index.decision("s:1", &json!({"status":"sent"})))?;
        let runs = vec![
            crate::pipeline::speech_split::Run { speaker: "Toby".into(), track: None, words: all[..2].to_vec() },
            crate::pipeline::speech_split::Run { speaker: "Anna".into(), track: None, words: all[2..].to_vec() },
        ];
        timed(&mut || { assert!(index.revise_transcript("s:1", "mic", 1, &all, &runs, false)?, "the final counts as archived"); Ok(()) })?;
        timed(&mut || index.relabel("mic", &["s:1:speech:1".into()], "Anna B"))?;
        timed(&mut || index.event("listening_ready", "heimdall", 3_000_000_000, &json!({"ms_since_on": 5})))?;
        Ok(slowest)
    }
    fn rows(index: &Index) -> Result<Vec<Value>> {
        Ok(index.utterances_between(0, u64::MAX / 2)?.into_iter().map(|r| json!({"id":r["id"],"speaker":r["speaker"],"text":r["text"],"decision":r["decision"]})).collect())
    }
    fn kinds(index: &Index) -> Result<Vec<String>> {
        Ok(index.evidence.records()?.into_iter().map(|r| r.kind).filter(|k| k != "timeline_settings").collect())
    }

    #[test]
    fn replay_with_shifted_timestamp_never_rebinds_forgotten_line() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("archive");
        std::fs::create_dir_all(&root)?;
        let status = Arc::new(Mutex::new(None));
        let index = Index::open(&root.join("session-replay"), 0, status.clone())?;
        let db = heimdall_archive::store::open(&root)?;
        db.execute("INSERT INTO forgotten_lines VALUES(?, 'lost')", [index.session])?;
        drop(db);
        for id in ["lost", "kept"] {
            let o = agent::protocol::Observation { id:id.into(), timestamp_ms:9000, source:"Mic".into(),
                speaker:"fixture".into(), language:"en".into(), text:id.into() };
            index.record(&o, "mic", 8_000_000_000, 9_000_000_000, &words(id, 8_000_000_000), &[], &json!({}))?;
        }
        assert!(index.settle_for_test());
        assert!(status.lock().unwrap().is_none());
        drop(index);
        let db = heimdall_archive::store::open(&root)?;
        assert_eq!(db.query_row("SELECT group_concat(id) FROM utterances", [], |r| r.get::<_, String>(0))?, "kept");
        assert_eq!(db.query_row("SELECT group_concat(utterance_ids) FROM evidence WHERE kind='utterance_binding'", [], |r| r.get::<_, String>(0))?, r#"["kept"]"#);
        Ok(())
    }

    /// Bug note 2026-12-07T22-33-56 (7 Dec: "To" archived with a 601 s span, a Polish line with 40,036 s): an onset left
    /// open with no words of its own is kept by the next final, which then starts long before its words. Its row is
    /// clamped to its speech, so its moments (one per window it covers) are those of its words, not of every window
    /// back to the stale onset; the binding still names the listen onset and records the clamp.
    #[test]
    fn delayed_final_retains_both_sides_without_republishing_the_original() -> Result<()> {
        let dir=tempfile::tempdir()?;
        let root=dir.path().join("archive");
        std::fs::create_dir_all(&root)?;
        let index=Index::open(&root.join("session-late"),0,Arc::new(Mutex::new(None)))?;
        use heimdall_archive::forget::{run,Request,Kind};
        run(&root,&Request::new(1_300_000_000,1_600_000_000,&[Kind::All],"fixture")?,true)?;
        let all=words("before secret after",1_000_000_000);
        let o=agent::protocol::Observation{id:"late".into(),timestamp_ms:1850,source:"Mic".into(),speaker:"fixture".into(),language:"en".into(),text:"before secret after".into()};
        index.record(&o,"mic",1_000_000_000,1_850_000_000,&all,&["secret".into()],&json!({"note":"secret"}))?;
        assert!(index.settle_for_test());
        drop(index);
        let db=heimdall_archive::store::open(&root)?;
        let rows=db.prepare("SELECT text,words,notes,decision FROM utterances ORDER BY start_ns")?.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(rows.iter().map(|r|r.0.as_str()).collect::<Vec<_>>(),["before","after"]);
        assert!(!format!("{rows:?}").contains("secret"));
        Ok(())
    }
    #[test]
    fn a_final_with_a_stale_onset_is_archived_with_its_speech_span() -> Result<()> {
        const S: u64 = 1_000_000_000;
        let dir = tempfile::tempdir()?;
        std::fs::create_dir_all(dir.path().join("archive"))?;
        let index = Index::open(&dir.path().join("archive/session-span"), 0, Arc::new(Mutex::new(None)))?;
        // The onset an hour before the words; the words 3600.0–3601.15 s; the final ends 3601.5 s.
        let all = words("to jest test", 3_600 * S);
        let o = agent::protocol::Observation { id: "s:1".into(), timestamp_ms: 1_800_000_000, source: "Mic".into(), speaker: "Toby".into(), language: "pl".into(), text: "to jest test".into() };
        index.record(&o, "mic", S, 3_601 * S + 500_000_000, &all, &[], &json!({"status":"pending_decision"}))?;
        index.decision("s:1", &json!({"status":"sent"}))?;
        assert!(index.settle_for_test());
        let row = &index.utterances_between(0, u64::MAX / 2)?[0];
        assert_eq!((row["start_ns"].as_u64(), row["end_ns"].as_u64()), (Some(3_598 * S), Some(3_601 * S + 500_000_000)), "{row}");
        let moments: i64 = index.db.query_row("SELECT count(*) FROM timeline_chunks WHERE kind='moment'", [], |r| r.get(0))?;
        assert!((1..=2).contains(&moments), "{moments} moments for 3.5 s of speech");
        let spans: Vec<(i64, i64)> = index.db.prepare("SELECT start_ns,end_ns FROM timeline_chunks WHERE kind<>'moment'")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        assert!(!spans.is_empty() && spans.iter().all(|&(a, b)| b - a <= 4 * S as i64), "{spans:?}");
        let binding = index.evidence.records()?.into_iter().find(|r| r.kind == "utterance_binding").unwrap().payload;
        assert_eq!((binding["listen_id"].as_str(), binding["start_ns"].as_u64(), binding["speech_start_ns"].as_u64()),
            (Some(format!("listen:mic:{S}").as_str()), Some(S), Some(3_598 * S)), "{binding}");
        Ok(())
    }

    /// Review 1202 #1: a final split into speaker runs. Each run's row and timeline chunk end at the wall time its own
    /// words ended, in speaking order, not at the parent's end (which put the first run at the end, runs reversed).
    #[test]
    fn split_runs_keep_their_own_wall_times_in_order() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir_all(dir.path().join("archive"))?;
        let index = Index::open(&dir.path().join("archive/session-split"), 0, Arc::new(Mutex::new(None)))?;
        // Five words from 1.0 s, the last ends 2.45 s; the final ends 2.5 s, said at wall 1_000_000 ms.
        let all = words("hey heimdall open the notes", 1_000_000_000);
        let o = agent::protocol::Observation { id: "s:1".into(), timestamp_ms: 1_000_000, source: "Mic".into(), speaker: "Toby".into(), language: "en".into(), text: "hey heimdall open the notes".into() };
        index.record(&o, "mic", 1_000_000_000, 2_500_000_000, &all, &[], &json!({"status":"sent"}))?;
        let runs = vec![
            crate::pipeline::speech_split::Run { speaker: "Toby".into(), track: None, words: all[..2].to_vec() },
            crate::pipeline::speech_split::Run { speaker: "Anna".into(), track: None, words: all[2..].to_vec() },
        ];
        assert!(index.revise_transcript("s:1", "mic", 1, &all, &runs, false)?);
        let walls: Vec<i64> = index.utterances_between(0, u64::MAX / 2)?.iter().map(|r| r["wall_ms"].as_i64().unwrap()).collect();
        // Toby's run ends 1.55 s (0.95 s before the final's end), Anna's 2.45 s (0.05 s before).
        assert_eq!(walls, [999_050, 999_950]);
        let chunks: Vec<(String, i64, i64)> = index.db.prepare("SELECT id,start_wall_ns,end_wall_ns FROM timeline_chunks WHERE kind='text' AND role='utterance' ORDER BY start_wall_ns")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        assert_eq!(chunks.len(), 2, "{chunks:?}");
        assert!(chunks[0].0.ends_with(":s:1") && chunks[1].0.ends_with(":s:1:speech:1"), "speaking order kept: {chunks:?}");
        assert_eq!((chunks[0].1, chunks[0].2), (999_050_000_000 - 550_000_000, 999_050_000_000), "Toby 1.0-1.55 s");
        assert_eq!((chunks[1].1, chunks[1].2), (999_950_000_000 - 850_000_000, 999_950_000_000), "Anna 1.6-2.45 s");
        // A second revision of the same final keeps the same times.
        assert!(index.revise_transcript("s:1", "mic", 2, &all, &runs, false)?);
        let again: Vec<i64> = index.utterances_between(0, u64::MAX / 2)?.iter().map(|r| r["wall_ms"].as_i64().unwrap()).collect();
        assert_eq!(again, walls);
        Ok(())
    }

    #[test]
    fn live_index_writes_never_wait_out_a_held_lock_and_land_in_order() -> Result<()> {
        // Baseline: no contention, every write commits before it returns.
        let free = tempfile::tempdir()?;
        std::fs::create_dir_all(free.path().join("archive"))?;
        let a = Index::open(&free.path().join("archive/session-free"), 0, Arc::new(Mutex::new(None)))?;
        live_sequence(&a)?;
        assert_eq!(a.pending_writes(), 0);
        let (expected, expected_kinds) = (rows(&a)?, kinds(&a)?);
        assert_eq!(expected.len(), 2);
        assert_eq!(expected[1]["speaker"], "Anna B");
        assert_eq!(expected[0]["decision"]["status"], "sent");
        assert_eq!(expected[0]["decision"]["transcript_revision"], 1);
        assert_eq!(expected_kinds, ["utterance_binding", "transcript_revision", "listening_ready"]);

        // Held: compaction or backfill holds the index lock while the same final arrives.
        let held = tempfile::tempdir()?;
        let session = held.path().join("archive/session-held");
        std::fs::create_dir_all(held.path().join("archive"))?;
        let b = Index::open(&session, 0, Arc::new(Mutex::new(None)))?;
        let root = crate::archive::store_root(&session);
        let (locked, wait) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || -> Result<()> {
            let other = heimdall_archive::store::open(&root)?;
            other.execute_batch("BEGIN IMMEDIATE")?;
            locked.send(()).unwrap();
            let _ = released.recv_timeout(Duration::from_secs(30));
            other.execute_batch("COMMIT")?;
            Ok(())
        });
        wait.recv()?;
        let started = Instant::now();
        let slowest = live_sequence(&b)?;
        let wait = heimdall_archive::live::COMMIT_WAIT;
        assert!(slowest < wait + Duration::from_millis(300), "one live write waited {slowest:?}");
        assert!(started.elapsed() < wait + Duration::from_millis(1000), "the whole final took {:?} under the lock", started.elapsed());
        assert_eq!(b.pending_writes(), 5, "every write queued in order behind the first");
        // The decider's archive sink, on its own thread, waits briefly for these rows and finds them settled after.
        assert!(!heimdall_archive::live::settle(&crate::archive::store_root(&session), Duration::from_millis(10)));
        assert!(b.languages_for_test().is_empty(), "nothing lands while the lock is held");
        release.send(())?;
        holder.join().unwrap()?;
        assert_eq!(rows(&b)?, expected, "same rows as without contention: nothing dropped, dependent writes saw earlier ones");
        assert_eq!(kinds(&b)?, expected_kinds);
        assert_eq!(b.pending_writes(), 0);
        Ok(())
    }
    /// 24 Oct 23:37: a listen note's insert read index pages on the live loop for 2.1 s. A note never runs there: with
    /// the full live lock wait and the lock held, it returns at once, queued, and lands in order with later writes.
    #[test]
    fn a_note_is_queued_never_written_on_the_live_loop() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let session = temp.path().join("archive/session-notes");
        std::fs::create_dir_all(temp.path().join("archive"))?;
        let index = Index::open(&session, 0, Arc::new(Mutex::new(None)))?;
        let holder = heimdall_archive::store::open(&crate::archive::store_root(&session))?;
        holder.execute_batch("BEGIN IMMEDIATE")?;
        let started = Instant::now();
        index.evidence.note("listen_event", "mic", &[], 1, json!({"n":1}))?;
        index.note("transcript_segment", "mic", 2, &json!({"n":2}))?;
        assert!(started.elapsed() < Duration::from_millis(100), "a note waited {:?} on the live loop", started.elapsed());
        assert_eq!(index.pending_writes(), 2, "both notes queued");
        holder.execute_batch("COMMIT")?;
        index.event("listening_ready", "heimdall", 3, &json!({"n":3}))?;
        assert!(index.queue.settle(Duration::from_secs(10)));
        assert_eq!(kinds(&index)?, ["listen_event", "transcript_segment", "listening_ready"]);
        Ok(())
    }
}

/// The line a voice rename leaves when the archive's writer could not commit it after the rename was reported done
/// (review, 8 Nov: the rename no longer waits for its commit, so the failure is named here instead).
pub(crate) fn rename_not_archived(from: &str, to: &str, e: &impl std::fmt::Display) -> String {
    format!("voice: rename {from} → {to} not archived ({e}); the archive keeps {from} until the rename is repeated")
}

#[cfg(test)]
mod rerank_tests {
    //! The search path's reranking without a model: off, not installed, failing, and the log line.
    use super::*;
    fn chunk(id: &str, text: &str) -> heimdall_archive::timeline::Chunk {
        serde_json::from_value(json!({"id":id,"session":1,"kind":"text","role":"utterance","source":"mic","start_ns":0,"end_ns":1,
            "start_wall_ns":0,"end_wall_ns":1,"text":text,"details":{},"tags":[],"links":[],"content_hash":"h","similarity":0.8})).unwrap()
    }
    fn ids(rows: &[heimdall_archive::timeline::Chunk]) -> Vec<&str> { rows.iter().map(|c| c.id.as_str()).collect() }

    #[test]
    fn every_way_the_reranker_is_unavailable_keeps_the_embedding_order_and_says_why() {
        let rows = || vec![chunk("a", "one"), chunk("screen", ""), chunk("b", "two")];
        let (out, note) = rerank(rows(), "q", None, 100, &mut || true);
        assert_eq!((ids(&out), note.contains("no reranker installed")), (vec!["a", "screen", "b"], true));
        let (out, note) = rerank(rows(), "q", None, 0, &mut || true);
        assert_eq!((ids(&out), note.as_str()), (vec!["a", "screen", "b"], "rerank off (memory_rerank 0)"));
        // A models folder without the helper or weights: the start fails, the order stays, the reason is logged.
        let empty = tempfile::tempdir().unwrap();
        let service = heimdall_archive::rerank::service(empty.path());
        let (out, note) = rerank(rows(), "q", Some(&service), 100, &mut || true);
        assert_eq!(ids(&out), ["a", "screen", "b"]);
        assert!(note.starts_with("rerank fallback, embedding order:") && note.contains("missing"), "{note}");
        assert!(out.iter().all(|c| c.rerank.is_none()));
        let (_, note) = rerank(vec![chunk("s", "")], "q", Some(&service), 100, &mut || true);
        assert_eq!(note, "rerank skipped: no hit has words");
    }
}
