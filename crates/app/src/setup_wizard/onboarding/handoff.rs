//! Only fixed commands, never a provider name, model ID, URL or credential from a form.
//! Claude installation stays unavailable pending publisher clearance.
pub(super) fn script(id: &str) -> Option<&'static str> {
    match id {
        "codex" => Some(
            r#"if ! command -v codex >/dev/null; then
  if command -v brew >/dev/null; then brew install --cask codex
  elif command -v npm >/dev/null; then npm install -g @openai/codex
  else /usr/bin/open https://developers.openai.com/codex/cli/; exit 1
  fi
fi
exec codex login"#,
        ),
        "claude" => Some(
            r#"command -v claude >/dev/null || { echo 'Add Claude Code in T3 Code first.'; exit 1; }
exec claude auth login"#,
        ),
        "antigravity" => Some(
            r#"command -v agy >/dev/null || { echo 'Add Antigravity in T3 Code first.'; exit 1; }
exec agy"#,
        ),
        _ => None,
    }
}

pub(super) fn open(script: &str) -> std::io::Result<()> {
    use std::{fs, io::Write, os::unix::fs::OpenOptionsExt, process::Command};
    let path = std::env::temp_dir().join(format!(
        "heimdall-login-{}-{}.command",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o700)
        .open(&path)?;
    let result = (|| {
        writeln!(file,"#!/bin/zsh -f\nset -e\n/bin/rm -f -- \"$0\"\nexport PATH=\"/opt/homebrew/bin:/usr/local/bin:$HOME/.local/bin:$PATH\"\n{script}")?;
        drop(file);
        if !Command::new("/usr/bin/open")
            .args(["-b", "com.apple.Terminal"])
            .arg(&path)
            .status()?
            .success()
        {
            return Err(std::io::Error::other("Terminal unavailable"));
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_command_interpolation_or_pilot() {
        for id in [
            "codex; echo",
            "claudeAgent",
            "opencode_ultra",
            "google-ai-plan",
            "",
        ] {
            assert!(script(id).is_none())
        }
    }
    #[test]
    fn sign_in_stays_with_provider() {
        assert!(script("codex").unwrap().ends_with("exec codex login"));
        assert!(script("antigravity").unwrap().ends_with("exec agy"));
        assert!(script("claude")
            .unwrap()
            .ends_with("exec claude auth login"));
        assert!(!script("claude").unwrap().contains("install"));
    }
}
