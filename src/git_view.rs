//! The control panel's Git page: the branch, the changed files and the last commits.
//! What it knows also marks changed files in the file tree (see [`crate::ui`]).
//!
//! git runs on a thread, and only while the page or a listing of files is on screen.
//! It changes something only for a key or click on the page, or `:Commit`,
//! `:Amend`, `:Rewrite` and `:Stash`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::diff::{New, Part, Versions};
use crate::editor::{Editor, Mode};
use crate::explorer::Focus;
use crate::git::{Change, Do, Problem, State, Status};
use crate::ide::{Menu, MenuAction};
use crate::keys::{self, ctrl};

/// How often to look again, for changes made outside mmte.
const EVERY: Duration = Duration::from_secs(5);
/// Files of a commit that are shown together.
const TOGETHER: usize = 200;

/// What the keys do, as `?` lists them (see [`crate::keys_help`]).
pub(crate) const KEYS: &[(&str, &str)] = &[
    ("a", "stage or unstage"),
    ("c", "commit"),
    ("A", "amend last commit"),
    ("r", "rewrite a message"),
    ("S", "squash down to here"),
    ("s", "stash"),
    ("d", "discard changes"),
    ("p", "pull"),
    ("P", "push"),
    ("Enter", "open, fold out"),
    ("l", "into the changes"),
    ("> <", "next, prior change"),
    ("j k", "down, up"),
    ("g G", "top, bottom"),
    ("^d ^u", "half a page"),
    ("R", "look again"),
    ("q", "close"),
];

/// What a look at a folder came back with.
pub struct Looked {
    pub folder: PathBuf,
    pub result: Result<Status, Problem>,
}

/// What git answered.
pub enum Answer {
    Looked(Looked),
    /// The files of a commit, by its id.
    Files(String, Result<Vec<Change>, Problem>),
    /// What a commit did to its files, or to the first of them.
    Commit(String, Vec<Part>),
    Versions(Result<Versions, Problem>),
    /// All that is staged, or all that isn't, with the number it was asked for by.
    Group(u64, Group),
    /// A change was made, or not.
    Did(Do, Result<(), Problem>),
    /// One change in a file was staged, or unstaged, or neither.
    Part(Result<bool, Problem>),
}

/// The staged files, or the changed ones that aren't, and what changed in them.
pub struct Group {
    pub staged: bool,
    pub parts: Arc<Vec<Part>>,
    /// Files there are besides these.
    pub more: usize,
}

/// Stands in for a commit's id (see [`Editor::show_commit`]).
fn group_id(staged: bool) -> &'static str {
    if staged { "staged" } else { "changes" }
}

type Notify = Arc<dyn Fn(Answer) + Send + Sync>;

/// A row of the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Title(&'static str),
    Note(String),
    File(Change),
    /// Commits this many staged files.
    Write(usize),
    Commit {
        id: String,
        title: String,
    },
    /// A file of the commit above it.
    CommitFile(Change),
}

#[derive(Default)]
pub struct GitView {
    /// The panel shows this page.
    pub open: bool,
    /// What the last look found; `None` before the first.
    pub(crate) found: Option<Result<Status, Problem>>,
    pub(crate) rows: Vec<Row>,
    pub(crate) selected: usize,
    pub(crate) top: usize,
    /// Rows the list had when last drawn.
    pub(crate) height: usize,
    /// The folder looked at last, when, and how long it took.
    folder: PathBuf,
    asked: Option<Instant>,
    took: Duration,
    busy: bool,
    /// Something changed, so look now.
    pub(crate) stale: bool,
    /// Repositories whose filters may run, until mmte closes.
    allowed: Vec<PathBuf>,
    /// What git would have changed, had there been somewhere to send its answer.
    pub wanted: Option<Do>,
    /// git is changing something.
    working: bool,
    /// Where the marks that stage and unstage are, as last drawn.
    pub(crate) mark_x: u16,
    /// The commit whose files are listed.
    unfolded: Option<(String, Vec<Change>)>,
    /// What it did to them, once git has said.
    parts: Option<Arc<Vec<Part>>>,
    /// What Enter on a heading showed. The main area follows the selection in it.
    group: Option<Group>,
    /// How often one was asked for, and whether the last time was for Enter.
    pub group_asked: (u64, bool),
    /// git changed something, so it may be out of date.
    group_stale: bool,
    /// The document, its version and the cursor when a comparison was asked for.
    pub(crate) asked_at: Option<(u64, u64, usize)>,
    notify: Option<Notify>,
}

impl GitView {
    /// Where answers go. Without it (in tests) git is never run.
    pub fn set_notify(&mut self, notify: Notify) {
        self.notify = Some(notify);
    }

    pub fn status(&self) -> Option<&Status> {
        self.found.as_ref()?.as_ref().ok()
    }

    /// Rows above the list: the title, and the branch once it is known.
    pub(crate) fn head(&self) -> u16 {
        1 + u16::from(self.status().is_some())
    }

    pub(crate) fn is_unfolded(&self, id: &str) -> bool {
        self.unfolded.as_ref().is_some_and(|(open, _)| open == id)
    }

    fn lay_out(&mut self) {
        let before = self.rows.get(self.selected).cloned();
        self.rows.clear();
        let note = |text: &str| Row::Note(text.to_string());
        match &self.found {
            None => self.rows.push(note("Looking…")),
            Some(Err(Problem::NotInstalled)) => {
                self.rows = vec![note("Git isn't installed"), note("R looks again")];
            }
            Some(Err(Problem::NotARepository)) => self.rows.push(note("Not a git repository")),
            Some(Err(Problem::Failed(why))) => self.rows.push(note(why)),
            // Only a push says this.
            Some(Err(Problem::Behind(_))) => {}
            Some(Err(Problem::Filters(_))) => {
                self.rows = vec![
                    note("This repository's settings"),
                    note("run programs of its own."),
                    note("Enter allows it for now"),
                ];
            }
            Some(Ok(s)) => {
                for (title, staged) in [("Staged", true), ("Changes", false)] {
                    let mut files = s.changes.iter().filter(|c| c.staged == staged).peekable();
                    if files.peek().is_some() {
                        self.rows.push(Row::Title(title));
                        let first = self.rows.len();
                        self.rows.extend(files.cloned().map(Row::File));
                        if staged {
                            self.rows.push(Row::Write(self.rows.len() - first));
                        }
                    }
                }
                if s.changes.is_empty() {
                    self.rows.push(note("No changes"));
                }
                if !s.commits.is_empty() {
                    self.rows.push(Row::Title("Last commits"));
                }
                for c in &s.commits {
                    self.rows.push(Row::Commit {
                        id: c.id.clone(),
                        title: c.title.clone(),
                    });
                    if let Some((_, files)) = self.unfolded.as_ref().filter(|(id, _)| *id == c.id) {
                        self.rows.extend(files.iter().cloned().map(Row::CommitFile));
                    }
                }
            }
        }
        // On the same file or commit, wherever it is now.
        self.selected = before
            .and_then(|b| self.rows.iter().position(|r| *r == b))
            .unwrap_or(self.selected)
            .min(self.rows.len().saturating_sub(1));
    }
}

impl Editor {
    pub fn git_shown(&self) -> bool {
        self.git_view.open && !self.opts.filetree
    }

    /// Shows the page in the panel, in place of what is there, or hides it.
    pub(crate) fn show_git(&mut self, show: bool) {
        if show {
            self.hide_tree();
            self.show_search(false);
            self.show_plugins(false);
            self.show_theme(false);
            self.show_sessions(false);
            self.hide_page();
            self.git_view.stale = true;
            self.git_view.lay_out();
            self.focus = Focus::Git;
        } else if self.focus == Focus::Git {
            self.focus = Focus::Editor;
        }
        self.git_view.open = show;
    }

    /// `git.toggle` and `:Git`.
    pub(crate) fn toggle_git(&mut self) {
        let show = !(self.git_shown() && self.focus == Focus::Git);
        if show {
            self.leave_mode();
            self.explore = None;
            self.git_view.group = None;
        }
        self.show_git(show);
    }

    /// The folder to look at: the one listed, or for the page the current file's.
    fn git_folder(&self) -> Option<PathBuf> {
        if let Some(ex) = &self.explore {
            return Some(ex.dir.clone());
        }
        if self.tree_shown() {
            return self.tree.as_ref().map(|t| t.dir.clone());
        }
        if !self.git_shown() {
            // A comparison needs to know of new commits.
            return self.diff_path()?.parent().map(Path::to_path_buf);
        }
        let file = self.doc.path.as_deref().and_then(|p| p.canonicalize().ok());
        let folder = file.and_then(|p| p.parent().map(Path::to_path_buf));
        folder.or_else(|| std::env::current_dir().ok())
    }

    /// Looks again when it is time to. The main loop calls this after each batch.
    pub fn git_tick(&mut self) {
        let Some(folder) = self.git_folder() else { return };
        let v = &mut self.git_view;
        let Some(notify) = v.notify.clone().filter(|_| !v.busy) else {
            return;
        };
        // A large repository is asked less often. Without git, only when told to.
        let missing = matches!(v.found, Some(Err(Problem::NotInstalled)));
        let wait = EVERY.max(v.took * 10);
        let due = !missing && (folder != v.folder || v.asked.is_none_or(|t| t.elapsed() >= wait));
        if !v.stale && !due {
            return;
        }
        v.stale = false;
        v.busy = true;
        v.asked = Some(Instant::now());
        v.folder = folder.clone();
        let allowed = v.allowed.clone();
        std::thread::spawn(move || {
            let result = crate::git::look(&folder, &allowed);
            notify(Answer::Looked(Looked { folder, result }));
        });
    }

    /// Runs `f`, which asks git something, on a thread.
    fn ask_git(&mut self, f: impl FnOnce() -> Answer + Send + 'static) {
        if let Some(notify) = self.git_view.notify.clone() {
            std::thread::spawn(move || notify(f()));
        }
    }

    pub fn git_answered(&mut self, answer: Answer) {
        match answer {
            Answer::Looked(l) => self.git_looked(l),
            Answer::Files(id, Ok(files)) => {
                self.git_view.unfolded = Some((id.clone(), files.clone()));
                self.git_view.parts = None;
                self.git_view.lay_out();
                let Some(root) = self.git_view.status().map(|s| s.root.clone()) else {
                    return;
                };
                self.ask_git(move || {
                    let files = &files[..files.len().min(TOGETHER)];
                    let read = crate::git::commit_contents(&root, &id, files);
                    let parts = files.iter().cloned().zip(read).map(|(c, v)| Part::new(c, v));
                    Answer::Commit(id, parts.collect())
                });
            }
            Answer::Commit(id, parts) => {
                if self.git_view.is_unfolded(&id) {
                    self.git_view.parts = Some(Arc::new(parts));
                    self.follow_commit();
                }
            }
            Answer::Group(asked, group) => self.group_read(asked, group),
            Answer::Versions(Ok(v)) => self.show_diff(v),
            Answer::Part(done) => {
                self.git_view.working = false;
                self.git_view.group_stale = true;
                self.git_view.stale = true;
                match done {
                    Ok(true) => self.info("staged this change"),
                    Ok(false) => self.info("unstaged this change"),
                    Err(Problem::Failed(why)) => self.error(format!("not staged: {why}")),
                    Err(_) => self.error("not staged: not a git repository"),
                }
            }
            Answer::Did(what, Ok(())) => self.git_did(what),
            Answer::Did(what, Err(p)) => {
                self.git_view.working = false;
                self.git_view.stale = true;
                // Only while the user is on the page: elsewhere the keys being typed
                // would answer it.
                let here = self.focus == Focus::Git && self.git_shown();
                if let (Problem::Behind(n), true) = (&p, here && self.ide.menu.is_none() && self.mode == Mode::Normal) {
                    self.message = None;
                    return self.ask_behind(what, *n);
                }
                let why = match p {
                    Problem::NotInstalled => "git isn't installed".to_string(),
                    Problem::NotARepository => "not a git repository".to_string(),
                    Problem::Failed(why) => why,
                    Problem::Filters(_) => "not allowed".to_string(),
                    Problem::Behind(_) => "the remote branch has commits that aren't here".to_string(),
                };
                self.error(match what {
                    Do::Stage(_) => format!("not staged: {why}"),
                    Do::Unstage(_) => format!("not unstaged: {why}"),
                    Do::Discard(_) => format!("not discarded: {why}"),
                    Do::Commit(_) => format!("not committed: {why}"),
                    Do::Amend { .. } => format!("not amended: {why}"),
                    Do::Stash(_) => format!("not stashed: {why}"),
                    Do::Squash { .. } => format!("not squashed: {why}"),
                    Do::Rewrite { .. } => format!("not rewritten: {why}"),
                    Do::Push { .. } => format!("push failed: {why}"),
                    Do::Pull { .. } => format!("pull failed: {why}"),
                });
            }
            Answer::Files(_, Err(p)) | Answer::Versions(Err(p)) => {
                self.diff_failed();
                self.error(match p {
                    Problem::NotInstalled => "git isn't installed".to_string(),
                    Problem::NotARepository => "not a git repository".to_string(),
                    Problem::Failed(why) => why,
                    Problem::Filters(_) | Problem::Behind(_) => return,
                })
            }
        }
    }

    /// Compares the current file with the last commit.
    pub(crate) fn compare_with_commit(&mut self) {
        let Some(path) = self.doc.path.clone() else {
            return self.info("this file has no name yet");
        };
        self.git_view.asked_at = Some((self.doc.id, self.doc.version, self.cursor));
        self.ask_committed(path.canonicalize().unwrap_or(path));
    }

    /// Has git stage the change at `lines` of the file here, or unstage it.
    pub(crate) fn stage_part(&mut self, path: PathBuf, lines: (usize, usize)) {
        if self.git_view.working {
            return self.info("git is still busy with the last change");
        }
        self.git_view.working = self.git_view.notify.is_some();
        let now = self.doc.full_text();
        self.ask_git(move || Answer::Part(crate::git::stage_part(&path, &now, lines)));
    }

    /// Asks for the last commit's version of a file that is open.
    pub(crate) fn ask_committed(&mut self, path: PathBuf) {
        self.ask_git(move || {
            let old = crate::git::committed(&path);
            Answer::Versions(old.map(|old| Versions {
                path,
                titles: ["last commit".into(), "now".into()],
                commit: old.commit,
                old: old.text,
                new: New::Open,
            }))
        });
    }

    /// Takes in what a look found.
    fn git_looked(&mut self, looked: Looked) {
        let v = &mut self.git_view;
        let group = |v: &GitView| {
            let staged = v.group.as_ref()?.staged;
            Some(
                v.status()?
                    .changes
                    .iter()
                    .filter(|c| c.staged == staged)
                    .cloned()
                    .collect(),
            )
        };
        let before: Option<Vec<Change>> = group(v);
        v.busy = false;
        v.took = v.asked.map_or(Duration::ZERO, |t| t.elapsed());
        v.folder = looked.folder;
        v.found = Some(looked.result);
        v.lay_out();
        if std::mem::take(&mut v.group_stale) || group(v) != before {
            if let Some(staged) = v.group.as_ref().map(|g| g.staged) {
                self.ask_group(staged, false);
            }
        }
        let v = &self.git_view;
        let newer = v.status().map(|s| (s.root.clone(), s.commit.clone()));
        if let Some((root, commit)) = newer {
            if let Some(path) = self.diff_is_behind(&root, commit) {
                self.ask_committed(path);
            }
        }
    }

    pub(crate) fn git_key(&mut self, c: char) {
        let v = &mut self.git_view;
        let last = v.rows.len().saturating_sub(1);
        let half = (v.height / 2).max(1);
        v.selected = match c {
            'j' | keys::DOWN => v.selected + 1,
            'k' | keys::UP => v.selected.saturating_sub(1),
            'g' | keys::HOME => 0,
            'G' | keys::END => last,
            c if c == ctrl('d') || c == keys::PAGE_DOWN => v.selected + half,
            c if c == ctrl('u') || c == keys::PAGE_UP => v.selected.saturating_sub(half),
            'R' => {
                v.stale = true;
                v.group_stale = true;
                return;
            }
            '>' | '<' => return self.step_change(c),
            'a' => return self.stage_row(),
            'A' => return self.type_amend(),
            's' => return self.type_stash(),
            'S' => return self.ask_squash(),
            'r' => return self.type_rewrite(),
            'p' => return self.pull(),
            'P' => return self.push(),
            'd' => return self.ask_discard(),
            'c' => return self.type_commit(),
            'l' | keys::RIGHT => {
                if self.diff_here() == Some(true) {
                    self.enter_versions();
                }
                return;
            }
            '\n' | keys::ENTER => return self.open_git_row(),
            ':' => return self.command_key(c),
            'q' | keys::ESC => return self.show_git(false),
            _ => return,
        }
        .min(last);
        self.follow_commit();
    }

    /// Asks for all that is staged, or all that isn't. `enter` is whether it is to be
    /// shown, and not only brought up to date.
    fn ask_group(&mut self, staged: bool, enter: bool) {
        let v = &mut self.git_view;
        let Some(s) = v.status() else { return };
        let root = s.root.clone();
        let mut files: Vec<Change> = s.changes.iter().filter(|c| c.staged == staged).cloned().collect();
        let more = files.len().saturating_sub(TOGETHER);
        files.truncate(TOGETHER);
        // What was asked for before is out of date.
        v.group_asked = (v.group_asked.0 + 1, enter);
        let asked = v.group_asked.0;
        if files.is_empty() {
            v.group = None;
            if self.shows_commit(group_id(staged)).is_some() {
                let focus = self.focus;
                self.close_diff();
                self.focus = focus;
            }
            return;
        }
        self.ask_git(move || {
            let read = crate::git::changed_contents(&root, &files);
            let parts = files.into_iter().zip(read).map(|(c, v)| Part::new(c, v));
            let parts = Arc::new(parts.collect());
            Answer::Group(asked, Group { staged, parts, more })
        });
    }

    fn group_read(&mut self, asked: u64, group: Group) {
        let (last, enter) = self.git_view.group_asked;
        if asked != last {
            return;
        }
        let id = group_id(group.staged);
        if !enter {
            // Closed or changed to another since.
            let Some(old) = self.git_view.group.as_mut().filter(|g| g.staged == group.staged) else {
                return;
            };
            let same = |(a, b): (&Part, &Part)| a.change == b.change && a.old == b.old && a.new == b.new;
            if old.parts.len() == group.parts.len() && old.parts.iter().zip(group.parts.iter()).all(same) {
                return;
            }
            *old = group;
            let Some(whole) = self.shows_commit(id) else { return };
            let focus = std::mem::replace(&mut self.focus, Focus::Git);
            let first = self.outdate_versions();
            // The file shown may have gone from the list, and the selection with it.
            if !self.follow_group() {
                self.show_group(None);
            }
            if self.shows_commit(id) == Some(whole) {
                self.versions_from(first);
            }
            self.focus = focus;
            return;
        }
        if self.focus != Focus::Git || !self.git_shown() {
            // Gone from the page since: this would cover what is being done now.
            return;
        }
        self.git_view.group = Some(group);
        if self.shows_commit(id).is_some() {
            self.outdate_versions();
        }
        if self.opts.dock {
            self.follow_group();
            return;
        }
        // A box is in front of the code, so it makes way.
        self.show_group(None);
        self.git_view.group = None;
        self.enter_versions();
    }

    /// Shows the files of the group that is open, or one of them.
    fn show_group(&mut self, file: Option<usize>) {
        let v = &self.git_view;
        let (Some(s), Some(g)) = (v.status(), &v.group) else {
            return;
        };
        let (before, after) = if g.staged {
            ("last commit", "staged")
        } else {
            ("staged or committed", "as saved")
        };
        let after = match file {
            Some(n) => format!("{} {after}", g.parts[n].change.path),
            None => after.to_string(),
        };
        let (root, id, parts, more) = (s.root.clone(), group_id(g.staged), g.parts.clone(), g.more);
        self.show_commit(&root, id, [before.into(), after], &parts, file, more);
    }

    /// Shows what is selected of that group. Returns whether anything of it is.
    fn follow_group(&mut self) -> bool {
        let v = &self.git_view;
        let Some(g) = v.group.as_ref().filter(|_| self.focus == Focus::Git) else {
            return false;
        };
        let file = match v.rows.get(v.selected) {
            Some(Row::Title(t)) if *t == if g.staged { "Staged" } else { "Changes" } => None,
            Some(Row::File(c)) => match g.parts.iter().position(|p| p.change == *c) {
                Some(n) => Some(n),
                None => return false,
            },
            _ => return false,
        };
        self.show_group(file);
        true
    }

    /// Shows what is selected of the commit that is folded out: all of it on its own
    /// row, or one file. The same goes for the files under a heading that Enter opened.
    fn follow_commit(&mut self) {
        if self.follow_group() {
            return;
        }
        let v = &self.git_view;
        let (Some(s), Some(parts), Some((open, files))) = (v.status(), &v.parts, &v.unfolded) else {
            return;
        };
        if self.focus != Focus::Git {
            return;
        }
        let file = match v.rows.get(v.selected) {
            Some(Row::Commit { id, .. }) if id == open => None,
            Some(Row::CommitFile(c)) => match parts.iter().position(|p| p.change == *c) {
                Some(n) => Some(n),
                // Past those read. Enter asks for it.
                None => return,
            },
            _ => return,
        };
        let title = s.commits.iter().find(|c| c.id == *open).map(|c| c.title.clone());
        let more = files.len().saturating_sub(parts.len());
        let (root, id, parts) = (s.root.clone(), open.clone(), parts.clone());
        let after = match file {
            Some(n) => format!("{} at {id}", parts[n].change.path),
            None => format!("{id} {}", title.unwrap_or_default()),
        };
        self.show_commit(&root, &id, [format!("before {id}"), after], &parts, file, more);
    }

    fn open_git_row(&mut self) {
        let v = &mut self.git_view;
        if let Some(Err(Problem::Filters(root))) = &v.found {
            v.allowed.push(root.clone());
            v.stale = true;
            return;
        }
        let (Some(Ok(s)), Some(row)) = (&v.found, v.rows.get(v.selected)) else {
            return;
        };
        let root = s.root.clone();
        let c = match row {
            Row::File(c) => c.clone(),
            Row::Commit { id, .. } => {
                let id = id.clone();
                if v.is_unfolded(&id) {
                    if v.parts.is_some() && self.shows_commit(&id) != Some(true) {
                        // Closed since, or another file is in front.
                        return self.follow_commit();
                    }
                    if self.shows_commit(&id).is_some() {
                        self.close_diff();
                    }
                    let v = &mut self.git_view;
                    (v.unfolded, v.parts) = (None, None);
                    return v.lay_out();
                }
                return self.ask_git(move || {
                    let files = crate::git::commit_files(&root, &id);
                    Answer::Files(id, files)
                });
            }
            Row::CommitFile(c) => {
                let (Some((id, _)), c) = (v.unfolded.clone(), c.clone()) else {
                    return;
                };
                if v.parts.iter().any(|p| p.iter().any(|p| p.change == c)) {
                    self.follow_commit();
                    return self.enter_versions();
                }
                return self.ask_git(move || {
                    let versions = crate::git::commit_versions(&root, &id, &c);
                    Answer::Versions(versions.map(|(old, new)| Versions {
                        path: root.join(&c.path),
                        titles: [format!("before {id}"), format!("{} at {id}", c.path)],
                        commit: None,
                        old,
                        new: New::Text(new),
                    }))
                });
            }
            Row::Write(_) => return self.type_commit(),
            Row::Title(title @ ("Staged" | "Changes")) => {
                let staged = *title == "Staged";
                if self.opts.dock && self.shows_commit(group_id(staged)) == Some(true) {
                    self.git_view.group = None;
                    return self.close_diff();
                }
                return self.ask_group(staged, true);
            }
            Row::Title(_) | Row::Note(_) => return,
        };
        let path = root.join(&c.path);
        if path.is_dir() {
            // Another repository inside this one is listed as a folder.
            self.explore(&path.to_string_lossy());
        } else if path.exists() {
            self.open_from_listing(&path);
            let here = self.doc.path.as_deref();
            if here.is_some_and(|p| crate::buffers::same_file(p, &path)) {
                self.compare_with_commit();
            }
        } else {
            // Gone from disk, whatever was staged before that.
            self.ask_git(move || {
                let old = crate::git::committed(&path);
                Answer::Versions(old.map(|old| Versions {
                    path,
                    titles: ["last commit".into(), format!("{} is deleted", c.path)],
                    commit: old.commit,
                    old: old.text,
                    new: New::Text(None),
                }))
            });
        }
    }

    /// Has git change something in the repository shown.
    pub(crate) fn do_git(&mut self, what: Do) {
        let Some(root) = self.git_view.status().map(|s| s.root.clone()) else {
            return;
        };
        if self.git_view.working {
            return self.info("git is still busy with the last change");
        }
        if self.git_view.notify.is_none() {
            self.git_view.wanted = Some(what);
            return;
        }
        self.git_view.working = true;
        match &what {
            Do::Push { to, .. } => self.info(format!("pushing to {to}…")),
            Do::Pull { from, .. } => self.info(format!("pulling from {from}…")),
            _ => {}
        }
        self.ask_git(move || {
            let done = crate::git::carry_out(&root, &what);
            Answer::Did(what, done)
        });
    }

    fn git_did(&mut self, what: Do) {
        self.git_view.working = false;
        self.git_view.stale = true;
        self.git_view.group_stale = true;
        match what {
            Do::Commit(message) => self.info(format!("committed: {message}")),
            Do::Amend { message, .. } => self.info(format!("amended: {message}")),
            Do::Stash(_) => self.info("stashed: `git stash pop` brings it back"),
            Do::Rewrite { title, .. } => self.info(format!("rewritten: {title}")),
            Do::Push { branch, to, .. } => self.info(format!("pushed {branch} to {to}")),
            Do::Pull { from, .. } => self.info(format!("pulled: up to date with {from}")),
            Do::Squash { count, .. } => self.info(format!("squashed {count} commits into one")),
            Do::Discard(c) => self.info(format!("discarded the changes in {}", c.path)),
            Do::Stage(files) => {
                let unsaved = files.iter().find(|c| self.has_unsaved(c));
                if let Some(c) = unsaved {
                    let text = format!("staged {} as saved: it has unsaved changes", c.path);
                    self.info(text);
                }
            }
            Do::Unstage(_) => {}
        }
    }

    /// Whether the file is open here with changes that aren't on disk.
    fn has_unsaved(&self, c: &Change) -> bool {
        let Some(path) = self.git_view.status().map(|s| s.root.join(&c.path)) else {
            return false;
        };
        let docs = std::iter::once(&self.doc).chain(self.parked.iter().map(|p| &p.doc));
        docs.filter(|d| d.is_modified())
            .filter_map(|d| d.path.as_deref())
            .any(|p| crate::buffers::same_file(p, &path))
    }

    /// What `a` on the selected row does.
    fn row_change(&self) -> Result<Do, &'static str> {
        let v = &self.git_view;
        let status = v.status().ok_or("nothing to stage")?;
        // A folder that git doesn't look into has a repository of its own.
        let nested = |c: &Change| c.state == State::Untracked && status.root.join(&c.path).is_dir();
        match v.rows.get(v.selected) {
            Some(Row::File(c)) if c.staged => Ok(Do::Unstage(vec![c.clone()])),
            Some(Row::File(c)) if nested(c) => Err("that is a repository of its own"),
            Some(Row::File(c)) => Ok(Do::Stage(vec![c.clone()])),
            Some(Row::Title(title @ ("Staged" | "Changes"))) => {
                let staged = *title == "Staged";
                let all = status.changes.iter().filter(|c| c.staged == staged);
                // Staging a file in conflict says that it is solved: only one by one.
                let all = all
                    .filter(|c| c.state != State::Conflict && !nested(c))
                    .cloned()
                    .collect();
                Ok(if staged { Do::Unstage(all) } else { Do::Stage(all) })
            }
            _ => Err("a stages or unstages a file"),
        }
    }

    fn stage_row(&mut self) {
        match self.row_change() {
            Ok(what) => self.do_git(what),
            Err(why) => self.info(why),
        }
    }

    fn ask_discard(&mut self) {
        let v = &self.git_view;
        let (Some(s), Some(Row::File(c))) = (v.status(), v.rows.get(v.selected)) else {
            return self.info("d discards the changes in a file");
        };
        let (c, path) = (c.clone(), s.root.join(&c.path));
        let why_not = if c.staged {
            Some("staged: a unstages it first")
        } else if c.state == State::Conflict {
            Some("in conflict: solve that in the file")
        } else if c.state == State::Added {
            Some("only its name is staged, so there is nothing to go back to")
        } else if path.is_dir() {
            Some("that is a repository of its own")
        } else if self.has_unsaved(&c) {
            Some("it has unsaved changes here: save or undo them first")
        } else {
            None
        };
        if let Some(why) = why_not {
            return self.info(why);
        }
        let (title, yes) = match c.state {
            State::Untracked => (format!("Delete {}? git has no copy of it", c.path), "Delete the file"),
            State::Deleted => (format!("Bring back {}?", c.path), "Bring it back"),
            _ => (format!("Discard the changes in {}?", c.path), "Discard them for good"),
        };
        // First what loses nothing, as Enter takes it.
        let no = if c.state == State::Deleted {
            "Leave it"
        } else {
            "Keep it"
        };
        let items = [no, yes].map(|i| (i.to_string(), String::new())).to_vec();
        self.open_menu(Menu::new(title, items, MenuAction::Discard { change: c }));
    }

    /// The answer to [`Editor::ask_discard`] was yes.
    pub(crate) fn discard(&mut self, change: Change) {
        // Not something else that has happened to it since.
        let same = self.git_view.status().is_some_and(|s| s.changes.contains(&change));
        if !same {
            return self.info("not discarded: the file changed since");
        }
        self.do_git(Do::Discard(change));
    }

    fn type_commit(&mut self) {
        if self
            .git_view
            .status()
            .is_some_and(|s| s.changes.iter().any(|c| c.staged))
        {
            self.open_cmdline(':', "Commit ".into(), None, None);
        } else {
            self.info("nothing is staged (a stages a file)");
        }
    }

    /// Whether the page is there, which says to which repository a command is.
    fn git_page_ready(&mut self) -> bool {
        let ready = self.git_shown() && self.git_view.status().is_some();
        if !ready {
            self.error("open the Git page first, to see what this changes (:Git)");
        }
        ready
    }

    /// `:Commit message`.
    pub(crate) fn commit(&mut self, message: &str) {
        if !self.git_page_ready() {
            return;
        }
        if message.is_empty() {
            return self.error(":Commit needs a message");
        }
        if !self
            .git_view
            .status()
            .is_some_and(|s| s.changes.iter().any(|c| c.staged))
        {
            return self.info("nothing is staged (a stages a file)");
        }
        if !self.git_view.working {
            self.info("committing…");
        }
        self.do_git(Do::Commit(message.to_string()));
    }

    /// `:Amend ` with the last commit's title, to change or leave.
    fn type_amend(&mut self) {
        match self.git_view.status().and_then(|s| s.commits.first()) {
            Some(c) => {
                let text = format!("Amend {}", c.title);
                self.open_cmdline(':', text, None, None);
            }
            None => self.info("there is no commit to amend yet"),
        }
    }

    /// `:Amend message`: with nothing staged it only changes the title.
    pub(crate) fn amend(&mut self, message: &str) {
        if !self.git_page_ready() {
            return;
        }
        if message.is_empty() {
            return self.error(":Amend needs a message");
        }
        let Some(head) = self.git_view.status().and_then(|s| s.commit.clone()) else {
            return self.info("there is no commit to amend yet");
        };
        if !self.git_view.working {
            self.info("amending…");
        }
        let message = message.to_string();
        self.do_git(Do::Amend { head, message });
    }

    /// `:Rewrite ` with the selected commit's id and title.
    fn type_rewrite(&mut self) {
        let v = &self.git_view;
        let (Some(_), Some(Row::Commit { id, title })) = (v.status(), v.rows.get(v.selected)) else {
            return self.info("r on a commit rewrites its message");
        };
        let text = format!("Rewrite {id} {title}");
        self.open_cmdline(':', text, None, None);
    }

    /// `:Rewrite id title`. The id is there as the list can change while one types.
    pub(crate) fn rewrite(&mut self, args: &str) {
        if !self.git_page_ready() {
            return;
        }
        let (id, title) = args.split_once(' ').unwrap_or((args, ""));
        let title = title.trim();
        if title.is_empty() {
            return self.error(":Rewrite needs a commit and a message");
        }
        let Some(s) = self.git_view.status() else { return };
        let (Some(head), Some(at)) = (s.commit.clone(), s.commits.iter().position(|c| c.id == id)) else {
            let text = format!("{id} isn't one of the commits listed");
            return self.error(text);
        };
        if s.commits[at].title == title {
            return self.info("not rewritten: the message is the same");
        }
        let what = Do::Rewrite {
            head,
            id: id.to_string(),
            count: at + 1,
            title: title.to_string(),
        };
        self.do_git(what);
    }

    /// Why the changes can't be stashed.
    fn cannot_stash(&self) -> Option<String> {
        let changes = self.git_view.status().map_or(&[][..], |s| &s.changes);
        let mut tracked = changes.iter().filter(|c| c.state != State::Untracked).peekable();
        if tracked.peek().is_none() {
            return Some(if changes.is_empty() {
                "no changes to stash".into()
            } else {
                "only new files, which a stash leaves out (a stages one first)".into()
            });
        }
        let unsaved = tracked.find(|c| self.has_unsaved(c))?;
        Some(format!("{} has unsaved changes: save or undo them first", unsaved.path))
    }

    fn type_stash(&mut self) {
        match self.cannot_stash() {
            Some(why) => self.info(why),
            None => self.open_cmdline(':', "Stash ".into(), None, None),
        }
    }

    /// `:Stash message`, or without one.
    pub(crate) fn stash(&mut self, message: &str) {
        if !self.git_page_ready() {
            return;
        }
        if let Some(why) = self.cannot_stash() {
            return self.info(why);
        }
        self.do_git(Do::Stash(message.to_string()));
    }

    /// Takes in what is new in the branch this one follows.
    fn pull(&mut self) {
        let Some(s) = self.git_view.status() else { return };
        let Some(from) = s.follows.clone() else {
            let text = format!("{} follows no remote branch to pull from", s.branch);
            return self.info(text);
        };
        self.do_git(Do::Pull { from, merge: false });
    }

    /// Sends the branch's commits to its remote one. Asks only when that has some that
    /// aren't here.
    fn push(&mut self) {
        let Some(s) = self.git_view.status() else { return };
        let branch = s.branch.clone();
        let Some(head) = s.commit.clone() else {
            return self.info("there is no commit to push yet");
        };
        if branch == "detached" {
            return self.info("not on a branch, so there is nothing to push");
        }
        let behind = s.behind;
        let (new_on, to) = if let Some(to) = s.follows.clone() {
            if s.upstream && s.ahead == 0 && behind == 0 {
                return self.info(format!("nothing to push: {to} has it all"));
            }
            (None, to)
        } else {
            let remote = match &s.remotes[..] {
                [] => return self.info("this repository has no remote to push to"),
                [one] => one.clone(),
                many if many.iter().any(|r| r == "origin") => "origin".to_string(),
                _ => return self.info("several remotes: push once in the terminal to choose one"),
            };
            let to = format!("{remote}/{branch}");
            (Some(remote), to)
        };
        let what = Do::Push {
            head,
            branch,
            new_on,
            to,
            dropping: None,
        };
        if behind > 0 {
            self.ask_behind(what, behind);
        } else {
            self.do_git(what);
        }
    }

    /// Asks what to do about the `behind` commits that stop `push`.
    fn ask_behind(&mut self, push: Do, behind: usize) {
        let Do::Push {
            head,
            branch,
            new_on,
            to,
            ..
        } = push
        else {
            return;
        };
        let (commits, them) = if behind == 1 {
            ("1 commit".to_string(), "it")
        } else {
            (format!("{behind} commits"), "them")
        };
        let title = format!("{to} has {commits} that {branch} doesn't");
        // First what changes nothing, as Enter takes it.
        let items = [
            "Cancel".to_string(),
            format!("Pull {them} in"),
            format!("Force push, dropping {them}"),
        ];
        let pull = Do::Pull {
            from: to.clone(),
            merge: true,
        };
        let force = Do::Push {
            head,
            branch,
            new_on,
            to,
            dropping: Some(behind),
        };
        let items = items.map(|i| (i, String::new())).to_vec();
        self.open_menu(Menu::new(title, items, MenuAction::Behind { pull, force }));
    }

    /// Asks before making one commit of the selected one and all newer ones.
    fn ask_squash(&mut self) {
        let v = &self.git_view;
        let (Some(s), Some(Row::Commit { id, .. })) = (v.status(), v.rows.get(v.selected)) else {
            return self.info("S on a commit squashes it and the newer ones into one");
        };
        let (Some(head), Some(at)) = (s.commit.clone(), s.commits.iter().position(|c| c.id == *id)) else {
            return;
        };
        if at == 0 {
            return self.info("nothing newer to squash: select an older commit");
        }
        let count = at + 1;
        let mut title = format!("Squash the last {count} commits into one?");
        if s.upstream && count > s.ahead {
            title += &format!(" Already pushed: {}", count - s.ahead);
        }
        let oldest = id.clone();
        let what = Do::Squash { head, oldest, count };
        // First what changes nothing, as Enter takes it.
        let items = ["Keep them", "Squash them"].map(|i| (i.to_string(), String::new()));
        self.open_menu(Menu::new(title, items.to_vec(), MenuAction::Git { what }));
    }

    /// A click `row` rows below the page's top selects; a double click opens.
    pub(crate) fn click_git(&mut self, row: u16, x: u16, clicks: u8) {
        self.focus = Focus::Git;
        let Some(row) = row.checked_sub(self.git_view.head()) else {
            return;
        };
        let at = self.git_view.top + row as usize;
        if at < self.git_view.rows.len() {
            self.git_view.selected = at;
            let marked = matches!(self.git_view.rows[at], Row::File(_) | Row::Title("Staged" | "Changes"));
            if marked && x.abs_diff(self.git_view.mark_x) <= 1 {
                // The second click of two would be on what moved up there.
                if clicks == 1 {
                    self.stage_row();
                }
            } else if clicks == 2 {
                self.open_git_row();
            } else {
                self.follow_commit();
            }
        }
    }
}
