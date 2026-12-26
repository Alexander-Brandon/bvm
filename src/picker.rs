//! Pickers: the lists LSP menus, `:ls` and plugins open. bvm draws them, reads
//! their keys and filters them; what a choice does lives with whoever opened
//! the list ([`MenuAction`]).
//!
//! Every picker moves with the arrows, Ctrl-n/Ctrl-p and Ctrl-j/Ctrl-k; one
//! without a filter also with j and k. A `Fuzzy` one puts typed
//! letters in a query line and matches them against the labels
//! ([`crate::fuzzy`]); a `Live` one sends each query to its plugin, 50 ms
//! after the last key, and shows whatever items come back.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use bvm_api::{Filter, Preview};

use crate::document::Document;
use crate::editor::Editor;
use crate::ide::{MenuAction, StyledLine};
use crate::keys::{self, ctrl};

/// How long a Live picker waits after a key before sending the query.
pub const LIVE_DELAY: Duration = Duration::from_millis(50);

/// An open picker.
pub struct Menu {
    pub title: String,
    /// Label and detail of every item.
    pub items: Vec<(String, String)>,
    /// The highlighted row, a position in `shown`.
    pub selected: usize,
    /// First row shown.
    pub top: usize,
    pub action: MenuAction,
    pub filter: Filter,
    pub query: String,
    /// The items on show, best first: each item's index and the label chars
    /// the query matched.
    pub shown: Vec<(usize, Vec<usize>)>,
    pub multi: bool,
    /// Marked items, by index into `items`.
    pub marked: BTreeSet<usize>,
    /// Each item's preview, when the picker shows them.
    pub previews: Vec<Option<Preview>>,
    pub preview: bool,
}

impl Menu {
    /// A plain list: no filter, no marks, no previews.
    pub fn new(title: impl Into<String>, items: Vec<(String, String)>, action: MenuAction) -> Menu {
        let mut m = Menu {
            title: title.into(),
            items,
            selected: 0,
            top: 0,
            action,
            filter: Filter::None,
            query: String::new(),
            shown: Vec::new(),
            multi: false,
            marked: BTreeSet::new(),
            previews: Vec::new(),
            preview: false,
        };
        m.refilter();
        m
    }

    /// The highlighted item, as an index into `items`.
    pub fn current(&self) -> Option<usize> {
        self.shown.get(self.selected).map(|(i, _)| *i)
    }

    /// What Enter chooses: the marked items, or the highlighted one.
    pub fn chosen(&self) -> Vec<usize> {
        if self.marked.is_empty() {
            self.current().into_iter().collect()
        } else {
            self.marked.iter().copied().collect()
        }
    }

    /// Works out `shown` again after the items or the query changed. The
    /// highlighted item stays highlighted while it is still shown.
    pub fn refilter(&mut self) {
        let keep = self.current();
        self.shown = match self.filter {
            Filter::Fuzzy => crate::fuzzy::filter(&self.query, self.items.iter().map(|(l, _)| l.as_str())),
            _ => (0..self.items.len()).map(|i| (i, Vec::new())).collect(),
        };
        self.selected = keep
            .and_then(|k| self.shown.iter().position(|(i, _)| *i == k))
            .unwrap_or(0);
    }

    /// Replaces the items, or adds to them with `append`. Replacing clears the marks.
    pub fn set_items(&mut self, items: Vec<(String, String)>, previews: Vec<Option<Preview>>, append: bool) {
        if !append {
            self.items.clear();
            self.previews.clear();
            self.marked.clear();
            self.selected = 0;
        }
        self.items.extend(items);
        self.previews.extend(previews);
        self.refilter();
    }

    /// Keeps the highlighted row within `rows` rows.
    pub fn scroll(&mut self, rows: usize) {
        let rows = rows.max(1);
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + rows {
            self.top = self.selected + 1 - rows;
        }
        self.top = self.top.min(self.shown.len().saturating_sub(rows));
    }

    fn step(&mut self, down: bool) {
        let n = self.shown.len();
        if n > 0 {
            self.selected = if down {
                (self.selected + 1) % n
            } else {
                (self.selected + n - 1) % n
            };
        }
    }
}

/// Keys the picker reads itself rather than typing into the query.
fn is_typed(c: char) -> bool {
    !c.is_control() && !('\u{e000}'..='\u{f8ff}').contains(&c)
}

impl Editor {
    /// Keys while a picker is open.
    pub(crate) fn menu_key(&mut self, c: char) {
        let Some(menu) = &mut self.ide.menu else { return };
        if let MenuAction::Plugin { actions, .. } = &menu.action {
            if let Some((_, action)) = actions.iter().find(|(k, _)| *k == c) {
                let action = action.clone();
                return self.choose_with(&action);
            }
        }
        let typing = menu.filter != Filter::None;
        let mut query_changed = false;
        match c {
            keys::ESC => return self.close_menu(),
            c if c == ctrl('c') => return self.close_menu(),
            'q' if !typing => return self.close_menu(),
            keys::ENTER => return self.choose_with("open"),
            keys::TAB | keys::S_TAB if menu.multi => {
                if let Some(i) = menu.current() {
                    if !menu.marked.remove(&i) {
                        menu.marked.insert(i);
                    }
                }
                menu.step(c == keys::TAB);
            }
            keys::DOWN | keys::TAB => menu.step(true),
            keys::UP | keys::S_TAB => menu.step(false),
            // Ctrl-j is '\n'; Enter reaches bvm as '\r'.
            c if c == ctrl('n') || c == ctrl('j') => menu.step(true),
            c if c == ctrl('p') || c == ctrl('k') => menu.step(false),
            'j' if !typing => menu.step(true),
            'k' if !typing => menu.step(false),
            'g' | keys::HOME if !typing => menu.selected = 0,
            'G' | keys::END if !typing => menu.selected = menu.shown.len().saturating_sub(1),
            keys::BS | keys::DEL if typing => query_changed = menu.query.pop().is_some(),
            c if typing && c == ctrl('h') => query_changed = menu.query.pop().is_some(),
            c if typing && c == ctrl('u') => {
                query_changed = !menu.query.is_empty();
                menu.query.clear();
            }
            c if typing && is_typed(c) => {
                menu.query.push(c);
                query_changed = true;
            }
            _ => {}
        }
        if query_changed {
            self.query_changed();
        }
    }

    /// Pasted text goes into the query, its first line only.
    pub(crate) fn paste_query(&mut self, text: &str) {
        let Some(menu) = &mut self.ide.menu else { return };
        if menu.filter != Filter::None {
            let line = text.lines().next().unwrap_or("");
            menu.query.extend(line.chars().filter(|c| is_typed(*c)).take(1000));
            self.query_changed();
        }
    }

    fn query_changed(&mut self) {
        let Some(menu) = &mut self.ide.menu else { return };
        match menu.filter {
            Filter::Fuzzy => {
                menu.refilter();
                menu.selected = 0;
            }
            Filter::Live => self.ide.query_due = Some(Instant::now() + LIVE_DELAY),
            Filter::None => {}
        }
    }

    /// Sends a Live picker's query to its plugin once [`LIVE_DELAY`] has passed
    /// since the last key, or straight away with `now`.
    pub fn send_picker_query(&mut self, now: bool) {
        let Some(due) = self.ide.query_due else { return };
        if !now && due > Instant::now() {
            return;
        }
        self.ide.query_due = None;
        let Some(menu) = &self.ide.menu else { return };
        match menu.action {
            MenuAction::Plugin { index, id, .. } => {
                let msg = crate::plugins::PickerMsg::Query(menu.query.clone());
                self.plugin_picker_event(index, id, msg);
            }
            MenuAction::Grep { .. } => self.grep_query(),
            MenuAction::Symbols { .. } => self.symbol_query(),
            _ => {}
        }
    }

    /// Works out the highlighted item's preview for a pane `rows` tall, unless
    /// the one shown is still right.
    pub fn refresh_picker_preview(&mut self, rows: usize) {
        let want = self
            .ide
            .menu
            .as_ref()
            .filter(|m| m.preview)
            .and_then(|m| m.current().and_then(|i| m.previews.get(i).cloned().flatten()));
        let Some(want) = want else {
            self.ide.preview = None;
            return;
        };
        if self
            .ide
            .preview
            .as_ref()
            .is_some_and(|(p, r, _)| *p == want && *r == rows)
        {
            return;
        }
        let lines = match &want {
            Preview::Text(text) => {
                let style = self.popup_style();
                text.lines().take(rows).map(|l| vec![(untab(l), style)]).collect()
            }
            Preview::File { path, line } => self.file_preview(path, *line, rows),
        };
        self.ide.preview = Some((want, rows, lines));
    }

    /// `rows` lines of `path` around `line`, highlighted when its grammar is
    /// installed; `line` itself stands out.
    fn file_preview(&self, path: &Path, line: usize, rows: usize) -> Vec<StyledLine> {
        let base = self.popup_style();
        let mut doc = match Document::open(path, None) {
            Ok(d) => d,
            Err(e) => return vec![vec![(format!("can't read {}: {e}", path.display()), base)]],
        };
        let total = doc.len_lines();
        let line = line.min(total.saturating_sub(1));
        let first = line.saturating_sub(rows / 3);
        let count = rows.min(total - first);
        let highlights = self.runtime.clone().and_then(|rt| {
            let head: String = doc.text.line(0).chars().take(200).collect();
            let lang = rt.languages.detect(Some(path), &head)?.name.clone();
            let g = rt.grammar(&lang).ok()?;
            let mut syn = crate::syntax::Syntax::new(g, &mut doc).ok()?;
            syn.highlights(&mut doc, first, count, &rt, &self.theme, self.theme_gen)
        });
        let number_style = base.patch(self.theme.ui("linenr"));
        let target = base.patch(self.theme.ui("menu.selected"));
        (first..first + count)
            .map(|l| {
                let style = if l == line { target } else { base };
                let mut runs: StyledLine = vec![(format!("{:>4} ", l + 1), number_style)];
                for (col, c) in doc.text.line(l).chars().enumerate() {
                    if c == '\n' {
                        break;
                    }
                    let s = match &highlights {
                        Some(h) => style.patch(h.get(l, col)),
                        None => style,
                    };
                    let text = if c == '\t' { "    ".to_string() } else { c.to_string() };
                    match runs.last_mut() {
                        Some((t, st)) if *st == s => t.push_str(&text),
                        _ => runs.push((text, s)),
                    }
                }
                runs
            })
            .collect()
    }
}

fn untab(s: &str) -> String {
    s.replace('\t', "    ")
}
