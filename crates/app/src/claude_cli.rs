//! The `claude` CLI as Heimdall runs it outside T3: personas' turns and account checks (persona/runner.rs) and the
//! relay-only agent's account sign-in (account_watch.rs). Moved out of persona/runner.rs in the merge of 2 Dec so the
//! public relay-only build, which has no personas, has it too.
use std::path::{Path, PathBuf};

/// The `claude` CLI: on the PATH a GUI app gets it is often missing, so the usual install places first.
pub fn claude_path() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    [home.join(".local/bin/claude"), home.join(".claude/local/claude"), PathBuf::from("/opt/homebrew/bin/claude"), PathBuf::from("/usr/local/bin/claude")]
        .into_iter().find(|p| p.is_file()).unwrap_or_else(|| PathBuf::from("claude"))
}

/// The account check's account: `CLAUDE_CONFIG_DIR` set to `dir`, or removed for the default account; and no Claude
/// Code session markers an agent's shell may have left in Heimdall's environment (`account_watch` too).
pub fn account_env(cmd: &mut std::process::Command, dir: Option<&Path>) {
    for key in crate::home_change::agent_session_keys(std::env::vars_os().filter_map(|(k, _)| k.into_string().ok())) {
        cmd.env_remove(key);
    }
    cmd.env_remove("CLAUDE_CONFIG_DIR");
    if let Some(d) = dir { cmd.env("CLAUDE_CONFIG_DIR", d); }
}
