//! Exercise the actual staged runtime, trust boundary and selection without a model.
#[cfg(unix)]
#[test]
fn voice_package_round_trip() -> anyhow::Result<()> {
    use heimdall_engines::{Capability::Speech, EngineManager};
    use serde_json::json;
    use std::{path::Path, process::Command, time::Duration};

    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let data = tempfile::tempdir()?;
    let manage = |action: &str, target: &str| {
        let result = Command::new("python3")
            .current_dir(&repo)
            .args(["-B", "scripts/voice_pack.py", action, target, "--root"])
            .arg(data.path())
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    };
    let manager = EngineManager::open(data.path())?;
    manage("install", "docs/engines/voice-template");
    manager.refresh()?;
    let option = "pkg:example.wave";
    assert!(manager.select(Speech, option, false).is_err());
    manager.select(Speech, option, true)?;
    let say = |speaker| {
        manager.request(
            Speech,
            json!({"text":"Sample", "language":"en", "voice":{"preset":speaker,"rate":1.0}}),
            Duration::from_secs(3),
            &|| false,
            &mut |_| Ok(()),
        )
    };
    let low = say("Low")?;
    assert_eq!(low["sample_rate"], 24000);
    assert_eq!(low["pcm_b64"].as_str().unwrap().len(), 12800);
    assert_ne!(low["pcm_b64"], say("High")?["pcm_b64"]);
    manager.select(Speech, "legacy", true)?;
    manage("remove", "example.wave");
    manager.refresh()?;
    assert!(manager.select(Speech, option, true).is_err());
    manage("rollback", "example.wave");
    manager.refresh()?;
    manager.select(Speech, option, true)?;
    assert_eq!(low, say("Low")?);
    manager.select(Speech, "legacy", true)?;
    Ok(())
}
