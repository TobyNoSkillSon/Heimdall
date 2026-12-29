//! The relay's private copies of phone attachment images (audit, phone7 relay: in relay-only builds the relay never
//! ends, so copies in `<data>/emergency/images` stayed for good).
//!
//! - Which images: a phone attachment turn's, by exact provenance, never by bytes alone (review 14 Dec: an in-memory
//!   mark by bytes was lost on a restart, and a Mac message with identical bytes was taken for the phone's). Before the
//!   endpoint hands a turn over (`remote::attachments::compose_turn`), it writes a record for the relay input the turn
//!   becomes: kind `typed`, the phone's exact turn id (the delivery's id, so the input's id), and every image's sha256
//!   in order. The relay copies an image privately only when the record for its exact input (kind, id and all its
//!   images in order) names that image's position, and only for an input of Toby's (`typed`, or a fold, `held`). A
//!   fold of held inputs into one message (`fold_held`, the network's `held_message`) writes its own record, each
//!   position carried from the input it came from (`carry`). Identical bytes in any other input (a Mac message, a
//!   notch drop, a fold position that came from one) match no record: that image keeps the old folder and lifetime.
//! - No valid record, yet the input shows a phone drop (fail closed, privacy review 14 Dec: a missing, damaged, linked
//!   or expired record, a fold whose record was not written, or held input replayed after `MARK_KEEP` put the phone's
//!   images in the kept-for-good `images` folder): every image of a `typed` or `held` input whose text carries the
//!   endpoint's own files block (`[Phone attachments: N]`) and an `- image:` line naming a file at the endpoint's own
//!   upload path (`<data>/phone-attachments/<pairing>/<turn>/f/<file>/<name>`, `phone_drop_shown`) is copied
//!   privately. This only ever shortens a lifetime: such text never overrides a valid record, so a Mac image with the
//!   phone's bytes in a recorded fold stays ordinary, and text that merely imitates the block costs its images their
//!   long lifetime, nothing more.
//! - Records: `<data>/emergency/phone-image-marks`, a real 0700 folder this user owns. A record's name is a plain
//!   (unkeyed, domain-separated) SHA-256 of the input (kind, id, image digests), its content one `1` or `0` per image:
//!   no words, no id, no image and no plain image digest are stored. Unkeyed, the name hides nothing from whoever
//!   already holds the turn id and the image bytes; it is a lookup key, not a secret. A `typed` record is all `1`s and
//!   a fold's names at least one `1`; another mask is damaged (its `1`s stay private, the rest go by the text), and
//!   one that is not a mask proves nothing. On disk they hold across a
//!   restart and through the relay's saved held input (`held.json`) for `MARK_KEEP`; past it they are ignored and
//!   swept.
//! - Where copies go: `<data>/emergency/phone-images`, a real folder this user owns, mode 0700 (a wider one is
//!   narrowed; a link, a file or a folder someone else owns there is refused and no copy is made). Each copy, like
//!   each record, is a new 0600 file written beside its name and renamed over it, so nothing is ever written through a
//!   link or into another file's inode.
//! - How long: the phone endpoint's attachment sweep (`remote::attachments::sweep`, at start and every
//!   `SWEEP_EVERY`) and every new copy remove copies older than `KEEP`, so none outlives 24 hours while the endpoint
//!   runs. The relay's end removes them all, as it did (records stay: held input kept for the next start needs them).
//!   Only regular files this user owns directly in these folders are removed; links, folders and anything elsewhere
//!   are never touched or followed. Nothing in `images`, the phone's uploads or the originals is touched here.
use agent::{emergency::Relayed, protocol::Attachment};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

/// The copies' folder name under `<data>/emergency`.
pub(crate) const DIR: &str = "phone-images";
/// The records' folder name under `<data>/emergency`.
pub(crate) const MARKS_DIR: &str = "phone-image-marks";
/// The oldest a copy may be at a sweep: with the sweep every `SWEEP_EVERY`, every copy is gone within 24 hours.
pub(crate) const KEEP: Duration = Duration::from_secs(24 * 3600 - 2 * crate::remote::attachments::SWEEP_EVERY.as_secs());
/// How long a record proves a phone turn's images: longer than the endpoint's own claim (24 h), because the relay can
/// keep input over an outage and a restart; the copy made from it still lives at most `KEEP`.
pub(crate) const MARK_KEEP: Duration = Duration::from_secs(7 * 24 * 3600);
/// The most images one record names (a fold of many held inputs).
const MASK_MAX: usize = 4096;
/// The kinds an image may be a phone attachment's in: Toby's typed input, or a fold of held inputs.
fn kind_ok(kind: &str) -> bool { matches!(kind, "typed" | "held") }

fn digest(bytes: &[u8]) -> [u8; 32] { Sha256::digest(bytes).into() }
fn uid() -> u32 { unsafe { libc::geteuid() } }
fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

/// A record's name: the input's kind, exact id and its images in order, as a plain SHA-256 (no key; never stored as
/// they are).
fn key(kind: &str, id: &str, images: &[Attachment]) -> String {
    let mut h = Sha256::new();
    h.update(b"heimdall-phone-image-origin-v1\0");
    for part in [kind.as_bytes(), id.as_bytes()] {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part);
    }
    h.update((images.len() as u64).to_le_bytes());
    for image in images { h.update(digest(&image.bytes)); }
    hex(&h.finalize())
}

/// The copies' folder (`data` is Heimdall's data folder, the endpoint's too).
pub(crate) fn dir(data: &Path) -> PathBuf { data.join(agent::emergency::DIR).join(DIR) }
/// The records' folder.
pub(crate) fn marks_dir(data: &Path) -> PathBuf { data.join(agent::emergency::DIR).join(MARKS_DIR) }

/// `d`, checked: a real folder (never a link) this user owns, opened without following a link and narrowed to 0700
/// through that handle. Made first (its parent too) when `create`.
fn checked_at(d: PathBuf, create: bool) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    if create {
        if let Some(parent) = d.parent() { std::fs::create_dir_all(parent)?; }
        match std::fs::DirBuilder::new().mode(0o700).create(&d) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY).open(&d)?;
    let m = f.metadata()?;
    if !m.file_type().is_dir() || m.uid() != uid() { return Err(std::io::Error::other("not an owned folder")); }
    if m.mode() & 0o777 != 0o700 { f.set_permissions(std::fs::Permissions::from_mode(0o700))?; }
    Ok(d)
}
/// The copies' folder, checked.
fn checked(data: &Path, create: bool) -> std::io::Result<PathBuf> { checked_at(dir(data), create) }

/// `bytes` written whole as `name` in the checked folder `d` (0600, a new file renamed over the name; a folder there
/// is never replaced).
fn write_in(d: &Path, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_nanos());
    let tmp = d.join(format!(".{name}.{}.{n}.tmp", std::process::id()));
    let out = d.join(name);
    let written = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        if std::fs::symlink_metadata(&out).is_ok_and(|m| m.file_type().is_dir()) { return Err(std::io::Error::other("a folder holds the name")); }
        std::fs::rename(&tmp, &out)
    })();
    if written.is_err() { let _ = std::fs::remove_file(&tmp); }
    written.map(|()| out)
}

/// One input's record: `mask` (one per image) under the input's key. Written only when some image is the phone's.
fn record(data: &Path, kind: &str, id: &str, images: &[Attachment], mask: &[bool]) -> std::io::Result<()> {
    if !kind_ok(kind) || mask.len() != images.len() || images.len() > MASK_MAX { return Err(std::io::Error::other("not a recordable input")); }
    if !mask.contains(&true) { return Ok(()); }
    let d = checked_at(marks_dir(data), true)?;
    sweep_in(&d, MARK_KEEP);
    let text: String = mask.iter().map(|&p| if p { '1' } else { '0' }).collect();
    write_in(&d, &key(kind, id, images), text.as_bytes()).map(drop)
}

/// The endpoint composed `images` for the phone attachment turn `turn` (its exact id, the delivery's and the relay
/// input's): recorded before the turn is handed over. Nothing to record without images.
pub(crate) fn record_turn(data: &Path, turn: &str, images: &[Attachment]) -> std::io::Result<()> {
    if images.is_empty() { return Ok(()); }
    record(data, "typed", turn, images, &vec![true; images.len()])
}

/// Which of `r`'s images are a phone attachment's, by position. The record for its exact kind, id and images (in
/// order), while young and whole, decides. Without one (none, an old one, a link, a foreign or damaged file), every
/// image is the phone's when the text shows a phone drop (`phone_drop_shown`: fail closed, to a day's private copy),
/// else all are ordinary. A kind not Toby's input is all ordinary.
pub(crate) fn origins(data: &Path, r: &Relayed) -> Vec<bool> {
    if r.images.is_empty() || !kind_ok(&r.kind) { return vec![false; r.images.len()]; }
    match recorded(data, r) {
        Some((mask, true)) => mask,
        // A record whose mask cannot be whole (a `typed` one with a `0`, a fold's with no `1`): the positions it names
        // stay the phone's, the rest go by the text, so damage never makes a copy longer-lived.
        Some((mask, false)) => {
            let shown = phone_drop_shown(data, &r.text);
            mask.into_iter().map(|p| p || shown).collect()
        }
        None => vec![phone_drop_shown(data, &r.text); r.images.len()],
    }
}

/// The record for `r`'s exact kind, id and images, if it is readable: a young regular file this user owns, read
/// without following a link, one `1`/`0` per image; with whether it is whole (all `1`s for `typed`, which
/// `record_turn` alone writes; at least one `1` for a fold, as `record` writes no record without one).
fn recorded(data: &Path, r: &Relayed) -> Option<(Vec<bool>, bool)> {
    if r.images.len() > MASK_MAX { return None; }
    let d = checked_at(marks_dir(data), false).ok()?;
    let mut f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(d.join(key(&r.kind, &r.id, &r.images))).ok()?;
    let m = f.metadata().ok()?;
    if !m.file_type().is_file() || m.uid() != uid() || m.len() != r.images.len() as u64 { return None; }
    if m.modified().ok().and_then(|t| t.elapsed().ok()).is_none_or(|age| age >= MARK_KEEP) { return None; }
    let mut text = Vec::with_capacity(r.images.len());
    std::io::Read::by_ref(&mut f).take(MASK_MAX as u64 + 1).read_to_end(&mut text).ok()?;
    if text.len() != r.images.len() { return None; }
    let mask: Vec<bool> = text.iter().map(|&b| match b { b'1' => Some(true), b'0' => Some(false), _ => None }).collect::<Option<_>>()?;
    let whole = if r.kind == "typed" { mask.iter().all(|&p| p) } else { mask.contains(&true) };
    Some((mask, whole))
}

/// The endpoint's files block opener (remote/attachments.rs `MARK`; `compose` writes it, the phone's own words never
/// carry it, `neutral`).
const BLOCK: &str = "[Phone attachments: ";
/// The phone endpoint's upload store under the data folder (remote/attachment_store.rs `DIR`).
const UPLOADS: &str = "phone-attachments";

/// Whether `text` shows a phone attachment turn as the endpoint composed it (`remote::attachments::compose`): its
/// files block (`[Phone attachments: N]`) and an image line naming a finished upload at the store's own path,
/// `- image: <data>/phone-attachments/<64 hex pairing>/<turn uuid>/f/<file uuid>/<name> (…`. Only ever used to make a
/// copy shorter-lived, never to grant a long lifetime: it holds after the record is gone (the store's files go after a
/// day, the text is all that is left).
pub(crate) fn phone_drop_shown(data: &Path, text: &str) -> bool {
    let block = text.match_indices(BLOCK).any(|(i, _)| {
        let rest = &text[i + BLOCK.len()..];
        rest.split_once(']').is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    });
    if !block { return false; }
    let root = format!("{}/", data.join(UPLOADS).display());
    let id = |s: &str| s.len() == 36 && uuid::Uuid::try_parse(s).is_ok() && !s.bytes().any(|b| b.is_ascii_uppercase());
    text.lines().filter_map(|l| l.strip_prefix("- image: ")?.strip_prefix(root.as_str())).any(|rest| {
        let mut seg = rest.splitn(5, '/');
        let (Some(pairing), Some(turn), Some(f), Some(file), Some(name)) = (seg.next(), seg.next(), seg.next(), seg.next(), seg.next()) else { return false };
        pairing.len() == 64 && pairing.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && id(turn) && f == "f" && id(file) && !name.is_empty() && !name.starts_with(' ')
    })
}

/// A fold of held inputs: `into` carries `parts`' images, in their order (`fold_held`, `held_message`). Its record
/// takes each position's origin from the part it came from (`origins`: a part's own record, else its text's fail-closed
/// sign); nothing is written unless `into`'s images are exactly the parts' images in order and one of them is the
/// phone's. A fold left without a record (a mismatch, a write that failed) falls to its own text, which carries every
/// part's: any phone drop in it makes all its images private (said in the log).
pub(crate) fn carry(data: &Path, parts: &[Relayed], into: &Relayed) {
    if into.images.is_empty() || !kind_ok(&into.kind) { return; }
    let from: Vec<&Attachment> = parts.iter().flat_map(|r| r.images.iter()).collect();
    if from.len() != into.images.len() || from.iter().zip(&into.images).any(|(a, b)| a.bytes != b.bytes) {
        eprintln!("emergency: a fold's images are not its inputs' in order; no record, its text decides (a phone drop in it makes all private)");
        return;
    }
    let mask: Vec<bool> = parts.iter().flat_map(|r| origins(data, r)).collect();
    if let Err(e) = record(data, &into.kind, &into.id, &into.images, &mask) {
        eprintln!("emergency: a fold's phone images were not recorded ({e}); its text decides (a phone drop in it makes all private)");
    }
}

/// The extension a media type gives a copy: only an image type named here (the whole type, case ignored), anything
/// else `png` (the endpoint converts every image to a PNG; a crafted type never picks a name).
pub(crate) fn ext(media_type: &str) -> &'static str {
    match media_type.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" | "image/pjpeg" => "jpeg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/heic" => "heic",
        "image/heif" => "heif",
        "image/tiff" => "tiff",
        "image/bmp" => "bmp",
        _ => "png",
    }
}

/// A plain file name: no separator, not hidden, not `.`/`..`.
fn plain(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// One copy written whole as `name` in the checked folder (0600, a new file renamed over the name; a folder there is
/// never replaced). Old copies go first.
pub(crate) fn write(data: &Path, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    if !plain(name) { return Err(std::io::Error::other("not a plain name")); }
    let d = checked(data, true)?;
    sweep_in(&d, KEEP);
    write_in(&d, name, bytes)
}

/// Files older than `keep` go: regular files this user owns directly in the folder; nothing else is touched.
fn sweep_in(d: &Path, keep: Duration) {
    let Ok(entries) = std::fs::read_dir(d) else { return };
    for e in entries.flatten() {
        let p = e.path();
        let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
        if !m.file_type().is_file() || m.uid() != uid() { continue; }
        let old = m.modified().ok().and_then(|t| t.elapsed().ok()).is_none_or(|age| age >= keep);
        if old { let _ = std::fs::remove_file(&p); }
    }
}

/// The sweep's turn (phone endpoint cadence): copies past `KEEP` and records past `MARK_KEEP` go. A missing folder, a
/// link or a folder that is not this user's is left alone.
pub(crate) fn sweep(data: &Path) {
    if let Ok(d) = checked(data, false) { sweep_in(&d, KEEP); }
    if let Ok(d) = checked_at(marks_dir(data), false) { sweep_in(&d, MARK_KEEP); }
}

/// The relay ended: every copy goes (as the old folder did), with the sweep's own care. Records stay for held input
/// kept for the next start; they age out with the sweep.
pub(crate) fn clear(data: &Path) {
    if let Ok(d) = checked(data, false) { sweep_in(&d, Duration::ZERO); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::time::SystemTime;

    const TURN: &str = "7f1c2a90-3b5d-4e2a-9c11-0a7e5d3c2b10";
    fn png(seed: u8) -> Attachment { Attachment { media_type: "image/png".into(), bytes: vec![0x89, b'P', b'N', b'G', seed, seed.wrapping_mul(7), 0xA5, 0x5A] } }
    fn input(id: &str, kind: &str, images: Vec<Attachment>) -> Relayed { Relayed { id: id.into(), kind: kind.into(), text: "look".into(), images } }
    fn age(p: &Path, by: Duration) {
        std::fs::File::options().write(true).open(p).unwrap().set_modified(SystemTime::now() - by).unwrap();
    }
    fn mode(p: &Path) -> u32 { std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777 }
    fn records(data: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(marks_dir(data)).map(|r| r.flatten().map(|e| e.path()).collect()).unwrap_or_default()
    }

    #[test]
    fn only_the_recorded_turns_images_in_tobys_inputs_are_phone_images() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (png(201), png(202));
        record_turn(t.path(), TURN, &[a.clone(), b.clone()]).unwrap();
        assert_eq!(origins(t.path(), &input(TURN, "typed", vec![a.clone(), b.clone()])), [true, true]);
        // The same bytes anywhere else are ordinary: another id (a Mac message, a notch drop), another kind, another
        // order, one more or one fewer image.
        assert_eq!(origins(t.path(), &input("0b3e9d41-7c2f-4a8e-b6d0-5f1e2c9a7d33", "typed", vec![a.clone(), b.clone()])), [false, false]);
        assert_eq!(origins(t.path(), &input(&TURN.to_uppercase(), "typed", vec![a.clone(), b.clone()])), [false, false], "the exact id only");
        for kind in ["wake", "result", "event", "stop", "held"] {
            assert_eq!(origins(t.path(), &input(TURN, kind, vec![a.clone(), b.clone()])), [false, false], "{kind}");
        }
        assert_eq!(origins(t.path(), &input(TURN, "typed", vec![b.clone(), a.clone()])), [false, false]);
        assert_eq!(origins(t.path(), &input(TURN, "typed", vec![a.clone()])), [false]);
        assert_eq!(origins(t.path(), &input(TURN, "typed", vec![a.clone(), b.clone(), png(203)])), [false, false, false]);
        // Nothing of the turn, the words or an image is stored: a plain SHA-256 name and a mask.
        let recs = records(t.path());
        assert_eq!(recs.len(), 1);
        let name = recs[0].file_name().unwrap().to_str().unwrap().to_owned();
        assert!(name.len() == 64 && name.bytes().all(|c| c.is_ascii_hexdigit()), "{name}");
        assert!(!name.contains(&hex(&digest(&a.bytes))) && !name.contains(TURN));
        assert_eq!(std::fs::read(&recs[0]).unwrap(), b"11");
        assert_eq!(mode(&recs[0]), 0o600);
        assert_eq!(mode(&marks_dir(t.path())), 0o700);
        // No images: nothing recorded, no folder made.
        let empty = tempfile::tempdir().unwrap();
        record_turn(empty.path(), TURN, &[]).unwrap();
        assert!(!marks_dir(empty.path()).exists());
    }

    /// Review 14 Dec: the marks were in memory, so a restart lost them. Records are read from disk on every check, so
    /// a new process (here: nothing kept between calls) still knows the phone's images, until they are old.
    #[test]
    fn a_record_outlives_the_process_and_an_old_one_is_ignored_and_swept() {
        let t = tempfile::tempdir().unwrap();
        let a = png(204);
        record_turn(t.path(), TURN, std::slice::from_ref(&a)).unwrap();
        let restored: Relayed = serde_json::from_value(serde_json::to_value(input(TURN, "typed", vec![a.clone()])).unwrap()).unwrap();
        assert_eq!(origins(t.path(), &restored), [true], "as the saved held input comes back after a restart");
        let rec = records(t.path()).pop().unwrap();
        age(&rec, MARK_KEEP - Duration::from_secs(3600));
        sweep(t.path());
        assert_eq!(origins(t.path(), &restored), [true], "young enough");
        age(&rec, MARK_KEEP + Duration::from_secs(60));
        assert_eq!(origins(t.path(), &restored), [false], "too old to prove anything");
        sweep(t.path());
        assert!(!rec.exists(), "swept");
        // The relay's end leaves records (held input kept for the next start needs them).
        record_turn(t.path(), TURN, std::slice::from_ref(&a)).unwrap();
        clear(t.path());
        assert_eq!(origins(t.path(), &restored), [true]);
    }

    #[test]
    fn a_fold_carries_each_images_origin_and_identical_mac_bytes_stay_ordinary() {
        let t = tempfile::tempdir().unwrap();
        let (p0, p1) = (png(205), png(206));
        record_turn(t.path(), TURN, &[p0.clone(), p1.clone()]).unwrap();
        // A Mac message whose image has the phone's first image's exact bytes, held before the phone turn.
        let mac = input("4a1d6c3e-2b9f-4e70-8a15-93c0d2e7f681", "typed", vec![p0.clone()]);
        let phone = input(TURN, "typed", vec![p0.clone(), p1.clone()]);
        let wake = input("w1", "wake", vec![]);
        let parts = vec![mac.clone(), wake.clone(), phone.clone()];
        let folded = crate::emergency::fold_held(parts.clone(), &Default::default(), &Default::default());
        assert_eq!(folded.len(), 1);
        let f = &folded[0];
        assert_eq!((f.id.as_str(), f.kind.as_str(), f.images.len()), (TURN, "held", 3));
        assert_eq!(origins(t.path(), f), [false, false, false], "no record for the fold yet");
        carry(t.path(), &parts, f);
        assert_eq!(origins(t.path(), f), [false, true, true], "the Mac's identical bytes stay ordinary");
        // The parts keep their own records.
        assert_eq!(origins(t.path(), &phone), [true, true]);
        assert_eq!(origins(t.path(), &mac), [false]);
        // A fold of the fold and a later input carries the positions again.
        let later = input("c0ffee00-0000-4000-8000-000000000001", "typed", vec![png(207)]);
        let again = crate::emergency::fold_held(vec![f.clone(), later.clone()], &Default::default(), &Default::default());
        carry(t.path(), &[f.clone(), later.clone()], &again[0]);
        assert_eq!(origins(t.path(), &again[0]), [false, true, true, false]);
        // A fold whose images are not its parts' in order records nothing.
        let mut wrong = again[0].clone();
        wrong.id = "c0ffee00-0000-4000-8000-000000000002".into();
        wrong.images.swap(1, 2); // the phone's two images (positions 0 and 1 hold identical bytes)
        carry(t.path(), &[f.clone(), later], &wrong);
        assert_eq!(origins(t.path(), &wrong), [false, false, false, false]);
        // A fold with no phone image writes no record.
        let before = records(t.path()).len();
        let plain_fold = crate::emergency::fold_held(vec![mac.clone(), input("t2", "typed", vec![png(208)])], &Default::default(), &Default::default());
        carry(t.path(), &[mac, input("t2", "typed", vec![png(208)])], &plain_fold[0]);
        assert_eq!(records(t.path()).len(), before);
    }

    #[test]
    fn records_never_follow_a_link_and_a_foreign_or_malformed_record_proves_nothing() {
        let t = tempfile::tempdir().unwrap();
        let a = png(209);
        let phone = input(TURN, "typed", vec![a.clone()]);
        // A linked records folder: no record is written through it, nothing there is read or swept.
        let elsewhere = t.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("keep"), b"user data").unwrap();
        age(&elsewhere.join("keep"), MARK_KEEP + Duration::from_secs(60));
        std::fs::create_dir_all(t.path().join(agent::emergency::DIR)).unwrap();
        symlink(&elsewhere, marks_dir(t.path())).unwrap();
        assert!(record_turn(t.path(), TURN, std::slice::from_ref(&a)).is_err(), "no record through a linked folder");
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 1);
        sweep(t.path());
        assert_eq!(std::fs::read(elsewhere.join("keep")).unwrap(), b"user data");
        assert_eq!(origins(t.path(), &phone), [false]);
        std::fs::remove_file(marks_dir(t.path())).unwrap();
        // A link at a record's name is never read; writing replaces the link, never its target.
        record_turn(t.path(), TURN, std::slice::from_ref(&a)).unwrap();
        let rec = records(t.path()).pop().unwrap();
        let target = t.path().join("target");
        std::fs::write(&target, b"1").unwrap();
        std::fs::remove_file(&rec).unwrap();
        symlink(&target, &rec).unwrap();
        assert_eq!(origins(t.path(), &phone), [false], "a link at the record proves nothing");
        record_turn(t.path(), TURN, std::slice::from_ref(&a)).unwrap();
        assert!(std::fs::symlink_metadata(&rec).unwrap().file_type().is_file());
        assert_eq!(std::fs::read(&target).unwrap(), b"1");
        assert_eq!(origins(t.path(), &phone), [true]);
        // A malformed record proves nothing.
        for bad in [&b"x"[..], b"", b"11", b"2"] {
            std::fs::write(&rec, bad).unwrap();
            assert_eq!(origins(t.path(), &phone), [false], "{bad:?}");
        }
    }

    /// A pairing's folder name in the store (64 hex) and a file's id (lowercase UUID), as the store names them.
    const PAIRING: &str = "3c9a1f0e8b7d6c5a4f3e2d1c0b9a8f7e6d5c4b3a2f1e0d9c8b7a6f5e4d3c2b1a";
    const FILE: &str = "00000000-0000-4000-8000-000000000001";
    const MAC: &str = "4a1d6c3e-2b9f-4e70-8a15-93c0d2e7f681";
    /// A phone attachment turn as the endpoint composes it (`compose`) and the bridge hands it over (`send_dropped`'s
    /// envelope): one real PNG uploaded at the store's own path for `turn`.
    #[cfg(feature = "phone")]
    fn phone_turn(data: &Path, turn: &str, seed: u8) -> (String, Vec<Attachment>) {
        let dir = data.join(UPLOADS).join(PAIRING).join(turn).join("f").join(FILE);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(format!("IMG_10{seed:02}.PNG"));
        image::RgbImage::from_pixel(2 + seed as u32 % 5, 3, image::Rgb([seed, 90, 200])).save_with_format(&p, image::ImageFormat::Png).unwrap();
        let (text, images) = crate::remote::attachments::compose("look", &[p]);
        assert_eq!(images.len(), 1, "{text}");
        (format!("[Heimdall typed message]\n{text}"), images)
    }
    fn mac(images: Vec<Attachment>) -> Relayed { Relayed { id: MAC.into(), kind: "typed".into(), text: "[Heimdall typed message]\nthe Mac's picture".into(), images } }

    /// Privacy review 14 Dec: a missing, expired, damaged or linked record sent a phone drop's image to the shared
    /// folder, kept until the relay ends (never, in relay-only builds). Without a valid record the endpoint's own block
    /// and upload path make every image of Toby's input private; the same bytes in a Mac message stay ordinary.
    #[test]
    #[cfg(feature = "phone")]
    fn a_phone_drop_with_no_valid_record_goes_private_by_its_text() {
        let t = tempfile::tempdir().unwrap();
        let (text, images) = phone_turn(t.path(), TURN, 1);
        assert!(phone_drop_shown(t.path(), &text), "{text}");
        let phone = Relayed { id: TURN.into(), kind: "typed".into(), text: text.clone(), images: images.clone() };
        assert_eq!(origins(t.path(), &phone), [true], "never recorded, or the records folder lost");
        record_turn(t.path(), TURN, &images).unwrap();
        assert_eq!(origins(t.path(), &phone), [true]);
        let rec = records(t.path()).pop().unwrap();
        age(&rec, MARK_KEEP + Duration::from_secs(60));
        assert_eq!(origins(t.path(), &phone), [true], "expired: held input replayed past a week");
        for bad in [&b"x"[..], b"", b"0", b"11", b"2"] {
            std::fs::write(&rec, bad).unwrap();
            assert_eq!(origins(t.path(), &phone), [true], "damaged: {bad:?}");
        }
        std::fs::remove_file(&rec).unwrap();
        let target = t.path().join("target");
        std::fs::write(&target, b"0").unwrap();
        symlink(&target, &rec).unwrap();
        assert_eq!(origins(t.path(), &phone), [true], "a link at the record");
        // Not Toby's input, or a Mac message with the identical image and no block: ordinary, as before.
        for kind in ["wake", "result", "event", "stop"] {
            assert_eq!(origins(t.path(), &Relayed { kind: kind.into(), ..phone.clone() }), [false], "{kind}");
        }
        assert_eq!(origins(t.path(), &mac(images.clone())), [false]);
        // A damaged typed mask keeps the positions it names even with no block (damage never lengthens a lifetime).
        let (a, b) = (png(211), png(212));
        let plain = input(MAC, "typed", vec![a.clone(), b.clone()]);
        record_turn(t.path(), MAC, &[a, b]).unwrap();
        let rec = records(t.path()).into_iter().find(|p| std::fs::read(p).is_ok_and(|c| c == b"11")).unwrap();
        std::fs::write(&rec, b"10").unwrap();
        assert_eq!(origins(t.path(), &plain), [true, false]);
    }

    /// The agent re-files a phone turn queued while the relay held it as `<turn>:held` (agent `hold_input_replacing`:
    /// kind `typed`, its words and images exactly as queued). The endpoint's record names `<turn>` alone, so the
    /// re-filed input has no record: its text decides and its image goes private. A Mac message re-filed the same way
    /// with the phone's bytes stays ordinary, and a fold of both carries each position; with the fold's record lost,
    /// the fold's text makes all of it private.
    #[test]
    #[cfg(feature = "phone")]
    fn a_turn_the_agent_refiled_as_held_goes_private_by_its_text() {
        let t = tempfile::tempdir().unwrap();
        let (text, images) = phone_turn(t.path(), TURN, 3);
        record_turn(t.path(), TURN, &images).unwrap();
        let refiled = Relayed { id: format!("{TURN}:held"), kind: "typed".into(), text, images: images.clone() };
        assert!(recorded(t.path(), &refiled).is_none(), "the record names the turn's own id only");
        assert_eq!(origins(t.path(), &refiled), [true], "by its text");
        let mac_held = Relayed { id: format!("{MAC}:held"), ..mac(images.clone()) };
        assert_eq!(origins(t.path(), &mac_held), [false], "a re-filed Mac message stays ordinary");
        let parts = vec![mac_held, refiled.clone()];
        let f = crate::emergency::fold_held(parts.clone(), &Default::default(), &Default::default()).remove(0);
        assert_eq!((f.id.as_str(), f.kind.as_str(), f.images.len()), (refiled.id.as_str(), "held", 2));
        carry(t.path(), &parts, &f);
        assert_eq!(origins(t.path(), &f), [false, true], "the fold's record: the Mac's position ordinary, the phone's private");
        std::fs::remove_dir_all(marks_dir(t.path())).unwrap();
        assert_eq!(origins(t.path(), &f), [true, true], "the fold's record lost: its text, all private");
    }

    /// The sign is the endpoint's own: its block opener with a count, and an image line naming a finished upload under
    /// this data folder's store (pairing, turn, `f`, file, name). Anything looser is no sign.
    #[test]
    fn the_sign_is_the_endpoints_own_block_and_upload_path_only() {
        let t = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let store = t.path().join(UPLOADS);
        let line = |path: String| format!("[Phone attachments: 1]\n- image: {path} (attached, 2×3, 1 KB)");
        let good = format!("{}/{PAIRING}/{TURN}/f/{FILE}/IMG_1001.PNG", store.display());
        assert!(phone_drop_shown(t.path(), &line(good.clone())));
        // In a fold the block may follow the input's header on its line; the image lines start their own.
        assert!(phone_drop_shown(t.path(), &format!("[Heimdall] 2 inputs …\n\n[Typed at 10:00] {}", line(good.clone()))));
        assert!(!phone_drop_shown(other.path(), &line(good.clone())), "another data folder's store");
        assert!(!phone_drop_shown(t.path(), &format!("- image: {good} (attached)")), "no block");
        assert!(!phone_drop_shown(t.path(), "[Phone attachments: 1]\n- document: x"), "no image line");
        for bad_block in ["[Phone attachments: ]", "[Phone attachments: x]", "(Phone attachments: 1)"] {
            assert!(!phone_drop_shown(t.path(), &format!("{bad_block}\n- image: {good} (attached)")), "{bad_block}");
        }
        for bad in [
            format!("{}/turn-1/IMG_1001.PNG", store.display()),
            format!("{}/{PAIRING}/{}/f/{FILE}/IMG_1001.PNG", store.display(), TURN.to_uppercase()),
            format!("{}/{}/{TURN}/f/{FILE}/IMG_1001.PNG", store.display(), &PAIRING[..63]),
            format!("{}/{PAIRING}/{TURN}/s/{FILE}/IMG_1001.PNG", store.display()),
            format!("{}/{PAIRING}/{TURN}/f/{FILE}/", store.display()),
            format!("{}/phone-attachments-sent/{PAIRING}/{TURN}/f/{FILE}/IMG_1001.PNG", t.path().display()),
            format!("/Users/someone/Desktop/{PAIRING}/{TURN}/f/{FILE}/IMG_1001.PNG"),
        ] {
            assert!(!phone_drop_shown(t.path(), &line(bad.clone())), "{bad}");
        }
        assert!(!phone_drop_shown(t.path(), &format!("[Phone attachments: 1]\n  - image: {good} (attached)")), "not a line of the block");
    }

    /// A fold's record decides when it is whole, so a Mac image with the phone's bytes stays ordinary even when the
    /// phone's own record was gone (its part counts by its text). A fold left without a valid record (the carry could
    /// not write, or a damaged one) falls to its text: all private.
    #[test]
    #[cfg(feature = "phone")]
    fn a_folds_whole_record_decides_and_a_failed_carry_falls_to_the_folds_text() {
        let t = tempfile::tempdir().unwrap();
        let (text, images) = phone_turn(t.path(), TURN, 2);
        let phone = Relayed { id: TURN.into(), kind: "typed".into(), text, images: images.clone() };
        let mac = mac(images.clone());
        let parts = vec![mac.clone(), phone.clone()];
        let f = crate::emergency::fold_held(parts.clone(), &Default::default(), &Default::default()).remove(0);
        assert_eq!((f.kind.as_str(), f.images.len()), ("held", 2));
        assert_eq!(origins(t.path(), &f), [true, true], "no record yet: the fold's text, all private");
        carry(t.path(), &parts, &f);
        assert_eq!(origins(t.path(), &f), [false, true], "the phone's part by its text, the Mac's identical bytes ordinary");
        let rec = records(t.path()).pop().unwrap();
        assert_eq!(std::fs::read(&rec).unwrap(), b"01");
        std::fs::write(&rec, b"00").unwrap();
        assert_eq!(origins(t.path(), &f), [true, true], "a fold record naming no phone image is damaged");
        // The carry could not write: a file stands where the records folder was.
        std::fs::remove_dir_all(marks_dir(t.path())).unwrap();
        std::fs::write(marks_dir(t.path()), b"").unwrap();
        carry(t.path(), &parts, &f);
        assert_eq!(origins(t.path(), &f), [true, true]);
        // A fold whose images are not its parts' in order records nothing either.
        std::fs::remove_file(marks_dir(t.path())).unwrap();
        let mut odd = f.clone();
        odd.images.push(png(214));
        carry(t.path(), &parts, &odd);
        assert!(records(t.path()).is_empty());
        assert_eq!(origins(t.path(), &odd), [true, true, true]);
        // A fold of Mac input alone keeps its ordinary images.
        let plain = crate::emergency::fold_held(vec![mac.clone(), input("c0ffee00-0000-4000-8000-000000000003", "typed", vec![png(213)])], &Default::default(), &Default::default()).remove(0);
        assert_eq!(origins(t.path(), &plain), [false, false]);
    }

    #[test]
    fn a_copy_is_0600_in_a_0700_folder_and_a_wider_folder_is_narrowed() {
        let t = tempfile::tempdir().unwrap();
        let p = write(t.path(), "abc-0.png", b"one").unwrap();
        assert_eq!(p, dir(t.path()).join("abc-0.png"));
        assert_eq!(std::fs::read(&p).unwrap(), b"one");
        assert_eq!(mode(&p), 0o600);
        assert_eq!(mode(&dir(t.path())), 0o700);
        std::fs::set_permissions(dir(t.path()), std::fs::Permissions::from_mode(0o755)).unwrap();
        let p = write(t.path(), "abc-0.png", b"two").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"two", "a retry replaces its copy");
        assert_eq!(mode(&dir(t.path())), 0o700);
        assert_eq!(std::fs::read_dir(dir(t.path())).unwrap().count(), 1, "no temporary file left");
        for bad in ["", ".hidden", "../x.png", "a/b.png", ".."] { assert!(write(t.path(), bad, b"x").is_err(), "{bad:?}"); }
    }

    #[test]
    fn a_linked_folder_is_refused_and_its_target_untouched() {
        let t = tempfile::tempdir().unwrap();
        let elsewhere = t.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("keep.png"), b"user data").unwrap();
        age(&elsewhere.join("keep.png"), Duration::from_secs(48 * 3600));
        std::fs::create_dir_all(t.path().join(agent::emergency::DIR)).unwrap();
        symlink(&elsewhere, dir(t.path())).unwrap();
        assert!(write(t.path(), "abc-0.png", b"x").is_err(), "no copy through a linked folder");
        sweep(t.path());
        clear(t.path());
        assert!(!elsewhere.join("abc-0.png").exists());
        assert_eq!(std::fs::read(elsewhere.join("keep.png")).unwrap(), b"user data", "the link's target is never swept");
        assert!(std::fs::symlink_metadata(dir(t.path())).unwrap().file_type().is_symlink(), "the link itself stays");
    }

    #[test]
    fn a_link_at_a_copys_name_is_replaced_never_written_through() {
        let t = tempfile::tempdir().unwrap();
        let target = t.path().join("target.txt");
        std::fs::write(&target, b"user data").unwrap();
        let d = checked(t.path(), true).unwrap();
        symlink(&target, d.join("abc-0.png")).unwrap();
        let p = write(t.path(), "abc-0.png", b"copy").unwrap();
        assert!(std::fs::symlink_metadata(&p).unwrap().file_type().is_file());
        assert_eq!(std::fs::read(&p).unwrap(), b"copy");
        assert_eq!(std::fs::read(&target).unwrap(), b"user data");
        std::fs::create_dir(d.join("abc-1.png")).unwrap();
        assert!(write(t.path(), "abc-1.png", b"copy").is_err(), "a folder at the name stays");
        assert!(d.join("abc-1.png").is_dir());
    }

    #[test]
    fn the_sweep_removes_only_old_owned_copies_and_the_end_removes_every_copy() {
        let t = tempfile::tempdir().unwrap();
        let young = write(t.path(), "y-0.png", b"y").unwrap();
        let old = write(t.path(), "o-0.png", b"o").unwrap();
        age(&old, KEEP + Duration::from_secs(60));
        let d = dir(t.path());
        // A link (to a file older than `KEEP`) and a folder in the copies' folder are never removed or followed.
        let outside = t.path().join("outside.png");
        std::fs::write(&outside, b"user data").unwrap();
        age(&outside, Duration::from_secs(48 * 3600));
        symlink(&outside, d.join("link-0.png")).unwrap();
        std::fs::create_dir(d.join("sub")).unwrap();
        // An ordinary relay image beside it is not this sweep's.
        let ordinary = t.path().join(agent::emergency::DIR).join("images").join("w1-0.png");
        std::fs::create_dir_all(ordinary.parent().unwrap()).unwrap();
        std::fs::write(&ordinary, b"ordinary").unwrap();
        age(&ordinary, Duration::from_secs(48 * 3600));
        sweep(t.path());
        assert!(young.exists() && !old.exists());
        assert!(std::fs::symlink_metadata(d.join("link-0.png")).is_ok() && outside.exists() && d.join("sub").is_dir());
        assert!(ordinary.exists(), "ordinary images keep their own lifetime");
        clear(t.path());
        assert!(!young.exists());
        assert!(std::fs::symlink_metadata(d.join("link-0.png")).is_ok() && outside.exists() && ordinary.exists());
        assert!(KEEP + crate::remote::attachments::SWEEP_EVERY < Duration::from_secs(24 * 3600), "gone within a day");
    }

    #[test]
    fn a_missing_folder_is_not_made_by_a_sweep() {
        let t = tempfile::tempdir().unwrap();
        sweep(t.path());
        clear(t.path());
        assert_eq!(origins(t.path(), &input(TURN, "typed", vec![png(210)])), [false]);
        assert!(!t.path().join(agent::emergency::DIR).exists());
    }

    #[test]
    fn extensions_are_plain() {
        assert_eq!(ext("image/png"), "png");
        assert_eq!(ext("image/jpeg"), "jpeg");
        assert_eq!(ext("image/svg+xml"), "png");
        assert_eq!(ext("image/../../x"), "png");
        assert_eq!(ext(""), "png");
        assert_eq!(ext("IMAGE/JPEG"), "jpeg");
        assert_eq!(ext("image/gif"), "gif");
        for crafted in ["x", "text/x", "image/x", "application/jpeg", "image/jpeg/../x", "image/png;name=a.sh", "jpeg"] {
            assert_eq!(ext(crafted), "png", "{crafted}");
        }
    }
}
