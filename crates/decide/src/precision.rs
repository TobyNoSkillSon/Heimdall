//! Personal models retain their precision fallback order. Public V11 is
//! reserved until the approved runtime and checkpoint can ship together.
//!
//! The app holds one decider instance (the send worker's d1 owner, `app::pipeline::send_worker`): the memory shown per
//! precision is one instance's. A swap destroys the old instance before the new one loads, so the two never overlap.

use serde::{Deserialize, Serialize};
use std::path::Path;

/// 16-bit (BF16, the trained checkpoint), 8-bit or 4-bit (MLX affine group-64 quantization of the text trunk's linear
/// layers; embedding and head stay BF16).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Precision {
    #[serde(rename = "16bit")]
    Bf16,
    #[serde(rename = "8bit")]
    Int8,
    /// The default (Toby, 30 Oct 02:59).
    #[default]
    #[serde(rename = "4bit")]
    Int4,
}

/// Measured bytes on disk of each folder (the sum of its files in `scripts/models.lock.json`): V6 (4 Nov), V5 (30 Oct).
/// V6's calibration.json is 110 bytes longer; the weights are the same size (same architecture).
const DISK: [[u64; 3]; 6] = [[3_854_334_716, 2_100_954_844, 1_367_819_592], [3_854_334_606, 2_100_954_734, 1_367_819_482], [DISK_V7[0], DISK_V7[1], DISK_V7[2]], DISK_V8, [DISK_V9; 3], [335224718; 3]];
// Measured in the Rust engine (30 Oct, crates/decide/engine-v5/README.md) on V5: the MLX peak of one instance during a
// ~1,850-token decision (resident after load: 3.46 / 2.08 / 1.35 GB). V6 has V5's architecture and tensor sizes (its night pass measured
// the same peaks for both in Python, runs/v6/report.json), so the same figures hold.
/// Decider V7 (15 Nov): measured from its files (crates/decide/scripts/models.lock.json).
const DISK_V7: [u64; 3] = [3854334826, 2100954954, 1367819702];
/// Decider V8 (4 Dec 2026), 4-bit only: its 4-bit folder measured from its files; the 8-bit and 16-bit picks, which do
/// not ship, show V7's sizes (same architecture and tensors).
const DISK_V8: [u64; 3] = [DISK_V7[0], DISK_V7[1], 1367819811];
/// Decider V9 mmBERT (7 Dec 2026): one 16-bit folder for every precision, measured from its files
/// (crates/decide/scripts/models.lock.json).
const DISK_V9: u64 = 636_249_157;
const PEAK: [u64; 3] = [4_160_000_000, 3_080_000_000, 2_350_000_000];
// [night1208-ui] Decider V9's memory (bug note 2026-12-07T14-57-40): V9 always runs its one 16-bit folder, so it has one
// figure, not the d1-2B deciders' per-precision PEAK.
/// Peak memory of one Decider V9 mmBERT instance while it loads and decides full 3,584-token windows: measured 8 Dec
/// 2026 as the peak memory footprint (`/usr/bin/time -l`) of `tests/v9_load.rs`, which loads V9 from
/// models/decide, warms it up and decides five full windows, a suggest and a command check: 2,038,793,728 bytes, less
/// 2.0 MB for the same test binary loading nothing. It includes the load's transient, so it is an upper bound.
pub const PEAK_V9: u64 = 2_037_000_000;

impl Precision {
    /// Largest first, as the menu and Setup list them.
    pub const ALL: [Precision; 3] = [Precision::Bf16, Precision::Int8, Precision::Int4];
    pub const DEFAULT: Precision = Precision::Int4;

    fn index(self) -> usize {
        self as usize
    }
    /// "16-bit", "8-bit", "4-bit".
    pub fn label(self) -> &'static str {
        ["16-bit", "8-bit", "4-bit"][self.index()]
    }
    /// Its name in settings files and actions.
    pub fn key(self) -> &'static str {
        ["16bit", "8bit", "4bit"][self.index()]
    }
    pub fn from_key(key: &str) -> Option<Precision> {
        Precision::ALL.into_iter().find(|p| p.key() == key)
    }
    /// Peak memory of one instance while it decides (measured): what the menu and Setup show as its memory.
    pub fn memory_bytes(self) -> u64 {
        PEAK[self.index()]
    }
    /// The others, nearest first: by memory, so a missing 8-bit falls to the 4-bit before the 16-bit.
    fn nearest(self) -> Vec<Precision> {
        let mut others: Vec<Precision> = Precision::ALL.into_iter().filter(|p| *p != self).collect();
        others.sort_by_key(|p| p.memory_bytes().abs_diff(self.memory_bytes()));
        others
    }
}

/// Personal versions retain their stable indices. Only personal T3 can select the native V11 runtime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum DeciderModel {
    #[serde(rename = "v6")]
    V6,
    #[serde(rename = "v5")]
    V5,
    /// Decider V7, the rollback: V6 fine-tuned on Toby's real-use moments (lab/decider-v7). Same architecture, questions
    /// and prompt.
    #[serde(rename = "v7")]
    V7,
    /// Decider V8, the rollback since 7 Dec 2026: V7 fine-tuned further (lab/decider-v8), shipped in 4-bit only.
    #[serde(rename = "v8")]
    V8,
    /// Decider V9 mmBERT, the default since 7 Dec 2026 (Toby, 13:52: "let's swap in the mmBERT, let's run it as the
    /// Decider"): an mmBERT-base encoder (307M) with one head per question, trained on labels only
    /// (lab/decider-v9-small, step 1,600). One 16-bit folder answers every precision; it reads about 3,500 tokens of
    /// conversation (`send::WINDOW_V9`) where the d1-2B deciders read 2,000. V8 stays a `decider_model` setting away.
    #[default]
    #[serde(rename = "v9")]
    V9,
    #[serde(rename = "v10")]
    V10,
    #[serde(rename = "v11")]
    V11,
    #[serde(rename = "v13")]
    V13,
}

impl DeciderModel {
    /// Personal versions, in index order (each variant's index never changes; the default does).
    pub const ALL: [DeciderModel; 6] = [DeciderModel::V6, DeciderModel::V5, DeciderModel::V7, DeciderModel::V8, DeciderModel::V9, DeciderModel::V10];
    pub const DEFAULT: DeciderModel = DeciderModel::V9;
    /// The order a missing one falls back in (after the chosen one): V7, V6, V5, then V8. A missing V8 falls back to its
    /// rollback V7, a missing V7 to V6 and a missing V6 to V5, as before V8.
    /// A missing V9 falls back to V8 first (`fallbacks`), the others as before V9.
    const FALLBACK: [DeciderModel; 5] = [DeciderModel::V7, DeciderModel::V6, DeciderModel::V5, DeciderModel::V8, DeciderModel::V9];

    /// The versions tried after this one when its folder is missing: V9 falls back to its rollback V8, then the rest.
    fn fallbacks(self) -> Vec<DeciderModel> {
        if self == Self::V13 { return if cfg!(feature = "t3native") { vec![Self::V11, Self::V10, Self::V9] } else { vec![] }; }
        if self == Self::V11 { return if cfg!(feature = "t3native") { vec![Self::V10] } else { vec![] }; }
        if self == Self::V10 { return vec![Self::V9, Self::V8, Self::V7, Self::V6, Self::V5]; }
        let lead = (self == DeciderModel::V9).then_some(DeciderModel::V8);
        lead.into_iter().chain(Self::FALLBACK).filter(|m| *m != self).fold(vec![], |mut v, m| { if !v.contains(&m) { v.push(m); } v })
    }

    fn index(self) -> usize {
        self as usize
    }
    /// Its name in settings files: "v6", "v5".
    pub fn key(self) -> &'static str {
        ["v6", "v5", "v7", "v8", "v9", "v10", "v11", "v13"][self.index()]
    }
    pub fn from_key(key: &str) -> Option<DeciderModel> {
        if key == "v13" { return Some(Self::V13); }
        if cfg!(feature = "t3native") && key == "v11" { return Some(Self::V11); }
        DeciderModel::ALL.into_iter().find(|m| m.key() == key)
    }
    /// "Decider V6", "Decider V5".
    pub fn label(self) -> &'static str {
        if cfg!(feature = "t3native") && self == Self::V11 { return "Decider V11 mmBERT"; }
        ["Decider V6", "Decider V5", "Decider V7", "Decider V8", "Decider V9 mmBERT", "Decider V10 mmBERT INT8", "Decider V11", "Decider V13 mmBERT"][self.index()]
    }
    /// Decider V9/V10/V11/V13 mmBERT (an encoder with heads) rather than a d1-2B decider: the window and the fit differ
    /// (`send::Window`).
    pub fn is_encoder(self) -> bool {
        matches!(self, Self::V9 | Self::V10 | Self::V11 | Self::V13)
    }
    /// Whether the app asks this decider the `tab_switch` question over Ego Lite's open tabs (`crate::tabs`, bug note
    /// 2026-11-07T04-49-37). False for every shipped decider, so nothing changes for them: no tab is read and the wake
    /// request stays byte-identical. V7 and V8 did learn the question from synthetic rows (V8 4-bit 98.7% on its 233
    /// test rows, runs/v8-test/report.json), but turning it on for one of them is Toby's call; the next decider round
    /// trained on `lab/decider-tabs` declares it here.
    pub fn reads_tabs(self) -> bool {
        match self {
            DeciderModel::V5 | DeciderModel::V6 | DeciderModel::V7 | DeciderModel::V8 | DeciderModel::V9 | DeciderModel::V10 | DeciderModel::V11 | DeciderModel::V13 => false,
        }
    }
}

/// One decider folder: a version in a precision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Pick {
    pub model: DeciderModel,
    pub precision: Precision,
}

impl Pick {
    /// V9 mmBERT (its one folder; the 4-bit precision setting names it too).
    pub const DEFAULT: Pick = Pick { model: DeciderModel::DEFAULT, precision: Precision::DEFAULT };

    pub const fn new(model: DeciderModel, precision: Precision) -> Self {
        Self { model, precision }
    }
    /// The checkpoint folder, relative to the decide models folder.
    pub fn folder(self) -> &'static str {
        if self.model == DeciderModel::V13 { return "d1/mmbert-heimdall-v13"; }
        if self.model == DeciderModel::V11 { return "d1/mmbert-heimdall-v11"; }
        const FOLDERS: [[&str; 3]; 6] = [
            ["d1/d1-2B-heimdall-v6", "d1/d1-2B-heimdall-v6-8bit", "d1/d1-2B-heimdall-v6-4bit"],
            ["d1/d1-2B-heimdall-v5", "d1/d1-2B-heimdall-v5-8bit", "d1/d1-2B-heimdall-v5-4bit"],
            ["d1/d1-2B-heimdall-v7", "d1/d1-2B-heimdall-v7-8bit", "d1/d1-2B-heimdall-v7-4bit"],
            // 4-bit only: the 8-bit and 16-bit names never ship (`ships`), so those picks resolve to the 4-bit.
            ["d1/d1-2B-heimdall-v8", "d1/d1-2B-heimdall-v8-8bit", "d1/d1-2B-heimdall-v8-4bit"],
            // One 16-bit folder for every precision (it is as fast as 4-bit and scores the same, 7 Dec 2026).
            ["d1/mmbert-heimdall-v9", "d1/mmbert-heimdall-v9", "d1/mmbert-heimdall-v9"],
            ["d1/mmbert-heimdall-v10"; 3],
        ];
        FOLDERS[self.model.index()][self.precision.index()]
    }
    /// The folder's own name: "d1-2B-heimdall-v6-4bit".
    pub fn name(self) -> &'static str {
        self.folder().rsplit('/').next().unwrap_or_default()
    }
    /// "V6 4-bit": what the menu's swap reasons name.
    pub fn label(self) -> String {
        if self.model.is_encoder() {
            return self.model.label().trim_start_matches("Decider ").into();
        }
        format!("{} {}", self.model.label().trim_start_matches("Decider "), self.precision.label())
    }
    /// The decider as the log names it once it loads: "d1-2B-heimdall-v6-4bit (Decider V6, 4-bit)".
    pub fn describe(self) -> String {
        if self.model == DeciderModel::V13 { return format!("{} (W8A8-hybrid3)", self.name()); }
        if self.model == DeciderModel::V11 { return format!("{} ({})", self.name(), self.model.label()); }
        if self.model == DeciderModel::V10 { return format!("{} (W8A8-hybrid3)", self.name()); }
        let precision = if self.model.is_encoder() { Precision::Bf16 } else { self.precision };
        format!("{} ({}, {})", self.name(), self.model.label(), precision.label())
    }
    /// [night1208-ui] One instance's peak memory while it decides: V9's one figure (`PEAK_V9`, whatever the precision
    /// setting), the d1-2B deciders' per precision (`Precision::memory_bytes`).
    pub fn memory_bytes(self) -> u64 {
        if self.model == DeciderModel::V13 { return 182_000_000; }
        if self.model == DeciderModel::V11 { return 0; }
        if self.model == DeciderModel::V10 { return 182_000_000; }
        if self.model.is_encoder() { PEAK_V9 } else { self.precision.memory_bytes() }
    }
    /// Measured bytes on disk.
    pub fn disk_bytes(self) -> u64 {
        if self.model == DeciderModel::V13 { return 335_188_729; }
        if self.model == DeciderModel::V11 { return 0; }
        DISK[self.model.index()][self.precision.index()]
    }
    /// Whether the personal bundle ships this folder: every precision of V7; V8 in 4-bit only (Toby, 4 Dec 2026: "for
    /// use we will only use 4 bit versions"); V6 at 16 and 8 bits, the public edition's 16- and 8-bit downloads. V5
    /// and V6 4-bit no longer ship (their weights were deleted on Toby's yes, 5 Dec 2026: "All 39"): a setting that
    /// names them runs the nearest present folder (`resolve`), and the menu greys their precision out.
    pub fn ships(self) -> bool {
        match self.model {
            DeciderModel::V9 | DeciderModel::V10 | DeciderModel::V13 => true,
            DeciderModel::V8 => self.precision == Precision::Int4,
            DeciderModel::V7 => true,
            DeciderModel::V6 => self.precision != Precision::Int4,
            DeciderModel::V5 => false,
            DeciderModel::V11 => cfg!(feature = "t3native"),
        }
    }
}

/// Whether a decider's checkpoint is complete in `models` (the decide models folder).
pub fn present(models: &Path, p: Pick) -> bool {
    let dir = models.join(p.folder());
    if p.model == DeciderModel::V13 {
        return ["emb.bin", "trunk.bin", "layout.json", "manifest.json", "tokenizer.json", "calibration.json", "config.json"]
            .iter()
            .all(|f| dir.join(f).is_file())
            && models.join("runtime-v13/libd1v13_engine.dylib").is_file();
    }
    if p.model == DeciderModel::V11 {
        return cfg!(feature = "t3native")
            && ["emb.bin", "trunk.bin", "layout.json", "manifest.json", "tokenizer.json"].iter().all(|f| dir.join(f).is_file())
            && models.join("runtime-v11/libd1v11_engine.dylib").is_file()
            && ["libmmbert_nax.dylib", "mmbert_nax.metallib"].iter().all(|f| models.join("runtime-v10").join(f).is_file());
    }
    if p.model == DeciderModel::V10 {
        return ["config.json","tokenizer.json","mmbert_v10_nax_i8.json","mmbert_v10_emb_i8.bin","mmbert_v10_trunk_i8.bin"].iter().all(|f|dir.join(f).is_file())
            && ["libd1v10_engine.dylib","libmmbert_nax.dylib","mmbert_nax.metallib"].iter().all(|f|models.join("runtime-v10").join(f).is_file());
    }
    ["config.json", "tokenizer.json", "model.safetensors"].iter().all(|f| dir.join(f).is_file())
}

/// What loads for a choice: the chosen folder when it is here, else the chosen version's nearest present precision,
/// else the same search in the other versions (`DeciderModel::FALLBACK`; V8 missing: V7 runs, and `reason` says so). Nothing present: the chosen
/// one, so the load fails with its own reason.
///
/// Falling back rather than failing (4 Nov): a decider that does not load leaves Heimdall deaf to its name ("Commands
/// and replies are off"), while V5 is the decider that ran until today; the log line and the menu name what runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub chosen: Pick,
    pub used: Pick,
}

impl Resolved {
    /// Another precision loads in the chosen one's place (the menu lights it).
    pub fn precision_fell_back(&self) -> bool {
        self.chosen.precision != self.used.precision
    }
    /// The other version loads (the chosen one has no folder here).
    pub fn model_fell_back(&self) -> bool {
        self.chosen.model != self.used.model
    }
    /// Why another folder loads, for the log and the menu; None when the chosen one does.
    pub fn reason(&self) -> Option<String> {
        (self.chosen != self.used).then(|| format!("{} is not on this Mac; {} loads in its place", self.chosen.name(), self.used.name()))
    }
}

pub fn resolve(chosen: Pick, present: impl Fn(Pick) -> bool) -> Resolved {
    if !cfg!(feature = "t3native") && matches!(chosen.model, DeciderModel::V11 | DeciderModel::V13) { return Resolved { chosen, used: chosen }; }
    let models = std::iter::once(chosen.model).chain(chosen.model.fallbacks());
    let used = models
        .flat_map(|m| std::iter::once(chosen.precision).chain(chosen.precision.nearest()).map(move |p| Pick::new(m, p)))
        .find(|p| present(*p))
        .unwrap_or(chosen);
    Resolved { chosen, used }
}

/// "Decider V6": the version the folder names (`send_v3::version`).
pub fn version_label(p: Pick) -> String {
    if p.model.is_encoder() {
        return p.model.label().into();
    }
    match crate::send_v3::version(Path::new(p.folder())) {
        Some(v) => format!("Decider V{v}"),
        None => "Decider".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "t3native")]
    #[test]
    fn v11_requires_complete_native_bundle_and_is_opt_in() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let pick = Pick::new(DeciderModel::V11, Precision::Int4);
        let mut files = ["emb.bin", "trunk.bin", "layout.json", "manifest.json", "tokenizer.json"]
            .map(|name| root.join("d1/mmbert-heimdall-v11").join(name)).to_vec();
        files.extend(["runtime-v11/libd1v11_engine.dylib", "runtime-v10/libmmbert_nax.dylib", "runtime-v10/mmbert_nax.metallib"].map(|name| root.join(name)));
        for f in &files {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, []).unwrap();
        }
        assert!(pick.ships() && present(root, pick));
        for f in files {
            std::fs::remove_file(&f).unwrap();
            assert!(!present(root, pick), "missing {}", f.display());
            std::fs::write(f, []).unwrap();
        }
        let old = Pick::new(DeciderModel::V10, Precision::Int8);
        assert_eq!(resolve(old, |p| p.model == pick.model).used, old);
        let fallback = resolve(pick, |p| p.model == old.model);
        assert_eq!(fallback.used.model, old.model);
        assert!(fallback.reason().unwrap().contains("mmbert-heimdall-v10"));
        assert_eq!(version_label(pick), "Decider V11 mmBERT");
    }

    #[cfg(not(feature = "t3native"))]
    #[test]
    fn public_v11_never_falls_back_to_personal_checkpoints() {
        for p in Precision::ALL {
            let pick = Pick::new(DeciderModel::V11, p);
            assert_eq!(resolve(pick, |_| panic!("no legacy search")).used, pick);
            assert!(!pick.ships() && !present(Path::new("."), pick));
            assert_eq!(pick.model.key(), "v11");
        }
    }

    #[test]
    fn three_precisions_default_4_bit() {
        assert_eq!(Precision::default(), Precision::Int4);
        assert_eq!(Precision::DEFAULT, Precision::Int4);
        assert_eq!(Precision::ALL.map(Precision::label), ["16-bit", "8-bit", "4-bit"]);
        for p in Precision::ALL {
            assert_eq!(Precision::from_key(p.key()), Some(p));
            assert_eq!(serde_json::to_string(&p).unwrap(), format!("\"{}\"", p.key()));
        }
        assert!(Precision::Int4.memory_bytes() < Precision::Int8.memory_bytes() && Precision::Int8.memory_bytes() < Precision::Bf16.memory_bytes());
    }

    /// Toby, 7 Dec 2026 13:52 ("let's swap in the mmBERT, let's run it as the Decider"): V9 mmBERT by default, one
    /// folder for every precision; V8 (the rollback), V7, V6 and V5 a setting away, each in its folders.
    #[test]
    fn v9_mmbert_is_the_default_and_v8_v7_v6_and_v5_are_a_setting_away_with_their_folders() {
        assert_eq!(DeciderModel::default(), DeciderModel::V9);
        assert_eq!(DeciderModel::DEFAULT, DeciderModel::V9);
        assert_eq!(Pick::DEFAULT, Pick::new(DeciderModel::V9, Precision::Int4));
        assert_eq!(Pick::default(), Pick::DEFAULT, "the derived Default agrees with the constant");
        assert_eq!(Pick::DEFAULT.folder(), "d1/mmbert-heimdall-v9");
        for p in Precision::ALL {
            let v9 = Pick::new(DeciderModel::V9, p);
            assert_eq!(v9.folder(), "d1/mmbert-heimdall-v9", "one folder for every precision");
            assert!(v9.ships());
            assert_eq!(v9.label(), "V9 mmBERT");
            assert_eq!(v9.describe(), "mmbert-heimdall-v9 (Decider V9 mmBERT, 16-bit)");
            assert_eq!(version_label(v9), "Decider V9 mmBERT");
        }
        assert!(DeciderModel::V9.is_encoder() && !DeciderModel::V8.is_encoder());
        for key in ["v5", "v6", "v7", "v8", "v9", "v10"] {
            assert_eq!(DeciderModel::from_key(key).map(DeciderModel::key), Some(key));
        }
        assert_eq!(DeciderModel::from_key("v11"), cfg!(feature = "t3native").then_some(DeciderModel::V11));
        assert_eq!(serde_json::to_string(&DeciderModel::V9).unwrap(), "\"v9\"");
        assert_eq!(serde_json::to_string(&DeciderModel::V8).unwrap(), "\"v8\"");
        assert!(Pick::new(DeciderModel::V8, Precision::Int4).ships() && Pick::new(DeciderModel::V7, Precision::Bf16).ships());
        assert!(!Pick::new(DeciderModel::V8, Precision::Int8).ships() && !Pick::new(DeciderModel::V8, Precision::Bf16).ships(), "V8 is 4-bit only");
        assert_eq!(Pick::new(DeciderModel::V6, Precision::Bf16).folder(), crate::DEFAULT_MODEL, "16-bit V6 is the trained checkpoint");
        for (m, n) in [(DeciderModel::V6, 6), (DeciderModel::V5, 5), (DeciderModel::V7, 7), (DeciderModel::V8, 8)] {
            for p in Precision::ALL {
                let pick = Pick::new(m, p);
                assert_eq!(crate::send_v3::version(Path::new(pick.folder())), Some(n));
                assert_eq!(version_label(pick), m.label());
                assert!(pick.folder().ends_with(pick.name()));
            }
        }
        assert_eq!(Pick::new(DeciderModel::V8, Precision::Int4).describe(), "d1-2B-heimdall-v8-4bit (Decider V8, 4-bit)");
        assert_eq!(Pick::new(DeciderModel::V5, Precision::Bf16).label(), "V5 16-bit");
    }

    /// V9 missing (a bundle from before it, a deleted folder): its rollback V8 4-bit runs, and the reason says so.
    #[test]
    fn a_missing_v9_falls_back_to_v8() {
        use DeciderModel::*;
        use Precision::*;
        let r = resolve(Pick::DEFAULT, |p| p.model != V9 && p.ships());
        assert_eq!(r.used, Pick::new(V8, Int4));
        assert!(r.model_fell_back());
        assert_eq!(r.reason().as_deref(), Some("mmbert-heimdall-v9 is not on this Mac; d1-2B-heimdall-v8-4bit loads in its place"));
        assert_eq!(resolve(Pick::new(V9, Bf16), |p| p.model == V7).used, Pick::new(V7, Bf16), "no V8 either: V7");
        let r = resolve(Pick::new(V9, Bf16), Pick::ships);
        assert_eq!((r.used, r.reason()), (Pick::new(V9, Bf16), None), "any precision setting runs its one folder, nothing said");
    }

    /// The disk sizes are the lock's: the sum of each shipped folder's files (so the menu and Setup show what ships).
    /// A folder that does not ship (V8 at 8 and 16 bits) has no row in the lock.
    #[test]
    fn disk_sizes_are_the_locks() {
        let lock: serde_json::Value = serde_json::from_str(include_str!("../scripts/models.lock.json")).unwrap();
        let v10: serde_json::Value = serde_json::from_str(include_str!("../scripts/runtime-v10.lock.json")).unwrap();
        for m in DeciderModel::ALL {
            let lock = if m==DeciderModel::V10 { &v10 } else { &lock };
            for p in Precision::ALL {
                let pick = Pick::new(m, p);
                let prefix = format!("{}/", pick.folder());
                let rows: Vec<&serde_json::Value> = lock["files"].as_array().unwrap().iter().filter(|r| r["path"].as_str().unwrap().starts_with(&prefix)).collect();
                if !pick.ships() {
                    // No row (V8 at 8 and 16 bits), or rows kept for provenance that the bundle skips (V5, V6 4-bit):
                    // a bundle that required them failed once their weights were deleted (5 Dec 2026).
                    assert!(rows.iter().all(|r| r["bundle"] == false), "{prefix} does not ship");
                    continue;
                }
                assert_eq!(rows.len(), if m==DeciderModel::V10 {6} else {5}, "{prefix}: config, tokenizer, tokenizer_config, calibration, weights");
                assert!(rows.iter().all(|r| r["bundle"] == true), "{prefix} ships");
                assert_eq!(rows.iter().map(|r| r["bytes"].as_u64().unwrap()).sum::<u64>(), pick.disk_bytes(), "{prefix}");
            }
        }
    }

    #[test]
    fn a_missing_folder_falls_back_to_the_nearest_present_one() {
        use Precision::*;
        let v6 = |p| Pick::new(DeciderModel::V6, p);
        let only = |set: &'static [Precision]| move |p: Pick| p.model == DeciderModel::V6 && set.contains(&p.precision);
        assert_eq!(resolve(v6(Int4), only(&[Bf16, Int8, Int4])).used, v6(Int4));
        assert_eq!(resolve(v6(Int4), only(&[Bf16, Int8])).used, v6(Int8));
        assert_eq!(resolve(v6(Int8), only(&[Bf16, Int4])).used, v6(Int4), "nearest by memory");
        assert_eq!(resolve(v6(Bf16), only(&[Int4])).used, v6(Int4));
        let r = resolve(v6(Int8), only(&[]));
        assert_eq!((r.used, r.precision_fell_back(), r.reason()), (v6(Int8), false, None), "nothing here: the chosen one fails with its own reason");
        assert!(resolve(v6(Int4), only(&[Bf16])).precision_fell_back());
    }

    /// V6 missing (an older bundle, a hand-deleted folder): V5 runs at the same precision, and the reason says so.
    #[test]
    fn a_missing_v6_falls_back_to_v5_with_a_reason() {
        use DeciderModel::*;
        use Precision::*;
        let v6_4 = Pick::new(V6, Int4);
        let v5_only = |p: Pick| p.model == V5;
        let r = resolve(v6_4, v5_only);
        assert_eq!(r.used, Pick::new(V5, Int4));
        assert!(r.model_fell_back() && !r.precision_fell_back());
        assert_eq!(r.reason().as_deref(), Some("d1-2B-heimdall-v6-4bit is not on this Mac; d1-2B-heimdall-v5-4bit loads in its place"));
        // Any V6 precision beats V5: the version is the choice that matters.
        assert_eq!(resolve(v6_4, |p| p == Pick::new(V6, Bf16) || p.model == V5).used, Pick::new(V6, Bf16));
        // V5 chosen and missing: V6 runs.
        assert_eq!(resolve(Pick::new(V5, Int8), |p| p.model == V6).used, Pick::new(V6, Int8));
        // V5 chosen and present: V5 runs, nothing said.
        let r = resolve(Pick::new(V5, Int4), |_| true);
        assert_eq!((r.used, r.reason()), (Pick::new(V5, Int4), None));
    }

    /// 5 Dec 2026: V5 and V6 4-bit were deleted and no longer ship. A setting that still names them runs what the
    /// bundle has, with a reason, and never fails to load: V5 runs V7 at the same precision; V6 4-bit runs V6 8-bit.
    #[test]
    fn deleted_v5_and_v6_4_bit_run_the_nearest_shipped_folder() {
        use DeciderModel::*;
        use Precision::*;
        assert!(Precision::ALL.iter().all(|p| !Pick::new(V5, *p).ships()), "V5 ships in no precision");
        assert!(!Pick::new(V6, Int4).ships() && Pick::new(V6, Int8).ships() && Pick::new(V6, Bf16).ships());
        for p in Precision::ALL {
            let r = resolve(Pick::new(V5, p), Pick::ships);
            assert_eq!(r.used, Pick::new(V7, p), "V5 {p:?}");
            assert!(r.reason().is_some());
        }
        let r = resolve(Pick::new(V6, Int4), Pick::ships);
        assert_eq!(r.used, Pick::new(V6, Int8));
        assert_eq!(r.reason().as_deref(), Some("d1-2B-heimdall-v6-4bit is not on this Mac; d1-2B-heimdall-v6-8bit loads in its place"));
    }

    /// V7 missing (a bundle from before V7): V6 runs at the same precision, and the reason says so.
    #[test]
    fn a_missing_v7_falls_back_to_v6_at_the_same_precision() {
        use DeciderModel::*;
        use Precision::*;
        let v7_4 = Pick::new(V7, Int4);
        let r = resolve(v7_4, |p| p.model != V7 && p.model != V8);
        assert_eq!(r.used, Pick::new(V6, Int4));
        assert!(r.model_fell_back() && !r.precision_fell_back());
        assert_eq!(r.reason().as_deref(), Some("d1-2B-heimdall-v7-4bit is not on this Mac; d1-2B-heimdall-v6-4bit loads in its place"));
        assert_eq!(resolve(v7_4, |p| p.model == V5).used, Pick::new(V5, Int4), "only V5 here: V5 runs");
    }

    /// The default (V8 4-bit) missing (a bundle from before V8): its rollback V7 4-bit runs, and the reason says so.
    #[test]
    fn a_missing_v8_falls_back_to_v7_at_the_same_precision() {
        use DeciderModel::*;
        use Precision::*;
        let v8 = Pick::new(V8, Int4);
        let r = resolve(v8, |p| p.model != V8);
        assert_eq!(r.used, Pick::new(V7, Int4));
        assert!(r.model_fell_back() && !r.precision_fell_back());
        assert_eq!(r.reason().as_deref(), Some("d1-2B-heimdall-v8-4bit is not on this Mac; d1-2B-heimdall-v7-4bit loads in its place"));
        assert_eq!(resolve(v8, |p| p.model == V6).used, Pick::new(V6, Int4), "only V6 here: V6 runs");
    }

    /// V8 ships in 4-bit only: choosing it at 8 or 16 bits runs its 4-bit (the version is the choice that matters), and
    /// the menu lights the precision that runs.
    #[test]
    fn v8_at_8_or_16_bits_runs_its_4_bit() {
        use DeciderModel::*;
        use Precision::*;
        for p in [Int8, Bf16] {
            let r = resolve(Pick::new(V8, p), Pick::ships);
            assert_eq!(r.used, Pick::new(V8, Int4));
            assert!(r.precision_fell_back() && !r.model_fell_back());
        }
    }

    #[test]
    fn presence_needs_the_checkpoint_files() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!present(dir.path(), Pick::DEFAULT));
        let f = dir.path().join(Pick::DEFAULT.folder());
        std::fs::create_dir_all(&f).unwrap();
        for n in ["config.json", "tokenizer.json"] { std::fs::write(f.join(n), "{}").unwrap(); }
        assert!(!present(dir.path(), Pick::DEFAULT));
        std::fs::write(f.join("model.safetensors"), "x").unwrap();
        assert!(present(dir.path(), Pick::DEFAULT));
        assert!(!present(dir.path(), Pick::new(DeciderModel::V5, Precision::Int4)));
    }
}

#[test]
fn v10_legacy_fallbacks() {
    use DeciderModel::*;
    let p=Pick::new(V10,Precision::Int8);
    assert_eq!(resolve(p,|q|q.model!=V10 && q.ships()).used.model,V9);
    assert_eq!(resolve(p,|q|!q.model.is_encoder() && q.ships()).used,Pick::new(V8,Precision::Int4));
}
