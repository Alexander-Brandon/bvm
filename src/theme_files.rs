//! Where themes come from, and saving them: mmte's own, those in the config folder's
//! `themes/`, and those of the plugins that are on. The theme page's changes and copies
//! are only kept by saving, always to a file in `themes/`, which wins over a theme of the
//! same name from elsewhere.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::PathBuf;

use crate::api::Filter;
use toml::de::{DeTable, DeValue};

use crate::config::Config;
use crate::editor::Editor;
use crate::ide::{Menu, MenuAction};
use crate::plugins::setting;
use crate::theme::{Origin, Theme};

const SECTIONS: [&str; 3] = ["palette", "ui", "syntax"];

/// One `key = value` line.
fn line(key: &str, v: &toml::Value) -> String {
    let bare = !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    let key = if bare { key.to_string() } else { format!("{key:?}") };
    format!("{key} = {}\n", setting(v))
}

/// Changes only the values of `text` that differ in `want`, so its comments and order
/// stay. `None` when it is laid out in a way this doesn't follow.
fn patch(text: &str, want: &toml::Table) -> Option<String> {
    let old: toml::Table = text.parse().ok()?;
    let parsed = DeTable::parse(text).ok()?;
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut end_of_text = String::new();
    let line_end = |at: usize| text[at..].find('\n').map_or(text.len(), |n| at + n + 1);
    for name in SECTIONS {
        let empty = toml::Table::new();
        let of = |t: &'_ toml::Table| t.get(name).and_then(|s| s.as_table()).cloned();
        let (old, new) = (of(&old).unwrap_or_default(), of(want).unwrap_or(empty));
        let there = parsed.get_ref().iter().find(|(k, _)| k.get_ref() == name);
        let mut last = None;
        if let Some((_, v)) = there {
            let DeValue::Table(entries) = v.get_ref() else {
                return None;
            };
            for (k, v) in entries.iter() {
                last = last.max(Some(v.span().end));
                let key = k.get_ref().as_ref();
                match new.get(key) {
                    Some(n) if old.get(key) == Some(n) => {}
                    Some(n) => edits.push((v.span(), setting(n))),
                    None => {
                        let start = text[..k.span().start].rfind('\n').map_or(0, |n| n + 1);
                        edits.push((start..line_end(v.span().end), String::new()));
                    }
                }
            }
        }
        let added: String = new
            .iter()
            .filter(|(k, _)| !old.contains_key(*k))
            .map(|(k, v)| line(k, v))
            .collect();
        if added.is_empty() {
            continue;
        }
        match last {
            Some(at) => {
                let at = line_end(at);
                let gap = if text[..at].ends_with('\n') { "" } else { "\n" };
                edits.push((at..at, format!("{gap}{added}")));
            }
            None => end_of_text += &format!("\n[{name}]\n{added}"),
        }
    }
    // From the end, so that what is still to be changed keeps its place.
    edits.sort_by_key(|(r, _)| std::cmp::Reverse((r.start, r.end)));
    let mut out = text.to_string();
    for (range, new) in edits {
        out.replace_range(range, &new);
    }
    if !end_of_text.is_empty() && !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out += &end_of_text;
    (out.parse::<toml::Table>().ok()? == *want).then_some(out)
}

/// config.toml's `text` with `theme` set to `name`, and nothing else changed.
fn with_theme(text: &str, name: &str) -> Result<String, String> {
    let why = |_| "it isn't valid TOML".to_string();
    let mut want: toml::Table = text.parse().map_err(why)?;
    let value = toml::Value::String(name.to_string());
    let set = setting(&value);
    want.insert("theme".into(), value);
    let parsed = DeTable::parse(text).map_err(why)?;
    let there = parsed.get_ref().iter().find(|(k, _)| k.get_ref() == "theme");
    let mut out = text.to_string();
    match there {
        Some((_, v)) => out.replace_range(v.span(), &set),
        // Before any table, which would take it in.
        None => out.insert_str(0, &format!("theme = {set}\n")),
    }
    match out.parse::<toml::Table>() {
        Ok(t) if t == want => Ok(out),
        _ => Err("its theme can't be set".into()),
    }
}

/// `table` as a theme file, made from `text`, the file it was read from.
fn file_text(text: &str, table: &toml::Table) -> String {
    patch(text, table).unwrap_or_else(|| {
        let mut out = String::new();
        for name in SECTIONS {
            let Some(t) = table.get(name).and_then(|s| s.as_table()) else {
                continue;
            };
            if !out.is_empty() {
                out.push('\n');
            }
            out += &format!("[{name}]\n");
            out.extend(t.iter().map(|(k, v)| line(k, v)));
        }
        out
    })
}

impl Editor {
    fn themes_dir(&self) -> Option<PathBuf> {
        let config = self.runtime.as_ref()?.grammar_dir.parent()?;
        Some(Config::themes_dir(config))
    }

    /// Every theme there is, by name, with where it comes from.
    pub fn themes(&self) -> Vec<(String, String)> {
        let mut all: BTreeMap<String, String> = Theme::builtin_names()
            .map(|n| (n.to_string(), "comes with mmte".to_string()))
            .collect();
        for (plugin, name, _) in self.plugins.themes() {
            all.entry(name.to_string()).or_insert(format!("plugin {plugin}"));
        }
        let files = self.themes_dir().and_then(|d| std::fs::read_dir(d).ok());
        for path in files.into_iter().flatten().flatten().map(|e| e.path()) {
            let name = path.file_stem().map(|n| n.to_string_lossy().into_owned());
            let Some(name) = name.filter(|n| !n.starts_with('.') && path.extension().is_some_and(|x| x == "toml"))
            else {
                continue;
            };
            let from = match all.get(&name) {
                Some(other) => format!("themes folder (another {other})"),
                None => "themes folder".to_string(),
            };
            all.insert(name, from);
        }
        all.into_iter().collect()
    }

    /// `theme.pick` and `:Themes`: a list to choose the theme from.
    pub(crate) fn pick_theme(&mut self) {
        let names: Vec<String> = self.themes().into_iter().map(|(n, _)| n).collect();
        let items = self
            .themes()
            .into_iter()
            .map(|(n, from)| {
                let mark = if n == self.theme.name { "%" } else { " " };
                (format!("{mark} {n}"), from)
            })
            .collect();
        let now = names.iter().position(|n| *n == self.theme.name);
        let mut menu = Menu::new("Themes", items, MenuAction::Themes { names });
        menu.filter = Filter::Fuzzy;
        menu.refilter();
        menu.selected = now.unwrap_or(0);
        self.open_menu(menu);
    }

    /// Sets `theme` in config.toml, so that mmte starts with it from now on.
    fn keep_theme(&mut self, name: &str) -> Result<(), String> {
        let dir = self.themes_dir().ok_or("there is no config folder")?;
        let path = dir.with_file_name("config.toml");
        let old = std::fs::read_to_string(&path);
        let text = match &old {
            Ok(t) => t.clone(),
            // Without one, mmte runs with the default config. A link to nowhere isn't that.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !path.is_symlink() => {
                crate::config::DEFAULT_CONFIG.to_string()
            }
            Err(e) => return Err(e.to_string()),
        };
        let new = with_theme(&text, name)?;
        if new != text {
            if crate::fsutil::read_only(&path) {
                return Err("it is read-only".into());
            }
            crate::fsutil::replace_text(&path, old.ok().as_deref(), &new).map_err(|e| e.to_string())?;
        }
        self.config_written = true;
        Ok(())
    }

    /// A theme was chosen from the list: changes to it, now and for later starts.
    pub(crate) fn choose_theme(&mut self, name: &str) {
        if !self.use_theme(name) {
            return;
        }
        match self.keep_theme(name) {
            Err(e) => self.error(format!(
                "{name} is only on until mmte quits, as config.toml can't be changed: {e}"
            )),
            Ok(()) if self.message.is_none() => self.info(format!("Theme {name}, set in config.toml")),
            Ok(()) => {}
        }
    }

    /// Changes to the theme called `name`, as its file is now, until mmte quits or
    /// config.toml is read again. Returns whether there is such a theme.
    pub(crate) fn use_theme(&mut self, name: &str) -> bool {
        self.message = None;
        let plugins: Vec<_> = self.plugins.themes().collect();
        match Theme::find(name, self.themes_dir().as_deref(), &plugins) {
            Ok(t) => {
                let dropped = self.theme_view.open && self.theme_view.changed();
                let old = self.theme_view.draft.name.clone();
                self.theme = t;
                self.theme_gen += 1;
                if self.theme_view.open {
                    self.start_draft();
                }
                if dropped {
                    self.info(format!("Theme {name}: the unsaved changes to {old} are gone"));
                }
            }
            Err(e) => {
                self.error(format!("E185: {e}"));
                return false;
            }
        }
        true
    }

    /// A name for a new theme, and its file's.
    fn new_theme_name(&self, name: &str) -> Result<(), String> {
        let ok = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
        if name.is_empty() || !name.chars().all(ok) {
            return Err("a theme's name is letters, digits, - and _".into());
        }
        // Some disks don't tell `Mine` from `mine`.
        let lower = name.to_lowercase();
        match self.themes().iter().find(|(n, _)| n.to_lowercase() == lower) {
            Some((n, _)) => Err(format!("E13: there is a theme called {n} already")),
            None => Ok(()),
        }
    }

    /// `:Theme_Copy NAME`: the page goes on with a copy of its theme under another
    /// name, changes and all. There is no file until it is saved.
    pub(crate) fn copy_theme(&mut self, name: &str) {
        if let Err(e) = self.new_theme_name(name) {
            return self.error(e);
        }
        if !self.theme_shown() {
            self.explore = None;
            self.show_theme(true);
        }
        self.theme_view.leave_edit();
        self.theme_view.draft.name = name.to_string();
        self.theme_view.draft.origin = Origin::New;
        self.focus = crate::explorer::Focus::Theme;
        self.info(format!("{name} is a copy: change it, then s saves it"));
    }

    /// `:Theme_Save [NAME]` and `theme.save`: writes the page's theme to `themes/`, with
    /// a name as a new one, and has all of mmte use it. With `force` also over a file
    /// that isn't what the page started from.
    pub(crate) fn save_theme(&mut self, name: &str, force: bool) {
        if !self.theme_view.open {
            return self.error("nothing to save: :Theme opens the theme page, where a theme is changed");
        }
        self.theme_view.leave_edit();
        let draft = &self.theme_view.draft;
        let (mut origin, mut to) = (draft.origin, draft.name.clone());
        if !name.is_empty() && name != to {
            if let Err(e) = self.new_theme_name(name) {
                return self.error(e);
            }
            (origin, to) = (Origin::New, name.to_string());
        }
        if !self.theme_view.changed() && origin != Origin::New {
            return self.info(format!("{to} has no changes to save"));
        }
        let Some(dir) = self.themes_dir() else {
            return self.error("there is no config folder to save a theme in");
        };
        let path = dir.join(format!("{to}.toml"));
        let shown = crate::app::home_relative(&path);
        let draft = &self.theme_view.draft;
        let old = std::fs::read_to_string(&path);
        let expected = match &old {
            Ok(text) => origin == Origin::File && *text == draft.text,
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        };
        if !expected && !force {
            return self.error(format!("{shown} was changed elsewhere: :Theme_Save! replaces it"));
        }
        if crate::fsutil::read_only(&path) && !force {
            return self.error(format!("{shown} is read-only: :Theme_Save! replaces it"));
        }
        let text = file_text(&draft.text, &draft.table);
        let mut theme = match Theme::parse(&to, &text) {
            Ok(t) if t.table == draft.table => t,
            _ => return self.error(format!("{to} can't be written as a theme file")),
        };
        theme.origin = Origin::File;
        let done = std::fs::create_dir_all(&dir).and_then(|()| match force {
            true => crate::fsutil::write_file(&path, text.as_bytes()),
            false => crate::fsutil::replace_text(&path, old.ok().as_deref(), &text),
        });
        if let Err(e) = done {
            return self.error(format!("can't save {shown}: {e}"));
        }
        self.theme = theme.clone();
        self.theme_gen += 1;
        self.theme_view.saved(theme);
        match self.keep_theme(&to) {
            Ok(()) => self.info(format!("saved {shown}")),
            Err(e) => self.error(format!(
                "saved {shown}, but config.toml can't be set to start with it: {e}"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "# Mine.\n[palette]\nred = \"#ff0000\"   # hot\nold = \"#000000\"\n\n[ui]\n\
        \"a.b\" = { fg = \"red\" } # kept\ngone = \"red\"\n\n[syntax]\nx = \"red\"";

    #[test]
    fn a_save_keeps_comments_and_order() {
        let mut t: toml::Table = TEXT.parse().unwrap();
        let mut set = |sec: &str, k: &str, v: Option<&str>| {
            let s = t[sec].as_table_mut().unwrap();
            match v {
                Some(v) => drop(s.insert(k.into(), toml::Value::String(v.into()))),
                None => drop(s.remove(k)),
            }
        };
        set("palette", "red", Some("#112233"));
        set("ui", "gone", None);
        set("ui", "new.one", Some("red"));
        set("syntax", "y", Some("old"));
        assert_eq!(
            patch(TEXT, &t).unwrap(),
            "# Mine.\n[palette]\nred = \"#112233\"   # hot\nold = \"#000000\"\n\n[ui]\n\
             \"a.b\" = { fg = \"red\" } # kept\n\"new.one\" = \"red\"\n\n[syntax]\nx = \"red\"\ny = \"old\"\n"
        );
    }

    #[test]
    fn only_the_theme_changes_in_the_config() {
        let set = |text| with_theme(text, "mine");
        assert_eq!(
            set("# x\ntheme = 'default'  # or\n[options]\ntheme = 1\n").unwrap(),
            "# x\ntheme = \"mine\"  # or\n[options]\ntheme = 1\n"
        );
        assert_eq!(
            set("[options]\na = 1\n").unwrap(),
            "theme = \"mine\"\n[options]\na = 1\n"
        );
        assert_eq!(set("").unwrap(), "theme = \"mine\"\n");
        assert!(set("theme = ").is_err());
        assert!(set(crate::config::DEFAULT_CONFIG).is_ok());
    }

    #[test]
    fn other_layouts_save_the_same_values() {
        for text in [
            "",
            "ui = { a = \"red\" }",
            "[ui.a]\nfg = \"red\"\n",
            "[ui]\n",
            "[ui]\na.fg = \"red\"\n",
        ] {
            let mut t: toml::Table = text.parse().unwrap();
            t.insert(
                "syntax".into(),
                toml::Value::Table("k = { fg = \"#010203\", bold = true }".parse().unwrap()),
            );
            t.insert(
                "ui".into(),
                toml::Value::Table("b = \"blue\"\n\"c.d\" = \"red\"".parse().unwrap()),
            );
            assert_eq!(file_text(text, &t).parse::<toml::Table>().unwrap(), t, "{text:?}");
        }
    }

    #[test]
    fn unchanged_is_the_same_text() {
        for name in Theme::builtin_names() {
            let t = Theme::load(name, None).unwrap();
            assert_eq!(file_text(&t.text, &t.table), t.text);
        }
    }
}
