//! `Ctrl-a` and `Ctrl-x`: add to or subtract from a number in the text.
//!
//! Decimal, hexadecimal (`0x1f`) and binary (`0b101`) numbers. A leading
//! zero is kept as decimal, not octal.

use crate::editor::Editor;
use crate::grammar::VisualKind;
use crate::ops::Region;

/// What to put where: chars `start..end` of the line become `text`.
#[derive(Debug, PartialEq, Eq)]
pub struct NumberEdit {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

fn is_bin(c: char) -> bool {
    c == '0' || c == '1'
}

/// Adds `amount` to (or with `subtract`, takes it from) the number `Ctrl-a`
/// picks on `line`: the one under or after column `col`. `visual` is the
/// length of a selected part starting at `col`: only a number in it counts,
/// and a `-` before it is a sign only when it is selected too.
pub fn add_to_number(
    line: &[char],
    col: usize,
    amount: u64,
    subtract: bool,
    visual: Option<usize>,
) -> Option<NumberEdit> {
    let at = |i: usize| line.get(i).copied().unwrap_or('\0');
    let hex_prefix =
        |c: usize| c > 0 && matches!(at(c), 'x' | 'X') && at(c - 1) == '0' && at(c + 1).is_ascii_hexdigit();
    let bin_prefix = |c: usize| c > 0 && matches!(at(c), 'b' | 'B') && at(c - 1) == '0' && is_bin(at(c + 1));
    let limit = visual.map_or(line.len(), |len| (col + len).min(line.len()));
    let mut c;
    if visual.is_some() {
        c = col;
        while c < limit && !at(c).is_ascii_digit() {
            c += 1;
        }
        if c >= limit {
            return None;
        }
    } else {
        // Inside a hex or binary number, back to its prefix.
        c = col;
        while c > 0 && is_bin(at(c)) {
            c -= 1;
        }
        while c > 0 && at(c).is_ascii_hexdigit() {
            c -= 1;
        }
        if !hex_prefix(c) {
            c = col;
            while c > 0 && at(c).is_ascii_digit() {
                c -= 1;
            }
        }
        if hex_prefix(c) || bin_prefix(c) {
            c -= 1;
        } else {
            // The first digit at or after the cursor, then back to where its run starts.
            c = col;
            while c < line.len() && !at(c).is_ascii_digit() {
                c += 1;
            }
            while c > 0 && at(c - 1).is_ascii_digit() {
                c -= 1;
            }
        }
    }
    let first = at(c);
    if !first.is_ascii_digit() {
        return None;
    }
    let prefix = match at(c + 1) {
        p @ ('x' | 'X') if first == '0' && at(c + 2).is_ascii_hexdigit() && c + 2 < limit => Some(p),
        p @ ('b' | 'B') if first == '0' && is_bin(at(c + 2)) && c + 2 < limit => Some(p),
        _ => None,
    };
    let radix = match prefix {
        Some('x' | 'X') => 16,
        Some(_) => 2,
        None => 10,
    };
    let digits_from = if prefix.is_some() { c + 2 } else { c };
    let mut end = digits_from;
    while end < limit && at(end).is_digit(radix) {
        end += 1;
    }
    let digits: String = line[digits_from..end].iter().collect();
    let n = u64::from_str_radix(&digits, radix).unwrap_or(u64::MAX);

    // A `-` right before a decimal number makes it negative.
    let minus = c > 0 && at(c - 1) == '-' && prefix.is_none();
    let (mut negative, was_positive) = match visual {
        None => (minus, true),
        Some(_) if minus && c > col => (true, false),
        Some(_) => (false, true),
    };
    let mut start = if visual.is_none() && negative { c - 1 } else { c };

    let old = n;
    let take = subtract ^ negative;
    let mut n = if take {
        n.wrapping_sub(amount)
    } else {
        n.wrapping_add(amount)
    };
    if prefix.is_none() {
        if take && n > old {
            n = n.wrapping_neg();
            negative = !negative;
        } else if !take && n < old {
            n = !n;
            negative = !negative;
        }
        if n == 0 {
            negative = false;
        }
    }
    // In Visual mode the old `-` stays in the text unless the number lost it.
    if visual.is_some() && !was_positive && !negative {
        start -= 1;
    }

    let upper = line[c..end]
        .iter()
        .rev()
        .find(|ch| ch.is_ascii_alphabetic())
        .is_some_and(|ch| ch.is_ascii_uppercase());
    let mut new_digits = match radix {
        16 if upper => format!("{n:X}"),
        16 => format!("{n:x}"),
        2 => format!("{n:b}"),
        _ => n.to_string(),
    };
    // Leading zeros keep the number as wide as it was.
    if first == '0' && new_digits.len() < digits.len() {
        new_digits = "0".repeat(digits.len() - new_digits.len()) + &new_digits;
    }
    let mut text = String::new();
    if negative && (visual.is_none() || was_positive) {
        text.push('-');
    }
    if let Some(p) = prefix {
        text.push('0');
        text.push(p);
    }
    text.push_str(&new_digits);
    Some(NumberEdit { start, end, text })
}

impl Editor {
    /// `Ctrl-a` / `Ctrl-x` in Normal mode.
    pub(crate) fn increment(&mut self, count: usize, subtract: bool) {
        let line = self.line();
        let chars = self.line_chars(line);
        let chars = &chars[..chars.len() - usize::from(chars.last() == Some(&'\n'))];
        let Some(edit) = add_to_number(chars, self.col(), count as u64, subtract, None) else {
            return self.fail();
        };
        let ls = self.doc.line_start(line);
        self.doc.replace(ls + edit.start, ls + edit.end, &edit.text);
        self.set_cursor(ls + edit.start + edit.text.chars().count() - 1);
    }

    /// `Ctrl-a` / `Ctrl-x` on a selection: the first number in each line of it.
    /// `progressive` (`g Ctrl-a`) adds `count` more on each line than the last.
    pub(crate) fn increment_region(
        &mut self,
        region: Region,
        kind: VisualKind,
        count: usize,
        subtract: bool,
        progressive: bool,
    ) {
        let (first, last) = match region {
            Region::Chars(s, e) => (self.doc.line_of(s), self.doc.line_of(e.saturating_sub(1).max(s))),
            Region::Lines(a, b) | Region::Block { first: a, last: b, .. } => (a, b),
        };
        let mut step = 0;
        for line in first..=last {
            let chars = self.line_chars(line);
            let len = chars.len() - usize::from(chars.last() == Some(&'\n'));
            let chars = &chars[..len];
            let ls = self.doc.line_start(line);
            let (from, to) = match region {
                Region::Chars(s, e) => {
                    let from = if line == first { s - ls } else { 0 };
                    let to = if line == last { (e - ls).min(len) } else { len };
                    (from, to)
                }
                Region::Lines(..) => (0, len),
                Region::Block {
                    left, right, to_end, ..
                } => {
                    let max = len;
                    let from = self.col_for_display(line, left, max);
                    let to = if to_end {
                        len
                    } else {
                        self.col_for_display(line, right, max)
                    };
                    let from = from.min(len);
                    // A block that starts past the end of a short line has nothing in it.
                    if self.display_col(line, from) < left {
                        continue;
                    }
                    (from, to.max(from))
                }
            };
            if from >= to {
                continue;
            }
            let amount = if progressive { count * (step + 1) } else { count };
            if let Some(edit) = add_to_number(chars, from, amount as u64, subtract, Some(to - from)) {
                self.doc.replace(ls + edit.start, ls + edit.end, &edit.text);
                step += 1;
            }
        }
        let _ = kind;
        let start = match region {
            Region::Chars(s, _) => s,
            Region::Lines(a, _) => self.doc.line_start(a),
            Region::Block { first, left, .. } => {
                let max = self.max_col(first);
                self.doc.line_start(first) + self.col_for_display(first, left, max)
            }
        };
        self.set_cursor(start);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(line: &str, col: usize, amount: i64) -> Option<String> {
        let chars: Vec<char> = line.chars().collect();
        let e = add_to_number(&chars, col, amount.unsigned_abs(), amount < 0, None)?;
        let mut out = chars.clone();
        out.splice(e.start..e.end, e.text.chars());
        Some(out.into_iter().collect())
    }

    #[test]
    fn decimal_hex_and_binary() {
        assert_eq!(add("x = 9", 0, 1).unwrap(), "x = 10");
        assert_eq!(add("x = -1", 0, 2).unwrap(), "x = 1");
        assert_eq!(add("x = 0", 0, -1).unwrap(), "x = -1");
        assert_eq!(add("007", 0, 1).unwrap(), "008");
        assert_eq!(add("0x0f", 0, 1).unwrap(), "0x10");
        assert_eq!(add("0xFF", 2, 1).unwrap(), "0x100");
        assert_eq!(add("0xfe", 3, 1).unwrap(), "0xff");
        assert_eq!(add("0b0111", 4, 1).unwrap(), "0b1000");
        assert_eq!(add("abc123", 0, 5).unwrap(), "abc128");
        assert_eq!(add("no digits", 0, 1), None);
    }
}
