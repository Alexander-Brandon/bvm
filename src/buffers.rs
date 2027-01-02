//! Files kept open in the background, and the jump list.
//!
//! The editor shows one document at a time. Opening another parks the current
//! one, changes, undo history and language server state included, so going to a
//! definition in another file and coming back with `Ctrl-o` loses nothing.

use std::path::{Path, PathBuf};

use crate::document::Document;
use crate::editor::{Editor, Mode};

/// A document not on screen, and where its cursor was.
pub struct Parked {
    pub doc: Document,
    pub cursor: usize,
}

/// A place the cursor jumped from, for `Ctrl-o` and `Ctrl-i`. Kept as a line
/// and column so it stays meaningful while its file is parked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Jump {
    pub path: Option<PathBuf>,
    /// The document's id, to find one without a name.
    pub doc: u64,
    pub line: usize,
    pub col: usize,
}

/// Jump list length.
const MAX_JUMPS: usize = 100;
/// Unchanged files kept in the background; changed ones are always kept.
const MAX_PARKED: usize = 30;

/// Text without a file name that something was typed in.
fn is_unnamed(doc: &Document) -> bool {
    doc.path.is_none() && doc.is_modified()
}

pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

impl Editor {
    fn here(&self) -> Jump {
        Jump {
            path: self.doc.path.clone(),
            doc: self.doc.id,
            line: self.line(),
            col: self.col(),
        }
    }

    fn same_place(a: &Jump, b: &Jump) -> bool {
        a.line == b.line
            && match (&a.path, &b.path) {
                (Some(x), Some(y)) => same_file(x, y),
                (None, None) => a.doc == b.doc,
                _ => false,
            }
    }

    /// Records the cursor before a jump.
    pub(crate) fn push_jump(&mut self) {
        let here = self.here();
        self.jumps.push(here);
        if self.jumps.len() > MAX_JUMPS {
            self.jumps.remove(0);
        }
        self.jump_idx = self.jumps.len();
    }

    /// Drops entries for a line that has a later entry too, so `Ctrl-o` visits
    /// each place once, and those in text without a name that was closed. This is done as `Ctrl-o` or `Ctrl-i` starts, not when
    /// jumping.
    fn clean_jumps(&mut self) {
        let mut kept = Vec::with_capacity(self.jumps.len());
        let mut idx = self.jump_idx;
        let len = self.jumps.len();
        for from in 0..len {
            if self.jump_idx == from {
                idx = kept.len();
            }
            let later = self.jumps[from + 1..]
                .iter()
                .any(|j| Self::same_place(j, &self.jumps[from]));
            let j = &self.jumps[from];
            let gone = j.path.is_none() && !self.is_open(j.doc);
            if !later && !gone {
                kept.push(self.jumps[from].clone());
            }
        }
        if self.jump_idx == len {
            idx = kept.len();
        }
        self.jumps = kept;
        self.jump_idx = idx;
    }

    /// `Ctrl-o` (`forward` false) and `Ctrl-i`.
    pub(crate) fn jump_through(&mut self, forward: bool, count: usize) {
        self.clean_jumps();
        if self.jumps.is_empty() {
            return self.fail();
        }
        let in_range = |idx: usize| {
            if forward {
                idx + count < self.jumps.len()
            } else {
                idx >= count
            }
        };
        if !in_range(self.jump_idx) {
            return self.fail();
        }
        if self.jump_idx == self.jumps.len() {
            // Leaving the newest place: remember it, so Ctrl-i can come back.
            self.push_jump();
            self.jump_idx = self.jumps.len() - 1;
            if !forward && self.jump_idx < count {
                return self.fail();
            }
        }
        let target = if forward {
            self.jump_idx + count
        } else {
            match self.jump_idx.checked_sub(count) {
                Some(t) => t,
                None => return self.fail(),
            }
        };
        let Some(j) = self.jumps.get(target).cloned() else {
            return self.fail();
        };
        if let Some(p) = &j.path {
            let elsewhere = self.doc.path.as_deref().is_none_or(|cur| !same_file(cur, p));
            if elsewhere && !self.switch_file(&p.display().to_string(), false) {
                return;
            }
        } else if !self.switch_buffer(j.doc, false) {
            return;
        }
        self.jump_idx = target;
        let line = j.line.min(self.last_line());
        let col = j.col.min(self.max_col(line));
        self.set_cursor(self.doc.line_start(line) + col);
    }

    /// Opens `path` in place of the current document, which is parked when
    /// 'hidden' is set (or dropped when unchanged). `force` drops its changes.
    /// A parked copy of `path` comes back as it was left.
    pub(crate) fn switch_file(&mut self, path: &str, force: bool) -> bool {
        if self.doc.path.as_deref().is_some_and(|p| same_file(p, Path::new(path))) {
            self.leave_versions();
            return true;
        }
        if !self.can_leave(force) {
            return false;
        }
        let found = self
            .parked
            .iter()
            .position(|p| p.doc.path.as_deref().is_some_and(|q| same_file(q, Path::new(path))));
        let (doc, cursor) = match found {
            Some(i) => {
                let p = self.parked.remove(i);
                (p.doc, p.cursor)
            }
            None => match Document::open(Path::new(path), self.undo_dir.clone()) {
                Ok(doc) => (doc, 0),
                Err(e) => {
                    self.error(format!("\"{path}\": {e}"));
                    return false;
                }
            },
        };
        self.show_doc(doc, cursor, Some(path), force);
        true
    }

    /// Shows an open buffer by its document's id, which one without a name has too.
    /// `force` is as for [`Editor::switch_file`].
    pub(crate) fn switch_buffer(&mut self, id: u64, force: bool) -> bool {
        if self.doc.id == id {
            self.leave_versions();
            return true;
        }
        let Some(i) = self.parked.iter().position(|p| p.doc.id == id) else {
            return false;
        };
        if !self.can_leave(force) {
            return false;
        }
        let Parked { doc, cursor } = self.parked.remove(i);
        let name = doc.path.as_ref().map(|p| p.to_string_lossy().into_owned());
        self.show_doc(doc, cursor, name.as_deref(), force);
        true
    }

    fn is_open(&self, id: u64) -> bool {
        self.doc.id == id || self.parked.iter().any(|p| p.doc.id == id)
    }

    /// Whether another file may be shown, and if not says why.
    fn can_leave(&mut self, force: bool) -> bool {
        let stay = self.doc.is_modified() && !force && !self.opts.hidden;
        if stay {
            self.error("E37: No write since last change (add ! to override)");
        }
        !stay
    }

    /// Puts `doc` in place of the current document, which is parked, or with `force`
    /// dropped if it has changes.
    fn show_doc(&mut self, doc: Document, cursor: usize, name: Option<&str>, force: bool) {
        let modified = self.doc.is_modified();
        self.save_global_marks();
        self.explore = None;
        if self.gui() {
            self.pause_typing();
        }
        let old = std::mem::replace(&mut self.doc, doc);
        // Changes another window shows are not dropped.
        if !(modified && force) || self.windows.shows(old.id) {
            if modified {
                // Before the file shown next gets its number.
                self.number_of(old.id, old.path.as_deref());
            }
            self.parked.insert(
                0,
                Parked {
                    doc: old,
                    cursor: self.cursor,
                },
            );
            // Unchanged files past the limit are dropped, oldest first.
            while self.parked.len() > MAX_PARKED {
                match self
                    .parked
                    .iter()
                    .rposition(|p| !p.doc.is_modified() && !self.windows.shows(p.doc.id))
                {
                    Some(i) => {
                        self.parked.remove(i);
                    }
                    None => break,
                }
            }
        }
        self.regs.file_name = name.map(str::to_string);
        self.mode = self.rest_mode();
        self.close_popups();
        self.cursor = cursor.min(self.doc.text.len_chars());
        self.set_cursor(self.cursor);
        self.view = Default::default();
        self.sync_doc_global_marks();
        let lines = self.doc.len_lines();
        let changed = if self.doc.is_modified() { " [Modified]" } else { "" };
        self.info(format!("\"{}\"{changed} {lines}L", name.unwrap_or("[No Name]")));
        self.attach_language();
        if let Some(p) = self.doc.path.clone() {
            self.number_of(self.doc.id, Some(&p));
        }
    }

    /// Looks for open files another program changed: reads them again, or says
    /// so when they have unsaved changes. The main loop calls this now and then.
    pub fn check_disk(&mut self) {
        if !self.opts.autoread {
            return;
        }
        let mut conflict = None;
        let mut failed = None;
        let mut read = Vec::new();
        let mut uris = Vec::new();
        // Not in the middle of a command, whose positions would go stale.
        let resting =
            self.mode == Mode::Normal && self.insert.is_none() || self.gui_typing() && self.ide.completion.is_none();
        let idle = resting && self.pending.is_empty() && self.confirm.is_none() && self.sub_preview.is_none();
        let shown = idle.then_some((&mut self.doc, &mut self.cursor));
        // Every visible split and every pending change gets the next check.
        // Spread larger sets of hidden buffers over at most two seconds.
        let groups = self.parked.len().div_ceil(8).clamp(1, 4);
        let group = self.disk_group % groups;
        self.disk_group = (group + 1) % groups;
        let parked = self
            .parked
            .iter_mut()
            .enumerate()
            .filter(|(i, p)| i % groups == group || p.doc.disk_unsettled() || self.windows.shows(p.doc.id))
            .map(|(_, p)| (&mut p.doc, &mut p.cursor));
        for (doc, cursor) in shown.into_iter().chain(parked) {
            if !doc.disk_change() {
                continue;
            }
            let name = doc.display_name();
            if doc.is_modified() {
                conflict = Some(name);
                continue;
            }
            match doc.reload(cursor) {
                Ok(true) => {
                    read.push(name);
                    uris.extend(doc.path.as_deref().map(crate::lsp::path_to_uri));
                }
                Ok(false) => {}
                Err(e) => failed = Some(format!("\"{name}\" changed on disk, but can't be read: {e}")),
            }
        }
        if !read.is_empty() {
            self.set_cursor(self.cursor);
            // Servers that check a project on save (rust-analyzer) check it again.
            self.lsp_sync();
            for uri in &uris {
                self.lsp_saved(uri);
            }
        }
        if let Some(name) = conflict {
            self.error(format!(
                "W12: \"{name}\" changed on disk, and has unsaved changes here (:w! keeps yours, :e! loads it)"
            ));
        } else if let Some(e) = failed {
            self.error(e);
        } else if let [name] = &read[..] {
            self.info(format!("\"{name}\" changed on disk; read again"));
        } else if !read.is_empty() {
            self.info(format!("{} files changed on disk; read again", read.len()));
        }
    }

    /// Background files with unsaved changes.
    pub fn modified_parked(&self) -> Vec<String> {
        self.parked
            .iter()
            .filter(|p| p.doc.is_modified())
            .map(|p| p.doc.display_name())
            .collect()
    }

    /// `:wall`: writes every changed file, the current one and those in the
    /// background, all through the same steps. One that can't be written doesn't
    /// stop the others; returns whether all were.
    pub(crate) fn write_all(&mut self, force: bool) -> bool {
        // The name of each file that wasn't written, and why.
        let mut failed: Vec<(String, String)> = Vec::new();
        if self.doc.is_modified() && self.doc.path.is_some() {
            let name = self.doc.display_name();
            if !self.write_as(None, force) {
                failed.push((name, self.message.take().map(|m| m.text).unwrap_or_default()));
            }
        }
        let changed = |p: &&Parked| p.doc.is_modified() && p.doc.path.is_some();
        let files = self.parked.iter().filter(changed);
        let files: Vec<(u64, String)> = files.map(|p| (p.doc.id, p.doc.display_name())).collect();
        let mut written = 0;
        let mut notes = String::new();
        let mut reattach = Vec::new();
        for (id, name) in files {
            let mut write = |ed: &mut Editor| {
                if !force && ed.doc.changed_on_disk() {
                    if ed.doc.deleted_on_disk() {
                        return Err(format!(
                            "W12: \"{name}\" was deleted or moved (:w! recreates it from its buffer)"
                        ));
                    }
                    return Err(format!(
                        "W12: \"{name}\" changed on disk since it was read (:wa! overwrites it)"
                    ));
                }
                ed.may_write(force, "wa!")?;
                // One without a server may have waited for its folder to be made.
                let waited = ed.doc.disk_stamp().is_none() && !ed.lsp.owners.contains_key(&id);
                let w = ed.write_with_hooks(force)?;
                if w.reattach || waited {
                    reattach.push(id);
                }
                ed.plugin_write_event(false);
                Ok(w.notes
                    .into_iter()
                    .map(|n| format!(" (\"{name}\": {n})"))
                    .collect::<String>())
            };
            // A plugin may have switched to it while another file was written.
            let result = if self.doc.id == id {
                Some(write(self))
            } else {
                self.with_parked(id, write)
            };
            match result {
                Some(Ok(n)) => {
                    written += 1;
                    notes += &n;
                }
                Some(Err(e)) => failed.push((name, e)),
                // Closed by a plugin while another file was written.
                None => {}
            }
        }
        if !reattach.is_empty() {
            if reattach.contains(&self.doc.id) {
                self.lsp_attach();
            }
            self.lsp_reattach_parked(&reattach);
        }
        match &failed[..] {
            [] if written > 0 => {
                let s = if written == 1 { "" } else { "s" };
                self.info(format!("{written} more file{s} written{notes}"));
            }
            [] => {}
            [(_, why)] => self.error(why.clone()),
            // The names first: the reasons may not fit on the line.
            _ => {
                let names: Vec<String> = failed.iter().map(|(name, _)| format!("\"{name}\"")).collect();
                let why: Vec<&str> = failed.iter().map(|(_, why)| why.as_str()).collect();
                self.error(format!(
                    "{} files not written: {} ({})",
                    failed.len(),
                    names.join(", "),
                    why.join("; ")
                ));
            }
        }
        failed.is_empty()
    }

    /// Runs `f` with the background file `id` as the current one, with its own
    /// options and language, then puts everything back. `None` when it isn't
    /// in the background. Should `f` (a plugin) switch files, that stands.
    fn with_parked<R>(&mut self, id: u64, f: impl FnOnce(&mut Editor) -> R) -> Option<R> {
        let at = |ed: &Editor, id: u64| ed.parked.iter().position(|p| p.doc.id == id);
        let i = at(self, id)?;
        let here = self.doc.id;
        let swap = |ed: &mut Editor, i: usize| {
            std::mem::swap(&mut ed.doc, &mut ed.parked[i].doc);
            std::mem::swap(&mut ed.cursor, &mut ed.parked[i].cursor);
        };
        swap(self, i);
        let (attached, was_attached) = self.borrow_attached();
        let open = self.lsp.owners.get(&self.doc.id).copied();
        let server = std::mem::replace(&mut self.ide.server, open);
        let mode = std::mem::replace(&mut self.mode, Mode::Normal);
        let (view, want_col) = (self.view, self.want_col);
        let (insert, select) = (self.insert.take(), self.select.take());

        let out = f(self);

        if let Some(i) = at(self, here).filter(|_| self.doc.id == id) {
            self.return_attached(attached, was_attached);
            swap(self, i);
            self.ide.server = server;
            self.mode = mode;
            (self.view, self.want_col) = (view, want_col);
            (self.insert, self.select) = (insert, select);
            // Plugins last saw the other file.
            self.plugins.saw_file(id);
        }
        Some(out)
    }
}

/// One file in the buffer list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Buffer {
    /// Given when the file is first opened and never reused.
    pub number: usize,
    /// The document's id.
    pub id: u64,
    pub path: Option<PathBuf>,
    pub modified: bool,
    /// Shown now; the others are parked.
    pub current: bool,
}

/// What a buffer number was given to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Numbered {
    File(PathBuf),
    /// Text without a file name, by its document's id.
    Unnamed(u64),
    /// Nothing any more.
    Gone,
}

/// One file on the tab line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tab {
    /// The file's name, with folders before it when another open file has the same.
    pub label: String,
    pub modified: bool,
    pub current: bool,
}

/// The open files the tabs were worked out for, with whether each has changes and no
/// name, and each tab's document and label. Numbering files looks at the disk, too slow for every frame.
#[derive(Default)]
pub(crate) struct TabCache {
    files: Vec<(u64, Option<PathBuf>, bool)>,
    tabs: Vec<(u64, String)>,
}

/// File names, each with as many of its folders as tell it from the others.
fn tab_labels(paths: &[&Path]) -> Vec<String> {
    let tail = |p: &Path, n: usize| -> PathBuf {
        let parts: Vec<_> = p.components().collect();
        parts[parts.len().saturating_sub(n)..].iter().collect()
    };
    paths
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let most = p.components().count();
            let n = (1..most)
                .find(|&n| {
                    let mine = tail(p, n);
                    paths.iter().enumerate().all(|(j, q)| j == i || tail(q, n) != mine)
                })
                .unwrap_or(most);
            tail(p, n).display().to_string()
        })
        .collect()
}

impl Editor {
    /// The tab line: open files in the order of [`Editor::buffers`], then the
    /// shown one when it is empty and has no name.
    pub fn tabs(&mut self) -> Vec<Tab> {
        let docs = || std::iter::once(&self.doc).chain(self.parked.iter().map(|p| &p.doc));
        let same = docs().count() == self.tab_cache.files.len()
            && docs()
                .zip(&self.tab_cache.files)
                .all(|(d, (id, path, unnamed))| d.id == *id && d.path == *path && is_unnamed(d) == *unnamed);
        if !same {
            let files = docs().map(|d| (d.id, d.path.clone(), is_unnamed(d))).collect();
            let list = self.buffers();
            let paths: Vec<&Path> = list.iter().filter_map(|b| b.path.as_deref()).collect();
            let mut labels = tab_labels(&paths).into_iter();
            let mut tabs: Vec<(u64, String)> = list
                .iter()
                .map(|b| {
                    let label = b.path.as_ref().and_then(|_| labels.next());
                    (b.id, label.unwrap_or_else(|| "[No Name]".into()))
                })
                .collect();
            if !list.iter().any(|b| b.current) {
                tabs.push((self.doc.id, "[No Name]".into()));
            }
            self.tab_cache = TabCache { files, tabs };
        }
        let changed = |id: u64| {
            std::iter::once(&self.doc)
                .chain(self.parked.iter().map(|p| &p.doc))
                .any(|d| d.id == id && d.is_modified())
        };
        self.tab_cache
            .tabs
            .iter()
            .map(|(id, label)| Tab {
                label: label.clone(),
                modified: changed(*id),
                current: *id == self.doc.id,
            })
            .collect()
    }

    /// The documents on the tab line, in order.
    pub(crate) fn tab_order(&mut self) -> Vec<u64> {
        self.tabs();
        self.tab_cache.tabs.iter().map(|(id, _)| *id).collect()
    }

    /// `buffer.1` to `buffer.9`: the file on the `n`th tab.
    pub(crate) fn goto_tab(&mut self, n: usize) {
        match self.buffers().get(n - 1) {
            Some(b) if b.current => self.leave_versions(),
            Some(b) => {
                self.switch_buffer(b.id, false);
            }
            None => self.error(format!("no buffer at place {n}")),
        }
    }

    /// The buffer number of a document, giving it the next one if it has none. Text that
    /// got a file name since keeps its number.
    pub(crate) fn number_of(&mut self, id: u64, path: Option<&Path>) -> usize {
        let unnamed = self.numbered.iter().position(|n| *n == Numbered::Unnamed(id));
        let is_file = |n: &Numbered| matches!((n, path), (Numbered::File(p), Some(q)) if same_file(p, q));
        let known = match (unnamed, path) {
            (Some(i), Some(p)) => {
                // Any number the file had from before is not used again.
                for n in self.numbered.iter_mut().filter(|n| is_file(n)) {
                    *n = Numbered::Gone;
                }
                self.numbered[i] = Numbered::File(p.to_path_buf());
                Some(i)
            }
            (_, None) => unnamed,
            // Session snapshots usually ask for files already numbered by this
            // exact path. Only resolve symlinks when that lookup misses.
            (None, Some(path)) => self
                .numbered
                .iter()
                .position(|n| matches!(n, Numbered::File(p) if p == path))
                .or_else(|| self.numbered.iter().position(is_file)),
        };
        let i = known.unwrap_or_else(|| {
            self.numbered
                .push(path.map_or(Numbered::Unnamed(id), |p| Numbered::File(p.to_path_buf())));
            self.numbered.len() - 1
        });
        i + 1
    }

    /// The files open now, shown and parked, by buffer number. Text without a file name is
    /// among them while it has changes; an empty buffer nobody typed in isn't.
    pub fn buffers(&mut self) -> Vec<Buffer> {
        let docs = std::iter::once(&self.doc).chain(self.parked.iter().map(|p| &p.doc));
        let open: Vec<(u64, Option<PathBuf>, bool)> = docs.map(|d| (d.id, d.path.clone(), d.is_modified())).collect();
        let mut list = Vec::new();
        for (id, path, modified) in open {
            let current = id == self.doc.id;
            // The shown one keeps its place when all its changes are undone.
            let kept = current && self.numbered.contains(&Numbered::Unnamed(id));
            if path.is_some() || modified || kept {
                list.push(Buffer {
                    number: self.number_of(id, path.as_deref()),
                    id,
                    path,
                    modified,
                    current,
                });
            }
        }
        list.sort_by_key(|b| b.number);
        list
    }

    /// The text of an open file, shown or in the background.
    pub(crate) fn open_doc(&self, path: &std::path::Path) -> Option<&Document> {
        let is = |d: &&Document| d.path.as_deref().is_some_and(|p| same_file(p, path));
        std::iter::once(&self.doc)
            .chain(self.parked.iter().map(|p| &p.doc))
            .find(is)
    }

    pub(crate) fn open_doc_mut(&mut self, path: &std::path::Path) -> Option<&mut Document> {
        let is = |d: &&mut Document| d.path.as_deref().is_some_and(|p| same_file(p, path));
        std::iter::once(&mut self.doc)
            .chain(self.parked.iter_mut().map(|p| &mut p.doc))
            .find(is)
    }

    /// `:ls`: the buffer list as a picker, on the file shown before this one.
    pub(crate) fn buffer_picker(&mut self) {
        self.buffer_picker_with(crate::api::Filter::None);
    }

    /// The buffer list as a picker; `find.buffers` filters it as you type.
    pub(crate) fn buffer_picker_with(&mut self, filter: crate::api::Filter) {
        let list = self.buffers();
        if list.is_empty() {
            return self.info("no files open");
        }
        let place = |p: &Parked| list.iter().position(|b| b.id == p.doc.id);
        let selected = self.parked.iter().find_map(place).unwrap_or(0);
        let items = list
            .iter()
            .map(|b| {
                let mark = if b.current { "%" } else { " " };
                let changed = if b.modified { " [+]" } else { "" };
                let name = b.path.as_deref().map_or("[No Name]".into(), crate::ide::rel_path);
                (format!("{:>3} {mark} {name}{changed}", b.number), String::new())
            })
            .collect();
        let title = match filter {
            crate::api::Filter::None => format!("Buffers ({})", list.len()),
            _ => "Open Files".to_string(),
        };
        let mut menu = crate::ide::Menu::new(
            title,
            items,
            crate::ide::MenuAction::Buffers {
                ids: list.into_iter().map(|b| b.id).collect(),
            },
        );
        menu.filter = filter;
        menu.refilter();
        menu.selected = selected;
        self.open_menu(menu);
    }

    /// The buffer `arg` names: its number, or a unique part of its path. One without a
    /// name goes by `[No Name]`, or the start of that.
    fn find_buffer(&mut self, arg: &str) -> Result<Buffer, String> {
        let list = self.buffers();
        if let Ok(n) = arg.parse::<usize>() {
            return list
                .into_iter()
                .find(|b| b.number == n)
                .ok_or_else(|| format!("E86: Buffer {n} does not exist"));
        }
        let mut hits: Vec<Buffer> = list
            .into_iter()
            .filter(|b| match &b.path {
                Some(p) => p.to_string_lossy().contains(arg),
                None => "[No Name]".starts_with(arg),
            })
            .collect();
        // A whole file name wins over files that only contain it.
        if hits.len() > 1 {
            let exact: Vec<Buffer> = hits
                .iter()
                .filter(|b| {
                    let name = b.path.as_deref().and_then(Path::file_name);
                    name.is_some_and(|f| f.to_string_lossy() == arg)
                })
                .cloned()
                .collect();
            if exact.len() == 1 {
                hits = exact;
            }
        }
        match hits.len() {
            0 => Err(format!("E94: No matching buffer for {arg}")),
            1 => Ok(hits.remove(0)),
            _ => Err(format!("E93: More than one match for {arg}")),
        }
    }

    /// `:b {number | name}`.
    pub(crate) fn goto_buffer(&mut self, arg: &str, force: bool) {
        match self.find_buffer(arg) {
            Ok(b) => {
                self.switch_buffer(b.id, force);
            }
            Err(e) => self.error(e),
        }
    }

    /// `:bn` (`forward`) and `:bp`: the next or previous buffer by number, wrapping.
    pub(crate) fn cycle_buffer(&mut self, forward: bool, count: usize, force: bool) {
        let list = self.buffers();
        if list.is_empty() {
            return self.fail();
        }
        let n = list.len();
        let at = list.iter().position(|b| b.current);
        let target = match (at, forward) {
            (Some(i), true) => (i + count) % n,
            (Some(i), false) => (i + n - count % n) % n,
            // The shown one is empty and has no name: start from either end.
            (None, true) => (count - 1) % n,
            (None, false) => n - 1 - (count - 1) % n,
        };
        if Some(target) != at {
            self.switch_buffer(list[target].id, force);
        }
    }

    /// `:bd[!] [N | name]`: closes a buffer. The shown one gives way to the
    /// file shown before it, or an empty buffer when it was the last.
    pub(crate) fn delete_buffer(&mut self, arg: &str, force: bool) {
        let list = self.buffers();
        let (id, number, modified) = if arg.is_empty() {
            // An empty one without a name has no number.
            let number = list.iter().find(|b| b.current).map_or(0, |b| b.number);
            (self.doc.id, number, self.doc.is_modified())
        } else {
            match self.find_buffer(arg) {
                Ok(b) => (b.id, b.number, b.modified),
                Err(e) => return self.error(e),
            }
        };
        if modified && !force {
            return self.error(format!(
                "E89: No write since last change for buffer {number} (add ! to override)"
            ));
        }
        self.close_buffer(id);
    }

    /// Closes the document `id`, unsaved changes and all.
    pub(crate) fn close_buffer(&mut self, id: u64) {
        let list = self.buffers();
        // Other windows on it close; this one shows another file.
        self.close_windows_on(id);
        if id != self.doc.id {
            return self.parked.retain(|p| p.doc.id != id);
        }
        // One not already on screen, if there is one.
        let unseen = self.parked.iter().filter(|p| !self.windows.shows(p.doc.id));
        let listed = |p: &Parked| list.iter().any(|b| b.id == p.doc.id).then_some(p.doc.id);
        match unseen.chain(&self.parked).find_map(listed) {
            Some(next) => {
                // Forced, as the changes were checked above; then the old file,
                // parked by the switch, goes.
                if self.switch_buffer(next, true) {
                    self.parked.retain(|p| p.doc.id != id);
                }
            }
            None => self.show_empty(),
        }
    }

    /// Shows a new empty buffer in place of the current one, which is dropped.
    fn show_empty(&mut self) {
        self.save_global_marks();
        self.close_popups();
        self.close_windows_on(self.doc.id);
        self.doc = Document::empty();
        self.regs.file_name = None;
        self.mode = self.rest_mode();
        self.cursor = 0;
        self.want_col = 0;
        self.view = Default::default();
        self.attach_language();
    }
}
