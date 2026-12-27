//! ---- t3native ---- The switchover's Keychain handover (Toby, 21 Nov 17:14: "I want everything to be copied over… The
//! configurations should all be the same"): every secret the installed Heimdall keeps that Heimdall T3 uses goes under
//! Heimdall T3's own name, so nothing he set differs and Friends keep the same identity (no fresh invite).
//!
//! `Heimdall --import-installed-secrets`, run once by the switchover from `~/Applications/Heimdall T3.app` (the only
//! binary the Keychain crate lets ask), reads each old item itself (`keychain::read_other_app`: macOS shows its own
//! dialog once per item that exists, which Toby answers) and saves it under the new name in this app's own items, so
//! each app's signed binary touches only items it reads with macOS's consent and no value is ever written to disk or
//! printed. The report is one JSON line per item: what, the two names, whether it was there, and the SHA-256 of the
//! value (16 hex characters), never the value. `Heimdall --secrets-status` prints the same for Heimdall T3's own items
//! (no prompt: its own), which the switchover's verify compares with the import's report.
//!
//! The installed build (01c5144f) has no export command (its only secret-printing mode, `--provider-token`, serves the
//! API providers Heimdall T3 dropped), so it is never run or changed. Its API-provider items stay where they are: their
//! feature was dropped on purpose and they stay with the rollback. The one exception is the Anthropic API key: Friends'
//! guest answers friends' questions with it (`friends.rs`, `anthropic_key`), so without it every question went to Toby
//! (21 Nov round 2: "including friends").
//!
//! `--missing` takes only the items Heimdall T3 does not hold yet: its own names are checked first by an attribute-only
//! listing that opens nothing (`keychain::listed_unprompted`), and macOS asks only for the rest. A later item added
//! here (the Anthropic key) reaches a live install with one dialog.
use serde_json::json;
use sha2::{Digest, Sha256};

/// One secret: the installed Heimdall's item and Heimdall T3's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pair {
    pub what: &'static str,
    pub from: &'static str,
    pub to: &'static str,
    pub account: &'static str,
}

/// Every secret the installed Heimdall keeps that Heimdall T3 uses (`crates/keychain` notes; the installed names are
/// `git show 01c5144f`'s). The other provider keys and every Console sign-in ("Heimdall API provider: ChatGPT",
/// "OpenCode Go", "OpenAI-Compatible", "Anthropic-Compatible", "Own Engine", "anthropic-console") are not here: Heimdall
/// T3 has no built-in agent to use them, and its background jobs run on T3 (`Settings::t3native_normalize`). The
/// Anthropic key is the pasted key's item only (`agent::provider::api_key`: service "<edition> API provider:
/// Anthropic", account the provider id), the one Friends' guest reads.
pub const PAIRS: [Pair; 5] = [
    Pair { what: "Friends identity", from: "Heimdall friends identity", to: "Heimdall T3 friends identity", account: "endpoint-key" },
    Pair { what: "T3 Code pairing", from: "dev.heimdall.t3", to: "dev.heimdall.t3app.t3", account: "oauth" },
    Pair { what: "ElevenLabs key", from: "Heimdall API provider: ElevenLabs", to: "Heimdall T3 API provider: ElevenLabs", account: "elevenlabs" },
    Pair { what: "Own voice engine", from: "Heimdall voice provider: Own Engine", to: "Heimdall T3 voice provider: Own Engine", account: "own-voice" },
    Pair { what: "Anthropic API key", from: "Heimdall API provider: Anthropic", to: "Heimdall T3 API provider: Anthropic", account: "anthropic" },
];

/// Whether Heimdall T3 already holds an item under its own name, asked without opening it (`--missing`).
pub trait Own {
    fn present(&self, service: &str, account: &str) -> Result<bool, String>;
}
/// The login Keychain's attribute-only listing: no dialog, and this process's prompts stay on for the reads after it.
pub struct Listing;
impl Own for Listing {
    fn present(&self, service: &str, account: &str) -> Result<bool, String> {
        keychain::listed_unprompted(service, account).map_err(|e| e.to_string())
    }
}
/// A lab store answers by reading (a lab store never prompts).
impl Own for keychain::Store {
    fn present(&self, service: &str, account: &str) -> Result<bool, String> {
        self.read(service, account).map(|v| v.is_some()).map_err(|e| e.to_string())
    }
}

/// Where the old items are read from: the login Keychain with its dialog (the installed app), or a lab store.
pub trait Source {
    /// The item's value, `None` when it does not exist; an error is any refusal (Toby's Deny included).
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String>;
}
/// The login Keychain, asking (`keychain::read_other_app`).
pub struct Asking;
impl Source for Asking {
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
        keychain::read_other_app(service, account).map_err(|e| e.to_string())
    }
}
/// A lab's isolated store (`HEIMDALL_SECRET_STORE`): the old names are read from the same store.
pub struct Lab(pub keychain::Store);
impl Source for Lab {
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
        self.0.read(service, account).map_err(|e| e.to_string())
    }
}

/// The SHA-256 of a value, its first 16 hex characters: enough to compare two copies, nothing to recover the value.
pub fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// What happened to one pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// No old item: nothing to copy (the feature was never set up).
    Absent,
    /// Saved under the new name and read back equal.
    Copied(String),
    /// The new name already held the same value.
    Same(String),
    /// The new name holds another value (Heimdall T3 ran before the switch and made its own): left as it is unless
    /// `--replace`.
    Differs { old: String, new: String },
    /// `--missing`: Heimdall T3 already holds it, so the old item was not asked for (no dialog).
    Kept,
    Failed(String),
}

/// Copies every pair from `src` into `dst` (Heimdall T3's own store). The old items are all read first, then written:
/// on the installed app the first write turns Keychain prompts off for this process.
pub fn import(src: &dyn Source, dst: &keychain::Store, replace: bool) -> Vec<(Pair, Outcome)> {
    import_then(src, || dst.clone(), replace)
}
/// `import` with Heimdall T3's own store made only after every old item was read (`make`): on the installed app,
/// making it turns Keychain prompts off for the process.
pub fn import_then(src: &dyn Source, make: impl FnOnce() -> keychain::Store, replace: bool) -> Vec<(Pair, Outcome)> {
    run(src, None, make, replace)
}
/// `--missing`: only the pairs `own` does not hold yet are read (one dialog each) and copied; the rest are `Kept`. A
/// pair whose presence cannot be told is read like a missing one (the copy still never overwrites another value).
pub fn import_missing(src: &dyn Source, own: &dyn Own, make: impl FnOnce() -> keychain::Store) -> Vec<(Pair, Outcome)> {
    run(src, Some(own), make, false)
}
fn run(src: &dyn Source, own: Option<&dyn Own>, make: impl FnOnce() -> keychain::Store, replace: bool) -> Vec<(Pair, Outcome)> {
    // Presence first (it opens nothing), then every old read, then this app's own store.
    let held: Vec<bool> = PAIRS.iter().map(|p| own.is_some_and(|o| o.present(p.to, p.account).unwrap_or(false))).collect();
    let read: Vec<(Pair, Option<Result<Option<Vec<u8>>, String>>)> =
        PAIRS.iter().zip(&held).map(|(p, &held)| (*p, (!held).then(|| src.read(p.from, p.account)))).collect();
    let dst = &make();
    read.into_iter().map(|(p, old)| {
        let outcome = match old {
            None => Outcome::Kept,
            Some(Err(e)) => Outcome::Failed(format!("the installed Heimdall's item could not be read: {e}")),
            Some(Ok(None)) => Outcome::Absent,
            Some(Ok(Some(bytes))) => copy(dst, &p, &bytes, replace),
        };
        (p, outcome)
    }).collect()
}
fn copy(dst: &keychain::Store, p: &Pair, bytes: &[u8], replace: bool) -> Outcome {
    let want = digest(bytes);
    match dst.read(p.to, p.account) {
        Ok(Some(have)) if have == bytes => return Outcome::Same(want),
        Ok(Some(have)) if !replace => return Outcome::Differs { old: want, new: digest(&have) },
        Ok(_) => {}
        Err(e) => return Outcome::Failed(format!("Heimdall T3's own item could not be read: {e}")),
    }
    if let Err(e) = dst.write(p.to, p.account, p.to, bytes) { return Outcome::Failed(format!("not saved under {}: {e}", p.to)); }
    match dst.read(p.to, p.account) {
        Ok(Some(back)) if back == bytes => Outcome::Copied(want),
        Ok(_) => Outcome::Failed(format!("saved under {} but it did not read back the same", p.to)),
        Err(e) => Outcome::Failed(format!("saved under {} but it did not read back: {e}", p.to)),
    }
}

/// One report line: never a value.
pub fn line(p: &Pair, o: &Outcome) -> serde_json::Value {
    let (state, sha, note) = match o {
        Outcome::Absent => ("absent", None, None),
        Outcome::Copied(d) => ("copied", Some(d.clone()), None),
        Outcome::Same(d) => ("same", Some(d.clone()), None),
        Outcome::Differs { old, new } => ("differs", Some(old.clone()), Some(format!("Heimdall T3 already holds another value (sha256 {new}); left as it is, --replace takes the installed Heimdall's"))),
        Outcome::Kept => ("kept", None, Some("Heimdall T3 already holds it; not asked".to_owned())),
        Outcome::Failed(e) => ("failed", None, Some(e.clone())),
    };
    json!({"what": p.what, "from": p.from, "to": p.to, "account": p.account, "state": state, "sha256": sha, "note": note})
}

/// Heimdall T3's own items now: presence and digest per pair (`--secrets-status`).
pub fn status(dst: &keychain::Store) -> Vec<serde_json::Value> {
    PAIRS.iter().map(|p| match dst.read(p.to, p.account) {
        Ok(Some(b)) => json!({"what": p.what, "to": p.to, "account": p.account, "state": "present", "sha256": digest(&b)}),
        Ok(None) => json!({"what": p.what, "to": p.to, "account": p.account, "state": "absent", "sha256": null}),
        Err(e) => json!({"what": p.what, "to": p.to, "account": p.account, "state": "failed", "sha256": null, "note": e.to_string()}),
    }).collect()
}

/// `Heimdall --import-installed-secrets [--replace | --missing]` and `Heimdall --secrets-status`: `None` for any other
/// start. Exit 0 when every item is copied, the same, kept or absent; 1 when one failed or differs; 2 refused. Only the installed Heimdall T3 asks
/// the Keychain; a lab run sets `HEIMDALL_SECRET_STORE` to a lab folder (old and new names in the same store).
pub fn mode() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    let import_mode = args.iter().any(|a| a == "--import-installed-secrets");
    if !import_mode && !args.iter().any(|a| a == "--secrets-status") { return None; }
    if !crate::edition::COEXIST { eprintln!("only Heimdall (the t3 edition) takes the old personal Heimdall's secrets"); return Some(2); }
    let installed = keychain::installed_app();
    let lab = std::env::var(keychain::ENV).ok().filter(|v| std::path::Path::new(v).is_absolute());
    if !installed && lab.is_none() {
        eprintln!("refused: only the installed Heimdall (~/Applications/{}) reads the Keychain; a lab run sets {}=<lab folder>", keychain::APP_BUNDLE, keychain::ENV);
        return Some(2);
    }
    if !import_mode {
        for l in status(&keychain::store()) { println!("{l}"); }
        return Some(0);
    }
    let replace = args.iter().any(|a| a == "--replace");
    let missing = args.iter().any(|a| a == "--missing");
    if replace && missing { eprintln!("--replace and --missing do not go together: --missing never reads an item Heimdall T3 holds"); return Some(2); }
    // The old items are all asked for before this process makes its own store (that turns prompts off for good).
    let outcomes = match (installed, missing) {
        (true, true) => import_missing(&Asking, &Listing, keychain::store),
        (true, false) => import_then(&Asking, keychain::store, replace),
        (false, true) => { let dst = keychain::store(); import_missing(&Lab(dst.clone()), &dst, || dst.clone()) }
        (false, false) => { let dst = keychain::store(); import(&Lab(dst.clone()), &dst, replace) }
    };
    let mut ok = true;
    for (p, o) in &outcomes {
        ok &= matches!(o, Outcome::Absent | Outcome::Copied(_) | Outcome::Same(_) | Outcome::Kept);
        println!("{}", line(p, o));
    }
    Some(if ok { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// The installed Heimdall's items in a lab: a map, and every read counted (one dialog each on the real Keychain).
    #[derive(Default)]
    struct Old { items: Vec<(String, String, Vec<u8>)>, refuse: Option<String>, reads: Mutex<Vec<String>> }
    impl Source for Old {
        fn read(&self, s: &str, a: &str) -> Result<Option<Vec<u8>>, String> {
            self.reads.lock().unwrap().push(s.to_owned());
            if self.refuse.as_deref() == Some(s) { return Err("denied".into()); }
            Ok(self.items.iter().find(|(x, y, _)| x == s && y == a).map(|(_, _, v)| v.clone()))
        }
    }
    fn old(items: &[(&str, &str, &[u8])]) -> Old {
        Old { items: items.iter().map(|(s, a, v)| (s.to_string(), a.to_string(), v.to_vec())).collect(), ..Default::default() }
    }

    #[test]
    fn the_names_are_the_installed_and_t3_builds_own() {
        // The new names are exactly what Heimdall T3's features read.
        if crate::edition::COEXIST {
            assert_eq!(PAIRS[1].to, t3::client::KEYCHAIN_SERVICE);
            assert_eq!(PAIRS[2].to, crate::speech_voice::KEYCHAIN_SERVICE);
            assert_eq!(PAIRS[3].to, crate::own_voice::KEYCHAIN_SERVICE);
        }
        assert_eq!(PAIRS[2].account, ui::speech_voice::ELEVENLABS);
        // The Anthropic key is exactly the item `agent::provider::api_key` reads (Friends' guest): the provider's own
        // service in this edition, its id as the account; the personal name is the provider's without the edition.
        let anthropic = agent::provider::provider(agent::provider::ANTHROPIC).unwrap();
        assert_eq!(PAIRS[4].account, anthropic.id);
        if crate::edition::COEXIST { assert_eq!(PAIRS[4].to, anthropic.keychain_service); }
        assert_eq!(PAIRS[4].to.replacen("Heimdall T3 ", "Heimdall ", 1), PAIRS[4].from);
        // The old names: the personal edition's (the installed build is the personal edition).
        assert_eq!(PAIRS.map(|p| p.from), ["Heimdall friends identity", "dev.heimdall.t3", "Heimdall API provider: ElevenLabs", "Heimdall voice provider: Own Engine", "Heimdall API provider: Anthropic"]);
    }

    #[test]
    fn every_item_there_is_copied_under_the_new_name_and_nothing_prints_a_value() {
        let src = old(&[("Heimdall friends identity", "endpoint-key", b"ab12friendkey"), ("dev.heimdall.t3", "oauth", br#"{"token":"t3-secret"}"#), ("Heimdall API provider: ElevenLabs", "elevenlabs", b"sk_eleven")]);
        let dst = keychain::Store::memory();
        let out = import(&src, &dst, false);
        assert_eq!(out.iter().map(|(_, o)| std::mem::discriminant(o)).collect::<Vec<_>>(),
            [Outcome::Copied(String::new()), Outcome::Copied(String::new()), Outcome::Copied(String::new()), Outcome::Absent, Outcome::Absent].iter().map(std::mem::discriminant).collect::<Vec<_>>());
        assert_eq!(dst.read("Heimdall T3 friends identity", "endpoint-key").unwrap().unwrap(), b"ab12friendkey");
        assert_eq!(dst.read("dev.heimdall.t3app.t3", "oauth").unwrap().unwrap(), br#"{"token":"t3-secret"}"#);
        assert_eq!(dst.read("Heimdall T3 voice provider: Own Engine", "own-voice").unwrap(), None);
        // One read of each old item (one dialog each on the real Keychain), never of the new names.
        assert_eq!(src.reads.lock().unwrap().len(), 5);
        let report: String = out.iter().map(|(p, o)| line(p, o).to_string()).collect();
        for secret in ["ab12friendkey", "t3-secret", "sk_eleven"] { assert!(!report.contains(secret), "{report}"); }
        assert!(report.contains(&digest(b"ab12friendkey")));
        // Status reads the new names: the same digests.
        let st = status(&dst);
        assert_eq!(st[0]["sha256"], digest(b"ab12friendkey"));
        assert_eq!(st[3]["state"], "absent");
    }

    #[test]
    fn a_second_run_finds_the_same_values_and_a_different_one_is_left_unless_replaced() {
        let src = old(&[("Heimdall friends identity", "endpoint-key", b"old-key")]);
        let dst = keychain::Store::memory();
        assert!(matches!(import(&src, &dst, false)[0].1, Outcome::Copied(_)));
        assert!(matches!(import(&src, &dst, false)[0].1, Outcome::Same(_)), "idempotent");
        // Heimdall T3 started before the switch and made its own identity: kept, said, until --replace.
        dst.write("Heimdall T3 friends identity", "endpoint-key", "x", b"fresh-key").unwrap();
        assert!(matches!(import(&src, &dst, false)[0].1, Outcome::Differs { .. }));
        assert_eq!(dst.read("Heimdall T3 friends identity", "endpoint-key").unwrap().unwrap(), b"fresh-key");
        assert!(matches!(import(&src, &dst, true)[0].1, Outcome::Copied(_)));
        assert_eq!(dst.read("Heimdall T3 friends identity", "endpoint-key").unwrap().unwrap(), b"old-key");
    }

    /// Today's live install: the first handover took four items; the Anthropic key, added later, is taken alone.
    #[test]
    fn missing_asks_only_for_the_items_heimdall_t3_lacks_and_friends_then_read_the_key() {
        let src = old(&[("Heimdall friends identity", "endpoint-key", b"friend"), ("dev.heimdall.t3", "oauth", b"pair"),
            ("Heimdall API provider: ElevenLabs", "elevenlabs", b"sk_eleven"), ("Heimdall API provider: Anthropic", "anthropic", b"sk-ant-test-key")]);
        let dst = keychain::Store::memory();
        for (to, account, v) in [("Heimdall T3 friends identity", "endpoint-key", b"friend".as_slice()), ("dev.heimdall.t3app.t3", "oauth", b"pair"), ("Heimdall T3 API provider: ElevenLabs", "elevenlabs", b"sk_eleven")] {
            dst.write(to, account, to, v).unwrap();
        }
        let out = import_missing(&src, &dst, || dst.clone());
        // One dialog: the two items Heimdall T3 lacks are read (Own voice engine is absent in both), nothing else.
        assert_eq!(*src.reads.lock().unwrap(), ["Heimdall voice provider: Own Engine", "Heimdall API provider: Anthropic"]);
        assert!(matches!(out[0].1, Outcome::Kept) && matches!(out[1].1, Outcome::Kept) && matches!(out[2].1, Outcome::Kept));
        assert_eq!(out[3].1, Outcome::Absent);
        assert_eq!(out[4].1, Outcome::Copied(digest(b"sk-ant-test-key")));
        assert_eq!(line(&out[0].0, &out[0].1)["state"], "kept");
        assert!(!out.iter().map(|(p, o)| line(p, o).to_string()).collect::<String>().contains("sk-ant-test-key"));
        // A second run asks for nothing that is there now.
        let again = old(&[("Heimdall API provider: Anthropic", "anthropic", b"sk-ant-test-key")]);
        let out = import_missing(&again, &dst, || dst.clone());
        assert_eq!(*again.reads.lock().unwrap(), ["Heimdall voice provider: Own Engine"]);
        assert!(matches!(out[4].1, Outcome::Kept));
        // The key is where Friends' guest reads it: the Anthropic provider's item in this edition's store.
        if crate::edition::COEXIST {
            let p = agent::provider::provider(agent::provider::ANTHROPIC).unwrap();
            assert_eq!(dst.read(p.keychain_service, p.id).unwrap().unwrap(), b"sk-ant-test-key");
        }
    }

    #[test]
    fn a_denied_item_fails_alone_and_every_read_comes_before_any_write() {
        let mut src = old(&[("Heimdall friends identity", "endpoint-key", b"k"), ("dev.heimdall.t3", "oauth", b"o")]);
        src.refuse = Some("dev.heimdall.t3".into());
        let dst = keychain::Store::memory();
        let out = import(&src, &dst, false);
        assert!(matches!(out[0].1, Outcome::Copied(_)));
        assert!(matches!(&out[1].1, Outcome::Failed(e) if e.contains("denied")));
        assert_eq!(dst.read("dev.heimdall.t3app.t3", "oauth").unwrap(), None);
    }
}
