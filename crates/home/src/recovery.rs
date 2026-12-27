use super::*;
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::MetadataExt;

pub type DirectoryId = [u64; 2];

fn identify(path: &Path, result: io::Result<fs::Metadata>) -> Result<Option<DirectoryId>, String> {
    match result {
        Ok(md) if md.is_dir() => Ok(Some([md.dev(), md.ino()])),
        Ok(_) => Err(format!("{} is not a real directory.", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub(super) fn directory(path: &Path) -> Result<Option<DirectoryId>, String> {
    identify(path, fs::symlink_metadata(path))
}

pub(super) fn renamed(m: &Move, to: &Path) -> bool {
    m.source_id.is_some() && m.copy_id.is_none() && directory(to) == Ok(m.source_id)
}

pub(super) fn exclusive<T>(
    parent: &Path,
    create: impl Fn(&Path) -> io::Result<T>,
) -> Result<(PathBuf, T), String> {
    for index in 0..1024 {
        let path = parent.join(format!(".heimdall-temp-{}-{index}", std::process::id()));
        match create(&path) {
            Ok(value) => return Ok((path, value)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    Err("No free temporary name.".into())
}

pub(super) fn replace_link(path: &Path, target: &Path) -> Result<(), String> {
    let (tmp, ()) = exclusive(path.parent().ok_or("Missing link parent")?, |name| {
        std::os::unix::fs::symlink(target, name)
    })?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

// Compare raw names, kinds, link targets and file contents without following links.
fn verify(a: &Path, b: &Path) -> io::Result<()> {
    let mismatch = || io::Error::other(format!("Copy differs at {}", a.display()));
    let left = fs::symlink_metadata(a)?;
    let right = fs::symlink_metadata(b)?;
    if left.file_type() != right.file_type() {
        return Err(mismatch());
    }
    if left.is_dir() {
        let names = |p: &Path| {
            fs::read_dir(p)?
                .map(|e| e.map(|e| e.file_name()))
                .collect::<io::Result<std::collections::BTreeSet<_>>>()
        };
        let entries = names(a)?;
        if entries != names(b)? {
            return Err(mismatch());
        }
        for name in entries {
            verify(&a.join(&name), &b.join(&name))?;
        }
    } else if left.is_symlink() {
        if fs::read_link(a)?.as_os_str() != fs::read_link(b)?.as_os_str() {
            return Err(mismatch());
        }
    } else if left.is_file() {
        if left.len() != right.len() {
            return Err(mismatch());
        }
        let (mut x, mut y) = (fs::File::open(a)?, fs::File::open(b)?);
        let (mut buf, mut other) = (vec![0; 65536], vec![0; 65536]);
        loop {
            let n = x.read(&mut buf)?;
            y.read_exact(&mut other[..n])?;
            if buf[..n] != other[..n] {
                return Err(mismatch());
            }
            if n == 0 {
                break;
            }
        }
        if y.read(&mut other)? != 0 {
            return Err(mismatch());
        }
    } else {
        return Err(mismatch());
    }
    Ok(())
}

pub(super) fn apply_with(
    env: &Env,
    stat: impl Fn(&Path) -> io::Result<fs::Metadata>,
    volume: impl Fn(&Path) -> Option<u64>,
    commit: impl Fn(&Env, &Pointer) -> Result<(), String>,
) -> Result<Option<Applied>, String> {
    let Some(mut pointer) = checked_pointer(env)? else {
        return Ok(None);
    };
    let Some(mut m) = pointer.pending.clone() else {
        return Ok(None);
    };
    let to = m.to_home.join(dir_for(env));
    let home = m.to_home.clone();
    let done = || {
        commit(
            env,
            &Pointer {
                home: home.clone(),
                data: None,
                pending: None,
            },
        )
    };
    let source = identify(&m.from, stat(&m.from))?;
    let target = directory(&to)?;
    if source.is_none() {
        if m.fresh && m.source_id.is_none() && target.is_none() {
            done()?;
            return Ok(Some(Applied::Empty { to }));
        }
        if !renamed(&m, &to) {
            return Err("The original profile is unavailable.".into());
        }
        done()?;
        if m.leave_link {
            let _ = std::os::unix::fs::symlink(&to, &m.from);
        }
        repoint_legacy_link(env, &m.from, &to);
        return Ok(Some(Applied::Finished { to }));
    }
    if source != m.source_id || target == source {
        return Err("Profile identity changed.".into());
    }
    let same = volume(&m.from).ok_or("Source volume unavailable")?
        == volume(&m.to_home).ok_or("Destination volume unavailable")?;
    if let Some(id) = target {
        if m.copy_id == Some(id) && !same {
            verify(&m.from, &to).map_err(|e| e.to_string())?;
            done()?;
            repoint_legacy_link(env, &m.from, &to);
            return Ok(Some(Applied::Finished { to }));
        }
        if m.copy_id.is_some() {
            return Err("Destination does not match the recorded copy.".into());
        }
        if fs::read_dir(&to)
            .map_err(|e| e.to_string())?
            .next()
            .transpose()
            .map_err(|e| e.to_string())?
            .is_some()
        {
            if same && m.copy_id.is_none() {
                write_pointer(
                    env,
                    &Pointer {
                        pending: None,
                        ..pointer
                    },
                )?;
            }
            return Err(format!("{} is not empty; nothing was moved.", to.display()));
        }
        fs::remove_dir(&to).map_err(|e| e.to_string())?;
    }
    if same {
        if m.copy_id.is_some() {
            return Err("Copy volume changed.".into());
        }
        fs::rename(&m.from, &to).map_err(|e| e.to_string())?;
        done()?;
        if m.leave_link {
            let _ = std::os::unix::fs::symlink(&to, &m.from);
        }
        repoint_legacy_link(env, &m.from, &to);
        return Ok(Some(Applied::Renamed { from: m.from, to }));
    }

    let (stage, ()) = exclusive(&m.to_home, |path| fs::create_dir(path))?;
    let partial = stage.join("data");
    let result = (|| {
        let bytes = copy_tree(&m.from, &partial)?;
        verify(&m.from, &partial).map_err(|e| e.to_string())?;
        // Record this specific staged tree before publishing it. Rename preserves its identity.
        m.copy_id = Some(directory(&partial)?.ok_or("Missing staged copy")?);
        pointer.pending = Some(m.clone());
        write_pointer(env, &pointer)?;
        fs::rename(&partial, &to).map_err(|e| e.to_string())?;
        Ok::<_, String>(bytes)
    })();
    let _ = fs::remove_dir_all(&stage);
    let bytes = result?;
    if directory(&to)? != m.copy_id || directory(&m.from)? != source {
        return Err("Profile changed during copy.".into());
    }
    verify(&m.from, &to).map_err(|e| e.to_string())?;
    done()?;
    repoint_legacy_link(env, &m.from, &to);
    Ok(Some(Applied::Copied {
        from: m.from,
        to,
        bytes,
    }))
}
