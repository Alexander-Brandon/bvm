//! Built-in finders on the picker: `find.files`, `find.buffers` and `find.grep`.
//!
//! Both ask git, run as [`crate::git`] runs it, so that a folder's own settings can't
//! name programs to start. What `.gitignore` leaves out is left out here too. Without a
//! repository `find.files` walks the folder, and grep skips the folders that walk does.
//!
//! Grep runs on each query of a Live picker, on a thread it shares the code of with
//! the panel's search (see [`crate::search`]). Both search for the text as typed, as
//! half-typed regexes would mostly fail, and ignore case unless the query has a
//! capital. Both stop at a size and a time limit, so a search from a home folder
//! can't hang the editor.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::api::{Filter, Preview};

use crate::editor::Editor;
use crate::git;
use crate::ide::{Menu, MenuAction};
use crate::search::{For, Found};

const MAX_FILES: usize = 100_000;
const FILES_TIME: Duration = Duration::from_secs(2);

/// Bytes kept of each line git prints: a file can be one line of many megabytes.
const LINE_BYTES: usize = 8 << 10;

/// Folders the plain walk skips, and grep outside a repository.
const SKIP: &[&str] = &[".git", "target", "node_modules", "zig-cache", ".zig-cache"];

/// One piece of `from`, up to `end` or the end of it all. Of a longer one than `most`
/// only the start is kept; the rest is read past.
fn next_piece(from: &mut impl BufRead, end: u8, most: usize) -> Option<String> {
    let mut piece = Vec::new();
    let mut any = false;
    let mut whole = true;
    loop {
        let buf = from.fill_buf().ok()?;
        if buf.is_empty() {
            if !any {
                return None;
            }
            break;
        }
        any = true;
        let stop = buf.iter().position(|b| *b == end);
        let part = &buf[..stop.unwrap_or(buf.len())];
        let keep = part.len().min(most - piece.len());
        piece.extend_from_slice(&part[..keep]);
        whole &= keep == part.len();
        let used = part.len() + usize::from(stop.is_some());
        from.consume(used);
        if stop.is_some() {
            break;
        }
    }
    if !whole {
        // Not half a char at the end.
        if let Err(e) = std::str::from_utf8(&piece) {
            if e.error_len().is_none() {
                piece.truncate(e.valid_up_to());
            }
        }
    }
    Some(String::from_utf8_lossy(&piece).into_owned())
}

/// Reads what `out` has between `end` bytes, until `max` pieces or `until`, even when
/// none arrive. The second value says that one of those cut it short.
pub(crate) fn pieces_until(
    out: impl Read + Send + 'static,
    end: u8,
    max: usize,
    until: Instant,
) -> (Vec<String>, bool) {
    let (tx, rx) = mpsc::channel();
    // Reading can't be given a time limit, so a thread does it. It ends with
    // the output, or at the first piece nobody waits for any more.
    std::thread::spawn(move || {
        let mut out = BufReader::with_capacity(64 << 10, out);
        while let Some(piece) = next_piece(&mut out, end, LINE_BYTES) {
            if tx.send(piece).is_err() {
                return;
            }
        }
    });
    let mut pieces = Vec::new();
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if pieces.len() >= max || left.is_zero() {
            return (pieces, true);
        }
        match rx.recv_timeout(left) {
            Ok(piece) => pieces.push(piece),
            Err(RecvTimeoutError::Timeout) => return (pieces, true),
            Err(RecvTimeoutError::Disconnected) => return (pieces, false),
        }
    }
}

/// The names a git command in `root` prints with `-z`. `None` when it can't start,
/// fails, or prints nothing in time.
fn names(root: &Path, args: &[&str], until: Instant) -> Option<Vec<String>> {
    let mut child = git::command(root, args).stderr(Stdio::null()).spawn().ok()?;
    let (names, cut) = pieces_until(child.stdout.take()?, 0, MAX_FILES, until);
    if cut {
        let _ = child.kill();
    }
    let ok = child.wait().is_ok_and(|s| s.success());
    (ok || cut && !names.is_empty()).then_some(names)
}

/// The files git knows under `root` and the new ones it doesn't ignore.
fn git_files(root: &Path) -> Option<Vec<String>> {
    let until = Instant::now() + FILES_TIME;
    let listed = names(root, &["ls-files", "-cos", "--exclude-standard", "-z"], until)?;
    if listed.is_empty() && names(root, IS_IGNORED, until).is_some() {
        // The folder itself is ignored, so git leaves out all that is in it.
        return None;
    }
    let gone = names(root, &["ls-files", "-dz"], until).unwrap_or_default();
    let gone: HashSet<String> = gone.into_iter().collect();
    // Those git knows have `mode id stage` and a tab in front.
    let mode = |b: &[u8]| b.len() > 7 && b[..6].iter().all(u8::is_ascii_digit) && b[6] == b' ';
    let name = |entry: String| match entry.split_once('\t') {
        Some((info, name)) if mode(info.as_bytes()) => {
            // 160000 is a submodule: another repository, as a new one that ends in `/`.
            (!info.starts_with("160000")).then(|| name.to_string())
        }
        _ => (!entry.ends_with('/')).then_some(entry),
    };
    Some(
        listed
            .into_iter()
            .filter_map(name)
            .filter(|f| !gone.contains(f))
            .collect(),
    )
}

/// Files under `root`, relative to it, sorted.
pub fn list_files(root: &Path) -> Vec<String> {
    let mut files = git_files(root).unwrap_or_else(|| walk(root));
    files.sort();
    // One in a merge conflict is there up to three times.
    files.dedup();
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

/// Succeeds when the folder it runs in is one that `.gitignore` leaves out.
pub(crate) const IS_IGNORED: &[&str] = &["check-ignore", "-q", "."];

/// Which files to search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Within {
    /// Those of the repository, and the new ones it doesn't ignore.
    Repository,
    /// The ignored ones as well, from inside an ignored folder.
    Ignored,
    /// All but the [`SKIP`] folders, where there is no repository.
    Folder,
}

/// Whether git is on PATH. Doesn't run it, as a key waits for this.
pub(crate) fn have_git() -> bool {
    crate::languages::find_program("git", &[]).is_some()
}

pub(crate) const NEEDS_GIT: &str = "searching the project needs git";

/// The search for `query` in `root`. Prints `path\0line\0text` for each line that has it.
pub(crate) fn grep_command(root: &Path, query: &str, within: Within) -> Command {
    // The options after `-z` are for what the user's git settings may have changed.
    let mut args = vec!["-c", "grep.fallbackToNoIndex=false", "grep", "-nIF", "-z"];
    args.extend(["--no-color", "--no-column", "--no-full-name", "--no-recurse-submodules"]);
    args.extend(match within {
        Within::Repository => &["--untracked"][..],
        Within::Ignored => &["--untracked", "--no-exclude-standard"],
        Within::Folder => &["--no-index", "--exclude-standard"],
    });
    if !query.chars().any(char::is_uppercase) {
        args.push("-i");
    }
    args.extend(["-e", query]);
    let mut c = git::command(root, &args);
    if within == Within::Folder {
        c.args(["--", "."]);
        c.args(SKIP.iter().map(|name| format!(":(exclude,glob)**/{name}/**")));
    }
    if !query.is_ascii() {
        // Only the user's own language settings know that `É` is a capital `é`.
        match std::env::var_os("LC_ALL") {
            Some(v) => c.env("LC_ALL", v),
            None => c.env_remove("LC_ALL"),
        };
    }
    c.stderr(Stdio::null());
    c
}

/// One line of what [`grep_command`] prints: the file, the 1-based line and its text,
/// with its indent, for [`match_col`].
pub(crate) fn parse_hit(line: &str) -> Option<(String, usize, String)> {
    let (path, rest) = line.split_once('\0')?;
    let (l, text) = rest.split_once('\0')?;
    Some((path.to_string(), l.parse().ok()?, text.to_string()))
}

/// Where `query` first appears in `text`, in chars as the cursor counts them;
/// 0 when it doesn't (only the start of a very long line is kept). Ignores case unless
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

/// A place in a file, 0-based.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) path: PathBuf,
    pub(crate) line: usize,
    pub(crate) col: usize,
    /// What the line it was in says.
    about: String,
}

/// Splits `src/a.rs:12` or `src/a.rs:12:5` into the file and the place in it, 0-based.
/// `None` when `text` has no line, or is itself the name of a file.
pub(crate) fn split_place(text: &str) -> Option<(PathBuf, usize, usize)> {
    let number = |s: &str| s.parse::<usize>().ok().map(|n| n.saturating_sub(1));
    let (rest, last) = text.trim_end_matches(':').rsplit_once(':')?;
    let last = number(last)?;
    let (path, line, col) = match rest.rsplit_once(':').map(|(p, l)| (p, number(l))) {
        Some((path, Some(line))) => (path, line, last),
        _ => (rest, last, 0),
    };
    let there = |p: &str| Path::new(p).is_file();
    (!there(text) && there(path)).then(|| (path.into(), line, col))
}

/// The places in files that `text`, a program's output, names: `path:line`, with or
/// without a column, or `"path", line 3`. Each once, the last first, and only in files
/// that exist, seen from `root`.
fn places_in(text: &str, root: &Path) -> Vec<Place> {
    let re = regex::Regex::new(r#""([^"]+)", line (\d+)|([^\s:()\[\]{}<>'"`|,;=]+):(\d+)(?::(\d+))?"#);
    let Ok(re) = re else { return Vec::new() };
    let mut found: Vec<Place> = Vec::new();
    let mut before = "";
    let mut looked: HashSet<PathBuf> = HashSet::new();
    let mut missing: HashSet<PathBuf> = HashSet::new();
    for line in text.lines() {
        for c in re.captures_iter(line) {
            let get = |a: usize, b: usize| c.get(a).or(c.get(b)).map_or("", |m| m.as_str());
            let path = root.join(crate::languages::expand_home(get(1, 3)));
            if looked.insert(path.clone()) && !path.is_file() {
                missing.insert(path.clone());
            }
            let number = |s: &str| s.parse::<usize>().unwrap_or(1).saturating_sub(1);
            if missing.contains(&path) {
                continue;
            }
            let (l, col) = (number(get(2, 4)), number(get(5, 5)));
            // An arrow alone points from the message above it.
            let about = if line.trim_start().starts_with("-->") {
                before
            } else {
                line
            };
            found.retain(|p| (&p.path, p.line, p.col) != (&path, l, col));
            found.push(Place {
                path,
                line: l,
                col,
                about: about.trim().to_string(),
            });
        }
        before = line;
    }
    found.reverse();
    found
}

/// Where `query` is in `text`, in chars, none overlapping. Ignores case as [`match_col`]
/// and the search do.
pub(crate) fn matches(text: &[char], query: &str) -> Vec<usize> {
    let fold = !query.chars().any(char::is_uppercase);
    let same = |a: char, b: char| a == b || (fold && a.to_lowercase().eq(b.to_lowercase()));
    let query: Vec<char> = query.chars().collect();
    let mut found = Vec::new();
    let mut at = 0;
    while !query.is_empty() && at + query.len() <= text.len() {
        if query.iter().zip(&text[at..]).all(|(q, t)| same(*t, *q)) {
            found.push(at);
            at += query.len();
        } else {
            at += 1;
        }
    }
    found
}

/// Only one listing can run at once. Reopening keeps just the latest request.
#[derive(Default)]
pub(crate) struct FileFinder {
    pub(crate) notify: Option<std::sync::Arc<dyn Fn(Box<Menu>) + Send + Sync>>,
    running: bool,
    pub(crate) queued: Option<PathBuf>,
}

fn file_menu(root: &Path) -> Menu {
    let files = list_files(root);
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
    let mut menu = Menu::new("File Finder", items, MenuAction::Files { paths });
    menu.filter = Filter::Fuzzy;
    menu.multi = true;
    menu.preview = true;
    menu.previews = previews;
    menu
}

impl Editor {
    /// Runs `find.files`, `find.buffers` or `find.grep`.
    pub(crate) fn find_action(&mut self, name: &str) {
        match name {
            "find.files" => self.find_files(&cwd()),
            "find.buffers" => self.buffer_picker_with(Filter::Fuzzy),
            "find.grep" => self.find_grep(&cwd()),
            "find.places" => self.find_places(&cwd()),
            _ => self.error(format!("no action called {name}")),
        }
    }

    /// Show the query immediately, even if git takes its entire time budget.
    pub fn find_files(&mut self, root: &Path) {
        let mut menu = Menu::new(
            "File Finder (loading)",
            Vec::new(),
            MenuAction::Files { paths: Vec::new() },
        );
        menu.filter = Filter::Fuzzy;
        menu.multi = true;
        menu.preview = true;
        self.open_menu(menu);
        if self.ide.files.running {
            self.ide.files.queued = Some(root.to_owned());
        } else {
            self.start_listing(root.to_owned());
        }
    }

    fn start_listing(&mut self, root: PathBuf) {
        if let Some(notify) = self.ide.files.notify.clone() {
            self.ide.files.running = true;
            std::thread::spawn(move || notify(Box::new(file_menu(&root))));
        } else {
            self.files_found(file_menu(&root));
        }
    }

    pub(crate) fn files_found(&mut self, mut ready: Menu) {
        self.ide.files.running = false;
        if let Some(root) = self.ide.files.queued.take() {
            return self.start_listing(root);
        }
        let Some(menu) = self
            .ide
            .menu
            .as_mut()
            .filter(|m| matches!(m.action, MenuAction::Files { .. }))
        else {
            return;
        };
        if ready.items.is_empty() {
            self.close_menu();
            return self.info("no files here");
        }
        if !menu.query.is_empty() {
            ready.query = std::mem::take(&mut menu.query);
            ready.refilter();
        }
        *menu = ready;
    }

    /// A picker of the places in files that the terminal's output names, or the agent
    /// pane's from there: the last one printed comes first.
    pub fn find_places(&mut self, root: &Path) {
        let pane = self.focused_pane().unwrap_or(crate::shell::Pane::Terminal);
        let found = places_in(&self.pane(pane).text(), root);
        if found.is_empty() {
            return self.info(format!("no file:line in the {}", pane.title().to_lowercase()));
        }
        let (mut hits, mut items, mut previews) = (Vec::new(), Vec::new(), Vec::new());
        for p in found {
            let shown = p.path.strip_prefix(root).unwrap_or(&p.path).display();
            items.push((format!("{shown}:{}", p.line + 1), p.about));
            previews.push(Some(Preview::File {
                path: p.path.clone(),
                line: p.line,
            }));
            hits.push((p.path, p.line, p.col));
        }
        let action = MenuAction::Grep {
            root: root.to_path_buf(),
            hits,
        };
        let mut menu = Menu::new("Places in the output", Vec::new(), action);
        menu.filter = Filter::Fuzzy;
        menu.preview = true;
        menu.set_items(items, previews, false);
        self.open_menu(menu);
    }

    /// A Live picker that greps under `root` for each query.
    pub fn find_grep(&mut self, root: &Path) {
        if !have_git() {
            return self.error(NEEDS_GIT);
        }
        let action = MenuAction::Grep {
            root: root.to_path_buf(),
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
        let MenuAction::Grep { root, .. } = &menu.action else {
            return;
        };
        let (query, root) = (menu.query.clone(), root.clone());
        let notify = self.finds.notify();
        if let Some(found) = self.ide.grep.start(For::Picker, &root, &query, notify) {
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
        self.go_to(line, col);
    }

    /// Moves to a 0-based line and char column of this file.
    pub(crate) fn go_to(&mut self, line: usize, col: usize) {
        let line = line.min(self.last_line());
        let col = col.min(self.doc.line_len(line));
        self.set_cursor(self.doc.line_start(line) + col);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_respects_typing_reopening_and_closing() {
        let dir = std::env::temp_dir().join(format!("mmte-listing-{}", std::process::id()));
        let second = dir.join("second");
        std::fs::create_dir_all(&second).unwrap();
        for name in ["one", "second/two", "second/other"] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        let mut ed = Editor::new(crate::document::Document::empty());
        let (tx, rx) = mpsc::channel();
        ed.ide.files.notify = Some(std::sync::Arc::new(move |menu| tx.send(menu).unwrap()));
        let receive = || *rx.recv_timeout(Duration::from_secs(6)).unwrap();
        ed.find_files(&dir);
        ed.type_keys("one<Esc>");
        ed.find_files(&second);
        ed.type_keys("tw");
        ed.files_found(receive());
        assert!(ed.ide.menu.as_ref().unwrap().items.is_empty());
        ed.files_found(receive());
        let m = ed.ide.menu.as_ref().unwrap();
        assert_eq!(m.shown.len(), 1);
        assert_eq!(m.items[m.current().unwrap()].0, "two");
        ed.find_files(&dir);
        ed.type_keys("<Esc>");
        ed.files_found(receive());
        assert!(ed.ide.menu.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parses_grep_lines() {
        assert_eq!(
            parse_hit("src/a:b.rs\u{0}12\u{0}  let x = 1;"),
            Some(("src/a:b.rs".into(), 12, "  let x = 1;".into()))
        );
        assert_eq!(parse_hit("no nul here"), None);
    }

    #[test]
    fn long_pieces_keep_only_their_start() {
        // 50 MB in one line, between two short ones.
        let long = std::io::repeat(b'x').take(50 << 20);
        let text = std::io::Cursor::new("a\n")
            .chain(long)
            .chain(std::io::Cursor::new("\nb"));
        let mut from = BufReader::new(text);
        let mut next = || next_piece(&mut from, b'\n', 1000);
        assert_eq!(next().as_deref(), Some("a"));
        let long = next().unwrap();
        assert!(long.len() == 1000 && long.capacity() <= 4096, "{}", long.capacity());
        assert_eq!(next().as_deref(), Some("b"));
        assert_eq!(next(), None);
        // Cut before the é, not in it; empty pieces count.
        let mut from = "abé\n\n".as_bytes();
        assert_eq!(next_piece(&mut from, b'\n', 3).as_deref(), Some("ab"));
        assert_eq!(next_piece(&mut from, b'\n', 3).as_deref(), Some(""));
        assert_eq!(next_piece(&mut from, b'\n', 3), None);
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
        let dir = std::env::temp_dir().join(format!("mmte-walk-{}", std::process::id()));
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

    #[test]
    fn matches_do_not_overlap() {
        let find = |t: &str, q: &str| matches(&t.chars().collect::<Vec<_>>(), q);
        assert_eq!(find("aaaa a", "aa"), [0, 2]);
        assert_eq!(find("é Run run", "run"), [2, 6]);
        assert_eq!(find("é Run run", "Run"), [2]);
        assert_eq!(find("a", "ab"), [0; 0]);
        assert_eq!(find("a", ""), [0; 0]);
    }

    #[test]
    fn places_in_output() {
        let dir = std::env::temp_dir().join(format!("mmte-places-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        for f in ["src/a.rs", "b.py"] {
            std::fs::write(dir.join(f), "x\n").unwrap();
        }
        let out = "error: no such thing\n  --> src/a.rs:4:9\nb.py:3: odd\n  File \"b.py\", line 7, in f\n\
                   gone.rs:1:1 http://localhost:80 12:30:01\nsrc/a.rs:4:9: again (src/a.rs:2)\n";
        let found: Vec<_> = places_in(out, &dir)
            .into_iter()
            .map(|p| {
                (
                    p.path.strip_prefix(&dir).unwrap().display().to_string(),
                    p.line,
                    p.col,
                    p.about,
                )
            })
            .collect();
        let place = |f: &str, l, c, about: &str| (f.to_string(), l, c, about.to_string());
        let again = "src/a.rs:4:9: again (src/a.rs:2)";
        assert_eq!(
            found,
            [
                place("src/a.rs", 1, 0, again),
                place("src/a.rs", 3, 8, again),
                place("b.py", 6, 0, "File \"b.py\", line 7, in f"),
                place("b.py", 2, 0, "b.py:3: odd"),
            ]
        );
        assert_eq!(places_in("  --> src/a.rs:4:9", &dir)[0].about, "");
        assert_eq!(places_in("error: bad\n --> src/a.rs:4:9", &dir)[0].about, "error: bad");

        let a = dir.join("src/a.rs");
        let split = |after: &str| split_place(&format!("{}{after}", a.display()));
        assert_eq!(split(":12"), Some((a.clone(), 11, 0)));
        assert_eq!(split(":12:5"), Some((a.clone(), 11, 4)));
        assert_eq!(split(":12:5:"), Some((a.clone(), 11, 4)));
        assert_eq!((split(""), split(":x"), split_place("gone.rs:3")), (None, None, None));
        // A file that is really called that.
        std::fs::write(dir.join("src/a.rs:12"), "").unwrap();
        assert_eq!(split(":12"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
