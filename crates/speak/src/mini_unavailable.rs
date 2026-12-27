//! Public edition compatibility for the shared speech queue. No worker or model access.
use crate::voice::StreamingVoice;
use anyhow::{Result, bail};
use std::path::Path;

pub fn configure(_: &Path, _: bool) {}
pub fn is_unavailable() -> bool { true }
pub struct Mini<'a>(pub &'a Path);
pub struct RecordingMini<'a>(pub Mini<'a>, pub Vec<String>);

impl StreamingVoice for Mini<'_> {
    fn stream_sentence(
        &mut self,
        _: &str,
        _: &dyn Fn() -> bool,
        _: &mut dyn FnMut(&[f32], u32) -> Result<()>,
    ) -> Result<()> {
        bail!("personal speech runtime unavailable")
    }
}

impl StreamingVoice for RecordingMini<'_> {
    fn stream_sentence(
        &mut self,
        text: &str,
        cancel: &dyn Fn() -> bool,
        emit: &mut dyn FnMut(&[f32], u32) -> Result<()>,
    ) -> Result<()> {
        self.0.stream_sentence(text, cancel, emit)
    }
}

#[test]
fn public_build_cannot_start_personal_speech() {
    let dir = tempfile::tempdir().unwrap();
    let service = crate::drama3::Service::new(dir.path().into());
    service.configure(true);
    assert!(!service.wanted());
    assert!(!service.ready());
    let mut mini = Mini(dir.path());
    assert!(mini.stream_sentence("test", &|| false, &mut |_, _| panic!("unexpected audio")).is_err());
}
