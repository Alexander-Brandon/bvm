//! The control panel's sessions page: this folder's sessions, to go from one to
//! another as the file tree does between files. Those with a name come first, in
//! the order of the alphabet, so that a session keeps its place when it is used.

use crate::editor::Editor;
use crate::explorer::Focus;
use crate::ide::{Menu, MenuAction};
use crate::keys::{self, ctrl};
use crate::session::Info;

#[derive(Default)]
pub struct SessionView {
    /// The panel shows this page.
    pub open: bool,
    /// The selected session's id.
    pub(crate) selected: String,
    pub(crate) top: usize,
    /// Rows the list had when last drawn.
    pub(crate) height: usize,
    /// The sessions as last read. Reading tries each one's lock, which another mmte
    /// could run into, so it is done when something changed and not for each frame.
    list: Vec<Info>,
    pub(crate) stale: bool,
}

impl Editor {
    pub fn sessions_shown(&self) -> bool {
        self.session_view.open && !self.opts.filetree
    }

    /// Shows the page in the panel, in place of what is there, or hides it.
    pub(crate) fn show_sessions(&mut self, show: bool) {
        if show {
            self.hide_tree();
            self.show_search(false);
            self.show_plugins(false);
            self.show_theme(false);
            self.show_git(false);
            self.hide_page();
            self.session_view.stale = true;
            self.session_view.selected = self.session_id();
            self.focus = Focus::Sessions;
        } else if self.focus == Focus::Sessions {
            self.focus = Focus::Editor;
        }
        self.session_view.open = show;
    }

    /// `sessions.toggle` and `:Session` without a name.
    pub(crate) fn toggle_sessions(&mut self) {
        let show = !(self.sessions_shown() && self.focus == Focus::Sessions);
        if show {
            self.leave_mode();
            self.explore = None;
        }
        self.show_sessions(show);
    }

    /// The sessions in the page's order. The one that is open is shown as it is
    /// now, saved or not.
    pub(crate) fn session_rows(&mut self) -> Vec<Info> {
        if std::mem::take(&mut self.session_view.stale) {
            self.session_view.list = self.all_sessions();
        }
        let here = self.current_session();
        let id = here.as_ref().map(|i| i.id.clone());
        let others = self.session_view.list.iter().filter(|i| Some(&i.id) != id.as_ref());
        let mut rows: Vec<Info> = others.cloned().chain(here).collect();
        rows.sort_by_cached_key(|i| {
            let name = i.name.as_ref().map(|n| (n.to_lowercase(), n.clone()));
            // An id starts with when it was made: the newest first.
            (name.is_none(), name, std::cmp::Reverse(i.id.clone()))
        });
        rows
    }

    /// The place of the selected session in `rows`.
    pub(crate) fn selected_session(&self, rows: &[Info]) -> usize {
        rows.iter()
            .position(|i| i.id == self.session_view.selected)
            .unwrap_or(0)
    }

    /// One key on the page, as in the file tree.
    pub(crate) fn sessions_key(&mut self, c: char) {
        let rows = self.session_rows();
        let last = rows.len().saturating_sub(1);
        let at = self.selected_session(&rows);
        let half = (self.session_view.height / 2).max(1);
        let to = match c {
            'j' | keys::DOWN => at + 1,
            'k' | keys::UP => at.saturating_sub(1),
            'g' | keys::HOME => 0,
            'G' | keys::END => last,
            c if c == ctrl('d') || c == keys::PAGE_DOWN => at + half,
            c if c == ctrl('u') || c == keys::PAGE_UP => at.saturating_sub(half),
            keys::ENTER => return self.open_selected_session(),
            'n' => return self.open_cmdline(':', "Session ".into(), None, None),
            'd' => {
                if let Some(info) = rows.get(at) {
                    self.ask_delete_session(info.clone());
                }
                return;
            }
            'R' => {
                self.session_view.stale = true;
                return;
            }
            ':' => return self.command_key(c),
            'q' | keys::ESC => return self.show_sessions(false),
            _ => return,
        };
        if let Some(info) = rows.get(to.min(last)) {
            self.session_view.selected = info.id.clone();
        }
    }

    fn open_selected_session(&mut self) {
        let rows = self.session_rows();
        let Some(id) = rows.get(self.selected_session(&rows)).map(|i| i.id.clone()) else {
            return;
        };
        // Another mmte may have opened, closed or deleted it since.
        self.session_view.stale = true;
        let rows = self.session_rows();
        let Some(info) = rows.iter().find(|i| i.id == id) else {
            return self.error("that session is gone");
        };
        if info.id == self.session_id() {
            self.focus = Focus::Editor;
        } else {
            self.switch_session(info);
        }
    }

    fn ask_delete_session(&mut self, info: Info) {
        let mut delete = "Delete it".to_string();
        if !info.unsaved.is_empty() {
            delete += &format!(
                ", {} with unsaved changes",
                crate::session::plural(info.unsaved.len(), "file")
            );
        }
        // First what loses nothing, as Enter takes it.
        let items = ["Keep it".to_string(), delete].map(|i| (i, String::new())).to_vec();
        let title = format!("Delete session {}?", info.title());
        self.open_menu(Menu::new(title, items, MenuAction::DeleteSession { info }));
    }

    /// A click `row` rows below the page's top selects; a double click opens.
    pub(crate) fn click_sessions(&mut self, row: u16, clicks: u8) {
        self.focus = Focus::Sessions;
        let Some(row) = row.checked_sub(1) else { return };
        let rows = self.session_rows();
        let Some(info) = rows.get(self.session_view.top + row as usize) else {
            return;
        };
        self.session_view.selected = info.id.clone();
        if clicks == 2 {
            self.open_selected_session();
        }
    }
}
