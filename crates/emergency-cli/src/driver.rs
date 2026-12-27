//! Shared T3 identity, discovery and configuration policy. A catalog entry is
//! not evidence of an installed MCP adapter or a successful tool check-in.
use serde_json::Value;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Identity {
    Thread,
    Session,
}

#[derive(Clone, Copy, Debug)]
pub struct Driver {
    pub id: &'static str,
    pub t3: &'static str,
    pub label: &'static str,
    pub command: &'static str,
    pub identity: Identity,
}

macro_rules! drivers {
    ($(($id:literal, $t3:literal, $label:literal, $command:literal, $identity:ident)),+ $(,)?) => {
        pub const DRIVERS: &[Driver] = &[$(Driver {
            id: $id, t3: $t3, label: $label, command: $command, identity: Identity::$identity
        }),+];
        pub const MCP_HARNESSES: [(&str, &str); DRIVERS.len()+1] = [$(($id, $label)),+, ("opencode_ultra","OpenCode Ultra")];
    }
}
drivers!(
    ("claude", "claudeAgent", "Claude Code", "claude", Thread),
    ("codex", "codex", "Codex", "codex", Session),
    ("muse", "muse", "Muse", "muse", Session),
    ("grok", "grok", "Grok", "grok", Session),
    ("antigravity", "antigravity", "Antigravity", "", Thread),
    ("opencode", "opencode", "OpenCode", "opencode", Session),
);

/// Instance aliases use a delimited suffix. Never rewrite a config because
/// an unrelated provider happens to contain another driver's name.
pub fn adapter(instance: &str) -> Option<&'static Driver> {
    let stem = instance.split(['_', ':', '/']).next()?;
    DRIVERS
        .iter()
        .find(|d| stem.eq_ignore_ascii_case(d.t3) || stem.eq_ignore_ascii_case(d.id))
}

pub fn profile(instance: &str) -> Option<&'static str> {
    if instance == "opencode_ultra" {
        Some("opencode_ultra")
    } else {
        adapter(instance).map(|d| d.id)
    }
}

pub fn names_thread(instance: &str) -> bool {
    adapter(instance).is_some_and(|d| d.identity == Identity::Thread)
}

pub fn can_relay(provider: &Value) -> bool {
    provider["enabled"] != false
        && provider["available"] != false
        && provider["canRunChildTask"] != false
        && !provider["constraints"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|c| {
                c.as_str()
                    .is_some_and(|s| s.to_ascii_lowercase().contains("disabled"))
            })
        && provider["runtimeModes"]
            .as_array()
            .is_none_or(|m| m.iter().any(|v| v == "full-access"))
}

pub fn models(provider: &Value) -> impl Iterator<Item = &Value> {
    provider["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| {
            m["id"].as_str().is_some_and(|s| !s.trim().is_empty())
                && m["enabled"] != false
                && m["available"] != false
        })
}

/// The app's resolved profile always wins over a harness's own HOME.
pub fn cli_line(exe: &Path, data: &Path) -> String {
    let quote = |path: &Path| format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"));
    let Ok(root) = std::path::absolute(data) else {
        return "false".into();
    };
    format!("{} --data-dir {}", quote(exe), quote(&root))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn registry_preserves_instances_and_rejects_lookalikes() {
        for d in DRIVERS {
            assert_eq!(adapter(&format!("{}_second", d.t3)).unwrap().id, d.id);
            assert_eq!(names_thread(d.t3), d.identity == Identity::Thread);
        }
        assert_eq!(adapter("opencode_ultra").unwrap().id, "opencode");
        assert_eq!(profile("opencode_ultra"), Some("opencode_ultra"));
        assert_eq!(profile("opencode"), Some("opencode"));
        assert!(adapter("other_codex").is_none());
        assert!(!names_thread("muse"));
        assert!(!names_thread("claudeAgentImpostor"));
    }
    #[test]
    fn unavailable_models_and_providers_are_never_suggested() {
        let mut p = json!({"models":[{"id":"a","available":false},{"id":"b"},{"id":""}]});
        assert!(can_relay(&p));
        assert_eq!(models(&p).collect::<Vec<_>>(), [&p["models"][1]]);
        for key in ["enabled", "available", "canRunChildTask"] {
            p[key] = json!(false);
            assert!(!can_relay(&p));
            p[key] = json!(true);
        }
    }
}

/// A read-only check for the exact effective home and profile. Never equate
/// files on disk with tools or skills actually loaded by an external runtime.
pub fn inspect(instance: &str, user: &Path, data: &Path, cli: &Path) -> Value {
    use crate::{harness, mcp};
    let driver = adapter(instance);
    let entry = harness::McpEntry {
        cli: cli.into(),
        data: data.into(),
        default_data: false,
    };
    let setup = harness::Setup {
        user,
        backups: None,
        hook_command: None,
        mcp: Some(entry),
    };
    let config = profile(instance).map(|id| harness::mcp_written(&setup, id));
    let skill = |dir: &str| user.join(dir).join("connect-harness/SKILL.md").is_file();
    let active = crate::relay_thread(data);
    let binding = active.as_ref().and_then(|thread| {
        let c = mcp::client_record(data)?;
        if c["thread"] != *thread {
            return None;
        }
        if names_thread(instance) {
            let client = c["name"].as_str()?;
            if !client.to_ascii_lowercase().contains(driver?.id) {
                return None;
            }
            return Some("family only, instance unverified");
        }
        let holder = crate::binding::holder(data)?;
        if crate::binding::current(data, thread)?["harness"] != instance
            || !crate::binding::answered_binding(data, thread)
            || !crate::binding::client_fits(instance, holder["client"].as_str())
        {
            return None;
        }
        Some(
            if holder["pid"].as_u64().is_some_and(crate::binding::alive) {
                "bound client recorded"
            } else {
                "holder exited"
            },
        )
    });
    serde_json::json!({
        "instance":instance, "configAdapter":driver.map(|d|d.id),
        "identity":if names_thread(instance) {"thread"} else {"session"},
        "standardHomeEntryMatches":config, "lastClientEvidence":binding,
        "skillFiles":{"agents":skill(".agents/skills"),"claude":skill(".claude/skills")},
        "runtimeSkillDiscovery":"unverified", "resumedToolCall":"unverified"
    })
}

#[test]
fn readiness_distinguishes_files_from_runtime_and_never_issues_a_grant() {
    let dir = tempfile::tempdir().unwrap();
    let user = dir.path();
    let data = user.join("isolated data");
    let cli = user.join("heimdall-emergency");
    let folder = user.join(".agents/skills/connect-harness");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("SKILL.md"), "# Fixture").unwrap();
    let result = inspect("opencode_ultra", user, &data, &cli);
    assert_eq!(result["skillFiles"]["agents"], true);
    assert_eq!(result["runtimeSkillDiscovery"], "unverified");
    assert_eq!(result["standardHomeEntryMatches"], false);
    assert!(inspect("other", user, &data, &cli)["standardHomeEntryMatches"].is_null());
    assert!(!data.exists());
}
