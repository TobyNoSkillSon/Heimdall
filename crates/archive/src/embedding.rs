//! EmbeddingGemma 2: bounded, offline MLX helper and archive-native media loading.
//! The owning Rust process keeps reader locks, gates, clocks and publication authority.
use crate::{audio, embedding_media::{self as media, Blob}, embedding_power::{self as power, Backend, PowerMode, Shape, Workload}, records, store, timeline::{self, Chunk, Embedder, Model}};
use anyhow::{Context, Result, ensure};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, MutexGuard, atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering}, mpsc},
    time::{Duration, Instant},
};

pub const MODEL_ID: &str = "google/embeddinggemma-2";
/// Byte-identical through the MLX 0.33, batching and in-memory media changes of 8 Dec (embedding SPEC §1): the stored
/// index and the pending test keep matching. Parity allowed it: cosine ≥ 0.999 per item against stored vectors. What
/// actually ran is `runtime`, stored beside it. `Worker.swift`'s `modelVersion` is the same string (tested).
pub const MODEL_VERSION: &str = "914f7f89142e33e77833254d9c9b90c3cef7303b:mlx-swift-c53d7d48:bf16:native-v2:input-v1";
/// The worker's runtime: MLX Swift release, the MLX Swift LM revision with its local patch, precision. `Worker.swift`'s
/// `runtimeVersion` is the same string (tested); a worker reports its own in every reply.
pub const WORKER_RUNTIME: &str = "mlx-swift-0.33.0:mlx-swift-lm-c53d7d48-p033:bf16";
/// The runtime string of one vector, for the v2 `runtime` column: the worker's runtime, the number of items in the
/// worker call that made it, and how its media reached the worker (`memory`, `files`, or `none` for text alone).
pub fn runtime(worker:&str,batch:usize,media:&str) -> String {format!("{worker}:batch{batch}:media-{media}")}
pub const DIMENSIONS: usize = 768;
pub fn model() -> Model {Model{id:MODEL_ID.into(),version:MODEL_VERSION.into(),dimensions:DIMENSIONS}}
/// Live chunks wait until the oldest is this old, then embed in one burst (Toby, 3 Nov:
/// "a 10 or 15 minute buffer and then do it all at once"). Zero: embed whenever pending.
/// Off since the idle benchmark of 4 Nov (measured, M5 Max on AC): a 12-minute buffer
/// cost 1.60 J per item in bursts against 0.89 J trickled, idle noise 1.17 J, so it saved
/// nothing. Semantic search still shows chunks waiting mid-embedding as literal matches.
pub const LIVE_BUFFER: Duration = Duration::ZERO;
/// Extra look-back for those literal matches: a flush takes time to drain.
pub const LIVE_BUFFER_MARGIN: Duration = Duration::from_secs(5 * 60);
/// SQLite contention can occur while preparing media or publishing a result.
/// Do not turn an ordinary concurrent writer into a sticky chunk/model failure.
pub fn database_busy(error:&anyhow::Error) -> bool {
    error.chain().any(|e| matches!(e.downcast_ref::<rusqlite::Error>(),
        Some(rusqlite::Error::SqliteFailure(code,_)) if matches!(code.code,
            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)))
}
const TIMEOUT: Duration = Duration::from_secs(60);
/// Capture never recorded any sample inside the chunk's audio ranges (native overflow
/// holes, a tap that closed). Once capture has passed the chunk this is permanent, so
/// the indexer retires it instead of retrying. The text keeps the historical wording
/// that `repair_speaker_samples` and the health query match on.
#[derive(Debug, Clone)]
pub struct NoCapturedAudio { pub chunk:String, pub source:String, pub start_ns:u64, pub end_ns:u64 }
impl std::fmt::Display for NoCapturedAudio {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f,"audio chunk {} has no captured samples for {} [{},{})",self.chunk,self.source,self.start_ns,self.end_ns)
    }
}
impl std::error::Error for NoCapturedAudio {}
/// Not attempted because a search query is waiting: the indexer leaves the chunk for its
/// next pass without recording a failure.
#[derive(Debug, Clone)]
pub struct Deferred;
impl std::fmt::Display for Deferred {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>) -> std::fmt::Result {write!(f,"embedding deferred for a waiting query")}
}
impl std::error::Error for Deferred {}
pub fn deferred(error:&anyhow::Error) -> bool {error.chain().any(|e|e.is::<Deferred>())}
/// Free memory the worker needs to load, in GiB (`Worker.swift`'s `admissionBytes`; it exits 75 when short).
pub const ADMISSION_GIB: u64 = 6;
/// The worker's exit code for "too little free memory to load" (EX_TEMPFAIL).
const LOW_MEMORY_EXIT: i32 = 75;
/// The words a refusal to load for memory carries (the worker's own, kept for `memory_refusal` matchers).
pub fn low_memory_refusal() -> String {
    format!("EmbeddingGemma 2: embedding admission needs {ADMISSION_GIB} GiB free (memory search paused for low memory)")
}
/// Meaning search is paused for memory: the worker refused to load, or a loaded worker paused a request
/// (low free memory, swap growth or its footprint bound).
pub fn memory_paused(cause:&str) -> bool {cause.contains("admission needs") || cause.contains("embedding paused")}
/// A fresh worker's self-test and weight load, counted from its spawn. Until it has answered
/// once it is starting: a caller's cancel drops only that request, never the process.
const STARTUP: Duration = Duration::from_secs(240);
pub fn no_captured_audio(error:&anyhow::Error) -> bool {
    error.chain().any(|e|e.is::<NoCapturedAudio>())
}

/// One part of a model input. The app sends the in-memory forms (`Pcm`, `Pixels`, `Encoded`; `embedding_media` has
/// the wire format); the file forms are the fallback the worker still accepts (`to_files`, lab tools, tests).
#[derive(Debug, Clone)]
pub enum Part {
    Text { text:String },
    /// Mono 16 kHz `f32` samples in a file (fallback).
    Audio { path:PathBuf },
    /// An encoded image file, PNG/JPEG/WebP (fallback).
    Image { path:PathBuf },
    Video { frames:Vec<PathBuf> },
    /// Model-size RGB in a file, `width`×`height`×3 bytes (the fallback form of `Pixels`).
    PixelsFile { path:PathBuf, width:usize, height:usize },
    /// Mono 16 kHz samples in memory: what the `.f32` file held.
    Pcm { samples:Arc<Vec<f32>> },
    /// RGB already at the model's input size (`Part::frame`), row-major, 3 bytes a pixel.
    Pixels { width:usize, height:usize, rgb:Arc<Vec<u8>> },
    /// An encoded image in memory (a stored screenshot's bytes); the worker decodes it as it decoded the file.
    Encoded { bytes:Arc<Vec<u8>> },
}
impl Part {
    /// A full-resolution RGB frame as the worker's model input: resized here with the worker's own arithmetic
    /// (`embedding_media::resize_rgb`), so the worker gets the bytes its resize of the PNG produced.
    pub fn frame(width:usize,height:usize,rgb:&[u8]) -> Result<Self> {
        let (rgb,width,height)=media::resize_rgb(rgb,width,height,media::IMAGE_BUDGET)?;
        Ok(Part::Pixels{width,height,rgb:Arc::new(rgb)})
    }
    fn in_memory(&self) -> bool {matches!(self,Part::Pcm{..}|Part::Pixels{..}|Part::Encoded{..})}
    fn in_file(&self) -> bool {matches!(self,Part::Audio{..}|Part::Image{..}|Part::Video{..}|Part::PixelsFile{..})}
    /// The part's JSON for the request header; in-memory bytes are appended to `blobs` and named by index.
    fn wire(&self,blobs:&mut Vec<Blob>) -> Value {
        let mut blob=|b:Blob| {blobs.push(b);blobs.len()-1};
        match self {
            Part::Text{text}=>json!({"type":"text","text":text}),
            Part::Audio{path}=>json!({"type":"audio","path":path}),
            Part::Image{path}=>json!({"type":"image","path":path}),
            Part::Video{frames}=>json!({"type":"video","frames":frames}),
            Part::PixelsFile{path,width,height}=>json!({"type":"image","path":path,"width":width,"height":height}),
            Part::Pcm{samples}=>json!({"type":"audio","blob":blob(Blob::Samples(samples.clone()))}),
            Part::Pixels{width,height,rgb}=>json!({"type":"image","blob":blob(Blob::Bytes(rgb.clone())),"width":width,"height":height}),
            Part::Encoded{bytes}=>json!({"type":"image","blob":blob(Blob::Bytes(bytes.clone()))}),
        }
    }
}
#[derive(Debug, Clone)]
pub struct Input {
    pub parts:Vec<Part>,
    pub query:bool,
    pub weight:f32,
}
impl Input {
    pub fn text(text:&str,query:bool) -> Self {
        Self {parts:vec![Part::Text{text:text.to_owned()}],query,weight:1.}
    }
    fn wire(&self,blobs:&mut Vec<Blob>) -> Value {
        json!({"parts":self.parts.iter().map(|p|p.wire(blobs)).collect::<Vec<_>>(),"query":self.query,"weight":self.weight})
    }
}
/// The request JSON of one item's inputs, its media appended to `blobs`.
fn wire_inputs(inputs:&[Input],blobs:&mut Vec<Blob>) -> Value {Value::Array(inputs.iter().map(|i|i.wire(blobs)).collect())}
/// The JSON of inputs whose media are files (`to_files`), as the worker reads them; lab fixtures write it.
pub fn files_json(inputs:&[Input]) -> Result<Value> {
    let mut blobs=vec![];
    let value=wire_inputs(inputs,&mut blobs);
    ensure!(blobs.is_empty(),"inputs hold media in memory; write them with to_files first");
    Ok(value)
}
/// How an item's media travels: `memory`, `files`, or `none` (text only).
pub fn media_path(inputs:&[Input]) -> &'static str {
    let parts=||inputs.iter().flat_map(|i|&i.parts);
    if parts().any(Part::in_file) {"files"} else if parts().any(Part::in_memory) {"memory"} else {"none"}
}
/// The file fallback: writes every in-memory part of `inputs` into `destination` (the caller owns it for the request)
/// and returns inputs naming the files. Same bytes, so the same vector. The app never uses it by default.
pub fn to_files(inputs:Vec<Input>,destination:&Path) -> Result<Vec<Input>> {
    crate::private_dir(destination)?;
    let mut n=0;
    let mut next=|suffix:&str| {n+=1;destination.join(format!("part-{n}.{suffix}"))};
    inputs.into_iter().map(|mut input| -> Result<Input> {
        for part in &mut input.parts {
            *part=match std::mem::replace(part,Part::Text{text:String::new()}) {
                Part::Pcm{samples}=>{let path=next("f32");std::fs::write(&path,audio::pcm_bytes(&samples))?;Part::Audio{path}},
                Part::Pixels{width,height,rgb}=>{let path=next("rgb");std::fs::write(&path,rgb.as_slice())?;Part::PixelsFile{path,width,height}},
                Part::Encoded{bytes}=>{let path=next("img");std::fs::write(&path,bytes.as_slice())?;Part::Image{path}},
                other=>other,
            };
        }
        Ok(input)
    }).collect()
}

/// The model inputs of one chunk with its media in memory (what the embedder sends): frames resized to the model
/// size, audio as mono 16 kHz samples, stored screenshots as their encoded bytes. Nothing is written to disk.
/// Audio clips preserve every disjoint captured interval, never fill missing callbacks.
pub fn prepare_chunk_memory(root:&Path,c:&Chunk) -> Result<Vec<Input>> {
    prepare_chunk_while(root,c,&mut crate::video::Frames::default(),&mut ||true)
}
/// The file fallback of `prepare_chunk_memory` (lab tools, tests): the same inputs, their media written into
/// `destination`, which the caller owns for exactly the lifetime of the helper request/benchmark.
pub fn prepare_chunk(root:&Path,c:&Chunk,destination:&Path) -> Result<Vec<Input>> {
    to_files(prepare_chunk_memory(root,c)?,destination)
}
/// `frames` is shared by the chunks of one job: their screen frames decode forward through each epoch once.
fn prepare_chunk_while(root:&Path,c:&Chunk,frames:&mut crate::video::Frames,more:&mut dyn FnMut()->bool) -> Result<Vec<Input>> {
    ensure!(more(),"embedding media preparation cancelled");
    let db=store::open(root)?;
    let mut input=Input {parts:vec![],query:false,weight:1.};
    if !c.text.is_empty() {input.parts.push(Part::Text{text:c.text.clone()});}
    if c.role=="command" {
        // Candidate/merged/abandoned records can have no transcript. Embed their
        // actual structured command evidence, not an invented spoken quote.
        let fields=json!({"phase":c.details["phase"],"phrase":c.details["candidate"]["phrase_guess"],"approved":c.details["approved"],"intent":c.details["intent"],"selection":c.details["selection"]});
        input.parts.push(Part::Text{text:format!("\n{fields}")});
    }
    let _reader=crate::compact::reader_lock(root)?;
    let mut images=BTreeSet::new();
    let mut video_frames=BTreeSet::new();
    let mut spans:BTreeMap<String,Vec<(u64,u64)>>=BTreeMap::new();
    match c.kind.as_str() {
        "text"=>{},
        "speech_audio"|"other_audio"=> {
            let ranges=if c.kind=="other_audio" {timeline::sound_ranges(&db,c)?}else{vec![(c.start_ns,c.end_ns)]};
            spans.insert(c.source.clone(),ranges);
        },
        "screen"=> {
            for l in &c.links {
                if l.relation=="image" {images.insert(l.target.clone());}
                if l.relation=="video_frame" {video_frames.insert(l.target.clone());}
            }
            ensure!(!images.is_empty() || !video_frames.is_empty(),"screen state has no representative frame");
            if let Some(title)=c.details["window_title"].as_str().filter(|s|!s.is_empty()) {
                input.parts.push(Part::Text{text:format!("\n{title}")});
            }
        },
        "moment"=> {
            // Members include overlapping utterance/turn projections. Union per source so
            // overlap isn't counted twice. Clip each member in its own host/wall geometry.
            for l in c.links.iter().filter(|l|l.relation=="member") {
                ensure!(more(),"embedding media preparation cancelled");
                // A member retracted since the moment was loaded: the same transaction
                // rewrote the moment, whose new content is selected again.
                let Some(mut child)=timeline::find(&db,&l.target)? else {continue;};
                // The model-free projection links text members to the window. Their
                // paired speech chunk owns the waveform of that same capture span.
                if child.kind=="text" && matches!(child.role.as_str(),"utterance"|"turn") {
                    let paired:Option<String>=db.query_row("SELECT c.id FROM main.timeline_chunks c JOIN main.chunk_links l ON l.chunk_id=c.id WHERE l.relation='text_chunk' AND l.target=?1 AND c.kind='speech_audio'",[&child.id],|r|r.get(0)).optional()?;
                    if let Some(id)=paired {child=timeline::load(&db,&id)?;}
                }
                if child.kind=="screen" {
                    for l in &child.links {
                        if l.relation=="image" {images.insert(l.target.clone());}
                        if l.relation=="video_frame" {video_frames.insert(l.target.clone());}
                    }
                    ensure!(child.links.iter().any(|l|matches!(l.relation.as_str(),"image"|"video_frame")),"screen member has no representative frame");
                }
                if matches!(child.kind.as_str(),"speech_audio"|"other_audio") {
                    let a=c.start_wall_ns.max(child.start_wall_ns);
                    let b=c.end_wall_ns.min(child.end_wall_ns);
                    if b<=a {continue;}
                    let start=child.start_ns+a-child.start_wall_ns;
                    let end=child.start_ns+b-child.start_wall_ns;
                    let ranges=if child.kind=="other_audio" {timeline::sound_ranges(&db,&child)?}else{vec![(start,end)]};
                    for (x,y) in ranges {
                        if x.max(start)<y.min(end) {spans.entry(child.source.clone()).or_default().push((x.max(start),y.min(end)));}
                    }
                }
            }
            // The chunk's quote/context remain verbatim. No generated summaries.
            for context in c.details["context"].as_array().into_iter().flatten() {
                if let Some(title)=context["window_title"].as_str().filter(|s|!s.is_empty()) {
                    input.parts.push(Part::Text{text:format!("\n{title}")});
                }
            }
        },
        _=>anyhow::bail!("unsupported chunk modality {}",c.kind),
    }
    for id in &images {
        ensure!(more(),"embedding media preparation cancelled");
        let (_,bytes)=records::image_bytes(&db,root,id)?;
        // The worker's image decoder detects native PNG/JPEG/WebP bytes.
        input.parts.push(Part::Encoded{bytes:Arc::new(bytes)});
    }
    // Parts keep the references' order; frames decode in time order within each epoch (`video::Frames`), each
    // resized to the model size as soon as it is decoded (the full frame is never held longer).
    let mut wanted=vec![];
    for reference in &video_frames {
        let reference:Value=serde_json::from_str(reference).context("video frame reference")?;
        let segment=reference["segment"].as_i64().context("video segment reference")?;
        let host=reference["host_ns"].as_u64().context("video frame clock")?;
        wanted.push((segment,host,None));
    }
    let mut order:Vec<usize>=(0..wanted.len()).collect();
    order.sort_by_key(|&i|(wanted[i].0,wanted[i].1));
    for i in order {
        ensure!(more(),"embedding media preparation cancelled");
        let (segment,host)=(wanted[i].0,wanted[i].1);
        let image=frames.rgb(root,c.session,segment,host,more)?;
        wanted[i].2=Some(Part::frame(image.width() as usize,image.height() as usize,image.as_raw())?);
    }
    input.parts.extend(wanted.into_iter().filter_map(|(_,_,part)|part));
    let mut audio_index=0;
    if !spans.is_empty() {
        let name:String=db.query_row("SELECT name FROM main.sessions WHERE id=?1",[c.session],|r|r.get(0))?;
        let mut cache=audio::ObjectCache::default();
        let mut missing=None;
        for (source,ranges) in spans {
            let ranges=union_ranges(ranges);
            for (start,end) in ranges {
                let view=crate::View::session(&root.join(&name))?;
                view.capture_span_while(&source,start,end,more)?;
                let mut clip=c.clone();clip.source=source.clone();clip.kind="speech_audio".into();clip.start_ns=start;clip.end_ns=end;
                let refs=timeline::audio_refs_from_view(&view,&clip)?;
                // Capture flushes project one span per source from first to last
                // callback, bridging overflow holes; speech subtraction can leave a range
                // wholly inside such a hole. Embed the audio that exists.
                if refs.is_empty() {
                    missing.get_or_insert(NoCapturedAudio{chunk:c.id.clone(),source:source.clone(),start_ns:start,end_ns:end});
                    continue;
                }
                let mut at=0;
                let mut samples=vec![];
                let mut format=(16000,1);
                let mut segment=Value::Null;
                for reference in refs {
                    ensure!(more(),"embedding media preparation cancelled");
                    let host=reference["host_ns"].as_u64().context("audio reference clock")?;
                    let pcm=audio::read_block_cached(&view.db,reference["block_id"].as_i64().context("block id")?,&mut cache)?;
                    let frames=pcm.samples.len()/pcm.channels as usize;
                    let a=start.max(host).max(at);
                    let b=end.min(host+frames as u64*1_000_000_000/pcm.rate as u64);
                    if b<=a {continue;}
                    let first=((a-host) as u128*pcm.rate as u128/1_000_000_000) as usize;
                    let last=(((b-host) as u128*pcm.rate as u128/1_000_000_000) as usize).min(frames);
                    if first>=last {continue;}
                    // A gap/discontinuity ends this part. Do not concatenate across missing
                    // time, pad silence, or pretend the waveform is continuous.
                    if at!=0 && (host>at+1_000_000 || format!=(pcm.rate,pcm.channels) || segment!=reference["segment"] || reference["discontinuity"]==true) {
                        audio_parts(&mut input.parts,&mut samples,&mut audio_index,format)?;
                    }
                    format=(pcm.rate,pcm.channels);segment=reference["segment"].clone();
                    samples.extend_from_slice(&pcm.samples[first*pcm.channels as usize..last*pcm.channels as usize]);at=b;
                    // A legacy rolled final may span many minutes. Bound host PCM
                    // before resampling; the worker packs all parts into context windows.
                    if samples.len()>=pcm.rate as usize*pcm.channels as usize*120 {
                        audio_parts(&mut input.parts,&mut samples,&mut audio_index,format)?;
                    }
                }
                audio_parts(&mut input.parts,&mut samples,&mut audio_index,format)?;
            }
        }
        if audio_index==0 {if let Some(missing)=missing {return Err(missing.into());}}
        ensure!(audio_index>0,"audio input had no decodable interval");
    }
    ensure!(!input.parts.is_empty(),"chunk has no supported embedding content");
    Ok(vec![input])
}
fn union_ranges(mut ranges:Vec<(u64,u64)>) -> Vec<(u64,u64)> {
    ranges.sort_unstable();let mut out:Vec<(u64,u64)>=vec![];
    for (a,b) in ranges {if a>=b {continue;}if let Some(last)=out.last_mut().filter(|last|a<=last.1) {last.1=last.1.max(b);}else{out.push((a,b));}}
    out
}
fn audio_parts(parts:&mut Vec<Part>,samples:&mut Vec<f32>,i:&mut usize,format:(u32,u16)) -> Result<()> {
    if samples.is_empty() {return Ok(());}
    // A single callback/reference can itself exceed the reader's 120 s flush
    // threshold. Bound each part after resampling, preserving the tail.
    // Native/Python workers pack these parts into <=6000-token windows (25/s).
    let mono=audio::mono_16k(samples,format.0,format.1)?;
    for chunk in mono.chunks(16000*120) {
        parts.push(Part::Pcm{samples:Arc::new(chunk.to_vec())});*i+=1;
    }
    samples.clear();Ok(())
}

/// Same-kind chunks per worker request. Idle benchmark, 4 Nov (measured, M5 Max on AC, per
/// item one at a time → batched): text 5.3 → 2.5 ms and screens 73 → 49 ms gain, but speech
/// 35 → 120 ms and other sounds 28 → 54 ms lose, so audio kinds go one per request.
pub const BATCH_TEXT: usize = 8;
pub const BATCH_OTHER_AUDIO: usize = 1;
pub const BATCH_SPEECH_AUDIO: usize = 1;
pub const BATCH_SCREEN: usize = 4;
pub const BATCH_MOMENT: usize = 1;
/// The worker accepts at most this many items per `op:"batch"` request at its default shape (`Shape::DEFAULT`).
pub const MAX_BATCH: usize = 8;
/// The power source is read at most this often while indexing.
const POWER_EVERY: Duration = Duration::from_secs(5);
/// Upper bound on one 50% duty pause between consecutive battery batches.
const MAX_DUTY_PAUSE: Duration = Duration::from_secs(2);
pub fn batch_size(kind:&str) -> usize {
    match kind {
        "text"=>BATCH_TEXT, "other_audio"=>BATCH_OTHER_AUDIO, "speech_audio"=>BATCH_SPEECH_AUDIO,
        "screen"=>BATCH_SCREEN, "moment"=>BATCH_MOMENT, _=>1,
    }.clamp(1,MAX_BATCH)
}
/// With no indexing work for this long, the resident worker frees its MLX scratch once.
pub const IDLE_TRIM: Duration = Duration::from_secs(120);
/// Consecutive crashes of one worker build before it runs as plain MLX for good.
const SAFE_AFTER_CRASHES: u32 = 2;
const CRASH_FILE: &str = "rust-worker-crashes.json";
const INDEX_LOG_EVERY: Duration = Duration::from_secs(60);

/// Darwin background state (CPU, I/O and GPU throttled) for the worker while it indexes.
/// A failure is logged once; the worker then just runs at normal priority.
pub fn set_background(pid:i32,on:bool) -> bool {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if pid<=0 {return false;}
    #[cfg(target_os="macos")]
    {
        // SAFETY: plain syscall on a pid; no memory is passed.
        let r=unsafe {libc::setpriority(libc::PRIO_DARWIN_PROCESS,pid as libc::id_t,if on {libc::PRIO_DARWIN_BG} else {0})};
        if r==0 {return true;}
        if !WARNED.swap(true,Ordering::Relaxed) {
            eprintln!("embedding worker priority unchanged (background={on}): {}",std::io::Error::last_os_error());
        }
    }
    #[cfg(not(target_os="macos"))]
    let _=(on,&WARNED);
    false
}

thread_local! {static FOREGROUND: std::cell::Cell<bool> = const {std::cell::Cell::new(false)};}
/// While held, index requests made on this thread run the worker at normal priority, not in the Darwin background
/// state (`set_background`): for a job Toby asked to run fast by day, the v2 backfill (8 Dec: with the worker resident
/// and throttled, audio ran at 4 chunks a second while the embedding thread waited 54% of its time on the worker).
/// Every other caller keeps the background state.
/// Not `Send`: dropped on another thread it would reset that thread's flag.
pub struct Foreground(bool,std::marker::PhantomData<*const ()>);
impl Foreground {
    pub fn enter() -> Foreground {Foreground(FOREGROUND.with(|c| c.replace(true)),std::marker::PhantomData)}
}
impl Drop for Foreground {fn drop(&mut self) {FOREGROUND.with(|c| c.set(self.0));}}
/// The worker's state for one request: background only when asked, the worker is warm, no query waits and the calling
/// thread holds no `Foreground`.
fn worker_background(requested:bool,fresh:bool,waiters:usize) -> bool {
    requested && !fresh && waiters==0 && !FOREGROUND.with(|c| c.get())
}

#[derive(Debug)]
enum Fault { Closed, Protocol(String) }
struct Process {
    child:Child,
    /// Framed requests for the writer thread, which owns the worker's stdin: a request carrying megabytes of media
    /// never blocks the caller (a worker still loading reads nothing; the caller must still be able to cancel).
    requests:mpsc::Sender<Vec<u8>>,
    replies:mpsc::Receiver<Result<Value,Fault>>,
    /// The worker's refusal to load for memory, as its stderr worded it (`stderr_lines`).
    refused:Arc<std::sync::Mutex<Option<String>>>,
    stderr:Option<std::thread::JoinHandle<()>>,
}
/// The worker's stderr, passed on line by line to Heimdall's own (it used to be inherited), noting a refusal to
/// load for memory: a helper built before exit code 75 says so only there.
fn stderr_lines(stderr:std::process::ChildStderr,refused:Arc<std::sync::Mutex<Option<String>>>) {
    for line in BufReader::new(stderr).lines() {
        let Ok(line)=line else {break};
        if line.contains("embedding admission needs") {*refused.lock().unwrap()=Some(line.trim().to_owned());}
        eprintln!("{line}");
    }
}
impl Drop for Process {fn drop(&mut self) {let _=self.child.kill();let _=self.child.wait();}}
/// How a request ended, which decides whether the process survives.
enum Failure {
    /// The worker answered with an error; it is healthy and stays resident.
    Keep(anyhow::Error),
    /// Cancelled, timed out or spoke nonsense: kill it, but it did not crash.
    Drop(anyhow::Error),
    /// Cancelled while the worker was still starting: it keeps starting, its reply is discarded.
    Abandon(anyhow::Error),
    /// Exited or closed stdout with a request pending.
    Crash(anyhow::Error),
}
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
struct Crashes { binary:String, crashes:u32, safe:bool }
fn binary_identity(path:&Path) -> String {
    std::fs::metadata(path).map(|m| {
        let mtime=m.modified().ok().and_then(|t|t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0,|d|d.as_nanos());
        format!("{}:{mtime}",m.len())
    }).unwrap_or_default()
}
#[derive(Default)]
struct IndexStats {
    since:Option<Instant>, items:usize, failed:usize, kinds:BTreeMap<String,usize>, busy:Duration,
    requests:usize, worker_seconds:f64, tokens:u64, windows:u64,
}
impl IndexStats {
    /// The worker's own accounting for one request; absent fields count as zero.
    fn worker(&mut self,stats:&Value) {
        self.requests+=1;self.worker_seconds+=stats["seconds"].as_f64().unwrap_or(0.);
        self.tokens+=stats["tokens"].as_u64().unwrap_or(0);self.windows+=stats["windows"].as_u64().unwrap_or(0);
    }
    fn line(&self) -> String {
        let wall=self.since.map_or(0.,|s|s.elapsed().as_secs_f64());
        let kinds=self.kinds.iter().map(|(k,n)|format!("{k} {n}")).collect::<Vec<_>>().join(", ");
        let busy=self.busy.as_secs_f64();
        format!("embedding index: {} items in {wall:.0}s ({kinds}; {} failed), {:.2} items/s while busy, {:.0} ms/item mean; worker {} requests, {:.1}s, {} tokens, {} windows",
            self.items,self.failed,self.items as f64/busy.max(1e-9),busy*1000./self.items.max(1) as f64,self.requests,self.worker_seconds,self.tokens,self.windows)
    }
}
pub struct MlxEmbedder {
    directory:PathBuf,
    state:Option<PathBuf>,
    process:Option<Process>,
    sequence:u64,
    pid:Arc<AtomicI32>,
    crashes:Crashes,
    /// A request ran since the last trim; `last_used` is when the last one finished.
    dirty:bool,
    last_used:Instant,
    stats:IndexStats,
    /// Search queries waiting for the provider (shared with `Service`).
    waiters:Arc<AtomicUsize>,
    /// The worker has not answered yet since it started.
    fresh:bool,
    /// When the running worker was spawned (start-up allowance).
    spawned:Instant,
    /// Requests cancelled while the worker was starting, oldest first, with their own timeout.
    /// The worker still answers them in order; those replies are discarded.
    abandoned:VecDeque<(u64,Duration)>,
    /// The last request ended with the worker exiting.
    last_crash:bool,
    /// Off while single items are retried after a crashed batch: one poison input must not
    /// count twice toward safe mode.
    count_crashes:bool,
    /// The running worker's batch shape (`embedding_power`); a worker starts at `Shape::DEFAULT`.
    shape:Shape,
    /// The power source, read at most every `POWER_EVERY`; swapped for a fake in tests.
    power:fn()->PowerMode,
    power_read:Option<(Instant,PowerMode)>,
    /// Shapes for (live-battery, bulk/speed-AC); `embedding_power::{EFFICIENCY, SPEED}` outside tests.
    /// Live-AC derives from `shapes.0` with `half_duty: false` so ANE is default for all live work on battery and AC.
    shapes:(Shape,Shape),
    /// Current workload (`Live` = ANE default on battery & AC; `Bulk` = GPU fast mode for backfills/re-indexes).
    workload:Workload,
    /// The running worker refused `op:"mode"` (a build before 12 Dec): it keeps its default shape until it restarts.
    shape_refused:bool,
    /// The running worker answered `op:"mode"` with `backend:"gpu"` when asked for `ane` (no ANE assets built yet):
    /// stop re-requesting ANE until worker restart, while still allowing GPU mode switches (bulk / live).
    ane_unavailable:bool,
    /// False after a mode request that did not complete (cancelled while the worker started, timed out): the worker
    /// may or may not have applied it, so the next batch asks again; `shape` then stays the default for splitting,
    /// which every shape accepts.
    shape_known:bool,
    /// Earliest instant the next background GPU request may start in half-duty (battery GPU fallback) mode; never holds
    /// the lock after a lone batch, and breaks immediately if cancelled or a search query arrives.
    next_batch_at:Option<Instant>,
}
impl MlxEmbedder {
    /// Cheap and lazy: model loading happens only on the first admitted job/query.
    pub fn new(model_root:&Path) -> Self {Self::with_state(model_root,None)}
    /// `state` is the worker's private persistent directory (self-test verdicts, crash count).
    pub fn with_state(model_root:&Path,state:Option<PathBuf>) -> Self {
        Self {directory:model_root.join("embeddinggemma2"),state,process:None,sequence:0,pid:Arc::new(AtomicI32::new(0)),
            crashes:Crashes::default(),dirty:false,last_used:Instant::now(),stats:IndexStats::default(),
            waiters:Arc::new(AtomicUsize::new(0)),fresh:false,spawned:Instant::now(),abandoned:VecDeque::new(),
            last_crash:false,count_crashes:true,shape:Shape::DEFAULT,power:power::power_mode,power_read:None,
            shapes:(power::EFFICIENCY,power::SPEED),workload:Workload::Live,
            shape_refused:false,ane_unavailable:false,shape_known:true,next_batch_at:None}
    }
    /// Read the power source with `power` instead of IOKit and use these shapes (tests).
    pub fn with_power(mut self,power:fn()->PowerMode,efficiency:Shape,speed:Shape) -> Self {
        self.power=power;self.shapes=(efficiency,speed);self.power_read=None;self.next_batch_at=None;self
    }
    /// Enter or leave bulk mode (backfills, full re-indexes, Library night jobs): uses GPU fast mode while true,
    /// returns to live ANE default when false.
    pub fn set_bulk(&mut self,bulk:bool) {
        self.power_read=None;
        self.workload=if bulk {Workload::Bulk} else {Workload::Live};
    }
    /// Current workload (`Live` vs `Bulk`).
    pub fn workload(&self) -> Workload {self.workload}
    /// The power mode last read, if any (status and logs).
    pub fn power_mode(&self) -> Option<PowerMode> {self.power_read.map(|(_,m)|m)}
    /// The running worker's batch shape.
    pub fn shape(&self) -> Shape {self.shape}
    pub fn active_shape(&mut self) -> Shape {
        self.mode().select(self.workload,self.shapes.0,self.shapes.1)
    }
    pub fn ac_power(&self) -> bool { (self.power)()==PowerMode::Speed }
    fn mode(&mut self) -> PowerMode {
        match self.power_read {
            Some((at,mode)) if self.workload==Workload::Live && at.elapsed()<POWER_EVERY => mode,
            _ => {let mode=(self.power)();self.power_read=Some((Instant::now(),mode));mode},
        }
    }
    /// Give the worker the active shape before a batch. Sent only when the worker-side fields differ from the worker's
    /// current ones. If a worker has no ANE assets and answers `gpu`, we keep that GPU shape (50% duty on battery,
    /// unpaced on AC) without treating it as a protocol refusal.
    fn apply_shape(&mut self,more:&mut (impl FnMut()->bool + ?Sized)) -> Result<()> {
        let mode=self.mode();
        let bulk=self.workload==Workload::Bulk;
        let raw_want=mode.select(self.workload,self.shapes.0,self.shapes.1);
        let want=if raw_want.backend==Backend::Ane && self.ane_unavailable {
            Shape {backend:Backend::Gpu,..raw_want}
        } else {raw_want};
        if !want.half_duty {self.next_batch_at=None;}
        if (want.worker_matches(&self.shape) && self.shape_known) || self.shape_refused {
            self.shape.half_duty=want.half_duty;
            return Ok(());
        }
        let mode_label=if bulk {"bulk"} else {mode.label()};
        // A worker started on AC can reach its first conversion and parity pass much later.
        // Fresh workers already receive the startup allowance in exchange_media.
        let timeout=if want.backend==Backend::Ane && !self.fresh {STARTUP} else {Duration::from_secs(10)};
        match self.exchange(want.request(),timeout,true,more) {
            Ok(reply) if Shape::from_reply(&reply).is_some_and(|got|got.worker_matches(&want)) => {
                self.shape_known=true;
                eprintln!("embedding worker: {mode_label} mode ({}, {} rows, {} tokens, {} images, {} MB cache{}{})",
                    want.backend.as_str(),want.rows,want.tokens,want.vision_rows,want.cache_mb,
                    if want.pipelined {", pipelined"} else {""},if want.paces_gpu() {", 50% duty"} else {""});
                self.shape=want;
            },
            Ok(reply) if want.backend==Backend::Ane
                && Shape::from_reply(&reply).is_some_and(|got|got.backend==Backend::Gpu && got.gpu_fields_match(&want)) => {
                self.shape_known=true;
                self.ane_unavailable=true;
                let mut got=Shape::from_reply(&reply).unwrap();
                got.half_duty=want.half_duty;
                eprintln!("embedding worker: {mode_label} mode (ane unavailable, gpu fallback: {} rows, {} MB cache{})",
                    got.rows,got.cache_mb,if got.paces_gpu() {", 50% duty"} else {""});
                self.shape=got;
            },
            Ok(reply) => {
                self.shape_known=true;
                eprintln!("embedding worker kept its default shape: it answered the {mode_label} mode with {}",reply.get("error").unwrap_or(&reply["throughput"]));
                self.shape_refused=true;
                if let Some(mut shape)=Shape::from_reply(&reply) {shape.half_duty=want.half_duty;self.shape=shape;}
                else {self.shape.half_duty=want.half_duty;}
            },
            // A startup memory refusal applies to the whole request. Do not spawn another
            // worker for the batch or its individual rows until the next pass.
            Err(e) if memory_paused(&format!("{e:#}")) => return Err(e),
            Err(e) => {
                eprintln!("embedding worker mode change failed: {e:#}");
                // The worker itself refused (an older build): stop asking until it restarts. A cancel or timeout asks
                // again next batch.
                if self.process.is_some() && format!("{e:#}").contains("unsupported op") {
                    self.shape_refused=true;self.shape.half_duty=want.half_duty;
                } else {
                    self.shape=Shape{half_duty:want.half_duty,..Shape::DEFAULT};self.shape_known=false;
                }
            },
        }
        Ok(())
    }
    /// The running worker's pid, 0 when none. Shared so a waiting query can lift
    /// the worker out of background state while an index request is in flight.
    pub fn pid_handle(&self) -> Arc<AtomicI32> {self.pid.clone()}
    pub fn pid(&self) -> Option<u32> {self.process.as_ref().map(|p|p.child.id())}
    pub fn running(&self) -> bool {self.process.is_some()}
    pub fn safe_mode(&self) -> bool {self.crashes.safe}
    fn worker(&self) -> PathBuf {self.directory.join("native/heimdall-embedding-worker")}
    fn load_crashes(&mut self,binary:String) {
        if self.crashes.binary==binary {return;}
        let saved=self.state.as_ref().and_then(|s|std::fs::read(s.join(CRASH_FILE)).ok())
            .and_then(|b|serde_json::from_slice::<Crashes>(&b).ok()).filter(|c|c.binary==binary);
        // A new build starts with a clean record; its predecessor's crashes say nothing about it.
        self.crashes=saved.unwrap_or(Crashes{binary,..Default::default()});
    }
    fn save_crashes(&self) {
        let Some(state)=&self.state else {return;};
        let result=(|| -> Result<()> {
            crate::private_dir(state)?;
            let temp=state.join(format!("{CRASH_FILE}.tmp"));
            std::fs::write(&temp,serde_json::to_vec(&self.crashes)?)?;
            std::fs::rename(temp,state.join(CRASH_FILE))?;Ok(())
        })();
        if let Err(e)=result {eprintln!("embedding worker crash record not saved: {e:#}");}
    }
    fn crashed(&mut self) {
        self.crashes.crashes+=1;
        if self.crashes.crashes>=SAFE_AFTER_CRASHES && !self.crashes.safe {
            self.crashes.safe=true;
            eprintln!("EmbeddingGemma 2 worker crashed {} times in a row; it now runs in safe mode (plain MLX) until it is rebuilt",self.crashes.crashes);
        }
        self.save_crashes();
    }
    fn succeeded(&mut self) {
        if self.crashes.crashes>0 {self.crashes.crashes=0;self.save_crashes();}
    }
    fn stop(&mut self) {
        self.pid.store(0,Ordering::SeqCst);self.process.take();self.abandoned.clear();
        // The next worker starts at its default shape.
        self.shape=Shape::DEFAULT;self.shape_known=true;self.shape_refused=false;self.ane_unavailable=false;self.next_batch_at=None;
    }
    /// Without blocking, discard the replies to abandoned requests that have arrived.
    fn settle(&mut self) {
        let Some(p)=self.process.as_mut() else {return;};
        while let Some(&(id,_))=self.abandoned.front() {
            match p.replies.try_recv() {
                Err(mpsc::TryRecvError::Empty)=> {
                    // A start nobody waits on any more still has its bound: overdue means hung.
                    let budget=STARTUP+self.abandoned.iter().map(|a|a.1).sum::<Duration>();
                    if self.spawned.elapsed()>=budget {eprintln!("embedding worker start overdue; stopping it");self.stop();}
                    return;
                },
                Ok(Ok(reply)) if reply["id"].as_u64()==Some(id)=>{self.abandoned.pop_front();self.fresh=false;},
                Ok(Err(Fault::Closed))|Err(mpsc::TryRecvError::Disconnected)=>{
                    let signal=self.died_by_signal();
                    self.stop();
                    if signal {self.crashed();}
                    return;
                },
                _=>{self.stop();return;},
            }
        }
    }
    /// A closed pipe is a crash only when the worker died from a signal (Metal abort, trap,
    /// segfault). An orderly exit, such as the start-up memory refusal, is not.
    fn died_by_signal(&mut self) -> bool {
        use std::os::unix::process::ExitStatusExt;
        self.exit_status().is_some_and(|s|s.signal().is_some())
    }
    /// After the worker exited: its refusal to load for memory, if it gave one (exit 75, or the words on stderr from a
    /// helper built before 75). Waits up to half a second for the stderr reader to reach the end.
    fn refusal(&mut self,status:Option<std::process::ExitStatus>) -> Option<String> {
        let p=self.process.as_mut()?;
        let started=Instant::now();
        while p.stderr.as_ref().is_some_and(|t|!t.is_finished()) && started.elapsed()<Duration::from_millis(500) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let line=p.refused.lock().unwrap().clone();
        match (line,status.and_then(|s|s.code())) {
            (Some(line),_)=>Some(format!("{line} (memory search paused for low memory)")),
            (None,Some(LOW_MEMORY_EXIT))=>Some(low_memory_refusal()),
            _=>None,
        }
    }
    /// The closed worker's exit status, waiting up to a second for it.
    fn exit_status(&mut self) -> Option<std::process::ExitStatus> {
        let p=self.process.as_mut()?;
        for _ in 0..100 {
            match p.child.try_wait() {
                Ok(Some(status))=>return Some(status),
                Ok(None)=>std::thread::sleep(Duration::from_millis(10)),
                Err(_)=>return None,
            }
        }
        None
    }
    fn start(&mut self) -> Result<()> {
        if self.process.is_some() {return Ok(());}
        let worker=self.worker();
        ensure!(worker.is_file() && self.directory.join("native/mlx.metallib").is_file() && self.directory.join("weights/model.safetensors").is_file(),"EmbeddingGemma 2 runtime assets unavailable at {}",self.directory.display());
        self.load_crashes(binary_identity(&worker));
        let mut command=Command::new(worker);
        command.arg(self.directory.join("weights")).env_remove("HEIMDALL_EMBED_STATE").env_remove("HEIMDALL_EMBED_SAFE")
            // Lab switches never reach a serving helper: no part switches, no mixed precision (serving stays BF16).
            .env_remove("HEIMDALL_EMBED_LAB").env_remove("HEIMDALL_EMBED_QUANT")
            // Nor lab batch shapes or cache cap: the worker starts at `Shape::DEFAULT`, as this host assumes.
            .env_remove("HEIMDALL_EMBED_ROWS").env_remove("HEIMDALL_EMBED_TOKENS").env_remove("HEIMDALL_EMBED_VISION_ROWS")
            .env_remove("HEIMDALL_EMBED_PIPELINE").env_remove("HEIMDALL_EMBED_CACHE_MB")
            .env_remove("HEIMDALL_EMBED_BACKEND").env_remove("HEIMDALL_EMBED_ANE_DIR");
        if let Some(state)=&self.state {
            match crate::private_dir(state) {
                Ok(())=>{command.env("HEIMDALL_EMBED_STATE",state);},
                Err(e)=>eprintln!("embedding worker state directory unavailable: {e:#}"),
            }
        }
        if self.crashes.safe {command.env("HEIMDALL_EMBED_SAFE","1");}
        let mut child=command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("start offline embedding worker")?;
        let mut stdin=child.stdin.take().context("worker stdin")?;
        let (requests,pending)=mpsc::channel::<Vec<u8>>();
        // Ends when the process is dropped (the channel closes) or the pipe breaks (the worker exited; the reply
        // reader then sees its stdout close).
        std::thread::Builder::new().name("embedding-requests".into()).spawn(move|| {
            for bytes in pending {
                if stdin.write_all(&bytes).and_then(|_|stdin.flush()).is_err() {break;}
            }
        })?;
        let stdout=child.stdout.take().context("worker stdout")?;
        let refused=Arc::new(std::sync::Mutex::new(None));
        let stderr=child.stderr.take().context("worker stderr")?;
        let seen=refused.clone();
        let stderr=Some(std::thread::Builder::new().name("embedding-stderr".into()).spawn(move||stderr_lines(stderr,seen))?);
        let (tx,replies)=mpsc::sync_channel(1);
        std::thread::Builder::new().name("embedding-replies".into()).spawn(move|| {
            let mut reader=BufReader::new(stdout);
            loop {
                let mut line=String::new();
                // A batch of eight 768d JSON vectors is ~130 KiB. Bound even a corrupt/noisy worker.
                let result=match reader.by_ref().take(4*1024*1024).read_line(&mut line) {
                    Err(_)|Ok(0)=>Err(Fault::Closed),
                    Ok(_) if !line.ends_with('\n')=>Err(Fault::Protocol("embedding worker reply truncated".into())),
                    Ok(_)=>serde_json::from_str(&line).map_err(|e|Fault::Protocol(format!("embedding worker reply: {e}"))),
                };
                let failed=result.is_err();if tx.send(result).is_err() || failed {break;}
            }
        })?;
        self.pid.store(child.id() as i32,Ordering::SeqCst);
        self.fresh=true;self.spawned=Instant::now();self.abandoned.clear();
        self.shape=Shape::DEFAULT;self.shape_known=true;self.shape_refused=false;
        self.process=Some(Process{child,requests,replies,refused,stderr});Ok(())
    }
    /// One request/reply. Only crashes, timeouts, protocol faults and cancellations of a started
    /// worker end the process; a reply carrying `error` leaves the worker resident. A cancel
    /// before the worker's first answer leaves it starting: killing it would throw its self-test
    /// and weight load away, and the next start would repeat them.
    fn exchange(&mut self,request:Value,timeout:Duration,background:bool,more:&mut (impl FnMut()->bool + ?Sized)) -> Result<Value> {
        self.exchange_media(request,&[],timeout,background,more)
    }
    /// `exchange` with media: `blobs` follow the header line on the worker's stdin (`embedding_media::frame`).
    fn exchange_media(&mut self,mut request:Value,blobs:&[Blob],timeout:Duration,background:bool,more:&mut (impl FnMut()->bool + ?Sized)) -> Result<Value> {
        ensure!(more(),"embedding cancelled");
        let op=request["op"].clone();
        request["id"]=json!(self.sequence+1);
        let bytes=media::frame(request,blobs)?;
        self.start()?;self.sequence+=1;
        let id=self.sequence;
        // A fresh worker first runs its self-test and loads weights: the rest of its start-up
        // allowance, normal priority. Abandoned requests ahead of this one are answered first.
        let fresh=self.fresh;
        let base=timeout;
        let ahead:Duration=self.abandoned.iter().map(|a|a.1).sum();
        let timeout=timeout+ahead+if fresh {STARTUP.saturating_sub(self.spawned.elapsed())} else {Duration::ZERO};
        let background=worker_background(background,fresh,self.waiters.load(Ordering::SeqCst));
        let result=(|| -> Result<Value,Failure> {
            let p=self.process.as_mut().ok_or_else(||Failure::Drop(anyhow::anyhow!("embedding worker")))?;
            set_background(p.child.id() as i32,background);
            // The writer thread is gone only when the pipe broke: the worker already exited.
            if p.requests.send(bytes).is_err() {return Err(Failure::Crash(anyhow::anyhow!("embedding worker disconnected")));}
            let start=Instant::now();
            let reply=loop {
                if !more() {
                    let error=anyhow::anyhow!("embedding cancelled");
                    // Still starting, and not yet overdue (a hung start is still ended).
                    let starting=self.fresh && self.spawned.elapsed()<STARTUP+TIMEOUT;
                    return Err(if starting {Failure::Abandon(error)} else {Failure::Drop(error)});
                }
                if start.elapsed()>=timeout {return Err(Failure::Drop(anyhow::anyhow!("embedding worker timed out")));}
                match p.replies.recv_timeout(Duration::from_millis(20)) {
                    // The answer to a request abandoned during start-up: the worker is up now.
                    Ok(Ok(r)) if self.abandoned.front().is_some_and(|a|r["id"].as_u64()==Some(a.0))=>{
                        self.abandoned.pop_front();self.fresh=false;
                    },
                    Ok(Ok(r))=>break r,
                    Ok(Err(Fault::Protocol(e)))=>return Err(Failure::Drop(anyhow::anyhow!(e))),
                    Ok(Err(Fault::Closed))|Err(mpsc::RecvTimeoutError::Disconnected)=>
                        return Err(Failure::Crash(anyhow::anyhow!("embedding worker disconnected without a reply"))),
                    Err(mpsc::RecvTimeoutError::Timeout)=>{},
                }
            };
            if reply["id"].as_u64()!=Some(id) {return Err(Failure::Drop(anyhow::anyhow!("embedding response identity mismatch")));}
            if let Some(error)=reply["error"].as_str() {return Err(Failure::Keep(anyhow::anyhow!("EmbeddingGemma 2: {error}")));}
            Ok(reply)
        })();
        self.last_used=Instant::now();
        if op!="trim" {self.dirty=true;}
        self.last_crash=false;
        match result {
            // A mode reply runs no model work: it says nothing about crashes (safe mode must still engage).
            Ok(reply)=>{self.fresh=false;if op!="mode" {self.succeeded();}Ok(reply)},
            Err(Failure::Keep(e))=>{self.fresh=false;Err(e)},
            Err(Failure::Drop(e))=>{self.stop();Err(e)},
            Err(Failure::Abandon(e))=>{self.abandoned.push_back((id,base));Err(e)},
            Err(Failure::Crash(e))=>{
                use std::os::unix::process::ExitStatusExt;
                let status=self.exit_status();
                let signal=status.is_some_and(|s|s.signal().is_some());
                let refusal=if signal {None} else {self.refusal(status)};
                self.stop();
                // Too little free memory to load: no crash, and the caller hears why instead of "disconnected".
                if let Some(refusal)=refusal {return Err(anyhow::anyhow!(refusal));}
                self.last_crash=true;
                if signal && self.count_crashes {self.crashed();}
                Err(e)
            },
        }
    }
    fn identity(&mut self,reply:&Value) -> Result<()> {
        if reply["model_id"]==MODEL_ID && reply["model_version"]==MODEL_VERSION {return Ok(());}
        self.stop();anyhow::bail!("embedding worker model identity mismatch")
    }
    fn pace_background(&mut self,more:&mut (impl FnMut()->bool + ?Sized)) {
        if let Some(until)=self.next_batch_at.take() {
            while more() && self.waiters.load(Ordering::SeqCst)==0 {
                let Some(left)=until.checked_duration_since(Instant::now()) else {break;};
                std::thread::sleep(left.min(Duration::from_millis(10)));
            }
        }
    }
    fn record_gpu(&mut self,reply:&Value,started:Instant) {
        if self.shape.half_duty && (self.shape.backend==Backend::Gpu || reply["backend"]=="gpu") {
            self.next_batch_at=Some(Instant::now()+started.elapsed().min(MAX_DUTY_PAUSE));
        }
    }
    fn single(&mut self,inputs:&[Input],background:bool,more:&mut (impl FnMut()->bool + ?Sized)) -> Result<Embedded> {
        let mut blobs=vec![];
        let request=json!({"inputs":wire_inputs(inputs,&mut blobs),"dimensions":DIMENSIONS});
        if background {self.pace_background(more);}
        let started=Instant::now();
        let reply=self.exchange_media(request,&blobs,TIMEOUT,background,more)?;
        if background {self.record_gpu(&reply,started);}
        self.identity(&reply)?;
        if background {self.stats.worker(&reply["stats"]);}
        let vector=vector(&reply["vector"]);
        if vector.is_err() {self.stop();}
        Ok(Embedded{vector:vector?,runtime:runtime(&worker_runtime(&reply),1,media_path(inputs))})
    }
    pub fn inputs(&mut self,inputs:&[Input],more:&mut (impl FnMut()->bool + ?Sized)) -> Result<Vec<f32>> {
        self.set_bulk(false);
        self.apply_shape(more)?;
        self.single(inputs,false,more).map(|e|e.vector)
    }
    /// One `op:"batch"` request for several prepared chunks, one result per item in order.
    /// A per-item error (here or from the worker) fails only that item. If the whole request
    /// fails, every item is retried alone so one poison chunk cannot sink its neighbours.
    pub fn embed_inputs_many(&mut self,items:Vec<Result<Vec<Input>>>,more:&mut (impl FnMut()->bool + ?Sized)) -> Vec<Result<Vec<f32>>> {
        self.embed_items(items,more).into_iter().map(|r|r.map(|e|e.vector)).collect()
    }
    /// **The batch API (embedding v2).** Embeds `items` (each item = the inputs of one thing to embed, documents with
    /// `query: false`), one result per item in order, each with the runtime string for the v2 `runtime` column.
    ///
    /// - Up to the power mode's `rows` items (`embedding_power`; up to 128 in bulk) go to the worker in one call; more are split into consecutive calls. Same-kind
    ///   items batch best (one geometry through the vision tower, similar lengths through the trunk); mixed kinds are
    ///   allowed and grouped by the worker.
    /// - Media should be in memory: `Part::frame` for a screen frame (full-resolution RGB in, model-size RGB out),
    ///   `Part::Pcm` for mono 16 kHz audio, `Part::Text` for words. Nothing is written to disk.
    /// - An item's own failure (bad media, a worker-reported error) fails only that item; a failed call retries each
    ///   item alone. A memory pause fails every item with "embedding paused" (retry later, not an item fault).
    /// - Runs in the background state (`set_background`) unless a query waits; cancel with `more`.
    /// - Vectors are unit-norm, `DIMENSIONS` wide, under `MODEL_ID`/`MODEL_VERSION`.
    pub fn embed_batch(&mut self,items:Vec<Vec<Input>>,more:&mut (impl FnMut()->bool + ?Sized)) -> Vec<Result<Embedded>> {
        self.embed_items(items.into_iter().map(Ok).collect(),more)
    }
    fn embed_items(&mut self,items:Vec<Result<Vec<Input>>>,more:&mut (impl FnMut()->bool + ?Sized)) -> Vec<Result<Embedded>> {
        let mut out=Vec::with_capacity(items.len());
        let mut items=items.into_iter();
        while items.len()>0 {
            if items.as_slice().iter().take(self.shape.rows.max(1)).any(Result::is_ok) {
                if let Err(pause)=self.apply_shape(more) {
                    out.extend(items.map(|item|item.and_then(|_|Err(anyhow::anyhow!("{pause:#}")))));
                    break;
                }
            }
            // The worker may have restarted (default shape) after a failed group.
            let group:Vec<_>=items.by_ref().take(self.shape.rows.max(1)).collect();
            let results=self.embed_group(group,more);
            let pause=results.iter().filter_map(|r|r.as_ref().err()).map(|e|format!("{e:#}")).find(|e|memory_paused(e));
            out.extend(results);
            if let Some(pause)=pause {
                out.extend(items.map(|item|item.and_then(|_|Err(anyhow::anyhow!("{pause}")))));
                break;
            }
        }
        out
    }
    /// One worker call (at most the worker shape's `rows` items).
    fn embed_group(&mut self,items:Vec<Result<Vec<Input>>>,more:&mut (impl FnMut()->bool + ?Sized)) -> Vec<Result<Embedded>> {
        let (mut out,mut ready,mut inputs)=(Vec::with_capacity(items.len()),vec![],vec![]);
        for (n,item) in items.into_iter().enumerate() {
            match item {
                Ok(i)=>{ready.push(n);inputs.push(i);out.push(Err(anyhow::anyhow!("embedding not attempted")));},
                Err(e)=>out.push(Err(e)),
            }
        }
        let batch=if inputs.len()<2 {None} else {
            self.pace_background(more);
            let timeout=TIMEOUT+Duration::from_secs(15)*(inputs.len() as u32-1);
            let mut blobs=vec![];
            let wired:Vec<Value>=inputs.iter().map(|i|wire_inputs(i,&mut blobs)).collect();
            let started=Instant::now();
            let call=self.exchange_media(json!({"op":"batch","items":wired,"dimensions":DIMENSIONS}),&blobs,timeout,true,more);
            if let Ok(reply)=&call {self.record_gpu(reply,started);}
            Some(call
                .and_then(|reply| {
                    self.identity(&reply)?;
                    let vectors=reply["vectors"].as_array().filter(|v|v.len()==inputs.len());
                    let Some(vectors)=vectors else {self.stop();anyhow::bail!("embedding batch reply has the wrong number of vectors");};
                    self.stats.worker(&reply["stats"]);
                    let worker=worker_runtime(&reply);
                    Ok(vectors.iter().zip(&inputs).enumerate().map(|(i,(v,input))| {
                        if let Some(error)=reply["errors"][i].as_str() {anyhow::bail!("EmbeddingGemma 2: {error}");}
                        Ok(Embedded{vector:vector(v)?,runtime:runtime(&worker,inputs.len(),media_path(input))})
                    }).collect::<Vec<_>>())
                }))
        };
        match batch {
            Some(Ok(vectors))=>{for (&n,v) in ready.iter().zip(vectors) {out[n]=v;}},
            // Paused for memory: every item would be refused the same way. Retried next pass.
            Some(Err(error)) if memory_paused(&format!("{error:#}")) => {
                for &n in &ready {out[n]=Err(anyhow::anyhow!("{error:#}"));}
            },
            Some(Err(error))=> {
                if more() {eprintln!("embedding batch of {} failed ({error:#}); embedding each item alone",ready.len());}
                // After a crashed batch the culprit is one input: its single retry does not count again.
                self.count_crashes=!self.last_crash;
                let mut pause=None;
                for (&n,i) in ready.iter().zip(&inputs) {
                    if let Some(reason)=&pause {
                        out[n]=Err(anyhow::anyhow!("{reason}"));
                        continue;
                    }
                    out[n]=if !more() {Err(anyhow::anyhow!("embedding cancelled"))}
                        else if self.waiters.load(Ordering::SeqCst)>0 {Err(anyhow::Error::new(Deferred))}
                        else {self.single(i,true,more)};
                    pause=out[n].as_ref().err().map(|e|format!("{e:#}")).filter(|e|memory_paused(e));
                }
                self.count_crashes=true;
            },
            None=>for (&n,i) in ready.iter().zip(&inputs) {out[n]=self.single(i,true,more);},
        }
        out
    }
    pub fn query(&mut self,text:&str,more:&mut impl FnMut()->bool) -> Result<timeline::VectorSearch> {
        ensure!(!text.is_empty() && text.len()<=8192,"semantic query bound");
        let values=self.inputs(&[Input::text(text,true)],more)?;
        Ok(timeline::VectorSearch {model_id:MODEL_ID.into(),model_version:MODEL_VERSION.into(),values})
    }
    /// Ask a resident worker to free its MLX scratch once `idle` has passed since its last
    /// request. Sent once per stretch of use, never repeatedly. Weights stay loaded.
    pub fn trim_if_idle(&mut self,idle:Duration) -> bool {
        // A worker still answering requests abandoned during its start-up is not idle yet.
        self.settle();
        if self.process.is_none() || !self.abandoned.is_empty() || !self.dirty || self.last_used.elapsed()<idle {return false;}
        self.dirty=false;
        match self.exchange(json!({"op":"trim"}),Duration::from_secs(10),true,&mut ||true) {
            Ok(_)=>true,
            Err(e)=>{eprintln!("embedding worker trim failed: {e:#}");false},
        }
    }
    pub fn unload(&mut self) {self.stop();}
    fn account(&mut self,chunks:&[Chunk],results:&[Result<Vec<f32>>],started:Instant) {
        let s=&mut self.stats;
        s.since.get_or_insert(started);s.busy+=started.elapsed();
        for (c,r) in chunks.iter().zip(results) {
            if r.is_ok() {s.items+=1;*s.kinds.entry(c.kind.clone()).or_default()+=1;} else {s.failed+=1;}
        }
        if s.since.is_some_and(|t|t.elapsed()>=INDEX_LOG_EVERY) {
            eprintln!("{}",s.line());
            self.stats=IndexStats::default();
        }
    }
}
/// One vector and the runtime that made it (`runtime`).
#[derive(Debug, Clone, PartialEq)]
pub struct Embedded { pub vector:Vec<f32>, pub runtime:String }
/// The runtime a worker reported (a worker built before 8 Dec reports none: `WORKER_RUNTIME` then names the shipped
/// one, as the app and worker ship together, `assets.lock.json`).
fn worker_runtime(reply:&Value) -> String {reply["runtime"].as_str().unwrap_or(WORKER_RUNTIME).to_owned()}
fn vector(value:&Value) -> Result<Vec<f32>> {
    let vector:Vec<f32>=serde_json::from_value(value.clone()).context("embedding response vector")?;
    ensure!(vector.len()==DIMENSIONS,"embedding response geometry");
    timeline::cosine(&vector,&vector)?;Ok(vector)
}
impl Embedder for MlxEmbedder {
    fn model(&self) -> Model {model()}
    fn embed(&mut self,root:&Path,c:&Chunk) -> Result<Vec<f32>> {
        self.embed_while(root,c,&mut ||true)
    }
    fn embed_while(&mut self,root:&Path,c:&Chunk,more:&mut dyn FnMut()->bool)->Result<Vec<f32>> {
        let started=Instant::now();
        let result=(|| {
            let inputs=prepare_chunk_while(root,c,&mut crate::video::Frames::default(),more)?;
            self.apply_shape(more)?;
            self.single(&inputs,true,more).map(|e|e.vector)
        })();
        let results=vec![result];self.account(std::slice::from_ref(c),&results,started);
        results.into_iter().next().unwrap()
    }
    fn batch_size(&self,kind:&str) -> usize {batch_size(kind)}
    fn embed_many_while(&mut self,root:&Path,chunks:&[Chunk],more:&mut dyn FnMut()->bool) -> Vec<Result<Vec<f32>>> {
        let started=Instant::now();
        // Media stays in memory (no temporary files). A group runs newest first (`timeline::embed_selected`);
        // preparing it oldest first lets its screen frames share one forward decode.
        let mut frames=crate::video::Frames::default();
        let mut items:Vec<Result<Vec<Input>>>=chunks.iter().rev().map(|c|prepare_chunk_while(root,c,&mut frames,more)).collect();
        items.reverse();
        let results=self.embed_inputs_many(items,more);
        self.account(chunks,&results,started);
        results
    }
}
/// One provider shared by automatic indexing and explicit semantic queries; no duplicate
/// model residency. Queries can cancel while queued or while the helper is executing.
/// The third field is the worker pid, so a waiting query can end its background state.
pub struct Service(pub Mutex<MlxEmbedder>, Arc<AtomicUsize>, Arc<AtomicI32>);

/// A cancelled/failed query must release its priority just like a successful one.
struct QueryWaiter<'a>(&'a AtomicUsize);
impl<'a> QueryWaiter<'a> {
    fn new(waiters:&'a AtomicUsize)->Self {
        waiters.fetch_add(1,Ordering::SeqCst);
        Self(waiters)
    }
}
impl Drop for QueryWaiter<'_> {
    fn drop(&mut self) {self.0.fetch_sub(1,Ordering::SeqCst);}
}
impl Service {
    pub fn new(models:&Path)->Self {Self::with_state(models,None)}
    pub fn with_state(models:&Path,state:Option<PathBuf>)->Self {
        let provider=MlxEmbedder::with_state(models,state);let pid=provider.pid_handle();
        let waiters=provider.waiters.clone();
        Self(Mutex::new(provider),waiters,pid)
    }
    /// Automatic indexing yields to explicit queries, including ones that arrived
    /// while the previous group was in flight. Hold this guard for ONE group only.
    pub fn try_index(&self)->Result<Option<MutexGuard<'_,MlxEmbedder>>> {
        if self.1.load(Ordering::SeqCst)>0 {return Ok(None);}
        match self.0.try_lock() {
            Ok(p) if self.1.load(Ordering::SeqCst)==0=>Ok(Some(p)),
            Ok(_)=>Ok(None),
            Err(std::sync::TryLockError::WouldBlock)=>Ok(None),
            Err(e)=>anyhow::bail!("embedding service lock: {e}"),
        }
    }
    /// Whether an explicit query waits for the worker (an indexing loop holding the guard stops between batches).
    pub fn queries_waiting(&self)->bool {self.1.load(Ordering::SeqCst)>0}
    pub fn query(&self,text:&str,more:&mut impl FnMut()->bool)->Result<timeline::VectorSearch> {
        ensure!(more(),"embedding query cancelled");
        let _waiter=QueryWaiter::new(&self.1);
        // The index request in flight finishes at normal priority so this query waits less.
        let pid=self.2.load(Ordering::SeqCst);
        if pid>0 {set_background(pid,false);}
        loop {
            ensure!(more(),"embedding query cancelled");
            match self.0.try_lock() {
                Ok(mut p)=>return p.query(text,more),
                Err(std::sync::TryLockError::WouldBlock)=>std::thread::sleep(Duration::from_millis(20)),
                Err(e)=>anyhow::bail!("embedding service lock: {e}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// The host's words and the worker's floor stay the same number (Setup's row and the tool's notice quote it).
    #[test]
    fn the_admission_floor_matches_the_worker() {
        let swift=include_str!("../embedding/native/Sources/EmbeddingWorker/Worker.swift");
        assert!(swift.contains(&format!("static let admissionBytes: UInt64 = {ADMISSION_GIB} << 30")));
        assert!(swift.contains("? 75 : 1)") && LOW_MEMORY_EXIT==75);
        assert!(memory_paused(&low_memory_refusal()));
    }
    #[test]
    fn oversized_single_audio_block_splits_without_losing_samples_or_tail() -> Result<()> {
        let expected:Vec<f32>=(0..16000*245+37).map(|i|(i%997) as f32/997.).collect();
        let mut samples=expected.clone();let mut parts=vec![];let mut i=0;
        audio_parts(&mut parts,&mut samples,&mut i,(16000,1))?;
        assert!(samples.is_empty());assert_eq!(parts.len(),3);
        let mut got=vec![];
        for part in parts {
            let Part::Pcm{samples}=part else {panic!()};
            assert!(samples.len()<=16000*120);
            assert!(samples.len().div_ceil(640)+2<=6000);
            got.extend_from_slice(&samples);
        }
        assert_eq!(got,expected);Ok(())
    }
    /// The file fallback writes the very bytes the in-memory parts carry, in the forms the worker reads.
    #[test]
    fn the_file_fallback_holds_the_in_memory_bytes() -> Result<()> {
        let t=tempfile::tempdir()?;
        let samples=Arc::new(vec![0.5f32,-0.25,1e-7]);
        let rgb=Arc::new((0..48*96*3).map(|i|(i%251) as u8).collect::<Vec<u8>>());
        let png=Arc::new(b"\x89PNG not really".to_vec());
        let inputs=vec![Input{parts:vec![Part::Text{text:"t".into()},Part::Pcm{samples:samples.clone()},
            Part::Pixels{width:96,height:48,rgb:rgb.clone()},Part::Encoded{bytes:png.clone()}],query:false,weight:1.}];
        assert_eq!(media_path(&inputs),"memory");
        let files=to_files(inputs,&t.path().join("media"))?;
        assert_eq!(media_path(&files),"files");
        let mut blobs=vec![];
        let wire=wire_inputs(&files,&mut blobs);
        assert!(blobs.is_empty(),"the fallback carries no blobs");
        let parts=&wire[0]["parts"];
        assert_eq!((parts[1]["type"].as_str(),parts[2]["type"].as_str(),parts[3]["type"].as_str()),(Some("audio"),Some("image"),Some("image")));
        assert_eq!((parts[2]["width"].as_u64(),parts[2]["height"].as_u64()),(Some(96),Some(48)));
        let read=|k:usize|std::fs::read(parts[k]["path"].as_str().unwrap()).unwrap();
        assert_eq!(read(1),audio::pcm_bytes(&samples));
        assert_eq!(read(2),*rgb);
        assert_eq!(read(3),*png);
        Ok(())
    }
    /// The in-memory parts' header names blobs in order; the blobs hold the exact bytes.
    #[test]
    fn in_memory_parts_wire_as_numbered_blobs() {
        let inputs=vec![Input{parts:vec![Part::Pixels{width:48,height:48,rgb:Arc::new(vec![7;48*48*3])},Part::Text{text:"x".into()},
            Part::Pcm{samples:Arc::new(vec![1.0;10])}],query:false,weight:1.}];
        let mut blobs=vec![];
        let wire=wire_inputs(&inputs,&mut blobs);
        assert_eq!(wire[0]["parts"][0],json!({"type":"image","blob":0,"width":48,"height":48}));
        assert_eq!(wire[0]["parts"][2],json!({"type":"audio","blob":1}));
        assert_eq!(blobs.iter().map(Blob::len).collect::<Vec<_>>(),vec![48*48*3,40]);
    }
    /// `MODEL_VERSION` stays byte-identical to the stored index's (embedding SPEC §1) and equals the worker's; the
    /// runtime string, which changed with MLX 0.33, equals the worker's too.
    #[test]
    fn version_strings_match_the_worker_and_the_stored_index() {
        let swift=include_str!("../embedding/native/Sources/EmbeddingWorker/Worker.swift");
        assert!(swift.contains(&format!("let modelVersion = \"{MODEL_VERSION}\"\n")),"Worker.swift modelVersion differs");
        assert!(swift.contains(&format!("let runtimeVersion = \"{WORKER_RUNTIME}\"\n")),"Worker.swift runtimeVersion differs");
        // The value every stored `chunk_embeddings.model_version` row carries since 3 Nov.
        assert_eq!(MODEL_VERSION,"914f7f89142e33e77833254d9c9b90c3cef7303b:mlx-swift-c53d7d48:bf16:native-v2:input-v1");
        assert!(WORKER_RUNTIME.starts_with("mlx-swift-0.33.0:"));
        let package=include_str!("../embedding/native/Package.swift");
        assert!(package.contains("exact: \"0.33.0\""),"Package.swift pins MLX Swift 0.33.0");
        assert_eq!(runtime(WORKER_RUNTIME,8,"memory"),format!("{WORKER_RUNTIME}:batch8:media-memory"));
        // Both ends refuse the same media size, so a request one end accepts is never cut off by the other.
        assert_eq!(crate::embedding_media::MAX_BLOB_BYTES,256<<20);
        assert!(swift.contains("static let maxBlobBytes = 256 << 20\n"),"Worker.swift maxBlobBytes differs from MAX_BLOB_BYTES");
    }
    #[test]
    fn a_foreground_job_runs_the_worker_at_normal_priority() {
        assert!(worker_background(true,false,0));
        assert!(!worker_background(true,true,0) && !worker_background(true,false,1) && !worker_background(false,false,0));
        {
            let _fast=Foreground::enter();
            assert!(!worker_background(true,false,0),"a backfill Toby asked to run fast stays out of the background state");
            {let _again=Foreground::enter();}
            assert!(!worker_background(true,false,0),"a nested guard restores the outer one");
            let other=std::thread::spawn(|| worker_background(true,false,0)).join().unwrap();
            assert!(other,"another thread's requests keep the background state");
        }
        assert!(worker_background(true,false,0),"dropped: background again");
    }
    #[cfg(target_os="macos")]
    #[test]
    fn worker_background_state_is_set_and_cleared() {
        let mut child=Command::new("sleep").arg("5").spawn().unwrap();
        let pid=child.id() as i32;
        // getpriority(PRIO_DARWIN_PROCESS) reports 1 only for the caller itself (measured on
        // macOS 27: another pid always reads 0), so read the scheduler priority instead:
        // 31 normal, 4 in Darwin background state.
        let read=|| String::from_utf8(Command::new("ps").args(["-o","pri=","-p",&pid.to_string()]).output().unwrap().stdout).unwrap().trim().parse::<i32>().unwrap();
        let normal=read();
        assert!(set_background(pid,true));
        assert!(read()<normal,"background priority {} vs {normal}",read());
        assert!(set_background(pid,false));
        assert_eq!(read(),normal);
        let _=child.kill();let _=child.wait();
        assert!(!set_background(0,true));
    }
    #[test]
    fn batch_sizes_stay_within_the_worker_bound() {
        for kind in ["text","other_audio","speech_audio","screen","moment","unknown"] {
            assert!((1..=MAX_BATCH).contains(&batch_size(kind)));
        }
        assert_eq!(batch_size("moment"),1);
        // Batched audio was slower per item (4 Nov idle benchmark): one per request.
        assert_eq!(batch_size("speech_audio"),1);
        assert_eq!(batch_size("other_audio"),1);
        assert!(batch_size("text")>1 && batch_size("screen")>1);
    }
    /// The live buffer is off (4 Nov benchmark: no energy saved): live chunks embed whenever pending.
    #[test]
    fn live_buffer_is_off() {
        assert_eq!(LIVE_BUFFER,Duration::ZERO);
    }
    #[test]
    fn intervals_union_overlap_without_filling_gaps() {
        assert_eq!(union_ranges(vec![(4,7),(1,3),(2,4),(9,10)]),vec![(1,7),(9,10)]);
    }
    #[test]
    fn missing_assets_fail_without_network_or_archive_writes() {
        let t=tempfile::tempdir().unwrap();let mut p=MlxEmbedder::new(t.path());
        assert!(p.query("test",&mut ||true).unwrap_err().to_string().contains("unavailable"));
        assert!(std::fs::read_dir(t.path()).unwrap().next().is_none());
    }
    #[test]
    fn queued_query_wins_over_next_index_chunk_and_clears_priority_on_error() {
        let t=tempfile::tempdir().unwrap();
        let service=std::sync::Arc::new(Service::new(t.path()));
        // Model a chunk already in flight. The query may queue, never preempt it.
        let indexing=service.try_index().unwrap().unwrap();
        let (tx,rx)=mpsc::channel();
        let (release,continue_query)=mpsc::channel();
        let query_service=service.clone();
        let query=std::thread::spawn(move|| {
            let mut checks=0;
            query_service.query("test",&mut || {
                checks+=1;
                if checks==2 {
                    tx.send(()).unwrap();
                    continue_query.recv_timeout(Duration::from_secs(2)).unwrap();
                }
                true
            })
        });
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(service.1.load(Ordering::SeqCst),1);
        drop(indexing);
        assert!(service.try_index().unwrap().is_none());
        release.send(()).unwrap();
        assert!(query.join().unwrap().unwrap_err().to_string().contains("unavailable"));
        assert_eq!(service.1.load(Ordering::SeqCst),0);
        assert!(service.try_index().unwrap().is_some());
    }
    #[test]
    fn cancelled_waiter_does_not_starve_indexing() {
        let t=tempfile::tempdir().unwrap();let service=Service::new(t.path());
        let indexing=service.try_index().unwrap().unwrap();
        let mut checks=0;
        let error=service.query("test",&mut || {checks+=1;checks<2}).unwrap_err();
        assert!(error.to_string().contains("cancelled"));
        assert_eq!(service.1.load(Ordering::SeqCst),0);
        drop(indexing);
        assert!(service.try_index().unwrap().is_some());
        assert!(std::fs::read_dir(t.path()).unwrap().next().is_none());
    }
    #[test]
    fn overlapping_waiters_keep_priority_until_the_last_one_leaves() {
        let t=tempfile::tempdir().unwrap();let service=Service::new(t.path());
        let first=QueryWaiter::new(&service.1);let second=QueryWaiter::new(&service.1);
        drop(first);assert!(service.try_index().unwrap().is_none());
        drop(second);assert!(service.try_index().unwrap().is_some());
    }
}
