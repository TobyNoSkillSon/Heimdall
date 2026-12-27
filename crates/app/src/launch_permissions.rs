//! The permissions Heimdall needs, checked at every launch once Setup was allowed (VM run 14 Nov, upgrade from
//! alpha.1): macOS ties the microphone, Screen Recording and Accessibility grants to the app's signature, an ad-hoc
//! build's signature changes with every build, and the grant stays with the old one. Setup's Allow page asks once and
//! remembers that it asked, so after the upgrade nothing asked again, even after `tccutil reset Microphone`, and the
//! Microphone row said "No sound from …" for good.
//!
//! At launch: the microphone (required) is asked for when macOS has no answer for it (the prompt is the user's own;
//! Setup already got their consent), and is a red pill that opens its System Settings pane when denied, until
//! `permission_health` sees it back. Screen Recording and Accessibility are optional in Setup, so they count as lost
//! only when this app was once seen holding them (`ui::permissions::granted_once`; a record alpha.1 did not keep).
//! Only for parts that are on: the microphone while Listening is on, Screen Recording while Seeing is on. System Audio
//! Recording has no status call; its denial is read from silent taps (`system_audio_health`).
use ui::{Permission, PermissionState};

/// One red pill: (health key, part, permission, label, action). The keys are `permission_health`'s, so the grant coming
/// back clears the pill.
pub(crate) type Pill = (&'static str, ui::Part, Permission, &'static str, &'static str);

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Ask macOS for the microphone (`AVCaptureDevice` says not determined).
    pub request_mic: bool,
    /// Ask macOS for Screen Recording (`CGRequestScreenCaptureAccess` shows its prompt only when macOS has no answer
    /// for this build).
    pub request_screen: bool,
    pub pills: Vec<Pill>,
}

pub(crate) const MIC_LOST: Pill = (
    "permission:mic",
    ui::Part::Microphone,
    Permission::Microphone,
    "Microphone access lost",
    "macOS can drop it after an update. Click to open System Settings \u{25b8} Privacy & Security \u{25b8} Microphone and turn Heimdall on",
);
pub(crate) const SCREEN_LOST: Pill = (
    "permission:screen",
    ui::Part::Screen,
    Permission::ScreenRecording,
    "Screen Recording access lost",
    "macOS can drop it after an update. Click to open System Settings \u{25b8} Privacy & Security \u{25b8} Screen Recording and turn Heimdall on",
);
pub(crate) const ACCESSIBILITY_LOST: Pill = (
    "permission:accessibility",
    ui::Part::Heimdall,
    Permission::Accessibility,
    "Accessibility access lost",
    "macOS can drop it after an update. Click to open System Settings \u{25b8} Privacy & Security \u{25b8} Accessibility and turn Heimdall on",
);

fn state(states: &[(Permission, PermissionState)], p: Permission) -> Option<PermissionState> {
    states.iter().find(|(q, _)| *q == p).map(|(_, s)| *s)
}

/// What the launch does about each permission. `setup_allowed`: Setup's Allow All was pressed (`setup_requested`);
/// before that Setup's own Allow page asks. `granted_once`: the permissions this app was ever seen holding.
pub(crate) fn plan(setup_allowed: bool, listening_on: bool, seeing_on: bool, states: &[(Permission, PermissionState)], granted_once: &[Permission]) -> Plan {
    let mut plan = Plan::default();
    if !setup_allowed {
        return plan;
    }
    match state(states, Permission::Microphone) {
        Some(PermissionState::NotDetermined) if listening_on => plan.request_mic = true,
        Some(PermissionState::Denied) if listening_on => plan.pills.push(MIC_LOST),
        _ => {}
    }
    // Screen Recording has no "not asked" state of its own (Setup's ledger says it asked): a grant once held and gone is
    // asked for again, which macOS shows only to a build it has no answer for, and shown as lost.
    let lost = |p| granted_once.contains(&p) && state(states, p).is_some_and(|s| s != PermissionState::Granted);
    if seeing_on && lost(Permission::ScreenRecording) {
        plan.request_screen = true;
        plan.pills.push(SCREEN_LOST);
    }
    if lost(Permission::Accessibility) {
        plan.pills.push(ACCESSIBILITY_LOST);
    }
    plan
}

/// Whether macOS denies the microphone now (Getting ready's Microphone row, `setup_ready::microphone_access`).
pub(crate) fn mic_denied(states: &[(Permission, PermissionState)]) -> bool {
    state(states, Permission::Microphone) == Some(PermissionState::Denied)
}

// ---- n1122/misc: macOS's own prompts at launch (bug note 2026-11-21T19-24-49) ----

/// The prompts a launch raises for Screen Recording and Accessibility, so macOS lists Heimdall and Toby clicks once
/// instead of hunting with '+' (Toby, 21 Nov: "I would actually much prefer if you just give me pop-ups so that I can
/// just, you know, click it.").
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Prompts {
    /// `CGRequestScreenCaptureAccess`.
    pub screen: bool,
    /// `AXIsProcessTrustedWithOptions` with its prompt on.
    pub accessibility: bool,
}

/// Which prompts this launch raises. `prompted`: the permissions asked for at a launch since they were last seen
/// granted (`ui::permissions::prompted`; seeing the grant clears it, `remember_grants`). A permission is asked for when
/// Setup was allowed, it is not granted, its part is on (Screen Recording while Seeing is on; Accessibility always)
/// and it was not asked since: once per loss, never again at each update (review 22 Nov S12: a switch he turned off
/// looks like a grant an update lost, and each nightly build asked for it again). Setup's Allow All and Open Settings
/// still ask on his click. The microphone and camera are asked where they start (`plan::request_mic`, camera.rs);
/// System Audio has no request call (the first tap asks).
pub(crate) fn launch_prompts(setup_allowed: bool, seeing_on: bool, states: &[(Permission, PermissionState)], prompted: &[(Permission, String)]) -> Prompts {
    let ask = |p: Permission| setup_allowed && state(states, p).is_some_and(|s| s != PermissionState::Granted) && !prompted.iter().any(|(q, _)| *q == p);
    Prompts { screen: seeing_on && ask(Permission::ScreenRecording), accessibility: ask(Permission::Accessibility) }
}

/// Whether this launch asks macOS for Screen Recording. In Heimdall T3 only by `launch_prompts`: its once-per-loss
/// rule also holds for a grant once held (`Plan::request_screen` asks at every launch; review 22 Nov S12).
pub(crate) fn asks_for_screen(t3: bool, plan: &Plan, prompts: &Prompts) -> bool {
    if t3 { prompts.screen } else { plan.request_screen }
}

#[cfg(test)]
mod prompt_tests {
    use super::*;
    use PermissionState::*;

    fn states(screen: PermissionState, ax: PermissionState) -> Vec<(Permission, PermissionState)> {
        vec![(Permission::Microphone, Granted), (Permission::ScreenRecording, screen), (Permission::Accessibility, ax)]
    }
    fn asked(build: &str) -> Vec<(Permission, String)> {
        vec![(Permission::ScreenRecording, build.into()), (Permission::Accessibility, build.into())]
    }
    const BOTH: Prompts = Prompts { screen: true, accessibility: true };

    /// Bug note 2026-11-21T19-24-49: a fresh Heimdall T3 that macOS has no answer for raises both prompts at launch,
    /// once; a relaunch raises none.
    #[test]
    fn a_build_never_asked_raises_macos_prompts_once() {
        assert_eq!(launch_prompts(true, true, &states(Denied, Denied), &[]), BOTH);
        assert_eq!(launch_prompts(true, true, &states(Denied, Denied), &asked("b1")), Prompts::default(), "once");
        assert_eq!(launch_prompts(true, true, &states(Granted, Granted), &[]), Prompts::default(), "granted: nothing");
        assert_eq!(launch_prompts(false, true, &states(Denied, Denied), &[]), Prompts::default(), "before Setup: Setup's Allow page asks");
    }

    /// His own "off" choices: Seeing off asks no Screen Recording; one asked and left off stays his "no".
    #[test]
    fn tobys_off_choices_are_respected() {
        assert_eq!(launch_prompts(true, false, &states(Denied, Granted), &[]), Prompts::default(), "Seeing off");
        assert_eq!(launch_prompts(true, true, &states(Denied, Denied), &asked("b0")), Prompts::default(), "declined before");
    }

    /// Review 22 Nov S12: a permission he held and switched off is asked for once, then never at an update, by neither
    /// path to macOS's prompt; a grant seen again and lost later is a new loss.
    #[test]
    fn a_switched_off_permission_is_not_asked_again_at_each_update() {
        let held = [Permission::ScreenRecording, Permission::Accessibility];
        let off = states(Denied, Denied);
        let first = launch_prompts(true, true, &off, &[]);
        assert_eq!(first, BOTH, "the loss: once");
        for update in ["b1", "b2", "b3"] {
            let prompts = launch_prompts(true, true, &off, &asked(update));
            let lost = plan(true, true, true, &off, &held);
            assert_eq!(prompts, Prompts::default(), "{update}");
            assert!(lost.request_screen && !asks_for_screen(true, &lost, &prompts), "{update}: nor by the lost grant's own request");
            assert!(asks_for_screen(false, &lost, &prompts), "the other editions as before");
        }
        // Granted again (`remember_grants` cleared the record), then lost.
        assert_eq!(launch_prompts(true, true, &off, &[]), BOTH);
    }
}

// ---- end n1122/misc ----

#[cfg(test)]
mod tests {
    use super::*;
    use PermissionState::*;

    fn states(mic: PermissionState, screen: PermissionState, ax: PermissionState) -> Vec<(Permission, PermissionState)> {
        vec![(Permission::Microphone, mic), (Permission::ScreenRecording, screen), (Permission::Accessibility, ax)]
    }
    const ALL: &[Permission] = &[Permission::Microphone, Permission::ScreenRecording, Permission::Accessibility];
    const NONE: &[Permission] = &[];

    /// VM run 14 Nov, phase 3: after `tccutil reset Microphone` the microphone was not determined and nothing asked.
    #[test]
    fn an_unanswered_microphone_is_asked_for_at_launch_after_setup() {
        let p = plan(true, true, true, &states(NotDetermined, Granted, Granted), NONE);
        assert_eq!(p, Plan { request_mic: true, ..Default::default() });
        // Before Setup's Allow All, Setup's Allow page asks; nothing at launch.
        assert_eq!(plan(false, true, true, &states(NotDetermined, Denied, Denied), ALL), Plan::default());
        // Listening off: no prompt for a part that is off.
        assert!(!plan(true, false, true, &states(NotDetermined, Granted, Granted), NONE).request_mic);
    }

    /// The upgrade: the grant stayed with alpha.1's signature. Denied is a pill that opens the Microphone pane, under the
    /// key `permission_health` clears when the grant comes back.
    #[test]
    fn a_denied_microphone_is_a_pill_to_system_settings() {
        let p = plan(true, true, false, &states(Denied, Denied, Granted), ALL);
        assert!(!p.request_mic);
        assert_eq!(p.pills, vec![MIC_LOST]);
        let (key, _, permission, label, action) = MIC_LOST;
        assert_eq!((key, permission), ("permission:mic", Permission::Microphone));
        assert_eq!(label, "Microphone access lost");
        assert!(action.contains("Privacy & Security \u{25b8} Microphone") && action.contains("update"), "{action}");
        assert!(mic_denied(&states(Denied, Granted, Granted)));
        assert!(!mic_denied(&states(NotDetermined, Granted, Granted)));
        // Everything granted: nothing to do.
        assert_eq!(plan(true, true, true, &states(Granted, Granted, Granted), ALL), Plan::default());
    }

    /// Screen Recording and Accessibility are optional: lost only when this app once held them, and Screen Recording
    /// only while Seeing is on. A user who skipped them gets no pill and no prompt at every launch.
    #[test]
    fn optional_grants_count_as_lost_only_when_once_held() {
        let p = plan(true, true, true, &states(Granted, Denied, Granted), ALL);
        assert!(p.request_screen && !p.request_mic);
        assert_eq!(p.pills, vec![SCREEN_LOST]);
        assert_eq!(plan(true, true, false, &states(Granted, Denied, Granted), ALL), Plan::default());
        assert_eq!(plan(true, true, true, &states(Granted, Granted, Denied), ALL).pills, vec![ACCESSIBILITY_LOST]);
        assert_eq!(plan(true, true, true, &states(Granted, Denied, Denied), NONE), Plan::default(), "never granted: declined, not lost");
    }
}
