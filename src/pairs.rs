//! Brackets and quotes in pairs: 'autopairs', which closes them as they are typed,
//! and the commands that put them around text (`ys`, Visual `S`), change them (`cs`)
//! or take them away (`ds`).

use crate::editor::Editor;
use crate::grammar::{Object, Op, Target};
use crate::ops::Region;
use crate::regex::is_word_char;
use crate::textobj;

/// What goes before and after a text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Around {
    pub open: String,
    pub close: String,
}

impl Around {
    /// What a typed char means. An opening bracket has a space inside, a closing one
    /// has none. A tag needs its name too: see [`Around::tag`].
    pub fn of(c: char) -> Option<Around> {
        let (open, close) = match c {
            '(' => ("( ", " )"),
            '[' => ("[ ", " ]"),
            '{' => ("{ ", " }"),
            ')' | 'b' => ("(", ")"),
            ']' => ("[", "]"),
            '}' | 'B' => ("{", "}"),
            '>' => ("<", ">"),
            c if c.is_alphanumeric() || c.is_whitespace() || c.is_control() || crate::keys::is_special(c) => {
                return None;
            }
            c => return Some(Around::same(c)),
        };
        Some(Around {
            open: open.into(),
            close: close.into(),
        })
    }

    fn same(c: char) -> Around {
        Around {
            open: c.into(),
            close: c.into(),
        }
    }

    /// The tag `inside`, which may have attributes: `a href="x"`.
    pub fn tag(inside: &str) -> Option<Around> {
        let name = inside.split_whitespace().next()?;
        Some(Around {
            open: format!("<{}>", inside.trim()),
            close: format!("</{name}>"),
        })
    }
}

/// The char that closes `c`, for 'autopairs'.
fn closing(c: char) -> Option<char> {
    Some(match c {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '"' | '\'' | '`' => c,
        _ => return None,
    })
}

impl Editor {
    fn char_before(&self) -> Option<char> {
        self.cursor.checked_sub(1).and_then(|p| self.doc.char_at(p))
    }

    /// 'autopairs' for a char being typed: steps over a closing one that is there, or
    /// types both halves. Returns `false` when it is to be typed as usual.
    pub(crate) fn type_pair(&mut self, c: char) -> bool {
        if !self.opts.autopairs {
            return false;
        }
        let (before, after) = (self.char_before(), self.doc.char_at(self.cursor));
        let escaped = before == Some('\\');
        if after == Some(c) && !escaped && matches!(c, ')' | ']' | '}' | '"' | '\'' | '`') {
            self.set_cursor(self.cursor + 1);
            self.auto_indent_line = None;
            return true;
        }
        let Some(close) = closing(c) else { return false };
        if escaped || after.is_some_and(char::is_alphanumeric) || after == Some('_') {
            return false;
        }
        if close == c {
            let start = self.doc.line_start(self.line());
            let line = self.doc.text.slice(start..self.cursor);
            let mut skip = false;
            let open = line.chars().filter(|&ch| {
                let counts = ch == c && !skip;
                skip = ch == '\\' && !skip;
                counts
            });
            // It ends the text that is open, or is an apostrophe, a lifetime or the
            // third of three.
            let lifetime = c == '\'' && self.language.as_deref() == Some("rust") && matches!(before, Some('&' | '<'));
            if open.count() % 2 == 1 || lifetime || before.is_some_and(|b| is_word_char(b) || b == c) {
                return false;
            }
        }
        self.type_text(&c.to_string());
        self.doc.insert(self.cursor, &close.to_string());
        true
    }

    /// Backspace between the halves of an empty pair takes both.
    pub(crate) fn delete_pair(&mut self) -> bool {
        let (before, after) = (self.char_before(), self.doc.char_at(self.cursor));
        let empty = self.opts.autopairs && after.is_some() && before.and_then(closing) == after;
        if empty {
            self.doc.remove(self.cursor - 1, self.cursor + 1);
            self.set_cursor(self.cursor - 1);
        }
        empty
    }

    /// The mouse style: a bracket or quote typed with text selected goes around it, and
    /// the text stays selected.
    pub(crate) fn wrap_selection(&mut self, c: char) -> bool {
        let Some(close) = closing(c).filter(|_| self.opts.autopairs) else {
            return false;
        };
        let Some((start, end)) = self.selection() else {
            return false;
        };
        let backward = self.cursor == start;
        self.new_step();
        self.doc.insert(end, &close.to_string());
        self.doc.insert(start, &c.to_string());
        let (start, end) = (start + 1, end + 1);
        if backward {
            self.select_range(end, start);
        } else {
            self.select_range(start, end);
        }
        self.new_step();
        true
    }

    // ---- around text -----------------------------------------------------------

    /// `ys`: puts `around` around what the target covers.
    pub(crate) fn wrap_target(&mut self, target: &Target, count: Option<usize>, around: &Around) {
        let n = count.unwrap_or(1).max(1);
        let region = match target {
            Target::Lines => {
                let first = self.line();
                let last = (first + n - 1).min(self.last_line());
                if first == last {
                    let start = self.doc.line_start(first) + self.indent_of(first).chars().count();
                    Some(Region::Chars(start, self.line_end(first)))
                } else {
                    Some(Region::Lines(first, last))
                }
            }
            Target::Object(obj) => self.object_region(*obj, n),
            Target::Match { forward } => self.search_match(*forward, false).map(|(s, e)| Region::Chars(s, e)),
            Target::Motion(m) => self
                .eval_motion(m, count, Some(Op::Yank))
                .map(|d| self.motion_region(d)),
        };
        let region = match region {
            // Not the white space after it: `ysw)` and `ysaw)` are for the word.
            Some(Region::Chars(s, mut e)) => {
                while e > s && self.doc.text.char(e - 1).is_whitespace() {
                    e -= 1;
                }
                Region::Chars(s, e)
            }
            Some(r) => r,
            None => return self.fail(),
        };
        self.wrap_region(region, around);
    }

    /// Puts `around` around a region, whole lines getting it on lines of its own.
    pub(crate) fn wrap_region(&mut self, region: Region, around: &Around) {
        self.doc.begin(self.cursor);
        match region {
            Region::Chars(s, mut e) => {
                if e > s && self.doc.char_at(e - 1) == Some('\n') {
                    e -= 1;
                }
                self.doc.insert(e, &around.close);
                self.doc.insert(s, &around.open);
                self.set_cursor(s);
            }
            Region::Lines(first, last) => {
                let indent = self.indent_of(first);
                let (open, close) = (around.open.trim(), around.close.trim());
                self.doc.insert(self.line_end(last), &format!("\n{indent}{close}"));
                self.doc
                    .insert(self.doc.line_start(first), &format!("{indent}{open}\n"));
                if open != close {
                    self.shift_lines(first + 1, last + 1, true, 1, false);
                }
                self.goto_first_non_blank(first);
            }
            Region::Block { first, last, .. } => {
                for line in (first..=last).rev() {
                    let (s, e, _) = self.block_cols(line, region);
                    if e > s {
                        self.doc.insert(e, &around.close);
                        self.doc.insert(s, &around.open);
                        self.set_cursor(s);
                    }
                }
            }
        }
    }

    /// Where the pair `what` around the cursor starts and ends, outside and inside. An
    /// opening bracket takes the spaces inside along.
    fn pair_around(&self, what: char, count: usize) -> Option<[usize; 4]> {
        let kind = match what {
            ')' | 'b' => '(',
            ']' => '[',
            '}' | 'B' => '{',
            '>' => '<',
            c => c,
        };
        let select = |inner| {
            let object = Object {
                kind,
                inner,
                plugin: false,
            };
            textobj::select(&self.doc, self.cursor, object, count)
        };
        let [start, mut from, mut to, end] = match kind {
            '(' | '[' | '{' | '<' => {
                let r = select(false)?;
                [r.start, r.start + 1, r.end - 1, r.end]
            }
            't' => {
                let (out, inside) = (select(false)?, select(true)?);
                [out.start, inside.start, inside.end, out.end]
            }
            c if c.is_alphanumeric() => return None,
            c => {
                let r = textobj::quote(&self.doc, self.cursor, c, true)?;
                [r.start - 1, r.start, r.end, r.end + 1]
            }
        };
        if matches!(what, '(' | '[' | '{') {
            let blank = |p: usize| matches!(self.doc.char_at(p), Some(' ' | '\t'));
            while from < to && blank(from) {
                from += 1;
            }
            while to > from && blank(to - 1) {
                to -= 1;
            }
        }
        Some([start, from, to, end])
    }

    /// `ds` and, with something to put there, `cs`.
    pub(crate) fn replace_pair(&mut self, what: char, count: usize, around: Option<&Around>) {
        let Some([start, from, to, end]) = self.pair_around(what, count) else {
            return self.fail();
        };
        let (open, close) = around.map_or(("", ""), |a| (&a.open, &a.close));
        self.doc.begin(self.cursor);
        self.doc.replace(to, end, close);
        self.doc.replace(start, from, open);
        self.set_cursor(start);
    }
}
