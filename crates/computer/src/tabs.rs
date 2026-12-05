//! Ego Lite's open tabs through its AppleScript dictionary (Chromium's: `window`'s `tabs`, `active tab index`, a tab's
//! `id`, `title` and `URL`), for the decider's tab switch (bug note 2026-11-07T04-49-37). Titles and URLs only, never
//! page content. One `osascript` per read (three Apple Events for all tabs) and one per switch.
//!
//! - The window read is the user's main one: the largest visible, unminimized normal window (his full-screen window on the
//!   MSI), never an incognito one.
//! - Nothing launches the browser: both scripts return empty when Ego Lite is not running.
//! - A switch selects the tab by its id, never an index, and does not bring the app forward.
use anyhow::{bail, Context, Result};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Ego Lite's bundle id.
pub const BUNDLE: &str = "com.citrolabs.ego.lite";
/// A read or a switch that takes longer is abandoned (the browser is hung or asking for permission).
pub const TIMEOUT: Duration = Duration::from_secs(2);
/// Separators in the read's output: ASCII unit (between fields) and record (between tabs) separators, which no title
/// or URL contains.
const US: char = '\u{1f}';
const RS: char = '\u{1e}';

/// One window's tabs as the script prints them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawTabs {
    pub window_id: String,
    /// 1-based; 0 if the browser did not say.
    pub active: usize,
    /// (id, title, URL), in strip order.
    pub tabs: Vec<(String, String, String)>,
}

/// The read script: empty output when Ego Lite is not running or has no fitting window.
pub const READ_SCRIPT: &str = r#"
if application id "com.citrolabs.ego.lite" is not running then return ""
tell application id "com.citrolabs.ego.lite"
	set best to missing value
	set bestArea to -1
	repeat with w in windows
		try
			if (mode of w) is "normal" and (visible of w) and not (minimized of w) then
				set b to bounds of w
				set a to ((item 3 of b) - (item 1 of b)) * ((item 4 of b) - (item 2 of b))
				if a > bestArea then
					set bestArea to a
					set best to contents of w
				end if
			end if
		end try
	end repeat
	if best is missing value then return ""
	set US to character id 31
	set RS to character id 30
	set ids to id of tabs of best
	set titles to title of tabs of best
	set urls to URL of tabs of best
	set out to (id of best as text) & US & (active tab index of best as text)
	repeat with i from 1 to count of ids
		set out to out & RS & (item i of ids as text) & US & (item i of titles as text) & US & (item i of urls as text)
	end repeat
	return out
end tell
"#;

/// The switch script (`argv`: window id, tab id): prints the id of the tab active afterwards, or "" when the window or
/// tab is gone or Ego Lite is not running.
pub const SWITCH_SCRIPT: &str = r#"
on run argv
	set wid to item 1 of argv
	set tid to item 2 of argv
	if application id "com.citrolabs.ego.lite" is not running then return ""
	tell application id "com.citrolabs.ego.lite"
		repeat with w in windows
			if (id of w as text) is wid then
				set ids to id of tabs of w
				repeat with i from 1 to count of ids
					if (item i of ids as text) is tid then
						set active tab index of w to i
						return (id of active tab of w as text)
					end if
				end repeat
				return ""
			end if
		end repeat
		return ""
	end tell
end run
"#;

/// Parses the read script's output; None for empty output (not running, no window).
pub fn parse(out: &str) -> Result<Option<RawTabs>> {
    let out = out.trim_end_matches(['\n', '\r']);
    if out.trim().is_empty() {
        return Ok(None);
    }
    let mut records = out.split(RS);
    let head = records.next().unwrap_or_default();
    let (window_id, active) = head.split_once(US).context("tab read without a window header")?;
    let active = active.trim().parse::<usize>().unwrap_or(0);
    let mut tabs = Vec::new();
    for r in records {
        let mut f = r.splitn(3, US);
        let (Some(id), Some(title), Some(url)) = (f.next(), f.next(), f.next()) else { bail!("malformed tab record") };
        let missing = |s: &str| if s == "missing value" { String::new() } else { s.to_owned() };
        tabs.push((id.to_owned(), missing(title), missing(url)));
    }
    Ok(Some(RawTabs { window_id: window_id.to_owned(), active, tabs }))
}

/// `osascript -e script args…` with `TIMEOUT`; its stdout (read on a thread, so a long tab list never fills the pipe).
fn osascript(script: &str, args: &[&str]) -> Result<String> {
    use std::io::Read;
    let mut child = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("start osascript")?;
    let (mut out, mut err) = (child.stdout.take().context("osascript stdout")?, child.stderr.take().context("osascript stderr")?);
    let out = std::thread::spawn(move || { let mut s = Vec::new(); let _ = out.read_to_end(&mut s); s });
    let err = std::thread::spawn(move || { let mut s = Vec::new(); let _ = err.read_to_end(&mut s); s });
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() > TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Ego Lite did not answer within {} s", TIMEOUT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    if !status.success() {
        bail!("Ego Lite's tabs: {}", String::from_utf8_lossy(&err).trim());
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// The main window's tabs; None when Ego Lite is not running or has no window.
pub fn read() -> Result<Option<RawTabs>> {
    parse(&osascript(READ_SCRIPT, &[])?)
}

/// Selects tab `tab_id` in window `window_id`; the id of the tab active afterwards ("" if it is gone).
pub fn activate(window_id: &str, tab_id: &str) -> Result<String> {
    Ok(osascript(SWITCH_SCRIPT, &[window_id, tab_id])?.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_read_output_parses_to_window_active_and_tabs() {
        let out = format!("1234{US}2{RS}11{US}Office hardware - Google Maps{US}https://www.google.com/maps/@52{RS}12{US}Tab with {US}? no{US}x{RS}13{US}missing value{US}missing value\n");
        let t = parse(&out).unwrap().unwrap();
        assert_eq!((t.window_id.as_str(), t.active), ("1234", 2));
        assert_eq!(t.tabs[0], ("11".into(), "Office hardware - Google Maps".into(), "https://www.google.com/maps/@52".into()));
        assert_eq!(t.tabs[1].0, "12");
        assert_eq!(t.tabs[2], ("13".into(), String::new(), String::new()));
        assert_eq!(parse("").unwrap(), None);
        assert_eq!(parse("\n").unwrap(), None);
        assert!(parse("no header").is_err());
        assert!(parse(&format!("1{US}1{RS}only-id")).is_err());
        // A window with no tabs.
        assert_eq!(parse(&format!("9{US}0")).unwrap().unwrap().tabs.len(), 0);
    }

    /// Neither script launches the browser, reads page content or brings it forward.
    #[test]
    fn the_scripts_never_launch_read_pages_or_activate() {
        for s in [READ_SCRIPT, SWITCH_SCRIPT] {
            assert!(s.contains(&format!("if application id \"{BUNDLE}\" is not running then return \"\"")));
            let before_tell = &s[..s.find("tell application").unwrap()];
            assert!(before_tell.contains("is not running"), "the check comes before any tell");
            for banned in ["execute", "javascript", "source", "activate", "text of"] {
                assert!(!s.to_lowercase().contains(banned), "{banned}");
            }
        }
        assert!(READ_SCRIPT.contains("(mode of w) is \"normal\""), "no incognito window");
    }
}
