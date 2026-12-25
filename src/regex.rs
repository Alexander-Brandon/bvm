//! A small backtracking engine for the patterns of search and `:s`, without
//! pulling in a regex crate.
//!
//! Supported: the four magic levels (`\v \m \M \V`), `. * \+ \= \? \{n,m} \{-n,m}`,
//! `^ $`, `[...]` with ranges and `[:class:]`, `\s \S \d \D \w \W \a \A \l \L \u \U
//! \x \X \h \H`, `\< \>`, `\( \)`, `\%( \)`, `\|`, `\zs \ze`, `\c \C`, `\t \e \n`.
//! Matching works on one line at a time; the text may end in `\n`, which `\n` matches.

#[derive(Debug, Clone)]
enum Node {
    Char(char),
    Any,
    Set {
        items: Vec<SetItem>,
        negated: bool,
    },
    Class(char),
    Bol,
    Eol,
    WordStart,
    WordEnd,
    Zs,
    Ze,
    Group(Option<usize>, Box<Node>),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat {
        node: Box<Node>,
        min: usize,
        max: usize,
        greedy: bool,
    },
}

#[derive(Debug, Clone)]
enum SetItem {
    Range(char, char),
    Class(char),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Magic {
    VeryNo,
    No,
    Normal,
    Very,
}

#[derive(Debug, Clone)]
pub struct Regex {
    root: Node,
    groups: usize,
    ignore_case: bool,
    /// The one-char nodes of which one must match the first char; `None` when a
    /// match can be empty.
    first: Option<Vec<Node>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub start: usize,
    pub end: usize,
    /// Capture groups 1-9 (index 0 unused), as char ranges.
    pub groups: Vec<Option<(usize, usize)>>,
}

pub fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn class_matches(class: char, c: char) -> bool {
    match class {
        's' => c == ' ' || c == '\t',
        'S' => !(c == ' ' || c == '\t') && c != '\n',
        'd' => c.is_ascii_digit(),
        'D' => !c.is_ascii_digit() && c != '\n',
        'w' => c.is_ascii_alphanumeric() || c == '_',
        'W' => !(c.is_ascii_alphanumeric() || c == '_') && c != '\n',
        'a' => c.is_ascii_alphabetic(),
        'A' => !c.is_ascii_alphabetic() && c != '\n',
        'l' => c.is_lowercase(),
        'L' => !c.is_lowercase() && c != '\n',
        'u' => c.is_uppercase(),
        'U' => !c.is_uppercase() && c != '\n',
        'x' => c.is_ascii_hexdigit(),
        'X' => !c.is_ascii_hexdigit() && c != '\n',
        'h' => c.is_ascii_alphabetic() || c == '_',
        'H' => !(c.is_ascii_alphabetic() || c == '_') && c != '\n',
        'k' => is_word_char(c),
        // POSIX classes inside [...] use their full names mapped to these letters.
        'P' => c.is_alphanumeric(),      // [:alnum:]
        'B' => c == ' ' || c == '\t',    // [:blank:]
        'C' => c.is_control(),           // [:cntrl:]
        'G' => c.is_ascii_graphic(),     // [:graph:]
        'R' => !c.is_control(),          // [:print:]
        'T' => c.is_ascii_punctuation(), // [:punct:]
        'E' => c.is_whitespace(),        // [:space:]
        _ => false,
    }
}

/// What a pattern char means at the current magic level.
#[derive(Debug, PartialEq)]
enum Tok {
    Lit(char),
    Special(char),
}

struct Parser<'a> {
    chars: &'a [char],
    i: usize,
    magic: Magic,
    groups: usize,
    ignore_case: Option<bool>,
}

impl Parser<'_> {
    fn peek_tok(&self) -> Option<(Tok, usize)> {
        let c = *self.chars.get(self.i)?;
        if c == '\\' {
            let Some(&n) = self.chars.get(self.i + 1) else {
                return Some((Tok::Lit('\\'), 1));
            };
            let special = match n {
                '(' | ')' | '|' | '+' | '?' | '=' | '{' | '<' | '>' | '@' | '%' => self.magic != Magic::Very,
                '.' | '*' | '[' | '~' => self.magic <= Magic::No,
                '^' | '$' => self.magic == Magic::VeryNo,
                c if c.is_ascii_alphanumeric() => true,
                _ => false,
            };
            Some((if special { Tok::Special(n) } else { Tok::Lit(n) }, 2))
        } else {
            let special = match c {
                '(' | ')' | '|' | '+' | '?' | '=' | '{' | '<' | '>' | '@' | '%' => self.magic == Magic::Very,
                '.' | '*' | '[' | '~' => self.magic >= Magic::Normal,
                '^' | '$' => self.magic != Magic::VeryNo,
                _ => false,
            };
            Some((if special { Tok::Special(c) } else { Tok::Lit(c) }, 1))
        }
    }

    fn at_branch_end(&self) -> bool {
        matches!(self.peek_tok(), None | Some((Tok::Special('|' | ')' | '&'), _)))
    }

    fn parse_alt(&mut self) -> Result<Node, String> {
        let mut branches = vec![self.parse_concat()?];
        while let Some((Tok::Special('|'), n)) = self.peek_tok() {
            self.i += n;
            branches.push(self.parse_concat()?);
        }
        Ok(if branches.len() == 1 {
            branches.pop().unwrap()
        } else {
            Node::Alt(branches)
        })
    }

    fn parse_concat(&mut self) -> Result<Node, String> {
        let mut items = Vec::new();
        let mut at_start = true;
        loop {
            let Some((tok, n)) = self.peek_tok() else { break };
            if matches!(tok, Tok::Special('|' | ')')) {
                break;
            }
            // Magic-level and case switches apply from here on and match nothing.
            if let Tok::Special(c @ ('v' | 'm' | 'M' | 'V' | 'c' | 'C')) = tok {
                self.i += n;
                match c {
                    'v' => self.magic = Magic::Very,
                    'm' => self.magic = Magic::Normal,
                    'M' => self.magic = Magic::No,
                    'V' => self.magic = Magic::VeryNo,
                    'c' => self.ignore_case = Some(true),
                    _ => self.ignore_case = Some(false),
                }
                continue;
            }
            self.i += n;
            let atom = match tok {
                Tok::Special('^') if at_start => Node::Bol,
                Tok::Special('$') if self.at_branch_end() => Node::Eol,
                Tok::Special('^') => Node::Char('^'),
                Tok::Special('$') => Node::Char('$'),
                Tok::Special('.') => Node::Any,
                Tok::Special('[') => self.parse_set()?,
                Tok::Special('~') => Node::Char('~'),
                Tok::Special('<') => Node::WordStart,
                Tok::Special('>') => Node::WordEnd,
                Tok::Special('(') => {
                    self.groups += 1;
                    let idx = self.groups;
                    let inner = self.parse_alt()?;
                    self.expect_close()?;
                    Node::Group(Some(idx), Box::new(inner))
                }
                Tok::Special('%') => match self.chars.get(self.i) {
                    Some('(') => {
                        self.i += 1;
                        let inner = self.parse_alt()?;
                        self.expect_close()?;
                        Node::Group(None, Box::new(inner))
                    }
                    _ => return Err("E71: Invalid character after \\%".into()),
                },
                Tok::Special('z') => match self.chars.get(self.i) {
                    Some('s') => {
                        self.i += 1;
                        Node::Zs
                    }
                    Some('e') => {
                        self.i += 1;
                        Node::Ze
                    }
                    _ => return Err("E68: Invalid character after \\z".into()),
                },
                Tok::Special('t') => Node::Char('\t'),
                Tok::Special('e') => Node::Char('\x1b'),
                Tok::Special('n') => Node::Char('\n'),
                Tok::Special('r') => Node::Char('\r'),
                Tok::Special(c) if "sSdDwWaAlLuUxXhHk".contains(c) => Node::Class(c),
                Tok::Special(c @ ('*' | '+' | '=' | '?' | '{' | '@')) => {
                    if items.is_empty() {
                        Node::Char(c)
                    } else {
                        return Err(format!("E64: {c} follows nothing"));
                    }
                }
                Tok::Special(c) | Tok::Lit(c) => Node::Char(c),
            };
            at_start = false;
            let atom = self.parse_multi(atom)?;
            items.push(atom);
        }
        Ok(if items.len() == 1 {
            items.pop().unwrap()
        } else {
            Node::Concat(items)
        })
    }

    fn expect_close(&mut self) -> Result<(), String> {
        match self.peek_tok() {
            Some((Tok::Special(')'), n)) => {
                self.i += n;
                Ok(())
            }
            _ => Err("E54: Unmatched \\(".into()),
        }
    }

    fn parse_multi(&mut self, atom: Node) -> Result<Node, String> {
        let Some((Tok::Special(c), n)) = self.peek_tok() else {
            return Ok(atom);
        };
        let (min, max, greedy) = match c {
            '*' => (0, usize::MAX, true),
            '+' => (1, usize::MAX, true),
            '=' | '?' => (0, 1, true),
            '{' => {
                self.i += n;
                return self.parse_brace(atom);
            }
            _ => return Ok(atom),
        };
        self.i += n;
        Ok(Node::Repeat {
            node: Box::new(atom),
            min,
            max,
            greedy,
        })
    }

    fn parse_brace(&mut self, atom: Node) -> Result<Node, String> {
        let mut lazy = false;
        if self.chars.get(self.i) == Some(&'-') {
            lazy = true;
            self.i += 1;
        }
        let num = |p: &mut Self| {
            let start = p.i;
            while p.chars.get(p.i).is_some_and(|c| c.is_ascii_digit()) {
                p.i += 1;
            }
            (p.i > start).then(|| {
                p.chars[start..p.i]
                    .iter()
                    .collect::<String>()
                    .parse::<usize>()
                    .unwrap_or(0)
            })
        };
        let a = num(self);
        let (min, max) = if self.chars.get(self.i) == Some(&',') {
            self.i += 1;
            (a.unwrap_or(0), num(self).unwrap_or(usize::MAX))
        } else {
            // `\{}` and `\{-}` mean any count; `\{n}` exactly n.
            a.map_or((0, usize::MAX), |n| (n, n))
        };
        if self.chars.get(self.i) == Some(&'\\') {
            self.i += 1;
        }
        if self.chars.get(self.i) != Some(&'}') {
            return Err("E554: Syntax error in \\{...}".into());
        }
        self.i += 1;
        Ok(Node::Repeat {
            node: Box::new(atom),
            min,
            max,
            greedy: !lazy,
        })
    }

    fn parse_set(&mut self) -> Result<Node, String> {
        let start = self.i;
        let mut items = Vec::new();
        let mut negated = false;
        if self.chars.get(self.i) == Some(&'^') {
            negated = true;
            self.i += 1;
        }
        let mut first = true;
        loop {
            let Some(&c) = self.chars.get(self.i) else {
                // No closing bracket: the `[` is taken literally.
                self.i = start;
                return Ok(Node::Char('['));
            };
            if c == ']' && !first {
                self.i += 1;
                break;
            }
            first = false;
            if c == '[' && self.chars.get(self.i + 1) == Some(&':') {
                let rest: String = self.chars[self.i..].iter().take(12).collect();
                let classes = [
                    ("[:alpha:]", 'a'),
                    ("[:digit:]", 'd'),
                    ("[:alnum:]", 'P'),
                    ("[:lower:]", 'l'),
                    ("[:upper:]", 'u'),
                    ("[:space:]", 'E'),
                    ("[:blank:]", 'B'),
                    ("[:punct:]", 'T'),
                    ("[:xdigit:]", 'x'),
                    ("[:cntrl:]", 'C'),
                    ("[:graph:]", 'G'),
                    ("[:print:]", 'R'),
                ];
                if let Some((name, cls)) = classes.iter().find(|(n, _)| rest.starts_with(n)) {
                    items.push(SetItem::Class(*cls));
                    self.i += name.len();
                    continue;
                }
            }
            let lo = self.set_char();
            if self.chars.get(self.i) == Some(&'-') && self.chars.get(self.i + 1).is_some_and(|c| *c != ']') {
                self.i += 1;
                let hi = self.set_char();
                items.push(SetItem::Range(lo, hi));
            } else {
                items.push(SetItem::Range(lo, lo));
            }
        }
        Ok(Node::Set { items, negated })
    }

    fn set_char(&mut self) -> char {
        let c = self.chars[self.i];
        self.i += 1;
        if c == '\\' {
            if let Some(&n) = self.chars.get(self.i) {
                let mapped = match n {
                    'e' => Some('\x1b'),
                    't' => Some('\t'),
                    'n' => Some('\n'),
                    'r' => Some('\r'),
                    '\\' | ']' | '^' | '-' => Some(n),
                    _ => None,
                };
                if let Some(m) = mapped {
                    self.i += 1;
                    return m;
                }
            }
        }
        c
    }
}

/// Adds every one-char node that a match of `node` can start with to `out`.
/// Returns whether `node` can match without taking a char.
fn first_nodes(node: &Node, out: &mut Vec<Node>) -> bool {
    match node {
        Node::Char(_) | Node::Any | Node::Class(_) | Node::Set { .. } => {
            out.push(node.clone());
            false
        }
        Node::Bol | Node::Eol | Node::WordStart | Node::WordEnd | Node::Zs | Node::Ze => true,
        Node::Group(_, inner) => first_nodes(inner, out),
        // Up to and including the first that takes a char.
        Node::Concat(items) => items.iter().all(|n| first_nodes(n, out)),
        Node::Alt(branches) => branches.iter().fold(false, |empty, b| first_nodes(b, out) || empty),
        Node::Repeat { node, min, .. } => first_nodes(node, out) || *min == 0,
    }
}

struct State {
    caps: Vec<Option<(usize, usize)>>,
    zs: Option<usize>,
    ze: Option<usize>,
}

impl Regex {
    /// Compiles a pattern. `ignore_case` and `smart_case` are the options of those names;
    /// `\c` and `\C` in the pattern override both.
    pub fn new(pattern: &str, ignore_case: bool, smart_case: bool) -> Result<Regex, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut p = Parser {
            chars: &chars,
            i: 0,
            magic: Magic::Normal,
            groups: 0,
            ignore_case: None,
        };
        let root = p.parse_alt()?;
        if p.i < chars.len() {
            return Err("E54: Unmatched \\)".into());
        }
        let has_upper = {
            // Smartcase looks at the pattern's own letters, not at class escapes like \S.
            let mut upper = false;
            let mut i = 0;
            while i < chars.len() {
                if chars[i] == '\\' {
                    i += 2;
                    continue;
                }
                upper |= chars[i].is_uppercase();
                i += 1;
            }
            upper
        };
        let ignore_case = p.ignore_case.unwrap_or(ignore_case && !(smart_case && has_upper));
        let mut first = Vec::new();
        let empty = first_nodes(&root, &mut first);
        Ok(Regex {
            root,
            groups: p.groups,
            ignore_case,
            first: (!empty).then_some(first),
        })
    }

    /// First match starting at or after `from`.
    pub fn find_at(&self, text: &[char], from: usize) -> Option<Match> {
        (from..=text.len()).find_map(|s| self.match_here(text, s))
    }

    /// Every non-overlapping match, as `(start, end)`.
    pub fn find_all(&self, text: &[char]) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut from = 0;
        while from <= text.len() {
            let Some(m) = self.find_at(text, from) else { break };
            out.push((m.start, m.end));
            from = if m.end > m.start { m.end } else { m.start + 1 };
        }
        out
    }

    /// A match that begins exactly at `start` (before any `\zs`).
    pub fn match_here(&self, text: &[char], start: usize) -> Option<Match> {
        // Most places fail here, before anything is allocated.
        if let Some(first) = &self.first {
            let c = *text.get(start)?;
            if !first.iter().any(|n| self.single(n, c) == Some(true)) {
                return None;
            }
        }
        let mut st = State {
            caps: vec![None; self.groups + 1],
            zs: None,
            ze: None,
        };
        let mut result = None;
        self.m(&self.root, text, start, &mut st, &mut |end, st| {
            let s = st.zs.unwrap_or(start);
            let e = st.ze.unwrap_or(end).max(s);
            result = Some(Match {
                start: s,
                end: e,
                groups: st.caps.clone(),
            });
            true
        });
        result
    }

    fn eq(&self, a: char, b: char) -> bool {
        a == b || (self.ignore_case && a.to_lowercase().eq(b.to_lowercase()))
    }

    /// Matches one char against a single-char node; `None` for nodes that aren't one char.
    fn single(&self, node: &Node, c: char) -> Option<bool> {
        Some(match node {
            Node::Char(x) => self.eq(*x, c),
            Node::Any => c != '\n',
            Node::Class(k) => class_matches(*k, c),
            Node::Set { items, negated } => {
                let hit = items.iter().any(|it| match it {
                    SetItem::Class(k) => class_matches(*k, c),
                    SetItem::Range(lo, hi) => {
                        (*lo..=*hi).contains(&c)
                            || (self.ignore_case
                                && c.to_lowercase()
                                    .chain(c.to_uppercase())
                                    .any(|d| (*lo..=*hi).contains(&d)))
                    }
                });
                // A negated set never matches the end-of-line char.
                if *negated { !hit && c != '\n' } else { hit }
            }
            _ => return None,
        })
    }

    fn m(
        &self,
        node: &Node,
        t: &[char],
        i: usize,
        st: &mut State,
        k: &mut dyn FnMut(usize, &mut State) -> bool,
    ) -> bool {
        match node {
            Node::Char(_) | Node::Any | Node::Class(_) | Node::Set { .. } => {
                t.get(i).is_some_and(|c| self.single(node, *c) == Some(true)) && k(i + 1, st)
            }
            Node::Bol => i == 0 && k(i, st),
            Node::Eol => (i == t.len() || t[i] == '\n') && k(i, st),
            Node::WordStart => {
                t.get(i).is_some_and(|c| is_word_char(*c)) && (i == 0 || !is_word_char(t[i - 1])) && k(i, st)
            }
            Node::WordEnd => i > 0 && is_word_char(t[i - 1]) && t.get(i).is_none_or(|c| !is_word_char(*c)) && k(i, st),
            Node::Zs => {
                let old = st.zs.replace(i);
                k(i, st) || {
                    st.zs = old;
                    false
                }
            }
            Node::Ze => {
                let old = st.ze.replace(i);
                k(i, st) || {
                    st.ze = old;
                    false
                }
            }
            Node::Group(idx, inner) => self.m(inner, t, i, st, &mut |j, st| match idx {
                Some(g) => {
                    let old = st.caps[*g].replace((i, j));
                    k(j, st) || {
                        st.caps[*g] = old;
                        false
                    }
                }
                None => k(j, st),
            }),
            Node::Concat(items) => self.seq(items, t, i, st, k),
            Node::Alt(branches) => branches.iter().any(|b| self.m(b, t, i, st, k)),
            Node::Repeat { node, min, max, greedy } => {
                if self.single(node, ' ').is_some() {
                    // One char per step: count the run, then try lengths without recursion.
                    let mut n = 0;
                    while n < *max && t.get(i + n).is_some_and(|c| self.single(node, *c) == Some(true)) {
                        n += 1;
                    }
                    if n < *min {
                        return false;
                    }
                    if *greedy {
                        (*min..=n).rev().any(|c| k(i + c, st))
                    } else {
                        (*min..=n).any(|c| k(i + c, st))
                    }
                } else {
                    self.rep(node, *min, *max, *greedy, 0, t, i, st, k)
                }
            }
        }
    }

    fn seq(
        &self,
        items: &[Node],
        t: &[char],
        i: usize,
        st: &mut State,
        k: &mut dyn FnMut(usize, &mut State) -> bool,
    ) -> bool {
        match items.split_first() {
            None => k(i, st),
            Some((first, rest)) => self.m(first, t, i, st, &mut |j, st| self.seq(rest, t, j, st, k)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rep(
        &self,
        node: &Node,
        min: usize,
        max: usize,
        greedy: bool,
        count: usize,
        t: &[char],
        i: usize,
        st: &mut State,
        k: &mut dyn FnMut(usize, &mut State) -> bool,
    ) -> bool {
        let more = |st: &mut State, k: &mut dyn FnMut(usize, &mut State) -> bool| {
            count < max
                && self.m(node, t, i, st, &mut |j, st| {
                    // An empty iteration past the minimum would loop forever.
                    (j != i || count < min) && self.rep(node, min, max, greedy, count + 1, t, j, st, k)
                })
        };
        if count < min {
            return more(st, k);
        }
        if greedy {
            more(st, k) || k(i, st)
        } else {
            k(i, st) || more(st, k)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(p: &str, s: &str) -> Option<(usize, usize)> {
        let t: Vec<char> = s.chars().collect();
        Regex::new(p, false, false)
            .unwrap()
            .find_at(&t, 0)
            .map(|m| (m.start, m.end))
    }

    #[test]
    fn basics() {
        assert_eq!(find("b.d", "abcde"), Some((1, 4)));
        assert_eq!(find("a*", "aaab"), Some((0, 3)));
        assert_eq!(find("x\\+", "axxx"), Some((1, 4)));
        assert_eq!(find("colou\\=r", "color"), Some((0, 5)));
        assert_eq!(find("^ab", "xab"), None);
        assert_eq!(find("ab$", "xab"), Some((1, 3)));
        assert_eq!(find("[0-9]\\+", "ab123c"), Some((2, 5)));
        assert_eq!(find("[^a-c]", "abcd"), Some((3, 4)));
        assert_eq!(find("\\<is\\>", "this is"), Some((5, 7)));
        assert_eq!(find("foo\\|bar", "xbar"), Some((1, 4)));
        assert_eq!(find("a\\{2,3}", "aaaa"), Some((0, 3)));
        assert_eq!(find("a\\{-1,}", "aaaa"), Some((0, 1)));
        assert_eq!(find("foo\\zsbar", "foobar"), Some((3, 6)));
        assert_eq!(find("\\v(ab)+", "ababx"), Some((0, 4)));
        assert_eq!(find("\\V.*", "a.*b"), Some((1, 3)));
        assert_eq!(find("\\s\\+$", "ab  "), Some((2, 4)));
        assert_eq!(find("[[:digit:]]", "ab1"), Some((2, 3)));
        assert_eq!(find("\\(a\\|b\\)*c", "ababc"), Some((0, 5)));
        assert_eq!(find("x\\n", "abx\n"), Some((2, 4)));
    }

    #[test]
    fn case_rules() {
        let t: Vec<char> = "Hello".chars().collect();
        assert!(Regex::new("hello", true, true).unwrap().find_at(&t, 0).is_some());
        assert!(Regex::new("hEllo", true, true).unwrap().find_at(&t, 0).is_none());
        assert!(Regex::new("hEllo\\c", true, true).unwrap().find_at(&t, 0).is_some());
        assert!(Regex::new("hello\\C", true, true).unwrap().find_at(&t, 0).is_none());
    }

    #[test]
    fn groups() {
        let t: Vec<char> = "key = value".chars().collect();
        let m = Regex::new("\\(\\w\\+\\) = \\(\\w\\+\\)", false, false)
            .unwrap()
            .find_at(&t, 0)
            .unwrap();
        assert_eq!(m.groups[1], Some((0, 3)));
        assert_eq!(m.groups[2], Some((6, 11)));
    }

    /// Random patterns match the same with the check of the first char as without it.
    #[test]
    fn first_char_check_changes_nothing() {
        const PARTS: &[&str] = &[
            "a", "b", "B", "é", " ", ".", "\\w", "\\s", "\\u", "[ab]", "[^a]", "[A-C]", "^", "$", "\\n", "\\<", "\\>",
            "\\zs", "\\ze", "\\(", "\\%(", "\\)", "\\)", "\\|", "*", "\\+", "\\=", "\\{2}", "\\{0}", "\\{-1,}", "\\c",
        ];
        const CHARS: &[char] = &['a', 'b', 'A', 'B', 'é', 'É', ' ', '_'];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 32) as usize % n
        };
        let (mut checked, mut found) = (0, 0);
        for _ in 0..40_000 {
            let pattern: String = (0..1 + next(6)).map(|_| PARTS[next(PARTS.len())]).collect();
            let Ok(with) = Regex::new(&pattern, next(2) == 0, true) else {
                continue;
            };
            let without = Regex {
                first: None,
                ..with.clone()
            };
            let mut text: Vec<char> = (0..next(8)).map(|_| CHARS[next(CHARS.len())]).collect();
            if next(2) == 0 {
                text.push('\n');
            }
            for at in 0..=text.len() {
                let want = without.match_here(&text, at);
                assert_eq!(with.match_here(&text, at), want, "{pattern:?} at {at} of {text:?}");
                if with.first.is_some() {
                    checked += 1;
                    found += usize::from(want.is_some());
                }
            }
        }
        assert!(checked > 10_000 && found > 1_000, "{checked} checked, {found} found");
    }
}
