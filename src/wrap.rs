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

// A break can follow lookahead into a word. Keep the scanner position
// as well as the start of the next row, so tabs and indentation stay exact.
#[derive(Clone, Copy, Default)]
struct Resume {
    start: usize,
    from: usize,
    len: usize,
    col: usize,
    indent: usize,
    text_seen: bool,
    after_blank: bool,
}

#[derive(Default)]
pub(crate) struct Cache {
    key: (u64, u64, usize, usize, usize),
    stride: usize,
    points: Vec<Resume>,
}

const STRIDE: usize = 64;

impl Cache {
    fn record(&mut self, row: usize, state: Resume) {
        if row != (self.points.len() + 1) * self.stride {
            return;
        }
        self.points.push(state);
        // At most 512 checkpoints for one line, even in a one-column window.
        if self.points.len() == 512 {
            for i in 0..256 {
                self.points[i] = self.points[2 * i + 1];
            }
            self.points.truncate(256);
            self.stride *= 2;
        }
    }
}

#[cfg(test)]
fn pieces(chars: impl Iterator<Item = char>, width: usize, tabstop: usize) -> impl Iterator<Item = Piece> {
    scan(chars, width, tabstop, Resume::default()).map(|(p, _)| p)
}

/// Breaks a line for rows `width` wide. The last column stays free, for the cursor
/// after the end of a row; white space there goes past the edge.
fn scan(
    chars: impl Iterator<Item = char>,
    width: usize,
    tabstop: usize,
    state: Resume,
) -> impl Iterator<Item = (Piece, Resume)> {
    let mut chars = chars.peekable();
    let Resume {
        mut start,
        mut from,
        mut len,
        mut col,
        mut indent,
        mut text_seen,
        mut after_blank,
    } = state;
    // Where a word starts that could go on the next row.
    let mut word = None;
    let mut done = false;
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        let before = if start == 0 { 0 } else { indent };
        let room = width.saturating_sub(before + 1).max(1);
        while let Some(&c) = chars.peek() {
            let w = char_width(c, col, tabstop);
            let blank = c == ' ' || c == '\t';
            if blank {
                if !text_seen {
                    // Half the width is left for the text.
                    indent = (col + w).min(width / 2);
                }
            } else {
                // Wide chars are in scripts that have no blanks between words.
                if text_seen && len > start && (after_blank || w == 2) {
                    word = Some((len, col));
                }
                if col + w - from > room && len > start {
                    // Leave this char for the next row. The beginning of the
                    // word may already have been measured, so keep col and len.
                    let (end, to) = word.take().unwrap_or((len, col));
                    let row = Piece {
                        start,
                        end,
                        from,
                        to,
                        indent: before,
                        last: false,
                    };
                    (start, from) = (end, to);
                    return Some((
                        row,
                        Resume {
                            start,
                            from,
                            len,
                            col,
                            indent,
                            text_seen,
                            after_blank,
                        },
                    ));
                }
                text_seen = true;
            }
            chars.next();
            after_blank = blank;
            col += w;
            len += 1;
        }
        done = true;
        Some((
            Piece {
                start,
                end: len,
                from,
                to: col,
                indent: before,
                last: true,
            },
            Resume::default(),
        ))
    })
}

impl Editor {
    /// The columns lines are wrapped to, when they are.
    fn wrap_width(&self) -> Option<usize> {
        if !self.opts.wrap || self.view.width == 0 || self.live_diff().is_some() {
            return None;
        }
        // pieces reserves a cursor cell in addition to the requested text columns.
        let limit = self.opts.text_wrap_max_length;
        Some(if limit == 0 {
            self.view.width
        } else {
            self.view.width.min(limit.saturating_add(1))
        })
    }

    pub(crate) fn wraps(&self) -> bool {
        self.wrap_width().is_some()
    }

    /// Start at the last checkpoint at or before the requested row and char.
    /// Pass usize::MAX for the coordinate that doesn't matter to the caller.
    fn near(&self, line: usize, width: usize, row: usize, col: usize) -> impl Iterator<Item = (usize, Piece)> + '_ {
        let len = self.doc.line_len(line);
        let key = (self.doc.id, self.doc.version, line, width, self.opts.tabstop);
        let cacheable = len >= 4096;
        let (mut n, state) = if cacheable {
            let mut cache = self.wrap_cache.borrow_mut();
            if cache.key != key {
                cache.key = key;
                cache.points.clear();
                cache.stride = STRIDE;
            }
            let index = (row / cache.stride).min(cache.points.partition_point(|p| p.start <= col));
            (
                index * cache.stride,
                if index == 0 {
                    Resume::default()
                } else {
                    cache.points[index - 1]
                },
            )
        } else {
            (0, Resume::default())
        };
        let chars = self.doc.text.line(line).chars_at(state.len).take(len - state.len);
        scan(chars, width, self.opts.tabstop, state).map(move |(piece, next)| {
            let result = (n, piece);
            n += 1;
            if cacheable && !piece.last && n % STRIDE == 0 {
                let mut cache = self.wrap_cache.borrow_mut();
                if cache.key == key {
                    cache.record(n, next);
                }
            }
            result
        })
    }

    /// Clamp a row number without scanning beyond that row.
    fn row_at(&self, line: usize, width: usize, row: usize) -> (usize, Piece) {
        self.near(line, width, row, usize::MAX)
            .find(|(n, p)| *n == row || p.last)
            .unwrap()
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
            n => self.row_at(line, width, n).0,
        };
        Place { line, row }
    }

    /// During drawing, scroll_to_cursor has already clamped the top row.
    /// Counting the same wrapped rows again can scan a long line repeatedly.
    fn drawn_top(&self) -> Place {
        Place {
            line: self.view.top,
            row: self.view.skip,
        }
    }

    pub(crate) fn set_top(&mut self, to: Place) {
        self.view.top = to.line;
        self.view.skip = to.row;
    }

    /// The row a char is on, and the part of the line there.
    fn piece_at(&self, pos: usize, width: usize) -> (Place, Piece) {
        let line = self.doc.line_of(pos);
        let col = pos - self.doc.line_start(line);
        let (row, piece) = self
            .near(line, width, usize::MAX, col)
            .find(|(_, p)| p.last || col < p.end)
            .expect("every line has a last row");
        (Place { line, row }, piece)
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
                row = self.row_at(line, width, usize::MAX).0;
            }
            return Place { line, row: row - left };
        }
        loop {
            let end = self.row_at(line, width, row + left).0;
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
            let limit = most + a.row - rows;
            if limit == 0 {
                return Some(most);
            }
            rows += self.row_at(line, width, limit - 1).0 + 1;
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
        Some((at, self.row_at(at.line, width, at.row).1))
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
        let p = self.row_at(place.line, width, place.row).1;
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
        let row = self.rows_between(self.drawn_top(), place, self.view.height);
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
        let top = self.drawn_top();
        let (mut rows, mut parts) = (Vec::new(), Vec::new());
        let mut skip = top.row;
        for line in top.line..=self.last_line() {
            if rows.len() >= height {
                break;
            }
            for (_, p) in self
                .near(line, width, skip, usize::MAX)
                .skip_while(|(n, _)| *n < skip)
                .take(height - rows.len())
            {
                rows.push((Some(line), Kind::Same));
                parts.push(p);
            }
            skip = 0;
        }
        rows.resize(height, (None, Kind::End));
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
        let all: Vec<_> = pieces(chars.iter().copied(), width, 4).collect();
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
    fn first_rows_leave_the_rest_of_a_long_line_unread() {
        let mut read = 0;
        let chars = std::iter::repeat_n('a', 1_000_000).inspect(|_| read += 1);
        let rows: Vec<_> = pieces(chars, 81, 4).take(24).collect();
        assert_eq!(rows.last().unwrap().end, 24 * 80);
        assert_eq!(read, 24 * 80 + 1);
    }

    #[test]
    fn checkpoints_match_a_fresh_scan_after_edits_and_resizes() {
        let mut ed = Editor::new(crate::document::Document::empty());
        ed.doc.insert(0, &"  x yz界 abcdefghij\t".repeat(2500));
        for (width, tab) in [(2, 4), (19, 4), (19, 8), (19, 8)] {
            ed.opts.tabstop = tab;
            let expected: Vec<_> = pieces(ed.doc.text.chars(), width, tab).collect();
            assert_eq!(ed.row_at(0, width, usize::MAX).0, expected.len() - 1);
            assert!(ed.wrap_cache.borrow().points.len() < 512);
            for (i, p) in expected.iter().enumerate().step_by(127) {
                assert_eq!(ed.row_at(0, width, i), (i, *p));
                assert_eq!(ed.piece_at(p.start, width), (Place { line: 0, row: i }, *p));
            }
            if tab == 8 {
                ed.doc.insert(0, "changed ");
            }
        }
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
