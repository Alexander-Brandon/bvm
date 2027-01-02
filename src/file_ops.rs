//! Making, renaming and deleting files and folders from the file tree and
//! `:Explore`: `:New`, `:Rename` and moving to the Trash.
//!
//! Nothing here overwrites a file. Open files follow a rename, whether they were
//! renamed themselves or are in a folder that was: the text with its unsaved changes,
//! its undo history, marks, tab and number stay.

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::buffers::{Numbered, same_file};
use crate::editor::Editor;
use crate::explorer::{Explorer, Focus};
use crate::fsutil;
use crate::ide::{Applied, Menu, MenuAction, rel_path};
use crate::lsp::{Pending, path_to_uri};
use crate::session::plural;

/// How long language servers get to say what else a rename changes.
const ANSWER_TIME: Duration = Duration::from_secs(3);

/// A rename that waits for the edits of language servers.
pub(crate) struct Renaming {
    from: PathBuf,
    to: PathBuf,
    /// Servers that haven't answered.
    waiting: usize,
    pub(crate) until: Instant,
    /// Places changed, and in how many open files.
    edits: usize,
    open: usize,
    failed: Option<String>,
}

/// The command that moves a file to the Trash; the path is added to it.
pub(crate) fn trash_command() -> Vec<String> {
    let command: &[&str] = if cfg!(target_os = "macos") {
        &["/usr/bin/trash"]
    } else {
        &["gio", "trash"]
    };
    command.iter().map(|s| s.to_string()).collect()
}

/// Where `path` is, with links in its folders followed but not one it names itself:
/// that is what gets renamed or deleted. The file need not exist.
pub(crate) fn place(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    match (abs.parent().map(fs::canonicalize), abs.file_name()) {
        (Some(Ok(dir)), Some(name)) => dir.join(name),
        _ => abs,
    }
}

/// `path` with the folder or file `from` at its start replaced by `to`.
fn moved(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    Some(if rest.as_os_str().is_empty() {
        to.to_path_buf()
    } else {
        to.join(rest)
    })
}

/// `.` and `..` name a folder by its place, not something to rename or delete.
fn has_name(path: &Path) -> bool {
    matches!(path.components().next_back(), Some(Component::Normal(_)))
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// A name for `:Rename`, where a space ends one.
fn escape(name: &str) -> String {
    name.replace('\\', "\\\\").replace(' ', "\\ ")
}

/// The names in `args`: `\` keeps the space or `\` after it.
fn split_names(args: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut chars = args.trim_start().chars().peekable();
    while let Some(c) = chars.next() {
        let last = out.last_mut().expect("never empty");
        match c {
            '\\' if matches!(chars.peek(), Some(' ' | '\\')) => last.extend(chars.next()),
            ' ' if last.is_empty() => {}
            ' ' => out.push(String::new()),
            c => last.push(c),
        }
    }
    out.retain(|s| !s.is_empty());
    out
}

impl Editor {
    fn listing(&self) -> Option<&Explorer> {
        match &self.explore {
            Some(ex) => Some(ex),
            None => self
                .tree
                .as_ref()
                .filter(|_| self.focus == Focus::Tree && self.tree_shown()),
        }
    }

    /// A path typed for a file command: from the listed folder, or mmte's without one.
    fn listed_path(&self, typed: &str) -> PathBuf {
        let typed = PathBuf::from(crate::languages::expand_home(typed));
        match self.listing() {
            Some(ex) => ex.dir.join(typed),
            None => typed,
        }
    }

    /// `a`, `r` and `d` in a listing. Returns whether `c` was one of them.
    pub(crate) fn file_key(&mut self, c: char) -> bool {
        if !matches!(c, 'a' | 'r' | 'd') {
            return false;
        }
        if c == 'a' {
            self.open_cmdline(':', "New ".into(), None, None);
            return true;
        }
        let Some(ex) = self.listing() else { return true };
        let Some(entry) = ex.entries.get(ex.selected).filter(|e| e.name != "..") else {
            self.info("select a file or folder first");
            return true;
        };
        if c == 'r' {
            let name = escape(&entry.name);
            self.open_cmdline(':', format!("Rename {name} {name}"), None, None);
        } else {
            let path = ex.dir.join(&entry.name);
            self.ask_trash(path);
        }
        true
    }

    /// Reads what shows files again, with the listing's cursor on `on` if it is there.
    fn files_changed(&mut self, on: Option<&Path>) {
        for ex in [&mut self.tree, &mut self.explore].into_iter().flatten() {
            ex.reload();
            let shown = on.and_then(|p| p.strip_prefix(&ex.dir).ok()?.components().next());
            let name = shown.map(|c| c.as_os_str().to_string_lossy().into_owned());
            if let Some(i) = name.and_then(|n| ex.entries.iter().position(|e| e.name == n)) {
                ex.selected = i;
            }
        }
        self.git_view.stale = true;
        self.search_again();
    }

    /// `:New PATH`: an empty file, or a folder when the name ends in `/`.
    pub(crate) fn new_file(&mut self, arg: &str) {
        if arg.is_empty() {
            return self.error("a name is needed: :New notes.txt, or :New notes/ for a folder");
        }
        let path = self.listed_path(arg);
        let shown = rel_path(&path);
        if exists(&path) {
            return self.error(format!("E13: {shown} exists already"));
        }
        let made = if arg.ends_with('/') {
            fs::create_dir_all(&path)
        } else {
            let folder = path.parent().map_or(Ok(()), fs::create_dir_all);
            // Fails should it have come to exist since.
            folder.and_then(|_| {
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .map(drop)
            })
        };
        match made {
            Ok(()) => {
                self.files_changed(Some(&place(&path)));
                self.info(format!("made {shown}"));
            }
            Err(e) => self.error(format!("can't make {shown}: {e}")),
        }
    }

    /// Why `path` can't be renamed or deleted, if it can't.
    fn stays(&self, path: &Path) -> Option<String> {
        let shown = rel_path(path);
        if !has_name(path) || !exists(path) {
            return Some(format!("no file or folder {shown}"));
        }
        let here = std::env::current_dir().and_then(fs::canonicalize);
        let real = fs::canonicalize(path);
        match (here, real) {
            (Ok(here), Ok(real)) if here.starts_with(&real) => Some(format!("mmte is running in {shown}")),
            _ => None,
        }
    }

    /// The open documents at or below `at`, a [`place`]: their ids and where they are.
    fn docs_under(&self, at: &Path) -> Vec<(u64, PathBuf)> {
        let docs = std::iter::once(&self.doc).chain(self.parked.iter().map(|p| &p.doc));
        docs.filter_map(|d| Some((d.id, place(d.path.as_deref()?))))
            .filter(|(_, p)| p.starts_with(at))
            .collect()
    }

    /// `:Rename FROM TO`: also moves, into a folder when `TO` is one and ends in `/`. For a
    /// file the folder is made if there is none; a folder gets that name then.
    pub(crate) fn rename_file(&mut self, args: &str) {
        let names = split_names(args);
        let [from, to] = &names[..] else {
            return self.error("two names are needed: :Rename old new, with \\ before a space in a name");
        };
        let into = to.ends_with('/');
        let (from, mut to) = (self.listed_path(from), self.listed_path(to));
        if let Some(name) = from.file_name().filter(|_| into && (to.is_dir() || !from.is_dir())) {
            to.push(name);
        }
        if self.renaming.is_some() {
            return self.error("still renaming another file");
        }
        if self.can_rename(&from, &to) && !self.ask_before_rename(&from, &to) {
            self.move_file(&from, &to);
        }
    }

    /// Asks the language servers that care what else has to change, such as imports.
    /// Returns whether one was asked: then [`Editor::rename_answered`] goes on.
    fn ask_before_rename(&mut self, from: &Path, to: &Path) -> bool {
        let (old, new) = (place(from), place(to));
        // For a folder, all of them: they know what is in it.
        let language = (!old.is_dir()).then(|| {
            let found = self.runtime.as_ref()?.languages.detect(Some(&old), "")?;
            Some(found.name.clone())
        });
        self.lsp_sync();
        let seen = self.versions();
        self.rename_ticket += 1;
        let ticket = self.rename_ticket;
        let files = json!({"files": [{"oldUri": path_to_uri(&old), "newUri": path_to_uri(&new)}]});
        let mut waiting = 0;
        for s in self.lsp.servers.iter_mut().flatten() {
            let cares = s.caps.pointer("/workspace/fileOperations/willRename").is_some();
            let its = language.as_ref().is_none_or(|l| l.as_ref() == Some(&s.language));
            if s.ready && cares && its && old.starts_with(&s.root) {
                let seen = seen.clone();
                s.request(
                    "workspace/willRenameFiles",
                    files.clone(),
                    Pending::RenameFile { ticket, seen },
                );
                waiting += 1;
            }
        }
        if waiting > 0 {
            self.renaming = Some(Renaming {
                from: from.to_path_buf(),
                to: to.to_path_buf(),
                waiting,
                until: Instant::now() + ANSWER_TIME,
                edits: 0,
                open: 0,
                failed: None,
            });
        }
        waiting > 0
    }

    pub(crate) fn renaming_is(&self, ticket: u64) -> bool {
        self.renaming.is_some() && self.rename_ticket == ticket
    }

    /// A server's edits for the rename were made, or not. The file moves after the last.
    pub(crate) fn rename_answered(&mut self, done: Result<Applied, String>) {
        let Some(r) = self.renaming.as_mut() else { return };
        r.waiting -= 1;
        match done {
            Ok(a) => {
                (r.edits, r.open) = (r.edits + a.edits, r.open + a.open);
                r.failed = a.skipped_note().or(r.failed.take());
            }
            Err(e) => r.failed = Some(e),
        }
        if r.waiting == 0 {
            self.finish_rename();
        }
    }

    /// Renames without the servers' edits when they take too long.
    pub(crate) fn rename_overdue(&mut self) {
        if let Some(r) = self.renaming.as_mut().filter(|r| r.until <= Instant::now()) {
            r.failed = Some("the language server took too long to say what else changes".into());
            self.finish_rename();
        }
    }

    fn finish_rename(&mut self) {
        let Some(r) = self.renaming.take() else { return };
        // Something may have happened to the files since.
        if !self.can_rename(&r.from, &r.to) || !self.move_file(&r.from, &r.to) {
            return;
        }
        self.lsp_sync();
        let mut text = self.message.as_ref().map_or(String::new(), |m| m.text.clone());
        if r.edits > 0 {
            text = format!("{text}; updated {}", plural(r.edits, "place"));
        }
        if r.open > 0 {
            text = format!("{text} (:wa saves them)");
        }
        match r.failed {
            Some(why) => self.error(format!("{text}, but {why}")),
            None => self.info(text),
        }
    }

    /// Whether `from` can become `to`; says why not.
    fn can_rename(&mut self, from: &Path, to: &Path) -> bool {
        let why = self.rename_problem(from, to);
        let can = why.is_none() && place(from) != place(to);
        if let Some(why) = why {
            self.error(why);
        }
        can
    }

    fn rename_problem(&self, from: &Path, to: &Path) -> Option<String> {
        if let Some(why) = self.stays(from) {
            return Some(why);
        }
        if !has_name(to) {
            return Some(format!("not a name: {}", rel_path(to)));
        }
        let (old, new) = (place(from), place(to));
        if old == new {
            return None;
        }
        let recased = recased(&old, &new);
        if exists(to) && !recased {
            return Some(format!("E13: {} exists already", rel_path(to)));
        }
        if !recased && !self.docs_under(&new).is_empty() {
            return Some(format!("{} is open, though not saved yet", rel_path(to)));
        }
        new.starts_with(&old).then(|| "a folder can't go into itself".into())
    }

    /// Renames, once [`Editor::can_rename`] said yes. Returns whether it worked.
    fn move_file(&mut self, from: &Path, to: &Path) -> bool {
        let old = place(from);

        // Where everything is, while the old path still leads there.
        let real_old = fs::canonicalize(&old).ok();
        let docs = self.docs_under(&old);
        let numbers: Vec<Option<PathBuf>> = self
            .numbered
            .iter()
            .map(|n| match n {
                Numbered::File(p) => Some(place(p)),
                _ => None,
            })
            .collect();
        let jumps: Vec<Option<PathBuf>> = self.jumps.iter().map(|j| j.path.as_deref().map(place)).collect();
        let problems = self.ide.problems.under(|p| place(p).starts_with(&old));

        let folder = to.parent().map_or(Ok(()), fs::create_dir_all);
        let done = folder.and_then(|_| match recased(&old, &place(to)) {
            true => fs::rename(&old, to),
            // Something may have made a file there since `can_rename`.
            false => fsutil::rename_new(&old, to),
        });
        if let Err(e) = done {
            self.error(match e.kind() == ErrorKind::AlreadyExists && exists(to) {
                true => format!("E13: {} exists already", rel_path(to)),
                false => format!("can't rename {}: {e}", rel_path(from)),
            });
            return false;
        }
        let new = place(to);

        for path in problems {
            self.ide.problems.set(0, path, &[]);
        }
        for (id, at) in docs {
            if let Some(path) = moved(&at, &old, &new) {
                self.doc_moved(id, path);
            }
        }
        for (i, at) in numbers.into_iter().enumerate() {
            let Some(at) = at else { continue };
            if let Some(path) = moved(&at, &old, &new) {
                self.numbered[i] = Numbered::File(path);
            } else if at.starts_with(&new) {
                // A file that had this name before.
                self.numbered[i] = Numbered::Gone;
            }
        }
        for (jump, at) in self.jumps.iter_mut().zip(jumps) {
            if let Some(path) = at.and_then(|at| moved(&at, &old, &new)) {
                jump.path = Some(path);
            }
        }
        if let (Some(real_old), Ok(real_new)) = (real_old, fs::canonicalize(&new)) {
            for m in self.global_marks.values_mut() {
                if let Some(path) = moved(&m.path, &real_old, &real_new) {
                    m.path = path;
                }
            }
            self.save_global_marks();
            if let Some(dir) = &self.undo_dir {
                crate::document::move_undo(dir, &real_old, &real_new);
            }
        }
        for ex in [&mut self.tree, &mut self.explore].into_iter().flatten() {
            if let Some(dir) = moved(&ex.dir, &old, &new) {
                ex.dir = dir;
            }
        }
        self.files_changed(Some(&new));
        self.info(format!("{} is now {}", rel_path(&old), rel_path(&new)));
        true
    }

    /// The open document `id` has another path now.
    fn doc_moved(&mut self, id: u64, path: PathBuf) {
        if self.diff.as_ref().is_some_and(|d| d.doc == id) {
            self.close_diff();
        }
        self.lsp_close(id);
        let docs = std::iter::once(&mut self.doc).chain(self.parked.iter_mut().map(|p| &mut p.doc));
        let Some(doc) = docs.into_iter().find(|d| d.id == id) else {
            return;
        };
        // One opened by a path from mmte's folder still has such a path.
        let here = std::env::current_dir().and_then(fs::canonicalize).ok();
        let short = here.and_then(|h| path.strip_prefix(h).ok().map(Path::to_path_buf));
        let relative = doc.path.as_deref().is_some_and(Path::is_relative);
        doc.path = Some(short.filter(|_| relative).unwrap_or(path));
        self.windows.detach(id);
        if self.doc.id == id {
            self.regs.file_name = Some(self.doc.display_name());
            // With the same language, what was set for the file stays.
            if self.attach_options().0.language == self.language {
                self.lsp_attach();
            } else {
                self.attach_language();
            }
            self.lsp_sync();
        }
    }

    /// Asks before moving `path` to the Trash.
    fn ask_trash(&mut self, path: PathBuf) {
        if let Some(why) = self.stays(&path) {
            return self.error(why);
        }
        let folder = fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir());
        let under = self.docs_under(&place(&path));
        let docs = std::iter::once(&self.doc).chain(self.parked.iter().map(|p| &p.doc));
        let unsaved = docs
            .filter(|d| d.is_modified() && under.iter().any(|(id, _)| *id == d.id))
            .count();
        let mut trash = "Move it to the Trash".to_string();
        if folder {
            trash += ", with all that is in it";
        }
        if unsaved > 0 {
            trash += &format!(" ({} with unsaved changes stay open)", plural(unsaved, "file"));
        }
        // First what loses nothing, as Enter takes it.
        let items = ["Keep it".to_string(), trash].map(|i| (i, String::new())).to_vec();
        let title = format!("Delete {}{}?", rel_path(&path), if folder { "/" } else { "" });
        self.open_menu(Menu::new(title, items, MenuAction::Trash { path }));
    }

    /// Moves `path` to the Trash and closes what was open of it. Text with unsaved
    /// changes stays, as text no file has.
    pub(crate) fn trash(&mut self, path: &Path) {
        if let Some(why) = self.stays(path) {
            return self.error(why);
        }
        let (at, shown) = (place(path), rel_path(path));
        let docs = self.docs_under(&at);
        let problems = self.ide.problems.under(|p| place(p).starts_with(&at));
        let Some((program, args)) = self.trash_command.split_first() else {
            return self.error("there is no Trash here");
        };
        let out = Command::new(program).args(args).arg(&at).stdin(Stdio::null()).output();
        let failed = match out {
            Err(e) => Some(format!("{program}: {e}")),
            Ok(o) if !o.status.success() || exists(&at) => {
                let why = String::from_utf8_lossy(&o.stderr);
                Some(why.lines().next().unwrap_or("it is still there").to_string())
            }
            Ok(_) => None,
        };
        if let Some(why) = failed {
            self.files_changed(None);
            return self.error(format!("can't move {shown} to the Trash: {why}"));
        }
        for path in problems {
            self.ide.problems.set(0, path, &[]);
        }
        // Showing another file would close it.
        let explore = self.explore.take();
        for (id, _) in docs {
            let all = std::iter::once(&mut self.doc).chain(self.parked.iter_mut().map(|p| &mut p.doc));
            let Some(doc) = all.into_iter().find(|d| d.id == id) else {
                continue;
            };
            if doc.is_modified() {
                doc.file_gone();
            } else {
                self.lsp_close(id);
                self.close_buffer(id);
            }
        }
        self.explore = explore;
        self.files_changed(None);
        self.info(format!("moved {shown} to the Trash"));
    }
}

/// Whether `new` is another name for the file at `old`: only its case changes.
fn recased(old: &Path, new: &Path) -> bool {
    let lower = |p: &Path| p.to_string_lossy().to_lowercase();
    use std::os::unix::fs::MetadataExt;
    // Distinct links can resolve to the same file. Compare the entries themselves.
    lower(old) == lower(new)
        && same_file(old, new)
        && matches!((fs::symlink_metadata(old), fs::symlink_metadata(new)),
            (Ok(a), Ok(b)) if (a.dev(), a.ino()) == (b.dev(), b.ino()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_with_spaces() {
        assert_eq!(split_names("a b"), ["a", "b"]);
        assert_eq!(split_names(r"  my\ notes.txt   b\\c "), ["my notes.txt", r"b\c"]);
        for name in ["plain", "two words", r"back\slash", r"both\ of them"] {
            assert_eq!(split_names(&escape(name)), [name]);
        }
    }

    /// Something made the file after the editor looked whether it was there.
    #[test]
    fn a_rename_never_replaces_a_file() {
        let dir = std::env::temp_dir().join(format!("mmte-rename-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (from, to) = (dir.join("a.txt"), dir.join("b.txt"));
        fs::write(&from, "ours\n").unwrap();
        fs::write(&to, "theirs\n").unwrap();
        let mut ed = Editor::new(crate::document::Document::open(&from, None).unwrap());
        assert!(!ed.move_file(&from, &to));
        assert!(ed.message.as_ref().unwrap().text.starts_with("E13:"));
        assert_eq!(fs::read_to_string(&to).unwrap(), "theirs\n");
        assert_eq!(fs::read_to_string(&from).unwrap(), "ours\n");
        assert_eq!(ed.doc.path.as_deref(), Some(&*from));
    }
}
