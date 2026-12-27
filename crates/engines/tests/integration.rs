use heimdall_engines::{
    scan_catalog_with_limits, AssetVerification, Capability, EngineManager, ScanLimits,
};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::TempDir;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// Builds a self-contained deterministic NDJSON v1 wrapper executable.
/// Uses `/bin/sh` + explicit PATH so it works even if transport clears the child environment.
fn fixture_script(mode: &str) -> String {
    format!(
        r#"#!/bin/sh
export PATH="/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin"
exec /usr/bin/python3 -u -c '
import json, sys

MODE = "{mode}"

if MODE == "crash_on_start":
    sys.exit(1)

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    try:
        frame = json.loads(line)
    except Exception:
        sys.exit(2)
    ftype = frame.get("type")
    fid = frame.get("id", "")
    data = frame.get("data", {{}})

    if ftype == "hello":
        cap = data.get("capability", "")
        if MODE == "bad_hello_cap":
            cap = "gesture" if cap != "gesture" else "decider"
        reply = {{"v": 1, "id": fid, "type": "ready", "data": {{"capability": cap}}}}
        sys.stdout.write(json.dumps(reply) + "\n")
        sys.stdout.flush()
    elif ftype == "request":
        if data.get("crash"):
            sys.exit(1)
        if data.get("stream_then_crash"):
            chunk = {{"v": 1, "id": fid, "type": "chunk", "data": {{"seq": 1}}}}
            sys.stdout.write(json.dumps(chunk) + "\n")
            sys.stdout.flush()
            sys.exit(1)
        chunks = data.get("chunks")
        if isinstance(chunks, list):
            for c in chunks:
                cf = {{"v": 1, "id": fid, "type": "chunk", "data": c}}
                sys.stdout.write(json.dumps(cf) + "\n")
                sys.stdout.flush()
            res = {{"v": 1, "id": fid, "type": "result", "data": {{"ok": True, "count": len(chunks)}}}}
        else:
            res = {{"v": 1, "id": fid, "type": "result", "data": {{"echo": data}}}}
        sys.stdout.write(json.dumps(res) + "\n")
        sys.stdout.flush()
    elif ftype == "cancel":
        continue
'
"#
    )
}

fn install_fixture_pkg(
    root: &Path,
    dir_name: &str,
    id: &str,
    title: &str,
    cap: &str,
    mode: &str,
    assets: &[(&str, &[u8])],
    defaults: Value,
) -> PathBuf {
    let pkg = root.join("engines").join(dir_name);
    let bin_dir = pkg.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let exec_path = bin_dir.join("engine");
    fs::write(&exec_path, fixture_script(mode)).unwrap();
    #[cfg(unix)]
    {
        let mut perms = fs::metadata(&exec_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&exec_path, perms).unwrap();
    }

    let mut asset_list = Vec::new();
    for (rel, bytes) in assets {
        let path = pkg.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, bytes).unwrap();
        asset_list.push((*rel).to_string());
    }

    let manifest = json!({
        "schema": 1,
        "id": id,
        "title": title,
        "capability": cap,
        "protocol": 1,
        "executable": "bin/engine",
        "assets": asset_list,
        "defaults": defaults,
    });
    fs::write(
        pkg.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    pkg
}

#[test]
fn real_transport_lifecycle_streaming_refusal_and_crash_fallback() {
    let tmp = TempDir::new().unwrap();
    let echo_pkg = install_fixture_pkg(
        tmp.path(),
        "echo",
        "example.echo",
        "Example Echo",
        "decider",
        "normal",
        &[("assets/rules.json", b"{\"v\":1}")],
        json!({ "mode": "deterministic" }),
    );
    install_fixture_pkg(
        tmp.path(),
        "bad-hello",
        "example.badhello",
        "Bad Hello",
        "decider",
        "bad_hello_cap",
        &[],
        json!({}),
    );
    install_fixture_pkg(
        tmp.path(),
        "crash-start",
        "example.crashstart",
        "Crash Start",
        "decider",
        "crash_on_start",
        &[],
        json!({}),
    );

    let mgr = EngineManager::open(tmp.path()).unwrap();

    // Unapproved external packages are hidden on remote and refused without execution.
    assert_eq!(mgr.options(Capability::Decider, false).len(), 1);
    assert_eq!(mgr.options(Capability::Decider, true).len(), 4);
    assert!(mgr
        .select(Capability::Decider, "pkg:example.echo", false)
        .is_err());
    assert!(!mgr.active(Capability::Decider));

    // Local selection approves and completes NDJSON hello/ready handshake.
    mgr.select(Capability::Decider, "pkg:example.echo", true)
        .unwrap();
    assert!(mgr.active(Capability::Decider));
    assert_eq!(mgr.current(Capability::Decider), "pkg:example.echo");
    assert_eq!(mgr.state(Capability::Decider), "ready");

    // Streaming chunks + final result object.
    let mut received = Vec::new();
    let res = mgr
        .request(
            Capability::Decider,
            json!({ "chunks": [{ "part": 1 }, { "part": 2 }] }),
            Duration::from_secs(5),
            &|| false,
            &mut |c| {
                received.push(c);
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(received.len(), 2);
    assert_eq!(res, json!({ "ok": true, "count": 2 }));

    // Transactional refusal: bad handshake capability or startup crash keeps `example.echo` live.
    assert!(mgr
        .select(Capability::Decider, "pkg:example.badhello", true)
        .is_err());
    assert!(mgr
        .select(Capability::Decider, "pkg:example.crashstart", true)
        .is_err());
    assert_eq!(mgr.current(Capability::Decider), "pkg:example.echo");
    assert_eq!(mgr.state(Capability::Decider), "ready");
    assert!(mgr.active(Capability::Decider));

    // Runtime crash triggers automatic fallback to legacy with state = "fallback".
    assert!(mgr
        .request(
            Capability::Decider,
            json!({ "crash": true }),
            Duration::from_secs(5),
            &|| false,
            &mut |_| Ok(()),
        )
        .is_err());
    assert!(!mgr.active(Capability::Decider));
    assert_eq!(mgr.current(Capability::Decider), "legacy");
    assert_eq!(mgr.state(Capability::Decider), "fallback");

    // Persisted selection + trust survives restart while untouched.
    drop(mgr);
    let mgr2 = EngineManager::open(tmp.path()).unwrap();
    assert!(mgr2.active(Capability::Decider));
    assert_eq!(mgr2.current(Capability::Decider), "pkg:example.echo");
    assert_eq!(mgr2.state(Capability::Decider), "ready");
    drop(mgr2);

    // Mutating an asset invalidates saved trust on restart -> refuses launch and falls back.
    fs::write(echo_pkg.join("assets/rules.json"), b"{\"v\":2}").unwrap();
    let mgr3 = EngineManager::open(tmp.path()).unwrap();
    assert!(!mgr3.active(Capability::Decider));
    assert_eq!(mgr3.current(Capability::Decider), "legacy");
    assert_eq!(mgr3.state(Capability::Decider), "fallback");
    assert_eq!(mgr3.options(Capability::Decider, false).len(), 1);
}

#[test]
fn metadata_only_large_shard_scan_with_reduced_threshold() {
    let tmp = TempDir::new().unwrap();
    let shard = vec![0x7au8; 512];
    install_fixture_pkg(
        tmp.path(),
        "large-shard",
        "example.largeshard",
        "Large Shard",
        "speech",
        "normal",
        &[("weights/part-0.bin", &shard), ("config.json", b"{}")],
        json!({}),
    );

    let limits = ScanLimits {
        full_hash_asset_threshold: 128,
        large_asset_sample_bytes: 32,
        max_asset_bytes: 4096,
        max_total_package_bytes: 16384,
        ..ScanLimits::default()
    };

    let catalog = scan_catalog_with_limits(&tmp.path().join("engines"), limits);
    assert_eq!(catalog.engines.len(), 1);
    let eng = &catalog.engines[0];
    assert!(matches!(
        eng.assets[0].verification,
        AssetVerification::MetadataOnly { .. }
    ));
    assert!(matches!(
        eng.assets[1].verification,
        AssetVerification::FullHash { .. }
    ));
}

#[test]
fn global_api_surface_end_to_end() {
    let tmp = TempDir::new().unwrap();
    install_fixture_pkg(
        tmp.path(),
        "echo-global",
        "global.echo",
        "Global Echo",
        "decider",
        "normal",
        &[],
        json!({}),
    );

    // Register a builtin profile alongside the external package.
    let builtin_dir = tmp.path().join("engines").join("builtin-global");
    fs::create_dir_all(&builtin_dir).unwrap();
    fs::write(
        builtin_dir.join("manifest.json"),
        serde_json::to_vec(&json!({
            "schema": 1,
            "id": "global.builtin",
            "title": "Global Builtin",
            "capability": "speech",
            "protocol": 1,
            "builtin": "phonon-local",
            "assets": [],
            "defaults": { "speed": 1.0 }
        }))
        .unwrap(),
    )
    .unwrap();

    heimdall_engines::register_builtin(Capability::Speech, "phonon-local");
    heimdall_engines::init(tmp.path()).unwrap();

    assert_eq!(Capability::from_key("decider"), Some(Capability::Decider));
    assert_eq!(Capability::Decider.key(), "decider");
    assert!(heimdall_engines::revision() >= 1);

    // Builtin profile selection keeps active() == false and exposes local defaults.
    heimdall_engines::select(Capability::Speech, "pkg:global.builtin", false).unwrap();
    assert!(!heimdall_engines::active(Capability::Speech));
    assert_eq!(
        heimdall_engines::current(Capability::Speech),
        "pkg:global.builtin"
    );
    assert_eq!(heimdall_engines::state(Capability::Speech), "ready");
    let (provider, defaults) = heimdall_engines::builtin(Capability::Speech).unwrap();
    assert_eq!(provider, "phonon-local");
    assert_eq!(defaults, json!({ "speed": 1.0 }));

    // External engine requires local approval, runs requests, and responds to invalidate().
    assert!(heimdall_engines::select(Capability::Decider, "pkg:global.echo", false).is_err());
    heimdall_engines::select(Capability::Decider, "pkg:global.echo", true).unwrap();
    assert!(heimdall_engines::active(Capability::Decider));

    let reply = heimdall_engines::request(
        Capability::Decider,
        json!({ "task": "ping" }),
        Duration::from_secs(5),
        &|| false,
        &mut |_| Ok(()),
    )
    .unwrap();
    assert_eq!(reply, json!({ "echo": { "task": "ping" } }));

    let rev_before = heimdall_engines::revision();
    heimdall_engines::invalidate(Capability::Decider, "invalid output schema");
    assert!(!heimdall_engines::active(Capability::Decider));
    assert_eq!(heimdall_engines::current(Capability::Decider), "legacy");
    assert_eq!(heimdall_engines::state(Capability::Decider), "fallback");
    assert!(heimdall_engines::revision() > rev_before);

    heimdall_engines::refresh().unwrap();
    heimdall_engines::select(Capability::Decider, "legacy", true).unwrap();
    heimdall_engines::select(Capability::Speech, "legacy", true).unwrap();
}
