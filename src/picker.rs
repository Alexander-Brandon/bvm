//! Pickers: the lists LSP menus, `:ls` and plugins open. mmte draws them, reads
//! their keys and filters them; what a choice does lives with whoever opened
//! the list ([`MenuAction`]).
//!
//! Every picker moves with the arrows, Ctrl-n/Ctrl-p and Ctrl-j/Ctrl-k; one
//! without a filter also with j and k. A `Fuzzy` one puts typed
//! letters in a query line and matches them against the labels
//! ([`crate::fuzzy`]); a `Live` one sends each query to its plugin, 50 ms
//! after the last key, and shows whatever items come back.

use std::collections::BTreeSet;
use std::io::{self, Read};
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use crate::api::{Filter, Preview};
use ropey::Rope;

use crate::document::Document;
use crate::editor::Editor;
use crate::ide::{MenuAction, StyledLine};
use crate::keys::{self, ctrl};

/// How long a Live picker waits after a key before sending the query.
pub const LIVE_DELAY: Duration = Duration::from_millis(50);

// The editor's parser normally builds an index on its first pass. Preview a
// bounded window instead so even that first pass stays local to the selection.
const BEFORE: usize = 16 * 1024;
const AFTER: usize = 48 * 1024;
const PREVIEW_DELAY: Duration = Duration::from_millis(40);

struct Window {
    text: Rope,
    first: usize,
    head: String,
}

impl Window {
    fn buffer(text: &Rope, line: usize) -> Self {
        let at = text.line_to_byte(line.min(text.len_lines() - 1));
        let first = if at <= BEFORE {
            0
        } else {
            text.byte_to_line(at - BEFORE - 1) + 1
        };
        let end = text.byte_to_char((at + AFTER).min(text.len_bytes()));
        Self {
            text: text.slice(text.line_to_char(first)..end).into(),
            first,
            head: text.line(0).chars().take(200).collect(),
        }
    }

    fn read(path: &Path, line: usize, cancel: &AtomicBool) -> io::Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("not a regular file"));
        }
        let mut data = Vec::new();
        let mut head = String::new();
        let mut first = 0;
        let mut seen = 0;
        let mut partial = false;
        // A grep hit can be far down the file. Count newlines in blocks,
        // retaining only the recent context and checking for cancellation.
        while seen < line {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let start = data.len();
            let n = (&mut file).take(BEFORE as u64).read_to_end(&mut data)?;
            if start == 0 {
                head = header(&data);
            }
            seen += memchr::memchr_iter(b'\n', &data[start..]).count();
            if n < BEFORE || seen >= line {
                break;
            }
            if data.len() >= 2 * BEFORE {
                partial = data[BEFORE - 1] != b'\n';
                first += memchr::memchr_iter(b'\n', &data[..BEFORE]).count();
                data.drain(..BEFORE);
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if partial {
            // The first block may start in the middle of a UTF-8 character.
            if let Some(i) = memchr::memchr(b'\n', &data) {
                data.drain(..=i);
                first += 1;
            } else {
                // A request beyond EOF may land in the last, very long line.
                let skip = data.iter().take_while(|byte| **byte & 0xc0 == 0x80).count();
                data.drain(..skip);
            }
        }
        let n = file.take(AFTER as u64).read_to_end(&mut data)?;
        if line == 0 {
            head = header(&data);
        }
        let text = match std::str::from_utf8(&data) {
            Ok(s) => s,
            Err(e) if n == AFTER && e.error_len().is_none() => std::str::from_utf8(&data[..e.valid_up_to()]).unwrap(),
            Err(_) => return Err(io::Error::new(io::ErrorKind::InvalidData, "file is not valid UTF-8")),
        };
        let text = text.strip_suffix('\n').unwrap_or(text);
        Ok(Self {
            text: Rope::from_str(text),
            first,
            head,
        })
    }
}

fn header(data: &[u8]) -> String {
    String::from_utf8_lossy(&data[..data.len().min(800)])
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(200)
        .collect()
}

pub(crate) struct Loaded {
    cancel: Arc<AtomicBool>,
    window: io::Result<Window>,
}

struct Request {
    want: Preview,
    rows: usize,
    due: Option<Instant>,
    cancel: Arc<AtomicBool>,
    result: Option<io::Result<Window>>,
}

impl Drop for Request {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(crate) struct Loader {
    pub(crate) notify: Option<Arc<dyn Fn(Loaded) + Send + Sync>>,
    pending: Option<Request>,
}

impl Loader {
    pub(crate) fn clear(&mut self) {
        self.pending = None;
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.pending.as_ref()?.due
    }

    pub(crate) fn loaded(&mut self, loaded: Loaded) {
        if let Some(request) = self.pending.as_mut().filter(|r| Arc::ptr_eq(&r.cancel, &loaded.cancel)) {
            request.result = Some(loaded.window);
        }
    }
}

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
            // Ctrl-j is '\n'; Enter reaches mmte as '\r'.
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
            self.ide.loader.clear();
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
        self.ide.preview = None;
        let lines = match &want {
            Preview::Text(text) => {
                let style = self.popup_style();
                text.lines().take(rows).map(|l| vec![(untab(l), style)]).collect()
            }
            Preview::File { path, line } => {
                let Some(window) = self.preview_window(&want, path, *line, rows) else {
                    return;
                };
                match window {
                    Ok(window) => self.file_preview(path, *line, rows, window),
                    Err(e) => vec![vec![(
                        format!("can't read {}: {e}", path.display()),
                        self.popup_style(),
                    )]],
                }
            }
        };
        self.ide.loader.clear();
        self.ide.preview = Some((want, rows, lines));
    }

    fn preview_window(&mut self, want: &Preview, path: &Path, line: usize, rows: usize) -> Option<io::Result<Window>> {
        let loader = &mut self.ide.loader;
        let Some(notify) = loader.notify.clone() else {
            return Some(match self.open_doc(path) {
                Some(doc) => Ok(Window::buffer(&doc.text, line)),
                None => Window::read(path, line, &AtomicBool::new(false)),
            });
        };
        let now = Instant::now();
        if loader
            .pending
            .as_ref()
            .is_none_or(|r| r.want != *want || r.rows != rows)
        {
            loader.pending = Some(Request {
                want: want.clone(),
                rows,
                due: Some(now + PREVIEW_DELAY),
                cancel: Arc::new(AtomicBool::new(false)),
                result: None,
            });
            return None;
        }
        let request = loader.pending.as_mut()?;
        if request.due.is_none_or(|due| due > now) {
            return request.result.take();
        }
        request.due = None;
        let cancel = request.cancel.clone();
        let docs = std::iter::once(&self.doc).chain(self.parked.iter().map(|p| &p.doc));
        if let Some(doc) = docs.clone().find(|d| d.path.as_deref() == Some(path)) {
            return Some(Ok(Window::buffer(&doc.text, line)));
        }
        // Resolve aliases of unsaved buffers off the input thread, too.
        let modified: Vec<_> = docs
            .filter(|d| d.is_modified())
            .filter_map(|d| Some((d.path.clone()?, d.text.clone())))
            .collect();
        let path = path.to_owned();
        std::thread::spawn(move || {
            let window = match modified.iter().find(|(p, _)| crate::buffers::same_file(p, &path)) {
                Some((_, text)) => Ok(Window::buffer(text, line)),
                None => Window::read(&path, line, &cancel),
            };
            if !cancel.load(Ordering::Relaxed) {
                notify(Loaded { cancel, window });
            }
        });
        None
    }

    fn file_preview(&self, path: &Path, line: usize, rows: usize, window: Window) -> Vec<StyledLine> {
        let base = self.popup_style();
        let mut doc = Document::empty();
        doc.text = window.text;
        let total = doc.len_lines();
        let line = line.saturating_sub(window.first).min(total - 1);
        let first = line.saturating_sub(rows / 3);
        let count = rows.min(total - first);
        let highlights = self.runtime.clone().and_then(|rt| {
            let lang = rt.languages.detect(Some(path), &window.head)?.name.clone();
            let g = rt.grammar(&lang).ok()?;
            let mut syn = crate::syntax::Syntax::new(g, &mut doc).ok()?;
            syn.highlights(&mut doc, first, count, &rt, &self.theme, self.theme_gen)
        });
        let number_style = base.patch(self.theme.ui("linenr"));
        let target = base.patch(self.theme.ui("menu.selected"));
        (first..first + count)
            .map(|l| {
                let style = if l == line { target } else { base };
                let mut runs: StyledLine = vec![(format!("{:>4} ", window.first + l + 1), number_style)];
                for (col, c) in doc.text.line(l).chars().take(2048).enumerate() {
                    if c == '\n' {
                        break;
                    }
                    if c == '\r' {
                        continue;
                    }
                    let s = match &highlights {
                        Some(h) => style.patch(h.get(l, col)),
                        None => style,
                    };
                    if runs.last().is_none_or(|(_, style)| *style != s) {
                        runs.push((String::new(), s));
                    }
                    let run = &mut runs.last_mut().unwrap().0;
                    if c == '\t' {
                        run.push_str("    ");
                    } else {
                        run.push(c);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_preview_cannot_replace_the_current_selection() {
        let mut ed = Editor::new(Document::empty());
        let (tx, rx) = std::sync::mpsc::channel();
        ed.ide.loader.notify = Some(Arc::new(move |result| tx.send(result).unwrap()));
        let mut menu = Menu::new(
            "files",
            vec![("a".into(), String::new()), ("b".into(), String::new())],
            MenuAction::Files { paths: Vec::new() },
        );
        menu.preview = true;
        menu.previews = ["Cargo.toml", "README.md"]
            .map(|p| {
                Some(Preview::File {
                    path: p.into(),
                    line: 0,
                })
            })
            .to_vec();
        ed.open_menu(menu);
        ed.refresh_picker_preview(5);
        assert!(ed.ide.loader.deadline().is_some());
        assert!(rx.try_recv().is_err());
        let load = |ed: &mut Editor| {
            ed.ide.loader.pending.as_mut().unwrap().due = Some(Instant::now());
            ed.refresh_picker_preview(5);
            rx.recv_timeout(Duration::from_secs(3)).unwrap()
        };
        let old = load(&mut ed);
        ed.ide.menu.as_mut().unwrap().selected = 1;
        ed.refresh_picker_preview(5);
        assert!(old.cancel.load(Ordering::Relaxed));
        let new = load(&mut ed);
        ed.ide.loader.loaded(old);
        ed.refresh_picker_preview(5);
        assert!(ed.ide.preview.is_none());
        ed.ide.loader.loaded(new);
        ed.refresh_picker_preview(5);
        assert!(
            ed.ide.preview.as_ref().unwrap().2[0]
                .iter()
                .any(|(s, _)| s.contains("# MMTE"))
        );
        assert!(ed.ide.loader.deadline().is_none());
    }

    #[test]
    fn disk_window_handles_utf8_cuts_and_a_huge_line_before_the_hit() {
        let path = std::env::temp_dir().join(format!("mmte-preview-cuts-{}", std::process::id()));
        std::fs::write(&path, format!("x{}\nnext\n", "界".repeat(AFTER))).unwrap();
        let cancel = AtomicBool::new(false);
        let top = Window::read(&path, 0, &cancel).unwrap();
        assert!(top.text.len_bytes() <= AFTER);
        let next = Window::read(&path, 1, &cancel).unwrap();
        assert_eq!(next.first, 1);
        assert_eq!(next.text, "next");
        std::fs::remove_file(path).unwrap();
    }
}
