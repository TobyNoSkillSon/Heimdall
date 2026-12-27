#![allow(dead_code)]
//! Shared decider model-directory lookup for the opt-in model integration tests.
use std::path::PathBuf;

pub fn models() -> PathBuf {
    std::env::var_os("HEIMDALL_DECIDE_MODELS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../models/decide"))
}
