//! Splits: several files, or several places in one, on screen at once.
//!
//! The window with the cursor is the editor itself: its document, cursor and
//! view are the [`Editor`]'s own, so everything else goes on working on "the
//! current file". The other windows are records of which open document they
//! show; moving to one swaps the two. Their cursor and first line live in the
//! document ([`Document::places`]), which moves them with edits like marks.

use std::collections::HashMap;

use ratatui_core::layout::{Position, Rect};
use serde_json::{Value, json};

use crate::document::Document;
use crate::editor::{Editor, Mode, View};
use crate::explorer::Focus;
use crate::keys;
use crate::options::Options;
use crate::shell::Pane;
use crate::syntax::Syntax;

/// The smallest window a split may leave, with the row for its name.
const MIN_WIDTH: u16 = 20;
const MIN_HEIGHT: u16 = 4;

/// How the windows share the screen.
#[derive(Debug, Clone, PartialEq)]
pub enum Layout {
    Window(u32),
    /// Side by side, or with `down` one above the other, each with its share.
    Split {
        down: bool,
        parts: Vec<(f32, Layout)>,
    },
}

impl Layout {
    /// The windows from left to right and top to bottom.
    pub fn windows(&self) -> Vec<u32> {
        match self {
            Layout::Window(id) => vec![*id],
            Layout::Split { parts, .. } => parts.iter().flat_map(|(_, l)| l.windows()).collect(),
        }
    }

    /// Where each window goes in `area`. Windows side by side have a column
    /// between them.
    pub fn place(&self, area: Rect, out: &mut Vec<(u32, Rect)>) {
        match self {
            Layout::Window(id) => out.push((*id, area)),
            Layout::Split { down, parts } => {
                for ((_, part), rect) in parts.iter().zip(share(area, *down, parts)) {
                    part.place(rect, out);
                }
            }
        }
    }

    /// Moves a border of window `id` by `by` cells: the one after it, or for the
    /// last in its line the one before. `area` is where this layout goes. Returns
    /// whether there is a border that way.
    fn move_border(&mut self, area: Rect, id: u32, down: bool, by: i32) -> bool {
        let Layout::Split { down: d, parts } = self else {
            return false;
        };
        let Some(i) = parts.iter().position(|(_, l)| l.windows().contains(&id)) else {
            return false;
        };
        let rects = share(area, *d, parts);
        // The innermost line of windows that way.
        if parts[i].1.move_border(rects[i], id, down, by) {
            return true;
        }
        if *d != down {
            return false;
        }
        let before = if i + 1 < parts.len() { i } else { i - 1 };
        shift(parts, &rects, down, before, by);
        true
    }

    /// The border at `at`: which part to go into at each level, the last being
    /// the part before the border. Between windows one above the other, it is
    /// the row with the upper one's name.
    fn border_at(&self, area: Rect, at: Position) -> Option<Vec<usize>> {
        let Layout::Split { down, parts } = self else {
            return None;
        };
        for (i, r) in share(area, *down, parts).into_iter().enumerate() {
            let edge = if *down {
                Rect::new(r.x, r.bottom().saturating_sub(1), r.width, 1)
            } else {
                Rect::new(r.right(), r.y, 1, r.height)
            };
            if i + 1 < parts.len() && edge.contains(at) {
                return Some(vec![i]);
            }
            if r.contains(at) {
                let mut path = parts[i].1.border_at(r, at)?;
                path.insert(0, i);
                return Some(path);
            }
        }
        None
    }

    /// Moves the border at `path` by what `by` says, given whether it goes up
    /// and down and where it is. Returns the cells moved, if it is there.
    fn move_border_at(&mut self, area: Rect, path: &[usize], by: impl FnOnce(bool, u16) -> i32) -> Option<i32> {
        let Layout::Split { down, parts } = self else {
            return None;
        };
        let (&i, rest) = path.split_first()?;
        let rects = share(area, *down, parts);
        let r = *rects.get(i)?;
        if !rest.is_empty() {
            return parts[i].1.move_border_at(r, rest, by);
        }
        if i + 1 >= parts.len() {
            return None;
        }
        let by = by(*down, if *down { r.bottom().saturating_sub(1) } else { r.right() });
        shift(parts, &rects, *down, i, by);
        Some(by)
    }

    /// Gives the windows in each line the same room.
    fn equalize(&mut self) {
        if let Layout::Split { parts, .. } = self {
            for (w, l) in parts {
                *w = 1.0;
                l.equalize();
            }
        }
    }

    /// Puts window `new` after window `at`. The windows in line with it share
    /// the room equally again.
    fn split(&mut self, at: u32, new: u32, down: bool) {
        match self {
            Layout::Window(id) if *id == at => {
                let parts = vec![(1.0, Layout::Window(at)), (1.0, Layout::Window(new))];
                *self = Layout::Split { down, parts };
            }
            Layout::Window(_) => {}
            Layout::Split { down: d, parts } => {
                if let Some(i) = parts.iter().position(|(_, l)| *l == Layout::Window(at)) {
                    if *d == down {
                        parts.insert(i + 1, (1.0, Layout::Window(new)));
                        parts.iter_mut().for_each(|(w, _)| *w = 1.0);
                        return;
                    }
                }
                parts.iter_mut().for_each(|(_, l)| l.split(at, new, down));
            }
        }
    }

    /// Takes window `id` out; the one before it (or after, for the first)
    /// gets its room. The last window can't be taken out.
    fn remove(&mut self, id: u32) {
        let Layout::Split { down, parts } = self else { return };
        if let Some(i) = parts.iter().position(|(_, l)| *l == Layout::Window(id)) {
            let (weight, _) = parts.remove(i);
            parts[i.saturating_sub(1)].0 += weight;
        } else {
            parts.iter_mut().for_each(|(_, l)| l.remove(id));
        }
        // A split left with one part is that part; one inside a split the same
        // way joins it, keeping its share.
        let mut flat = Vec::new();
        for (weight, part) in std::mem::take(parts) {
            match part {
                Layout::Split { down: d, parts: inner } if d == *down => {
                    let total: f32 = inner.iter().map(|(w, _)| w).sum();
                    flat.extend(inner.into_iter().map(|(w, l)| (weight * w / total, l)));
                }
                part => flat.push((weight, part)),
            }
        }
        *self = match flat.len() {
            1 => flat.remove(0).1,
            _ => Layout::Split {
                down: *down,
                parts: flat,
            },
        };
    }
}

/// Moves the border after part `before` by `by` cells. The shares become the
/// sizes in cells.
fn shift(parts: &mut [(f32, Layout)], rects: &[Rect], down: bool, before: usize, by: i32) {
    for ((w, _), r) in parts.iter_mut().zip(rects) {
        *w = f32::from(if down { r.height } else { r.width }.max(1));
    }
    let by = by as f32;
    parts[before].0 = (parts[before].0 + by).max(1.0);
    parts[before + 1].0 = (parts[before + 1].0 - by).max(1.0);
}

/// Divides `area` among the parts of a split.
fn share(area: Rect, down: bool, parts: &[(f32, Layout)]) -> Vec<Rect> {
    let gaps = if down { 0 } else { parts.len() as u16 - 1 };
    let room = if down { area.height } else { area.width }.saturating_sub(gaps);
    let total: f32 = parts.iter().map(|(w, _)| w).sum();
    let (mut sum, mut from) = (0.0, 0);
    let mut out = Vec::with_capacity(parts.len());
    for (i, (weight, _)) in parts.iter().enumerate() {
        sum += weight;
        let to = if i + 1 == parts.len() {
            room
        } else {
            ((sum / total * f32::from(room)).round() as u16).clamp(from, room)
        };
        out.push(if down {
            Rect::new(area.x, area.y + from, area.width, to - from)
        } else {
            Rect::new(area.x + from + i as u16, area.y, to - from, area.height)
        });
        from = to;
    }
    out
}

/// What a window shows: a document's id, the cursor and the first line.
type Place = (u64, usize, usize);

/// The splits of a session.
pub(crate) enum Saved {
    Window { place: Place, focused: bool },
    Split { down: bool, parts: Vec<(f32, Saved)> },
}

impl Saved {
    /// Reads what [`Editor::saved_windows`] made. Windows that `place` has nothing
    /// for are left out, and the others get their room.
    pub(crate) fn read(v: &Value, place: &mut dyn FnMut(&Value) -> Option<Place>) -> Option<Saved> {
        let Some(parts) = v["parts"].as_array() else {
            return Some(Saved::Window {
                place: place(v)?,
                focused: v["focused"] == true,
            });
        };
        let mut parts: Vec<(f32, Saved)> = parts
            .iter()
            .filter_map(|p| {
                let weight = p["share"].as_f64().unwrap_or(1.0) as f32;
                let weight = if weight.is_finite() { weight.max(0.01) } else { 1.0 };
                Some((weight, Saved::read(p, place)?))
            })
            .collect();
        match parts.len() {
            0 => None,
            1 => Some(parts.remove(0).1),
            _ => Some(Saved::Split {
                down: v["down"] == true,
                parts,
            }),
        }
    }
}

/// A window without the cursor.
struct Other {
    id: u32,
    /// The [`Document::id`] of the file it shows.
    doc: u64,
    view: View,
    want_col: usize,
}

/// What the editor works out for the document it shows.
pub(crate) struct Attached {
    pub opts: Options,
    pub language: Option<String>,
    pub syntax: Option<Syntax>,
}

pub struct Windows {
    layout: Layout,
    /// The window with the cursor.
    focused: u32,
    /// The one that had it before.
    previous: u32,
    others: Vec<Other>,
    next_id: u32,
    /// Of the documents other windows show, when that isn't the current one.
    attached: HashMap<u64, Attached>,
    /// Where the windows were last drawn, and the cursor.
    area: Rect,
    cursor: Position,
    /// The window that is current only for [`Editor::with_window`].
    visiting: Option<u32>,
}

impl Default for Windows {
    fn default() -> Self {
        Windows {
            layout: Layout::Window(0),
            focused: 0,
            previous: 0,
            others: Vec::new(),
            next_id: 1,
            attached: HashMap::new(),
            area: Rect::default(),
            cursor: Position::default(),
            visiting: None,
        }
    }
}

impl Windows {
    pub fn count(&self) -> usize {
        self.others.len() + 1
    }

    pub fn focused(&self) -> u32 {
        self.focused
    }

    /// The window whose document is the current one, if only for a moment.
    pub(crate) fn current(&self) -> u32 {
        self.visiting.unwrap_or(self.focused)
    }

    /// The columns of the window with the cursor, when last drawn.
    pub(crate) fn focused_width(&self) -> u16 {
        let all = self.placed(self.area);
        all.iter()
            .find(|(id, _)| *id == self.focused)
            .map_or(0, |(_, r)| r.width)
    }

    /// The other windows, and the document each shows.
    pub fn others(&self) -> impl Iterator<Item = (u32, u64)> + '_ {
        self.others.iter().map(|o| (o.id, o.doc))
    }

    /// Whether a window without the cursor shows the document.
    pub(crate) fn shows(&self, doc: u64) -> bool {
        self.others.iter().any(|o| o.doc == doc)
    }

    /// The config changed: options and highlighting are worked out again.
    pub(crate) fn detach_all(&mut self) {
        self.attached.clear();
    }

    /// The document is about to be attached afresh.
    pub(crate) fn detach(&mut self, doc: u64) {
        self.attached.remove(&doc);
    }

    pub(crate) fn set_cursor_place(&mut self, at: Position) {
        self.cursor = at;
    }

    fn placed(&self, area: Rect) -> Vec<(u32, Rect)> {
        let mut out = Vec::new();
        self.layout.place(area, &mut out);
        out
    }

    /// The border at a place on screen, for [`Windows::drag_border`].
    pub(crate) fn border_at(&self, at: Position) -> Option<Vec<usize>> {
        self.layout.border_at(self.area, at)
    }

    /// Moves a border to `to`, or as near as the windows beside it stay big enough.
    pub(crate) fn drag_border(&mut self, path: &[usize], to: Position) {
        let mut want = None;
        loop {
            let mut layout = self.layout.clone();
            let by = layout.move_border_at(self.area, path, |down, now| {
                want.unwrap_or(i32::from(if down { to.y } else { to.x }) - i32::from(now))
            });
            match by {
                None | Some(0) => return,
                Some(_) if self.resize_to(layout) => return,
                Some(by) => want = Some(by - by.signum()),
            }
        }
    }

    /// Takes a layout with other sizes, unless it makes a window too small.
    fn resize_to(&mut self, layout: Layout) -> bool {
        let old = self.placed(self.area);
        let mut new = Vec::new();
        layout.place(self.area, &mut new);
        let fits = |new: u16, old: u16, min: u16| new >= min || new >= old;
        let ok = new
            .iter()
            .zip(&old)
            .all(|((_, n), (_, o))| fits(n.width, o.width, MIN_WIDTH) && fits(n.height, o.height, MIN_HEIGHT));
        if ok {
            self.layout = layout;
        }
        ok
    }

    /// Where each window goes in `area`: only the one with the cursor when
    /// they don't all fit.
    pub(crate) fn arrange(&mut self, area: Rect) -> Vec<(u32, Rect)> {
        self.area = area;
        let all = self.placed(area);
        if all.iter().all(|(_, r)| r.width >= 8 && r.height >= 2) {
            all
        } else {
            vec![(self.focused, area)]
        }
    }

    /// The windows in line with the cursor along a direction, each with how far
    /// along it starts.
    fn in_line(&self, dx: i32, dy: i32) -> Vec<(u32, i32)> {
        let mut all = self.placed(self.area);
        let mut at = self.cursor;
        let here = |all: &[(u32, Rect)]| all.iter().find(|(id, _)| *id == self.focused).map(|(_, r)| *r);
        let fits = all.iter().all(|(_, r)| r.width >= 8 && r.height >= 2);
        if !fits || !here(&all).is_some_and(|r| r.contains(at)) {
            // Not all on screen: go by where they would be on a big one.
            all = self.placed(Rect::new(0, 0, 10_000, 10_000));
            let r = here(&all).unwrap_or_default();
            at = Position::new(r.x + r.width / 2, r.y + r.height / 2);
        }
        all.iter()
            .filter(|(_, r)| {
                if dx != 0 {
                    (r.top()..r.bottom()).contains(&at.y)
                } else {
                    (r.left()..r.right()).contains(&at.x)
                }
            })
            .map(|(id, r)| (*id, i32::from(if dx != 0 { r.x } else { r.y }) * (dx + dy)))
            .collect()
    }

    /// The next window in a direction, level with the cursor.
    fn towards(&self, dx: i32, dy: i32) -> Option<u32> {
        let line = self.in_line(dx, dy);
        let from = line.iter().find(|(id, _)| *id == self.focused)?.1;
        let ahead = line.iter().filter(|(_, p)| *p > from);
        ahead.min_by_key(|(_, p)| *p).map(|(id, _)| *id)
    }

    /// The first window met coming in from outside in a direction.
    fn edge_window(&self, dx: i32, dy: i32) -> Option<u32> {
        let line = self.in_line(dx, dy);
        line.iter().min_by_key(|(_, p)| *p).map(|(id, _)| *id)
    }
}

impl Editor {
    /// `:split` (`down`) and `:vsplit`: a new window below or to the right,
    /// showing the same place. Returns whether there was room.
    pub(crate) fn split_window(&mut self, down: bool) -> bool {
        self.explore = None;
        self.focus = Focus::Editor;
        let id = self.windows.next_id;
        let mut layout = self.windows.layout.clone();
        layout.split(self.windows.focused, id, down);
        let mut rects = Vec::new();
        layout.place(self.windows.area, &mut rects);
        // Before the first frame there is no size to go by.
        let sized = self.windows.area.area() > 0;
        if sized && rects.iter().any(|(_, r)| r.width < MIN_WIDTH || r.height < MIN_HEIGHT) {
            self.error("E36: Not enough room");
            return false;
        }
        self.windows.next_id += 1;
        self.windows.layout = layout;
        // The new window gets the cursor; the old one stays where it is.
        self.leave_window();
        self.windows.previous = self.windows.focused;
        self.windows.focused = id;
        true
    }

    /// The splits as JSON, for a session. `place` writes down one window's
    /// document, cursor and first line.
    pub(crate) fn saved_windows(&self, place: &dyn Fn(Place) -> Option<Value>) -> Value {
        self.saved_layout(&self.windows.layout, place)
    }

    fn saved_layout(&self, layout: &Layout, place: &dyn Fn(Place) -> Option<Value>) -> Value {
        match layout {
            Layout::Window(id) if *id == self.windows.focused => {
                let mut v = place((self.doc.id, self.cursor, self.view.top)).unwrap_or(json!({}));
                v["focused"] = json!(true);
                v
            }
            Layout::Window(id) => {
                let at = self.windows.others.iter().find(|o| o.id == *id).and_then(|o| {
                    let mut docs = std::iter::once(&self.doc).chain(self.parked.iter().map(|p| &p.doc));
                    let doc = docs.find(|d| d.id == o.doc)?;
                    let (cursor, top) = doc.places.get(id).copied().unwrap_or_default();
                    Some((o.doc, cursor, doc.line_of(top.min(doc.text.len_chars()))))
                });
                at.and_then(place).unwrap_or(json!({}))
            }
            Layout::Split { down, parts } => {
                let parts: Vec<Value> = parts
                    .iter()
                    .map(|(share, l)| {
                        let mut v = self.saved_layout(l, place);
                        v["share"] = json!(share);
                        v
                    })
                    .collect();
                json!({ "down": down, "parts": parts })
            }
        }
    }

    /// Back to one window, with nothing worked out for any document.
    pub(crate) fn reset_windows(&mut self) {
        self.windows = Windows {
            area: self.windows.area,
            ..Windows::default()
        };
    }

    /// Puts a session's splits up. Their documents are open already, the one with
    /// the cursor as the current one.
    pub(crate) fn restore_windows(&mut self, saved: Saved) {
        self.reset_windows();
        self.windows.next_id = 0;
        let layout = self.restore_layout(saved);
        self.windows.layout = layout;
        self.windows.previous = self.windows.focused;
    }

    fn restore_layout(&mut self, saved: Saved) -> Layout {
        match saved {
            Saved::Split { down, parts } => {
                let parts = parts.into_iter().map(|(w, s)| (w, self.restore_layout(s))).collect();
                Layout::Split { down, parts }
            }
            Saved::Window { place, focused } => {
                let id = self.windows.next_id;
                self.windows.next_id += 1;
                if focused {
                    self.windows.focused = id;
                    return Layout::Window(id);
                }
                let (doc_id, cursor, top) = place;
                let mut docs = std::iter::once(&mut self.doc).chain(self.parked.iter_mut().map(|p| &mut p.doc));
                if let Some(doc) = docs.find(|d| d.id == doc_id) {
                    let start = doc.line_start(top);
                    doc.places.insert(id, (cursor, start));
                }
                self.windows.others.push(Other {
                    id,
                    doc: doc_id,
                    view: View { top, ..View::default() },
                    want_col: 0,
                });
                Layout::Window(id)
            }
        }
    }

    /// Records the window with the cursor among the others.
    fn leave_window(&mut self) {
        let top = self.doc.line_start(self.view.top.min(self.doc.len_lines() - 1));
        let id = self.windows.focused;
        self.doc.places.insert(id, (self.cursor, top));
        self.windows.others.push(Other {
            id,
            doc: self.doc.id,
            view: self.view,
            want_col: self.want_col,
        });
    }

    /// Moves the cursor to another window.
    pub(crate) fn focus_window(&mut self, id: u32) {
        if id == self.windows.focused || !self.windows.others.iter().any(|o| o.id == id) {
            return;
        }
        self.explore = None;
        self.close_popups();
        if self.gui() {
            self.pause_typing();
            self.select = None;
        }
        self.mode = self.rest_mode();
        self.leave_window();
        self.enter_window(id);
    }

    /// Makes one of the others the window with the cursor. What was there must
    /// have been recorded, or be going away.
    fn enter_window(&mut self, id: u32) {
        let Some(i) = self.windows.others.iter().position(|o| o.id == id) else {
            return;
        };
        let to = self.windows.others.remove(i);
        self.windows.previous = self.windows.focused;
        self.windows.focused = id;
        if to.doc != self.doc.id {
            if let Some(p) = self.parked.iter().position(|p| p.doc.id == to.doc) {
                self.save_global_marks();
                let next = self.parked.remove(p);
                let cursor = self.cursor;
                let old = std::mem::replace(&mut self.doc, next.doc);
                let old_id = old.id;
                self.parked.insert(0, crate::buffers::Parked { doc: old, cursor });
                let was = self.swap_attached();
                if self.windows.shows(old_id) {
                    self.windows.attached.insert(old_id, was);
                }
                self.regs.file_name = self.doc.path.as_ref().map(|p| p.display().to_string());
                self.sync_doc_global_marks();
                self.lsp_attach();
            }
        }
        let (cursor, top) = self.doc.places.remove(&id).unwrap_or((self.cursor, 0));
        self.view = to.view;
        self.view.top = self.doc.line_of(top.min(self.doc.text.len_chars()));
        self.set_cursor(cursor);
        self.want_col = to.want_col;
    }

    /// Takes the options and syntax tree of the document now current, kept from
    /// when a window last showed it or worked out now. Returns those of the
    /// one before.
    fn swap_attached(&mut self) -> Attached {
        let mut new = match self.windows.attached.remove(&self.doc.id) {
            Some(a) => a,
            None => self.attach_doc().0,
        };
        new.opts.keep_editor_wide(&self.config_opts);
        self.set_attached(new)
    }

    fn set_attached(&mut self, new: Attached) -> Attached {
        Attached {
            opts: std::mem::replace(&mut self.opts, new.opts),
            language: std::mem::replace(&mut self.language, new.language),
            syntax: std::mem::replace(&mut self.syntax, new.syntax),
        }
    }

    /// Like [`Editor::swap_attached`], for a document that is current only for
    /// a moment: it gets no syntax tree unless a window already has one for it.
    /// The second value says so, for [`Editor::return_attached`].
    pub(crate) fn borrow_attached(&mut self) -> (Attached, bool) {
        let kept = self.windows.attached.remove(&self.doc.id);
        let was_kept = kept.is_some();
        let mut new = kept.unwrap_or_else(|| self.attach_options().0);
        new.opts.keep_editor_wide(&self.config_opts);
        (self.set_attached(new), was_kept)
    }

    /// Undoes [`Editor::borrow_attached`], while the same document is current.
    pub(crate) fn return_attached(&mut self, old: Attached, was_kept: bool) {
        let theirs = self.set_attached(old);
        if was_kept {
            self.windows.attached.insert(self.doc.id, theirs);
        }
    }

    /// `:close`: closes this window. Its file stays open. Returns whether it closed.
    pub(crate) fn close_window(&mut self) -> bool {
        if self.windows.count() == 1 {
            self.error("E444: Cannot close last window");
            return false;
        }
        // Text without a name is easy to forget about once no window shows it.
        if self.doc.path.is_none() && self.doc.is_modified() && !self.windows.shows(self.doc.id) {
            self.error("E37: No write since last change (give the file a name with :w)");
            return false;
        }
        self.explore = None;
        self.close_popups();
        if self.gui() {
            self.pause_typing();
            self.select = None;
        }
        self.mode = self.rest_mode();
        let id = self.windows.focused;
        let order = self.windows.layout.windows();
        let i = order.iter().position(|w| *w == id).unwrap_or(0);
        let next = if i > 0 { order[i - 1] } else { order[1] };
        self.windows.layout.remove(id);
        self.enter_window(next);
        self.windows.previous = next;
        self.windows_changed();
        true
    }

    /// `:only`: closes the other windows.
    pub(crate) fn only_window(&mut self) {
        let lost = self
            .parked
            .iter()
            .any(|p| p.doc.path.is_none() && p.doc.is_modified() && self.windows.shows(p.doc.id));
        if lost {
            return self.error("E445: Other window contains changes in a file without a name");
        }
        self.windows.others.clear();
        self.windows.layout = Layout::Window(self.windows.focused);
        self.windows_changed();
    }

    /// Closes the other windows that show a document about to go.
    pub(crate) fn close_windows_on(&mut self, doc: u64) {
        let gone: Vec<u32> = self
            .windows
            .others()
            .filter(|(_, d)| *d == doc)
            .map(|(id, _)| id)
            .collect();
        for id in &gone {
            self.windows.layout.remove(*id);
        }
        self.windows.others.retain(|o| o.doc != doc);
        self.windows_changed();
    }

    /// Drops what was kept for windows that are gone.
    fn windows_changed(&mut self) {
        let Windows { others, attached, .. } = &mut self.windows;
        attached.retain(|doc, _| others.iter().any(|o| o.doc == *doc));
        self.parked
            .retain(|p| p.doc.path.is_some() || p.doc.is_modified() || others.iter().any(|o| o.doc == p.doc.id));
        for doc in std::iter::once(&mut self.doc).chain(self.parked.iter_mut().map(|p| &mut p.doc)) {
            let id = doc.id;
            doc.places
                .retain(|w, _| others.iter().any(|o| o.id == *w && o.doc == id));
        }
        if !self.windows.others.iter().any(|o| o.id == self.windows.previous) {
            self.windows.previous = self.windows.focused;
        }
    }

    /// Puts `new` in place of the current document, a fresh copy of the same
    /// file: other windows on it go on showing it, at the same lines.
    pub(crate) fn replace_doc(&mut self, new: Document) {
        let old = std::mem::replace(&mut self.doc, new);
        self.windows.detach(old.id);
        for o in self.windows.others.iter_mut().filter(|o| o.doc == old.id) {
            o.doc = self.doc.id;
            let (cursor, top) = old.places.get(&o.id).copied().unwrap_or((0, 0));
            let last = self.doc.len_lines() - 1;
            let same = |pos: usize| self.doc.line_start(old.line_of(pos).min(last));
            let place = (same(cursor), same(top));
            self.doc.places.insert(o.id, place);
        }
    }

    /// `window.left` and the like. The control panel is past the windows,
    /// and moving off an edge comes back around at the other, so both ways lead
    /// to it whichever side it is on.
    pub(crate) fn window_action(&mut self, name: &str) {
        let (dx, dy) = match name {
            "window.left" => (-1, 0),
            "window.right" => (1, 0),
            "window.up" => (0, -1),
            _ => (0, 1),
        };
        if let Some(pane) = self.active_pane() {
            self.leave_pane(pane, dx, dy);
            return;
        }
        let next = if self.focus != Focus::Editor {
            if dx == 0 {
                return;
            }
            self.focus = Focus::Editor;
            self.windows.edge_window(dx, dy)
        } else {
            let next = self.windows.towards(dx, dy);
            // Past the windows on its side is the agent.
            let side = if self.agent_on_left() { -1 } else { 1 };
            if next.is_none() && dx == side && self.explore.is_none() && self.agent.shown {
                // Into the half nearest to the code.
                self.agent.step(-dx);
                return self.focus_pane(Pane::Agent);
            }
            if next.is_none() && dx != 0 && self.explore.is_none() && self.focus_panel() {
                return;
            }
            // Under the lowest window is the terminal, while it is shown.
            if next.is_none() && dy > 0 && self.shell.shown {
                return self.focus_pane(Pane::Terminal);
            }
            next.or_else(|| self.windows.edge_window(dx, dy))
        };
        if let Some(id) = next {
            self.focus_window(id);
        }
    }

    /// Moves out of a pane, to what is beside it in a direction. Returns whether
    /// anything is.
    pub(crate) fn leave_pane(&mut self, pane: Pane, dx: i32, dy: i32) -> bool {
        if pane == Pane::Agent && self.agent.step(dx) {
            return true;
        }
        let side = if self.agent_on_left() { -1 } else { 1 };
        let to_code = match pane {
            Pane::Agent => dx == -side,
            Pane::Terminal => dy < 0,
        };
        if to_code {
            self.focus = Focus::Editor;
            if let Some(id) = self.windows.edge_window(dx, dy) {
                self.focus_window(id);
            }
            return true;
        }
        if pane == Pane::Agent || dx == 0 {
            return false;
        }
        if dx == side {
            if self.agent.shown {
                self.agent.step(-dx);
                self.focus_pane(Pane::Agent);
            }
            return self.agent.shown;
        }
        self.focus_panel()
    }

    /// Moves a border of this window (see [`Layout::move_border`]), as far as the
    /// windows beside it stay big enough.
    fn resize_window(&mut self, dx: i32, dy: i32) {
        let area = self.windows.area;
        let old = self.windows.placed(area);
        if old.iter().any(|(_, r)| r.width < 8 || r.height < 2) {
            return self.error("E36: Not enough room");
        }
        // Columns are about half as wide as rows are high.
        let step = if dx != 0 { 4 } else { 2 };
        for by in (1..=step).rev() {
            let mut layout = self.windows.layout.clone();
            if !layout.move_border(area, self.windows.focused, dy != 0, by * (dx + dy)) {
                if dx != 0 {
                    // No window beside this one, but the agent may be.
                    self.resize_pane(Pane::Agent, (dx > 0) == self.agent_on_left());
                }
                return;
            }
            if self.windows.resize_to(layout) {
                return;
            }
        }
    }

    /// `window.resize` and the like.
    pub(crate) fn resize_action(&mut self, name: &str) {
        if self.windows.count() == 1 && !self.agent.shown {
            return self.error("Only one window");
        }
        match name {
            "window.resize_left" => self.resize_window(-1, 0),
            "window.resize_right" => self.resize_window(1, 0),
            "window.resize_up" => self.resize_window(0, -1),
            "window.resize_down" => self.resize_window(0, 1),
            "window.equal" => self.windows.layout.equalize(),
            _ => {
                self.resizing = true;
                self.info("Resize: h j k l or arrows, = to even out, Esc when done");
            }
        }
    }

    /// A key in resize mode. Returns whether it was used; one that means nothing
    /// here ends the mode and does what it always does.
    pub(crate) fn resize_key(&mut self, c: char) -> bool {
        match c {
            'h' | keys::LEFT => self.resize_window(-1, 0),
            'l' | keys::RIGHT => self.resize_window(1, 0),
            'k' | keys::UP => self.resize_window(0, -1),
            'j' | keys::DOWN => self.resize_window(0, 1),
            '=' => self.windows.layout.equalize(),
            _ => {
                self.resizing = false;
                self.message = None;
                return matches!(c, keys::ESC | keys::ENTER | 'q');
            }
        }
        true
    }

    /// Runs `f` in another window, made beside this one when there is none, and
    /// comes back. Where a split doesn't fit, `f` runs here.
    pub(crate) fn in_other_window(&mut self, f: impl FnOnce(&mut Editor)) {
        let here = self.windows.focused;
        if self.windows.count() == 1 {
            if !self.split_window(false) {
                self.message = None;
                return f(self);
            }
        } else {
            let last = self.windows.previous;
            let to = self.windows.others.iter().find(|o| o.id == last);
            let to = to.or(self.windows.others.first()).map(|o| o.id);
            self.focus_window(to.unwrap_or(here));
        }
        f(self);
        self.focus_window(here);
    }

    /// Runs `f` with window `id`'s document, cursor and view in place of the
    /// current ones, for drawing it. `f` must not change what is open.
    pub(crate) fn with_window<R>(&mut self, id: u32, f: impl FnOnce(&mut Editor) -> R) -> Option<R> {
        let i = self.windows.others.iter().position(|o| o.id == id)?;
        let (doc, mut view) = (self.windows.others[i].doc, self.windows.others[i].view);
        let parked = if doc == self.doc.id {
            None
        } else {
            Some(self.parked.iter().position(|p| p.doc.id == doc)?)
        };
        let attached = parked.map(|p| {
            std::mem::swap(&mut self.doc, &mut self.parked[p].doc);
            self.swap_attached()
        });
        let (cursor, top) = self.doc.places.get(&id).copied().unwrap_or_default();
        view.top = self.doc.line_of(top.min(self.doc.text.len_chars()));
        std::mem::swap(&mut self.view, &mut view);
        let cursor = std::mem::replace(&mut self.cursor, cursor.min(self.doc.text.len_chars()));
        let want = std::mem::replace(&mut self.want_col, self.windows.others[i].want_col);
        let mode = std::mem::replace(&mut self.mode, Mode::Normal);
        let line = std::mem::replace(&mut self.opts.cursorline, false);
        let found = self.inc_match.take();
        let spans = parked.map(|_| std::mem::take(&mut self.sub_spans));

        let visiting = self.windows.visiting.replace(id);
        let out = f(self);
        self.windows.visiting = visiting;

        if let Some(s) = spans {
            self.sub_spans = s;
        }
        self.inc_match = found;
        self.opts.cursorline = line;
        self.mode = mode;
        self.want_col = want;
        let shown = std::mem::replace(&mut self.cursor, cursor);
        std::mem::swap(&mut self.view, &mut view);
        let top = self.doc.line_start(view.top.min(self.doc.len_lines() - 1));
        self.doc.places.insert(id, (shown, top));
        self.windows.others[i].view = view;
        if let (Some(p), Some(a)) = (parked, attached) {
            let theirs = self.set_attached(a);
            self.windows.attached.insert(doc, theirs);
            std::mem::swap(&mut self.doc, &mut self.parked[p].doc);
        }
        Some(out)
    }
}
