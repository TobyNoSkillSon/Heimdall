//! Native hardware HEVC, no process/runtime codec dependency and no permissions.
use super::{Format, Sample};
use anyhow::{ensure, Context, Result};
use block2::RcBlock;
use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};
use objc2_core_media::*;
use objc2_core_video::*;
use objc2_video_toolbox::*;
use std::{
    ptr::{self, NonNull},
    sync::mpsc,
    time::Duration,
};

fn ok(status: i32, what: &str) -> Result<()> {
    ensure!(status == 0, "{what}: OSStatus {status}");
    Ok(())
}
fn time(ns: u64) -> CMTime {
    unsafe { CMTime::new(ns as i64, 1_000_000_000) }
}
fn dict(key: &CFString, value: &CFType) -> CFRetained<CFDictionary<CFString, CFType>> {
    CFDictionary::from_slices(&[key], &[value])
}
fn pixel_attributes_for(pixel_format: u32) -> CFRetained<CFDictionary<CFString, CFType>> {
    unsafe {
        dict(
            kCVPixelBufferPixelFormatTypeKey,
            CFNumber::new_i32(pixel_format as i32).as_ref(),
        )
    }
}
fn pixel_attributes() -> CFRetained<CFDictionary<CFString, CFType>> {
    pixel_attributes_for(kCVPixelFormatType_32BGRA)
}

/// The HEVC format description of a segment's parameter sets.
fn description(format: &Format) -> Result<CFRetained<CMFormatDescription>> {
    unsafe {
        ensure!(
            !format.parameters.is_empty() && format.parameters.len() <= 16,
            "invalid HEVC parameter sets"
        );
        let mut pointers: Vec<_> = format
            .parameters
            .iter()
            .map(|p| NonNull::new(p.as_ptr() as *mut u8).unwrap())
            .collect();
        let mut sizes: Vec<_> = format.parameters.iter().map(Vec::len).collect();
        let mut raw = ptr::null();
        ok(
            CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                None,
                pointers.len(),
                NonNull::new(pointers.as_mut_ptr()).unwrap(),
                NonNull::new(sizes.as_mut_ptr()).unwrap(),
                4,
                None,
                NonNull::from(&mut raw),
            ),
            "create HEVC decoder format",
        )?;
        Ok(CFRetained::from_raw(
            NonNull::new(raw as *mut CMFormatDescription).context("null decoder format")?,
        ))
    }
}

/// The colour signalling a segment's parameter sets carry (what a decoder or player reads): video or full range and
/// the matrix, primaries and transfer function names (`None` when the stream leaves one unsaid).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColorTags {
    pub full_range: Option<bool>,
    pub matrix: Option<String>,
    pub primaries: Option<String>,
    pub transfer: Option<String>,
}
pub fn color_tags(format: &Format) -> Result<ColorTags> {
    let description = description(format)?;
    let mut tags = ColorTags { full_range: None, matrix: None, primaries: None, transfer: None };
    let Some(extensions) = (unsafe { description.extensions() }) else { return Ok(tags) };
    let extensions = unsafe { &*(&*extensions as *const CFDictionary as *const CFDictionary<CFString, CFType>) };
    let text = |key: &CFString| extensions.get(key).and_then(|v| v.downcast_ref::<CFString>().map(|s| s.to_string()));
    tags.full_range = extensions
        .get(CFString::from_str("FullRangeVideo").as_ref())
        .and_then(|v| v.downcast_ref::<CFBoolean>().map(|b| b.as_bool()));
    unsafe {
        tags.matrix = text(kCVImageBufferYCbCrMatrixKey);
        tags.primaries = text(kCVImageBufferColorPrimariesKey);
        tags.transfer = text(kCVImageBufferTransferFunctionKey);
    }
    Ok(tags)
}

/// The screen's capture format (bug note 2026-12-07T22-18-57): ScreenCaptureKit delivers 4:2:0 in this range and
/// BT.709, which the hardware encoder takes as it is. Before, each frame went BGRA → RGB → BGRA and VideoToolbox
/// converted it to 4:2:0 on the CPU.
pub const SCREEN_PIXEL_FORMAT: u32 = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
/// Whether `format` is the bi-planar 8-bit 4:2:0 the encoder takes directly, and in full range.
pub fn is_420(format: u32) -> Option<bool> {
    match format {
        f if f == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange => Some(false),
        f if f == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange => Some(true),
        _ => None,
    }
}
/// BT.709 R'G'B' → Y' luma in 8 bits, video (16–235) or full range; matches `ycbcr709(rgb, full)[0]` bit-for-bit.
#[inline]
fn luma709(rgb: [u8; 3], full: bool) -> u8 {
    let [r, g, b] = rgb.map(|v| v as f32 / 255.);
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let (ys, yo) = if full { (255., 0.) } else { (219., 16.) };
    (yo + ys * y).round().clamp(0., 255.) as u8
}
/// BT.709 R'G'B' → Y'CbCr in 8 bits, video (16–235/240) or full range.
pub fn ycbcr709(rgb: [u8; 3], full: bool) -> [u8; 3] {
    let [r, g, b] = rgb.map(|v| v as f32 / 255.);
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let (pb, pr) = ((b - y) / 1.8556, (r - y) / 1.5748);
    let (ys, yo, cs) = if full { (255., 0., 255.) } else { (219., 16., 224.) };
    let q = |v: f32| v.round().clamp(0., 255.) as u8;
    [q(yo + ys * y), q(128. + cs * pb), q(128. + cs * pr)]
}
/// BT.709 Y'CbCr → R'G'B' in 8 bits, video or full range: the inverse of `ycbcr709`.
pub fn rgb709(ycc: [u8; 3], full: bool) -> [u8; 3] {
    let (ys, yo, cs) = if full { (255., 0., 255.) } else { (219., 16., 224.) };
    let y = (ycc[0] as f32 - yo) / ys;
    let (pb, pr) = ((ycc[1] as f32 - 128.) / cs, (ycc[2] as f32 - 128.) / cs);
    let q = |v: f32| (v * 255.).round().clamp(0., 255.) as u8;
    [q(y + 1.5748 * pr), q(y - 0.187324 * pb - 0.468124 * pr), q(y + 1.8556 * pb)]
}
/// Reads RGB points out of a locked bi-planar 4:2:0 buffer (the change detector's 2,304 samples), never converting
/// the whole frame. Holds the read lock until dropped.
pub struct Yuv420Points<'a> {
    pixel: &'a CVPixelBuffer,
    y: *const u8,
    y_stride: usize,
    uv: *const u8,
    uv_stride: usize,
    pub width: usize,
    pub height: usize,
    full: bool,
}
impl<'a> Yuv420Points<'a> {
    pub fn lock(pixel: &'a CVPixelBuffer) -> Result<Self> {
        let full = is_420(CVPixelBufferGetPixelFormatType(pixel)).context("not a bi-planar 4:2:0 buffer")?;
        ensure!(
            unsafe { CVPixelBufferLockBaseAddress(pixel, CVPixelBufferLockFlags::ReadOnly) } == 0,
            "pixel lock failed"
        );
        let points = Self {
            pixel,
            y: CVPixelBufferGetBaseAddressOfPlane(pixel, 0) as *const u8,
            y_stride: CVPixelBufferGetBytesPerRowOfPlane(pixel, 0),
            uv: CVPixelBufferGetBaseAddressOfPlane(pixel, 1) as *const u8,
            uv_stride: CVPixelBufferGetBytesPerRowOfPlane(pixel, 1),
            width: CVPixelBufferGetWidth(pixel),
            height: CVPixelBufferGetHeight(pixel),
            full,
        };
        ensure!(
            !points.y.is_null()
                && !points.uv.is_null()
                && points.width > 0
                && points.height > 0
                && points.y_stride >= points.width
                && points.uv_stride >= points.width.div_ceil(2) * 2
                && CVPixelBufferGetHeightOfPlane(pixel, 1) >= points.height.div_ceil(2),
            "invalid 4:2:0 buffer"
        );
        Ok(points)
    }
    /// The RGB at (x, y), clamped to the frame.
    pub fn rgb(&self, x: usize, y: usize) -> [u8; 3] {
        let (x, y) = (x.min(self.width - 1), y.min(self.height - 1));
        unsafe {
            let luma = *self.y.add(y * self.y_stride + x);
            let c = self.uv.add((y / 2) * self.uv_stride + (x / 2) * 2);
            rgb709([luma, *c, *c.add(1)], self.full)
        }
    }
}
impl Drop for Yuv420Points<'_> {
    fn drop(&mut self) {
        unsafe {
            CVPixelBufferUnlockBaseAddress(self.pixel, CVPixelBufferLockFlags::ReadOnly);
        }
    }
}
/// Reads RGB points directly out of a locked 32BGRA pixel buffer (for 1 Hz backfill without copying the full frame).
pub struct BgraPoints<'a> {
    pixel: &'a CVPixelBuffer,
    base: *const u8,
    stride: usize,
    pub width: usize,
    pub height: usize,
}
impl<'a> BgraPoints<'a> {
    pub fn lock(pixel: &'a CVPixelBuffer) -> Result<Self> {
        ensure!(
            CVPixelBufferGetPixelFormatType(pixel) == kCVPixelFormatType_32BGRA,
            "not a 32BGRA buffer"
        );
        ensure!(
            unsafe { CVPixelBufferLockBaseAddress(pixel, CVPixelBufferLockFlags::ReadOnly) } == 0,
            "pixel lock failed"
        );
        let points = Self {
            pixel,
            base: CVPixelBufferGetBaseAddress(pixel) as *const u8,
            stride: CVPixelBufferGetBytesPerRow(pixel),
            width: CVPixelBufferGetWidth(pixel),
            height: CVPixelBufferGetHeight(pixel),
        };
        ensure!(
            !points.base.is_null()
                && points.width > 0
                && points.height > 0
                && points.stride >= points.width * 4,
            "invalid 32BGRA buffer"
        );
        Ok(points)
    }
    /// The RGB at (x, y), clamped to the frame.
    #[inline]
    pub fn rgb(&self, x: usize, y: usize) -> [u8; 3] {
        let (x, y) = (x.min(self.width - 1), y.min(self.height - 1));
        unsafe {
            let p = self.base.add(y * self.stride + x * 4);
            [*p.add(2), *p.add(1), *p]
        }
    }
}
impl Drop for BgraPoints<'_> {
    fn drop(&mut self) {
        unsafe {
            CVPixelBufferUnlockBaseAddress(self.pixel, CVPixelBufferLockFlags::ReadOnly);
        }
    }
}
/// A bi-planar 4:2:0 buffer of packed RGB in BT.709 (each chroma sample the mean of its 2×2 block), tagged as
/// ScreenCaptureKit tags the screen's: for a frame that comes as RGB into an encoder fed 4:2:0 (an idle segment's
/// first frame, re-read from the archive), so one segment keeps one colour signalling, and for tests.
pub fn yuv420_from_rgb(rgb: &[u8], width: u32, height: u32, full: bool) -> Result<CFRetained<CVPixelBuffer>> {
    let (w, h) = (width as usize, height as usize);
    ensure!(w > 0 && h > 0 && w % 2 == 0 && h % 2 == 0 && rgb.len() == w * h * 3, "invalid 4:2:0 source");
    unsafe {
        let format = if full { kCVPixelFormatType_420YpCbCr8BiPlanarFullRange } else { kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange };
        // IOSurface-backed like ScreenCaptureKit's buffers, so the encoder takes it without a copy.
        let surface = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
        let attrs = dict(kCVPixelBufferIOSurfacePropertiesKey, surface.as_ref());
        let mut raw = ptr::null_mut();
        ok(CVPixelBufferCreate(None, w, h, format, Some(attrs.as_ref()), NonNull::from(&mut raw)), "create 4:2:0 pixels")?;
        let pixel: CFRetained<CVPixelBuffer> = CFRetained::from_raw(NonNull::new(raw).context("null pixels")?);
        ok(CVPixelBufferLockBaseAddress(&pixel, CVPixelBufferLockFlags::empty()), "lock 4:2:0 pixels")?;
        let (yp, ys) = (CVPixelBufferGetBaseAddressOfPlane(&pixel, 0) as *mut u8, CVPixelBufferGetBytesPerRowOfPlane(&pixel, 0));
        let (cp, cs) = (CVPixelBufferGetBaseAddressOfPlane(&pixel, 1) as *mut u8, CVPixelBufferGetBytesPerRowOfPlane(&pixel, 1));
        for y in (0..h).step_by(2) {
            for x in (0..w).step_by(2) {
                let mut sum = [0u32; 3];
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let i = ((y + dy) * w + x + dx) * 3;
                    let p = [rgb[i], rgb[i + 1], rgb[i + 2]];
                    *yp.add((y + dy) * ys + x + dx) = luma709(p, full);
                    for c in 0..3 {
                        sum[c] += p[c] as u32;
                    }
                }
                let mean = sum.map(|v| ((v + 2) / 4) as u8);
                let ycc = ycbcr709(mean, full);
                *cp.add((y / 2) * cs + x) = ycc[1];
                *cp.add((y / 2) * cs + x + 1) = ycc[2];
            }
        }
        CVPixelBufferUnlockBaseAddress(&pixel, CVPixelBufferLockFlags::empty());
        tag_709(&pixel);
        Ok(pixel)
    }
}
/// Takes the colour description off a capture buffer before it is encoded, so the stream stays as the BGRA path made
/// it (range only, no matrix, primaries or transfer function; checked by tests/screen_420.rs). ScreenCaptureKit's
/// buffers may carry a full description; encoded, it would make decoders pick another matrix than every earlier
/// segment's and shift saturated colours by up to ~20 levels between old and new recordings.
pub fn untag(pixel: &CVPixelBuffer) {
    unsafe {
        for key in [
            kCVImageBufferYCbCrMatrixKey,
            kCVImageBufferColorPrimariesKey,
            kCVImageBufferTransferFunctionKey,
            kCVImageBufferGammaLevelKey,
            kCVImageBufferICCProfileKey,
        ] {
            pixel.remove_attachment(key);
        }
    }
}
/// BT.709 matrix on a 4:2:0 buffer, the one ScreenCaptureKit is told to use (`setColorMatrix`).
pub fn tag_709(pixel: &CVPixelBuffer) {
    unsafe {
        pixel.set_attachment(
            kCVImageBufferYCbCrMatrixKey,
            kCVImageBufferYCbCrMatrix_ITU_R_709_2.as_ref(),
            CVAttachmentMode::ShouldPropagate,
        );
    }
}

pub struct Encoder {
    session: CFRetained<VTCompressionSession>,
    width: u32,
    height: u32,
    /// Cached `Format` for the last `CMFormatDescription` seen from VideoToolbox: keeping the
    /// `CFRetained<CMFormatDescription>` alive guarantees its address cannot be reused, so pointer
    /// equality skips redundant CFString/dictionary/hvcC/parameter-set extraction on frames 1..N.
    cached_format: Option<(CFRetained<CMFormatDescription>, Format)>,
}

/// Extracts `hvcC` and HEVC parameter sets from a `CMFormatDescription`.
unsafe fn extract_format(format: &CMFormatDescription) -> Result<Format> {
    super::count_hevc_format_extraction();
    let extensions = format.extensions().context("missing HEVC extensions")?;
    let extensions = &*(&*extensions as *const CFDictionary as *const CFDictionary<CFString, CFType>);
    let atoms = extensions
        .get(CFString::from_str("SampleDescriptionExtensionAtoms").as_ref())
        .context("missing codec atoms")?;
    let atoms = atoms
        .downcast_ref::<CFDictionary>()
        .context("invalid codec atoms")?;
    let atoms = &*(atoms as *const CFDictionary as *const CFDictionary<CFString, CFType>);
    let data = atoms
        .get(CFString::from_str("hvcC").as_ref())
        .context("missing hvcC")?;
    let hvcc = data
        .downcast_ref::<CFData>()
        .context("invalid hvcC")?
        .to_vec();
    let mut parameters = vec![];
    let mut count = 0;
    ok(
        CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
            format,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut count,
            ptr::null_mut(),
        ),
        "HEVC parameter count",
    )?;
    for i in 0..count {
        let mut p = ptr::null();
        let mut len = 0;
        ok(
            CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                format,
                i,
                &mut p,
                &mut len,
                ptr::null_mut(),
                ptr::null_mut(),
            ),
            "HEVC parameter",
        )?;
        parameters.push(std::slice::from_raw_parts(p, len).to_vec());
    }
    let dims = CMVideoFormatDescriptionGetDimensions(format);
    Ok(Format {
        width: dims.width as u32,
        height: dims.height as u32,
        hvcc,
        parameters,
    })
}
impl Encoder {
    pub fn new(width: u32, height: u32, fps: u32, quality: f64) -> Result<Self> {
        ensure!(
            width > 0 && height > 0 && width <= 16384 && height <= 16384,
            "invalid encoder dimensions"
        );
        unsafe {
            let spec = dict(
                kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
                CFBoolean::new(true).as_ref(),
            );
            let attrs = pixel_attributes();
            let mut raw = ptr::null_mut();
            ok(
                VTCompressionSession::create(
                    None,
                    width as i32,
                    height as i32,
                    kCMVideoCodecType_HEVC,
                    Some(spec.as_ref()),
                    Some(attrs.as_ref()),
                    None,
                    None,
                    ptr::null_mut(),
                    NonNull::from(&mut raw),
                ),
                "create hardware HEVC encoder",
            )?;
            let session = CFRetained::from_raw(NonNull::new(raw).context("null encoder")?);
            let set = |key, value: &CFType| {
                ok(
                    VTSessionSetProperty(session.as_ref(), key, Some(value)),
                    "configure HEVC",
                )
            };
            set(
                kVTCompressionPropertyKey_RealTime,
                CFBoolean::new(true).as_ref(),
            )?;
            set(
                kVTCompressionPropertyKey_AllowFrameReordering,
                CFBoolean::new(false).as_ref(),
            )?;
            set(
                kVTCompressionPropertyKey_Quality,
                CFNumber::new_f64(quality).as_ref(),
            )?;
            set(
                kVTCompressionPropertyKey_ExpectedFrameRate,
                CFNumber::new_i32(fps as i32).as_ref(),
            )?;
            set(
                kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration,
                CFNumber::new_f64(60.).as_ref(),
            )?;
            set(
                kVTCompressionPropertyKey_MaxKeyFrameInterval,
                CFNumber::new_i32(300).as_ref(),
            )?;
            ok(session.prepare_to_encode_frames(), "prepare encoder")?;
            Ok(Self {
                session,
                width,
                height,
                cached_format: None,
            })
        }
    }
    pub fn encode(&mut self, rgb: &[u8], host_ns: u64, end_ns: u64) -> Result<(Format, Sample)> {
        ensure!(
            rgb.len() == self.width as usize * self.height as usize * 3 && end_ns > host_ns,
            "invalid encoder frame"
        );
        unsafe {
            let attrs = pixel_attributes();
            let mut raw = ptr::null_mut();
            ok(
                CVPixelBufferCreate(
                    None,
                    self.width as usize,
                    self.height as usize,
                    kCVPixelFormatType_32BGRA,
                    Some(attrs.as_ref()),
                    NonNull::from(&mut raw),
                ),
                "create encoder pixels",
            )?;
            let pixel = CFRetained::from_raw(NonNull::new(raw).context("null pixels")?);
            ok(
                CVPixelBufferLockBaseAddress(&pixel, CVPixelBufferLockFlags::empty()),
                "lock encoder pixels",
            )?;
            let base = CVPixelBufferGetBaseAddress(&pixel) as *mut u8;
            let stride = CVPixelBufferGetBytesPerRow(&pixel);
            for y in 0..self.height as usize {
                for x in 0..self.width as usize {
                    let i = (y * self.width as usize + x) * 3;
                    let p = base.add(y * stride + x * 4);
                    ptr::copy_nonoverlapping([rgb[i + 2], rgb[i + 1], rgb[i], 255].as_ptr(), p, 4);
                }
            }
            ok(
                CVPixelBufferUnlockBaseAddress(&pixel, CVPixelBufferLockFlags::empty()),
                "unlock encoder pixels",
            )?;
            self.encode_pixels(&pixel, host_ns, end_ns)
        }
    }
    /// Encodes packed RGB as BT.709 4:2:0 converted here (`yuv420_from_rgb`), for an encoder otherwise fed the
    /// screen's own 4:2:0 frames, so the segment's colour signalling never changes mid-stream.
    pub fn encode_420(&mut self, rgb: &[u8], full: bool, host_ns: u64, end_ns: u64) -> Result<(Format, Sample)> {
        if self.width % 2 == 1 || self.height % 2 == 1 {
            // Never a capture size (`ScreenConfig::size` is even); only odd test frames come here.
            return self.encode(rgb, host_ns, end_ns);
        }
        let pixel = yuv420_from_rgb(rgb, self.width, self.height, full)?;
        // The same rule as capture frames (`untag`): one segment, one colour signalling (review 8 Dec).
        untag(&pixel);
        self.encode_pixels(&pixel, host_ns, end_ns)
    }
    /// Encodes packed RGB as BT.709 4:2:0 converted here (`yuv420_from_rgb`), returning only the sample when the
    /// epoch's format has already been captured.
    pub fn encode_420_sample(&mut self, rgb: &[u8], full: bool, host_ns: u64, end_ns: u64) -> Result<Sample> {
        if self.width % 2 == 1 || self.height % 2 == 1 {
            return self.encode(rgb, host_ns, end_ns).map(|(_, s)| s);
        }
        let pixel = yuv420_from_rgb(rgb, self.width, self.height, full)?;
        untag(&pixel);
        self.encode_pixels_sample(&pixel, host_ns, end_ns)
    }
    /// Encodes a frame already in a pixel buffer of the encoder's size (a camera frame, 32BGRA or the camera's own
    /// 4:2:0), without a copy through RGB.
    pub fn encode_pixels(&mut self, pixel: &CVPixelBuffer, host_ns: u64, end_ns: u64) -> Result<(Format, Sample)> {
        let (format, sample) = self.encode_pixels_inner(pixel, host_ns, end_ns, true)?;
        Ok((format.context("missing HEVC format")?, sample))
    }
    /// Like `encode_pixels`, skipping `Format` cloning on frames 1..N of an epoch whose format is already stored.
    pub fn encode_pixels_sample(&mut self, pixel: &CVPixelBuffer, host_ns: u64, end_ns: u64) -> Result<Sample> {
        let (_, sample) = self.encode_pixels_inner(pixel, host_ns, end_ns, false)?;
        Ok(sample)
    }
    fn encode_pixels_inner(
        &mut self,
        pixel: &CVPixelBuffer,
        host_ns: u64,
        end_ns: u64,
        need_format: bool,
    ) -> Result<(Option<Format>, Sample)> {
        ensure!(end_ns > host_ns, "invalid encoder frame");
        ensure!(
            CVPixelBufferGetWidth(pixel) == self.width as usize && CVPixelBufferGetHeight(pixel) == self.height as usize,
            "encoder frame is {}x{}, the encoder {}x{}",
            CVPixelBufferGetWidth(pixel),
            CVPixelBufferGetHeight(pixel),
            self.width,
            self.height
        );
        let cached_ptr = self
            .cached_format
            .as_ref()
            .map_or(0usize, |(d, _)| (&**d as *const CMFormatDescription) as usize);
        unsafe {
            let (tx, rx) = mpsc::sync_channel(1);
            let block = RcBlock::new(
                move |status: i32, _: VTEncodeInfoFlags, sample: *mut CMSampleBuffer| {
                    let result = (|| -> Result<_> {
                        ok(status, "HEVC encode callback")?;
                        let s = sample.as_ref().context("encoder dropped frame")?;
                        let format = s.format_description().context("missing HEVC format")?;
                        let updated_format = if cached_ptr != 0
                            && (&*format as *const CMFormatDescription) as usize == cached_ptr
                        {
                            None
                        } else {
                            let extracted = extract_format(&format)?;
                            Some((format, extracted))
                        };
                        let buffer = s.data_buffer().context("missing HEVC data")?;
                        let mut bytes = vec![0; buffer.data_length()];
                        ensure!(
                            bytes.len() <= super::MAX_SAMPLE_BYTES,
                            "encoded sample too large"
                        );
                        ok(
                            buffer.copy_data_bytes(
                                0,
                                bytes.len(),
                                NonNull::new(bytes.as_mut_ptr().cast()).unwrap(),
                            ),
                            "copy HEVC sample",
                        )?;
                        let sync = s
                            .sample_attachments_array(false)
                            .and_then(|a| {
                                if a.count() == 0 {
                                    return None;
                                }
                                let d = &*(a.value_at_index(0)
                                    as *const CFDictionary<CFString, CFType>);
                                d.get(kCMSampleAttachmentKey_NotSync.as_ref())
                                    .and_then(|v| {
                                        v.downcast_ref::<CFBoolean>().map(|b| b.as_bool())
                                    })
                            })
                            .unwrap_or(false);
                        Ok((
                            updated_format,
                            Sample {
                                host_ns,
                                end_ns,
                                key: !sync,
                                data: bytes,
                            },
                        ))
                    })()
                    .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(result);
                },
            );
            ok(
                self.session.encode_frame_with_output_handler(
                    pixel,
                    time(host_ns),
                    time(end_ns - host_ns),
                    None,
                    ptr::null_mut(),
                    RcBlock::as_ptr(&block) as *mut _,
                ),
                "submit HEVC frame",
            )?;
            // No reorder/lookahead queue: bounded outstanding native/RGB surfaces.
            ok(
                self.session.complete_frames(time(host_ns)),
                "complete HEVC frame",
            )?;
            let (updated_format, sample) = rx
                .recv_timeout(Duration::from_secs(5))
                .context("HEVC encoder timeout")?
                .map_err(anyhow::Error::msg)?;
            if let Some(updated) = updated_format {
                self.cached_format = Some(updated);
            }
            let format = if need_format {
                self.cached_format.as_ref().map(|(_, f)| f.clone())
            } else {
                None
            };
            Ok((format, sample))
        }
    }
}
impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { self.session.invalidate() }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Pixels {
    None,
    Verify(u32, u32),
    Rgb,
    Bgra,
}
struct PixelTransfer(CFRetained<CVPixelBuffer>);
// SAFETY: sole retained CVPixelBuffer ownership moves from VideoToolbox's decode callback to the caller.
unsafe impl Send for PixelTransfer {}

pub struct Decoder {
    session: CFRetained<VTDecompressionSession>,
    format: CFRetained<CMFormatDescription>,
}
impl Decoder {
    pub fn new(format: &Format) -> Result<Self> {
        Self::new_with_pixel_format(format, kCVPixelFormatType_32BGRA)
    }
    /// Hardware HEVC decoder outputting native bi-planar 4:2:0 (`SCREEN_PIXEL_FORMAT`) IOSurface buffers for
    /// zero-color-conversion transcoding and idle rotation.
    pub fn new_420(format: &Format) -> Result<Self> {
        Self::new_with_pixel_format(format, SCREEN_PIXEL_FORMAT)
    }
    fn new_with_pixel_format(format: &Format, pixel_format: u32) -> Result<Self> {
        unsafe {
            let description = description(format)?;
            let attrs = pixel_attributes_for(pixel_format);
            let mut raw = ptr::null_mut();
            ok(
                VTDecompressionSession::create(
                    None,
                    &description,
                    None,
                    Some(attrs.as_ref()),
                    ptr::null(),
                    NonNull::from(&mut raw),
                ),
                "create HEVC decoder",
            )?;
            Ok(Self {
                session: CFRetained::from_raw(NonNull::new(raw).context("null decoder")?),
                format: description,
            })
        }
    }
    pub fn decode(&mut self, sample: &Sample) -> Result<Vec<u8>> {
        self.decode_inner(sample, Pixels::Rgb)
    }
    /// Decoded BGRA rows, tightly packed (`width * 4` bytes each), for a native encoder input.
    pub fn decode_bgra(&mut self, sample: &Sample) -> Result<Vec<u8>> {
        self.decode_inner(sample, Pixels::Bgra)
    }
    pub fn advance(&mut self, sample: &Sample) -> Result<()> {
        self.decode_inner(sample, Pixels::None)?;
        Ok(())
    }
    /// Verifies that `sample` decodes cleanly to `expected_width`×`expected_height` without copying pixels to CPU RGB.
    pub fn verify(&mut self, sample: &Sample, expected_width: u32, expected_height: u32) -> Result<()> {
        self.decode_inner(sample, Pixels::Verify(expected_width, expected_height))?;
        Ok(())
    }
    /// Decodes `sample` directly into a retained `CVPixelBuffer` (32BGRA) with zero CPU RGB copy, for same-size
    /// transcoding into `Encoder::encode_pixels`.
    pub fn decode_pixel_buffer(&mut self, sample: &Sample) -> Result<CFRetained<CVPixelBuffer>> {
        unsafe {
            let compressed = self.make_compressed_sample(sample)?;
            let (tx, rx) = mpsc::sync_channel(1);
            let block = RcBlock::new(
                move |status: i32,
                      _: VTDecodeInfoFlags,
                      p: *mut CVImageBuffer,
                      _: CMTime,
                      _: CMTime| {
                    let result = (|| -> Result<PixelTransfer> {
                        ok(status, "HEVC decode callback")?;
                        let ptr = NonNull::new(p).context("decoder dropped frame")?;
                        let pixel = CFRetained::retain(ptr);
                        let (w, h) = (CVPixelBufferGetWidth(&pixel), CVPixelBufferGetHeight(&pixel));
                        ensure!(w > 0 && h > 0 && w * h <= 16384 * 16384, "invalid decoded pixels");
                        Ok(PixelTransfer(pixel))
                    })()
                    .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(result);
                },
            );
            ok(
                self.session.decode_frame_with_output_handler(
                    &compressed,
                    VTDecodeFrameFlags::empty(),
                    ptr::null_mut(),
                    RcBlock::as_ptr(&block) as *mut _,
                ),
                "submit HEVC decode",
            )?;
            ok(
                self.session.wait_for_asynchronous_frames(),
                "wait HEVC decode",
            )?;
            rx.recv_timeout(Duration::from_secs(5))
                .context("HEVC decoder timeout")?
                .map(|t| t.0)
                .map_err(anyhow::Error::msg)
        }
    }
    unsafe fn make_compressed_sample(&self, sample: &Sample) -> Result<CFRetained<CMSampleBuffer>> {
        ensure!(
            !sample.data.is_empty() && sample.data.len() <= super::MAX_SAMPLE_BYTES,
            "invalid compressed frame"
        );
        let mut raw = ptr::null_mut();
        ok(
            CMBlockBuffer::create_with_memory_block(
                None,
                ptr::null_mut(),
                sample.data.len(),
                None,
                ptr::null(),
                0,
                sample.data.len(),
                0,
                NonNull::from(&mut raw),
            ),
            "create HEVC block",
        )?;
        let data = CFRetained::from_raw(NonNull::new(raw).context("null data block")?);
        ok(
            CMBlockBuffer::replace_data_bytes(
                NonNull::new(sample.data.as_ptr() as *mut _).unwrap(),
                &data,
                0,
                sample.data.len(),
            ),
            "fill HEVC block",
        )?;
        let timing = CMSampleTimingInfo {
            duration: time(sample.end_ns - sample.host_ns),
            presentationTimeStamp: time(sample.host_ns),
            decodeTimeStamp: time(sample.host_ns),
        };
        let mut raw = ptr::null_mut();
        ok(
            CMSampleBuffer::create_ready(
                None,
                Some(&data),
                Some(&self.format),
                1,
                1,
                &timing,
                1,
                &sample.data.len(),
                NonNull::from(&mut raw),
            ),
            "create HEVC sample",
        )?;
        Ok(CFRetained::from_raw(NonNull::new(raw).context("null sample")?))
    }
    fn decode_inner(&mut self, sample: &Sample, pixels: Pixels) -> Result<Vec<u8>> {
        unsafe {
            let compressed = self.make_compressed_sample(sample)?;
            let (tx, rx) = mpsc::sync_channel(1);
            let block = RcBlock::new(
                move |status: i32,
                      _: VTDecodeInfoFlags,
                      p: *mut CVImageBuffer,
                      _: CMTime,
                      _: CMTime| {
                    let result = (|| -> Result<_> {
                        ok(status, "HEVC decode callback")?;
                        if pixels == Pixels::None {
                            return Ok(Vec::new());
                        }
                        let pixel = p.as_ref().context("decoder dropped frame")?;
                        if let Pixels::Verify(ew, eh) = pixels {
                            let (w, h) = (CVPixelBufferGetWidth(pixel), CVPixelBufferGetHeight(pixel));
                            ensure!(
                                w == ew as usize && h == eh as usize,
                                "archival video verification failed"
                            );
                            return Ok(Vec::new());
                        }
                        ok(
                            CVPixelBufferLockBaseAddress(pixel, CVPixelBufferLockFlags::ReadOnly),
                            "lock decoded pixels",
                        )?;
                        let w = CVPixelBufferGetWidth(pixel);
                        let h = CVPixelBufferGetHeight(pixel);
                        let stride = CVPixelBufferGetBytesPerRow(pixel);
                        let base = CVPixelBufferGetBaseAddress(pixel) as *const u8;
                        let valid = w > 0
                            && h > 0
                            && w * h <= 16384 * 16384
                            && stride >= w * 4
                            && !base.is_null();
                        let mut rgb = vec![];
                        if valid && pixels == Pixels::Bgra {
                            rgb.reserve(w * h * 4);
                            for y in 0..h {
                                rgb.extend_from_slice(std::slice::from_raw_parts(base.add(y * stride), w * 4));
                            }
                        } else if valid {
                            rgb = vec![0u8; w * h * 3];
                            for (y, dst_row) in rgb.chunks_exact_mut(w * 3).enumerate() {
                                let src_row = std::slice::from_raw_parts(base.add(y * stride), w * 4);
                                for (dst, src) in dst_row.chunks_exact_mut(3).zip(src_row.chunks_exact(4)) {
                                    dst[0] = src[2];
                                    dst[1] = src[1];
                                    dst[2] = src[0];
                                }
                            }
                        }
                        CVPixelBufferUnlockBaseAddress(pixel, CVPixelBufferLockFlags::ReadOnly);
                        ensure!(valid, "invalid decoded pixels");
                        Ok(rgb)
                    })()
                    .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(result);
                },
            );
            ok(
                self.session.decode_frame_with_output_handler(
                    &compressed,
                    VTDecodeFrameFlags::empty(),
                    ptr::null_mut(),
                    RcBlock::as_ptr(&block) as *mut _,
                ),
                "submit HEVC decode",
            )?;
            ok(
                self.session.wait_for_asynchronous_frames(),
                "wait HEVC decode",
            )?;
            rx.recv_timeout(Duration::from_secs(5))
                .context("HEVC decoder timeout")?
                .map_err(anyhow::Error::msg)
        }
    }
}
impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { self.session.invalidate() }
    }
}

// The owning ScreenBuffer mutex serializes all access; VideoToolbox sessions may be used on different threads.
unsafe impl Send for Encoder {}

/// Archival video is allowed only on AC after five minutes without input.
/// Unknown power/idle state closes the gate; audio keeps its existing policy.
pub fn maintenance_allowed() -> bool {
    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOPSCopyPowerSourcesInfo() -> *mut CFType;
        fn IOPSGetProvidingPowerSourceType(info: *const CFType) -> *const CFString;
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: i32, event: u32) -> f64;
    }
    unsafe {
        let Some(info) = NonNull::new(IOPSCopyPowerSourcesInfo()) else {
            return false;
        };
        let info = CFRetained::from_raw(info);
        let source = IOPSGetProvidingPowerSourceType(&*info);
        let Some(source) = source.as_ref() else {
            return false;
        };
        let idle = CGEventSourceSecondsSinceLastEventType(0, u32::MAX);
        source.to_string() == "AC Power" && idle.is_finite() && idle >= 300.
    }
}
