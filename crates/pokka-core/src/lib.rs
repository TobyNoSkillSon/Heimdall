pub mod chunking;
pub mod config;
pub mod flow;
pub mod frontend;
pub mod language;
pub mod mimi;
pub mod model;
pub mod normalizer;
pub mod ops;
mod pool;
pub mod pos_tagger;
mod readings;
pub mod safetensors;
mod sampling;
pub mod transformer;
pub mod vocos;
#[cfg(any(feature = "wgpu-gpu", feature = "wgpu-web"))]
pub mod wgpu_backend;

pub use config::BundleConfig;
pub use frontend::{apply_edge_fade, trim_chunk_silence, PokkaFrontend, StreamSilenceTrimmer};
pub use model::{GenParams, GenStats, PokkaModel};
#[cfg(any(feature = "wgpu-gpu", feature = "wgpu-web"))]
pub use wgpu_backend::WgpuEngine;

#[cfg(all(
    any(feature = "metal", feature = "wgpu-gpu"),
    target_os = "macos",
    target_arch = "aarch64"
))]
mod metal_backend;
#[cfg(all(
    any(feature = "metal", feature = "wgpu-gpu"),
    target_os = "macos",
    target_arch = "aarch64"
))]
pub use metal_backend::{MetalEngine, NaxPolicy};

/// Ask the platform allocator to return empty pages to the OS (`phys_footprint` relief).
#[inline]
pub fn release_unused_heap() {
    #[cfg(target_os = "macos")]
    unsafe {
        extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        malloc_zone_pressure_relief(std::ptr::null_mut(), usize::MAX);
    }
}
