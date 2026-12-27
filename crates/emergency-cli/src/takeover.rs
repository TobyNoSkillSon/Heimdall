//! ---- t3native ---- Heimdall T3 as an update of the installed Heimdall (Toby, 21 Nov 17:14: "I want everything to be
//! copied over. I just want to treat it as an update, I don't want anything to change.").
//!
//! The switchover (`scripts/switchover_to_t3.sh`) writes `<data>/switchover.json` into Heimdall T3's folder after it has
//! copied the installed Heimdall's data. While that marker says so, Heimdall T3 keeps the installed Heimdall's names
//! toward the outside instead of its own:
//! - its MCP server is `heimdall` in every harness (tools `mcp__heimdall__*`), so the relay thread it continues keeps the
//!   tool names its whole conversation used; its own `heimdall_t3` entry is taken out, so no session sees two servers;
//! - the installed Heimdall's relay titles ("Heimdall relay", "Heimdall emergency cover") are its own: it continues
//!   that thread and names a new relay thread as the installed Heimdall did;
//! - T3 Code may be connected as in the personal edition, which never asked (the copied Setup is finished, so Setup's
//!   Connect step never runs).
//!
//! Without the marker (a side-by-side install, the lab) nothing changes: `heimdall_t3`, "Heimdall T3 relay". Outside
//! Heimdall T3 the marker is never read. Rollback: the installed Heimdall's own start writes its `heimdall` entry back;
//! the switchover's `--rollback` also restores the entries it kept (`<data>/harness-backups/mcp-before-t3.json`).
use std::cell::Cell;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// The marker's file name in Heimdall T3's data folder.
pub const MARKER: &str = "switchover.json";
/// The installed Heimdall's MCP server name, which the marker asks for.
pub const INSTALLED_NAME: &str = "heimdall";

/// What the marker says (unknown keys ignored; a marker that does not read is no marker).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marker {
    /// The MCP server name Heimdall T3 uses in the harnesses (`heimdall` after a switchover).
    pub mcp_server: Option<String>,
    /// The installed Heimdall's relay thread at the switch (`emergency/state.json`), continued by Heimdall T3.
    pub relay_thread: Option<String>,
}
impl Marker {
    /// Whether this marker makes Heimdall T3 stand in for the installed Heimdall.
    pub fn as_installed(&self) -> bool {
        self.mcp_server.as_deref() == Some(INSTALLED_NAME)
    }
}

/// Reads `<data>/switchover.json`: `None` when absent or unreadable.
pub fn read(data: &Path) -> Option<Marker> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(data.join(MARKER)).ok()?).ok()?;
    let s = |k: &str| v[k].as_str().map(str::to_owned).filter(|t| !t.is_empty());
    Some(Marker { mcp_server: s("mcp_server"), relay_thread: s("relay_thread") })
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
thread_local! {
    static SCOPED: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Called once at start by the app and by this CLI with their data folder: Heimdall T3 with a marker that asks for it
/// stands in for the installed Heimdall for the process's life. Returns whether it does. Other editions: never.
pub fn adopt(data: &Path) -> bool {
    let on = cfg!(feature = "t3-coexist") && read(data).is_some_and(|m| m.as_installed());
    ACTIVE.store(on, Ordering::Release);
    on
}

/// Whether this process stands in for the installed Heimdall (see the module notes).
pub fn active() -> bool {
    SCOPED.with(|s| s.get()).unwrap_or_else(|| ACTIVE.load(Ordering::Acquire))
}

/// Runs `f` with `on` as this thread's answer to [`active`] (tests: no process-wide switch flipped under other tests).
pub fn scoped<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let previous = self.0;
            SCOPED.with(|s| s.set(previous));
        }
    }
    let _restore = Restore(SCOPED.with(|s| s.replace(Some(on))));
    f()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_marker_reads_its_two_keys_and_nothing_else_counts() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(read(d.path()), None);
        std::fs::write(d.path().join(MARKER), "not json").unwrap();
        assert_eq!(read(d.path()), None);
        std::fs::write(d.path().join(MARKER), r#"{"version":1,"mcp_server":"heimdall","relay_thread":"thread-1","from":"/x"}"#).unwrap();
        let m = read(d.path()).unwrap();
        assert_eq!((m.mcp_server.as_deref(), m.relay_thread.as_deref(), m.as_installed()), (Some("heimdall"), Some("thread-1"), true));
        std::fs::write(d.path().join(MARKER), r#"{"mcp_server":"heimdall_t3","relay_thread":""}"#).unwrap();
        let m = read(d.path()).unwrap();
        assert_eq!((m.relay_thread.clone(), m.as_installed()), (None, false));
    }

    #[test]
    fn a_scoped_answer_is_this_threads_only_and_restored() {
        let outer = active();
        scoped(true, || {
            assert!(active());
            std::thread::spawn(move || assert_eq!(active(), outer)).join().unwrap();
            scoped(false, || assert!(!active()));
            assert!(active());
        });
        assert_eq!(active(), outer);
    }
}
