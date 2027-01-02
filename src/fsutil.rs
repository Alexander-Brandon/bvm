//! Writing files safely: folders only the user can open, and saves that
//! never leave a file cut short.

use std::fs;
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// How long to wait for another mmte that is saving in the same folder.
const LOCK_WAIT: Duration = Duration::from_secs(2);

/// Creates `dir` and any missing folders above it, each only the user can
/// open (`0700`). Folders already
/// there are left as they are.
pub fn private_dir(dir: &Path) -> io::Result<()> {
    if dir.is_dir() || dir.as_os_str().is_empty() {
        return Ok(());
    }
    if let Some(parent) = dir.parent() {
        private_dir(parent)?;
    }
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => sync_parent(dir),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => Ok(()),
        Err(e) => Err(e),
    }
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

/// What [`changed_since`] compares: when a file was last written, its size, and what
/// tells it from another with both the same, as `rsync` and restored backups leave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    modified: SystemTime,
    len: u64,
    /// Its inode, and when that last changed, which programs can't set. Not known for
    /// one kept by an older mmte.
    file: Option<(u64, i64, i64)>,
}

impl Stamp {
    fn of(m: &fs::Metadata) -> Option<Stamp> {
        Some(Stamp {
            modified: m.modified().ok()?,
            len: m.len(),
            file: Some((m.ino(), m.ctime(), m.ctime_nsec())),
        })
    }

    /// For keeping it: seconds, nanoseconds and the length, then the rest when known.
    pub fn to_numbers(self) -> Vec<u64> {
        let t = self.modified.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
        let mut all = vec![t.as_secs(), u64::from(t.subsec_nanos()), self.len];
        if let Some((inode, secs, nanos)) = self.file {
            all.extend([inode, secs as u64, nanos as u64]);
        }
        all
    }

    pub fn from_numbers(v: &serde_json::Value) -> Option<Stamp> {
        let n = |i: usize| v.get(i)?.as_u64();
        let since = std::time::Duration::new(n(0)?, u32::try_from(n(1)?).ok().filter(|n| *n < 1_000_000_000)?);
        let file = || Some((n(3)?, n(4)? as i64, n(5)? as i64));
        Some(Stamp {
            modified: SystemTime::UNIX_EPOCH.checked_add(since)?,
            len: n(2)?,
            file: file(),
        })
    }

    /// Whether this is the file it was. What isn't known of one of them isn't compared.
    pub(crate) fn same(self, then: Stamp) -> bool {
        self.looks_like(then) && (self.file.is_none() || then.file.is_none() || self.file == then.file)
    }

    /// Written at the same time and as long, so only reading it can tell.
    pub(crate) fn looks_like(self, then: Stamp) -> bool {
        self.modified == then.modified && self.len == then.len
    }
}

/// The file's stamp now; `None` when there's no file.
pub fn stamp(path: &Path) -> Option<Stamp> {
    Stamp::of(&fs::metadata(path).ok()?)
}

/// Whether the file at `path` changed since `then` was taken: written,
/// replaced, created or deleted. A never-created file is still new.
pub fn changed_since(path: &Path, then: Option<Stamp>) -> bool {
    match (stamp(path), then) {
        (None, then) => then.is_some(),
        (Some(now), Some(then)) => !now.same(then),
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

/// Renames a file or folder, failing with `AlreadyExists` when there is something at `to`.
/// `fs::rename` would replace that, and looking first leaves time for it to appear.
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    let unable = [libc::ENOSYS, libc::EINVAL, libc::EOPNOTSUPP, libc::ENOTSUP];
    match rename_atomic(from, to, false) {
        Err(e) if e.raw_os_error().is_some_and(|n| unable.contains(&n)) => rename_by_link(from, to),
        done => done,
    }
}

/// Asks the system for it in one step, which some file systems can't do.
fn rename_atomic(from: &Path, to: &Path, exchange: bool) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let name = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(io::Error::from);
    let (from, to) = (name(from)?, name(to)?);
    // SAFETY: both names end in a NUL and live through the call. Linux is asked without the
    // C library, whose older versions have no function for it.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let done = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            if exchange {
                libc::RENAME_EXCHANGE
            } else {
                libc::RENAME_NOREPLACE
            },
        ) == 0
    };
    // SAFETY: as above.
    #[cfg(target_vendor = "apple")]
    let done = unsafe {
        libc::renamex_np(
            from.as_ptr(),
            to.as_ptr(),
            if exchange { libc::RENAME_SWAP } else { libc::RENAME_EXCL },
        ) == 0
    };
    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    let done = {
        let _ = (from, to, exchange);
        return Err(io::Error::from_raw_os_error(libc::ENOSYS));
    };
    if done { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// The same where the system can't: a second name for the file, which is never made over
/// another, and then the first one goes.
fn rename_by_link(from: &Path, to: &Path) -> io::Result<()> {
    if fs::symlink_metadata(from)?.is_dir() {
        if fs::symlink_metadata(to).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "cannot rename a directory safely on this filesystem",
        ));
    }
    fs::hard_link(from, to)?;
    // If unlink fails, the destination may already have been replaced. Leave it alone.
    fs::remove_file(from).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("created {}, but could not remove {}: {e}", to.display(), from.display()),
        )
    })
}

/// Another program changed the file while it was being saved, so nothing was written.
#[derive(Debug)]
struct Changed;

impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("it changed on disk while it was being saved")
    }
}

impl std::error::Error for Changed {}

/// Whether a write failed for that reason.
pub(crate) fn was_changed(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|e| e.is::<Changed>())
}

/// Asked last, before the old file goes: whether it is no longer the one the new text is
/// for. `None` writes over whatever is there.
pub(crate) type IfChanged<'a> = Option<&'a dyn Fn() -> bool>;

/// Writes `bytes` to `path`, whatever is there, in the way of [`write_with`]. For mmte's
/// own files; one the user edits needs [`write_with`] or [`replace_text`].
pub fn write_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with(path, None, |f| f.write_all(bytes)).map(drop)
}

/// Puts `new` in the file at `path` only if its text is still `old`; `None` for no file.
pub(crate) fn replace_text(path: &Path, old: Option<&str>, new: &str) -> io::Result<()> {
    replace_checked(path, old, new, None).map(drop)
}

/// Rollback must match the exact revision that the batch wrote.
pub(crate) fn replace_checked(path: &Path, old: Option<&str>, new: &str, revision: Option<Stamp>) -> io::Result<Stamp> {
    let changed = || {
        revision.is_some_and(|s| stamp(path) != Some(s))
            || match fs::read(path) {
                Ok(now) => old.is_none_or(|old| now != old.as_bytes()),
                Err(e) => old.is_some() || e.kind() != io::ErrorKind::NotFound,
            }
    };
    write_with(path, Some(&changed), |f| f.write_all(new.as_bytes()))?
        .1
        .ok_or_else(|| io::Error::other("cannot verify the saved file"))
}

fn same_inode(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

fn names(path: &Path, expected: &fs::Metadata) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| same_inode(&m, expected))
}

fn verify_stage(path: &Path, expected: &fs::Metadata) -> io::Result<()> {
    let current = fs::symlink_metadata(path)?;
    if !same_inode(&current, expected) || Stamp::of(&current) != Stamp::of(expected) || current.nlink() != 1 {
        return Err(io::Error::other("temporary file changed before publication"));
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    static FAIL_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn sync_directory(dir: &fs::File) -> io::Result<()> {
    #[cfg(test)]
    if FAIL_SYNC.replace(false) {
        return Err(io::Error::other("simulated sync error"));
    }
    dir.sync_all()
}

pub(crate) fn sync_parent(path: &Path) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    sync_directory(&fs::File::open(parent)?)
}

/// Recovery and undo files must never follow links or truncate an existing
/// temporary file. Only retire an older generation after this returns success.
pub(crate) fn write_private(
    path: &Path,
    exclusive: bool,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let (tmp, mut file) = create_beside(path, "state", 0o600)?;
    let identity = file.metadata()?;
    let publish = || -> io::Result<()> {
        write(&mut file)?;
        file.sync_all()?;
        verify_stage(&tmp, &file.metadata()?)?;
        if exclusive {
            rename_new(&tmp, path)?;
        } else {
            fs::rename(&tmp, path)?;
        }
        sync_parent(path)?;
        if !names(path, &identity) {
            return Err(io::Error::other("recovery file replaced during save"));
        }
        Ok(())
    };
    publish().inspect_err(|_| {
        if names(&tmp, &identity) {
            let _ = fs::remove_file(&tmp);
        }
    })
}

pub(crate) fn writable(path: &Path) -> io::Result<()> {
    if read_only(path) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is read-only", path.display()),
        ));
    }
    Ok(())
}

/// Writes a file so that a crash, a full disk or a killed process leaves either the old
/// one or the new one, never half of one: into a new file beside it, flushed to disk,
/// then renamed over it. `write` is called once. Returns the stamp of what was written,
/// which another program's write right after doesn't change.
///
/// The new file gets the old one's permissions and group. A symlink is followed, so the
/// file it points to is replaced, not the link. Where replacing would lose something (a
/// file owned by someone else, one with other hard links, or a folder mmte can't create
/// files in) the file is written in place, with a copy of the old one kept until it's done.
pub(crate) fn write_with<T>(
    path: &Path,
    changed: IfChanged,
    write: impl FnOnce(&mut fs::File) -> io::Result<T>,
) -> io::Result<(T, Option<Stamp>)> {
    // Resolve the parent even when the file is new. An unresolved link is
    // already a directory entry and must never be replaced by a regular file.
    let resolve = || match fs::canonicalize(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => match fs::symlink_metadata(path) {
            Err(missing) if missing.kind() == io::ErrorKind::NotFound => Ok(crate::file_ops::place(path)),
            _ => Err(e),
        },
        result => result,
    };
    let target = resolve()?;
    let old = match fs::metadata(&target) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if changed.is_some() {
        writable(&target)?;
    }
    let check = || {
        changed.is_some_and(|check| check())
            || resolve().as_ref().ok() != Some(&target)
            || match (&old, fs::metadata(&target)) {
                (Some(a), Ok(b)) => {
                    (a.dev(), a.ino(), a.nlink(), a.mode(), a.uid(), a.gid())
                        != (b.dev(), b.ino(), b.nlink(), b.mode(), b.uid(), b.gid())
                }
                (None, Err(e)) => e.kind() != io::ErrorKind::NotFound,
                _ => true,
            }
    };
    let changed: IfChanged = changed.map(|_| &check as &dyn Fn() -> bool);
    if old.as_ref().is_some_and(|m| !m.is_file()) {
        // A pipe or a device: nothing to keep, and it must not become a file.
        if changed.is_some() {
            return Err(io::Error::other("not a regular file (add ! to write to it)"));
        }
        let mut f = fs::OpenOptions::new().write(true).open(&target)?;
        return Ok((write(&mut f)?, None));
    }
    if old.as_ref().is_some_and(|m| m.nlink() > 1) {
        return write_in_place(path, &target, changed, write);
    }
    let mode = old.as_ref().map_or(0o666, |m| m.permissions().mode() & 0o7777);
    let (tmp, mut f) = match create_beside(&target, "tmp", mode) {
        Ok(pair) => pair,
        Err(_) if old.is_some() => return write_in_place(path, &target, changed, write),
        Err(e) => return Err(e),
    };
    let identity = f.metadata()?;
    let fail = |e: io::Error| {
        if names(&tmp, &identity) {
            let _ = fs::remove_file(&tmp);
        }
        e
    };
    if let Some(old) = &old {
        let new = &identity;
        let same_owner = new.uid() == old.uid();
        if !same_owner || new.gid() != old.gid() && std::os::unix::fs::fchown(&f, None, Some(old.gid())).is_err() {
            if names(&tmp, &identity) {
                fs::remove_file(&tmp)?;
            }
            drop(f);
            return write_in_place(path, &target, changed, write);
        }
        // The mode asked for above lost what the umask takes; the old file's wins.
        f.set_permissions(fs::Permissions::from_mode(mode)).map_err(fail)?;
    }
    let result = write(&mut f).map_err(fail)?;
    f.sync_all().map_err(fail)?;
    let written = f.metadata().map_err(fail)?;
    let folder = lock_folder(&target).map_err(fail)?;
    if changed.is_some() {
        writable(&target).map_err(fail)?;
    }
    if changed.is_some_and(|changed| changed()) {
        return Err(fail(io::Error::other(Changed)));
    }
    verify_stage(&tmp, &written).map_err(fail)?;
    // Exchange keeps the actual displaced entry, including a replacement
    // arriving between the final check and the system call.
    let displaced = old.as_ref().filter(|_| changed.is_some());
    if displaced.is_some() {
        rename_atomic(&tmp, &target, true)
            .map_err(|e| fail(io::Error::new(e.kind(), format!("cannot safely exchange files: {e}"))))?;
    } else if changed.is_some() {
        rename_new(&tmp, &target).map_err(fail)?;
    } else {
        fs::rename(&tmp, &target).map_err(fail)?;
    }
    let installed = || names(&target, &written) && resolve().as_ref().ok() == Some(&target);
    let previous = || {
        displaced
            .map(|_| format!("; previous entry retained at {}", tmp.display()))
            .unwrap_or_default()
    };
    if !installed() {
        return Err(io::Error::other(format!(
            "destination changed during publication{}",
            previous()
        )));
    }
    sync_directory(&folder).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("file installed but directory sync failed: {e}{}", previous()),
        )
    })?;
    if let Some(old) = displaced {
        let unchanged = fs::symlink_metadata(&tmp).is_ok_and(|m| {
            same_inode(&m, old)
                && m.len() == old.len()
                && m.modified().ok() == old.modified().ok()
                && m.nlink() == old.nlink()
                && m.mode() == old.mode()
        });
        if !unchanged || !installed() {
            return Err(io::Error::other(format!(
                "destination changed during exchange{}",
                previous()
            )));
        }
        fs::remove_file(&tmp).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("file installed but cleanup failed: {e}{}", previous()),
            )
        })?;
    }
    let stamp = stamp_of(&f, &written);
    if !installed() || !stamp.is_some_and(|s| Some(s) == self::stamp(&target)) {
        return Err(io::Error::other("destination changed during directory sync"));
    }
    Ok((result, stamp))
}

/// Writes over the file itself. That can fail halfway, so first a copy of the old one is
/// put beside it or in mmte's state folder, and nothing is touched without one. A write
/// that fails puts the old text back; if even that fails, the copy stays and the error
/// says where.
fn write_in_place<T>(
    requested: &Path,
    path: &Path,
    changed: IfChanged,
    write: impl FnOnce(&mut fs::File) -> io::Result<T>,
) -> io::Result<(T, Option<Stamp>)> {
    let (tmp, mut staged) = private_temp(path, "stage")?;
    fs::remove_file(tmp)?;
    let result = write(&mut staged)?;
    staged.sync_all()?;
    staged.rewind()?;
    let stamp = commit_in_place(requested, path, changed, &mut staged, |input, out| {
        io::copy(input, out).map(drop)
    })?;
    Ok((result, Some(stamp)))
}

/// Only roll back a failed copy if the bytes in the live file are still
/// the prefix we wrote. File position alone cannot detect a competing write.
fn verify_copy(file: &mut fs::File, expected: &mut (impl Read + Seek), complete: bool) -> io::Result<()> {
    let written = file.stream_position()?;
    if file.metadata()?.len() != written {
        return Err(io::Error::other(Changed));
    }
    file.rewind()?;
    expected.rewind()?;
    let (mut actual, mut want) = ([0u8; 32768], [0u8; 32768]);
    loop {
        let n = file.read(&mut actual)?;
        if n == 0 {
            break;
        }
        expected.read_exact(&mut want[..n])?;
        if actual[..n] != want[..n] {
            return Err(io::Error::other(Changed));
        }
    }
    if complete && expected.read(&mut [0])? != 0 {
        return Err(io::Error::other("incomplete file copy"));
    }
    Ok(())
}

fn commit_in_place<R: Read + Seek>(
    requested: &Path,
    path: &Path,
    changed: IfChanged,
    input: &mut R,
    write: impl FnOnce(&mut R, &mut fs::File) -> io::Result<()>,
) -> io::Result<Stamp> {
    let _lock = lock_folder(path)?;
    let mut f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    lock_file(&f)?;
    let original = f.metadata()?;
    let current = || names(path, &original) && fs::metadata(requested).is_ok_and(|m| same_inode(&m, &original));
    let (copy, mut backup) = keep_copy(path, &mut f).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("{e}; nothing was written, as a copy of the old file has to be kept first"),
        )
    })?;
    let backup_id = backup.metadata()?;
    let discard = || {
        if names(&copy, &backup_id) {
            let _ = fs::remove_file(&copy);
        }
    };
    if changed.is_some_and(|check| read_only(path) || check())
        || !current()
        || verify_stage(&copy, &backup_id).is_err()
        || Stamp::of(&f.metadata()?) != Stamp::of(&original)
    {
        discard();
        return Err(io::Error::other(Changed));
    }
    f.set_len(0).inspect_err(|_| discard())?;
    let done = write(input, &mut f).and_then(|()| f.sync_all());
    let mut verify = || -> io::Result<Stamp> {
        let stamp = Stamp::of(&f.metadata()?).ok_or_else(|| io::Error::other(Changed))?;
        verify_copy(&mut f, input, done.is_ok())?;
        if !current() || Some(stamp) != self::stamp(path) {
            return Err(io::Error::other(Changed));
        }
        Ok(stamp)
    };
    let stamp = verify().map_err(|e| {
        let reason = match &done {
            Err(write) => format!("{write}; cannot verify partial write ({e})"),
            Ok(()) => format!("cannot verify write ({e})"),
        };
        io::Error::other(format!("{reason}; old text retained at {}", copy.display()))
    })?;
    if let Err(e) = done {
        let mut restore = || {
            verify_stage(&copy, &backup_id)?;
            if !current() || Some(stamp) != self::stamp(path) {
                return Err(io::Error::other(Changed));
            }
            f.set_len(0)?;
            f.rewind()?;
            io::copy(&mut backup, &mut f)?;
            f.sync_all()?;
            verify_copy(&mut f, &mut backup, true)?;
            if !current() {
                return Err(io::Error::other(Changed));
            }
            Ok(())
        };
        match restore() {
            Ok(()) => {
                discard();
                return Err(io::Error::new(e.kind(), format!("{e}; the old file was put back")));
            }
            Err(why) => {
                return Err(io::Error::new(
                    e.kind(),
                    format!("{e}; restore failed ({why}); old text retained at {}", copy.display()),
                ));
            }
        }
    }
    discard();
    Ok(stamp)
}

/// A flushed copy of the file at `path`, for only the user to read.
fn keep_copy(path: &Path, original: &mut fs::File) -> io::Result<(PathBuf, fs::File)> {
    let (copy, mut f) = private_temp(path, "old")?;
    // Keep both handles open. A path lookup during recovery could open a
    // different file from the one we flushed.
    io::copy(&mut *original, &mut f)
        .and_then(|_| f.sync_all())
        .and_then(|_| sync_parent(&copy))
        .and_then(|_| f.rewind())
        .and_then(|_| original.rewind())
        .inspect_err(|_| drop(fs::remove_file(&copy)))?;
    Ok((copy, f))
}

fn private_temp(path: &Path, kind: &str) -> io::Result<(PathBuf, fs::File)> {
    create_beside(path, kind, 0o600).or_else(|e| {
        let Some(dir) = crate::app::state_dir().map(|d| d.join("saving")) else {
            return Err(e);
        };
        private_dir(&dir)?;
        create_beside(&dir.join(path.file_name().unwrap_or_default()), kind, 0o600)
    })
}

/// A new file `.name.mmte-<pid>.<kind>` beside `path`, hidden. Never one that is there.
fn create_beside(path: &Path, kind: &str, mode: u32) -> io::Result<(PathBuf, fs::File)> {
    let mut tries = 0;
    loop {
        let new = beside(path, kind, tries);
        match fs::OpenOptions::new()
            .read(kind != "tmp")
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&new)
        {
            Ok(f) => return Ok((new, f)),
            // Left by one that was killed.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < 100 => tries += 1,
            Err(e) => return Err(e),
        }
    }
}

fn beside(path: &Path, kind: &str, tries: u32) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // Short enough for what is added: a file name has 255 bytes at most.
    let name: String = name.chars().take(50).collect();
    let again = if tries > 0 { format!("-{tries}") } else { String::new() };
    path.with_file_name(format!(".{name}.mmte-{}{again}.{kind}", std::process::id()))
}

/// Keeps other mmtes from saving in `path`'s folder until dropped, so that none writes
/// between another's last look at the file and its write. Waits a moment for one that is;
/// guarded writes stop if the filesystem cannot provide the lock.
fn lock_folder(path: &Path) -> io::Result<fs::File> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty());
    let folder = fs::File::open(dir.unwrap_or(Path::new(".")))?;
    lock_file(&folder)?;
    Ok(folder)
}

fn lock_file(file: &fs::File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let until = Instant::now() + LOCK_WAIT;
    loop {
        // SAFETY: the descriptor is open for as long as `file` lives.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(5));
            }
            io::ErrorKind::WouldBlock => {
                return Err(io::Error::other("another program is busy saving in this folder"));
            }
            _ => return Err(error),
        }
    }
}

/// The stamp of a file just renamed into place. The rename changes when its inode last
/// changed; its time and size are those from `written`, before others could open it.
fn stamp_of(f: &fs::File, written: &fs::Metadata) -> Option<Stamp> {
    Some(Stamp {
        file: Stamp::of(&f.metadata().ok()?)?.file,
        ..Stamp::of(written)?
    })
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
        let result = write_with(&path, None, |f| {
            f.write_all(b"partial")?;
            Err::<(), _>(io::Error::other("write failed"))
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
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
        assert!(changed_since(&f, s), "deletion must be confirmed before recreating");
    }

    /// What a write that fails halfway leaves, when it was made over the file itself.
    #[test]
    fn a_failed_write_in_place_puts_the_old_file_back() {
        let dir = scratch("in-place");
        let (path, alias) = (dir.join("file"), dir.join("alias"));
        fs::write(&path, "original").unwrap();
        fs::hard_link(&path, &alias).unwrap();
        let mut input = io::Cursor::new(b"much longer than it was, and more");
        let result = commit_in_place(&path, &path, None, &mut input, |_, f| {
            f.write_all(b"much longer than it was")?;
            Err(io::Error::other("disk full"))
        });
        let text = result.unwrap_err().to_string();
        assert!(text.contains("disk full") && text.contains("put back"), "{text}");
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_eq!(fs::read(&alias).unwrap(), b"original");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2, "no copy left");
    }

    #[test]
    fn competing_in_place_writes_are_not_rolled_back_or_reported_as_saved() {
        for detached in [true, false] {
            let dir = scratch(if detached { "detached" } else { "rollback" });
            let path = dir.join("file");
            let alias = dir.join("alias");
            fs::write(&path, "original").unwrap();
            fs::hard_link(&path, &alias).unwrap();
            let mut input = io::Cursor::new(b"ours");
            let result = commit_in_place(&path, &path, Some(&|| false), &mut input, |_, out| {
                out.write_all(b"ours")?;
                if detached {
                    fs::write(dir.join("external"), "them")?;
                    fs::rename(dir.join("external"), &path)
                } else {
                    fs::write(&path, "them")?;
                    Err(io::Error::other("write failed"))
                }
            });
            assert!(result.unwrap_err().to_string().contains("retained"));
            assert_eq!(fs::read(&path).unwrap(), b"them");
            assert_eq!(fs::read(beside(&path, "old", 0)).unwrap(), b"original");
        }
    }

    #[test]
    fn a_substituted_stage_is_never_published_or_deleted() {
        let dir = scratch("substitution");
        let path = dir.join("file");
        let tmp = beside(&path, "tmp", 0);
        fs::write(&path, "original").unwrap();
        let result = write_with(&path, Some(&|| false), |out| {
            out.write_all(b"ours")?;
            fs::rename(&tmp, dir.join("moved"))?;
            fs::write(&tmp, "other")
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_eq!(fs::read(&tmp).unwrap(), b"other");
    }

    #[test]
    fn directory_sync_failures_leave_recoverable_data() {
        let dir = scratch("sync-error");
        let file = dir.join("file");
        fs::write(&file, "original").unwrap();
        FAIL_SYNC.set(true);
        let error = replace_text(&file, Some("original"), "new").unwrap_err();
        assert!(error.to_string().contains("installed but directory sync failed"));
        assert_eq!(fs::read(&file).unwrap(), b"new");
        assert_eq!(fs::read(beside(&file, "tmp", 0)).unwrap(), b"original");
        let link = dir.join("link");
        fs::hard_link(&file, &link).unwrap();
        FAIL_SYNC.set(true);
        assert!(replace_text(&file, Some("new"), "later").is_err());
        assert_eq!(fs::read(&file).unwrap(), b"new");
        assert_eq!(fs::read(&link).unwrap(), b"new");
    }

    #[test]
    fn rollback_refuses_an_identical_replacement() {
        let dir = scratch("newer-revision");
        let file = dir.join("file");
        fs::write(&file, "old").unwrap();
        let stamp = replace_checked(&file, Some("old"), "new", None).unwrap();
        fs::write(dir.join("other"), "new").unwrap();
        fs::rename(dir.join("other"), &file).unwrap();
        assert!(replace_checked(&file, Some("new"), "old", Some(stamp)).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"new");
    }

    #[test]
    fn a_failed_state_write_preserves_the_previous_bytes() {
        let dir = scratch("state");
        let path = dir.join("history");
        fs::write(&path, "old").unwrap();
        let result = write_private(&path, false, |out| {
            out.write_all(b"partial")?;
            Err(io::Error::other("disk full"))
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }

    /// A temporary file left by an mmte that was killed is no reason to write in place.
    #[test]
    fn a_leftover_temporary_file_is_left_alone() {
        let dir = scratch("leftover");
        let path = dir.join("file");
        fs::write(&path, "old").unwrap();
        let left = beside(&path, "tmp", 0);
        fs::write(&left, "someone's").unwrap();
        let before = fs::metadata(&path).unwrap().ino();
        write_file(&path, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_ne!(fs::metadata(&path).unwrap().ino(), before, "still renamed over it");
        assert_eq!(fs::read(&left).unwrap(), b"someone's");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);

        let long = dir.join("é".repeat(125));
        write_file(&long, b"x").unwrap();
        let before = fs::metadata(&long).unwrap().ino();
        write_file(&long, b"y").unwrap();
        assert_ne!(
            fs::metadata(&long).unwrap().ino(),
            before,
            "also with the longest names"
        );
    }

    #[test]
    fn saving_through_a_link_checks_the_target_again() {
        use std::os::unix::fs::symlink;
        let dir = scratch("retarget");
        let (link, a, b) = (dir.join("link"), dir.join("a"), dir.join("b"));
        fs::write(&a, "old").unwrap();
        fs::write(&b, "old").unwrap();
        symlink(&a, &link).unwrap();
        let changed = || fs::read(&link).unwrap() != b"old";
        let result = write_with(&link, Some(&changed), |f| {
            fs::remove_file(&link)?;
            symlink(&b, &link)?;
            f.write_all(b"new")
        });
        assert!(was_changed(&result.unwrap_err()));
        assert_eq!(fs::read(&a).unwrap(), b"old");
        assert_eq!(fs::read(&b).unwrap(), b"old");
        fs::remove_file(&b).unwrap();
        assert!(replace_text(&link, None, "new").is_err());
        assert_eq!(fs::read_link(&link).unwrap(), b);
    }

    #[test]
    fn saves_in_a_read_only_folder_keep_the_file() {
        let dir = scratch("locked");
        let path = dir.join("file");
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        let result = replace_text(&path, Some("old"), "new");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        result.unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn a_file_changed_while_it_is_written_stays() {
        let dir = scratch("changed");
        let (path, alias) = (dir.join("file"), dir.join("alias"));
        fs::write(&path, "old").unwrap();
        for links in [1, 2] {
            if links == 2 {
                fs::hard_link(&path, &alias).unwrap();
            }
            fs::write(&path, "old").unwrap();
            let then = stamp(&path);
            let changed = || changed_since(&path, then);
            let result = write_with(&path, Some(&changed), |f| {
                fs::write(&path, "theirs")?;
                f.write_all(b"ours")
            });
            assert!(was_changed(&result.unwrap_err()), "{links} links");
            assert_eq!(fs::read(&path).unwrap(), b"theirs");
            fs::write(&path, "theirs").unwrap();
            let result = write_with(&path, Some(&changed), |f| f.write_all(b"ours"));
            assert!(was_changed(&result.unwrap_err()), "{links} links");
            assert_eq!(fs::read(&path).unwrap(), b"theirs");
            assert_eq!(fs::read_dir(&dir).unwrap().count(), links, "nothing left beside it");
        }
        assert!(was_changed(&replace_text(&path, Some("old"), "new").unwrap_err()));
        assert!(was_changed(&replace_text(&path, None, "new").unwrap_err()));
        replace_text(&path, Some("theirs"), "new").unwrap();
        assert_eq!(fs::read(&alias).unwrap(), b"new");
        fs::remove_file(&path).unwrap();
        assert!(was_changed(&replace_text(&path, Some("new"), "x").unwrap_err()));
        replace_text(&path, None, "x").unwrap();
    }

    /// As `rsync`, a restored backup and `cp -p` leave it.
    #[test]
    fn a_stamp_tells_files_with_the_same_time_and_size_apart() {
        let dir = scratch("twins");
        let path = dir.join("file");
        fs::write(&path, "ours").unwrap();
        let then = stamp(&path).unwrap();
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(dir.join("new"), "them").unwrap();
        fs::File::options()
            .write(true)
            .open(dir.join("new"))
            .unwrap()
            .set_modified(time)
            .unwrap();
        fs::rename(dir.join("new"), &path).unwrap();
        let now = stamp(&path).unwrap();
        assert!(now.looks_like(then) && !now.same(then));
        assert!(changed_since(&path, Some(then)));

        // Kept, and read again.
        let kept = |n: Vec<u64>| Stamp::from_numbers(&serde_json::json!(n)).unwrap();
        assert_eq!(kept(now.to_numbers()), now);
        // One from an older mmte has only the first three.
        let older = kept(then.to_numbers()[..3].to_vec());
        assert!(now.same(older) && !changed_since(&path, Some(older)));

        let ((), written) = write_with(&path, None, |f| f.write_all(b"mine")).unwrap();
        assert!(!changed_since(&path, written));
    }

    #[test]
    fn a_pipe_stays_one() {
        let pipe = scratch("pipe").join("pipe");
        let name = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        // SAFETY: `name` ends in a NUL and lives through the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let from = pipe.clone();
        let reader = std::thread::spawn(move || fs::read(from).unwrap());
        write_file(&pipe, b"text").unwrap();
        assert_eq!(reader.join().unwrap(), b"text");
        assert!(!fs::metadata(&pipe).unwrap().is_file());
    }

    #[test]
    fn hard_links_in_different_folders_share_a_lock() {
        let dir = scratch("shared-lock");
        fs::create_dir(dir.join("other")).unwrap();
        let (a, b) = (dir.join("a"), dir.join("other/b"));
        fs::write(&a, "old").unwrap();
        fs::hard_link(&a, &b).unwrap();
        let held = fs::File::open(&a).unwrap();
        lock_file(&held).unwrap();
        let other = a.clone();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            fs::write(other, "theirs").unwrap();
            drop(held);
        });
        let result = replace_text(&b, Some("old"), "ours");
        release.join().unwrap();
        assert!(was_changed(&result.unwrap_err()));
        assert_eq!(fs::read(a).unwrap(), b"theirs");
        assert_eq!(fs::read(b).unwrap(), b"theirs");
    }

    #[test]
    fn saves_in_a_folder_wait_for_each_other() {
        let dir = scratch("lock");
        let path = dir.join("file");
        let held = lock_folder(&path).unwrap();
        let start = Instant::now();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(held);
        });
        assert!(lock_folder(&path).is_ok());
        assert!(start.elapsed() >= Duration::from_millis(90));
        release.join().unwrap();

        // Many at once, each adding its own line to what it read: none is lost.
        fs::write(&path, "").unwrap();
        let writers: Vec<_> = (0..8)
            .map(|n| {
                let path = path.clone();
                std::thread::spawn(move || {
                    loop {
                        let old = fs::read_to_string(&path).unwrap();
                        let changed = || fs::read_to_string(&path).unwrap() != old;
                        let result = write_with(&path, Some(&changed), |f| writeln!(f, "{old}{n}"));
                        match result {
                            Ok(_) => return,
                            Err(e) => assert!(was_changed(&e), "{e}"),
                        }
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 8);
    }

    #[test]
    fn renaming_never_replaces() {
        let dir = std::env::temp_dir().join(format!("mmte-rename-new-{}", std::process::id()));
        for (i, rename) in [rename_new, rename_by_link].into_iter().enumerate() {
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("folder/in")).unwrap();
            fs::create_dir_all(dir.join("empty")).unwrap();
            let at = |name: &str| dir.join(name);
            fs::write(at("a"), "ours").unwrap();
            fs::write(at("b"), "theirs").unwrap();
            std::os::unix::fs::symlink("nowhere", at("link")).unwrap();
            for (from, to) in [
                ("a", "b"),
                ("a", "link"),
                ("a", "empty"),
                ("folder", "b"),
                ("folder", "empty"),
            ] {
                let e = rename(&at(from), &at(to)).unwrap_err();
                assert_eq!(e.kind(), io::ErrorKind::AlreadyExists, "{i}: {from} to {to}");
            }
            assert_eq!(fs::read_to_string(at("a")).unwrap(), "ours");
            assert_eq!(fs::read_to_string(at("b")).unwrap(), "theirs");
            for (from, to) in [("a", "new"), ("folder", "moved"), ("link", "link2")] {
                if i == 1 && from == "folder" {
                    assert_eq!(
                        rename(&at(from), &at(to)).unwrap_err().kind(),
                        io::ErrorKind::Unsupported
                    );
                    assert!(at("folder/in").is_dir());
                    assert!(!at("moved").exists());
                    continue;
                }
                rename(&at(from), &at(to)).unwrap();
                assert!(fs::symlink_metadata(at(from)).is_err(), "{i}: {from}");
            }
            assert_eq!(fs::read_to_string(at("new")).unwrap(), "ours");
            if i == 0 {
                assert!(at("moved/in").is_dir());
            }
            assert_eq!(fs::read_link(at("link2")).unwrap(), Path::new("nowhere"));
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
