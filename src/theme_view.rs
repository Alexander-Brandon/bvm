//! The control panel's theme page: the theme in use, with every value open to
//! change. The changes are to a copy, which only the file that was current when the
//! page opened is drawn with. Saving it (see [`crate::theme_files`]) has all of mmte
//! use it; closing the page without that drops it.
//!
//! Colours are typed as six hex digits and show as soon as the sixth is there.
//! A change to a palette colour reaches everything that uses it.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;

use ratatui_core::style::{Color, Modifier, Style};

use crate::document::Document;
use crate::editor::Editor;
use crate::explorer::Focus;
use crate::keys::{self, ctrl};
use crate::mouse::WHEEL_LINES;
use crate::theme::{Origin, Theme, color_text};

/// Rows above the list: the title, and the selected value's full name.
pub(crate) const HEAD: u16 = 2;
/// Changes that `u` can take back.
const MAX_UNDO: usize = 1000;

const UI: &str = "ui";
const SYNTAX: &str = "syntax";
const FLAGS: &[(&str, Modifier)] = &[
    ("bold", Modifier::BOLD),
    ("italic", Modifier::ITALIC),
    ("underline", Modifier::UNDERLINED),
    ("dim", Modifier::DIM),
    ("reverse", Modifier::REVERSED),
    ("strikethrough", Modifier::CROSSED_OUT),
];

/// What a row of the page is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Heading(&'static str),
    /// A `[palette]` colour.
    Palette(String),
    /// A `[ui]` or `[syntax]` key, whose values fold out under it.
    Key(&'static str, String),
    /// One value of a key: `fg`, `bg` or one of [`FLAGS`].
    Value(&'static str, String, &'static str),
}

impl Item {
    fn is_flag(&self) -> bool {
        matches!(self, Item::Value(.., v) if !matches!(*v, "fg" | "bg"))
    }

    /// Its name in full, as in a theme file.
    pub(crate) fn full_name(&self) -> String {
        match self {
            Item::Heading(_) => String::new(),
            Item::Palette(n) => format!("palette: {n}"),
            Item::Key(section, k) => format!("{section}: {k}"),
            Item::Value(section, k, v) => format!("{section}: {k} {v}"),
        }
    }
}

pub(crate) struct Row {
    pub item: Item,
    pub label: String,
    /// A colour, or `on` or `off`; empty when the theme sets none.
    pub value: String,
    /// How the value looks, for the sample beside it.
    pub sample: Style,
}

/// A colour being typed.
struct Edit {
    item: Item,
    /// The digits so far, without the `#`.
    digits: String,
    /// Nothing typed yet: the next digit replaces the old colour.
    fresh: bool,
    before: toml::Table,
}

#[derive(Default)]
pub struct ThemeView {
    /// The panel shows this page.
    pub open: bool,
    /// The temporary theme.
    pub draft: Theme,
    /// The file it is shown on: its id, and its path in case it is read again.
    doc: u64,
    path: Option<PathBuf>,
    /// Goes up with every change, apart from the real theme's, for the
    /// highlight cache.
    draft_gen: u64,
    /// Every key there is: the theme's own and those of mmte's default theme.
    keys: Vec<(&'static str, String)>,
    unfolded: HashSet<(&'static str, String)>,
    pub(crate) selected: Option<Item>,
    pub(crate) top: usize,
    pub(crate) height: usize,
    /// The selection moved: scroll to it on the next frame.
    pub(crate) follow: bool,
    edit: Option<Edit>,
    history: Vec<toml::Table>,
    /// The theme as its file has it.
    on_disk: toml::Table,
    pub(crate) problem: Option<&'static str>,
}

/// The nearest entry for `key`: its own, or that of the parent it falls back to.
fn entry<'a>(table: &'a toml::Table, section: &str, key: &str) -> Option<&'a toml::Value> {
    let section = table.get(section)?.as_table()?;
    let mut key = key;
    loop {
        if let Some(v) = section.get(key) {
            return Some(v);
        }
        key = &key[..key.rfind('.')?];
    }
}

fn section<'a>(table: &'a mut toml::Table, name: &str) -> Option<&'a mut toml::Table> {
    table
        .entry(name)
        .or_insert_with(|| toml::Value::Table(Default::default()))
        .as_table_mut()
}

/// Sets one value in a theme's table, or with `None` takes it out. A key that
/// falls back to its parent gets an entry of its own first, keeping the rest of
/// the parent's look; one left with nothing falls back again.
fn put(table: &mut toml::Table, item: &Item, value: Option<toml::Value>) {
    match item {
        Item::Palette(name) => {
            if let (Some(p), Some(v)) = (section(table, "palette"), value) {
                p.insert(name.clone(), v);
            }
        }
        Item::Value(sec, key, what) => {
            let mut style = match entry(table, sec, key) {
                Some(toml::Value::Table(t)) => t.clone(),
                Some(v) => toml::Table::from_iter([("fg".to_string(), v.clone())]),
                None => toml::Table::new(),
            };
            match value {
                Some(v) => drop(style.insert(what.to_string(), v)),
                None => drop(style.remove(*what)),
            }
            let Some(s) = section(table, sec) else { return };
            if style.is_empty() {
                s.remove(key);
            } else {
                s.insert(key.clone(), toml::Value::Table(style));
            }
        }
        _ => {}
    }
}

impl ThemeView {
    fn style(&self, section: &str, key: &str) -> Style {
        if section == UI {
            self.draft.ui(key)
        } else {
            self.draft.syntax(key).unwrap_or_default()
        }
    }

    fn palette(&self, name: &str) -> Option<&str> {
        self.draft.table.get("palette")?.get(name)?.as_str()
    }

    /// An item's value as text; see [`Row::value`].
    pub fn value(&self, item: &Item) -> String {
        let text = |c: Option<Color>| c.map(color_text).unwrap_or_default();
        match item {
            Item::Heading(_) => String::new(),
            Item::Palette(n) => self.palette(n).unwrap_or_default().to_lowercase(),
            Item::Key(s, k) => {
                let style = self.style(s, k);
                text(style.fg.or(style.bg))
            }
            Item::Value(s, k, "fg") => text(self.style(s, k).fg),
            Item::Value(s, k, "bg") => text(self.style(s, k).bg),
            Item::Value(s, k, flag) => {
                let on = self.style(s, k).add_modifier;
                let on = FLAGS.iter().any(|(n, m)| n == flag && on.contains(*m));
                if on { "on" } else { "off" }.into()
            }
        }
    }

    pub(crate) fn rows(&self) -> Vec<Row> {
        let mut out = Vec::new();
        let mut add = |item: Item, label: String, sample: Style| {
            let value = self.value(&item);
            out.push(Row {
                item,
                label,
                value,
                sample,
            });
        };
        let block = |c: Option<Color>| c.map(|c| Style::new().bg(c)).unwrap_or_default();
        let palette = self.draft.table.get("palette").and_then(|p| p.as_table());
        if let Some(p) = palette.filter(|p| !p.is_empty()) {
            add(Item::Heading("Palette"), "Palette".into(), Style::new());
            for name in p.keys() {
                let hex = self.palette(name).and_then(|s| s.parse().ok());
                add(Item::Palette(name.clone()), name.clone(), block(hex));
            }
        }
        let mut last = "";
        for (sec, key) in &self.keys {
            if *sec != last {
                last = sec;
                let title = if *sec == UI { "Editor" } else { "Syntax" };
                add(Item::Heading(title), title.into(), Style::new());
            }
            let style = self.style(sec, key);
            if *sec == UI && matches!(key.as_str(), "background" | "foreground") {
                // Colours, not styles.
                add(Item::Value(UI, key.clone(), "fg"), key.clone(), block(style.fg));
                continue;
            }
            let unfolded = self.unfolded.contains(&(*sec, key.clone()));
            let mark = if unfolded { "▾" } else { "▸" };
            let look = self.draft.base.patch(style);
            add(Item::Key(sec, key.clone()), format!("{mark} {key}"), look);
            if unfolded {
                add(Item::Value(sec, key.clone(), "fg"), "    text".into(), block(style.fg));
                add(
                    Item::Value(sec, key.clone(), "bg"),
                    "    background".into(),
                    block(style.bg),
                );
                for (flag, _) in FLAGS {
                    add(Item::Value(sec, key.clone(), flag), format!("    {flag}"), Style::new());
                }
            }
        }
        out
    }

    /// The digits typed so far for `item`, and whether they are still the old
    /// colour, waiting to be typed over.
    pub(crate) fn typing(&self, item: &Item) -> Option<(&str, bool)> {
        let e = self.edit.as_ref().filter(|e| e.item == *item)?;
        Some((&e.digits, e.fresh))
    }

    /// Makes `table` the temporary theme.
    fn apply(&mut self, table: toml::Table) {
        if let Ok(mut theme) = Theme::from_table(&self.draft.name, table) {
            theme.text = std::mem::take(&mut self.draft.text);
            theme.origin = self.draft.origin;
            self.draft = theme;
            self.draft_gen += 1;
        }
    }

    fn remember(&mut self, before: toml::Table) {
        if before == self.draft.table {
            return;
        }
        if self.history.len() >= MAX_UNDO {
            self.history.remove(0);
        }
        self.history.push(before);
    }

    pub fn selected(&self) -> Option<&Item> {
        self.selected.as_ref()
    }

    /// There is something that closing the page would drop.
    pub fn changed(&self) -> bool {
        self.draft.origin == Origin::New || self.draft.table != self.on_disk
    }

    /// The page's theme was written to a file, and is now `theme`.
    pub(crate) fn saved(&mut self, theme: Theme) {
        self.on_disk = theme.table.clone();
        self.draft = theme;
        self.draft_gen += 1;
    }

    fn start_edit(&mut self, item: Item) {
        let old = self.value(&item);
        self.edit = Some(Edit {
            item,
            digits: old.strip_prefix('#').unwrap_or("").to_string(),
            fresh: true,
            before: self.draft.table.clone(),
        });
    }

    /// Shows the colour typed so far, once it is whole.
    fn show_edit(&mut self) {
        let Some(e) = &self.edit else { return };
        let mut table = e.before.clone();
        if e.digits.len() == 6 {
            let hex = format!("#{}", e.digits.to_lowercase());
            put(&mut table, &e.item, Some(toml::Value::String(hex)));
        }
        self.apply(table);
    }

    fn type_digits(&mut self, text: &str) {
        let Some(e) = &mut self.edit else { return };
        for c in text.chars().filter(char::is_ascii_hexdigit) {
            if std::mem::take(&mut e.fresh) {
                e.digits.clear();
            }
            if e.digits.len() < 6 {
                e.digits.push(c);
            }
        }
        self.show_edit();
    }

    fn cancel_edit(&mut self) {
        if let Some(e) = self.edit.take() {
            self.apply(e.before);
        }
        self.problem = None;
    }

    /// Keeps what was typed. Empty takes the colour out; a part of one stays to
    /// be finished.
    fn commit_edit(&mut self) {
        self.problem = None;
        let Some(e) = &self.edit else { return };
        if e.fresh {
            return self.cancel_edit();
        }
        let palette = matches!(e.item, Item::Palette(_));
        match e.digits.len() {
            6 => {}
            0 if palette => return self.problem = Some("A palette colour can't be empty"),
            0 => {
                let mut table = e.before.clone();
                put(&mut table, &e.item, None);
                self.apply(table);
            }
            _ => return self.problem = Some("Needs 6 hex digits"),
        }
        if let Some(e) = self.edit.take() {
            self.remember(e.before);
        }
    }

    /// Something else was clicked: keeps a whole colour, drops part of one.
    pub(crate) fn leave_edit(&mut self) {
        if self.edit.as_ref().is_some_and(|e| e.digits.len() == 6) {
            self.commit_edit();
        } else {
            self.cancel_edit();
        }
    }

    fn undo(&mut self) {
        match self.history.pop() {
            Some(table) => {
                self.apply(table);
                self.problem = None;
            }
            None => self.problem = Some("Nothing to undo"),
        }
    }

    /// Enter or a click on the selected row.
    fn act(&mut self) {
        let Some(item) = self.selected.clone() else { return };
        match &item {
            Item::Heading(_) => {}
            Item::Key(s, k) => {
                let key = (*s, k.clone());
                if !self.unfolded.remove(&key) {
                    self.unfolded.insert(key);
                }
            }
            Item::Value(..) if item.is_flag() => {
                let before = self.draft.table.clone();
                let mut table = before.clone();
                let on = self.value(&item) == "on";
                put(&mut table, &item, (!on).then_some(toml::Value::Boolean(true)));
                self.apply(table);
                self.remember(before);
            }
            _ => self.start_edit(item),
        }
    }
}

impl Editor {
    pub fn theme_shown(&self) -> bool {
        self.theme_view.open && !self.opts.filetree
    }

    /// Has the page start again from the theme in use, for the current file.
    pub(crate) fn start_draft(&mut self) {
        let of = |t: &Theme, sec: &str| -> BTreeSet<String> {
            let keys = t.table.get(sec).and_then(|s| s.as_table());
            keys.into_iter().flat_map(|s| s.keys().cloned()).collect()
        };
        let default = Theme::load("default", None).unwrap_or_default();
        let mut all = Vec::new();
        for sec in [UI, SYNTAX] {
            let mut keys: Vec<String> = of(&self.theme, sec).union(&of(&default, sec)).cloned().collect();
            // The two everything else is drawn on come first.
            keys.sort_by_key(|k| !(sec == UI && matches!(k.as_str(), "background" | "foreground")));
            all.extend(keys.into_iter().map(|k| (sec, k)));
        }
        let old = std::mem::take(&mut self.theme_view);
        self.theme_view = ThemeView {
            draft: self.theme.clone(),
            on_disk: self.theme.table.clone(),
            doc: self.doc.id,
            path: self.doc.path.clone(),
            draft_gen: old.draft_gen + 1,
            keys: all,
            open: old.open,
            unfolded: old.unfolded,
            selected: old.selected,
            top: old.top,
            height: old.height,
            ..Default::default()
        };
    }

    /// Opens the page on the theme in use, or closes it and drops what isn't saved.
    pub(crate) fn show_theme(&mut self, show: bool) {
        if show && !self.theme_view.open {
            self.theme_view = ThemeView {
                draft_gen: self.theme_view.draft_gen,
                ..Default::default()
            };
            self.start_draft();
        }
        if show {
            self.hide_tree();
            self.show_search(false);
            self.show_plugins(false);
            self.show_sessions(false);
            self.show_git(false);
            self.hide_page();
            self.theme_view.follow = true;
            self.focus = Focus::Theme;
        } else {
            if self.focus == Focus::Theme {
                self.focus = Focus::Editor;
            }
            if self.theme_view.open && self.theme_view.changed() {
                let name = &self.theme_view.draft.name;
                self.info(format!("Theme page closed: the unsaved changes to {name} are gone"));
            }
            self.theme_view.edit = None;
        }
        self.theme_view.open = show;
    }

    /// Runs `theme.toggle`, `theme.pick`, `theme.copy` or `theme.save`.
    pub(crate) fn theme_action(&mut self, name: &str) {
        match name {
            "theme.pick" => self.pick_theme(),
            "theme.copy" => self.open_cmdline(':', "Theme_Copy ".into(), None, None),
            "theme.save" => self.save_theme("", false),
            _ => self.toggle_theme(),
        }
    }

    /// `theme.toggle` and `:Theme`: into the page, or closes it from there.
    pub(crate) fn toggle_theme(&mut self) {
        let show = !(self.theme_shown() && self.focus == Focus::Theme);
        if show {
            self.leave_mode();
            self.explore = None;
        }
        self.show_theme(show);
    }

    /// `doc` is drawn with the temporary theme.
    fn previews_theme(&self, doc: &Document) -> bool {
        let v = &self.theme_view;
        self.theme_shown() && (doc.id == v.doc || (v.path.is_some() && doc.path == v.path))
    }

    /// Swaps the temporary theme in for drawing the current document, when it is
    /// the one that has it. Give what it returns to [`Editor::theme_drawn`]
    /// afterwards, to swap back.
    pub(crate) fn theme_for_drawing(&mut self) -> Option<u64> {
        if !self.previews_theme(&self.doc) {
            return None;
        }
        std::mem::swap(&mut self.theme, &mut self.theme_view.draft);
        // A number the real theme never has, so neither finds the other's
        // highlights in the cache.
        let draft_gen = (1 << 63) | self.theme_view.draft_gen;
        Some(std::mem::replace(&mut self.theme_gen, draft_gen))
    }

    pub(crate) fn theme_drawn(&mut self, real_gen: Option<u64>) {
        if let Some(n) = real_gen {
            std::mem::swap(&mut self.theme, &mut self.theme_view.draft);
            self.theme_gen = n;
        }
    }

    /// A colour is being typed: digits go there before any key binding.
    pub(crate) fn theme_typing(&self) -> bool {
        self.theme_view.edit.is_some()
            && self.focus == Focus::Theme
            && self.theme_shown()
            && self.explore.is_none()
            && !matches!(self.mode, crate::editor::Mode::CmdLine { .. })
    }

    /// The page as rows, with the selection on one of them.
    pub(crate) fn theme_rows(&mut self) -> Vec<Row> {
        if self.focus != Focus::Theme {
            self.theme_view.leave_edit();
        }
        let v = &mut self.theme_view;
        let rows = v.rows();
        if !rows.iter().any(|r| Some(&r.item) == v.selected.as_ref()) {
            let first = rows.iter().find(|r| !matches!(r.item, Item::Heading(_)));
            v.selected = first.map(|r| r.item.clone());
        }
        rows
    }

    pub(crate) fn paste_color(&mut self, text: &str) {
        self.theme_view.type_digits(text.trim());
    }

    /// One key on the page.
    pub(crate) fn theme_key(&mut self, c: char) {
        let v = &mut self.theme_view;
        if v.edit.is_some() {
            v.problem = None;
            match c {
                keys::ENTER => v.commit_edit(),
                keys::ESC => v.cancel_edit(),
                c if c == keys::BS || c == ctrl('h') => {
                    if let Some(e) = &mut v.edit {
                        e.fresh = false;
                        e.digits.pop();
                    }
                    v.show_edit();
                }
                c if c == ctrl('u') => {
                    if let Some(e) = &mut v.edit {
                        e.fresh = false;
                        e.digits.clear();
                    }
                    v.show_edit();
                }
                c if c == ctrl('v') => self.clipboard_action("clipboard.paste"),
                c => v.type_digits(c.encode_utf8(&mut [0; 4])),
            }
            return;
        }
        v.problem = None;
        let rows: Vec<Item> = v.rows().into_iter().map(|r| r.item).collect();
        let stops: Vec<&Item> = rows.iter().filter(|i| !matches!(i, Item::Heading(_))).collect();
        let last = stops.len().saturating_sub(1);
        let at = stops.iter().position(|i| Some(*i) == v.selected.as_ref()).unwrap_or(0);
        let page = v.height.max(2) / 2;
        let to = match c {
            'j' | keys::DOWN => at + 1,
            'k' | keys::UP => at.saturating_sub(1),
            'g' | keys::HOME => 0,
            'G' | keys::END => last,
            c if c == keys::PAGE_DOWN || c == ctrl('d') => at + page,
            c if c == keys::PAGE_UP || c == ctrl('u') => at.saturating_sub(page),
            keys::ENTER | keys::TAB => return v.act(),
            'u' => return v.undo(),
            c if c == ctrl('z') => return v.undo(),
            's' => return self.save_theme("", false),
            'c' => return self.theme_action("theme.copy"),
            't' => return self.pick_theme(),
            ':' => return self.command_key(c),
            keys::ESC => return self.focus = Focus::Editor,
            'q' => return self.show_theme(false),
            _ => return,
        };
        v.selected = stops.get(to.min(last)).map(|i| (*i).clone());
        v.follow = true;
    }

    pub(crate) fn scroll_theme(&mut self, down: bool) {
        let v = &mut self.theme_view;
        v.follow = false;
        v.top = if down {
            v.top + WHEEL_LINES
        } else {
            v.top.saturating_sub(WHEEL_LINES)
        };
    }

    /// A click `row` rows below the page's top.
    pub(crate) fn click_theme(&mut self, row: u16) {
        self.focus = Focus::Theme;
        let v = &mut self.theme_view;
        let Some(row) = row.checked_sub(HEAD) else { return };
        // Found before a colour being typed is put away, which moves no rows.
        let item = v.rows().into_iter().nth(v.top + row as usize).map(|r| r.item);
        let Some(item) = item.filter(|i| !matches!(i, Item::Heading(_))) else {
            return;
        };
        if v.typing(&item).is_some() {
            return;
        }
        v.leave_edit();
        v.selected = Some(item);
        v.act();
    }
}
