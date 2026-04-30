//! What plugins draw over a file without changing it: signs, highlights and
//! virtual text. Each plugin's lists live in the file's [`Document`], keyed by
//! the plugin's index, and move with edits like diagnostics do.
//!
//! Signs and virtual text hang on a char position in their line. Deleting the
//! whole line, newline included, drops them; any other edit only moves them,
//! and they show on whichever line holds their position.
//!
//! [`Document`]: crate::document::Document

/// One plugin's decorations in one file. Styles are theme keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Decorations {
    /// Position in the line, text, style, and the plugin's own number for it.
    pub signs: Vec<(usize, String, String, u64)>,
    /// Char range, end excluded, never empty; style.
    pub highlights: Vec<(usize, usize, String)>,
    /// Position in the line, text, style.
    pub virtual_text: Vec<(usize, String, String)>,
}

impl Decorations {
    pub fn is_empty(&self) -> bool {
        self.signs.is_empty() && self.highlights.is_empty() && self.virtual_text.is_empty()
    }

    /// Text went in at `pos`, `n` chars long, its last line break `to_line`
    /// chars in (0 without one). A line's anchor where text goes in stays its
    /// line's start unless the text has a line break: then it starts after it.
    pub(crate) fn shift_insert(&mut self, pos: usize, n: usize, to_line: usize) {
        let anchor = |p: &mut usize| match (*p).cmp(&pos) {
            std::cmp::Ordering::Greater => *p += n,
            std::cmp::Ordering::Equal => *p += to_line,
            std::cmp::Ordering::Less => {}
        };
        for (p, ..) in &mut self.signs {
            anchor(p);
        }
        for (p, ..) in &mut self.virtual_text {
            anchor(p);
        }
        for (from, to, _) in &mut self.highlights {
            if *from >= pos {
                *from += n;
            }
            if *to > pos {
                *to += n;
            }
        }
    }

    /// `start..end` is about to go: drops what hangs on lines in it whole.
    /// `whole_line` tells, before the removal, whether a position's line goes.
    pub(crate) fn drop_lines(&mut self, whole_line: impl Fn(usize) -> bool) {
        self.signs.retain(|(p, ..)| !whole_line(*p));
        self.virtual_text.retain(|(p, ..)| !whole_line(*p));
    }

    /// `start..end` went: everything after moves back, what was in it moves
    /// to `start`, and highlights left empty go.
    pub(crate) fn shift_remove(&mut self, start: usize, end: usize) {
        let shift = |m: &mut usize| {
            if *m >= end {
                *m -= end - start;
            } else if *m > start {
                *m = start;
            }
        };
        for (p, ..) in &mut self.signs {
            shift(p);
        }
        for (p, ..) in &mut self.virtual_text {
            shift(p);
        }
        for (from, to, _) in &mut self.highlights {
            shift(from);
            shift(to);
        }
        self.highlights.retain(|(from, to, _)| from < to);
    }
}
