//! The mouse editing style (`editorstyle=mouse`): typing always inserts, Shift
//! with a movement selects, and the usual GUI keys apply. There is no Normal
//! mode.
//!
//! mmte rests in Insert mode here, with a plain selection of its own beside it.
//! Commands shared with the keyboard style may leave another mode behind;
//! [`Editor::settle_style`] puts that right after every event.

use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::editor::{Editor, InsertKind, InsertSession, Mode};
use crate::explorer::Focus;
use crate::grammar::VisualKind;
use crate::ide::{Menu, MenuAction};
use crate::keymap::Action;
use crate::keys::{self, alt, ctrl};
use crate::ops::Region;
use crate::regex::is_word_char;
use crate::registers::{RegKind, Register};

/// One end of the selection, the cursor being the other. Gone once the text
/// changes in a way the style's own keys don't know of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Select {
    doc: u64,
    version: u64,
    anchor: usize,
}

const fn f(n: u32) -> char {
    match char::from_u32(keys::F1 as u32 + n - 1) {
        Some(c) => c,
        None => keys::F1,
    }
}

const fn shift_f(n: u32) -> char {
    match char::from_u32(keys::S_F1 as u32 + n - 1) {
        Some(c) => c,
        None => keys::S_F1,
    }
}

const UNDO: char = ctrl('z');
const REDO: char = ctrl('y');
/// What terminals send for Ctrl-/.
const COMMENT: char = '\x1f';

/// Words for moving and deleting: runs of word chars, blanks, or the rest.
fn class(c: char) -> u8 {
    match c {
        c if c.is_whitespace() => 0,
        c if is_word_char(c) => 1,
        _ => 2,
    }
}

impl Editor {
    /// The mouse editing style is on.
    pub fn gui(&self) -> bool {
        self.opts.editorstyle == "mouse"
    }

    /// The mode a command leaves behind.
    pub(crate) fn rest_mode(&self) -> Mode {
        if self.gui() { Mode::Insert } else { Mode::Normal }
    }

    /// Keys go to [`Editor::gui_key`]. A plugin or `:norm` feeding keys means
    /// the keyboard style's.
    pub(crate) fn gui_typing(&self) -> bool {
        self.gui() && self.mode == Mode::Insert && self.replaying == 0
    }

    /// Puts the editor in the state the style rests in, after a command, a
    /// language server's reply or a change of 'editorstyle'.
    pub fn settle_style(&mut self) {
        if !self.gui() {
            if std::mem::take(&mut self.gui_on) {
                self.select = None;
                self.mouse.close_pointer();
                if self.mode == Mode::Insert {
                    self.pause_typing();
                    self.mode = Mode::Normal;
                }
                if self.mode == Mode::Normal {
                    // It may be after the last character, where Normal mode can't be.
                    self.set_cursor(self.cursor);
                }
            }
            return;
        }
        if !std::mem::replace(&mut self.gui_on, true) {
            self.recording = None;
            if self.insert.is_some() {
                self.pause_typing();
            }
        }
        if self.confirm.is_some() || matches!(self.mode, Mode::CmdLine { .. }) {
            return;
        }
        if let Mode::Visual(kind) = self.mode {
            let (start, end) = match self.visual_region(kind) {
                Region::Chars(s, e) => (s, e),
                Region::Lines(a, b) => (self.doc.line_start(a), self.line_end(b)),
                Region::Block { .. } => (self.cursor, self.cursor),
            };
            self.mode = Mode::Insert;
            self.select_range(start, end);
        }
        self.mode = Mode::Insert;
        self.pending.clear();
        if self.insert.is_none() {
            self.insert = Some(InsertSession {
                cmd: None,
                keys: String::new(),
                count: 1,
                kind: InsertKind::Plain,
                start: self.cursor,
                visual: None,
                lines: self.doc.len_lines(),
            });
        }
        self.doc.begin(self.cursor);
    }

    /// Ends the undo step being typed, before a command.
    pub(crate) fn pause_typing(&mut self) {
        self.end_step();
        self.insert = None;
        self.insert_pending = None;
        self.auto_indent_line = None;
        self.ide.completion = None;
    }

    /// Starts a new undo step.
    pub(crate) fn new_step(&mut self) {
        self.pause_typing();
        self.settle_style();
    }

    // ---- Cmd, and unsaved changes ----------------------------------------------

    /// A key with Cmd held, from a terminal that reports it. In both styles, as
    /// the keyboard style has no meaning for these. The terminal keeps the ones it uses itself.
    pub(crate) fn cmd_key(&mut self, key: KeyEvent) {
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let code = match key.code {
            KeyCode::Char(c) if shift => KeyCode::Char(c.to_ascii_uppercase()),
            code => code,
        };
        if code == KeyCode::Char('v') {
            return self.clipboard_action("clipboard.paste");
        }
        // The command line, lists and questions have keys of their own.
        let busy = self.confirm.is_some() || self.ide.menu.is_some() || matches!(self.mode, Mode::CmdLine { .. });
        if busy {
            return;
        }
        if self.gui() {
            // The other style has these on the leader key.
            let cursors = match code {
                KeyCode::Char('d') => Some("cursor.next_match"),
                KeyCode::Char('D') => Some("cursor.all_matches"),
                KeyCode::Char('l') => Some("cursor.lines"),
                KeyCode::Char('.') => Some("cursor.next"),
                KeyCode::Char(',') => Some("cursor.prev"),
                _ => None,
            };
            if let Some(name) = cursors {
                return self.run_action(Action::Named(name));
            }
            let c = match code {
                KeyCode::Char('Z') => REDO,
                KeyCode::Char('/') => COMMENT,
                KeyCode::Char('G') => shift_f(3),
                KeyCode::Char(c @ ('a' | 'b' | 'c' | 'f' | 'g' | 'p' | 'q' | 's' | 'w' | 'x' | 'y' | 'z')) => ctrl(c),
                KeyCode::Left if shift => keys::S_HOME,
                KeyCode::Right if shift => keys::S_END,
                KeyCode::Up if shift => keys::C_S_HOME,
                KeyCode::Down if shift => keys::C_S_END,
                KeyCode::Left => keys::HOME,
                KeyCode::Right => keys::END,
                KeyCode::Up => keys::C_HOME,
                KeyCode::Down => keys::C_END,
                _ => return,
            };
            return self.feed(c);
        }
        match code {
            KeyCode::Char('s') => {
                self.cancel_keys();
                self.run_ex("w");
            }
            KeyCode::Char('z' | 'Z' | 'y') if !self.listing_active() && !self.search_active() => {
                self.cancel_keys();
                self.everywhere(|ed| ed.leave_mode());
                let keys = if code == KeyCode::Char('z') { 'u' } else { ctrl('r') };
                self.run_action(Action::Keys(keys.to_string()));
            }
            KeyCode::Char('c') => self.clipboard_action("clipboard.copy"),
            KeyCode::Char('x') => self.clipboard_action("clipboard.cut"),
            _ => {}
        }
    }

    /// Asks what to do with unsaved changes, before quitting or closing this
    /// file. Returns whether there were any.
    fn ask_unsaved(&mut self, quit: bool) -> bool {
        let mut names = Vec::new();
        if self.doc.is_modified() {
            names.push(self.doc.display_name());
        }
        if quit {
            names.extend(self.modified_parked());
        }
        let title = match &names[..] {
            [] => return false,
            [name] => format!("Save changes to {name}?"),
            names => format!("Save changes to {} files?", names.len()),
        };
        let items = ["Save", "Don't save", "Cancel"];
        let items = items.map(|i| (i.to_string(), String::new())).to_vec();
        self.open_menu(Menu::new(title, items, MenuAction::Unsaved { quit }));
        true
    }

    /// Item `answer` of the question was chosen.
    pub(crate) fn answer_unsaved(&mut self, quit: bool, answer: usize) {
        match (answer, quit) {
            // It needs a name first.
            (0, _) if self.doc.is_modified() && self.doc.path.is_none() => {
                self.open_cmdline(':', "w ".into(), None, None);
            }
            (0, true) => {
                if self.write_all(false) {
                    self.run_ex("qa");
                }
            }
            (0, false) => {
                if self.write_as(None, false) {
                    self.delete_buffer("", false);
                }
            }
            // The changes were asked about, not what runs in the panes.
            (1, true) => self.quit_or_ask(false),
            (1, false) => self.delete_buffer("", true),
            _ => {}
        }
    }

    // ---- the selection ---------------------------------------------------------

    /// What is selected, as a char range.
    pub fn selection(&self) -> Option<(usize, usize)> {
        let s = self.select?;
        let here = s.doc == self.doc.id && s.version == self.doc.version && self.mode != Mode::Normal;
        (self.gui() && here && s.anchor != self.cursor).then(|| (s.anchor.min(self.cursor), s.anchor.max(self.cursor)))
    }

    pub(crate) fn select_anchor(&self) -> Option<usize> {
        self.selection()?;
        self.select.map(|s| s.anchor)
    }

    /// Selects from `anchor` to the cursor.
    pub(crate) fn select_from_anchor(&mut self, anchor: usize) {
        self.select = Some(Select {
            doc: self.doc.id,
            version: self.doc.version,
            anchor,
        });
    }

    /// Selects from `anchor` to `cursor`, which the cursor moves to.
    pub(crate) fn select_range(&mut self, anchor: usize, cursor: usize) {
        self.set_cursor(cursor);
        self.select_from_anchor(anchor.min(self.doc.text.len_chars()));
    }

    /// The first and last line of the selection, or the cursor's.
    pub(crate) fn selected_lines(&self) -> (usize, usize) {
        match self.selection() {
            Some((s, e)) => {
                let (a, b) = (self.doc.line_of(s), self.doc.line_of(e));
                // Up to the start of a line doesn't take that line.
                (a, if b > a && e == self.doc.line_start(b) { b - 1 } else { b })
            }
            None => (self.line(), self.line()),
        }
    }

    /// Deletes the selection, as the start of an undo step.
    fn delete_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection() else {
            return false;
        };
        self.new_step();
        self.doc.remove(start, end);
        self.set_cursor(start);
        self.select = None;
        true
    }

    // ---- keys ------------------------------------------------------------------

    /// Keys that work with the file tree focused too. Returns whether `c` was one.
    pub(crate) fn gui_command(&mut self, c: char) -> bool {
        let ex = match c {
            c if c == ctrl('s') => {
                self.pause_typing();
                if self.doc.path.is_none() {
                    self.open_cmdline(':', "w ".into(), None, None);
                } else {
                    self.run_ex("w");
                }
                return true;
            }
            c if c == ctrl('e') => {
                self.pause_typing();
                self.open_cmdline(':', String::new(), None, None);
                return true;
            }
            c if c == ctrl('p') => {
                self.pause_typing();
                self.find_action("find.files");
                return true;
            }
            c if c == ctrl('t') => {
                self.search_action("search.toggle");
                return true;
            }
            c if c == f(4) || c == shift_f(4) => {
                let next = c == f(4);
                self.search_action(if next {
                    "search.next_result"
                } else {
                    "search.prev_result"
                });
                return true;
            }
            c if c == ctrl('b') => {
                self.pause_typing();
                self.filetree_action("filetree.toggle");
                return true;
            }
            c if c == ctrl('q') => {
                self.pause_typing();
                if !self.ask_unsaved(true) {
                    self.run_ex("qa");
                }
                return true;
            }
            c if c == ctrl('w') && self.windows.count() > 1 => "close",
            c if c == ctrl('w') && self.doc.is_modified() => {
                self.pause_typing();
                return self.ask_unsaved(false);
            }
            c if c == ctrl('w') => "bd",
            keys::C_PAGE_UP => "bp",
            keys::C_PAGE_DOWN => "bn",
            _ => return false,
        };
        self.pause_typing();
        self.run_ex(ex);
        true
    }

    /// One key in the mouse style.
    pub(crate) fn gui_key(&mut self, c: char) {
        self.settle_style();
        self.message = None;
        if c == keys::S_TAB && !self.fanning() && self.take_prediction() {
            return;
        }
        if self.gui_completion_key(c) || self.gui_command(c) || self.gui_move(c) {
            return;
        }
        let ide = match c {
            _ if c == f(12) => "lsp.definition",
            _ if c == shift_f(12) => "lsp.references",
            _ if c == f(2) => "lsp.rename",
            _ if c == f(8) => "diagnostic.next",
            _ if c == shift_f(8) => "diagnostic.prev",
            _ if c == ctrl('k') => "lsp.hover",
            _ => "",
        };
        if !ide.is_empty() {
            self.pause_typing();
            return self.ide_action(ide);
        }
        match c {
            keys::ESC => {
                self.select = None;
                self.hl_search = false;
                self.ide.completion = None;
            }
            _ if c == ctrl('c') => self.gui_copy(false),
            _ if c == ctrl('x') => self.gui_copy(true),
            _ if c == ctrl('v') => self.clipboard_action("clipboard.paste"),
            _ if c == ctrl('a') => {
                self.new_step();
                self.select_range(0, self.doc.text.len_chars());
                self.stay_put();
            }
            UNDO | REDO => self.gui_undo(c == UNDO),
            COMMENT => {
                self.new_step();
                let (first, last) = self.selected_lines();
                self.edit_lines(|ed| ed.toggle_comment(first, last));
            }
            _ if c == ctrl('f') => {
                self.pause_typing();
                self.open_cmdline('/', String::new(), None, None);
            }
            _ if c == ctrl('g') || c == f(3) => self.gui_find_again(true),
            _ if c == shift_f(3) => self.gui_find_again(false),
            _ if c == ctrl('o') => {
                self.pause_typing();
                self.jump_through(false, 1);
            }
            _ if c == shift_f(10) => self.open_context_menu(None),
            _ if Some(c) == alt(keys::UP) || Some(c) == alt(keys::DOWN) => self.move_lines(Some(c) == alt(keys::DOWN)),
            keys::S_TAB => self.gui_indent(false),
            keys::TAB if self.selection().is_some() && self.selected_lines().0 != self.selected_lines().1 => {
                self.gui_indent(true)
            }
            keys::BS | keys::DEL => {
                if !self.delete_selection() {
                    self.insert_key(c);
                }
            }
            _ if c == keys::C_BS || Some(c) == alt(keys::BS) => self.delete_word(false),
            _ if c == keys::C_DEL || Some(c) == alt(keys::DEL) || Some(c) == alt('d') => self.delete_word(true),
            keys::ENTER | '\n' => {
                if !self.delete_selection() {
                    self.new_step();
                }
                self.insert_key(keys::ENTER);
            }
            '\0' => self.insert_key(c),
            c if (c.is_control() && c != keys::TAB) || keys::is_special(c) => {}
            c if self.wrap_selection(c) => {}
            c => {
                let after_blank = self.cursor > 0 && self.doc.text.char(self.cursor - 1).is_whitespace();
                let typed = self.insert.as_ref().is_some_and(|s| !s.keys.is_empty());
                if !self.delete_selection() && after_blank && typed && !c.is_whitespace() {
                    // Undo goes back a word at a time.
                    self.new_step();
                }
                self.insert_key(c);
            }
        }
    }

    /// The completion menu: the arrows move, Tab and Enter accept, Esc hides it.
    pub(crate) fn gui_completion_key(&mut self, c: char) -> bool {
        if self.fanning() || self.ide.completion.as_ref().is_none_or(|m| m.shown.is_empty()) {
            return false;
        }
        match c {
            keys::UP => self.completion_key(keys::S_TAB),
            keys::DOWN => self.completion_key(keys::TAB),
            keys::TAB | keys::ENTER => self.completion_key(keys::ENTER),
            keys::ESC => {
                self.ide.completion = None;
                true
            }
            _ => false,
        }
    }

    /// Movement keys, selecting while Shift is held.
    pub(crate) fn gui_move(&mut self, c: char) -> bool {
        let (key, extend) = match keys::split_shift(c) {
            Some(plain) => (plain, true),
            None => (c, false),
        };
        let len = self.doc.text.len_chars();
        let line = self.line();
        let word_left = key == keys::C_LEFT || Some(key) == alt(keys::LEFT) || Some(key) == alt('b');
        let word_right = key == keys::C_RIGHT || Some(key) == alt(keys::RIGHT) || Some(key) == alt('f');
        let known = matches!(
            key,
            keys::LEFT
                | keys::RIGHT
                | keys::UP
                | keys::DOWN
                | keys::HOME
                | keys::END
                | keys::PAGE_UP
                | keys::PAGE_DOWN
                | keys::C_HOME
                | keys::C_END
        );
        if !known && !word_left && !word_right {
            return false;
        }
        let selected = self.selection();
        let anchor = self.select_anchor().unwrap_or(self.cursor);
        self.new_step();
        let page = self.view.height.saturating_sub(1).max(1);
        match key {
            // Without Shift, an arrow goes to that end of the selection.
            keys::LEFT if !extend && selected.is_some() => self.set_cursor(selected.map_or(0, |s| s.0)),
            keys::RIGHT if !extend && selected.is_some() => self.set_cursor(selected.map_or(0, |s| s.1)),
            keys::LEFT => self.set_cursor(self.cursor.saturating_sub(1)),
            keys::RIGHT => self.set_cursor(self.cursor + 1),
            keys::UP | keys::DOWN => {
                let at = self.place_of(self.cursor);
                match self.step(at, if key == keys::UP { -1 } else { 1 }) {
                    to if to != at => self.goto_place(to),
                    _ => self.set_cursor(if key == keys::UP { 0 } else { len }),
                }
            }
            keys::PAGE_UP | keys::PAGE_DOWN if self.page_diff(key == keys::PAGE_DOWN, page) => {}
            keys::PAGE_UP | keys::PAGE_DOWN => {
                let by = page as isize;
                let to = self.step(self.place_of(self.cursor), if key == keys::PAGE_UP { -by } else { by });
                self.goto_place(to);
            }
            // Of the row first, when lines wrap, then of the line.
            keys::HOME | keys::END if self.row_edge(key == keys::END).is_some_and(|p| p != self.cursor) => {
                self.set_cursor(self.row_edge(key == keys::END).unwrap_or(self.cursor))
            }
            keys::HOME => {
                // The first char of the text, then of the line.
                let start = self.doc.line_start(line);
                let text = start + self.indent_of(line).chars().count();
                self.set_cursor(if self.cursor == text { start } else { text });
            }
            keys::END => self.set_cursor(self.line_end(line)),
            keys::C_HOME => self.set_cursor(0),
            keys::C_END => self.set_cursor(len),
            _ => self.set_cursor(self.word_edge(word_right)),
        }
        self.select = None;
        if extend {
            self.select_from_anchor(anchor);
        }
        self.new_step();
        true
    }

    /// Where the word before or after the cursor starts or ends.
    fn word_edge(&self, right: bool) -> usize {
        let len = self.doc.text.len_chars();
        let mut at = self.cursor;
        let next = |at: usize| {
            if right {
                (at < len).then(|| class(self.doc.text.char(at)))
            } else {
                (at > 0).then(|| class(self.doc.text.char(at - 1)))
            }
        };
        let step = |at: usize| if right { at + 1 } else { at - 1 };
        while next(at) == Some(0) {
            at = step(at);
        }
        let word = next(at);
        while word.is_some() && next(at) == word {
            at = step(at);
        }
        at
    }

    fn delete_word(&mut self, right: bool) {
        if self.delete_selection() {
            return;
        }
        self.new_step();
        let edge = self.word_edge(right);
        let (start, end) = (self.cursor.min(edge), self.cursor.max(edge));
        self.doc.remove(start, end);
        self.set_cursor(start);
        self.new_step();
    }

    fn gui_undo(&mut self, undo: bool) {
        self.pause_typing();
        self.select = None;
        let done = if undo { self.doc.undo() } else { self.doc.redo() };
        match done {
            Some((before, top)) => self.set_cursor(if undo { before } else { top }),
            None => self.info(if undo { "Nothing to undo" } else { "Nothing to redo" }),
        }
    }

    /// Runs a change to whole lines, keeping the cursor and the selection on
    /// the same text.
    fn edit_lines(&mut self, change: impl FnOnce(&mut Editor)) {
        const CURSOR: char = '\u{1}';
        const ANCHOR: char = '\u{2}';
        let anchor = self.select_anchor();
        self.doc.marks.insert(CURSOR, self.cursor);
        self.doc.marks.insert(ANCHOR, anchor.unwrap_or(self.cursor));
        change(self);
        let cursor = self.doc.marks.remove(&CURSOR).unwrap_or(self.cursor);
        let end = self.doc.marks.remove(&ANCHOR).unwrap_or(cursor);
        self.set_cursor(cursor);
        self.select = None;
        if anchor.is_some() {
            self.select_from_anchor(end.min(self.doc.text.len_chars()));
        }
        self.new_step();
    }

    fn gui_indent(&mut self, right: bool) {
        self.new_step();
        let (first, last) = self.selected_lines();
        self.edit_lines(|ed| ed.shift_lines(first, last, right, 1, false));
    }

    /// Alt-Up and Alt-Down: the selected lines change places with the next one.
    fn move_lines(&mut self, down: bool) {
        let (first, last) = self.selected_lines();
        if (down && last >= self.last_line()) || (!down && first == 0) {
            return;
        }
        let place = |ed: &Editor, pos: usize| (ed.doc.line_of(pos), ed.col_of(pos));
        let cursor = place(self, self.cursor);
        let anchor = self.select_anchor().map(|a| place(self, a));
        self.pause_typing();
        let to = if down { last + 2 } else { first - 1 };
        self.run_ex(&format!("{},{}m {to}", first + 1, last + 1));
        self.settle_style();
        let back = |ed: &Editor, (line, col): (usize, usize)| {
            let line = if down { line + 1 } else { line - 1 };
            if line > ed.last_line() {
                return ed.doc.text.len_chars();
            }
            ed.doc.line_start(line) + col.min(ed.doc.line_len(line))
        };
        let cursor = back(self, cursor);
        self.set_cursor(cursor);
        self.select = None;
        if let Some(a) = anchor {
            let a = back(self, a);
            self.select_from_anchor(a);
        }
        self.message = None;
    }

    // ---- the clipboard ---------------------------------------------------------

    /// Copies or cuts the selection, or the line when nothing is selected.
    pub(crate) fn gui_copy(&mut self, cut: bool) {
        let selected = self.selection();
        let region = match selected {
            Some((s, e)) => Region::Chars(s, e),
            None => Region::Lines(self.line(), self.line()),
        };
        let reg = self.region_register(region);
        self.copied_line = selected.is_none().then(|| reg.text.clone());
        self.regs.yank(Some('+'), reg);
        if cut {
            if !self.delete_selection() {
                self.new_step();
                let col = self.want_col;
                self.delete_region(region);
                self.want_col = col;
                self.goto_line(self.line());
            }
            self.new_step();
        } else {
            self.info("copied");
        }
    }

    /// Puts in what the clipboard holds. A line copied with nothing selected
    /// goes in above the cursor's.
    pub(crate) fn gui_paste_register(&mut self, reg: &Register) {
        let line = reg.kind == RegKind::Line;
        let mut text = reg.text.clone();
        let whole = line && self.copied_line.as_ref() == Some(&text) && self.selection().is_none();
        if line {
            text.push('\n');
        }
        if whole {
            self.new_step();
            let start = self.doc.line_start(self.line());
            self.doc.insert(start, &text);
            self.set_cursor(self.cursor + text.chars().count());
            self.new_step();
        } else {
            self.gui_paste(&text);
        }
    }

    /// Puts `text` in at the cursor, in place of the selection.
    pub(crate) fn gui_paste(&mut self, text: &str) {
        self.settle_style();
        if !self.delete_selection() {
            self.new_step();
        }
        self.doc.insert(self.cursor, text);
        self.set_cursor(self.cursor + text.chars().count());
        self.new_step();
    }

    // ---- finding ---------------------------------------------------------------

    /// Selects the match a search just moved to.
    pub(crate) fn select_match(&mut self) {
        let Some((pattern, _)) = self.search.clone() else {
            return;
        };
        let Ok(re) = self.compile(&pattern, true) else { return };
        let found = self
            .matches_on(&re, self.line())
            .into_iter()
            .find(|m| m.0 == self.cursor);
        if let Some((s, e)) = found {
            self.mode = Mode::Insert;
            self.select_range(s, e);
        }
    }

    fn gui_find_again(&mut self, forward: bool) {
        let Some((pattern, _)) = self.search.clone() else {
            return self.info("Nothing to find yet: Ctrl-F");
        };
        self.new_step();
        let from = match self.selection() {
            Some((s, _)) => s,
            None if forward => self.cursor.saturating_sub(1),
            None => self.cursor,
        };
        self.hl_search = true;
        match self.find_match(&pattern, forward, from, 1, true) {
            Ok(Some((s, e))) => {
                self.count_matches(&pattern);
                self.select_range(s, e);
            }
            Ok(None) => self.info(format!("Not found: {pattern}")),
            Err(e) => self.error(e),
        }
    }

    // ---- the mouse -------------------------------------------------------------

    /// The view stays where it is until the cursor moves.
    pub(crate) fn stay_put(&mut self) {
        self.mouse.adrift = Some((self.doc.id, self.cursor));
    }

    pub(crate) fn is_adrift(&self) -> bool {
        self.mouse.adrift == Some((self.doc.id, self.cursor)) && self.mode == Mode::Insert
    }

    /// Places the cursor for a click, extending the selection with Shift.
    pub(crate) fn gui_click(&mut self, pos: usize, extend: bool) {
        let anchor = self.select_anchor().unwrap_or(self.cursor);
        self.new_step();
        self.set_cursor(pos);
        self.select = None;
        if extend {
            self.select_from_anchor(anchor);
        }
        self.focus = Focus::Editor;
        self.new_step();
    }

    /// Selects from what was pressed to what is at `pos`: chars, or whole
    /// words or lines. `first` and `last` are the pressed word's ends.
    pub(crate) fn gui_drag(&mut self, unit: Option<VisualKind>, from: (usize, usize), pos: usize) {
        let len = self.doc.text.len_chars();
        let (start, end) = match unit {
            Some(VisualKind::Line) => {
                let line = |p: usize| self.doc.line_of(p);
                let after = |l: usize| {
                    if l >= self.last_line() {
                        self.line_end(l)
                    } else {
                        self.doc.line_start(l + 1)
                    }
                };
                if pos < from.0 {
                    (after(line(from.1)), self.doc.line_start(line(pos)))
                } else {
                    (self.doc.line_start(line(from.0)), after(line(pos)))
                }
            }
            Some(_) => {
                let (first, last) = self.word_around(pos);
                if pos < from.0 {
                    (from.1 + 1, first)
                } else {
                    (from.0, last + 1)
                }
            }
            None => (from.0, pos),
        };
        self.select_range(start.min(len), end.min(len));
    }
}
