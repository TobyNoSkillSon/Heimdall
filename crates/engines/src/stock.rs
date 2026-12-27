//! Setup uses only the declared, fully hashed local voice inventory. A manifest
//! cannot certify a cloning adapter, a download source or a listening score.
use crate::manifest::{read_bounded_regular_in_dir, AssetVerification, Engine};
use crate::Capability;
use sha2::{Digest, Sha256};

#[derive(serde::Deserialize)]
pub struct Inventory {
    pub model: String,
    pub version: String,
    kind: String,
    pub speakers: Vec<String>,
    pub cloning: bool,
}

pub fn inventory(engine: &Engine) -> Option<Inventory> {
    if engine.manifest.capability != Capability::Speech || engine.manifest.executable.is_none() {
        return None;
    }
    let asset = engine.assets.iter().find(|a| a.rel_path == "voice.json")?;
    let AssetVerification::FullHash { sha256 } = &asset.verification else {
        return None;
    };
    let bytes = read_bounded_regular_in_dir(&engine.package_dir, "voice.json", 65536).ok()?;
    if crate::manifest::encode_hex_lower(&Sha256::digest(&bytes)) != *sha256 {
        return None;
    }
    let list: Inventory = serde_json::from_slice(&bytes).ok()?;
    let valid = |s: &str| {
        !s.trim().is_empty()
            && s.chars().count() <= 80
            && !s.chars().any(|c| {
                c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
    };
    let mut seen = std::collections::BTreeSet::new();
    if list.kind != "local"
        || !valid(&list.model)
        || !valid(&list.version)
        || !(1..=512).contains(&list.speakers.len())
        || !list
            .speakers
            .iter()
            .all(|s| valid(s) && s.len() <= 64 && !s.contains(['/', '\\']) && seen.insert(s))
    {
        return None;
    }
    Some(list)
}
