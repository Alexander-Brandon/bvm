//! Text objects: `iw aw iW aW is as ip ap`, brackets, quotes and tags.

use crate::document::Document;
use crate::grammar::Object;
use crate::motion::{is_blank_line, is_sentence_start};

/// A selected range, `start..end` in chars; `linewise` for `ip` and `ap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub start: usize,
    pub end: usize,
    pub linewise: bool,
}

fn chr(start: usize, end: usize) -> Option<Range> {
    Some(Range {
        start,
        end,
        linewise: false,
    })
}

pub fn select(doc: &Document, pos: usize, obj: Object, count: usize) -> Option<Range> {
    match obj.kind {
        'w' | 'W' => word(doc, pos, obj.inner, obj.kind == 'W', count),
        's' => sentence(doc, pos, obj.inner, count),
        'p' => paragraph(doc, pos, obj.inner, count),
        '(' => bracket(doc, pos, '(', ')', obj.inner, count),
        '[' => bracket(doc, pos, '[', ']', obj.inner, count),
        '{' => bracket(doc, pos, '{', '}', obj.inner, count),
        '<' => bracket(doc, pos, '<', '>', obj.inner, count),
        '"' | '\'' | '`' => quote(doc, pos, obj.kind, obj.inner),
        't' => tag(doc, pos, obj.inner, count),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cls {
    White,
    Punct,
    Word,
}

fn cls(c: char, big: bool) -> Cls {
    if c == ' ' || c == '\t' {
        Cls::White
    } else if big || c.is_alphanumeric() || c == '_' {
        Cls::Word
    } else {
        Cls::Punct
    }
}

/// `iw` counts words and white runs alike; `aw` counts each word with its white space.
fn word(doc: &Document, pos: usize, inner: bool, big: bool, count: usize) -> Option<Range> {
    let line = doc.line_of(pos);
    let ls = doc.line_start(line);
    let le = ls + doc.line_len(line);
    if ls == le {
        return chr(pos, pos);
    }
    let class_at = |p: usize| cls(doc.text.char(p), big);
    let run_end = |p: usize| {
        let c = class_at(p);
        let mut e = p;
        while e < le && class_at(e) == c {
            e += 1;
        }
        e
    };
    let mut start = pos;
    let c0 = class_at(pos);
    while start > ls && class_at(start - 1) == c0 {
        start -= 1;
    }
    let mut end = start;
    if inner {
        for _ in 0..count {
            if end >= le {
                break;
            }
            end = run_end(end);
        }
        return chr(start, end);
    }
    let on_white = c0 == Cls::White;
    for i in 0..count {
        if end >= le {
            break;
        }
        if on_white && i == 0 {
            // White first, then the word after it.
            end = run_end(end);
            if end < le {
                end = run_end(end);
            }
        } else {
            end = run_end(end);
            if end < le && class_at(end) == Cls::White {
                end = run_end(end);
            } else if i == 0 && !on_white {
                // No white after the word: take the white before it instead.
                while start > ls && class_at(start - 1) == Cls::White {
                    start -= 1;
                }
            }
        }
    }
    chr(start, end)
}

fn sentence(doc: &Document, pos: usize, inner: bool, count: usize) -> Option<Range> {
    let len = doc.text.len_chars();
    let next_start = |p: usize| (p + 1..len).find(|q| is_sentence_start(doc, *q)).unwrap_or(len);
    let trim_back = |s: usize, e: usize| {
        let mut b = e;
        while b > s && doc.text.char(b - 1).is_whitespace() {
            b -= 1;
        }
        b
    };
    let start = if is_sentence_start(doc, pos) {
        pos
    } else {
        (0..pos).rev().find(|p| is_sentence_start(doc, *p)).unwrap_or(0)
    };
    let mut next = next_start(start);
    let body_end = trim_back(start, next);
    if pos >= body_end && body_end > start {
        // In the white space between two sentences.
        if inner {
            return chr(body_end, next);
        }
        let mut end = next;
        for _ in 0..count {
            end = trim_back(end, next_start(end));
        }
        return chr(body_end, end);
    }
    for _ in 1..count {
        next = next_start(next);
    }
    if inner {
        return chr(start, trim_back(start, next));
    }
    let end_body = trim_back(start, next);
    if end_body < next {
        chr(start, next)
    } else {
        let mut s = start;
        while s > 0 && matches!(doc.text.char(s - 1), ' ' | '\t') {
            s -= 1;
        }
        chr(s, next)
    }
}

/// Lines with only white space separate paragraphs for `ip` and `ap`. `ip` counts
/// text and white runs alike; `ap` takes each paragraph with the white lines after it.
fn paragraph(doc: &Document, pos: usize, inner: bool, count: usize) -> Option<Range> {
    let last = doc.len_lines() - 1;
    let line = doc.line_of(pos);
    let blank = |l: usize| is_blank_line(doc, l);
    let mut start = line;
    while start > 0 && blank(start - 1) == blank(line) {
        start -= 1;
    }
    let run_end = |l: usize| {
        let b = blank(l);
        let mut e = l;
        while e < last && blank(e + 1) == b {
            e += 1;
        }
        e
    };
    let mut end = run_end(line);
    let units = if inner { count } else { 2 * count };
    for _ in 1..units {
        if end >= last {
            break;
        }
        end = run_end(end + 1);
    }
    if !inner && !blank(line) && !blank(end) {
        // No white lines after the paragraph: take the ones before it instead.
        while start > 0 && blank(start - 1) {
            start -= 1;
        }
    }
    let s = doc.line_start(start);
    let e = doc.line_start(end) + doc.line_len(end);
    Some(Range {
        start: s,
        end: e,
        linewise: true,
    })
}

fn bracket(doc: &Document, pos: usize, open: char, close: char, inner: bool, count: usize) -> Option<Range> {
    let len = doc.text.len_chars();
    let o;
    let mut found = 0;
    // The innermost pair around the cursor; a bracket under the cursor counts.
    let mut depth = 0usize;
    let mut p = if doc.char_at(pos) == Some(close) {
        pos
    } else {
        (pos + 1).min(len)
    };
    loop {
        if p == 0 {
            return None;
        }
        p -= 1;
        let c = doc.text.char(p);
        if c == close && p != pos {
            depth += 1;
        } else if c == open {
            if depth == 0 {
                found += 1;
                if found == count {
                    o = p;
                    break;
                }
            } else {
                depth -= 1;
            }
        }
    }
    let mut depth = 0usize;
    let mut cl = None;
    for q in o + 1..len {
        let c = doc.text.char(q);
        if c == open {
            depth += 1;
        } else if c == close {
            if depth == 0 {
                cl = Some(q);
                break;
            }
            depth -= 1;
        }
    }
    let cl = cl?;
    if !inner {
        return chr(o, cl + 1);
    }
    let mut s = o + 1;
    let mut e = cl;
    if doc.char_at(s) == Some('\n') {
        s += 1;
    }
    let close_line = doc.line_of(cl);
    let cls_start = doc.line_start(close_line);
    let close_alone = close_line > doc.line_of(o) && (cls_start..cl).all(|q| matches!(doc.text.char(q), ' ' | '\t'));
    if close_alone {
        e = cls_start;
    }
    // `{` ends its line and `}` starts its own: the lines between, as whole lines.
    if close_alone && s == doc.line_start(doc.line_of(o) + 1) && e > s {
        return Some(Range {
            start: s,
            end: e - 1,
            linewise: true,
        });
    }
    chr(s.min(e), e)
}

pub(crate) fn quote(doc: &Document, pos: usize, q: char, inner: bool) -> Option<Range> {
    let line = doc.line_of(pos);
    let ls = doc.line_start(line);
    let chars: Vec<char> = doc.text.line(line).chars().take(doc.line_len(line)).collect();
    let col = pos - ls;
    // A backslash escapes the char after it, which can be a backslash too.
    let mut escaped = false;
    let quotes: Vec<usize> = (0..chars.len())
        .filter(|&i| {
            let counts = chars[i] == q && !escaped;
            escaped = chars[i] == '\\' && !escaped;
            counts
        })
        .collect();
    let (o, c) = if let Some(idx) = quotes.iter().position(|&i| i == col) {
        if idx % 2 == 0 {
            (col, *quotes.get(idx + 1)?)
        } else {
            (quotes[idx - 1], col)
        }
    } else {
        let before = quotes.iter().rev().find(|&&i| i < col);
        let after = quotes.iter().find(|&&i| i > col);
        match (before, after) {
            (Some(&b), Some(&a)) => (b, a),
            (None, Some(&a)) => {
                let idx = quotes.iter().position(|&i| i == a)?;
                (a, *quotes.get(idx + 1)?)
            }
            _ => return None,
        }
    };
    if inner {
        return chr(ls + o + 1, ls + c);
    }
    let mut s = o;
    let mut e = c + 1;
    if e < chars.len() && matches!(chars[e], ' ' | '\t') {
        while e < chars.len() && matches!(chars[e], ' ' | '\t') {
            e += 1;
        }
    } else {
        while s > 0 && matches!(chars[s - 1], ' ' | '\t') {
            s -= 1;
        }
    }
    chr(ls + s, ls + e)
}

struct Tag {
    start: usize,
    end: usize,
    name: String,
    closing: bool,
}

fn tag(doc: &Document, pos: usize, inner: bool, count: usize) -> Option<Range> {
    let chars: Vec<char> = doc.text.chars().collect();
    let mut tags = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '<' {
            i += 1;
            continue;
        }
        let start = i;
        let mut j = i + 1;
        let closing = chars.get(j) == Some(&'/');
        if closing {
            j += 1;
        }
        let name_start = j;
        while j < chars.len() && (chars[j].is_alphanumeric() || "-_:.".contains(chars[j])) {
            j += 1;
        }
        if j == name_start {
            i += 1;
            continue;
        }
        let name: String = chars[name_start..j].iter().collect::<String>().to_lowercase();
        while j < chars.len() && chars[j] != '>' {
            j += 1;
        }
        if j >= chars.len() {
            break;
        }
        let self_closing = chars[j - 1] == '/';
        if !self_closing {
            tags.push(Tag {
                start,
                end: j + 1,
                name,
                closing,
            });
        }
        i = j + 1;
    }
    // Pair them with a stack; unmatched closing tags are ignored.
    let mut stack: Vec<usize> = Vec::new();
    let mut pairs = Vec::new();
    for (idx, t) in tags.iter().enumerate() {
        if !t.closing {
            stack.push(idx);
        } else if let Some(k) = stack.iter().rposition(|&o| tags[o].name == t.name) {
            let o = stack[k];
            stack.truncate(k);
            pairs.push((tags[o].start, tags[o].end, t.start, t.end));
        }
    }
    let mut around: Vec<_> = pairs.into_iter().filter(|p| p.0 <= pos && pos < p.3).collect();
    around.sort_by_key(|p| p.3 - p.0);
    let (os, oe, cs, ce) = *around.get(count - 1)?;
    if inner { chr(oe, cs) } else { chr(os, ce) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ropey::Rope;

    fn sel(s: &str, pos: usize, kind: char, inner: bool) -> Option<String> {
        let mut d = Document::empty();
        d.text = Rope::from_str(s);
        select(
            &d,
            pos,
            Object {
                kind,
                inner,
                plugin: false,
            },
            1,
        )
        .map(|r| d.text.slice(r.start..r.end).to_string())
    }

    #[test]
    fn objects() {
        assert_eq!(sel("foo bar baz", 5, 'w', true).unwrap(), "bar");
        assert_eq!(sel("foo bar baz", 5, 'w', false).unwrap(), "bar ");
        assert_eq!(sel("foo bar", 5, 'w', false).unwrap(), " bar");
        assert_eq!(sel("f(a, (b))", 3, '(', true).unwrap(), "a, (b)");
        assert_eq!(sel("f(a, (b))", 6, '(', false).unwrap(), "(b)");
        assert_eq!(sel("x = \"a b\" y", 6, '"', true).unwrap(), "a b");
        assert_eq!(sel("x = \"a b\" y", 6, '"', false).unwrap(), "\"a b\" ");
        assert_eq!(sel("<a><b>hi</b></a>", 7, 't', true).unwrap(), "hi");
        assert_eq!(sel("<a><b>hi</b></a>", 7, 't', false).unwrap(), "<b>hi</b>");
        assert_eq!(sel("a\nb\n\nc", 0, 'p', false).unwrap(), "a\nb\n");
    }
}
