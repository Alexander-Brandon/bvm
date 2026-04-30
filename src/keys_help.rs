//! `?` in a listing or a page: its keys along the bottom, drawn as the keymap helper
//! after the leader key is. Where `?` is text, or searches a file, it still does that.

use crate::editor::{Editor, Mode};
use crate::explorer::Focus;
use crate::keys;

type Keys = &'static [(&'static str, &'static str)];

const LISTING: Keys = &[
    ("Enter", "open"),
    ("-", "folder above"),
    ("a", "new file or folder"),
    ("r", "rename"),
    ("d", "delete"),
    ("R", "read again"),
    ("j k", "down, up"),
    ("gg G", "top, bottom"),
    ("^d ^u", "half a page"),
    ("^f ^b", "a page"),
    ("q", "close"),
];
const PLUGINS: Keys = &[
    ("Enter", "show or hide details"),
    ("j k", "down, up"),
    ("g G", "top, bottom"),
    ("^d ^u", "scroll"),
    ("q", "close"),
];
const THEME: Keys = &[
    ("Enter", "change, fold out"),
    ("s", "save"),
    ("c", "copy to a new theme"),
    ("t", "choose a theme"),
    ("u", "undo"),
    ("j k", "down, up"),
    ("g G", "top, bottom"),
    ("^d ^u", "half a page"),
    ("Esc", "back to the text"),
    ("q", "close, drop what isn't saved"),
];
const SESSIONS: Keys = &[
    ("Enter", "go to it"),
    ("n", "new"),
    ("d", "delete"),
    ("R", "read again"),
    ("j k", "down, up"),
    ("g G", "top, bottom"),
    ("^d ^u", "half a page"),
    ("q", "close"),
];
const VERSIONS: Keys = &[
    ("> <", "next, prior change"),
    ("j k", "down, up"),
    ("h l", "left, right"),
    ("g G", "top, bottom"),
    ("^d ^u", "half a page"),
    ("^f ^b", "a page"),
    ("q", "close"),
];
/// What every plugin's page has, after the plugin's own.
const PAGE: Keys = &[
    ("j k", "down, up"),
    ("g G", "top, bottom"),
    ("^d ^u", "half a page"),
    ("q", "close"),
];

/// The keys that are listed.
pub(crate) struct KeysHelp {
    /// Where `?` was typed. Anywhere else they are not shown.
    focus: Focus,
    /// The first row shown, when they don't all fit.
    pub(crate) top: usize,
    /// How far down `top` can go, as last drawn.
    pub(crate) last: usize,
}

impl Editor {
    /// The keys of the listing or page that has the focus, and its name.
    pub(crate) fn listed_keys(&self) -> Option<(&'static str, Vec<(&'static str, &'static str)>)> {
        let help = self.keys_help.as_ref()?;
        let typing = matches!(self.mode, Mode::CmdLine { .. }) || self.theme_typing();
        if help.focus != self.focus || typing || !self.listing_active() {
            return None;
        }
        // In the order `listing_key` hands keys out.
        let (name, keys) = match self.focus {
            Focus::Editor if self.diff_viewer() => ("Compare", VERSIONS),
            _ if self.explore.is_some() => ("Explore", LISTING),
            Focus::Tree => ("Files", LISTING),
            Focus::Plugins => ("Plugins", PLUGINS),
            Focus::Theme => ("Theme", THEME),
            Focus::Sessions => ("Sessions", SESSIONS),
            Focus::Git => ("Git", crate::git_view::KEYS),
            Focus::Page => {
                let (plugin, page) = self.page_shown()?;
                let own = self.plugins.page_keys(plugin);
                return Some((page.name, own.iter().chain(PAGE).copied().collect()));
            }
            _ => return None,
        };
        Some((name, keys.to_vec()))
    }

    pub(crate) fn show_keys_help(&mut self) {
        self.keys_help = Some(KeysHelp {
            focus: self.focus,
            top: 0,
            last: 0,
        });
    }

    /// A key while the keys are listed. Returns whether that was all it did: any key
    /// but these closes the list and does what it always does.
    pub(crate) fn keys_help_key(&mut self, c: char) -> bool {
        let shown = self.listed_keys().is_some();
        let Some(help) = self.keys_help.as_ref().filter(|_| shown) else {
            self.keys_help = None;
            return false;
        };
        let by = match c {
            'j' | keys::DOWN => 1,
            'k' | keys::UP => -1,
            _ => 0,
        };
        if by != 0 && help.last > 0 {
            self.scroll_keys_help(by);
            return true;
        }
        self.keys_help = None;
        matches!(c, '?' | 'q' | keys::ESC)
    }

    pub(crate) fn scroll_keys_help(&mut self, by: isize) {
        if let Some(h) = &mut self.keys_help {
            h.top = h.top.saturating_add_signed(by).min(h.last);
        }
    }
}
