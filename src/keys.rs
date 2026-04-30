//! Keys as chars. Every key the editor understands becomes one `char`, so key
//! sequences are plain strings: macros live in registers as text,
//! the grammar parses strings, and tests write keys like `<Esc>`.

use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

pub const ESC: char = '\x1b';
pub const ENTER: char = '\r';
/// Backspace has its own code, apart from Ctrl-h (`\x08`), so the two can be
/// bound separately. Ctrl-h with nothing bound to it still acts as Backspace.
pub const BS: char = '\u{e009}';
pub const TAB: char = '\t';
pub const DEL: char = '\x7f';
// Keys with no ASCII code use the private-use area.
pub const LEFT: char = '\u{e000}';
pub const RIGHT: char = '\u{e001}';
pub const UP: char = '\u{e002}';
pub const DOWN: char = '\u{e003}';
pub const HOME: char = '\u{e004}';
pub const END: char = '\u{e005}';
pub const PAGE_UP: char = '\u{e006}';
pub const PAGE_DOWN: char = '\u{e007}';
pub const S_TAB: char = '\u{e008}';
pub const C_LEFT: char = '\u{e010}';
pub const C_RIGHT: char = '\u{e011}';
pub const C_UP: char = '\u{e012}';
pub const C_DOWN: char = '\u{e013}';
pub const C_HOME: char = '\u{e014}';
pub const C_END: char = '\u{e015}';
pub const C_PAGE_UP: char = '\u{e016}';
pub const C_PAGE_DOWN: char = '\u{e017}';
pub const S_LEFT: char = '\u{e018}';
pub const S_RIGHT: char = '\u{e019}';
pub const S_UP: char = '\u{e01a}';
pub const S_DOWN: char = '\u{e01b}';
pub const S_HOME: char = '\u{e040}';
pub const S_END: char = '\u{e041}';
pub const S_PAGE_UP: char = '\u{e042}';
pub const S_PAGE_DOWN: char = '\u{e043}';
pub const C_S_LEFT: char = '\u{e044}';
pub const C_S_RIGHT: char = '\u{e045}';
pub const C_S_HOME: char = '\u{e046}';
pub const C_S_END: char = '\u{e047}';
pub const C_BS: char = '\u{e048}';
pub const C_DEL: char = '\u{e049}';
/// Alt with a key, in the mouse style: this plus the key's own code. The
/// keyboard style reads Alt as Esc then the key.
const ALT: u32 = 0x10_0000;
/// F1 to F12 are `F1` to `F1 + 11`.
pub const F1: char = '\u{e020}';
/// Shift+F1 to Shift+F12 follow on from here.
pub const S_F1: char = '\u{e030}';

/// Key names in `<...>` notation, lowercase. The first name of a key is how it displays.
const NAMES: &[(&str, char)] = &[
    ("esc", ESC),
    ("cr", ENTER),
    ("enter", ENTER),
    ("return", ENTER),
    ("bs", BS),
    ("tab", TAB),
    ("del", DEL),
    ("lt", '<'),
    ("space", ' '),
    ("bar", '|'),
    ("bslash", '\\'),
    ("left", LEFT),
    ("right", RIGHT),
    ("up", UP),
    ("down", DOWN),
    ("home", HOME),
    ("end", END),
    ("pageup", PAGE_UP),
    ("pagedown", PAGE_DOWN),
    ("s-tab", S_TAB),
    ("c-left", C_LEFT),
    ("c-right", C_RIGHT),
    ("c-up", C_UP),
    ("c-down", C_DOWN),
    ("s-left", S_LEFT),
    ("s-right", S_RIGHT),
    ("s-up", S_UP),
    ("s-down", S_DOWN),
    ("c-home", C_HOME),
    ("c-end", C_END),
    ("c-pageup", C_PAGE_UP),
    ("c-pagedown", C_PAGE_DOWN),
    ("s-home", S_HOME),
    ("s-end", S_END),
    ("s-pageup", S_PAGE_UP),
    ("s-pagedown", S_PAGE_DOWN),
    ("c-s-left", C_S_LEFT),
    ("c-s-right", C_S_RIGHT),
    ("c-s-home", C_S_HOME),
    ("c-s-end", C_S_END),
    ("c-bs", C_BS),
    ("c-del", C_DEL),
];

/// Control-key char: `ctrl('r')` is Ctrl-R.
pub const fn ctrl(c: char) -> char {
    ((c as u8) & 0x1f) as char
}

/// Alt with a key, when it has a code.
pub fn alt(c: char) -> Option<char> {
    ((c as u32) < 0xf000).then(|| char::from_u32(ALT + c as u32)).flatten()
}

/// The key that [`alt`] made `c` from.
fn without_alt(c: char) -> Option<char> {
    (c as u32).checked_sub(ALT).and_then(char::from_u32)
}

/// A key with no text of its own, such as an arrow.
pub fn is_special(c: char) -> bool {
    ('\u{e000}'..='\u{e0ff}').contains(&c) || without_alt(c).is_some()
}

/// The movement key under a Shift, or `None` when `c` has none.
pub fn split_shift(c: char) -> Option<char> {
    if let Some(key) = without_alt(c) {
        return split_shift(key).and_then(alt);
    }
    Some(match c {
        S_LEFT => LEFT,
        S_RIGHT => RIGHT,
        S_UP => UP,
        S_DOWN => DOWN,
        S_HOME => HOME,
        S_END => END,
        S_PAGE_UP => PAGE_UP,
        S_PAGE_DOWN => PAGE_DOWN,
        C_S_LEFT => C_LEFT,
        C_S_RIGHT => C_RIGHT,
        C_S_HOME => C_HOME,
        C_S_END => C_END,
        _ => return None,
    })
}

pub fn encode(key: KeyEvent) -> Option<char> {
    let ctrl_held = key.modifiers.contains(KeyModifiers::CONTROL);
    if ctrl_held {
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let special = match key.code {
            KeyCode::Left if shift => Some(C_S_LEFT),
            KeyCode::Right if shift => Some(C_S_RIGHT),
            KeyCode::Home if shift => Some(C_S_HOME),
            KeyCode::End if shift => Some(C_S_END),
            KeyCode::Backspace => Some(C_BS),
            KeyCode::Delete => Some(C_DEL),
            KeyCode::Left => Some(C_LEFT),
            KeyCode::Right => Some(C_RIGHT),
            KeyCode::Up => Some(C_UP),
            KeyCode::Down => Some(C_DOWN),
            KeyCode::Home => Some(C_HOME),
            KeyCode::End => Some(C_END),
            KeyCode::PageUp => Some(C_PAGE_UP),
            KeyCode::PageDown => Some(C_PAGE_DOWN),
            _ => None,
        };
        if special.is_some() {
            return special;
        }
    }
    if key.modifiers.contains(KeyModifiers::SHIFT) {
        match key.code {
            KeyCode::Left => return Some(S_LEFT),
            KeyCode::Right => return Some(S_RIGHT),
            KeyCode::Up => return Some(S_UP),
            KeyCode::Down => return Some(S_DOWN),
            KeyCode::Home => return Some(S_HOME),
            KeyCode::End => return Some(S_END),
            KeyCode::PageUp => return Some(S_PAGE_UP),
            KeyCode::PageDown => return Some(S_PAGE_DOWN),
            _ => {}
        }
    }
    Some(match key.code {
        KeyCode::Char(c) if ctrl_held => match c {
            'a'..='z' | 'A'..='Z' | '[' | '\\' | ']' | '^' | '_' => ctrl(c.to_ascii_lowercase()),
            ' ' | '@' | '2' => '\0',
            // Ctrl-/ arrives as Ctrl-7 from terminals that send its old code.
            '/' | '7' => ctrl('_'),
            _ => return None,
        },
        // Enhanced keyboard events can carry the base letter plus Shift.
        // Crossterm clears Shift when the terminal supplied a shifted character.
        KeyCode::Char(c) if key.modifiers.contains(KeyModifiers::SHIFT) && c.is_lowercase() => {
            // A key occupies one char in the editor's input stream.
            let mut upper = c.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(letter), None) => letter,
                _ => c,
            }
        }
        KeyCode::Char(c) => c,
        KeyCode::Esc => ESC,
        KeyCode::Enter => ENTER,
        KeyCode::Backspace => BS,
        KeyCode::Tab => TAB,
        KeyCode::BackTab => S_TAB,
        KeyCode::F(n @ 1..=12) if key.modifiers.contains(KeyModifiers::SHIFT) => {
            char::from_u32(S_F1 as u32 + u32::from(n) - 1)?
        }
        KeyCode::F(n @ 1..=12) => char::from_u32(F1 as u32 + u32::from(n) - 1)?,
        KeyCode::Delete => DEL,
        KeyCode::Left => LEFT,
        KeyCode::Right => RIGHT,
        KeyCode::Up => UP,
        KeyCode::Down => DOWN,
        KeyCode::Home => HOME,
        KeyCode::End => END,
        KeyCode::PageUp => PAGE_UP,
        KeyCode::PageDown => PAGE_DOWN,
        _ => return None,
    })
}

/// Shift with an arrow and the like, when nothing is bound to it, is the plain
/// key; so is Ctrl with Backspace or Delete.
pub fn without_shift(c: char) -> char {
    match c {
        C_BS => BS,
        C_DEL => DEL,
        c => split_shift(c).unwrap_or(c),
    }
}

/// Parses written keys: `ciw<Esc>`, `<C-r>`, `<CR>`, `<lt>`, `<M-j>`, `<F5>`.
pub fn parse(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        if c == '<' {
            // `<M-x>`/`<A-x>` is Esc then x: what a terminal sends for Alt.
            if let Some(end) = rest.find('>') {
                let inner = &rest[1..end];
                let alt = inner
                    .get(..2)
                    .filter(|p| p.eq_ignore_ascii_case("m-") || p.eq_ignore_ascii_case("a-"))
                    .map(|_| &inner[2..]);
                let key = match alt {
                    Some(k) => named(k).or_else(|| single(k)),
                    None => named(inner),
                };
                if let Some(k) = key {
                    if alt.is_some() {
                        out.push(ESC);
                    }
                    out.push(k);
                    rest = &rest[end + 1..];
                    continue;
                }
            }
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

fn single(s: &str) -> Option<char> {
    let mut chars = s.chars();
    let c = chars.next()?;
    chars.next().is_none().then_some(c)
}

fn named(name: &str) -> Option<char> {
    let lower = name.to_ascii_lowercase();
    if let Some((_, k)) = NAMES.iter().find(|(n, _)| *n == lower) {
        return Some(*k);
    }
    let (base, fkey) = match lower.strip_prefix("s-") {
        Some(rest) => (S_F1, rest),
        None => (F1, lower.as_str()),
    };
    if let Some(n) = fkey.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        return (1..=12)
            .contains(&n)
            .then(|| char::from_u32(base as u32 + n - 1))
            .flatten();
    }
    let c = single(lower.strip_prefix("c-")?)?;
    c.is_ascii().then(|| ctrl(c))
}

/// How a key is shown in messages and the pending-keys area.
pub fn display(c: char) -> String {
    if let Some(key) = without_alt(c) {
        let key = display(key);
        return format!("<M-{}>", key.trim_matches(['<', '>']));
    }
    match c {
        ESC => "<Esc>".into(),
        ENTER => "<CR>".into(),
        BS => "<BS>".into(),
        TAB => "<Tab>".into(),
        DEL => "<Del>".into(),
        '\0'..='\x1f' => format!("^{}", ((c as u8) | 0x40) as char),
        '\u{e020}'..='\u{e02b}' => format!("<F{}>", c as u32 - F1 as u32 + 1),
        '\u{e030}'..='\u{e03b}' => format!("<S-F{}>", c as u32 - S_F1 as u32 + 1),
        '\u{e000}'..='\u{e0ff}' => match NAMES.iter().find(|(_, k)| *k == c) {
            Some((n, _)) => {
                let mut name = n.to_string();
                // c-pagedown shows as <C-PageDown>
                if let Some(rest) = name.strip_prefix("c-") {
                    name = format!("C-{rest}");
                }
                format!("<{}>", capitalize(&name))
            }
            None => "<key>".into(),
        },
        c => c.to_string(),
    }
}

fn capitalize(name: &str) -> String {
    let fixed = name.replace("page", "Page").replace("down", "Down").replace("up", "Up");
    let mut out = String::new();
    let mut upper = true;
    for ch in fixed.chars() {
        out.push(if upper { ch.to_ascii_uppercase() } else { ch });
        upper = ch == '-';
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shifted_character_events() {
        let shifted = |c| encode(KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT));
        assert_eq!(shifted('r'), Some('R'));
        assert_eq!(shifted('R'), Some('R'));
        assert_eq!(shifted('é'), Some('É'));
        assert_eq!(shifted('ß'), Some('ß'));
        assert_eq!(shifted('?'), Some('?'));
        assert_eq!(
            encode(KeyEvent::new(
                KeyCode::Char('r'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT
            )),
            Some(ctrl('r'))
        );
    }

    #[test]
    fn notation() {
        assert_eq!(parse("ciwx<Esc>"), "ciwx\x1b");
        assert_eq!(parse("<C-r><lt>a<CR>"), "\x12<a\r");
        assert_eq!(parse("a<b"), "a<b");
        assert_eq!(display(ctrl('v')), "^V");
        assert_eq!(
            parse("<C-PageDown><S-Tab><F5><M-j><leader>"),
            "\u{e017}\u{e008}\u{e024}\x1bj<leader>"
        );
        assert_eq!(display(C_PAGE_DOWN), "<C-PageDown>");
        assert_eq!(display(S_TAB), "<S-Tab>");
        assert_eq!(display(char::from_u32(F1 as u32 + 4).unwrap()), "<F5>");
    }
}
