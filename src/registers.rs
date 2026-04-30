//! Registers, and the rules for which ones a yank or delete fills.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::io::Write;
use std::process::{Command, Stdio};
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegKind {
    Char,
    /// Whole lines; the text holds them joined by `\n`, with no final newline.
    Line,
    /// A rectangle; the text holds its rows joined by `\n`.
    Block,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Register {
    pub text: String,
    pub kind: RegKind,
}

impl Register {
    pub fn new(text: impl Into<String>, kind: RegKind) -> Self {
        Register {
            text: text.into(),
            kind,
        }
    }
}

/// The system clipboard while a key runs for each of several cursors: read once, and
/// not written until all are done.
#[derive(Debug)]
pub struct Clip {
    system: OnceCell<Option<Register>>,
    /// What they all copied last. While the clipboard still has that, each pastes its
    /// own part.
    joined: Option<String>,
}

impl Clip {
    pub fn new(joined: Option<String>) -> Clip {
        Clip {
            system: OnceCell::new(),
            joined,
        }
    }
}

/// Cheap to clone, as each of several cursors has its own.
#[derive(Debug, Clone, Default)]
pub struct Registers {
    named: HashMap<char, Rc<Register>>,
    /// Register the unnamed register `"` currently points at.
    unnamed: Option<char>,
    pub last_search: Option<String>,
    pub last_inserted: Option<String>,
    pub last_command: Option<String>,
    pub file_name: Option<String>,
    /// Use the system clipboard for `+` and `*`. Off in tests.
    pub use_clipboard: bool,
    /// 'clipboard' has `unnamedplus`: yanks, deletes and puts with no register use `+`.
    pub unnamed_plus: bool,
    /// 'clipboard' has `osc52`: copy by asking the terminal, which works over ssh.
    pub osc52: bool,
    /// What was last copied out, so reading the same text back keeps its kind (lines, block).
    last_copied: Option<Rc<Register>>,
    /// Set while a key runs for each of several cursors, and whether this one copied.
    pub(crate) many: Option<Rc<Clip>>,
    pub(crate) copied: bool,
}

impl Registers {
    pub fn get(&self, name: char) -> Option<Register> {
        let read_only = |s: &Option<String>| s.clone().map(|t| Register::new(t, RegKind::Char));
        match name {
            '"' if self.unnamed_plus => self.get('+'),
            '"' => self.unnamed.and_then(|r| self.own(r)),
            '/' => read_only(&self.last_search),
            '.' => read_only(&self.last_inserted),
            ':' => read_only(&self.last_command),
            '%' => read_only(&self.file_name),
            '_' => None,
            '+' | '*' if self.use_clipboard && self.many.is_some() => {
                let clip = self.many.as_ref()?;
                let system = clip.system.get_or_init(clipboard_get).clone();
                let own = self.own_copy();
                match system {
                    Some(s) if clip.joined.as_deref().map(|t| t.trim_end_matches('\n')) != Some(s.text.as_str()) => {
                        match &self.last_copied {
                            Some(last) if last.text == s.text => Some((**last).clone()),
                            _ => Some(s),
                        }
                    }
                    s => own.or(s),
                }
            }
            '+' | '*' if self.use_clipboard => match clipboard_get() {
                Some(r) => match &self.last_copied {
                    Some(last) if last.text == r.text => Some((**last).clone()),
                    _ => Some(r),
                },
                None => self.own('+'),
            },
            '*' => self.own('+'),
            c => self.own(c.to_ascii_lowercase()),
        }
    }

    fn own(&self, name: char) -> Option<Register> {
        self.named.get(&name).map(|r| (**r).clone())
    }

    /// What was last copied here, whatever the system clipboard has.
    pub(crate) fn own_copy(&self) -> Option<Register> {
        self.own('+')
    }

    pub fn valid_name(c: char) -> bool {
        c.is_ascii_alphanumeric() || "\"-_+*/.:%".contains(c)
    }

    /// Stores into one register; an uppercase name appends.
    fn store(&mut self, name: char, reg: Register) {
        if name.is_ascii_uppercase() {
            let lower = name.to_ascii_lowercase();
            let merged = match self.named.remove(&lower) {
                Some(old) if old.kind == RegKind::Char && reg.kind == RegKind::Char => {
                    Register::new(old.text.clone() + &reg.text, RegKind::Char)
                }
                Some(old) => Register::new(format!("{}\n{}", old.text, reg.text), RegKind::Line),
                None => reg,
            };
            self.named.insert(lower, Rc::new(merged));
            self.unnamed = Some(lower);
            return;
        }
        let name = if name == '*' { '+' } else { name };
        if name == '+' {
            self.copy_out(&reg);
        }
        self.named.insert(name, Rc::new(reg));
        self.unnamed = Some(name);
    }

    /// Stores a recorded macro. Unlike a yank, the unnamed register keeps pointing where it did.
    pub fn set_macro(&mut self, name: char, keys: String) {
        let unnamed = self.unnamed;
        if name == '"' {
            self.store('0', Register::new(keys, RegKind::Char));
        } else {
            self.store(name, Register::new(keys, RegKind::Char));
        }
        self.unnamed = unnamed;
    }

    pub(crate) fn copy_out(&mut self, reg: &Register) {
        if self.many.is_some() {
            self.copied = true;
            return;
        }
        if !self.use_clipboard {
            return;
        }
        if self.osc52 {
            osc52_set(reg);
        } else {
            clipboard_set(reg);
        }
        self.last_copied = Some(Rc::new(reg.clone()));
    }

    /// With `unnamedplus`, a yank or delete to no register also fills `+`.
    fn also_plus(&mut self, name: Option<char>, reg: &Register) {
        if self.unnamed_plus && matches!(name, None | Some('"')) {
            self.named.insert('+', Rc::new(reg.clone()));
            self.copy_out(reg);
        }
    }

    /// After a yank: the named register, or `0`.
    pub fn yank(&mut self, name: Option<char>, reg: Register) {
        self.also_plus(name, &reg);
        match name {
            Some('_') => {}
            Some(n) if n != '"' => self.store(n, reg),
            _ => self.store('0', reg),
        }
    }

    /// After a delete or change. `big` is a delete that spans lines or used one of
    /// the motions that always go in register 1 (`%`, `(`, `)`, `` ` ``, `/`, `?`, `n`, `N`, `{`, `}`).
    pub fn delete(&mut self, name: Option<char>, reg: Register, big: bool) {
        self.also_plus(name, &reg);
        match name {
            Some('_') => {}
            Some(n) if n != '"' => {
                self.store(n, reg);
            }
            _ => {
                if big || reg.kind != RegKind::Char || reg.text.contains('\n') {
                    for i in (1..9).rev() {
                        let from = char::from(b'0' + i);
                        if let Some(r) = self.named.remove(&from) {
                            self.named.insert(char::from(b'0' + i + 1), r);
                        }
                    }
                    self.store('1', reg);
                } else {
                    self.store('-', reg);
                }
            }
        }
    }
}

fn clipboard_get() -> Option<Register> {
    let cmds: &[&[&str]] = if cfg!(target_os = "macos") {
        &[&["pbpaste"]]
    } else {
        &[
            &["wl-paste", "--no-newline"],
            &["xclip", "-selection", "clipboard", "-o"],
            &["xsel", "-bo"],
        ]
    };
    for cmd in cmds {
        if let Ok(out) = Command::new(cmd[0]).args(&cmd[1..]).stderr(Stdio::null()).output() {
            if out.status.success() {
                let mut text = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
                let kind = if text.ends_with('\n') {
                    text.pop();
                    RegKind::Line
                } else {
                    RegKind::Char
                };
                return Some(Register::new(text, kind));
            }
        }
    }
    None
}

fn clipboard_set(reg: &Register) {
    let cmds: &[&[&str]] = if cfg!(target_os = "macos") {
        &[&["pbcopy"]]
    } else {
        &[&["wl-copy"], &["xclip", "-selection", "clipboard"], &["xsel", "-bi"]]
    };
    let mut text = reg.text.clone();
    if reg.kind == RegKind::Line {
        text.push('\n');
    }
    for cmd in cmds {
        let child = Command::new(cmd[0])
            .args(&cmd[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        if let Ok(mut child) = child {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            if child.wait().is_ok_and(|s| s.success()) {
                return;
            }
        }
    }
}

/// OSC 52: the terminal puts the text on the system clipboard.
fn osc52_set(reg: &Register) {
    let mut text = reg.text.clone();
    if reg.kind == RegKind::Line {
        text.push('\n');
    }
    let mut out = std::io::stdout();
    let _ = write!(out, "\x1b]52;c;{}\x07", base64(text.as_bytes()));
    let _ = out.flush();
}

pub fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ABC[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_shift_and_small_delete() {
        let mut r = Registers::default();
        r.delete(None, Register::new("a", RegKind::Line), false);
        r.delete(None, Register::new("b", RegKind::Line), false);
        r.delete(None, Register::new("x", RegKind::Char), false);
        assert_eq!(r.get('1').unwrap().text, "b");
        assert_eq!(r.get('2').unwrap().text, "a");
        assert_eq!(r.get('-').unwrap().text, "x");
        assert_eq!(r.get('"').unwrap().text, "x");
        r.yank(None, Register::new("y", RegKind::Char));
        assert_eq!(r.get('0').unwrap().text, "y");
        assert_eq!(r.get('"').unwrap().text, "y");
    }

    #[test]
    fn base64_encodes() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64("héllo\n".as_bytes()), "aMOpbGxvCg==");
    }

    #[test]
    fn unnamed_plus_without_a_clipboard() {
        // With no system clipboard, `+` still holds what was yanked, and `p` reads it.
        let mut r = Registers {
            unnamed_plus: true,
            ..Registers::default()
        };
        r.yank(None, Register::new("x", RegKind::Line));
        assert_eq!(r.get('+').unwrap().text, "x");
        assert_eq!(r.get('"').unwrap(), Register::new("x", RegKind::Line));
        r.yank(Some('a'), Register::new("named", RegKind::Char));
        assert_eq!(r.get('"').unwrap().text, "x");
    }

    #[test]
    fn append() {
        let mut r = Registers::default();
        r.yank(Some('a'), Register::new("one", RegKind::Char));
        r.yank(Some('A'), Register::new("two", RegKind::Char));
        assert_eq!(r.get('a').unwrap(), Register::new("onetwo", RegKind::Char));
        r.yank(Some('A'), Register::new("line", RegKind::Line));
        assert_eq!(r.get('a').unwrap(), Register::new("onetwo\nline", RegKind::Line));
        r.yank(Some('_'), Register::new("gone", RegKind::Char));
        assert_eq!(r.get('"').unwrap().text, "onetwo\nline");
    }
}
