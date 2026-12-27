//! Setup browses data only. Browsing never installs, selects or grants trust.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pack {
    pub option: String,
    pub pin: String,
    pub model: String,
    pub version: String,
    pub speakers: Vec<String>,
    pub selected: Option<String>,
    pub claims_clone: bool,
    pub preview_root: Option<std::path::PathBuf>,
}

pub const OPTIONAL: [&str; 3] = ["Kokoro 82M v1.0", "Pocket TTS", "Ming 3.0 TTS Tiny"];
pub const LEGACY: &str = "legacy";
pub const POKKA_MINI: &str = "pokka-mini";
pub const POKKA_FULL: &str = "pokka-full";

/// Drop-in Pokka voice pack metadata for Setup & Settings (clear language badges & sizes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PokkaPackInfo {
    pub id: &'static str,
    pub title: &'static str,
    pub size_label: &'static str,
    pub languages_badge: &'static str,
    pub voices_count: usize,
    pub supports_polish: bool,
}

pub const POKKA_PACKS: [PokkaPackInfo; 2] = [
    PokkaPackInfo {
        id: POKKA_MINI,
        title: "Pokka Mini",
        size_label: "162 MB",
        languages_badge: "15 langs · EN, DE, FR, ES, IT, PT, JA, KO, ZH, CS… · No Polish",
        voices_count: 30,
        supports_polish: false,
    },
    PokkaPackInfo {
        id: POKKA_FULL,
        title: "Pokka Full",
        size_label: "497 MB",
        languages_badge: "25 langs · incl. Polish (PL)",
        voices_count: 40,
        supports_polish: true,
    },
];

pub fn choices(packs: &[Pack]) -> Vec<(String, String)> {
    let builtin_label = if cfg!(feature = "public") {
        "Pokka Mini · 15 langs (no Polish)"
    } else {
        "Phonon S 31M"
    };
    let mut rows = vec![(LEGACY.into(), builtin_label.into())];
    for pack in packs {
        rows.push((
            pack.option.clone(),
            format!(
                "{} · {} ({})",
                pack.model,
                pack.version,
                pack.option.trim_start_matches("pkg:")
            ),
        ));
    }
    // Rank only the exact catalog variant with a comparable listening result.
    // Unknowns keep catalog order. The built-in restore control stays first.
    for model in OPTIONAL {
        if !packs.iter().any(|p| p.model == model) {
            rows.push((model.into(), format!("{model}  ·  Not installed")));
        }
    }
    rows
}

// A provider-board result describes the model across eight voices, never a
// converted checkpoint, an arbitrary package named like it, or one speaker.
pub fn detail(key: &str, pack: Option<&Pack>) -> &'static str {
    if key == POKKA_MINI { return "15 langs (no Polish)  ·  30 studio voices  ·  162 MB  ·  Apache 2.0"; }
    if key == POKKA_FULL { return "25 langs incl. Polish  ·  40 studio voices  ·  497 MB  ·  Apache 2.0"; }
    if key == LEGACY {
        return if cfg!(feature = "public") {
            "Pokka Mini (15 langs, no Polish) · Pokka Full (25 langs incl. Polish) · Phonon S compatible"
        } else {
            "Edwin  ·  Stock only  ·  Unranked"
        };
    }
    match pack {
        Some(p) if p.preview_root.is_some() => "Local preview  ·  5–30 s WAV  ·  Unranked",
        Some(p) if p.claims_clone => "Cloning unverified  ·  Unranked",
        Some(_) => "Stock voices only  ·  Unranked",
        None if key == OPTIONAL[0] => "No verified download  ·  Stock only  ·  Model Elo 1060 ±10",
        None if key == OPTIONAL[1] => "No verified download  ·  Reference audio  ·  Unranked",
        None if key == OPTIONAL[2] => "No verified download  ·  Audio and transcript  ·  Unranked",
        None => "No verified download  ·  Unranked",
    }
}

pub fn preview_root(id: &str, revision: &str, executable: Option<&str>, root: &std::path::Path) -> Option<std::path::PathBuf> {
    let name = id.strip_prefix("pkg:heimdall.")?;
    if !matches!(name, "pocket-tts" | "ming-tts-native") { return None; }
    let lock: serde_json::Value = serde_json::from_str(include_str!("../../../scripts/optional-voices.json")).ok()?;
    let spec = &lock[name];
    let approved = spec["approved_runtime_sha256"].as_str()?;
    (approved.len()==64 && Some(approved)==executable && spec["groups"][name]["revision"]==revision
        && spec["approved_notice_sha256"].is_string() && root.is_absolute()).then(||root.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_variant_only_and_no_trust_from_metadata() {
        let p = Pack {
            model: "Ming 3.0 TTS".into(),
            option: "pkg:demo".into(),
            claims_clone: true,
            speakers: vec!["Low".into(), "High".into()],
            ..Default::default()
        };
        let rows = choices(std::slice::from_ref(&p));
        assert_eq!(rows[0].0, LEGACY);
        assert!(rows.iter().any(|(k, _)| k == OPTIONAL[2]));
        assert!(detail(&p.option, Some(&p)).contains("unverified"));
        assert!(detail(&p.option, Some(&p)).contains("Unranked"));
        assert_eq!(choices(&[]).len(), 4);
        assert!(detail(OPTIONAL[0],None).contains("1060"));
        assert!(!detail(&p.option,Some(&p)).contains("1060"));
        assert!(preview_root("pkg:heimdall.pocket-tts","fake",None,std::path::Path::new("/tmp")).is_none());
        for key in OPTIONAL {
            assert!(detail(key, None).contains("No verified download"));
        }
    }
    #[test]
    fn installed_variants_are_distinct_and_keep_their_ids() {
        let a = Pack {
            model: OPTIONAL[0].into(),
            option: "pkg:a".into(),
            ..Default::default()
        };
        let b = Pack {
            option: "pkg:b".into(),
            ..a.clone()
        };
        let rows = choices(&[a, b]);
        assert_eq!(rows.len(), 5);
        assert_ne!(rows[1], rows[2]);
        assert!(!rows.iter().any(|(key, _)| key == OPTIONAL[0]));
    }
}
