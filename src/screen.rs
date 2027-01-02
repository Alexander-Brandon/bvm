//! A terminal's screen: what the program running in it has drawn so far.
//!
//! [`Emulator`] takes the bytes a program prints. The `vte` crate works out what
//! they mean, and [`Screen`] does it: puts characters down, moves the cursor,
//! scrolls, clears. Nothing here runs a program or draws anything, and nothing
//! outside this file uses `vte`, so either could be replaced.
//!
//! Lines longer than the screen are kept whole: a row knows that it goes on in
//! the next one, so changing the width wraps the text again and loses none.

use std::collections::VecDeque;
use std::time::Instant;

use ratatui_core::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthChar;
pub use vte::ansi::CursorShape;
use vte::ansi::{
    Attr, CharsetIndex, ClearMode, Color as VteColor, CursorStyle, Handler, LineClearMode, Mode, NamedMode,
    NamedPrivateMode, PrivateMode, Processor, StandardCharset, TabulationClearMode, Timeout,
};

/// Rows kept above the screen.
pub const HISTORY: usize = 10_000;
/// A program can print this much without drawing anything before the parser is
/// started afresh. `vte` keeps all of an unfinished OSC code, however long.
const MAX_QUIET: usize = 1 << 20;
/// Bytes of combining marks kept on one character.
const MAX_MARKS: usize = 32;
const MAX_TITLE: usize = 256;

/// What a cell holds of its character.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Part {
    #[default]
    Whole,
    /// The first of a wide character's two cells, and the second.
    Wide,
    Tail,
    /// Left empty at a row's end, as a wide character didn't fit there.
    Filler,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    pub c: char,
    pub part: Part,
    pub style: Style,
    /// Accents and joiners that go on top of `c`.
    pub marks: Option<Box<str>>,
}

impl Default for Cell {
    fn default() -> Cell {
        Cell::blank(Style::new())
    }
}

impl Cell {
    /// An empty cell; clearing leaves the background colour in use.
    fn blank(style: Style) -> Cell {
        Cell {
            c: ' ',
            part: Part::Whole,
            style: Style {
                bg: style.bg,
                ..Style::new()
            },
            marks: None,
        }
    }

    fn is_blank(&self) -> bool {
        self.c == ' ' && self.marks.is_none() && self.part != Part::Tail && self.style == Style::new()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Row {
    /// On the screen, as many as it has columns; blank ends are cut off rows
    /// that have scrolled away.
    pub cells: Vec<Cell>,
    /// The line goes on in the next row.
    pub wrapped: bool,
}

impl Row {
    fn new(cols: usize, style: Style) -> Row {
        Row {
            cells: vec![Cell::blank(style); cols],
            wrapped: false,
        }
    }

    fn is_blank(&self) -> bool {
        self.cells.iter().all(Cell::is_blank)
    }

    fn trim(&mut self) {
        let len = self.cells.iter().rposition(|c| !c.is_blank()).map_or(0, |i| i + 1);
        self.cells.truncate(len);
        // Only reallocate when we can reclaim at least half a row.
        if len <= self.cells.capacity() / 2 {
            self.cells.shrink_to_fit();
        }
    }

    fn fit(&mut self, cols: usize) {
        if cols < self.cells.len() {
            self.cut(cols);
        }
        self.cells.resize(cols, Cell::default());
    }

    /// Makes `at` a place where cells can be cut: half a wide character is no
    /// use, so one across it goes.
    fn cut(&mut self, at: usize) {
        if at > 0 && self.cells.get(at).is_some_and(|c| c.part == Part::Tail) {
            for c in &mut self.cells[at - 1..=at] {
                *c = Cell::blank(c.style);
            }
        }
    }

    fn clear(&mut self, from: usize, to: usize, style: Style) {
        self.cut(from);
        self.cut(to);
        for c in &mut self.cells[from..to] {
            *c = Cell::blank(style);
        }
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        for c in self
            .cells
            .iter()
            .filter(|c| !matches!(c.part, Part::Tail | Part::Filler))
        {
            out.push(c.c);
            out.extend(c.marks.as_deref());
        }
        out.truncate(out.trim_end_matches(' ').len());
        out
    }
}

#[derive(Debug, Clone, Default)]
struct Cursor {
    row: usize,
    col: usize,
    /// The last column has been written: the next character starts a new row.
    wrap_next: bool,
    style: Style,
    charsets: [StandardCharset; 4],
    active: usize,
    /// Rows count from the top of the scrolling region.
    origin: bool,
}

/// Which mouse events the program asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Default)]
pub enum MouseMode {
    #[default]
    Off,
    Clicks,
    Drags,
    Motion,
}

/// What the program has switched on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Modes {
    pub show_cursor: bool,
    pub app_cursor: bool,
    pub app_keypad: bool,
    pub bracketed_paste: bool,
    pub mouse: MouseMode,
    pub sgr_mouse: bool,
    pub focus: bool,
    /// The wheel sends arrow keys on the alternate screen.
    pub alt_scroll: bool,
    wrap: bool,
    insert: bool,
    newline: bool,
}

impl Default for Modes {
    fn default() -> Modes {
        Modes {
            show_cursor: true,
            app_cursor: false,
            app_keypad: false,
            bracketed_paste: false,
            mouse: MouseMode::Off,
            sgr_mouse: false,
            focus: false,
            alt_scroll: true,
            wrap: true,
            insert: false,
            newline: false,
        }
    }
}

/// The normal screen, put aside while a full-screen program has the other.
struct Main {
    lines: Vec<Row>,
    cursor: Cursor,
    saved: Cursor,
}

pub struct Screen {
    rows: usize,
    cols: usize,
    lines: Vec<Row>,
    history: VecDeque<Row>,
    /// Rows that were in the history and are no longer kept.
    gone: usize,
    max_history: usize,
    cursor: Cursor,
    saved: Cursor,
    main: Option<Main>,
    /// The scrolling region: its first row, and the one after its last.
    top: usize,
    bottom: usize,
    tabs: Vec<bool>,
    pub modes: Modes,
    pub cursor_shape: CursorShape,
    pub title: String,
    /// The pane's own colours, for programs that ask.
    pub foreground: Option<(u8, u8, u8)>,
    pub background: Option<(u8, u8, u8)>,
    /// Answers to the program's questions, for its input.
    replies: Vec<u8>,
    /// Something was drawn or changed; see [`MAX_QUIET`].
    heard: bool,
}

fn tab_stops(from: usize, cols: usize) -> impl Iterator<Item = bool> {
    (from..cols).map(|c| c % 8 == 0)
}

impl Screen {
    fn new(rows: usize, cols: usize, max_history: usize) -> Screen {
        let (rows, cols) = (rows.max(1), cols.max(2));
        Screen {
            rows,
            cols,
            lines: vec![Row::new(cols, Style::new()); rows],
            history: VecDeque::new(),
            gone: 0,
            max_history,
            cursor: Cursor::default(),
            saved: Cursor::default(),
            main: None,
            top: 0,
            bottom: rows,
            tabs: tab_stops(0, cols).collect(),
            modes: Modes::default(),
            cursor_shape: CursorShape::Block,
            title: String::new(),
            foreground: None,
            background: None,
            replies: Vec::new(),
            heard: false,
        }
    }

    pub fn size(&self) -> (usize, usize) {
        (self.rows, self.cols)
    }

    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    /// Drop excess history without renumbering the remaining rows.
    pub(crate) fn set_history_limit(&mut self, limit: usize) {
        if self.max_history == limit {
            return;
        }
        self.max_history = limit;
        let excess = self.history.len().saturating_sub(limit);
        if excess > 0 {
            self.history.drain(..excess);
            self.gone += excess;
            self.history.shrink_to_fit();
        }
    }

    /// The number of the screen's first row, counting every row since the start.
    /// A row keeps its number as it scrolls away, until the size changes.
    pub fn top_line(&self) -> usize {
        self.gone + self.history.len()
    }

    /// The row with this number, while it is kept.
    pub fn line(&self, number: usize) -> Option<&Row> {
        let i = number.checked_sub(self.gone)?;
        match i.checked_sub(self.history.len()) {
            Some(i) => self.lines.get(i),
            None => self.history.get(i),
        }
    }

    /// Row `i` of the screen, scrolled `back` rows into what came before.
    pub fn row(&self, i: usize, back: usize) -> Option<&Row> {
        let at = (self.history.len() + i).checked_sub(back)?;
        match at.checked_sub(self.history.len()) {
            Some(i) => self.lines.get(i),
            None => self.history.get(at),
        }
    }

    /// The cursor's row and column.
    pub fn cursor(&self) -> (usize, usize) {
        (self.cursor.row, self.cursor.col)
    }

    /// A full-screen program has the screen, and nothing is kept above it.
    pub fn alternate(&self) -> bool {
        self.main.is_some()
    }

    fn reply(&mut self, text: &str) {
        self.replies.extend_from_slice(text.as_bytes());
    }

    // ---- moving --------------------------------------------------------------

    fn place(&mut self, row: usize, col: usize) {
        self.heard = true;
        self.cursor.row = row.min(self.rows - 1);
        self.cursor.col = col.min(self.cols - 1);
        self.cursor.wrap_next = false;
    }

    /// Moves up or down, stopping at the scrolling region's edge from inside it.
    fn climb(&mut self, up: bool, by: usize) {
        let row = self.cursor.row;
        let to = if up {
            let edge = if row >= self.top { self.top } else { 0 };
            row.saturating_sub(by).max(edge)
        } else {
            let edge = if row < self.bottom { self.bottom } else { self.rows };
            row.saturating_add(by).min(edge - 1)
        };
        self.place(to, self.cursor.col);
    }

    /// One row down, scrolling at the bottom of the region.
    fn down(&mut self) {
        self.heard = true;
        if self.cursor.row + 1 == self.bottom {
            self.shift_up(self.top, 1);
        } else if self.cursor.row + 1 < self.rows {
            self.cursor.row += 1;
        }
    }

    // ---- scrolling -----------------------------------------------------------

    fn keep(&mut self, mut row: Row) {
        if self.max_history == 0 {
            self.gone += 1;
            return;
        }
        if !row.wrapped {
            row.trim();
        }
        self.history.push_back(row);
        while self.history.len() > self.max_history {
            self.history.pop_front();
            self.gone += 1;
        }
    }

    /// Takes `n` rows out at `from`, moving the region's rows below them up.
    /// Those leaving the top of the normal screen are kept.
    fn shift_up(&mut self, from: usize, n: usize) {
        let n = n.min(self.bottom - from);
        let blank = Row::new(self.cols, self.cursor.style);
        for i in from..from + n {
            let row = std::mem::replace(&mut self.lines[i], blank.clone());
            if from == 0 && self.main.is_none() {
                self.keep(row);
            }
        }
        self.lines[from..self.bottom].rotate_left(n);
    }

    /// Puts `n` blank rows in at `from`, moving the region's rows below down.
    fn shift_down(&mut self, from: usize, n: usize) {
        let n = n.min(self.bottom - from);
        self.lines[from..self.bottom].rotate_right(n);
        for row in &mut self.lines[from..from + n] {
            *row = Row::new(self.cols, self.cursor.style);
        }
        // What was wrapped into the rows that fell off, or into the new ones,
        // ends here.
        self.lines[self.bottom - 1].wrapped = false;
        if from > 0 {
            self.lines[from - 1].wrapped = false;
        }
    }

    // ---- the alternate screen --------------------------------------------------

    fn enter_alternate(&mut self) {
        let blank = vec![Row::new(self.cols, self.cursor.style); self.rows];
        if self.main.is_some() {
            self.lines = blank;
            return;
        }
        self.main = Some(Main {
            lines: std::mem::replace(&mut self.lines, blank),
            cursor: self.cursor.clone(),
            saved: self.saved.clone(),
        });
    }

    fn leave_alternate(&mut self, restore_cursor: bool) {
        let Some(main) = self.main.take() else { return };
        self.lines = main.lines;
        self.saved = main.saved;
        if restore_cursor {
            self.cursor = main.cursor;
        }
    }

    // ---- resizing --------------------------------------------------------------

    /// Changes the size. The normal screen's lines are wrapped again to the new
    /// width; full-screen programs draw theirs again themselves.
    fn resize(&mut self, rows: usize, cols: usize) {
        let (rows, cols) = (rows.max(1), cols.max(2));
        if (rows, cols) == (self.rows, self.cols) {
            return;
        }
        if let Some(mut main) = self.main.take() {
            // The alternate screen: cut or add at the right and the bottom,
            // keeping the cursor's row.
            let extra = (self.cursor.row + 1).saturating_sub(rows);
            self.lines.drain(..extra);
            self.cursor.row -= extra;
            for row in &mut self.lines {
                row.fit(cols);
            }
            self.lines.resize(rows, Row::new(cols, Style::new()));
            std::mem::swap(&mut self.lines, &mut main.lines);
            std::mem::swap(&mut self.cursor, &mut main.cursor);
            self.wrap_again(rows, cols);
            std::mem::swap(&mut self.lines, &mut main.lines);
            std::mem::swap(&mut self.cursor, &mut main.cursor);
            self.main = Some(main);
        } else {
            self.wrap_again(rows, cols);
        }
        if cols < self.tabs.len() {
            self.tabs.truncate(cols);
        } else {
            self.tabs.extend(tab_stops(self.tabs.len(), cols));
        }
        (self.rows, self.cols) = (rows, cols);
        (self.top, self.bottom) = (0, rows);
        let clamp = |c: &mut Cursor| {
            if c.row >= rows || c.col >= cols {
                c.wrap_next = false;
            }
            c.row = c.row.min(rows - 1);
            c.col = c.col.min(cols - 1);
        };
        clamp(&mut self.cursor);
        clamp(&mut self.saved);
        if let Some(m) = &mut self.main {
            clamp(&mut m.saved);
        }
    }

    fn wrap_again(&mut self, rows: usize, cols: usize) {
        let mut top = self.history.len();
        let mut all: Vec<Row> = std::mem::take(&mut self.history).into();
        all.append(&mut self.lines);
        let mut at = top + self.cursor.row;
        // Empty rows under the text make room before anything scrolls away.
        let end = all.iter().rposition(|r| !r.is_blank()).unwrap_or(0).max(at) + 1;
        let full = end == all.len();
        all.truncate(end);
        if cols != self.cols {
            let mut out: Vec<Row> = Vec::with_capacity(all.len());
            let (mut new_top, mut new_at) = (0, 0);
            let mut line: Vec<Cell> = Vec::new();
            // Places in the line that must be found again: the top row's start
            // and the cursor.
            let (mut top_in, mut cursor_in) = (None, None);
            for (i, row) in all.into_iter().enumerate() {
                if i == top {
                    top_in = Some(line.len());
                }
                if i == at {
                    let col = self.cursor.col + usize::from(self.cursor.wrap_next);
                    cursor_in = Some(line.len() + col);
                }
                let wrapped = row.wrapped && i + 1 < end;
                line.extend(row.cells.into_iter().filter(|c| c.part != Part::Filler));
                if wrapped {
                    continue;
                }
                let len = line.iter().rposition(|c| !c.is_blank()).map_or(0, |i| i + 1);
                line.resize(len.max(cursor_in.unwrap_or(0)), Cell::default());
                let first = out.len();
                let places = wrap(std::mem::take(&mut line), cols, &mut out);
                // Where cell `n` of the line went: after the last one, just past it.
                let find = |n: usize| {
                    let i = places.partition_point(|p| *p <= n) - 1;
                    (first + i, n - places[i])
                };
                if let Some(n) = top_in.take() {
                    new_top = find(n).0;
                }
                if let Some(n) = cursor_in.take() {
                    let (row, col) = find(n);
                    new_at = row;
                    self.cursor.wrap_next = col >= cols;
                    self.cursor.col = col.min(cols - 1);
                }
            }
            all = out;
            (top, at) = (new_top, new_at);
        }
        // Text that reached the bottom stays there. Otherwise the top row stays,
        // unless the text no longer fits. The cursor is always in view.
        let fits = all.len().saturating_sub(rows);
        let start = if full { fits } else { top.max(fits) }.min(at);
        self.lines = all.split_off(start);
        self.lines.truncate(rows);
        if let Some(last) = self.lines.last_mut().filter(|_| at - start + 1 == rows) {
            last.wrapped = false;
        }
        for row in &mut self.lines {
            row.fit(cols);
        }
        self.lines.resize(rows, Row::new(cols, Style::new()));
        self.cursor.row = at - start;
        for row in all {
            self.keep(row);
        }
    }

    // ---- writing ---------------------------------------------------------------

    /// Adds an accent or a joiner to the character before the cursor.
    fn mark(&mut self, c: char) {
        let cur = &self.cursor;
        let mut col = match (cur.wrap_next, cur.col) {
            (true, col) => col,
            (_, 0) => return,
            (_, col) => col - 1,
        };
        let cells = &mut self.lines[cur.row].cells;
        if cells[col].part == Part::Tail && col > 0 {
            col -= 1;
        }
        let old = cells[col].marks.take().map(String::from).unwrap_or_default();
        let room = old.len() + c.len_utf8() <= MAX_MARKS;
        cells[col].marks = Some(if room { format!("{old}{c}") } else { old }.into());
    }

    fn new_row(&mut self) {
        self.lines[self.cursor.row].wrapped = true;
        self.cursor.wrap_next = false;
        self.cursor.col = 0;
        self.down();
    }

    fn write(&mut self, c: char) {
        self.heard = true;
        let c = self.cursor.charsets[self.cursor.active].map(c);
        let width = match c.width() {
            None => return,
            Some(0) => return self.mark(c),
            Some(w) => w.min(2),
        };
        if self.cursor.wrap_next {
            if self.modes.wrap {
                self.new_row();
            }
            self.cursor.wrap_next = false;
        }
        if width == 2 && self.cursor.col + 1 == self.cols {
            if !self.modes.wrap {
                return;
            }
            let (row, col) = (self.cursor.row, self.cursor.col);
            self.lines[row].clear(col, col + 1, self.cursor.style);
            self.lines[row].cells[col].part = Part::Filler;
            self.new_row();
        }
        let (row, col, style) = (self.cursor.row, self.cursor.col, self.cursor.style);
        if self.modes.insert {
            self.open_gap(width);
        }
        let line = &mut self.lines[row];
        line.cut(col);
        line.cut(col + width);
        line.cells[col] = Cell {
            c,
            part: if width == 2 { Part::Wide } else { Part::Whole },
            style,
            marks: None,
        };
        if width == 2 {
            line.cells[col + 1] = Cell {
                part: Part::Tail,
                style,
                ..Cell::default()
            };
        }
        if col + width >= self.cols {
            self.cursor.col = self.cols - 1;
            self.cursor.wrap_next = true;
        } else {
            self.cursor.col += width;
        }
    }

    /// Moves the rest of the row right by `n`, leaving blanks at the cursor.
    fn open_gap(&mut self, n: usize) {
        let (col, cols, style) = (self.cursor.col, self.cols, self.cursor.style);
        let n = n.min(cols - col);
        let line = &mut self.lines[self.cursor.row];
        line.cut(col);
        line.cut(cols - n);
        line.cells[col..].rotate_right(n);
        for c in &mut line.cells[col..col + n] {
            *c = Cell::blank(style);
        }
        line.wrapped = false;
    }

    fn save(&mut self) {
        self.saved = self.cursor.clone();
    }

    fn restore(&mut self) {
        self.cursor = self.saved.clone();
    }

    fn private_mode(&mut self, mode: PrivateMode, on: bool) {
        use NamedPrivateMode as P;
        self.heard = true;
        let m = &mut self.modes;
        let mouse = |m: &mut Modes, kind| {
            if on {
                m.mouse = kind;
            } else if m.mouse == kind {
                m.mouse = MouseMode::Off;
            }
        };
        match mode {
            PrivateMode::Named(name) => match name {
                P::CursorKeys => m.app_cursor = on,
                P::Origin => {
                    self.cursor.origin = on;
                    self.goto(0, 0);
                }
                P::LineWrap => m.wrap = on,
                P::ShowCursor => m.show_cursor = on,
                P::ReportMouseClicks => mouse(m, MouseMode::Clicks),
                P::ReportCellMouseMotion => mouse(m, MouseMode::Drags),
                P::ReportAllMouseMotion => mouse(m, MouseMode::Motion),
                P::ReportFocusInOut => m.focus = on,
                P::SgrMouse => m.sgr_mouse = on,
                P::AlternateScroll => m.alt_scroll = on,
                P::BracketedPaste => m.bracketed_paste = on,
                P::SwapScreenAndSetRestoreCursor if on => {
                    if self.main.is_none() {
                        self.save();
                    }
                    self.enter_alternate();
                }
                P::SwapScreenAndSetRestoreCursor => self.leave_alternate(true),
                // Resizing to 132 columns, blinking and the like.
                _ => {}
            },
            // Older ways to the alternate screen.
            PrivateMode::Unknown(47 | 1047) if on => {
                if self.main.is_none() {
                    self.enter_alternate();
                }
            }
            PrivateMode::Unknown(47 | 1047) => self.leave_alternate(false),
            PrivateMode::Unknown(1048) if on => self.save(),
            PrivateMode::Unknown(1048) => self.restore(),
            PrivateMode::Unknown(_) => {}
        }
    }

    fn private_mode_is_on(&self, mode: NamedPrivateMode) -> Option<bool> {
        use NamedPrivateMode as P;
        let m = &self.modes;
        Some(match mode {
            P::CursorKeys => m.app_cursor,
            P::Origin => self.cursor.origin,
            P::LineWrap => m.wrap,
            P::ShowCursor => m.show_cursor,
            P::ReportMouseClicks => m.mouse == MouseMode::Clicks,
            P::ReportCellMouseMotion => m.mouse == MouseMode::Drags,
            P::ReportAllMouseMotion => m.mouse == MouseMode::Motion,
            P::ReportFocusInOut => m.focus,
            P::SgrMouse => m.sgr_mouse,
            P::AlternateScroll => m.alt_scroll,
            P::BracketedPaste => m.bracketed_paste,
            P::SwapScreenAndSetRestoreCursor => self.main.is_some(),
            // Known to vte's parser, which holds updates back itself.
            P::SyncUpdate => false,
            _ => return None,
        })
    }
}

/// Splits a line into rows of `cols`, adding them to `out`. Returns the index of
/// the first cell in each.
fn wrap(line: Vec<Cell>, cols: usize, out: &mut Vec<Row>) -> Vec<usize> {
    let mut places = vec![0];
    let mut row = Row::default();
    for (i, cell) in line.into_iter().enumerate() {
        let needs = if cell.part == Part::Wide { 2 } else { 1 };
        if row.cells.len() + needs > cols {
            if row.cells.len() < cols {
                row.cells.push(Cell {
                    part: Part::Filler,
                    ..Cell::default()
                });
            }
            row.wrapped = true;
            out.push(std::mem::take(&mut row));
            places.push(i);
        }
        row.cells.push(cell);
    }
    out.push(row);
    places
}

fn color(c: VteColor) -> Option<Color> {
    match c {
        // The first sixteen are the terminal's own, as its theme has them.
        VteColor::Named(n) if (n as usize) < 16 => Some(Color::Indexed(n as u8)),
        VteColor::Named(_) => None,
        VteColor::Indexed(i) => Some(Color::Indexed(i)),
        VteColor::Spec(c) => Some(Color::Rgb(c.r, c.g, c.b)),
    }
}

impl Handler for Screen {
    fn input(&mut self, c: char) {
        self.write(c);
    }

    fn set_title(&mut self, title: Option<String>) {
        let title = title.unwrap_or_default();
        self.title = title.chars().filter(|c| !c.is_control()).take(MAX_TITLE).collect();
    }

    fn set_cursor_style(&mut self, style: Option<CursorStyle>) {
        self.cursor_shape = style.map_or(CursorShape::Block, |s| s.shape);
    }

    fn set_cursor_shape(&mut self, shape: CursorShape) {
        self.cursor_shape = shape;
    }

    // ---- the cursor --------------------------------------------------------------

    fn goto(&mut self, line: i32, col: usize) {
        let line = line.max(0) as usize;
        let row = if self.cursor.origin {
            line.saturating_add(self.top).min(self.bottom - 1)
        } else {
            line
        };
        self.place(row, col);
    }

    fn goto_line(&mut self, line: i32) {
        self.goto(line, self.cursor.col);
    }

    fn goto_col(&mut self, col: usize) {
        self.place(self.cursor.row, col);
    }

    fn move_up(&mut self, n: usize) {
        self.climb(true, n);
    }

    fn move_down(&mut self, n: usize) {
        self.climb(false, n);
    }

    fn move_forward(&mut self, n: usize) {
        self.goto_col(self.cursor.col.saturating_add(n));
    }

    fn move_backward(&mut self, n: usize) {
        self.goto_col(self.cursor.col.saturating_sub(n));
    }

    fn move_down_and_cr(&mut self, n: usize) {
        self.climb(false, n);
        self.goto_col(0);
    }

    fn move_up_and_cr(&mut self, n: usize) {
        self.climb(true, n);
        self.goto_col(0);
    }

    fn backspace(&mut self) {
        self.move_backward(1);
    }

    fn carriage_return(&mut self) {
        self.goto_col(0);
    }

    fn linefeed(&mut self) {
        self.down();
        if self.modes.newline {
            self.carriage_return();
        }
    }

    fn newline(&mut self) {
        self.down();
        self.carriage_return();
    }

    fn reverse_index(&mut self) {
        self.heard = true;
        if self.cursor.row == self.top {
            self.shift_down(self.top, 1);
        } else {
            self.cursor.row = self.cursor.row.saturating_sub(1);
        }
    }

    fn save_cursor_position(&mut self) {
        self.save();
    }

    fn restore_cursor_position(&mut self) {
        self.restore();
    }

    // ---- tabs ----------------------------------------------------------------------

    fn put_tab(&mut self, count: u16) {
        self.move_forward_tabs(count);
    }

    fn move_forward_tabs(&mut self, count: u16) {
        for _ in 0..count {
            let next = (self.cursor.col + 1..self.cols).find(|c| self.tabs[*c]);
            // At the edge a tab leaves a wrap that is due alone.
            match next {
                Some(col) => self.goto_col(col),
                None if self.cursor.col + 1 < self.cols => return self.goto_col(self.cols - 1),
                None => return,
            }
        }
    }

    fn move_backward_tabs(&mut self, count: u16) {
        for _ in 0..count.min(self.cols as u16) {
            let col = (0..self.cursor.col).rev().find(|c| self.tabs[*c]).unwrap_or(0);
            self.goto_col(col);
        }
    }

    fn set_horizontal_tabstop(&mut self) {
        self.tabs[self.cursor.col] = true;
    }

    fn clear_tabs(&mut self, mode: TabulationClearMode) {
        match mode {
            TabulationClearMode::Current => self.tabs[self.cursor.col] = false,
            TabulationClearMode::All => self.tabs.fill(false),
        }
    }

    fn set_tabs(&mut self, interval: u16) {
        let n = usize::from(interval.max(1));
        for (c, stop) in self.tabs.iter_mut().enumerate() {
            *stop = c % n == 0;
        }
    }

    // ---- changing what is there --------------------------------------------------------

    fn insert_blank(&mut self, n: usize) {
        self.heard = true;
        self.cursor.wrap_next = false;
        self.open_gap(n);
    }

    fn delete_chars(&mut self, n: usize) {
        self.heard = true;
        self.cursor.wrap_next = false;
        let (col, style) = (self.cursor.col, self.cursor.style);
        let n = n.min(self.cols - col);
        let line = &mut self.lines[self.cursor.row];
        line.cut(col);
        line.cut(col + n);
        line.cells[col..].rotate_left(n);
        let from = self.cols - n;
        for c in &mut line.cells[from..] {
            *c = Cell::blank(style);
        }
        line.wrapped = false;
    }

    fn erase_chars(&mut self, n: usize) {
        self.heard = true;
        self.cursor.wrap_next = false;
        let (col, style) = (self.cursor.col, self.cursor.style);
        let to = col.saturating_add(n).min(self.cols);
        self.lines[self.cursor.row].clear(col, to, style);
    }

    fn insert_blank_lines(&mut self, n: usize) {
        self.heard = true;
        if (self.top..self.bottom).contains(&self.cursor.row) {
            self.shift_down(self.cursor.row, n);
            self.goto_col(0);
        }
    }

    fn delete_lines(&mut self, n: usize) {
        self.heard = true;
        let row = self.cursor.row;
        if (self.top..self.bottom).contains(&row) {
            // Deleted, not scrolled away, so never kept.
            let n = n.min(self.bottom - row);
            for line in &mut self.lines[row..row + n] {
                *line = Row::new(self.cols, self.cursor.style);
            }
            self.lines[row..self.bottom].rotate_left(n);
            if row > 0 {
                self.lines[row - 1].wrapped = false;
            }
            self.goto_col(0);
        }
    }

    fn scroll_up(&mut self, n: usize) {
        self.heard = true;
        self.shift_up(self.top, n);
    }

    fn scroll_down(&mut self, n: usize) {
        self.heard = true;
        self.shift_down(self.top, n);
    }

    fn clear_line(&mut self, mode: LineClearMode) {
        self.heard = true;
        if matches!(mode, LineClearMode::Right) && self.cursor.wrap_next {
            // The row is just full: nothing is right of the cursor yet, and what
            // it seems to be on is the last character written.
            return;
        }
        let (col, cols, style) = (self.cursor.col, self.cols, self.cursor.style);
        let line = &mut self.lines[self.cursor.row];
        match mode {
            LineClearMode::Right => line.clear(col, cols, style),
            LineClearMode::Left => return line.clear(0, col + 1, style),
            LineClearMode::All => line.clear(0, cols, style),
        }
        line.wrapped = false;
    }

    fn clear_screen(&mut self, mode: ClearMode) {
        self.heard = true;
        let row = self.cursor.row;
        let rows = match mode {
            ClearMode::Below => {
                self.clear_line(LineClearMode::Right);
                row + 1..self.rows
            }
            ClearMode::Above => {
                self.clear_line(LineClearMode::Left);
                0..row
            }
            ClearMode::All => 0..self.rows,
            ClearMode::Saved => {
                self.gone += self.history.len();
                return self.history.clear();
            }
        };
        for line in &mut self.lines[rows] {
            *line = Row::new(self.cols, self.cursor.style);
        }
    }

    fn substitute(&mut self) {
        self.write('\u{fffd}');
    }

    fn decaln(&mut self) {
        for c in self.lines.iter_mut().flat_map(|l| &mut l.cells) {
            *c = Cell {
                c: 'E',
                ..Cell::default()
            };
        }
        (self.top, self.bottom) = (0, self.rows);
        self.place(0, 0);
    }

    fn set_scrolling_region(&mut self, top: usize, bottom: Option<usize>) {
        let bottom = bottom.unwrap_or(self.rows).min(self.rows);
        let top = top.max(1) - 1;
        // One row can't scroll.
        if top + 1 < bottom {
            (self.top, self.bottom) = (top, bottom);
            self.goto(0, 0);
        }
    }

    fn reset_state(&mut self) {
        let mut new = Screen::new(self.rows, self.cols, self.max_history);
        new.gone = self.top_line();
        new.foreground = self.foreground;
        new.background = self.background;
        new.replies = std::mem::take(&mut self.replies);
        new.heard = true;
        *self = new;
    }

    // ---- looks -------------------------------------------------------------------------

    fn terminal_attribute(&mut self, attr: Attr) {
        self.heard = true;
        let s = self.cursor.style;
        const LINE: Modifier = Modifier::UNDERLINED;
        const BLINK: Modifier = Modifier::SLOW_BLINK.union(Modifier::RAPID_BLINK);
        // Taken out rather than switched off, so a plain cell stays plain.
        let without = |m: Modifier| Style {
            add_modifier: s.add_modifier.difference(m),
            ..s
        };
        self.cursor.style = match attr {
            Attr::Reset => Style::new(),
            Attr::Bold => s.add_modifier(Modifier::BOLD),
            Attr::Dim => s.add_modifier(Modifier::DIM),
            Attr::Italic => s.add_modifier(Modifier::ITALIC),
            Attr::Underline
            | Attr::DoubleUnderline
            | Attr::Undercurl
            | Attr::DottedUnderline
            | Attr::DashedUnderline => s.add_modifier(LINE),
            Attr::BlinkSlow => s.add_modifier(Modifier::SLOW_BLINK),
            Attr::BlinkFast => s.add_modifier(Modifier::RAPID_BLINK),
            Attr::Reverse => s.add_modifier(Modifier::REVERSED),
            Attr::Hidden => s.add_modifier(Modifier::HIDDEN),
            Attr::Strike => s.add_modifier(Modifier::CROSSED_OUT),
            Attr::CancelBold => without(Modifier::BOLD),
            Attr::CancelBoldDim => without(Modifier::BOLD | Modifier::DIM),
            Attr::CancelItalic => without(Modifier::ITALIC),
            Attr::CancelUnderline => without(LINE),
            Attr::CancelBlink => without(BLINK),
            Attr::CancelReverse => without(Modifier::REVERSED),
            Attr::CancelHidden => without(Modifier::HIDDEN),
            Attr::CancelStrike => without(Modifier::CROSSED_OUT),
            Attr::Foreground(c) => Style { fg: color(c), ..s },
            Attr::Background(c) => Style { bg: color(c), ..s },
            Attr::UnderlineColor(c) => Style {
                underline_color: c.and_then(color),
                ..s
            },
        };
    }

    fn set_active_charset(&mut self, i: CharsetIndex) {
        self.cursor.active = i as usize;
    }

    fn configure_charset(&mut self, i: CharsetIndex, set: StandardCharset) {
        self.cursor.charsets[i as usize] = set;
    }

    // ---- modes ---------------------------------------------------------------------------

    fn set_mode(&mut self, mode: Mode) {
        match mode {
            Mode::Named(NamedMode::Insert) => self.modes.insert = true,
            Mode::Named(NamedMode::LineFeedNewLine) => self.modes.newline = true,
            Mode::Unknown(_) => {}
        }
    }

    fn unset_mode(&mut self, mode: Mode) {
        match mode {
            Mode::Named(NamedMode::Insert) => self.modes.insert = false,
            Mode::Named(NamedMode::LineFeedNewLine) => self.modes.newline = false,
            Mode::Unknown(_) => {}
        }
    }

    fn set_private_mode(&mut self, mode: PrivateMode) {
        self.private_mode(mode, true);
    }

    fn unset_private_mode(&mut self, mode: PrivateMode) {
        self.private_mode(mode, false);
    }

    fn set_keypad_application_mode(&mut self) {
        self.modes.app_keypad = true;
    }

    fn unset_keypad_application_mode(&mut self) {
        self.modes.app_keypad = false;
    }

    // ---- questions -------------------------------------------------------------------------

    fn identify_terminal(&mut self, kind: Option<char>) {
        match kind {
            // A VT220 with colour.
            None => self.reply("\x1b[?62;22c"),
            Some('>') => self.reply("\x1b[>1;1;0c"),
            _ => {}
        }
    }

    fn device_status(&mut self, what: usize) {
        match what {
            5 => self.reply("\x1b[0n"),
            6 => {
                let top = if self.cursor.origin { self.top } else { 0 };
                let (row, col) = (self.cursor.row.saturating_sub(top) + 1, self.cursor.col + 1);
                self.reply(&format!("\x1b[{row};{col}R"));
            }
            _ => {}
        }
    }

    fn report_mode(&mut self, mode: Mode) {
        let (n, state) = match mode {
            Mode::Named(NamedMode::Insert) => (4, 2 - u8::from(self.modes.insert)),
            Mode::Named(NamedMode::LineFeedNewLine) => (20, 2 - u8::from(self.modes.newline)),
            Mode::Unknown(n) => (n, 0),
        };
        self.reply(&format!("\x1b[{n};{state}$y"));
    }

    fn report_private_mode(&mut self, mode: PrivateMode) {
        // 1 is on, 2 off, 0 unknown.
        let (n, state) = match mode {
            PrivateMode::Named(m) => (m as u16, self.private_mode_is_on(m).map_or(0, |on| 2 - u8::from(on))),
            PrivateMode::Unknown(n) => (n, 0),
        };
        self.reply(&format!("\x1b[?{n};{state}$y"));
    }

    fn text_area_size_chars(&mut self) {
        self.reply(&format!("\x1b[8;{};{}t", self.rows, self.cols));
    }

    fn dynamic_color_sequence(&mut self, prefix: String, index: usize, end: &str) {
        let known = match index {
            256 => self.foreground,
            257 => self.background,
            _ => None,
        };
        if let Some((r, g, b)) = known {
            self.reply(&format!(
                "\x1b]{prefix};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}{end}"
            ));
        }
    }
}

/// How many bytes at the end of `bytes` start a character whose rest is missing.
fn unfinished(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(3) {
        let b = bytes[bytes.len() - back];
        let needs = match b {
            0x80..=0xbf => continue,
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => return 0,
        };
        return if needs > back { back } else { 0 };
    }
    0
}

/// A [`Screen`] and the parser that feeds it.
pub struct Emulator {
    pub screen: Screen,
    parser: Processor,
    /// The start of a character whose other bytes haven't come yet.
    held: Vec<u8>,
    /// Bytes since the screen last changed.
    quiet: usize,
}

impl Emulator {
    pub fn new(rows: usize, cols: usize) -> Emulator {
        Emulator::with_history(rows, cols, HISTORY)
    }

    pub fn with_history(rows: usize, cols: usize, history: usize) -> Emulator {
        Emulator {
            screen: Screen::new(rows, cols, history),
            parser: Processor::new(),
            held: Vec::new(),
            quiet: 0,
        }
    }

    /// Takes what the program printed, in pieces of any size.
    pub fn feed(&mut self, bytes: &[u8]) {
        // Whole characters only: vte 0.15.0 can lose bytes after a split one.
        let mut bytes = std::borrow::Cow::Borrowed(bytes);
        if !self.held.is_empty() {
            let mut all = std::mem::take(&mut self.held);
            all.extend_from_slice(&bytes);
            bytes = all.into();
        }
        let whole = bytes.len() - unfinished(&bytes);
        self.held = bytes[whole..].to_vec();
        for piece in bytes[..whole].chunks(64 * 1024) {
            self.screen.heard = false;
            self.parser.advance(&mut self.screen, piece);
            // An update held back is vte's to limit, and has an end.
            if self.screen.heard || self.parser.sync_timeout().pending_timeout() {
                self.quiet = 0;
                continue;
            }
            self.quiet += piece.len();
            if self.quiet > MAX_QUIET {
                self.parser = Processor::new();
                self.quiet = 0;
            }
        }
    }

    pub fn resize(&mut self, rows: usize, cols: usize) {
        self.screen.resize(rows, cols);
    }

    /// Answers for the program's input: where the cursor is, and so on.
    pub fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.screen.replies)
    }

    /// When to call [`Emulator::finish_update`], if the program started an
    /// update that should show all at once and hasn't ended it.
    pub fn deadline(&self) -> Option<Instant> {
        self.parser.sync_timeout().sync_timeout()
    }

    /// Shows an update that was held back for too long.
    pub fn finish_update(&mut self) {
        self.parser.stop_sync(&mut self.screen);
    }
}
