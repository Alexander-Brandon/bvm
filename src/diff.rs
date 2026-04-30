//! Two versions of a file side by side: the last commit's beside the file being
//! edited, or both from a commit. A whole commit is its files one after another, each
//! with only the lines around its changes.
//!
//! The older side isn't a window: it is drawn beside the file and scrolls with it.
//! Lines are matched up in rows, and a side without a line there shows filler. A
//! file being edited is compared again after every change.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ropey::Rope;

use crate::document::Document;
use crate::editor::{Editor, Mode, View};
use crate::explorer::Focus;
use crate::git::{Change, Problem};
use crate::keys::{self, ctrl};
use crate::windows::Attached;

/// Past this many differences the lines between are all taken as changed.
const MAX_COMPARE: usize = 500;
/// The narrowest place that fits both sides, and where the panel makes room.
pub(crate) const MIN_WIDTH: u16 = 41;
const ROOMY: u16 = 90;
/// Lines shown around a change when a whole commit is.
const AROUND: usize = 3;

/// How a row differs, on one side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Same,
    Changed,
    Added,
    Removed,
    /// Only the other side has a line here.
    Filler,
    /// Past the end of both.
    End,
}

/// A row to draw: the line there and how it differs.
pub(crate) type RowLine = (Option<usize>, Kind);

/// Line ranges that differ: old from and to, new from and to.
type Hunk = (usize, usize, usize, usize);

/// Which old and new line each row shows.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Rows {
    rows: Vec<(Option<usize>, Option<usize>, bool)>,
    /// The row of each new line.
    of_new: Vec<usize>,
    hunks: Vec<Hunk>,
}

impl Rows {
    pub fn new(old: &[&str], new: &[&str]) -> Rows {
        let mut r = Rows {
            hunks: crate::ide::diff_lines(old, new, MAX_COMPARE),
            ..Rows::default()
        };
        let (mut a, mut b) = (0, 0);
        let end = (old.len(), old.len(), new.len(), new.len());
        for (a0, a1, b0, b1) in r.hunks.iter().copied().chain([end]) {
            while a < a0 && b < b0 {
                r.rows.push((Some(a), Some(b), false));
                (a, b) = (a + 1, b + 1);
            }
            for i in 0..(a1 - a0).max(b1 - b0) {
                let at = |from: usize, to: usize| (from + i < to).then_some(from + i);
                r.rows.push((at(a0, a1), at(b0, b1), true));
            }
            (a, b) = (a1, b1);
        }
        for (row, (_, new, _)) in r.rows.iter().enumerate() {
            if new.is_some() {
                r.of_new.push(row);
            }
        }
        r
    }

    fn last(&self) -> usize {
        self.rows.len().saturating_sub(1)
    }

    fn row_of(&self, line: usize) -> usize {
        self.of_new.get(line).copied().unwrap_or(self.last())
    }

    /// The new line on a row, or the nearest one after it, else the last.
    fn line_from(&self, row: usize) -> usize {
        let after = self.of_new.partition_point(|r| *r < row);
        after.min(self.of_new.len().saturating_sub(1))
    }

    /// The first row of a hunk, and the one after it.
    fn span(&self, (a0, a1, b0, b1): Hunk) -> (usize, usize) {
        let len = (a1 - a0).max(b1 - b0);
        // Past the last new line there is no row to look up.
        let start = match self.of_new.get(b0) {
            Some(r) if b0 == b1 => r - len,
            Some(r) => *r,
            None => self.rows.len() - len,
        };
        (start, start + len)
    }

    /// `count` rows from `first`, as one side shows them.
    pub(crate) fn side(&self, old: bool, first: usize, count: usize) -> Vec<RowLine> {
        (first..first + count)
            .map(|row| match self.rows.get(row) {
                None => (None, Kind::End),
                Some(&(a, b, differs)) => {
                    let (line, other) = if old { (a, b) } else { (b, a) };
                    let kind = match (line, other) {
                        _ if !differs => Kind::Same,
                        (None, _) => Kind::Filler,
                        (_, Some(_)) => Kind::Changed,
                        _ if old => Kind::Removed,
                        _ => Kind::Added,
                    };
                    (line, kind)
                }
            })
            .collect()
    }
}

/// A file of a commit, before and after it.
pub struct Part {
    pub change: Change,
    pub old: Option<Vec<u8>>,
    pub new: Option<Vec<u8>>,
    /// Why there are no lines to show.
    pub(crate) note: Option<String>,
    rows: Rows,
}

impl Part {
    pub fn new(change: Change, versions: Result<crate::git::Versions, Problem>) -> Part {
        let (old, new, mut note) = match versions {
            Ok((old, new)) => (old, new, None),
            Err(Problem::Failed(why)) => (None, None, Some(why)),
            Err(_) => (None, None, Some("git can't show it".into())),
        };
        let mut rows = Rows::default();
        if [&old, &new].into_iter().flatten().any(|t| not_text(t)) {
            note = Some("not UTF-8 text".into());
        } else if note.is_none() {
            let [a, b] = [&old, &new].map(|t| t.as_ref().map(|t| clean(t.clone())));
            let split = |t: &'_ Option<String>| -> Vec<String> {
                t.iter().flat_map(|t| t.split('\n')).map(str::to_string).collect()
            };
            let (a, b) = (split(&a), split(&b));
            let a: Vec<&str> = a.iter().map(String::as_str).collect();
            let b: Vec<&str> = b.iter().map(String::as_str).collect();
            rows = Rows::new(&a, &b);
            if rows.hunks.is_empty() {
                let moved = change.from.is_some();
                note = Some(
                    if moved {
                        "only its name changed"
                    } else {
                        "no lines changed"
                    }
                    .into(),
                );
            }
        }
        Part {
            change,
            old,
            new,
            note,
            rows,
        }
    }

    /// Its path, and the one it had before.
    pub(crate) fn title(&self) -> String {
        let c = &self.change;
        match &c.from {
            Some(from) => format!("{} {from} → {}", c.state.letter(), c.path),
            None => format!("{} {}", c.state.letter(), c.path),
        }
    }

    pub(crate) fn side(&self, old: bool, first: usize, count: usize) -> Vec<RowLine> {
        self.rows.side(old, first, count)
    }
}

/// What a row of a whole commit shows. Numbers are of its files, and rows in them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AllRow {
    Title(usize),
    Note(usize),
    Line(usize, usize),
    /// Lines left out.
    Gap,
    Blank,
    /// Files left out.
    More(usize),
}

/// The files of a commit under each other.
pub(crate) struct All {
    pub(crate) parts: Arc<Vec<Part>>,
    /// Made when first drawn, as each has its syntax to work out.
    pub(crate) sides: Vec<Option<(Side, Side)>>,
    pub(crate) rows: Vec<AllRow>,
    /// The first row of each change.
    starts: Vec<usize>,
}

impl All {
    /// `more` files aren't among `parts`.
    fn new(parts: Arc<Vec<Part>>, more: usize) -> All {
        let (mut rows, mut starts) = (Vec::new(), Vec::new());
        for (n, part) in parts.iter().enumerate() {
            if n > 0 {
                rows.push(AllRow::Blank);
            }
            rows.push(AllRow::Title(n));
            if part.note.is_some() {
                rows.push(AllRow::Note(n));
                continue;
            }
            // The next row of the file that isn't shown yet.
            let mut next = 0;
            for h in &part.rows.hunks {
                let (start, end) = part.rows.span(*h);
                let from = start.saturating_sub(AROUND).max(next);
                if from > next {
                    rows.push(AllRow::Gap);
                }
                let to = (end + AROUND).min(part.rows.rows.len());
                // Lines after the last change may have reached into this one.
                let first = (rows.len() + start).saturating_sub(from);
                rows.extend((from..to).map(|r| AllRow::Line(n, r)));
                starts.push(first);
                next = next.max(to);
            }
            if next < part.rows.rows.len() {
                rows.push(AllRow::Gap);
            }
        }
        if more > 0 {
            rows.extend([AllRow::Blank, AllRow::More(more)]);
        }
        All {
            sides: parts.iter().map(|_| None).collect(),
            parts,
            rows,
            starts,
        }
    }
}

/// A version of the file that can only be looked at.
pub(crate) struct Side {
    pub(crate) doc: Document,
    attached: Attached,
    pub(crate) view: View,
    /// There is no such version: no lines rather than an empty one.
    missing: bool,
}

pub struct Diff {
    /// The window it is in, and the document that had when it was opened. That is
    /// the newer side, unless `new` is there.
    window: u32,
    pub(crate) doc: u64,
    pub(crate) old: Side,
    pub(crate) new: Option<Side>,
    pub(crate) titles: [String; 2],
    pub(crate) rows: Rows,
    /// A whole commit, in place of `old`, `new` and `rows`.
    pub(crate) all: Option<All>,
    /// The commit shown, and which of its files unless it is all of them.
    of: Option<(String, Option<String>)>,
    /// The version of the document that `rows` is for.
    version: u64,
    /// The first row shown, and the view's first line it was worked out with.
    pub(crate) first: usize,
    top: usize,
    pub(crate) height: usize,
    /// Scrolled to where the cursor, here, isn't in view.
    held: Option<usize>,
    /// Both sides fit when last drawn.
    pub(crate) shown: bool,
    /// The Git page was hidden to make room.
    hid_page: bool,
    /// The commit the older side is from, while the other is the open file.
    commit: Option<String>,
    /// Where the cursor was in the file that two old versions cover.
    cursor: usize,
    /// The change that was jumped to last, unless the view was scrolled since.
    at: Option<usize>,
    /// A change to put back once git says that the older side is still right, and
    /// the document's version it was in.
    putting: Option<(Hunk, u64)>,
}

/// What to compare, as it came from git.
pub struct Versions {
    /// The file; its name says which language it is in.
    pub path: PathBuf,
    /// What each side is, for its title.
    pub titles: [String; 2],
    /// The commit `old` is from, when that is the last one.
    pub commit: Option<String>,
    pub old: Option<Vec<u8>>,
    pub new: New,
}

pub enum New {
    /// The file as it is open now.
    Open,
    /// A version from git, or none.
    Text(Option<Vec<u8>>),
}

/// Lines of a file can be put back, so no char may be lost.
fn not_text(t: &[u8]) -> bool {
    t.contains(&0) || std::str::from_utf8(t).is_err()
}

/// A version's text as a document has it. It was checked with [`not_text`].
fn clean(text: Vec<u8>) -> String {
    let mut text = String::from_utf8(text).unwrap_or_default();
    if crate::document::is_crlf(&text) {
        text = text.replace("\r\n", "\n");
    }
    if text.ends_with('\n') {
        text.pop();
    }
    text
}

fn lines(doc: &Document, missing: bool) -> Vec<String> {
    if missing {
        return Vec::new();
    }
    doc.text.to_string().split('\n').map(str::to_string).collect()
}

fn compare(old: &Side, new: &Document, missing: bool) -> Rows {
    let (a, b) = (lines(&old.doc, old.missing), lines(new, missing));
    let a: Vec<&str> = a.iter().map(String::as_str).collect();
    let b: Vec<&str> = b.iter().map(String::as_str).collect();
    Rows::new(&a, &b)
}

impl Editor {
    /// The side-by-side view of the current window's file, when it has one.
    pub(crate) fn live_diff(&self) -> Option<&Diff> {
        self.diff
            .as_ref()
            .filter(|d| d.new.is_none() && d.shown && d.window == self.windows.current() && d.doc == self.doc.id)
    }

    /// Whether this window shows two versions, and if so whether both are old.
    pub(crate) fn diff_here(&self) -> Option<bool> {
        let d = self.diff.as_ref()?;
        (d.window == self.windows.current() && d.doc == self.doc.id).then_some(d.new.is_some())
    }

    /// Two old versions have the main area, and get its keys.
    pub(crate) fn diff_viewer(&self) -> bool {
        self.diff_here() == Some(true) && self.explore.is_none()
    }

    /// Whether a window, with the cursor or not, shows two old versions.
    pub(crate) fn shows_versions(&self, window: u32) -> bool {
        let covered = self.explore.is_some() && window == self.windows.focused();
        !covered
            && self
                .diff
                .as_ref()
                .is_some_and(|d| d.window == window && d.new.is_some())
    }

    /// The line on a row of the window, unless it is filler or past the end.
    pub(crate) fn line_at_row(&self, row: usize) -> Option<usize> {
        match self.live_diff() {
            Some(d) => d.rows.rows.get(d.first + row)?.1,
            None if self.wraps() => self.wrapped_line_at_row(row),
            None => Some(self.view.top + row).filter(|l| *l <= self.last_line()),
        }
    }

    /// The line on or nearest to a row, which can be above or below the window.
    pub(crate) fn line_near_row(&self, row: isize) -> usize {
        let line = match self.live_diff() {
            Some(d) => d.rows.line_from(d.first.saturating_add_signed(row)),
            None => self.view.top.saturating_add_signed(row),
        };
        line.min(self.last_line())
    }

    /// Where a line is, in rows from the top of the window; `None` above it.
    pub(crate) fn row_of_line(&self, line: usize) -> Option<usize> {
        match self.live_diff() {
            Some(d) => d.rows.row_of(line).checked_sub(d.first),
            None => line.checked_sub(self.view.top),
        }
    }

    /// What to draw on each of the window's `height` rows.
    pub(crate) fn rows_shown(&self, height: usize) -> Vec<RowLine> {
        if let Some(d) = self.live_diff() {
            return d.rows.side(false, d.first, height);
        }
        let last = self.last_line();
        let line = |l| {
            if l <= last {
                (Some(l), Kind::Same)
            } else {
                (None, Kind::End)
            }
        };
        (self.view.top..self.view.top + height).map(line).collect()
    }

    pub(crate) fn diff_open(&self) -> bool {
        self.diff.is_some()
    }

    /// Compares again after an edit, keeping the same row at the top.
    fn refresh_diff(&mut self) {
        let doc = &self.doc;
        let Some(d) = self.diff.as_mut().filter(|d| d.version != doc.version) else {
            return;
        };
        let above = d.rows.row_of(d.top).saturating_sub(d.first);
        d.rows = compare(&d.old, doc, false);
        d.version = doc.version;
        d.top = self.view.top;
        d.first = d.rows.row_of(d.top).saturating_sub(above);
    }

    /// [`Editor::scroll_to_cursor`]'s part for the first line, counting filler.
    /// Returns whether there is a side-by-side view here.
    pub(crate) fn scroll_diff(&mut self, height: usize, margin: usize) -> bool {
        if self.live_diff().is_none() {
            return false;
        }
        self.refresh_diff();
        let (line, cursor, adrift) = (self.line(), self.cursor, self.is_adrift());
        let Some(d) = self.diff.as_mut() else { return false };
        d.height = height;
        if self.view.top != d.top {
            // A command moved the view.
            d.first = d.rows.row_of(self.view.top);
            d.held = None;
        }
        if !adrift && d.held != Some(cursor) {
            d.held = None;
            let row = d.rows.row_of(line);
            if row < d.first + margin {
                d.first = row.saturating_sub(margin);
                // What was removed from the start of the file.
                if line == 0 && row < height {
                    d.first = 0;
                }
            } else if row + margin >= d.first + height {
                d.first = row + margin + 1 - height;
            }
        }
        d.first = d.first.min(d.rows.last());
        d.top = d.rows.line_from(d.first);
        self.view.top = d.top;
        true
    }

    /// Moves the side-by-side view here by `by` rows, the cursor staying in its text
    /// but not in view. Returns whether there is one.
    pub(crate) fn wheel_diff(&mut self, by: isize) -> bool {
        if self.live_diff().is_none() {
            return false;
        }
        self.refresh_diff();
        let Some(d) = self.diff.as_mut() else { return false };
        d.first = d.first.saturating_add_signed(by).min(d.rows.last());
        d.top = d.rows.line_from(d.first);
        self.view.top = d.top;
        true
    }

    /// The same for `Ctrl-e`: the cursor moves as far as it must to stay in view,
    /// when any line is.
    pub(crate) fn scroll_diff_lines(&mut self, by: isize) -> bool {
        if !self.wheel_diff(by) {
            return false;
        }
        let Some(d) = self.diff.as_ref() else { return false };
        let margin = self.opts.scrolloff.min(d.height.max(1).saturating_sub(1) / 2);
        let (from, to) = (d.first + margin, d.first + d.height.max(1) - margin);
        let from = if d.first == 0 { 0 } else { from };
        let row = d.rows.row_of(self.line());
        let first = d.rows.of_new.partition_point(|r| *r < from);
        let end = d.rows.of_new.partition_point(|r| *r < to);
        if first < end && !(from..to).contains(&row) {
            self.goto_line(if row < from { first } else { end - 1 });
        }
        let cursor = self.cursor;
        if let Some(d) = self.diff.as_mut() {
            d.held = (first == end).then_some(cursor);
        }
        true
    }

    /// Half a page, in rows: filler is there to be read past. Returns whether there is
    /// a side-by-side view here.
    pub(crate) fn half_diff(&mut self, by: isize) -> bool {
        let Some(row) = self.live_diff().map(|d| d.rows.row_of(self.line())) else {
            return false;
        };
        self.scroll_diff_lines(by);
        let Some(d) = self.live_diff() else { return true };
        let line = d.rows.line_from(row.saturating_add_signed(by));
        // Unless that is on the other side of more filler than fits.
        let to = d.rows.row_of(line);
        if (d.first..d.first + d.height.max(1)).contains(&to) {
            self.goto_line(line);
        }
        true
    }

    /// A page of `rows`, or to the start or end when there is no more of it. Returns
    /// whether there is a side-by-side view here.
    pub(crate) fn page_diff(&mut self, down: bool, rows: usize) -> bool {
        let Some(before) = self.live_diff().map(|d| d.first) else {
            return false;
        };
        let by = isize::try_from(rows).unwrap_or(isize::MAX);
        self.scroll_diff_lines(if down { by } else { -by });
        if self.live_diff().is_some_and(|d| d.first == before) {
            self.goto_line(if down { self.last_line() } else { 0 });
        }
        true
    }

    /// Puts a line's row `down` rows from the top. Returns whether there is a
    /// side-by-side view here.
    pub(crate) fn place_in_diff(&mut self, line: usize, down: usize) -> bool {
        if self.live_diff().is_none() {
            return false;
        }
        self.refresh_diff();
        let Some(d) = self.diff.as_mut() else { return false };
        d.first = d.rows.row_of(line).saturating_sub(down);
        d.top = d.rows.line_from(d.first);
        d.held = None;
        self.view.top = d.top;
        true
    }

    /// The first and last line in view, or the cursor's when there is only filler.
    pub(crate) fn lines_in_view(&self) -> (usize, usize) {
        let last = self.last_line();
        let height = self.view.height.max(1);
        if let Some(lines) = self.wrapped_lines_in_view() {
            return lines;
        }
        let Some(d) = self.live_diff() else {
            let top = self.view.top.min(last);
            return (top, (top + height - 1).min(last));
        };
        let from = d.rows.of_new.partition_point(|r| *r < d.first);
        let to = d.rows.of_new.partition_point(|r| *r < d.first + height);
        if from < to {
            (from.min(last), (to - 1).min(last))
        } else {
            (self.line(), self.line())
        }
    }

    pub(crate) fn make_side(&mut self, path: &Path, text: Option<Vec<u8>>) -> Side {
        let missing = text.is_none();
        let text = clean(text.unwrap_or_default());
        let mut doc = Document::empty();
        doc.text = Rope::from_str(&text);
        doc.path = Some(path.to_path_buf());
        std::mem::swap(&mut self.doc, &mut doc);
        let (mut attached, _) = self.attach_doc();
        std::mem::swap(&mut self.doc, &mut doc);
        attached.opts.keep_editor_wide(&self.config_opts);
        attached.opts.signcolumn = "no".into();
        attached.opts.relativenumber = false;
        attached.opts.cursorline = false;
        Side {
            doc,
            attached,
            view: View::default(),
            missing,
        }
    }

    /// Shows two versions in this window. With the open file as the newer one, that
    /// has to be the file here.
    pub fn show_diff(&mut self, versions: Versions) {
        if self.open_diff(versions) {
            self.enter_versions();
        }
    }

    /// Shows what a commit changed, or one file of it, while the Git page keeps the keys.
    /// What is staged and what isn't are shown so too, by a name in place of the id.
    pub(crate) fn show_commit(
        &mut self,
        root: &Path,
        id: &str,
        titles: [String; 2],
        parts: &Arc<Vec<Part>>,
        file: Option<usize>,
        more: usize,
    ) {
        let part = file.map(|n| &parts[n]);
        let of = Some((id.to_string(), part.map(|p| p.change.path.clone())));
        if self.diff_here() == Some(true) && self.diff.as_ref().is_some_and(|d| d.of == of) {
            return;
        }
        let whole = part.is_none_or(|p| p.note.is_some());
        let text = |t: fn(&Part) -> &Option<Vec<u8>>| part.filter(|_| !whole).and_then(|p| t(p).clone());
        let opened = self.open_diff(Versions {
            path: part.map_or(root.to_path_buf(), |p| root.join(&p.change.path)),
            titles,
            commit: None,
            old: text(|p| &p.old),
            new: New::Text(text(|p| &p.new)),
        });
        let Some(d) = self.diff.as_mut().filter(|_| opened) else {
            return;
        };
        d.of = of;
        if whole {
            let mut all = All::new(parts.clone(), more);
            if let Some(n) = file {
                // One without lines to show: only why.
                all.rows = vec![AllRow::Title(n), AllRow::Note(n)];
                all.starts.clear();
            }
            d.all = Some(all);
            d.at = None;
        }
        self.focus = Focus::Git;
    }

    /// Whether all of a commit, or one file of it, is what this window shows.
    pub(crate) fn shows_commit(&self, id: &str) -> Option<bool> {
        let (of, file) = self
            .diff
            .as_ref()
            .filter(|_| self.diff_here() == Some(true))?
            .of
            .as_ref()?;
        (of == id).then_some(file.is_none())
    }

    /// Has the next [`Editor::show_commit`] show its files anew, though they are the
    /// same ones. Returns the first row in view now.
    pub(crate) fn outdate_versions(&mut self) -> usize {
        self.diff.as_mut().map_or(0, |d| {
            d.of = None;
            d.first
        })
    }

    /// Goes back to that row, or the last one.
    pub(crate) fn versions_from(&mut self, row: usize) {
        if let Some(d) = self.diff.as_mut() {
            d.first = row.min(d.count().saturating_sub(1));
        }
    }

    /// Gives two versions the keys, and the Git page's room when there is little.
    pub(crate) fn enter_versions(&mut self) {
        if self.diff_here().is_none() {
            return;
        }
        if self.git_shown() && (!self.opts.dock || self.windows.focused_width() < ROOMY) {
            self.show_git(false);
            if let Some(d) = self.diff.as_mut() {
                d.hid_page = true;
            }
        }
        self.focus = Focus::Editor;
    }

    /// Returns whether it was opened, and not only renewed or refused.
    fn open_diff(&mut self, versions: Versions) -> bool {
        let Versions {
            path,
            titles,
            commit,
            old,
            new,
        } = versions;
        let asked = self.git_view.asked_at.take();
        let text = [Some(&old), if let New::Text(t) = &new { Some(t) } else { None }];
        if text.into_iter().flatten().flatten().any(|t| not_text(t)) {
            self.diff_failed();
            self.error("not UTF-8 text, so it can't be compared");
            return false;
        }
        let live = matches!(new, New::Open);
        if live && self.diff_path().is_some_and(|p| crate::buffers::same_file(p, &path)) {
            self.renew_diff(&path, commit, old);
            return false;
        }
        if !live && self.focus != Focus::Git {
            // Gone from the page since: this would cover what is being done now.
            return false;
        }
        if live
            && !self
                .doc
                .path
                .as_deref()
                .is_some_and(|p| crate::buffers::same_file(p, &path))
        {
            // Another file was opened while git was looking.
            return false;
        }
        let hid_page = self.diff.take().is_some_and(|d| d.hid_page);
        let old = self.make_side(&path, old);
        let new = match new {
            New::Open => None,
            New::Text(t) => Some(self.make_side(&path, t)),
        };
        let rows = match &new {
            Some(n) => compare(&old, &n.doc, n.missing),
            None => compare(&old, &self.doc, false),
        };
        if live && rows.hunks.is_empty() {
            self.info("no changes since the last commit");
        }
        self.explore = None;
        self.diff = Some(Diff {
            window: self.windows.focused(),
            doc: self.doc.id,
            old,
            new,
            titles,
            rows,
            all: None,
            of: None,
            version: self.doc.version,
            first: 0,
            top: self.view.top,
            height: self.view.height,
            held: None,
            shown: true,
            hid_page,
            commit,
            cursor: self.cursor,
            at: None,
            putting: None,
        });
        if live {
            self.view.top = self.view.top.min(self.last_line());
            if let Some(d) = self.diff.as_mut() {
                d.top = self.view.top;
                d.first = d.rows.row_of(d.top);
            }
            // Not under someone who went on working in the meantime.
            let same = asked.is_none_or(|a| a == (self.doc.id, self.doc.version, self.cursor));
            let first = self.diff.as_ref().and_then(|d| d.rows.hunks.first().copied());
            if let Some(h) = first.filter(|_| same) {
                self.leave_mode();
                self.go_to_hunk(h);
            }
        } else if let Some(d) = self.diff.as_mut() {
            d.visit(0);
        }
        true
    }

    /// The older side of the open comparison again, as git has it now.
    fn renew_diff(&mut self, path: &Path, commit: Option<String>, old: Option<Vec<u8>>) {
        let old = self.make_side(path, old);
        let Some(d) = self.diff.as_mut() else { return };
        let same = lines(&old.doc, old.missing) == lines(&d.old.doc, d.old.missing);
        let putting = d.putting.take();
        d.commit = commit;
        if !same {
            let left = d.old.view.left;
            d.old = old;
            d.old.view.left = left;
            // Compared again when next drawn.
            d.version = u64::MAX;
        }
        let Some((hunk, version)) = putting else { return };
        let here = self.diff_here() == Some(false) && self.doc.version == version;
        if same && here {
            self.put_back(hunk);
        } else {
            self.info("not put back: the file or the last commit changed since");
        }
    }

    /// The file whose open version is being compared.
    pub(crate) fn diff_path(&self) -> Option<&Path> {
        self.diff.as_ref().filter(|d| d.new.is_none())?.old.doc.path.as_deref()
    }

    /// The file being compared, when the repository at `root` has a newer last
    /// commit than its older side. Says so once for each commit.
    pub(crate) fn diff_is_behind(&mut self, root: &Path, commit: Option<String>) -> Option<PathBuf> {
        let path = self.diff_path().filter(|p| p.starts_with(root))?.to_path_buf();
        let d = self.diff.as_mut().filter(|d| d.commit != commit)?;
        d.commit = commit;
        Some(path)
    }

    /// git couldn't say what the older side is.
    pub(crate) fn diff_failed(&mut self) {
        if let Some(d) = self.diff.as_mut() {
            d.putting = None;
        }
    }

    /// Going to a place in a file: two old versions don't stay in front of it.
    pub(crate) fn leave_versions(&mut self) {
        if self.diff_here() == Some(true) {
            let focus = self.focus;
            self.close_diff();
            self.focus = focus;
        }
    }

    pub(crate) fn close_diff(&mut self) {
        let Some(d) = self.diff.take() else { return };
        if d.hid_page && self.panel_view().is_none() {
            self.show_git(true);
            self.focus = Focus::Editor;
        }
        // On to the next file of the commit.
        if d.new.is_some() && self.git_shown() {
            self.focus = Focus::Git;
        }
    }

    /// Drops the view when its window is gone or shows another file.
    pub(crate) fn check_diff(&mut self) {
        let Some(d) = &self.diff else { return };
        let there = if d.window == self.windows.focused() {
            // Something moved the cursor of the file behind two old versions.
            let left = d.new.is_some() && d.cursor != self.cursor;
            d.doc == self.doc.id && !left
        } else {
            self.windows.others().any(|o| o == (d.window, d.doc))
        };
        if !there {
            let focus = self.focus;
            self.close_diff();
            self.focus = focus;
        }
    }

    fn go_to_hunk(&mut self, hunk: Hunk) {
        let line = hunk.2.min(self.last_line());
        self.push_jump();
        self.goto_line(line);
        if let Some(d) = self.diff.as_mut() {
            d.go_to(Some(hunk));
            d.top = d.rows.line_from(d.first);
            self.view.top = d.top;
        }
    }

    pub(crate) fn diff_action(&mut self, name: &str) {
        if name == "diff.toggle" {
            return match self.diff_here() {
                Some(_) => self.close_diff(),
                None => self.compare_with_commit(),
            };
        }
        if self.diff_here() == Some(true) {
            let d = self.diff.as_mut().filter(|d| d.changes() > 0);
            return match (d, name) {
                (_, "diff.put_back") => self.info("only a change in the file itself can be put back"),
                (_, "diff.stage") => self.info("only a change in the file itself can be staged"),
                (Some(d), _) => d.jump(name == "diff.next"),
                (None, _) => self.info("no changed lines here"),
            };
        }
        if self.live_diff().is_none() {
            return self.info("no comparison here (:Diff opens one)");
        }
        self.refresh_diff();
        let line = self.line();
        let hunks = self.diff.as_ref().map(|d| d.rows.hunks.clone()).unwrap_or_default();
        let last = self.last_line();
        let start = |h: &&Hunk| h.2.min(last);
        let to = match name {
            "diff.next" => hunks.iter().find(|h| start(h) > line).or(hunks.first()),
            "diff.prev" => hunks.iter().rev().find(|h| start(h) < line).or(hunks.last()),
            "diff.stage" => return self.stage_hunk(&hunks),
            _ => return self.ask_put_back(&hunks),
        };
        match to {
            Some(h) => self.go_to_hunk(*h),
            None => self.info("no changes since the last commit"),
        }
    }

    /// Whether `>` and `<` go between changes: this window has a comparison.
    pub(crate) fn steps_changes(&self) -> bool {
        self.live_diff().is_some() || self.diff_here() == Some(true)
    }

    /// `>` or `<` there.
    pub(crate) fn step_change(&mut self, c: char) {
        self.diff_action(if c == '>' { "diff.next" } else { "diff.prev" });
    }

    /// A click on the line of changes, `width` columns long: to the change there, or
    /// else to that place.
    pub(crate) fn click_changes(&mut self, x: u16, width: u16) {
        let live = self.live_diff().is_some();
        if live {
            self.refresh_diff();
        }
        let last = self.last_line();
        let Some(d) = self.diff.as_mut() else { return };
        let away = |n: &usize| d.column_of(*n, width).abs_diff(x);
        let near = (0..d.changes()).min_by_key(away).filter(|n| away(n) <= 1);
        let row = x as usize * d.count() / width.max(1) as usize;
        match near {
            Some(n) if live => {
                let hunk = d.rows.hunks[n];
                self.go_to_hunk(hunk);
            }
            Some(n) => d.visit(n),
            None if live => {
                let (line, down) = (d.rows.line_from(row).min(last), d.lead());
                self.push_jump();
                self.goto_line(line);
                self.place_in_diff(line, down);
            }
            None => {
                d.at = None;
                d.first = row.saturating_sub(d.lead());
            }
        }
    }

    /// The change on the cursor's line, and its file.
    fn hunk_here(&self, hunks: &[Hunk]) -> Option<(Hunk, PathBuf)> {
        let line = self.line();
        let last = self.last_line();
        // Lines that are gone belong to the line after them, or the last one.
        let here = hunks
            .iter()
            .find(|(_, _, b0, b1)| (*b0..*b1).contains(&line) || b0 == b1 && line == (*b0).min(last));
        Some((*here?, self.diff_path()?.to_path_buf()))
    }

    /// Stages the change at the cursor, or unstages it.
    fn stage_hunk(&mut self, hunks: &[Hunk]) {
        let Some((hunk, path)) = self.hunk_here(hunks) else {
            return self.info("no change on this line");
        };
        if self.doc.is_modified() {
            return self.info("save the file first: git stages what is saved");
        }
        self.stage_part(path, (hunk.2, hunk.3));
    }

    /// Puts the change at the cursor back, after asking git for the last commit's
    /// version again: there may have been a commit since.
    fn ask_put_back(&mut self, hunks: &[Hunk]) {
        let Some((hunk, path)) = self.hunk_here(hunks) else {
            return self.info("no change on this line");
        };
        let version = self.doc.version;
        if let Some(d) = self.diff.as_mut() {
            d.putting = Some((hunk, version));
        }
        self.ask_committed(path);
    }

    /// Makes a change read as it did in the commit.
    fn put_back(&mut self, (a0, a1, b0, b1): Hunk) {
        let Some(d) = self.diff.as_ref() else { return };
        let old = lines(&d.old.doc, d.old.missing);
        let mut new = lines(&self.doc, false);
        new.splice(b0..b1, old[a0..a1].iter().cloned());
        let mut text = new.join("\n");
        if self.doc.has_final_newline() {
            text.push('\n');
        }
        self.leave_mode();
        self.doc.commit();
        self.doc.begin(self.cursor);
        let mut cursor = self.cursor;
        crate::ide::replace_minimal(&mut self.doc, &text, &mut cursor);
        self.doc.commit();
        self.set_cursor(cursor);
        self.info("put back as in the last commit");
    }

    /// A key while two old versions have the main area.
    pub(crate) fn diff_key(&mut self, c: char) {
        let Some(d) = self.diff.as_mut() else { return };
        let half = (d.height / 2).max(1) as isize;
        let page = d.height.max(3) as isize - 2;
        let at = d.at;
        // Set again by a jump.
        d.at = None;
        match c {
            'j' | keys::DOWN => d.scroll(1),
            'k' | keys::UP => d.scroll(-1),
            c if c == ctrl('d') => d.scroll(half),
            c if c == ctrl('u') => d.scroll(-half),
            c if c == ctrl('f') || c == keys::PAGE_DOWN => d.scroll(page),
            c if c == ctrl('b') || c == keys::PAGE_UP => d.scroll(-page),
            'g' | keys::HOME => d.first = 0,
            'G' | keys::END => d.scroll(isize::MAX),
            'l' | keys::RIGHT => d.old.view.left += 4,
            'h' | keys::LEFT => d.old.view.left = d.old.view.left.saturating_sub(4),
            'n' | 'N' | '>' | '<' => {
                d.at = at;
                d.jump(matches!(c, 'n' | '>'));
            }
            ':' => {
                d.at = at;
                self.command_key(c);
            }
            'q' | keys::ESC => self.close_diff(),
            _ => d.at = at,
        }
    }

    /// Runs `f` with one side in place of the current document, for drawing it.
    pub(crate) fn with_side<R>(&mut self, side: &mut Side, f: impl FnOnce(&mut Editor) -> R) -> R {
        side.attached.opts.number = self.opts.number || self.opts.relativenumber;
        side.attached.opts.hlsearch = self.opts.hlsearch;
        self.swap_side(side);
        let cursor = std::mem::take(&mut self.cursor);
        let mode = std::mem::replace(&mut self.mode, Mode::Normal);
        let found = self.inc_match.take();
        let spans = std::mem::take(&mut self.sub_spans);
        let out = f(self);
        self.sub_spans = spans;
        self.inc_match = found;
        self.mode = mode;
        self.cursor = cursor;
        self.swap_side(side);
        out
    }

    fn swap_side(&mut self, side: &mut Side) {
        std::mem::swap(&mut self.doc, &mut side.doc);
        std::mem::swap(&mut self.view, &mut side.view);
        std::mem::swap(&mut self.opts, &mut side.attached.opts);
        std::mem::swap(&mut self.language, &mut side.attached.language);
        std::mem::swap(&mut self.syntax, &mut side.attached.syntax);
    }
}

impl Diff {
    pub(crate) fn scroll(&mut self, by: isize) {
        // Until the last row is at the bottom.
        let most = self.count().saturating_sub(self.height.max(1));
        self.first = self.first.saturating_add_signed(by).min(most);
    }

    /// Rows kept above a change that was jumped to.
    fn lead(&self) -> usize {
        self.height / 4
    }

    pub(crate) fn changes(&self) -> usize {
        self.all.as_ref().map_or(self.rows.hunks.len(), |a| a.starts.len())
    }

    /// The first row of a change.
    fn start_of(&self, n: usize) -> Option<usize> {
        match &self.all {
            Some(a) => a.starts.get(n).copied(),
            None => self.rows.hunks.get(n).map(|h| self.rows.span(*h).0),
        }
    }

    /// How many changes start above a row.
    fn changes_before(&self, row: usize) -> usize {
        let above = |n: &usize| self.start_of(*n).is_some_and(|r| r < row);
        (0..self.changes()).take_while(above).count()
    }

    fn count(&self) -> usize {
        self.all.as_ref().map_or(self.rows.rows.len(), |a| a.rows.len())
    }

    /// The change that is current: at or above the cursor's line, or while neither side
    /// can be edited the one jumped to or in view.
    pub(crate) fn change_here(&self, line: usize) -> Option<usize> {
        if self.new.is_none() {
            let last = self.rows.of_new.len().saturating_sub(1);
            return self
                .rows
                .hunks
                .partition_point(|h| h.2.min(last) <= line)
                .checked_sub(1);
        }
        let above = || self.changes_before(self.first + self.lead() + 1).checked_sub(1);
        self.at.or_else(above)
    }

    /// How the first line of a change differs.
    pub(crate) fn kind_of(&self, n: usize) -> Kind {
        let Some(row) = self.start_of(n) else { return Kind::Same };
        let side = match self.all.as_ref().map(|a| (a, a.rows.get(row))) {
            Some((a, Some(AllRow::Line(part, r)))) => a.parts[*part].side(false, *r, 1),
            Some(_) => return Kind::Same,
            None => self.rows.side(false, row, 1),
        };
        match side[0].1 {
            Kind::Filler => Kind::Removed,
            kind => kind,
        }
    }

    /// Where a change is on a line of `width` columns that stands for all rows.
    pub(crate) fn column_of(&self, n: usize, width: u16) -> u16 {
        let row = self.start_of(n).unwrap_or(0);
        let column = row * width as usize / self.count().max(1);
        (column as u16).min(width.saturating_sub(1))
    }

    /// Goes to the change after or before the one jumped to last, or else the one in
    /// view, and round at the ends.
    fn jump(&mut self, next: bool) {
        let here = self.first + self.lead();
        let last = self.changes().saturating_sub(1);
        let to = if next {
            let to = self.at.map_or_else(|| self.changes_before(here + 1), |i| i + 1);
            if to > last { 0 } else { to }
        } else {
            let at = self.at.unwrap_or_else(|| self.changes_before(here));
            at.checked_sub(1).unwrap_or(last)
        };
        self.visit(to);
    }

    /// Goes to a change by its number, while neither side can be edited.
    fn visit(&mut self, n: usize) {
        self.at = Some(n);
        if let Some(start) = self.start_of(n) {
            self.first = start.saturating_sub(self.lead());
        }
    }

    /// Scrolls by hand, which decides where the next jump starts.
    pub(crate) fn wheel(&mut self, by: isize) {
        self.at = None;
        self.scroll(by);
    }

    /// Shows a hunk, a little way down unless it is all in view.
    fn go_to(&mut self, hunk: Option<Hunk>) {
        let Some(h) = hunk else { return };
        let (start, end) = self.rows.span(h);
        if start < self.first || end > self.first + self.height {
            self.first = start.saturating_sub(self.lead());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(old: &str, new: &str) -> Rows {
        let old: Vec<&str> = old.split_whitespace().collect();
        let new: Vec<&str> = new.split_whitespace().collect();
        Rows::new(&old, &new)
    }

    /// Each side as line numbers from 1 with a letter for how it differs.
    fn shown(r: &Rows) -> [String; 2] {
        [true, false].map(|old| {
            let side = r.side(old, 0, r.rows.len());
            let one = |(line, kind): &RowLine| {
                let kind = match kind {
                    Kind::Same => "",
                    Kind::Changed => "c",
                    Kind::Added => "a",
                    Kind::Removed => "r",
                    Kind::Filler => "-",
                    Kind::End => "~",
                };
                line.map_or(String::new(), |l| (l + 1).to_string()) + kind
            };
            side.iter().map(one).collect::<Vec<_>>().join(" ")
        })
    }

    #[test]
    fn lines_match_up() {
        for (old, new, want) in [
            ("a b c", "a b c", ["1 2 3", "1 2 3"]),
            ("a b c", "a x c", ["1 2c 3", "1 2c 3"]),
            ("a c", "a b c", ["1 - 2", "1 2a 3"]),
            ("a b c", "a c", ["1 2r 3", "1 - 2"]),
            ("a b c d", "a x d", ["1 2c 3r 4", "1 2c - 3"]),
            ("a b", "a", ["1 2r", "1 -"]),
            ("a b", "b", ["1r 2", "- 1"]),
            ("", "a b", ["- -", "1a 2a"]),
            ("a b", "", ["1r 2r", "- -"]),
        ] {
            assert_eq!(shown(&rows(old, new)), want, "{old} / {new}");
        }
    }

    #[test]
    fn where_a_change_is() {
        let spans = |r: &Rows| r.hunks.iter().map(|h| r.span(*h)).collect::<Vec<_>>();
        assert_eq!(spans(&rows("a b c d", "a x d e")), [(1, 3), (4, 5)]);
        // Gone from the start, and from the end.
        assert_eq!(spans(&rows("a b c d", "c")), [(0, 2), (3, 4)]);
        let r = rows("a b c d", "c");
        assert_eq!((r.row_of(0), r.line_from(0), r.line_from(3)), (2, 0, 0));
    }
}
