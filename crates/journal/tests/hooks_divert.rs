//! Loki's diversion of the hook records is per data folder (its own test binary: the hooks are process-wide).
use heimdall_journal::{hook, images::NoImages, JournalRead, MemJournal, Query};
use std::sync::Arc;
use std::time::Duration;

#[test]
fn a_diversion_takes_only_the_installed_journals_own_data_folder_and_ends_when_switched_back() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let main = Arc::new(MemJournal::default());
    let private = Arc::new(MemJournal::default());
    assert!(hook::install_for(Some(&data), main.clone(), Arc::new(NoImages)));
    // Another data folder's Loki (a test's, another profile's) never moves this journal's records.
    let other = dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    hook::divert(&other, Some((private.clone(), Arc::new(NoImages))));
    hook::typed("a", "for Heimdall");
    // This folder's Loki on air: its records go to Loki's journal.
    hook::divert(&data, Some((private.clone(), Arc::new(NoImages))));
    assert!(hook::diverting(&data));
    hook::typed("b", "for Loki");
    hook::heard("h1", 0, "mic", "User", "heard for Loki", true);
    // Review 23 Nov (item 9): Heimdall's own records stay his while Loki is on air: his thread's capture, task notices,
    // a wake and its reply.
    hook::record(heimdall_journal::Record::now(heimdall_journal::Kind::AgentMessage, "agent", "Heimdall's thread capture"));
    hook::notice("t3:th:run:done", "outbox", "Heimdall's task result");
    hook::wake("w1", "Heimdall's wake", "");
    hook::spoken("s1", "Heimdall's wake reply", "en", "mac");
    hook::divert(&data, None);
    hook::divert(&other, None);
    assert!(!hook::diverting(&data) && !hook::diverting(&other));
    hook::typed("c", "Heimdall again");
    assert!(hook::flush(Duration::from_secs(5)));
    let texts = |j: &MemJournal| j.query(&Query::default()).unwrap().into_iter().map(|r| r.text).collect::<Vec<_>>();
    assert_eq!(texts(&main), ["for Heimdall", "Heimdall's thread capture", "Heimdall's task result", "Heimdall's wake", "Heimdall's wake reply", "Heimdall again"]);
    assert_eq!(texts(&private), ["for Loki", "heard for Loki"]);
}
