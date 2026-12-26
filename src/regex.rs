//! A small backtracking engine for the patterns of search and `:s`, without
//! pulling in a regex crate.
//!
//! Supported: the four magic levels (`\v \m \M \V`), `. * \+ \= \? \{n,m} \{-n,m}`,
//! `^ $`, `[...]` with ranges and `[:class:]`, `\s \S \d \D \w \W \a \A \l \L \u \U
//! \x \X \h \H`, `\< \>`, `\( \)`, `\%( \)`, `\|`, `\zs \ze`, `\c \C`, `\t \e \n`.
//! Matching works on one line at a time; the text may end in `\n`, which `\n` matches.
//!
//! A pattern becomes a list of steps ([`Op`]) that [`Machine`] runs, trying the choices
//! in order. What is left to try is on a stack of its own, so a long line can't overflow
//! the program's. A choice that failed once is remembered and not tried again, and
//! there is a limit to the work: see [`Regex::gave_up`].

use std::cell::Cell;
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};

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
    ops: Vec<Op>,
    groups: usize,
    loops: usize,
    /// Steps left for lines that take more than their share.
    pool: Cell<usize>,
    gave_up: Cell<bool>,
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

/// One step of a compiled pattern. The numbers are places in the list of them.
#[derive(Debug, Clone)]
enum Op {
    /// Takes a char that this one-char node matches.
    One(Node),
    /// `Bol`, `Eol`, `WordStart` or `WordEnd`.
    At(Node),
    /// Keeps the place in a slot.
    Mark(usize),
    /// The end of group `n`.
    Close(usize),
    Jump(usize),
    /// Each of these in turn.
    Split(Vec<usize>),
    /// A repeated one-char node.
    Run {
        node: Node,
        min: usize,
        max: usize,
        greedy: bool,
    },
    /// The start of a repeated group, before each round: the round is the step after the
    /// next, what follows the loop is at `exit`.
    Loop {
        id: usize,
        min: usize,
        max: usize,
        greedy: bool,
        exit: usize,
    },
    /// The start of a round.
    Enter(usize),
    /// The end of one; the loop is at `top`.
    Again {
        id: usize,
        min: usize,
        max: usize,
        top: usize,
    },
    /// Out of the loop.
    Leave(usize),
    Done,
}

const NONE: usize = usize::MAX;
/// The slots for `\zs` and `\ze`. Three for each group follow (where it starts while it is
/// open, then the last one's start and end), then two for each loop: its rounds so
/// far, and where this one started.
const ZS: usize = 0;
const ZE: usize = 1;

fn group_slots(group: usize) -> usize {
    2 + 3 * group
}

/// Steps a line may take for each of its chars before it draws on the pool.
const SHARE: usize = 64;
/// Steps in the pool: half a second or so, in a debug build too, where each is slower.
const POOL: usize = if cfg!(debug_assertions) { 4_000_000 } else { 40_000_000 };
/// For what runs on every key or frame.
const SMALL_POOL: usize = 1_000_000;
/// Steps before what failed is remembered; most searches never get there.
const PLAIN_STEPS: usize = 2_000;
/// The most to keep, in choices left to try and in failed ones.
const MOST_KEPT: usize = 4_000_000;

/// Something to go back to.
enum Back {
    Try {
        op: usize,
        at: usize,
    },
    /// The other lengths of a [`Op::Run`] that starts at `at`: from `next` to `end`.
    Lengths {
        op: usize,
        at: usize,
        next: usize,
        end: usize,
    },
    /// A slot's value from before.
    Slot(usize, usize),
}

struct Compiler {
    ops: Vec<Op>,
    loops: usize,
}

impl Compiler {
    fn add(&mut self, node: &Node) {
        match node {
            Node::Char(_) | Node::Any | Node::Class(_) | Node::Set { .. } => self.ops.push(Op::One(node.clone())),
            Node::Bol | Node::Eol | Node::WordStart | Node::WordEnd => self.ops.push(Op::At(node.clone())),
            Node::Zs => self.ops.push(Op::Mark(ZS)),
            Node::Ze => self.ops.push(Op::Mark(ZE)),
            Node::Group(None, inner) => self.add(inner),
            Node::Group(Some(g), inner) => {
                self.ops.push(Op::Mark(group_slots(*g)));
                self.add(inner);
                self.ops.push(Op::Close(*g));
            }
            Node::Concat(items) => items.iter().for_each(|n| self.add(n)),
            Node::Alt(branches) => {
                let split = self.ops.len();
                self.ops.push(Op::Done);
                let (mut starts, mut ends) = (Vec::new(), Vec::new());
                for b in branches {
                    starts.push(self.ops.len());
                    self.add(b);
                    ends.push(self.ops.len());
                    self.ops.push(Op::Done);
                }
                let after = self.ops.len();
                self.ops[split] = Op::Split(starts);
                for e in ends {
                    self.ops[e] = Op::Jump(after);
                }
            }
            Node::Repeat { node, min, max, greedy } => {
                let (min, max, greedy) = (*min, *max, *greedy);
                if matches!(**node, Node::Char(_) | Node::Any | Node::Class(_) | Node::Set { .. }) {
                    let node = (**node).clone();
                    return self.ops.push(Op::Run { node, min, max, greedy });
                }
                let id = self.loops;
                self.loops += 1;
                let top = self.ops.len();
                self.ops.push(Op::Done);
                self.ops.push(Op::Enter(id));
                self.add(node);
                self.ops.push(Op::Again { id, min, max, top });
                let exit = self.ops.len();
                self.ops.push(Op::Leave(id));
                self.ops[top] = Op::Loop {
                    id,
                    min,
                    max,
                    greedy,
                    exit,
                };
            }
        }
    }
}

/// The state of a search in one line.
struct Machine<'a> {
    re: &'a Regex,
    text: &'a [char],
    slots: Vec<usize>,
    back: Vec<Back>,
    /// Choices tried without a match: they can't lead to one from another start either.
    failed: HashSet<(usize, usize, u64)>,
    steps: usize,
    /// Steps it may take in all.
    limit: usize,
}

impl Machine<'_> {
    fn set(&mut self, slot: usize, value: usize) {
        let old = std::mem::replace(&mut self.slots[slot], value);
        if old != value {
            self.back.push(Back::Slot(slot, old));
        }
    }

    /// The slot with the rounds of loop `id`; the next has where this one started.
    fn loop_slots(&self, id: usize) -> usize {
        group_slots(self.re.groups + 1) + 2 * id
    }

    /// Whether the choice at `op` was tried here before, with the loops as they are.
    fn seen(&mut self, op: usize, at: usize) -> bool {
        if self.steps < PLAIN_STEPS || self.failed.len() >= MOST_KEPT {
            return false;
        }
        let mut h = DefaultHasher::new();
        for l in self.slots[self.loop_slots(0)..].chunks(2) {
            // Of where a round started, only whether it has taken anything matters.
            (l[0], l[1] == at).hash(&mut h);
        }
        !self.failed.insert((op, at, h.finish()))
    }

    /// Goes back to the last choice that has something left to try.
    fn next_try(&mut self) -> Option<(usize, usize)> {
        loop {
            match self.back.pop()? {
                Back::Slot(slot, old) => self.slots[slot] = old,
                Back::Try { op, at } => return Some((op, at)),
                Back::Lengths { op, at, mut next, end } => {
                    // Straight past the lengths that the char after them rules out.
                    if let Op::One(node) = &self.re.ops[op + 1] {
                        let from = next;
                        let fits = |n: usize| {
                            let c = self.text.get(at + n);
                            c.is_some_and(|c| self.re.single(node, *c) == Some(true))
                        };
                        while next != end && !fits(next) {
                            next = if next < end { next + 1 } else { next - 1 };
                        }
                        self.steps += from.abs_diff(next) / 16;
                    }
                    if next != end {
                        let then = if next < end { next + 1 } else { next - 1 };
                        self.back.push(Back::Lengths {
                            op,
                            at,
                            next: then,
                            end,
                        });
                    }
                    return Some((op + 1, at + next));
                }
            }
        }
    }

    /// Runs the pattern from `start`. Returns where the match ends.
    fn run(&mut self, start: usize) -> Option<usize> {
        self.slots.fill(NONE);
        for id in 0..self.re.loops {
            let slot = self.loop_slots(id);
            self.slots[slot] = 0;
        }
        self.back.clear();
        let (mut op, mut at) = (0, start);
        let re = self.re;
        let t = self.text;
        loop {
            self.steps += 1;
            if self.steps > self.limit || self.back.len() > MOST_KEPT {
                re.gave_up.set(true);
                return None;
            }
            let next = match &re.ops[op] {
                Op::Done => return Some(at),
                Op::One(node) => t
                    .get(at)
                    .filter(|c| re.single(node, **c) == Some(true))
                    .map(|_| (op + 1, at + 1)),
                Op::At(node) => re.is_at(node, t, at).then_some((op + 1, at)),
                Op::Mark(slot) => {
                    self.set(*slot, at);
                    Some((op + 1, at))
                }
                Op::Close(g) => {
                    let slot = group_slots(*g);
                    self.set(slot + 1, self.slots[slot]);
                    self.set(slot + 2, at);
                    Some((op + 1, at))
                }
                Op::Jump(to) => Some((*to, at)),
                Op::Split(starts) => {
                    if self.seen(op, at) {
                        None
                    } else {
                        let later = starts[1..].iter().rev();
                        self.back.extend(later.map(|op| Back::Try { op: *op, at }));
                        Some((starts[0], at))
                    }
                }
                Op::Run { node, min, max, greedy } => {
                    if self.seen(op, at) {
                        None
                    } else {
                        let rest = t[at..].iter().take(*max);
                        let n = rest.take_while(|c| re.single(node, **c) == Some(true)).count();
                        self.steps += n / 8;
                        if n < *min {
                            None
                        } else {
                            let (next, end) = if *greedy { (n, *min) } else { (*min, n) };
                            self.back.push(Back::Lengths { op, at, next, end });
                            self.next_try()
                        }
                    }
                }
                Op::Loop {
                    id,
                    min,
                    max,
                    greedy,
                    exit,
                } => {
                    let rounds = self.slots[self.loop_slots(*id)];
                    if rounds < *min {
                        Some((op + 1, at))
                    } else if self.seen(op, at) {
                        None
                    } else if rounds >= *max {
                        Some((*exit, at))
                    } else {
                        let (first, then) = if *greedy { (op + 1, *exit) } else { (*exit, op + 1) };
                        self.back.push(Back::Try { op: then, at });
                        Some((first, at))
                    }
                }
                Op::Enter(id) => {
                    self.set(self.loop_slots(*id) + 1, at);
                    Some((op + 1, at))
                }
                Op::Again { id, min, max, top } => {
                    let slot = self.loop_slots(*id);
                    let rounds = self.slots[slot];
                    if self.slots[slot + 1] == at && rounds >= *min {
                        // A round that takes nothing past the least would go on forever.
                        None
                    } else {
                        // Without a most, how many there were past the least doesn't matter.
                        let most = if *max == usize::MAX { *min } else { *max };
                        self.set(slot, (rounds + 1).min(most));
                        self.set(slot + 1, NONE);
                        Some((*top, at))
                    }
                }
                Op::Leave(id) => {
                    let slot = self.loop_slots(*id);
                    self.set(slot, 0);
                    self.set(slot + 1, NONE);
                    Some((op + 1, at))
                }
            };
            (op, at) = next.or_else(|| self.next_try())?;
        }
    }

    fn found(&self, start: usize, end: usize) -> Match {
        let get = |slot: usize| Some(self.slots[slot]).filter(|v| *v != NONE);
        let from = get(ZS).unwrap_or(start);
        let group = |g: usize| Some((get(group_slots(g) + 1)?, get(group_slots(g) + 2)?));
        Match {
            start: from,
            end: get(ZE).unwrap_or(end).max(from),
            groups: (0..=self.re.groups).map(group).collect(),
        }
    }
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
        let mut c = Compiler {
            ops: Vec::new(),
            loops: 0,
        };
        c.add(&root);
        c.ops.push(Op::Done);
        Ok(Regex {
            ops: c.ops,
            loops: c.loops,
            pool: Cell::new(POOL),
            gave_up: Cell::new(false),
            groups: p.groups,
            ignore_case,
            first: (!empty).then_some(first),
        })
    }

    /// For searching on every key or frame: gives up sooner.
    pub fn quick(self) -> Regex {
        self.pool.set(SMALL_POOL);
        self
    }

    /// Whether a line took more work than there is time for, as a repeat inside a
    /// repeat can. That line may have a match that was not found.
    pub fn gave_up(&self) -> bool {
        self.gave_up.get()
    }

    /// An error when it [gave up](Regex::gave_up).
    pub fn finished(&self) -> Result<(), String> {
        if self.gave_up() {
            Err("E363: This pattern takes too much work on a line here".into())
        } else {
            Ok(())
        }
    }

    /// First match starting at or after `from`.
    pub fn find_at(&self, text: &[char], from: usize) -> Option<Match> {
        self.search(text, from, text.len())
    }

    /// The first match that starts from `from` to `to`.
    fn search(&self, text: &[char], from: usize, to: usize) -> Option<Match> {
        let share = SHARE * (text.len() + 16);
        let mut machine = None;
        let mut found = None;
        for start in from..=to {
            // Most places fail here, before anything is allocated.
            if let Some(first) = &self.first {
                let hit = text
                    .get(start)
                    .is_some_and(|c| first.iter().any(|n| self.single(n, *c) == Some(true)));
                if !hit {
                    continue;
                }
            }
            let m = machine.get_or_insert_with(|| Machine {
                re: self,
                text,
                slots: vec![NONE; group_slots(self.groups + 1) + 2 * self.loops],
                back: Vec::new(),
                failed: HashSet::new(),
                steps: 0,
                limit: share.saturating_add(self.pool.get()),
            });
            if let Some(end) = m.run(start) {
                found = Some(m.found(start, end));
                break;
            }
            if m.steps > m.limit || m.back.len() > MOST_KEPT {
                break;
            }
        }
        if let Some(m) = machine {
            let extra = m.steps.saturating_sub(share);
            self.pool.set(self.pool.get().saturating_sub(extra));
        }
        found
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
        self.search(text, start, start)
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

    /// Whether a node that takes no char matches at `i`.
    fn is_at(&self, node: &Node, t: &[char], i: usize) -> bool {
        let after = t.get(i).is_some_and(|c| is_word_char(*c));
        let before = i > 0 && is_word_char(t[i - 1]);
        match node {
            Node::Bol => i == 0,
            Node::Eol => t.get(i).is_none_or(|c| *c == '\n'),
            Node::WordStart => after && !before,
            Node::WordEnd => before && !after,
            _ => false,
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

    /// Each has a match that isn't there, in a stack the size of a thread's.
    #[test]
    fn long_lines_and_nested_repeats() {
        for (pattern, text) in [
            ("\\(ab\\)*c", "ab".repeat(200_000)),
            ("\\(a\\+\\)\\+b", "a".repeat(200)),
            ("\\(a*\\)*b", "a".repeat(200)),
            ("\\(a\\|a\\)*b", "a".repeat(200)),
            ("\\v(a|b|ab)*c", "ab".repeat(100)),
            (".*x", "a".repeat(5_000)),
        ] {
            let text: Vec<char> = text.chars().collect();
            let re = Regex::new(pattern, false, false).unwrap();
            assert_eq!(re.find_at(&text, 0), None, "{pattern}");
            assert!(!re.gave_up(), "{pattern}");
        }
        assert_eq!(find("\\(ab\\)*", &"ab".repeat(200_000)), Some((0, 400_000)));
        assert_eq!(find("\\(a\\+\\)\\+b", &("a".repeat(100) + "b")), Some((0, 101)));
    }

    #[test]
    fn gives_up_on_too_much_work() {
        let text = vec!['a'; 60_000];
        let re = Regex::new("\\(a\\+\\)\\+b", false, false).unwrap();
        assert_eq!(re.find_at(&text, 0), None);
        assert!(re.gave_up() && re.finished().is_err());
        // Other lines still have their share.
        assert!(re.find_at(&['a', 'b'], 0).is_some());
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
