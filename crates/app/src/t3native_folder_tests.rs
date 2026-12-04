use super::*;
use tempfile::TempDir;

/// `start` and `take_lines` share the process's statics: one test at a time.
static STATICS: Mutex<()> = Mutex::new(());
fn statics() -> std::sync::MutexGuard<'static, ()> {
    STATICS.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg_attr(feature = "public", ignore = "personal edition: camera, gaze, Supertonic, Drama 3 or Heimdall T3")]
#[test]
fn the_engine_path_is_under_the_users_home() {
    // Opus note 9: the old check passed for any absolute path.
    let p = engine_path(Path::new("/Users/anna"));
    let raw = T3_DRAMA3_MODEL.trim();
    assert!(raw.starts_with("~/"), "the engine path is under the user's home: {raw}");
    assert_eq!(p, Path::new("/Users/anna").join(&raw[2..]));
}

#[cfg_attr(feature = "public", ignore = "personal edition: camera, gaze, Supertonic, Drama 3 or Heimdall T3")]
#[test]
fn heimdall_t3_reads_the_same_weights_from_its_own_path() {
    // Integration, 20 Nov: the folder lane's engine path was the personal edition's, so a folder with weights made the
    // installed Heimdall read its voice through Heimdall T3's folder.
    let user = Path::new("/Users/anna");
    let (own, personal) = (engine_path(user), personal_engine_path(user));
    assert_ne!(own, personal);
    assert_eq!(own.file_name(), personal.file_name(), "the same weights, another place");
    assert!(!own.starts_with(personal.parent().unwrap()), "{own:?} sits inside the personal edition's cache folder");
}

#[test]
fn weights_in_the_folder_never_become_the_personal_editions() {
    let t = TempDir::new().unwrap();
    let (data, engine, personal) =
        (t.path().join("data"), t.path().join("cache/heimdall-t3/drama"), t.path().join("cache/heimdall/drama"));
    fs::create_dir_all(data.join(DRAMA3_IN_FOLDER)).unwrap();
    assert!(drama3_link(&data, &engine, Some(&personal)).unwrap().contains("reads them from"));
    assert_eq!(fs::read_link(&engine).unwrap(), data.join(DRAMA3_IN_FOLDER));
    assert!(fs::symlink_metadata(&personal).is_err(), "the personal path is never made");
}

#[test]
fn the_personal_editions_weights_are_pointed_at_and_left_as_they_are() {
    let t = TempDir::new().unwrap();
    let (data, engine, personal) =
        (t.path().join("data"), t.path().join("cache/heimdall-t3/drama"), t.path().join("cache/heimdall/drama"));
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&personal).unwrap();
    fs::write(personal.join("model.safetensors"), b"w").unwrap();
    let line = drama3_link(&data, &engine, Some(&personal)).unwrap();
    assert!(line.contains("points at") && line.contains("reads them from"), "{line}");
    assert_eq!(fs::read_link(data.join(DRAMA3_IN_FOLDER)).unwrap(), personal);
    assert_eq!(fs::read_link(&engine).unwrap(), data.join(DRAMA3_IN_FOLDER));
    assert!(engine.join("model.safetensors").is_file(), "the engine finds the weights");
    assert!(fs::symlink_metadata(&personal).unwrap().is_dir(), "the personal folder stays a real folder");
    assert_eq!(drama3_link(&data, &engine, Some(&personal)), None, "linked: nothing more to do");
}

#[test]
fn on_a_mac_that_has_the_weights_the_folder_gets_a_pointer_to_them() {
    let t = TempDir::new().unwrap();
    let (data, engine) = (t.path().join("data"), t.path().join("cache/drama"));
    fs::create_dir_all(&engine).unwrap();
    fs::create_dir_all(&data).unwrap();
    assert!(drama3_link(&data, &engine, None).unwrap().contains("points at"));
    assert_eq!(fs::read_link(data.join(DRAMA3_IN_FOLDER)).unwrap(), engine);
    assert_eq!(drama3_link(&data, &engine, None), None, "linked: nothing more to do");
}

#[test]
fn weights_copied_into_the_folder_are_linked_where_the_engine_reads_them() {
    let t = TempDir::new().unwrap();
    let (data, engine) = (t.path().join("data"), t.path().join("cache/heimdall/drama"));
    fs::create_dir_all(data.join(DRAMA3_IN_FOLDER)).unwrap();
    assert!(drama3_link(&data, &engine, None).unwrap().contains("reads them from"));
    assert_eq!(fs::read_link(&engine).unwrap(), data.join(DRAMA3_IN_FOLDER));
    assert!(engine.is_dir());
    assert_eq!(drama3_link(&data, &engine, None), None);
}

#[test]
fn a_pointer_that_came_from_another_mac_without_its_weights_is_named_and_nothing_is_made() {
    let t = TempDir::new().unwrap();
    let (data, engine) = (t.path().join("data"), t.path().join("cache/drama"));
    fs::create_dir_all(data.join("models")).unwrap();
    std::os::unix::fs::symlink("/Users/old/.cache/heimdall/drama", data.join(DRAMA3_IN_FOLDER)).unwrap();
    assert!(drama3_link(&data, &engine, None).unwrap().contains("not on this Mac"));
    assert!(fs::symlink_metadata(&engine).is_err());
}

#[test]
fn neither_side_having_weights_changes_nothing() {
    let t = TempDir::new().unwrap();
    let (data, engine) = (t.path().join("data"), t.path().join("cache/drama"));
    fs::create_dir_all(&data).unwrap();
    assert_eq!(drama3_link(&data, &engine, None), None);
    assert!(!data.join("models").exists() && !engine.exists());
}

#[test]
fn nothing_is_made_before_the_folder_exists() {
    // Neon B4 scenario B, Opus note 8: an early folder would turn Setup's home step into a move.
    let t = TempDir::new().unwrap();
    let (data, engine) = (t.path().join("data"), t.path().join("cache/drama"));
    fs::create_dir_all(&engine).unwrap();
    assert_eq!(drama3_link(&data, &engine, None), None);
    assert!(!data.exists());
}

#[test]
fn an_engine_link_left_pointing_at_a_moved_folder_is_repointed() {
    // Neon should-fix 6, Opus note 8: the folder moved on this Mac; the engine's link points at the old place.
    let t = TempDir::new().unwrap();
    let (data, engine) = (t.path().join("new"), t.path().join("cache/drama"));
    fs::create_dir_all(data.join(DRAMA3_IN_FOLDER)).unwrap();
    fs::create_dir_all(engine.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(t.path().join("old/models/drama3"), &engine).unwrap();
    assert!(drama3_link(&data, &engine, None).unwrap().contains("reads them from"));
    assert_eq!(fs::read_link(&engine).unwrap(), data.join(DRAMA3_IN_FOLDER));
}

#[test]
fn a_folder_link_pointing_at_nothing_is_repointed_at_weights_this_mac_has() {
    let t = TempDir::new().unwrap();
    let (data, engine) = (t.path().join("data"), t.path().join("cache/drama"));
    fs::create_dir_all(data.join("models")).unwrap();
    fs::create_dir_all(&engine).unwrap();
    std::os::unix::fs::symlink("/Volumes/Gone/drama", data.join(DRAMA3_IN_FOLDER)).unwrap();
    assert!(drama3_link(&data, &engine, None).unwrap().contains("points at"));
    assert_eq!(fs::read_link(data.join(DRAMA3_IN_FOLDER)).unwrap(), engine);
}

#[cfg_attr(feature = "public", ignore = "personal edition: camera, gaze, Supertonic, Drama 3 or Heimdall T3")]
#[test]
fn a_named_lab_folder_never_links_the_users_engine_path() {
    let _g = statics();
    // Neon should-fix 5: `--data-dir` runs leave ~/.cache alone.
    let t = TempDir::new().unwrap();
    let data = t.path().join("lab");
    let user = t.path().join("user");
    fs::create_dir_all(data.join(DRAMA3_IN_FOLDER)).unwrap();
    fs::create_dir_all(personal_engine_path(&user)).unwrap();
    start(&data, &user, &user, true);
    assert!(fs::symlink_metadata(engine_path(&user)).is_err());
    assert!(fs::symlink_metadata(personal_engine_path(&user)).unwrap().is_dir());
    let _ = take_lines();
}

#[test]
fn a_first_start_before_the_folder_exists_records_it_once_the_log_opens() {
    let _g = statics();
    // Neon B4, Sol should-fix 2.
    let t = TempDir::new().unwrap();
    let data = t.path().join("data");
    let user = t.path().join("user");
    start(&data, &user, &user, true);
    assert!(!data.exists());
    fs::create_dir_all(&data).unwrap(); // the rest of the first start
    let _ = take_lines();
    assert_eq!(relocate::read(&data).map(|p| p.data), Some(data.clone()));
}

#[cfg_attr(feature = "public", ignore = "personal edition: camera, gaze, Supertonic, Drama 3 or Heimdall T3")]
#[test]
fn start_rewrites_a_moved_folder_and_leaves_a_line_for_the_log() {
    let _g = statics();
    let t = TempDir::new().unwrap();
    let data = t.path().join("new");
    fs::create_dir_all(&data).unwrap();
    let old = Places { data: t.path().join("old"), home: "/Users/sam/Vault".into(), user_home: "/Users/sam".into() };
    fs::write(data.join(relocate::FILE), serde_json::to_vec(&old).unwrap()).unwrap();
    fs::write(data.join("settings.json"), r#"{"bug_inbox":"/Users/sam/Work/bugs"}"#).unwrap();
    let user = t.path().join("user");
    start(&data, Path::new("/Users/anna/Vault"), &user, false);
    assert_eq!(fs::read_to_string(data.join("settings.json")).unwrap(), r#"{"bug_inbox":"/Users/anna/Work/bugs"}"#);
    let lines = take_lines();
    assert!(lines.iter().any(|l| l.contains("moved from") && l.contains("1 files")), "{lines:?}");
}

#[cfg_attr(feature = "public", ignore = "personal edition: camera, gaze, Supertonic, Drama 3 or Heimdall T3")]
#[test]
fn a_first_start_links_the_voice_weights_once_the_folder_exists() {
    let _g = statics();
    // Integration review 21 Nov (F13): the first start ran before the folder existed, so Heimdall T3 found no Drama 3
    // weights until it was started again, though this Mac had them.
    let t = TempDir::new().unwrap();
    let data = t.path().join("data");
    let user = t.path().join("user");
    fs::create_dir_all(personal_engine_path(&user)).unwrap();
    start(&data, &user, &user, false);
    assert!(fs::symlink_metadata(engine_path(&user)).is_err(), "nothing is made before the folder exists");
    fs::create_dir_all(&data).unwrap();
    let lines = take_lines();
    assert_eq!(fs::read_link(data.join(DRAMA3_IN_FOLDER)).unwrap(), personal_engine_path(&user), "{lines:?}");
    assert!(fs::symlink_metadata(engine_path(&user)).is_ok());
    assert!(fs::symlink_metadata(personal_engine_path(&user)).unwrap().is_dir(), "the personal weights stay as they are");
}
