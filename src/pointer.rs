//! What the mouse style adds around the pointer: problems shown when it rests
//! on one, and the right-click menu.

use std::time::{Duration, Instant};

use ratatui_core::layout::{Position, Rect};

use crate::document::Diagnostic;
use crate::editor::{Editor, Mode};
use crate::ide::StyledLine;
use crate::keys::{self, ctrl};
use crate::mouse::Spot;

/// How long the pointer rests on a problem before it shows.
const REST: Duration = Duration::from_millis(300);

/// The problems under the pointer, shown beside it.
#[derive(Debug, Clone)]
pub(crate) struct Hover {
    pub at: Position,
    pub lines: Vec<StyledLine>,
    pub scroll: usize,
    diags: Vec<Diagnostic>,
    /// Instead of problems, what a plugin says about a word.
    word: Option<(Word, String)>,
}

/// A word on screen: its window, and its first and last char.
pub(crate) type Word = (u32, usize, usize);

/// The right-click menu.
#[derive(Debug, Clone)]
pub(crate) struct Context {
    /// Where it opens; at the cursor when a key opened it.
    pub at: Option<Position>,
    pub selected: usize,
}

/// Its items: what they say, the key shown beside, and the key they press.
pub(crate) const ITEMS: &[(&str, &str, char)] = &[
    ("Undo", "Ctrl-Z", ctrl('z')),
    ("Redo", "Ctrl-Y", ctrl('y')),
    ("Cut", "Ctrl-X", ctrl('x')),
    ("Copy", "Ctrl-C", ctrl('c')),
    ("Paste", "Ctrl-V", ctrl('v')),
    ("Select all", "Ctrl-A", ctrl('a')),
    ("Go to definition", "F12", '\u{e02b}'),
    ("Find references", "Shift-F12", '\u{e03b}'),
    ("Rename", "F2", '\u{e021}'),
    ("Save", "Ctrl-S", ctrl('s')),
];

impl Editor {
    /// Every problem at a place on screen: on its underlined text or its sign.
    fn problems_at(&mut self, at: Position) -> Vec<Diagnostic> {
        let Some((rect, Spot::Text { window, gutter })) = self.mouse.spot_at(at) else {
            return Vec::new();
        };
        if self.explore.is_some() && window == self.windows.focused() {
            return Vec::new();
        }
        let find = |ed: &mut Editor| {
            let row = (ed.without_prediction(at).y - rect.y) as usize;
            let Some(line) = ed.line_at_row(row) else {
                return Vec::new();
            };
            let (start, end) = (ed.doc.line_start(line), ed.line_end(line));
            let x = at.x - rect.x;
            let on_sign = x < gutter.min(2) && ed.opts.signcolumn != "no";
            let pos = if x >= gutter {
                let col = ed.display_col_at(row, (x - gutter) as usize);
                // One cell past the end: a problem there is on the line's end.
                let width = ed.display_col(line, end - start);
                col.filter(|c| *c <= width)
                    .map(|c| start + ed.col_for_display(line, c, end - start))
            } else {
                None
            };
            ed.doc
                .diagnostics
                .iter()
                .filter(|d| {
                    let (s, e) = d.shown(&ed.doc);
                    (on_sign && d.start <= end && d.end.max(d.start + 1) > start)
                        || pos.is_some_and(|p| s <= p && p < e)
                })
                .cloned()
                .collect()
        };
        if window == self.windows.focused() {
            find(self)
        } else {
            self.with_window(window, find).unwrap_or_default()
        }
    }

    /// The word at a place on screen, while a plugin has something to say about words,
    /// and the line and column that is.
    fn word_at(&mut self, at: Position) -> Option<(Word, (usize, usize))> {
        self.plugins.wants_hover()?;
        let (rect, Spot::Text { window, gutter }) = self.mouse.spot_at(at)? else {
            return None;
        };
        let focused = window == self.windows.focused();
        if at.x < rect.x + gutter || self.explore.is_some() && focused {
            return None;
        }
        let find = |ed: &mut Editor| {
            let row = (ed.without_prediction(at).y - rect.y) as usize;
            let line = ed.line_at_row(row)?;
            let start = ed.doc.line_start(line);
            let len = ed.line_end(line) - start;
            let col = ed.display_col_at(row, (at.x - rect.x - gutter) as usize)?;
            if col >= ed.display_col(line, len) {
                return None;
            }
            let col = ed.col_for_display(line, col, len);
            let c = ed.doc.text.get_char(start + col)?;
            let (from, to) = ed.word_around(start + col);
            (c.is_alphanumeric() || c == '_').then_some(((window, from, to), (line, col)))
        };
        if focused {
            find(self)
        } else {
            self.with_window(window, find)?
        }
    }

    /// The pointer moved with no button held. Returns whether that changed
    /// anything on screen.
    pub fn pointer_moved(&mut self, at: Position) -> bool {
        if self.lsp.trust.pending.is_some() {
            return false;
        }
        if self.pass_motion(at) || !self.gui() {
            return false;
        }
        self.mouse.rest = None;
        self.mouse.asked = None;
        let spot = self.mouse.spot_at(at);
        if let Some(menu) = &mut self.mouse.context {
            let row = match spot {
                Some((rect, Spot::Context)) => (at.y - rect.y) as usize,
                _ => return false,
            };
            return std::mem::replace(&mut menu.selected, row) != row;
        }
        if self.mouse.hover.is_some() && matches!(self.mouse.spot_at(at), Some((_, Spot::Hover))) {
            return false;
        }
        let here = self.problems_at(at);
        let word = if here.is_empty() { self.word_at(at) } else { None };
        let word = word.map(|(w, _)| w);
        let same = |h: &Hover| h.diags == here && h.word.as_ref().map(|(w, _)| *w) == word;
        if self.mouse.hover.as_ref().is_some_and(same) {
            return false;
        }
        let busy = self.mouse.dragging()
            || self.ide.menu.is_some()
            || self.ide.completion.is_some()
            || self.confirm.is_some()
            || matches!(self.mode, Mode::CmdLine { .. });
        if (!here.is_empty() || word.is_some()) && !busy {
            self.mouse.rest = Some((at, Instant::now() + REST));
        }
        self.mouse.hover.take().is_some()
    }

    /// Shows the problems under the pointer once it has rested there.
    pub(crate) fn pointer_rested(&mut self) {
        let Some((at, due)) = self.mouse.rest else { return };
        if due > Instant::now() {
            return;
        }
        self.mouse.rest = None;
        let diags = self.problems_at(at);
        if !diags.is_empty() {
            self.mouse.hover = Some(Hover {
                at,
                lines: self.diagnostic_lines(&diags),
                scroll: 0,
                diags,
                word: None,
            });
        } else if let Some((word, (line, col))) = self.word_at(at) {
            self.mouse.asked = Some((at, word));
            if word.0 == self.windows.focused() {
                self.plugin_hover(line, col);
            } else {
                self.with_window(word.0, |ed| ed.plugin_hover(line, col));
            }
        }
    }

    /// Shows what a plugin says about the word it was asked about, unless the pointer
    /// has moved since.
    pub(crate) fn show_hover(&mut self, text: &str) {
        let Some((at, word)) = self.mouse.asked.take() else {
            return;
        };
        self.mouse.hover = Some(Hover {
            at,
            lines: self.plain_lines(text),
            scroll: 0,
            diags: Vec::new(),
            word: Some((word, text.to_string())),
        });
    }

    /// Plain text as lines for a popup.
    pub(crate) fn plain_lines(&self, text: &str) -> Vec<StyledLine> {
        let (style, width) = (self.popup_style(), self.popup_width());
        let lines = text.trim_end().lines();
        lines
            .flat_map(|l| crate::ide::wrap(vec![(l.to_string(), style)], width))
            .collect()
    }

    /// Ctrl-C with the pointer's popup up and nothing selected copies its text.
    pub(crate) fn copy_hover(&mut self) -> bool {
        if self.selection().is_some() || !self.gui() {
            return false;
        }
        let Some(h) = self.mouse.hover.take() else { return false };
        let mut text: Vec<&str> = h.diags.iter().map(|d| d.message.as_str()).collect();
        text.extend(h.word.as_ref().map(|(_, t)| t.as_str()));
        let reg = crate::registers::Register::new(text.join("\n"), crate::registers::RegKind::Char);
        self.regs.yank(Some('+'), reg);
        self.info("copied");
        true
    }

    pub(crate) fn open_context_menu(&mut self, at: Option<Position>) {
        self.pause_typing();
        self.ide.popup = None;
        self.mouse.close_pointer();
        self.mouse.context = Some(Context { at, selected: 0 });
    }

    /// Keys while the right-click menu is open.
    pub(crate) fn context_key(&mut self, c: char) {
        let Some(menu) = &mut self.mouse.context else { return };
        let n = ITEMS.len();
        match c {
            keys::DOWN | keys::TAB => menu.selected = (menu.selected + 1) % n,
            keys::UP | keys::S_TAB => menu.selected = (menu.selected + n - 1) % n,
            keys::ENTER => {
                let row = menu.selected;
                self.choose_context(row);
            }
            _ => self.mouse.context = None,
        }
    }

    pub(crate) fn choose_context(&mut self, row: usize) {
        self.mouse.context = None;
        if let Some((_, _, key)) = ITEMS.get(row) {
            self.gui_key(*key);
        }
    }
}

/// Where a box of this size goes for something at `at`: below it, or above
/// when only that has the room.
pub(crate) fn beside(area: Rect, at: Position, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let below = area.bottom().saturating_sub(at.y + 1);
    let above = at.y.saturating_sub(area.y);
    let up = below < height && above > below;
    let height = height.min(if up { above } else { below });
    let x = at.x.min(area.right() - width).max(area.x);
    let y = if up { at.y - height } else { at.y + 1 };
    Rect::new(x, y, width, height)
}
