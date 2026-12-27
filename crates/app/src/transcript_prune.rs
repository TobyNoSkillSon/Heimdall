//! ---- night1201 system ---- The daily prune of archived transcripts (bug note 2026-11-30T13-19-30;
//! `heimdall_emergency::prune`). Off until Toby's click on a card's "daily" prune option turns it on
//! (`prune::schedule_on`); then, once a day between 05:00 and 09:00 local time, after the archive's own daily update,
//! on mains power only, it removes the Claude Code and Antigravity transcripts whose Vault-archive copy is byte-exact
//! at that moment, and logs each one with its size (`<data>/logs/transcript-prune.log`). It stops if the Mac goes on
//! battery and after two hours; the next morning carries on.
use heimdall_emergency::prune;
use std::{path::Path, time::Duration};

/// How often the switch and the clock are looked at.
const TICK: Duration = Duration::from_secs(15 * 60);
/// The longest one run may take.
const LONGEST: Duration = Duration::from_secs(2 * 3600);
/// Files between two looks at the power source.
const POWER_EVERY: usize = 200;

/// Starts the watcher (one thread, asleep between ticks). Nothing runs while the switch is off.
pub fn start(data: &Path) {
    let data = data.to_path_buf();
    let spawned = std::thread::Builder::new().name("transcript-prune".into()).spawn(move || loop {
        std::thread::sleep(TICK);
        tick(&data, &prune::on_ac, local_hour(), now_ms());
    });
    if let Err(e) = spawned { eprintln!("transcript prune: the daily watcher did not start: {e}"); }
}

/// One look: runs the prune when it is due (`prune::due`). Returns the run's summary when it ran.
fn tick(data: &Path, on_ac: &dyn Fn() -> bool, hour: u32, now: u64) -> Option<String> {
    let on = prune::schedule_on(data);
    // The power source is asked only when everything else says it is time.
    if !prune::due(on, true, hour, now, prune::last_run_ms(data)) || !on_ac() { return None; }
    let user = std::env::var_os("HOME").map(std::path::PathBuf::from)?;
    let verifier = prune::ArchiveCommand { program: heimdall_home::home_dir().join(prune::VERIFIER) };
    let seen = std::cell::Cell::new(0usize);
    let stop = || { seen.set(seen.get() + 1); seen.get() % POWER_EVERY == 0 && !on_ac() };
    let report = prune::run(&prune::Options {
        user: &user, data, verifier: &verifier, check: false, min_age: prune::MIN_AGE,
        deadline: Some(std::time::Instant::now() + LONGEST), stop: &stop, why: "daily",
    });
    let line = report.summary(false);
    eprintln!("transcript prune (daily): {line}");
    Some(line)
}

fn local_hour() -> u32 {
    use chrono::Timelike;
    chrono::Local::now().hour()
}
fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bug note 2026-11-30T13-19-30: the daily prune is wired but off by default. A fresh data folder never runs it, at
    /// any hour, on any power; nothing is logged or written.
    #[test]
    fn the_daily_prune_is_off_by_default() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let asked = std::cell::Cell::new(false);
        let ac = || { asked.set(true); true };
        for hour in 0..24 {
            assert_eq!(tick(data, &ac, hour, now_ms()), None, "{hour}:00");
        }
        assert!(!asked.get(), "off: not even the power source is asked");
        assert!(std::fs::read_dir(data).unwrap().next().is_none(), "nothing written");
        // On (as Toby's click leaves it), but on battery or outside the morning: still nothing.
        prune::set_schedule(data, true, "test").unwrap();
        assert_eq!(tick(data, &|| false, 6, now_ms()), None, "on battery");
        assert_eq!(tick(data, &ac, 13, now_ms()), None, "the afternoon");
        assert!(!data.join(prune::RUNS).exists());
    }

    /// Bug notes 2026-11-30T15-01-46 and 13-19-30: the card draws what the click grants, the launch agent's label and
    /// plist, and the prune with when it runs.
    #[test]
    fn the_card_draws_the_launch_agent_and_the_prune() {
        use ui::agent_notice::GrantItem;
        let home = std::env::var("HOME").unwrap();
        let g = agent::actions::AskGrant {
            launch_agent: Some(agent::actions::AskLaunchAgent { label: "local.eu4rust.ghidra-mcp".into(), plist: format!("{home}/Library/LaunchAgents/local.eu4rust.ghidra-mcp.plist"), thread: None }),
            prune_transcripts: Some("daily".into()),
            ..Default::default()
        };
        assert_eq!(crate::mcp_actions::grant_items(Some(&g)), vec![
            GrantItem::LaunchAgent { label: "local.eu4rust.ghidra-mcp".into(), plist: "~/Library/LaunchAgents/local.eu4rust.ghidra-mcp.plist".into() },
            GrantItem::Prune(crate::mcp_actions::prune_lines(true)),
        ]);
        assert_eq!(crate::mcp_actions::prune_lines(false).len(), 1);
    }
}
