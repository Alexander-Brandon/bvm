//! The control panel's plugins page: every plugin this mmte has or config.toml
//! asks for, whether it is in effect, and why not when it isn't. It only shows
//! them; config.toml turns them on and off.

use std::collections::HashSet;

use crate::editor::Editor;
use crate::explorer::Focus;
use crate::keymap::{Action, MapMode};
use crate::keys::{self, ctrl};
use crate::mouse::WHEEL_LINES;
use crate::plugins::{Info, Status};

#[derive(Default)]
pub struct PluginView {
    /// The panel shows this page.
    pub open: bool,
    /// The selected plugin's name, and those showing their details.
    pub selected: String,
    unfolded: HashSet<String>,
    pub(crate) top: usize,
    /// The selection moved: scroll to it on the next frame.
    pub(crate) follow: bool,
    /// The plugin on each line of the page when last drawn, for clicks.
    pub(crate) lines: Vec<Option<String>>,
}

/// What a line of the page is, for its colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    Heading,
    /// A plugin's name, with its state at the right edge.
    Name,
    /// More about the plugin above.
    About,
    /// Something wrong with it.
    Problem,
    Blank,
}

pub(crate) struct Line {
    pub part: Part,
    pub plugin: Option<String>,
    pub text: String,
    /// A plugin's state in a word, and whether it is in effect.
    pub state: (&'static str, bool),
}

impl Info {
    fn word(&self) -> &'static str {
        match self.status {
            Status::On => "on",
            Status::Off => "off",
            Status::Stopped(_) => "stopped",
            Status::Refused(_) => "bad settings",
            Status::Missing(_) => "not built",
        }
    }

    fn group(&self) -> &'static str {
        match self.status {
            Status::On => "In effect",
            Status::Off => "Off",
            _ => "Not working",
        }
    }
}

impl Editor {
    pub fn plugins_shown(&self) -> bool {
        self.plugin_view.open && !self.opts.filetree
    }

    /// Shows the page in the panel, in place of what is there, or hides it.
    pub(crate) fn show_plugins(&mut self, show: bool) {
        if show {
            self.hide_tree();
            self.show_search(false);
            self.show_theme(false);
            self.hide_page();
            self.show_sessions(false);
            self.show_git(false);
            self.plugins.inspect();
            self.plugin_view.follow = true;
            self.focus = Focus::Plugins;
        } else if self.focus == Focus::Plugins {
            self.focus = Focus::Editor;
        }
        self.plugin_view.open = show;
    }

    /// `plugins.toggle` and `:Plugins`.
    pub(crate) fn toggle_plugins(&mut self) {
        let show = !(self.plugins_shown() && self.focus == Focus::Plugins);
        if show {
            self.leave_mode();
            self.explore = None;
        }
        self.show_plugins(show);
    }

    /// The plugins in the order the page has them.
    fn plugin_infos(&self) -> Vec<Info> {
        let mut all = self.plugins.infos();
        let order = |i: &Info| match i.group() {
            "In effect" => 0,
            "Not working" => 1,
            _ => 2,
        };
        all.sort_by_key(order);
        all
    }

    /// The keys bound to a plugin's action, in any mode.
    fn keys_for(&self, action: &str) -> String {
        let mut out: Vec<String> = Vec::new();
        for mode in [MapMode::Normal, MapMode::Visual, MapMode::Insert, MapMode::Mouse] {
            for b in self.keymap.for_mode(mode) {
                if matches!(&b.action, Action::Named(n) if *n == action) {
                    let shown = |c: char| if c == ' ' { "␣".into() } else { keys::display(c) };
                    let keys: String = b.keys.chars().map(shown).collect();
                    if !out.contains(&keys) {
                        out.push(keys);
                    }
                }
            }
        }
        if out.is_empty() {
            "no key".into()
        } else {
            out.join(", ")
        }
    }

    /// The page as lines that still need wrapping.
    pub(crate) fn plugin_lines(&mut self) -> Vec<Line> {
        let infos = self.plugin_infos();
        if !infos.iter().any(|i| i.name == self.plugin_view.selected) {
            self.plugin_view.selected = infos.first().map(|i| i.name.clone()).unwrap_or_default();
        }
        let mut out: Vec<Line> = Vec::new();
        let mut group = "";
        if !infos.iter().any(|i| i.status == Status::On) {
            // Said outright, rather than left out.
            for (part, text) in [
                (Part::Heading, "In effect (0)"),
                (Part::About, "None"),
                (Part::Blank, ""),
            ] {
                out.push(Line {
                    part,
                    plugin: None,
                    text: text.into(),
                    state: ("", false),
                });
            }
        }
        for i in &infos {
            let mut add = |part, text: String, owned: bool| {
                out.push(Line {
                    part,
                    plugin: owned.then(|| i.name.clone()),
                    text,
                    state: (i.word(), i.status == Status::On),
                })
            };
            if i.group() != group {
                if !group.is_empty() {
                    add(Part::Blank, String::new(), false);
                }
                group = i.group();
                let n = infos.iter().filter(|o| o.group() == group).count();
                add(Part::Heading, format!("{group} ({n})"), false);
            }
            let unfolded = self.plugin_view.unfolded.contains(&i.name);
            let mark = if unfolded { "▾" } else { "▸" };
            add(Part::Name, format!("{mark} {}", i.name), true);
            if let Status::Stopped(why) | Status::Refused(why) | Status::Missing(why) = &i.status {
                add(Part::Problem, why.clone(), true);
            }
            if !i.about.is_empty() {
                add(Part::About, i.about.to_string(), true);
            }
            if !unfolded {
                continue;
            }
            for c in i.commands {
                add(Part::About, format!("Command: :{c}"), true);
            }
            for a in i.actions {
                add(Part::About, format!("Action: {a} ({})", self.keys_for(a)), true);
            }
            if !i.motions.is_empty() {
                add(Part::About, format!("Motions: {}", i.motions.join(" ")), true);
            }
            for c in i.objects {
                add(Part::About, format!("Text object: i{c} a{c}"), true);
            }
            if !i.themes.is_empty() {
                add(Part::About, format!("Themes: {}", i.themes.join(" ")), true);
            }
            if !i.settings.is_empty() {
                add(Part::About, format!("Settings: {}", i.settings), true);
            }
            for w in &i.warnings {
                add(Part::About, format!("Note: {w}"), true);
            }
            add(Part::About, i.origin.to_string(), true);
            if i.status == Status::Off {
                add(
                    Part::About,
                    format!("To turn it on, add {:?} to plugins in config.toml", i.name),
                    true,
                );
            }
        }
        out
    }

    fn unfold_plugin(&mut self) {
        let v = &mut self.plugin_view;
        if !v.unfolded.remove(&v.selected) {
            v.unfolded.insert(v.selected.clone());
        }
        v.follow = true;
    }

    /// One key on the page, as in the file tree.
    pub(crate) fn plugins_key(&mut self, c: char) {
        let names: Vec<String> = self.plugin_infos().into_iter().map(|i| i.name).collect();
        let last = names.len().saturating_sub(1);
        let at = names.iter().position(|n| *n == self.plugin_view.selected).unwrap_or(0);
        let to = match c {
            'j' | keys::DOWN => (at + 1).min(last),
            'k' | keys::UP => at.saturating_sub(1),
            'g' | keys::HOME => 0,
            'G' | keys::END => last,
            keys::ENTER | keys::TAB => return self.unfold_plugin(),
            c if c == keys::PAGE_DOWN || c == ctrl('d') => return self.scroll_plugins(true),
            c if c == keys::PAGE_UP || c == ctrl('u') => return self.scroll_plugins(false),
            ':' => return self.command_key(c),
            'q' | keys::ESC => return self.show_plugins(false),
            _ => return,
        };
        self.plugin_view.follow = true;
        if let Some(name) = names.get(to) {
            self.plugin_view.selected = name.clone();
        }
    }

    /// Scrolls the page without moving the selection.
    pub(crate) fn scroll_plugins(&mut self, down: bool) {
        let v = &mut self.plugin_view;
        v.follow = false;
        v.top = if down {
            v.top + WHEEL_LINES
        } else {
            v.top.saturating_sub(WHEEL_LINES)
        };
    }

    /// A click `row` rows below the page's top: a plugin shows its details, or
    /// hides them.
    pub(crate) fn click_plugins(&mut self, row: u16) {
        self.focus = Focus::Plugins;
        let Some(row) = row.checked_sub(1) else { return };
        let line = self.plugin_view.lines.get(self.plugin_view.top + row as usize);
        if let Some(Some(name)) = line {
            self.plugin_view.selected = name.clone();
            self.unfold_plugin();
            self.plugin_view.follow = false;
        }
    }
}
