//! Engine packages v1 menu choice rows (`Engine Packages ▸`): per-capability choice submenus
//! (`Decider`, `Speech`, `Transcription`, `Gaze`, `Gesture`), live refresh without restart,
//! explicit local code-trust approval prompt for unapproved custom executables, and local
//! author docs (overview README, wire protocol spec, and per-capability docs).
//!
//! No `heimdall_engines` dependency here: `crates/app` owns discovery/trust/execution and
//! pushes plain `EnginePackagesState` snapshots through `UiUpdate::EnginePackages`.
//!
//! Safety: every choice row carries a monotonically allocated, never-reused tag bound to
//! `(generation, capability, option_id, expected_needs_approval, pin)` so a stale menu click
//! racing a background rescan can never alias to a different package or silently grant trust.
//! An approval names the exact content pin the alert showed; a rescan that changes the
//! package's files drops the alert instead of approving the new content.

use std::collections::HashMap;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{sel, AllocAnyThread as _};
use objc2_app_kit::{
    NSControlStateValueOff, NSControlStateValueOn, NSMenu, NSMenuItem, NSMenuItemBadge,
    NSUserInterfaceLayoutDirection,
};
use objc2_foundation::MainThreadMarker;

use super::util::*;
use crate::model::{EngineCapabilityRow, EngineChoiceOption, EnginePackagesState, UiAction};

pub(crate) const MENU_TITLE: &str = "Engine Packages";
pub(crate) const MENU_ICON: &str = "cpu";
pub(crate) const REFRESH_TITLE: &str = "Refresh Engines";
pub(crate) const OPEN_FOLDER_TITLE: &str = "Open Engines Folder";
pub(crate) const DOCS_TITLE: &str = "Author Docs";

/// Local author documentation entries accessible from the app: overview, wire protocol, and every capability doc.
pub(crate) const DOC_ENTRIES: &[(Option<&str>, &str)] = &[
    (None, "Overview & Package Guide"),
    (Some("protocol"), "Wire Protocol (NDJSON v1)"),
    (Some("decider"), "Decider Protocol"),
    (Some("speech"), "Speech Protocol"),
    (Some("transcription"), "Transcription Protocol"),
    (Some("gaze"), "Gaze Protocol"),
    (Some("gesture"), "Gesture Protocol"),
];

/// Immutable identity bound to one menu choice item tag so stale indices after a rescan are rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChoiceToken {
    pub generation: u64,
    pub capability: String,
    pub option_id: String,
    pub expected_needs_approval: bool,
    /// The content pin the row showed when it was built (`None` for `legacy`).
    pub pin: Option<String>,
}

/// Local explicit approval dialog content shown before executing an unapproved custom engine package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApprovalPrompt {
    pub capability: String,
    pub capability_title: String,
    pub option_id: String,
    pub option_title: String,
    /// The exact verified content this approval is for.
    pub pin: String,
    pub title: String,
    pub message: String,
}

/// Outcome of clicking an engine choice row in the Mac menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChoiceClick {
    /// Stale tag after rescan, already active and healthy, or currently switching.
    Ignore,
    /// Approved, built-in profile, or `legacy`: switch off-main WITHOUT granting new custom code trust.
    Switch(UiAction),
    /// Unapproved custom executable: ask for explicit local code-trust approval first.
    Approve(ApprovalPrompt),
}

/// The short form of a content pin shown to Toby: its first 12 hex digits, after any `sha256:` prefix.
pub(crate) fn short_pin(pin: &str) -> String {
    let hex = pin.rsplit(':').next().unwrap_or(pin);
    hex.chars().filter(|c| c.is_ascii_hexdigit()).take(12).collect()
}

pub(crate) fn approval_prompt(
    capability: &str,
    capability_title: &str,
    option_id: &str,
    option_title: &str,
    pin: &str,
) -> ApprovalPrompt {
    let short = short_pin(pin);
    ApprovalPrompt {
        capability: capability.to_owned(),
        capability_title: capability_title.to_owned(),
        option_id: option_id.to_owned(),
        option_title: option_title.to_owned(),
        pin: pin.to_owned(),
        title: format!("Allow custom engine \u{201c}{option_title}\u{201d}?"),
        message: format!(
            "{capability_title} engine ({option_id}), fingerprint {short}\n\nThis runs a local executable from Heimdall\u{2019}s engines folder with your user permissions. Approval is bound to these verified files; if the files change, Heimdall will ask again."
        ),
    }
}

/// Whether a queued or open approval still describes the live catalog: same capability, same option, same content,
/// and nothing switching. A rescan that changed the package's files makes it stale, and it is dropped unshown.
pub(crate) fn approval_is_live(state: &EnginePackagesState, prompt: &ApprovalPrompt) -> bool {
    state
        .capabilities
        .iter()
        .find(|c| c.capability == prompt.capability)
        .filter(|c| c.state != "switching")
        .and_then(|c| c.options.iter().find(|o| o.id == prompt.option_id))
        .is_some_and(|o| o.pin.as_deref() == Some(prompt.pin.as_str()))
}

/// Resolves a menu item's monotonic tag against the current generation and live state.
/// Rejects any stale tag from an earlier scan/rebuild and re-verifies approval requirements
/// by exact `(capability, option_id)` in the live catalog.
pub(crate) fn resolve_token_click(
    state: &EnginePackagesState,
    tokens: &HashMap<isize, ChoiceToken>,
    current_gen: u64,
    tag: isize,
) -> ChoiceClick {
    let Some(token) = tokens.get(&tag) else {
        return ChoiceClick::Ignore;
    };
    if token.generation != current_gen {
        return ChoiceClick::Ignore;
    }
    let Some(cap) = state
        .capabilities
        .iter()
        .find(|c| c.capability == token.capability)
    else {
        return ChoiceClick::Ignore;
    };
    if cap.state == "switching" {
        return ChoiceClick::Ignore;
    }
    let Some(live_opt) = cap.options.iter().find(|o| o.id == token.option_id) else {
        return ChoiceClick::Ignore;
    };
    // The row showed other content than the catalog holds now: the in-place resync shows the new row.
    if live_opt.pin != token.pin {
        return ChoiceClick::Ignore;
    }
    if live_opt.id == cap.current && cap.state != "fallback" && cap.error.is_none() {
        return ChoiceClick::Ignore;
    }
    if token.expected_needs_approval || live_opt.needs_approval {
        // An approval is only ever for content Toby can be shown; a row without a pin cannot be approved.
        let Some(pin) = live_opt.pin.as_deref() else {
            return ChoiceClick::Ignore;
        };
        return ChoiceClick::Approve(approval_prompt(
            &cap.capability,
            &cap.title,
            &live_opt.id,
            &live_opt.title,
            pin,
        ));
    }
    ChoiceClick::Switch(UiAction::SelectEngine {
        capability: cap.capability.clone(),
        option: live_opt.id.clone(),
        local: true,
        approve_custom: false,
        pin: live_opt.pin.clone(),
    })
}

/// Verifies an approval confirmation against the live catalog before emitting an explicit trust grant.
/// The approval is emitted only while the live row still holds the exact content the alert showed.
pub(crate) fn confirm_approval(
    state: &EnginePackagesState,
    prompt: &ApprovalPrompt,
) -> Option<UiAction> {
    if !approval_is_live(state, prompt) {
        return None;
    }
    Some(UiAction::SelectEngine {
        capability: prompt.capability.clone(),
        option: prompt.option_id.clone(),
        local: true,
        approve_custom: true,
        pin: Some(prompt.pin.clone()),
    })
}

pub(crate) fn doc_action_for_tag(tag: isize) -> Option<UiAction> {
    let idx = usize::try_from(tag).ok()?;
    let (cap, _) = DOC_ENTRIES.get(idx)?;
    Some(UiAction::OpenEngineDoc(cap.map(str::to_owned)))
}

pub(crate) fn capability_icon(capability: &str) -> &'static str {
    match capability {
        "decider" => "tuningfork",
        "speech" => "waveform",
        "transcription" => "ear",
        "gaze" => "eye",
        "gesture" => "hand.raised",
        _ => "cpu",
    }
}

pub(crate) fn capability_value(cap: &EngineCapabilityRow) -> String {
    match cap.state.as_str() {
        "switching" => "Switching\u{2026}".into(),
        "fallback" => "Fallback".into(),
        _ => cap
            .options
            .iter()
            .find(|o| o.id == cap.current)
            .map(|o| o.title.clone())
            .unwrap_or_else(|| {
                if cap.current == "legacy" || cap.current.is_empty() {
                    "Current setting".into()
                } else {
                    cap.current.clone()
                }
            }),
    }
}

fn badge(text: &str) -> Retained<NSMenuItemBadge> {
    NSMenuItemBadge::initWithString(NSMenuItemBadge::alloc(), &ns(text))
}

/// Builds the `Engine Packages ▸` submenu, allocating fresh monotonic tags for this generation.
pub(crate) fn build_submenu(
    state: &EnginePackagesState,
    generation: u64,
    next_tag: &mut isize,
    target: Option<&AnyObject>,
    mtm: MainThreadMarker,
) -> (Retained<NSMenu>, HashMap<isize, ChoiceToken>) {
    let sub = NSMenu::new(mtm);
    sub.setAutoenablesItems(false);
    sub.setUserInterfaceLayoutDirection(NSUserInterfaceLayoutDirection::RightToLeft);

    let mut tokens: HashMap<isize, ChoiceToken> = HashMap::new();
    for cap in &state.capabilities {
        let cap_sub = NSMenu::new(mtm);
        cap_sub.setAutoenablesItems(false);
        cap_sub.setUserInterfaceLayoutDirection(NSUserInterfaceLayoutDirection::RightToLeft);

        if cap.state == "switching" {
            cap_sub.addItem(&caption_item("Switching engine\u{2026}", mtm));
        }
        if let Some(err) = &cap.error {
            let line = caption_item(err, mtm);
            line.setToolTip(Some(&ns(err)));
            cap_sub.addItem(&line);
        }

        for opt in &cap.options {
            *next_tag = next_tag.wrapping_add(1).max(1);
            let tag = *next_tag;
            tokens.insert(
                tag,
                ChoiceToken {
                    generation,
                    capability: cap.capability.clone(),
                    option_id: opt.id.clone(),
                    expected_needs_approval: opt.needs_approval,
                    pin: opt.pin.clone(),
                },
            );
            let item = menu_item(&opt.title, None, Some(sel!(chooseEngineOption:)), "", target, mtm);
            item.setTag(tag);
            item.setState(if opt.id == cap.current {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
            item.setEnabled(cap.state != "switching");
            if opt.needs_approval {
                item.setBadge(Some(&badge("Approve\u{2026}")));
                item.setToolTip(Some(&ns(
                    "Runs local executable code. Click to review and approve.",
                )));
            }
            cap_sub.addItem(&item);
        }

        let cap_item = super::menu::submenu_item(
            &cap.title,
            Some(capability_icon(&cap.capability)),
            &cap_sub,
            mtm,
        );
        cap_item.setBadge(Some(&badge(&capability_value(cap))));
        if let Some(err) = &cap.error {
            cap_item.setToolTip(Some(&ns(err)));
        }
        sub.addItem(&cap_item);
    }

    if !state.capabilities.is_empty() {
        sub.addItem(&NSMenuItem::separatorItem(mtm));
    }

    let refresh = menu_item(
        REFRESH_TITLE,
        Some("arrow.clockwise"),
        Some(sel!(refreshEnginePackages:)),
        "",
        target,
        mtm,
    );
    sub.addItem(&super::menu::keep_open(refresh, mtm));

    sub.addItem(&menu_item(
        OPEN_FOLDER_TITLE,
        Some("folder"),
        Some(sel!(openEnginesFolder:)),
        "",
        target,
        mtm,
    ));

    if !state.docs_available {
        show_menu_images(&sub);
        return (sub, tokens);
    }
    let docs_sub = NSMenu::new(mtm);
    docs_sub.setAutoenablesItems(false);
    docs_sub.setUserInterfaceLayoutDirection(NSUserInterfaceLayoutDirection::RightToLeft);
    for (idx, (cap, title)) in DOC_ENTRIES.iter().enumerate() {
        if idx == 2 {
            docs_sub.addItem(&NSMenuItem::separatorItem(mtm));
        }
        let icon = match cap {
            None => "doc.text",
            Some("protocol") => "curlybraces",
            Some(c) => capability_icon(c),
        };
        let doc_item = menu_item(title, Some(icon), Some(sel!(openEngineDoc:)), "", target, mtm);
        doc_item.setTag(idx as isize);
        docs_sub.addItem(&doc_item);
    }
    sub.addItem(&super::menu::submenu_item(DOCS_TITLE, Some("book"), &docs_sub, mtm));

    show_menu_images(&sub);
    (sub, tokens)
}

/// Appends the `Engine Packages ▸` row to the status menu when capabilities are populated.
pub(crate) fn add_item(
    state: &mut super::State,
    menu: &NSMenu,
    target: Option<&AnyObject>,
    mtm: MainThreadMarker,
) {
    if state.engine_packages.capabilities.is_empty() {
        state.engine_packages_item = None;
        state.engine_choice_tokens.clear();
        return;
    }
    state.engine_choice_gen = state.engine_choice_gen.wrapping_add(1).max(1);
    let gen = state.engine_choice_gen;
    let (sub, tokens) = build_submenu(
        &state.engine_packages,
        gen,
        &mut state.next_engine_choice_tag,
        target,
        mtm,
    );
    let item = super::menu::submenu_item(MENU_TITLE, Some(MENU_ICON), &sub, mtm);
    menu.addItem(&item);
    state.engine_packages_item = Some(item);
    state.engine_choice_tokens = tokens;
}

/// Updates the `Engine Packages ▸` submenu in place without closing an open menu.
pub(crate) fn sync(state: &mut super::State) {
    if state.engine_packages.capabilities.is_empty() {
        return;
    }
    let Some(item) = state.engine_packages_item.clone() else {
        return;
    };
    let target = state.target();
    state.engine_choice_gen = state.engine_choice_gen.wrapping_add(1).max(1);
    let gen = state.engine_choice_gen;
    let (fresh, tokens) = build_submenu(
        &state.engine_packages,
        gen,
        &mut state.next_engine_choice_tag,
        Some(&*target),
        state.mtm,
    );
    super::menu::refill(&item, &fresh);
    state.engine_choice_tokens = tokens;
}

/// A deterministic fake content pin for fixtures and tests (`sha256:` + 64 hex digits from `seed`); never a real hash.
#[cfg(any(test, feature = "lab"))]
pub(crate) fn fixture_pin(seed: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut out = String::from("sha256:");
    for round in 0u8..4 {
        for b in seed.bytes().chain([round]) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        out.push_str(&format!("{h:016x}"));
    }
    out
}

#[cfg(any(test, feature = "lab"))]
fn fixture_option(id: &str, title: &str, needs_approval: bool) -> EngineChoiceOption {
    EngineChoiceOption {
        id: id.into(),
        title: title.into(),
        needs_approval,
        pin: (id != "legacy").then(|| fixture_pin(id)),
    }
}

/// VM-only mock fixture for `heimdall-ui-demo --menu-sections-live` when `MENU_LIVE_STATUS=guest`, the guest's
/// `~/status-menu-fixture` and `HEIMDALL_MENU_ENGINES_FIXTURE=1` are all present (never in default menu regressions).
/// Every state the picker draws: an approved built-in profile, unapproved custom executables, a switching
/// capability, a fallback with its safe error, and a capability whose current option is a profile.
#[cfg(feature = "lab")]
pub(crate) fn vm_demo_fixture() -> EnginePackagesState {
    let legacy = || fixture_option("legacy", "Current setting", false);
    let row = |capability: &str, title: &str, current: &str, state: &str, error: Option<&str>, options: Vec<EngineChoiceOption>| EngineCapabilityRow {
        capability: capability.into(),
        title: title.into(),
        current: current.into(),
        state: state.into(),
        error: error.map(str::to_owned),
        options,
    };
    EnginePackagesState {
        voices: vec![],
        capabilities: vec![
            row("decider", "Decider", "legacy", "ready", None, vec![
                legacy(),
                fixture_option("pkg:profile.decider.v9", "Decider V9 Profile", false),
                fixture_option("pkg:example.echo", "Example Echo", true),
            ]),
            row("speech", "Speech", "pkg:profile.speech.phonon", "ready", None, vec![
                legacy(),
                fixture_option("pkg:profile.speech.phonon", "Phonon Profile", false),
                fixture_option("pkg:example.speech", "Example Speech", true),
            ]),
            row("transcription", "Transcription", "legacy", "switching", None, vec![
                legacy(),
                fixture_option("pkg:demo.whisper", "Whisper Local", false),
            ]),
            row("gaze", "Gaze", "legacy", "fallback", Some("Engine unavailable; using current setting"), vec![
                legacy(),
                fixture_option("pkg:demo.gaze", "Custom Gaze", false),
            ]),
            row("gesture", "Gesture", "legacy", "ready", None, vec![
                legacy(),
                fixture_option("pkg:demo.gesture", "Hand Tracker", true),
            ]),
        ],
        has_custom: true,
        docs_available: true,
    }
}

/// What the live picker submenu must show for `state`, checked against the drawn menu (VM probe and
/// `heimdall-ui-demo --engine-packages`) and the pure resolution of every row's tag. Returns failure lines; empty is a pass.
#[cfg(feature = "lab")]
pub(crate) fn audit_picker(state: &EnginePackagesState, tokens: &HashMap<isize, ChoiceToken>, generation: u64, sub: &NSMenu) -> Vec<String> {
    let mut out = vec![];
    let items = sub.itemArray();
    for cap in &state.capabilities {
        let Some(item) = items.iter().find(|i| i.title().to_string() == cap.title) else {
            out.push(format!("{}: no capability row", cap.capability));
            continue;
        };
        let badge = item.badge().and_then(|b| b.stringValue()).map(|s| s.to_string()).unwrap_or_default();
        if badge != capability_value(cap) {
            out.push(format!("{}: badge {badge:?}, expected {:?}", cap.capability, capability_value(cap)));
        }
        let Some(cap_sub) = item.submenu() else {
            out.push(format!("{}: no choice submenu", cap.capability));
            continue;
        };
        for opt in &cap.options {
            let Some(row) = cap_sub.itemArray().iter().find(|i| i.title().to_string() == opt.title) else {
                out.push(format!("{}: no row for {}", cap.capability, opt.id));
                continue;
            };
            let on = row.state() == NSControlStateValueOn;
            if on != (opt.id == cap.current) {
                out.push(format!("{}: {} check {on}", cap.capability, opt.id));
            }
            if row.isEnabled() == (cap.state == "switching") {
                out.push(format!("{}: {} enabled {} while {}", cap.capability, opt.id, row.isEnabled(), cap.state));
            }
            let approve_badge = row.badge().and_then(|b| b.stringValue()).is_some_and(|b| b.to_string().starts_with("Approve"));
            if approve_badge != opt.needs_approval {
                out.push(format!("{}: {} approve badge {approve_badge}", cap.capability, opt.id));
            }
            let click = resolve_token_click(state, tokens, generation, row.tag());
            let expected = if cap.state == "switching" || (opt.id == cap.current && cap.state != "fallback" && cap.error.is_none()) {
                "ignore"
            } else if opt.needs_approval {
                "approve"
            } else {
                "switch"
            };
            let got = match &click {
                ChoiceClick::Ignore => "ignore",
                ChoiceClick::Switch(_) => "switch",
                ChoiceClick::Approve(p) if Some(p.pin.as_str()) == opt.pin.as_deref() && p.message.contains(&short_pin(&p.pin)) => "approve",
                ChoiceClick::Approve(_) => "approve-unbound",
            };
            if got != expected {
                out.push(format!("{}: {} click {got}, expected {expected}", cap.capability, opt.id));
            }
        }
    }
    let docs = items.iter().find(|i| i.title().to_string() == DOCS_TITLE).and_then(|i| i.submenu());
    match (state.docs_available, docs) {
        (true, Some(d)) => {
            let n = d.itemArray().iter().filter(|i| !i.isSeparatorItem()).count();
            if n != DOC_ENTRIES.len() { out.push(format!("docs: {n} entries, expected {}", DOC_ENTRIES.len())) }
        }
        (true, None) => out.push("docs: no Author Docs submenu".into()),
        (false, Some(_)) => out.push("docs: Author Docs shown while unavailable".into()),
        (false, None) => {}
    }
    out
}

/// `heimdall-ui-demo --engine-packages <dir>` (lab, main thread, offscreen; no events, no alert shown): the fixture
/// picker built into a demo menu, every row audited; then a rescan that changes one custom package's files and one
/// profile's, applied in place: the same `Engine Packages` item is kept, rows drawn before it resolve to nothing, the
/// alert prepared before it can no longer approve, and the new row asks again for the new content. `picker.txt` in
/// `dir` lists what was checked.
#[cfg(feature = "lab")]
pub(crate) fn render(dir: &std::path::Path) -> Vec<String> {
    let Some(mtm) = MainThreadMarker::new() else { return vec!["--engine-packages runs on the main thread".into()] };
    std::fs::create_dir_all(dir).ok();
    let mut failures = vec![];
    let mut lines = vec![];
    let fixture = vm_demo_fixture();
    let mut state = super::offscreen::demo_menu(mtm, |s| s.engine_packages = fixture.clone());
    let Some(item) = state.engine_packages_item.clone() else { return vec!["no Engine Packages row in the menu".into()] };
    let Some(sub) = item.submenu() else { return vec!["Engine Packages has no submenu".into()] };
    let first = audit_picker(&state.engine_packages, &state.engine_choice_tokens, state.engine_choice_gen, &sub);
    lines.push(format!("fixture: {} capabilities, {} rows audited, {} failures", fixture.capabilities.len(), state.engine_choice_tokens.len(), first.len()));
    failures.extend(first.into_iter().map(|f| format!("fixture: {f}")));

    let echo_tag = |s: &super::State| s.engine_choice_tokens.iter().find(|(_, t)| t.option_id == "pkg:example.echo").map(|(k, _)| *k);
    let before_tag = echo_tag(&state);
    let before_gen = state.engine_choice_gen;
    let before_prompt = match before_tag.map(|t| resolve_token_click(&state.engine_packages, &state.engine_choice_tokens, before_gen, t)) {
        Some(ChoiceClick::Approve(p)) => Some(p),
        other => { failures.push(format!("echo before rescan: {other:?}, expected Approve")); None }
    };
    let before_tokens = state.engine_choice_tokens.clone();

    let mut changed = fixture.clone();
    for cap in &mut changed.capabilities {
        for opt in &mut cap.options {
            if opt.id == "pkg:example.echo" || opt.id == "pkg:profile.decider.v9" {
                opt.pin = Some(fixture_pin(&format!("{}@rescanned", opt.id)));
            }
        }
    }
    state.apply(crate::UiUpdate::EnginePackages(changed.clone()));
    let kept = state.engine_packages_item.as_ref().is_some_and(|i| Retained::as_ptr(i) == Retained::as_ptr(&item));
    lines.push(format!("rescan in place: same item {kept}, generation {before_gen} -> {}", state.engine_choice_gen));
    if !kept { failures.push("rescan: the Engine Packages item was replaced instead of refilled in place".into()) }
    if let Some(tag) = before_tag {
        let stale = resolve_token_click(&state.engine_packages, &before_tokens, before_gen, tag);
        let stale_now = resolve_token_click(&state.engine_packages, &state.engine_choice_tokens, state.engine_choice_gen, tag);
        lines.push(format!("row drawn before the rescan: {stale:?} / {stale_now:?}"));
        if stale != ChoiceClick::Ignore || stale_now != ChoiceClick::Ignore { failures.push("rescan: a row drawn before it still resolves".into()) }
    }
    if let Some(prompt) = &before_prompt {
        let live = approval_is_live(&state.engine_packages, prompt);
        let allow = confirm_approval(&state.engine_packages, prompt);
        lines.push(format!("alert prepared before the rescan: live {live}, Allow emits {allow:?}"));
        if live || allow.is_some() { failures.push("rescan: an alert for the old content can still approve".into()) }
    }
    match echo_tag(&state).map(|t| resolve_token_click(&state.engine_packages, &state.engine_choice_tokens, state.engine_choice_gen, t)) {
        Some(ChoiceClick::Approve(p)) if Some(&p.pin) != before_prompt.as_ref().map(|b| &b.pin) => lines.push(format!("new row asks again: fingerprint {}", short_pin(&p.pin))),
        other => failures.push(format!("rescan: the new echo row resolves to {other:?}, expected a fresh Approve")),
    }
    if let Some(sub) = state.engine_packages_item.as_ref().and_then(|i| i.submenu()) {
        let again = audit_picker(&state.engine_packages, &state.engine_choice_tokens, state.engine_choice_gen, &sub);
        failures.extend(again.into_iter().map(|f| format!("after rescan: {f}")));
    }
    for f in &failures { lines.push(format!("FAIL {f}")) }
    std::fs::write(dir.join("picker.txt"), lines.join("\n") + "\n").ok();
    for l in &lines { println!("{l}") }
    failures
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_state() -> EnginePackagesState {
        EnginePackagesState {
            voices: vec![],
            capabilities: vec![EngineCapabilityRow {
                capability: "decider".into(),
                title: "Decider".into(),
                current: "legacy".into(),
                state: "ready".into(),
                error: None,
                options: vec![
                    fixture_option("legacy", "Current setting", false),
                    fixture_option("pkg:profile.v9", "Decider V9 Profile", false),
                    fixture_option("pkg:example.echo", "Example Echo", true),
                ],
            }],
            has_custom: true,
            docs_available: true,
        }
    }

    fn tokens_for(state: &EnginePackagesState, generation: u64, next_tag: &mut isize) -> HashMap<isize, ChoiceToken> {
        let mut out = HashMap::new();
        for cap in &state.capabilities {
            for opt in &cap.options {
                *next_tag += 1;
                out.insert(
                    *next_tag,
                    ChoiceToken {
                        generation,
                        capability: cap.capability.clone(),
                        option_id: opt.id.clone(),
                        expected_needs_approval: opt.needs_approval,
                        pin: opt.pin.clone(),
                    },
                );
            }
        }
        out
    }

    #[test]
    fn unapproved_custom_executable_requires_explicit_local_approval_with_code_trust_text() {
        let state = sample_state();
        let mut next = 0;
        let tokens = tokens_for(&state, 1, &mut next);
        let pin = fixture_pin("pkg:example.echo");
        match resolve_token_click(&state, &tokens, 1, 3) {
            ChoiceClick::Approve(prompt) => {
                assert_eq!(prompt.capability, "decider");
                assert_eq!(prompt.option_id, "pkg:example.echo");
                assert_eq!(prompt.pin, pin);
                assert!(prompt.title.contains("Example Echo"));
                assert!(
                    prompt.message.contains("local executable")
                        && prompt.message.contains("verified files")
                        && prompt.message.contains(&short_pin(&pin)),
                    "prompt must explain code trust and name the content it approves: {}",
                    prompt.message
                );
                assert_eq!(short_pin(&pin).len(), 12);
                assert_eq!(
                    confirm_approval(&state, &prompt),
                    Some(UiAction::SelectEngine {
                        capability: "decider".into(),
                        option: "pkg:example.echo".into(),
                        local: true,
                        approve_custom: true,
                        pin: Some(pin),
                    })
                );
            }
            other => panic!("expected Approve prompt, got {other:?}"),
        }
    }

    #[test]
    fn approved_or_builtin_option_switches_without_new_trust_grant_and_current_is_noop() {
        let state = sample_state();
        let mut next = 0;
        let tokens = tokens_for(&state, 1, &mut next);
        assert_eq!(resolve_token_click(&state, &tokens, 1, 1), ChoiceClick::Ignore);
        assert_eq!(
            resolve_token_click(&state, &tokens, 1, 2),
            ChoiceClick::Switch(UiAction::SelectEngine {
                capability: "decider".into(),
                option: "pkg:profile.v9".into(),
                local: true,
                approve_custom: false,
                pin: Some(fixture_pin("pkg:profile.v9")),
            })
        );
    }

    #[test]
    fn stale_picker_tag_after_rescan_never_aliases_or_grants_code_trust() {
        let state_v1 = sample_state();
        let mut next = 0;
        let _tokens_v1 = tokens_for(&state_v1, 1, &mut next);
        // Tag 2 was `pkg:profile.v9` in gen 1. Now rescan reorders options so an unapproved
        // package sits at position 1 and gen increments to 2 with fresh monotonic tags (4, 5, 6).
        let mut state_v2 = sample_state();
        state_v2.capabilities[0].options.swap(1, 2);
        let tokens_v2 = tokens_for(&state_v2, 2, &mut next);

        // Clicking stale tag 2 from gen 1 MUST be ignored (never resolves to the new option at slot 1).
        assert_eq!(resolve_token_click(&state_v2, &tokens_v2, 2, 2), ChoiceClick::Ignore);
        // Even if a stale-generation token somehow remained in the map, generation check blocks it.
        let mut mixed = tokens_v2.clone();
        mixed.insert(
            2,
            ChoiceToken {
                generation: 1,
                capability: "decider".into(),
                option_id: "pkg:example.echo".into(),
                expected_needs_approval: false,
                pin: Some(fixture_pin("pkg:example.echo")),
            },
        );
        assert_eq!(resolve_token_click(&state_v2, &mixed, 2, 2), ChoiceClick::Ignore);

        // And if an item's live state flipped to `needs_approval = true` since token creation,
        // live re-check still forces the explicit approval prompt instead of switching.
        let mut flipped = state_v2.clone();
        flipped.capabilities[0].options[2].needs_approval = true; // pkg:profile.v9 now needs approval
        match resolve_token_click(&flipped, &tokens_v2, 2, 6) {
            ChoiceClick::Approve(p) => assert_eq!(p.option_id, "pkg:profile.v9"),
            other => panic!("expected Approve after approval flip, got {other:?}"),
        }
    }

    /// The package's files changed between drawing the row and the click, or between showing the alert and
    /// Allow: nothing is switched or approved for content Toby was not shown.
    #[test]
    fn changed_content_after_display_never_switches_or_approves() {
        let state = sample_state();
        let mut next = 0;
        let tokens = tokens_for(&state, 1, &mut next);
        let ChoiceClick::Approve(prompt) = resolve_token_click(&state, &tokens, 1, 3) else { panic!("expected Approve") };

        let mut changed = state.clone();
        changed.capabilities[0].options[2].pin = Some(fixture_pin("pkg:example.echo@2"));
        changed.capabilities[0].options[1].pin = Some(fixture_pin("pkg:profile.v9@2"));
        // A click on a row drawn before the rescan, in the same generation (no menu sync yet): ignored.
        assert_eq!(resolve_token_click(&changed, &tokens, 1, 3), ChoiceClick::Ignore);
        assert_eq!(resolve_token_click(&changed, &tokens, 1, 2), ChoiceClick::Ignore);
        // An open or queued alert for the old content: no longer live, and Allow emits nothing.
        assert!(approval_is_live(&state, &prompt));
        assert!(!approval_is_live(&changed, &prompt));
        assert_eq!(confirm_approval(&changed, &prompt), None);
        // The package removed, or its capability switching: also stale.
        let mut removed = state.clone();
        removed.capabilities[0].options.truncate(2);
        assert_eq!(confirm_approval(&removed, &prompt), None);
        let mut switching = state.clone();
        switching.capabilities[0].state = "switching".into();
        assert_eq!(confirm_approval(&switching, &prompt), None);
        // A custom row without a pin can never be approved.
        let mut unpinned = state.clone();
        unpinned.capabilities[0].options[2].pin = None;
        let tokens_u = tokens_for(&unpinned, 2, &mut next);
        let tag = *tokens_u.iter().find(|(_, t)| t.option_id == "pkg:example.echo").unwrap().0;
        assert_eq!(resolve_token_click(&unpinned, &tokens_u, 2, tag), ChoiceClick::Ignore);
    }

    #[test]
    fn switching_blocks_clicks_and_displays_switching_value() {
        let mut state = sample_state();
        state.capabilities[0].state = "switching".into();
        let mut next = 0;
        let tokens = tokens_for(&state, 1, &mut next);
        assert_eq!(resolve_token_click(&state, &tokens, 1, 2), ChoiceClick::Ignore);
        assert_eq!(capability_value(&state.capabilities[0]), "Switching\u{2026}");
    }

    #[test]
    fn fallback_allows_reselecting_current_legacy_and_displays_fallback_value() {
        let mut state = sample_state();
        state.capabilities[0].state = "fallback".into();
        state.capabilities[0].error = Some("Engine unavailable; using current setting".into());
        assert_eq!(capability_value(&state.capabilities[0]), "Fallback");
        let mut next = 0;
        let tokens = tokens_for(&state, 1, &mut next);
        assert_eq!(
            resolve_token_click(&state, &tokens, 1, 1),
            ChoiceClick::Switch(UiAction::SelectEngine {
                capability: "decider".into(),
                option: "legacy".into(),
                local: true,
                approve_custom: false,
                pin: None,
            })
        );
    }

    #[test]
    fn author_docs_cover_overview_protocol_and_all_five_capabilities() {
        assert_eq!(doc_action_for_tag(0), Some(UiAction::OpenEngineDoc(None)));
        assert_eq!(
            doc_action_for_tag(1),
            Some(UiAction::OpenEngineDoc(Some("protocol".into())))
        );
        let caps: Vec<String> = (2..DOC_ENTRIES.len() as isize)
            .map(|t| match doc_action_for_tag(t) {
                Some(UiAction::OpenEngineDoc(Some(c))) => c,
                other => panic!("unexpected doc action for tag {t}: {other:?}"),
            })
            .collect();
        assert_eq!(caps, ["decider", "speech", "transcription", "gaze", "gesture"]);
        assert_eq!(doc_action_for_tag(-1), None);
        assert_eq!(doc_action_for_tag(99), None);
    }
}
