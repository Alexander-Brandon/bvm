//! Asking git what changed: runs the installed `git` and reads what it prints.
//!
//! Everything here only reads, but for [`carry_out`], which does what the user asked
//! for with a key on the Git page. A folder's own git settings can name programs to
//! run, so those that can be turned off are, and a folder whose settings have
//! filters is not looked at until the user allows it.

use std::collections::HashMap;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long one git command may take, and how much of its output is read.
const LIMIT: Duration = Duration::from_secs(10);
/// The same for one that changes something: a commit may run tests first.
const LONG: Duration = Duration::from_secs(1800);
const MAX_OUTPUT: u64 = 16 << 20;
/// Commits listed.
const COMMITS: &str = "-n30";

/// What happened to a file since the last commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Modified,
    Added,
    Deleted,
    Renamed,
    /// Both sides of a merge changed it.
    Conflict,
    Untracked,
}

impl State {
    fn from_code(code: u8) -> Option<State> {
        Some(match code {
            b'M' | b'T' => State::Modified,
            b'A' | b'C' => State::Added,
            b'D' => State::Deleted,
            b'R' => State::Renamed,
            _ => return None,
        })
    }

    pub fn letter(self) -> &'static str {
        match self {
            State::Modified => "M",
            State::Added => "A",
            State::Deleted => "D",
            State::Renamed => "R",
            State::Conflict => "U",
            State::Untracked => "?",
        }
    }

    /// The theme key with its colour.
    pub fn theme_key(self) -> &'static str {
        match self {
            State::Modified | State::Renamed => "sign.changed",
            State::Added | State::Untracked => "sign.added",
            State::Deleted => "sign.removed",
            State::Conflict => "message.error",
        }
    }

    /// The state of a folder holding files with both.
    fn with(self, other: State) -> State {
        let new = |s| matches!(s, State::Added | State::Untracked);
        if self == other || new(self) && new(other) {
            self
        } else if self == State::Conflict || other == State::Conflict {
            State::Conflict
        } else {
            State::Modified
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// From the top of the repository.
    pub path: String,
    /// Its name before, when it was renamed.
    pub from: Option<String>,
    pub state: State,
    pub staged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// The top folder of the repository.
    pub root: PathBuf,
    pub branch: String,
    /// The last commit's full id, once there is one.
    pub commit: Option<String>,
    /// The branch has a remote one to compare with.
    pub upstream: bool,
    /// The name of that one, such as `origin/main`, also when it is gone.
    pub follows: Option<String>,
    /// The other repositories it knows, looked up only when the branch follows none.
    pub remotes: Vec<String>,
    /// Commits the branch has that its remote one doesn't, and the other way.
    pub ahead: usize,
    pub behind: usize,
    /// Staged ones first.
    pub changes: Vec<Change>,
    /// The newest first.
    pub commits: Vec<Commit>,
    /// Each changed file, and the folders it is in up to the top one.
    marks: HashMap<PathBuf, State>,
}

/// Why there is nothing to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    NotInstalled,
    NotARepository,
    /// The settings of the repository at this folder run programs of its choice.
    Filters(PathBuf),
    Failed(String),
    /// Not pushed: the remote branch has this many commits that aren't here.
    Behind(usize),
}

impl Status {
    /// Reads `status --porcelain=v2 --branch -z` and `log -z --format=%h%x09%s`.
    pub fn parse(root: &Path, status: &[u8], log: &[u8]) -> Status {
        let mut s = Status {
            root: root.to_path_buf(),
            ..Status::default()
        };
        let text = String::from_utf8_lossy(status);
        let (mut staged, mut rest) = (Vec::new(), Vec::new());
        let mut lines = text.split('\0');
        while let Some(line) = lines.next() {
            let Some((kind, after)) = line.split_once(' ') else {
                continue;
            };
            // How many fields stand before the path.
            let fields = match kind {
                "#" => {
                    s.header(after);
                    continue;
                }
                "?" => 0,
                "1" => 7,
                "2" => 8,
                "u" => 9,
                _ => continue,
            };
            // The old name comes after the new one.
            let from = if kind == "2" { lines.next() } else { None };
            let Some(path) = after.splitn(fields + 1, ' ').nth(fields) else {
                continue;
            };
            let path = path.trim_end_matches('/').to_string();
            let change = |state, staged| Change {
                path: path.clone(),
                from: from.map(str::to_string),
                state,
                staged,
            };
            match (kind, after.as_bytes()) {
                ("?", _) => rest.push(change(State::Untracked, false)),
                ("u", _) => rest.push(change(State::Conflict, false)),
                (_, [x, y, ..]) => {
                    staged.extend(State::from_code(*x).map(|c| change(c, true)));
                    rest.extend(State::from_code(*y).map(|c| change(c, false)));
                }
                _ => {}
            }
        }
        s.changes = staged;
        s.changes.append(&mut rest);
        s.commits = String::from_utf8_lossy(log)
            .split('\0')
            .filter_map(|l| l.split_once('\t'))
            .map(|(id, title)| Commit {
                id: id.to_string(),
                title: title.to_string(),
            })
            .collect();
        s.mark();
        s
    }

    fn header(&mut self, line: &str) {
        if let Some(name) = line.strip_prefix("branch.head ") {
            self.branch = name.trim_matches(['(', ')']).to_string();
        } else if let Some(id) = line.strip_prefix("branch.oid ") {
            self.commit = Some(id.to_string()).filter(|id| id != "(initial)");
        } else if let Some(name) = line.strip_prefix("branch.upstream ") {
            self.follows = Some(name.to_string());
        } else if let Some(counts) = line.strip_prefix("branch.ab ") {
            self.upstream = true;
            let mut counts = counts
                .split(' ')
                .map(|n| n.trim_start_matches(['+', '-']).parse().unwrap_or(0));
            self.ahead = counts.next().unwrap_or(0);
            self.behind = counts.next().unwrap_or(0);
        }
    }

    fn mark(&mut self) {
        for c in &self.changes {
            let path = self.root.join(&c.path);
            for folder in path.ancestors().skip(1).take_while(|f| *f != self.root) {
                self.marks
                    .entry(folder.to_path_buf())
                    .and_modify(|s| *s = s.with(c.state))
                    .or_insert(c.state);
            }
            // Staged as new and changed since: still new.
            self.marks.entry(path).or_insert(c.state);
        }
    }

    /// What happened to the file at `path`, or to files in that folder.
    pub fn state_of(&self, path: &Path) -> Option<State> {
        self.marks.get(path).copied()
    }
}

/// How a git command that ran to its end came out.
struct Ran {
    /// `None` when something killed it.
    code: Option<i32>,
    out: Vec<u8>,
    err: Vec<u8>,
}

/// Runs git in `folder` and returns what it printed, or what its errors mean.
fn git(folder: &Path, args: &[&str]) -> Result<Vec<u8>, Problem> {
    let ran = run(folder, args)?;
    match ran.code {
        Some(0) => Ok(ran.out),
        _ => Err(problem(&String::from_utf8_lossy(&ran.err))),
    }
}

/// What says which repository to use in place of the folder's own, as when git
/// itself started mmte.
const ELSEWHERE: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_GRAFT_FILE",
];

/// A git command in `folder` that reads.
pub(crate) fn command(folder: &Path, args: &[&str]) -> Command {
    let mut c = Command::new("git");
    for name in ELSEWHERE {
        c.env_remove(name);
    }
    // Neither a file watcher nor a signature checker of the folder's choice.
    c.args([
        "--no-pager",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "log.showSignature=false",
    ])
    .args(args)
    .current_dir(folder)
    // The messages are matched. No writing, fetching or asking.
    .env("LC_ALL", "C")
    .env("GIT_OPTIONAL_LOCKS", "0")
    .env("GIT_NO_LAZY_FETCH", "1")
    .env("GIT_TERMINAL_PROMPT", "0")
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    c
}

fn run(folder: &Path, args: &[&str]) -> Result<Ran, Problem> {
    finish(command(folder, args), folder, LIMIT)
}

fn finish(command: Command, folder: &Path, limit: Duration) -> Result<Ran, Problem> {
    finish_with(command, folder, limit, None)
}

/// Runs a command to its end, with `input` for it to read.
fn finish_with(mut command: Command, folder: &Path, limit: Duration, input: Option<Vec<u8>>) -> Result<Ran, Problem> {
    let mut child = command.spawn().map_err(|e| match e.kind() {
        // Also what a folder that is gone gives.
        ErrorKind::NotFound if folder.is_dir() => Problem::NotInstalled,
        _ => Problem::Failed(e.to_string()),
    })?;
    if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
        // It ends early when the command does.
        std::thread::spawn(move || drop(std::io::Write::write_all(&mut stdin, &input)));
    }
    let out = read(child.stdout.take());
    let err = read(child.stderr.take());
    let until = Instant::now() + limit;
    let left = || until.saturating_duration_since(Instant::now());
    let (Ok(out), Ok(err)) = (out.recv_timeout(left()), err.recv_timeout(left())) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Problem::Failed("git took too long".into()));
    };
    match child.wait() {
        Ok(status) => Ok(Ran {
            code: status.code(),
            out,
            err,
        }),
        Err(e) => Err(Problem::Failed(e.to_string())),
    }
}

fn read(from: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(from) = from {
            let _ = from.take(MAX_OUTPUT).read_to_end(&mut bytes);
        }
        let _ = tx.send(bytes);
    });
    rx
}

/// What git's error output means.
fn problem(err: &str) -> Problem {
    if err.contains("not a git repository") {
        Problem::NotARepository
    } else if err.contains("xcode-select") || err.contains("xcrun") {
        // The system's stand-in for a git that isn't there.
        Problem::NotInstalled
    } else {
        let line = err.lines().find(|l| !l.trim().is_empty()).unwrap_or("git failed");
        Problem::Failed(line.trim_start_matches("fatal: ").to_string())
    }
}

/// Whether the repository's own settings, not the user's, may have filters. Reads
/// what `config --show-scope --name-only --get-regexp` gave. Only a full answer that
/// has none says no: one cut short or gone wrong could be hiding some.
fn own_filters(ran: &Ran) -> bool {
    let whole = (ran.out.len() as u64) < MAX_OUTPUT;
    match ran.code {
        Some(0) if whole => String::from_utf8_lossy(&ran.out)
            .lines()
            .any(|l| !l.starts_with("global\t") && !l.starts_with("system\t")),
        // Nothing found.
        Some(1) => !ran.out.is_empty() || !ran.err.is_empty(),
        _ => true,
    }
}

fn worktree_root(folder: &Path) -> Result<PathBuf, Problem> {
    let top = git(folder, &["rev-parse", "--show-toplevel"])?;
    let top = String::from_utf8_lossy(&top).trim_end_matches('\n').to_string();
    if top.is_empty() {
        return Err(Problem::NotARepository);
    }
    Ok(PathBuf::from(top))
}

/// What changed in the repository `folder` is in. `allowed` are the top folders
/// whose filters may run.
pub fn look(folder: &Path, allowed: &[PathBuf]) -> Result<Status, Problem> {
    let root = worktree_root(folder)?;
    if !allowed.contains(&root) {
        let names = r"^filter\..*\.(clean|smudge|process)$";
        let args = [
            "config",
            "--includes",
            "--show-scope",
            "--name-only",
            "--get-regexp",
            names,
        ];
        if own_filters(&run(&root, &args)?) {
            return Err(Problem::Filters(root));
        }
    }
    let status = git(
        &root,
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
            // Looking for changes inside a submodule would use its settings.
            "--ignore-submodules=dirty",
        ],
    )?;
    // Fails before the first commit.
    let log = git(&root, &["log", "-z", COMMITS, "--format=%h%x09%s"]).unwrap_or_default();
    let mut status = Status::parse(&root, &status, &log);
    if status.follows.is_none() {
        let names = git(&root, &["remote"]).unwrap_or_default();
        status.remotes = String::from_utf8_lossy(&names).lines().map(str::to_string).collect();
    }
    Ok(status)
}

/// The file at `path` as it is in `commit`, or `None` when it isn't in it.
fn blob(root: &Path, commit: &str, path: &str) -> Result<Option<Vec<u8>>, Problem> {
    // As stored: without `--filters` no program of the folder's choice runs.
    match git(root, &["cat-file", "blob", &format!("{commit}:{path}")]) {
        Ok(text) if text.len() as u64 >= MAX_OUTPUT => Err(Problem::Failed("the file is too big to compare".into())),
        Ok(text) => Ok(Some(text)),
        Err(Problem::Failed(e)) if not_there(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether an error says that a commit doesn't have a file, or isn't there itself,
/// as before the first one.
fn not_there(err: &str) -> bool {
    ["does not exist in", "but not in", "object name"]
        .iter()
        .any(|e| err.contains(e))
}

/// The file at `path` as the last commit has it, under the name it had there.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Committed {
    /// That commit, once there is one.
    pub commit: Option<String>,
    /// `None` when it isn't in it.
    pub text: Option<Vec<u8>>,
}

/// The top folder of the repository that `path` is in, and its name from there.
fn in_repository(path: &Path) -> Result<(PathBuf, String), Problem> {
    // The folder may be gone with the file.
    let Some(folder) = path.ancestors().skip(1).find(|f| f.is_dir()) else {
        return Err(Problem::NotARepository);
    };
    let top = git(folder, &["rev-parse", "--show-toplevel"])?;
    let root = PathBuf::from(String::from_utf8_lossy(&top).trim_end_matches('\n'));
    let Ok(name) = path.strip_prefix(&root) else {
        return Err(Problem::NotARepository);
    };
    Ok((root.clone(), name.to_string_lossy().into_owned()))
}

const OTHER_FORM: &str = "git keeps this file in another form, so it can't be compared";

/// Refuses a file that git stores in another form than it has on disk.
fn check_form(root: &Path, name: &str) -> Result<(), Problem> {
    let args = [
        "check-attr",
        "-z",
        "filter",
        "working-tree-encoding",
        "ident",
        "--",
        name,
    ];
    if other_form(&git(root, &args)?) {
        return Err(Problem::Failed(OTHER_FORM.into()));
    }
    Ok(())
}

pub fn committed(path: &Path) -> Result<Committed, Problem> {
    let (root, name) = in_repository(path)?;
    let head = run(&root, &["rev-parse", "--quiet", "--verify", "HEAD"])?;
    let commit = match head.code {
        Some(0) => String::from_utf8_lossy(&head.out).trim().to_string(),
        // Before the first commit.
        Some(1) if head.err.is_empty() => return Ok(Committed::default()),
        _ => return Err(problem(&String::from_utf8_lossy(&head.err))),
    };
    if path.exists() {
        check_form(&root, &name)?;
    }
    let mut text = blob(&root, &commit, &name)?;
    if text.is_none() {
        // Staged under a new name.
        let args = [
            "diff-index",
            "--cached",
            "-M",
            "--diff-filter=R",
            "--name-status",
            "-z",
            &commit,
        ];
        if let Some(from) = name_before(&parse_files(&git(&root, &args)?), &name) {
            text = blob(&root, &commit, from)?;
        }
    }
    Ok(Committed {
        commit: Some(commit),
        text,
    })
}

/// A text's lines, and whether the last one has an end. Nothing at all has no lines.
fn split_lines(text: &str) -> (Vec<&str>, bool) {
    match text.strip_suffix('\n') {
        _ if text.is_empty() => (Vec::new(), true),
        Some(t) => (t.split('\n').collect(), true),
        None => (text.split('\n').collect(), false),
    }
}

/// Whether two ranges of lines overlap, an empty one also at its edges.
fn touch(a: (usize, usize), b: (usize, usize)) -> bool {
    match a.0 == a.1 || b.0 == b.1 {
        true => a.0 <= b.1 && b.0 <= a.1,
        false => a.0 < b.1 && b.0 < a.1,
    }
}

/// The staged text with the change at `lines` of the file as it is now, `now`, staged
/// too, or taken back to `head` when it is staged already. The second value is whether
/// it was staged. `None` when there is no change there. All have LF line ends.
fn stage_lines(head: Option<&str>, staged: &str, now: &str, lines: (usize, usize)) -> Option<(String, bool)> {
    let ((index, index_end), (new, new_end)) = (split_lines(staged), split_lines(now));
    let hunks = crate::ide::diff_lines(&index, &new, 500);
    let mut out = index.clone();
    let mut end = index_end;
    let mut any = false;
    for &(a0, a1, b0, b1) in hunks.iter().rev().filter(|h| touch((h.2, h.3), lines)) {
        any = true;
        if a1 == index.len() {
            end = new_end;
        }
        out.splice(a0..a1, new[b0..b1].iter().copied());
    }
    if !any {
        // Where these lines are in the staged text: unstaged changes above move them.
        let above = hunks.iter().filter(|h| h.3 <= lines.0);
        let by: isize = above.map(|h| (h.1 - h.0) as isize - (h.3 - h.2) as isize).sum();
        let at = (lines.0.saturating_add_signed(by), lines.1.saturating_add_signed(by));
        let (old, old_end) = split_lines(head?);
        let hunks = crate::ide::diff_lines(&old, &index, 500);
        for &(a0, a1, b0, b1) in hunks.iter().rev().filter(|h| touch((h.2, h.3), at)) {
            any = true;
            if b1 == index.len() {
                end = old_end;
            }
            out.splice(b0..b1, old[a0..a1].iter().copied());
        }
        if !any {
            return None;
        }
        return Some((join_lines(&out, end), false));
    }
    Some((join_lines(&out, end), true))
}

fn join_lines(lines: &[&str], end: bool) -> String {
    let mut text = lines.join("\n");
    if end && !lines.is_empty() {
        text.push('\n');
    }
    text
}

/// Stages the change at `lines` of the file at `path`, whose text is `now`, or unstages
/// it when it is staged already. Returns whether it is staged now. Only what git has
/// staged is written, never the file.
pub fn stage_part(path: &Path, now: &str, lines: (usize, usize)) -> Result<bool, Problem> {
    let failed = |why: &str| Problem::Failed(why.into());
    let (root, name) = in_repository(path)?;
    check_form(&root, &name)?;
    let entry = git(&root, &["--literal-pathspecs", "ls-files", "-s", "-z", "--", &name])?;
    let entry = String::from_utf8_lossy(&entry).into_owned();
    let words: Vec<&str> = entry.split(['\t', '\0']).next().unwrap_or("").split(' ').collect();
    let (mode, id) = match words[..] {
        [mode, id, "0"] if mode.starts_with("100") => (mode, id),
        [_, _, "0"] => return Err(failed("this isn't a plain file")),
        [_, _, _] => return Err(failed("in conflict: solve that in the file")),
        _ => {
            return Err(failed(
                "git doesn't have this file yet: stage all of it on the Git page",
            ));
        }
    };
    let staged = git(&root, &["cat-file", "blob", id])?;
    if staged.len() as u64 >= MAX_OUTPUT {
        return Err(failed("the file is too big"));
    }
    let staged = String::from_utf8(staged).map_err(|_| failed("what is staged isn't UTF-8 text"))?;
    // Staged with the line ends it is staged with now.
    let crlf = crate::document::is_crlf(&staged);
    let lf = |t: &str| t.replace("\r\n", "\n");
    let staged = if crlf { lf(&staged) } else { staged };
    let head = blob(&root, "HEAD", &name)?.and_then(|t| String::from_utf8(t).ok());
    let head = head.map(|t| if crate::document::is_crlf(&t) { lf(&t) } else { t });
    let Some((mut text, on)) = stage_lines(head.as_deref(), &staged, now, lines) else {
        return Err(failed(match head {
            Some(_) => "no change here to stage",
            None => "a new file is only unstaged as a whole, on the Git page",
        }));
    };
    if crlf {
        text = text.replace('\n', "\r\n");
    }
    let mut store = command(&root, &["hash-object", "-w", "--stdin"]);
    store.stdin(Stdio::piped());
    let stored = finish_with(store, &root, LIMIT, Some(text.into_bytes()))?;
    if stored.code != Some(0) {
        return Err(refused(&stored));
    }
    let id = String::from_utf8_lossy(&stored.out).trim().to_string();
    let update = ["update-index", "--cacheinfo", mode, &id, &name].map(str::to_string);
    change(&root, &update, &[])?;
    Ok(on)
}

fn name_before<'a>(renamed: &'a [Change], name: &str) -> Option<&'a str> {
    renamed.iter().find(|c| c.path == name)?.from.as_deref()
}

/// Whether what git stores for a file isn't what is on disk.
fn other_form(attributes: &[u8]) -> bool {
    !other_forms(attributes).is_empty()
}

/// The files that is so for. Reads `check-attr -z`: path, attribute and value.
fn other_forms(attributes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(attributes);
    let words: Vec<&str> = text.split('\0').collect();
    let other = words
        .chunks_exact(3)
        .filter(|w| !matches!(w[2], "unspecified" | "unset"));
    other.map(|w| w[0].to_string()).collect()
}

/// The files a commit changed, against its first parent.
pub fn commit_files(root: &Path, id: &str) -> Result<Vec<Change>, Problem> {
    let args = [
        "show",
        "-m",
        "--first-parent",
        "--format=",
        "--name-status",
        "-M",
        "-z",
        id,
    ];
    Ok(parse_files(&git(root, &args)?))
}

/// Reads `--name-status -z`: a letter, then a path, or two for a rename.
pub fn parse_files(out: &[u8]) -> Vec<Change> {
    let text = String::from_utf8_lossy(out);
    let mut words = text
        .split('\0')
        .map(|w| w.trim_start_matches('\n'))
        .filter(|w| !w.is_empty());
    let mut files = Vec::new();
    while let Some(code) = words.next() {
        let two = code.starts_with(['R', 'C']);
        let from = if two { words.next().map(str::to_string) } else { None };
        let (Some(path), Some(state)) = (words.next(), State::from_code(code.as_bytes()[0])) else {
            continue;
        };
        files.push(Change {
            path: path.to_string(),
            from,
            state,
            staged: false,
        });
    }
    files
}

/// Something to change in the repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Do {
    Stage(Vec<Change>),
    Unstage(Vec<Change>),
    /// Makes a file that isn't staged, or its part that isn't, as it was.
    Discard(Change),
    /// Commits what is staged, with this message.
    Commit(String),
    /// Adds what is staged to the last commit, whose full id is `head`, and gives it
    /// this title.
    Amend {
        head: String,
        message: String,
    },
    /// Puts the changes in tracked files away, under a message unless it is empty.
    Stash(String),
    /// Makes one commit of the last `count`. They go from `head`, a full id, down to
    /// `oldest`, which may be cut short.
    Squash {
        head: String,
        oldest: String,
        count: usize,
    },
    /// Gives the commit `id` another title. It is the last of `count` from `head` down,
    /// as for a squash.
    Rewrite {
        head: String,
        id: String,
        count: usize,
        title: String,
    },
    /// Sends `branch`, which is at the commit `head`, to the branch it follows, or as a
    /// new one to the remote `new_on`. `to` is the name to show for that. Only forced
    /// with `dropping`: how many commits there it may drop, which the user has seen.
    Push {
        head: String,
        branch: String,
        new_on: Option<String>,
        to: String,
        dropping: Option<usize>,
    },
    /// Takes in new commits from the branch it follows, shown as `from`, when there are
    /// none here that it lacks, or with `merge` also then.
    Pull {
        from: String,
        merge: bool,
    },
}

/// Files named in one command: there is a limit to how long that can be.
const AT_ONCE: usize = 500;

impl Do {
    /// The git commands for it. A new file has none to discard it, and what rewrites
    /// commits has to read them first (see [`amend`], [`squash`] and [`rewrite`]). Nor what reaches
    /// another repository (see [`reach`]).
    pub fn commands(&self) -> Vec<Vec<String>> {
        let with = |args: &[&str], paths: &[&String]| -> Vec<String> {
            let args = args.iter().map(|a| a.to_string());
            args.chain(paths.iter().map(|p| p.to_string())).collect()
        };
        match self {
            Do::Stage(files) => {
                let paths: Vec<&String> = files.iter().map(|c| &c.path).collect();
                // Without `--literal-pathspecs`, `*` in a name would match others.
                let add = ["--literal-pathspecs", "add", "-A", "--"];
                paths.chunks(AT_ONCE).map(|p| with(&add, p)).collect()
            }
            Do::Unstage(files) => {
                // A rename is one file gone and one new.
                let paths: Vec<&String> = files.iter().flat_map(|c| c.from.iter().chain([&c.path])).collect();
                let reset = ["--literal-pathspecs", "reset", "--quiet", "--"];
                paths.chunks(AT_ONCE).map(|p| with(&reset, p)).collect()
            }
            Do::Discard(c) if c.state == State::Untracked => Vec::new(),
            // What is staged, or else committed. Runs no hooks, unlike `checkout`.
            Do::Discard(c) => vec![with(&["checkout-index", "--force", "--"], &[&c.path])],
            Do::Commit(message) => vec![with(&["commit", "--quiet", "-m"], &[message])],
            Do::Stash(message) if message.is_empty() => vec![with(&["stash", "push", "--quiet"], &[])],
            Do::Stash(message) => vec![with(&["stash", "push", "--quiet", "-m"], &[message])],
            Do::Amend { .. } | Do::Squash { .. } | Do::Rewrite { .. } | Do::Push { .. } | Do::Pull { .. } => Vec::new(),
        }
    }
}

/// Changes the repository at `root`.
pub fn carry_out(root: &Path, what: &Do) -> Result<(), Problem> {
    // A missing nested .git would silently redirect the command to its parent.
    if worktree_root(root)? != root {
        return Err(Problem::Failed(
            "the working tree changed; refresh the Git panel".into(),
        ));
    }
    match what {
        Do::Discard(c) if c.state == State::Untracked => {
            return std::fs::remove_file(root.join(&c.path)).map_err(|e| Problem::Failed(e.to_string()));
        }
        Do::Amend { head, message } => return amend(root, head, message),
        Do::Squash { head, oldest, count } => return squash(root, head, oldest, *count),
        Do::Rewrite { head, id, count, title } => return rewrite(root, head, id, *count, title),
        Do::Push {
            head,
            branch,
            new_on,
            dropping,
            ..
        } => return push(root, head, branch, new_on.as_deref(), *dropping),
        Do::Pull { merge: true, .. } => return pull_in(root),
        Do::Pull { .. } => return reach(root, &["pull", "--quiet", "--ff-only"].map(str::to_string)),
        _ => {}
    }
    for args in what.commands() {
        change(root, &args, &[])?;
    }
    Ok(())
}

/// Runs a git command that changes something, and returns what it printed.
fn change(root: &Path, args: &[String], env: &[(&str, &str)]) -> Result<Vec<u8>, Problem> {
    let ran = run_change(root, args, env)?;
    match ran.code {
        Some(0) => Ok(ran.out),
        _ => Err(refused(&ran)),
    }
}

fn run_change(root: &Path, args: &[String], env: &[(&str, &str)]) -> Result<Ran, Problem> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut c = command(root, &args);
    // Hooks and filters run in the user's language, and may fetch.
    for name in ["LC_ALL", "GIT_NO_LAZY_FETCH"] {
        match std::env::var_os(name) {
            Some(v) => c.env(name, v),
            None => c.env_remove(name),
        };
    }
    c.envs(env.iter().copied());
    finish(c, root, LONG)
}

/// Runs a git command that talks to another repository.
fn reach(root: &Path, args: &[String]) -> Result<(), Problem> {
    let ran = run_reaching(root, args)?;
    match ran.code {
        Some(0) => Ok(()),
        _ => Err(not_reached(&String::from_utf8_lossy(&ran.err))),
    }
}

fn run_reaching(root: &Path, args: &[String]) -> Result<Ran, Problem> {
    // ssh would ask for a password on the screen mmte draws on. It fails instead, unless
    // the user has a program that asks. Some messages are matched.
    // Nor can an editor open there, for the message of a merge.
    let mut env = vec![
        ("LC_MESSAGES", "C"),
        ("SSH_ASKPASS_REQUIRE", "force"),
        ("GIT_EDITOR", "true"),
        ("GIT_SEQUENCE_EDITOR", "true"),
    ];
    if std::env::var_os("SSH_ASKPASS").is_none() {
        env.push(("SSH_ASKPASS", "false"));
    }
    run_change(root, args, &env)
}

/// Why a push or a pull failed.
fn not_reached(err: &str) -> Problem {
    if err.contains("(stale info)") {
        return Problem::Failed("someone pushed to the remote branch just now".into());
    }
    if err.contains("[rejected]") {
        return Problem::Failed("the remote branch has commits that aren't here".into());
    }
    if err.contains("Not possible to fast-forward") {
        let why = "this branch and the remote one both have new commits: merge or rebase in the terminal";
        return Problem::Failed(why.into());
    }
    if let Some(line) = err.lines().find(|l| l.contains("[remote rejected]")) {
        return Problem::Failed(line.trim_start_matches([' ', '!']).to_string());
    }
    // Not where it went, advice, or what the other side has to say.
    let noise = |l: &&str| ["hint:", "remote:", "To ", "From "].iter().any(|n| l.starts_with(n));
    let rest: Vec<&str> = err.lines().filter(|l| !noise(l)).collect();
    problem(rest.join("\n").trim_start_matches("error: "))
}

fn push(root: &Path, head: &str, branch: &str, new_on: Option<&str>, dropping: Option<usize>) -> Result<(), Problem> {
    let here = format!("refs/heads/{branch}");
    if text(root, &["rev-parse", "--verify", &here])? != head {
        return Err(Problem::Failed("the branch changed since".into()));
    }
    if let Some(remote) = new_on {
        return reach(root, &push_args(remote, &here, &here, &["--set-upstream"]));
    }
    let setting = |name: &str| text(root, &["config", "--get", &format!("branch.{branch}.{name}")]);
    let (remote, there) = (setting("remote")?, setting("merge")?);
    if remote == "." {
        return Err(Problem::Failed("it follows a branch of this repository".into()));
    }
    let upstream = format!("{branch}@{{upstream}}");
    let missing = || -> Result<usize, Problem> {
        let count = text(root, &["rev-list", "--count", &format!("{head}..{upstream}")])?;
        count.parse().map_err(|_| Problem::Failed("git failed".into()))
    };
    if let Some(seen) = dropping {
        let last = text(root, &["rev-parse", "--verify", &upstream])?;
        if missing()? != seen {
            return Err(Problem::Failed("the remote branch changed since".into()));
        }
        // Refused when it is somewhere else by now, so nothing unseen is dropped.
        let lease = format!("--force-with-lease={there}:{last}");
        return reach(root, &push_args(&remote, head, &there, &[&lease]));
    }
    let args = push_args(&remote, head, &there, &[]);
    let ran = run_reaching(root, &args)?;
    if ran.code == Some(0) {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&ran.err);
    if err.contains("[rejected]") {
        // Get what is there, to say how much it is and to let the user choose.
        let fetch = ["fetch", "--quiet", "--", &remote, &there].map(str::to_string);
        if reach(root, &fetch).is_ok() {
            if let Ok(n @ 1..) = missing() {
                return Err(Problem::Behind(n));
            }
        }
    }
    Err(not_reached(&err))
}

/// What git is in the middle of, if anything.
fn under_way(root: &Path) -> Option<&'static str> {
    let there = |name: &str| {
        let path = text(root, &["rev-parse", "--git-path", name]);
        path.is_ok_and(|p| root.join(p).exists())
    };
    if there("rebase-merge") || there("rebase-apply") {
        Some("rebase")
    } else if there("MERGE_HEAD") {
        Some("merge")
    } else {
        None
    }
}

/// Pulls with a merge, or a rebase where the user's settings say so. One with conflicts
/// is taken back.
fn pull_in(root: &Path) -> Result<(), Problem> {
    if let Some(what) = under_way(root) {
        return Err(Problem::Failed(format!("a {what} is under way: finish it first")));
    }
    let mut args = vec!["pull", "--quiet", "--no-edit", "--ff"];
    let branch = text(root, &["symbolic-ref", "--short", "HEAD"])?;
    let set = |name: &str| text(root, &["config", "--get", name]).is_ok();
    if !set(&format!("branch.{branch}.rebase")) && !set("pull.rebase") {
        args.push("--no-rebase");
    }
    let args: Vec<String> = args.into_iter().map(str::to_string).collect();
    let failed = match reach(root, &args) {
        Ok(()) => return Ok(()),
        Err(p) => p,
    };
    let Some(what) = under_way(root) else {
        return Err(failed);
    };
    let files = text(root, &["diff", "--name-only", "--diff-filter=U", "-z"]).unwrap_or_default();
    let mut files = files.split('\0').filter(|f| !f.is_empty());
    let why = match (files.next(), files.count()) {
        (None, _) => format!("the {what} stopped"),
        (Some(file), 0) => format!("both sides changed {file}"),
        (Some(file), n) => format!("both sides changed {file} and {n} more"),
    };
    change(root, &[what.to_string(), "--abort".to_string()], &[]).map_err(|_| {
        Problem::Failed(format!(
            "{why}, and the {what} couldn't be taken back: see to it in the terminal"
        ))
    })?;
    Err(Problem::Failed(format!(
        "{why}. Nothing was changed: {what} in the terminal"
    )))
}

/// Names both sides, so that no setting makes it send anything else. Without a `+` git
/// refuses to drop commits there.
fn push_args(remote: &str, what: &str, there: &str, options: &[&str]) -> Vec<String> {
    let mut args = vec!["push".to_string(), "--quiet".into()];
    args.extend(options.iter().map(|o| o.to_string()));
    args.extend(["--".into(), remote.into(), format!("{what}:{there}")]);
    args
}

/// What git printed, as text without the line ends after it.
fn text(root: &Path, args: &[&str]) -> Result<String, Problem> {
    Ok(String::from_utf8_lossy(&git(root, args)?).trim_end().to_string())
}

fn amend(root: &Path, head: &str, message: &str) -> Result<(), Problem> {
    if text(root, &["rev-parse", "HEAD"])? != head {
        return Err(Problem::Failed("there is a newer commit".into()));
    }
    let said = text(root, &["log", "-1", "--format=%s%x00%b", head])?;
    let (title, body) = said.split_once('\0').unwrap_or((&said, ""));
    change(root, &amend_args(title, body, message), &[])?;
    Ok(())
}

/// The command that amends a commit with this title and body: only the title changes.
fn amend_args(title: &str, body: &str, message: &str) -> Vec<String> {
    let mut args = vec!["commit", "--amend", "--quiet"];
    if title == message {
        args.push("--no-edit");
    } else {
        args.extend(["-m", message]);
        if !body.trim().is_empty() {
            args.extend(["-m", body]);
        }
    }
    args.into_iter().map(str::to_string).collect()
}

/// Replaces the last commits with one that has the same files. What is staged and what
/// is on disk stay as they are.
fn squash(root: &Path, head: &str, oldest: &str, count: usize) -> Result<(), Problem> {
    let parent = parent_of_last(root, head, oldest, count)?;
    let n = format!("-n{count}");
    let messages = text(root, &["log", "-z", "--reverse", "--format=%B", &n, head])?;
    let messages: Vec<&str> = messages.split('\0').map(str::trim).filter(|m| !m.is_empty()).collect();
    // Whoever wrote the oldest one stays its author.
    let new = commit_again(root, head, oldest, parent.as_deref(), &messages.join("\n\n"))?;
    move_head(root, head, &new, &format!("squash: {count} commits"))
}

/// Gives the last but `count - 1` commit another title, and puts the newer ones on top
/// of it again. No files change, neither in the commits nor on disk.
fn rewrite(root: &Path, head: &str, id: &str, count: usize, title: &str) -> Result<(), Problem> {
    let mut parent = parent_of_last(root, head, id, count)?;
    let n = format!("-n{count}");
    let ids = text(root, &["rev-list", "--reverse", &n, head])?;
    for (i, id) in ids.lines().enumerate() {
        let message = if i == 0 {
            let body = text(root, &["log", "-1", "--format=%b", id])?;
            format!("{title}\n\n{body}").trim_end().to_string()
        } else {
            text(root, &["log", "-1", "--format=%B", id])?
        };
        parent = Some(commit_again(root, id, id, parent.as_deref(), &message)?);
    }
    let new = parent.ok_or_else(|| Problem::Failed("the commits changed since".into()))?;
    move_head(root, head, &new, &format!("rewrite: {title}"))
}

/// The commit before the last `count`, once it is sure that they are one line of them.
fn parent_of_last(root: &Path, head: &str, oldest: &str, count: usize) -> Result<Option<String>, Problem> {
    let list = text(root, &["rev-list", "--parents", &format!("-n{count}"), "HEAD"])?;
    let parent = before_all(&list, head, oldest, count).map_err(|e| Problem::Failed(e.into()))?;
    if parent.is_none() && text(root, &["rev-parse", "--is-shallow-repository"])? != "false" {
        // There are older commits, which it would be cut off from.
        return Err(Problem::Failed("the commit before them isn't here".into()));
    }
    Ok(parent)
}

/// Makes a commit with the files of `files` and the author of `author`, and returns its
/// id. No branch has it yet.
fn commit_again(
    root: &Path,
    files: &str,
    author: &str,
    parent: Option<&str>,
    message: &str,
) -> Result<String, Problem> {
    let mut args = vec!["commit-tree".to_string(), format!("{files}^{{tree}}")];
    if let Some(parent) = parent {
        args.extend(["-p".to_string(), parent.to_string()]);
    }
    // Unlike `commit`, this doesn't look at the setting itself.
    if text(root, &["config", "--type=bool", "--get", "commit.gpgSign"]).is_ok_and(|v| v == "true") {
        args.push("-S".into());
    }
    args.extend(["-m".to_string(), message.to_string()]);
    let author = text(root, &["log", "-1", "--format=%an%x00%ae%x00%aI", author])?;
    let names = ["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_AUTHOR_DATE"];
    let env: Vec<(&str, &str)> = names.into_iter().zip(author.split('\0')).collect();
    let new = change(root, &args, &env)?;
    Ok(String::from_utf8_lossy(&new).trim().to_string())
}

/// Moves the branch from `head` to `new`, only if it is still there.
fn move_head(root: &Path, head: &str, new: &str, why: &str) -> Result<(), Problem> {
    let args = ["update-ref", "-m", why, "HEAD", new, head].map(str::to_string);
    change(root, &args, &[])?;
    Ok(())
}

/// The commit before the last `count`, if there is one. Reads `rev-list --parents`: a
/// commit and its parents on each line. They have to follow each other from `head` down
/// to `oldest`.
fn before_all(list: &str, head: &str, oldest: &str, count: usize) -> Result<Option<String>, &'static str> {
    let mut next = Some(head);
    let mut last = "";
    for line in list.lines() {
        let mut ids = line.split(' ');
        last = ids.next().unwrap_or("");
        if next != Some(last) {
            return Err("the commits changed since");
        }
        next = ids.next();
        if ids.next().is_some() {
            return Err("there is a merge among them");
        }
    }
    if list.lines().count() != count || !last.starts_with(oldest) {
        return Err("the commits changed since");
    }
    Ok(next.map(str::to_string))
}

/// Why a change wasn't made. Some reasons, such as nothing to commit, aren't
/// printed as errors.
fn refused(ran: &Ran) -> Problem {
    let from = if ran.err.iter().all(u8::is_ascii_whitespace) {
        &ran.out
    } else {
        &ran.err
    };
    problem(&String::from_utf8_lossy(from))
}

/// A file before and after a commit.
pub type Versions = (Option<Vec<u8>>, Option<Vec<u8>>);

pub fn commit_versions(root: &Path, id: &str, file: &Change) -> Result<Versions, Problem> {
    let before = file.from.as_ref().unwrap_or(&file.path);
    let old = match file.state {
        State::Added => None,
        _ => blob(root, &format!("{id}^"), before)?,
    };
    let new = match file.state {
        State::Deleted => None,
        _ => blob(root, id, &file.path)?,
    };
    Ok((old, new))
}

/// Files of a commit read at the same time.
const READERS: usize = 4;

/// Each of `files` before and after a commit, in the same order.
pub fn commit_contents(root: &Path, id: &str, files: &[Change]) -> Vec<Result<Versions, Problem>> {
    read_all(files, |c| commit_versions(root, id, c))
}

/// Each of `files`, all of them staged or none, with what is or would be staged: the
/// last commit's version and the staged one, or the staged one and the file as saved.
pub fn changed_contents(root: &Path, files: &[Change]) -> Vec<Result<Versions, Problem>> {
    let mut other = Vec::new();
    // Only what is on disk can have another form than git's.
    let names: Vec<&str> = files.iter().filter(|c| !c.staged).map(|c| c.path.as_str()).collect();
    if !names.is_empty() {
        let mut args = vec!["check-attr", "-z", "filter", "working-tree-encoding", "ident", "--"];
        args.extend(names);
        match git(root, &args) {
            Ok(out) => other = other_forms(&out),
            Err(e) => return files.iter().map(|_| Err(e.clone())).collect(),
        }
    }
    read_all(files, |c| {
        if other.contains(&c.path) {
            return Err(Problem::Failed(OTHER_FORM.into()));
        }
        changed_versions(root, c)
    })
}

fn changed_versions(root: &Path, c: &Change) -> Result<Versions, Problem> {
    let before = c.from.as_ref().unwrap_or(&c.path);
    // Without a commit before the colon it is what is staged. A file in conflict has
    // several of those.
    let from = if c.staged || c.state == State::Conflict {
        "HEAD"
    } else {
        ""
    };
    let old = match c.state {
        State::Untracked => None,
        State::Added if c.staged => None,
        _ => blob(root, from, before)?,
    };
    let new = match c.state {
        State::Deleted => None,
        _ if c.staged => blob(root, "", &c.path)?,
        _ => on_disk(&root.join(&c.path))?,
    };
    Ok((old, new))
}

/// A file as it is saved, or `None` when it isn't there. For a link that is where it
/// goes, as git has it.
fn on_disk(path: &Path) -> Result<Option<Vec<u8>>, Problem> {
    let failed = |why: &str| Problem::Failed(why.into());
    let read = |e: std::io::Error| match e.kind() {
        ErrorKind::NotFound => Ok(None),
        _ => Err(Problem::Failed(e.to_string())),
    };
    let about = match path.symlink_metadata() {
        Ok(about) => about,
        Err(e) => return read(e),
    };
    if about.is_symlink() {
        let to = std::fs::read_link(path).map(|to| Some(to.into_os_string().into_encoded_bytes()));
        return to.or_else(read);
    }
    if about.is_dir() {
        return Err(failed("a repository of its own"));
    }
    if !about.is_file() {
        return Err(failed("this isn't a plain file"));
    }
    if about.len() >= MAX_OUTPUT {
        return Err(failed("the file is too big to compare"));
    }
    std::fs::read(path).map(Some).or_else(read)
}

/// What `one` reads for each of `files`, in the same order.
fn read_all(
    files: &[Change],
    one: impl Fn(&Change) -> Result<Versions, Problem> + Sync,
) -> Vec<Result<Versions, Problem>> {
    let size = files.len().div_ceil(READERS).max(1);
    let read = |some: &[Change]| -> Vec<_> { some.iter().map(&one).collect() };
    std::thread::scope(|s| {
        let threads: Vec<_> = files.chunks(size).map(|some| s.spawn(move || read(some))).collect();
        threads.into_iter().flat_map(|t| t.join().unwrap_or_default()).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_status() {
        let status = "# branch.oid 1234\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -1\0\
            1 M. N... 100644 100644 100644 aa bb src/a b.rs\0\
            1 AM N... 000000 100644 100644 aa bb src/new.rs\0\
            1 .D N... 100644 100644 000000 aa bb old.rs\0\
            2 R. N... 100644 100644 100644 aa bb R100 now.rs\0before.rs\0\
            u UU N... 100644 100644 100644 100644 aa bb cc both.rs\0\
            ? docs/x/note.md\0";
        let s = Status::parse(Path::new("/r"), status.as_bytes(), b"c718f50\tFix it\0d8d4411\tStart\0");
        assert_eq!((s.branch.as_str(), s.ahead, s.behind), ("main", 2, 1));
        assert_eq!(s.follows.as_deref(), Some("origin/main"));
        assert_eq!(s.commit.as_deref(), Some("1234"));
        let got: Vec<_> = s
            .changes
            .iter()
            .map(|c| (c.staged, c.state.letter(), c.path.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (true, "M", "src/a b.rs"),
                (true, "A", "src/new.rs"),
                (true, "R", "now.rs"),
                (false, "M", "src/new.rs"),
                (false, "D", "old.rs"),
                (false, "U", "both.rs"),
                (false, "?", "docs/x/note.md"),
            ]
        );
        assert_eq!(s.commits.len(), 2);
        assert_eq!(
            (s.commits[0].id.as_str(), s.commits[0].title.as_str()),
            ("c718f50", "Fix it")
        );
        let state = |p: &str| s.state_of(Path::new(p));
        assert_eq!(state("/r/src/new.rs"), Some(State::Added));
        assert_eq!(state("/r/src"), Some(State::Modified));
        assert_eq!(state("/r/docs"), Some(State::Untracked));
        assert_eq!(state("/r/docs/x"), Some(State::Untracked));
        assert_eq!(state("/r"), None);
        assert_eq!(state("/r/same.rs"), None);
    }

    #[test]
    fn reads_a_commits_files() {
        let files = parse_files(b"M\0src/a.rs\0R090\0old name.rs\0new.rs\0D\0gone.rs\0");
        let got: Vec<_> = files
            .iter()
            .map(|c| (c.state.letter(), c.from.as_deref(), c.path.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("M", None, "src/a.rs"),
                ("R", Some("old name.rs"), "new.rs"),
                ("D", None, "gone.rs"),
            ]
        );
        assert!(parse_files(b"").is_empty());
    }

    #[test]
    fn the_commands_that_change_something() {
        let change = |path: &str, from: Option<&str>, state| Change {
            path: path.into(),
            from: from.map(str::to_string),
            state,
            staged: false,
        };
        let one = |what: Do| what.commands().iter().map(|c| c.join(" ")).collect::<Vec<_>>();
        let a = change("a b.rs", None, State::Modified);
        let moved = change("new.rs", Some("old.rs"), State::Renamed);
        assert_eq!(
            one(Do::Stage(vec![a.clone()])),
            ["--literal-pathspecs add -A -- a b.rs"]
        );
        assert_eq!(
            one(Do::Unstage(vec![a.clone(), moved])),
            ["--literal-pathspecs reset --quiet -- a b.rs old.rs new.rs"]
        );
        assert_eq!(one(Do::Discard(a.clone())), ["checkout-index --force -- a b.rs"]);
        assert!(one(Do::Discard(change("n", None, State::Untracked))).is_empty());
        // The message is one argument, whatever is in it.
        let commit = Do::Commit("Fix -a \"b\" | c".into()).commands();
        assert_eq!(commit, [["commit", "--quiet", "-m", "Fix -a \"b\" | c"]]);
        let stash = |m: &str| Do::Stash(m.into()).commands();
        assert_eq!(stash("-a | b"), [["stash", "push", "--quiet", "-m", "-a | b"]]);
        assert_eq!(stash(""), [["stash", "push", "--quiet"]]);
        assert_eq!(Do::Stage(vec![a; 1200]).commands().len(), 3);
        assert!(Do::Stage(Vec::new()).commands().is_empty());
    }

    #[test]
    fn amending_keeps_the_body() {
        let args = |body, message| amend_args("Old", body, message)[3..].join("|");
        assert_eq!(args("Why.", "Old"), "--no-edit");
        assert_eq!(args("Why.", "New"), "-m|New|-m|Why.");
        assert_eq!(args("", "New"), "-m|New");
    }

    #[test]
    fn pushing_names_what_goes_where() {
        let old = push_args("origin", "c3", "refs/heads/main", &[]);
        assert_eq!(old.join(" "), "push --quiet -- origin c3:refs/heads/main");
        let new = push_args("origin", "refs/heads/x", "refs/heads/x", &["--set-upstream"]);
        let want = "push --quiet --set-upstream -- origin refs/heads/x:refs/heads/x";
        assert_eq!(new.join(" "), want);
    }

    #[test]
    fn why_a_remote_was_not_reached() {
        let why = |err: &str| match not_reached(err) {
            Problem::Failed(why) => why,
            other => panic!("{other:?}"),
        };
        let behind = "To host:x.git\n ! [rejected]        c3 -> main (fetch first)\nerror: failed to push\n";
        assert_eq!(why(behind), "the remote branch has commits that aren't here");
        let hook = "remote: no\nTo host:x.git\n ! [remote rejected] c3 -> main (declined)\nerror: failed\n";
        assert_eq!(why(hook), "[remote rejected] c3 -> main (declined)");
        let both = "hint: Diverging\nhint:\nfatal: Not possible to fast-forward, aborting.\n";
        assert!(why(both).starts_with("this branch and the remote one both"));
        let key = "me@host: Permission denied (publickey).\nfatal: Could not read\n";
        assert_eq!(why(key), "me@host: Permission denied (publickey).");
        let files = "error: Your local changes would be overwritten\n\ta.txt\n";
        assert_eq!(why(files), "Your local changes would be overwritten");
    }

    #[test]
    fn what_can_be_squashed() {
        let changed = Err("the commits changed since");
        assert_eq!(before_all("c3 c2\nc2 c1", "c3", "c2", 2), Ok(Some("c1".into())));
        assert_eq!(before_all("c2 c1\nc1", "c2", "c", 2), Ok(None), "the first one too");
        assert_eq!(before_all("c4 c3\nc3 c2", "c3", "c2", 2), changed, "a newer one");
        assert_eq!(before_all("c3 c2\nc2 c1", "c3", "c1", 2), changed);
        assert_eq!(before_all("c3 c2", "c3", "c3", 2), changed);
        let merge = before_all("c3 c2\nc2 c1 x1", "c3", "c2", 2);
        assert_eq!(merge, Err("there is a merge among them"));
    }

    #[test]
    fn why_a_commit_was_refused() {
        let ran = |out: &str, err: &str| Ran {
            code: Some(1),
            out: out.into(),
            err: err.into(),
        };
        let said = |s: &str| Problem::Failed(s.into());
        assert_eq!(refused(&ran("nothing to commit\n", "")), said("nothing to commit"));
        assert_eq!(refused(&ran("noise\n", "a test failed\n")), said("a test failed"));
    }

    #[test]
    fn files_kept_in_another_form() {
        let with = |filter: &str, encoding: &str| {
            let text = format!("f\0filter\0{filter}\0f\0working-tree-encoding\0{encoding}\0f\0ident\0unset\0");
            other_form(text.as_bytes())
        };
        assert!(!with("unspecified", "unspecified"));
        assert!(with("big", "unspecified"));
        assert!(with("unspecified", "UTF-16"));
    }

    #[test]
    fn the_name_before_a_rename() {
        let renamed = parse_files(b"R100\0a.rs\0b.rs\0R090\0c.rs\0d.rs\0");
        assert_eq!(name_before(&renamed, "d.rs"), Some("c.rs"));
        assert_eq!(name_before(&renamed, "a.rs"), None);
    }

    #[test]
    fn only_the_folder_says_which_repository() {
        let c = command(Path::new("/r"), &["status"]);
        let removed: Vec<_> = c.get_envs().filter(|(_, v)| v.is_none()).map(|(k, _)| k).collect();
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            assert!(removed.contains(&std::ffi::OsStr::new(name)), "{name}");
        }
        assert_eq!(c.get_current_dir(), Some(Path::new("/r")));
    }

    #[test]
    fn a_file_the_commit_lacks() {
        assert!(not_there("path 'a' exists on disk, but not in 'HEAD'"));
        assert!(not_there("path 'a' does not exist in 'HEAD'"));
        assert!(not_there("invalid object name 'HEAD'."));
        assert!(!not_there("detected dubious ownership"));
    }

    #[test]
    fn no_commits_yet() {
        let s = Status::parse(Path::new("/r"), b"# branch.oid (initial)\0# branch.head main\0", b"");
        assert_eq!((s.branch.as_str(), &s.commit), ("main", &None));
        assert!(s.changes.is_empty() && s.commits.is_empty());
    }

    #[test]
    fn says_what_went_wrong() {
        let repo = "fatal: not a git repository (or any of the parent directories): .git\n";
        assert_eq!(problem(repo), Problem::NotARepository);
        let stub = "xcode-select: note: No developer tools were found\n";
        assert_eq!(problem(stub), Problem::NotInstalled);
        assert_eq!(problem("fatal: bad thing\nmore\n"), Problem::Failed("bad thing".into()));
    }

    #[test]
    fn only_the_repositorys_own_filters_count() {
        let ran = |code, out: &str, err: &str| Ran {
            code,
            out: out.into(),
            err: err.into(),
        };
        let users = "global\tfilter.big.clean\nsystem\tfilter.big.process\n";
        assert!(!own_filters(&ran(Some(0), users, "")));
        assert!(!own_filters(&ran(Some(1), "", "")), "nothing found");
        assert!(own_filters(&ran(
            Some(0),
            "global\tfilter.big.clean\nlocal\tfilter.odd.clean\n",
            ""
        )));
        assert!(own_filters(&ran(Some(0), "worktree\tfilter.odd.clean\n", "")));
        // No answer to go by.
        assert!(own_filters(&ran(None, "", "")), "killed");
        assert!(own_filters(&ran(Some(1), "", "error: odd\n")));
        assert!(own_filters(&ran(Some(129), "", "usage\n")));
        assert!(
            own_filters(&ran(Some(0), &"global\tx\n".repeat(2_000_000), "")),
            "cut short"
        );
    }

    #[test]
    fn lines_to_stage() {
        let head = "a\nb\nc\nd\ne\n";
        let now = "a\nB\nc\nnew\nd\n";
        let part = |staged: &str, lines| stage_lines(Some(head), staged, now, lines);
        let some = |t: &str, on| Some((t.to_string(), on));
        // Each change alone: one changed, one new, and one gone, at the line before it.
        assert_eq!(part(head, (1, 2)), some("a\nB\nc\nd\ne\n", true));
        assert_eq!(part(head, (3, 4)), some("a\nb\nc\nnew\nd\ne\n", true));
        assert_eq!(part(head, (5, 5)), some("a\nb\nc\nd\n", true));
        // Then the next, and the first one back, though what is above it isn't staged.
        assert_eq!(part("a\nB\nc\nd\ne\n", (3, 4)), some("a\nB\nc\nnew\nd\ne\n", true));
        assert_eq!(part("a\nb\nc\nnew\nd\ne\n", (3, 4)), some(head, false));
        assert_eq!(part("a\nb\nc\nd\n", (5, 5)), some(head, false));
        assert_eq!(part(head, (0, 1)), None);
        // Staged first, changed again since: that is staged too.
        assert_eq!(part("a\nX\nc\nd\ne\n", (1, 2)), some("a\nB\nc\nd\ne\n", true));
        // A file emptied, one filled, and an end of the last line that goes.
        assert_eq!(stage_lines(Some("a\n"), "a\n", "", (0, 1)), some("", true));
        assert_eq!(stage_lines(Some(""), "", "a\nb\n", (0, 2)), some("a\nb\n", true));
        assert_eq!(stage_lines(Some("a\n"), "a\n", "b", (0, 1)), some("b", true));
    }

    /// In a repository of its own, that knows no other.
    #[test]
    fn staging_one_change() {
        let dir = std::env::temp_dir().join(format!("mmte-stage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let run = |args: &[&str]| {
            let mut all = vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
            ];
            all.extend(["-c", "core.hooksPath=/dev/null", "-c", "core.autocrlf=false"]);
            all.extend(args);
            String::from_utf8(git(&dir, &all).unwrap()).unwrap()
        };
        run(&["init", "-q"]);
        let file = dir.join("sub/a b.txt");
        std::fs::write(&file, "a\r\nb\r\nc\r\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "one"]);
        std::fs::write(&file, "A\r\nb\r\nC\r\n").unwrap();
        let staged = || run(&["cat-file", "blob", ":sub/a b.txt"]);
        // The document has LF; what is staged keeps its own line ends.
        assert_eq!(stage_part(&file, "A\nb\nC\n", (2, 3)), Ok(true));
        assert_eq!(staged(), "a\r\nb\r\nC\r\n");
        assert_eq!(stage_part(&file, "A\nb\nC\n", (2, 3)), Ok(false));
        assert_eq!(staged(), "a\r\nb\r\nc\r\n");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "A\r\nb\r\nC\r\n");
        let new = dir.join("new.txt");
        std::fs::write(&new, "x\n").unwrap();
        let Err(Problem::Failed(why)) = stage_part(&new, "x\n", (0, 1)) else {
            panic!()
        };
        assert!(why.contains("doesn't have this file yet"), "{why}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_is_staged_and_what_is_not() {
        let dir = std::env::temp_dir().join(format!("mmte-git-both-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let who = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
            let ran = Command::new("git").current_dir(&dir).args(who).args(args).output();
            assert!(ran.unwrap().status.success(), "{args:?}");
        };
        let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
        run(&["init", "-q"]);
        write("both", "1\n");
        write("gone", "1\n");
        write("was", "one\ntwo\nthree\n");
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "first"]);
        write("both", "2\n");
        run(&["mv", "was", "is"]);
        write("made", "new\n");
        run(&["add", "."]);
        // Edited again after it was staged.
        write("both", "3\n");
        std::fs::remove_file(dir.join("gone")).unwrap();
        write("extra", "x\n");
        std::os::unix::fs::symlink("nowhere", dir.join("link")).unwrap();

        let change = |path: &str, from: Option<&str>, state, staged| Change {
            path: path.into(),
            from: from.map(str::to_string),
            state,
            staged,
        };
        let read = |files: &[Change]| -> Vec<_> {
            let text = |t: Option<Vec<u8>>| t.map(|t| String::from_utf8(t).unwrap());
            let all = changed_contents(&dir, files).into_iter();
            all.map(|v| v.map(|(a, b)| (text(a), text(b))).unwrap()).collect()
        };
        let some = |t: &str| Some(t.to_string());
        let staged = [
            change("both", None, State::Modified, true),
            change("is", Some("was"), State::Renamed, true),
            change("made", None, State::Added, true),
        ];
        assert_eq!(
            read(&staged),
            [
                (some("1\n"), some("2\n")),
                (some("one\ntwo\nthree\n"), some("one\ntwo\nthree\n")),
                (None, some("new\n")),
            ]
        );
        let not = [
            change("both", None, State::Modified, false),
            change("gone", None, State::Deleted, false),
            change("extra", None, State::Untracked, false),
            change("link", None, State::Untracked, false),
        ];
        assert_eq!(
            read(&not),
            [
                (some("2\n"), some("3\n")),
                (some("1\n"), None),
                (None, some("x\n")),
                (None, some("nowhere")),
            ]
        );
        // One that can't be compared doesn't stop the others.
        write(".gitattributes", "extra ident\n");
        std::fs::create_dir(dir.join("inner")).unwrap();
        let odd = [
            not[2].clone(),
            change("inner/", None, State::Untracked, false),
            not[0].clone(),
        ];
        let got: Vec<_> = changed_contents(&dir, &odd).iter().map(|v| v.is_ok()).collect();
        assert_eq!(got, [false, false, true]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
