//! One key with what is held with it, for `[keys.global]`, `[keys.panes]` and
//! `[keys.agent]`.
//! Unlike the chars of [`crate::keys`], a chord can have Cmd in it.

use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Shift is only kept where it makes a difference: a letter is small, with Shift
/// beside it, and `?` is just `?`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chord {
    code: KeyCode,
    mods: KeyModifiers,
}

impl Chord {
    fn new(code: KeyCode, mut mods: KeyModifiers) -> Chord {
        mods &= KeyModifiers::SUPER | KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT;
        let code = match code {
            // What Option with the agent panel's keys types on a Mac set up that way.
            KeyCode::Char(
                c @ ('∫' | '≥' | '≤' | '˜' | '«' | '˙' | '¬' | '¡' | '™' | '£' | '¢' | '∞' | '§' | '¶' | '•' | 'ª'),
            ) if mods.contains(KeyModifiers::SUPER) => {
                mods |= KeyModifiers::ALT;
                KeyCode::Char(match c {
                    '∫' => 'b',
                    '≥' => '.',
                    '≤' => ',',
                    '˜' => 'n',
                    '˙' => 'h',
                    '¬' => 'l',
                    '¡' => '1',
                    '™' => '2',
                    '£' => '3',
                    '¢' => '4',
                    '∞' => '5',
                    '§' => '6',
                    '¶' => '7',
                    '•' => '8',
                    'ª' => '9',
                    _ => '\\',
                })
            }
            KeyCode::Char(c) if c.is_alphabetic() => {
                if c.is_uppercase() {
                    mods |= KeyModifiers::SHIFT;
                }
                KeyCode::Char(c.to_lowercase().next().unwrap_or(c))
            }
            KeyCode::Char(c) => {
                mods -= KeyModifiers::SHIFT;
                KeyCode::Char(c)
            }
            KeyCode::BackTab => {
                mods |= KeyModifiers::SHIFT;
                KeyCode::Tab
            }
            code => code,
        };
        Chord { code, mods }
    }

    /// The key that was pressed. `full` is whether the terminal can report every
    /// key; without that, Ctrl with some signs arrives as Ctrl with a digit.
    pub fn of(key: KeyEvent, full: bool) -> Chord {
        let code = match key.code {
            KeyCode::Char(c @ '4'..='6') if !full && key.modifiers.contains(KeyModifiers::CONTROL) => {
                KeyCode::Char(['\\', ']', '^'][c as usize - '4' as usize])
            }
            code => code,
        };
        Chord::new(code, key.modifiers)
    }

    /// Reads `<Cmd-S-k>`, `<C-t>`, `<M-Left>` or `<F5>`.
    pub fn parse(s: &str) -> Result<Chord, String> {
        let bad = || format!("{s:?} is not a key such as \"<Cmd-j>\", \"<C-t>\" or \"<F5>\"");
        let mut rest = s.strip_prefix('<').and_then(|s| s.strip_suffix('>')).ok_or_else(bad)?;
        let mut mods = KeyModifiers::NONE;
        // The last dash may be the key itself.
        while let Some((held, after)) = rest.split_once('-').filter(|(h, a)| !h.is_empty() && !a.is_empty()) {
            mods |= match held.to_ascii_lowercase().as_str() {
                "cmd" | "d" => KeyModifiers::SUPER,
                "c" | "ctrl" => KeyModifiers::CONTROL,
                "m" | "a" | "alt" | "option" => KeyModifiers::ALT,
                "s" | "shift" => KeyModifiers::SHIFT,
                _ => return Err(bad()),
            };
            rest = after;
        }
        let mut chars = rest.chars();
        let code = match (chars.next(), chars.next()) {
            (Some(c), None) => KeyCode::Char(c),
            _ => match rest.to_ascii_lowercase().as_str() {
                "up" => KeyCode::Up,
                "down" => KeyCode::Down,
                "left" => KeyCode::Left,
                "right" => KeyCode::Right,
                "home" => KeyCode::Home,
                "end" => KeyCode::End,
                "pageup" => KeyCode::PageUp,
                "pagedown" => KeyCode::PageDown,
                "tab" => KeyCode::Tab,
                "cr" | "enter" | "return" => KeyCode::Enter,
                "esc" => KeyCode::Esc,
                "bs" => KeyCode::Backspace,
                "del" => KeyCode::Delete,
                "space" => KeyCode::Char(' '),
                "bslash" => KeyCode::Char('\\'),
                "lt" => KeyCode::Char('<'),
                name => match name.strip_prefix('f').and_then(|n| n.parse().ok()) {
                    Some(n @ 1..=12) => KeyCode::F(n),
                    _ => return Err(bad()),
                },
            },
        };
        let chord = Chord::new(code, mods);
        let held = chord.mods - KeyModifiers::SHIFT;
        if held.is_empty() && !matches!(code, KeyCode::F(_)) {
            return Err(format!(
                "{s} needs Cmd, Ctrl or Alt with it, or typing it would be impossible"
            ));
        }
        Ok(chord)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written_and_pressed() {
        let (cmd, ctrl, alt, shift) = (
            KeyModifiers::SUPER,
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
            KeyModifiers::SHIFT,
        );
        let pressed = |code, mods| Chord::of(KeyEvent::new(code, mods), true);
        for (written, code, mods) in [
            ("<Cmd-j>", KeyCode::Char('j'), cmd),
            ("<D-j>", KeyCode::Char('j'), cmd),
            // However the terminal reports Shift.
            ("<Cmd-S-k>", KeyCode::Char('K'), cmd | shift),
            ("<Cmd-S-k>", KeyCode::Char('k'), cmd | shift),
            ("<Cmd-K>", KeyCode::Char('K'), cmd),
            ("<Cmd-?>", KeyCode::Char('?'), cmd | shift),
            ("<cmd-option-b>", KeyCode::Char('∫'), cmd),
            ("<Cmd-M-.>", KeyCode::Char('≥'), cmd),
            ("<Cmd-M-,>", KeyCode::Char(','), cmd | alt),
            ("<Cmd-M-bslash>", KeyCode::Char('«'), cmd),
            ("<Cmd-M-h>", KeyCode::Char('˙'), cmd),
            ("<Cmd-M-l>", KeyCode::Char('¬'), cmd | alt),
            ("<Cmd-M-1>", KeyCode::Char('¡'), cmd),
            ("<Cmd-M-9>", KeyCode::Char('ª'), cmd | alt),
            ("<C-Up>", KeyCode::Up, ctrl),
            ("<M-->", KeyCode::Char('-'), alt),
            ("<S-F5>", KeyCode::F(5), shift),
        ] {
            assert_eq!(Chord::parse(written).unwrap(), pressed(code, mods), "{written}");
        }
        assert_ne!(Chord::parse("<Cmd-k>").unwrap(), pressed(KeyCode::Char('K'), cmd));
        let old = Chord::of(KeyEvent::new(KeyCode::Char('4'), ctrl), false);
        assert_eq!(Chord::parse("<C-\\>").unwrap(), old);
        for bad in ["j", "<j>", "<S-j>", "<Up>", "<X-j>", "<C-nokey>", "<>", "<C->", "<F13>"] {
            assert!(Chord::parse(bad).is_err(), "{bad}");
        }
    }
}
