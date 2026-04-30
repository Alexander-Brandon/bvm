//! The control panel and the dock.
//!
//! The panel is one column on the left or right that shows one [`View`] at a
//! time. The dock is a thin strip on any edge with an icon for each view. While the
//! dock is off there is no column: a view opens in a box over the code, as a picker does.
//! config.toml says where they go; places they were dragged to are kept in the
//! state folder, since mmte never writes to config.toml.

use std::path::PathBuf;

use crate::api::{Filter, Page};
use ratatui_core::layout::{Position, Rect};

use crate::editor::Editor;
use crate::explorer::Focus;
use crate::ide::{Menu, MenuAction};
use crate::shell::Pane;

/// The narrowest panel, and the columns the text keeps beside it.
pub(crate) const MIN_WIDTH: u16 = 8;
const MIN_TEXT: u16 = 20;
/// Columns of a dock on the left or right: an icon and a rule.
const DOCK_WIDTH: u16 = 4;

/// What the control panel can show, and the agent, which has a place of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Files,
    Search,
    Git,
    Plugins,
    Theme,
    Sessions,
    /// A plugin's page, and whose it is.
    Page(&'static str, Page),
    Agent,
}

impl View {
    /// mmte's own pages.
    const OWN: &[View] = &[
        View::Files,
        View::Search,
        View::Git,
        View::Plugins,
        View::Theme,
        View::Sessions,
    ];

    /// Its icon, one column wide in any font, and its name.
    pub(crate) fn label(self) -> (&'static str, &'static str) {
        match self {
            View::Files => ("≡", "Files"),
            View::Search => ("/", "Search"),
            View::Git => ("G", "Git"),
            View::Plugins => ("+", "Plugins"),
            View::Theme => ("#", "Theme"),
            View::Sessions => ("S", "Sessions"),
            View::Page(_, page) => (page.icon, page.name),
            View::Agent => ("A", "Agent"),
        }
    }
}

/// Takes the dock's strip off `area`, when it leaves room for the text.
pub(crate) fn split_dock(side: &str, area: &mut Rect) -> Option<Rect> {
    let mut strip = *area;
    if matches!(side, "top" | "bottom") {
        if area.height < 4 {
            return None;
        }
        strip.height = 1;
        area.height -= 1;
        if side == "top" {
            area.y += 1;
        } else {
            strip.y = area.bottom();
        }
    } else {
        if area.width < DOCK_WIDTH + MIN_TEXT {
            return None;
        }
        strip.width = DOCK_WIDTH;
        area.width -= DOCK_WIDTH;
        if side == "left" {
            area.x += DOCK_WIDTH;
        } else {
            strip.x = area.right();
        }
    }
    Some(strip)
}

/// Takes the panel's columns off `area`, when it leaves room for the text.
pub(crate) fn split_panel(side: &str, width: usize, area: &mut Rect) -> Option<Rect> {
    let width = (width.min(u16::MAX as usize) as u16).max(MIN_WIDTH).min(area.width / 2);
    if area.width < width + MIN_TEXT {
        return None;
    }
    let mut panel = Rect { width, ..*area };
    area.width -= width;
    if side == "left" {
        area.x += width;
    } else {
        panel.x = area.right();
    }
    Some(panel)
}

/// The widest panel that `area` has room for.
pub(crate) fn max_width(area: Rect) -> u16 {
    (area.width / 2).min(area.width.saturating_sub(MIN_TEXT)).max(MIN_WIDTH)
}

/// The edge of `area` that `at` is nearest to, for its shape.
pub(crate) fn nearest_edge(area: Rect, at: Position) -> &'static str {
    let part = |n: u16, from: u16, len: u16| f32::from(n.saturating_sub(from)) / f32::from(len.max(2) - 1);
    let x = part(at.x, area.x, area.width);
    let y = part(at.y, area.y, area.height);
    [("left", x), ("right", 1.0 - x), ("top", y), ("bottom", 1.0 - y)]
        .into_iter()
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map_or("right", |(side, _)| side)
}

impl Editor {
    /// What the panel can show.
    pub(crate) fn panel_views(&self) -> Vec<View> {
        let pages = self.plugins.pages().map(|(plugin, page)| View::Page(plugin, page));
        View::OWN.iter().copied().chain(pages).collect()
    }

    /// The dock's icons.
    pub(crate) fn dock_views(&self) -> Vec<View> {
        let mut views = self.panel_views();
        views.push(View::Agent);
        views
    }

    pub(crate) fn view_shown(&self, view: View) -> bool {
        match view {
            View::Files => self.tree_shown(),
            View::Search => self.search_shown(),
            View::Git => self.git_shown(),
            View::Plugins => self.plugins_shown(),
            View::Theme => self.theme_shown(),
            View::Sessions => self.sessions_shown(),
            View::Page(plugin, page) => self.page_shown() == Some((plugin, page)),
            View::Agent => self.agent.shown,
        }
    }

    /// The view the panel shows, or `None` while it is hidden.
    pub(crate) fn panel_view(&self) -> Option<View> {
        self.panel_views().into_iter().find(|v| self.view_shown(*v))
    }

    /// Without the dock a page is a box over the code that is up while it has the keys:
    /// closes one that was left. Returns the one to draw.
    pub(crate) fn settle_boxed_view(&mut self) -> Option<View> {
        let view = self.panel_view();
        let before = std::mem::replace(&mut self.view_drawn, view.map(|v| (v, self.doc.id)));
        let view = view.filter(|_| !self.opts.dock)?;
        let on_page = !matches!(self.focus, Focus::Editor | Focus::Terminal | Focus::Agent);
        // `:e` typed on a page went to another file.
        let moved_on = before.is_some_and(|(v, doc)| v == view && doc != self.doc.id);
        if on_page && !moved_on {
            return Some(view);
        }
        // Just turned on by the option, which moves no focus.
        if view == View::Files && before.is_none_or(|(v, _)| v != view) {
            self.explore = None;
            self.focus = Focus::Tree;
            return Some(view);
        }
        if on_page {
            self.focus = Focus::Editor;
        }
        // Colours that aren't saved stay on trial, for a look at the code.
        if view != View::Theme || !self.theme_view.changed() {
            self.hide_view(view);
            self.view_drawn = None;
        }
        None
    }

    fn hide_view(&mut self, view: View) {
        match view {
            View::Files => self.hide_tree(),
            View::Search => self.show_search(false),
            View::Git => self.show_git(false),
            View::Plugins => self.show_plugins(false),
            View::Theme => self.show_theme(false),
            View::Sessions => self.show_sessions(false),
            View::Page(..) => self.hide_page(),
            View::Agent => self.hide_pane(Pane::Agent),
        }
    }

    /// Moves into the panel, when it is shown.
    pub(crate) fn focus_panel(&mut self) -> bool {
        self.focus = match self.panel_view() {
            Some(View::Files) => Focus::Tree,
            Some(View::Search) => Focus::Search,
            Some(View::Git) => Focus::Git,
            Some(View::Plugins) => Focus::Plugins,
            Some(View::Theme) => Focus::Theme,
            Some(View::Sessions) => Focus::Sessions,
            Some(View::Page(..)) => Focus::Page,
            Some(View::Agent) | None => return false,
        };
        true
    }

    /// Shows a view and moves into it, or hides it, as its key does.
    pub(crate) fn toggle_view(&mut self, view: View) {
        match view {
            View::Files => self.filetree_action("filetree.toggle"),
            View::Search => self.show_search(!self.search_shown()),
            View::Git => self.show_git(!self.git_shown()),
            View::Plugins => self.show_plugins(!self.plugins_shown()),
            View::Theme => self.show_theme(!self.theme_shown()),
            View::Sessions => self.show_sessions(!self.sessions_shown()),
            View::Page(..) if self.view_shown(view) => self.hide_page(),
            View::Page(plugin, page) => self.show_page(plugin, page),
            View::Agent if self.agent.shown => self.hide_pane(Pane::Agent),
            View::Agent => self.focus_pane(Pane::Agent),
        }
    }

    /// A view was chosen, on the dock or in its picker: as [`Editor::toggle_view`],
    /// from any mode.
    pub(crate) fn click_view(&mut self, view: View) {
        self.leave_mode();
        self.explore = None;
        self.toggle_view(view);
    }

    /// `dock.pick`: the dock's views as a picker, with or without the dock.
    pub(crate) fn pick_view(&mut self) {
        let views = self.dock_views();
        let items = views
            .iter()
            .map(|v| {
                let (icon, name) = v.label();
                let detail = if self.view_shown(*v) { "open" } else { "" };
                (format!("{icon}  {name}"), detail.to_string())
            })
            .collect();
        let mut menu = Menu::new("Dock", items, MenuAction::Views { views });
        menu.filter = Filter::Fuzzy;
        self.open_menu(menu);
    }

    fn position(opts: &crate::options::Options, name: &str) -> String {
        match name {
            "panelside" => opts.panelside.clone(),
            "dockside" => opts.dockside.clone(),
            "terminalheight" => opts.terminalheight.to_string(),
            "agentwidth" => opts.agentwidth.to_string(),
            _ => opts.filetreewidth.to_string(),
        }
    }

    /// Sets one of the options for places and sizes, for every file.
    pub(crate) fn set_position(&mut self, name: &str, value: &str) {
        if self.opts.set(&format!("{name}={value}")).is_ok() {
            self.config_opts.keep_editor_wide(&self.opts);
        }
    }

    fn positions_file(&self) -> Option<PathBuf> {
        self.state_dir.as_ref().map(|d| d.join("positions"))
    }

    /// The saved positions: option, what config.toml said then, and the value.
    fn saved_positions(&self) -> Vec<[String; 3]> {
        let text = self.positions_file().and_then(|f| std::fs::read_to_string(f).ok());
        text.unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let mut words = l.split_whitespace().map(str::to_string);
                Some([words.next()?, words.next()?, words.next()?])
            })
            .filter(|[name, ..]| {
                matches!(
                    name.as_str(),
                    "panelside" | "dockside" | "filetreewidth" | "terminalheight" | "agentwidth"
                )
            })
            .collect()
    }

    /// Puts things where they were last dragged to. Changing the option in
    /// config.toml since then wins.
    pub(crate) fn load_positions(&mut self) {
        for [name, written, value] in self.saved_positions() {
            if Self::position(&self.written_opts, &name) == written {
                let _ = self.config_opts.set(&format!("{name}={value}"));
            }
        }
    }

    /// Remembers where `name` was dragged to.
    pub(crate) fn save_position(&mut self, name: &str) {
        let Some(file) = self.positions_file() else { return };
        let mut saved = self.saved_positions();
        saved.retain(|[n, ..]| n != name);
        saved.push([
            name.to_string(),
            Self::position(&self.written_opts, name),
            Self::position(&self.opts, name),
        ]);
        let text: String = saved.iter().map(|p| p.join(" ") + "\n").collect();
        if let Some(dir) = file.parent() {
            let _ = crate::fsutil::private_dir(dir);
        }
        let tmp = file.with_extension("tmp");
        let done = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(tmp, file));
        if let Err(e) = done {
            self.error(format!("can't save the position: {e}"));
        }
    }
}
