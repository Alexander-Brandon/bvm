//! The control panel's Git page: the branch, the changed files and the last commits.
//! What it knows also marks changed files in the file tree (see [`crate::ui`]).
//!
//! git runs on a thread, and only while the page or a listing of files is on screen.
//! It changes something only for a key or click on the page, or `:Commit`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::diff::{New, Part, Versions};
use crate::editor::Editor;
use crate::explorer::Focus;
use crate::git::{Change, Do, Problem, State, Status};
use crate::ide::{Menu, MenuAction};
use crate::keys::{self, ctrl};

/// How often to look again, for changes made outside bvm.
const EVERY: Duration = Duration::from_secs(5);
/// Files of a commit that are shown together.
const TOGETHER: usize = 200;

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
    /// A change was made, or not.
    Did(Do, Result<(), Problem>),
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
    /// Repositories whose filters may run, until bvm closes.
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
            .min(self.rows.len() - 1);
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
            Answer::Versions(Ok(v)) => self.show_diff(v),
            Answer::Did(what, Ok(())) => self.git_did(what),
            Answer::Did(what, Err(p)) => {
                self.git_view.working = false;
                self.git_view.stale = true;
                let why = match p {
                    Problem::NotInstalled => "git isn't installed".to_string(),
                    Problem::NotARepository => "not a git repository".to_string(),
                    Problem::Failed(why) => why,
                    Problem::Filters(_) => "not allowed".to_string(),
                };
                self.error(match what {
                    Do::Stage(_) => format!("not staged: {why}"),
                    Do::Unstage(_) => format!("not unstaged: {why}"),
                    Do::Discard(_) => format!("not discarded: {why}"),
                    Do::Commit(_) => format!("not committed: {why}"),
                });
            }
            Answer::Files(_, Err(p)) | Answer::Versions(Err(p)) => {
                self.diff_failed();
                self.error(match p {
                    Problem::NotInstalled => "git isn't installed".to_string(),
                    Problem::NotARepository => "not a git repository".to_string(),
                    Problem::Failed(why) => why,
                    Problem::Filters(_) => return,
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
        v.busy = false;
        v.took = v.asked.map_or(Duration::ZERO, |t| t.elapsed());
        v.folder = looked.folder;
        v.found = Some(looked.result);
        v.lay_out();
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
                return;
            }
            '>' | '<' => return self.step_change(c),
            's' => return self.stage_row(),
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

    /// Shows what is selected of the commit that is folded out: all of it on its own
    /// row, or one file.
    fn follow_commit(&mut self) {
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
        self.show_commit(&root, &id, &title.unwrap_or_default(), &parts, file, more);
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
    fn do_git(&mut self, what: Do) {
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
        self.ask_git(move || {
            let done = crate::git::carry_out(&root, &what);
            Answer::Did(what, done)
        });
    }

    fn git_did(&mut self, what: Do) {
        self.git_view.working = false;
        self.git_view.stale = true;
        match what {
            Do::Commit(message) => self.info(format!("committed: {message}")),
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

    /// What `s` on the selected row does.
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
            _ => Err("s stages or unstages a file"),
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
            Some("staged: s unstages it first")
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
            self.info("nothing is staged (s stages a file)");
        }
    }

    /// `:Commit message`: only with the page there, which says to which repository.
    pub(crate) fn commit(&mut self, message: &str) {
        if !self.git_shown() || self.git_view.status().is_none() {
            return self.error("open the Git page first, to see what is committed (:Git)");
        }
        if message.is_empty() {
            return self.error(":Commit needs a message");
        }
        if !self
            .git_view
            .status()
            .is_some_and(|s| s.changes.iter().any(|c| c.staged))
        {
            return self.info("nothing is staged (s stages a file)");
        }
        if !self.git_view.working {
            self.info("committing…");
        }
        self.do_git(Do::Commit(message.to_string()));
    }

    /// A click `row` rows below the page's top selects; a double click opens.
    pub(crate) fn click_git(&mut self, row: u16, x: u16, clicks: u8) {
        self.focus = Focus::Git;
        let Some(row) = row.checked_sub(1) else { return };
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
