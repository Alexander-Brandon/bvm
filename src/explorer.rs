//! Browsing a folder: the file tree in the control panel, and `:Explore` (`:E`),
//! which lists a folder in the main area.
//!
//! Both show one folder at a time: its sub-folders first, then its files.
//! Enter opens the folder or file under the cursor; `-`, `J`, or Enter on the
//! `../` line at the top goes up a level. `a`, `r` and `d` make, rename and delete
//! (see [`crate::file_ops`]).

use std::path::{Path, PathBuf};

use crate::editor::Editor;
use crate::keys;

/// Names left out of a listing: version control and system clutter.
const SKIP: &[&str] = &[".git", ".DS_Store"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
}

#[derive(Debug, Clone)]
pub struct Explorer {
    pub dir: PathBuf,
    /// `..` first, then folders, then files, each sorted without regard to case.
    pub entries: Vec<Entry>,
    pub selected: usize,
    /// First entry shown.
    pub top: usize,
    /// Rows the listing had when last drawn, for paging.
    pub height: usize,
    /// Why the folder could not be read.
    pub error: Option<String>,
    /// A `g` was typed, waiting for the second `g`.
    g_pending: bool,
    stamp: Option<crate::fsutil::Stamp>,
}

impl Explorer {
    pub fn open(dir: &Path) -> Self {
        let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        let mut ex = Explorer {
            dir,
            entries: Vec::new(),
            selected: 0,
            top: 0,
            height: 20,
            error: None,
            g_pending: false,
            stamp: None,
        };
        ex.reload();
        // Start on the first real entry, not on `..`.
        ex.selected = ex.entries.len().min(2) - 1;
        ex
    }

    /// Reads the folder again, keeping the cursor on the same name if it is still there.
    pub fn reload(&mut self) {
        let keep = self.entries.get(self.selected).map(|e| e.name.clone());
        let mut entries = Vec::new();
        self.error = None;
        self.stamp = crate::fsutil::stamp(&self.dir);
        match std::fs::read_dir(&self.dir) {
            Ok(rd) => {
                for entry in rd {
                    let Ok(e) = entry else {
                        self.stamp = None;
                        continue;
                    };
                    let name = e.file_name().to_string_lossy().into_owned();
                    if SKIP.contains(&name.as_str()) {
                        continue;
                    }
                    let dir = match e.file_type() {
                        Ok(t) if !t.is_symlink() => t.is_dir(),
                        _ => {
                            // A symlink's target may change without touching this folder.
                            self.stamp = None;
                            e.path().is_dir()
                        }
                    };
                    entries.push(Entry { name, dir });
                }
            }
            Err(e) => {
                self.stamp = None;
                self.error = Some(e.to_string());
            }
        }
        entries.sort_by_cached_key(|e| (!e.dir, e.name.to_lowercase()));
        entries.insert(
            0,
            Entry {
                name: "..".into(),
                dir: true,
            },
        );
        self.entries = entries;
        self.selected = keep
            .and_then(|k| self.entries.iter().position(|e| e.name == k))
            .unwrap_or(self.selected)
            .min(self.entries.len() - 1);
    }

    /// A manual refresh always rereads. Merely revealing a hidden tree can
    /// reuse a complete listing if the directory has not changed.
    fn refresh(&mut self) {
        if self.stamp.is_none() || self.stamp != crate::fsutil::stamp(&self.dir) {
            self.reload();
        }
    }

    /// The folder's name for a title: `~/projects/mmte/`.
    pub fn title(&self) -> String {
        let shown = match std::env::var_os("HOME").map(PathBuf::from) {
            Some(home) if self.dir.starts_with(&home) => {
                format!("~/{}", self.dir.strip_prefix(&home).unwrap_or(&self.dir).display())
            }
            _ => self.dir.display().to_string(),
        };
        format!("{}/", shown.trim_end_matches('/'))
    }

    /// Goes to the parent folder, with the cursor on the folder just left.
    pub fn up(&mut self) {
        let Some(parent) = self.dir.parent().map(Path::to_path_buf) else {
            return;
        };
        let left = self.dir.file_name().map(|n| n.to_string_lossy().into_owned());
        self.dir = parent;
        self.entries.clear();
        self.top = 0;
        self.reload();
        self.selected = left
            .and_then(|n| self.entries.iter().position(|e| e.name == n))
            .unwrap_or(self.entries.len().min(2) - 1);
    }

    fn enter(&mut self, name: &str) {
        self.dir = self.dir.join(name);
        self.entries.clear();
        self.top = 0;
        self.reload();
        self.selected = self.entries.len().min(2) - 1;
    }

    fn move_by(&mut self, delta: isize) {
        let last = self.entries.len().saturating_sub(1) as isize;
        self.selected = (self.selected as isize + delta).clamp(0, last) as usize;
    }

    /// Keeps the selected entry within `rows` rows.
    pub fn scroll(&mut self, rows: usize) {
        self.height = rows.max(1);
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + self.height {
            self.top = self.selected + 1 - self.height;
        }
        self.top = self.top.min(self.entries.len().saturating_sub(self.height));
    }

    /// Handles a key that moves within the listing or changes folder. Returns
    /// the file to open when one was chosen, and whether the key was used.
    fn key(&mut self, c: char) -> (Option<PathBuf>, bool) {
        let g = std::mem::take(&mut self.g_pending);
        let half = (self.height / 2).max(1) as isize;
        match c {
            'j' | keys::DOWN => self.move_by(1),
            'k' | keys::UP => self.move_by(-1),
            'g' if g => self.selected = 0,
            'g' => self.g_pending = true,
            'G' => self.selected = self.entries.len() - 1,
            c if c == keys::ctrl('d') => self.move_by(half),
            c if c == keys::ctrl('u') => self.move_by(-half),
            c if c == keys::ctrl('f') || c == keys::PAGE_DOWN => self.move_by(self.height as isize),
            c if c == keys::ctrl('b') || c == keys::PAGE_UP => self.move_by(-(self.height as isize)),
            '-' | 'J' => self.up(),
            'R' => self.reload(),
            '\r' | '\n' => match self.entries.get(self.selected).cloned() {
                Some(e) if e.name == ".." => self.up(),
                Some(e) if e.dir => self.enter(&e.name),
                Some(e) => return (Some(self.dir.join(e.name)), true),
                None => {}
            },
            _ => return (None, false),
        }
        (None, true)
    }
}

/// Where keys go while a listing is up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Editor,
    Tree,
    /// The control panel's search.
    Search,
    /// The control panel's plugins page.
    Plugins,
    /// The control panel's theme page.
    Theme,
    /// The control panel's sessions page.
    Sessions,
    /// The control panel's Git page.
    Git,
    /// A plugin's page in the control panel.
    Page,
    /// The terminal and the agent (see [`crate::shell`]).
    Terminal,
    Agent,
}

impl Editor {
    /// The listing that takes keys now, if any: `:Explore` in the main area,
    /// else the page of the control panel that has focus.
    pub(crate) fn listing_active(&self) -> bool {
        self.explore.is_some()
            || (self.focus == Focus::Editor && self.diff_viewer())
            || (self.focus == Focus::Tree && self.tree_shown())
            || (self.focus == Focus::Plugins && self.plugins_shown())
            || (self.focus == Focus::Theme && self.theme_shown())
            || (self.focus == Focus::Sessions && self.sessions_shown())
            || (self.focus == Focus::Git && self.git_shown())
            || (self.focus == Focus::Page && self.page_shown().is_some())
    }

    /// The tree is on screen: 'filetree' is set and it has been read.
    pub fn tree_shown(&self) -> bool {
        self.opts.filetree && self.tree.is_some()
    }

    /// Reads the tree the first time 'filetree' is set; the main loop calls
    /// this after each batch of keys. Hiding it keeps its folder and cursor.
    pub fn sync_filetree(&mut self) {
        if self.opts.filetree && self.tree.is_none() {
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            self.tree = Some(Explorer::open(&cwd));
        } else if !self.opts.filetree && self.focus == Focus::Tree {
            self.focus = Focus::Editor;
        }
        if self.opts.filetree {
            // The panel shows one view at a time.
            self.show_search(false);
            self.show_plugins(false);
            self.show_theme(false);
            self.hide_page();
            self.show_sessions(false);
            self.show_git(false);
        }
    }

    pub(crate) fn hide_tree(&mut self) {
        self.set_tree_shown(false);
    }

    fn set_tree_shown(&mut self, show: bool) {
        if show && !self.opts.filetree {
            // Shown again: the folder may have changed while it was hidden.
            if let Some(t) = self.tree.as_mut() {
                t.refresh();
            }
        }
        self.opts.filetree = show;
        self.config_opts.filetree = show;
        self.sync_filetree();
    }

    /// Shows the tree, reading it the first time, and moves the cursor into it.
    pub fn focus_tree(&mut self) {
        self.set_tree_shown(true);
        self.focus = Focus::Tree;
    }

    pub(crate) fn filetree_action(&mut self, name: &str) {
        match name {
            "filetree.toggle" => {
                let show = !self.tree_shown();
                self.set_tree_shown(show);
                self.focus = if show { Focus::Tree } else { Focus::Editor };
            }
            "filetree.focus" => {
                if self.explore.is_none() {
                    self.focus_tree();
                }
            }
            _ => {}
        }
    }

    /// `:Explore [dir]`: lists `dir`, or the current file's folder, in the main area.
    pub fn explore(&mut self, arg: &str) {
        let dir = if arg.is_empty() {
            self.doc
                .path
                .as_deref()
                .and_then(|p| p.canonicalize().ok())
                .and_then(|p| p.parent().map(Path::to_path_buf))
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from("."))
        } else {
            PathBuf::from(crate::languages::expand_home(arg))
        };
        if !dir.is_dir() {
            return self.error(format!("not a folder: {}", dir.display()));
        }
        let mut ex = Explorer::open(&dir);
        // Start on the file being edited.
        if let Some(name) = self.doc.path.as_deref().and_then(Path::file_name) {
            let name = name.to_string_lossy();
            if let Some(i) = ex.entries.iter().position(|e| e.name == name) {
                ex.selected = i;
            }
        }
        self.explore = Some(ex);
        self.focus = Focus::Editor;
    }

    /// A key while a listing is active. Keys it doesn't use: `:` starts a
    /// command as usual; `q`, Esc and `Ctrl-o` close `:Explore`, and `q` and Esc
    /// hide the tree.
    pub(crate) fn listing_key(&mut self, c: char) {
        let in_main = self.explore.is_some();
        if c == '?' && !self.theme_typing() {
            return self.show_keys_help();
        }
        if self.focus == Focus::Editor && self.diff_viewer() {
            return self.diff_key(c);
        }
        if !in_main && self.focus == Focus::Plugins {
            return self.plugins_key(c);
        }
        if !in_main && self.focus == Focus::Theme {
            return self.theme_key(c);
        }
        if !in_main && self.focus == Focus::Sessions {
            return self.sessions_key(c);
        }
        if !in_main && self.focus == Focus::Git {
            return self.git_key(c);
        }
        if !in_main && self.focus == Focus::Page {
            return self.page_key(c);
        }
        let ex = if in_main {
            self.explore.as_mut()
        } else {
            self.tree.as_mut()
        };
        let Some(ex) = ex else { return };
        let (file, used) = ex.key(c);
        if let Some(path) = file {
            return self.open_from_listing(&path);
        }
        if used {
            return;
        }
        if self.file_key(c) {
            return;
        }
        match c {
            ':' => self.command_key(c),
            'q' | keys::ESC => {
                if in_main {
                    self.explore = None;
                } else {
                    self.set_tree_shown(false);
                    self.focus = Focus::Editor;
                }
            }
            c if c == keys::ctrl('o') && in_main => self.explore = None,
            _ => {}
        }
    }

    pub(crate) fn open_from_listing(&mut self, path: &Path) {
        let shown = std::env::current_dir()
            .ok()
            .and_then(|cwd| path.strip_prefix(&cwd).ok().map(Path::to_path_buf))
            .unwrap_or_else(|| path.to_path_buf());
        let shown = shown.to_string_lossy().into_owned();
        let same = self
            .doc
            .path
            .as_deref()
            .is_some_and(|p| crate::buffers::same_file(p, path));
        if same || self.switch_file(&shown, false) {
            if self.diff_here().is_some() {
                self.close_diff();
            }
            self.explore = None;
            self.focus = Focus::Editor;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> (tempdir::Dir, Explorer) {
        let d = tempdir::Dir::new();
        std::fs::create_dir(d.0.join("src")).unwrap();
        std::fs::create_dir(d.0.join("Docs")).unwrap();
        std::fs::create_dir(d.0.join(".git")).unwrap();
        for f in ["b.txt", "A.md", "src/main.rs", ".hidden"] {
            std::fs::write(d.0.join(f), "").unwrap();
        }
        let ex = Explorer::open(&d.0);
        (d, ex)
    }

    mod tempdir {
        pub struct Dir(pub std::path::PathBuf);
        impl Dir {
            pub fn new() -> Self {
                use std::sync::atomic::{AtomicUsize, Ordering};
                static N: AtomicUsize = AtomicUsize::new(0);
                let p = std::env::temp_dir().join(format!(
                    "mmte-explorer-{}-{}",
                    std::process::id(),
                    N.fetch_add(1, Ordering::SeqCst)
                ));
                std::fs::create_dir_all(&p).unwrap();
                Dir(p)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn names(ex: &Explorer) -> Vec<&str> {
        ex.entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn refresh_follows_links_even_when_the_listing_itself_is_unchanged() {
        let (d, mut ex) = tree();
        let target = tempdir::Dir::new();
        let path = target.0.join("destination");
        std::os::unix::fs::symlink(&path, d.0.join("link")).unwrap();
        ex.reload();
        let is_dir = |ex: &Explorer| ex.entries.iter().find(|e| e.name == "link").unwrap().dir;
        assert!(!is_dir(&ex));
        std::fs::create_dir(path).unwrap();
        ex.refresh();
        assert!(is_dir(&ex));
    }

    #[test]
    fn folders_first_then_files() {
        let (_d, ex) = tree();
        assert_eq!(names(&ex), ["..", "Docs", "src", ".hidden", "A.md", "b.txt"]);
        assert_eq!(ex.selected, 1, "starts below ..");
    }

    #[test]
    fn enter_and_go_up() {
        let (d, mut ex) = tree();
        ex.key('j');
        assert_eq!(ex.key('\r'), (None, true));
        assert!(ex.dir.ends_with("src"));
        assert_eq!(names(&ex), ["..", "main.rs"]);
        assert_eq!(ex.key('\r').0.unwrap(), ex.dir.join("main.rs"));
        ex.key('J');
        assert_eq!(ex.dir, d.0.canonicalize().unwrap());
        assert_eq!(ex.entries[ex.selected].name, "src", "back on the folder it left");
        ex.key('g');
        ex.key('g');
        assert_eq!(ex.selected, 0);
        ex.key('\r');
        assert_eq!(ex.dir, d.0.canonicalize().unwrap().parent().unwrap());
    }
}
