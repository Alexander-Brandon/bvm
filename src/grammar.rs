//! The Normal and Visual mode key grammar:
//! `[count] ["register] [count] operator [count] (motion | text object)` and the
//! simple commands. Keys arrive one at a time; the editor re-parses the pending
//! keys after each and acts once a command is complete.

use crate::keys::{self, ctrl};
use crate::pairs::Around;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindKind {
    /// `f`: onto the char, forward.
    To,
    /// `t`: up to the char, forward.
    Till,
    /// `F`
    BackTo,
    /// `T`
    BackTill,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    /// Space: right, wrapping to the next line.
    SpaceRight,
    /// Backspace: left, wrapping to the previous line.
    BackLeft,
    Up,
    Down,
    /// `gk`: a row on screen up, when lines wrap.
    RowUp,
    /// `gj`
    RowDown,
    WordForward(bool),
    WordBackward(bool),
    WordEnd(bool),
    WordEndBackward(bool),
    LineStart,
    FirstNonBlank,
    LineEnd,
    LastNonBlank,
    Column,
    /// `G`: last line, or line [count].
    LastLine,
    /// `gg`: first line, or line [count].
    FirstLine,
    /// `+` and Enter.
    LineDown,
    /// `-`
    LineUp,
    /// `_`
    LineDownFirst,
    Find(FindKind, char),
    RepeatFind,
    RepeatFindReverse,
    MatchPair,
    ParagraphForward,
    ParagraphBackward,
    SentenceForward,
    SentenceBackward,
    ScreenTop,
    ScreenMiddle,
    ScreenBottom,
    SearchNext,
    SearchPrevious,
    /// `*` and `#`
    SearchWord {
        forward: bool,
    },
    /// `/pattern` or `?pattern`, filled in once the prompt is done.
    Search {
        pattern: String,
        forward: bool,
        /// Where to go from the match.
        offset: Option<crate::find::Offset>,
    },
    /// `'x` (line) or `` `x `` (exact position).
    Mark {
        name: char,
        exact: bool,
    },
    /// One a plugin claimed: its keys.
    Plugin(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Delete,
    Change,
    Yank,
    Indent,
    Outdent,
    Reindent,
    Lower,
    Upper,
    ToggleCase,
    Rot13,
    Format,
    /// `gc`: comments lines, or uncomments them when they all are.
    Comment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Object {
    /// `w W s p ( [ { < " ' ` t`; closing brackets and `b B` are mapped to these.
    /// For a plugin's object, the char as typed.
    pub kind: char,
    pub inner: bool,
    /// A plugin claimed `kind`.
    pub plugin: bool,
}

/// The motion keys and object chars that enabled plugins claim. A claim wins
/// over mmte's own keys; where a longer form of mmte's or another plugin's
/// could still follow, the parser waits for it, and Enter ends the wait.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Claims {
    pub motions: Vec<String>,
    pub objects: Vec<char>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Motion(Motion),
    Object(Object),
    /// The doubled operator: `dd`, `gUU`.
    Lines,
    /// `gn` / `gN`: the next (or previous) match of the last search.
    Match {
        forward: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisualKind {
    Char,
    Line,
    Block,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertAt {
    /// `i`
    Before,
    /// `a`
    After,
    /// `I`
    LineStart,
    /// `gI`
    Column0,
    /// `A`
    LineEnd,
    /// `o`
    Below,
    /// `O`
    Above,
    /// `gi`
    LastInsert,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    Move(Motion),
    Operate(Op, Target),
    /// An operator waiting for a `/` or `?` prompt.
    OperateSearch(Op, bool),
    /// `/` or `?` in Normal or Visual mode.
    SearchPrompt(bool),
    Insert(InsertAt),
    DeleteChar,
    DeleteCharBefore,
    DeleteToEnd,
    ChangeToEnd,
    Substitute,
    SubstituteLine,
    YankToEnd,
    Put {
        before: bool,
        cursor_after: bool,
    },
    /// `ys`: this around what the target covers.
    Wrap(Target, Around),
    /// `ds`: the pair around the cursor goes.
    Unwrap(char),
    /// `cs`: it becomes another.
    Rewrap(char, Around),
    Join {
        spaces: bool,
    },
    Replace(char),
    ReplaceMode,
    ToggleCaseChar,
    Undo,
    Redo,
    /// `Ctrl-o` and `Ctrl-i` (Tab): back and forward through the jump list.
    JumpOlder,
    JumpNewer,
    Visual(VisualKind),
    ReselectVisual,
    Repeat,
    Record(char),
    Execute(char),
    SetMark(char),
    CommandLine,
    RepeatSubstitute,
    HalfPage {
        down: bool,
    },
    /// `zt` `zz` `zb`; `true` also moves to the first non-blank (`z<CR>` `z.` `z-`).
    Scroll(ScrollTo, bool),
    /// `gn` / `gN`: select the next (previous) match of the last search, or
    /// in Visual mode stretch the selection to it.
    SelectMatch {
        forward: bool,
    },
    /// `Ctrl-e` (down) and `Ctrl-y`.
    ScrollLines {
        down: bool,
    },
    /// `Ctrl-a` / `Ctrl-x` (`subtract`); `g Ctrl-a` in Visual mode is `progressive`.
    Increment {
        subtract: bool,
        progressive: bool,
    },
    Page {
        down: bool,
    },
    WriteQuit,
    QuitDiscard,
    Escape,
    // Visual mode only.
    VisualOperate(Op),
    VisualObject(Object),
    /// `Ctrl-c`: the selection goes to the system clipboard.
    VisualCopy,
    VisualSwap {
        block_corner: bool,
    },
    VisualInsert {
        append: bool,
    },
    /// `S`
    VisualWrap(Around),
    VisualChangeLines,
    VisualDeleteLines,
    VisualYankLines,
    VisualReplace(char),
    VisualPut {
        keep_register: bool,
    },
    VisualJoin {
        spaces: bool,
    },
}

/// Where `z` puts the cursor's line in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollTo {
    Top,
    Middle,
    Bottom,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    pub count: Option<usize>,
    pub register: Option<char>,
    pub act: Act,
}

impl Cmd {
    pub fn count1(&self) -> usize {
        self.count.unwrap_or(1).max(1)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    Done(Cmd),
    Incomplete,
    Invalid,
}

enum Stop {
    More,
    Bad,
}

struct P<'a> {
    c: &'a [char],
    i: usize,
    claims: &'a Claims,
    /// No more keys are coming (Enter was pressed): a claimed motion that a
    /// longer one could extend is taken as it is.
    eof: bool,
}

impl P<'_> {
    fn next(&mut self) -> Result<char, Stop> {
        let c = *self.c.get(self.i).ok_or(Stop::More)?;
        self.i += 1;
        Ok(c)
    }

    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }

    fn count(&mut self) -> Option<usize> {
        let start = self.i;
        while let Some(d) = self.peek().filter(|c| c.is_ascii_digit()) {
            if d == '0' && self.i == start {
                break;
            }
            self.i += 1;
        }
        (self.i > start).then(|| {
            self.c[start..self.i]
                .iter()
                .collect::<String>()
                .parse::<usize>()
                .unwrap_or(usize::MAX / 2)
                .min(999_999)
        })
    }
}

fn mul(a: Option<usize>, b: Option<usize>) -> Option<usize> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.saturating_mul(b).min(999_999)),
        (a, b) => a.or(b),
    }
}

pub fn parse(keys: &str, visual: bool) -> Parsed {
    parse_with(keys, visual, &Claims::default(), false)
}

/// [`parse`] with the plugins' claims; `eof` says no more keys are coming.
pub fn parse_with(keys: &str, visual: bool, claims: &Claims, eof: bool) -> Parsed {
    let chars: Vec<char> = keys.chars().collect();
    let mut p = P {
        c: &chars,
        i: 0,
        claims,
        eof,
    };
    match command(&mut p, visual) {
        Ok(cmd) if p.i == chars.len() => Parsed::Done(cmd),
        Ok(_) | Err(Stop::Bad) => Parsed::Invalid,
        Err(Stop::More) => Parsed::Incomplete,
    }
}

fn command(p: &mut P, visual: bool) -> Result<Cmd, Stop> {
    let mut count = p.count();
    let mut register = None;
    if p.peek() == Some('"') {
        p.i += 1;
        let r = p.next()?;
        if !crate::registers::Registers::valid_name(r) {
            return Err(Stop::Bad);
        }
        register = Some(r);
        count = mul(count, p.count());
    }
    let act = claimed(
        p,
        |p| {
            let c = p.next()?;
            if visual {
                visual_act(p, c)
            } else {
                normal_act(p, c, &mut count)
            }
        },
        Act::Move,
    )?;
    Ok(Cmd { count, register, act })
}

/// A plugin's motion if one is claimed at `p.i`, else what `builtin` parses
/// there. A claim wins over mmte's own keys, unless mmte's (or another
/// plugin's) longer form was typed or could still be.
fn claimed<T>(
    p: &mut P,
    builtin: impl FnOnce(&mut P) -> Result<T, Stop>,
    wrap: impl FnOnce(Motion) -> T,
) -> Result<T, Stop> {
    if p.claims.motions.is_empty() {
        return builtin(p);
    }
    let rest = &p.c[p.i..];
    if rest.is_empty() {
        return Err(Stop::More);
    }
    let starts = |k: &str, with: &[char]| k.chars().zip(with).all(|(a, b)| a == *b);
    let longer = p
        .claims
        .motions
        .iter()
        .any(|k| k.chars().count() > rest.len() && starts(k, rest));
    if longer && !p.eof {
        return Err(Stop::More);
    }
    let full = p
        .claims
        .motions
        .iter()
        .filter(|k| k.chars().count() <= rest.len() && starts(k, rest))
        .max_by_key(|k| k.chars().count())
        .cloned();
    let Some(key) = full else {
        return builtin(p);
    };
    let (start, len) = (p.i, key.chars().count());
    match builtin(p) {
        Ok(v) if p.i - start > len => return Ok(v),
        Err(Stop::More) if !p.eof => return Err(Stop::More),
        _ => {}
    }
    p.i = start + len;
    Ok(wrap(Motion::Plugin(key)))
}

fn operator(c: char, p: &mut P) -> Result<Option<Op>, Stop> {
    Ok(Some(match c {
        'd' => Op::Delete,
        'c' => Op::Change,
        'y' => Op::Yank,
        '>' => Op::Indent,
        '<' => Op::Outdent,
        '=' => Op::Reindent,
        'g' => match p.peek() {
            Some('u') => Op::Lower,
            Some('U') => Op::Upper,
            Some('~') => Op::ToggleCase,
            Some('?') => Op::Rot13,
            Some('q') => Op::Format,
            Some('c') => Op::Comment,
            None => return Err(Stop::More),
            _ => return Ok(None),
        },
        _ => return Ok(None),
    }))
}

/// What follows an operator: `t` is its first key, `c` the operator's.
fn op_target(p: &mut P, op: Op, c: char, op_keys: &str, t: char) -> Result<Act, Stop> {
    // The doubled form: dd, >>, gUU, gUgU, g??, gqq, gcc.
    let last = op_keys.chars().last().unwrap();
    if t == 'g' && matches!(p.peek(), Some('n' | 'N')) {
        let forward = p.next()? == 'n';
        return Ok(Act::Operate(op, Target::Match { forward }));
    }
    if t == last {
        return Ok(Act::Operate(op, Target::Lines));
    }
    if c == 'g' && t == 'g' {
        if p.next()? == last {
            return Ok(Act::Operate(op, Target::Lines));
        }
        p.i -= 2;
        let m = motion(p, p.c[p.i])?;
        return Ok(Act::Operate(op, Target::Motion(m)));
    }
    if t == 'i' || t == 'a' {
        return Ok(Act::Operate(op, Target::Object(object(p, t == 'i')?)));
    }
    if t == '/' || t == '?' {
        return Ok(Act::OperateSearch(op, t == '/'));
    }
    Ok(Act::Operate(op, Target::Motion(motion_from(p, t)?)))
}

/// What follows `ys`, `cs` or `ds`.
fn surround(p: &mut P, op: Op, count: &mut Option<usize>) -> Result<Act, Stop> {
    if op != Op::Yank {
        let what = char_arg(p)?;
        return Ok(match op {
            Op::Delete => Act::Unwrap(what),
            _ => Act::Rewrap(what, around(p)?),
        });
    }
    *count = mul(*count, p.count());
    let act = claimed(
        p,
        |p| {
            let t = p.next()?;
            op_target(p, op, 's', "s", t)
        },
        |m| Act::Operate(op, Target::Motion(m)),
    )?;
    match act {
        Act::Operate(_, target) => Ok(Act::Wrap(target, around(p)?)),
        _ => Err(Stop::Bad),
    }
}

/// The char for what goes around a text. `t` or `<` starts a tag, up to `>` or Enter.
fn around(p: &mut P) -> Result<Around, Stop> {
    let c = char_arg(p)?;
    if c != 't' && c != '<' {
        return Around::of(c).ok_or(Stop::Bad);
    }
    let mut inside = String::new();
    loop {
        match char_arg(p)? {
            '>' | keys::ENTER => return Around::tag(&inside).ok_or(Stop::Bad),
            keys::BS => drop(inside.pop()),
            c => inside.push(c),
        }
    }
}

fn normal_act(p: &mut P, c: char, count: &mut Option<usize>) -> Result<Act, Stop> {
    let start = p.i - 1;
    if let Some(op) = operator(c, p)? {
        if c == 'g' {
            p.i += 1;
        }
        // `ys`, `cs` and `ds`, `s` being no motion.
        if matches!(op, Op::Yank | Op::Change | Op::Delete) && p.peek() == Some('s') {
            p.i += 1;
            return surround(p, op, count);
        }
        let op_keys: String = p.c[start..p.i].iter().collect();
        *count = mul(*count, p.count());
        return claimed(
            p,
            |p| {
                let t = p.next()?;
                op_target(p, op, c, &op_keys, t)
            },
            |m| Act::Operate(op, Target::Motion(m)),
        );
    }
    Ok(match c {
        'i' => Act::Insert(InsertAt::Before),
        'a' => Act::Insert(InsertAt::After),
        'I' => Act::Insert(InsertAt::LineStart),
        'A' => Act::Insert(InsertAt::LineEnd),
        'o' => Act::Insert(InsertAt::Below),
        'O' => Act::Insert(InsertAt::Above),
        'x' | keys::DEL => Act::DeleteChar,
        'X' => Act::DeleteCharBefore,
        'D' => Act::DeleteToEnd,
        'C' => Act::ChangeToEnd,
        's' => Act::Substitute,
        'S' => Act::SubstituteLine,
        'Y' => Act::YankToEnd,
        'p' => Act::Put {
            before: false,
            cursor_after: false,
        },
        'P' => Act::Put {
            before: true,
            cursor_after: false,
        },
        'J' => Act::Join { spaces: true },
        'r' => Act::Replace(char_arg(p)?),
        'R' => Act::ReplaceMode,
        '~' => Act::ToggleCaseChar,
        'u' => Act::Undo,
        c if c == ctrl('r') => Act::Redo,
        c if c == ctrl('o') => Act::JumpOlder,
        keys::TAB => Act::JumpNewer,
        'v' => Act::Visual(VisualKind::Char),
        'V' => Act::Visual(VisualKind::Line),
        c if c == ctrl('v') => Act::Visual(VisualKind::Block),
        '.' => Act::Repeat,
        'q' => {
            let r = p.next()?;
            if r.is_ascii_alphanumeric() || r == '"' {
                Act::Record(r)
            } else {
                return Err(Stop::Bad);
            }
        }
        '@' => {
            let r = p.next()?;
            if r.is_ascii_alphanumeric() || "@:\".-+*".contains(r) {
                Act::Execute(r)
            } else {
                return Err(Stop::Bad);
            }
        }
        'm' => {
            let r = p.next()?;
            if r.is_ascii_alphabetic() || "'`[]<>".contains(r) {
                Act::SetMark(r)
            } else {
                return Err(Stop::Bad);
            }
        }
        ':' => Act::CommandLine,
        '/' => Act::SearchPrompt(true),
        '?' => Act::SearchPrompt(false),
        '&' => Act::RepeatSubstitute,
        c if c == ctrl('d') => Act::HalfPage { down: true },
        c if c == ctrl('u') => Act::HalfPage { down: false },
        c if c == ctrl('e') => Act::ScrollLines { down: true },
        c if c == ctrl('y') => Act::ScrollLines { down: false },
        c if c == ctrl('a') => Act::Increment {
            subtract: false,
            progressive: false,
        },
        c if c == ctrl('x') => Act::Increment {
            subtract: true,
            progressive: false,
        },
        'z' => z_scroll(p)?,
        c if c == ctrl('f') || c == keys::PAGE_DOWN => Act::Page { down: true },
        c if c == ctrl('b') || c == keys::PAGE_UP => Act::Page { down: false },
        keys::ESC => Act::Escape,
        'Z' => match p.next()? {
            'Z' => Act::WriteQuit,
            'Q' => Act::QuitDiscard,
            _ => return Err(Stop::Bad),
        },
        'g' => match p.next()? {
            'n' => Act::SelectMatch { forward: true },
            'N' => Act::SelectMatch { forward: false },
            'i' => Act::Insert(InsertAt::LastInsert),
            'I' => Act::Insert(InsertAt::Column0),
            'J' => Act::Join { spaces: false },
            'v' => Act::ReselectVisual,
            'p' => Act::Put {
                before: false,
                cursor_after: true,
            },
            'P' => Act::Put {
                before: true,
                cursor_after: true,
            },
            _ => {
                p.i -= 2;
                Act::Move(motion(p, 'g')?)
            }
        },
        c => {
            p.i -= 1;
            Act::Move(motion(p, c)?)
        }
    })
}

fn visual_act(p: &mut P, c: char) -> Result<Act, Stop> {
    let start = p.i;
    if let Some(op) = operator(c, p)? {
        if c == 'g' {
            p.i += 1;
        }
        return Ok(Act::VisualOperate(op));
    }
    p.i = start;
    Ok(match c {
        'x' | keys::DEL => Act::VisualOperate(Op::Delete),
        's' => Act::VisualOperate(Op::Change),
        '~' => Act::VisualOperate(Op::ToggleCase),
        'u' => Act::VisualOperate(Op::Lower),
        'U' => Act::VisualOperate(Op::Upper),
        'X' | 'D' => Act::VisualDeleteLines,
        'Y' => Act::VisualYankLines,
        'C' | 'R' => Act::VisualChangeLines,
        'S' => Act::VisualWrap(around(p)?),
        'r' => Act::VisualReplace(char_arg(p)?),
        'J' => Act::VisualJoin { spaces: true },
        'p' => Act::VisualPut { keep_register: false },
        'P' => Act::VisualPut { keep_register: true },
        'o' => Act::VisualSwap { block_corner: false },
        'O' => Act::VisualSwap { block_corner: true },
        'I' => Act::VisualInsert { append: false },
        'A' => Act::VisualInsert { append: true },
        'i' | 'a' => Act::VisualObject(object(p, c == 'i')?),
        'v' => Act::Visual(VisualKind::Char),
        'V' => Act::Visual(VisualKind::Line),
        c if c == ctrl('v') => Act::Visual(VisualKind::Block),
        ':' => Act::CommandLine,
        '/' => Act::SearchPrompt(true),
        '?' => Act::SearchPrompt(false),
        keys::ESC => Act::Escape,
        c if c == ctrl('c') => Act::VisualCopy,
        c if c == ctrl('d') => Act::HalfPage { down: true },
        c if c == ctrl('u') => Act::HalfPage { down: false },
        c if c == ctrl('e') => Act::ScrollLines { down: true },
        c if c == ctrl('y') => Act::ScrollLines { down: false },
        c if c == ctrl('a') || c == ctrl('x') => Act::Increment {
            subtract: c == ctrl('x'),
            progressive: false,
        },
        'z' => z_scroll(p)?,
        'g' => match p.next()? {
            'n' => Act::SelectMatch { forward: true },
            'N' => Act::SelectMatch { forward: false },
            'J' => Act::VisualJoin { spaces: false },
            'v' => Act::ReselectVisual,
            c if c == ctrl('a') || c == ctrl('x') => Act::Increment {
                subtract: c == ctrl('x'),
                progressive: true,
            },
            _ => {
                p.i -= 2;
                Act::Move(motion(p, 'g')?)
            }
        },
        c => {
            p.i -= 1;
            Act::Move(motion(p, c)?)
        }
    })
}

/// The key after `z`.
fn z_scroll(p: &mut P) -> Result<Act, Stop> {
    Ok(match p.next()? {
        't' => Act::Scroll(ScrollTo::Top, false),
        keys::ENTER => Act::Scroll(ScrollTo::Top, true),
        'z' => Act::Scroll(ScrollTo::Middle, false),
        '.' => Act::Scroll(ScrollTo::Middle, true),
        'b' => Act::Scroll(ScrollTo::Bottom, false),
        '-' => Act::Scroll(ScrollTo::Bottom, true),
        _ => return Err(Stop::Bad),
    })
}

fn char_arg(p: &mut P) -> Result<char, Stop> {
    match p.next()? {
        keys::ESC => Err(Stop::Bad),
        c if c == ctrl('c') => Err(Stop::Bad),
        c => Ok(c),
    }
}

/// Parses a motion whose first char is at `p.i`.
fn motion(p: &mut P, first: char) -> Result<Motion, Stop> {
    p.i += 1;
    motion_from(p, first)
}

/// Parses a motion whose first char `c` was already consumed.
fn motion_from(p: &mut P, c: char) -> Result<Motion, Stop> {
    use Motion::*;
    Ok(match c {
        'h' | keys::LEFT => Left,
        'l' | keys::RIGHT => Right,
        ' ' => SpaceRight,
        keys::BS => BackLeft,
        'j' | keys::DOWN => Down,
        'k' | keys::UP => Up,
        c if c == ctrl('n') || c == ctrl('j') => Down,
        c if c == ctrl('p') => Up,
        'w' => WordForward(false),
        'W' => WordForward(true),
        'b' => WordBackward(false),
        'B' => WordBackward(true),
        'e' => WordEnd(false),
        'E' => WordEnd(true),
        '0' | keys::HOME => LineStart,
        '^' => FirstNonBlank,
        '$' | keys::END => LineEnd,
        '|' => Column,
        'G' => LastLine,
        '+' | keys::ENTER => LineDown,
        '-' => LineUp,
        '_' => LineDownFirst,
        'f' => Find(FindKind::To, char_arg(p)?),
        't' => Find(FindKind::Till, char_arg(p)?),
        'F' => Find(FindKind::BackTo, char_arg(p)?),
        'T' => Find(FindKind::BackTill, char_arg(p)?),
        ';' => RepeatFind,
        ',' => RepeatFindReverse,
        '%' => MatchPair,
        '}' => ParagraphForward,
        '{' => ParagraphBackward,
        ')' => SentenceForward,
        '(' => SentenceBackward,
        'H' => ScreenTop,
        'M' => ScreenMiddle,
        'L' => ScreenBottom,
        'n' => SearchNext,
        'N' => SearchPrevious,
        '*' => SearchWord { forward: true },
        '#' => SearchWord { forward: false },
        '\'' | '`' => {
            let name = p.next()?;
            if name.is_ascii_alphanumeric() || "'`[]<>.^\"".contains(name) {
                Mark { name, exact: c == '`' }
            } else {
                return Err(Stop::Bad);
            }
        }
        // The key after these belongs to them: `]x` must not run `x`.
        '[' | ']' => {
            p.next()?;
            return Err(Stop::Bad);
        }
        'g' => match p.next()? {
            'g' => FirstLine,
            'e' => WordEndBackward(false),
            'E' => WordEndBackward(true),
            '_' => LastNonBlank,
            '0' => LineStart,
            '$' => LineEnd,
            'j' => RowDown,
            'k' => RowUp,
            _ => return Err(Stop::Bad),
        },
        _ => return Err(Stop::Bad),
    })
}

fn object(p: &mut P, inner: bool) -> Result<Object, Stop> {
    let c = p.next()?;
    if p.claims.objects.contains(&c) {
        return Ok(Object {
            kind: c,
            inner,
            plugin: true,
        });
    }
    let kind = match c {
        c @ ('w' | 'W' | 's' | 'p' | '"' | '\'' | '`' | 't') => c,
        '(' | ')' | 'b' => '(',
        '{' | '}' | 'B' => '{',
        '[' | ']' => '[',
        '<' | '>' => '<',
        _ => return Err(Stop::Bad),
    };
    Ok(Object {
        kind,
        inner,
        plugin: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done(s: &str) -> Cmd {
        match parse(s, false) {
            Parsed::Done(c) => c,
            other => panic!("{s}: {other:?}"),
        }
    }

    #[test]
    fn counts_multiply() {
        let c = done("2d3w");
        assert_eq!(c.count, Some(6));
        assert_eq!(
            c.act,
            Act::Operate(Op::Delete, Target::Motion(Motion::WordForward(false)))
        );
        let c = done("\"a2yy");
        assert_eq!((c.register, c.count), (Some('a'), Some(2)));
        assert_eq!(c.act, Act::Operate(Op::Yank, Target::Lines));
    }

    #[test]
    fn plugin_claims() {
        let claims = Claims {
            motions: vec!["]a".into(), "w".into()],
            objects: vec!['a'],
        };
        let done = |s: &str| match parse_with(s, false, &claims, false) {
            Parsed::Done(c) => c,
            other => panic!("{s}: {other:?}"),
        };
        let c = done("2d3]a");
        assert_eq!(c.count, Some(6));
        assert_eq!(
            c.act,
            Act::Operate(Op::Delete, Target::Motion(Motion::Plugin("]a".into())))
        );
        assert_eq!(done("w").act, Act::Move(Motion::Plugin("w".into())));
        assert_eq!(
            done("cia").act,
            Act::Operate(
                Op::Change,
                Target::Object(Object {
                    kind: 'a',
                    inner: true,
                    plugin: true
                })
            )
        );
        assert_eq!(parse_with("]", false, &claims, false), Parsed::Incomplete);
        // mmte's own keys still parse around the claims.
        assert_eq!(done("dd").act, Act::Operate(Op::Delete, Target::Lines));
        assert_eq!(done("ci(").act, done("cib").act);
    }

    #[test]
    fn incomplete_and_invalid() {
        assert_eq!(parse("d", false), Parsed::Incomplete);
        assert_eq!(parse("2", false), Parsed::Incomplete);
        assert_eq!(parse("gU", false), Parsed::Incomplete);
        assert_eq!(parse("dz", false), Parsed::Invalid);
        for keys in ["]", "[", "3]", "d]", "\"a["] {
            assert_eq!(parse(keys, false), Parsed::Incomplete, "{keys}");
            assert_eq!(parse(&format!("{keys}x"), false), Parsed::Invalid, "{keys}x");
        }
        assert_eq!(parse("]", true), Parsed::Incomplete);
        assert_eq!(parse("]d", true), Parsed::Invalid);
        assert_eq!(parse("f\x1b", false), Parsed::Invalid);
    }

    #[test]
    fn g_forms() {
        assert_eq!(done("gUU").act, Act::Operate(Op::Upper, Target::Lines));
        assert_eq!(done("gUgU").act, Act::Operate(Op::Upper, Target::Lines));
        assert_eq!(
            done("gUgg").act,
            Act::Operate(Op::Upper, Target::Motion(Motion::FirstLine))
        );
        assert_eq!(
            done("gUiw").act,
            Act::Operate(
                Op::Upper,
                Target::Object(Object {
                    kind: 'w',
                    inner: true,
                    plugin: false
                })
            )
        );
        assert_eq!(
            done("dgg").act,
            Act::Operate(Op::Delete, Target::Motion(Motion::FirstLine))
        );
        assert_eq!(done("gg").act, Act::Move(Motion::FirstLine));
        assert_eq!(
            done("ci)").act,
            Act::Operate(
                Op::Change,
                Target::Object(Object {
                    kind: '(',
                    inner: true,
                    plugin: false
                })
            )
        );
        assert_eq!(done("0").act, Act::Move(Motion::LineStart));
        assert_eq!(done("10G").count, Some(10));
    }
}
