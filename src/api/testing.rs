//! [`FakeHost`]: a [`Host`] over plain lines, for plugin unit tests.

use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::api::{Edit, Highlight, Host, Item, Mode, Picker, PopupText, Program, Sender, Sign, VirtualText};

/// Records what a plugin does: its edits, messages, ex commands and keys.
#[derive(Debug)]
pub struct FakeHost {
    pub lines: Vec<String>,
    pub cursor: (usize, usize),
    pub mode: Mode,
    pub path: Option<PathBuf>,
    pub language: Option<String>,
    pub configured_language_server: Option<String>,
    /// How many [`Host::edit`] calls changed something.
    pub undo_steps: usize,
    pub messages: Vec<String>,
    pub errors: Vec<String>,
    pub ex: Vec<String>,
    pub keys: Vec<String>,
    pub popups: Vec<PopupText>,
    /// Pickers opened, oldest first; `picker_items` changes the last one with its id.
    pub pickers: Vec<Picker>,
    /// The last lists set.
    pub signs: Vec<Sign>,
    pub highlights: Vec<Highlight>,
    pub virtual_text: Vec<VirtualText>,
    /// Places gone to with [`Host::open`], which only changes the path and cursor.
    pub opened: Vec<(PathBuf, usize, usize)>,
    /// Programs run with [`Host::terminal`], each as process 1, 2 and so on.
    pub programs: Vec<Program>,
    pub lsp_refreshes: usize,
    /// Texts shown beside the pointer.
    pub hovers: Vec<String>,
    /// The plugin's page is shown.
    pub page: bool,
    /// Values sent through [`Host::sender`], oldest first.
    pub sent: Arc<Mutex<Vec<Box<dyn Any + Send>>>>,
}

impl FakeHost {
    /// A host showing `text`, split at `\n`, in Normal mode with the cursor at the start.
    pub fn new(text: &str) -> FakeHost {
        FakeHost {
            lines: text.split('\n').map(str::to_string).collect(),
            cursor: (0, 0),
            mode: Mode::Normal,
            path: None,
            language: None,
            configured_language_server: None,
            undo_steps: 0,
            messages: Vec::new(),
            errors: Vec::new(),
            ex: Vec::new(),
            keys: Vec::new(),
            popups: Vec::new(),
            pickers: Vec::new(),
            signs: Vec::new(),
            highlights: Vec::new(),
            virtual_text: Vec::new(),
            opened: Vec::new(),
            programs: Vec::new(),
            lsp_refreshes: 0,
            hovers: Vec::new(),
            page: false,
            sent: Arc::default(),
        }
    }

    /// Takes the values sent so far.
    pub fn take_sent(&mut self) -> Vec<Box<dyn Any + Send>> {
        std::mem::take(&mut *self.sent.lock().unwrap())
    }
}

/// Char column `col` of `line` as a byte offset, clamped to the line's end.
fn byte_at(line: &str, col: usize) -> usize {
    line.char_indices().nth(col).map_or(line.len(), |(i, _)| i)
}

struct FakeEdit<'a> {
    lines: &'a mut Vec<String>,
    changed: bool,
}

impl Edit for FakeEdit<'_> {
    fn replace(&mut self, from: (usize, usize), to: (usize, usize), text: &str) {
        let last = self.lines.len() - 1;
        let (from, to) = (
            (from.0.min(last), from.1),
            (to.0.min(last), to.1).max((from.0.min(last), from.1)),
        );
        let head = &self.lines[from.0][..byte_at(&self.lines[from.0], from.1)];
        let tail = &self.lines[to.0][byte_at(&self.lines[to.0], to.1)..];
        let joined = format!("{head}{text}{tail}");
        let new: Vec<String> = joined.split('\n').map(str::to_string).collect();
        let old: Vec<String> = self.lines.splice(from.0..=to.0, new.clone()).collect();
        self.changed |= old != new;
    }
}

impl Host for FakeHost {
    fn line_count(&self) -> usize {
        self.lines.len()
    }
    fn line(&self, n: usize) -> String {
        self.lines.get(n).cloned().unwrap_or_default()
    }
    fn cursor(&self) -> (usize, usize) {
        self.cursor
    }
    fn mode(&self) -> Mode {
        self.mode
    }
    fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
    fn language(&self) -> Option<&str> {
        self.language.as_deref()
    }
    fn configured_language_server(&self) -> Option<&str> {
        self.configured_language_server.as_deref()
    }
    fn edit(&mut self, f: &mut dyn FnMut(&mut dyn Edit)) {
        let mut e = FakeEdit {
            lines: &mut self.lines,
            changed: false,
        };
        f(&mut e);
        if e.changed {
            self.undo_steps += 1;
        }
    }
    fn set_cursor(&mut self, line: usize, col: usize) {
        self.cursor = (line, col);
    }
    fn message(&mut self, text: &str) {
        self.messages.push(text.to_string());
    }
    fn error(&mut self, text: &str) {
        self.errors.push(text.to_string());
    }
    fn ex(&mut self, cmd: &str) {
        self.ex.push(cmd.to_string());
    }
    fn feed_keys(&mut self, keys: &str) {
        self.keys.push(keys.to_string());
    }
    fn terminal(&mut self, program: Program) -> Result<u32, String> {
        self.programs.push(program);
        Ok(self.programs.len() as u32)
    }
    fn refresh_lsp(&mut self) {
        self.lsp_refreshes += 1;
    }

    fn hover(&mut self, text: &str) {
        self.hovers.push(text.to_string());
    }
    fn toggle_page(&mut self) {
        self.page = !self.page;
    }
    fn popup(&mut self, text: PopupText) {
        self.popups.push(text);
    }
    fn picker(&mut self, p: Picker) {
        self.pickers.push(p);
    }
    fn picker_items(&mut self, id: u64, items: Vec<Item>, append: bool) {
        if let Some(p) = self.pickers.iter_mut().rev().find(|p| p.id == id) {
            if !append {
                p.items.clear();
            }
            p.items.extend(items);
        }
    }
    fn set_signs(&mut self, signs: Vec<Sign>) {
        self.signs = signs;
    }
    fn set_highlights(&mut self, highlights: Vec<Highlight>) {
        self.highlights = highlights;
    }
    fn open(&mut self, path: &Path, line: usize, col: usize) -> bool {
        self.opened.push((path.to_path_buf(), line, col));
        self.path = Some(path.to_path_buf());
        self.cursor = (line, col);
        true
    }
    /// Only the current file is open here.
    fn signs(&self, path: &Path) -> Option<Vec<Sign>> {
        (self.path.as_deref() == Some(path)).then(|| self.signs.clone())
    }
    fn decorate(&mut self, path: &Path, signs: Vec<Sign>, highlights: Vec<Highlight>) -> bool {
        let here = self.path.as_deref() == Some(path);
        if here {
            self.signs = signs;
            self.highlights = highlights;
        }
        here
    }
    fn set_virtual_text(&mut self, text: Vec<VirtualText>) {
        self.virtual_text = text;
    }
    fn sender(&self) -> Sender {
        let sent = self.sent.clone();
        Sender::new(move |v| {
            sent.lock().unwrap().push(v);
            true
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_within_and_across_lines() {
        let mut h = FakeHost::new("héllo\nworld");
        h.edit(&mut |e| e.replace((0, 1), (0, 2), "e"));
        assert_eq!(h.lines, ["hello", "world"]);
        h.edit(&mut |e| e.replace((0, 5), (1, 0), " "));
        assert_eq!(h.lines, ["hello world"]);
        h.edit(&mut |e| e.replace((0, 5), (0, 6), "\n"));
        assert_eq!(h.lines, ["hello", "world"]);
        h.edit(&mut |e| e.replace((0, 0), (0, 0), ""));
        assert_eq!(h.undo_steps, 3);
    }

    #[test]
    fn sender_collects() {
        let mut h = FakeHost::new("");
        assert!(h.sender().send(5u32));
        let sent = h.take_sent();
        assert_eq!(sent[0].downcast_ref::<u32>(), Some(&5));
    }
}
