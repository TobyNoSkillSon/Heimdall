use super::files::{write_atomic, Root};
use super::live::retire_legacy_left_dock;
use crate::goals::ops;
use serde_json::json;

#[test]
fn startup_leaves_new_lists_empty() {
    let dir = tempfile::tempdir().unwrap();
    let root = Root(dir.path().to_owned());
    retire_legacy_left_dock(&root);
    assert!(root.ids().is_empty());
    assert_eq!(ops::fresh()["goals"], json!([]));
}

#[test]
fn repeated_startup_preserves_legacy_lists_and_closed_goals() {
    let dir = tempfile::tempdir().unwrap();
    let root = Root(dir.path().to_owned());
    root.ensure().unwrap();
    let todo = json!({"items":[{"id":"old","due":1234}]});
    let closed = json!({"goals":[{"id":"g-job","tasks":[{"title":"Kept"}]}],"items":[{"id":"closed"}]});
    let scheduled = json!([{"id":"wake","when":4321}]);
    write_atomic(&root.file("todo"), &todo).unwrap();
    write_atomic(&ops::closed_file(&root, "goals"), &closed).unwrap();
    write_atomic(&root.file("scheduled"), &json!({"items":scheduled})).unwrap();
    for id in ["goals", "settled", "crew"] {
        write_atomic(&root.file(id), &json!({"expanded":true,"items":[{"id":"disk"}],"slate":42})).unwrap();
    }

    for _ in 0..2 {
        retire_legacy_left_dock(&root);
        for id in ["goals", "settled", "crew"] {
            let list = root.read(id).unwrap();
            assert_eq!(list["hidden"], true);
            assert_eq!(list["expanded"], false);
            assert_eq!(list["items"], json!([{"id":"disk"}]));
            assert_eq!(list["slate"], 42);
        }
        assert_eq!(root.read("todo").unwrap()["items"], todo["items"]);
        assert_eq!(root.read("scheduled").unwrap()["items"], scheduled);
        let recovered = root.locked(|| Ok(ops::current(&root, "goals").unwrap())).unwrap();
        assert_eq!(recovered["goals"], closed["goals"]);
        assert_eq!(recovered["items"], json!([{"id":"closed"},{"id":"disk"}]));
        assert_eq!(recovered["hidden"], true);
    }
}
