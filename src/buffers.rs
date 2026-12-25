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
    pub line: usize,
    pub col: usize,
}

/// Jump list length.
const MAX_JUMPS: usize = 100;
/// Unchanged files kept in the background; changed ones are always kept.
const MAX_PARKED: usize = 30;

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
            line: self.line(),
            col: self.col(),
        }
    }

    fn same_place(a: &Jump, b: &Jump) -> bool {
        a.line == b.line
            && match (&a.path, &b.path) {
                (Some(x), Some(y)) => same_file(x, y),
                (None, None) => true,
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
    /// each place once. This is done as `Ctrl-o` or `Ctrl-i` starts, not when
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
            if !later {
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
        let modified = self.doc.is_modified();
        if modified && !force && !self.opts.hidden {
            self.error("E37: No write since last change (add ! to override)");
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
        self.save_global_marks();
        self.explore = None;
        if self.gui() {
            self.pause_typing();
        }
        let old = std::mem::replace(&mut self.doc, doc);
        // Changes another window shows are not dropped.
        if !(modified && force) || self.windows.shows(old.id) {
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
        self.regs.file_name = Some(path.to_string());
        self.mode = self.rest_mode();
        self.close_popups();
        self.cursor = cursor.min(self.doc.text.len_chars());
        self.set_cursor(self.cursor);
        self.view = Default::default();
        self.sync_doc_global_marks();
        let lines = self.doc.len_lines();
        let changed = if self.doc.is_modified() { " [Modified]" } else { "" };
        self.info(format!("\"{path}\"{changed} {lines}L"));
        self.attach_language();
        if let Some(p) = self.doc.path.clone() {
            self.buffer_number(&p);
        }
        true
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
        let parked = self.parked.iter_mut().map(|p| (&mut p.doc, &mut p.cursor));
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
        for (id, name) in files {
            let write = |ed: &mut Editor| {
                if !force && ed.doc.changed_on_disk() {
                    return Err(format!(
                        "W12: \"{name}\" changed on disk since it was read (:wa! overwrites it)"
                    ));
                }
                let w = ed.write_with_hooks()?;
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
        let uri = self
            .doc
            .path
            .as_deref()
            .map(crate::lsp::path_to_uri)
            .unwrap_or_default();
        let open = self.lsp.running().find(|s| s.open.contains_key(&uri)).map(|s| s.id);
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
    pub path: PathBuf,
    pub modified: bool,
    /// Shown now; the others are parked.
    pub current: bool,
}

/// One file on the tab line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tab {
    /// The file's name, with folders before it when another open file has the same.
    pub label: String,
    pub modified: bool,
    pub current: bool,
}

/// The open files the tabs were worked out for, and each tab's document and
/// label. Numbering files looks at the disk, too slow for every frame.
#[derive(Default)]
pub(crate) struct TabCache {
    files: Vec<(u64, Option<PathBuf>)>,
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
    /// shown file when it has no name.
    pub fn tabs(&mut self) -> Vec<Tab> {
        let docs = || std::iter::once(&self.doc).chain(self.parked.iter().map(|p| &p.doc));
        let same = docs().count() == self.tab_cache.files.len()
            && docs()
                .zip(&self.tab_cache.files)
                .all(|(d, (id, path))| d.id == *id && d.path == *path);
        if !same {
            let files: Vec<(u64, Option<PathBuf>)> = docs().map(|d| (d.id, d.path.clone())).collect();
            let mut named: Vec<(usize, u64, PathBuf)> = Vec::new();
            for (id, path) in &files {
                if let Some(p) = path {
                    named.push((self.buffer_number(p), *id, p.clone()));
                }
            }
            named.sort_by_key(|(n, _, _)| *n);
            let labels = tab_labels(&named.iter().map(|(_, _, p)| p.as_path()).collect::<Vec<_>>());
            let mut tabs: Vec<(u64, String)> = named.iter().map(|(_, id, _)| *id).zip(labels).collect();
            if self.doc.path.is_none() {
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
                self.switch_file(&b.path.to_string_lossy(), false);
            }
            None => self.error(format!("no buffer at place {n}")),
        }
    }

    /// The buffer number of `path`, giving it the next one if it has none.
    pub(crate) fn buffer_number(&mut self, path: &Path) -> usize {
        match self.buffer_numbers.iter().position(|p| same_file(p, path)) {
            Some(i) => i + 1,
            None => {
                self.buffer_numbers.push(path.to_path_buf());
                self.buffer_numbers.len()
            }
        }
    }

    /// The files open now, shown and parked, by buffer number. Unnamed ones
    /// are left out: nothing can switch back to them.
    pub fn buffers(&mut self) -> Vec<Buffer> {
        let mut list = Vec::new();
        if let Some(p) = self.doc.path.clone() {
            let number = self.buffer_number(&p);
            list.push(Buffer {
                number,
                path: p,
                modified: self.doc.is_modified(),
                current: true,
            });
        }
        let parked: Vec<(PathBuf, bool)> = self
            .parked
            .iter()
            .filter_map(|p| Some((p.doc.path.clone()?, p.doc.is_modified())))
            .collect();
        for (path, modified) in parked {
            let number = self.buffer_number(&path);
            list.push(Buffer {
                number,
                path,
                modified,
                current: false,
            });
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
        self.buffer_picker_with(bvm_api::Filter::None);
    }

    /// The buffer list as a picker; `find.buffers` filters it as you type.
    pub(crate) fn buffer_picker_with(&mut self, filter: bvm_api::Filter) {
        let list = self.buffers();
        if list.is_empty() {
            return self.info("no files open");
        }
        let alternate = self.parked.iter().find_map(|p| p.doc.path.clone());
        let selected = alternate
            .and_then(|a| list.iter().position(|b| same_file(&b.path, &a)))
            .unwrap_or(0);
        let items = list
            .iter()
            .map(|b| {
                let mark = if b.current { "%" } else { " " };
                let changed = if b.modified { " [+]" } else { "" };
                (
                    format!("{:>3} {mark} {}{changed}", b.number, crate::ide::rel_path(&b.path)),
                    String::new(),
                )
            })
            .collect();
        let title = match filter {
            bvm_api::Filter::None => format!("Buffers ({})", list.len()),
            _ => "Open Files".to_string(),
        };
        let mut menu = crate::ide::Menu::new(
            title,
            items,
            crate::ide::MenuAction::Buffers {
                paths: list.into_iter().map(|b| b.path).collect(),
            },
        );
        menu.filter = filter;
        menu.refilter();
        menu.selected = selected;
        self.open_menu(menu);
    }

    /// The buffer `arg` names: its number, or a unique part of its path.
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
            .filter(|b| b.path.to_string_lossy().contains(arg))
            .collect();
        // A whole file name wins over files that only contain it.
        if hits.len() > 1 {
            let exact: Vec<Buffer> = hits
                .iter()
                .filter(|b| b.path.file_name().is_some_and(|f| f.to_string_lossy() == arg))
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
                self.switch_file(&b.path.to_string_lossy(), force);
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
            // The shown file has no name: start from either end.
            (None, true) => (count - 1) % n,
            (None, false) => n - 1 - (count - 1) % n,
        };
        if Some(target) != at {
            self.switch_file(&list[target].path.to_string_lossy(), force);
        }
    }

    /// `:bd[!] [N | name]`: closes a buffer. The shown one gives way to the
    /// file shown before it, or an empty buffer when it was the last.
    pub(crate) fn delete_buffer(&mut self, arg: &str, force: bool) {
        let target = if arg.is_empty() {
            match self.doc.path.clone() {
                Some(p) => p,
                None if self.doc.is_modified() && !force => {
                    return self.error("E89: No write since last change (add ! to override)");
                }
                None => return self.show_empty(),
            }
        } else {
            match self.find_buffer(arg) {
                Ok(b) => b.path,
                Err(e) => return self.error(e),
            }
        };
        let number = self.buffer_number(&target);
        let shown = self.doc.path.as_deref().is_some_and(|p| same_file(p, &target));
        let modified = if shown {
            self.doc.is_modified()
        } else {
            self.parked
                .iter()
                .any(|p| p.doc.is_modified() && p.doc.path.as_deref().is_some_and(|q| same_file(q, &target)))
        };
        if modified && !force {
            return self.error(format!(
                "E89: No write since last change for buffer {number} (add ! to override)"
            ));
        }
        // Other windows on it close; this one shows another file.
        let id = if shown {
            Some(self.doc.id)
        } else {
            let same = |p: &&Parked| p.doc.path.as_deref().is_some_and(|q| same_file(q, &target));
            self.parked.iter().find(same).map(|p| p.doc.id)
        };
        if let Some(id) = id {
            self.close_windows_on(id);
        }
        if !shown {
            self.parked
                .retain(|p| !p.doc.path.as_deref().is_some_and(|q| same_file(q, &target)));
            return;
        }
        // One not already on screen, if there is one.
        let unseen = self.parked.iter().filter(|p| !self.windows.shows(p.doc.id));
        match unseen.chain(&self.parked).find_map(|p| p.doc.path.clone()) {
            Some(next) => {
                // Forced, as the changes were checked above; then the old file,
                // parked by the switch, goes.
                if self.switch_file(&next.to_string_lossy(), true) {
                    self.parked
                        .retain(|p| !p.doc.path.as_deref().is_some_and(|q| same_file(q, &target)));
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
