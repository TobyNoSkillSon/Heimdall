//! Isolated launchers. Only the persistent, explicitly configured profile is
//! eligible. Never fall back to the global provider or a temporary serve copy.
use super::*;

pub fn file(user: &Path, id: &str) -> Option<PathBuf> {
    let (kind, launcher, config) = match id {
        "muse" => (
            "muse",
            ".muse/bin/muse",
            ".muse/settings.json",
        ),
        "opencode_ultra" => (
            "opencode",
            ".config/opencode-ultra-isolated/bin/opencode",
            ".config/opencode-ultra-isolated/config/opencode/opencode.json",
        ),
        _ => return None,
    };
    let settings: Value =
        serde_json::from_slice(&std::fs::read(user.join(".t3/userdata/settings.json")).ok()?)
            .ok()?;
    let instance = &settings["providerInstances"][id];
    let wrapper = user.join(launcher);
    if instance["driver"] != kind
        || instance["enabled"] == false
        || instance["config"]["binaryPath"].as_str()? != wrapper.to_str()?
        || !wrapper.is_file()
        || wrapper.is_symlink()
    {
        return None;
    }
    let path = user.join(config);
    if !path.is_file()
        || path
            .ancestors()
            .take_while(|p| *p != user)
            .any(|p| p.is_symlink())
    {
        return None;
    }
    Some(path)
}
fn key(id: &str) -> &'static str {
    if id == "muse" {
        "mcpServers"
    } else {
        "mcp"
    }
}
pub fn entry(id: &str, m: &McpEntry) -> Value {
    if id == "muse" {
        json!({"type":"stdio","command":m.command(),"args":m.args(),"env_vars":[crate::mcp::THREAD_ENV]})
    } else {
        m.opencode()
    }
}
pub fn present(user: &Path, id: &str) -> bool {
    file(user, id)
        .and_then(|f| std::fs::read(f).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .is_some_and(|v| v[key(id)].get(crate::mcp::name()).is_some())
}
fn edit(text: &str, id: &str, m: &McpEntry) -> Result<Option<String>, String> {
    let old: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let section = key(id);
    let name = crate::mcp::name();
    let top = jt::ws(text.as_bytes(), 0);
    if !old.is_object()
        || old.get(section).is_some_and(|v| !v.is_object())
        || old[section].get("servers").is_some()
    {
        return Err("unknown profile layout".into());
    }
    let group = jt::object_at(text, top, section)?;
    let mut desired = entry(id, m);
    if let Some(cur) = old[section].get(name) {
        jt::object_at(text, group.ok_or("invalid server table")?, name)?;
        let command = if id == "muse" {
            &cur["command"]
        } else {
            &cur["command"][0]
        };
        if command
            .as_str()
            .and_then(|s| Path::new(s).file_name())
            .is_none_or(|n| n != "heimdall-emergency")
            || cur["type"] != desired["type"]
            || cur["enabled"] == false
        {
            return Err("foreign or disabled server left unchanged".into());
        }
        let mut merged = cur.clone();
        for (k, v) in desired.as_object().unwrap() {
            merged[k] = v.clone();
        }
        if let ("muse", Some(vars)) = (id, cur.get("env_vars")) {
            let mut list = vars.as_array().ok_or("invalid env_vars")?.clone();
            if !list.iter().any(|v| v == crate::mcp::THREAD_ENV) {
                list.push(json!(crate::mcp::THREAD_ENV));
            }
            merged["env_vars"] = Value::Array(list);
        }
        if merged == *cur {
            return Ok(None);
        }
        desired = merged;
    }
    let updated = match group {
        Some(g) => jt::put(text, g, name, &desired.to_string(), "  ")?,
        None => jt::put(text, top, section, &json!({(name):desired}).to_string(), "")?,
    };
    let _: Value = serde_json::from_str(&updated).map_err(|e| e.to_string())?;
    Ok(Some(updated))
}
pub fn ensure(setup: &Setup, id: &str, m: &McpEntry, apply: bool, r: &mut Report) {
    let Some(path) = file(setup.user, id) else {
        return;
    };
    let label = if id == "muse" {
        "Muse"
    } else {
        "OpenCode Ultra"
    };
    r.checked.push(label);
    let result = (|| -> Result<(), String> {
        let old = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let Some(new) = edit(&old, id, m)? else {
            return Ok(());
        };
        if apply {
            backup(setup, label, &path)?;
            if file(setup.user, id).as_ref() != Some(&path)
                || std::fs::read_to_string(&path).ok().as_ref() != Some(&old)
            {
                return Err("profile changed during registration".into());
            }
            write_text(&path, &new)?;
        }
        r.drift.push(Drift {
            harness: label,
            file: path,
            what: mcp_what(present(setup.user, id)),
            fixed: apply,
        });
        Ok(())
    })();
    if let Err(e) = result {
        r.errors.push(format!("{label}: {e}"));
        r.unreadable.push(label);
    }
}
#[test]
fn isolated_profiles_preserve_peers_and_refuse_unknown_launchers() {
    let dir = tempfile::tempdir().unwrap();
    let user = dir.path();
    let m = McpEntry {
        cli: user.join("heimdall-emergency"),
        data: user.join("data with spaces"),
        default_data: false,
    };
    let setup = Setup {
        user,
        hook_command: None,
        backups: None,
        mcp: Some(m.clone()),
    };
    let global = user.join(".config/opencode/opencode.json");
    std::fs::create_dir_all(global.parent().unwrap()).unwrap();
    std::fs::write(&global, "{}").unwrap();
    let settings = user.join(".t3/userdata/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    for (id, kind, launcher, config) in [
        (
            "muse",
            "muse",
            ".muse/bin/muse",
            ".muse/settings.json",
        ),
        (
            "opencode_ultra",
            "opencode",
            ".config/opencode-ultra-isolated/bin/opencode",
            ".config/opencode-ultra-isolated/config/opencode/opencode.json",
        ),
    ] {
        let bin = user.join(launcher);
        let path = user.join(config);
        for f in [&bin, &path] {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        }
        std::fs::write(&bin, "").unwrap();
        let initial =
            json!({(key(id)):{"other":{"test":true}},"permissions":["a","b"]}).to_string();
        std::fs::write(&path, &initial).unwrap();
        assert!(file(user, id).is_none());
        std::fs::write(
            &settings,
            json!({"providerInstances":{(id):{"driver":kind,"config":{"binaryPath":bin}}}})
                .to_string(),
        )
        .unwrap();
        assert!(!mcp_written(&setup, id));
        assert!(!mcp_present(&setup, id));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), initial);
        assert!(ensure_mcp(&setup, id, true).errors.is_empty());
        assert!(mcp_written(&setup, id) && mcp_present(&setup, id));
        let v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(v[key(id)]["other"]["test"], true);
        assert_eq!(v[key(id)][crate::mcp::name()], entry(id, &m));
        assert_eq!(v["permissions"], json!(["a", "b"]));
        assert_eq!(std::fs::read_to_string(&global).unwrap(), "{}");
        for malformed in [
            json!({(key(id)):{(crate::mcp::name()):{"command":"other"}}}).to_string(),
            format!(r#"{{"{}":{{}},"{}":{{}}}}"#, key(id), key(id)),
        ] {
            assert!(edit(&malformed, id, &m).is_err());
        }
    }
}
