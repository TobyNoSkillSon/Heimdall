//! Move to Applications (public edition; Morgan item 9, 3 Dec): the one native alert a copy run from outside
//! Applications shows at launch, before the menu-bar item exists (crates/app/src/relocate.rs decides when and moves).
//! Move to Applications is the default button (Return); Not now is Escape.

/// What the user chose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveChoice {
    Move,
    NotNow,
}

/// The buttons, default first.
pub const BUTTONS: [&str; 2] = ["Move to Applications", "Not now"];

/// The offer's title and message. `from` is where the copy runs (`~/Downloads`, a build's `dist/public`).
pub fn words(app_name: &str, from: &str) -> (String, String) {
    (
        format!("Move {app_name} to Applications?"),
        format!("{app_name} is running from {from}. It can keep your keys in the Keychain only from Applications. It copies itself there and opens the copy; this one stays where it is."),
    )
}

/// Said once on the island after Not now.
pub fn not_now_notice(app_name: &str) -> String {
    format!("Keys can\u{2019}t be saved until {app_name} runs from Applications")
}

/// The failure alert's title and message.
pub fn failed_words(app_name: &str, error: &str) -> (String, String) {
    (
        format!("Move to Applications failed: {error}"),
        format!("{app_name} keeps running from here. Keys can\u{2019}t be saved until it runs from Applications."),
    )
}

/// Shows the offer and waits for a button. Main thread only, before `ui::run`; off the main thread it answers Not now.
#[cfg(target_os = "macos")]
pub fn ask(app_name: &str, from: &str) -> MoveChoice {
    let (title, message) = words(app_name, from);
    match alert(&title, &message, &BUTTONS) {
        Some(0) => MoveChoice::Move,
        _ => MoveChoice::NotNow,
    }
}
#[cfg(not(target_os = "macos"))]
pub fn ask(_app_name: &str, _from: &str) -> MoveChoice {
    MoveChoice::NotNow
}

/// "Move to Applications failed: …" with OK. Main thread only, before `ui::run`.
#[cfg(target_os = "macos")]
pub fn failed(app_name: &str, error: &str) {
    let (title, message) = failed_words(app_name, error);
    let _ = alert(&title, &message, &["OK"]);
}
#[cfg(not(target_os = "macos"))]
pub fn failed(_app_name: &str, _error: &str) {}

/// One modal NSAlert in front of every app: the index of the button pressed. The app is a menu-bar app
/// (`LSUIElement`) and `ui::run` has not started, so it is a regular app while the alert shows, then an accessory
/// again (as Setup does, `enter_app_mode`).
#[cfg(target_os = "macos")]
fn alert(title: &str, message: &str, buttons: &[&str]) -> Option<usize> {
    use crate::mac::util::ns;
    use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSApplication, NSApplicationActivationPolicy};
    let mtm = objc2_foundation::MainThreadMarker::new()?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&ns(title));
    alert.setInformativeText(&ns(message));
    for (i, label) in buttons.iter().enumerate() {
        let button = alert.addButtonWithTitle(&ns(label));
        if i == 1 {
            button.setKeyEquivalent(&ns("\u{1b}"));
        }
    }
    let response = alert.runModal();
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    usize::try_from(response - NSAlertFirstButtonReturn).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_offer_names_the_folder_the_keychain_and_moves_by_default() {
        let (title, message) = words("Heimdall Alpha", "~/Downloads");
        assert_eq!(title, "Move Heimdall Alpha to Applications?");
        assert!(message.contains("~/Downloads") && message.contains("Keychain") && message.contains("stays where it is"), "{message}");
        assert_eq!(BUTTONS[0], "Move to Applications", "the default button moves");
        assert_eq!(BUTTONS[1], "Not now");
        assert!(not_now_notice("Heimdall Alpha").contains("runs from Applications"));
        assert!(failed_words("Heimdall Alpha", "disk full").0.starts_with("Move to Applications failed: disk full"));
    }
}
