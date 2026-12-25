//! The control panel's search: a query, and every place the project has it,
//! grouped by file. The results stay up while you work through them.
//!
//! The search itself, a [`Searcher`], is also `find.grep`'s (see
//! [`crate::finder`]). It runs on a thread, so that typing never waits for it,
//! and a new query kills the one before.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::editor::{Editor, Mode};
use crate::explorer::Focus;
use crate::finder::{GrepTool, lines_within, match_col, parse_hit};
use crate::keys::{self, ctrl};
use crate::ops::Region;

/// How long typing pauses before the search runs.
const DELAY: Duration = Duration::from_millis(120);
/// A search stops here, with what it has found by then.
const LIMIT: Duration = Duration::from_secs(5);
const MAX_HITS: usize = 2_000;
/// Rows above the results: the title, the query and the count.
pub(crate) const HEAD: u16 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// 0-based, as is the char column of the match.
    pub line: usize,
    pub col: usize,
    /// The line as it was found.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHits {
    /// Relative to the folder searched.
    pub path: PathBuf,
    pub hits: Vec<Hit>,
    pub folded: bool,
}

/// One row of the results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    File(usize),
    Hit(usize, usize),
}

/// Who asked for a search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum For {
    Panel,
    /// `find.grep`.
    Picker,
}

/// What a search came back with.
pub struct Found {
    number: u64,
    who: For,
    pub(crate) files: Vec<FileHits>,
    cut: bool,
}

pub(crate) type Notify = Arc<dyn Fn(Found) + Send + Sync>;

/// The search that is running, shared with its thread.
#[derive(Default)]
struct Running {
    /// Goes up with every search; results of an older one are dropped.
    number: u64,
    child: Option<Child>,
}

/// Runs searches on a thread, one at a time.
#[derive(Default)]
pub(crate) struct Searcher {
    running: Arc<Mutex<Running>>,
    busy: bool,
}

impl Searcher {
    /// Searches `root` for `query` in place of the search before. What it finds
    /// goes to `notify`; without one (in tests), or with nothing to search
    /// for, it is returned.
    pub(crate) fn start(
        &mut self,
        who: For,
        tool: GrepTool,
        root: &Path,
        query: &str,
        notify: Option<Notify>,
    ) -> Option<Found> {
        self.stop();
        let number = lock(&self.running).number;
        if query.trim().is_empty() {
            return Some(Found {
                number,
                who,
                files: Vec::new(),
                cut: false,
            });
        }
        let Some(notify) = notify else {
            return run(who, tool, root, query, &self.running, number);
        };
        self.busy = true;
        let (root, query, running) = (root.to_path_buf(), query.to_string(), self.running.clone());
        std::thread::spawn(move || {
            if let Some(found) = run(who, tool, &root, &query, &running, number) {
                notify(found);
            }
        });
        None
    }

    /// Whether `found` answers the search started last, which is then over.
    pub(crate) fn finish(&mut self, found: &Found) -> bool {
        let last = found.number == lock(&self.running).number;
        self.busy &= !last;
        last
    }

    /// Kills the search that is running, if any.
    pub(crate) fn stop(&mut self) {
        let mut r = lock(&self.running);
        r.number += 1;
        if let Some(mut child) = r.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.busy = false;
    }
}

#[derive(Default)]
pub struct SearchView {
    /// The panel shows this view.
    pub open: bool,
    pub query: String,
    root: PathBuf,
    pub files: Vec<FileHits>,
    pub rows: Vec<Row>,
    pub selected: usize,
    pub top: usize,
    /// Rows the results had when last drawn, for paging.
    pub height: usize,
    /// There were more results than are kept, or no time to find them all.
    pub cut: bool,
    /// The query that `files` answers.
    searched: String,
    /// When to run the search typed.
    due: Option<Instant>,
    searcher: Searcher,
    tool: Option<GrepTool>,
    notify: Option<Notify>,
}

fn lock(running: &Mutex<Running>) -> MutexGuard<'_, Running> {
    running.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs one search to its end, or to a limit. `None` when a newer one took over.
fn run(who: For, tool: GrepTool, root: &Path, query: &str, running: &Mutex<Running>, number: u64) -> Option<Found> {
    let (mut lines, mut cut) = (Vec::new(), false);
    let mut cmd = tool.command(query);
    cmd.current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Ok(mut child) = cmd.spawn() {
        let out = child.stdout.take();
        {
            let mut r = lock(running);
            if r.number != number {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            r.child = Some(child);
        }
        if let Some(out) = out {
            (lines, cut) = lines_within(out, MAX_HITS, LIMIT);
        }
    }
    let mut r = lock(running);
    if r.number != number {
        return None;
    }
    if let Some(mut child) = r.child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    drop(r);
    let mut files: BTreeMap<String, Vec<Hit>> = BTreeMap::new();
    for line in &lines {
        if let Some((path, l, text)) = parse_hit(line) {
            let text = text.trim_end_matches('\r').to_string();
            files.entry(path).or_default().push(Hit {
                line: l.saturating_sub(1),
                col: match_col(&text, query),
                text,
            });
        }
    }
    let files = files
        .into_iter()
        .map(|(path, hits)| FileHits {
            path: path.into(),
            hits,
            folded: false,
        })
        .collect();
    Some(Found {
        number,
        who,
        files,
        cut,
    })
}

impl SearchView {
    /// Where results go when they are ready, `find.grep`'s too. Without it (in
    /// tests) a search finishes before the call that started it returns.
    pub fn set_notify(&mut self, notify: Notify) {
        self.notify = Some(notify);
    }

    pub(crate) fn notify(&self) -> Option<Notify> {
        self.notify.clone()
    }

    /// When [`Editor::search_tick`] has something to do.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.due
    }

    pub fn searching(&self) -> bool {
        self.due.is_some() || self.searcher.busy
    }

    /// Kills the search that is running, if any.
    pub(crate) fn stop(&mut self) {
        self.searcher.stop();
    }

    /// Results found, and in how many files.
    pub fn count(&self) -> (usize, usize) {
        (self.files.iter().map(|f| f.hits.len()).sum(), self.files.len())
    }

    fn query_changed(&mut self) {
        self.due = Some(Instant::now() + DELAY);
    }

    /// Works out `rows` again after the results or a fold changed.
    fn lay_out(&mut self) {
        self.rows.clear();
        for (i, f) in self.files.iter().enumerate() {
            self.rows.push(Row::File(i));
            if !f.folded {
                self.rows.extend((0..f.hits.len()).map(|h| Row::Hit(i, h)));
            }
        }
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
    }

    fn step(&mut self, by: isize) {
        let last = self.rows.len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(by).min(last);
    }

    /// Keeps the selected row within `rows` rows.
    pub(crate) fn scroll(&mut self, rows: usize) {
        self.height = rows.max(1);
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + self.height {
            self.top = self.selected + 1 - self.height;
        }
        self.top = self.top.min(self.rows.len().saturating_sub(self.height));
    }

    /// Folds the file of the selected row, or shows its results again.
    fn fold(&mut self) {
        let Some(Row::File(i) | Row::Hit(i, _)) = self.rows.get(self.selected).copied() else {
            return;
        };
        self.files[i].folded = !self.files[i].folded;
        self.lay_out();
        self.selected = self.rows.iter().position(|r| *r == Row::File(i)).unwrap_or(0);
    }

    fn accept(&mut self, found: Found) {
        if !self.searcher.finish(&found) {
            return;
        }
        let same = self.searched == self.query;
        // Searched again after a save: stay on the same result, folds and all.
        let place = |v: &SearchView| match v.rows.get(v.selected)? {
            Row::File(i) => Some((v.files[*i].path.clone(), None)),
            Row::Hit(i, h) => Some((v.files[*i].path.clone(), Some(v.files[*i].hits[*h].line))),
        };
        let old = place(self).filter(|_| same);
        let folded: Vec<PathBuf> = self.files.iter().filter(|f| f.folded).map(|f| f.path.clone()).collect();
        self.files = found.files;
        self.cut = found.cut;
        self.searched = self.query.clone();
        if same {
            for f in &mut self.files {
                f.folded = folded.contains(&f.path);
            }
        } else {
            self.top = 0;
        }
        self.lay_out();
        let back = old.and_then(|(path, line)| {
            // The nearest line, as the edit may have moved it.
            let near = |r: &Row| match (r, line) {
                (Row::File(i), None) if self.files[*i].path == path => Some(0),
                (Row::Hit(i, h), Some(l)) if self.files[*i].path == path => {
                    Some(self.files[*i].hits[*h].line.abs_diff(l))
                }
                _ => None,
            };
            let rows = self.rows.iter().enumerate();
            rows.filter_map(|(n, r)| Some((near(r)?, n))).min().map(|(_, n)| n)
        });
        // Past the first file's name, on its first result.
        let first = if same { self.selected } else { 1 };
        self.selected = back.unwrap_or(first).min(self.rows.len().saturating_sub(1));
    }
}

impl Editor {
    pub fn search_shown(&self) -> bool {
        self.finds.open && !self.opts.filetree
    }

    /// The search view takes the keys.
    pub(crate) fn search_active(&self) -> bool {
        self.focus == Focus::Search
            && self.search_shown()
            && self.explore.is_none()
            && self.pending.is_empty()
            && (self.mode == Mode::Normal || self.gui_typing())
    }

    /// Shows the search in the panel, in place of the file tree, or hides it.
    pub(crate) fn show_search(&mut self, show: bool) {
        self.finds.open = show;
        if show {
            self.hide_tree();
            self.show_plugins(false);
            self.show_theme(false);
            self.hide_page();
            self.show_sessions(false);
            self.show_git(false);
            self.focus = Focus::Search;
        } else if self.focus == Focus::Search {
            self.focus = Focus::Editor;
        }
    }

    /// `search.toggle`, `search.next_result` and `search.prev_result`.
    pub(crate) fn search_action(&mut self, name: &str) {
        match name {
            "search.toggle" => {
                if self.search_shown() && self.focus == Focus::Search {
                    return self.show_search(false);
                }
                let picked = self.picked_line();
                self.leave_mode();
                self.explore = None;
                self.show_search(true);
                if let Some(text) = picked.filter(|t| *t != self.finds.query) {
                    self.search_for(text);
                }
            }
            _ => {
                let forward = name == "search.next_result";
                let rows = &self.finds.rows;
                let hit = |i: &usize| matches!(rows[*i], Row::Hit(..));
                let at = self.finds.selected;
                // After opening one the next is the one below; before, itself.
                let next = if forward {
                    (at + usize::from(self.finds_opened)..rows.len()).find(hit)
                } else {
                    (0..at.min(rows.len())).rev().find(hit)
                };
                match next {
                    Some(i) => {
                        self.finds.selected = i;
                        self.leave_mode();
                        self.open_result();
                    }
                    None if rows.is_empty() => self.info("No search results"),
                    None => self.info(if forward { "Last result" } else { "First result" }),
                }
            }
        }
    }

    /// Searches for `text` at once.
    pub fn search_for(&mut self, text: String) {
        self.finds.query = text;
        self.finds.due = Some(Instant::now());
        self.search_tick();
    }

    /// The selected text, when it is within one line.
    fn picked_line(&self) -> Option<String> {
        let (start, end) = match self.mode {
            Mode::Visual(kind) => match self.visual_region(kind) {
                Region::Chars(s, e) => (s, e),
                _ => return None,
            },
            _ => self.selection()?,
        };
        let text = self.doc.text.slice(start..end).to_string();
        (!text.trim().is_empty() && !text.contains('\n')).then_some(text)
    }

    /// Text pasted into the query, its first line only.
    pub(crate) fn paste_search(&mut self, text: &str) {
        let line = text.lines().next().unwrap_or("");
        let clean = line.chars().filter(|c| !c.is_control()).take(1000);
        self.finds.query.extend(clean);
        self.finds.query_changed();
    }

    /// One key in the search view. Returns whether it was used; the others may
    /// be bound to something.
    pub(crate) fn search_key(&mut self, c: char) -> bool {
        let page = self.finds.height as isize;
        match keys::without_shift(c) {
            keys::ESC => self.focus = Focus::Editor,
            keys::ENTER => match self.finds.rows.get(self.finds.selected) {
                Some(Row::File(_)) => self.finds.fold(),
                Some(Row::Hit(..)) => self.open_result(),
                None => {}
            },
            keys::TAB => self.finds.fold(),
            keys::UP => self.finds.step(-1),
            keys::DOWN => self.finds.step(1),
            keys::PAGE_UP => self.finds.step(-page),
            keys::PAGE_DOWN => self.finds.step(page),
            c if c == ctrl('j') || c == ctrl('n') => self.finds.step(1),
            c if c == ctrl('k') || c == ctrl('p') => self.finds.step(-1),
            c if c == ctrl('v') => self.clipboard_action("clipboard.paste"),
            keys::BS => {
                self.finds.query.pop();
                self.finds.query_changed();
            }
            c if c == ctrl('u') => {
                self.finds.query.clear();
                self.finds.query_changed();
            }
            c if c == ctrl('w') => {
                let q = &mut self.finds.query;
                q.truncate(q.trim_end().len());
                while q.chars().last().is_some_and(|c| !c.is_whitespace()) {
                    q.pop();
                }
                self.finds.query_changed();
            }
            c if c.is_control() || keys::is_special(c) => return false,
            c => {
                self.finds.query.push(c);
                self.finds.query_changed();
            }
        }
        true
    }

    /// Starts the search once typing has paused.
    pub fn search_tick(&mut self) {
        if self.finds.due.is_none_or(|due| due > Instant::now()) {
            return;
        }
        self.finds.due = None;
        if self.finds.tool.is_none() {
            self.finds.tool = GrepTool::find();
        }
        let Some(tool) = self.finds.tool else {
            return self.error("Search needs ripgrep (rg) or grep on PATH");
        };
        if self.finds.root.as_os_str().is_empty() {
            self.finds.root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        }
        let f = &mut self.finds;
        if let Some(found) = f.searcher.start(For::Panel, tool, &f.root, &f.query, f.notify.clone()) {
            self.search_found(found);
        }
    }

    /// The folder to search: bvm's own, unless a test says otherwise.
    pub fn search_in(&mut self, root: &Path) {
        self.finds.root = root.to_path_buf();
    }

    /// What a search found, for the panel or a `find.grep` picker.
    pub fn search_found(&mut self, found: Found) {
        if found.who == For::Picker {
            return self.grep_found(found);
        }
        self.finds.accept(found);
        self.finds_opened = false;
    }

    /// A file was saved: the results may be out of date.
    pub(crate) fn search_again(&mut self) {
        if self.search_shown() && !self.finds.query.is_empty() {
            self.finds.query_changed();
        }
    }

    /// Opens the selected result and moves to it. The panel keeps its place.
    pub(crate) fn open_result(&mut self) {
        let Some(Row::Hit(f, h)) = self.finds.rows.get(self.finds.selected).copied() else {
            return;
        };
        let file = &self.finds.files[f];
        let (path, hit) = (self.finds.root.join(&file.path), file.hits[h].clone());
        let shown = std::env::current_dir()
            .ok()
            .and_then(|cwd| path.strip_prefix(cwd).ok().map(Path::to_path_buf))
            .unwrap_or(path);
        self.explore = None;
        self.push_jump();
        if !self.switch_file(&shown.to_string_lossy(), false) {
            return;
        }
        self.finds_opened = true;
        self.focus = Focus::Editor;
        // Edited since the search: the nearest line that still reads the same.
        let is_it = |l: usize| {
            let line = self.doc.text.line(l).to_string();
            line.trim_end_matches(['\n', '\r']) == hit.text
        };
        let last = self.last_line();
        let start = hit.line.min(last);
        let near = (0..=last.min(10_000)).find_map(|d| {
            let below = (start + d <= last && is_it(start + d)).then(|| start + d);
            below.or_else(|| (d <= start && is_it(start - d)).then(|| start - d))
        });
        let line = near.unwrap_or(start);
        let (from, len) = (self.doc.line_start(line), self.doc.line_len(line));
        let at = from + hit.col.min(len);
        self.set_cursor(at);
        if self.gui() && near.is_some() {
            let end = (at + self.finds.searched.chars().count()).min(from + len);
            self.settle_style();
            self.select_range(at, end);
        }
    }

    /// A click on the view, `row` rows below its top.
    pub(crate) fn click_search(&mut self, row: u16) {
        self.focus = Focus::Search;
        let Some(row) = row.checked_sub(HEAD) else { return };
        let row = self.finds.top + row as usize;
        if row >= self.finds.rows.len() {
            return;
        }
        self.finds.selected = row;
        match self.finds.rows[row] {
            Row::File(_) => self.finds.fold(),
            Row::Hit(..) => self.open_result(),
        }
    }
}
