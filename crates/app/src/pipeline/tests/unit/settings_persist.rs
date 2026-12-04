    //! 24 Nov: Speaking ▸ Phonon was applied in memory but never written to settings.json (the speech-voice branch of
    //! `Pipeline::action` returned before the save), so the 01:03 install restart loaded Drama 3 (Jarvis) again.
    use super::*;
    use crate::speech_voice::{LocalModel, Route};
    use ui::speech_voice::{LocalVoice, SpeechVoiceAction};

    fn persisting() -> (tempfile::TempDir, Pipeline) {
        let (t, mut a) = app();
        a.test_persist_settings();
        (t, a)
    }
    fn file(a: &Pipeline) -> Settings { Settings::load(&a.data.join("settings.json")).expect("settings.json written") }
    /// The file holds what memory holds (the stop fields follow the latch, so they are left out).
    fn assert_file_matches(a: &Pipeline, what: &str) {
        let mut saved = file(a);
        saved.dry_run = a.settings.dry_run;
        saved.paused = a.settings.paused;
        assert_eq!(serde_json::to_value(&saved).unwrap(), serde_json::to_value(&a.settings).unwrap(), "settings.json differs from memory after {what}");
    }
    /// A relaunch: a new pipeline from the file, as main.rs builds it.
    fn relaunch(a: &Pipeline) -> (tempfile::TempDir, Pipeline) {
        let t = tempfile::tempdir().unwrap();
        let b = Pipeline::new(t.path().join("data"), t.path().join("missing-models"), file(a), None, true).unwrap();
        (t, b)
    }

    #[cfg_attr(feature = "public", ignore = "personal edition: its defaults (turn backend, voice, vocabulary, a second account)")]
    #[test]
    fn menu_speech_voice_phonon_is_saved_and_a_relaunch_keeps_it_without_jarvis() {
        let (_t, mut a) = persisting();
        assert_eq!(a.settings.speech_voice.local, LocalModel::Drama3, "the default is Jarvis");
        a.action(ui::UiAction::SpeechVoice(SpeechVoiceAction::SetLocal(LocalVoice::Phonon))).unwrap();
        assert_eq!(a.settings.speech_voice.local, LocalModel::Phonon);
        assert_eq!(file(&a).speech_voice.local, LocalModel::Phonon, "the menu's pick is in settings.json");
        assert_file_matches(&a, "Speaking ▸ Phonon");
        let (_t2, b) = relaunch(&a);
        assert_eq!(b.settings.speech_voice.local, LocalModel::Phonon);
        let route = b.tools.speech_voices.route();
        assert!(!matches!(route, Route::Jarvis), "Phonon chosen: the route at launch is {route:?}");
        assert!(!crate::pipeline::sources::jarvis_wanted(true, false, &b.settings.drama3_residency, route), "Jarvis is not wanted at launch");
    }

    #[test]
    fn settings_tool_speaking_model_is_saved() {
        let (_t, mut a) = persisting();
        let plan = crate::settings_tool::plan(&a.settings_view(), "speaking_model", None, &serde_json::json!("phonon"), None).unwrap();
        for action in plan.actions { a.action(action).unwrap(); }
        assert_eq!(file(&a).speech_voice.local, LocalModel::Phonon, "the agent's pick is in settings.json");
        assert_file_matches(&a, "settings speaking_model phonon");
    }

    /// Every action that changes `settings` ends with settings.json matching memory, whichever branch handled it.
    #[test]
    fn every_setting_change_reaches_the_file() {
        let (_t, mut a) = persisting();
        let actions = vec![
            ui::UiAction::SpeechVoice(SpeechVoiceAction::SetLocal(LocalVoice::Phonon)),
            ui::UiAction::SpeechVoice(SpeechVoiceAction::SetPreset("Zoey".into())),
            ui::UiAction::SpeechVoice(SpeechVoiceAction::SetLocal(LocalVoice::Supertonic)),
            ui::UiAction::SpeechVoice(SpeechVoiceAction::SetApi(true)),
            ui::UiAction::SpeechVoice(SpeechVoiceAction::SetApi(false)),
            ui::UiAction::SpeechVoice(SpeechVoiceAction::SetLocal(LocalVoice::Phonon)),
            ui::UiAction::Identity(ui::identity::IdentityAction::SetName("Ivy".into())),
            ui::UiAction::Identity(ui::identity::IdentityAction::SetUserName("User".into())),
            ui::UiAction::SetWakeSound(false),
            ui::UiAction::SetSpeakReplies(false),
            ui::UiAction::SetSpeakReplies(true),
            ui::UiAction::SetVoiceSpeed(130),
            ui::UiAction::SetAckDelay(2_500),
            ui::UiAction::SetIslandsShown(false),
            ui::UiAction::SetIslandsOnStreams(true),
            ui::UiAction::SetSectionsCollapsed(vec![ui::MenuSection::Background]),
        ];
        let mut changed = 0;
        for action in actions {
            let what = format!("{action:?}");
            let before = a.settings.clone();
            let _ = a.action(action);
            if a.settings != before { changed += 1; }
            assert_file_matches(&a, &what);
        }
        assert!(changed >= 12, "the list changes settings ({changed} changed)");
        assert_eq!(file(&a).speech_voice.local, LocalModel::Phonon);
    }

    /// A branch that saved itself is not written twice by `action`; an action that changes nothing writes nothing.
    #[cfg_attr(feature = "public", ignore = "personal edition: its defaults (turn backend, voice, vocabulary, a second account)")]
    #[test]
    fn an_unchanged_voice_is_not_written_again() {
        let (_t, mut a) = persisting();
        a.action(ui::UiAction::SpeechVoice(SpeechVoiceAction::SetLocal(LocalVoice::Phonon))).unwrap();
        assert!(a.settings_saved_match());
        let path = a.data.join("settings.json");
        std::fs::remove_file(&path).unwrap();
        a.action(ui::UiAction::SpeechVoice(SpeechVoiceAction::SetLocal(LocalVoice::Phonon))).unwrap();
        assert!(!path.exists(), "nothing changed: nothing written");
    }
