//! Settings `islands_display` (bug note 2026-11-07T02-02-35, Toby: "sometimes I like them followed, sometimes I like
//! to lock them"). Follow Cursor, the default and the behaviour he loves, puts the notch island and the floating
//! islands on the display with the pointer. Locked, they stay on one display, named as macOS names it ("MSI MAG
//! 271QPX"). A locked display that is not connected falls back to following, and the lock is kept for when it is
//! back. The Floating Islands helper reads the same name from its `display.json` (`islands::model::DisplayLock`) and
//! matches it the same way.

use std::sync::Mutex;

/// The word that means "follow the pointer" in the settings tool and the menu.
pub const FOLLOW: &str = "follow";

/// The menu's row for following.
pub const FOLLOW_TITLE: &str = "Follow Cursor";

/// Lower case, letters and digits only: "MSI MAG 271QPX" and "msi mag 271qpx" are one name.
pub fn fold(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Whether a value means Follow Cursor rather than a display ("follow", "follow cursor", "cursor", "pointer", "none",
/// "unlock", or nothing).
pub fn is_follow(v: &str) -> bool {
    matches!(fold(v).as_str(), "" | "follow" | "followcursor" | "followpointer" | "followme" | "cursor" | "pointer" | "none" | "unlock" | "unlocked" | "off")
}

/// macOS's own " (n)" after a name two connected displays share ("DELL U2723QE (2)"): the name without it.
pub fn base(name: &str) -> &str {
    suffix(name).map_or(name, |(b, _)| b)
}

/// A name's trailing " (n)" as (the name before it, n).
fn suffix(name: &str) -> Option<(&str, u32)> {
    let open = name.strip_suffix(')')?.rfind(" (")?;
    let n = name[open + 2..name.len() - 1].parse().ok()?;
    Some((&name[..open], n))
}

/// The names the menu lists, the islands match and the setting saves, for the connected displays in macOS's order:
/// each display's macOS name, and two or more panels of one name ("DELL U2723QE" twice) numbered "DELL U2723QE (1)",
/// "(2)" in the order of `key`, which stays with the panel (vendor, model and serial number; the display id last).
/// macOS numbers twins by the order they connected, so a lock on its "(2)" moved to the other panel after an unplug
/// or a restart; numbered by the panel's own key, the same panel keeps its number whichever is plugged first or sits
/// left. A name no other display shares is left as macOS gives it (the built-in display's among them).
pub fn names<K: Ord>(displays: &[(String, K)]) -> Vec<String> {
    let bases: Vec<&str> = displays.iter().map(|(n, _)| base(n).trim()).collect();
    (0..displays.len())
        .map(|i| {
            let twins: Vec<usize> = (0..displays.len()).filter(|j| fold(bases[*j]) == fold(bases[i])).collect();
            if twins.len() < 2 {
                return displays[i].0.clone();
            }
            let rank = twins.iter().filter(|j| displays[**j].1 < displays[i].1 || (displays[**j].1 == displays[i].1 && **j < i)).count();
            format!("{} ({})", bases[i], rank + 1)
        })
        .collect()
}

/// The display a name picks among `names` (`names`' names of the connected displays): the same name first (case and
/// punctuation aside); else, among twins, the first of the name ("DELL U2723QE" picks "DELL U2723QE (1)"); else the
/// one display whose name contains it ("MSI" finds "MSI MAG 271QPX"). Several or none: `None`.
pub fn find(names: &[&str], wanted: &str) -> Option<usize> {
    let want = fold(wanted);
    if want.is_empty() {
        return None;
    }
    if let Some(i) = names.iter().position(|n| fold(n) == want) {
        return Some(i);
    }
    let twins = (0..names.len()).filter(|i| suffix(names[*i]).is_some() && fold(base(names[*i])) == want);
    if let Some(i) = twins.min_by_key(|i| suffix(names[*i]).map_or(u32::MAX, |(_, n)| n)) {
        return Some(i);
    }
    let partial: Vec<usize> = (0..names.len()).filter(|i| fold(names[*i]).contains(&want)).collect();
    match partial.as_slice() {
        [one] => Some(*one),
        _ => None,
    }
}

/// The connected displays' names as `names` gives them, read live, in `NSScreen::screens` order (so an index is a
/// screen's index there). Main thread; a few CoreGraphics reads per display, no window server round trip.
#[cfg(target_os = "macos")]
pub fn screen_names(mtm: objc2_foundation::MainThreadMarker) -> Vec<String> {
    let screens = objc2_app_kit::NSScreen::screens(mtm);
    let displays: Vec<(String, (u32, u32, u32, u32))> = screens.iter().map(|s| (s.localizedName().to_string(), panel_key(s.CGDirectDisplayID()))).collect();
    names(&displays)
}

/// What stays with a panel across unplugs and restarts: its vendor, model and serial number (zero where the panel
/// reports none), then the display id, which keeps twins without serials apart while they stay connected.
#[cfg(target_os = "macos")]
pub fn panel_key(id: u32) -> (u32, u32, u32, u32) {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGDisplayVendorNumber(display: u32) -> u32;
        fn CGDisplayModelNumber(display: u32) -> u32;
        fn CGDisplaySerialNumber(display: u32) -> u32;
    }
    // SAFETY: plain reads of a display id; an unknown id gives zeros.
    unsafe { (CGDisplayVendorNumber(id), CGDisplayModelNumber(id), CGDisplaySerialNumber(id), id) }
}

static CONNECTED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The connected displays' names (`names`), as the UI last read them (at launch and at each display
/// change); empty before the UI runs (tests, replays).
pub fn connected() -> Vec<String> {
    CONNECTED.lock().map(|c| c.clone()).unwrap_or_default()
}

pub fn set_connected(names: Vec<String>) {
    if let Ok(mut c) = CONNECTED.lock() {
        *c = names;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_display_is_found_by_its_name_or_a_part_of_it() {
        let names = ["Built-in Retina Display", "MSI MAG 271QPX"];
        assert_eq!(find(&names, "MSI MAG 271QPX"), Some(1));
        assert_eq!(find(&names, "msi mag 271qpx"), Some(1), "case aside");
        assert_eq!(find(&names, "MSI"), Some(1), "a part names the one display that has it");
        assert_eq!(find(&names, "built-in"), Some(0));
        assert_eq!(find(&names, "LG UltraFine"), None, "not connected: the islands follow the pointer");
        assert_eq!(find(&names, ""), None);
        assert_eq!(find(&["DELL U2723QE", "DELL P2422H"], "dell"), None, "two match: neither");
        assert_eq!(find(&["DELL U2723QE", "DELL P2422H"], "dell p2422h"), Some(1));
    }

    #[test]
    fn follow_has_its_words() {
        for v in ["follow", "Follow Cursor", "cursor", "", "none", "unlock"] {
            assert!(is_follow(v), "{v}");
        }
        assert!(!is_follow("MSI"));
    }

    /// Bug 2026-12-14T17-41-33 (Islands Display by name): twin panels are told apart by the panel, not by the order
    /// macOS connected them or lists them, so a lock on one stays with it across an unplug, a reconnect or a swap.
    #[test]
    fn twin_panels_keep_their_number_by_identity() {
        let a = |name: &str, serial: u32, id: u32| (name.to_string(), (16, 4, serial, id));
        // macOS's own numbering (by connection) is dropped; the serial number orders them.
        let first = names(&[a("Built-in Retina Display", 0, 1), a("DELL U2723QE (1)", 900, 7), a("DELL U2723QE (2)", 100, 8)]);
        assert_eq!(first, ["Built-in Retina Display", "DELL U2723QE (2)", "DELL U2723QE (1)"]);
        // Unplugged and reconnected the other way round, with new display ids: each panel keeps its number.
        let again = names(&[a("DELL U2723QE (1)", 100, 12), a("DELL U2723QE (2)", 900, 11), a("Built-in Retina Display", 0, 1)]);
        assert_eq!(again, ["DELL U2723QE (1)", "DELL U2723QE (2)", "Built-in Retina Display"]);
        // Locked to "(1)", the panel with serial 100: before and after, the name picks that panel.
        let serial_first = [0, 900, 100];
        let serial_again = [100, 900, 0];
        let picked = |list: &[String]| find(&list.iter().map(String::as_str).collect::<Vec<_>>(), "DELL U2723QE (1)");
        assert_eq!(picked(&first).map(|i| serial_first[i]), Some(100));
        assert_eq!(picked(&again).map(|i| serial_again[i]), Some(100), "the same panel, by its serial number");
        // Twins without serial numbers: told apart by display id while connected.
        assert_eq!(names(&[a("LG", 0, 5), a("LG", 0, 3)]), ["LG (2)", "LG (1)"]);
        // One left: macOS's plain name; a name with brackets of its own stays whole.
        assert_eq!(names(&[a("DELL U2723QE", 100, 12)]), ["DELL U2723QE"]);
        assert_eq!(names(&[a("Sidecar (iPad)", 0, 2)]), ["Sidecar (iPad)"]);
    }

    #[test]
    fn a_name_finds_twins_by_number_and_the_first_by_the_bare_name() {
        let names = ["Built-in Retina Display", "DELL U2723QE (1)", "DELL U2723QE (2)"];
        assert_eq!(find(&names, "DELL U2723QE (2)"), Some(2));
        assert_eq!(find(&names, "dell u2723qe (1)"), Some(1));
        assert_eq!(find(&names, "DELL U2723QE"), Some(1), "the bare name: the first twin");
        assert_eq!(find(&names, "built-in"), Some(0), "the built-in display still found by a part of its name");
        assert_eq!(find(&names, "DELL U2723QE (3)"), None, "a third twin not connected: follow");
        assert_eq!(base("DELL U2723QE (2)"), "DELL U2723QE");
        assert_eq!(base("Sidecar (iPad)"), "Sidecar (iPad)");
    }

}
