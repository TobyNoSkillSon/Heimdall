use super::*;
use tempfile::TempDir;

fn places(data: &Path, home: &str, user: &str) -> Places {
    Places { data: data.to_path_buf(), home: PathBuf::from(home), user_home: PathBuf::from(user) }
}
fn p(old: &str, new: &str) -> (String, String) {
    (old.into(), new.into())
}
/// A `folder.json` that says the folder was last opened at `old` on `machine`.
fn stored_at(data: &Path, old: &Places, machine: &str) {
    fs::create_dir_all(data).unwrap();
    write_stored(data, &Stored::at(old, Some(machine.into()))).unwrap();
}

#[test]
fn a_whole_path_is_rewritten_and_a_longer_name_or_a_path_inside_another_is_not() {
    let pairs = [p("/Users/sam/.heimdall-t3", "/Users/anna/.heimdall-t3"), p("/Users/sam", "/Users/anna")];
    let text = r#"{"a":"/Users/sam/.heimdall-t3/x.png","b":"/Users/sam","c":"/Users/samx/y","d":"/mnt/Users/sam/z","e":"file:///Users/sam/Vault","f":"/Users/sam.old"}"#;
    assert_eq!(
        rewrite(text, &pairs),
        r#"{"a":"/Users/anna/.heimdall-t3/x.png","b":"/Users/anna","c":"/Users/samx/y","d":"/mnt/Users/sam/z","e":"file:///Users/anna/Vault","f":"/Users/sam.old"}"#
    );
}

#[test]
fn a_new_place_that_contains_the_old_one_is_not_rewritten_twice() {
    // One pass: the replacement is never scanned again.
    let pairs = [p("/Users/a", "/Users/a/b")];
    assert_eq!(rewrite("/Users/a/x and /Users/a", &pairs), "/Users/a/b/x and /Users/a/b");
}

#[test]
fn the_first_start_only_records_where_the_folder_is() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    fs::create_dir(&data).unwrap();
    fs::write(data.join("settings.json"), r#"{"x":"/Users/sam/Workspace"}"#).unwrap();
    let now = places(&data, "/Users/sam/Workspace", "/Users/sam");
    assert_eq!(apply(&now).unwrap(), None);
    assert_eq!(read(&data), Some(now.clone()));
    assert_eq!(apply(&now).unwrap(), None, "the same places: nothing to do");
    assert_eq!(fs::read_to_string(data.join("settings.json")).unwrap(), r#"{"x":"/Users/sam/Workspace"}"#);
}

#[test]
fn after_a_move_settings_islands_and_links_name_the_new_places_and_history_keeps_its_paths() {
    let dir = TempDir::new().unwrap();
    let old_data = dir.path().join("old/.heimdall-t3");
    let data = dir.path().join("new/.heimdall-t3");
    fs::create_dir_all(data.join("floating-islands/islands")).unwrap();
    fs::create_dir_all(data.join("models")).unwrap();
    fs::create_dir_all(data.join("archive")).unwrap();
    fs::create_dir_all(data.join("journal")).unwrap();
    fs::create_dir_all(data.join("logs")).unwrap();
    let old = places(&old_data, "/Users/sam/Workspace", "/Users/sam");
    fs::write(data.join(FILE), serde_json::to_vec(&old).unwrap()).unwrap();
    let od = old_data.display();
    fs::write(data.join("settings.json"), format!(r#"{{"bug_inbox":"/Users/sam/Workspace/Projects/H/bugs","arsenal_mcp":"/Users/sam/bin/arsenal-mcp"}}"#)).unwrap();
    fs::write(data.join("islands-bindings.json"), format!(r#"{{"pic":"{od}/floating-islands/pictures/a.png"}}"#)).unwrap();
    fs::write(data.join("floating-islands/islands/a.json"), format!(r#"{{"doc":"{od}/floating-islands/docs/a.md"}}"#)).unwrap();
    let history = format!(r#"{{"said":"saved {od}/x.png"}}"#);
    fs::write(data.join("journal/2026-11-20.jsonl"), &history).unwrap();
    fs::write(data.join("archive/meta.json"), &history).unwrap();
    fs::write(data.join("logs/state.json"), &history).unwrap();
    fs::write(data.join("models/.drama3.relink"), b"safe").unwrap();
    std::os::unix::fs::symlink(old_data.join("models/drama3-weights"), data.join("models/drama3")).unwrap();
    std::os::unix::fs::symlink("drama3-weights", data.join("models/relative")).unwrap();
    std::os::unix::fs::symlink("/opt/elsewhere", data.join("models/other")).unwrap();

    let now = places(&data, "/Users/anna/Workspace", "/Users/anna");
    let done = apply(&now).unwrap().expect("moved");
    assert_eq!(done.from, old);
    assert_eq!(done.files, vec![PathBuf::from("floating-islands/islands/a.json"), PathBuf::from("islands-bindings.json"), PathBuf::from("settings.json")]);
    assert_eq!(done.links, vec![PathBuf::from("models/drama3")]);
    // No weights in this lab folder: every link under models/ points at nothing here, and says so.
    assert_eq!(done.missing, vec![PathBuf::from("models/drama3"), PathBuf::from("models/other"), PathBuf::from("models/relative")]);
    let nd = data.display();
    assert_eq!(fs::read_to_string(data.join("settings.json")).unwrap(), r#"{"bug_inbox":"/Users/anna/Workspace/Projects/H/bugs","arsenal_mcp":"/Users/anna/bin/arsenal-mcp"}"#);
    assert_eq!(fs::read_to_string(data.join("islands-bindings.json")).unwrap(), format!(r#"{{"pic":"{nd}/floating-islands/pictures/a.png"}}"#));
    assert_eq!(fs::read_to_string(data.join("floating-islands/islands/a.json")).unwrap(), format!(r#"{{"doc":"{nd}/floating-islands/docs/a.md"}}"#));
    for kept in ["journal/2026-11-20.jsonl", "archive/meta.json", "logs/state.json"] {
        assert_eq!(fs::read_to_string(data.join(kept)).unwrap(), history, "{kept} is history");
    }
    assert_eq!(fs::read(data.join("models/.drama3.relink")).unwrap(), b"safe");
    assert_eq!(fs::read_link(data.join("models/drama3")).unwrap(), data.join("models/drama3-weights"));
    assert_eq!(fs::read_link(data.join("models/relative")).unwrap(), PathBuf::from("drama3-weights"));
    assert_eq!(fs::read_link(data.join("models/other")).unwrap(), PathBuf::from("/opt/elsewhere"));
    assert_eq!(read(&data), Some(now.clone()));
    assert_eq!(apply(&now).unwrap(), None, "a second start has nothing to do");
}

#[test]
fn a_file_that_cannot_be_written_keeps_the_old_places_so_the_next_start_tries_again() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    fs::create_dir_all(data.join("setup")).unwrap();
    let old = places(Path::new("/Volumes/Old/.heimdall-t3"), "/Users/sam/Workspace", "/Users/sam");
    fs::write(data.join(FILE), serde_json::to_vec(&old).unwrap()).unwrap();
    fs::write(data.join("setup/status.json"), r#"{"home":"/Users/sam/Workspace"}"#).unwrap();
    fs::set_permissions(data.join("setup"), fs::Permissions::from_mode(0o500)).unwrap();
    let now = places(&data, "/Users/anna/Workspace", "/Users/anna");
    let err = apply(&now).unwrap_err();
    fs::set_permissions(data.join("setup"), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(err.contains("status.json"), "{err}");
    assert_eq!(read(&data), Some(old));
    assert!(apply(&now).unwrap().is_some());
    assert_eq!(fs::read_to_string(data.join("setup/status.json")).unwrap(), r#"{"home":"/Users/anna/Workspace"}"#);
}

#[test]
fn a_folder_that_does_not_exist_yet_records_nothing() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("missing");
    assert_eq!(apply(&places(&data, "/h", "/u")).unwrap(), None);
    assert!(!data.exists());
}

#[test]
fn records_and_model_files_are_never_rewritten() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    for d in ["floating-islands/responses", "models/parakeet", "setup"] {
        fs::create_dir_all(data.join(d)).unwrap();
    }
    let old = places(Path::new("/Volumes/Old/h"), "/Users/sam/Workspace", "/Users/sam");
    fs::write(data.join(FILE), serde_json::to_vec(&old).unwrap()).unwrap();
    let text = r#"{"path":"/Users/sam/Workspace/a"}"#;
    for f in ["floating-islands/responses/click-1.json", "floating-islands/scheduled-cleanup-2026-11-19.json", "models/parakeet/config.json", "models/tokenizer.json"] {
        fs::write(data.join(f), text).unwrap();
    }
    fs::write(data.join("floating-islands/state.json"), text).unwrap();
    let done = apply(&places(&data, "/Users/ana/Vault", "/Users/ana")).unwrap().unwrap();
    assert_eq!(done.files, vec![PathBuf::from("floating-islands/state.json")]);
    for f in ["floating-islands/responses/click-1.json", "floating-islands/scheduled-cleanup-2026-11-19.json", "models/parakeet/config.json", "models/tokenizer.json"] {
        assert_eq!(fs::read_to_string(data.join(f)).unwrap(), text, "{f}");
    }
}

#[test]
fn a_retry_after_a_failed_start_never_rewrites_a_file_twice_when_the_new_place_contains_the_old() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    fs::create_dir_all(data.join("setup")).unwrap();
    // Another Mac, the same user name: the old home `/Users/a/H`'s parent becomes the new home.
    let old = places(Path::new("/Volumes/Old/data"), "/Users/a", "/Users/a");
    stored_at(&data, &old, "old-mac");
    fs::write(data.join("settings.json"), r#"{"x":"/Users/a/notes"}"#).unwrap();
    fs::write(data.join("setup/status.json"), r#"{"x":"/Users/a/notes"}"#).unwrap();
    fs::set_permissions(data.join("setup"), fs::Permissions::from_mode(0o500)).unwrap();
    let now = places(&data, "/Users/a/H", "/Users/a/H");
    assert!(apply_on(&now, Some("new-mac")).is_err());
    fs::set_permissions(data.join("setup"), fs::Permissions::from_mode(0o700)).unwrap();
    let done = apply_on(&now, Some("new-mac")).unwrap().unwrap();
    assert_eq!(done.files, vec![PathBuf::from("setup/status.json")], "settings.json was done by the first try");
    assert_eq!(fs::read_to_string(data.join("settings.json")).unwrap(), r#"{"x":"/Users/a/H/notes"}"#);
    assert_eq!(fs::read_to_string(data.join("setup/status.json")).unwrap(), r#"{"x":"/Users/a/H/notes"}"#);
    assert_eq!(read(&data), Some(now));
}

#[test]
fn a_dated_name_is_a_record() {
    assert!(dated("scheduled-cleanup-2026-11-19.json"));
    assert!(!dated("settings.json") && !dated("2026-11.json"));
}

// ---- review round 1 (20 Nov): each test names the defect it pins ----

#[test]
fn a_home_changed_on_the_same_mac_rewrites_nothing_and_records_the_new_places() {
    // Opus B1(a), Neon B2: Setup's home step moved the folder into ~/Vault; ~/.cache and ~/bin did not move.
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("Workspace/.heimdall");
    fs::create_dir_all(data.join("models")).unwrap();
    let old = places(&dir.path().join("Library/Application Support/Heimdall T3"), "/Users/sam", "/Users/sam");
    stored_at(&data, &old, "this-mac");
    let text = r#"{"arsenal_mcp":"/Users/sam/bin/arsenal-mcp"}"#;
    fs::write(data.join("settings.json"), text).unwrap();
    std::os::unix::fs::symlink("/Users/sam/.cache/heimdall/drama", data.join("models/drama3")).unwrap();
    let now = places(&data, "/Users/sam/Workspace", "/Users/sam");
    assert_eq!(apply_on(&now, Some("this-mac")).unwrap(), None);
    assert_eq!(fs::read_to_string(data.join("settings.json")).unwrap(), text);
    assert_eq!(fs::read_link(data.join("models/drama3")).unwrap(), PathBuf::from("/Users/sam/.cache/heimdall/drama"));
    assert_eq!(read(&data), Some(now.clone()));
    assert_eq!(apply_on(&now, Some("this-mac")).unwrap(), None);
}

#[test]
fn on_a_new_mac_a_home_that_was_the_users_home_maps_like_the_users_home() {
    // Opus B1(b): old home == old user home; the new home is a folder inside the new user's home.
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    let old = places(Path::new("/Users/sam/Library/Application Support/Heimdall T3"), "/Users/sam", "/Users/sam");
    stored_at(&data, &old, "old-mac");
    fs::write(data.join("settings.json"), r#"{"a":"/Users/sam/bin/arsenal-mcp","c":"/Users/sam/.cache/x"}"#).unwrap();
    let now = places(&data, "/Users/anna/Workspace", "/Users/anna");
    apply_on(&now, Some("new-mac")).unwrap().unwrap();
    assert_eq!(fs::read_to_string(data.join("settings.json")).unwrap(), r#"{"a":"/Users/anna/bin/arsenal-mcp","c":"/Users/anna/.cache/x"}"#);
}

#[test]
fn an_unchanged_longer_place_shields_its_paths_from_a_shorter_changed_one() {
    // Neon B2 scenario B, Sol should-fix 1.
    let from = places(Path::new("/Volumes/Work/Workspace/.heimdall"), "/Volumes/Work", "/Users/sam");
    let to = places(Path::new("/Volumes/Work/Workspace/.heimdall"), "/Volumes/Home", "/Users/anna");
    let text = r#"{"a":"/Volumes/Work/Workspace/.heimdall/x","b":"/Volumes/Work/y"}"#;
    assert_eq!(rewrite(text, &pairs(&from, &to)), r#"{"a":"/Volumes/Work/Workspace/.heimdall/x","b":"/Volumes/Home/y"}"#);
}

#[test]
fn a_name_that_continues_after_a_space_or_a_path_after_punctuation_is_not_a_whole_path() {
    // Neon B3, Sol should-fix 1.
    let pairs = [p("/Users/sam/Library/Application Support/Heimdall", "/Users/anna/H"), p("/Users/sam", "/Users/anna")];
    let text = r#"{"a":"/Users/sam/Library/Application Support/Heimdall T3/a.png","b":"/Volumes/Backup (2026)/Users/sam/Vault","c":"/Volumes/Work/Vault Backup","d":"/Users/sam/Library/Application Support/Heimdall/x"}"#;
    assert_eq!(
        rewrite(text, &pairs),
        r#"{"a":"/Users/anna/Library/Application Support/Heimdall T3/a.png","b":"/Volumes/Backup (2026)/Users/sam/Vault","c":"/Volumes/Work/Vault Backup","d":"/Users/anna/H/x"}"#
    );
}

#[test]
fn a_new_place_with_a_quote_keeps_the_json_valid_and_file_urls_are_rewritten_encoded() {
    // Sol should-fix 1, Neon B3.
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    let old = places(Path::new("/Volumes/Old/data"), "/Users/sam smith", "/Users/sam smith");
    stored_at(&data, &old, "old-mac");
    fs::write(
        data.join("islands-bindings.json"),
        r#"{"pic":"/Users/sam smith/Pictures/a.png","url":"file:///Users/sam%20smith/My%20Pictures/p.png"}"#,
    )
    .unwrap();
    let now = places(&data, r#"/Users/an"na"#, r#"/Users/an"na"#);
    apply_on(&now, Some("new-mac")).unwrap().unwrap();
    let text = fs::read_to_string(data.join("islands-bindings.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).expect("still JSON");
    assert_eq!(v["pic"], r#"/Users/an"na/Pictures/a.png"#);
    assert_eq!(v["url"], "file:///Users/an%22na/My%20Pictures/p.png");
}

#[test]
fn a_start_that_stopped_after_writing_a_file_but_before_recording_it_does_not_rewrite_it_again() {
    // Sol B4, Opus should-fix 5: the crash window between the rename and folder.json.
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    let old = places(Path::new("/Volumes/Old/data"), "/Users/a", "/Users/a");
    let now = places(&data, "/Users/a/H", "/Users/a/H");
    fs::create_dir_all(&data).unwrap();
    let written = r#"{"x":"/Users/a/H/notes"}"#;
    fs::write(data.join("settings.json"), written).unwrap();
    fs::write(data.join("other.json"), r#"{"x":"/Users/a/notes"}"#).unwrap();
    let progress = Stored {
        places: Some(old.clone()),
        machine: Some("old-mac".into()),
        toward: Some(now.clone()),
        done: vec![],
        pending: Some(Pending { path: "settings.json".into(), after: fnv(written.as_bytes()) }),
    };
    write_stored(&data, &progress).unwrap();
    let done = apply_on(&now, Some("new-mac")).unwrap().unwrap();
    assert_eq!(done.files, vec![PathBuf::from("other.json")]);
    assert_eq!(fs::read_to_string(data.join("settings.json")).unwrap(), written, "not /Users/a/H/H");
    assert_eq!(fs::read_to_string(data.join("other.json")).unwrap(), r#"{"x":"/Users/a/H/notes"}"#);
}

#[test]
fn a_start_that_stopped_before_the_pending_file_was_written_rewrites_it_once() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    let old = places(Path::new("/Volumes/Old/data"), "/Users/a", "/Users/a");
    let now = places(&data, "/Users/a/H", "/Users/a/H");
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join("settings.json"), r#"{"x":"/Users/a/notes"}"#).unwrap();
    let progress = Stored {
        places: Some(old),
        machine: Some("old-mac".into()),
        toward: Some(now.clone()),
        done: vec![],
        pending: Some(Pending { path: "settings.json".into(), after: fnv(br#"{"x":"/Users/a/H/notes"}"#) }),
    };
    write_stored(&data, &progress).unwrap();
    apply_on(&now, Some("new-mac")).unwrap().unwrap();
    assert_eq!(fs::read_to_string(data.join("settings.json")).unwrap(), r#"{"x":"/Users/a/H/notes"}"#);
}

#[test]
fn a_rewrite_dir_or_link_tree_that_is_a_link_is_not_followed() {
    // Sol B5, Neon should-fix 7: nothing outside the folder is read or written.
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    let shared = dir.path().join("shared");
    fs::create_dir_all(shared.join("islands")).unwrap();
    fs::create_dir_all(shared.join("models")).unwrap();
    let text = r#"{"x":"/Users/sam/a"}"#;
    fs::write(shared.join("islands/a.json"), text).unwrap();
    std::os::unix::fs::symlink("/Users/sam/w", shared.join("models/w")).unwrap();
    let old = places(Path::new("/Volumes/Old/data"), "/Users/sam", "/Users/sam");
    stored_at(&data, &old, "old-mac");
    std::os::unix::fs::symlink(shared.join("islands"), data.join("floating-islands")).unwrap();
    std::os::unix::fs::symlink(shared.join("models"), data.join("models")).unwrap();
    apply_on(&places(&data, "/Users/anna", "/Users/anna"), Some("new-mac")).unwrap();
    assert_eq!(fs::read_to_string(shared.join("islands/a.json")).unwrap(), text);
    assert_eq!(fs::read_link(shared.join("models/w")).unwrap(), PathBuf::from("/Users/sam/w"));
}

#[test]
fn an_unreadable_settings_file_is_an_error_and_the_move_is_retried() {
    // Neon should-fix 7, Sol should-fix 2.
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    let old = places(Path::new("/Volumes/Old/data"), "/Users/sam", "/Users/sam");
    stored_at(&data, &old, "old-mac");
    fs::write(data.join("settings.json"), r#"{"x":"/Users/sam/a"}"#).unwrap();
    fs::set_permissions(data.join("settings.json"), fs::Permissions::from_mode(0o000)).unwrap();
    let now = places(&data, "/Users/anna", "/Users/anna");
    let err = apply_on(&now, Some("new-mac")).unwrap_err();
    fs::set_permissions(data.join("settings.json"), fs::Permissions::from_mode(0o600)).unwrap();
    assert!(err.contains("settings.json"), "{err}");
    assert_eq!(read(&data), Some(old));
    apply_on(&now, Some("new-mac")).unwrap().unwrap();
    assert_eq!(fs::read_to_string(data.join("settings.json")).unwrap(), r#"{"x":"/Users/anna/a"}"#);
    let mode = fs::metadata(data.join("settings.json")).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "the file keeps its permissions");
}

#[test]
fn a_damaged_folder_json_is_an_error_and_is_never_replaced() {
    // Sol should-fix 2.
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join(FILE), "{not json").unwrap();
    let now = places(&data, "/Users/anna", "/Users/anna");
    assert!(apply_on(&now, Some("m")).unwrap_err().contains("folder.json"));
    assert!(stamp(&now).is_err());
    assert_eq!(fs::read_to_string(data.join(FILE)).unwrap(), "{not json");
}

#[test]
fn a_folder_made_after_the_first_start_is_stamped_once() {
    // Neon B4, Sol should-fix 2: the first start runs before the folder exists.
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    let now = places(&data, "/Users/sam", "/Users/sam");
    assert!(!stamp(&now).unwrap(), "no folder yet");
    fs::create_dir_all(&data).unwrap();
    assert!(stamp(&now).unwrap());
    assert_eq!(read(&data), Some(now.clone()));
    assert!(!stamp(&places(&data, "/x", "/y")).unwrap(), "never overwritten");
    assert_eq!(read(&data), Some(now));
}

#[test]
fn this_mac_has_an_id() {
    let id = machine_id().expect("gethostuuid");
    assert_eq!(id.len(), 32);
    assert_eq!(machine_id(), Some(id));
}
