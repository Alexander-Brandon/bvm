//! Language server features in the editor: keeping servers in step with the
//! text, and diagnostics, go to definition, hover, completion, formatting,
//! references, rename, code actions and signature help on top of that.
//!
//! Requests go out and the editor carries on; replies arrive through the main
//! loop as [`Incoming`] messages. A reply that no longer fits (the text changed,
//! a newer request went out) is dropped.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ratatui_core::style::{Modifier, Style};
use serde_json::{Value, json};

use crate::document::{Diagnostic, Document, PosEncoding};
use crate::editor::{Editor, Mode};
use crate::keys::{self, ctrl};
use crate::languages::Command;
use crate::lsp::{self, Event, Incoming, Location, Pending};

/// A line of a popup: runs of text, each with its style.
pub type StyledLine = Vec<(String, Style)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupKind {
    Hover,
    Diagnostics,
    Signature,
    /// Opened by a plugin; centred when too tall to fit by the cursor.
    Plugin,
}

/// Text in a floating box by the cursor: hover, diagnostics or signature help.
pub struct Popup {
    pub kind: PopupKind,
    pub lines: Vec<StyledLine>,
    pub scroll: usize,
}

pub use crate::picker::Menu;
use crate::problems::Problem;

/// What choosing in a picker does, by who opened it.
pub enum MenuAction {
    /// `beside` opens the choice in another window.
    Locations {
        server: usize,
        places: Vec<Location>,
        beside: bool,
    },
    /// `lsp.symbols` and `lsp.project_symbols`: where each is. `live` ones come from
    /// asking the server for each query.
    Symbols {
        server: usize,
        places: Vec<Location>,
        live: bool,
    },
    CodeActions {
        server: usize,
        actions: Vec<Value>,
        /// The documents when the actions were asked for.
        seen: lsp::Versions,
    },
    /// A plugin's picker: plugin `index`, its own `id`, and extra keys with the
    /// action each reports.
    Plugin {
        index: usize,
        id: u64,
        actions: Vec<(char, String)>,
    },
    /// `diagnostic.list`: the server that reported each, and where it is.
    Problems { places: Vec<(usize, Location)> },
    /// The buffer list: the document each item shows.
    Buffers { ids: Vec<u64> },
    /// Quitting would end what runs in a pane.
    Running { restart: bool },
    /// Closing an agent's tab would end what runs in it.
    CloseAgent { id: u64 },
    /// `:session`: the session each item opens.
    Sessions { list: Vec<crate::session::Info> },
    /// The theme each item is.
    Themes { names: Vec<String> },
    /// `dock.pick`: the view each item opens.
    Views { views: Vec<crate::panel::View> },
    /// Keep the session or delete it.
    DeleteSession { info: crate::session::Info },
    /// Move this file or folder to the Trash, or keep it.
    Trash { path: PathBuf },
    /// Leave the files as they are, or replace `query` in them, `count` times in so many.
    Replace {
        query: String,
        new: String,
        count: (usize, usize),
    },
    /// Leave the repository as it is, or have git do this.
    Git {
        target: crate::git_view::GitTarget,
        what: crate::git::Do,
    },
    Discard {
        target: crate::git_view::GitTarget,
        change: crate::git::Change,
    },
    /// Save, don't save or cancel, before closing this file or quitting.
    Unsaved { quit: bool },
    /// A push stopped by commits that aren't here: cancel, or one of these.
    Behind {
        target: crate::git_view::GitTarget,
        pull: crate::git::Do,
        force: crate::git::Do,
    },
    /// `find.files`: the file each item opens; several when marked.
    Files { paths: Vec<std::path::PathBuf> },
    /// `find.grep`: each hit's file, line and column, 0-based.
    Grep {
        root: std::path::PathBuf,
        hits: Vec<(std::path::PathBuf, usize, usize)>,
    },
}

impl MenuAction {
    /// The menu is a question with a few answers, not a list to look through.
    pub(crate) fn is_question(&self) -> bool {
        matches!(
            self,
            MenuAction::Unsaved { .. }
                | MenuAction::Running { .. }
                | MenuAction::CloseAgent { .. }
                | MenuAction::DeleteSession { .. }
                | MenuAction::Trash { .. }
                | MenuAction::Replace { .. }
                | MenuAction::Discard { .. }
                | MenuAction::Git { .. }
                | MenuAction::Behind { .. }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    Lsp,
    Path,
    Buffer,
}

#[derive(Debug, Clone)]
pub struct CompItem {
    pub label: String,
    pub detail: String,
    pub kind: &'static str,
    pub documentation: String,
    pub deprecated: bool,
    pub source: Source,
    filter: String,
    sort: String,
    text: String,
    /// Where the replaced text starts, when the item says (a server's text edit).
    edit_start: Option<usize>,
    /// Chars after the cursor the item replaces.
    after: usize,
    additional: Vec<lsp::Edit>,
    /// The server's own item, when it may have more edits to ask for.
    unresolved: Option<Value>,
    encoding: PosEncoding,
}

/// The completion menu while typing in Insert mode.
pub struct Completion {
    /// Where the word being completed starts.
    pub start: usize,
    pub items: Vec<CompItem>,
    /// Indexes into `items` that match what is typed, best first.
    pub shown: Vec<usize>,
    pub selected: usize,
    /// Tab or Shift-Tab moved the selection; until then the best match is selected.
    moved: bool,
    /// Show the selected item's documentation beside the menu.
    pub docs: bool,
    docs_cache: Option<(usize, usize, Vec<StyledLine>)>,
    ticket: u64,
    waiting: bool,
    /// Requests the server turned down (it cancels one when the text changes
    /// before it answers), asked again up to a limit.
    retries: u8,
    incomplete: bool,
    /// Cursor and its server position when the last request went out.
    req_cursor: usize,
    req_pos: (usize, usize),
    req_query: String,
}

#[derive(Default)]
pub struct Ide {
    /// The current document's language server.
    pub server: Option<usize>,
    /// It has none because none of those a plugin offers is installed.
    pub server_wanted: bool,
    /// A configured candidate failed; retry only on an explicit recovery trigger.
    pub server_failed: bool,
    pub popup: Option<Popup>,
    pub menu: Option<Menu>,
    pub completion: Option<Completion>,
    /// What servers reported, for every file.
    pub problems: crate::problems::Problems,
    /// When a Live picker's query goes to its plugin.
    pub(crate) query_due: Option<std::time::Instant>,
    /// `find.grep`'s search.
    pub(crate) grep: crate::search::Searcher,
    pub(crate) files: crate::finder::FileFinder,
    /// The picker's preview pane: what it shows, for how many rows, and the lines.
    pub preview: Option<(crate::api::Preview, usize, Vec<StyledLine>)>,
    pub(crate) loader: crate::picker::Loader,
    ticket: u64,
    /// Signature help request ticket, so stale replies are dropped.
    sig_ticket: u64,
    sig_retries: u8,
}

const POPUP_WIDTH: usize = 80;
const FORMAT_TIMEOUT: Duration = Duration::from_secs(5);

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn kind_name(k: u64) -> &'static str {
    const NAMES: [&str; 25] = [
        "text",
        "method",
        "fn",
        "constructor",
        "field",
        "variable",
        "class",
        "interface",
        "module",
        "property",
        "unit",
        "value",
        "enum",
        "keyword",
        "snippet",
        "color",
        "file",
        "reference",
        "folder",
        "enum member",
        "constant",
        "struct",
        "event",
        "operator",
        "type param",
    ];
    NAMES.get((k as usize).wrapping_sub(1)).copied().unwrap_or("")
}

/// Snippet syntax as plain text, for servers that send it anyway: `${1:x}` → `x`.
fn strip_snippet(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            '$' if chars.peek().is_some_and(char::is_ascii_digit) => {
                while chars.peek().is_some_and(char::is_ascii_digit) {
                    chars.next();
                }
            }
            '$' if chars.peek() == Some(&'{') => {
                chars.next();
                while chars.peek().is_some_and(char::is_ascii_digit) {
                    chars.next();
                }
                // `${1:default}` keeps the default; `${1|a,b|}` the first choice.
                match chars.next() {
                    Some(':') => {
                        let mut depth = 1;
                        for c in chars.by_ref() {
                            match c {
                                '{' => depth += 1,
                                '}' => {
                                    depth -= 1;
                                    if depth == 0 {
                                        break;
                                    }
                                }
                                _ => {}
                            }
                            out.push(c);
                        }
                    }
                    Some('|') => {
                        let mut first = true;
                        for c in chars.by_ref() {
                            match c {
                                '}' => break,
                                ',' | '|' => first = false,
                                c if first => out.push(c),
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// How well `pattern` matches `text`: its chars in order, case ignored. Higher
/// is better; `None` when they don't all appear.
pub fn fuzzy_score(pattern: &str, text: &str) -> Option<i64> {
    score_chars(&pattern.chars().collect::<Vec<_>>(), text)
}

fn score_chars(p: &[char], text: &str) -> Option<i64> {
    if p.is_empty() {
        return Some(0);
    }
    let mut score = 0i64;
    let mut pi = 0;
    let mut last: Option<usize> = None;
    let mut prev = ' ';
    let mut len = 0;
    for (i, tc) in text.chars().enumerate() {
        len = i + 1;
        if pi < p.len() && tc.to_lowercase().eq(p[pi].to_lowercase()) {
            score += 10;
            if tc == p[pi] {
                score += 1;
            }
            if last.is_some_and(|l| l + 1 == i) {
                score += 8;
            }
            if i == 0 {
                score += 20;
            } else if !is_word(prev) || (prev.is_lowercase() && tc.is_uppercase()) {
                score += 6;
            }
            last = Some(i);
            pi += 1;
        }
        prev = tc;
    }
    (pi == p.len()).then(|| score - (len as i64 - p.len() as i64).min(15))
}

/// Line differences between `a` and `b` as (a_start, a_end, b_start, b_end)
/// ranges to replace, found with Myers' algorithm. Past `max_d` differences it
/// gives one range covering everything between the common start and end.
pub fn diff_lines(a: &[&str], b: &[&str], max_d: usize) -> Vec<(usize, usize, usize, usize)> {
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < a.len() - pre && suf < b.len() - pre && a[a.len() - 1 - suf] == b[b.len() - 1 - suf] {
        suf += 1;
    }
    let (a2, b2) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
    if a2.is_empty() && b2.is_empty() {
        return Vec::new();
    }
    match myers(a2, b2, max_d) {
        Some(hunks) => hunks
            .into_iter()
            .map(|(a0, a1, b0, b1)| (a0 + pre, a1 + pre, b0 + pre, b1 + pre))
            .collect(),
        None => vec![(pre, a.len() - suf, pre, b.len() - suf)],
    }
}

fn myers(a: &[&str], b: &[&str], max_d: usize) -> Option<Vec<(usize, usize, usize, usize)>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let limit = ((n + m) as usize).min(max_d) as isize;
    let off = limit + 1;
    let mut v = vec![0isize; 2 * limit as usize + 3];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let at = |k: isize| (k + off) as usize;
    let mut done = None;
    'outer: for d in 0..=limit {
        trace.push(v.clone());
        let mut k = -d;
        while k <= d {
            let mut x = if k == -d || (k != d && v[at(k - 1)] < v[at(k + 1)]) {
                v[at(k + 1)]
            } else {
                v[at(k - 1)] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[at(k)] = x;
            if x >= n && y >= m {
                done = Some(d);
                break 'outer;
            }
            k += 2;
        }
    }
    let total = done?;
    // Walk back through the saved rows to find the lines both sides share.
    let (mut x, mut y) = (n, m);
    let mut same = Vec::new();
    for d in (0..=total).rev() {
        let v = &trace[d as usize];
        let k = x - y;
        let prev_k = if k == -d || (k != d && v[at(k - 1)] < v[at(k + 1)]) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = v[at(prev_k)];
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            same.push((x as usize, y as usize));
        }
        if d > 0 {
            x = prev_x;
            y = prev_y;
        }
    }
    same.reverse();
    let mut hunks = Vec::new();
    let (mut pa, mut pb) = (0, 0);
    for (x, y) in same {
        if x > pa || y > pb {
            hunks.push((pa, x, pb, y));
        }
        pa = x + 1;
        pb = y + 1;
    }
    if pa < a.len() || pb < b.len() {
        hunks.push((pa, a.len(), pb, b.len()));
    }
    Some(hunks)
}

/// Don't let a formatter's customary trailing newline change the file's
/// convention. Preserve a newline explicitly typed into an unterminated buffer.
fn formatted_text<'a>(doc: &Document, output: &'a str) -> &'a str {
    if !doc.has_final_newline() && doc.text.get_char(doc.text.len_chars().saturating_sub(1)) != Some('\n') {
        output
            .strip_suffix("\r\n")
            .or_else(|| output.strip_suffix('\n'))
            .unwrap_or(output)
    } else {
        output
    }
}

/// Makes `doc` read `new` (a whole file, as [`Document::full_text`] gives it)
/// by replacing only the lines that differ, so marks, diagnostics and `cursor`
/// stay put around them. Returns how many line ranges changed.
pub fn replace_minimal(doc: &mut Document, new: &str, cursor: &mut usize) -> usize {
    let new = if doc.has_final_newline() {
        new.strip_suffix('\n').unwrap_or(new)
    } else {
        new
    };
    let old = doc.text.to_string();
    if old == new {
        return 0;
    }
    let a: Vec<&str> = old.split('\n').collect();
    let b: Vec<&str> = new.split('\n').collect();
    let hunks = diff_lines(&a, &b, 1000);
    // Where the cursor's line ends up: shifted past hunks above it, or kept at
    // the same offset into a hunk it was inside. Its column stays.
    let (line, col) = {
        let p = (*cursor).min(doc.text.len_chars());
        let l = doc.line_of(p);
        (l, p - doc.line_start(l))
    };
    let mut new_line = None;
    let mut delta: isize = 0;
    for &(a0, a1, b0, b1) in &hunks {
        if a1 <= line {
            delta += (b1 - b0) as isize - (a1 - a0) as isize;
        } else if a0 <= line {
            new_line = Some(b0 + (line - a0).min((b1 - b0).saturating_sub(1)));
            break;
        } else {
            break;
        }
    }
    let target = new_line.unwrap_or_else(|| (line as isize + delta).max(0) as usize);
    let len_lines = a.len();
    for &(a0, a1, b0, b1) in hunks.iter().rev() {
        let lines = &b[b0..b1];
        if a1 < len_lines {
            let start = doc.line_start(a0);
            let end = doc.line_start(a1);
            doc.remove(start, end);
            let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
            doc.insert(start, &text);
        } else if a0 > 0 {
            // Up to the end: take the newline before the range with it.
            let start = if a0 >= len_lines {
                doc.text.len_chars() // only adding lines after the last
            } else {
                doc.line_start(a0) - 1
            };
            doc.remove(start, doc.text.len_chars());
            let text: String = lines.iter().map(|l| format!("\n{l}")).collect();
            doc.insert(start, &text);
        } else {
            doc.remove(0, doc.text.len_chars());
            doc.insert(0, &lines.join("\n"));
        }
    }
    let target = target.min(doc.len_lines() - 1);
    *cursor = doc.line_start(target) + col.min(doc.line_len(target));
    hunks.len()
}

/// What [`Editor::apply_workspace_edit`] did.
pub(crate) struct Applied {
    pub(crate) edits: usize,
    pub(crate) files: usize,
    /// Those of the files that are open, and so not saved.
    pub(crate) open: usize,
    /// File creates, renames and deletes left out.
    skipped: usize,
}

impl Applied {
    pub(crate) fn skipped_note(&self) -> Option<String> {
        let s = if self.skipped == 1 { "" } else { "s" };
        (self.skipped > 0).then(|| {
            format!(
                "left out {} file operation{s}: mmte can't create, rename or delete files for a server yet",
                self.skipped
            )
        })
    }
}

/// A file that isn't open, with its text before and after a `WorkspaceEdit`.
pub(crate) struct DiskEdit {
    pub(crate) path: PathBuf,
    pub(crate) old: String,
    pub(crate) new: String,
}

/// Makes `edits`, which are all relative to the text as it is, keeping `cursor` on its char.
fn edit_around(doc: &mut Document, cursor: &mut usize, edits: &[lsp::Edit], enc: PosEncoding) {
    const CURSOR: char = '\u{f8fe}';
    doc.marks.insert(CURSOR, *cursor);
    let spans: Vec<(usize, usize, &str)> = edits
        .iter()
        .map(|e| {
            let s = doc.from_lsp_position(e.start.0, e.start.1, enc);
            let t = doc.from_lsp_position(e.end.0, e.end.1, enc).max(s);
            (s, t, e.text.as_str())
        })
        .collect();
    for (s, e, t) in lsp::back_to_front(spans) {
        doc.remove(s, e);
        doc.insert(s, t);
    }
    *cursor = doc.marks.remove(&CURSOR).unwrap_or(*cursor);
}

/// Store both versions before the first publication. Separate directory
/// entries cannot be committed atomically, even on a single filesystem.
/// Never replay on startup: the user may have edited these paths since.
fn recovery_plan(files: &[DiskEdit], state: &Path) -> std::io::Result<PathBuf> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = state.join("edits");
    crate::fsutil::private_dir(&dir)?;
    let name = format!("{}-{}.json", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let path = dir.join(name);
    crate::fsutil::write_private(&path, true, |file| {
        let mut writer = std::io::BufWriter::new(file);
        writer.write_all(b"[")?;
        for (i, edit) in files.iter().enumerate() {
            if i > 0 {
                writer.write_all(b",")?;
            }
            let absolute = std::path::absolute(&edit.path)?;
            serde_json::to_writer(&mut writer, &(&absolute, &edit.old, &edit.new))?;
        }
        writer.write_all(b"]")?;
        writer.flush()
    })?;
    Ok(path)
}

fn write_all_or_none(files: &[DiskEdit], state: Option<&Path>) -> Result<(), String> {
    use crate::fsutil;
    for f in files {
        let fail = |why: &str| format!("{}: {why}; nothing was changed", f.path.display());
        fsutil::writable(&f.path).map_err(|e| fail(&e.to_string()))?;
        if !f.path.is_file() || !std::fs::read(&f.path).is_ok_and(|data| data == f.old.as_bytes()) {
            return Err(fail("changed on disk"));
        }
    }
    let plan = if files.len() > 1 {
        let state = state
            .map(Path::to_owned)
            .or_else(crate::app::state_dir)
            .ok_or("no state directory for recovery; nothing was changed")?;
        Some(recovery_plan(files, &state).map_err(|e| format!("cannot save recovery plan: {e}; nothing was changed"))?)
    } else {
        None
    };
    let mut written = Vec::with_capacity(files.len());
    for (i, f) in files.iter().enumerate() {
        match fsutil::replace_checked(&f.path, Some(&f.old), &f.new, None) {
            Ok(stamp) => written.push(stamp),
            Err(e) => {
                let mut report = format!("{}: {e}", f.path.display());
                let mut incomplete = !std::fs::read(&f.path).is_ok_and(|data| data == f.old.as_bytes());
                if incomplete {
                    report += "; check this file on disk";
                }
                for (done, stamp) in files[..i].iter().zip(written).rev() {
                    let restored = fsutil::replace_checked(&done.path, Some(&done.new), &done.old, Some(stamp));
                    match restored {
                        Ok(_) => report += &format!("; restored {}", done.path.display()),
                        Err(e) => {
                            incomplete = true;
                            report += &format!("; could not restore {}: {e}", done.path.display());
                        }
                    }
                }
                if let Some(path) = plan {
                    if incomplete {
                        report += &format!("; recovery plan: {}", path.display());
                    } else if let Err(e) = retire_plan(&path) {
                        report += &format!("; {e}");
                    }
                }
                return Err(report);
            }
        }
    }
    if let Some(path) = plan {
        // The edits are committed. A leftover plan must not stop the matching
        // in-memory changes or trigger automatic replay.
        if let Err(e) = retire_plan(&path) {
            eprintln!("mmte: {e}");
        }
    }
    Ok(())
}

fn retire_plan(path: &Path) -> Result<(), String> {
    std::fs::remove_file(path)
        .and_then(|_| crate::fsutil::sync_parent(path))
        .map_err(|e| format!("cannot retire recovery plan {}: {e}", path.display()))
}

/// Runs a formatter: the text goes to its stdin, the result comes from stdout.
/// `{file}` in its arguments becomes the file's path.
pub fn run_formatter(cmd: &Command, text: &str, file: Option<&Path>, tool_path: &[PathBuf]) -> Result<String, String> {
    use std::io::{Read, Write};
    use std::process::Stdio;
    let program = crate::languages::find_program(&cmd.command, tool_path)
        .ok_or_else(|| format!("{}: not found on PATH", cmd.command))?;
    // It runs in the file's folder, where a path from mmte's leads nowhere.
    let file = file.map(|f| std::path::absolute(f).unwrap_or_else(|_| f.to_path_buf()));
    let file = file.as_deref();
    let file_str = file.map(|f| f.display().to_string()).unwrap_or_default();
    let args: Vec<String> = cmd.args.iter().map(|a| a.replace("{file}", &file_str)).collect();
    let dir = file
        .and_then(Path::parent)
        .filter(|d| !d.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::CommandExt;
    let fail = |e: std::io::Error| format!("{}: {e}", cmd.command);
    // Keep a duplicate of the receiving end so a successful exit with unread
    // input is detectable even when the whole input fitted in the kernel buffer.
    let (mut stdin, mut check) = UnixStream::pair().map_err(fail)?;
    let input = OwnedFd::from(check.try_clone().map_err(fail)?);
    let mut child = std::process::Command::new(program)
        .args(&args)
        .current_dir(dir)
        .process_group(0)
        .stdin(Stdio::from(input))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(fail)?;
    let input = text.to_owned();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    fn drain(stream: impl Read, limit: u64) -> std::io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        stream.take(limit + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(std::io::Error::other("formatter output too large"));
        }
        Ok(bytes)
    }
    let out = child.stdout.take().expect("piped");
    let err = child.stderr.take().expect("piped");
    let limit = (text.len() as u64).saturating_mul(4).max(8 * 1024 * 1024);
    let reader = std::thread::spawn(move || drain(out, limit));
    let err_reader = std::thread::spawn(move || drain(err, 1024 * 1024));
    let until = Instant::now() + FORMAT_TIMEOUT;
    let status = loop {
        // Wait for both output streams before reaping the group leader. A
        // descendant can keep a pipe open beyond the formatter's exit.
        if reader.is_finished() && err_reader.is_finished() {
            if let Some(status) = child.try_wait().map_err(fail)? {
                break status;
            }
        }
        if Instant::now() >= until {
            // SAFETY: the child is its own process group leader and is unreaped.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{} took too long", cmd.command));
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let worker = |_| format!("{}: formatter stream worker stopped", cmd.command);
    let stdout = reader.join().map_err(worker)?.map_err(fail)?;
    let stderr = err_reader.join().map_err(worker)?.map_err(fail)?;
    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr);
        let first = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("failed");
        return Err(format!("{}: {first}", cmd.command));
    }
    // No consumer remains. Shut down reads to release a blocked writer if
    // there is unread input. EOF proves the writer also closed its end.
    check.set_nonblocking(true).map_err(fail)?;
    loop {
        match check.read(&mut [0]) {
            Ok(0) => break,
            Ok(_) => {
                let _ = check.shutdown(std::net::Shutdown::Read);
                return Err(format!("{}: formatter left input unread", cmd.command));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(1))
            }
            Err(e) => return Err(fail(e)),
        }
    }
    writer.join().map_err(worker)?.map_err(fail)?;
    let out = String::from_utf8(stdout).map_err(|_| format!("{}: output is not UTF-8", cmd.command))?;
    // One that changes the file itself prints nothing. That isn't an empty file.
    if out.trim().is_empty() && !text.trim().is_empty() {
        return Err(format!("{}: printed nothing", cmd.command));
    }
    Ok(out)
}

/// Which chars of a markdown line are markup to leave out when showing it:
/// emphasis markers, inline code backticks, link brackets and targets, and
/// escaping backslashes. The text they wrap stays.
pub fn hidden_markup(line: &str) -> Vec<bool> {
    let c: Vec<char> = line.chars().collect();
    let n = c.len();
    let mut hide = vec![false; n];
    let mut code = vec![false; n];
    // Inline code first: nothing inside it is markup.
    let mut i = 0;
    while i < n {
        if c[i] == '`' {
            let run = c[i..].iter().take_while(|x| **x == '`').count();
            let close = (i + run..n.saturating_sub(run - 1))
                .find(|&j| c[j..j + run].iter().all(|x| *x == '`') && c.get(j + run) != Some(&'`') && c[j - 1] != '`');
            if let Some(j) = close {
                hide[i..i + run].iter_mut().for_each(|h| *h = true);
                hide[j..j + run].iter_mut().for_each(|h| *h = true);
                code[i..j + run].iter_mut().for_each(|h| *h = true);
                i = j + run;
                continue;
            }
            i += run;
            continue;
        }
        i += 1;
    }
    let free = |k: usize, hide: &[bool]| !code[k] && !hide[k];
    // Escapes.
    for k in 0..n.saturating_sub(1) {
        if c[k] == '\\' && c[k + 1].is_ascii_punctuation() && free(k, &hide) {
            hide[k] = true;
        }
    }
    // Links: [text](target).
    let mut k = 0;
    while k < n {
        if c[k] == '[' && free(k, &hide) {
            if let Some(close) = (k + 1..n).find(|&j| c[j] == ']' && free(j, &hide)) {
                if c.get(close + 1) == Some(&'(') {
                    if let Some(end) = (close + 2..n).find(|&j| c[j] == ')') {
                        hide[k] = true;
                        hide[close..=end].iter_mut().for_each(|h| *h = true);
                        k = end + 1;
                        continue;
                    }
                }
            }
        }
        k += 1;
    }
    // Emphasis: ** __ * _ in pairs; `_` only at word edges, so snake_case stays.
    for marker in ["**", "__", "*", "_"] {
        let m: Vec<char> = marker.chars().collect();
        let len = m.len();
        let at =
            |k: usize, hide: &[bool]| k + len <= n && c[k..k + len] == m[..] && (k..k + len).all(|x| free(x, hide));
        let mut k = 0;
        while k < n {
            let opens = at(k, &hide)
                && c.get(k + len).is_some_and(|x| !x.is_whitespace())
                && (m[0] != '_' || k == 0 || !is_word(c[k - 1]));
            if opens {
                let close = (k + len + 1..n).find(|&j| {
                    at(j, &hide)
                        && !c[j - 1].is_whitespace()
                        && (m[0] != '_' || c.get(j + len).is_none_or(|x| !is_word(*x)))
                });
                if let Some(j) = close {
                    hide[k..k + len].iter_mut().for_each(|h| *h = true);
                    hide[j..j + len].iter_mut().for_each(|h| *h = true);
                    k = j + len;
                    continue;
                }
            }
            k += 1;
        }
    }
    hide
}

pub(crate) fn rel_path(p: &Path) -> String {
    let cwd = std::env::current_dir().ok();
    match cwd.as_deref().and_then(|c| p.strip_prefix(c).ok()) {
        Some(r) => r.display().to_string(),
        None => {
            let s = p.display().to_string();
            match std::env::var("HOME") {
                Ok(h) if s.starts_with(&h) => format!("~{}", &s[h.len()..]),
                _ => s,
            }
        }
    }
}

/// Splits a line into pieces no wider than `width` cells, at spaces where it
/// can and inside a word only when one is wider than the line.
pub(crate) fn wrap(line: StyledLine, width: usize) -> Vec<StyledLine> {
    use unicode_width::UnicodeWidthChar;
    let width = width.max(1);
    let w = |c: char| c.width().unwrap_or(0);
    let mut lines: Vec<Vec<(char, Style)>> = Vec::new();
    let mut cur: Vec<(char, Style)> = Vec::new();
    let mut used = 0;
    for (text, style) in line {
        for c in text.chars() {
            if used + w(c) > width && !cur.is_empty() {
                match cur.iter().rposition(|(ch, _)| *ch == ' ').filter(|&i| i > 0) {
                    Some(sp) => {
                        let rest = cur.split_off(sp + 1);
                        cur.truncate(sp);
                        lines.push(std::mem::replace(&mut cur, rest));
                    }
                    None => lines.push(std::mem::take(&mut cur)),
                }
                used = cur.iter().map(|(ch, _)| w(*ch)).sum();
            }
            cur.push((c, style));
            used += w(c);
        }
    }
    lines.push(cur);
    lines
        .into_iter()
        .map(|cells| {
            let mut runs: StyledLine = Vec::new();
            for (c, st) in cells {
                match runs.last_mut() {
                    Some((t, s)) if *s == st => t.push(c),
                    _ => runs.push((c.to_string(), st)),
                }
            }
            runs
        })
        .collect()
}

impl Editor {
    // ---- keeping servers in step ----------------------------------------------

    fn current_uri(&self) -> Option<String> {
        self.doc.path.as_deref().map(lsp::path_to_uri)
    }

    /// Finds or starts the language server for the current document.
    pub(crate) fn lsp_attach(&mut self) {
        self.ide.server = None;
        self.ide.server_wanted = false;
        self.ide.server_failed = false;
        self.lsp.trust.reset_prompt();
        self.lsp.no_folder = false;
        let id = self.doc.id;
        let from = self.lsp.sent_by.take().or_else(|| {
            self.lsp
                .owners
                .get(&id)
                .copied()
                .filter(|_| self.lsp.dependencies.contains(&id))
        });
        let attached = self
            .runtime
            .as_ref()
            .and_then(|rt| rt.languages.get(self.language.as_deref()?))
            .cloned()
            .zip(self.doc.path.clone());
        let Some((lang, path)) = attached else {
            self.lsp_set_owner(id, None, "");
            return;
        };
        let first_line: String = self.doc.text.line(0).chars().take(200).collect();
        if !lang.lsp_allowed(&path, &first_line) {
            self.lsp_set_owner(id, None, "");
            return;
        }
        let mut selected = match self.lsp.server_for(&lang, &path) {
            Ok(id) => id,
            Err(e) => {
                self.error(e);
                None
            }
        };
        // The source of a dependency stays with the server that led to it, which needs
        // no new answer.
        let mut dependency = false;
        if self.lsp.trust.pending.is_some() {
            let from = from.filter(|f| self.lsp.takes(*f, &lang));
            if let Some(from) = from.or_else(|| self.lsp.origin_server(id, &lang)) {
                self.lsp.trust.reset_prompt();
                selected = Some(from);
                dependency = true;
            }
        }
        self.lsp_set_owner(id, selected, lang.lsp_language_id(&path));
        let origin = selected.filter(|_| dependency).and_then(|s| self.lsp.get(s));
        if let Some(origin) = origin.map(|s| (s.command.clone(), s.root.clone())) {
            self.lsp.dependencies.insert(id);
            self.lsp.origins.insert(id, origin);
        } else {
            self.lsp.dependencies.remove(&id);
            self.lsp.origins.remove(&id);
        }
        self.ide.server = selected;
        if self.lsp.trust.restricted.is_some() {
            self.redraw = true;
            return;
        }
        if self.lsp.no_folder {
            return;
        }
        if selected.is_none() && self.lsp.enabled() {
            if lang.server_in(&self.lsp.tool_path).is_none() {
                if let Some(o) = lang.offered.first() {
                    self.ide.server_wanted = true;
                    if self.lsp.hinted.insert(lang.name.clone()) && !self.message.as_ref().is_some_and(|m| m.error) {
                        self.info(format!("no language server for {}: {}", lang.name, o.hint));
                    }
                }
            } else {
                self.ide.server_failed = true;
            }
        }
        self.lsp_sync();
    }

    /// [`Editor::lsp_attach`] when it isn't for something the user just did. They may be in
    /// the middle of typing, so what would be a question is a message, returned as well.
    pub(crate) fn lsp_attach_quietly(&mut self) -> Option<String> {
        let asked = self.lsp.trust.pending.clone();
        self.lsp_attach();
        if self.lsp.trust.pending == asked {
            return None;
        }
        let root = self.lsp.trust.defer()?;
        let hint = format!(
            "{} isn't trusted yet: :lsp trust starts its language server",
            rel_path(&root)
        );
        self.info(hint.clone());
        Some(hint)
    }

    /// Files in the background that lost their server when they were saved, as they now
    /// belong to another project. Those on screen get its server at once if it is
    /// trusted; the rest wait until they are gone to.
    pub(crate) fn lsp_reattach_parked(&mut self, ids: &[u64]) {
        let Some(rt) = self.runtime.clone() else {
            return;
        };
        for p in self.parked.iter().filter(|p| ids.contains(&p.doc.id)) {
            if !self.windows.shows(p.doc.id) {
                continue;
            }
            let Some(path) = p.doc.path.as_deref() else { continue };
            let first: String = p.doc.text.line(0).chars().take(200).collect();
            let lang = rt.languages.detect(Some(path), &first);
            if let Some(lang) = lang.filter(|l| l.lsp_allowed(path, &first)) {
                self.lsp.start_trusted(lang, path);
            }
        }
        self.lsp_reconcile_parked();
    }

    /// Change ownership atomically: close the old document before opening the new
    /// one, clear stale diagnostics/encoding and drop outstanding replies.
    fn lsp_set_owner(&mut self, id: u64, selected: Option<usize>, wire_id: &str) {
        let previous = self.lsp.owners.get(&id).copied();
        let same_id = self.lsp.wire_ids.get(&id).is_some_and(|s| s == wire_id);
        if previous == selected && (selected.is_none() || same_id) {
            return;
        }
        if let Some(old) = previous {
            if let Some(server) = self.lsp.get(old) {
                server.cancel_like(|p| !matches!(p, Pending::Initialize | Pending::Shutdown));
            }
            if let Some(path) = std::iter::once(&self.doc)
                .chain(self.parked.iter().map(|p| &p.doc))
                .find(|d| d.id == id)
                .and_then(|d| d.path.clone())
            {
                self.ide.problems.remove_path(&path);
            }
            self.lsp_close(id);
            if Some(old) != selected && self.lsp.retire_if_unused(old) {
                self.ide.problems.remove_server(old);
            }
            if id == self.doc.id {
                self.close_popups();
            }
        }
        if let Some(selected) = selected {
            self.lsp.owners.insert(id, selected);
            self.lsp.wire_ids.insert(id, wire_id.to_string());
        }
    }

    /// A reload can change the selected provider of a parked buffer as well.
    /// Reuse already-started approved servers, otherwise reopen on focus.
    pub(crate) fn lsp_reconcile_parked(&mut self) {
        let Some(rt) = self.runtime.clone() else {
            return;
        };
        let choices: Vec<_> = self
            .parked
            .iter()
            .map(|p| {
                let d = &p.doc;
                let first: String = d.text.line(0).chars().take(200).collect();
                let found = d.path.as_deref().and_then(|path| {
                    let lang = rt.languages.detect(Some(path), &first)?;
                    if !lang.lsp_allowed(path, &first) {
                        return None;
                    }
                    let owner = self.lsp.owners.get(&d.id).copied();
                    let library =
                        owner.filter(|o| self.lsp.dependencies.contains(&d.id) && self.lsp.library(*o, lang, path));
                    let server = self.lsp.existing_for(lang, path).or(library)?;
                    Some((server, lang.lsp_language_id(path).to_string()))
                });
                (d.id, found)
            })
            .collect();
        for (id, choice) in choices {
            let (server, wire) = choice.map_or((None, String::new()), |(s, w)| (Some(s), w));
            self.lsp_set_owner(id, server, &wire);
        }
        self.lsp_sync();
    }

    /// Only called by a real key or a click on a button.
    pub(crate) fn answer_workspace_trust(&mut self, yes: bool) {
        let Some(result) = self.lsp.trust.answer(yes) else {
            return;
        };
        self.lsp_attach();
        self.lsp_reconcile_parked();
        if let Err(e) = result {
            self.error(format!("could not save workspace trust decision: {e}"));
        } else if !yes {
            self.info("Restricted workspace: language servers disabled (:lsp trust to reconsider)");
        }
        self.redraw = true;
    }

    /// Starts the server this file had none of, once it has been installed.
    pub fn lsp_look_again(&mut self) {
        if !self.ide.server_wanted {
            return;
        }
        let lang = self
            .language
            .as_ref()
            .and_then(|l| self.runtime.as_ref()?.languages.get(l));
        if lang.is_some_and(|l| l.server_in(&self.lsp.tool_path).is_some()) {
            self.lsp_attach_quietly();
            self.redraw = true;
        }
    }

    /// A successful plugin installation is a separate trigger from the periodic
    /// missing-server poll. Allow previously failed programs to be tried once again.
    pub(crate) fn lsp_refresh(&mut self) {
        self.lsp.retry_failed();
        if self.ide.server.is_none() && (self.ide.server_wanted || self.ide.server_failed) {
            self.lsp_attach_quietly();
            self.redraw = true;
        }
    }

    /// Whether the current file is Zsh, left without Bash's server.
    fn zsh_only(&self) -> bool {
        let lang = self
            .language
            .as_deref()
            .and_then(|l| self.runtime.as_ref()?.languages.get(l));
        let first: String = self.doc.text.line(0).chars().take(200).collect();
        lang.zip(self.doc.path.as_deref())
            .is_some_and(|(l, path)| !l.lsp_allowed(path, &first))
    }

    /// That the current file has no language server, and how to get one.
    fn no_server(&self) -> String {
        if self.lsp.trust.restricted.is_some() {
            return "Restricted workspace: :lsp trust to enable language servers".to_string();
        }
        if self.lsp.no_folder {
            return "no language server until the file is saved, as its folder doesn't exist".to_string();
        }
        if self.zsh_only() {
            return "no language server for Zsh: Bash's reports false errors (lsp_zsh = true for bash in \
                    languages.toml uses it anyway)"
                .to_string();
        }
        let name = self.language.as_deref().unwrap_or("this file");
        let lang = self.runtime.as_ref().and_then(|r| r.languages.get(name));
        match lang.and_then(|l| l.offered.first()).filter(|_| self.ide.server_wanted) {
            Some(o) => format!("no language server for {name}: {}", o.hint),
            None => format!("no language server for {name}"),
        }
    }

    /// Sends what servers haven't seen: `didOpen` for the current document once
    /// its server is ready, `didChange` for edits in any document they have open.
    pub fn lsp_sync(&mut self) {
        // A previewed `:s` is taken back before it is ever sent.
        if self.sub_preview.is_some() {
            return;
        }
        // Close evicted, deleted, or reread documents. Slots may be reused by
        // another document of the same URI, but never by two providers at once.
        if self.lsp.owners.is_empty() {
            return;
        }
        let gone: Vec<_> = self
            .lsp
            .owners
            .keys()
            .copied()
            .filter(|id| *id != self.doc.id && !self.parked.iter().any(|p| p.doc.id == *id))
            .collect();
        for id in gone {
            self.lsp_close(id);
        }

        let docs = std::iter::once(&mut self.doc).chain(self.parked.iter_mut().map(|p| &mut p.doc));
        for doc in docs {
            let Some(id) = self.lsp.owners.get(&doc.id).copied() else {
                continue;
            };
            // Most keypresses do not edit; avoid URI canonicalization on those.
            let changes = doc.take_lsp_changes();
            if doc.lsp_encoding.is_some() && changes.is_empty() {
                continue;
            }
            let Some(uri) = doc.path.as_deref().map(lsp::path_to_uri) else {
                continue;
            };
            let wire_id = self.lsp.wire_ids.get(&doc.id).cloned().unwrap_or_default();
            let Some(server) = self.lsp.get(id).filter(|s| s.ready) else {
                continue;
            };
            match server.open.get(&uri).copied() {
                None => {
                    doc.lsp_encoding = Some(server.encoding);
                    if let Some(path) = lsp::uri_to_path(&uri) {
                        doc.diagnostics = self
                            .ide
                            .problems
                            .get_for(id, &path)
                            .iter()
                            .map(|p| p.in_doc(doc, server.encoding))
                            .collect();
                        doc.diagnostics.sort_by_key(|d| (d.start, d.severity));
                    }
                    server.open.insert(uri.clone(), (doc.id, 0));
                    server.notify(
                        "textDocument/didOpen",
                        json!({"textDocument": {
                            "uri": uri, "languageId": wire_id, "version": 0, "text": doc.full_text()
                        }}),
                    );
                    continue;
                }
                Some((other, version)) if other != doc.id => {
                    doc.lsp_encoding = Some(server.encoding);
                    server.open.insert(uri.clone(), (doc.id, version + 1));
                    server.notify(
                        "textDocument/didChange",
                        json!({
                            "textDocument": {"uri": uri, "version": version + 1},
                            "contentChanges": [{"text": doc.full_text()}]
                        }),
                    );
                    continue;
                }
                Some(_) => {}
            }
            if changes.is_empty() {
                continue;
            }
            let entry = server.open.get_mut(&uri).expect("found above");
            entry.1 += 1;
            let version = entry.1;
            let content: Vec<Value> = if server.whole_text() {
                vec![json!({"text": doc.full_text()})]
            } else {
                changes
                    .into_iter()
                    .map(|c| {
                        json!({
                            "range": {"start": lsp::pos_json(c.start), "end": lsp::pos_json(c.end)},
                            "text": c.text,
                        })
                    })
                    .collect()
            };
            server.notify(
                "textDocument/didChange",
                json!({"textDocument": {"uri": uri, "version": version}, "contentChanges": content}),
            );
        }
    }

    /// The open document `id` is no longer the file it was: servers forget it, and
    /// what they said of it goes.
    pub(crate) fn lsp_close(&mut self, id: u64) {
        self.lsp.owners.remove(&id);
        self.lsp.dependencies.remove(&id);
        self.lsp.origins.remove(&id);
        self.lsp.wire_ids.remove(&id);
        for server in self.lsp.servers.iter_mut().flatten() {
            let uris: Vec<String> = server
                .open
                .iter()
                .filter(|(_, (doc, _))| *doc == id)
                .map(|(uri, _)| uri.clone())
                .collect();
            for uri in uris {
                server.open.remove(&uri);
                server.notify("textDocument/didClose", json!({"textDocument": {"uri": uri}}));
            }
        }
        let docs = std::iter::once(&mut self.doc).chain(self.parked.iter_mut().map(|p| &mut p.doc));
        for doc in docs.filter(|d| d.id == id) {
            doc.take_lsp_changes();
            doc.lsp_encoding = None;
            doc.diagnostics.clear();
        }
    }

    /// A new directory may have acquired a repository or project marker since open.
    /// Drop a stale owner before sending changes or didSave, even during :wall.
    pub(crate) fn lsp_check_first_save(&mut self) -> bool {
        let id = self.doc.id;
        let Some(&owner) = self.lsp.owners.get(&id) else {
            return false;
        };
        let current = self.runtime.as_ref().and_then(|rt| {
            let lang = rt.languages.get(self.language.as_deref()?)?;
            self.lsp.existing_for(lang, self.doc.path.as_deref()?)
        });
        if current == Some(owner) {
            // A newly created symlink can change the URI within the same workspace.
            // Close the old registration before the save's sync opens the new one.
            let uri = self.current_uri();
            let stale = self.lsp.get(owner).is_some_and(|server| {
                server
                    .open
                    .iter()
                    .any(|(old, (doc, _))| *doc == id && Some(old) != uri.as_ref())
            });
            if stale {
                let wire = self.lsp.wire_ids.get(&id).cloned().unwrap_or_default();
                self.lsp_close(id);
                self.lsp_set_owner(id, Some(owner), &wire);
            }
            return false;
        }
        self.lsp_set_owner(id, None, "");
        self.ide.server = None;
        true
    }

    pub(crate) fn lsp_did_save(&mut self) {
        self.search_again();
        if let Some(uri) = self.current_uri() {
            self.lsp_saved(&uri);
        }
    }

    /// Tells the server that has `uri` open that its text is what's on disk.
    pub(crate) fn lsp_saved(&mut self, uri: &str) {
        for server in self.lsp.servers.iter_mut().flatten() {
            if server.open.contains_key(uri) {
                server.notify("textDocument/didSave", json!({"textDocument": {"uri": uri}}));
            }
        }
    }

    /// One message from a language server, from the main loop.
    pub fn handle_lsp(&mut self, incoming: Incoming) {
        for event in self.lsp.receive(incoming) {
            match event {
                Event::Ready { server: _ } => self.lsp_sync(),
                Event::Reply {
                    server,
                    pending,
                    result,
                } => self.on_reply(server, pending, result),
                Event::Diagnostics {
                    server,
                    uri,
                    diagnostics,
                } => self.on_diagnostics(server, &uri, &diagnostics),
                Event::ApplyEdit { server, id, edit } => {
                    let enc = self.lsp.get(server).map_or(PosEncoding::Utf16, |s| s.encoding);
                    let answer = match self.apply_workspace_edit(&edit, enc, None) {
                        Ok(done) => match done.skipped_note() {
                            // Not all of it, so the server must not count on the rest.
                            Some(note) => {
                                self.error(note.clone());
                                json!({"applied": false, "failureReason": note})
                            }
                            None => json!({"applied": true}),
                        },
                        Err(e) => {
                            self.error(e.clone());
                            json!({"applied": false, "failureReason": e})
                        }
                    };
                    self.lsp_sync();
                    if let Some(s) = self.lsp.get(server) {
                        s.reply(id, answer);
                    }
                }
                Event::Message { error, text } => {
                    if error {
                        self.error(text);
                    } else {
                        self.info(text);
                    }
                }
                Event::Exited {
                    server,
                    name,
                    language,
                    early,
                    reason,
                    docs,
                } => {
                    self.ide.problems.remove_server(server);
                    let lost: Vec<_> = self
                        .lsp
                        .owners
                        .iter()
                        .filter(|(_, s)| **s == server)
                        .map(|(id, _)| *id)
                        .collect();
                    for id in lost {
                        self.lsp.owners.remove(&id);
                        self.lsp.dependencies.remove(&id);
                        self.lsp.wire_ids.remove(&id);
                    }
                    let all = std::iter::once(&mut self.doc).chain(self.parked.iter_mut().map(|p| &mut p.doc));
                    // The other servers still need what changes in theirs.
                    for doc in all.filter(|d| docs.contains(&d.id)) {
                        doc.lsp_encoding = None;
                        doc.diagnostics.clear();
                    }
                    if self.ide.server == Some(server) {
                        self.ide.server = None;
                        self.ide.server_failed = true;
                        self.doc.diagnostics.clear();
                        self.ide.completion = None;
                        let log = self.lsp.log_dir.as_ref().map(|d| d.join(format!("{language}.log")));
                        // A server that dies while starting usually says why last.
                        let text = log.as_ref().and_then(|p| std::fs::read_to_string(p).ok());
                        let last = text
                            .as_ref()
                            .and_then(|t| t.lines().rev().find(|l| !l.trim().is_empty()).map(str::to_string));
                        let why = reason.as_ref().map_or(String::new(), |r| format!(": it {r}"));
                        let last = match (reason, last) {
                            (Some(reason), Some(line)) => Some(format!("{reason}; {}", line.trim())),
                            (Some(reason), None) => Some(reason),
                            (None, last) => last,
                        };
                        let at = log
                            .as_ref()
                            .map_or(String::new(), |p| format!(" (log: {})", rel_path(p)));
                        // Failed candidates are excluded until a deliberate retry,
                        // so this can advance to the next offer without respawn loops.
                        if early {
                            // Preserve the log before attempting fallback. Starting a candidate
                            // opens the language log even when spawning that candidate fails.
                            if let (Some(dir), Some(path)) = (&self.lsp.log_dir, &log) {
                                let _ = std::fs::copy(path, dir.join(format!("{language}-{name}.log")));
                            }
                            self.lsp_attach_quietly();
                            if self.ide.server.is_some() {
                                let why = last.map_or(String::new(), |l| format!(": {}", l.trim()));
                                self.info(format!("trying another server, as {name} failed to start{why}"));
                                continue;
                            }
                        }
                        match (early, last) {
                            (true, Some(line)) => self.error(format!("{name} failed to start: {}", line.trim())),
                            _ => self.error(format!("{name} stopped{why}{at}; :lsp restart starts it again")),
                        }
                    }
                }
            }
        }
    }

    fn on_diagnostics(&mut self, server: usize, uri: &str, list: &[Value]) {
        // A previous provider may still publish results after didClose. Never
        // allow it to replace the active document's diagnostics.
        let open = std::iter::once(&self.doc)
            .chain(self.parked.iter().map(|p| &p.doc))
            .find(|d| d.path.as_deref().map(lsp::path_to_uri).as_deref() == Some(uri));
        if let Some(doc) = open {
            if self.lsp.owners.get(&doc.id) != Some(&server) {
                return;
            }
            // Ignore diagnostics during the handoff until didOpen was sent.
            if self
                .lsp
                .servers
                .get(server)
                .and_then(Option::as_ref)
                .and_then(|s| s.open.get(uri))
                .is_none_or(|(id, _)| *id != doc.id)
            {
                return;
            }
        }
        let list: Vec<Problem> = list.iter().filter_map(Problem::parse).collect();
        if let Some(path) = lsp::uri_to_path(uri) {
            self.ide.problems.set(server, path, &list);
        }
        let docs = std::iter::once(&mut self.doc).chain(self.parked.iter_mut().map(|p| &mut p.doc));
        for doc in docs {
            if doc.path.as_deref().map(lsp::path_to_uri).as_deref() != Some(uri) {
                continue;
            }
            let enc = doc.lsp_encoding.unwrap_or(PosEncoding::Utf16);
            let mut out: Vec<Diagnostic> = list.iter().map(|p| p.in_doc(doc, enc)).collect();
            out.sort_by_key(|d| (d.start, d.severity));
            doc.diagnostics = out;
            return;
        }
    }

    // ---- requests -------------------------------------------------------------

    /// The current document's server, if it is up and offers `cap`.
    fn ready_server(&mut self, cap: &str, what: &str) -> Result<usize, String> {
        let none = self.no_server();
        let id = self.ide.server.ok_or(none.clone())?;
        let server = self.lsp.get(id).ok_or(none)?;
        if !server.ready {
            return Err(format!("{} is still starting", server.name));
        }
        if !server.supports(cap) {
            return Err(format!("{} doesn't offer {what}", server.name));
        }
        Ok(id)
    }

    /// `textDocument` and `position` for the cursor, in the server's encoding.
    fn cursor_params(&self, server: usize) -> Option<Value> {
        let enc = self.lsp.servers.get(server)?.as_ref()?.encoding;
        let (l, c) = self.doc.lsp_position(self.cursor, enc);
        Some(json!({
            "textDocument": {"uri": self.current_uri()?},
            "position": lsp::pos_json((l, c)),
        }))
    }

    fn request(&mut self, cap: &str, what: &str, method: &str, extra: Value, pending: Pending) -> Option<usize> {
        self.lsp_sync();
        let id = match self.ready_server(cap, what) {
            Ok(id) => id,
            Err(e) => {
                self.error(e);
                return None;
            }
        };
        let mut params = self.cursor_params(id)?;
        if let (Some(p), Value::Object(extra)) = (params.as_object_mut(), extra) {
            p.extend(extra);
        }
        self.lsp.get(id)?.request(method, params, pending);
        Some(id)
    }

    /// Named actions from key bindings: `lsp.*` and `diagnostic.*`.
    pub(crate) fn ide_action(&mut self, name: &str) {
        if matches!(self.mode, Mode::Visual(_)) && name != "lsp.code_action" {
            self.mode = Mode::Normal;
        }
        match name {
            "lsp.definition" => {
                self.request(
                    "definitionProvider",
                    "go to definition",
                    "textDocument/definition",
                    json!({}),
                    Pending::Goto {
                        what: "definition",
                        beside: false,
                    },
                );
            }
            "lsp.definition_beside" => {
                self.request(
                    "definitionProvider",
                    "go to definition",
                    "textDocument/definition",
                    json!({}),
                    Pending::Goto {
                        what: "definition",
                        beside: true,
                    },
                );
            }
            "lsp.declaration" => {
                self.request(
                    "declarationProvider",
                    "go to declaration",
                    "textDocument/declaration",
                    json!({}),
                    Pending::Goto {
                        what: "declaration",
                        beside: false,
                    },
                );
            }
            "lsp.type_definition" => {
                self.request(
                    "typeDefinitionProvider",
                    "go to type definition",
                    "textDocument/typeDefinition",
                    json!({}),
                    Pending::Goto {
                        what: "type definition",
                        beside: false,
                    },
                );
            }
            "lsp.implementation" => {
                self.request(
                    "implementationProvider",
                    "go to implementation",
                    "textDocument/implementation",
                    json!({}),
                    Pending::Goto {
                        what: "implementation",
                        beside: false,
                    },
                );
            }
            "lsp.hover" => {
                self.request(
                    "hoverProvider",
                    "hover",
                    "textDocument/hover",
                    json!({}),
                    Pending::Hover,
                );
            }
            "lsp.references" => {
                self.request(
                    "referencesProvider",
                    "references",
                    "textDocument/references",
                    json!({"context": {"includeDeclaration": true}}),
                    Pending::References,
                );
            }
            "lsp.symbols" => {
                self.request(
                    "documentSymbolProvider",
                    "symbols",
                    "textDocument/documentSymbol",
                    json!({}),
                    Pending::Symbols { doc_id: self.doc.id },
                );
            }
            "lsp.project_symbols" => self.project_symbols(),
            "lsp.rename" => {
                let word = self.word_at_cursor().unwrap_or_default();
                self.open_cmdline(':', format!("rename {word}"), None, None);
            }
            "lsp.code_action" => self.code_action(),
            "lsp.signature_help" => self.signature_help(None),
            "lsp.format" => self.format(),
            "diagnostic.next" => self.diagnostic_jump(true),
            "diagnostic.prev" => self.diagnostic_jump(false),
            "diagnostic.float" => self.diagnostic_float(),
            "diagnostic.list" => self.problem_list(),
            _ => self.error(format!("no action called {name}")),
        }
    }

    /// Opens the picker for the project's symbols; the server gets each query.
    fn project_symbols(&mut self) {
        self.lsp_sync();
        let server = match self.ready_server("workspaceSymbolProvider", "project symbols") {
            Ok(id) => id,
            Err(e) => return self.error(e),
        };
        let action = MenuAction::Symbols {
            server,
            places: Vec::new(),
            live: true,
        };
        let mut menu = Menu::new("Project Symbols", Vec::new(), action);
        menu.filter = crate::api::Filter::Live;
        menu.preview = true;
        self.open_menu(menu);
        self.symbol_query();
    }

    /// Asks for the symbols that match what is typed; the old ones stay until then.
    pub(crate) fn symbol_query(&mut self) {
        let Some(menu) = &self.ide.menu else { return };
        let MenuAction::Symbols { server, live: true, .. } = menu.action else {
            return;
        };
        let query = menu.query.clone();
        if let Some(s) = self.lsp.get(server) {
            // An answer to an older query is dropped.
            s.cancel_like(|p| *p == Pending::ProjectSymbols);
            s.request("workspace/symbol", json!({"query": query}), Pending::ProjectSymbols);
        }
    }

    /// The picker rows for `found`, with where each is and its preview.
    #[allow(clippy::type_complexity)]
    fn symbol_items(
        found: Vec<lsp::Symbol>,
        with_file: bool,
    ) -> (Vec<(String, String)>, Vec<Location>, Vec<Option<crate::api::Preview>>) {
        let mut items = Vec::new();
        let mut places = Vec::new();
        let mut previews = Vec::new();
        for s in found {
            let path = lsp::uri_to_path(&s.place.uri);
            let line = s.place.start.0;
            let mut detail = s.kind.to_string();
            if !s.inside.is_empty() {
                detail += &format!(" in {}", s.inside);
            }
            let file = path.as_deref().filter(|_| with_file).map(rel_path).unwrap_or_default();
            items.push((s.name, format!("{detail}  {file}:{}", line + 1)));
            places.push(s.place);
            previews.push(path.map(|path| crate::api::Preview::File { path, line }));
        }
        (items, places, previews)
    }

    fn word_at_cursor(&self) -> Option<String> {
        let line = self.line();
        let start = self.doc.line_start(line);
        let chars = self.line_chars(line);
        let col = self.col().min(chars.len().saturating_sub(1));
        if !chars.get(col).copied().is_some_and(is_word) {
            return None;
        }
        let mut s = col;
        while s > 0 && is_word(chars[s - 1]) {
            s -= 1;
        }
        let mut e = col;
        while e < chars.len() && is_word(chars[e]) {
            e += 1;
        }
        Some(self.doc.text.slice(start + s..start + e).to_string())
    }

    /// `:rename {name}`.
    pub(crate) fn rename(&mut self, new_name: &str) {
        if new_name.is_empty() {
            return self.error("rename to what? :rename {new name}");
        }
        self.request(
            "renameProvider",
            "rename",
            "textDocument/rename",
            json!({"newName": new_name}),
            Pending::Rename { seen: self.versions() },
        );
    }

    fn code_action(&mut self) {
        let range = match self.mode {
            Mode::Visual(kind) => {
                let (s, e) = match self.visual_region(kind) {
                    crate::ops::Region::Chars(s, e) => (s, e),
                    crate::ops::Region::Lines(a, b) => (self.doc.line_start(a), self.line_end(b)),
                    crate::ops::Region::Block { first, last, .. } => (self.doc.line_start(first), self.line_end(last)),
                };
                self.mode = Mode::Normal;
                (s, e)
            }
            _ => self.selection().unwrap_or((self.cursor, self.cursor)),
        };
        let Some(id) = self.ide.server else {
            return self.error(self.no_server());
        };
        let enc = self.lsp.get(id).map_or(PosEncoding::Utf16, |s| s.encoding);
        let line_of = |p| self.doc.line_of(p);
        let (l0, l1) = (line_of(range.0), line_of(range.1));
        // Diagnostics on the lines touched go along, so quick fixes for them show.
        let diags: Vec<Value> = self
            .doc
            .diagnostics
            .iter()
            .filter(|d| line_of(d.start) <= l1 && line_of(d.end) >= l0)
            .map(|d| {
                let mut v = json!({
                    "range": {
                        "start": lsp::pos_json(self.doc.lsp_position(d.start, enc)),
                        "end": lsp::pos_json(self.doc.lsp_position(d.end, enc)),
                    },
                    "severity": d.severity,
                    "message": d.message,
                });
                if let Some(s) = &d.source {
                    v["source"] = json!(s);
                }
                if let Some(c) = &d.code {
                    v["code"] = json!(c);
                }
                v
            })
            .collect();
        let range = json!({
            "start": lsp::pos_json(self.doc.lsp_position(range.0, enc)),
            "end": lsp::pos_json(self.doc.lsp_position(range.1, enc)),
        });
        self.request(
            "codeActionProvider",
            "code actions",
            "textDocument/codeAction",
            json!({"range": range, "context": {"diagnostics": diags, "triggerKind": 1}}),
            Pending::CodeAction { seen: self.versions() },
        );
    }

    /// Asks for signature help; `trigger` is the char just typed, if that's why.
    fn signature_help(&mut self, trigger: Option<char>) {
        self.ide.sig_retries = 0;
        self.signature_request(trigger);
    }

    fn signature_request(&mut self, trigger: Option<char>) {
        self.ide.sig_ticket += 1;
        let ticket = self.ide.sig_ticket;
        let context = match trigger {
            Some(c) => json!({"triggerKind": 2, "triggerCharacter": c.to_string(),
                "isRetrigger": self.ide.popup.as_ref().is_some_and(|p| p.kind == PopupKind::Signature)}),
            None => json!({"triggerKind": 1, "isRetrigger": false}),
        };
        if trigger.is_some() {
            // Typed, not asked for: stay quiet when the server can't.
            self.lsp_sync();
            let Ok(id) = self.ready_server("signatureHelpProvider", "signature help") else {
                return;
            };
            let Some(mut params) = self.cursor_params(id) else {
                return;
            };
            params["context"] = context;
            if let Some(s) = self.lsp.get(id) {
                s.cancel_like(|p| matches!(p, Pending::SignatureHelp { .. }));
                s.request("textDocument/signatureHelp", params, Pending::SignatureHelp { ticket });
            }
        } else {
            self.request(
                "signatureHelpProvider",
                "signature help",
                "textDocument/signatureHelp",
                json!({"context": context}),
                Pending::SignatureHelp { ticket },
            );
        }
    }

    /// `<leader>fm`: the language's formatter command, else the server's formatting.
    pub(crate) fn format(&mut self) {
        let lang = self
            .language
            .clone()
            .and_then(|l| self.runtime.as_ref()?.languages.get(&l).cloned());
        if let Some(cmd) = lang.as_ref().and_then(|l| l.formatter.clone()) {
            match run_formatter(
                &cmd,
                &self.doc.full_text(),
                self.doc.path.as_deref(),
                &lang
                    .as_ref()
                    .map_or_else(Vec::new, |l| l.formatter_dirs(&self.lsp.tool_path)),
            ) {
                Ok(out) => self.set_text_minimal(&out, &cmd.command),
                Err(e) => self.error(e),
            }
            return;
        }
        let (doc_id, version) = (self.doc.id, self.doc.version);
        let opts = json!({"options": {"tabSize": self.opts.shiftwidth, "insertSpaces": self.opts.expandtab}});
        self.lsp_sync();
        match self.ready_server("documentFormattingProvider", "formatting") {
            Ok(id) => {
                let Some(uri) = self.current_uri() else { return };
                let mut params = opts;
                params["textDocument"] = json!({"uri": uri});
                if let Some(s) = self.lsp.get(id) {
                    s.request(
                        "textDocument/formatting",
                        params,
                        Pending::Formatting { doc_id, version },
                    );
                }
            }
            Err(e) => {
                let name = lang.map_or("this file".to_string(), |l| l.name);
                self.error(format!("no formatter for {name}: {e}"));
            }
        }
    }

    /// Before writing: run the formatter when the language asks for it. Saving
    /// goes ahead without it; the error says why the file isn't formatted.
    pub(crate) fn format_before_save(&mut self) -> Result<(), String> {
        let lang = self
            .language
            .clone()
            .and_then(|l| self.runtime.as_ref()?.languages.get(&l).cloned());
        let Some(lang) = lang.filter(|l| l.format_on_save) else {
            return Ok(());
        };
        let dirs = lang.formatter_dirs(&self.lsp.tool_path);
        let Some(cmd) = lang.formatter else {
            return Ok(());
        };
        let out = run_formatter(&cmd, &self.doc.full_text(), self.doc.path.as_deref(), &dirs)?;
        self.doc.begin(self.cursor);
        let mut cursor = self.cursor;
        let out = formatted_text(&self.doc, &out);
        replace_minimal(&mut self.doc, out, &mut cursor);
        self.doc.commit();
        self.set_cursor(cursor);
        Ok(())
    }

    /// Replaces the text with `new`, one undo step, changing only lines that differ.
    pub(crate) fn set_text_minimal(&mut self, new: &str, by: &str) {
        self.doc.commit();
        self.doc.begin(self.cursor);
        let mut cursor = self.cursor;
        let new = formatted_text(&self.doc, new);
        let n = replace_minimal(&mut self.doc, new, &mut cursor);
        self.doc.commit();
        self.set_cursor(cursor);
        if n == 0 {
            self.info(format!("{by}: already formatted"));
        } else {
            self.info(format!("formatted by {by}"));
        }
    }

    fn diagnostic_jump(&mut self, forward: bool) {
        let diags = &self.doc.diagnostics;
        if diags.is_empty() {
            return self.info("no diagnostics");
        }
        // Wraps around the file.
        let target = if forward {
            diags.iter().find(|d| d.start > self.cursor).or(diags.first())
        } else {
            diags.iter().rev().find(|d| d.start < self.cursor).or(diags.last())
        };
        let Some(d) = target.cloned() else { return };
        self.push_jump();
        self.set_cursor(d.start);
        let label = ["error", "warning", "info", "hint"][d.severity as usize - 1];
        let first = d.message.lines().next().unwrap_or("").to_string();
        let text = format!("{label}: {first}");
        if d.severity == 1 {
            self.error(text);
        } else {
            self.info(text);
        }
    }

    fn diagnostic_float(&mut self) {
        let line = self.line();
        let here: Vec<Diagnostic> = self
            .doc
            .diagnostics
            .iter()
            .filter(|d| self.doc.line_of(d.start) <= line && self.doc.line_of(d.end) >= line)
            .cloned()
            .collect();
        if here.is_empty() {
            return self.info("no diagnostics on this line");
        }
        self.ide.popup = Some(Popup {
            kind: PopupKind::Diagnostics,
            lines: self.diagnostic_lines(&here),
            scroll: 0,
        });
    }

    /// Diagnostics as a popup shows them.
    pub(crate) fn diagnostic_lines(&self, diags: &[Diagnostic]) -> Vec<StyledLine> {
        let base = self.popup_style();
        let width = self.popup_width();
        let mut lines = Vec::new();
        for d in diags {
            let key = [
                "diagnostic.error",
                "diagnostic.warning",
                "diagnostic.info",
                "diagnostic.hint",
            ][d.severity as usize - 1];
            let mut style = base;
            if let Some(fg) = self.theme.ui(key).fg {
                style = style.fg(fg);
            }
            let tail = match (&d.source, &d.code) {
                (Some(s), Some(c)) => format!(" [{s} {c}]"),
                (Some(s), None) => format!(" [{s}]"),
                (None, Some(c)) => format!(" [{c}]"),
                (None, None) => String::new(),
            };
            for (i, text) in d.message.lines().enumerate() {
                let mut l = vec![(text.to_string(), style)];
                if i == 0 && d.message.lines().count() == 1 {
                    l.push((tail.clone(), base.add_modifier(Modifier::DIM)));
                }
                lines.extend(wrap(l, width));
            }
            if d.message.lines().count() > 1 && !tail.is_empty() {
                lines.push(vec![(tail.trim_start().to_string(), base.add_modifier(Modifier::DIM))]);
            }
        }
        lines
    }

    /// The project symbols picker is open.
    fn wants_symbols(&self) -> bool {
        let action = self.ide.menu.as_ref().map(|m| &m.action);
        matches!(action, Some(MenuAction::Symbols { live: true, .. }))
    }

    // ---- replies --------------------------------------------------------------

    fn on_reply(&mut self, server: usize, pending: Pending, result: Result<Value, String>) {
        let name = self.lsp.get(server).map_or(String::new(), |s| s.name.clone());
        let enc = self.lsp.get(server).map_or(PosEncoding::Utf16, |s| s.encoding);
        let value = match result {
            Ok(v) => v,
            Err(e) => {
                // A server may drop a completion request when the text changes
                // before it answers ("content modified"): ask again.
                if let Pending::Completion { ticket } = pending {
                    let again = self
                        .ide
                        .completion
                        .as_mut()
                        .filter(|m| m.ticket == ticket && m.retries < 3);
                    if let Some(m) = again {
                        m.retries += 1;
                        m.waiting = false;
                        self.request_completion(None);
                    }
                    return;
                }
                if let Pending::SignatureHelp { ticket } = pending {
                    if ticket == self.ide.sig_ticket && self.ide.sig_retries < 3 && self.mode == Mode::Insert {
                        self.ide.sig_retries += 1;
                        let typed = self.doc.char_at(self.cursor.saturating_sub(1)).unwrap_or(',');
                        self.signature_request(Some(typed));
                    }
                    return;
                }
                if let Pending::RenameFile { ticket, .. } = pending {
                    if self.renaming_is(ticket) {
                        self.rename_answered(Err(format!("{name}: {e}")));
                    }
                    return;
                }
                // The picker was closed.
                if pending == Pending::ProjectSymbols && !self.wants_symbols() {
                    return;
                }
                // Only say so when something asked for directly failed.
                if !matches!(
                    pending,
                    Pending::Completion { .. }
                        | Pending::SignatureHelp { .. }
                        | Pending::Import { .. }
                        | Pending::Shutdown
                ) {
                    self.error(format!("{name}: {e}"));
                }
                return;
            }
        };
        match pending {
            Pending::Initialize | Pending::Shutdown => {}
            Pending::Goto { what, beside } => {
                let places = lsp::locations(&value);
                match places.len() {
                    0 => self.info(format!("no {what} found")),
                    1 if beside => self.in_other_window(|ed| ed.jump_to(server, &places[0], enc)),
                    1 => self.jump_to(server, &places[0], enc),
                    _ => {
                        let title = format!("{}{}s", what[..1].to_uppercase(), &what[1..]);
                        self.location_menu(&title, server, places, beside)
                    }
                }
            }
            Pending::References => {
                let places = lsp::locations(&value);
                if places.is_empty() {
                    self.info("no references found");
                } else {
                    self.location_menu("References", server, places, false);
                }
            }
            Pending::Symbols { doc_id } => {
                let uri = self.current_uri().filter(|_| doc_id == self.doc.id);
                let Some(uri) = uri else { return };
                let mut found = lsp::symbols(&value, &uri);
                if found.is_empty() {
                    return self.info("no symbols in this file");
                }
                found.sort_by_key(|s| s.place.start);
                let title = format!("Symbols ({})", found.len());
                let (items, places, previews) = Self::symbol_items(found, false);
                let action = MenuAction::Symbols {
                    server,
                    places,
                    live: false,
                };
                let mut menu = Menu::new(title, Vec::new(), action);
                menu.filter = crate::api::Filter::Fuzzy;
                menu.preview = true;
                menu.set_items(items, previews, false);
                self.open_menu(menu);
            }
            Pending::ProjectSymbols => {
                if !self.wants_symbols() {
                    return;
                }
                let (items, found, previews) = Self::symbol_items(lsp::symbols(&value, ""), true);
                let Some(menu) = &mut self.ide.menu else { return };
                if let MenuAction::Symbols { places, .. } = &mut menu.action {
                    *places = found;
                    menu.set_items(items, previews, false);
                }
            }
            Pending::Hover => {
                let text = value.get("contents").map(lsp::markup).unwrap_or_default();
                if text.trim().is_empty() {
                    return self.info("no information here");
                }
                let lines = self.render_markdown(&text, self.popup_width());
                self.ide.popup = Some(Popup {
                    kind: PopupKind::Hover,
                    lines,
                    scroll: 0,
                });
            }
            Pending::Formatting { doc_id, version } => {
                if doc_id != self.doc.id || version != self.doc.version {
                    return self.error("the file changed while formatting; try again");
                }
                let edits = lsp::edits(&value);
                let new = lsp::apply_to_string(&self.doc.full_text(), &edits, enc);
                self.set_text_minimal(&new, &name);
            }
            Pending::Rename { seen } => match self.apply_workspace_edit(&value, enc, Some(&seen)) {
                Ok(done) => {
                    let s = |n: usize| if n == 1 { "" } else { "s" };
                    let text = format!(
                        "renamed: {} change{} in {} file{}",
                        done.edits,
                        s(done.edits),
                        done.files,
                        s(done.files)
                    );
                    match done.skipped_note() {
                        Some(note) => self.error(format!("{text}; {note}")),
                        None => self.info(text),
                    }
                }
                Err(e) => self.error(e),
            },
            Pending::CodeAction { seen } => {
                let actions: Vec<Value> = value
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|a| a.get("disabled").is_none())
                    .collect();
                if actions.is_empty() {
                    return self.info("no code actions here");
                }
                let items = actions
                    .iter()
                    .map(|a| {
                        let title = a.get("title").and_then(Value::as_str).unwrap_or("?").to_string();
                        let kind = a.get("kind").and_then(Value::as_str).unwrap_or("").to_string();
                        (title, kind)
                    })
                    .collect();
                self.open_menu(Menu::new(
                    "Code actions",
                    items,
                    MenuAction::CodeActions { server, actions, seen },
                ));
            }
            Pending::Completion { ticket } => self.on_completion(ticket, &value, enc),
            Pending::Import { doc_id, before } => self.on_import(doc_id, &before, &value, enc),
            Pending::RenameFile { ticket, seen } => {
                if self.renaming_is(ticket) {
                    let done = self.apply_workspace_edit(&value, enc, Some(&seen));
                    self.rename_answered(done);
                }
            }
            Pending::SignatureHelp { ticket } => {
                if ticket != self.ide.sig_ticket {
                    return;
                }
                match self.signature_lines(&value) {
                    Some(lines) => {
                        self.ide.popup = Some(Popup {
                            kind: PopupKind::Signature,
                            lines,
                            scroll: 0,
                        })
                    }
                    None => {
                        if self.ide.popup.as_ref().is_some_and(|p| p.kind == PopupKind::Signature) {
                            self.ide.popup = None;
                        }
                    }
                }
            }
        }
    }

    fn signature_lines(&self, v: &Value) -> Option<Vec<StyledLine>> {
        let sigs = v.get("signatures")?.as_array()?;
        let active = v.get("activeSignature").and_then(Value::as_u64).unwrap_or(0) as usize;
        let sig = sigs.get(active).or(sigs.first())?;
        let label = sig.get("label")?.as_str()?;
        let param_idx = sig
            .get("activeParameter")
            .or_else(|| v.get("activeParameter"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let base = self.popup_style();
        let hot = base.patch(self.theme.ui("signature.active"));
        let param = sig
            .get("parameters")
            .and_then(Value::as_array)
            .and_then(|p| p.get(param_idx));
        // The parameter is named by its text, or by UTF-16 offsets into the label.
        let span = param.and_then(|p| match p.get("label")? {
            Value::String(s) => label.find(s.as_str()).map(|i| (i, i + s.len())),
            Value::Array(a) => {
                let (s, e) = (a.first()?.as_u64()? as usize, a.get(1)?.as_u64()? as usize);
                let to_byte = |u: usize| {
                    let mut units = 0;
                    for (i, c) in label.char_indices() {
                        if units >= u {
                            return i;
                        }
                        units += c.len_utf16();
                    }
                    label.len()
                };
                Some((to_byte(s), to_byte(e)))
            }
            _ => None,
        });
        let first = match span {
            Some((s, e)) if s <= e && e <= label.len() => vec![
                (label[..s].to_string(), base),
                (label[s..e].to_string(), hot),
                (label[e..].to_string(), base),
            ],
            _ => vec![(label.to_string(), base)],
        };
        let width = self.popup_width();
        let mut lines = wrap(first, width);
        let doc = param
            .and_then(|p| p.get("documentation"))
            .or_else(|| sig.get("documentation"))
            .map(lsp::markup)
            .unwrap_or_default();
        if let Some(para) = doc.split("\n\n").next().filter(|p| !p.trim().is_empty()) {
            lines.extend(self.render_markdown(para, width));
        }
        Some(lines)
    }

    fn location_menu(&mut self, title: &str, server: usize, places: Vec<Location>, beside: bool) {
        let mut files: std::collections::HashMap<String, Vec<String>> = Default::default();
        let current = self.current_uri();
        let items = places
            .iter()
            .map(|l| {
                let path = lsp::uri_to_path(&l.uri).unwrap_or_default();
                let text = if Some(&l.uri) == current.as_ref() {
                    self.doc
                        .text
                        .get_line(l.start.0)
                        .map(|s| s.to_string())
                        .unwrap_or_default()
                } else {
                    let lines = files.entry(l.uri.clone()).or_insert_with(|| {
                        std::fs::read_to_string(&path)
                            .map(|s| s.lines().map(str::to_string).collect())
                            .unwrap_or_default()
                    });
                    lines.get(l.start.0).cloned().unwrap_or_default()
                };
                (
                    format!("{}:{}", rel_path(&path), l.start.0 + 1),
                    text.trim().to_string(),
                )
            })
            .collect();
        self.open_menu(Menu::new(
            format!("{title} ({})", places.len()),
            items,
            MenuAction::Locations { server, places, beside },
        ));
    }

    fn jump_to(&mut self, server: usize, loc: &Location, enc: PosEncoding) {
        let Some(path) = lsp::uri_to_path(&loc.uri) else {
            return self.error(format!("can't open {}", loc.uri));
        };
        self.leave_versions();
        self.push_jump();
        let here = self.doc.path.as_deref().map(lsp::path_to_uri);
        if here.as_deref() != Some(loc.uri.as_str()) {
            self.lsp.sent_by = Some(server);
            let there = self.switch_file(&path.display().to_string(), false);
            self.lsp.sent_by = None;
            if !there {
                return;
            }
        }
        let pos = self.doc.from_lsp_position(loc.start.0, loc.start.1, enc);
        self.set_cursor(pos);
    }

    /// Every open document and its version, for [`Editor::apply_workspace_edit`].
    pub(crate) fn versions(&self) -> lsp::Versions {
        let docs = std::iter::once(&self.doc).chain(self.parked.iter().map(|p| &p.doc));
        docs.map(|d| (d.id, d.version)).collect()
    }

    /// Whether edits to the open document `doc` are for a text it no longer
    /// has: it changed since `seen`, or the server names an older version.
    fn is_stale(&self, doc: &Document, edits: &lsp::FileEdits, seen: Option<&lsp::Versions>) -> bool {
        // One opened since then has what is on disk until it is changed.
        let then = |seen: &lsp::Versions| seen.iter().find(|(id, _)| *id == doc.id).map_or(0, |(_, v)| *v);
        if seen.is_some_and(|s| then(s) != doc.version) {
            return true;
        }
        let uri = doc.path.as_deref().map(lsp::path_to_uri).unwrap_or_default();
        let sent = self
            .lsp
            .running()
            .find_map(|s| s.open.get(&uri).filter(|(id, _)| *id == doc.id));
        matches!((edits.version, sent), (Some(v), Some((_, sent))) if v != *sent)
    }

    /// Applies a `WorkspaceEdit`: to open files as changes you can undo, to
    /// other files on disk. All of it or, with an error, nothing: every file's
    /// new text is worked out before the first is changed. `seen` is what the
    /// documents were when the server was asked.
    pub(crate) fn apply_workspace_edit(
        &mut self,
        edit: &Value,
        enc: PosEncoding,
        seen: Option<&lsp::Versions>,
    ) -> Result<Applied, String> {
        if self.sub_preview.is_some() {
            return Err("can't change files while a substitute is previewed".into());
        }
        // The versions sent are then those of the texts here.
        self.lsp_sync();
        let (files, skipped) = lsp::workspace_edit(edit);
        if skipped > 0 && files.is_empty() {
            return Err("the server wants to create, rename or delete files, which mmte can't do yet".into());
        }
        let mut open: Vec<(u64, String)> = Vec::new();
        let mut on_disk: Vec<DiskEdit> = Vec::new();
        let mut count = 0;
        for f in &files {
            count += f.edits.len();
            let path = lsp::uri_to_path(&f.uri).ok_or_else(|| format!("can't edit {}", f.uri))?;
            if let Some(doc) = self.open_doc(&path) {
                if self.is_stale(doc, f, seen) {
                    let name = rel_path(&path);
                    return Err(format!(
                        "{name} changed since the server was asked; nothing was changed"
                    ));
                }
                // A file can come twice: the second edits are for what the first made.
                match open.iter_mut().find(|(id, _)| *id == doc.id) {
                    Some((_, text)) => *text = lsp::apply_to_string(text, &f.edits, enc),
                    None => open.push((doc.id, lsp::apply_to_string(&doc.full_text(), &f.edits, enc))),
                }
                continue;
            }
            let i = match on_disk.iter().position(|d| d.path == path) {
                Some(i) => i,
                None => {
                    let old = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                    let new = old.clone();
                    on_disk.push(DiskEdit { path, old, new });
                    on_disk.len() - 1
                }
            };
            let d = &mut on_disk[i];
            d.new = lsp::apply_to_string(&d.new, &f.edits, enc);
            // Servers send new lines with LF.
            if crate::document::is_crlf(&d.old) {
                d.new = d.new.replace("\r\n", "\n").replace('\n', "\r\n");
            }
        }
        let applied = Applied {
            edits: count,
            files: open.len() + on_disk.len(),
            open: open.len(),
            skipped,
        };
        self.change_files(open, &on_disk)?;
        Ok(applied)
    }

    /// Gives open documents, by id, and files on disk new texts: all of them or, with
    /// an error, none.
    pub(crate) fn change_files(&mut self, open: Vec<(u64, String)>, on_disk: &[DiskEdit]) -> Result<(), String> {
        // Files on disk first, as only these can fail.
        write_all_or_none(on_disk, self.state_dir.as_deref())?;
        for (id, new) in open {
            if self.doc.id == id {
                self.doc.commit();
                self.doc.begin(self.cursor);
                let mut cursor = self.cursor;
                replace_minimal(&mut self.doc, &new, &mut cursor);
                self.doc.commit();
                self.set_cursor(cursor);
            } else if let Some(p) = self.parked.iter_mut().find(|p| p.doc.id == id) {
                p.doc.begin(p.cursor);
                replace_minimal(&mut p.doc, &new, &mut p.cursor);
                p.doc.commit();
            }
        }
        Ok(())
    }

    // ---- popups and menus -------------------------------------------------------

    pub(crate) fn popup_style(&self) -> Style {
        self.theme.base.patch(self.theme.ui("popup"))
    }

    pub(crate) fn popup_width(&self) -> usize {
        match self.view.width {
            0 => POPUP_WIDTH, // not drawn yet
            w => POPUP_WIDTH.min(w.saturating_sub(4)).max(20),
        }
    }

    /// Markdown as styled lines, highlighted with the markdown grammar when it's
    /// installed. Code fence lines are left out; their contents stay.
    pub(crate) fn render_markdown(&self, text: &str, width: usize) -> Vec<StyledLine> {
        let base = self.popup_style();
        let mut doc = Document::empty();
        let text = text.replace("\r\n", "\n");
        doc.insert(0, text.trim_end());
        let n = doc.len_lines();
        let highlights = self.runtime.clone().and_then(|rt| {
            let g = rt.grammar("markdown").ok()?;
            let mut syn = crate::syntax::Syntax::new(g, &mut doc).ok()?;
            syn.highlights(&mut doc, 0, n, &rt, &self.theme, self.theme_gen)
        });
        let code = base.patch(self.theme.syntax("markup.raw.block").unwrap_or_default());
        let mut out: Vec<StyledLine> = Vec::new();
        let mut in_fence = false;
        for i in 0..n {
            let line: String = doc.text.line(i).chars().filter(|c| *c != '\n').collect();
            let trimmed = line.trim_start();
            if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                in_fence = !in_fence;
                continue;
            }
            if line.trim().is_empty() && out.last().is_none_or(|l| l.is_empty()) {
                continue; // no leading or doubled blank lines
            }
            let hidden = if in_fence { Vec::new() } else { hidden_markup(&line) };
            let mut runs: StyledLine = Vec::new();
            for (col, c) in line.chars().enumerate() {
                if hidden.get(col).copied().unwrap_or(false) {
                    continue;
                }
                let style = match &highlights {
                    Some(h) => base.patch(h.get(i, col)),
                    None if in_fence => code,
                    None => base,
                };
                match runs.last_mut() {
                    Some((s, st)) if *st == style => s.push(c),
                    _ => runs.push((c.to_string(), style)),
                }
            }
            if line.trim().is_empty() {
                out.push(Vec::new());
            } else {
                out.extend(wrap(runs, width));
            }
        }
        while out.last().is_some_and(|l| l.is_empty()) {
            out.pop();
        }
        out
    }

    pub(crate) fn close_popups(&mut self) {
        self.ide.popup = None;
        self.close_menu();
        self.ide.completion = None;
    }

    /// Shows `menu`, closing any open one first.
    pub(crate) fn open_menu(&mut self, menu: Menu) {
        self.close_menu();
        self.ide.menu = Some(menu);
    }

    /// Closes the open menu without a choice. Every way a menu closes, other
    /// than a choice, comes through here, so a plugin's picker hears `Closed`.
    pub(crate) fn close_menu(&mut self) {
        self.ide.files.queued = None;
        self.ide.query_due = None;
        self.ide.grep.stop();
        self.ide.loader.clear();
        self.ide.preview = None;
        if let Some(Menu {
            action: MenuAction::Plugin { index, id, .. },
            ..
        }) = self.ide.menu.take()
        {
            self.plugin_picker_event(index, id, crate::plugins::PickerMsg::Closed);
        }
    }

    /// Keys while a hover or diagnostics popup shows: Esc closes it, Ctrl-d and
    /// Ctrl-u scroll it, and any other key closes it and goes through.
    pub(crate) fn popup_key(&mut self, c: char) -> bool {
        let Some(p) = &mut self.ide.popup else { return false };
        if p.kind == PopupKind::Signature {
            if !matches!(self.mode, Mode::Insert | Mode::Replace) || c == keys::ESC {
                self.ide.popup = None;
            }
            return false;
        }
        match c {
            keys::ESC => {
                self.ide.popup = None;
                true
            }
            c if c == ctrl('d') => {
                p.scroll = (p.scroll + 10).min(p.lines.len().saturating_sub(1));
                true
            }
            c if c == ctrl('u') => {
                p.scroll = p.scroll.saturating_sub(10);
                true
            }
            _ => {
                self.ide.popup = None;
                false
            }
        }
    }

    /// Takes the open menu and acts on its selected item; plugin pickers get
    /// `action`, the others only open.
    pub(crate) fn choose_with(&mut self, action: &str) {
        let Some(menu) = self.ide.menu.take() else { return };
        let Some(i) = menu.current() else {
            self.ide.menu = Some(menu);
            return;
        };
        self.ide.query_due = None;
        self.ide.grep.stop();
        self.ide.loader.clear();
        self.ide.preview = None;
        if i != 0 {
            match &menu.action {
                MenuAction::Discard { target, .. }
                | MenuAction::Git { target, .. }
                | MenuAction::Behind { target, .. }
                    if !self.check_git_target(target) =>
                {
                    return;
                }
                _ => {}
            }
        }
        let chosen = menu.chosen();
        match menu.action {
            MenuAction::Plugin { index, id, .. } => {
                let msg = crate::plugins::PickerMsg::Chosen(chosen, action.to_string());
                self.plugin_picker_event(index, id, msg);
            }
            MenuAction::Unsaved { quit } => self.answer_unsaved(quit, i),
            MenuAction::Running { restart } if i == 1 => self.quit_editor(restart),
            MenuAction::Running { .. } => {}
            MenuAction::CloseAgent { id } => {
                // It may have ended by itself meanwhile.
                if let Some(tab) = self.agent.find(id).filter(|_| i == 1) {
                    self.remove_agent(tab);
                }
            }
            MenuAction::Sessions { list } => self.switch_session(&list[i]),
            MenuAction::Themes { names } => self.choose_theme(&names[i]),
            MenuAction::Views { views } => self.click_view(views[i]),
            MenuAction::DeleteSession { info } if i == 1 => self.delete_session(&info, true),
            MenuAction::DeleteSession { .. } => {}
            MenuAction::Trash { path } if i == 1 => self.trash(&path),
            MenuAction::Trash { .. } => {}
            MenuAction::Replace { query, new, count } if i == 1 => self.replace_found(&query, &new, count),
            MenuAction::Replace { .. } => {}
            MenuAction::Discard { change, .. } if i == 1 => self.discard(change),
            MenuAction::Discard { .. } => {}
            MenuAction::Git { what, .. } if i == 1 => self.do_git(what),
            MenuAction::Git { .. } => {}
            MenuAction::Behind { pull, force, .. } => match i {
                1 => self.do_git(pull),
                2 => self.do_git(force),
                _ => {}
            },
            MenuAction::Buffers { ids } => {
                self.switch_buffer(ids[i], false);
            }
            MenuAction::Files { paths } => {
                self.open_files(chosen.into_iter().map(|c| paths[c].clone()).collect());
            }
            MenuAction::Grep { hits, .. } => {
                if self.focused_pane().is_some() {
                    self.focus = crate::explorer::Focus::Editor;
                }
                let (path, line, col) = &hits[i];
                self.open_at(path, *line, *col);
            }
            MenuAction::Locations { server, places, beside } => {
                let enc = self.lsp.get(server).map_or(PosEncoding::Utf16, |s| s.encoding);
                if beside {
                    self.in_other_window(|ed| ed.jump_to(server, &places[i], enc));
                } else {
                    self.jump_to(server, &places[i], enc);
                }
            }
            MenuAction::Symbols { server, places, .. } => {
                let enc = self.lsp.get(server).map_or(PosEncoding::Utf16, |s| s.encoding);
                self.jump_to(server, &places[i], enc);
            }
            MenuAction::Problems { places } => {
                let (server, place) = &places[i];
                let enc = self.lsp.get(*server).map_or(PosEncoding::Utf16, |s| s.encoding);
                self.jump_to(*server, place, enc);
            }
            MenuAction::CodeActions { server, actions, seen } => {
                let a = &actions[i];
                let enc = self.lsp.get(server).map_or(PosEncoding::Utf16, |s| s.encoding);
                if let Some(edit) = a.get("edit") {
                    match self.apply_workspace_edit(edit, enc, Some(&seen)) {
                        Ok(done) => {
                            if let Some(note) = done.skipped_note() {
                                self.error(note);
                            }
                        }
                        Err(e) => return self.error(e),
                    }
                    self.lsp_sync();
                }
                // A Command, or a CodeAction carrying one.
                let command = match a.get("command") {
                    Some(Value::String(_)) => Some(a.clone()),
                    Some(c @ Value::Object(_)) => Some(c.clone()),
                    _ => None,
                };
                if let (Some(cmd), Some(s)) = (command, self.lsp.get(server)) {
                    let params = json!({
                        "command": cmd.get("command").cloned().unwrap_or(Value::Null),
                        "arguments": cmd.get("arguments").cloned().unwrap_or(json!([])),
                    });
                    s.request("workspace/executeCommand", params, Pending::Shutdown);
                }
            }
        }
    }

    // ---- completion -------------------------------------------------------------

    /// Completion keys: Tab and Shift-Tab
    /// move, Enter accepts, Ctrl-e hides, Ctrl-Space shows (or toggles the docs).
    /// Returns whether the key was used.
    pub(crate) fn completion_key(&mut self, c: char) -> bool {
        let shown = self.ide.completion.as_ref().is_some_and(|m| !m.shown.is_empty());
        match c {
            '\0' if shown => {
                let m = self.ide.completion.as_mut().expect("shown");
                m.docs = !m.docs;
                true
            }
            '\0' if self.opts.autocomplete || self.ide.server.is_some() => {
                self.open_completion(None, true);
                true
            }
            keys::TAB | keys::S_TAB if shown => {
                let m = self.ide.completion.as_mut().expect("shown");
                let n = m.shown.len();
                m.selected = if c == keys::TAB {
                    (m.selected + 1) % n
                } else {
                    (m.selected + n - 1) % n
                };
                m.moved = true;
                true
            }
            keys::ENTER if shown => {
                self.accept_completion();
                true
            }
            c if c == ctrl('e') && self.ide.completion.is_some() => {
                self.ide.completion = None;
                true
            }
            _ => false,
        }
    }

    /// After a key typed in Insert mode: open, narrow or close the completion
    /// menu, and ask for signature help after `(` or `,`.
    pub(crate) fn after_insert_key(&mut self, c: char) {
        if self.mode != Mode::Insert {
            self.ide.completion = None;
            return;
        }
        let before = self.text_before_cursor(64);
        let server_triggers = self
            .ide
            .server
            .and_then(|id| self.lsp.get(id))
            .filter(|s| s.ready)
            .map(|s| {
                (
                    s.trigger_chars("completionProvider"),
                    s.trigger_chars("signatureHelpProvider"),
                )
            });
        let (comp_triggers, sig_triggers) = server_triggers.unwrap_or_default();

        // Signature help: on its trigger chars, and on `)` to close it.
        let sig_open = self.ide.popup.as_ref().is_some_and(|p| p.kind == PopupKind::Signature);
        if (sig_triggers.iter().any(|t| t.ends_with(c)) && c != ' ') || (c == ')' && sig_open) {
            self.signature_help(Some(c));
        }

        let auto = self.opts.autocomplete;
        let triggered = comp_triggers
            .iter()
            .find(|t| !t.is_empty() && before.ends_with(t.as_str()))
            .cloned();
        let word_start = self.word_start();
        match c {
            _ if triggered.is_some() && c != keys::BS => self.open_completion(triggered, false),
            '/' if auto && self.path_token().is_some() => self.open_completion(None, false),
            c if is_word(c) => {
                let same = self
                    .ide
                    .completion
                    .as_ref()
                    .is_some_and(|m| m.start == word_start || m.start == self.cursor - 1);
                if same {
                    self.refilter(true);
                } else if auto || self.ide.server.is_some() {
                    self.open_completion(None, false);
                }
            }
            keys::BS => match &self.ide.completion {
                Some(m) if self.cursor > m.start => self.refilter(true),
                _ => self.ide.completion = None,
            },
            _ => self.ide.completion = None,
        }
    }

    fn text_before_cursor(&self, max: usize) -> String {
        let start = self.doc.line_start(self.line()).max(self.cursor.saturating_sub(max));
        self.doc.text.slice(start..self.cursor).to_string()
    }

    fn word_start(&self) -> usize {
        let ls = self.doc.line_start(self.line());
        let mut s = self.cursor;
        while s > ls && self.doc.char_at(s - 1).is_some_and(is_word) {
            s -= 1;
        }
        s
    }

    /// The path being typed before the cursor, when it has a `/` in it.
    fn path_token(&self) -> Option<String> {
        let before = self.text_before_cursor(256);
        let token: String = before
            .chars()
            .rev()
            .take_while(|c| !c.is_whitespace() && !"\"'`()[]{}<>,;=".contains(*c))
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        token.contains('/').then_some(token)
    }

    fn open_completion(&mut self, trigger: Option<String>, manual: bool) {
        let start = if trigger.is_some() {
            self.cursor
        } else {
            self.word_start()
        };
        if !manual && trigger.is_none() && self.cursor == start && self.path_token().is_none() {
            self.ide.completion = None;
            return;
        }
        let mut items = Vec::new();
        if self.opts.autocomplete || manual {
            items.extend(self.path_items());
            if trigger.is_none() {
                items.extend(self.buffer_items(start));
            }
        }
        self.ide.completion = Some(Completion {
            start,
            items,
            shown: Vec::new(),
            selected: 0,
            moved: false,
            docs: true,
            docs_cache: None,
            ticket: 0,
            waiting: false,
            retries: 0,
            incomplete: false,
            req_cursor: self.cursor,
            req_pos: (0, 0),
            req_query: String::new(),
        });
        self.request_completion(trigger);
        self.refilter(false);
    }

    fn request_completion(&mut self, trigger: Option<String>) {
        self.lsp_sync();
        let Ok(id) = self.ready_server("completionProvider", "completion") else {
            return;
        };
        let Some(mut params) = self.cursor_params(id) else {
            return;
        };
        params["context"] = match &trigger {
            Some(t) => json!({"triggerKind": 2, "triggerCharacter": t}),
            None => json!({"triggerKind": 1}),
        };
        self.ide.ticket += 1;
        let ticket = self.ide.ticket;
        let enc = self.lsp.get(id).map_or(PosEncoding::Utf16, |s| s.encoding);
        let req_pos = self.doc.lsp_position(self.cursor, enc);
        let query = self.query();
        if let Some(m) = &mut self.ide.completion {
            m.ticket = ticket;
            m.waiting = true;
            m.req_cursor = self.cursor;
            m.req_pos = req_pos;
            m.req_query = query;
        }
        if let Some(s) = self.lsp.get(id) {
            s.cancel_like(|p| matches!(p, Pending::Completion { .. }));
            s.request("textDocument/completion", params, Pending::Completion { ticket });
        }
    }

    fn query(&self) -> String {
        match &self.ide.completion {
            Some(m) if m.start <= self.cursor => self.doc.text.slice(m.start..self.cursor).to_string(),
            _ => String::new(),
        }
    }

    fn on_completion(&mut self, ticket: u64, value: &Value, enc: PosEncoding) {
        let cursor = self.cursor;
        let line = self.line();
        let Some(m) = &mut self.ide.completion else { return };
        if m.ticket != ticket || cursor < m.req_cursor || self.doc.line_of(m.req_cursor) != line {
            return; // a newer request went out, or the cursor left
        }
        m.waiting = false;
        let (list, incomplete) = match value {
            Value::Array(a) => (a.clone(), false),
            Value::Object(o) => (
                o.get("items").and_then(Value::as_array).cloned().unwrap_or_default(),
                o.get("isIncomplete").and_then(Value::as_bool).unwrap_or(false),
            ),
            _ => (Vec::new(), false),
        };
        m.incomplete = incomplete;
        // Remember the chosen item by name: the list is about to change under it.
        let keep = m.shown.get(m.selected).map(|i| m.items[*i].label.clone());
        let (req_cursor, req_pos) = (m.req_cursor, m.req_pos);
        let typed_since = cursor - req_cursor;
        let caps = self
            .ide
            .server
            .and_then(|id| self.lsp.servers.get(id)?.as_ref())
            .map(|s| &s.caps);
        // Some say no and still leave edits out of an item, which then has `data` to ask with.
        let resolves = caps.and_then(|c| c.pointer("/completionProvider/resolveProvider")) == Some(&Value::Bool(true));
        let doc = &self.doc;
        let parsed: Vec<CompItem> = list
            .iter()
            .filter_map(|it| {
                let label = it.get("label")?.as_str()?.to_string();
                let snippet = it.get("insertTextFormat").and_then(Value::as_u64) == Some(2);
                let te = it.get("textEdit");
                let mut text = te
                    .and_then(|t| t.get("newText"))
                    .or_else(|| it.get("insertText"))
                    .and_then(Value::as_str)
                    .unwrap_or(&label)
                    .to_string();
                if snippet {
                    text = strip_snippet(&text);
                }
                let (edit_start, after) = match te.and_then(|t| t.get("range").or_else(|| t.get("insert"))) {
                    Some(r) => {
                        let (s, e) = lsp::range(r)?;
                        let start = doc.from_lsp_position(s.0, s.1, enc);
                        // The range was for the text at request time; chars typed
                        // since are inside it, and anything past the request
                        // position is after the cursor now.
                        let after = if e.0 == req_pos.0 {
                            e.1.saturating_sub(req_pos.1)
                        } else {
                            0
                        };
                        (Some(start.min(req_cursor)), after.saturating_sub(0))
                    }
                    None => (None, 0),
                };
                let detail = it
                    .get("labelDetails")
                    .and_then(|d| d.get("description").or_else(|| d.get("detail")))
                    .or_else(|| it.get("detail"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_string();
                let deprecated = it.get("deprecated").and_then(Value::as_bool).unwrap_or(false)
                    || it
                        .get("tags")
                        .and_then(Value::as_array)
                        .is_some_and(|t| t.iter().any(|x| x == 1));
                let mut documentation = it.get("documentation").map(lsp::markup).unwrap_or_default();
                if let Some(d) = it.get("detail").and_then(Value::as_str).filter(|d| !d.is_empty()) {
                    let lang = self.language.as_deref().unwrap_or("");
                    documentation = format!("```{lang}\n{d}\n```\n\n{documentation}");
                }
                Some(CompItem {
                    filter: it
                        .get("filterText")
                        .and_then(Value::as_str)
                        .unwrap_or(&label)
                        .to_string(),
                    sort: it.get("sortText").and_then(Value::as_str).unwrap_or(&label).to_string(),
                    kind: kind_name(it.get("kind").and_then(Value::as_u64).unwrap_or(0)),
                    label,
                    detail,
                    documentation,
                    deprecated,
                    source: Source::Lsp,
                    text,
                    edit_start,
                    after,
                    additional: it.get("additionalTextEdits").map(lsp::edits).unwrap_or_default(),
                    unresolved: ((resolves || it.get("data").is_some()) && it.get("additionalTextEdits").is_none())
                        .then(|| it.clone()),
                    encoding: enc,
                })
            })
            .collect();
        let _ = typed_since;
        let m = self.ide.completion.as_mut().expect("checked");
        m.items.retain(|i| i.source != Source::Lsp);
        // Buffer words the server also offers would show twice.
        let labels: std::collections::HashSet<&str> = parsed.iter().map(|i| i.label.as_str()).collect();
        m.items
            .retain(|i| i.source != Source::Buffer || !labels.contains(i.label.as_str()));
        m.items.extend(parsed);
        m.docs_cache = None;
        m.shown = keep
            .and_then(|label| m.items.iter().position(|i| i.label == label))
            .into_iter()
            .collect();
        m.selected = 0;
        // An incomplete list for a shorter query: ask for the rest now.
        let stale = incomplete && self.doc.text.slice(m.start..cursor) != m.req_query.as_str();
        self.refilter(false);
        if stale && self.ide.completion.as_ref().is_some_and(|m| !m.waiting) {
            self.request_completion(None);
        }
    }

    /// Narrows the menu to what is typed now. `typed` is set when a key changed the
    /// query, so an incomplete list from the server is asked for again.
    fn refilter(&mut self, typed: bool) {
        let query = self.query();
        let Some(m) = &mut self.ide.completion else { return };
        let pattern: Vec<_> = query.chars().collect();
        let mut scored: Vec<(i64, usize)> = m
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, it)| {
                let s = score_chars(&pattern, &it.filter)?;
                // Don't offer the word being typed back as its own completion.
                if it.source == Source::Buffer && it.label == query {
                    return None;
                }
                Some((s - if it.deprecated { 5 } else { 0 }, i))
            })
            .collect();
        // Include the original order so ties at the cutoff match a stable sort.
        let rank = |a: &(i64, usize), b: &(i64, usize)| {
            let (x, y) = (&m.items[a.1], &m.items[b.1]);
            b.0.cmp(&a.0)
                .then(x.source.cmp(&y.source))
                .then_with(|| x.sort.cmp(&y.sort))
                .then_with(|| x.label.len().cmp(&y.label.len()))
                .then(a.1.cmp(&b.1))
        };
        if scored.len() > 200 {
            scored.select_nth_unstable_by(200, rank);
            scored.truncate(200);
        }
        scored.sort_unstable_by(rank);
        // Typing starts over at the best match; otherwise a chosen item stays chosen.
        let keep = m
            .shown
            .get(m.selected)
            .map(|i| m.items[*i].label.clone())
            .filter(|_| m.moved && !typed);
        m.shown = scored.into_iter().map(|(_, i)| i).collect();
        m.selected = keep
            .and_then(|label| m.shown.iter().position(|i| m.items[*i].label == label))
            .unwrap_or(0);
        if typed {
            m.moved = false;
        }
        m.docs_cache = None;
        let again = typed && m.incomplete && !m.waiting && m.req_query != query;
        if m.shown.is_empty() && !m.waiting && !again {
            self.ide.completion = None;
        }
        if again {
            self.request_completion(None);
        }
    }

    fn buffer_items(&self, start: usize) -> Vec<CompItem> {
        let line = self.line();
        let (from, to) = (line.saturating_sub(3000), (line + 3000).min(self.last_line()));
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        let typing = self.doc.text.slice(start..self.cursor).to_string();
        // A word with a cursor in it or at its end is one being typed.
        let mut cursors: Vec<usize> = self.doc.carets.iter().map(|p| p.at[0]).collect();
        cursors.push(self.cursor);
        cursors.sort_unstable();
        for l in from..=to {
            let line = self.doc.text.line(l);
            let text = std::borrow::Cow::<str>::from(line);
            let mut next = self.doc.line_start(l);
            for w in text.split(|c: char| !is_word(c)) {
                let (at, len) = (next, w.chars().count());
                next += len + 1;
                let after = cursors.partition_point(|c| *c < at);
                if cursors.get(after).is_some_and(|c| *c <= at + len) {
                    continue;
                }
                if len < 3 || w == typing || w.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                    continue;
                }
                if !seen.contains(w) {
                    seen.insert(w.to_string());
                    out.push(CompItem {
                        label: w.to_string(),
                        detail: String::new(),
                        kind: "buffer",
                        documentation: String::new(),
                        deprecated: false,
                        source: Source::Buffer,
                        filter: w.to_string(),
                        sort: w.to_string(),
                        text: w.to_string(),
                        edit_start: None,
                        after: 0,
                        additional: Vec::new(),
                        unresolved: None,
                        encoding: PosEncoding::Utf8,
                    });
                    if out.len() >= 5000 {
                        return out;
                    }
                }
            }
        }
        out
    }

    fn path_items(&self) -> Vec<CompItem> {
        let Some(token) = self.path_token() else {
            return Vec::new();
        };
        let (dir, _) = token.rsplit_once('/').expect("has a slash");
        let dir = if dir.is_empty() && token.starts_with('/') {
            "/"
        } else {
            dir
        };
        let dir = crate::languages::expand_home(&format!("{dir}/"));
        let base = self
            .doc
            .path
            .as_deref()
            .and_then(Path::parent)
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        let full = if Path::new(&dir).is_absolute() {
            PathBuf::from(&dir)
        } else {
            base.join(&dir)
        };
        let Ok(entries) = std::fs::read_dir(full) else {
            return Vec::new();
        };
        let name_start = self.cursor - token.rsplit('/').next().unwrap_or("").chars().count();
        entries
            .flatten()
            .take(500)
            .map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
                let label = if is_dir { format!("{name}/") } else { name.clone() };
                CompItem {
                    detail: String::new(),
                    kind: if is_dir { "folder" } else { "file" },
                    documentation: String::new(),
                    deprecated: false,
                    source: Source::Path,
                    filter: name.clone(),
                    sort: name.clone(),
                    text: name,
                    edit_start: Some(name_start),
                    after: 0,
                    additional: Vec::new(),
                    unresolved: None,
                    encoding: PosEncoding::Utf8,
                    label,
                }
            })
            .collect()
    }

    pub(crate) fn accept_completion(&mut self) {
        let Some(m) = self.ide.completion.take() else { return };
        let Some(item) = m.shown.get(m.selected).and_then(|i| m.items.get(*i)).cloned() else {
            return;
        };
        if let Some(raw) = &item.unresolved {
            // Asked before the text changes: the answer is about the text as it is now.
            self.lsp_sync();
            let (doc_id, before) = (self.doc.id, self.doc.text.clone());
            if let Some(s) = self.ide.server.and_then(|id| self.lsp.get(id)) {
                s.request(
                    "completionItem/resolve",
                    raw.clone(),
                    Pending::Import { doc_id, before },
                );
            }
        }
        let line_end = self.line_end(self.line());
        let start = item.edit_start.unwrap_or(m.start).min(self.cursor);
        let end = (self.cursor + item.after).min(line_end);
        // `.` replays typed keys, so the accepted text goes in as keys too.
        if let Some(s) = &mut self.insert {
            s.keys.extend(std::iter::repeat_n(keys::BS, self.cursor - start));
            s.keys.extend(std::iter::repeat_n(keys::DEL, end - self.cursor));
            s.keys.push_str(&item.text);
        }
        self.doc.remove(start, end);
        self.doc.insert(start, &item.text);
        self.cursor = start + item.text.chars().count();
        // Additional edits (an import at the top) are relative to the text before;
        // apply them back to front, keeping the cursor where it is.
        if !item.additional.is_empty() {
            edit_around(&mut self.doc, &mut self.cursor, &item.additional, item.encoding);
        }
        self.want_col = self.display_col(self.line(), self.col());
        self.auto_indent_line = None;
    }

    /// Adds what the server says an accepted completion also needs, if the text up to
    /// there is still what it was.
    fn on_import(&mut self, doc_id: u64, before: &ropey::Rope, value: &Value, enc: PosEncoding) {
        let edits = value.get("additionalTextEdits").map(lsp::edits).unwrap_or_default();
        if edits.is_empty() {
            return;
        }
        let here = self.doc.id == doc_id;
        let busy = here && (self.sub_preview.is_some() || self.confirm.is_some());
        let (doc, cursor) = if here {
            (&mut self.doc, &mut self.cursor)
        } else {
            match self.parked.iter_mut().find(|p| p.doc.id == doc_id) {
                Some(p) => (&mut p.doc, &mut p.cursor),
                None => return,
            }
        };
        let same = before.chars().zip(doc.text.chars()).take_while(|(a, b)| a == b).count();
        let fits = |e: &lsp::Edit| doc.from_lsp_position(e.end.0, e.end.1, enc) <= same;
        if busy || !edits.iter().all(fits) {
            return self.error("the import wasn't added: the text around it changed since");
        }
        // While typing it belongs to the step that is open.
        let typing = doc.step_open();
        let (old_cursor, old_len) = (*cursor, doc.text.len_chars());
        doc.begin(*cursor);
        edit_around(doc, cursor, &edits, enc);
        if !typing {
            doc.commit();
        }
        if here {
            let moved = |at: usize| (at + self.doc.text.len_chars()).saturating_sub(old_len);
            if self.cursor != old_cursor {
                // These come after the edits, as the cursor does.
                self.anchor = moved(self.anchor);
                if let Some(s) = &mut self.insert {
                    s.start = moved(s.start);
                }
            }
            // Its places are for the text before.
            self.ide.completion = None;
        }
    }

    /// The selected completion's documentation, rendered for a pane `width` wide.
    pub fn completion_docs(&mut self, width: usize) -> Option<Vec<StyledLine>> {
        let m = self.ide.completion.as_ref()?;
        if !m.docs {
            return None;
        }
        let idx = *m.shown.get(m.selected)?;
        if let Some((i, w, lines)) = &m.docs_cache {
            if *i == idx && *w == width {
                return Some(lines.clone()).filter(|l| !l.is_empty());
            }
        }
        let text = m.items[idx].documentation.clone();
        let lines = if text.trim().is_empty() {
            Vec::new()
        } else {
            self.render_markdown(&text, width)
        };
        let m = self.ide.completion.as_mut()?;
        m.docs_cache = Some((idx, width, lines.clone()));
        Some(lines).filter(|l| !l.is_empty())
    }

    /// For the status line: the server's progress or state, when there's any.
    pub fn lsp_status(&self) -> Option<String> {
        if self.lsp.trust.restricted.is_some() {
            return Some("Restricted workspace".into());
        }
        let id = self.ide.server?;
        self.lsp.servers.get(id)?.as_ref()?.status()
    }

    /// `:lsp`, `:lsp restart`, `:lsp stop`.
    pub(crate) fn lsp_command(&mut self, arg: &str) {
        match arg.trim() {
            "" | "info" => {
                let list = self.lsp.describe();
                let none = self.lsp.trust.restricted.is_some() || self.lsp.no_folder || self.zsh_only();
                if none || self.ide.server_wanted {
                    self.info(self.no_server());
                } else if self.ide.server_failed {
                    self.error(format!(
                        "{} language server failed; :lsp restart retries it",
                        self.language.as_deref().unwrap_or("current")
                    ));
                } else if list.is_empty() {
                    self.info("no language servers running");
                } else {
                    self.info(list.join(" | "));
                }
            }
            "trust" => {
                if let Some(root) = self.lsp.trust.restricted.clone() {
                    self.lsp.trust.ask_again(&root);
                    self.lsp_attach();
                } else {
                    self.info("No restricted workspace for the current file");
                }
            }
            "restrict" => {
                let root = self.lsp.trust.restricted.clone().or_else(|| {
                    let lang = self.runtime.as_ref()?.languages.get(self.language.as_deref()?)?;
                    self.lsp
                        .document_scope(lang, self.doc.path.as_deref()?, self.ide.server)
                });
                if let Some(root) = root {
                    let result = self.lsp.trust.deny(&root);
                    self.lsp.origins.remove(&self.doc.id);
                    self.lsp.restart();
                    self.ide.problems.clear();
                    for doc in std::iter::once(&mut self.doc).chain(self.parked.iter_mut().map(|p| &mut p.doc)) {
                        doc.lsp_encoding = None;
                        doc.diagnostics.clear();
                    }
                    self.close_popups();
                    self.lsp_attach();
                    if let Err(e) = result {
                        self.error(format!("could not remove saved trust: {e}"));
                    } else {
                        self.info("Restricted workspace: language servers stopped");
                    }
                } else {
                    self.info("No active language server workspace");
                }
            }
            "restart" => {
                self.lsp.restart();
                self.ide.problems.clear();
                for doc in std::iter::once(&mut self.doc).chain(self.parked.iter_mut().map(|p| &mut p.doc)) {
                    doc.lsp_encoding = None;
                    doc.diagnostics.clear();
                }
                self.close_popups();
                self.lsp_attach();
                if self.ide.server.is_some() {
                    self.info("language server restarted");
                }
            }
            "stop" => {
                self.lsp.shutdown_all();
                self.ide.problems.clear();
                self.ide.server = None;
                self.ide.server_wanted = false;
                self.ide.server_failed = false;
                for doc in std::iter::once(&mut self.doc).chain(self.parked.iter_mut().map(|p| &mut p.doc)) {
                    doc.lsp_encoding = None;
                    doc.diagnostics.clear();
                }
                self.close_popups();
                self.info("language servers stopped");
            }
            other => self.error(format!(
                "unknown :lsp command {other:?} (info, restart, stop, trust, restrict)"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A rename or `:Replace` in many files doesn't write over what changed meanwhile,
    /// also when it puts the files before that back.
    #[test]
    fn many_files_or_none() {
        let dir = std::env::temp_dir().join(format!("mmte-ide-{}-many", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let edit = |name: &str| DiskEdit {
            path: dir.join(name),
            old: "old".into(),
            new: "new".into(),
        };
        let files = [edit("a"), edit("b")];
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        std::fs::write(dir.join("a"), "old").unwrap();
        std::fs::write(dir.join("b"), "theirs").unwrap();
        let e = write_all_or_none(&files, Some(&dir)).unwrap_err();
        assert!(
            e.contains("changed on disk") && e.contains("nothing was changed"),
            "{e}"
        );
        assert_eq!((read("a").as_str(), read("b").as_str()), ("old", "theirs"));
        std::fs::write(dir.join("b"), "old").unwrap();
        write_all_or_none(&files, Some(&dir)).unwrap();
        assert_eq!((read("a").as_str(), read("b").as_str()), ("new", "new"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_late_conflict_rolls_back_only_our_own_changes() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("mmte-rollback-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a");
        fs::write(&file, "old").unwrap();
        // Two paths for one file pass preflight. The first write makes
        // the second stale, exercising rollback after publication.
        let link = dir.join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let files = [file.clone(), link.clone()].map(|path| DiskEdit {
            path,
            old: "old".into(),
            new: "new".into(),
        });
        let error = write_all_or_none(&files, Some(&dir)).unwrap_err();
        assert!(error.contains("restored"), "{error}");
        assert_eq!(fs::read(&file).unwrap(), b"old");
        assert_eq!(fs::read(&link).unwrap(), b"old");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn preflight_and_recovery_protect_all_targets() {
        use std::fs;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = std::env::temp_dir().join(format!("mmte-preflight-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let files = ["a", "b"].map(|name| DiskEdit {
            path: dir.join(name),
            old: "old".into(),
            new: "new".into(),
        });
        for f in &files {
            fs::write(&f.path, &f.old).unwrap();
        }
        let before = fs::metadata(&files[0].path).unwrap().ino();
        fs::set_permissions(&files[1].path, fs::Permissions::from_mode(0o444)).unwrap();
        let error = write_all_or_none(&files, Some(&dir)).unwrap_err();
        assert!(error.contains("read-only"));
        assert_eq!(before, fs::metadata(&files[0].path).unwrap().ino());
        for f in &files {
            assert_eq!(fs::read(&f.path).unwrap(), b"old");
        }
        let plan = recovery_plan(&files, &dir).unwrap();
        let data: Vec<(PathBuf, String, String)> = serde_json::from_slice(&fs::read(&plan).unwrap()).unwrap();
        assert_eq!(data.len(), 2);
        assert_eq!(data[1], (files[1].path.clone(), "old".into(), "new".into()));
        retire_plan(&plan).unwrap();
        assert!(!plan.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn diff_finds_small_hunks() {
        let a = ["a", "b", "c", "d", "e"];
        let b = ["a", "x", "c", "d", "e", "f"];
        assert_eq!(diff_lines(&a, &b, 100), vec![(1, 2, 1, 2), (5, 5, 5, 6)]);
        assert_eq!(diff_lines(&a, &a, 100), vec![]);
        let c = ["q", "a", "b", "c", "d", "e"];
        assert_eq!(diff_lines(&a, &c, 100), vec![(0, 0, 0, 1)]);
        // Too many differences: one range between the shared start and end.
        assert_eq!(diff_lines(&["1", "2", "3"], &["4", "5", "6"], 1), vec![(0, 3, 0, 3)]);
    }

    #[test]
    fn minimal_replace_keeps_the_cursor() {
        let mut d = Document::empty();
        d.insert(0, "fn a(){\nlet x=1;\n}\nfn b() {}");
        let mut cursor = d.line_start(3) + 3; // on `b`
        let n = replace_minimal(&mut d, "fn a() {\n    let x = 1;\n}\nfn b() {}\n", &mut cursor);
        assert_eq!(d.text.to_string(), "fn a() {\n    let x = 1;\n}\nfn b() {}");
        assert_eq!(n, 1);
        assert_eq!(d.char_at(cursor), Some('b'));
        // A cursor inside a changed line stays on it, at its column.
        let mut c = d.line_start(1) + 6;
        replace_minimal(&mut d, "fn a() {\n  let x = 1;\n}\nfn b() {}\n", &mut c);
        assert_eq!((d.line_of(c), c - d.line_start(1)), (1, 6));
        // Changing the last lines, and everything.
        let mut c = 0;
        replace_minimal(&mut d, "fn a() {\n    let x = 1;\n}\n", &mut c);
        assert_eq!(d.text.to_string(), "fn a() {\n    let x = 1;\n}");
        replace_minimal(&mut d, "z", &mut c);
        assert_eq!(d.text.to_string(), "z");
    }

    #[test]
    fn random_minimal_replaces() {
        let mut seed = 7u64;
        let mut rnd = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let words = ["a", "b", "c", "", "dd"];
        for _ in 0..2000 {
            let make = |rnd: &mut dyn FnMut(u64) -> u64| {
                (0..rnd(8))
                    .map(|_| words[rnd(5) as usize])
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let old = make(&mut rnd);
            let new = make(&mut rnd);
            let mut d = Document::empty();
            d.insert(0, &old);
            let mut c = 0;
            // The document keeps a final newline, so the new text comes with one.
            replace_minimal(&mut d, &format!("{new}\n"), &mut c);
            assert_eq!(d.text.to_string(), new, "from {old:?}");
        }
    }

    #[test]
    fn completion_cutoff_keeps_original_order_for_ties() {
        let mut ed = Editor::new(Document::empty());
        ed.doc.insert(0, "abc abcdef");
        ed.cursor = 3;
        ed.open_completion(None, true);
        let m = ed.ide.completion.as_mut().unwrap();
        m.items = vec![m.items[0].clone(); 400];
        m.items[399].filter = "abc".into();
        m.items[1].deprecated = true;
        ed.refilter(true);
        let shown = &ed.ide.completion.as_ref().unwrap().shown;
        assert_eq!(shown.len(), 200);
        assert_eq!(&shown[..2], &[399, 0]);
        assert!(shown[2..].iter().copied().eq(2..200));
    }

    #[test]
    fn fuzzy_prefers_prefixes_and_word_starts() {
        assert!(fuzzy_score("ve", "vec").unwrap() > fuzzy_score("ve", "move").unwrap());
        assert!(fuzzy_score("ws", "with_scope").unwrap() > fuzzy_score("ws", "towns").unwrap());
        assert_eq!(fuzzy_score("xyz", "vec"), None);
        assert_eq!(fuzzy_score("", "vec"), Some(0));
    }

    #[test]
    fn markdown_markers_hidden() {
        let show = |s: &str| -> String {
            let h = hidden_markup(s);
            s.chars().zip(h).filter(|(_, h)| !h).map(|(c, _)| c).collect()
        };
        assert_eq!(show("Docs for *x* and **y**."), "Docs for x and y.");
        assert_eq!(show("`Vec<T>` is ``a `b` c``"), "Vec<T> is a `b` c");
        assert_eq!(show("see [the book](https://x.y/z) now"), "see the book now");
        assert_eq!(
            show("snake_case_name and _em_ and \\_x"),
            "snake_case_name and em and _x"
        );
        assert_eq!(show("a * b * c, `*not*`"), "a * b * c, *not*");
    }

    #[test]
    fn wraps_at_spaces() {
        let text = |lines: Vec<StyledLine>| -> Vec<String> {
            lines
                .into_iter()
                .map(|l| l.into_iter().map(|(t, _)| t).collect())
                .collect()
        };
        let st = Style::new();
        let line = vec![
            ("Opens path in place".to_string(), st),
            (" of the current".to_string(), st.bold()),
        ];
        assert_eq!(text(wrap(line, 12)), ["Opens path", "in place of", "the current"]);
        assert_eq!(text(wrap(vec![("abcdefgh".into(), st)], 3)), ["abc", "def", "gh"]);
        assert_eq!(text(wrap(vec![("漢字漢字".into(), st)], 5)), ["漢字", "漢字"]);
    }

    #[test]
    fn snippets_as_text() {
        assert_eq!(strip_snippet("push(${1:value})$0"), "push(value)");
        assert_eq!(strip_snippet("${1|a,b|} \\$x"), "a $x");
        assert_eq!(strip_snippet("fn ${1:name}(${2}) {\n\t$0\n}"), "fn name() {\n\t\n}");
    }
}
