//! Editions (docs/editions.md): what each build speaks with and how it listens. Every test runs in both builds:
//! `cargo test -p app edition`, and the same with `--features app/public` (scripts/check.sh, `public-edition`).
use crate::speech_voice::{Route, VoiceChoice};
use ui::speech_voice::{LocalVoice, SpeechVoiceAction as A};

/// Personal starts on Jarvis; in public the default (Drama 3) and a saved Drama 3 or Supertonic choice speak with
/// Phonon S, since neither model is in that bundle.
#[test]
fn edition_sets_the_default_voice_and_where_a_local_choice_goes() {
    let public = super::PUBLIC;
    let default_public = Route::PokkaMini("en-us-f".into());
    let phonon = Route::Phonon(speak::phonon::DEFAULT_PRESET.into());
    let mut c = VoiceChoice::default();
    assert_eq!(c.route(), if public { default_public.clone() } else { Route::Jarvis });
    assert_eq!(crate::settings::Settings::default().speech_voice.route(), c.route());
    c = serde_json::from_value(serde_json::json!({"local":"supertonic","mini":true,"phonon_preset":"Zoey"})).unwrap();
    assert_eq!(c.route(), Route::Phonon("Edwin".into()));
    assert!(!c.mini);
    assert_eq!(serde_json::to_value(&c).unwrap()["local"], "phonon");
    let api: VoiceChoice = serde_json::from_value(serde_json::json!({
        "source":"api", "local":"supertonic", "elevenlabs_voice":{"id":"a","name":"A"}
    })).unwrap();
    assert_eq!(api.route(), Route::ElevenLabs("a".into()));
    assert_eq!(api.phonon_preset, "Edwin");
    assert!(serde_json::from_value::<VoiceChoice>(serde_json::json!({"local":"unknown"})).is_err());
    c.apply(&A::SetLocal(LocalVoice::Drama3));
    assert_eq!(c.route(), if public { default_public.clone() } else { Route::Jarvis });
    c.apply(&A::SetPreset("Edwin".into()));
    assert_eq!(c.route(), Route::Phonon("Edwin".into()), "a Phonon S choice is the same in both");
    // Toby's saved file (Drama 3) opened by a public build speaks, with Pokka Mini (or Phonon S fallback when Pokka isn't installed).
    let saved: VoiceChoice = serde_json::from_value(serde_json::json!({"source":"local","local":"drama3","phonon_preset":"Edwin"})).unwrap();
    assert_eq!(saved.route(), if public { default_public } else { Route::Jarvis });
}

/// The public edition's Smart Turn is the stock model, which has no Metal data: it starts on the CPU instead of
/// falling back with a "Listening using fallback" warning and a GPU retry every 30 s. Toby's stays on Metal.
#[test]
fn edition_turn_backend_matches_the_bundled_smart_turn() {
    let s = crate::settings::Settings::default();
    assert_eq!(s.turn_backend, if super::PUBLIC { "cpu" } else { "metal" });
    assert!(s.turn_backend_migrated, "a fresh file is never migrated back to Metal");
}

/// The public edition starts blank: no agent model, no pre-added models, no monthly credit, no background model.
/// The personal edition keeps the owner's defaults exactly.
#[test]
fn edition_blank_start_is_public_only() {
    use agent::provider::{AgentModel, ApiModel};
    let s = crate::settings::Settings::default();
    if super::PUBLIC {
        assert_eq!(s.agent_model, AgentModel::Unchosen);
        // (relay-only) From 0.2 the public edition's background jobs start on T3 too (`Settings::t3native_normalize`).
        assert!(s.api_models.is_empty() && (s.background_model.is_none() != super::RELAY_ONLY), "{:?}", s.background_model);
        assert_eq!(s.agent_relay, super::RELAY_ONLY);
    } else {
        assert_eq!(s.agent_model, AgentModel::Api { provider: "opencode-go".into(), id: "claude-haiku-5-5".into() });
        assert_eq!(s.api_models.len(), 4);
        assert_eq!(s.api_models[0], ApiModel::haiku());
        // ---- t3native ---- the relay-only agent's background jobs start on T3 (no API key).
        let background = if super::RELAY_ONLY { ui::ISLANDS_DEFAULT.0 } else { "anthropic" };
        assert_eq!((s.background_model.provider.as_str(), s.background_model.id.as_str()), (background, "claude-haiku-5-5"));
        assert_eq!((s.agent_relay, s.engine_on), (super::RELAY_ONLY, false), "the relay-only agent starts with its relay on");
    }
    // A fresh public profile stays blank through a save and load (no Anthropic rows come back, nothing is chosen).
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("settings.json");
    s.save(&path).unwrap();
    let back = crate::settings::Settings::load_and_migrate(&path).unwrap();
    assert_eq!((back.agent_model, back.api_models.len()), (s.agent_model.clone(), s.api_models.len()));
}

/// Every Keychain service the app uses has its own name in the public edition, so the public app never reads the
/// personal app's keys; the personal names never change.
#[test]
fn edition_keychain_names_differ_between_editions() {
    let mut names: Vec<&str> = agent::provider::PROVIDERS.iter().map(|p| p.keychain_service).collect();
    names.extend([crate::own_voice::KEYCHAIN_SERVICE, crate::speech_voice::KEYCHAIN_SERVICE, t3::client::KEYCHAIN_SERVICE]);
    if super::PUBLIC {
        assert!(names.iter().all(|n| n.starts_with("Heimdall Alpha ") || *n == "com.tobynoskillson.heimdall.t3"), "{names:?}");
    } else if super::T3_IDENTITY {
        // ---- t3native ---- Heimdall T3 never reads the installed Heimdall's keys.
        assert!(names.iter().all(|n| n.starts_with("Heimdall T3 ") || *n == "dev.heimdall.t3app.t3"), "{names:?}");
    } else {
        assert_eq!(names, ["Heimdall API provider: ChatGPT", "Heimdall API provider: OpenCode Go", "Heimdall API provider: Anthropic",
            "Heimdall API provider: OpenAI-Compatible", "Heimdall API provider: Anthropic-Compatible", "Heimdall voice provider: Own Engine",
            "Heimdall API provider: ElevenLabs", "dev.heimdall.t3"]);
    }
}

// ---- t3native ----
/// Heimdall T3 has its own app ID, name, MCP server name and T3 pairing; the other editions keep theirs.
#[test]
fn edition_identity_is_separate_for_heimdall_t3() {
    if super::T3_IDENTITY {
        assert_eq!((super::NAME, super::BUNDLE_ID, super::APP_NAME), ("t3", "dev.heimdall.t3app", "Heimdall"));
        assert_eq!((heimdall_emergency::mcp::NAME, keychain::APP_BUNDLE), ("heimdall_t3", "Heimdall.app"));
        // Parity gap 1 (21 Nov): Heimdall T3 drives the phone when it is the daily Heimdall (t3native_daily.rs); no
        // bridge is configured until it has started one.
        #[cfg(feature = "phone")]
        assert!(super::PHONE && (crate::presence::file().is_none() || std::env::var_os(crate::presence::FILE_ENV).is_some()));
        let data = std::path::Path::new("/d");
        assert_eq!(crate::islands::live::edition_dir(super::PUBLIC || super::T3_IDENTITY, data), Some(data.join("floating-islands")));
    } else {
        assert_eq!(heimdall_emergency::mcp::NAME, "heimdall");
        assert_ne!(super::BUNDLE_ID, heimdall_home::T3_ID);
    }
}

// ---- public-t3 (t3pub/edition, 28 Nov) ----
/// The relay-only public edition pins background jobs to T3: to T3's own first Claude instance, never to the owner's
/// second account (found in review: `ISLANDS_DEFAULT` named it in every edition).
#[test]
fn public_t3_defaults_name_no_account_of_the_owner() {
    let s = serde_json::to_string(&crate::settings::Settings::default()).unwrap();
    let default = (ui::T3_DEFAULT_INSTANCE, ui::ISLANDS_DEFAULT.0);
    if super::PUBLIC {
        assert!(!s.contains("claude_code_2"), "{s}");
        assert_eq!(default, ("claudeAgent", "t3:claudeAgent"));
    } else {
        assert_eq!(default, ("claudeAgent_claude_code_2", "t3:claudeAgent_claude_code_2"), "the owner's builds are unchanged");
    }
}

/// alpha.2's pointer clicks: off by default and written only when on, in the public edition only.
#[test]
fn public_t3_pointer_clicks_keep_alpha2s_default_and_file() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("settings.json");
    let mut s = crate::settings::Settings::default();
    assert_eq!(s.computer_clicks, !super::PUBLIC);
    s.computer_clicks = true;
    s.save(&path).unwrap();
    let file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(file.get("computer_clicks").and_then(|v| v.as_bool()), super::PUBLIC.then_some(true), "alpha.2 reads an explicit on");
    assert!(crate::settings::Settings::load(&path).unwrap().computer_clicks);
}

/// Nothing of the owner's accounts in what the agent reads or falls back to (found in the first public bundle).
#[test]
fn public_t3_tools_and_account_folders_name_no_account_of_the_owner() {
    let tools = agent::mcp_contract::tools().to_string();
    let dirs = agent::accounts::default_config_dirs(std::path::Path::new("/h"));
    if super::PUBLIC {
        assert!(!tools.contains("claude_code_2"));
        assert_eq!(dirs, [("claudeAgent".to_string(), std::path::PathBuf::from("/h/.claude"))]);
    } else {
        assert_eq!(dirs.len(), 2, "the owner's builds are unchanged");
        assert_eq!(tools.contains("claude_code_2"), super::T3_EDITION);
    }
}
