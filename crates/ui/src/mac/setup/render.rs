//! Every Setup page and key state offscreen at real size (800 × 680 points, the screen's scale), dark, into `dir`, with
//! stable names (`01-welcome` … `11-customise-last`), plus the window at its minimum and widened. Each shot also checks
//! the controls' state and that the page is settled (no arrival animation half way). Returns what failed.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::sel;
use objc2_foundation::{MainThreadMarker, NSSize};

use super::*;

/// Decider V5's three precisions as the app reports them (memory and disk measured), 4-bit chosen.
pub(crate) fn demo_decider() -> DeciderStatus {
    let o = |key: &str, label: &str, disk: u64, memory: u64| DeciderOption { key: key.into(), label: label.into(), disk_bytes: disk, memory_bytes: memory, present: true };
    DeciderStatus {
        version: "Decider V5".into(),
        options: vec![o("16bit", "16-bit", 3_854_334_606, 4_160_000_000), o("8bit", "8-bit", 2_100_954_734, 3_080_000_000), o("4bit", "4-bit", 1_367_819_482, 2_350_000_000)],
        chosen: "4bit".into(),
        running: Some("4bit".into()),
        fallback: None,
        reason: None,
        state: DeciderState::Ready,
        downloadable: false,
    }
}

/// Memory search's ranking model's row, as the app titles it (`model_store::view`).
const RANKING_TITLE: &str = "Memory ranking";

fn statuses(f: impl Fn(ProviderChoice) -> ProviderStatus) -> Vec<(ProviderChoice, ProviderStatus)> {
    ProviderChoice::ALL.iter().map(|c| (*c, f(*c))).collect()
}

pub(crate) fn render(dir: &std::path::Path, mtm: MainThreadMarker) -> Vec<String> {
    std::fs::create_dir_all(dir).ok();
    let mut failures = vec![];
    // The public edition's first run: Heimdall, no user name yet.
    crate::identity::set(Identity { name: "Heimdall".into(), user_name: crate::identity::PUBLIC_USER.into(), icon: Icon::Helmet });
    let controller = super::super::Controller::new(mtm);
    let target: Retained<AnyObject> = Retained::into_super(Retained::into_super(controller.clone()));
    // Every step, the public edition's Coding Agents included.
    let fresh = || SetupWindow::build(&target, mtm, true);
    let shot = |w: &SetupWindow, name: &str, ok: bool, failures: &mut Vec<String>| {
        let path = dir.join(format!("{name}.png"));
        // The first frame is the settled one: opaque, in place.
        let page = w.current_view();
        let settled = (page.alphaValue() - 1.0).abs() < 1e-6 && page.frame().origin.x.abs() < 0.5;
        if !super::super::agent_render::capture_window(&w.window, &path) {
            failures.push(format!("{name}: not written"));
        }
        if !settled {
            failures.push(format!("{name}: the page is mid-arrival"));
        }
        if !ok {
            failures.push(format!("{name}: controls in the wrong state"));
        }
    };
    // A sample user, never this Mac's: renders are shared. `tilde` reads HOME, so it is the sample's while rendering.
    let real_home = std::env::var_os("HOME");
    let user_home = std::path::PathBuf::from("/Users/ada");
    std::env::set_var("HOME", &user_home);
    let fresh_permissions: Vec<_> = Permission::ALL.iter().map(|p| (*p, PermissionState::NotDetermined)).collect();
    let granted: Vec<_> = Permission::ALL.iter().map(|p| (*p, PermissionState::Granted)).collect();
    // Camera and gaze (personal edition, night 1120): the personal flow's Camera step, asked and allowed.
    #[cfg(not(feature = "public"))]
    {
        let mut w = SetupWindow::build(&target, mtm, false);
        w.show(&fresh_permissions);
        match w.pages.iter().position(|(k, _)| *k == PageKind::Extra(CAMERA_EXTRA)) {
            Some(i) => {
                w.go(i);
                let page = w.camera.as_ref().unwrap();
                page.sync(PermissionState::NotDetermined, false);
                let ok = page.allow.label() == "Allow Camera" && !page.not_now.isHidden();
                shot(&w, "20-camera-ask", ok, &mut failures);
                page.sync(PermissionState::Granted, false);
                let ok = page.allow.label() == "Allowed" && page.not_now.isHidden();
                shot(&w, "21-camera-allowed", ok, &mut failures);
            }
            None => failures.push("camera: the personal flow has no Camera step".into()),
        }
        w.window.close();
    }

    let mut w = fresh();
    w.show(&fresh_permissions);
    if w.allow_page.title.stringValue().to_string() != "Allow Heimdall" {
        failures.push("allow: the title is empty until the identity changes".into());
    }
    let size = w.window.frame().size;
    if (size.width - W).abs() > 0.5 || (size.height - H).abs() > 0.5 {
        failures.push(format!("window: {} × {}, not {W} × {H}", size.width, size.height));
    }
    let ok = w.current() == PageKind::Builtin(SetupStep::Welcome)
        && w.back.isHidden()
        && w.next.isHidden()
        && w.welcome.copy_btn.label() == "Copy Agent Setup Prompt"
        && w.welcome.manual_btn.label() == "Set up manually"
        && w.welcome.prompt_rows.len() == 4
        && agent_line(std::path::Path::new("/Applications/Heimdall Alpha.app/Contents/MacOS/Heimdall")).contains("setup --help");
    shot(&w, "01-welcome", ok, &mut failures);
    // Copy strict 2-phase agent setup prompt.
    let copied_text = w.copy_prompt();
    let ok = w.prompt.copied
        && copied_text.contains("Phase 1")
        && copied_text.contains("Phase 2")
        && copied_text.contains("Antigravity")
        && copied_text.contains("Muse Code")
        && w.welcome.copy_btn.label().contains("Copied");
    shot(&w, "01b-welcome-copied", ok, &mut failures);
    // Motion verification frames: Forward (Welcome -> Name) and Backward (Name -> Welcome).
    let motion_dir = dir.join("motion");
    std::fs::create_dir_all(&motion_dir).ok();
    for i in 0..10 {
        let t = i as f64 / 9.0;
        w.set_transition_frame(0, 1, t);
        let p = motion_dir.join(format!("forward-{i:02}.png"));
        super::super::agent_render::capture_window(&w.window, &p);
    }
    for i in 0..10 {
        let t = i as f64 / 9.0;
        w.set_transition_frame(1, 0, t);
        let p = motion_dir.join(format!("backward-{i:02}.png"));
        super::super::agent_render::capture_window(&w.window, &p);
    }
    w.go(0);

    let advanced = w.advance();
    let ok = advanced == Advance::Next(vec![]) && w.current() == PageKind::Builtin(SetupStep::Name) && !w.back.isHidden() && w.name.field.stringValue().to_string().is_empty();
    shot(&w, "02-name", ok, &mut failures);
    // A name that does not validate stays, with the reason; a good one goes with Continue.
    w.name.field.setStringValue(&ns("Ada!"));
    let stayed = w.advance() == Advance::Stay && !w.name.error.isHidden();
    shot(&w, "02-name-invalid", stayed, &mut failures);
    w.name.field.setStringValue(&ns("Ada"));
    let advanced = w.advance();
    let ok = advanced == Advance::Next(vec![UiAction::Identity(IdentityAction::SetUserName("Ada".into()))]) && w.current() == PageKind::Builtin(SetupStep::Providers);
    // The app's answer: the saved identity, now everywhere.
    let ada = Identity { user_name: "Ada".into(), ..crate::identity::current() };
    crate::identity::set(ada.clone());
    w.set_identity(&ada);
    let ok = ok && w.brain.band.isHidden();
    shot(&w, "03-brain-none", ok, &mut failures);
    w.set_providers(statuses(|c| ProviderStatus { ready: c == ProviderChoice::ChatGpt, ..Default::default() }));
    w.choose_provider(ProviderChoice::ChatGpt);
    let selected = |w: &SetupWindow| w.brain.tiles.iter().filter(|(_, t)| t.is_selected()).map(|(c, _)| *c).collect::<Vec<_>>();
    let ok = selected(&w) == [ProviderChoice::ChatGpt] && !w.brain.band.isHidden() && w.brain.rows[0].button.isHidden();
    shot(&w, "03-brain-codex", ok, &mut failures);
    w.choose_provider(ProviderChoice::OpenCodeGo);
    shot(&w, "03-brain-opencode-signin", !w.brain.rows[0].button.isHidden() && w.brain.rows[0].button.label() == "Sign In…", &mut failures);
    w.set_providers(statuses(|c| match c {
        ProviderChoice::ChatGpt => ProviderStatus { ready: true, ..Default::default() },
        ProviderChoice::SplashEngine => ProviderStatus { ready: true, model: Some("Muse Glimmer 1.5 (INT4)".into()), ..Default::default() },
        _ => ProviderStatus::default(),
    }));
    w.choose_provider(ProviderChoice::SplashEngine);
    let ok = selected(&w) == [ProviderChoice::SplashEngine]
        && !w.brain.rows[1].label.isHidden()
        && !w.brain.local_guide_band.isHidden();
    shot(&w, "03-brain-local", ok, &mut failures);
    let local_prompt = w.copy_local_prompt();
    let ok_lp = w.prompt.local_copied
        && local_prompt.contains("Splash")
        && local_prompt.contains("Ollama")
        && local_prompt.contains("LM Studio")
        && local_prompt.contains("STOP and ask the user to confirm");
    shot(&w, "03-brain-local-copied", ok_lp, &mut failures);
    // Custom: a server of the user's own (an OpenAI- or Anthropic-compatible URL, a key if it needs one).
    w.choose_provider(ProviderChoice::Custom);
    let ok = selected(&w) == [ProviderChoice::Custom] && w.brain.tiles.len() == 5 && w.brain.rows[0].button.label() == "Connect…";
    shot(&w, "03-brain-custom", ok, &mut failures);
    w.choose_provider(ProviderChoice::SplashEngine);

    // Listening: 4-bit by default with its RAM and disk; a pick goes on Continue.
    let decider = demo_decider();
    w.set_decider(&decider);
    let advanced = w.advance();
    let checked = |w: &SetupWindow| decider_checked(&w.decider, w.decider_choice.as_deref());
    let ok = advanced == Advance::Next(vec![]) && w.current() == PageKind::Builtin(SetupStep::Decider) && checked(&w) == "4bit"
        && w.listen.seg.selectedSegment() == 0 && w.listen.disk.stringValue().to_string() == "1.4 GB" && w.listen.ram.stringValue().to_string() == "2.4 GB RAM";
    shot(&w, "04-listening", ok, &mut failures);
    let sixteen = w.decider_option_at(2);
    w.choose_decider(sixteen.unwrap_or(9));
    let ok = checked(&w) == "16bit" && w.listen.disk.stringValue().to_string() == "3.9 GB" && leaving_decider(&w.decider, w.decider_choice.as_deref()) == Some(UiAction::SetDeciderPrecision("16bit".into()));
    shot(&w, "04-listening-16bit", ok, &mut failures);
    let mut missing = decider.clone();
    missing.options[1].present = false;
    w.set_decider(&missing);
    let eight = w.decider_option_at(1).unwrap_or(9);
    w.choose_decider(eight);
    shot(&w, "04-listening-8bit-missing", checked(&w) == "16bit" && !w.listen.seg.isEnabledForSegment(1), &mut failures);
    let advanced = w.advance();
    let mut expected = vec![UiAction::SetDeciderPrecision("16bit".into())];
    if !cfg!(feature = "public") { expected.push(UiAction::StartModelDownloads); }
    if advanced != Advance::Next(expected) {
        failures.push(format!("listening: Continue sent {advanced:?}"));
    }

    // The voice: Pokka Mini / Pokka Full with language badges in public, Phonon S in personal.
    w.go_to(SetupStep::Voice);
    let mut voice = if cfg!(feature = "public") {
        crate::speech_voice::demo_speech_voice(false, crate::speech_voice::LocalVoice::PokkaMini, false)
    } else {
        crate::speech_voice::demo_speech_voice(false, crate::speech_voice::LocalVoice::Phonon, false)
    };
    if cfg!(feature = "public") {
        // All 15 Pokka Mini languages + all 10 additional Pokka Full languages (25 total) inline in Setup!
        voice.pokka_voices = crate::speech_voice::default_pokka_catalog();
        voice.pokka_voice = "Nova".into();
    }
    w.set_voice(&voice);
    let ok = w.current() == PageKind::Builtin(SetupStep::Voice)
        && !w.voice_page.tiles.is_empty()
        && w.voice_page.tiles.iter().filter(|(_, t)| t.is_selected()).count() == 1
        && !w.voice_page.custom_band.isHidden()
        && w.voice_page.custom_btn.label().contains("Custom voice");
    shot(&w, "05-voice", ok, &mut failures);
    if cfg!(feature = "public") {
        let mut full_voice = voice.clone();
        full_voice.local = crate::speech_voice::LocalVoice::PokkaFull;
        full_voice.pokka_full_installed = true;
        full_voice.pokka_voice = "Astrid".into();
        w.set_voice(&full_voice);
        let ok_full = w.voice_page.full_card.is_selected() && !w.voice_page.mini_card.is_selected()
            && w.voice_page.selected_lang == "SV" && w.voice_page.tiles.len() == 2;
        shot(&w, "05b-voice-full", ok_full, &mut failures);
        let mut skipped_voice = voice.clone();
        skipped_voice.local = crate::speech_voice::LocalVoice::None;
        skipped_voice.pokka_voice.clear();
        w.set_voice(&skipped_voice);
        shot(&w, "05c-voice-skipped", !w.voice_page.mini_card.is_selected() && !w.voice_page.full_card.is_selected(), &mut failures);
        w.set_voice(&voice);
    }
    let advanced = w.advance();
    let expected = if cfg!(feature = "public") { vec![UiAction::StartModelDownloads] } else { vec![] };
    if advanced != Advance::Next(expected) { failures.push(format!("voice: Continue sent {advanced:?}")); }

    // Allow: the four rows and Allow All (Return), then all allowed (Continue).
    let ok = w.current() == PageKind::Builtin(SetupStep::Permissions) && !w.allow.isHidden() && w.allow.keyEquivalent().to_string() == "\r" && w.next.keyEquivalent().to_string().is_empty()
        && w.allow_page.title.stringValue().to_string() == "Allow Heimdall";
    shot(&w, "06-allow-fresh", ok, &mut failures);
    let denied: Vec<_> = Permission::ALL.iter().map(|p| (*p, match p { Permission::Microphone => PermissionState::Granted, Permission::ScreenRecording => PermissionState::Denied, Permission::SystemAudio => PermissionState::Unconfirmed, _ => PermissionState::NotDetermined })).collect();
    w.show(&denied);
    // Screen Recording and Accessibility read Optional until allowed, asked or not (VM run 5 Nov 05:07).
    let optional = |i: usize| w.allow_page.rows[i].state.stringValue().to_string() == "Optional";
    let ok = !w.allow_page.rows[2].open.isHidden() && w.allow_page.rows[0].open.isHidden() && !w.allow_page.rows[0].check.isHidden() && optional(2) && optional(3);
    shot(&w, "06-allow-denied", ok, &mut failures);
    w.show(&granted);
    let ok = w.allow.isHidden() && w.next.keyEquivalent().to_string() == "\r" && w.allow_page.rows.iter().all(|r| r.state.stringValue().to_string() == "Allowed");
    shot(&w, "06-allow-granted", ok, &mut failures);

    let home = HomeState { home: user_home.clone(), data: user_home.join(".heimdall"), needs_choice: true, pending: None, error: None };
    w.set_home(&home);
    // Everything already granted, Allow All hidden: Continue sends what Allow All sends, once.
    let advanced = w.advance();
    if advanced != Advance::Next(vec![UiAction::SetupAllowed, UiAction::RequestSystemAudio]) {
        failures.push(format!("allow: Continue with all granted sent {advanced:?}"));
    }
    w.back();
    let again = w.advance();
    if again != Advance::Next(vec![]) {
        failures.push(format!("allow: a second Continue sent {again:?}"));
    }
    // Can you hear me? The input in use (macOS's default until another is chosen) with its level, the pop-up of every
    // connected input, and no input at all said plainly (Toby, 5 Nov 04:11). The live meter needs a real input and the
    // screen; the renders show a level set by hand.
    let mic = |id: &str, name: &str| Microphone { id: id.into(), name: name.into(), connected: true, built_in: id == "built-in" };
    let two = Microphones { devices: vec![mic("built-in", "MacBook Pro Microphone"), mic("shure", "Shure MV7i")], in_use: Some("built-in".into()), ..Default::default() };
    w.set_microphones(&two);
    w.show_level(0.62);
    let p = &w.mic_page;
    let ok = w.current() == PageKind::Builtin(SetupStep::Microphone) && p.name.stringValue().to_string() == "MacBook Pro Microphone"
        && !p.track.isHidden() && p.fill.frame().size.width > 90.0 && p.picker.numberOfItems() == 2 && w.picked_microphone().is_none();
    shot(&w, "06b-mic-level", ok, &mut failures);
    w.mic_page.picker.selectItemAtIndex(1);
    let picked = w.picked_microphone();
    w.set_microphones(&Microphones { in_use: Some("shure".into()), ..two.clone() });
    w.show_level(0.35);
    let ok = picked.as_deref() == Some("shure") && w.mic_page.name.stringValue().to_string() == "Shure MV7i";
    shot(&w, "06b-mic-picker", ok, &mut failures);
    w.set_microphones(&Microphones::default());
    let p = &w.mic_page;
    let ok = p.name.stringValue().to_string() == "No microphone found" && p.track.isHidden() && p.picker.isHidden();
    shot(&w, "06b-no-mic", ok, &mut failures);
    w.set_microphones(&two);
    if w.advance() != Advance::Next(vec![]) {
        failures.push("microphone: Continue sent something".into());
    }
    let ok = w.current() == PageKind::Builtin(SetupStep::Home) && w.home_page.pending.isHidden();
    shot(&w, "07-home", ok, &mut failures);
    let moving = HomeState {
        pending: Some(HomeMove { to_home: user_home.join("Documents"), to: user_home.join("Documents/.heimdall"), bytes: 2_431_000_000 }),
        ..home.clone()
    };
    w.set_home(&moving);
    let ok = !w.home_page.pending.isHidden() && w.home_page.pending_line.stringValue().to_string() == "Move 2.4 GB to ~/Documents/.heimdall";
    shot(&w, "07-home-move", ok, &mut failures);
    w.set_home(&HomeState { error: Some("~/Documents already has a .heimdall folder; move or remove it first.".into()), ..home.clone() });
    shot(&w, "07-home-error", !w.home_page.error.isHidden(), &mut failures);
    w.set_home(&home);
    let advanced = w.advance();
    if advanced != Advance::Next(vec![UiAction::KeepHome]) {
        failures.push(format!("home: Continue sent {advanced:?}"));
    }

    // The bundles on this Mac, for their real icons (read only).
    let beta = std::path::PathBuf::from("/Applications/T3 Code (Beta).app");
    let found = T3App { path: beta, name: "T3 Code (Beta)".into(), version: "0.1.3".into(), supports_v2: true };
    let t3_states: Vec<(&str, T3Setup, bool)> = vec![
        ("08-t3-missing", T3Setup::default(), true),
        ("08-t3-installing", T3Setup { install: T3Install::Working("Downloading T3 Code…".into()), ..Default::default() }, false),
        ("08-t3-failed", T3Setup { install: T3Install::Failed("The download does not match its checksum.".into()), ..Default::default() }, true),
        ("08-t3-too-old", T3Setup { found: Some(T3App { path: "/Applications/T3 Code (Alpha).app".into(), name: "T3 Code (Alpha)".into(), version: "0.0.45".into(), supports_v2: false }), ..Default::default() }, true),
        ("08-t3-found", T3Setup { found: Some(found.clone()), connect_allowed: false, install: T3Install::Idle , ..Default::default() }, true),
        ("08-t3-connected", T3Setup { found: Some(found.clone()), connect_allowed: true, install: T3Install::Idle , ..Default::default() }, false),
    ];
    for (name, state, button) in t3_states {
        w.set_t3(&state);
        let p = &w.t3_page;
        let shown = [&p.found, &p.install, &p.connect].iter().any(|r| !r.row.isHidden() && !r.button.isHidden());
        let ok = w.current() == PageKind::Builtin(SetupStep::T3) && shown == button && w.next.label() == "Continue";
        // Nothing animates at rest: a hidden row's spinner is stopped and hidden.
        let ok = ok && [&p.found, &p.install, &p.connect].iter().all(|r| !r.row.isHidden() || r.spinner.isHidden());
        shot(&w, name, ok, &mut failures);
    }
    w.advance();

    // Coding Agents (public edition): one row per harness found, the deny list, Set Up (Return) and Leave as Is.
    let deny: Vec<String> = ["No deletes outside your home folder", "No disk erasing", "No Keychain access", "No system settings"].map(String::from).to_vec();
    let row = |name: &str, ready: bool| HarnessRow { name: name.into(), ready, guarded: matches!(name, "Claude Code" | "T3 Code") };
    let rows = |ready: [bool; 5]| -> Vec<HarnessRow> { ["Claude Code", "T3 Code", "Codex", "OpenCode", "Grok"].iter().zip(ready).map(|(n, r)| row(n, r)).collect() };
    let fresh_mac = HarnessSetup { rows: rows([false; 5]), deny: deny.clone(), chosen: None };
    w.set_harnesses(&fresh_mac);
    let no_overlap = |w: &SetupWindow| {
        let (b, l, n) = (w.back.frame(), w.leave.frame(), w.next.frame());
        b.origin.x + b.size.width <= l.origin.x && l.origin.x + l.size.width <= n.origin.x
    };
    let ok = w.current() == PageKind::Builtin(SetupStep::Harnesses) && w.next.label() == "Set Up" && w.next.keyEquivalent().to_string() == "\r" && !w.leave.isHidden() && no_overlap(&w)
        && w.harness_page.rows.iter().all(|r| r.state.stringValue().to_string() == "Asks first") && w.harness_page.rows.iter().filter(|r| !r.shield.isHidden()).count() == 2 && !w.harness_page.deny_band.isHidden();
    shot(&w, "09-agents", ok, &mut failures);
    w.set_harnesses(&HarnessSetup { rows: rows([true; 5]), deny: deny.clone(), chosen: Some(true) });
    let ok = w.next.label() == "Continue" && w.leave.isHidden() && w.harness_page.rows.iter().all(|r| r.state.stringValue().to_string() == "Never asks");
    shot(&w, "09-agents-set", ok, &mut failures);
    w.set_harnesses(&HarnessSetup { chosen: Some(false), ..fresh_mac.clone() });
    let ok = w.leave.keyEquivalent().to_string() == "\r" && w.next.keyEquivalent().to_string().is_empty();
    if !ok {
        failures.push("agents: after Leave as Is, Return is not Leave as Is".into());
    }
    let left = w.leave_harnesses();
    if left != Advance::Next(vec![UiAction::SetHarnessAutonomy(false)]) || w.current() != PageKind::Builtin(SetupStep::Vella) {
        failures.push(format!("agents: Leave as Is sent {left:?}"));
    }

    let vella_app = VellaApp { path: "/Applications/Vella.app".into(), version: "2.1.2".into() };
    w.set_vella(&VellaSetup { found: None, brew: true, install: T3Install::Idle });
    // Add Vella chosen by default (Homebrew here); Not now clears it; only Continue with Add runs the install, and the
    // page waits for it: on when it is done, the reason shown when it fails.
    let missing = VellaSetup { found: None, brew: true, install: T3Install::Idle };
    w.set_vella(&missing);
    let ok = !w.vella_page.not_now.isHidden() && !w.vella_page.not_now.is_selected() && w.vella_page.add.is_selected()
        && w.vella_page.status.stringValue().to_string() == "32 MB" && w.vella_page.spinner.isHidden();
    shot(&w, "10-vella-missing", ok, &mut failures);
    w.set_vella(&VellaSetup { brew: false, ..missing.clone() });
    let ok = w.vella_page.not_now.is_selected() && !w.vella_page.add.is_selected() && w.vella_page.add.label() == "Get Vella…";
    shot(&w, "10-vella-no-homebrew", ok, &mut failures);
    w.set_vella(&missing);
    w.choose_vella(false);
    shot(&w, "10-vella-not-now", w.vella_page.not_now.is_selected() && !w.vella_page.add.is_selected(), &mut failures);
    if w.advance() != Advance::Next(vec![]) {
        failures.push("vella: Continue with Not now sent something".into());
    }
    w.back();
    w.choose_vella(true);
    let waited = w.advance();
    if waited != Advance::Wait(vec![UiAction::InstallVella]) || w.current() != PageKind::Builtin(SetupStep::Vella) {
        failures.push(format!("vella: Continue with Add sent {waited:?}"));
    }
    w.set_vella(&VellaSetup { install: T3Install::Working("Installing Vella with Homebrew…".into()), ..missing.clone() });
    let ok = w.current() == PageKind::Builtin(SetupStep::Vella) && !w.vella_page.spinner.isHidden() && !w.vella_page.progress.isHidden();
    shot(&w, "10-vella-installing", ok, &mut failures);
    w.set_vella(&VellaSetup { install: T3Install::Failed("Error: Cask 'vella' is unavailable".into()), ..missing.clone() });
    let ok = w.current() == PageKind::Builtin(SetupStep::Vella) && w.vella_page.spinner.isHidden() && !w.vella_page.progress.isHidden();
    shot(&w, "10-vella-failed", ok, &mut failures);
    if w.advance() != Advance::Next(vec![]) || w.current() != PageKind::Builtin(SetupStep::Arsenal) {
        failures.push("vella: Continue after a failure does not move on".into());
    }
    w.back();
    // A second try that finishes: the page moves on by itself.
    w.set_vella(&missing);
    w.advance();
    w.set_vella(&VellaSetup { install: T3Install::Working("Installing Vella with Homebrew…".into()), ..missing.clone() });
    w.set_vella(&VellaSetup { found: Some(vella_app.clone()), brew: true, install: T3Install::Idle });
    if w.current() != PageKind::Builtin(SetupStep::Arsenal) {
        failures.push("vella: a finished install does not move on".into());
    }
    w.back();
    let ok = w.vella_page.not_now.isHidden() && w.vella_page.add.is_selected() && w.vella_page.status.stringValue().to_string() == "Found Vella 2.1.2" && w.vella_page.spinner.isHidden();
    shot(&w, "10-vella-installed", ok, &mut failures);
    let advanced = w.advance();
    if advanced != Advance::Next(vec![]) {
        failures.push(format!("vella: Continue with Vella installed sent {advanced:?}"));
    }

    // Arsenal (public edition): Not now by default when it is not installed (Foster item 7, 3 Dec), its line and the
    // eight kinds; Continue with Add (picked) installs and waits; installed, Use it turns it on, and Not now turns it off
    // again. The real bundle on this Mac gives the icon (read only).
    let arsenal_app = ArsenalApp { path: "/Applications/Arsenal.app".into(), version: "1.0.2".into() };
    let missing = ArsenalSetup { found: None, brew: true, install: T3Install::Idle, on: false };
    w.set_arsenal(&missing);
    let p = &w.arsenal_page;
    let ok = w.current() == PageKind::Builtin(SetupStep::Arsenal) && !p.add.is_selected() && p.not_now.is_selected() && p.add.label() == "Add Arsenal"
        && p.status.stringValue().to_string() == "70 MB" && p.kinds.len() == 8 && p.spinner.isHidden();
    shot(&w, "10-arsenal-missing", ok, &mut failures);
    w.choose_arsenal(true);
    let waited = w.advance();
    if waited != Advance::Wait(vec![UiAction::InstallArsenal]) || w.current() != PageKind::Builtin(SetupStep::Arsenal) {
        failures.push(format!("arsenal: Continue with Add sent {waited:?}"));
    }
    w.set_arsenal(&ArsenalSetup { install: T3Install::Working("Installing Arsenal with Homebrew…".into()), ..missing.clone() });
    shot(&w, "10-arsenal-installing", !w.arsenal_page.spinner.isHidden() && !w.arsenal_page.progress.isHidden(), &mut failures);
    // Not now while that install runs: Setup moves on, and the install landing later leaves Arsenal off (review 5 Nov).
    w.choose_arsenal(false);
    let skipped = w.advance();
    if skipped != Advance::Next(vec![]) || w.set_arsenal(&ArsenalSetup { found: Some(arsenal_app.clone()), ..missing.clone() }) {
        failures.push(format!("arsenal: Not now during the install sent {skipped:?} or turned it on when it landed"));
    }
    // An install Continue waits for that lands: Heimdall uses it, and the page moves on.
    w.back();
    w.set_arsenal(&missing);
    w.choose_arsenal(true);
    let waited = w.advance();
    let landed = w.set_arsenal(&ArsenalSetup { found: Some(arsenal_app.clone()), ..missing.clone() });
    if waited != Advance::Wait(vec![UiAction::InstallArsenal]) || !landed || w.current() != PageKind::Builtin(SetupStep::Customise) {
        failures.push("arsenal: a finished install does not turn it on and move on".into());
    }
    w.back();
    let installed = ArsenalSetup { found: Some(arsenal_app.clone()), brew: true, install: T3Install::Idle, on: true };
    w.set_arsenal(&installed);
    let p = &w.arsenal_page;
    let ok = p.add.label() == "Use it" && p.add.is_selected() && p.status.stringValue().to_string() == "Found Arsenal 1.0.2" && !p.icon.isHidden();
    shot(&w, "10-arsenal-installed", ok, &mut failures);
    w.choose_arsenal(false);
    let off = w.advance();
    if off != Advance::Next(vec![UiAction::SetArsenal(false)]) {
        failures.push(format!("arsenal: Not now while on sent {off:?}"));
    }
    w.back();
    w.choose_arsenal(true);
    let again = w.advance();
    if again != Advance::Next(vec![]) || w.current() != PageKind::Builtin(SetupStep::Customise) {
        failures.push(format!("arsenal: Use it while on sent {again:?}"));
    }

    // Customise: the hero, the name, the marks, the wake words and the greeting; Continue goes to Getting ready.
    let ok = w.current() == PageKind::Builtin(SetupStep::Customise) && w.next.label() == "Continue" && w.custom.marks.len() == 12
        && w.custom.preview.greeting() == "Hi Ada. I’m Heimdall." && !w.custom.chips[2].isHidden() && w.custom.voice.stringValue().to_string() == "Edwin";
    shot(&w, "11-customise", ok, &mut failures);
    // A mark brings its persona at once (the field held the default name): the sparkle is Lumi, who speaks as Lottie.
    // The app's answers (identity, voice) come back as the menu's would; everything that shows the name follows.
    let mark_at = |w: &SetupWindow, name: &str| w.marks().iter().position(|i| *i == Icon::Symbol { name: name.into() }).unwrap_or(0);
    let sparkle = Icon::Symbol { name: "sparkle".into() };
    // The name field being edited when the mark is clicked (VM run 5 Nov: the chip and greeting lagged a click behind).
    let editing = w.window.makeFirstResponder(Some(&w.custom.field)) && w.is_editing(&w.custom.field);
    if !editing {
        failures.push("customise: the name field could not be put in editing for the mark check".into());
    }
    let sent = w.choose_mark(mark_at(&w, "sparkle"));
    if w.custom.wake.stringValue().to_string() != "“Lumi”" || w.custom.preview.greeting() != "Hi Ada. I’m Lumi." {
        failures.push(format!("customise: the chip says {} and the greeting {} right after the mark", w.custom.wake.stringValue(), w.custom.preview.greeting()));
    }
    let lumi = Identity { name: "Lumi".into(), icon: sparkle.clone(), ..ada.clone() };
    crate::identity::set(lumi.clone());
    w.set_identity(&lumi);
    w.set_voice(&crate::speech_voice::SpeechVoiceState { preset: "Lottie".into(), ..voice.clone() });
    let lottie = crate::speech_voice::SpeechVoiceAction::SetPreset("Lottie".into());
    let ok = sent == [UiAction::Identity(IdentityAction::SetIcon(sparkle.clone())), UiAction::Identity(IdentityAction::SetName("Lumi".into())), UiAction::SpeechVoice(lottie)]
        && w.custom.field.stringValue().to_string() == "Lumi" && w.primary_title() == "Continue" && w.custom.wake.stringValue().to_string() == "“Lumi”"
        && w.custom.voice.stringValue().to_string() == "Lottie" && w.custom.preview.greeting() == "Hi Ada. I’m Lumi." && w.window.title().to_string() == "Set Up Lumi"
        && w.welcome.title.stringValue().to_string() == "Welcome to Lumi" && w.welcome.tile.icon() == sparkle
        && w.voice_page.tiles.iter().filter(|(_, t)| t.is_selected()).count() == 1 && voice_chosen(&w.voice) == Some("Lottie");
    shot(&w, "11-customise-mark-lumi", ok, &mut failures);
    // A name the user typed stays when the mark changes; the voice still follows (none was picked on the Voice step).
    w.custom.field.setStringValue(&ns("Juno"));
    w.name_typed();
    let crown = Icon::Symbol { name: "crown".into() };
    let sent = w.choose_mark(mark_at(&w, "crown"));
    let jarvis = Identity { name: "Juno".into(), icon: crown.clone(), ..ada.clone() };
    crate::identity::set(jarvis.clone());
    w.set_identity(&jarvis);
    w.set_voice(&crate::speech_voice::SpeechVoiceState { preset: "Miles".into(), ..voice.clone() });
    let ok = sent == [UiAction::Identity(IdentityAction::SetIcon(crown)), UiAction::SpeechVoice(crate::speech_voice::SpeechVoiceAction::SetPreset("Miles".into()))]
        && w.window.title().to_string() == "Set Up Juno" && w.custom.voice.stringValue().to_string() == "Miles";
    shot(&w, "11-customise-mark-typed-name", ok, &mut failures);
    w.custom.field.setStringValue(&ns("Heimdall"));
    crate::identity::set(ada.clone());
    w.set_identity(&ada);
    w.set_voice(&voice);
    let moon = w.marks().iter().position(|i| *i == Icon::Symbol { name: "moon.stars".into() }).unwrap_or(0);
    let mark = w.mark_action(moon);
    let selene = Identity { icon: Icon::Symbol { name: "moon.stars".into() }, ..ada.clone() };
    crate::identity::set(selene.clone());
    w.set_identity(&selene);
    w.custom.field.setStringValue(&ns("Selene"));
    w.name_typed();
    let ok = mark == Some(UiAction::Identity(IdentityAction::SetIcon(Icon::Symbol { name: "moon.stars".into() })))
        && w.custom.preview.greeting() == "Hi Ada. I’m Selene." && w.custom.wake.stringValue().to_string() == "“Selene”";
    shot(&w, "11-customise-last", ok, &mut failures);
    let next = w.advance();
    if next != Advance::Next(vec![UiAction::Identity(IdentityAction::SetName("Selene".into()))]) || w.current() != PageKind::Builtin(SetupStep::Models) {
        failures.push(format!("customise: Continue sent {next:?}"));
    }

    // Getting ready (public edition), the last step: one row per model (its size waiting, its progress, a check when it
    // is in place, the reason and Retry when it failed), then the voice, listening, the decider and the agent; Start
    // stays off until every row is green (Toby, 5 Nov 02:36).
    let row = |title: &str, detail: Option<&str>, symbol: &str, done: u64, total: u64, state: DownloadState| ModelDownload {
        title: title.into(), detail: detail.map(Into::into), symbol: symbol.into(), done, total, state,
    };
    // The public edition's groups as the app sends them (VM run 14 Nov: ten rows once all were in, the phrase card
    // pushed under the fold): the separator and memory search's ranking model with them.
    let rows = |p: DownloadState, s: DownloadState, d: DownloadState, e: DownloadState, done: u64| {
        let (moss, ranking) = (s.clone(), e.clone());
        ModelDownloads { rows: vec![
            row("Parakeet", None, "waveform", if p == DownloadState::Done { 632_165_613 } else { 0 }, 632_165_613, p),
            row("Speakers", None, "person.2.wave.2", if s == DownloadState::Done { 158_235_581 } else { 0 }, 158_235_581, s),
            row("Decider", Some("4-bit"), "target", done, 1_367_819_482, d),
            row("MossFormer2", None, "arrow.triangle.branch", if moss == DownloadState::Done { 91_300_000 } else { 0 }, 91_300_000, moss),
            row(downloads::MEMORY_MODEL, None, "magnifyingglass", 0, 1_525_787_092, e),
            row(RANKING_TITLE, None, "list.number", 0, 1_203_021_367, ranking),
        ] }
    };
    use DownloadState::{Done, Downloading, Failed, Waiting};
    let ready_row = |key: &str, title: &str, detail: &str, symbol: &str, state: ReadyState| ReadyRow { key: key.into(), title: title.into(), detail: (!detail.is_empty()).then(|| detail.into()), symbol: symbol.into(), state };
    // As the app sends them: no input names none; listening waits while a listening model downloads, then for sound
    // from the microphone.
    let readiness_with = |mic: ReadyState, decider: ReadyState, agent: ReadyState, voice: ReadyState| {
        let listening = match (&decider, &mic) {
            (ReadyState::Ready, ReadyState::Ready) => ReadyState::Ready,
            (ReadyState::Ready, _) => ReadyState::Blocked { words: "Waits for the microphone".into() },
            _ => ReadyState::Blocked { words: "Waits for its models".into() },
        };
        SetupReadiness { rows: vec![
            ready_row("microphone", "Microphone", if matches!(mic, ReadyState::Problem { .. }) { "" } else { "MacBook Pro Microphone" }, "mic.fill", mic),
            ready_row("voice", "Voice", if cfg!(feature = "public") { "Pokka Mini \u{b7} Nova (EN)" } else { "Phonon S \u{b7} Edwin" }, "speaker.wave.2.fill", voice),
            ready_row("listening", "Listening", "Parakeet Ultra", "waveform", listening),
            ready_row("decider", "Decider", if cfg!(feature = "public") { "Decider V13" } else { "V8 4-bit" }, "target", decider),
            ready_row("agent", "Agent", if cfg!(feature = "public") { "Claude Code" } else { "Claude Haiku 5.5 \u{b7} OpenCode Go" }, "sparkles", agent),
        ] }
    };
    // Memory search's own row once its model is in (it stands for its download row).
    let with_memory = |mut r: SetupReadiness| {
        r.rows.insert(4, ready_row("memory", "Memory search", "EmbeddingGemma 2", "magnifyingglass", ReadyState::Ready));
        r
    };
    let readiness = |agent: ReadyState, voice: ReadyState| with_memory(readiness_with(ReadyState::Ready, ReadyState::Ready, agent, voice));
    let downloading = ReadyState::Working { words: "Downloading".into(), progress: Some((612_000_000, 1_367_819_482)) };
    let decider_failed = ReadyState::Problem { why: "No connection to Hugging Face".into(), fix: Some(ReadyFix::Action { title: "Retry".into(), action: Box::new(UiAction::RetryModelDownloads) }) };
    let no_mic = ReadyState::Problem { why: "No microphone found".into(), fix: Some(ReadyFix::Step { title: "Choose…".into(), step: SetupStep::Microphone }) };
    let choose = ReadyState::Problem { why: "No agent chosen yet".into(), fix: Some(ReadyFix::Step { title: "Choose…".into(), step: SetupStep::Providers }) };
    let asking = ReadyState::Working { words: "Asking it a first question…".into(), progress: None };
    let learning = ReadyState::Working { words: "Learning the voice…".into(), progress: None };
    let all_done = ModelDownloads { rows: rows(Done, Done, Done, Done, 1_367_819_482).rows.into_iter().map(|r| ModelDownload { done: r.total, ..r }).collect() };
    let ready_states = [
        ("12-ready-downloading", rows(Done, Done, Downloading, Waiting, 612_000_000), readiness_with(ReadyState::Blocked { words: "Waits for listening".into() }, downloading, asking.clone(), learning.clone()), false),
        ("12-ready-failed", rows(Done, Done, Failed("No connection to Hugging Face".into()), Waiting, 612_000_000), readiness_with(ReadyState::Ready, decider_failed, asking.clone(), learning), false),
        ("12-ready-no-mic", all_done.clone(), with_memory(readiness_with(no_mic, ReadyState::Ready, ReadyState::Ready, ReadyState::Ready)), false),
        ("12-ready-no-agent", all_done.clone(), readiness(choose, ReadyState::Ready), false),
        ("12-ready-all-green", all_done.clone(), readiness(ReadyState::Ready, ReadyState::Ready), true),
        // The most rows the app sends: System Audio not allowed yet and This Mac's model as the agent. The page scrolls
        // so the card is in view.
        ("12-ready-most-rows", all_done.clone(), {
            let mut r = readiness(ReadyState::Ready, ReadyState::Ready);
            let allow = ReadyFix::Action { title: "Allow…".into(), action: Box::new(UiAction::AskSystemAudio) };
            r.rows.insert(5, ready_row("system-audio", "System audio", "", "waveform.circle", ReadyState::Optional { why: "Off".into(), fix: Some(allow) }));
            r.rows.insert(6, ready_row("engine", "This Mac", "Qwen3.8 27B · 4-bit", "desktopcomputer", ReadyState::Ready));
            r
        }, true),
    ];
    for (name, state, ready, start) in ready_states {
        w.set_downloads(&state);
        w.set_readiness(&ready);
        let p = &w.downloads_page;
        let shown = p.rows.iter().filter(|r| !r.row.isHidden()).count();
        let bars = p.rows.iter().filter(|r| !r.row.isHidden() && !r.bar.track.isHidden()).count();
        let fixes: Vec<String> = p.rows.iter().filter(|r| !r.row.isHidden() && !r.retry.isHidden()).map(|r| r.retry.label()).collect();
        // Rows by their title, as `lines` lists them.
        let listed = downloads::lines(&state, &ready);
        let at = |title: &str| listed.iter().position(|(l, _)| l.title == title).unwrap_or(usize::MAX);
        let slot = |title: &str| p.rows.get(at(title));
        let words = slot("Decider").map(|r| r.state.stringValue().to_string()).unwrap_or_default();
        // Every row green, or every row but a failed microphone's: the phrase card stands in for Start (Toby, 5 Nov 09:44).
        let card = !w.phrase_card.band.isHidden();
        // VM run 14 Nov: with ten rows the card sat under the fold. At the default size it is in view, whole.
        if card && !w.phrase_card_in_view() {
            failures.push(format!("{name}: the phrase card is out of view"));
        }
        // No model's internal name for memory search's ranking (VM run 14 Nov: "Qwen3-Reranker-0.6B").
        if listed.iter().any(|(l, _)| l.title.contains("Qwen")) {
            failures.push(format!("{name}: a row shows an internal model name"));
        }
        let ok = w.current() == PageKind::Builtin(SetupStep::Models) && shown == listed.len()
            && w.next.label() == "Start Selene" && w.next.isEnabled() == start
            && match name {
                "12-ready-downloading" => bars == 1 && words == "612 MB of 1.4 GB" && fixes.is_empty() && slot("Agent").is_some_and(|r| !r.spinner.isHidden())
                    && slot("Microphone").is_some_and(|r| r.spinner.isHidden()) && slot("Listening").is_some_and(|r| r.spinner.isHidden()),
                "12-ready-failed" => fixes == ["Retry"] && w.fix_at(at("Decider")) == Some(ReadyFix::Action { title: "Retry".into(), action: Box::new(UiAction::RetryModelDownloads) }),
                // No microphone at all: the card says so, with Choose… and Start without speaking.
                "12-ready-no-mic" => fixes == ["Choose…"] && matches!(w.fix_at(at("Microphone")), Some(ReadyFix::Step { step: SetupStep::Microphone, .. }))
                    && slot("Listening").is_some_and(|r| r.check.isHidden() && r.spinner.isHidden())
                    && card && !w.phrase_card.silent.isHidden() && w.phrase_card.fix.label() == "Choose…" && w.phrase_fix_offered(),
                "12-ready-most-rows" => fixes == ["Allow…"] && card && w.phrase_card.state == Some(phrase::CardState::Waiting),
                "12-ready-no-agent" => fixes == ["Choose…"] && matches!(w.fix_at(at("Agent")), Some(ReadyFix::Step { step: SetupStep::Providers, .. })),
                _ => p.rows.iter().take(listed.len()).all(|r| !r.check.isHidden()) && card && w.phrase_card.state == Some(phrase::CardState::Waiting)
                    && w.phrase_card.words.stringValue().to_string() == "\u{201c}Selene, show me what you can do\u{201d}" && w.phrase_card.silent.isHidden(),
            };
        shot(&w, name, ok, &mut failures);
        let expected_adv = if start { Advance::Close(vec![]) } else { Advance::Stay };
        if w.advance() != expected_adv {
            failures.push(format!("{name}: Getting ready advance mismatch"));
        }
    }
    // The card's other states: sound arriving (the bars move), silence past the hint's wait, a capture that failed.
    w.phrase_hearing = true;
    w.sync_phrase();
    w.phrase_card.set_level(0.7);
    let ok = w.phrase_card.state == Some(phrase::CardState::Hearing) && w.phrase_card.line.isHidden() && w.phrase_card.bars.iter().any(|b| b.frame().size.height > 10.0);
    shot(&w, "12-phrase-hearing", ok, &mut failures);
    w.phrase_hearing = false;
    w.phrase_quiet_since = std::time::Instant::now().checked_sub(phrase::HINT_AFTER + std::time::Duration::from_secs(1));
    w.sync_phrase();
    let ok = w.phrase_card.state == Some(phrase::CardState::Hint) && w.phrase_card.line.stringValue().to_string() == phrase::HINT && w.phrase_card.silent.isHidden();
    shot(&w, "12-phrase-hint", ok, &mut failures);
    let retry = ReadyFix::Action { title: "Retry".into(), action: Box::new(UiAction::RetrySystemAudio) };
    let failed_capture = ReadyState::Problem { why: "Couldn't start listening: the audio system did not answer".into(), fix: Some(retry.clone()) };
    w.set_readiness(&with_memory(readiness_with(failed_capture, ReadyState::Ready, ReadyState::Ready, ReadyState::Ready)));
    let ok = matches!(&w.phrase_card.state, Some(phrase::CardState::Failed { .. })) && w.phrase_fix() == Some(retry) && !w.phrase_card.silent.isHidden()
        && w.phrase_card.fix.label() == "Retry" && w.next.isHidden() && w.phrase_card.bars.iter().all(|b| b.isHidden());
    shot(&w, "12-phrase-mic-failed", ok, &mut failures);
    let closed = w.finish();
    if closed != Advance::Close(vec![]) {
        failures.push(format!("ready: the phrase's close sent {closed:?}"));
    }

    // Resized: the window at its minimum and widened; cards stay centred, the footer at the bottom right.
    let right_gap = |w: &SetupWindow, b: &Pad| w.footer.frame().size.width - (b.frame().origin.x + b.frame().size.width);
    for (name, step, size) in [("12-min-voice", SetupStep::Voice, NSSize::new(MIN.0, MIN.1)), ("12-wide-home", SetupStep::Home, NSSize::new(1100.0, 760.0))] {
        let mut r = fresh();
        r.show(&granted);
        r.set_identity(&ada);
        r.set_voice(&voice);
        r.set_home(&moving);
        r.go_to(step);
        let f = r.window.frame();
        r.window.setFrame_display(objc2_foundation::NSRect::new(f.origin, size), false);
        r.voice_page.lay();
        let footer = r.footer.frame();
        let ok = (right_gap(&r, &r.next) - FOOTER_PAD).abs() < 1.0 && (footer.origin.y + footer.size.height - r.window.frame().size.height).abs() < 1.0;
        shot(&r, name, ok, &mut failures);
    }
    crate::identity::set(Identity::default());
    match real_home {
        Some(h) => std::env::set_var("HOME", h),
        None => std::env::remove_var("HOME"),
    }

    // The status menu reaches the home step later: one Home Folder… row.
    let state = super::super::offscreen::demo_menu(mtm, |_| {});
    let rows = state.menu.itemArray().iter().filter(|i| i.action() == Some(sel!(openHomeFolder:)) && i.title().to_string() == "Home Folder…").count();
    if rows != 1 {
        failures.push(format!("menu: {rows} Home Folder… rows"));
    }
    // The status menu per edition: only the public one has the updater's row, right above Support the Developer.
    let check = UpdateRow { title: "Check for Updates…".into(), enabled: true };
    for (name, row) in [("menu-personal", None), ("menu-public", Some(check))] {
        let public = row.is_some();
        let state = super::super::offscreen::demo_menu(mtm, move |s| s.update_row = row);
        let titles: Vec<String> = state.menu.itemArray().iter().map(|i| i.title().to_string()).collect();
        let at = titles.iter().position(|t| t == "Check for Updates…");
        let support = titles.iter().position(|t| t == super::super::menu::SUPPORT_TITLE);
        let ok = if public { at.is_some() && at.map(|a| a + 1) == support } else { at.is_none() };
        if !ok {
            failures.push(format!("{name}: the updater's row at {at:?}, Support at {support:?}"));
        }
        let path = dir.join(format!("{name}.png"));
        let container = super::super::offscreen::stacked(&state.menu, super::super::offscreen::MENU_WIDTH, (5.0, 0.5), true, mtm);
        if !super::super::offscreen::capture_rounded(&path, &container, true) {
            failures.push(format!("{name}: not written"));
        }
    }
    failures
}

// ---- t3native ---- (Heimdall T3 only lab render)
/// Heimdall T3's Setup: the flow's order (Connect T3 Code third, no Providers) and the Connect T3 Code step not
/// connected, connected with nothing written, and connected with Claude Code written (its command, then a picked
/// row's), at real size into `dir` as `t3native-setup-*.png`. Returns what failed.
#[cfg(feature = "t3native")]
pub(crate) fn render_t3native(dir: &std::path::Path, mtm: MainThreadMarker) -> Vec<String> {
    std::fs::create_dir_all(dir).ok();
    let mut failures = vec![];
    crate::identity::set(Identity { name: "Heimdall".into(), user_name: "Ada".into(), icon: Icon::Helmet });
    let controller = super::super::Controller::new(mtm);
    let target: Retained<AnyObject> = Retained::into_super(Retained::into_super(controller.clone()));
    let real_home = std::env::var_os("HOME");
    std::env::set_var("HOME", "/Users/ada");
    // The first run copied the installed Heimdall's gaze calibration (integration review 21 Nov, Toby 01:28).
    crate::set_camera_note(Some("Calibration copied from Heimdall".into()));
    let mut w = SetupWindow::build(&target, mtm, false);
    let granted: Vec<_> = Permission::ALL.iter().map(|p| (*p, PermissionState::Granted)).collect();
    w.show(&granted);
    let builtin: Vec<SetupStep> = w.pages.iter().filter_map(|(k, _)| match k { PageKind::Builtin(s) => Some(*s), _ => None }).collect();
    println!("t3native setup flow: {builtin:?}");
    if builtin.get(2) != Some(&SetupStep::T3) || builtin.contains(&SetupStep::Providers) {
        failures.push(format!("setup flow: {builtin:?}"));
    }
    w.go(0);
    w.advance();
    w.name.field.setStringValue(&ns("Ada"));
    w.advance();
    if w.current() != PageKind::Builtin(SetupStep::T3) { failures.push(format!("Name's Continue lands on {:?}, not Connect T3 Code", w.current())); }
    let shot = |w: &SetupWindow, name: &str, ok: bool, failures: &mut Vec<String>| {
        let path = dir.join(format!("t3native-setup-{name}.png"));
        if !super::super::agent_render::capture_window(&w.window, &path) { failures.push(format!("{name}: not written")); }
        if !ok { failures.push(format!("{name}: controls in the wrong state")); }
        println!("{} {}", if ok { "ok  " } else { "FAIL" }, path.display());
    };
    let found = T3App { path: "/Applications/T3 Code (Beta).app".into(), name: "T3 Code (Beta)".into(), version: "0.1.3".into(), supports_v2: true };
    let states = [
        ("not-connected", T3Setup { found: Some(found.clone()), connect_allowed: false, harness_mcp: demo_harness(&[]), ..Default::default() }, false),
        ("connected-none-written", T3Setup { found: Some(found.clone()), connect_allowed: true, harness_mcp: demo_harness(&[]), ..Default::default() }, false),
        ("connected-claude-written", T3Setup { found: Some(found.clone()), connect_allowed: true, harness_mcp: demo_harness(&["claude"]), ..Default::default() }, true),
        // After Connect: every harness T3 Code found has its entry, without a Write click.
        ("connected-all-written", T3Setup { found: Some(found.clone()), connect_allowed: true, harness_mcp: demo_harness(&["claude", "codex", "grok", "antigravity", "opencode"]), ..Default::default() }, true),
        // T3 Code finds two of the five: only theirs show.
        ("connected-two-found", T3Setup { found: Some(found.clone()), connect_allowed: true, harness_mcp: demo_harness(&["claude", "codex"]).into_iter().filter(|h| h.written).collect(), ..Default::default() }, true),
    ];
    for (name, state, can_continue) in states {
        w.set_t3(&state);
        let p = &w.t3_page;
        let ok = w.current() == PageKind::Builtin(SetupStep::T3) && w.next.isEnabled() == can_continue && !p.harness_band.isHidden() && !p.command_band.isHidden()
            && p.harness_rows.iter().enumerate().all(|(i, r)| r.row.isHidden() == (i >= state.harness_mcp.len()));
        // The command shown: the first harness not written yet.
        let shown = super::pages::harness_shown(&state.harness_mcp, None).map(|i| state.harness_mcp[i].command.clone()).unwrap_or_default();
        let ok = ok && p.command.stringValue().to_string() == shown;
        shot(&w, name, ok, &mut failures);
        if !can_continue && w.advance() != Advance::Stay { failures.push(format!("{name}: Continue moved on")); }
    }
    // T3 Code finds no coding agent: no card, and the line says what to do; Continue waits.
    let none = T3Setup { found: Some(found.clone()), connect_allowed: true, note: Some("No coding agent found. Add one in T3 Code.".into()), ..Default::default() };
    w.set_t3(&none);
    let ok = w.t3_page.harness_band.isHidden() && !w.t3_page.note.isHidden() && !w.next.isEnabled();
    shot(&w, "connected-none-found", ok, &mut failures);
    w.set_t3(&states_back(&found));
    // A click on Grok's row picks it: its command shows.
    w.pick_harness(2);
    let shown = w.t3_page.command.stringValue().to_string();
    let ok = shown.starts_with("# ~/.grok/config.toml") && shown.contains("[mcp_servers.heimdall_t3]");
    shot(&w, "grok-picked", ok, &mut failures);
    // Write on Codex: sent, and Codex is picked.
    let sent = w.write_harness(1);
    if sent != Some(UiAction::WriteHarnessMcp("codex".into())) { failures.push(format!("Write sent {sent:?}")); }
    // The Camera step says the calibration was copied.
    match w.pages.iter().position(|(k, _)| *k == PageKind::Extra(super::CAMERA_EXTRA)) {
        Some(i) => {
            w.go(i);
            let mut words = vec![];
            super::super::t3native_render::view_words_of(&w.pages[i].1, &mut words);
            shot(&w, "camera-calibration-copied", words.iter().any(|t| t == "Calibration copied from Heimdall"), &mut failures);
        }
        None => failures.push("no Camera step in Heimdall T3's Setup".into()),
    }
    crate::set_camera_note(None);
    w.window.close();
    match real_home { Some(h) => std::env::set_var("HOME", h), None => std::env::remove_var("HOME") }
    for f in &failures { eprintln!("FAILED {f}"); }
    failures
}

#[cfg(feature = "t3native")]
fn states_back(found: &T3App) -> T3Setup {
    T3Setup { found: Some(found.clone()), connect_allowed: true, harness_mcp: demo_harness(&[]), ..Default::default() }
}

#[cfg(feature = "t3native")]
fn demo_harness(written: &[&str]) -> Vec<HarnessMcpRow> {
    super::super::t3native_render::demo_harness_rows(written)
}

// ---- public-t3 (t3pub/edition, 28 Nov) ----
/// The relay-only public edition's Setup offscreen at real size (`heimdall-ui-demo --public-t3 <dir>`): the flow (no
/// Providers, Connect T3 Code third, the public steps kept), Connect T3 Code in every state a stranger meets (T3 Code
/// missing, installing, found, waiting for T3's answer, no agent account, connected), and the update's one-page Setup
/// (Done, no Back, no dots). Returns what failed.
#[cfg(all(feature = "public", feature = "relay-only"))]
pub(crate) fn render_public_t3(dir: &std::path::Path, mtm: MainThreadMarker) -> Vec<String> {
    std::fs::create_dir_all(dir).ok();
    let mut failures = vec![];
    crate::identity::set(Identity { name: "Heimdall".into(), user_name: "Ada".into(), icon: Icon::Helmet });
    let controller = super::super::Controller::new(mtm);
    let target: Retained<AnyObject> = Retained::into_super(Retained::into_super(controller.clone()));
    let mut w = SetupWindow::build(&target, mtm, true);
    let granted: Vec<_> = Permission::ALL.iter().map(|p| (*p, PermissionState::Granted)).collect();
    w.show(&granted);
    let builtin: Vec<SetupStep> = w.pages.iter().filter_map(|(k, _)| match k { PageKind::Builtin(s) => Some(*s), _ => None }).collect();
    println!("public relay-only setup flow: {builtin:?}");
    if builtin.get(2) != Some(&SetupStep::T3)
        || builtin.contains(&SetupStep::Providers)
        || ![
            SetupStep::Decider,
            SetupStep::Voice,
            SetupStep::Permissions,
            SetupStep::Microphone,
            SetupStep::Home,
            SetupStep::Harnesses,
            SetupStep::Vella,
            SetupStep::Arsenal,
            SetupStep::Customise,
            SetupStep::Models,
        ]
        .iter()
        .all(|s| builtin.contains(s))
    {
        failures.push(format!("setup flow: {builtin:?}"));
    }
    w.go(0);
    w.advance();
    w.name.field.setStringValue(&ns("Ada"));
    w.advance();
    if w.current() != PageKind::Builtin(SetupStep::T3) { failures.push(format!("Name's Continue lands on {:?}, not Connect T3 Code", w.current())); }
    let shot = |w: &SetupWindow, name: &str, ok: bool, failures: &mut Vec<String>| {
        let path = dir.join(format!("public-t3-setup-{name}.png"));
        if !super::super::agent_render::capture_window(&w.window, &path) { failures.push(format!("{name}: not written")); }
        if !ok { failures.push(format!("{name}: controls in the wrong state")); }
        println!("{} {}", if ok { "ok  " } else { "FAIL" }, path.display());
    };
    let cli = "/Applications/Heimdall Alpha.app/Contents/MacOS/heimdall-emergency";
    let rows = |written: &[&str]| -> Vec<HarnessMcpRow> {
        [
            ("claude", "Claude Code", format!("claude mcp add --scope user heimdall -- '{cli}' mcp")),
            ("codex", "Codex", format!("# ~/.codex/config.toml\n[mcp_servers.heimdall]\ncommand = \"{cli}\"\nargs = [\"mcp\"]\nenv_vars = [\"T3CODE_THREAD_ID\"]")),
            ("antigravity", "Antigravity", format!("# ~/.antigravity/mcp.json\n{{\"heimdall\": {{\"command\": \"{cli}\", \"args\": [\"mcp\"]}}}}")),
            ("grok", "Grok", format!("# ~/.grok/config.toml\n[mcp_servers.heimdall]\ncommand = \"{cli}\"\nargs = [\"mcp\"]\nenabled = true")),
            ("opencode", "OpenCode", format!("# ~/.config/opencode/config.json\n{{\"mcp\": {{\"heimdall\": {{\"command\": [\"{cli}\", \"mcp\"]}}}}}}")),
            ("muse", "Muse Code", format!("# ~/.muse/mcp.json\n{{\"heimdall\": {{\"command\": \"{cli}\", \"args\": [\"mcp\"]}}}}")),
        ]
        .into_iter()
        .map(|(id, label, command)| HarnessMcpRow { id: id.into(), label: label.into(), written: written.contains(&id), command })
        .collect()
    };
    let found = T3App { path: "/Users/ada/Applications/T3 Code (Beta).app".into(), name: "T3 Code (Beta)".into(), version: "0.1.13".into(), supports_v2: true };
    let no_account = "Sign in to Claude Code, Codex, Antigravity, Grok, OpenCode, or Muse Code in T3 Code. Heimdall keeps listening meanwhile.";
    // (name, state, Continue enabled, the Open T3 Code row shown)
    let states = [
        ("t3-missing", T3Setup { found: None, harness_mcp: rows(&[]), ..Default::default() }, true, false),
        ("t3-installing", T3Setup { found: None, install: T3Install::Working("Downloading T3 Code… 41%".into()), harness_mcp: rows(&[]), ..Default::default() }, false, false),
        ("t3-install-failed", T3Setup { found: None, install: T3Install::Failed("No connection".into()), harness_mcp: rows(&[]), ..Default::default() }, true, false),
        ("t3-found", T3Setup { found: Some(found.clone()), harness_mcp: rows(&[]), ..Default::default() }, true, false),
        ("pairing-unreadable", T3Setup { found: Some(found.clone()), harness_mcp: rows(&[]),
            note: Some("This version can\u{2019}t read the old T3 Code connection. Connect again.".into()), ..Default::default() }, true, false),
        ("waiting-for-t3", T3Setup { found: Some(found.clone()), connect_allowed: true, harness_mcp: rows(&["claude", "codex"]), unanswered: true,
            note: Some("Waiting for T3 Code to answer. Keep it open.".into()), ..Default::default() }, true, true),
        ("no-agent-account", T3Setup { found: Some(found.clone()), connect_allowed: true, harness_mcp: rows(&[]),
            note: Some(no_account.into()), no_account: Some(no_account.into()), ..Default::default() }, true, true),
        ("connected", T3Setup { found: Some(found.clone()), connect_allowed: true, harness_mcp: rows(&["claude", "codex", "antigravity"]), ..Default::default() }, true, false),
    ];
    let words_of = |w: &SetupWindow| { let mut out = vec![]; page_words(&w.pages[w.current].1, &mut out); out };
    for (name, state, can_continue, account) in states.clone() {
        w.set_t3(&state);
        let p = &w.t3_page;
        let words = words_of(&w);
        let ok = w.current() == PageKind::Builtin(SetupStep::T3) && w.next.isEnabled() == can_continue && p.account.row.isHidden() != account
            && !words.iter().any(|t| t.contains("Heimdall T3") || t.contains("heimdall_t3"))
            && (name != "no-agent-account" || words.iter().any(|t| t == no_account))
            && w.primary_title() == if name == "connected" || !can_continue { w.primary_title() } else { "Continue Without Agent".into() };
        shot(&w, name, ok, &mut failures);
        if !can_continue && w.advance() != Advance::Stay { failures.push(format!("{name}: Continue moved on")); }
    }
    // ---- pub1204 custom ---- Local/custom server row only appears when a custom server is explicitly configured;
    // never clutters Connect AI with an "Advanced · Use a local or custom model instead" banner (Toby, 24 Dec 01:51).
    for (name, custom, connected) in [("custom-none", None, true), ("custom-connected", Some("127.0.0.1:8127"), true), ("custom-before-connect", Some("127.0.0.1:8127"), false)] {
        w.set_t3(&T3Setup { found: Some(found.clone()), connect_allowed: connected, custom: custom.map(str::to_owned), ..Default::default() });
        let words = words_of(&w);
        let shown = !w.t3_page.local_band.isHidden();
        let want_shown = crate::RELAY_ONLY && cfg!(feature = "public") && custom.is_some();
        let ok = shown == want_shown
            && (!shown || words.iter().any(|t| t.contains("127.0.0.1:8127")));
        shot(&w, name, ok, &mut failures);
    }
    // No agent account: Continue goes on to the next step (never a dead end), and Open T3 Code is there.
    let state = |n: &str| states.iter().find(|s| s.0 == n).expect("a state").1.clone();
    w.set_t3(&state("no-agent-account"));
    if !matches!(w.advance(), Advance::Next(_)) { failures.push("no-agent-account: Continue did not move on".into()); }
    // The update's Setup: Connect T3 Code alone, Done, no Back and no dots; Done closes it.
    w.set_update_only(true);
    for (name, n, button) in [("update-connected", "connected", "Done"), ("update-no-agent-account", "no-agent-account", "Not Now"), ("update-t3-missing", "t3-missing", "Not Now")] {
        w.set_t3(&state(n));
        let ok = w.current() == PageKind::Builtin(SetupStep::T3) && w.back.isHidden() && w.dots.isHidden() && w.primary_title() == button && w.next.isEnabled();
        shot(&w, name, ok, &mut failures);
    }
    if !matches!(w.advance(), Advance::Close(_)) { failures.push("update: Done did not close Setup".into()); }
    w.set_update_only(false);
    if w.dots.isHidden() { failures.push("the whole tour again: dots still hidden".into()); }
    w.window.close();
    for f in &failures { eprintln!("FAILED {f}"); }
    failures
}

/// Every button title and text field under `v` (the public renders' word checks).
#[cfg(all(feature = "public", feature = "relay-only"))]
fn page_words(v: &objc2_app_kit::NSView, out: &mut Vec<String>) {
    if let Some(b) = v.downcast_ref::<objc2_app_kit::NSButton>() { out.push(b.attributedTitle().string().to_string()); }
    if let Some(t) = v.downcast_ref::<objc2_app_kit::NSTextField>() { out.push(t.stringValue().to_string()); }
    for s in v.subviews().iter() { page_words(&s, out); }
}
