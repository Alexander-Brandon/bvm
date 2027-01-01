//! Every problem the language servers have reported, for files that aren't open
//! too: the list `diagnostic.list` opens.
//!
//! The servers do the checking; this only keeps what they send, so its size
//! goes with the number of problems, not the size of the project.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::api::{Filter, Preview};
use serde_json::Value;

use crate::document::{Diagnostic, Document, PosEncoding};
use crate::editor::Editor;
use crate::ide::{MenuAction, rel_path};
use crate::lsp::{self, Location};
use crate::picker::Menu;

/// Problems kept in all. More than anyone reads, and a bound on memory.
pub const MAX_PROBLEMS: usize = 5000;

/// A diagnostic as the server sent it, positions in its encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub start: (usize, usize),
    pub end: (usize, usize),
    /// As in [`Diagnostic`].
    pub severity: u8,
    pub message: String,
    pub source: Option<String>,
    pub code: Option<String>,
}

impl Problem {
    pub fn parse(d: &Value) -> Option<Problem> {
        let (start, end) = lsp::range(d.get("range")?)?;
        Some(Problem {
            start,
            end,
            severity: d.get("severity").and_then(Value::as_u64).unwrap_or(1).clamp(1, 4) as u8,
            message: d.get("message").and_then(Value::as_str).unwrap_or("").to_string(),
            source: d.get("source").and_then(Value::as_str).map(str::to_string),
            code: match d.get("code") {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Number(n)) => Some(n.to_string()),
                _ => None,
            },
        })
    }

    pub fn in_doc(&self, doc: &Document, enc: PosEncoding) -> Diagnostic {
        let start = doc.from_lsp_position(self.start.0, self.start.1, enc);
        Diagnostic {
            start,
            end: doc.from_lsp_position(self.end.0, self.end.1, enc).max(start),
            severity: self.severity,
            message: self.message.clone(),
            source: self.source.clone(),
            code: self.code.clone(),
        }
    }
}

#[derive(Default)]
pub struct Problems {
    /// By file: the server that reported them, and the problems.
    files: HashMap<PathBuf, (usize, Vec<Problem>)>,
    kept: usize,
    /// Some were dropped at [`MAX_PROBLEMS`].
    full: bool,
}

impl Problems {
    /// Replaces a file's problems. Hints are left out: servers use them for
    /// things like greying unused code.
    pub fn set(&mut self, server: usize, path: PathBuf, list: &[Problem]) {
        if let Some((_, old)) = self.files.remove(&path) {
            self.kept -= old.len();
        }
        if self.files.is_empty() {
            self.full = false;
        }
        let mut new: Vec<Problem> = list.iter().filter(|p| p.severity < 4).cloned().collect();
        let room = MAX_PROBLEMS - self.kept;
        if new.len() > room {
            new.truncate(room);
            self.full = true;
        }
        if !new.is_empty() {
            self.kept += new.len();
            self.files.insert(path, (server, new));
        }
    }

    pub fn get(&self, path: &Path) -> &[Problem] {
        self.files.get(path).map_or(&[], |(_, l)| l)
    }

    pub(crate) fn get_for(&self, server: usize, path: &Path) -> &[Problem] {
        self.files
            .get(path)
            .filter(|(s, _)| *s == server)
            .map_or(&[], |(_, l)| l)
    }

    pub(crate) fn remove_path(&mut self, path: &Path) {
        let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if let Some((_, old)) = self.files.remove(&path) {
            self.kept -= old.len();
        }
        if self.files.is_empty() {
            self.full = false;
        }
    }

    /// The files with problems that `is` holds for.
    pub fn under(&self, is: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
        self.files.keys().filter(|p| is(p)).cloned().collect()
    }

    pub fn remove_server(&mut self, server: usize) {
        self.files.retain(|_, (s, _)| *s != server);
        self.kept = self.files.values().map(|(_, l)| l.len()).sum();
        self.full &= !self.files.is_empty();
    }

    pub fn clear(&mut self) {
        *self = Problems::default();
    }
}

impl Editor {
    /// `diagnostic.list`: every known problem, errors first.
    pub(crate) fn problem_list(&mut self) {
        let mut all: Vec<(u8, PathBuf, usize, Location, String)> = Vec::new();
        for (path, (server, list)) in &self.ide.problems.files {
            let doc = std::iter::once(&self.doc)
                .chain(self.parked.iter().map(|p| &p.doc))
                .find(|d| d.path.as_deref().map(lsp::path_to_uri) == Some(lsp::path_to_uri(path)));
            let mut add = |severity: u8, start, end, message: &str| {
                let uri = lsp::path_to_uri(path);
                let first = message.lines().next().unwrap_or("").to_string();
                all.push((severity, path.clone(), *server, Location { uri, start, end }, first));
            };
            match doc.filter(|d| d.lsp_encoding.is_some()) {
                // An open file's have moved with its edits.
                Some(doc) => {
                    let enc = doc.lsp_encoding.unwrap_or(PosEncoding::Utf16);
                    for d in doc.diagnostics.iter().filter(|d| d.severity < 4) {
                        let at = |pos| doc.lsp_position(pos, enc);
                        add(d.severity, at(d.start), at(d.end), &d.message);
                    }
                }
                None => {
                    for p in list {
                        add(p.severity, p.start, p.end, &p.message);
                    }
                }
            }
        }
        if all.is_empty() {
            return self.info("no problems");
        }
        all.sort_by(|a, b| (a.0, &a.1, a.3.start).cmp(&(b.0, &b.1, b.3.start)));
        let more = if self.ide.problems.full { "+" } else { "" };
        let title = format!("Problems ({}{more})", all.len());
        let (mut items, mut previews, mut places) = (Vec::new(), Vec::new(), Vec::new());
        for (severity, path, server, place, message) in all {
            let line = place.start.0;
            let sign = ["E", "W", "I"][severity as usize - 1];
            // All in the label, which is what the query matches.
            items.push((
                format!("{sign} {}:{} {message}", rel_path(&path), line + 1),
                String::new(),
            ));
            previews.push(Some(Preview::File { path, line }));
            places.push((server, place));
        }
        let mut menu = Menu::new(title, Vec::new(), MenuAction::Problems { places });
        menu.filter = Filter::Fuzzy;
        menu.preview = true;
        menu.set_items(items, previews, false);
        self.open_menu(menu);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some(n: usize, severity: u8) -> Vec<Problem> {
        let p = Problem {
            start: (0, 0),
            end: (0, 0),
            severity,
            message: String::new(),
            source: None,
            code: None,
        };
        vec![p; n]
    }

    #[test]
    fn keeps_a_bounded_number() {
        let mut p = Problems::default();
        p.set(0, "a".into(), &some(MAX_PROBLEMS - 1, 1));
        p.set(1, "b".into(), &some(10, 2));
        assert_eq!((p.get(Path::new("b")).len(), p.full), (1, true));
        // Replaced, not added to; hints don't count.
        p.set(0, "a".into(), &some(3, 1));
        p.set(0, "c".into(), &some(3, 4));
        assert_eq!((p.kept, p.files.len()), (4, 2));
        p.remove_server(0);
        assert_eq!(p.kept, 1);
        p.set(1, "b".into(), &[]);
        assert_eq!((p.kept, p.files.len()), (0, 0));
    }
}
