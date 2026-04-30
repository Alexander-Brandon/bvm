//! Writing files safely: folders only the user can open, and saves that
//! never leave a file cut short.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Creates `dir` and any missing folders above it, each only the user can
/// open (`0700`). Folders already
/// there are left as they are.
pub fn private_dir(dir: &Path) -> io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

/// Makes mmte's state folder, and the folders in it, private to the user:
/// they hold undo history, which keeps text since deleted. For folders made
/// before mmte made them private.
pub fn secure_state_dir(dir: &Path) {
    let private = |d: &Path| {
        if let Ok(m) = fs::symlink_metadata(d) {
            if m.is_dir() && m.permissions().mode() & 0o077 != 0 {
                let _ = fs::set_permissions(d, fs::Permissions::from_mode(0o700));
            }
        }
    };
    private(dir);
    if let Ok(entries) = fs::read_dir(dir) {
        for e in entries.flatten() {
            private(&e.path());
        }
    }
}

/// When a file was last changed, and its size: what [`changed_since`] compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    modified: SystemTime,
    len: u64,
}

impl Stamp {
    /// For keeping it: seconds, nanoseconds and the length.
    pub fn to_numbers(self) -> [u64; 3] {
        let t = self.modified.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
        [t.as_secs(), u64::from(t.subsec_nanos()), self.len]
    }

    pub fn from_numbers(v: &serde_json::Value) -> Option<Stamp> {
        let n = |i: usize| v.get(i)?.as_u64();
        let since = std::time::Duration::new(n(0)?, u32::try_from(n(1)?).ok().filter(|n| *n < 1_000_000_000)?);
        Some(Stamp {
            modified: SystemTime::UNIX_EPOCH.checked_add(since)?,
            len: n(2)?,
        })
    }
}

/// The file's stamp now; `None` when there's no file.
pub fn stamp(path: &Path) -> Option<Stamp> {
    let m = fs::metadata(path).ok()?;
    Some(Stamp {
        modified: m.modified().ok()?,
        len: m.len(),
    })
}

/// Whether the file at `path` changed since `then` was taken: written,
/// replaced or created. A file deleted since doesn't count.
pub fn changed_since(path: &Path, then: Option<Stamp>) -> bool {
    match (stamp(path), then) {
        (None, _) => false,
        (Some(now), Some(then)) => now != then,
        (Some(_), None) => true,
    }
}

/// Whether there is a file at `path` that its permissions keep from being changed.
/// Replacing it, as [`write_file`] does, would work all the same.
pub fn read_only(path: &Path) -> bool {
    let Ok(m) = fs::metadata(path) else { return false };
    if m.permissions().mode() & 0o222 == 0 {
        // Also for root, who may write to it.
        return true;
    }
    let Ok(name) = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str())) else {
        return false;
    };
    // SAFETY: `name` ends in a NUL and lives through the call.
    unsafe { libc::access(name.as_ptr(), libc::W_OK) != 0 }
}

/// Writes `bytes` to `path` so that a crash, a full disk or a killed process
/// leaves either the old file or the new one, never half of one: into a new
/// file beside it, flushed to disk, then renamed over it.
///
/// The new file gets the old one's permissions and group. A symlink is
/// followed, so the file it points to is replaced, not the link. Where
/// replacing would lose something (a file owned by someone else, one with
/// other hard links, or a folder mmte can't create files in) the file is
/// written in place instead, as before.
pub fn write_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with(path, |f| f.write_all(bytes))
}

/// Invoke the writer once, after choosing the destination and before syncing.
pub(crate) fn write_with<T>(path: &Path, write: impl FnOnce(&mut fs::File) -> io::Result<T>) -> io::Result<T> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let old = fs::metadata(&target).ok();
    if old.as_ref().is_some_and(|m| m.nlink() > 1) {
        return write_in_place(&target, write);
    }
    let mode = old.as_ref().map_or(0o666, |m| m.permissions().mode() & 0o7777);
    let tmp = temp_beside(&target);
    let mut f = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)
    {
        Ok(f) => f,
        Err(_) => return write_in_place(&target, write),
    };
    let fail = |e: io::Error| {
        let _ = fs::remove_file(&tmp);
        e
    };
    if let Some(old) = &old {
        let new = f.metadata().map_err(fail)?;
        if new.uid() != old.uid() {
            drop(f);
            let _ = fs::remove_file(&tmp);
            return write_in_place(&target, write);
        }
        if new.gid() != old.gid() && std::os::unix::fs::fchown(&f, None, Some(old.gid())).is_err() {
            drop(f);
            let _ = fs::remove_file(&tmp);
            return write_in_place(&target, write);
        }
        // The mode asked for above lost what the umask takes; the old file's wins.
        f.set_permissions(fs::Permissions::from_mode(mode)).map_err(fail)?;
    }
    let result = write(&mut f).map_err(fail)?;
    f.sync_all().map_err(fail)?;
    drop(f);
    fs::rename(&tmp, &target).map_err(fail)?;
    // The rename itself survives a crash once the folder is flushed too.
    if let Some(dir) = target.parent() {
        if let Ok(d) = fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    Ok(result)
}

fn write_in_place<T>(path: &Path, write: impl FnOnce(&mut fs::File) -> io::Result<T>) -> io::Result<T> {
    let mut f = fs::File::create(path)?;
    let result = write(&mut f)?;
    f.sync_all()?;
    Ok(result)
}

/// `.name.mmte-<pid>.tmp` beside `path`, hidden, and one per mmte running.
fn temp_beside(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!(".{name}.mmte-{}.tmp", std::process::id()))
}

/// mmte's folder in `base`, which holds everyone's config or state. mmte was called bvm
/// before: a folder from then goes on being used, until there is one by the new name.
pub fn own_folder(base: &Path) -> PathBuf {
    let (new, old) = (base.join("mmte"), base.join("bvm"));
    if !new.exists() && old.is_dir() { old } else { new }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mmte-fsutil-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_folder_from_when_mmte_was_bvm_is_used_until_there_is_a_new_one() {
        let base = scratch("own-folder");
        assert_eq!(own_folder(&base), base.join("mmte"));
        fs::create_dir(base.join("bvm")).unwrap();
        assert_eq!(own_folder(&base), base.join("bvm"));
        fs::create_dir(base.join("mmte")).unwrap();
        assert_eq!(own_folder(&base), base.join("mmte"));
        fs::remove_dir_all(&base).unwrap();
    }

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn failed_stream_leaves_original_file_and_removes_temporary_file() {
        let dir = scratch("failed-stream");
        let path = dir.join("file");
        fs::write(&path, "original").unwrap();
        let result: io::Result<()> = write_with(&path, |f| {
            f.write_all(b"partial")?;
            Err(io::Error::other("write failed"))
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert!(!temp_beside(&path).exists());
    }

    #[test]
    fn writes_replace_and_keep_permissions() {
        let dir = scratch("write");
        let f = dir.join("secret.env");
        fs::write(&f, "old\n").unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o600)).unwrap();
        let before = fs::metadata(&f).unwrap().ino();
        write_file(&f, b"new\n").unwrap();
        assert_eq!(fs::read_to_string(&f).unwrap(), "new\n");
        assert_eq!(mode(&f), 0o600);
        assert_ne!(fs::metadata(&f).unwrap().ino(), before, "a new file renamed over it");
        // Nothing left beside it.
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

        // A new file.
        write_file(&dir.join("fresh.txt"), b"x").unwrap();
        assert_eq!(fs::read_to_string(dir.join("fresh.txt")).unwrap(), "x");
    }

    #[test]
    fn symlinks_and_hard_links_are_kept() {
        let dir = scratch("links");
        let real = dir.join("real.txt");
        fs::write(&real, "a").unwrap();
        let link = dir.join("link.txt");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        write_file(&link, b"b").unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(&real).unwrap(), "b");

        let hard = dir.join("hard.txt");
        fs::hard_link(&real, &hard).unwrap();
        write_file(&hard, b"c").unwrap();
        assert_eq!(fs::read_to_string(&real).unwrap(), "c", "written in place");
    }

    #[test]
    fn private_folders_and_stamps() {
        let dir = scratch("private");
        let state = dir.join("a/b");
        private_dir(&state).unwrap();
        assert_eq!(mode(&state), 0o700);
        assert_eq!(mode(&dir.join("a")), 0o700);

        let open = dir.join("open");
        fs::create_dir_all(open.join("undo")).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(open.join("undo"), fs::Permissions::from_mode(0o755)).unwrap();
        secure_state_dir(&open);
        assert_eq!((mode(&open), mode(&open.join("undo"))), (0o700, 0o700));

        let f = dir.join("f.txt");
        assert!(!changed_since(&f, None), "no file either time");
        fs::write(&f, "1").unwrap();
        assert!(changed_since(&f, None), "created since");
        let s = stamp(&f);
        assert!(!changed_since(&f, s));
        fs::write(&f, "22").unwrap();
        assert!(changed_since(&f, s));
        fs::remove_file(&f).unwrap();
        assert!(!changed_since(&f, s), "deleted since: writing just puts it back");
    }
}
