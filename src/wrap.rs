//! Where things are on screen, in rows: a line is one row, or with 'wrap' as many as
//! it needs, broken between words. Everything that scrolls or finds a place in the
//! window goes by the [`Place`]s here. The side-by-side view has rows of its own
//! (see `diff.rs`) and doesn't wrap.

use crate::diff::{Kind, RowLine};
use crate::editor::{Editor, char_width};
use crate::grammar::Motion;

/// A row of the text: which line, and which of that line's rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub(crate) struct Place {
    pub line: usize,
    pub row: usize,
}

/// The part of a line on one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Piece {
    /// Its chars, `start..end` in the line.
    pub start: usize,
    pub end: usize,
    /// The display columns of these, as if the line were not wrapped.
    pub from: usize,
    pub to: usize,
    /// Blank columns before it.
    pub indent: usize,
    pub last: bool,
}

/// Breaks a line for rows `width` wide. The last column stays free, for the cursor
/// after the end of a row; white space there goes past the edge.
pub(crate) fn pieces(chars: impl Iterator<Item = char>, width: usize, tabstop: usize) -> Vec<Piece> {
    let blank = |c: char| c == ' ' || c == '\t';
    let mut out: Vec<Piece> = Vec::new();
    let (mut start, mut from) = (0, 0);
    // Where a word starts that could go on the next row.
    let mut word = None;
    let (mut col, mut len) = (0, 0);
    let mut indent = 0;
    let (mut text_seen, mut after_blank) = (false, false);
    for (i, c) in chars.enumerate() {
        let w = char_width(c, col, tabstop);
        if blank(c) {
            if !text_seen {
                // Of the line. Half the width is left for the text.
                indent = (col + w).min(width / 2);
            }
        } else {
            // Wide chars are in scripts that have no blanks between words.
            if text_seen && i > start && (after_blank || w == 2) {
                word = Some((i, col));
            }
            text_seen = true;
            loop {
                let before = if out.is_empty() { 0 } else { indent };
                let room = width.saturating_sub(before + 1).max(1);
                if col + w - from <= room || i == start {
                    break;
                }
                let (next, at) = word.take().unwrap_or((i, col));
                out.push(Piece {
                    start,
                    end: next,
                    from,
                    to: at,
                    indent: before,
                    last: false,
                });
                (start, from) = (next, at);
            }
        }
        after_blank = blank(c);
        col += w;
        len = i + 1;
    }
    out.push(Piece {
        start,
        end: len,
        from,
        to: col,
        indent: if out.is_empty() { 0 } else { indent },
        last: true,
    });
    out
}

impl Editor {
    /// The columns lines are wrapped to, when they are.
    fn wrap_width(&self) -> Option<usize> {
        (self.opts.wrap && self.view.width > 0 && self.live_diff().is_none()).then_some(self.view.width)
    }

    pub(crate) fn wraps(&self) -> bool {
        self.wrap_width().is_some()
    }

    fn pieces_of(&self, line: usize, width: usize) -> Vec<Piece> {
        let chars = self.doc.text.line(line).chars().take(self.doc.line_len(line));
        pieces(chars, width, self.opts.tabstop)
    }

    /// The row at the top of the window.
    pub(crate) fn top(&self) -> Place {
        let Some(width) = self.wrap_width() else {
            return Place {
                line: self.view.top,
                row: 0,
            };
        };
        let line = self.view.top.min(self.last_line());
        let row = match self.view.skip {
            0 => 0,
            n => n.min(self.pieces_of(line, width).len() - 1),
        };
        Place { line, row }
    }

    pub(crate) fn set_top(&mut self, to: Place) {
        self.view.top = to.line;
        self.view.skip = to.row;
    }

    /// The row a char is on, and the part of the line there.
    fn piece_at(&self, pos: usize, width: usize) -> (Place, Piece) {
        let line = self.doc.line_of(pos);
        let col = pos - self.doc.line_start(line);
        let all = self.pieces_of(line, width);
        let row = all.partition_point(|p| p.start <= col).saturating_sub(1);
        (Place { line, row }, all[row])
    }

    pub(crate) fn place_of(&self, pos: usize) -> Place {
        match self.wrap_width() {
            Some(width) => self.piece_at(pos, width).0,
            None => Place {
                line: self.doc.line_of(pos),
                row: 0,
            },
        }
    }

    /// `by` rows from a place, or as many as there are.
    pub(crate) fn step(&self, from: Place, by: isize) -> Place {
        let last = self.last_line();
        let Some(width) = self.wrap_width() else {
            return Place {
                line: from.line.saturating_add_signed(by).min(last),
                row: 0,
            };
        };
        let Place { mut line, mut row } = from;
        let mut left = by.unsigned_abs();
        if by < 0 {
            while left > row {
                if line == 0 {
                    return Place::default();
                }
                left -= row + 1;
                line -= 1;
                row = self.pieces_of(line, width).len() - 1;
            }
            return Place { line, row: row - left };
        }
        loop {
            let end = self.pieces_of(line, width).len() - 1;
            if row + left <= end || line == last {
                return Place {
                    line,
                    row: row.saturating_add(left).min(end),
                };
            }
            left -= end - row + 1;
            line += 1;
            row = 0;
        }
    }

    /// Rows from `a` down to `b`, or `most` when there are more; `None` when `b` is above.
    pub(crate) fn rows_between(&self, a: Place, b: Place, most: usize) -> Option<usize> {
        if b < a {
            return None;
        }
        let Some(width) = self.wrap_width() else {
            return Some((b.line - a.line).min(most));
        };
        let mut rows = 0;
        for line in a.line..b.line {
            rows += self.pieces_of(line, width).len();
            if rows >= most + a.row {
                return Some(most);
            }
        }
        Some((rows + b.row - a.row).min(most))
    }

    /// The row and part of a line at a row of the window, unless past the end.
    fn piece_at_row(&self, row: usize, width: usize) -> Option<(Place, Piece)> {
        let top = self.top();
        let at = self.step(top, row as isize);
        if self.rows_between(top, at, row)? < row {
            return None;
        }
        Some((at, self.pieces_of(at.line, width)[at.row]))
    }

    pub(crate) fn wrapped_line_at_row(&self, row: usize) -> Option<usize> {
        Some(self.piece_at_row(row, self.wrap_width()?)?.0.line)
    }

    /// The display column in its line of what is `x` columns into a row. `None` before
    /// or after the text of a row that isn't the line's last.
    pub(crate) fn display_col_at(&self, row: usize, x: usize) -> Option<usize> {
        let Some(width) = self.wrap_width() else {
            return Some(self.view.left + x);
        };
        let (_, p) = self.piece_at_row(row, width)?;
        let col = p.from + x.checked_sub(p.indent)?;
        (p.last || col < p.to).then_some(col)
    }

    /// The char `x` columns into the row at `place`, or the nearest on it.
    fn pos_in(&self, place: Place, x: usize, width: usize) -> usize {
        let all = self.pieces_of(place.line, width);
        let p = all[place.row.min(all.len() - 1)];
        let most = if p.last { self.max_col(place.line) } else { p.end - 1 };
        let col = p.from.saturating_add(x.saturating_sub(p.indent));
        self.doc.line_start(place.line) + self.col_for_display(place.line, col, most).max(p.start.min(most))
    }

    /// The char nearest to a place `row` rows from the top, which can be outside of
    /// the window. `None` when lines don't wrap.
    pub(crate) fn wrapped_pos_at(&self, row: isize, x: usize) -> Option<usize> {
        let width = self.wrap_width()?;
        Some(self.pos_in(self.step(self.top(), row), x, width))
    }

    /// Where a char is in the window: its row, `None` above it, and its column.
    pub(crate) fn on_screen(&self, pos: usize, display_col: usize) -> (Option<usize>, usize) {
        let Some(width) = self.wrap_width() else {
            let row = self.row_of_line(self.doc.line_of(pos));
            return (row, display_col.saturating_sub(self.view.left));
        };
        let (place, p) = self.piece_at(pos, width);
        let x = p.indent + display_col.saturating_sub(p.from);
        let row = self.rows_between(self.top(), place, self.view.height);
        (row, x.min(width - 1))
    }

    /// The column on screen that moving by rows keeps to.
    fn screen_x(&self, width: usize) -> usize {
        match self.want_x {
            Some((pos, x)) if pos == self.cursor => x,
            _ if self.want_col == usize::MAX => usize::MAX,
            _ => {
                let p = self.piece_at(self.cursor, width).1;
                p.indent + self.cursor_display_col().saturating_sub(p.from)
            }
        }
    }

    /// Moves the cursor to a row, at the remembered column.
    pub(crate) fn goto_place(&mut self, to: Place) {
        let Some(width) = self.wrap_width() else {
            return self.goto_line(to.line);
        };
        let x = self.screen_x(width);
        let at_end = self.want_col == usize::MAX;
        self.set_cursor(self.pos_in(to, x, width));
        self.want_x = Some((self.cursor, x));
        if at_end {
            self.want_col = usize::MAX;
        }
    }

    /// Where `gj` and `gk` go, and the column they keep to. `None` when lines don't
    /// wrap, or there is no row there.
    pub(crate) fn row_dest(&self, by: isize) -> Option<(usize, usize)> {
        let width = self.wrap_width()?;
        let from = self.place_of(self.cursor);
        let to = self.step(from, by);
        let x = self.screen_x(width);
        (to != from).then(|| (self.pos_in(to, x, width), x))
    }

    /// The start or end of the cursor's row, when that isn't the line's too.
    pub(crate) fn row_edge(&self, end: bool) -> Option<usize> {
        let (place, p) = self.piece_at(self.cursor, self.wrap_width()?);
        let ls = self.doc.line_start(place.line);
        if end {
            // Past it is the start of the next row.
            (!p.last).then(|| ls + p.end - 1)
        } else {
            (p.start > 0).then_some(ls + p.start)
        }
    }

    /// What to draw on each row of the window: the line, and the part of it. No parts
    /// when lines don't wrap.
    pub(crate) fn pieces_shown(&self, height: usize) -> (Vec<RowLine>, Vec<Piece>) {
        let Some(width) = self.wrap_width() else {
            return (self.rows_shown(height), Vec::new());
        };
        let top = self.top();
        let (mut rows, mut parts) = (Vec::new(), Vec::new());
        let mut skip = top.row;
        for line in top.line..=self.last_line() {
            if rows.len() >= height {
                break;
            }
            for p in self.pieces_of(line, width).into_iter().skip(skip) {
                rows.push((Some(line), Kind::Same));
                parts.push(p);
            }
            skip = 0;
        }
        rows.resize(height, (None, Kind::End));
        parts.truncate(height);
        (rows, parts)
    }

    /// The first and last line in view that start there, when lines wrap.
    pub(crate) fn wrapped_lines_in_view(&self) -> Option<(usize, usize)> {
        self.wrap_width()?;
        let top = self.top();
        let bottom = self.step(top, self.view.height.max(1) as isize - 1).line;
        let first = top.line + usize::from(top.row > 0);
        Some((first.min(bottom), bottom))
    }

    /// Where `H`, `M` or `L` goes instead when lines wrap and `pos`, the start of its line,
    /// is not in view, `margin` rows from the edges: a row that is, of that line if one is.
    pub(crate) fn wrapped_in_view(&self, pos: usize, margin: usize, motion: &Motion) -> Option<usize> {
        let width = self.wrap_width()?;
        let (top, at) = (self.top(), self.place_of(pos));
        let height = self.view.height.max(1);
        let margin = margin as isize;
        let first = if top == Place::default() {
            top
        } else {
            self.step(top, margin)
        };
        let bottom = self.step(top, height as isize - 1);
        let last = if self.step(bottom, 1) == bottom {
            bottom
        } else {
            self.step(top, height as isize - 1 - margin)
        };
        if (first..=last).contains(&at) {
            return None;
        }
        let wanted = match motion {
            Motion::ScreenTop => first,
            Motion::ScreenBottom => last,
            _ => self.wrapped_middle()?,
        };
        let to = if wanted.line == at.line {
            wanted
        } else {
            at.min(last).max(first)
        };
        Some(self.pos_in(to, 0, width))
    }

    /// The row in the middle of the window, when lines wrap.
    pub(crate) fn wrapped_middle(&self) -> Option<Place> {
        self.wrap_width()?;
        let top = self.top();
        let height = self.view.height.max(1) - 1;
        let bottom = self.step(top, height as isize);
        let rows = self.rows_between(top, bottom, height)?;
        Some(self.step(top, rows as isize / 2))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows of a line, continued ones with their indent, then `|`.
    fn rows(line: &str, width: usize) -> Vec<String> {
        let chars: Vec<char> = line.chars().collect();
        let all = pieces(chars.iter().copied(), width, 4);
        let mut next = (0, 0);
        for p in &all {
            assert_eq!((p.start, p.from), next, "nothing left out");
            next = (p.end, p.to);
        }
        assert_eq!(next.0, chars.len());
        assert!(all.iter().rev().skip(1).all(|p| !p.last) && all[all.len() - 1].last);
        let text = |p: &Piece| chars[p.start..p.end].iter().collect::<String>();
        all.iter()
            .map(|p| format!("{}{}|", " ".repeat(p.indent), text(p)))
            .collect()
    }

    #[test]
    fn between_words() {
        assert_eq!(rows("", 10), ["|"]);
        assert_eq!(rows("one two", 8), ["one two|"]);
        assert_eq!(rows("one two", 7), ["one |", "two|"]);
        assert_eq!(rows("one two three", 9), ["one two |", "three|"]);
        // White space at the end of a row stays there.
        assert_eq!(rows("one     two", 5), ["one     |", "two|"]);
        // The indent goes on, up to half the width.
        assert_eq!(rows("  one two", 7), ["  one |", "  two|"]);
        assert_eq!(
            rows("        one two", 6),
            ["        |", "   on|", "   e |", "   tw|", "   o|"]
        );
    }

    #[test]
    fn inside_long_words() {
        assert_eq!(rows("abcdefgh", 5), ["abcd|", "efgh|"]);
        assert_eq!(rows("a bcdefgh", 5), ["a |", "bcde|", "fgh|"]);
        assert_eq!(rows("日本語", 5), ["日本|", "語|"]);
        assert_eq!(rows("ab 日本語", 6), ["ab 日|", "本語|"]);
        // Too narrow for anything.
        assert_eq!(rows("日ab", 1), ["日|", "a|", "b|"]);
    }

    #[test]
    fn tabs_keep_their_width() {
        assert_eq!(rows("\ta b", 9), ["\ta b|"]);
        assert_eq!(rows("\ta bcd", 9), ["\ta |", "    bcd|"]);
    }
}
