//! Motion helpers over a document. Positions are char indices; each function
//! does one step, and the editor applies counts and the operators' rules.

use crate::document::Document;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Blank,
    Punct,
    Word,
}

fn class(c: char, big: bool) -> Class {
    if c.is_whitespace() {
        Class::Blank
    } else if big || c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Punct
    }
}

/// True at the start of an empty line, which word motions treat as a word.
fn empty_line_at(doc: &Document, pos: usize) -> bool {
    doc.char_at(pos) == Some('\n') && (pos == 0 || doc.char_at(pos - 1) == Some('\n'))
        || (pos == doc.text.len_chars() && pos > 0 && doc.char_at(pos - 1) == Some('\n'))
}

/// `w` / `W`: start of the next word. Returns the buffer length when there is none.
pub fn word_forward(doc: &Document, pos: usize, big: bool) -> usize {
    let len = doc.text.len_chars();
    let mut p = pos;
    if let Some(c) = doc.char_at(p) {
        let cls = class(c, big);
        if cls != Class::Blank {
            while p < len && class(doc.text.char(p), big) == cls {
                p += 1;
            }
        }
    }
    while p < len && class(doc.text.char(p), big) == Class::Blank {
        if p > pos && empty_line_at(doc, p) {
            return p;
        }
        p += 1;
    }
    p
}

/// `b` / `B`: start of the current or previous word.
pub fn word_backward(doc: &Document, pos: usize, big: bool) -> usize {
    let mut p = pos;
    while p > 0 {
        p -= 1;
        if empty_line_at(doc, p) {
            return p;
        }
        if class(doc.text.char(p), big) != Class::Blank {
            break;
        }
    }
    let cls = doc.char_at(p).map(|c| class(c, big));
    while p > 0 && Some(class(doc.text.char(p - 1), big)) == cls && cls != Some(Class::Blank) {
        p -= 1;
    }
    p
}

/// `e` / `E`: end of the current or next word. `None` past the last word.
pub fn word_end(doc: &Document, pos: usize, big: bool) -> Option<usize> {
    let len = doc.text.len_chars();
    let mut p = pos + 1;
    while p < len && class(doc.text.char(p), big) == Class::Blank {
        p += 1;
    }
    if p >= len {
        return None;
    }
    let cls = class(doc.text.char(p), big);
    while p + 1 < len && class(doc.text.char(p + 1), big) == cls {
        p += 1;
    }
    Some(p)
}

/// `ge` / `gE`: end of the previous word.
pub fn word_end_backward(doc: &Document, pos: usize, big: bool) -> Option<usize> {
    let mut p = pos;
    let start_cls = doc.char_at(p).map(|c| class(c, big));
    // Leave the current word.
    while p > 0 && start_cls != Some(Class::Blank) && doc.char_at(p).map(|c| class(c, big)) == start_cls {
        p -= 1;
        if doc.char_at(p).map(|c| class(c, big)) != start_cls {
            break;
        }
    }
    if p == pos && p > 0 && start_cls != Some(Class::Blank) {
        return None;
    }
    while doc.char_at(p).is_some_and(|c| class(c, big) == Class::Blank) {
        if p < pos && empty_line_at(doc, p) {
            return Some(p);
        }
        if p == 0 {
            return None;
        }
        p -= 1;
    }
    (p < pos).then_some(p)
}

/// `^`: first non-blank column of a line (the last char if all blank).
pub fn first_non_blank(doc: &Document, line: usize) -> usize {
    let start = doc.line_start(line);
    let len = doc.line_len(line);
    let blanks = doc
        .text
        .line(line)
        .chars()
        .take(len)
        .take_while(|c| *c == ' ' || *c == '\t')
        .count();
    start + blanks.min(len.saturating_sub(1))
}

pub fn is_blank_line(doc: &Document, line: usize) -> bool {
    doc.text.line(line).chars().all(|c| c == ' ' || c == '\t' || c == '\n')
}

/// `}` from `line`: the next empty line, or `None` for the end of the buffer.
pub fn paragraph_forward(doc: &Document, line: usize) -> Option<usize> {
    let last = doc.len_lines() - 1;
    let mut l = line;
    while l < last && doc.line_len(l) == 0 {
        l += 1;
    }
    while l < last && doc.line_len(l) != 0 {
        l += 1;
    }
    (doc.line_len(l) == 0 && l > line).then_some(l)
}

/// `{` from `line`: the previous empty line, or `None` for the start of the buffer.
pub fn paragraph_backward(doc: &Document, line: usize) -> Option<usize> {
    let mut l = line;
    while l > 0 && doc.line_len(l) == 0 {
        l -= 1;
    }
    while l > 0 && doc.line_len(l) != 0 {
        l -= 1;
    }
    (doc.line_len(l) == 0 && l < line).then_some(l)
}

/// Whether a sentence starts at `pos`: after `.`, `!` or `?` (and any closing
/// `)]"'`) and white space, at a paragraph's first char, or on an empty line.
pub fn is_sentence_start(doc: &Document, pos: usize) -> bool {
    let Some(c) = doc.char_at(pos) else { return false };
    if c == '\n' {
        return pos == 0 || doc.char_at(pos - 1) == Some('\n');
    }
    if c.is_whitespace() {
        return false;
    }
    if pos == 0 {
        return true;
    }
    let mut q = pos;
    let mut skipped = false;
    while q > 0 && doc.text.char(q - 1).is_whitespace() {
        q -= 1;
        skipped = true;
        if doc.text.char(q) == '\n' && (q == 0 || doc.text.char(q - 1) == '\n') {
            return true; // first char after an empty line
        }
    }
    if q == 0 {
        return true;
    }
    if !skipped {
        return false;
    }
    while q > 0 && ")]\"'".contains(doc.text.char(q - 1)) {
        q -= 1;
    }
    q > 0 && ".!?".contains(doc.text.char(q - 1))
}

pub fn sentence_forward(doc: &Document, pos: usize) -> usize {
    let len = doc.text.len_chars();
    (pos + 1..len)
        .find(|p| is_sentence_start(doc, *p))
        .unwrap_or(len.saturating_sub(1))
}

pub fn sentence_backward(doc: &Document, pos: usize) -> usize {
    (0..pos).rev().find(|p| is_sentence_start(doc, *p)).unwrap_or(0)
}

const PAIRS: [(char, char); 3] = [('(', ')'), ('[', ']'), ('{', '}')];

/// `%`: the bracket matching the first bracket at or after `pos` on its line.
pub fn match_pair(doc: &Document, pos: usize) -> Option<usize> {
    let line = doc.line_of(pos);
    let end = doc.line_start(line) + doc.line_len(line);
    let (at, c) = (pos..end)
        .map(|p| (p, doc.text.char(p)))
        .find(|(_, c)| "()[]{}".contains(*c))?;
    let (open, close, forward) = PAIRS.iter().find_map(|(o, cl)| match c {
        _ if c == *o => Some((*o, *cl, true)),
        _ if c == *cl => Some((*o, *cl, false)),
        _ => None,
    })?;
    let mut depth = 0usize;
    if forward {
        for p in at..doc.text.len_chars() {
            let ch = doc.text.char(p);
            if ch == open {
                depth += 1;
            } else if ch == close {
                depth -= 1;
                if depth == 0 {
                    return Some(p);
                }
            }
        }
    } else {
        for p in (0..=at).rev() {
            let ch = doc.text.char(p);
            if ch == close {
                depth += 1;
            } else if ch == open {
                depth -= 1;
                if depth == 0 {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// Finds the `count`th `c` after (or before) `pos` on the same line.
pub fn find_char(doc: &Document, pos: usize, c: char, forward: bool, count: usize) -> Option<usize> {
    let line = doc.line_of(pos);
    let start = doc.line_start(line);
    let end = start + doc.line_len(line);
    let mut found = 0;
    if forward {
        for p in pos + 1..end {
            if doc.text.char(p) == c {
                found += 1;
                if found == count {
                    return Some(p);
                }
            }
        }
    } else {
        for p in (start..pos).rev() {
            if doc.text.char(p) == c {
                found += 1;
                if found == count {
                    return Some(p);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use ropey::Rope;

    fn doc(s: &str) -> Document {
        let mut d = Document::empty();
        d.text = Rope::from_str(s);
        d
    }

    #[test]
    fn words() {
        let d = doc("foo.bar baz\n\nqux");
        assert_eq!(word_forward(&d, 0, false), 3);
        assert_eq!(word_forward(&d, 3, false), 4);
        assert_eq!(word_forward(&d, 0, true), 8);
        assert_eq!(word_forward(&d, 8, false), 12);
        assert_eq!(word_forward(&d, 12, false), 13);
        assert_eq!(word_forward(&d, 13, false), 16);
        assert_eq!(word_backward(&d, 13, false), 12);
        assert_eq!(word_backward(&d, 12, false), 8);
        assert_eq!(word_backward(&d, 6, false), 4);
        assert_eq!(word_end(&d, 0, false), Some(2));
        assert_eq!(word_end(&d, 2, false), Some(3));
        assert_eq!(word_end(&d, 0, true), Some(6));
        assert_eq!(word_end(&d, 10, false), Some(15));
        assert_eq!(word_end(&d, 15, false), None);
        assert_eq!(word_end_backward(&d, 9, false), Some(6));
        assert_eq!(word_end_backward(&d, 4, false), Some(3));
        assert_eq!(word_end_backward(&d, 13, false), Some(12));
    }

    #[test]
    fn sentences_and_paragraphs() {
        let d = doc("One. Two!  Three\n\nFour.");
        assert_eq!(sentence_forward(&d, 0), 5);
        assert_eq!(sentence_forward(&d, 5), 11);
        assert_eq!(sentence_forward(&d, 11), 17);
        assert_eq!(sentence_forward(&d, 17), 18);
        assert_eq!(sentence_backward(&d, 13), 11);
        assert_eq!(paragraph_forward(&d, 0), Some(1));
        assert_eq!(paragraph_forward(&d, 1), None);
        assert_eq!(paragraph_backward(&d, 2), Some(1));
    }

    #[test]
    fn pairs() {
        let d = doc("f(a[1], {b})");
        assert_eq!(match_pair(&d, 0), Some(11));
        assert_eq!(match_pair(&d, 11), Some(1));
        assert_eq!(match_pair(&d, 8), Some(10));
        assert_eq!(find_char(&d, 0, 'b', true, 1), Some(9));
    }
}
