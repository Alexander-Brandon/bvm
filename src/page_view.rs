//! The control panel's pages that belong to plugins. A plugin gives the rows and is
//! told of keys on them; moving, scrolling and drawing are done here.

use crate::api::{Page, Row};

use crate::editor::Editor;
use crate::explorer::Focus;
use crate::keys::{self, ctrl};

#[derive(Default)]
pub struct PageView {
    /// The page the panel shows, and whose it is.
    pub(crate) open: Option<(&'static str, Page)>,
    pub(crate) selected: usize,
    pub(crate) top: usize,
    /// Rows the list had when last drawn.
    pub(crate) height: usize,
    /// A key on a row is being handled: going to a place leaves the page for it.
    pub(crate) pressing: bool,
}

impl Editor {
    /// The plugin's page the panel shows; none once the plugin is off.
    pub(crate) fn page_shown(&self) -> Option<(&'static str, Page)> {
        let open = self.page_view.open.filter(|_| !self.opts.filetree)?;
        self.plugins.pages().find(|p| *p == open)
    }

    pub(crate) fn show_page(&mut self, plugin: &'static str, page: Page) {
        self.hide_tree();
        self.show_search(false);
        self.show_plugins(false);
        self.show_theme(false);
        self.show_sessions(false);
        self.show_git(false);
        if self.page_view.open != Some((plugin, page)) {
            self.page_view = PageView::default();
        }
        self.page_view.open = Some((plugin, page));
        self.focus = Focus::Page;
    }

    pub(crate) fn hide_page(&mut self) {
        self.page_view.open = None;
        if self.focus == Focus::Page {
            self.focus = Focus::Editor;
        }
    }

    /// As the other pages' keys do: shows it and moves there, or hides it from there.
    pub(crate) fn toggle_page(&mut self, plugin: &'static str, page: Page) {
        if self.page_shown() == Some((plugin, page)) && self.focus == Focus::Page {
            return self.hide_page();
        }
        self.leave_mode();
        self.explore = None;
        self.show_page(plugin, page);
    }

    /// The page's rows, with the selection on one of them.
    pub(crate) fn page_rows(&mut self) -> Vec<Row> {
        let rows = match self.page_shown() {
            Some((plugin, _)) => self.plugin_page(plugin),
            None => Vec::new(),
        };
        self.page_view.selected = self.page_view.selected.min(rows.len().saturating_sub(1));
        rows
    }

    pub(crate) fn page_key(&mut self, c: char) {
        let last = self.page_rows().len().saturating_sub(1);
        let v = &mut self.page_view;
        let half = (v.height / 2).max(1);
        v.selected = match c {
            'j' | keys::DOWN => v.selected + 1,
            'k' | keys::UP => v.selected.saturating_sub(1),
            'g' | keys::HOME => 0,
            'G' | keys::END => last,
            c if c == ctrl('d') || c == keys::PAGE_DOWN => v.selected + half,
            c if c == ctrl('u') || c == keys::PAGE_UP => v.selected.saturating_sub(half),
            ':' => return self.command_key(c),
            'q' | keys::ESC => return self.hide_page(),
            keys::ENTER => return self.press_page_row('\n'),
            c => return self.press_page_row(c),
        }
        .min(last);
    }

    fn press_page_row(&mut self, key: char) {
        if let Some((plugin, _)) = self.page_shown() {
            self.page_view.pressing = true;
            self.plugin_page_key(plugin, self.page_view.selected, key);
            self.page_view.pressing = false;
        }
    }

    /// A click `row` rows below the page's top selects; a double click is Enter.
    pub(crate) fn click_page(&mut self, row: u16, clicks: u8) {
        self.focus = Focus::Page;
        let Some(row) = row.checked_sub(1) else { return };
        let at = self.page_view.top + row as usize;
        if at < self.page_rows().len() {
            self.page_view.selected = at;
            if clicks == 2 {
                self.press_page_row('\n');
            }
        }
    }
}
