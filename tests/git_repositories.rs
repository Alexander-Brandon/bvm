//! Exercise the Git panel with two independent worktrees and local bare remotes.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use mmte::document::Document;
use mmte::editor::Editor;
use mmte::git_view::Answer;

struct Workspace(PathBuf);

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim_end().to_string()
}

fn receive(ed: &mut Editor, rx: &mpsc::Receiver<Answer>) {
    let answer = rx.recv_timeout(Duration::from_secs(10)).expect("Git reply");
    if let Answer::Did(what, Err(why)) = &answer {
        panic!("{what:?} failed: {why:?}");
    }
    ed.git_answered(answer);
}

fn refresh(ed: &mut Editor, rx: &mpsc::Receiver<Answer>, root: &Path) {
    ed.git_tick();
    receive(ed, rx);
    assert_eq!(ed.git_view.status().unwrap().root, root);
}

#[test]
fn stage_commit_and_push_each_project_to_its_own_remote() {
    let dir = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("mmte-workspace-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let _workspace = Workspace(dir.clone());
    let projects = dir.join("projects");
    fs::create_dir(&projects).unwrap();
    for name in ["editor", "plugin"] {
        let root = projects.join(name);
        let remote = dir.join(format!("{name}.git"));
        git(&dir, &["init", "--bare", remote.to_str().unwrap()]);
        git(&projects, &["init", name]);
        git(&root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        git(&root, &["config", "user.name", "Test"]);
        git(&root, &["config", "user.email", "test@example.org"]);
        git(&root, &["config", "commit.gpgsign", "false"]);
        git(&root, &["config", "core.hooksPath", "/dev/null"]);
        git(&root, &["remote", "add", "origin", remote.to_str().unwrap()]);
        fs::write(root.join("same.txt"), name).unwrap();
    }
    let mut ed = Editor::new(Document::empty());
    let (tx, rx) = mpsc::channel();
    ed.git_view.set_notify(Arc::new(move |answer| {
        let _ = tx.send(answer);
    }));
    ed.explore(projects.to_str().unwrap());
    ed.run_ex("Git");
    receive(&mut ed, &rx);
    for name in ["editor", "plugin"] {
        let root = projects.join(name);
        if name == "plugin" {
            ed.type_keys("gj<CR>");
        }
        refresh(&mut ed, &rx, &root);
        ed.type_keys("a");
        receive(&mut ed, &rx);
        refresh(&mut ed, &rx, &root);
        assert!(ed.git_view.status().unwrap().changes[0].staged);
        if name == "editor" {
            assert!(git(&projects.join("plugin"), &["diff", "--cached", "--name-only"]).is_empty());
        }
        ed.run_ex(&format!("Commit save {name}"));
        receive(&mut ed, &rx);
        refresh(&mut ed, &rx, &root);
        // Exercise both the push row below "No changes" and the shortcut.
        ed.type_keys(if name == "editor" { "j<CR>" } else { "P" });
        receive(&mut ed, &rx);
        refresh(&mut ed, &rx, &root);
        assert_eq!(git(&dir.join(format!("{name}.git")), &["show", "main:same.txt"]), name);
    }
}

#[test]
fn a_disappearing_worktree_cannot_redirect_a_commit_to_its_parent() {
    let dir = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("mmte-nested-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let _workspace = Workspace(dir.clone());
    git(&dir, &["init"]);
    git(&dir, &["init", "child"]);
    let child = dir.join("child");
    let root = mmte::git::look(&child, &[]).unwrap().root;
    fs::rename(child.join(".git"), dir.join("moved")).unwrap();
    let result = mmte::git::carry_out(&root, &mmte::git::Do::Commit("child only".into()));
    assert!(matches!(result, Err(mmte::git::Problem::Failed(why)) if why.contains("working tree changed")));
}

/// Repositories `a` and `b` in one folder, each with a file `<name>.txt` that isn't committed.
fn pair(name: &str) -> (Editor, mpsc::Receiver<Answer>, Workspace) {
    let dir = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("mmte-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    for name in ["a", "b"] {
        git(&dir, &["init", name]);
        fs::write(dir.join(name).join(format!("{name}.txt")), name).unwrap();
    }
    let mut ed = Editor::new(Document::open(&dir.join("a/a.txt"), None).unwrap());
    let (tx, rx) = mpsc::channel();
    ed.git_view.set_notify(Arc::new(move |answer| {
        let _ = tx.send(answer);
    }));
    ed.explore(dir.to_str().unwrap());
    ed.run_ex("Git");
    receive(&mut ed, &rx);
    refresh(&mut ed, &rx, &dir.join("a"));
    (ed, rx, Workspace(dir))
}

fn screen(ed: &mut Editor) -> Vec<String> {
    use ratatui_core::{backend::TestBackend, terminal::Terminal};
    let mut term = Terminal::new(TestBackend::new(100, 25)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    let cells = term.backend().buffer().content.chunks(100);
    cells.map(|r| r.iter().map(|c| c.symbol()).collect()).collect()
}

#[test]
fn reopening_the_page_follows_the_current_file_unless_one_was_picked() {
    let (mut ed, rx, dir) = pair("follow");
    let (a, b) = (dir.0.join("a"), dir.0.join("b"));
    ed.type_keys("q");
    ed.run_ex(&format!("e {}", b.join("b.txt").display()));
    ed.run_ex("Git");
    // At once: no key may act on `a` until the scan is done.
    assert!(ed.git_view.status().is_none());
    receive(&mut ed, &rx);
    refresh(&mut ed, &rx, &b);

    ed.type_keys("gg<CR>");
    refresh(&mut ed, &rx, &a);
    ed.type_keys("q");
    ed.run_ex("Git");
    receive(&mut ed, &rx);
    refresh(&mut ed, &rx, &a);
}

#[test]
fn refreshing_drops_repositories_that_are_gone() {
    let (mut ed, rx, dir) = pair("gone");
    let listed = |ed: &mut Editor, name: &str| screen(ed).iter().any(|l| l.contains(name));
    fs::rename(dir.0.join("b"), dir.0.join("renamed")).unwrap();
    ed.type_keys("R");
    receive(&mut ed, &rx);
    refresh(&mut ed, &rx, &dir.0.join("a"));
    assert!(listed(&mut ed, "renamed"));
    assert!(!screen(&mut ed).iter().any(|l| l.split_whitespace().any(|w| w == "b")));
    // The active one too.
    fs::remove_dir_all(dir.0.join("a")).unwrap();
    ed.type_keys("R");
    receive(&mut ed, &rx);
    refresh(&mut ed, &rx, &dir.0.join("renamed"));
}

#[test]
fn a_listing_beside_the_page_has_its_own_marks() {
    let (mut ed, rx, dir) = pair("beside");
    ed.explore(dir.0.join("b").to_str().unwrap());
    ed.git_tick();
    receive(&mut ed, &rx);
    let lines = screen(&mut ed);
    let line = lines.iter().find(|l| l.contains("b.txt")).unwrap();
    assert!(line.trim_end().ends_with(['?', 'U', 'A']), "{line:?}");
    // The page still shows the one that is active.
    assert_eq!(ed.git_view.status().unwrap().root, dir.0.join("a"));
}

#[test]
fn a_refresh_cannot_redirect_an_open_commit_to_another_repository() {
    let (mut ed, rx, dir) = pair("commit-switch");
    let (a, b) = (dir.0.join("a"), dir.0.join("b"));
    for root in [&a, &b] {
        git(root, &["add", "."]);
    }
    ed.type_keys("R");
    receive(&mut ed, &rx);
    refresh(&mut ed, &rx, &a);
    fs::remove_dir_all(&a).unwrap();
    // Start typing while the scan is still in flight.
    ed.type_keys("Rcfor project A");
    receive(&mut ed, &rx);
    refresh(&mut ed, &rx, &b);
    ed.type_keys("<CR>");
    assert!(
        ed.message
            .as_ref()
            .is_some_and(|m| m.error && m.text.contains("repository changed"))
    );
    assert_eq!(git(&b, &["diff", "--cached", "--name-only"]), "b.txt");
}
