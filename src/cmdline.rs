//! Command-line history (Up/Down, Ctrl-p/Ctrl-n) and Tab completion.
//!
//! `:` commands and searches have separate histories, kept between sessions in
//! the state folder. Tab completes the word before the cursor: a command name,
//! a file for `:e` and `:w`, an option for `:set`, a theme for `:colorscheme`.

use std::path::{Path, PathBuf};

use crate::editor::{Editor, Mode};

/// Entries kept per history.
const MAX: usize = 200;

#[derive(Debug, Default, Clone)]
pub struct History {
    pub commands: Vec<String>,
    pub searches: Vec<String>,
}

impl History {
    fn list(&self, kind: char) -> &Vec<String> {
        if kind == ':' { &self.commands } else { &self.searches }
    }

    fn list_mut(&mut self, kind: char) -> &mut Vec<String> {
        if kind == ':' {
            &mut self.commands
        } else {
            &mut self.searches
        }
    }

    /// Adds `entry` as the newest, dropping an older copy of it.
    pub fn add(&mut self, kind: char, entry: &str) {
        let list = self.list_mut(kind);
        list.retain(|e| e != entry);
        list.push(entry.to_string());
        if list.len() > MAX {
            list.drain(..list.len() - MAX);
        }
    }

    /// One line per entry: `:` or `/` and the text.
    fn parse(text: &str) -> History {
        let mut h = History::default();
        for line in text.lines() {
            let mut chars = line.chars();
            match chars.next() {
                Some(k @ (':' | '/')) => h.add(k, chars.as_str()),
                _ => continue,
            }
        }
        h
    }

    fn to_text(&self) -> String {
        let mut out = String::new();
        for (k, list) in [(':', &self.commands), ('/', &self.searches)] {
            for e in list {
                out.push(k);
                out.push_str(&e.replace('\n', "\r"));
                out.push('\n');
            }
        }
        out
    }
}

/// A Tab completion in progress: what Tab and Shift-Tab step through.
#[derive(Debug, Clone)]
pub struct Wild {
    pub items: Vec<String>,
    /// The item shown; `None` is the word as it was typed.
    pub index: Option<usize>,
    /// The command line before the word being completed.
    base: String,
    typed: String,
}

/// Browsing history: where in it, and the line as typed before browsing.
#[derive(Debug, Clone)]
pub(crate) struct HistoryNav {
    index: usize,
    typed: String,
}

impl Editor {
    fn history_file(&self) -> Option<PathBuf> {
        self.state_dir.as_ref().map(|d| d.join("history"))
    }

    pub(crate) fn load_history(&mut self) {
        if let Some(text) = self.history_file().and_then(|f| std::fs::read_to_string(f).ok()) {
            self.history = History::parse(&text);
        }
    }

    /// Remembers a command line or search. Other sessions' entries saved since
    /// are merged in, so every session sees them all.
    pub(crate) fn remember(&mut self, kind: char, entry: &str) {
        let kind = if kind == ':' { ':' } else { '/' };
        if entry.trim().is_empty() {
            return;
        }
        let Some(file) = self.history_file() else {
            return self.history.add(kind, entry);
        };
        if let Ok(text) = std::fs::read_to_string(&file) {
            let saved = History::parse(&text);
            for k in [':', '/'] {
                let mine = std::mem::take(self.history.list_mut(k));
                let mut merged = saved.list(k).clone();
                for e in mine {
                    if !merged.contains(&e) {
                        merged.push(e);
                    }
                }
                *self.history.list_mut(k) = merged;
            }
        }
        self.history.add(kind, entry);
        if let Some(dir) = file.parent() {
            let _ = crate::fsutil::private_dir(dir);
        }
        let tmp = file.with_extension("tmp");
        if std::fs::write(&tmp, self.history.to_text()).is_ok() {
            let _ = std::fs::rename(tmp, file);
        }
    }

    /// Up/Down (`prefix`: only entries starting with the typed text) and
    /// Ctrl-p/Ctrl-n (every entry).
    pub(crate) fn history_step(&mut self, older: bool, prefix: bool) {
        let Mode::CmdLine { kind, text } = &self.mode else {
            return;
        };
        let list = self.history.list(*kind).clone();
        let nav = self.hist_nav.get_or_insert(HistoryNav {
            index: list.len(),
            typed: text.clone(),
        });
        let want = if prefix { nav.typed.clone() } else { String::new() };
        let found = if older {
            (0..nav.index.min(list.len()))
                .rev()
                .find(|&i| list[i].starts_with(&want))
        } else {
            (nav.index + 1..list.len()).find(|&i| list[i].starts_with(&want))
        };
        let new_text = match found {
            Some(i) => {
                nav.index = i;
                list[i].clone()
            }
            None if !older => {
                nav.index = list.len();
                nav.typed.clone()
            }
            None => return self.fail(),
        };
        if let Mode::CmdLine { text, .. } = &mut self.mode {
            *text = new_text;
        }
    }

    /// Tab (`forward`) and Shift-Tab on the command line.
    pub(crate) fn complete(&mut self, forward: bool) {
        let Mode::CmdLine { kind: ':', text } = &self.mode else {
            return;
        };
        let wild = match self.wild.take() {
            Some(mut w) => {
                let n = w.items.len();
                w.index = match (w.index, forward) {
                    (None, true) => Some(0),
                    (None, false) => Some(n - 1),
                    (Some(i), true) if i + 1 < n => Some(i + 1),
                    (Some(i), false) if i > 0 => Some(i - 1),
                    // Past either end: the word as typed.
                    (Some(_), _) => None,
                };
                w
            }
            None => {
                let (base, typed, items) = self.completions(text);
                if items.is_empty() {
                    return self.fail();
                }
                let index = Some(if forward { 0 } else { items.len() - 1 });
                Wild {
                    items,
                    index,
                    base,
                    typed,
                }
            }
        };
        let word = wild.index.map_or(&wild.typed, |i| &wild.items[i]);
        let new_text = format!("{}{word}", wild.base);
        if let Mode::CmdLine { text, .. } = &mut self.mode {
            *text = new_text;
        }
        self.wild = Some(wild);
    }

    /// (text before the word, the word, what it could become) for `line`.
    fn completions(&self, line: &str) -> (String, String, Vec<String>) {
        let chars: Vec<char> = line.chars().collect();
        // Past colons, white space and a range to the command name.
        let mut i = 0;
        while i < chars.len() && (chars[i].is_ascii_digit() || " \t:.,;$%+-".contains(chars[i])) {
            i += 1;
        }
        let name_start = i;
        while i < chars.len() && (chars[i].is_ascii_alphabetic() || chars[i] == '_') {
            i += 1;
        }
        let name: String = chars[name_start..i].iter().collect();
        let split = |at: usize| {
            (
                chars[..at].iter().collect::<String>(),
                chars[at..].iter().collect::<String>(),
            )
        };
        if i == chars.len() {
            let (base, word) = split(name_start);
            let mut items: Vec<String> = crate::ex::command_names()
                .chain(self.plugins.command_names())
                .filter(|c| c.starts_with(&word))
                .map(str::to_string)
                .collect();
            items.sort();
            items.dedup();
            return (base, word, items);
        }
        let Some(full) = crate::ex::full_command_name(&name) else {
            return (line.to_string(), String::new(), Vec::new());
        };
        // The last word, after the last unescaped space.
        let mut start = i;
        let mut k = i;
        while k < chars.len() {
            if chars[k] == '\\' {
                k += 2;
                continue;
            }
            if chars[k] == ' ' {
                start = k + 1;
            }
            k += 1;
        }
        let start = start.min(chars.len());
        let (base, word) = split(start);
        let items = match full {
            "edit" | "split" | "vsplit" | "write" | "wq" | "xit" | "wall" => complete_path(&word, false),
            "Explore" => complete_path(&word, true),
            "set" => complete_option(&word),
            "colorscheme" => {
                let mut names: Vec<String> = crate::theme::Theme::builtin_names().map(str::to_string).collect();
                if let Some(dir) = crate::config::config_dir().map(|d| crate::config::Config::themes_dir(&d)) {
                    if let Ok(rd) = std::fs::read_dir(dir) {
                        for e in rd.flatten() {
                            let p = e.path();
                            if p.extension().is_some_and(|x| x == "toml") {
                                if let Some(stem) = p.file_stem() {
                                    names.push(stem.to_string_lossy().to_string());
                                }
                            }
                        }
                    }
                }
                names.retain(|n| n.starts_with(&word));
                names.sort();
                names.dedup();
                names
            }
            "session" => ["name", "new"]
                .map(str::to_string)
                .into_iter()
                .chain(self.session_names())
                .filter(|s| s.starts_with(&word))
                .collect(),
            "Session" | "Session_Delete" => {
                let mut names = self.session_names();
                names.retain(|n| n.starts_with(&word));
                names.sort();
                names
            }
            "lsp" => ["info", "restart", "stop"]
                .into_iter()
                .filter(|s| s.starts_with(&word))
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        };
        (base, word, items)
    }
}

/// Files and folders (folders end in `/`) that `word` could name. Hidden ones
/// only when the name typed so far starts with a dot.
fn complete_path(word: &str, folders_only: bool) -> Vec<String> {
    let (dir_part, name_part) = match word.rfind('/') {
        Some(i) => (&word[..=i], &word[i + 1..]),
        None => ("", word),
    };
    let dir = if dir_part.is_empty() {
        PathBuf::from(".")
    } else {
        PathBuf::from(crate::languages::expand_home(dir_part))
    };
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut items: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if !name.starts_with(name_part) || (name.starts_with('.') && !name_part.starts_with('.')) {
                return None;
            }
            let is_dir = is_dir(&e.path());
            if folders_only && !is_dir {
                return None;
            }
            Some(format!("{dir_part}{name}{}", if is_dir { "/" } else { "" }))
        })
        .collect();
    items.sort();
    items
}

fn is_dir(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_dir())
}

/// Option names for `:set`, keeping a `no` or `inv` in front of a switch.
fn complete_option(word: &str) -> Vec<String> {
    if word.contains('=') {
        return Vec::new();
    }
    let names = crate::options::Options::NAMES;
    let mut items: Vec<String> = names
        .iter()
        .filter(|n| n.starts_with(word))
        .map(|n| n.to_string())
        .collect();
    for pre in ["no", "inv"] {
        if let Some(rest) = word.strip_prefix(pre) {
            let opts = crate::options::Options::default();
            items.extend(
                names
                    .iter()
                    .filter(|n| n.starts_with(rest) && opts.is_switch(n))
                    .map(|n| format!("{pre}{n}")),
            );
        }
    }
    items.sort();
    items.dedup();
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_drops_old_copies_and_round_trips() {
        let mut h = History::default();
        h.add(':', "w");
        h.add(':', "q");
        h.add(':', "w");
        h.add('/', "foo");
        assert_eq!(h.commands, ["q", "w"]);
        let back = History::parse(&h.to_text());
        assert_eq!(back.commands, ["q", "w"]);
        assert_eq!(back.searches, ["foo"]);
    }

    #[test]
    fn option_names() {
        assert!(complete_option("hls").contains(&"hlsearch".to_string()));
        assert_eq!(complete_option("nohl"), ["nohlsearch"]);
        assert!(complete_option("notabs").is_empty(), "tabstop is a number");
        assert!(complete_option("ts=").is_empty());
    }
}
