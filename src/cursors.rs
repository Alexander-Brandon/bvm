//! More than one cursor: what is typed at one happens at all of them.
//!
//! The editor's own cursor is one of them, the one the view follows. Each of the
//! others is a [`Caret`]: all that is a cursor's own, such as its selection, what it
//! typed and what it copied. A key runs once for each, with that in place of the
//! editor's, so no command knows of the others. They go from the end of the file to
//! its start, and together are one undo step.
//!
//! Their positions are in the document ([`Document::carets`]), which moves them with
//! edits. Commands about the whole file or editor, such as undo and `:`, run once.

use std::collections::HashMap;
use std::rc::Rc;

use crate::document::{Document, Places, Together};
use crate::editor::{Editor, InsertSession, Mode, Repeat, View};
use crate::explorer::Focus;
use crate::grammar::{self, Act, Cmd, Parsed, Target, VisualKind};
use crate::keys::{self, alt, ctrl};
use crate::ops::Region;
use crate::regex::is_word_char;
use crate::registers::{Clip, RegKind, Register, Registers};
use crate::undo::Change;

/// More than this many would make each key slow.
const MOST: usize = 1000;

/// What is one cursor's own, but for its positions.
#[derive(Debug, Clone)]
struct Caret {
    mode: Mode,
    want_col: usize,
    want_x: Option<(usize, usize)>,
    insert: Option<InsertSession>,
    replaced: Vec<Option<char>>,
    /// The kind of the last Visual selection, and whether it went to the line ends.
    last_visual: Option<(VisualKind, bool)>,
    auto_indent: bool,
    /// The mouse style has something selected here.
    selecting: bool,
    copied_line: Option<String>,
    regs: Registers,
}

/// All of the cursors as they were, for `cursor.undo`.
struct Before {
    doc: u64,
    window: u32,
    /// Its text: after an edit the places would be wrong.
    version: u64,
    /// The main one first.
    all: Vec<(Caret, Places)>,
}

/// How many changes to the cursors can be undone.
const STEPS: usize = 100;

#[derive(Default)]
pub struct Cursors {
    /// The others, their positions being in `doc.carets` in the same order.
    list: Vec<Caret>,
    /// The document and window they are in.
    place: (u64, u32),
    /// A key is running for each of them.
    busy: bool,
    /// Caret mode, with one picked: moving is for that one only, until Esc or another command.
    choosing: bool,
    /// How they were before each change to them, the last one at the end.
    past: Vec<Before>,
    /// The text whose matches are only whole words, as a word was selected for it.
    word: Option<String>,
    /// What all of them copied last, as the system clipboard has it.
    joined: Option<String>,
    /// Where they were before the undo step being made.
    step: Option<Vec<usize>>,
    /// Where they were before and after the steps made with them, by document and undo node.
    /// Undoing goes back to that also after they were dropped and brought back.
    steps: HashMap<(u64, usize), (Vec<usize>, Vec<usize>)>,
}

impl Cursors {
    /// A macro is recorded once, and there for each of them to run.
    pub(crate) fn set_macro(&mut self, name: char, keys: &str) {
        for c in &mut self.list {
            c.regs.set_macro(name, keys.to_string());
        }
    }
}

/// What all share: each starts with it as it was, and the main one's stays.
#[derive(Clone)]
struct Shared {
    view: View,
    pending: String,
    fallback: Option<Cmd>,
    insert_pending: Option<char>,
    dot: Option<Repeat>,
    last_find: Option<(grammar::FindKind, char)>,
    search: Option<(String, bool)>,
    hl_search: bool,
    last_sub: Option<(String, String, String)>,
    last_macro: Option<char>,
    recording: Option<(char, String)>,
    message: Option<crate::editor::Message>,
    failed: bool,
}

fn typing(mode: &Mode) -> bool {
    matches!(mode, Mode::Insert | Mode::Replace)
}

/// The function keys, as `keys` has them.
fn is_function_key(c: char) -> bool {
    (0..12).any(|n| c as u32 == keys::F1 as u32 + n || c as u32 == keys::S_F1 as u32 + n)
}

impl Editor {
    /// There are more cursors than one, in this window.
    pub fn many_cursors(&self) -> bool {
        !self.cursors.list.is_empty() && self.cursors.place == (self.doc.id, self.windows.focused())
    }

    /// How many cursors there are.
    pub fn cursor_count(&self) -> usize {
        if self.many_cursors() {
            self.cursors.list.len() + 1
        } else {
            1
        }
    }

    /// Whether a key or command here should run for each cursor.
    pub(crate) fn fans_out(&self) -> bool {
        self.many_cursors() && !self.cursors.busy
    }

    /// A key is running for each cursor now: nothing that is there once, like the
    /// completion menu, should see it.
    pub(crate) fn fanning(&self) -> bool {
        self.cursors.busy
    }

    /// Back to one cursor.
    pub(crate) fn clear_cursors(&mut self) {
        if self.cursors.list.is_empty() {
            return;
        }
        self.cursors = Cursors {
            past: std::mem::take(&mut self.cursors.past),
            steps: std::mem::take(&mut self.cursors.steps),
            ..Cursors::default()
        };
        self.doc.carets.clear();
        for p in &mut self.parked {
            p.doc.carets.clear();
        }
    }

    /// Forgets them once another file or window is current.
    fn check_cursors(&mut self) {
        if !self.many_cursors() {
            self.clear_cursors();
        }
    }

    // ---- undoing changes to them -----------------------------------------------

    fn all_cursors(&mut self) -> Before {
        let (caret, places) = self.take_caret();
        let mut all = vec![(caret.clone(), places)];
        self.put_caret(caret, places);
        if self.many_cursors() {
            all.extend(self.cursors.list.iter().cloned().zip(self.doc.carets.iter().copied()));
        }
        Before {
            doc: self.doc.id,
            window: self.windows.focused(),
            version: self.doc.version,
            all,
        }
    }

    /// Where they are and what is selected there, in the file's order.
    fn outline(&self, all: &[(Caret, Places)]) -> Vec<(usize, (usize, usize))> {
        let one = |(c, p): &(Caret, Places)| (p.at[0], self.extent(&c.mode, c.selecting, &p.at));
        let mut out: Vec<_> = all.iter().map(one).collect();
        out.sort();
        out
    }

    /// Runs `f`, and if it changes the cursors but not the text, remembers how they
    /// were. With `fewer`, only if some are gone.
    pub(crate) fn cursor_step(&mut self, fewer: bool, f: impl FnOnce(&mut Editor)) {
        if self.cursors.busy {
            return f(self);
        }
        if self.gui_typing() && self.many_cursors() {
            // What was typed at all of them is undone at all of them.
            self.new_step();
        }
        let before = self.all_cursors();
        let was = self.outline(&before.all);
        f(self);
        if (self.doc.id, self.doc.version, self.windows.focused()) != (before.doc, before.version, before.window) {
            return;
        }
        let now = self.all_cursors();
        let changed = match fewer {
            true => now.all.len() < was.len(),
            false => self.outline(&now.all) != was,
        };
        if changed {
            if self.cursors.past.len() == STEPS {
                self.cursors.past.remove(0);
            }
            self.cursors.past.push(before);
        }
    }

    /// Whether `cursor.undo` has something to undo.
    pub(crate) fn can_undo_cursor(&self) -> bool {
        let here = (self.doc.id, self.doc.version, self.windows.focused());
        let last = self.cursors.past.last();
        last.is_some_and(|b| (b.doc, b.version, b.window) == here)
    }

    /// The same, but not for a word that was only selected at a single cursor.
    fn several_to_undo(&self) -> bool {
        let several = self.cursors.past.last().is_some_and(|b| b.all.len() > 1);
        self.can_undo_cursor() && (several || self.many_cursors())
    }

    /// `cursor.undo`: the cursors as they were before one was last added, moved by
    /// itself or taken away.
    fn undo_cursor(&mut self) {
        let past = if self.can_undo_cursor() {
            self.cursors.past.pop()
        } else {
            None
        };
        let Some(before) = past else {
            self.cursors.past.clear();
            return self.info("no cursor change to undo since the last edit");
        };
        let mut all = before.all;
        if !self.gui() {
            for (c, _) in all.iter_mut().filter(|(c, _)| typing(&c.mode)) {
                // Its typing has ended since.
                c.mode = Mode::Normal;
                c.insert = None;
            }
        }
        let (now, _) = self.take_caret();
        let (main, places) = all.remove(0);
        self.put_caret(Caret { regs: now.regs, ..main }, places);
        (self.cursors.list, self.doc.carets) = all.into_iter().unzip();
        self.cursors.place = (self.doc.id, self.windows.focused());
        if self.cursors.list.is_empty() {
            self.cursors.choosing = false;
        }
        if self.choosing() {
            self.choosing_hint();
        }
    }

    // ---- Caret mode -----------------------------------------------------------

    /// Caret mode: one of the cursors is picked, to move it or take it away.
    pub fn choosing(&self) -> bool {
        self.cursors.choosing && self.many_cursors()
    }

    /// Which one of them this is, in the file's order, from 1.
    pub fn cursor_number(&self) -> usize {
        1 + self.doc.carets.iter().filter(|p| p.at[0] < self.cursor).count()
    }

    /// `cursor.next` and `cursor.prev`: goes to another one, round the ends.
    fn choose(&mut self, forward: bool) {
        if !self.many_cursors() {
            return self.info("there is only one cursor");
        }
        if typing(&self.mode) && !self.gui() {
            self.everywhere(|ed| ed.finish_insert());
        }
        let place = |i: &usize| self.doc.carets[*i].at[0];
        let others = 0..self.doc.carets.len();
        let here = self.cursor;
        let to = if forward {
            let after = others.clone().filter(|i| place(i) > here).min_by_key(place);
            after.or(others.min_by_key(place))
        } else {
            let before = others.clone().filter(|i| place(i) < here).max_by_key(place);
            before.or(others.max_by_key(place))
        };
        if let Some(i) = to {
            self.go_to_caret(i, true);
        }
        self.cursors.choosing = true;
        self.choosing_hint();
    }

    fn choosing_hint(&mut self) {
        self.info(if self.gui() {
            "the arrows or a click move this cursor   Ctrl-Z undo   Esc done"
        } else {
            "hjkl or a click move this cursor   . next   , previous   x remove   u undo   Esc done"
        });
    }

    /// Makes one of the others the current one; this one stays only with `keep`.
    fn go_to_caret(&mut self, i: usize, keep: bool) {
        let shared = self.shared();
        let (caret, places) = self.take_caret();
        let (to, at) = (self.cursors.list.remove(i), self.doc.carets.remove(i));
        if keep {
            self.cursors.list.push(caret);
            self.doc.carets.push(places);
        }
        self.put_caret(to, at);
        self.set_shared(shared);
        if self.cursors.list.is_empty() {
            self.clear_cursors();
        }
    }

    /// `cursor.remove`: this one goes, and the next one is current.
    fn remove_cursor(&mut self) {
        if !self.many_cursors() {
            return self.info("there is only one cursor");
        }
        let here = self.cursor;
        let places = self.doc.carets.iter().map(|p| p.at[0]).enumerate();
        // The next in the file, or after the last one the one before.
        let to = places.min_by_key(|(_, at)| if *at > here { (0, at - here) } else { (1, here - at) });
        if let Some((i, _)) = to {
            self.go_to_caret(i, false);
        }
    }

    fn done_choosing(&mut self) {
        self.cursors.choosing = false;
        self.message = None;
        self.merge_cursors();
    }

    /// A key while one is picked. Returns whether that was all; if not, it is for all
    /// of the cursors again.
    fn choosing_key(&mut self, c: char) -> bool {
        if matches!(c, keys::ESC | keys::ENTER) && self.pending.is_empty() {
            self.done_choosing();
            return true;
        }
        if self.gui_typing() {
            if c == ctrl('z') {
                self.undo_cursor();
                return true;
            }
            let mut moved = false;
            self.cursor_step(false, |ed| moved = ed.gui_move(c));
            if moved {
                self.choosing_hint();
                return true;
            }
            self.done_choosing();
            return false;
        }
        if typing(&self.mode) {
            self.done_choosing();
            return false;
        }
        if self.pending.is_empty() {
            match c {
                '.' | ',' => {
                    self.choose(c == '.');
                    return true;
                }
                'x' => {
                    self.cursor_step(false, |ed| ed.remove_cursor());
                    return true;
                }
                'u' => {
                    self.undo_cursor();
                    return true;
                }
                _ => {}
            }
        }
        let visual = matches!(self.mode, Mode::Visual(_));
        let typed = format!("{}{c}", self.pending);
        if let Parsed::Done(cmd) = grammar::parse_with(&typed, visual, &self.plugins.claims, false) {
            let moves = matches!(
                cmd.act,
                Act::Move(_)
                    | Act::HalfPage { .. }
                    | Act::Page { .. }
                    | Act::Scroll(..)
                    | Act::ScrollLines { .. }
                    | Act::VisualObject(_)
                    | Act::VisualSwap { .. }
            );
            if !moves {
                self.done_choosing();
                return false;
            }
        }
        self.cursor_step(false, |ed| ed.command_key(c));
        if self.message.is_none() && self.pending.is_empty() {
            self.choosing_hint();
        }
        true
    }

    // ---- one cursor's state ----------------------------------------------------

    /// Takes the current cursor's own state out of the editor.
    fn take_caret(&mut self) -> (Caret, Places) {
        let selected = self.selection().map(|(s, e)| if s == self.cursor { e } else { s });
        let line = self.auto_indent_line.take();
        let start = |doc: &Document, line: usize| doc.line_start(line.min(doc.len_lines() - 1));
        let last = self.last_visual;
        let here = self.cursor;
        let places = [
            here,
            selected.unwrap_or(self.anchor),
            self.insert.as_ref().map_or(here, |s| s.start),
            last.map_or(here, |l| l.1),
            last.map_or(here, |l| l.2),
            line.map_or(here, |l| start(&self.doc, l)),
        ];
        let caret = Caret {
            mode: self.mode.clone(),
            want_col: self.want_col,
            want_x: self.want_x,
            insert: self.insert.take(),
            replaced: std::mem::take(&mut self.replaced),
            last_visual: last.map(|l| (l.0, l.3)),
            auto_indent: line.is_some(),
            selecting: selected.is_some(),
            copied_line: self.copied_line.take(),
            regs: std::mem::take(&mut self.regs),
        };
        self.select = None;
        (
            caret,
            Places {
                at: places,
                after: true,
            },
        )
    }

    fn put_caret(&mut self, caret: Caret, places: Places) {
        let end = self.doc.text.len_chars();
        let [cursor, anchor, start, from, to, line] = places.at.map(|p| p.min(end));
        self.mode = caret.mode;
        self.cursor = cursor;
        self.want_col = caret.want_col;
        self.want_x = caret.want_x;
        self.anchor = anchor;
        self.insert = caret.insert.map(|s| InsertSession { start, ..s });
        self.replaced = caret.replaced;
        self.last_visual = caret.last_visual.map(|(kind, to_end)| (kind, from, to, to_end));
        self.auto_indent_line = caret.auto_indent.then(|| self.doc.line_of(line));
        self.copied_line = caret.copied_line;
        self.regs = caret.regs;
        self.select = None;
        if caret.selecting {
            self.select_from_anchor(anchor);
        }
        if self.mode == Mode::Normal {
            // An edit at another may have left it past the end of its line.
            let line = self.line();
            let last = self.doc.line_start(line) + self.max_col(line);
            self.cursor = self.cursor.min(last);
        }
    }

    /// Makes the current cursor one of the others, and goes on with a copy of it.
    fn leave_caret(&mut self) {
        let (caret, places) = self.take_caret();
        self.cursors.list.push(caret.clone());
        self.doc.carets.push(places);
        self.put_caret(caret, places);
        self.cursors.place = (self.doc.id, self.windows.focused());
    }

    fn shared(&self) -> Shared {
        Shared {
            view: self.view,
            pending: self.pending.clone(),
            fallback: self.grammar_fallback.clone(),
            insert_pending: self.insert_pending,
            dot: self.dot.clone(),
            last_find: self.last_find,
            search: self.search.clone(),
            hl_search: self.hl_search,
            last_sub: self.last_sub.clone(),
            last_macro: self.last_macro,
            recording: self.recording.clone(),
            message: self.message.clone(),
            failed: self.failed,
        }
    }

    fn set_shared(&mut self, s: Shared) {
        self.view = s.view;
        self.pending = s.pending;
        self.grammar_fallback = s.fallback;
        self.insert_pending = s.insert_pending;
        self.dot = s.dot;
        self.last_find = s.last_find;
        self.search = s.search;
        self.hl_search = s.hl_search;
        self.last_sub = s.last_sub;
        self.last_macro = s.last_macro;
        self.recording = s.recording;
        self.message = s.message;
        self.failed = s.failed;
    }

    /// Where all of them are, this one first.
    fn cursor_places(&self) -> Vec<usize> {
        let others = self.doc.carets.iter().map(|p| p.at[0]);
        std::iter::once(self.cursor).chain(others).collect()
    }

    // ---- running something for each --------------------------------------------

    /// Runs `f` for each cursor, or just once when there is only one.
    pub(crate) fn everywhere(&mut self, f: impl Fn(&mut Editor)) {
        if self.fans_out() {
            self.fan_out(false, f);
        } else {
            f(self);
        }
    }

    /// Runs `f` for each cursor, from the last in the file to the first, or with
    /// `down` the other way. Whatever it changes is one undo step.
    fn fan_out(&mut self, down: bool, f: impl Fn(&mut Editor)) {
        let doc = self.doc.id;
        let node = self.doc.undo.current;
        let was_typing = typing(&self.mode);
        let before = self.cursor_places();
        if !self.doc.has_pending() {
            self.cursors.step = Some(before.clone());
        }
        self.cursors.busy = true;
        self.doc.together = Some(Together::new(self.doc.pending_len(), self.cursor));

        // This one goes in the list with the others meanwhile.
        let (caret, places) = self.take_caret();
        self.cursors.list.push(caret);
        self.doc.carets.push(places);
        let main = self.cursors.list.len() - 1;
        let mut order: Vec<usize> = (0..=main).collect();
        order.sort_by_key(|i| self.doc.carets[*i].at[0]);
        if !down {
            order.reverse();
        }
        // Text put in right where another is goes before those further down.
        for p in &mut self.doc.carets {
            p.after = down;
        }
        let clip = Rc::new(Clip::new(self.cursors.joined.clone()));
        let shared = self.shared();
        let jumps = std::mem::take(&mut self.jumps);
        let jump_idx = self.jump_idx;
        let mut result = None;
        for i in order {
            let mut caret = self.cursors.list[i].clone();
            caret.regs.many = Some(clip.clone());
            let places = self.doc.carets[i];
            self.put_caret(caret, places);
            self.set_shared(shared.clone());
            if i == main {
                self.jumps = jumps.clone();
                self.jump_idx = jump_idx;
            }
            let changes = self.doc.pending_len();
            if let Some(t) = &mut self.doc.together {
                t.next(changes);
            }
            f(self);
            if self.doc.id != doc || self.quit {
                return self.stop_fan_out(doc);
            }
            if i == main {
                let ended = self.doc.together.as_ref().is_some_and(|t| t.ended);
                let jumps = (std::mem::take(&mut self.jumps), self.jump_idx);
                result = Some((self.shared(), jumps, ended));
            }
            self.jumps.clear();
            self.jump_idx = 0;
            let (caret, places) = self.take_caret();
            self.cursors.list[i] = caret;
            self.doc.carets[i] = Places { after: !down, ..places };
        }
        for p in &mut self.doc.carets {
            p.after = true;
        }
        let mut ended = false;
        if let Some((shared, (jumps, at), e)) = result {
            self.set_shared(shared);
            (self.jumps, self.jump_idx) = (jumps, at);
            ended = e;
        }
        self.share_copies();
        let (list, carets) = (&mut self.cursors.list, &mut self.doc.carets);
        let (caret, places) = (list.remove(main), carets.remove(main));
        self.put_caret(caret, places);
        self.doc.together = None;
        self.cursors.busy = false;
        self.same_mode(was_typing);
        if ended || !typing(&self.mode) {
            self.doc.commit();
            if typing(&self.mode) {
                self.doc.begin(self.cursor);
            }
        }
        self.note_step(node, before);
        self.merge_cursors();
    }

    /// Something went to another file, so there is nothing to go on with.
    fn stop_fan_out(&mut self, doc: u64) {
        self.regs.many = None;
        let docs = std::iter::once(&mut self.doc).chain(self.parked.iter_mut().map(|p| &mut p.doc));
        for d in docs.filter(|d| d.id == doc) {
            d.together = None;
            d.commit();
        }
        self.clear_cursors();
        self.cursors = Cursors::default();
    }

    /// What they copied goes to the system clipboard as one, in the file's order.
    fn share_copies(&mut self) {
        let mut order: Vec<usize> = (0..self.cursors.list.len()).collect();
        order.sort_by_key(|i| self.doc.carets[*i].at[0]);
        let list = &mut self.cursors.list;
        let mut copies: Vec<Register> = Vec::new();
        for i in order {
            let regs = &mut list[i].regs;
            regs.many = None;
            if std::mem::take(&mut regs.copied) {
                copies.extend(regs.own_copy());
            }
        }
        if copies.is_empty() {
            return;
        }
        let lines = copies.iter().all(|r| r.kind == RegKind::Line);
        let text: Vec<&str> = copies.iter().map(|r| r.text.as_str()).collect();
        let all = Register::new(text.join("\n"), if lines { RegKind::Line } else { RegKind::Char });
        self.cursors.joined = Some(all.text.clone());
        if let Some(c) = list.last_mut() {
            c.regs.copy_out(&all);
        }
    }

    /// Ends the undo step being made, noting where the cursors are.
    pub(crate) fn end_step(&mut self) {
        if !self.fans_out() {
            return self.doc.commit();
        }
        let before = self.cursor_places();
        let node = self.doc.undo.current;
        self.doc.commit();
        self.note_step(node, before);
    }

    /// Remembers where they were for undo and redo, when a step has ended.
    fn note_step(&mut self, node: usize, before: Vec<usize>) {
        let now = self.doc.undo.current;
        if now == node {
            return;
        }
        let start = self.cursors.step.take().unwrap_or_else(|| before.clone());
        let after = if self.doc.has_pending() {
            // It ended before this key's own changes.
            self.cursors.step = Some(before.clone());
            before
        } else {
            self.cursor_places()
        };
        self.cursors.steps.insert((self.doc.id, now), (start, after));
    }

    /// All are in the main one's mode. Where a command that starts typing couldn't run,
    /// there is nothing to type at, and that cursor goes.
    fn same_mode(&mut self, was_typing: bool) {
        if self.gui() || matches!(self.mode, Mode::CmdLine { .. }) {
            return;
        }
        if !was_typing && !typing(&self.mode) {
            if let Some(i) = self.cursors.list.iter().position(|c| typing(&c.mode)) {
                // It couldn't here, but could there.
                let shared = self.shared();
                self.take_caret();
                let (caret, places) = (self.cursors.list.remove(i), self.doc.carets.remove(i));
                self.put_caret(caret, places);
                self.set_shared(shared);
            }
        }
        let main = self.mode.clone();
        let list = std::mem::take(&mut self.cursors.list);
        let carets = std::mem::take(&mut self.doc.carets);
        for (mut c, mut p) in list.into_iter().zip(carets) {
            if typing(&main) && !typing(&c.mode) {
                continue;
            }
            if c.mode != main {
                if !matches!(c.mode, Mode::Visual(_)) {
                    p.at[1] = p.at[0];
                }
                c.insert = c.insert.filter(|_| typing(&main));
                c.mode = main.clone();
            }
            self.cursors.list.push(c);
            self.doc.carets.push(p);
        }
    }

    /// The first and last char of a cursor's selection, or its place twice.
    fn extent(&self, mode: &Mode, selecting: bool, at: &[usize; 6]) -> (usize, usize) {
        let (a, b) = (at[0].min(at[1]), at[0].max(at[1]));
        match mode {
            Mode::Visual(VisualKind::Line) => {
                let (a, b) = (self.doc.line_of(a), self.doc.line_of(b));
                (self.doc.line_start(a), self.line_end(b))
            }
            Mode::Visual(VisualKind::Char) => (a, b),
            _ if selecting => (a, b.saturating_sub(1).max(a)),
            _ => (at[0], at[0]),
        }
    }

    /// Cursors that met become one, and so do those whose selections overlap.
    fn merge_cursors(&mut self) {
        if self.cursors.list.is_empty() {
            return;
        }
        let selecting = self.selection().is_some();
        let anchor = self.select_anchor().unwrap_or(self.anchor);
        let main = [self.cursor, anchor, 0, 0, 0, 0];
        let mut kept = vec![(self.extent(&self.mode, selecting, &main), self.cursor)];
        let keep: Vec<bool> = self
            .cursors
            .list
            .iter()
            .zip(&self.doc.carets)
            .map(|(c, p)| {
                let e = self.extent(&c.mode, c.selecting, &p.at);
                let free = kept.iter().all(|(k, at)| (e.1 < k.0 || e.0 > k.1) && *at != p.at[0]);
                if free {
                    kept.push((e, p.at[0]));
                }
                free
            })
            .collect();
        self.keep_cursors(&keep);
    }

    fn keep_cursors(&mut self, keep: &[bool]) {
        let mut k = keep.iter();
        self.cursors.list.retain(|_| k.next() == Some(&true));
        let mut k = keep.iter();
        self.doc.carets.retain(|_| k.next() == Some(&true));
        if self.cursors.list.is_empty() {
            self.clear_cursors();
        }
    }

    /// One cursor for each line, for a command that takes whole lines: two on a line
    /// would run it twice there.
    fn one_a_line(&mut self) {
        let mut lines = vec![self.line()];
        let keep: Vec<bool> = self
            .doc
            .carets
            .iter()
            .map(|p| {
                let line = self.doc.line_of(p.at[0].min(self.doc.text.len_chars()));
                let new = !lines.contains(&line);
                lines.push(line);
                new
            })
            .collect();
        self.keep_cursors(&keep);
    }

    // ---- keys ------------------------------------------------------------------

    /// A key for the text while there are more cursors. Returns whether it was
    /// handled; if not, it runs as always, for the main one.
    pub(crate) fn cursors_key(&mut self, c: char) -> bool {
        if self.cursors.busy {
            return false;
        }
        self.check_cursors();
        // The mouse style has one undo, for whichever came last.
        if c == ctrl('z') && self.gui_typing() && self.several_to_undo() {
            self.undo_cursor();
            return true;
        }
        if !self.many_cursors() {
            return false;
        }
        if let Mode::CmdLine { kind, text } = self.mode.clone() {
            return self.cursors_cmdline_key(c, kind, &text);
        }
        if self.cursors.choosing && self.choosing_key(c) {
            return true;
        }
        if !self.many_cursors() {
            return false;
        }
        if self.gui_typing() {
            return self.cursors_gui_key(c);
        }
        if typing(&self.mode) {
            let live = self.replaying == 0 && !self.repeating && self.insert_pending.is_none();
            let live = live && self.mode == Mode::Insert;
            if live && self.completed(|ed| ed.completion_key(c)) {
                return true;
            }
            self.fan_out(false, |ed| ed.insert_key(c));
            if live && self.many_cursors() {
                self.after_insert_key(c);
            }
            return true;
        }
        let visual = matches!(self.mode, Mode::Visual(_));
        let typed = format!("{}{c}", self.pending);
        match grammar::parse_with(&typed, visual, &self.plugins.claims, false) {
            Parsed::Done(cmd) => match cmd.act {
                Act::Escape if !visual => {
                    self.cursor_step(false, |ed| ed.clear_cursors());
                    return false;
                }
                Act::Undo | Act::Redo => {
                    self.undo_cursors(cmd.act == Act::Undo, |ed| ed.command_key(c));
                    return true;
                }
                Act::JumpOlder
                | Act::JumpNewer
                | Act::WriteQuit
                | Act::QuitDiscard
                | Act::Record(_)
                | Act::Execute(':')
                | Act::SetMark(_)
                | Act::CommandLine
                | Act::SearchPrompt(_)
                | Act::OperateSearch(..)
                | Act::Scroll(..)
                | Act::ScrollLines { .. } => return false,
                // Those that meet become one.
                Act::Move(_) => {
                    self.cursor_step(true, |ed| ed.fan_out(false, |ed| ed.command_key(c)));
                    return true;
                }
                Act::Operate(_, Target::Lines)
                | Act::Wrap(Target::Lines, _)
                | Act::SubstituteLine
                | Act::Join { .. } => self.one_a_line(),
                _ => {}
            },
            // The end of a macro that is recorded.
            Parsed::Incomplete | Parsed::Invalid => {}
        }
        if !self.many_cursors() {
            return false;
        }
        self.fan_out(false, |ed| ed.command_key(c));
        true
    }

    /// Enter on a search goes to each one's next match; all else is there once.
    fn cursors_cmdline_key(&mut self, c: char, kind: char, text: &str) -> bool {
        let enter = matches!(c, keys::ENTER | '\n') && self.insert_pending.is_none();
        if !enter || kind == ':' {
            self.cmdline_key(c);
            self.check_cursors();
            if !matches!(self.mode, Mode::CmdLine { .. }) && self.many_cursors() {
                self.same_mode(false);
                self.merge_cursors();
            }
            return true;
        }
        let ctx = self.cmd_ctx.clone();
        let line = Mode::CmdLine {
            kind,
            text: text.to_string(),
        };
        self.mode = Mode::Normal;
        self.fan_out(false, |ed| {
            ed.mode = line.clone();
            ed.cmd_ctx = ctx.clone();
            ed.cmd_ctx.saved_cursor = ed.cursor;
            ed.cmdline_key(c);
        });
        true
    }

    /// The same for the mouse style.
    fn cursors_gui_key(&mut self, c: char) -> bool {
        self.settle_style();
        if self.completed(|ed| ed.gui_completion_key(c)) || c == '\0' && self.completed(|ed| ed.completion_key(c)) {
            return true;
        }
        if c == keys::ESC {
            self.cursor_step(false, |ed| ed.clear_cursors());
            return false;
        }
        let undo = c == ctrl('z');
        if undo || c == ctrl('y') {
            self.undo_cursors(undo, |ed| ed.gui_key(c));
            return true;
        }
        let once = "septbqwkfgoa".chars().any(|k| c == ctrl(k))
            || matches!(c, keys::C_PAGE_UP | keys::C_PAGE_DOWN)
            || is_function_key(c);
        if once {
            return false;
        }
        let up = Some(c) == alt(keys::UP);
        let down = Some(c) == alt(keys::DOWN);
        let selected = self.selection().is_some();
        if up || down || c == '\x1f' || c == keys::S_TAB || c == keys::TAB && selected {
            self.one_a_line();
        }
        if !self.many_cursors() {
            return false;
        }
        let version = self.doc.version;
        self.fan_out(up, |ed| ed.gui_key(c));
        if self.doc.version != version && self.many_cursors() {
            self.after_insert_key(c);
        }
        true
    }

    /// Runs `f`, a key for the completion menu, and types what it put in at the others
    /// too. Returns what `f` did: whether the key was one.
    fn completed(&mut self, f: impl FnOnce(&mut Editor) -> bool) -> bool {
        let (from, cursor) = (self.doc.pending_len(), self.cursor);
        if !f(self) {
            return false;
        }
        // Not what goes elsewhere, like an import at the top.
        let mut gone = String::new();
        let mut put = None;
        for change in self.doc.pending_from(from) {
            match change {
                Change::Delete { pos, text } if put.is_none() && *pos <= cursor => gone = text.clone(),
                Change::Insert { text, .. } if put.is_none() => put = Some(text.clone()),
                _ => {}
            }
        }
        let Some(put) = put else { return true };
        let size = gone.chars().count();
        // This one moves along with what goes in at the others.
        let (caret, places) = self.take_caret();
        let mut order: Vec<usize> = (0..self.doc.carets.len()).collect();
        order.sort_by_key(|i| std::cmp::Reverse(self.doc.carets[*i].at[0]));
        self.doc.carets.push(places);
        for i in order {
            let at = self.doc.carets[i].at[0];
            let mut start = at.saturating_sub(size);
            if self.doc.text.slice(start..at) != gone.as_str() {
                // Another word was being typed there.
                start = at;
                while start > 0 && is_word_char(self.doc.text.char(start - 1)) {
                    start -= 1;
                }
            }
            self.doc.remove(start, at);
            self.doc.insert(start, &put);
            self.doc.carets[i].at[0] = start + put.chars().count();
        }
        if let Some(places) = self.doc.carets.pop() {
            self.put_caret(caret, places);
        }
        true
    }

    /// Undo and redo, which are the document's, put them all back where they were.
    fn undo_cursors(&mut self, undo: bool, f: impl FnOnce(&mut Editor)) {
        self.end_step();
        let from = self.doc.undo.current;
        f(self);
        let now = self.doc.undo.current;
        if now == from {
            return;
        }
        let place = if undo {
            // The first of the steps that were undone.
            let parent = |n: usize| self.doc.undo.nodes[n].parent;
            let first = std::iter::successors(Some(from), |n| parent(*n)).find(|n| parent(*n) == Some(now));
            first
                .and_then(|n| self.cursors.steps.get(&(self.doc.id, n)))
                .map(|s| s.0.clone())
        } else {
            self.cursors.steps.get(&(self.doc.id, now)).map(|s| s.1.clone())
        };
        if let Some(places) = place {
            self.place_cursors(&places);
        }
        self.merge_cursors();
    }

    /// Puts the cursors at `places`, the main one first, with as many as those are.
    fn place_cursors(&mut self, places: &[usize]) {
        let Some((first, rest)) = places.split_first() else {
            return;
        };
        let Some(last) = self.cursors.list.last().cloned() else {
            return;
        };
        let end = self.doc.text.len_chars();
        self.set_cursor((*first).min(end));
        self.cursors.list.resize(rest.len(), last);
        self.doc.carets = rest.iter().map(|p| Places::all((*p).min(end))).collect();
        for c in &mut self.cursors.list {
            c.selecting = false;
        }
    }

    // ---- adding ----------------------------------------------------------------

    /// `cursor.next_match` and the rest.
    pub(crate) fn cursor_action(&mut self, name: &str) {
        let busy = self.focus != Focus::Editor
            || self.listing_active()
            || self.search_active()
            || self.ide.menu.is_some()
            || self.confirm.is_some()
            || matches!(self.mode, Mode::CmdLine { .. });
        if busy || self.cursors.busy {
            return;
        }
        self.check_cursors();
        self.settle_style();
        self.ide.completion = None;
        self.message = None;
        if name == "cursor.undo" {
            return self.undo_cursor();
        }
        self.cursor_step(false, |ed| ed.change_cursors(name));
    }

    fn change_cursors(&mut self, name: &str) {
        match name {
            "cursor.next_match" => self.add_match(),
            "cursor.all_matches" => self.add_all_matches(),
            "cursor.lines" => self.add_on_lines(),
            "cursor.up" => self.add_beside(false),
            "cursor.down" => self.add_beside(true),
            "cursor.next" => self.choose(true),
            "cursor.prev" => self.choose(false),
            "cursor.remove" => self.remove_cursor(),
            "cursor.done" => self.done_choosing(),
            _ => self.clear_cursors(),
        }
        if self.cursors.list.len() >= MOST {
            self.info(format!("{} cursors is the most there can be", MOST + 1));
        }
    }

    /// What is selected on this cursor, first char and one past the last.
    fn picked(&self) -> Option<(usize, usize)> {
        match self.mode {
            Mode::Visual(VisualKind::Char) => match self.visual_region(VisualKind::Char) {
                Region::Chars(s, e) if s < e => Some((s, e)),
                _ => None,
            },
            _ => self.selection(),
        }
    }

    fn pick(&mut self, start: usize, end: usize) {
        if self.gui() {
            return self.select_range(start, end);
        }
        self.mode = Mode::Visual(VisualKind::Char);
        self.anchor = start;
        self.set_cursor(end.saturating_sub(1).max(start));
    }

    /// Selects the word at each cursor. Returns whether there was one here.
    fn pick_word(&mut self) -> bool {
        if typing(&self.mode) && !self.gui() {
            self.everywhere(|ed| ed.finish_insert());
        }
        let word = |ed: &mut Editor| {
            let at = |p: usize| ed.doc.char_at(p).is_some_and(is_word_char);
            let mut start = ed.cursor;
            let after = ed.gui() && start > 0 && at(start - 1);
            if !at(start) && !after {
                return;
            }
            while start > 0 && at(start - 1) {
                start -= 1;
            }
            let mut end = start;
            while at(end) {
                end += 1;
            }
            ed.pick(start, end);
        };
        self.everywhere(word);
        let Some((s, e)) = self.picked() else {
            self.info("no word here");
            return false;
        };
        self.cursors.word = Some(self.doc.text.slice(s..e).to_string());
        true
    }

    /// Every place with the text that is selected here, but for those that are.
    fn other_matches(&self) -> Vec<(usize, usize)> {
        let Some((s, e)) = self.picked() else { return Vec::new() };
        let text = self.doc.text.slice(s..e).to_string();
        let whole = self.cursors.word.as_ref() == Some(&text);
        let edge = |p: Option<usize>| !p.and_then(|p| self.doc.char_at(p)).is_some_and(is_word_char);
        let taken: Vec<(usize, usize)> = std::iter::once((s, e - 1))
            .chain(
                self.cursors
                    .list
                    .iter()
                    .zip(&self.doc.carets)
                    .map(|(c, p)| self.extent(&c.mode, c.selecting, &p.at)),
            )
            .collect();
        let all = self.doc.text.to_string();
        all.match_indices(&text)
            .map(|(i, _)| self.doc.text.byte_to_char(i))
            .map(|from| (from, from + (e - s)))
            .filter(|(from, to)| !whole || edge(from.checked_sub(1)) && edge(Some(*to)))
            .filter(|(from, to)| taken.iter().all(|(a, b)| to <= a || from > b))
            .collect()
    }

    fn can_match(&mut self) -> bool {
        if matches!(self.mode, Mode::Visual(VisualKind::Line | VisualKind::Block)) {
            self.info("select part of a line to find it elsewhere");
            return false;
        }
        true
    }

    /// First selects the word here, then each time its next match too.
    fn add_match(&mut self) {
        if !self.can_match() {
            return;
        }
        let Some((_, end)) = self.picked() else {
            self.pick_word();
            return;
        };
        let matches = self.other_matches();
        let Some(next) = matches.iter().find(|m| m.0 >= end).or(matches.first()) else {
            return self.info("no more matches");
        };
        if self.cursors.list.len() < MOST {
            self.leave_caret();
            self.pick(next.0, next.1);
        }
    }

    fn add_all_matches(&mut self) {
        if !self.can_match() || self.picked().is_none() && !self.pick_word() {
            return;
        }
        let Some((s, e)) = self.picked() else { return };
        let back = self.cursor < s.max(self.anchor);
        let room = MOST - self.cursors.list.len();
        let view = self.view;
        for (from, to) in self.other_matches().into_iter().take(room) {
            self.pick(from, to);
            self.leave_caret();
        }
        // This one stays where it was, and so does the view.
        self.pick(s, e);
        if back && !self.gui() {
            std::mem::swap(&mut self.anchor, &mut self.cursor);
        }
        self.view = view;
        if !self.many_cursors() {
            self.info("no more matches");
        }
    }

    /// One on each line of the selection: in the cursor's column, or in the mouse style
    /// at the end of the line.
    fn add_on_lines(&mut self) {
        let col = self.want_col.min(self.cursor_display_col().max(self.want_col));
        let (first, last, col) = match self.mode {
            Mode::Visual(kind) => {
                let region = self.visual_region(kind);
                self.clear_cursors();
                self.exit_visual(kind);
                match region {
                    Region::Lines(a, b) => (a, b, col),
                    Region::Block { first, last, left, .. } => (first, last, left),
                    Region::Chars(s, e) => (self.doc.line_of(s), self.doc.line_of(e.saturating_sub(1).max(s)), col),
                }
            }
            _ if self.selection().is_some() => {
                let (a, b) = self.selected_lines();
                self.clear_cursors();
                (a, b, usize::MAX)
            }
            _ => return self.info("select some lines first"),
        };
        let last = last.min(first + MOST);
        self.select = None;
        for line in first..=last {
            self.want_col = col;
            self.goto_line(line);
            if line < last {
                self.leave_caret();
            }
        }
    }

    /// One more on the line above the first, or below the last.
    fn add_beside(&mut self, down: bool) {
        if matches!(self.mode, Mode::Visual(_)) {
            return self.info("press Esc first, or use cursor.lines for a cursor on each selected line");
        }
        let places = self.cursor_places();
        let edge = if down { places.iter().max() } else { places.iter().min() };
        let line = self.doc.line_of(edge.copied().unwrap_or(self.cursor));
        let to = if down { line + 1 } else { line.wrapping_sub(1) };
        if to > self.last_line() || self.cursors.list.len() >= MOST {
            return;
        }
        self.leave_caret();
        self.select = None;
        self.goto_line(to);
        self.at_new_place();
    }

    /// The copy of a cursor that went elsewhere hasn't typed anything there.
    fn at_new_place(&mut self) {
        self.replaced.clear();
        self.auto_indent_line = None;
        let start = self.cursor;
        if let Some(s) = &mut self.insert {
            s.start = start;
        }
    }

    /// Ctrl-Alt-click: one more at `pos`, or the one there goes.
    pub(crate) fn click_cursor(&mut self, pos: usize) {
        self.check_cursors();
        if let Mode::Visual(kind) = self.mode {
            self.everywhere(|ed| ed.exit_visual(kind));
        }
        if let Some(i) = self.doc.carets.iter().position(|p| p.at[0] == pos) {
            let keep: Vec<bool> = (0..self.doc.carets.len()).map(|n| n != i).collect();
            return self.keep_cursors(&keep);
        }
        if pos == self.cursor || self.cursors.list.len() >= MOST {
            return;
        }
        self.leave_caret();
        self.select = None;
        self.set_cursor(pos);
        self.at_new_place();
        self.merge_cursors();
    }

    /// The text to paste here for `text`: its own part, when that is what all of the
    /// cursors copied.
    pub(crate) fn own_part(&self, text: &str) -> String {
        let all = self.cursors.joined.as_deref().map(|t| t.trim_end_matches('\n'));
        let own = self
            .regs
            .own_copy()
            .filter(|_| all == Some(text.trim_end_matches('\n')));
        match own {
            Some(r) if r.kind == RegKind::Line => r.text + "\n",
            Some(r) => r.text,
            None => text.to_string(),
        }
    }

    // ---- drawing ---------------------------------------------------------------

    /// The other cursors to draw in this window, and what is selected there.
    pub(crate) fn carets_shown(&self) -> (Vec<usize>, Vec<Region>) {
        if !self.many_cursors() || self.windows.current() != self.windows.focused() {
            return (Vec::new(), Vec::new());
        }
        let mut regions = Vec::new();
        for (c, p) in self.cursors.list.iter().zip(&self.doc.carets) {
            let [cursor, anchor, ..] = p.at;
            match c.mode {
                Mode::Visual(kind) => regions.push(self.region_between(kind, anchor, cursor, c.want_col)),
                _ if c.selecting => regions.push(Region::Chars(anchor.min(cursor), anchor.max(cursor))),
                _ => {}
            }
        }
        (self.doc.carets.iter().map(|p| p.at[0]).collect(), regions)
    }
}
