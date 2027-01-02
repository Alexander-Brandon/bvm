//! Sessions: what was open in a folder, for the next `mmte` started there.
//!
//! A session has the open files with their cursors, the splits and the control
//! panel's page. Beside it are private copies of the files with unsaved changes,
//! which come back as unsaved changes: the files themselves are only ever written
//! by saving. What runs in the terminal and agent panes isn't in a session, and
//! nothing is started again.
//!
//! In the state folder, `sessions/<folder>/` has for each session `<id>.json`, the
//! copies `<id>.<n>.copy`, and `<id>.lock`, which the mmte that has it open keeps
//! locked. `mmte FILE` has a session in `sessions/files/` only while it has unsaved
//! changes.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use crate::buffers::{Numbered, Parked};
use crate::document::Document;
use crate::editor::Editor;
use crate::explorer::Focus;
use crate::fsutil::Stamp;
use crate::ide::{Menu, MenuAction};
use crate::panel::View;
use crate::windows::Saved;

/// More unchanged files than this are not worth waiting for.
const MAX_FILES: usize = 30;
/// Sessions kept for a folder, not counting those with a name or unsaved changes.
const MAX_SESSIONS: usize = 20;
/// The longest text a copy is kept of.
const MAX_COPY: usize = 64 * 1024 * 1024;
/// Avoid spawning a thread for small local saves.
const BACKGROUND_BYTES: usize = 256 * 1024;

type Copies = HashMap<u64, (String, u64)>;

struct Pending {
    previous: Copies,
    worker: std::thread::JoinHandle<io::Result<Option<String>>>,
}

/// How mmte was started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    /// `mmte`: the last session of the folder.
    Last,
    /// `mmte --new [NAME]`
    New(Option<String>),
    /// `mmte --session NAME`
    Named(String),
    /// `mmte --session`: a list to choose from.
    Choose,
    /// `mmte FILE`, or a folder.
    File(PathBuf),
}

/// A session on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    dir: PathBuf,
    pub id: String,
    pub name: Option<String>,
    /// Its files, the one shown last first.
    pub files: Vec<PathBuf>,
    /// Those with unsaved changes; unnamed ones have an empty path.
    pub unsaved: Vec<PathBuf>,
    pub when: SystemTime,
    /// Another mmte has it open, or this one.
    pub busy: bool,
}

/// The session this mmte keeps.
pub struct Session {
    dir: PathBuf,
    folder: PathBuf,
    id: String,
    name: Option<String>,
    /// Of `mmte FILE`: there only for unsaved changes.
    single: bool,
    /// As last written.
    saved: Option<String>,
    /// The copy of each document with unsaved changes, by [`Document::id`], and the
    /// version of the text in it.
    copies: Copies,
    pending: Option<Pending>,
    next_copy: usize,
    /// It couldn't be written, and that was said.
    failed: bool,
    _lock: File,
}

impl Session {
    // Only a completed write counts as a recovery point. A failed copy must
    // be retried even if the buffer has not changed since it was queued.
    fn finish(&mut self) -> io::Result<()> {
        let Some(pending) = self.pending.take() else {
            return Ok(());
        };
        match pending
            .worker
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("recovery worker stopped")))
        {
            Ok(text) => {
                self.saved = text;
                Ok(())
            }
            Err(e) => {
                self.saved = None;
                self.copies = pending.previous;
                Err(e)
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.finish();
        // Nothing was kept, so there is nothing to lock.
        if !self.dir.join(format!("{}.json", self.id)).exists() {
            let _ = fs::remove_file(self.dir.join(format!("{}.lock", self.id)));
        }
    }
}

/// Where a folder's sessions are. The name is a hash, as a path can be longer than
/// a file's name may be; each session says which folder it is for.
fn dir_for(state: &Path, folder: &Path) -> PathBuf {
    let text = folder.to_string_lossy();
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    state.join("sessions").join(format!("{hash:016x}"))
}

fn dir_for_files(state: &Path) -> PathBuf {
    state.join("sessions/files")
}

/// What `:restart` leaves for the mmte that takes this one's place, and process id.
fn restart_file(state: &Path) -> PathBuf {
    state.join(format!("sessions/restart-{}.json", std::process::id()))
}

/// The name of the folder at the top of the repository `folder` is in.
fn repo_name(folder: &Path) -> Option<String> {
    let root = folder.ancestors().find(|d| d.join(".git").exists())?;
    Some(root.file_name()?.to_string_lossy().into_owned())
}

/// Takes a session for this mmte, or `None` when another one has it.
fn lock(dir: &Path, id: &str) -> Option<File> {
    crate::fsutil::private_dir(dir).ok()?;
    let file = private().open(dir.join(format!("{id}.lock"))).ok()?;
    // SAFETY: only locks a file that is open. The lock goes when the file is closed,
    // however mmte ends.
    let taken = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    (taken == 0).then_some(file)
}

fn private() -> fs::OpenOptions {
    let mut o = File::options();
    o.write(true).create(true).custom_flags(libc::O_NOFOLLOW).mode(0o600);
    o
}

/// Whole or not at all, for only the user to read.
fn write(file: &Path, parts: &mut dyn Iterator<Item = &str>) -> io::Result<()> {
    if let Some(dir) = file.parent() {
        crate::fsutil::private_dir(dir)?;
    }
    let exclusive = file.extension().is_some_and(|ext| ext == "copy");
    crate::fsutil::write_private(file, exclusive, |f| {
        let mut out = io::BufWriter::new(f);
        for p in parts {
            out.write_all(p.as_bytes())?;
        }
        out.flush()
    })
}

fn read(file: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(file).ok()?).ok()
}

/// The sessions in `dir`, the last used first.
fn list(dir: &Path) -> Vec<Info> {
    let mut all: Vec<Info> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let id = path.file_name()?.to_str()?.strip_suffix(".json")?.to_string();
            let when = e.metadata().ok()?.modified().ok()?;
            let session = read(&path)?;
            let files = session["files"].as_array()?;
            let path_of = |f: &Value| PathBuf::from(f["path"].as_str().unwrap_or_default());
            Some(Info {
                dir: dir.to_path_buf(),
                name: session["name"].as_str().map(str::to_string),
                files: files.iter().map(path_of).collect(),
                unsaved: files.iter().filter(|f| f["copy"].is_string()).map(path_of).collect(),
                when,
                busy: lock(dir, &id).is_none(),
                id,
            })
        })
        .collect();
    all.sort_by_key(|i| std::cmp::Reverse(i.when));
    all
}

/// The sessions of a folder, the last used first.
pub fn sessions(state: &Path, folder: &Path) -> Vec<Info> {
    list(&dir_for(state, folder))
}

/// Deletes a session's files, for whoever has its lock.
fn remove(dir: &Path, id: &str) -> io::Result<()> {
    // First what makes it a session; copies without one are of no use.
    match fs::remove_file(dir.join(format!("{id}.json"))) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let start = format!("{id}.");
    for f in fs::read_dir(dir)?.flatten() {
        if f.file_name().to_str().is_some_and(|n| n.starts_with(&start)) {
            fs::remove_file(f.path())?;
        }
    }
    Ok(())
}

/// Forgets the oldest sessions, but none that has a name or unsaved changes.
fn prune(all: &[Info]) {
    let plain = all
        .iter()
        .filter(|i| i.name.is_none() && i.unsaved.is_empty() && !i.busy);
    for old in plain.skip(MAX_SESSIONS) {
        if let Some(_lock) = lock(&old.dir, &old.id) {
            let _ = remove(&old.dir, &old.id);
        }
    }
}

pub(crate) fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

fn ago(when: SystemTime) -> String {
    let secs = when.elapsed().unwrap_or(Duration::ZERO).as_secs();
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86400 => format!("{} ago", plural(secs as usize / 3600, "hour")),
        _ => format!("{} ago", plural(secs as usize / 86400, "day")),
    }
}

impl Info {
    /// Its row in the list.
    fn label(&self) -> String {
        let name = |p: &PathBuf| match p.file_name() {
            Some(n) => n.to_string_lossy().into_owned(),
            None => "[No Name]".into(),
        };
        let some: Vec<String> = self.files.iter().take(3).map(name).collect();
        let mut files = some.join(", ");
        if self.files.is_empty() {
            files += "no files";
        }
        if self.files.len() > 3 {
            files += &format!(" and {} more", self.files.len() - 3);
        }
        match &self.name {
            Some(n) => format!("{n}: {files}"),
            None => files,
        }
    }

    /// What it is called: its name, or else its files.
    pub(crate) fn title(&self) -> String {
        self.name.clone().unwrap_or_else(|| self.label())
    }

    fn detail(&self, current: bool) -> String {
        let mut out = String::new();
        if !self.unsaved.is_empty() {
            out += &format!("{} unsaved, ", self.unsaved.len());
        }
        out += &match (current, self.busy) {
            (true, _) => "this one".to_string(),
            (_, true) => "open in another mmte".into(),
            _ => ago(self.when),
        };
        out
    }
}

/// A position as line and column, which survive small changes to the file.
fn line_col(doc: &Document, pos: usize) -> (usize, usize) {
    let line = doc.line_of(pos.min(doc.text.len_chars()));
    (line, pos.saturating_sub(doc.line_start(line)))
}

/// The nearest position there is now to a line and column.
fn position(doc: &Document, line: usize, col: usize) -> usize {
    let line = line.min(doc.len_lines().saturating_sub(1));
    let end = if line + 1 < doc.len_lines() {
        doc.line_start(line + 1) - 1
    } else {
        doc.text.len_chars()
    };
    (doc.line_start(line).saturating_add(col)).min(end)
}

fn number(v: &Value, key: &str) -> usize {
    v[key].as_u64().unwrap_or(0) as usize
}

impl Editor {
    // ---- saving ----------------------------------------------------------------

    fn docs(&self) -> impl Iterator<Item = (&Document, usize)> {
        let here = std::iter::once((&self.doc, self.cursor));
        here.chain(self.parked.iter().map(|p| (&p.doc, p.cursor)))
    }

    /// The session as text, or `None` with nothing open and no name to keep it for.
    fn session_text(&mut self, session: Option<&Session>) -> Option<String> {
        let tabs = self.tab_order();
        let mut ids = Vec::new();
        let mut files = Vec::new();
        for (doc, cursor) in self.docs() {
            let copy = session.and_then(|s| s.copies.get(&doc.id)).map(|(name, _)| name);
            if doc.path.is_none() && copy.is_none() {
                continue;
            }
            let (line, col) = line_col(doc, cursor);
            let full = doc
                .path
                .as_ref()
                .map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone()));
            ids.push(doc.id);
            files.push(json!({
                "path": full.map(|p| p.to_string_lossy().into_owned()),
                "tab": tabs.iter().position(|id| *id == doc.id).unwrap_or(tabs.len()),
                "line": line,
                "col": col,
                "copy": copy,
                // What the file was when the changes were made to it.
                "disk": copy.and(doc.disk_stamp()).map(|s| s.to_numbers()),
                "disk_hash": copy.and(doc.disk_hash()),
                "line_endings": copy.map(|_| doc.line_endings()),
            }));
        }
        if files.is_empty() && session.is_none_or(|s| s.name.is_none()) {
            return None;
        }
        let windows = self.saved_windows(&|(id, cursor, top)| {
            let file = ids.iter().position(|i| *i == id)?;
            let (doc, _) = self.docs().find(|(d, _)| d.id == id)?;
            let (line, col) = line_col(doc, cursor);
            Some(json!({ "file": file, "line": line, "col": col, "top": top }))
        });
        // The theme page's colours are for trying out, and gone when it closes.
        let panel = self.panel_view().filter(|v| *v != View::Theme).map(|v| v.label().1);
        let session = json!({
            "folder": session.map(|s| s.folder.to_string_lossy()),
            "id": session.map(|s| &s.id),
            "name": session.and_then(|s| s.name.as_ref()),
            "single": session.is_some_and(|s| s.single),
            "files": files,
            "windows": windows,
            "panel": panel,
            "plugins": self.plugins.save(),
        });
        Some(session.to_string())
    }

    /// Only the periodic save may defer disk I/O. Never queue behind a slow disk.
    pub(crate) fn session_tick(&mut self) {
        if self
            .session
            .as_ref()
            .and_then(|s| s.pending.as_ref())
            .is_some_and(|p| !p.worker.is_finished())
        {
            return;
        }
        self.save_session_with(true, true);
    }

    /// Explicit saves wait for recovery data before switching sessions or quitting.
    pub fn save_session(&mut self) -> bool {
        self.save_session_with(true, false)
    }

    /// The last save, when mmte ends. Quitting has asked about unsaved changes, so
    /// those still there are not wanted; when it restarts or ends in another way they are,
    /// and so is what `:wqa!` had no file name for.
    pub fn end_session(&mut self) {
        if let Some(s) = &mut self.session {
            let _ = s.finish();
            // Written even without a change, as the last used comes first.
            s.saved = None;
        }
        self.save_session_with(!self.quit || self.restart_requested || self.quit_keeps, false);
        self.session = None;
    }

    fn save_session_with(&mut self, unsaved: bool, periodic: bool) -> bool {
        // Text that is only shown while a command is typed isn't the file's.
        if self.sub_preview.is_some() {
            return false;
        }
        let Some(mut s) = self.session.take() else { return false };
        let previous = s.finish();
        let mut result = if self.opts.session {
            self.write_session(&mut s, unsaved, periodic)
        } else {
            Ok(())
        };
        if periodic && result.is_ok() {
            result = previous;
        }
        if let Err(e) = &result {
            if !s.failed {
                self.error(format!("can't keep a copy of the unsaved changes: {e}"));
            }
        }
        s.failed = result.is_err();
        self.session = Some(s);
        result.is_ok() && self.opts.session
    }

    fn write_session(&mut self, s: &mut Session, unsaved: bool, periodic: bool) -> io::Result<()> {
        let changed = || {
            self.docs()
                .map(|(d, _)| d)
                .filter(|d| d.is_modified() && s.copies.get(&d.id).is_none_or(|(_, v)| *v != d.version))
        };
        let background = periodic
            && changed().map(|d| d.text.len_bytes()).sum::<usize>() >= BACKGROUND_BYTES
            && changed().all(|d| d.text.len_bytes() <= MAX_COPY);
        let previous = s.copies.clone();
        let mut writes = Vec::new();
        let mut result = Ok(());
        let mut old = std::mem::take(&mut s.copies);
        for (doc, _) in self.docs().filter(|(d, _)| unsaved && d.is_modified()) {
            let kept = old.remove(&doc.id);
            if let Some(same) = kept.clone().filter(|(_, version)| *version == doc.version) {
                s.copies.insert(doc.id, same);
                continue;
            }
            // The last manifest must continue to name its original bytes
            // until the next manifest is durable, even after a failed retry.
            let name = loop {
                let Some(next) = s.next_copy.checked_add(1) else {
                    s.copies = previous;
                    return Err(io::Error::other("session copy counter exhausted"));
                };
                s.next_copy = next;
                let name = format!("{}.{}.copy", s.id, s.next_copy);
                if !s.dir.join(&name).is_file() {
                    break name;
                }
            };
            let written = if doc.text.len_bytes() > MAX_COPY {
                Err(io::Error::other(format!("{} is too large", doc.display_name())))
            } else if background {
                // Rope clones share the immutable text until the next edit.
                writes.push((s.dir.join(&name), doc.text.clone()));
                Ok(())
            } else {
                write(&s.dir.join(&name), &mut doc.text.chunks())
            };
            match written {
                Ok(()) => {
                    if let Some(prior) = kept {
                        old.insert(doc.id, prior);
                    }
                    s.copies.insert(doc.id, (name, doc.version));
                }
                Err(e) => {
                    // An older copy is better than none.
                    if let Some(kept) = kept {
                        s.copies.insert(doc.id, kept);
                    }
                    result = Err(e);
                }
            }
        }
        if let Err(e) = result {
            s.copies = previous;
            return Err(e);
        }
        let text = self.session_text(Some(s)).filter(|_| !s.single || !s.copies.is_empty());
        let update = text != s.saved || text.is_none();
        let dir = s.dir.clone();
        let file = dir.join(format!("{}.json", s.id));
        let persist = move || {
            for (path, rope) in writes {
                write(&path, &mut rope.chunks())?;
            }
            if update {
                match &text {
                    Some(text) => write(&file, &mut std::iter::once(text.as_str()))?,
                    None => match fs::remove_file(&file) {
                        Ok(()) => crate::fsutil::sync_parent(&file)?,
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e),
                    },
                }
            }
            // Only now that the session doesn't name them.
            for (name, _) in old.into_values() {
                let _ = fs::remove_file(dir.join(name));
            }
            Ok(text)
        };
        if background {
            match std::thread::Builder::new().spawn(persist) {
                Ok(worker) => s.pending = Some(Pending { previous, worker }),
                Err(e) => {
                    s.saved = None;
                    s.copies = previous;
                    return Err(e);
                }
            }
        } else {
            match persist() {
                Ok(text) => s.saved = text,
                Err(e) => {
                    s.saved = None;
                    s.copies = previous;
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    // ---- starting --------------------------------------------------------------

    /// Opens what `start` asks for, and keeps a session from now on.
    pub fn start_session(&mut self, start: Start, folder: &Path) {
        if self.resume_restart() {
            return;
        }
        let Some(state) = self.state_dir.clone().filter(|_| self.opts.session) else {
            return;
        };
        let all = sessions(&state, folder);
        prune(&all);
        match start {
            Start::New(name) => self.begin_session(folder, name, false),
            Start::Choose => {
                self.begin_session(folder, None, false);
                self.session_menu();
            }
            Start::Named(name) => {
                self.begin_session(folder, None, false);
                self.open_named_session(&name);
            }
            Start::Last => {
                match all.first() {
                    Some(last) if last.busy => {
                        self.begin_session(folder, None, false);
                        self.say(
                            "the last session is open in another mmte, so this is a new one (:session lists them)",
                        );
                    }
                    Some(last) if self.resume(last) => {}
                    _ => self.begin_session(folder, None, false),
                }
                self.name_after_repo(folder, &all);
            }
            Start::File(path) => {
                let full = std::path::absolute(&path).unwrap_or_else(|_| path.clone());
                let has = |i: &&Info| !i.busy && i.unsaved.contains(&full);
                let left = list(&dir_for_files(&state));
                if left.iter().find(has).is_some_and(|i| self.resume(i)) {
                    self.switch_file(&path.to_string_lossy(), false);
                    return self.say("resumed your unsaved changes (u goes back to the file)");
                }
                self.begin_session(folder, None, true);
                if all.iter().any(|i| has(&i)) {
                    self.say("a session here has unsaved changes to this file (:session lists them)");
                }
            }
        }
    }

    /// The session `mmte` opens on its own has the repository's name, unless it has
    /// one already or another session here is called that.
    fn name_after_repo(&mut self, folder: &Path, all: &[Info]) {
        let Some(name) = repo_name(folder) else { return };
        let taken = all.iter().any(|i| i.name.as_ref() == Some(&name));
        if let Some(s) = self.session.as_mut().filter(|s| s.name.is_none() && !taken) {
            s.name = Some(name);
        }
    }

    /// Says something, unless there is an error to read.
    fn say(&mut self, text: &str) {
        if !self.message.as_ref().is_some_and(|m| m.error) {
            self.info(text);
        }
    }

    /// Keeps a new session from now on.
    fn begin_session(&mut self, folder: &Path, name: Option<String>, single: bool) {
        let Some(state) = self.state_dir.clone() else { return };
        let dir = match single {
            true => dir_for_files(&state),
            false => dir_for(&state, folder),
        };
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let id = format!("{:x}-{:x}", now.unwrap_or_default().as_nanos(), std::process::id());
        self.session = lock(&dir, &id).map(|lock| Session {
            dir,
            folder: folder.to_path_buf(),
            id,
            name,
            single,
            saved: None,
            copies: HashMap::new(),
            next_copy: 0,
            failed: false,
            pending: None,
            _lock: lock,
        });
    }

    /// Opens a session from disk and keeps it from now on. Without one, or when
    /// another mmte has it, nothing changes.
    fn resume(&mut self, info: &Info) -> bool {
        let Some(lock) = lock(&info.dir, &info.id) else {
            return false;
        };
        let Some(session) = read(&info.dir.join(format!("{}.json", info.id))) else {
            return false;
        };
        let Some(copies) = self.open_session(&session, Some(&info.dir)) else {
            return false;
        };
        // New copies get names of their own: one that couldn't be read stays.
        let used = |name: &str| name.rsplit('.').nth(1).and_then(|n| n.parse().ok()).unwrap_or(0);
        let named = session["files"].as_array().into_iter().flatten();
        let next_copy = named.filter_map(|f| f["copy"].as_str()).map(used).max().unwrap_or(0);
        self.session = Some(Session {
            dir: info.dir.clone(),
            folder: PathBuf::from(session["folder"].as_str().unwrap_or_default()),
            id: info.id.clone(),
            name: info.name.clone(),
            single: session["single"] == true,
            saved: None,
            copies,
            next_copy,
            failed: false,
            pending: None,
            _lock: lock,
        });
        true
    }

    /// Leaves what is open for the mmte that `:restart` starts.
    pub fn save_for_restart(&mut self) {
        let Some(state) = self.state_dir.clone() else { return };
        if let Some(s) = &mut self.session {
            let _ = s.finish();
        }
        let session = self.session.take();
        if let Some(text) = self.session_text(session.as_ref()) {
            let _ = write(&restart_file(&state), &mut std::iter::once(text.as_str()));
        }
        self.session = session;
    }

    /// Opens what the mmte before `:restart` had open, and goes on with its session.
    fn resume_restart(&mut self) -> bool {
        let Some(state) = self.state_dir.clone() else {
            return false;
        };
        let file = restart_file(&state);
        let session = read(&file);
        let _ = fs::remove_file(&file);
        let Some(session) = session else { return false };
        let folder = session["folder"].as_str().filter(|_| self.opts.session).map(Path::new);
        let single = session["single"] == true;
        if let Some(folder) = folder {
            // With its copies of what is unsaved. `mmte FILE` has one only for those.
            let all = match single {
                true => list(&dir_for_files(&state)),
                false => sessions(&state, folder),
            };
            let same = all.iter().find(|i| session["id"] == *i.id);
            if same.is_some_and(|i| self.resume(i)) {
                return true;
            }
        }
        if self.open_session(&session, None).is_none() {
            return false;
        }
        if let Some(folder) = folder {
            self.begin_session(folder, None, single);
        }
        true
    }

    /// Replaces what is open with a session's files. Returns the copies in use, or
    /// `None` when there is nothing left to open, and then changes nothing.
    fn open_session(&mut self, session: &Value, dir: Option<&Path>) -> Option<HashMap<u64, (String, u64)>> {
        let here = std::env::current_dir().unwrap_or_default();
        let mut copies = HashMap::new();
        let files = session["files"].as_array()?;
        let kept = session["plugins"].as_object().into_iter().flatten();
        let kept = kept.filter_map(|(name, text)| Some((name.clone(), text.as_str()?.to_string())));
        let kept: BTreeMap<String, String> = kept.collect();
        if files.is_empty() && session["name"].is_string() {
            // Named, and nothing opened in it yet.
            self.clear_files();
            self.plugins.load(kept);
            self.attach_language();
            self.focus = Focus::Editor;
            return Some(copies);
        }
        // By their places in the session; those gone since are left out.
        let mut docs: Vec<Option<(Document, usize)>> = Vec::new();
        let mut tabs = Vec::new();
        for (i, f) in files.iter().enumerate() {
            let copy = f["copy"].as_str().zip(dir);
            // Only a file of this folder, whatever the session says.
            let copy = copy.filter(|(name, _)| !name.contains('/'));
            let text = copy.and_then(|(name, dir)| Some((name, fs::read_to_string(dir.join(name)).ok()?)));
            let path = f["path"].as_str().map(Path::new);
            let wanted = text.is_some() || i < MAX_FILES && path.is_some_and(Path::is_file);
            let doc = match path {
                _ if !wanted => None,
                Some(p) => Document::open(p.strip_prefix(&here).unwrap_or(p), self.undo_dir.clone()).ok(),
                None => Some(Document::empty()),
            };
            docs.push(doc.map(|mut doc| {
                if let Some((name, text)) = text {
                    // A missing original cannot supply the recovery copy's line endings.
                    if doc.disk_stamp().is_none() {
                        if let (Some(crlf), Some(newline)) =
                            (f["line_endings"][0].as_bool(), f["line_endings"][1].as_bool())
                        {
                            doc.restore_line_endings((crlf, newline));
                        }
                    }
                    doc.recover(&text, Stamp::from_numbers(&f["disk"]), f["disk_hash"].as_u64());
                    if doc.is_modified() {
                        copies.insert(doc.id, (name.to_string(), doc.version));
                    }
                }
                let numbered = doc.path.clone().map_or(Numbered::Unnamed(doc.id), Numbered::File);
                tabs.push((number(f, "tab"), numbered));
                let cursor = position(&doc, number(f, "line"), number(f, "col"));
                (doc, cursor)
            }));
        }
        let first = docs.iter().position(Option::is_some)?;
        tabs.sort_by_key(|(tab, _)| *tab);

        let mut focused = None;
        let layout = Saved::read(&session["windows"], &mut |w| {
            let file = number(w, "file");
            let (doc, _) = docs.get(file).filter(|_| w["file"].is_u64())?.as_ref()?;
            let cursor = position(doc, number(w, "line"), number(w, "col"));
            let top = number(w, "top").min(doc.len_lines().saturating_sub(1));
            if w["focused"] == true {
                focused = Some((file, cursor, top));
            }
            Some((doc.id, cursor, top))
        });
        // The window with the cursor may have shown a file that is gone.
        let (file, cursor, top) = focused.unwrap_or_else(|| {
            let cursor = docs[first].as_ref().map_or(0, |(_, c)| *c);
            (first, cursor, 0)
        });
        let (doc, _) = docs[file].take()?;

        self.clear_files();
        self.plugins.load(kept);
        self.numbered = tabs.into_iter().map(|(_, n)| n).collect();
        self.parked = docs
            .into_iter()
            .flatten()
            .map(|(doc, cursor)| Parked { doc, cursor })
            .collect();
        self.doc = doc;
        self.regs.file_name = self.doc.path.as_ref().map(|p| p.display().to_string());
        self.view.top = top;
        self.view.skip = 0;
        self.set_cursor(cursor);
        if let Some(layout) = layout.filter(|_| focused.is_some()) {
            self.restore_windows(layout);
        }
        self.sync_doc_global_marks();
        self.attach_language();

        let panel = session["panel"].as_str();
        let view = self.panel_views().into_iter().find(|v| Some(v.label().1) == panel);
        // Without the dock a page is only up while it is used.
        if let Some(view) = view.filter(|v| self.opts.dock && !self.view_shown(*v)) {
            self.toggle_view(view);
        }
        self.focus = Focus::Editor;
        let mut text = format!("resumed {}", plural(self.parked.len() + 1, "file"));
        if !copies.is_empty() {
            text += &format!(", {} with unsaved changes", copies.len());
        }
        self.say(&text);
        Some(copies)
    }

    /// Closes every file and split. What was unsaved is lost, or in the session.
    fn clear_files(&mut self) {
        self.plugins.load(Default::default());
        self.save_global_marks();
        if self.gui() {
            self.pause_typing();
        }
        self.explore = None;
        self.close_popups();
        self.parked.clear();
        self.reset_windows();
        self.doc = Document::empty();
        self.regs.file_name = None;
        self.mode = self.rest_mode();
        self.cursor = 0;
        self.want_col = 0;
        self.view = Default::default();
    }

    // ---- :session --------------------------------------------------------------

    /// `:session`, `:session new [NAME]`, `:session name NAME` and `:session NAME`.
    pub(crate) fn session_command(&mut self, args: &str) {
        if !self.sessions_on() {
            return;
        }
        let (word, rest) = args.split_once(' ').unwrap_or((args, ""));
        let rest = rest.trim();
        match word {
            "" => self.session_menu(),
            "new" => self.new_session((!rest.is_empty()).then(|| rest.to_string())),
            "name" if rest.is_empty() => self.error("E471: Argument required"),
            "name" => {
                if let Some(s) = &mut self.session {
                    if s.single {
                        return self.error("mmte FILE has no session to name (:session new starts one)");
                    }
                    s.name = Some(rest.to_string());
                }
                self.save_session();
                self.info(format!("this session is {rest}"));
            }
            _ => self.open_named_session(args),
        }
    }

    /// The folder's sessions, and what `mmte FILE` left unsaved.
    pub(crate) fn all_sessions(&self) -> Vec<Info> {
        let (Some(state), Some(s)) = (&self.state_dir, &self.session) else {
            return Vec::new();
        };
        let mut all = sessions(state, &s.folder);
        all.extend(list(&dir_for_files(state)));
        all
    }

    pub(crate) fn session_names(&self) -> Vec<String> {
        self.all_sessions().into_iter().filter_map(|i| i.name).collect()
    }

    /// The id of the session that is open, or nothing while sessions are off.
    pub(crate) fn session_id(&self) -> String {
        self.session.as_ref().map(|s| s.id.clone()).unwrap_or_default()
    }

    /// The session that is open, as it is now.
    pub(crate) fn current_session(&self) -> Option<Info> {
        let s = self.session.as_ref().filter(|_| self.opts.session)?;
        let path = |d: &Document| match &d.path {
            Some(p) => std::path::absolute(p).unwrap_or_else(|_| p.clone()),
            None => PathBuf::new(),
        };
        let docs = || self.docs().map(|(d, _)| d);
        Some(Info {
            dir: s.dir.clone(),
            id: s.id.clone(),
            name: s.name.clone(),
            files: docs()
                .filter(|d| d.path.is_some() || d.is_modified())
                .map(path)
                .collect(),
            unsaved: docs().filter(|d| d.is_modified()).map(path).collect(),
            when: SystemTime::now(),
            busy: true,
        })
    }

    pub(crate) fn is_current(&self, info: &Info) -> bool {
        self.session.as_ref().is_some_and(|s| s.id == info.id)
    }

    fn session_menu(&mut self) {
        self.save_session();
        let list = self.all_sessions();
        if list.is_empty() {
            return self.info("no sessions in this folder yet");
        }
        let items = list.iter().map(|i| (i.label(), i.detail(self.is_current(i)))).collect();
        let title = format!("Sessions ({})", list.len());
        let mut menu = Menu::new(title, items, MenuAction::Sessions { list });
        menu.filter = crate::api::Filter::Fuzzy;
        menu.refilter();
        self.open_menu(menu);
    }

    fn open_named_session(&mut self, name: &str) {
        match self
            .all_sessions()
            .into_iter()
            .find(|i| i.name.as_deref() == Some(name))
        {
            Some(info) => self.switch_session(&info),
            None => self.error(format!("no session called {name} here (:session lists them)")),
        }
    }

    /// Saves the session. Returns whether everything unsaved, if anything, is in it.
    pub(crate) fn keep_unsaved(&mut self) -> bool {
        self.save_session() || !self.docs().any(|(d, _)| d.is_modified())
    }

    /// Whether what is open can be put away: what is unsaved must be in the session.
    fn put_away(&mut self) -> bool {
        if !self.keep_unsaved() {
            self.error("E37: No write since last change, and no copy could be kept");
            return false;
        }
        true
    }

    /// Puts this session away as it is, unsaved changes and all, and opens another.
    pub(crate) fn switch_session(&mut self, info: &Info) {
        if self.is_current(info) {
            return self.info("this is the session you are in");
        }
        if info.busy {
            return self.error("that session is open in another mmte");
        }
        if !self.put_away() {
            return;
        }
        let page = self.sessions_shown();
        if !self.resume(info) {
            self.session_view.stale = true;
            return self.error("that session has no files left to open");
        }
        self.session_changed(page);
        if let Some(name) = &info.name {
            self.info(format!("session {name}"));
        }
    }

    /// Another session is open now. The sessions page stays up if it was, whatever
    /// the panel showed in that session, for going on to the next one.
    fn session_changed(&mut self, page: bool) {
        if page {
            self.show_sessions(true);
        }
        self.session_view.stale = true;
        self.focus = Focus::Editor;
    }

    fn new_session(&mut self, name: Option<String>) {
        if !self.put_away() {
            return;
        }
        let Some(folder) = self.session.take().map(|s| s.folder.clone()) else {
            return;
        };
        let text = match &name {
            Some(n) => format!("a new session: {n}"),
            None => "a new session (:session goes back to the last one)".into(),
        };
        let page = self.sessions_shown();
        self.clear_files();
        self.attach_language();
        self.begin_session(&folder, name, false);
        self.session_changed(page);
        self.info(text);
        // One with a name is there from the start.
        self.save_session();
    }

    // ---- :Session and :Session_Delete --------------------------------------------

    fn sessions_on(&mut self) -> bool {
        let on = self.session.is_some() && self.opts.session;
        if !on {
            self.error("sessions are off (session = true in config.toml turns them on)");
        }
        on
    }

    /// `:Session NAME` goes to the session with that name, made if there is none.
    /// Without a name it opens the sessions page.
    pub(crate) fn go_to_session(&mut self, name: &str) {
        if !self.sessions_on() {
            return;
        }
        if name.is_empty() {
            return self.toggle_sessions();
        }
        let found = self.sessions_called(name).into_iter().next();
        match found {
            Some(info) => self.switch_session(&info),
            None => self.new_session(Some(name.to_string())),
        }
    }

    /// The sessions with a name, the one that is open first.
    fn sessions_called(&self, name: &str) -> Vec<Info> {
        let here = self.current_session();
        let id = self.session_id();
        let others = self.all_sessions().into_iter().filter(|i| i.id != id);
        here.into_iter()
            .chain(others)
            .filter(|i| i.name.as_deref() == Some(name))
            .collect()
    }

    /// `:Session_Delete NAME`, with `!` for one that has unsaved changes.
    pub(crate) fn delete_named_session(&mut self, name: &str, force: bool) {
        if !self.sessions_on() {
            return;
        }
        if name.is_empty() {
            return self.error("E471: Argument required");
        }
        match &self.sessions_called(name)[..] {
            [] => self.error(format!("no session called {name} here (:Session lists them)")),
            [info] => self.delete_session(info, force),
            all => self.error(format!(
                "{} sessions are called {name} (:Session lists them, d there deletes one)",
                all.len()
            )),
        }
    }

    /// Deletes a session: what mmte keeps of it, and never the files that were open in
    /// it. From the one that is open, mmte goes on to the last used of the others.
    pub(crate) fn delete_session(&mut self, info: &Info, force: bool) {
        let title = info.title();
        if !info.unsaved.is_empty() && !force {
            return self.error(format!("E37: {title} has unsaved changes (add ! to delete it anyway)"));
        }
        self.session_view.stale = true;
        if !self.is_current(info) {
            let Some(_lock) = lock(&info.dir, &info.id) else {
                return self.error("that session is open in another mmte");
            };
            return match remove(&info.dir, &info.id) {
                Ok(()) => self.info(format!("deleted session {title}")),
                Err(e) => self.error(format!("can't delete session {title}: {e}")),
            };
        }
        if let Some(s) = &mut self.session {
            let _ = s.finish();
        }
        if let Err(e) = remove(&info.dir, &info.id) {
            return self.error(format!("can't delete session {title}: {e}"));
        }
        let Some(folder) = self.session.take().map(|s| s.folder.clone()) else {
            return;
        };
        let (page, focus) = (self.sessions_shown(), self.focus);
        let state = self.state_dir.clone().unwrap_or_default();
        let others = sessions(&state, &folder);
        if !others.iter().any(|i| !i.busy && self.resume(i)) {
            self.clear_files();
            self.attach_language();
            self.begin_session(&folder, None, false);
        }
        self.session_changed(page);
        if page {
            self.focus = focus;
        }
        self.info(format!("deleted session {title}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_manifest_preserves_the_previous_generation() {
        let dir = std::env::temp_dir().join(format!("mmte-generations-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut ed = Editor::new(Document::empty());
        ed.set_state_dir(Some(dir.join("state")));
        ed.start_session(Start::New(None), &dir);
        ed.doc.insert(0, "old");
        assert!(ed.save_session());
        let s = ed.session.as_ref().unwrap();
        let old = s.dir.join(&s.copies[&ed.doc.id].0);
        let manifest = s.dir.join(format!("{}.json", s.id));
        let held = manifest.with_extension("held");
        fs::rename(&manifest, &held).unwrap();
        fs::create_dir(&manifest).unwrap();
        ed.doc.insert(0, "new ");
        assert!(!ed.save_session());
        assert_eq!(fs::read(&old).unwrap(), b"old");
        fs::remove_dir(&manifest).unwrap();
        fs::rename(held, manifest).unwrap();
        assert!(ed.save_session());
        let s = ed.session.as_ref().unwrap();
        assert_eq!(fs::read(s.dir.join(&s.copies[&ed.doc.id].0)).unwrap(), b"new old");
        assert!(!old.exists());
    }

    #[test]
    fn retry_a_failed_background_snapshot_without_another_edit() {
        let dir = std::env::temp_dir().join(format!("mmte-retry-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut ed = Editor::new(Document::empty());
        ed.set_state_dir(Some(dir.join("state")));
        ed.start_session(Start::New(None), &dir);
        ed.doc.insert(0, &"x".repeat(BACKGROUND_BYTES));
        let s = ed.session.as_ref().unwrap();
        let blocked = s.dir.join(format!("{}.1.copy", s.id));
        fs::create_dir(&blocked).unwrap();
        ed.session_tick();
        let s = ed.session.as_mut().unwrap();
        assert!(s.finish().is_err());
        assert!(s.copies.is_empty());
        assert!(!s.dir.join(format!("{}.json", s.id)).exists());
        fs::remove_dir(blocked).unwrap();
        assert!(ed.save_session());
        let s = ed.session.as_ref().unwrap();
        assert!(s.dir.join(&s.copies[&ed.doc.id].0).is_file());
        drop(ed);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn explicit_save_waits_and_keeps_edits_after_snapshot() {
        let dir = std::env::temp_dir().join(format!("mmte-snapshot-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut ed = Editor::new(Document::empty());
        ed.set_state_dir(Some(dir.join("state")));
        ed.start_session(Start::New(None), &dir);
        ed.doc.insert(0, &"x".repeat(BACKGROUND_BYTES));
        ed.session_tick();
        assert!(ed.session.as_ref().unwrap().pending.is_some());
        ed.doc.insert(0, "latest");
        assert!(ed.save_session());
        let s = ed.session.as_ref().unwrap();
        assert!(s.pending.is_none());
        let (name, version) = &s.copies[&ed.doc.id];
        assert_eq!(*version, ed.doc.version);
        assert_eq!(fs::read_to_string(s.dir.join(name)).unwrap(), ed.doc.text.to_string());
        drop(ed);
        fs::remove_dir_all(dir).unwrap();
    }
}
