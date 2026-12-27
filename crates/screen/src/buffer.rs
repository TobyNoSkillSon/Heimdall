use anyhow::{ensure, Context, Result};
use heimdall_archive::{store, video, timeline::recording::{Context as ScreenContext, Detector, Observation}};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
pub type HostTimeNs = u64;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub id: u32,
    /// Desktop coordinates, including negative origins on secondary displays.
    pub x: f64,
    pub y: f64,
    pub width: u32,
    pub height: u32,
}
#[derive(Clone, Debug)]
pub struct Frame {
    pub display: DisplayInfo,
    pub host_time_ns: HostTimeNs,
    pub width: u32,
    pub height: u32,
    /// Packed RGB8. The history uses downscaled frames; one-shot frames stay outside it.
    pub rgb: Arc<[u8]>,
}
impl Frame {
    pub fn new(
        display: DisplayInfo,
        host_time_ns: u64,
        width: u32,
        height: u32,
        rgb: Vec<u8>,
    ) -> Result<Self> {
        ensure!(width > 0 && height > 0, "empty frame");
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(3));
        ensure!(expected == Some(rgb.len()), "invalid RGB length");
        Ok(Self {
            display,
            host_time_ns,
            width,
            height,
            rgb: rgb.into(),
        })
    }
}

#[derive(Clone, Debug)]
pub struct ScreenConfig {
    pub fps: u32,
    /// Half the display's native pixel dimensions; other choices use an absolute cap.
    pub half_native: bool,
    pub max_width: u32,
    pub max_height: u32,
}
impl Default for ScreenConfig {
    fn default() -> Self {
        Self {
            fps: 5,
            half_native: true,
            max_width: 16384,
            max_height: 16384,
        }
    }
}
impl ScreenConfig {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=30).contains(&self.fps) && self.max_width > 0 && self.max_height > 0,
            "invalid recording configuration"
        );
        Ok(())
    }
    pub fn size(&self, native_width: u32, native_height: u32) -> (u32, u32) {
        let scale = if self.half_native {
            0.5
        } else {
            (self.max_width as f64 / native_width as f64)
                .min(self.max_height as f64 / native_height as f64)
                .min(1.)
        };
        // The hardware encoder reports an even coded size (a requested
        // 1728x1117 was measured as 1728x1116). Ask SCK for that size too,
        // rather than silently cropping a row in the codec.
        let width = ((native_width as f64 * scale).round() as u32).max(2) & !1;
        let height = ((native_height as f64 * scale).round() as u32).max(2) & !1;
        (width, height)
    }
}
#[derive(Debug)]
pub struct FrameSet {
    pub trigger_ns: u64,
    pub frames: Vec<Frame>,
    pub missing_displays: Vec<u32>,
    pub errors: Vec<String>,
}
/// Operation counters for offline regression fixtures (relaxed atomics; zero I/O or lock overhead).
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BufferCounters {
    pub detector_clones: u64,
    pub idle_rotation_decodes: u64,
    pub idle_rotation_reencodes: u64,
    pub idle_rotation_carryovers: u64,
    pub idle_rotation_rgb_roundtrips: u64,
    pub gap_writes: u64,
}
impl BufferCounters {
    pub fn delta(self, before: Self) -> Self {
        Self {
            detector_clones: self.detector_clones.saturating_sub(before.detector_clones),
            idle_rotation_decodes: self.idle_rotation_decodes.saturating_sub(before.idle_rotation_decodes),
            idle_rotation_reencodes: self.idle_rotation_reencodes.saturating_sub(before.idle_rotation_reencodes),
            idle_rotation_carryovers: self.idle_rotation_carryovers.saturating_sub(before.idle_rotation_carryovers),
            idle_rotation_rgb_roundtrips: self.idle_rotation_rgb_roundtrips.saturating_sub(before.idle_rotation_rgb_roundtrips),
            gap_writes: self.gap_writes.saturating_sub(before.gap_writes),
        }
    }
}
mod buffer_metrics {
    use std::sync::atomic::{AtomicU64, Ordering};
    pub static DETECTOR_CLONES: AtomicU64 = AtomicU64::new(0);
    pub static IDLE_ROTATION_DECODES: AtomicU64 = AtomicU64::new(0);
    pub static IDLE_ROTATION_REENCODES: AtomicU64 = AtomicU64::new(0);
    pub static IDLE_ROTATION_CARRYOVERS: AtomicU64 = AtomicU64::new(0);
    pub static IDLE_ROTATION_RGB_ROUNDTRIPS: AtomicU64 = AtomicU64::new(0);
    pub static GAP_WRITES: AtomicU64 = AtomicU64::new(0);
    #[inline]
    pub fn bump(c: &AtomicU64) { c.fetch_add(1, Ordering::Relaxed); }
    #[inline]
    pub fn get(c: &AtomicU64) -> u64 { c.load(Ordering::Relaxed) }
}
#[doc(hidden)]
pub fn buffer_counters() -> BufferCounters {
    BufferCounters {
        detector_clones: buffer_metrics::get(&buffer_metrics::DETECTOR_CLONES),
        idle_rotation_decodes: buffer_metrics::get(&buffer_metrics::IDLE_ROTATION_DECODES),
        idle_rotation_reencodes: buffer_metrics::get(&buffer_metrics::IDLE_ROTATION_REENCODES),
        idle_rotation_carryovers: buffer_metrics::get(&buffer_metrics::IDLE_ROTATION_CARRYOVERS),
        idle_rotation_rgb_roundtrips: buffer_metrics::get(&buffer_metrics::IDLE_ROTATION_RGB_ROUNDTRIPS),
        gap_writes: buffer_metrics::get(&buffer_metrics::GAP_WRITES),
    }
}

/// A display waiting for a busy archive tries to begin its epoch again after this long even if the writer has not
/// reached its last begin yet (a writer that dropped it would otherwise hold the display off for good).
pub const ARCHIVE_RETRY: std::time::Duration = std::time::Duration::from_secs(60);
struct Epoch {
    id: i64,
    start: u64,
    last: u64,
    end: u64,
    width: u32,
    height: u32,
    fps: u32,
    /// `video::forget_generation` when it began: a forget since then may have closed it (`heimdall_archive::forget`).
    forgotten: u64,
    #[cfg(target_os = "macos")]
    encoder: Option<video::native::Encoder>,
    /// Full codec format stored in `video_segments.format`, used to verify a lazy encoder started after an idle
    /// keyframe carry-over produces matching `hvcc` and parameter sets.
    #[cfg(target_os = "macos")]
    format: video::Format,
}
/// One frame's pixels on their way into the archive: packed RGB (replays, tests, an idle segment's first frame
/// re-read from the archive) or the screen's own 4:2:0 buffer.
enum Pixels<'a> {
    Rgb(&'a [u8]),
    #[cfg(target_os = "macos")]
    Native(&'a objc2_core_video::CVPixelBuffer),
}
impl Pixels<'_> {
    /// Hardware HEVC. RGB is encoded as BT.709 4:2:0 converted here, the way ScreenCaptureKit delivers the screen, so
    /// every frame of a segment carries the same colour signalling.
    #[cfg(target_os = "macos")]
    fn encode(&self, encoder: &mut video::native::Encoder, ns: u64, end: u64) -> Result<(video::Format, video::Sample)> {
        match self {
            Pixels::Rgb(rgb) => encoder.encode_420(
                rgb,
                video::native::is_420(video::native::SCREEN_PIXEL_FORMAT) == Some(true),
                ns,
                end,
            ),
            Pixels::Native(pixel) => {
                video::native::untag(pixel);
                encoder.encode_pixels(pixel, ns, end)
            }
        }
    }
    /// Hardware HEVC for frames 1..N of an open epoch whose `Format` is already stored.
    #[cfg(target_os = "macos")]
    fn encode_sample(&self, encoder: &mut video::native::Encoder, ns: u64, end: u64) -> Result<video::Sample> {
        match self {
            Pixels::Rgb(rgb) => encoder.encode_420_sample(
                rgb,
                video::native::is_420(video::native::SCREEN_PIXEL_FORMAT) == Some(true),
                ns,
                end,
            ),
            Pixels::Native(pixel) => {
                video::native::untag(pixel);
                encoder.encode_pixels_sample(pixel, ns, end)
            }
        }
    }
    fn observe(&self, detector: &mut Detector, ns: u64, width: u32, height: u32, context: ScreenContext) -> Result<Option<Observation>> {
        match self {
            Pixels::Rgb(rgb) => detector.observe(ns, width, height, rgb, context),
            #[cfg(target_os = "macos")]
            Pixels::Native(pixel) => {
                if !detector.due(ns) {
                    return Ok(None);
                }
                let points = video::native::Yuv420Points::lock(pixel)?;
                detector.observe_points(ns, width, height, |x, y| points.rgb(x, y), context)
            }
        }
    }
    /// The frame as packed RGB, for the lossless replay store only (a 4:2:0 buffer is converted whole there).
    fn rgb_frame(&self, display: &DisplayInfo, ns: u64, width: u32, height: u32) -> Result<Frame> {
        match self {
            Pixels::Rgb(rgb) => Frame::new(display.clone(), ns, width, height, rgb.to_vec()),
            #[cfg(target_os = "macos")]
            Pixels::Native(pixel) => {
                let points = video::native::Yuv420Points::lock(pixel)?;
                let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
                for y in 0..height as usize {
                    for x in 0..width as usize {
                        rgb.extend_from_slice(&points.rgb(x, y));
                    }
                }
                Frame::new(display.clone(), ns, width, height, rgb)
            }
        }
    }
}
/// Compatibility name for the command facade. It retains NO RGB history: live
/// frames are hardware HEVC in the one store; replay fixtures are lossless PNGs
/// in an isolated temporary store and never invoke native capture/permissions.
pub struct ScreenBuffer {
    config: ScreenConfig,
    guard: Option<Arc<dyn Fn(usize) -> bool + Send + Sync>>,
    session: PathBuf,
    temporary: Option<Arc<tempfile::TempDir>>,
    native: bool,
    newest: BTreeMap<u32, u64>,
    displays: BTreeMap<u32, DisplayInfo>,
    epochs: BTreeMap<u32, Epoch>,
    detectors: BTreeMap<u32, Detector>,
    capture_generation: u64,
    invalidation_generation: u64,
    /// Displays whose epoch could not begin because the archive was busy, with the begin the writer still has to
    /// reach: their frames wait (dropped, the stream kept) until it has (bug note 2026-11-02T15-58-15).
    archive_wait: BTreeMap<u32, (heimdall_archive::live::Busy, std::time::Instant)>,
    /// Reused archive writer for this buffer (created once in `create`, never re-opened per frame/idle callback).
    recorder: Option<Arc<video::Writer>>,
}
#[derive(Clone)]
pub(crate) struct FrameRef {
    pub host_time_ns: u64,
    end_ns: u64,
    session: PathBuf,
    display: DisplayInfo,
    pin_lock: Arc<heimdall_archive::compact::ReaderLock>,
    temporary: Option<Arc<tempfile::TempDir>>,
}
impl FrameRef {
    pub fn decode(&self, trigger: u64) -> Result<Frame> {
        let _keep_alive = (&self.temporary, &self.pin_lock);
        let (segment, samples) = video::at(&self.session, self.display.id, trigger)?
            .context("recorded frame unavailable")?;
        let mut rgb = Vec::new();
        if segment.format.parameters.is_empty() {
            let image = image_decode(&samples.last().context("empty recording")?.data)?;
            rgb = image;
        } else {
            #[cfg(target_os = "macos")]
            {
                let mut decoder = video::native::Decoder::new(&segment.format)?;
                for (i, sample) in samples.iter().enumerate() {
                    if i + 1 == samples.len() {
                        rgb = decoder.decode(sample)?;
                    } else {
                        decoder.advance(sample)?;
                    }
                }
            }
            #[cfg(not(target_os = "macos"))]
            anyhow::bail!("HEVC frame decoding requires macOS");
        }
        let sample = samples.last().context("empty recording")?;
        let period = 1_000_000_000 / segment.fps as u64;
        let timestamp = if segment.format.parameters.is_empty() {
            sample.host_ns
        } else {
            sample.host_ns
                + (trigger
                    .min(sample.end_ns.saturating_sub(1))
                    .saturating_sub(sample.host_ns)
                    / period)
                    * period
        };
        let frame = Frame::new(
            self.display.clone(),
            timestamp,
            segment.format.width,
            segment.format.height,
            rgb,
        )?;
        Ok(frame)
    }
    /// Batch history extraction decodes each GOP once. Reference frames advance
    /// the decoder without copying RGB; only requested frames own pixels.
    pub fn history(&self, from: u64, to: u64, max: usize) -> Result<Vec<Frame>> {
        let (root, name) = store::locate(&self.session)?;
        let db = store::read_index(&root)?;
        let session = store::find_session(&db, &name)?.context("recording session")?;
        let mut out = vec![];
        for seg in video::range(&root, session, from, to)? {
            if seg.geometry.display != self.display.id {
                continue;
            }
            let samples = video::samples(&root, seg.id, to)?;
            let mut requested: BTreeMap<usize, Vec<u64>> = BTreeMap::new();
            let mut seen = std::collections::HashSet::new();
            let mut at = to;
            while at > from && seen.len() < max {
                if let Some((i, s)) = samples
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, s)| s.host_ns <= at && at < s.end_ns)
                {
                    let period = 1_000_000_000 / seg.fps as u64;
                    let stamp = if seg.format.parameters.is_empty() {
                        s.host_ns
                    } else {
                        s.host_ns + (at - s.host_ns) / period * period
                    };
                    if seen.insert(stamp) {
                        requested.entry(i).or_default().push(stamp);
                    }
                }
                at = at.saturating_sub(250_000_000);
            }
            if requested.is_empty() {
                continue;
            }
            #[cfg(target_os = "macos")]
            let mut decoder = if seg.format.parameters.is_empty() {
                None
            } else {
                Some(video::native::Decoder::new(&seg.format)?)
            };
            let last = *requested.keys().next_back().unwrap();
            for (i, s) in samples.iter().enumerate().take(last + 1) {
                let wanted = requested.get(&i);
                let rgb = if seg.format.parameters.is_empty() {
                    if wanted.is_some() {
                        image_decode(&s.data)?
                    } else {
                        continue;
                    }
                } else {
                    #[cfg(target_os = "macos")]
                    {
                        let d = decoder.as_mut().unwrap();
                        if wanted.is_some() {
                            d.decode(s)?
                        } else {
                            d.advance(s)?;
                            continue;
                        }
                    }
                    #[cfg(not(target_os = "macos"))]
                    anyhow::bail!("HEVC history requires macOS");
                };
                let mut frame = Frame::new(
                    self.display.clone(),
                    s.host_ns,
                    seg.format.width,
                    seg.format.height,
                    rgb,
                )?;
                if let Some(stamps) = wanted {
                    for &stamp in stamps {
                        frame.host_time_ns = stamp;
                        out.push(frame.clone());
                    }
                }
            }
        }
        out.sort_by_key(|f| std::cmp::Reverse(f.host_time_ns));
        out.truncate(max);
        Ok(out)
    }
}
fn image_encode(frame: &Frame) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, frame.width, frame.height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header()?.write_image_data(&frame.rgb)?;
    }
    Ok(bytes)
}
fn image_decode(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes)).read_info()?;
    let len = reader.output_buffer_size().context("PNG output size")?;
    ensure!(len <= 128 << 20, "PNG decode bound");
    let mut out = vec![0; len];
    let info = reader.next_frame(&mut out)?;
    out.truncate(info.buffer_size());
    Ok(out)
}
impl ScreenBuffer {
    pub fn new(config: ScreenConfig) -> Result<Self> {
        let temporary = Arc::new(tempfile::tempdir()?);
        let session = temporary.path().join("session-screen-replay");
        Self::create(config, session, Some(temporary), false)
    }
    /// The placeholder while Seeing is off: no frames, no displays and no store. Built without touching the disk,
    /// so the live loop can swap it in at once (26 Oct 23:01: building `new`'s store there took 2 s of fsync).
    pub fn idle() -> Self {
        Self {
            config: ScreenConfig::default(),
            guard: None,
            session: PathBuf::new(),
            temporary: None,
            native: false,
            newest: BTreeMap::new(),
            displays: BTreeMap::new(),
            epochs: BTreeMap::new(),
            detectors: BTreeMap::new(),
            capture_generation: 0,
            invalidation_generation: 0,
            archive_wait: BTreeMap::new(),
            recorder: None,
        }
    }
    /// True for `idle`'s placeholder, which has no store.
    pub fn is_idle(&self) -> bool {
        self.session.as_os_str().is_empty()
    }
    /// The archive session this buffer records into (a replay fixture's is in its own temporary store, kept while the
    /// buffer lives). Fixtures read a closed recording straight from the store through it: `select` and `history` pin
    /// only open epochs, so once a display is finished, hidden or guarded they serve nothing.
    #[doc(hidden)]
    pub fn session_path(&self) -> &std::path::Path {
        &self.session
    }
    pub fn lab(config: ScreenConfig) -> Result<Self> {
        let temporary = Arc::new(tempfile::tempdir()?);
        let session = temporary.path().join("session-screen-lab");
        Self::create(config, session, Some(temporary), true)
    }
    pub fn recording(config: ScreenConfig, session: PathBuf) -> Result<Self> {
        Self::create(config, session, None, true)
    }
    fn create(
        config: ScreenConfig,
        session: PathBuf,
        temporary: Option<Arc<tempfile::TempDir>>,
        native: bool,
    ) -> Result<Self> {
        config.validate()?;
        let writer = video::Writer::open(&session)?;
        if native {
            writer.recover_previous()?;
        }
        Ok(Self {
            config,
            guard: None,
            session,
            temporary,
            native,
            newest: BTreeMap::new(),
            displays: BTreeMap::new(),
            epochs: BTreeMap::new(),
            detectors: BTreeMap::new(),
            capture_generation: 0,
            invalidation_generation: 0,
            archive_wait: BTreeMap::new(),
            recorder: Some(Arc::new(writer)),
        })
    }
    fn writer(&self) -> Result<Arc<video::Writer>> {
        self.recorder
            .as_ref()
            .map(Arc::clone)
            .context("archive session name")
    }
    pub fn set_write_guard(&mut self, guard: Arc<dyn Fn(usize) -> bool + Send + Sync>) {
        self.guard = Some(guard);
    }
    fn close_epochs(&mut self) -> Result<()> {
        if self.epochs.is_empty() {
            self.detectors.clear();
            return Ok(());
        }
        let writer = self.writer()?;
        for (_, epoch) in std::mem::take(&mut self.epochs) {
            writer.close(epoch.id)?;
        }
        self.detectors.clear();
        Ok(())
    }
    pub fn set_displays(&mut self, displays: Vec<DisplayInfo>) {
        if !self.displays.is_empty() {
            if let Ok(writer) = self.writer() {
                for id in self.displays.keys() {
                    buffer_metrics::bump(&buffer_metrics::GAP_WRITES);
                    if let Err(e) =
                        writer.gap(*id, capture::host_now_ns(), "capture generation ended")
                    {
                        eprintln!("screen gap: {e:#}");
                    }
                }
            }
        }
        // Native callers use finish() when failures must be propagated.
        if let Err(e) = self.close_epochs() {
            eprintln!("screen segment close: {e:#}");
        }
        self.capture_generation += 1;
        self.displays = displays.into_iter().map(|d| (d.id, d)).collect();
    }
    pub fn finish(&mut self, reason: &str) -> Result<()> {
        if self.displays.is_empty() && self.epochs.is_empty() {
            return Ok(());
        }
        let writer = self.writer()?;
        for id in self.displays.keys() {
            buffer_metrics::bump(&buffer_metrics::GAP_WRITES);
            writer.gap(*id, capture::host_now_ns(), reason)?;
        }
        self.close_epochs()?;
        self.capture_generation += 1;
        self.displays.clear();
        Ok(())
    }
    pub fn reconfigure(&mut self, config: ScreenConfig, _now: u64) -> Result<()> {
        config.validate()?;
        self.close_epochs()?;
        self.config = config;
        Ok(())
    }
    pub(crate) fn capture_generation(&self) -> u64 {
        self.capture_generation
    }
    pub(crate) fn is_capture_generation(&self, g: u64) -> bool {
        self.capture_generation == g
    }
    pub(crate) fn retire_capture_generation(&mut self, g: u64) -> bool {
        if !self.is_capture_generation(g) {
            return false;
        }
        self.set_displays(vec![]);
        true
    }
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn publish_capture_frame(&mut self, g: u64, frame: Frame) -> Result<()> {
        if self.is_capture_generation(g) {
            self.push(frame)
        } else {
            Ok(())
        }
    }
    #[cfg(target_os = "macos")]
    pub(crate) fn publish_native_frame(&mut self, g: u64, display: DisplayInfo, ns: u64, pixel: &objc2_core_video::CVPixelBuffer) -> Result<()> {
        if self.is_capture_generation(g) {
            self.push_native(display, ns, pixel)
        } else {
            Ok(())
        }
    }
    pub fn push(&mut self, frame: Frame) -> Result<()> {
        ensure!(
            frame.rgb.len() == frame.width as usize * frame.height as usize * 3
                && frame.rgb.len() <= 128 << 20,
            "invalid RGB frame"
        );
        let Frame { display, host_time_ns, width, height, rgb } = frame;
        self.push_pixels(display, host_time_ns, width, height, Pixels::Rgb(&rgb))
    }
    /// A capture frame straight from ScreenCaptureKit's 4:2:0 buffer (bug note 2026-12-07T22-18-57): the hardware
    /// encoder takes the buffer as it is and the change detector reads its few points from it; no RGB copy is made.
    #[cfg(target_os = "macos")]
    pub(crate) fn push_native(&mut self, display: DisplayInfo, ns: u64, pixel: &objc2_core_video::CVPixelBuffer) -> Result<()> {
        use objc2_core_video::*;
        ensure!(
            video::native::is_420(CVPixelBufferGetPixelFormatType(pixel)).is_some(),
            "unexpected screen pixel format"
        );
        let (w, h) = (CVPixelBufferGetWidth(pixel), CVPixelBufferGetHeight(pixel));
        ensure!(w > 0 && h > 0 && w * h * 3 <= 128 << 20, "invalid screen buffer dimensions");
        self.push_pixels(display, ns, w as u32, h as u32, Pixels::Native(pixel))
    }
    fn push_pixels(&mut self, display: DisplayInfo, ns: u64, width: u32, height: u32, pixels: Pixels) -> Result<()> {
        // The disk guard is asked about the frame's RGB size whatever form it came in, as before.
        if self.guard.as_ref().is_some_and(|g| !g(width as usize * height as usize * 3)) {
            self.close_epochs()?;
            anyhow::bail!("screen recording below disk floor");
        }
        let id = display.id;
        let period = 1_000_000_000 / self.config.fps as u64;
        // SCK callback timestamps vary around cadence. Cover at most half a period
        // of jitter, equally for live tails, in-segment samples and rotation.
        let coverage = period + period / 2;
        if self.newest.get(&id).is_some_and(|latest| ns <= *latest) {
            return Ok(());
        }
        if !self.archive_ready(id) {
            return Ok(());
        }
        let writer = self.writer()?;
        // Read before the epoch's first row: a forget after this makes the next frame start another epoch.
        let forgotten = writer.forget_generation();
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut new = self.epochs.get(&id).is_none_or(|e| {
            ns.saturating_sub(e.start) >= video::SEGMENT_NS
                || e.width != width
                || e.height != height
                || e.fps != self.config.fps
                // A forget closed or cut epochs since this one began: start a new one with a keyframe.
                || e.forgotten != forgotten
        });
        if new {
            if let Some(e) = self.epochs.remove(&id) {
                writer.close_at(e.id, ns)?;
            }
        }
        #[cfg(target_os = "macos")]
        let (format, sample) = if self.native {
            if new {
                let mut encoder =
                    video::native::Encoder::new(width, height, self.config.fps, 0.8)?;
                let (f, s) = pixels.encode(&mut encoder, ns, ns + coverage)?;
                let sid = match writer.begin(
                    &geometry(&display),
                    &f,
                    ns,
                    heimdall_archive::wall_ns(),
                    self.config.fps,
                ) {
                    Ok(sid) => sid,
                    Err(e) => return self.archive_busy(id, e),
                };
                let format_copy = f.clone();
                self.epochs.insert(
                    id,
                    Epoch {
                        id: sid,
                        start: ns,
                        last: ns,
                        end: ns,
                        width,
                        height,
                        fps: self.config.fps,
                        forgotten,
                        encoder: Some(encoder),
                        format: format_copy,
                    },
                );
                (Some(f), s)
            } else {
                let has_encoder = self.epochs.get(&id).unwrap().encoder.is_some();
                if has_encoder {
                    let s = pixels.encode_sample(
                        self.epochs.get_mut(&id).unwrap().encoder.as_mut().unwrap(),
                        ns,
                        ns + coverage,
                    )?;
                    (None, s)
                } else {
                    // Lazy encoder after an idle keyframe carry-over: first encoded frame is a keyframe.
                    let mut encoder =
                        video::native::Encoder::new(width, height, self.config.fps, 0.8)?;
                    let (f, s) = pixels.encode(&mut encoder, ns, ns + coverage)?;
                    let matches = self
                        .epochs
                        .get(&id)
                        .is_some_and(|e| e.format == f);
                    if matches {
                        self.epochs.get_mut(&id).unwrap().encoder = Some(encoder);
                        (None, s)
                    } else {
                        // Defensive fallback if codec parameters ever differed: start a new epoch cleanly.
                        if let Some(e) = self.epochs.remove(&id) {
                            writer.close_at(e.id, ns)?;
                        }
                        let sid = match writer.begin(
                            &geometry(&display),
                            &f,
                            ns,
                            heimdall_archive::wall_ns(),
                            self.config.fps,
                        ) {
                            Ok(sid) => sid,
                            Err(e) => return self.archive_busy(id, e),
                        };
                        let format_copy = f.clone();
                        self.epochs.insert(
                            id,
                            Epoch {
                                id: sid,
                                start: ns,
                                last: ns,
                                end: ns,
                                width,
                                height,
                                fps: self.config.fps,
                                forgotten,
                                encoder: Some(encoder),
                                format: format_copy,
                            },
                        );
                        new = true;
                        (Some(f), s)
                    }
                }
            }
        } else {
            let (f, s) = synthetic(&pixels.rgb_frame(&display, ns, width, height)?, coverage)?;
            (Some(f), s)
        };
        #[cfg(not(target_os = "macos"))]
        let (format, sample) = {
            let (f, s) = synthetic(&pixels.rgb_frame(&display, ns, width, height)?, coverage)?;
            (Some(f), s)
        };
        if !self.epochs.contains_key(&id) {
            let format = format.context("missing video format")?;
            let sid = match writer.begin(
                &geometry(&display),
                &format,
                ns,
                heimdall_archive::wall_ns(),
                self.config.fps,
            ) {
                Ok(sid) => sid,
                Err(e) => return self.archive_busy(id, e),
            };
            self.epochs.insert(
                id,
                Epoch {
                    id: sid,
                    start: ns,
                    last: ns,
                    end: ns,
                    width,
                    height,
                    fps: self.config.fps,
                    forgotten,
                    #[cfg(target_os = "macos")]
                    encoder: None,
                    #[cfg(target_os = "macos")]
                    format,
                },
            );
        }
        let due = self.detectors.get(&id).is_none_or(|d| d.due(ns));
        let (staged_detector, observation) = if due {
            let context = self.screen_context(id, ns);
            let mut detector = match self.detectors.get(&id) {
                Some(d) => {
                    buffer_metrics::bump(&buffer_metrics::DETECTOR_CLONES);
                    d.clone()
                }
                None => Detector::default(),
            };
            let mut observation = pixels.observe(&mut detector, ns, width, height, context.clone())?;
            if new && observation.is_none() {
                observation = Some(Observation {
                    context,
                    change: heimdall_archive::timeline::ScreenChange::Unchanged,
                });
            }
            (Some(detector), observation)
        } else if new {
            let context = self
                .detectors
                .get(&id)
                .map(|d| d.context().clone())
                .unwrap_or_default();
            (
                None,
                Some(Observation {
                    context,
                    change: heimdall_archive::timeline::ScreenChange::Unchanged,
                }),
            )
        } else {
            (None, None)
        };
        let (epoch_id, began) = self.epochs.get(&id).map(|e| (e.id, e.forgotten)).unwrap();
        if let Err(e) = writer.append_screen(epoch_id, &sample, observation.as_ref()) {
            // A forget closed this epoch between the check above and the write: the frame goes, and the next one
            // starts a new epoch. Any other failure is the stream's, as before.
            if began != writer.forget_generation() {
                self.epochs.remove(&id);
                self.detectors.remove(&id);
                return Ok(());
            }
            return Err(e);
        }
        if let Some(detector) = staged_detector {
            self.detectors.insert(id, detector);
        }
        let epoch = self.epochs.get_mut(&id).unwrap();
        epoch.end = ns + coverage;
        epoch.last = ns;
        self.newest.insert(id, ns);
        self.displays.insert(id, display);
        Ok(())
    }
    /// This store's forget generation (`video::forget_generation`).
    fn forget_generation(&self) -> u64 {
        match &self.recorder {
            Some(writer) => writer.forget_generation(),
            None => store::locate(&self.session).map_or(0, |(root, _)| video::forget_generation(&root)),
        }
    }
    /// False while `id`'s epoch waits for a busy archive: its frame is dropped and the stream kept. The wait ends when
    /// the writer has reached the begin it gave up on, or after `ARCHIVE_RETRY` (one more try).
    fn archive_ready(&mut self, id: u32) -> bool {
        let Some((busy, since)) = self.archive_wait.get(&id) else { return true };
        if !busy.settled() && since.elapsed() < ARCHIVE_RETRY {
            return false;
        }
        let waited = since.elapsed();
        self.archive_wait.remove(&id);
        eprintln!("Screen: the archive is back after {:.1} s; display {id} records again", waited.as_secs_f64());
        true
    }
    /// An epoch's begin that found the archive busy is no stream failure (2 Nov 15:51: five such answers spent every
    /// restart and capture stopped for good): its display waits for the writer, the stream stays. Other errors return.
    fn archive_busy(&mut self, id: u32, e: anyhow::Error) -> Result<()> {
        let Some(busy) = heimdall_archive::live::busy(&e) else { return Err(e) };
        if self.archive_wait.is_empty() {
            eprintln!("Screen: the archive is busy; display {id} waits for it with the stream kept");
        }
        self.archive_wait.insert(id, (busy.clone(), std::time::Instant::now()));
        Ok(())
    }
    #[doc(hidden)]
    pub fn repeat_idle_fixture(&mut self, id: u32, ns: u64) -> Result<()> {
        self.repeat_idle(id, ns)
    }
    pub(crate) fn repeat_idle(&mut self, id: u32, ns: u64) -> Result<()> {
        // An epoch a forget closed takes no more coverage; the next changed frame starts a new one.
        let forgotten = self.forget_generation();
        if self.epochs.get(&id).is_some_and(|e| e.forgotten != forgotten) {
            self.epochs.remove(&id);
            self.detectors.remove(&id);
            return Ok(());
        }
        let Some((e_id, e_start, e_last, e_width, e_height)) = self
            .epochs
            .get(&id)
            .map(|e| (e.id, e.start, e.last, e.width, e.height))
        else {
            return Ok(());
        };
        if ns < e_last {
            return Ok(());
        }
        let period = 1_000_000_000 / self.config.fps as u64;
        // SCK callback timestamps vary around cadence. Cover at most half a period
        // of jitter, equally for live tails, in-segment samples and rotation.
        let coverage = period + period / 2;
        if ns.saturating_sub(e_start) >= video::SEGMENT_NS {
            // Read only display `id` from the archive (never decode other displays on multi-display setups). A read
            // or decode that fails extends the epoch instead, as a frame missing from the buffer always did: the
            // idle callback never fails, so the stream and its coverage are kept.
            let last = video::at(&self.session, id, e_last).unwrap_or_else(|e| {
                eprintln!("Screen: display {id}'s idle epoch not rotated (its last frame unread: {e:#}); its coverage is extended");
                None
            });
            if let Some((seg, samples)) = last {
                if let Some(last_sample) = samples.last() {
                    let can_carry = last_sample.key
                        && seg.format.width == e_width
                        && seg.format.height == e_height
                        && seg.fps == self.config.fps
                        && self.native == !seg.format.parameters.is_empty();
                    if can_carry {
                        if let Some(display) = self.displays.get(&id).cloned() {
                            return self.rotate_idle_keyframe(
                                display,
                                ns,
                                coverage,
                                forgotten,
                                seg.format,
                                last_sample.data.clone(),
                            );
                        }
                    }
                    // Non-keyframe last sample (e.g., a P-frame before idle): decode only display `id`.
                    if let Some(display) = self.displays.get(&id).cloned() {
                        buffer_metrics::bump(&buffer_metrics::IDLE_ROTATION_DECODES);
                        #[cfg(target_os = "macos")]
                        if self.native
                            && !seg.format.parameters.is_empty()
                            && seg.format.width % 2 == 0
                            && seg.format.height % 2 == 0
                        {
                            let decoded = (|| {
                                fault_420(0)?;
                                let mut decoder = video::native::Decoder::new_420(&seg.format)?;
                                let last = samples.len().checked_sub(1).context("empty recording")?;
                                for (i, sample) in samples[..last].iter().enumerate() {
                                    fault_420(i + 1)?;
                                    decoder.advance(sample)?;
                                }
                                fault_420(last + 1)?;
                                decoder.decode_pixel_buffer(&samples[last])
                            })();
                            match decoded {
                                Ok(pixel) => {
                                    buffer_metrics::bump(&buffer_metrics::IDLE_ROTATION_REENCODES);
                                    return self.push_native(display, ns, &pixel);
                                }
                                // A 4:2:0 decode that fails (no such output, or refused midway) costs neither the rotation
                                // nor the stream: the last frame is decoded the way that worked before it, below. Nothing
                                // was written yet, so nothing is written twice.
                                Err(e) => {
                                    #[cfg(test)]
                                    TEST_IDLE_420_FALLBACKS.with(|n| n.set(n.get() + 1));
                                    eprintln!("Screen: display {id}'s last frame not decoded in 4:2:0 ({e:#}); decoded as before");
                                }
                            }
                        }
                        buffer_metrics::bump(&buffer_metrics::IDLE_ROTATION_RGB_ROUNDTRIPS);
                        match decode_last_sample(&seg, &samples).and_then(|rgb| Frame::new(display, ns, seg.format.width, seg.format.height, rgb)) {
                            Ok(frame) => {
                                buffer_metrics::bump(&buffer_metrics::IDLE_ROTATION_REENCODES);
                                return self.push(frame);
                            }
                            Err(e) => eprintln!("Screen: display {id}'s idle epoch not rotated (its last frame undecoded: {e:#}); its coverage is extended"),
                        }
                    }
                }
            }
        }
        // An SCK idle callback explicitly confirms unchanged pixels. It may extend
        // coverage; lock/sleep/error paths retire epochs before accepting callbacks.
        let due = self.detectors.get(&id).is_some_and(|d| d.due(ns));
        let (staged_detector, observation) = if due {
            let context = self.screen_context(id, ns);
            let mut detector = self.detectors.get(&id).map(|d| {
                buffer_metrics::bump(&buffer_metrics::DETECTOR_CLONES);
                d.clone()
            });
            let observation = detector.as_mut().and_then(|d| d.idle(ns, context));
            (detector, observation)
        } else {
            (None, None)
        };
        let writer = self.writer()?;
        writer.extend_screen_at(e_id, ns + coverage, observation.as_ref(), Some(ns))?;
        if let Some(e) = self.epochs.get_mut(&id) {
            e.end = ns + coverage;
            e.last = ns;
        }
        if let Some(detector) = staged_detector {
            self.detectors.insert(id, detector);
        }
        self.newest.insert(id, ns);
        Ok(())
    }
    /// Rotates an idle display's 60 s epoch by carrying its standalone keyframe directly into the new epoch
    /// without decoding, RGB/YUV conversion, or lossy re-encoding.
    fn rotate_idle_keyframe(
        &mut self,
        display: DisplayInfo,
        ns: u64,
        coverage: u64,
        forgotten: u64,
        format: video::Format,
        data: Vec<u8>,
    ) -> Result<()> {
        let (width, height) = (format.width, format.height);
        if self.guard.as_ref().is_some_and(|g| !g(width as usize * height as usize * 3)) {
            self.close_epochs()?;
            anyhow::bail!("screen recording below disk floor");
        }
        let id = display.id;
        if self.newest.get(&id).is_some_and(|latest| ns <= *latest) {
            return Ok(());
        }
        if !self.archive_ready(id) {
            return Ok(());
        }
        let writer = self.writer()?;
        if let Some(old) = self.epochs.remove(&id) {
            writer.close_at(old.id, ns)?;
        }
        let sid = match writer.begin(
            &geometry(&display),
            &format,
            ns,
            heimdall_archive::wall_ns(),
            self.config.fps,
        ) {
            Ok(sid) => sid,
            Err(e) => return self.archive_busy(id, e),
        };
        let sample = video::Sample {
            host_ns: ns,
            end_ns: ns + coverage,
            key: true,
            data,
        };
        let due = self.detectors.get(&id).is_some_and(|d| d.due(ns));
        let (staged_detector, observation) = if due {
            let context = self.screen_context(id, ns);
            let mut detector = self.detectors.get(&id).map(|d| {
                buffer_metrics::bump(&buffer_metrics::DETECTOR_CLONES);
                d.clone()
            });
            let obs = detector
                .as_mut()
                .and_then(|d| d.idle(ns, context.clone()))
                .unwrap_or(Observation {
                    context,
                    change: heimdall_archive::timeline::ScreenChange::Unchanged,
                });
            (detector, Some(obs))
        } else {
            let context = self
                .detectors
                .get(&id)
                .map(|d| d.context().clone())
                .unwrap_or_default();
            (
                None,
                Some(Observation {
                    context,
                    change: heimdall_archive::timeline::ScreenChange::Unchanged,
                }),
            )
        };
        if let Err(e) = writer.append_screen(sid, &sample, observation.as_ref()) {
            if forgotten != writer.forget_generation() {
                self.detectors.remove(&id);
                return Ok(());
            }
            return Err(e);
        }
        buffer_metrics::bump(&buffer_metrics::IDLE_ROTATION_CARRYOVERS);
        if let Some(detector) = staged_detector {
            self.detectors.insert(id, detector);
        }
        self.epochs.insert(
            id,
            Epoch {
                id: sid,
                start: ns,
                last: ns,
                end: ns + coverage,
                width,
                height,
                fps: self.config.fps,
                forgotten,
                #[cfg(target_os = "macos")]
                encoder: None,
                #[cfg(target_os = "macos")]
                format,
            },
        );
        self.newest.insert(id, ns);
        self.displays.insert(id, display);
        Ok(())
    }
    fn screen_context(&self, id:u32, ns:u64)->ScreenContext {
        #[cfg(target_os="macos")]
        if self.native && self.detectors.get(&id).is_none_or(|d|d.due(ns)) { return crate::macos::frontmost_context(); }
        self.detectors.get(&id).map(|d|d.context().clone()).unwrap_or_default()
    }
    /// Recording has permanent history; selection does not evict it.
    pub fn expire(&mut self, _now: u64) {}
    pub fn select(&mut self, trigger: u64, now: u64) -> FrameSet {
        let (_, refs) = self.pin(trigger, trigger, now);
        let mut frames = vec![];
        let mut missing_displays = vec![];
        let mut errors = vec![];
        for id in self.displays.keys() {
            match refs.get(id).and_then(|r| causal_ref(r.iter(), trigger)) {
                Some(reference) => match reference.decode(trigger) {
                    Ok(frame) => frames.push(frame),
                    Err(error) => {
                        missing_displays.push(*id);
                        errors.push(format!("display {id}: {error:#}"));
                    },
                },
                None => missing_displays.push(*id),
            }
        }
        FrameSet { trigger_ns:trigger, frames, missing_displays, errors }
    }
    pub(crate) fn pin(
        &mut self,
        from: u64,
        to: u64,
        now: u64,
    ) -> (Vec<u32>, BTreeMap<u32, Vec<FrameRef>>) {
        let mut refs = BTreeMap::new();
        let ids: Vec<_> = self.displays.keys().copied().collect();
        if from > now {
            return (ids, refs);
        }
        // Pin the archive lifetime and a time range, not decoded frames or a
        // database scan on the detecting thread. Resolve the precise phrase
        // timestamp only when it is known/approved.
        if let Ok((root, _)) = store::locate(&self.session) {
            match heimdall_archive::compact::reader_lock(&root) {
                Ok(lock) => {
                    let guard = Arc::new(lock);
                    for (&id, display) in &self.displays {
                        if self.epochs.contains_key(&id) {
                            refs.insert(
                                id,
                                vec![FrameRef {
                                    host_time_ns: from,
                                    end_ns: to.min(now).saturating_add(1),
                                    session: self.session.clone(),
                                    display: display.clone(),
                                    pin_lock: guard.clone(),
                                    temporary: self.temporary.clone(),
                                }],
                            );
                        }
                    }
                }
                Err(e) => eprintln!("screen recording pin: {e:#}"),
            }
        }
        (ids, refs)
    }
    pub fn invalidate_display(&mut self, id: u32) {
        self.invalidation_generation += 1;
        self.detectors.remove(&id);
        if let Some(e) = self.epochs.remove(&id) {
            if let Ok(w) = self.writer() {
                let _ = w.close(e.id);
                buffer_metrics::bump(&buffer_metrics::GAP_WRITES);
                let _ = w.gap(id, capture::host_now_ns(), "display unavailable");
            }
        }
    }
    pub(crate) fn attachment_epoch(&self) -> (u64, u64) {
        (self.capture_generation, self.invalidation_generation)
    }
    pub fn history(&mut self, trigger: u64, lookback: u64, now: u64, max: usize) -> Vec<Frame> {
        let from = trigger.saturating_sub(lookback);
        let (_, refs) = self.pin(from, trigger, now);
        let mut frames: Vec<_> = refs
            .values()
            .flatten()
            .flat_map(|r| r.history(from, trigger, max).unwrap_or_default())
            .collect();
        frames.sort_by_key(|f| std::cmp::Reverse(f.host_time_ns));
        frames.truncate(max);
        frames
    }
    /// RGB retained by the recording: always zero. Commands own decoded pixels briefly.
    pub fn bytes(&self) -> usize {
        0
    }
    pub fn frame_count(&self) -> usize {
        let Ok((root, name)) = store::locate(&self.session) else {
            return 0;
        };
        // The recorder's last second waits in its batch (`video::Writer`): committed first.
        video::visible(&root);
        let Ok(db) = store::read_index(&root) else {
            return 0;
        };
        db.query_row("SELECT count(*) FROM video_samples v JOIN video_segments s ON s.id=v.segment JOIN sessions a ON a.id=s.session WHERE a.name=?1",[name],|r|r.get::<_,i64>(0)).unwrap_or(0) as usize
    }
    pub fn display_count(&self) -> usize {
        self.displays.len()
    }
}
impl Drop for ScreenBuffer {
    fn drop(&mut self) {
        // Nothing open: no store to open just to close nothing.
        if !self.epochs.is_empty() {
            let _ = self.close_epochs();
        }
    }
}
/// Tests only: an idle rotation's 4:2:0 decode fails at `step` (0: creating its decoder; n: its n-th sample).
#[cfg(all(test, target_os = "macos"))]
thread_local!(static TEST_FAIL_420_AT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) });
/// Tests only: idle rotations that fell back from 4:2:0 to the RGB decode.
#[cfg(all(test, target_os = "macos"))]
thread_local!(static TEST_IDLE_420_FALLBACKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });
#[cfg(target_os = "macos")]
fn fault_420(step: usize) -> Result<()> {
    #[cfg(test)]
    if TEST_FAIL_420_AT.with(|f| f.get()) == Some(step) {
        anyhow::bail!("test: no 4:2:0 output at step {step}");
    }
    let _ = step;
    Ok(())
}
fn decode_last_sample(segment: &video::Segment, samples: &[video::Sample]) -> Result<Vec<u8>> {
    if segment.format.parameters.is_empty() {
        return image_decode(&samples.last().context("empty recording")?.data);
    }
    #[cfg(target_os = "macos")]
    {
        let mut decoder = video::native::Decoder::new(&segment.format)?;
        let mut rgb = Vec::new();
        for (i, sample) in samples.iter().enumerate() {
            if i + 1 == samples.len() {
                rgb = decoder.decode(sample)?;
            } else {
                decoder.advance(sample)?;
            }
        }
        Ok(rgb)
    }
    #[cfg(not(target_os = "macos"))]
    anyhow::bail!("HEVC frame decoding requires macOS")
}
fn geometry(d: &DisplayInfo) -> video::Geometry {
    video::Geometry {
        display: d.id,
        x: d.x,
        y: d.y,
        width: d.width,
        height: d.height,
    }
}
fn synthetic(frame: &Frame, coverage: u64) -> Result<(video::Format, video::Sample)> {
    Ok((
        video::Format {
            width: frame.width,
            height: frame.height,
            hvcc: vec![],
            parameters: vec![],
        },
        video::Sample {
            host_ns: frame.host_time_ns,
            end_ns: frame.host_time_ns + coverage,
            key: true,
            data: image_encode(frame)?,
        },
    ))
}
pub(crate) fn causal_ref<'a>(
    frames: impl DoubleEndedIterator<Item = &'a FrameRef>,
    trigger: u64,
) -> Option<&'a FrameRef> {
    frames
        .rev()
        .find(|f| f.host_time_ns <= trigger)
        .filter(|f| trigger < f.end_ns)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    fn frame(id: u32, ns: u64, value: u8) -> Frame {
        Frame::new(
            DisplayInfo {
                id,
                x: 0.,
                y: 0.,
                width: 2,
                height: 1,
            },
            ns,
            2,
            1,
            vec![value; 6],
        )
        .unwrap()
    }
    /// Seeing off swaps this in on the live loop: it must not touch the disk, now or when dropped.
    #[test]
    fn the_idle_placeholder_has_no_store_and_no_frames() {
        let cwd = std::env::current_dir().unwrap();
        let before: Vec<_> = std::fs::read_dir(&cwd).unwrap().map(|e| e.unwrap().path()).collect();
        let mut idle = ScreenBuffer::idle();
        assert!(idle.is_idle() && !ScreenBuffer::new(ScreenConfig::default()).unwrap().is_idle());
        let set = idle.select(1_000, 2_000);
        assert!(set.frames.is_empty() && set.missing_displays.is_empty());
        assert!(idle.history(1_000, 1_000, 2_000, 4).is_empty());
        assert_eq!((idle.frame_count(), idle.display_count(), idle.bytes()), (0, 0, 0));
        drop(idle);
        let after: Vec<_> = std::fs::read_dir(&cwd).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(before.len(), after.len(), "the placeholder wrote beside the crate");
    }
    #[test]
    fn failed_video_write_retires_then_restarts_recording_and_screenshots() {
        let mut b = ScreenBuffer::new(Default::default()).unwrap();
        let root = store::locate(&b.session).unwrap().0;
        let db = store::open(&root).unwrap();
        let first = capture::host_now_ns();
        let display = frame(1, first, 7).display;
        b.set_displays(vec![display.clone()]);
        b.push(frame(1, first, 7)).unwrap();
        let generation = b.capture_generation();
        db.execute_batch("CREATE TRIGGER fail_video_publication BEFORE INSERT ON video_samples BEGIN SELECT RAISE(ABORT,'database is locked'); END;").unwrap();
        // Frames are written in batches of about a second (`video::Writer`): the failure reaches the recorder at its
        // batch's hand-over, within a second of frames.
        let mut failed = None;
        for k in 1..=6u64 {
            if let Err(e) = b.publish_capture_frame(generation, frame(1, first + k * 200_000_000, 8)) {
                failed = Some((k, e));
                break;
            }
        }
        let (last, error) = failed.expect("the failed write reaches the recorder within a second of frames");
        assert!(format!("{error:#}").contains("database is locked"), "{error:#}");
        // The native callback runs this exact retirement before asking its owner to retry.
        assert!(b.retire_capture_generation(generation));
        assert!(b.select(first+200_000_000, first+200_000_000).frames.is_empty());
        db.execute_batch("DROP TRIGGER fail_video_publication").unwrap();
        b.set_displays(vec![display]);
        let recovered = first + (last + 1) * 200_000_000;
        b.publish_capture_frame(b.capture_generation(), frame(1, recovered, 9)).unwrap();
        let selected = b.select(recovered, recovered);
        assert_eq!(&*selected.frames[0].rgb, &[9;6]);
        assert!(selected.errors.is_empty() && selected.missing_displays.is_empty());
        let shared = Arc::new(Mutex::new(b));
        let matched = crate::PhraseMatch { source:"mic".into(), phrase:"screenshot this".into(), start_ns:recovered, trigger_ns:recovered };
        let hold = crate::ScreenHold::pin(&shared, "mic", recovered, Some(recovered), recovered, None);
        let shots = tempfile::tempdir().unwrap();
        let action = crate::attach_held(hold, &matched, recovered, shots.path()).unwrap();
        assert_eq!(action.shots.len(),1);
        assert!(action.image_path.is_file());
    }

    /// Bug note 2026-11-02T15-58-15: the archive held for 110 s answered an epoch's begin "the archive is busy", the
    /// stream counted it as a failure five times and capture stopped for good. Now the stream stays, the display's
    /// frames wait without asking the archive again, and recording resumes as soon as the writer is back.
    #[test]
    fn a_busy_archive_keeps_the_stream_and_records_again_once_the_writer_is_back() {
        use std::time::{Duration, Instant};
        let mut b = ScreenBuffer::new(Default::default()).unwrap();
        let root = store::locate(&b.session).unwrap().0;
        let holder = store::open(&root).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE; INSERT INTO sessions(name,started_wall_ns) VALUES('session-holder',0);").unwrap();
        b.push(frame(1, 0, 1)).expect("a busy archive is no stream failure");
        let at = Instant::now();
        for i in 1..10 {
            b.push(frame(1, i * 200_000_000, 2)).expect("frames meanwhile are dropped, not failed");
        }
        assert!(at.elapsed() < Duration::from_millis(500), "frames meanwhile never wait for the archive: {:?}", at.elapsed());
        holder.execute_batch("COMMIT").unwrap();
        assert!(heimdall_archive::live::Queue::shared(&root).unwrap().settle(Duration::from_secs(30)));
        b.push(frame(1, 2_000_000_000, 3)).unwrap();
        assert_eq!(&*b.select(2_000_000_000, 2_000_000_000).frames[0].rgb, &[3; 6], "recording again");
        let db = store::read_index(&root).unwrap();
        let epochs: Vec<(i64, i64)> = db
            .prepare("SELECT closed, (SELECT count(*) FROM video_samples s WHERE s.segment=v.id) FROM video_segments v WHERE display=1 ORDER BY id").unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
            .map(|r| r.unwrap()).collect();
        assert_eq!(epochs, vec![(1, 0), (0, 1)], "one abandoned begin (closed, empty), not one per frame, then the recording");
    }

    #[test]
    fn direct_and_held_retrieval_keep_errors_and_recover_on_the_same_pinned_range() {
        let mut b = ScreenBuffer::new(Default::default()).unwrap();
        b.push(frame(1, 1_000_000_000, 17)).unwrap();
        let root = store::locate(&b.session).unwrap().0;
        video::visible(&root);
        let db = store::open(&root).unwrap();
        let sha: String = db.query_row("SELECT sha256 FROM video_samples", [], |row| row.get(0)).unwrap();
        let shared = Arc::new(Mutex::new(b));
        let hold = crate::ScreenHold::pin(&shared, "mic", 1_000_000_000, Some(1_000_000_000), 1_000_000_000, None);
        db.execute("UPDATE video_samples SET sha256='missing-for-retrieval-test'", []).unwrap();
        let selected = hold.select(1_000_000_000);
        // The frame's bytes are in its epoch's file (8 Dec): the changed hash no longer matches them.
        assert!(selected.errors[0].contains("archive blob") && selected.errors[0].contains("/v/missing-for-retrieval-test "), "{}", selected.errors[0]);
        let matched = crate::PhraseMatch { source:"mic".into(), phrase:"screenshot this".into(), start_ns:1_000_000_000, trigger_ns:1_000_000_000 };
        let shots = tempfile::tempdir().unwrap();
        let error = crate::commands::write_ring_action(shared.lock().unwrap().select(1_000_000_000, 1_000_000_000), &matched, 1_000_000_000, shots.path()).unwrap_err();
        assert!(format!("{error:#}").contains("screen frame retrieval failed: display 1: archive blob"));
        db.execute("UPDATE video_samples SET sha256=?1", [&sha]).unwrap();
        assert!(hold.select(1_000_000_000).errors.is_empty());
        let action = crate::attach_held(hold, &matched, 1_000_000_000, shots.path()).unwrap();
        assert!(action.image_path.is_file(), "the same pinned range recovers after the archive read failure");
    }

    #[test]
    fn no_rgb_history_and_five_fps_phrase_time_survives_hours() {
        let mut b = ScreenBuffer::new(Default::default()).unwrap();
        for i in 0..20 {
            let f = frame(1, i * 200_000_000, i as u8);
            let weak = Arc::downgrade(&f.rgb);
            b.push(f).unwrap();
            assert_eq!(weak.strong_count(), 0);
        }
        assert_eq!(b.bytes(), 0);
        assert_eq!(b.frame_count(), 20);
        let picked = b.select(2_550_000_000, 24 * 3600 * 1_000_000_000);
        assert_eq!(picked.frames[0].host_time_ns, 2_400_000_000);
        assert_eq!(&*picked.frames[0].rgb, &[12; 6]);
        assert!(b
            .select(4_800_000_000, 24 * 3600 * 1_000_000_000)
            .frames
            .is_empty());
    }
    #[test]
    fn generation_rejects_late_callbacks_and_off_ends_active_capture() {
        let mut b = ScreenBuffer::new(Default::default()).unwrap();
        b.set_displays(vec![frame(1, 0, 1).display]);
        let old = b.capture_generation();
        b.publish_capture_frame(old, frame(1, 0, 1)).unwrap();
        b.set_displays(vec![]);
        b.publish_capture_frame(old, frame(1, 200_000_000, 2))
            .unwrap();
        assert!(b.select(0, 1_000_000_000).frames.is_empty());
        assert_eq!(b.bytes(), 0);
        b.set_displays(vec![frame(1, 0, 1).display]);
        let new = b.capture_generation();
        assert!(!b.retire_capture_generation(old));
        b.publish_capture_frame(new, frame(1, 400_000_000, 3))
            .unwrap();
        assert_eq!(
            &*b.select(400_000_000, 1_000_000_000).frames[0].rgb,
            &[3; 6]
        );
    }
    /// A forget that closes the epoch being recorded (`heimdall_archive::forget`, 17 Nov): an idle callback on it is
    /// dropped, the next frame begins a new epoch, and nothing fails (a failure would restart the stream).
    #[test]
    fn a_forget_closing_the_open_epoch_makes_the_next_frame_begin_a_new_one() {
        let mut b = ScreenBuffer::new(Default::default()).unwrap();
        b.push(frame(1, 0, 8)).unwrap();
        b.push(frame(1, 200_000_000, 9)).unwrap();
        let (root, name) = store::locate(&b.session).unwrap();
        // Both frames in the past (the second is stamped 200 ms after the epoch's wall start): a forget reads an end
        // after now as now, and a frame after the range would be kept as an epoch of its own.
        std::thread::sleep(std::time::Duration::from_millis(400));
        let now = heimdall_archive::wall_ns();
        let request = heimdall_archive::forget::Request::new(now - 60_000_000_000, now + 1, &[], "test").unwrap();
        let report = heimdall_archive::forget::run(&root, &request, true).unwrap();
        assert_eq!((report.open_epochs_closed, report.rows("video_samples")), (1, 2), "{report:?}");
        b.repeat_idle(1, 300_000_000).unwrap();
        b.push(frame(1, 400_000_000, 10)).unwrap();
        let db = store::read_index(&root).unwrap();
        let session = store::find_session(&db, &name).unwrap().unwrap();
        let segments = video::segments(&root, session).unwrap();
        assert_eq!(segments.len(), 1, "the forgotten epoch went and a new one began");
        assert!(!segments[0].closed && segments[0].start_ns == 400_000_000);
        assert_eq!(b.frame_count(), 1);
    }
    /// A pause (the screen locked, the Mac asleep) ends the capture generation once (macos.rs): one gap per display,
    /// with its reason, every epoch closed. The pause's later ticks and the old path's second `set_displays(vec![])`
    /// write nothing more (before 15 Dec each pause wrote a second "capture generation ended" gap per display, and
    /// every tick while paused opened the archive's writer again).
    #[test]
    fn a_pause_writes_one_gap_per_display_and_a_held_pause_writes_none() {
        let mut b = ScreenBuffer::new(Default::default()).unwrap();
        let (root, name) = store::locate(&b.session).unwrap();
        b.set_displays(vec![frame(1, 0, 8).display, frame(2, 0, 8).display]);
        b.push(frame(1, 0, 8)).unwrap();
        b.push(frame(2, 0, 9)).unwrap();
        for _ in 0..3 {
            b.finish("screen locked").unwrap();
        }
        b.set_displays(vec![]);
        assert_eq!(b.display_count(), 0);
        let session = store::find_session(&store::read_index(&root).unwrap(), &name).unwrap().unwrap();
        assert!(heimdall_archive::live::Queue::shared(&root).unwrap().settle(std::time::Duration::from_secs(30)));
        let segments = video::segments(&root, session).unwrap();
        assert_eq!(segments.len(), 2);
        assert!(segments.iter().all(|s| s.closed), "every epoch closed");
        let db = store::read_index(&root).unwrap();
        let gaps: Vec<(u32, String)> = db.prepare("SELECT display,reason FROM video_gaps WHERE session=?1 ORDER BY display,host_ns").unwrap()
            .query_map([session], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
            .collect::<std::result::Result<_, _>>().unwrap();
        assert_eq!(gaps, vec![(1, "screen locked".to_owned()), (2, "screen locked".to_owned())]);
    }
    #[test]
    fn idle_coverage_is_durable_without_duplicate_blobs_and_segments_rotate() {
        let mut b = ScreenBuffer::new(Default::default()).unwrap();
        b.push(frame(1, 0, 8)).unwrap();
        for i in 1..400 {
            b.repeat_idle(1, i * 200_000_000).unwrap();
        }
        assert_eq!(b.frame_count(), 2);
        assert_eq!(b.bytes(), 0);
        assert_eq!(
            &*b.select(79_800_000_000, 80_000_000_000).frames[0].rgb,
            &[8; 6]
        );
        let (root, name) = store::locate(&b.session).unwrap();
        let db = store::read_index(&root).unwrap();
        let session = store::find_session(&db, &name).unwrap().unwrap();
        assert_eq!(video::segments(&root, session).unwrap().len(), 2);
        b.finish("fixture stop").unwrap();
        let mut chunks = heimdall_archive::timeline::search(&db, &heimdall_archive::timeline::Search {
            kinds: vec!["screen".into()], ..Default::default()
        }).unwrap();
        chunks.sort_by_key(|c| c.start_ns);
        assert_eq!(chunks.iter().map(|c| (c.start_ns, c.end_ns)).collect::<Vec<_>>(),
            vec![(0, 45_000_000_000), (45_000_000_000, 80_100_000_000)]);
        assert!(chunks.iter().all(|c| c.links.iter().any(|l| l.relation == "video_frame")));

    }
    #[test]
    fn cadence_jitter_covers_rotation_and_live_tail_but_never_real_gaps() {
        let mut b=ScreenBuffer::new(Default::default()).unwrap();
        b.push(frame(1,0,1)).unwrap();
        b.push(frame(1,59_800_000_000,2)).unwrap();
        // The phrase precedes the next slightly late callback, even before it arrives.
        assert_eq!(&*b.select(60_005_000_000,60_005_000_000).frames[0].rgb,&[2;6]);
        b.push(frame(1,60_010_000_000,3)).unwrap();
        assert_eq!(&*b.select(60_005_000_000,60_020_000_000).frames[0].rgb,&[2;6]);
        assert_eq!(&*b.select(60_015_000_000,60_020_000_000).frames[0].rgb,&[3;6]);
        b.push(frame(1,60_220_000_000,4)).unwrap();
        assert_eq!(&*b.select(60_215_000_000,60_230_000_000).frames[0].rgb,&[3;6]);
        b.push(frame(1,61_000_000_000,5)).unwrap();
        assert!(b.select(60_800_000_000,61_000_000_000).frames.is_empty());
        video::Writer::open(&b.session).unwrap().gap(1,61_050_000_000,"display locked").unwrap();
        b.close_epochs().unwrap();
        b.push(frame(1,62_200_000_000,6)).unwrap();
        assert!(b.select(61_060_000_000,62_200_000_000).frames.is_empty());
        assert!(b.select(61_250_000_000,62_200_000_000).frames.is_empty());
    }
    #[test]
    fn disk_guard_failures_stop_publication_and_displays_have_separate_streams() {
        let mut b = ScreenBuffer::new(Default::default()).unwrap();
        b.push(frame(1, 0, 1)).unwrap();
        b.push(frame(2, 0, 2)).unwrap();
        assert_eq!(b.select(0, 200_000_000).frames.len(), 2);
        b.set_write_guard(Arc::new(|_| false));
        assert!(b.push(frame(1, 200_000_000, 3)).is_err());
        assert_eq!(b.frame_count(), 2);
    }
    #[test]
    fn reconfigure_preserves_causal_geometry_and_cadence_and_rejects_regression() {
        let mut b = ScreenBuffer::new(ScreenConfig {
            fps: 1,
            ..Default::default()
        })
        .unwrap();
        b.push(frame(1, 0, 1)).unwrap();
        b.reconfigure(
            ScreenConfig {
                fps: 5,
                half_native: false,
                max_width: 1920,
                max_height: 1080,
            },
            0,
        )
        .unwrap();
        b.push(frame(1, 1_000_000_000, 2)).unwrap();
        b.push(frame(1, 500_000_000, 3)).unwrap();
        // A regressing timestamp must not create overlapping epochs.
        assert_eq!(
            b.select(1_000_000_000, 2_000_000_000).frames[0].host_time_ns,
            1_000_000_000
        );
        assert_eq!(
            b.select(800_000_000, 2_000_000_000).frames[0].host_time_ns,
            0
        );
        assert!(b
            .reconfigure(
                ScreenConfig {
                    fps: 0,
                    ..Default::default()
                },
                0
            )
            .is_err());
    }
    /// Bug note 2026-12-07T22-18-57: the screen's 4:2:0 buffers go into the hardware recording without an RGB copy,
    /// after an RGB frame in the same segment, and come back out of the archive as the picture that went in.
    #[cfg(target_os = "macos")]
    #[test]
    fn native_420_frames_record_and_read_back_like_rgb() {
        let (w, h) = (320u32, 180u32);
        let display = DisplayInfo { id: 3, x: 0., y: 0., width: w * 2, height: h * 2 };
        let picture = |shade: u8| -> Vec<u8> {
            (0..w * h).flat_map(|i| if (i % w) < w / 2 { [shade, 40, 200] } else { [128, 128, 128] }).collect()
        };
        let mut b = ScreenBuffer::lab(ScreenConfig::default()).unwrap();
        b.push(Frame::new(display.clone(), 1_000_000_000, w, h, picture(10)).unwrap()).unwrap();
        let full = video::native::is_420(video::native::SCREEN_PIXEL_FORMAT).unwrap();
        for i in 1..4u64 {
            let pixel = video::native::yuv420_from_rgb(&picture(10 + i as u8 * 40), w, h, full).unwrap();
            b.push_native(display.clone(), 1_000_000_000 + i * 200_000_000, &pixel).unwrap();
        }
        let got = b.select(1_650_000_000, 1_700_000_000);
        assert!(got.errors.is_empty(), "{:?}", got.errors);
        let f = &got.frames[0];
        assert_eq!((f.width, f.height, f.host_time_ns), (w, h, 1_600_000_000));
        // A grey pixel and a coloured one, well inside their halves: the last native frame's shade.
        let px = |x: u32, y: u32| { let i = ((y * w + x) * 3) as usize; [f.rgb[i], f.rgb[i + 1], f.rgb[i + 2]] };
        let grey = px(240, 90);
        assert!(grey.iter().all(|v| v.abs_diff(128) <= 2), "grey {grey:?}");
        let blue = px(80, 90);
        // The last frame's red (130; the one before had 90), with the decoder's usual shift on saturated colour.
        assert!(blue[0] > 110 && blue[2] > 180, "last frame's colour {blue:?}");
    }

    /// Capture correctness (15 Dec, after the 4:2:0 idle rotation): an idle epoch whose last frame is a P-frame rotates
    /// by decoding that frame in 4:2:0. A decode that fails there, at its decoder, midway or at the last frame, still
    /// rotates the epoch, through the RGB decode that worked before it: one new epoch, never two, with its pixels.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_idle_rotation_whose_420_decode_fails_still_rotates_through_rgb() {
        const S: u64 = 1_000_000_000;
        const MS: u64 = 1_000_000;
        // None: the 4:2:0 decode; 0: its decoder; 2: the second frame's advance; 3: the last frame's decode.
        for fault in [None, Some(0), Some(2), Some(3)] {
            let dir = tempfile::tempdir().unwrap();
            let mut b = ScreenBuffer::recording(ScreenConfig { fps: 5, ..Default::default() }, dir.path().join("session-idle-420")).unwrap();
            let d = DisplayInfo { id: 1, x: 0., y: 0., width: 256, height: 144 };
            b.set_displays(vec![d.clone()]);
            // Slightly changing frames, so the encoder's frames after the first are P-frames, not scene cuts.
            for (i, v) in [186u8, 188, 190].into_iter().enumerate() {
                b.push(Frame::new(d.clone(), i as u64 * 200 * MS, 128, 72, vec![v; 128 * 72 * 3]).unwrap()).unwrap();
            }
            let (_, recorded) = video::at(&b.session, 1, 400 * MS).unwrap().unwrap();
            assert_eq!(recorded.len(), 3, "{fault:?}");
            assert!(!recorded.last().unwrap().key, "{fault:?}: the fixture needs a P-frame last (no carry-over)");
            TEST_FAIL_420_AT.with(|f| f.set(fault));
            TEST_IDLE_420_FALLBACKS.with(|n| n.set(0));
            b.repeat_idle(1, 30 * S).unwrap();
            b.repeat_idle(1, 60 * S + 400 * MS).unwrap();
            TEST_FAIL_420_AT.with(|f| f.set(None));
            assert_eq!(TEST_IDLE_420_FALLBACKS.with(|n| n.get()), fault.is_some() as usize, "{fault:?}");
            b.finish("fixture done").unwrap();
            let (root, name) = store::locate(&b.session).unwrap();
            video::visible(&root);
            let db = store::read_index(&root).unwrap();
            let session = store::find_session(&db, &name).unwrap().unwrap();
            let segments = video::segments(&root, session).unwrap();
            assert_eq!(segments.iter().map(|s| s.start_ns).collect::<Vec<_>>(), vec![0, 60 * S + 400 * MS], "{fault:?}: rotated once");
            let rotated = segments.last().unwrap();
            let image = video::Frames::default().rgb(&root, session, rotated.id, 60 * S + 400 * MS, &mut || true).unwrap();
            let px = image.get_pixel(64, 36).0;
            assert!(px.iter().all(|c| *c > 160), "{fault:?}: the rotated epoch shows the last frame: {px:?}");
        }
    }
}
