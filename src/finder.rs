//! Built-in finders on the picker: `find.files`, `find.buffers` and `find.grep`.
//!
//! Files are listed with `rg --files` (which skips what `.gitignore` does),
//! falling back to a plain walk. Never `git`: run inside a folder, git obeys
//! that folder's `.git/config`, which can name commands to run. Grep runs `rg` on each
//! query of a Live picker, or `grep -r` when rg isn't installed, on a thread it
//! shares the code of with the panel's search (see [`crate::search`]). Both search
//! for the text as typed, as half-typed regexes would mostly fail, and ignore
//! case unless the query has a capital. Both stop at a size and a time limit,
//! so a search from a home folder can't hang the editor.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use bvm_api::{Filter, Preview};

use crate::editor::Editor;
use crate::ide::{Menu, MenuAction};
use crate::search::{For, Found};

const MAX_FILES: usize = 100_000;
const FILES_TIME: Duration = Duration::from_secs(2);

/// Folders the plain walk skips.
const SKIP: &[&str] = &[".git", "target", "node_modules", "zig-cache", ".zig-cache"];

/// Reads the lines of `out` until `max` of them or `limit` has passed, even
/// when none arrive. The second value says that one of those cut it short.
pub(crate) fn lines_within(out: ChildStdout, max: usize, limit: Duration) -> (Vec<String>, bool) {
    let until = Instant::now() + limit;
    let (tx, rx) = mpsc::channel();
    // Reading can't be given a time limit, so a thread does it. It ends with
    // the output, or at the first line nobody waits for any more.
    std::thread::spawn(move || {
        for line in BufReader::new(out).split(b'\n') {
            let Ok(line) = line else { return };
            if tx.send(String::from_utf8_lossy(&line).into_owned()).is_err() {
                return;
            }
        }
    });
    let mut lines = Vec::new();
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if lines.len() >= max || left.is_zero() {
            return (lines, true);
        }
        match rx.recv_timeout(left) {
            Ok(line) => lines.push(line),
            Err(RecvTimeoutError::Timeout) => return (lines, true),
            Err(RecvTimeoutError::Disconnected) => return (lines, false),
        }
    }
}

/// Runs `cmd`, keeping its output lines until `max` of them or `limit` has
/// passed. `None` when it can't start or fails without output.
fn lines_of(mut cmd: Command, max: usize, limit: Duration) -> Option<Vec<String>> {
    // No stdin: rg without a path argument searches stdin when it isn't a terminal.
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let (lines, cut) = lines_within(child.stdout.take()?, max, limit);
    if cut {
        let _ = child.kill();
    }
    let ok = child.wait().is_ok_and(|s| s.success());
    (ok || !lines.is_empty()).then_some(lines)
}

/// Files under `root`, relative to it, sorted.
pub fn list_files(root: &Path) -> Vec<String> {
    let mut rg = Command::new("rg");
    rg.args(["--files", "--hidden", "--glob", "!.git"]).current_dir(root);
    let mut files = lines_of(rg, MAX_FILES, FILES_TIME).unwrap_or_else(|| walk(root));
    files.sort();
    files
}

fn walk(root: &Path) -> Vec<String> {
    let start = Instant::now();
    let mut out = Vec::new();
    let mut dirs = vec![PathBuf::new()];
    while let Some(rel) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(root.join(&rel)) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || SKIP.contains(&name.as_str()) {
                continue;
            }
            let path = rel.join(&name);
            match e.file_type() {
                Ok(t) if t.is_dir() => dirs.push(path),
                Ok(_) => out.push(path.to_string_lossy().into_owned()),
                Err(_) => {}
            }
            if out.len() >= MAX_FILES || start.elapsed() > FILES_TIME {
                return out;
            }
        }
    }
    out
}

fn cwd() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// What `find.grep` searches with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrepTool {
    Rg,
    /// `grep -r`, when rg isn't installed. It doesn't read `.gitignore`, so
    /// it skips the folders the plain walk does.
    Grep,
}

impl GrepTool {
    /// rg when it is on PATH, else grep; `None` when neither is. Doesn't run
    /// them, as a key waits for this.
    pub fn find() -> Option<GrepTool> {
        let there = |name: &str| crate::languages::find_program(name, &[]).is_some();
        if there("rg") {
            Some(GrepTool::Rg)
        } else if there("grep") {
            Some(GrepTool::Grep)
        } else {
            None
        }
    }

    /// The search for `query` under the current folder. Both print
    /// `path\0line:text`, one line per matching line.
    pub(crate) fn command(self, query: &str) -> Command {
        let smart_case = !query.chars().any(char::is_uppercase);
        let mut c;
        match self {
            GrepTool::Rg => {
                c = Command::new("rg");
                c.args([
                    "--line-number",
                    "--no-heading",
                    "--with-filename",
                    "--null",
                    "--color=never",
                    "--fixed-strings",
                    "--max-columns=300",
                ]);
                if smart_case {
                    c.arg("--ignore-case");
                }
            }
            GrepTool::Grep => {
                c = Command::new("grep");
                // Recursive, line numbers, file names, skip binary files.
                c.args(["-rnHI", "--null", "--fixed-strings"]);
                if smart_case {
                    c.arg("--ignore-case");
                }
                for d in SKIP {
                    c.arg(format!("--exclude-dir={d}"));
                }
            }
        }
        c.arg("--").arg(query).arg(".");
        c
    }
}

/// One line of grep output: the file, then `line:text`. The path loses a
/// leading `./`; the text keeps its indent, for [`match_col`].
pub(crate) fn parse_hit(line: &str) -> Option<(String, usize, String)> {
    let (path, rest) = line.split_once('\0')?;
    let (l, text) = rest.split_once(':')?;
    let path = path.strip_prefix("./").unwrap_or(path);
    Some((path.to_string(), l.parse().ok()?, text.to_string()))
}

/// Where `query` first appears in `text`, in chars as the cursor counts them;
/// 0 when it doesn't (rg cuts lines over 300 columns). Ignores case unless
/// the query has a capital, as the search did.
pub(crate) fn match_col(text: &str, query: &str) -> usize {
    let fold = !query.chars().any(char::is_uppercase);
    let same = |a: char, b: char| a == b || (fold && a.to_lowercase().eq(b.to_lowercase()));
    let text: Vec<char> = text.chars().collect();
    let query: Vec<char> = query.chars().collect();
    if query.is_empty() || query.len() > text.len() {
        return 0;
    }
    (0..=text.len() - query.len())
        .find(|&i| query.iter().zip(&text[i..]).all(|(q, t)| same(*t, *q)))
        .unwrap_or(0)
}

impl Editor {
    /// Runs `find.files`, `find.buffers` or `find.grep`.
    pub(crate) fn find_action(&mut self, name: &str) {
        match name {
            "find.files" => self.find_files(&cwd()),
            "find.buffers" => self.buffer_picker_with(Filter::Fuzzy),
            "find.grep" => self.find_grep(&cwd()),
            _ => self.error(format!("no action called {name}")),
        }
    }

    /// A fuzzy picker of the files under `root`.
    pub fn find_files(&mut self, root: &Path) {
        let files = list_files(root);
        if files.is_empty() {
            return self.info("no files here");
        }
        let paths: Vec<PathBuf> = files.iter().map(|f| root.join(f)).collect();
        let previews = paths
            .iter()
            .map(|p| {
                Some(Preview::File {
                    path: p.clone(),
                    line: 0,
                })
            })
            .collect();
        let items = files.into_iter().map(|f| (f, String::new())).collect();
        let mut menu = Menu::new("File Finder", Vec::new(), MenuAction::Files { paths });
        menu.filter = Filter::Fuzzy;
        menu.multi = true;
        menu.preview = true;
        menu.set_items(items, previews, false);
        self.open_menu(menu);
    }

    /// A Live picker that greps under `root` for each query, with rg, or
    /// grep when rg isn't installed.
    pub fn find_grep(&mut self, root: &Path) {
        match GrepTool::find() {
            Some(tool) => self.find_grep_with(root, tool),
            None => self.error("find.grep needs ripgrep (rg) or grep on PATH"),
        }
    }

    /// [`Editor::find_grep`] with a given tool.
    pub fn find_grep_with(&mut self, root: &Path, tool: GrepTool) {
        let action = MenuAction::Grep {
            root: root.to_path_buf(),
            tool,
            hits: Vec::new(),
        };
        let mut menu = Menu::new("Live Grep", Vec::new(), action);
        menu.filter = Filter::Live;
        menu.preview = true;
        self.open_menu(menu);
    }

    /// A grep picker's query changed: search again. The hits come to
    /// [`Editor::grep_found`]; until then the old ones stay.
    pub(crate) fn grep_query(&mut self) {
        let Some(menu) = &self.ide.menu else { return };
        let MenuAction::Grep { root, tool, .. } = &menu.action else {
            return;
        };
        let (query, root, tool) = (menu.query.clone(), root.clone(), *tool);
        let notify = self.finds.notify();
        if let Some(found) = self.ide.grep.start(For::Picker, tool, &root, &query, notify) {
            self.grep_found(found);
        }
    }

    /// Shows what a grep picker's search found, unless a newer one is running.
    pub(crate) fn grep_found(&mut self, found: Found) {
        if !self.ide.grep.finish(&found) {
            return;
        }
        let Some(menu) = self.ide.menu.as_mut() else { return };
        let MenuAction::Grep { root, hits, .. } = &mut menu.action else {
            return;
        };
        hits.clear();
        let mut items = Vec::new();
        let mut previews = Vec::new();
        for file in found.files {
            let abs = root.join(&file.path);
            for hit in file.hits {
                hits.push((abs.clone(), hit.line, hit.col));
                let label = format!("{}:{}", file.path.display(), hit.line + 1);
                items.push((label, hit.text.trim().to_string()));
                previews.push(Some(Preview::File {
                    path: abs.clone(),
                    line: hit.line,
                }));
            }
        }
        menu.set_items(items, previews, false);
    }

    /// Opens the chosen files; the first one ends up shown.
    pub(crate) fn open_files(&mut self, paths: Vec<PathBuf>) {
        for p in paths.iter().rev() {
            if !self.switch_file(&p.to_string_lossy(), false) {
                return;
            }
        }
        if paths.len() > 1 {
            self.info(format!("opened {} files (:ls lists them)", paths.len()));
        }
    }

    /// Opens `path` at a 0-based line and char column, remembering where the
    /// cursor was for `Ctrl-o`.
    pub(crate) fn open_at(&mut self, path: &Path, line: usize, col: usize) {
        self.push_jump();
        if !self.switch_file(&path.to_string_lossy(), false) {
            return;
        }
        let line = line.min(self.last_line());
        let col = col.min(self.doc.line_len(line));
        self.set_cursor(self.doc.line_start(line) + col);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_grep_lines() {
        assert_eq!(
            parse_hit("./src/a:b.rs\u{0}12:  let x = 1;"),
            Some(("src/a:b.rs".into(), 12, "  let x = 1;".into()))
        );
        assert_eq!(parse_hit("no nul here"), None);
    }

    #[test]
    fn match_col_counts_chars_and_folds_case() {
        assert_eq!(match_col("  let x = 1;", "x ="), 6);
        // Chars, not bytes: é is two bytes.
        assert_eq!(match_col("é run()", "run"), 2);
        assert_eq!(match_col("Run run", "run"), 0);
        assert_eq!(match_col("Run run", "Run"), 0);
        assert_eq!(match_col("run Run", "Run"), 4);
        assert_eq!(match_col("short", "longer query"), 0);
    }

    #[test]
    fn walk_skips_hidden_and_build_folders() {
        let dir = std::env::temp_dir().join(format!("bvm-walk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for f in ["a.txt", "sub/b.txt", ".hidden/c.txt", "target/d.txt"] {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "x").unwrap();
        }
        let mut files = walk(&dir);
        files.sort();
        assert_eq!(files, ["a.txt", "sub/b.txt"]);
    }
}
