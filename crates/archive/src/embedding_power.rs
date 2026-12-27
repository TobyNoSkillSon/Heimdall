//! Live requests prefer Core ML. Only an admitted AC backfill may use the fused Metal path.
use serde_json::{Value, json};

/// Execution backend inside the native worker (`op:"mode"` `"backend"`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Backend {
    /// Metal GPU (MLX BF16): bulk backfills, catch-up bursts, and fallback for shapes outside ANE buckets.
    #[default]
    Gpu,
    /// Apple Neural Engine (Core ML FP16, `CPU_AND_NE`): default for all live work on both battery and AC.
    Ane,
}
impl Backend {
    pub fn as_str(self) -> &'static str {
        match self { Backend::Gpu => "gpu", Backend::Ane => "ane" }
    }
    pub fn parse(s: &str) -> Option<Backend> {
        match s { "gpu" => Some(Backend::Gpu), "ane" => Some(Backend::Ane), _ => None }
    }
}

/// Whether the embedder is serving live archive traffic or a bulk job (backfill, full re-index, Library night job).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Workload {
    /// Live archive recording: ANE default on both battery and AC.
    #[default]
    Live,
    /// Bulk backfill, full re-index, or Library night job: GPU fast mode.
    Bulk,
}

/// The worker's batch shape (`op:"mode"`, `Worker.swift` `Throughput`, `CachePolicy` and `Backend`) plus host-side
/// pacing. A worker starts at `Shape::DEFAULT`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    /// Items per trunk call and the most items one `op:"batch"` request may carry.
    pub rows: usize,
    /// Padded tokens per trunk call.
    pub tokens: usize,
    /// Images per vision-tower call.
    pub vision_rows: usize,
    /// Queue the next trunk group on the GPU before reading the previous one back.
    pub pipelined: bool,
    /// MLX buffer cache cap in MiB during a warm burst (released 2 s after a burst ends).
    pub cache_mb: usize,
    /// Compute backend requested from the worker (`gpu` or `ane`).
    pub backend: Backend,
    /// Host-side 50% duty pacing between consecutive multi-item GPU batches (battery GPU fallback): ignored when the
    /// worker is running on the ANE (which already runs at ~10 W and prefers race-to-idle).
    pub half_duty: bool,
}
impl Shape {
    /// The worker's built-in shape (the shipping one until 12 Dec).
    pub const DEFAULT: Shape = Shape {
        rows: 8, tokens: 8192, vision_rows: 4, pipelined: false, cache_mb: 256, backend: Backend::Gpu, half_duty: false,
    };
    /// True when the fields sent to the worker match (ignoring host-only `half_duty`).
    pub fn worker_matches(&self, other: &Shape) -> bool {
        (self.rows, self.tokens, self.vision_rows, self.pipelined, self.cache_mb, self.backend)
            == (other.rows, other.tokens, other.vision_rows, other.pipelined, other.cache_mb, other.backend)
    }
    /// True when the worker's GPU shape fields match, ignoring backend (used when a worker has no ANE assets and
    /// falls back cleanly from `Backend::Ane` to `Backend::Gpu`).
    pub fn gpu_fields_match(&self, other: &Shape) -> bool {
        (self.rows, self.tokens, self.vision_rows, self.pipelined, self.cache_mb)
            == (other.rows, other.tokens, other.vision_rows, other.pipelined, other.cache_mb)
    }
    /// Whether host-side 50% duty pacing should apply for this active worker shape.
    pub fn paces_gpu(&self) -> bool { self.half_duty && self.backend == Backend::Gpu }
    /// The `op:"mode"` request that sets this shape.
    pub fn request(&self) -> Value {
        let bulk_gpu = self.backend == Backend::Gpu && self.pipelined;
        json!({
            "op": "mode",
            "rows": self.rows,
            "tokens": self.tokens,
            "vision_rows": self.vision_rows,
            "pipelined": self.pipelined,
            "cache_mb": self.cache_mb,
            "backend": self.backend.as_str(),
            "bulk": bulk_gpu,
            "fused_trunk": bulk_gpu,
        })
    }
    /// The shape a worker reports in its `op:"mode"` reply (`throughput`, `cache_limit_bytes`, optional `backend`).
    pub fn from_reply(reply: &Value) -> Option<Shape> {
        let t = &reply["throughput"];
        let n = |k: &str| t[k].as_u64().map(|v| v as usize);
        let cache_mb = reply["cache_limit_bytes"].as_u64().map(|b| (b >> 20) as usize).unwrap_or(Self::DEFAULT.cache_mb);
        let backend = reply["backend"].as_str().and_then(Backend::parse).unwrap_or(Backend::Gpu);
        Some(Shape {
            rows: n("rows")?,
            tokens: n("tokens")?,
            vision_rows: n("vision_rows")?,
            pipelined: t["pipelined"].as_bool()?,
            cache_mb,
            backend,
            half_duty: false,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerMode {
    /// On battery (or the power source is unknown).
    Efficiency,
    /// On the charger (AC Power).
    Speed,
}
pub const EFFICIENCY: Shape = Shape {
    rows: 8, tokens: 8192, vision_rows: 4, pipelined: false, cache_mb: 64, backend: Backend::Ane, half_duty: true,
};
pub const LIVE_AC: Shape = Shape { half_duty: false, ..EFFICIENCY };
pub const SPEED: Shape = Shape {
    rows: 128, tokens: 65536, vision_rows: 16, pipelined: true, cache_mb: 2048, backend: Backend::Gpu, half_duty: false,
};
impl PowerMode {
    pub fn select(self, workload: Workload, live: Shape, bulk: Shape) -> Shape {
        match (self, workload) {
            (Self::Speed, Workload::Bulk) => bulk,
            (Self::Speed, Workload::Live) => Shape { half_duty: false, ..live },
            (Self::Efficiency, _) => live,
        }
    }
    pub fn label(self) -> &'static str {
        match self { PowerMode::Efficiency => "efficiency", PowerMode::Speed => "speed" }
    }
    /// From IOKit's providing power source type: only "AC Power" is the charger.
    pub fn from_source(source: Option<&str>) -> PowerMode {
        if source == Some("AC Power") { PowerMode::Speed } else { PowerMode::Efficiency }
    }
}

/// The mode for the Mac's current power source. Unknown counts as battery.
#[cfg(target_os = "macos")]
pub fn power_mode() -> PowerMode {
    use objc2_core_foundation::{CFRetained, CFString, CFType};
    use std::ptr::NonNull;
    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPSCopyPowerSourcesInfo() -> *mut CFType;
        fn IOPSGetProvidingPowerSourceType(info: *const CFType) -> *const CFString;
    }
    // SAFETY: IOPSCopyPowerSourcesInfo returns a +1 CFTypeRef (or null), owned by `CFRetained`; the providing type is
    // a borrowed CFString that lives as long as `info`, read before `info` drops.
    unsafe {
        let Some(info) = NonNull::new(IOPSCopyPowerSourcesInfo()) else { return PowerMode::Efficiency };
        let info = CFRetained::from_raw(info);
        let source = IOPSGetProvidingPowerSourceType(&*info).as_ref().map(|s| s.to_string());
        PowerMode::from_source(source.as_deref())
    }
}
#[cfg(not(target_os = "macos"))]
pub fn power_mode() -> PowerMode { PowerMode::Efficiency }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_charger_is_speed() {
        assert_eq!(PowerMode::from_source(Some("AC Power")), PowerMode::Speed);
        for other in [Some("Battery Power"), Some("UPS Power"), Some(""), None] {
            assert_eq!(PowerMode::from_source(other), PowerMode::Efficiency, "{other:?}");
        }
    }
    #[test]
    fn fast_mode_requires_both_ac_and_bulk() {
        for workload in [Workload::Live, Workload::Bulk] {
            assert_eq!(PowerMode::Efficiency.select(workload, EFFICIENCY, SPEED), EFFICIENCY);
            assert_eq!(PowerMode::Speed.select(workload, EFFICIENCY, SPEED),
                if workload == Workload::Bulk { SPEED } else { LIVE_AC });
        }
    }
    #[test]
    fn a_shape_round_trips_through_the_worker_reply() {
        for shape in [
            Shape { rows: 32, tokens: 16384, vision_rows: 8, pipelined: true, cache_mb: 2048, backend: Backend::Gpu, half_duty: false },
            Shape { rows: 8, tokens: 8192, vision_rows: 4, pipelined: false, cache_mb: 64, backend: Backend::Ane, half_duty: false },
        ] {
            let mut reply = shape.request();
            reply["throughput"] = reply.clone();
            reply["cache_limit_bytes"] = json!(shape.cache_mb << 20);
            assert_eq!(Shape::from_reply(&reply), Some(shape));
        }
        // An older worker that omits `backend` parses as Gpu.
        let legacy = json!({"throughput":{"rows":8,"tokens":8192,"vision_rows":4,"pipelined":false},"cache_limit_bytes":256<<20});
        assert_eq!(Shape::from_reply(&legacy), Some(Shape::DEFAULT));
        assert_eq!(Shape::from_reply(&json!({"id":1})), None, "an older worker reports no shape");
    }
    #[test]
    fn all_shipped_shapes_lie_inside_the_worker_bounds() {
        // The worker clamps an out-of-bounds shape and the host then treats it as refused until a restart.
        let swift = include_str!("../embedding/native/Sources/EmbeddingWorker/Worker.swift");
        for bound in ["static let maxRows = 128", "static let maxTokens = 65536", "static let maxVisionRows = 16",
                      "tokens: min(max(tokens, 8192), Self.maxTokens)", "max(0, min(mb, 4096)) << 20"] {
            assert!(swift.contains(bound), "Worker.swift Throughput bound changed: {bound}");
        }
        for shape in [EFFICIENCY, LIVE_AC, SPEED] {
            assert!((1..=128).contains(&shape.rows) && (8192..=65536).contains(&shape.tokens)
                    && (1..=16).contains(&shape.vision_rows) && shape.cache_mb <= 4096, "{shape:?}");
        }
        assert_eq!(EFFICIENCY.backend, Backend::Ane);
        assert!(EFFICIENCY.half_duty && !EFFICIENCY.paces_gpu(), "ANE does not sleep; GPU fallback inherits half_duty");
        assert!(Shape { backend: Backend::Gpu, ..EFFICIENCY }.paces_gpu());
        assert!(!Shape { backend: Backend::Gpu, ..LIVE_AC }.paces_gpu(), "AC GPU fallback does not sleep");
        assert!(!SPEED.half_duty && SPEED.backend == Backend::Gpu && SPEED.pipelined);
        assert!(SPEED.rows > EFFICIENCY.rows && SPEED.cache_mb > EFFICIENCY.cache_mb);
    }
    #[test]
    fn the_worker_default_matches_the_swift_throughput_default() {
        let swift = include_str!("../embedding/native/Sources/EmbeddingWorker/Worker.swift");
        for field in ["var rows = 8", "var tokens = 8192", "var vision_rows = 4", "var pipelined = false", "static let defaultBytes = 256 << 20"] {
            assert!(swift.contains(field), "Worker.swift Throughput default changed: {field}");
        }
        assert_eq!(Shape::DEFAULT, Shape { rows: 8, tokens: 8192, vision_rows: 4, pipelined: false, cache_mb: 256, backend: Backend::Gpu, half_duty: false });
    }
}
