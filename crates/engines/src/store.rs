use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

use crate::manifest::{is_valid_manifest_id, read_bounded_regular_in_dir, Engine};
use crate::{Capability, LEGACY_OPTION, PKG_PREFIX, SUPPORTED_SCHEMA};

const STATE_FILE: &str = "engines-state.json";
const TRUST_FILE: &str = "engines-trust.json";
const MAX_STORE_BYTES: u64 = 256 * 1024;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustRecord {
    pub capability: Capability,
    pub content_hash: String,
    #[serde(default)]
    pub large_asset_samples: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustStore {
    pub schema: u32,
    #[serde(default)]
    pub approved: BTreeMap<String, TrustRecord>,
}

impl Default for TrustStore {
    fn default() -> Self {
        Self {
            schema: SUPPORTED_SCHEMA,
            approved: BTreeMap::new(),
        }
    }
}

impl TrustStore {
    pub fn load(data_root: &Path) -> Self {
        // No-follow open of a single regular file directly inside `data_root`.
        let Ok(bytes) = read_bounded_regular_in_dir(data_root, TRUST_FILE, MAX_STORE_BYTES) else {
            return Self::default();
        };
        let Ok(raw) = serde_json::from_slice::<Self>(&bytes) else {
            return Self::default();
        };
        if raw.schema != SUPPORTED_SCHEMA {
            return Self::default();
        }
        let mut clean = BTreeMap::new();
        for (id, rec) in raw.approved {
            let samples_ok = rec
                .large_asset_samples
                .iter()
                .all(|(k, v)| !k.is_empty() && is_valid_sha256_hex(v));
            if is_valid_manifest_id(&id) && is_valid_sha256_hex(&rec.content_hash) && samples_ok {
                clean.insert(id, rec);
            }
        }
        Self {
            schema: SUPPORTED_SCHEMA,
            approved: clean,
        }
    }

    /// Fast discovery-time check (reads zero large-asset weight bytes).
    pub fn is_approved_for_discovery(&self, engine: &Engine) -> bool {
        let Some(rec) = self.approved.get(&engine.manifest.id) else {
            return false;
        };
        if rec.capability != engine.manifest.capability || rec.content_hash != engine.content_hash {
            return false;
        }
        let expected_shards = engine.large_shard_rel_paths();
        if rec.large_asset_samples.len() != expected_shards.len() {
            return false;
        }
        expected_shards
            .iter()
            .all(|rel| rec.large_asset_samples.contains_key(rel))
    }

    /// Full pre-launch trust check binding manifest, executable, small-asset hashes,
    /// large-shard metadata, and O(1) large-shard content samples.
    pub fn is_approved_for_launch(
        &self,
        engine: &Engine,
        samples: &BTreeMap<String, String>,
    ) -> bool {
        let Some(rec) = self.approved.get(&engine.manifest.id) else {
            return false;
        };
        rec.capability == engine.manifest.capability
            && rec.content_hash == engine.content_hash
            && rec.large_asset_samples == *samples
    }

    pub fn grant(
        &mut self,
        id: String,
        capability: Capability,
        content_hash: String,
        large_asset_samples: BTreeMap<String, String>,
    ) {
        self.approved.insert(
            id,
            TrustRecord {
                capability,
                content_hash,
                large_asset_samples,
            },
        );
    }

    pub fn save(&self, data_root: &Path) -> Result<()> {
        let path = data_root.join(TRUST_FILE);
        atomic_write_json(data_root, &path, "trust", self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedState {
    pub schema: u32,
    #[serde(default)]
    pub selected: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stock: Option<(String, String, String)>,
}

impl Default for PersistedState {
    fn default() -> Self {
        Self {
            schema: SUPPORTED_SCHEMA,
            selected: BTreeMap::new(),
            stock: None,
        }
    }
}

impl PersistedState {
    pub fn load(data_root: &Path) -> Self {
        let Ok(bytes) = read_bounded_regular_in_dir(data_root, STATE_FILE, MAX_STORE_BYTES) else {
            return Self::default();
        };
        let Ok(raw) = serde_json::from_slice::<Self>(&bytes) else {
            return Self::default();
        };
        if raw.schema != SUPPORTED_SCHEMA {
            return Self::default();
        }
        let mut clean = BTreeMap::new();
        for (cap_key, option) in raw.selected {
            if Capability::from_key(&cap_key).is_some() && is_valid_option_id(&option) {
                clean.insert(cap_key, option);
            }
        }
        Self {
            schema: SUPPORTED_SCHEMA,
            selected: clean,
            stock: raw.stock.filter(|(option, pin, name)| is_valid_option_id(option)
                && is_valid_sha256_hex(pin) && !name.is_empty() && name.len() <= 64
                && !name.contains(['/', '\\', '\0'])),
        }
    }

    pub fn selection_for(&self, cap: Capability) -> &str {
        self.selected
            .get(cap.key())
            .map(String::as_str)
            .unwrap_or(LEGACY_OPTION)
    }

    pub fn set_selection(&mut self, cap: Capability, option: String) {
        self.selected.insert(cap.key().to_string(), option);
    }

    pub fn save(&self, data_root: &Path) -> Result<()> {
        let path = data_root.join(STATE_FILE);
        atomic_write_json(data_root, &path, "state", self)
    }
}

pub(crate) fn is_valid_option_id(option: &str) -> bool {
    if option == LEGACY_OPTION {
        return true;
    }
    match option.strip_prefix(PKG_PREFIX) {
        Some(id) => is_valid_manifest_id(id),
        None => false,
    }
}

fn is_valid_sha256_hex(hex: &str) -> bool {
    hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn atomic_write_json<T: Serialize>(
    data_root: &Path,
    target: &Path,
    tag: &str,
    value: &T,
) -> Result<()> {
    let root_meta = fs::symlink_metadata(data_root)?;
    if root_meta.file_type().is_symlink() || !root_meta.file_type().is_dir() {
        bail!("data root must be a real directory");
    }

    match fs::symlink_metadata(target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                bail!("refusing to overwrite non-regular state file");
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }

    let bytes = serde_json::to_vec_pretty(value)?;
    let pid = std::process::id();
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = data_root.join(format!(".heimdall-engines-{tag}.{pid}.{seq}.tmp"));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }

    let write_res = (|| -> Result<()> {
        let mut file = opts.open(&tmp_path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, target)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}
