//! Only a decoded screen sample has a known capture wall time. Keep that provenance
//! on the image block (text labels are reformatted) and bind it to the saved bytes.
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub const CAPTURE: &str = "heimdall/screenCaptureWallNs";
pub const END: &str = "heimdall/screenEndWallNs";
type Span = (u64, u64);

pub fn capture(tool: &str, item: &serde_json::Value) -> Option<Span> {
    if !matches!(tool, "screen_frames" | "look" | "timeline_search") {
        return None;
    }
    let clock = |key: &str| {
        let raw = item["_meta"][key].as_str()?;
        raw.parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && n.to_string() == raw)
    };
    let start = clock(CAPTURE)?;
    let end = clock(END)?;
    (start < end).then_some((start, end))
}

// Same half-open coverage as archive::forget::plan, on the wall clock.
fn overlaps((start, end): Span, windows: &[Span]) -> bool {
    windows.iter().any(|&(from, to)| start < to && end > from)
}

// The CLI and app are separate processes. Lock the range log itself, outside
// images/ so relay teardown cannot drop the fence. Never rotate its inode.
fn fence(data: &Path) -> io::Result<File> {
    let dir = data.join("emergency");
    fs::create_dir_all(&dir)?;
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::Error::other("invalid relay directory"));
    }
    let path = dir.join("screen-forgets.v1");
    if path.symlink_metadata().is_ok_and(|m| !m.is_file()) {
        return Err(io::Error::other("invalid relay range log"));
    }
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

fn ranges(file: &mut File) -> io::Result<Vec<(u64, u64)>> {
    let mut text = String::new();
    file.rewind()?;
    file.read_to_string(&mut text)?;
    let bad = || io::Error::other("invalid relay forget range");
    if !text.is_empty() && !text.ends_with('\n') {
        return Err(bad());
    }
    text.lines()
        .map(|line| {
            let (a, b) = line.split_once(' ').ok_or_else(bad)?;
            let a = a.parse::<u64>().map_err(|_| bad())?;
            let b = b.parse::<u64>().map_err(|_| bad())?;
            if a >= b {
                return Err(bad());
            }
            Ok((a, b))
        })
        .collect()
}

fn name(at: u64, end: Option<u64>, base: &str, mut bytes: impl Read) -> io::Result<String> {
    let mut hash = Sha256::new();
    hash.update(at.to_be_bytes());
    let prefix = if let Some(end) = end {
        hash.update(end.to_be_bytes());
        format!("screen.v2.{at}.{end}")
    } else {
        format!("screen.v1.{at}")
    };
    hash.update(base.as_bytes());
    hash.update([0]);
    io::copy(&mut bytes, &mut hash)?;
    Ok(format!("{prefix}.{:x}.{base}", hash.finalize()))
}

// A crash can leave any prefix of the bytes. Bind the private staging name
// to the actual file before writing even one byte. Replacements, symlinks
// and lookalike names are never swept. All staging runs under the range lock.
const STAGE: &str = ".relay-stage-v1.";
fn stage_name(m: &fs::Metadata) -> io::Result<String> {
    let born = m
        .created()?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?;
    Ok(format!(
        "{STAGE}{}.{}.{}",
        m.dev(),
        m.ino(),
        born.as_nanos()
    ))
}

fn recover(parent: &Path) -> io::Result<()> {
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        if !name.as_encoded_bytes().starts_with(STAGE.as_bytes()) {
            continue;
        }
        let m = entry.path().symlink_metadata()?;
        if m.is_file() && name == std::ffi::OsStr::new(&stage_name(&m)?) {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn stage(parent: &Path) -> io::Result<(File, PathBuf)> {
    // A crash before unlinking the seed leaves only an empty file.
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let seed = parent.join(format!(".relay-empty-{}-{nonce}", std::process::id()));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&seed)?;
    let path = file
        .metadata()
        .and_then(|m| stage_name(&m))
        .and_then(|name| {
            let path = parent.join(name);
            fs::hard_link(&seed, &path)?;
            Ok(path)
        });
    fs::remove_file(seed)?;
    let path = path?;
    File::open(parent)?.sync_all()?;
    Ok((file, path))
}

pub fn publish(
    data: &Path,
    base: &str,
    bytes: &[u8],
    span: Option<Span>,
) -> io::Result<Option<PathBuf>> {
    if !base.starts_with("cli-")
        || base.contains('/')
        || span.is_some_and(|(a, b)| a == 0 || a >= b)
    {
        return Err(io::Error::other("invalid relay frame"));
    }
    let mut guard = fence(data)?;
    let parent = data.join("emergency");
    recover(&parent)?;
    let filename = if let Some((start, end)) = span {
        if overlaps((start, end), &ranges(&mut guard)?) {
            return Ok(None);
        }
        name(start, Some(end), base, bytes)?
    } else {
        base.to_owned()
    };
    let dir = data.join("emergency/images");
    fs::create_dir_all(&dir)?;
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::Error::other("invalid relay image directory"));
    }
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let path = dir.join(filename);
    let (mut file, staged) = stage(&parent)?;
    // Link only a complete file, atomically and without replacing a destination.
    let result = file
        .write_all(bytes)
        .and_then(|_| file.sync_all())
        .and_then(|_| fs::hard_link(&staged, &path));
    recover(&parent)?;
    result?;
    Ok(Some(path))
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Count {
    pub matched: usize,
    pub unknown: usize,
}

fn provenance(path: &Path) -> io::Result<Option<(Span, bool)>> {
    let Some(file) = path.file_name().and_then(|s| s.to_str()) else {
        return Ok(None);
    };
    let parse = || {
        let (version, rest) = file.strip_prefix("screen.")?.split_once('.')?;
        let (at, rest) = rest.split_once('.')?;
        let at = at.parse::<u64>().ok()?;
        // Older files prove just the capture instant.
        let (end, rest) = match version {
            "v1" => (None, rest),
            "v2" => {
                let (end, rest) = rest.split_once('.')?;
                (Some(end.parse::<u64>().ok()?), rest)
            }
            _ => return None,
        };
        let until = end.unwrap_or(at.saturating_add(1));
        let (_, base) = rest.split_once('.')?;
        (at > 0 && until > at && base.starts_with("cli-")).then_some((at, end, until, base))
    };
    let Some((at, end, until, base)) = parse() else {
        return Ok(None);
    };
    Ok((name(at, end, base, File::open(path)?)? == file).then_some(((at, until), end.is_some())))
}

pub fn forget(data: &Path, start: u64, end: u64, dry: bool) -> io::Result<Count> {
    forget_ranges(data, &[(start, end)], dry)
}

pub fn forget_ranges(data: &Path, windows: &[(u64, u64)], dry: bool) -> io::Result<Count> {
    let mut count = Count::default();
    if windows.is_empty() && (dry || !data.join("emergency").try_exists()?) {
        return Ok(count);
    }
    if windows.iter().any(|(a, b)| a >= b) {
        return Err(io::Error::other("invalid relay forget range"));
    }
    let dir = data.join("emergency/images");
    // A preview never creates a directory, log or tombstone.
    let _guard = if dry {
        let parent = data.join("emergency");
        if !parent.try_exists()? {
            return Ok(count);
        }
        if !parent.symlink_metadata()?.is_dir() {
            return Err(io::Error::other("invalid relay directory"));
        }
        let path = parent.join("screen-forgets.v1");
        if path.try_exists()? {
            if !path.symlink_metadata()?.is_file() {
                return Err(io::Error::other("invalid relay range log"));
            }
            let file = File::open(path)?;
            file.lock_shared()?;
            Some(file)
        } else {
            None
        }
    } else {
        let mut file = fence(data)?;
        recover(&data.join("emergency"))?;
        if windows.is_empty() {
            return Ok(count);
        }
        // A crash can split an append. Complete only a prefix of a range
        // supplied by the catalogue. Never discard unknown tombstones or
        // let image publication resume on a malformed log.
        let mut bytes = Vec::new();
        file.rewind()?;
        file.read_to_end(&mut bytes)?;
        let tail = bytes.rsplit(|b| *b == b'\n').next().unwrap_or_default();
        if !tail.is_empty() {
            let line = windows.iter().map(|(a,b)| format!("{a} {b}\n"))
                .find(|line| line.as_bytes().starts_with(tail))
                .ok_or_else(|| io::Error::other("unmatched incomplete relay range"))?;
            file.write_all(&line.as_bytes()[tail.len()..])?;
            file.sync_all()?;
        }
        let mut known: std::collections::HashSet<_> = ranges(&mut file)?.into_iter().collect();
        for &(start, end) in windows {
            if known.insert((start, end)) {
                file.write_all(format!("{start} {end}\n").as_bytes())?;
            }
        }
        file.sync_all()?;
        Some(file)
    };
    if !dir.try_exists()? {
        return Ok(count);
    }
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::Error::other("invalid relay image directory"));
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let path = entry.path();
        let Some((span, has_end)) = provenance(&path)? else {
            count.unknown += 1;
            continue;
        };
        if overlaps(span, windows) {
            if !dry {
                fs::remove_file(path)?;
            }
            count.matched += 1;
        } else if !has_end && windows.iter().any(|&(from, _)| span.0 < from) {
            // A legacy start before the cut cannot prove when the frame ended.
            count.unknown += 1;
        }
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn torn_range_blocks_publication_until_catalogue_replay() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path();
        let path = publish(data, "cli-before.png", b"fixture", Some((100, 200))).unwrap().unwrap();
        forget(data, 10, 20, false).unwrap();
        let mut file = fence(data).unwrap();
        file.write_all(b"150 1").unwrap();
        drop(file);
        assert!(publish(data, "cli-after.png", b"fixture", Some((100, 200))).is_err());
        assert!(forget(data, 50, 60, false).is_err());
        assert!(path.exists());
        assert_eq!(forget(data, 150, 160, false).unwrap().matched, 1);
        assert!(!path.exists());
        assert_eq!(ranges(&mut fence(data).unwrap()).unwrap(), [(10,20),(150,160)]);
        assert!(publish(data, "cli-after.png", b"fixture", Some((100, 200))).unwrap().is_none());
    }

    #[test]
    fn delayed_cli_frames_follow_individual_samples_and_ignore_text() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path();
        let at = 1_760_000_000_000_000_123u64;
        let frame = |t: u64| json!({"type":"image","mimeType":"image/png","data":"AQID","_meta":{(CAPTURE):t.to_string(),(END):(t+1).to_string()}});
        let answer = json!({"content":[
            {"type":"text","text":"capture 12:00"},frame(at-1),frame(at),frame(at+1),
            {"type":"image","mimeType":"image/png","data":"AQID"},
            {"type":"image","mimeType":"image/png","data":"AQID","_meta":{(CAPTURE):"bad"}}
        ]});
        let saved = crate::save_answer(data, "timeline_search", "cli-1-2", &answer).unwrap();
        let paths: Vec<_> = saved
            .lines()
            .filter_map(|s| s.strip_prefix("Image: "))
            .map(PathBuf::from)
            .collect();
        assert_eq!(paths.len(), 5);
        let count = Count {
            matched: 1,
            unknown: 2,
        };
        assert_eq!(forget(data, at, at + 1, true).unwrap(), count);
        assert!(paths.iter().all(|p| p.exists()));
        assert_eq!(forget(data, at, at + 1, false).unwrap(), count);
        for (i, p) in paths.iter().enumerate() {
            assert_eq!(p.exists(), i != 1);
        }
        assert_eq!(forget(data, at, at + 1, false).unwrap().matched, 0);
        let late = json!({"content":[frame(at)]});
        for tool in ["look", "screen_frames", "timeline_search"] {
            let result = crate::save_answer(data, tool, "cli-3-4", &late).unwrap();
            assert!(result.contains("omitted") && !result.contains("Image:"));
        }
        assert_eq!(capture("computer", &frame(at)), None);
    }

    #[test]
    fn coverage_matches_archive_for_spanning_and_touching_samples() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path();
        let spans = [(1, 10), (1, 11), (1, 30), (10, 20), (19, 30), (20, 30)];
        let save = |span| publish(data, "cli-1-2-0.png", b"same pixels", Some(span)).unwrap();
        let paths = spans.map(|span| save(span).unwrap());
        for dry in [true, false] {
            assert_eq!(
                forget(data, 10, 20, dry).unwrap(),
                Count {
                    matched: 4,
                    unknown: 0
                }
            );
            for (i, p) in paths.iter().enumerate() {
                assert_eq!(p.exists(), dry || i == 0 || i == 5);
            }
        }
        for span in &spans[1..5] {
            assert!(save(*span).is_none());
        }
        // Changing only the asserted end invalidates the digest.
        let changed = paths[0].with_file_name(
            paths[0]
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .replacen(".1.10.", ".1.11.", 1),
        );
        fs::copy(&paths[0], &changed).unwrap();
        assert_eq!(
            forget(data, 10, 20, false).unwrap(),
            Count {
                matched: 0,
                unknown: 1
            }
        );
        assert!(changed.exists());
    }

    #[test]
    fn recovery_removes_interrupted_stage_only_and_preserves_published_link() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path();
        let parent = data.join("emergency");
        let guard = fence(data).unwrap();
        let (mut f, partial) = stage(&parent).unwrap();
        f.write_all(b"prefix").unwrap();
        drop(f);
        let (replaced, other) = stage(&parent).unwrap();
        let replacement = parent.join("replacement");
        fs::write(&replacement, b"unrelated").unwrap();
        fs::rename(replacement, &other).unwrap();
        drop(replaced);
        let link = parent.join(".relay-stage-v1.link");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        drop(guard);
        assert_eq!(forget(data, 1, 2, true).unwrap(), Count::default());
        assert!(partial.exists());
        forget_ranges(data, &[], false).unwrap();
        assert!(!partial.exists());
        assert_eq!(fs::read(&other).unwrap(), b"unrelated");
        assert!(link.is_symlink());

        let path = publish(data, "cli-1-2-0.png", b"complete", Some((1, 5)))
            .unwrap()
            .unwrap();
        let staged = parent.join(stage_name(&path.metadata().unwrap()).unwrap());
        fs::hard_link(&path, &staged).unwrap();
        forget(data, 5, 6, false).unwrap();
        assert!(!staged.exists());
        assert_eq!(fs::read(&path).unwrap(), b"complete");
        assert_eq!(forget(data, 4, 5, false).unwrap().matched, 1);
        assert!(!path.exists());
    }

    #[test]
    fn interrupted_stage_recovered_before_next_publish_and_collision_never_clobbers() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path();
        let parent = data.join("emergency");
        let guard = fence(data).unwrap();
        let (mut file, path) = stage(&parent).unwrap();
        file.write_all(b"prefix").unwrap();
        drop(file);
        drop(guard);
        let saved = publish(data, "cli-1-2-0.png", b"first", None)
            .unwrap()
            .unwrap();
        assert!(!path.exists());
        assert!(publish(data, "cli-1-2-0.png", b"second", None).is_err());
        assert_eq!(fs::read(saved).unwrap(), b"first");
        assert!(!fs::read_dir(parent).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .as_encoded_bytes()
            .starts_with(STAGE.as_bytes())));
    }

    #[test]
    fn legacy_digest_proves_only_a_point_and_invalid_spans_are_unknown() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path();
        let dir = data.join("emergency/images");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name(8, None, "cli-1-2-0.png", &b"old"[..]).unwrap());
        fs::write(&path, b"old").unwrap();
        assert_eq!(forget(data, 7, 8, false).unwrap(), Count::default());
        for dry in [true, false] {
            assert_eq!(forget(data, 9, 10, dry).unwrap(), Count { matched: 0, unknown: 1 });
            assert_eq!(fs::read(&path).unwrap(), b"old");
        }
        assert_eq!(forget(data, 8, 9, false).unwrap().matched, 1);
        for end in ["7", "8", "09", "bad"] {
            assert_eq!(
                capture("look", &json!({"_meta":{(CAPTURE):"8",(END):end}})),
                None
            );
        }
    }

    #[test]
    fn preview_is_read_only_and_replacements_are_preserved() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path();
        assert_eq!(forget(data, 1, 3, true).unwrap(), Count::default());
        assert!(!data.join("emergency").exists());
        let p = publish(data, "cli-1-2-0.png", b"old", Some((1, 2)))
            .unwrap()
            .unwrap();
        fs::write(&p, b"unrelated").unwrap();
        let other = p.with_file_name("screen.v1.1.fake.cli-1-2-0.png");
        fs::write(&other, b"other").unwrap();
        std::os::unix::fs::symlink(&p, p.with_file_name("link")).unwrap();
        assert_eq!(
            forget(data, 1, 3, false).unwrap(),
            Count {
                matched: 0,
                unknown: 2
            }
        );
        assert_eq!(fs::read(p).unwrap(), b"unrelated");
        assert_eq!(fs::read(other).unwrap(), b"other");
    }

    #[test]
    fn recovery_keeps_gaps_inside_one_journal_millisecond() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path();
        let gap = publish(data, "cli-1-2-0.png", b"gap", Some((11, 12)))
            .unwrap()
            .unwrap();
        let windows = [(10, 11), (12, 13)];
        assert_eq!(
            forget_ranges(data, &windows, false).unwrap(),
            Count::default()
        );
        assert!(gap.exists());
        for at in [10, 12] {
            assert!(publish(data, "cli-1-3-0.png", b"late", Some((at, at + 1)))
                .unwrap()
                .is_none());
        }
    }

    #[test]
    fn racing_publish_and_forget_leave_no_frame_even_in_a_new_profile() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path();
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|s| {
            let writer = s.spawn(|| {
                barrier.wait();
                publish(data, "cli-1-2-0.png", b"frame", Some((10, 11))).unwrap()
            });
            barrier.wait();
            let count = forget(data, 10, 11, false).unwrap();
            let published = writer.join().unwrap();
            assert_eq!(count.matched, usize::from(published.is_some()));
            assert!(published.is_none_or(|path| !path.exists()));
        });
        assert!(publish(data, "cli-2-3-0.png", b"new copy", Some((10, 11)))
            .unwrap()
            .is_none());
    }
}
