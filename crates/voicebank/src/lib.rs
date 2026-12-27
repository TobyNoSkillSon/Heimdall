//! Voice bank: short English lines generated ahead of time so Heimdall can answer at the end of Toby's turn
//! by playing a stored clip instead of synthesizing, plus the durable store of every voice clip Heimdall
//! generates (bank takes, agent speech) as training data for a later small speech model.
//!
//! Playback never synthesizes. Bank takes are generated only by the background fill job ([`fill`]); agent
//! replies are kept as they are spoken. Bank generation goes through one [`Generator`]
//! interface, so a new speech model is one new backend plus a refill.
pub mod acks;
pub mod ack_gate;
pub mod fill;
pub mod drama3;
pub mod lines;
pub mod import;
pub mod store;

pub use fill::{next_missing, tick, tick_languages, Conditions, Missing, Tick, TAKES};
pub use lines::{Line, LineSet, NONE};
pub use store::{ClipMeta, Origin, Store, Stored};

use anyhow::Result;
use serde_json::Value;

/// The interface every speech model implements for the bank: text in a voice → audio.
pub trait Generator: Send {
    /// Stable identity of the model (weights and version). Bank clips are looked up by it, so a different
    /// model never plays another model's takes; swapping models means a new id and a refill.
    fn id(&self) -> String;
    /// Everything else that shapes the output (steps, speed, language, backend), stored with each clip.
    fn settings(&self) -> Value;
    fn synthesize(&mut self, text: &str, voice: &str, cancel: &dyn Fn() -> bool) -> Result<speak::Audio>;
    /// The language (`en`, `pl`) of the following takes, set before each one. A generator that cannot speak and
    /// check a language refuses it; by default the bank is English only.
    fn set_language(&mut self, language: &str) -> Result<()> {
        anyhow::ensure!(language == "en", "{} fills English bank lines only, not {language}", self.id());
        Ok(())
    }
    /// The delivery direction of the following take (an ack variant's "crisp and urgent"), or none for plain
    /// speech; set before each take. A generator without delivery control refuses a direction.
    fn set_direction(&mut self, direction: Option<&str>) -> Result<()> {
        anyhow::ensure!(direction.is_none(), "{} cannot take a delivery direction", self.id());
        Ok(())
    }
}

/// Export a single reported take. Never infer a source archive or choose the
/// most recent clip on the caller's behalf.
pub fn flag_mini_cli(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::path::PathBuf;
    let root = PathBuf::from(args.next().context("archive root required")?);
    let id: i64 = args.next().context("clip id required")?.parse()?;
    let dest = PathBuf::from(args.next().context("new directory required")?);
    anyhow::ensure!(id > 0 && args.next().is_none(), "expected ARCHIVE_ROOT CLIP_ID NEW_DIRECTORY");
    import::ensure_lab_path(&dest)?;
    Store::flag_mini(&root, id, &dest)
}
