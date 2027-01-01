//! The Git page and the marks in the file tree, from written-out git output.
//! git itself is never run here.

use std::fs;
use std::path::{Path, PathBuf};

use mmte::config::Config;
use mmte::diff::{New, Part, Versions};
use mmte::document::Document;
use mmte::editor::Editor;
use mmte::explorer::{Explorer, Focus};
use mmte::git::{Change, Do, Problem, State, Status};
use mmte::git_view::{Answer, Group, Looked};
use mmte::keymap::Action;
use ratatui_core::buffer::Buffer;
use ratatui_crossterm::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind as Kind};

const STATUS: &str = "# branch.head main\0# branch.ab +1 -0\0\
    1 M. N... 100644 100644 100644 aa bb src/one.txt\0\
    1 .D N... 100644 100644 000000 aa bb gone.txt\0\
    ? new.txt\0";

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn start(name: &str) -> (Editor, Folder) {
    let dir = std::env::temp_dir().join(format!("mmte-git-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).unwrap();
    let dir = dir.canonicalize().unwrap();
    for f in ["src/one.txt", "new.txt", "same.txt"] {
        fs::write(dir.join(f), "text\n").unwrap();
    }
    let mut ed = Editor::new(Document::empty());
    ed.regs.use_clipboard = false;
    let mut cfg = Config::load(Path::new("/nonexistent"));
    for o in "mouse dock dockside=left panelside=right filetreewidth=30".split(' ') {
        cfg.options.set(o).unwrap();
    }
    ed.apply_config(&cfg);
    (ed, Folder(dir))
}

fn looked(ed: &mut Editor, dir: &Path, status: &str) {
    let result = Ok(Status::parse(dir, status.as_bytes(), b"abc1234\tFirst\0"));
    let folder = dir.to_path_buf();
    ed.git_answered(Answer::Looked(Looked { folder, result }));
}

fn draw(ed: &mut Editor) -> Buffer {
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(80, 21)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    term.backend().buffer().clone()
}

/// The panel's rows, which have the last 29 columns, or fewer beside a dock there.
fn panel(ed: &mut Editor) -> Vec<String> {
    let buf = draw(ed);
    let end = if ed.opts.dockside == "right" { 76 } else { 80 };
    let row = |y: u16| (51..end).map(|x| buf[(x, y)].symbol()).collect::<String>();
    let words = |s: String| s.split_whitespace().collect::<Vec<_>>().join(" ");
    (0..18).map(|y| words(row(y))).collect()
}

fn click(ed: &mut Editor, x: u16, y: u16) {
    for kind in [Kind::Down(MouseButton::Left), Kind::Up(MouseButton::Left)] {
        ed.handle_mouse(MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        });
        draw(ed);
    }
}

#[test]
fn the_page_lists_changes_and_commits() {
    let (mut ed, dir) = start("page");
    ed.run_action(Action::Named("git.toggle"));
    assert_eq!(panel(&mut ed)[..2], ["Git + Add ? keys", "Looking…"]);
    looked(&mut ed, &dir.0, STATUS);
    let rows = panel(&mut ed);
    let want = [
        "Git + Add ? keys",
        "Branch: main ↑1",
        "Staged -",
        "M one.txt src -",
        "✓ Commit 1 file…",
        "Changes +",
        "D gone.txt +",
        "? new.txt +",
        "Last commits",
        "▸ abc1234 First",
    ];
    assert_eq!(rows[..10], want);
    // The selection stays on its file when the list changes.
    ed.type_keys("G");
    ed.type_keys("kk");
    looked(&mut ed, &dir.0, "# branch.head main\0? new.txt\0");
    let want = ["Git + Add ? keys", "Branch: main", "Changes +", "? new.txt +"];
    assert_eq!(panel(&mut ed)[..4], want);
    ed.type_keys("<CR>");
    assert_eq!(ed.doc.path.as_deref().unwrap().file_name().unwrap(), "new.txt");
    assert_eq!(ed.focus, Focus::Editor);
    assert!(ed.git_shown());
}

#[test]
fn a_deleted_file_shows_what_it_had() {
    let (mut ed, dir) = start("deleted");
    ed.run_ex("Git");
    looked(&mut ed, &dir.0, STATUS);
    ed.type_keys("gjjjj<CR>");
    ed.git_answered(Answer::Versions(Ok(Versions {
        path: dir.0.join("gone.txt"),
        titles: ["last commit".into(), "gone.txt is deleted".into()],
        commit: None,
        old: Some(b"it had\nthis\n".to_vec()),
        new: New::Text(None),
    })));
    let text: String = draw(&mut ed).content.iter().map(|c| c.symbol()).collect();
    assert!(text.contains("it had") && text.contains("gone.txt is deleted"));
    // Too narrow with the page beside it, so that is back only now.
    assert!(!ed.git_shown());
    ed.type_keys("<Esc>");
    assert!(ed.git_shown());
    ed.run_action(Action::Named("git.toggle"));
    ed.type_keys("<Esc>");
    assert!(!ed.git_shown() && ed.focus == Focus::Editor);
}

#[test]
fn by_mouse() {
    let (mut ed, dir) = start("mouse");
    let buf = draw(&mut ed);
    let y = (0..18).find(|y| buf[(1, *y)].symbol() == "G").expect("its icon");
    click(&mut ed, 1, y);
    assert!(ed.git_shown());
    looked(&mut ed, &dir.0, STATUS);
    draw(&mut ed);
    click(&mut ed, 60, 7);
    click(&mut ed, 60, 7);
    assert_eq!(ed.doc.path.as_deref().unwrap().file_name().unwrap(), "new.txt");
    // Another page takes its place.
    ed.run_action(Action::Named("plugins.toggle"));
    assert!(!ed.git_shown() && ed.plugins_shown());
}

#[test]
fn says_why_there_is_nothing() {
    let (mut ed, dir) = start("problems");
    ed.run_ex("Git");
    for (problem, want) in [
        (Problem::NotInstalled, "Git isn't installed"),
        (Problem::NotARepository, "Not a git repository"),
        (Problem::Failed("odd".into()), "odd"),
        (Problem::Filters(dir.0.clone()), "This repository's settings"),
    ] {
        let folder = dir.0.clone();
        let result = Err(problem);
        ed.git_answered(Answer::Looked(Looked { folder, result }));
        assert_eq!(panel(&mut ed)[1], want);
    }
}

#[test]
fn the_tree_has_letters_and_colours() {
    let (mut ed, dir) = start("tree");
    ed.tree = Some(Explorer::open(&dir.0));
    ed.run_ex("set filetree");
    ed.sync_filetree();
    looked(&mut ed, &dir.0, STATUS);
    let buf = draw(&mut ed);
    let line = |y: u16| (51..80).map(|x| buf[(x, y)].symbol()).collect::<String>();
    // Title, ../, src/, new.txt, same.txt.
    for (y, name, mark, key) in [
        (2, "src/", "•", Some("sign.changed")),
        (3, "new.txt", "?", Some("sign.added")),
        (4, "same.txt", "", None),
    ] {
        let row = line(y);
        let words: Vec<&str> = row.split_whitespace().collect();
        let want: Vec<&str> = [name, mark].into_iter().filter(|w| !w.is_empty()).collect();
        assert_eq!(words, want);
        let start = 51 + row.find(name).unwrap() as u16;
        let colour = key.map(|k| ed.theme.ui(k).fg.unwrap());
        if let Some(c) = colour {
            assert_eq!(buf[(start, y)].fg, c, "{name}");
        } else {
            assert_ne!(buf[(start, y)].fg, ed.theme.ui("sign.added").fg.unwrap());
        }
    }
}

#[test]
fn a_flat_dock_drops_its_names_when_they_do_not_fit() {
    let (mut ed, _dir) = start("dock");
    ed.run_ex("set dockside=top");
    for (width, want) in [(80, " ≡ Files  / Search  G Git "), (60, " ≡  /  G  + ")] {
        let mut term =
            ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(width, 20)).unwrap();
        term.draw(|f| mmte::ui::draw(f, &mut ed)).unwrap();
        let buf = term.backend().buffer();
        let row: String = (0..width).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(row.starts_with(want) && row.contains(" A "), "{row}");
    }
}

fn file(path: &str, state: State, staged: bool) -> Change {
    Change {
        path: path.into(),
        from: None,
        state,
        staged,
    }
}

fn message(ed: &Editor) -> String {
    ed.message.as_ref().map(|m| m.text.clone()).unwrap_or_default()
}

/// The page with one staged file, one deleted and one new.
fn page(name: &str) -> (Editor, Folder) {
    let (mut ed, dir) = start(name);
    ed.run_ex("Git");
    looked(&mut ed, &dir.0, STATUS);
    draw(&mut ed);
    (ed, dir)
}

#[test]
fn staging_by_key_and_by_mouse() {
    let one = file("src/one.txt", State::Modified, true);
    let gone = file("gone.txt", State::Deleted, false);
    let new = file("new.txt", State::Untracked, false);
    let (mut ed, _dir) = page("stage");
    // Rows: Staged, one, Commit, Changes, gone, new, Last commits.
    for (row, want) in [
        (0, Some(Do::Unstage(vec![one.clone()]))),
        (1, Some(Do::Unstage(vec![one]))),
        (2, None),
        (3, Some(Do::Stage(vec![gone.clone(), new.clone()]))),
        (4, Some(Do::Stage(vec![gone]))),
        (5, Some(Do::Stage(vec![new]))),
        (6, None),
    ] {
        ed.type_keys("g");
        ed.type_keys(&"j".repeat(row));
        ed.type_keys("a");
        assert_eq!(ed.git_view.wanted.take(), want, "row {row}");
        // The mark is in the last column but one; the row's name only selects.
        click(&mut ed, 60, row as u16 + 2);
        assert_eq!(ed.git_view.wanted.take(), None);
        click(&mut ed, 78, row as u16 + 2);
        assert_eq!(ed.git_view.wanted.take(), want, "click on row {row}");
        ed.type_keys(":Git<CR>");
        if !ed.git_shown() {
            ed.type_keys(":Git<CR>");
        }
        draw(&mut ed);
    }
}

#[test]
fn a_conflict_is_only_staged_by_itself() {
    let (mut ed, dir) = page("conflict");
    let status = "# branch.head main\0u UU N... 1 1 1 1 a b c both.txt\0? new.txt\0";
    looked(&mut ed, &dir.0, status);
    ed.type_keys("ga");
    let new = file("new.txt", State::Untracked, false);
    assert_eq!(ed.git_view.wanted.take(), Some(Do::Stage(vec![new])));
    ed.type_keys("jd");
    assert!(message(&ed).starts_with("in conflict") && ed.git_view.wanted.is_none());
}

#[test]
fn discarding_asks_first() {
    let (mut ed, dir) = page("discard");
    ed.type_keys("gjd");
    assert_eq!(message(&ed), "staged: a unstages it first");
    ed.type_keys("G");
    ed.type_keys("kk");
    ed.type_keys("d");
    let text: String = draw(&mut ed).content.iter().map(|c| c.symbol()).collect();
    assert!(text.contains("Delete new.txt? git has no copy of it"));
    // Enter takes the first, which keeps it; so does Esc.
    ed.type_keys("<CR>");
    assert!(ed.git_view.wanted.is_none());
    ed.type_keys("d<Esc>");
    assert!(ed.git_view.wanted.is_none());
    ed.type_keys("d<Down><CR>");
    let new = file("new.txt", State::Untracked, false);
    assert_eq!(ed.git_view.wanted.take(), Some(Do::Discard(new)));
    // Staged by something else while the question was up.
    ed.type_keys("d<Down>");
    looked(&mut ed, &dir.0, "# branch.head main\x001 A. N... 1 1 1 a b new.txt\0");
    ed.type_keys("<CR>");
    assert!(ed.git_view.wanted.is_none());
    assert_eq!(message(&ed), "not discarded: the file changed since");
}

#[test]
fn unsaved_changes_stop_a_discard() {
    let (mut ed, dir) = page("unsaved");
    ed.run_ex(&format!("e {}", dir.0.join("same.txt").display()));
    ed.focus = Focus::Editor;
    ed.type_keys("ox<Esc>");
    looked(&mut ed, &dir.0, "# branch.head main\x001 .M N... 1 1 1 a b same.txt\0");
    if ed.focus != Focus::Git {
        ed.run_ex("Git");
    }
    ed.type_keys("gjd");
    assert!(
        message(&ed).starts_with("it has unsaved changes here"),
        "{}",
        message(&ed)
    );
    let same = file("same.txt", State::Modified, false);
    ed.git_answered(Answer::Did(Do::Stage(vec![same]), Ok(())));
    assert_eq!(message(&ed), "staged same.txt as saved: it has unsaved changes");
}

#[test]
fn committing() {
    let (mut ed, dir) = page("commit");
    ed.type_keys("cFix a | b<CR>");
    assert_eq!(ed.git_view.wanted.take(), Some(Do::Commit("Fix a | b".into())));
    ed.type_keys("gjj<CR>Again<CR>");
    assert_eq!(ed.git_view.wanted.take(), Some(Do::Commit("Again".into())));
    ed.git_answered(Answer::Did(Do::Commit("Again".into()), Ok(())));
    assert_eq!(message(&ed), "committed: Again");
    let why = Err(Problem::Failed("a test failed".into()));
    ed.git_answered(Answer::Did(Do::Commit("Again".into()), why));
    assert_eq!(message(&ed), "not committed: a test failed");
    ed.run_ex("Commit");
    assert_eq!(message(&ed), ":Commit needs a message");
    looked(&mut ed, &dir.0, "# branch.head main\0? new.txt\0");
    ed.run_ex("Commit x");
    assert_eq!(message(&ed), "nothing is staged (a stages a file)");
    // Without the page it isn't clear to which repository.
    ed.run_action(Action::Named("plugins.toggle"));
    ed.run_ex("Commit x");
    assert!(message(&ed).starts_with("open the Git page first") && ed.git_view.wanted.is_none());
}

/// The page with one staged file and three commits, one of them not pushed.
fn three_commits(name: &str) -> (Editor, Folder) {
    let (mut ed, dir) = page(name);
    let status = "# branch.oid c3full\0# branch.head main\0# branch.ab +1 -0\0\
        1 M. N... 1 1 1 a b src/one.txt\0";
    let log = b"c3\tThird | c\0c2\tSecond\0c1\tFirst\0";
    let result = Ok(Status::parse(&dir.0, status.as_bytes(), log));
    let folder = dir.0.clone();
    ed.git_answered(Answer::Looked(Looked { folder, result }));
    (ed, dir)
}

#[test]
fn amending() {
    let (mut ed, dir) = three_commits("amend");
    let amend = |message: &str| Do::Amend {
        head: "c3full".into(),
        message: message.into(),
    };
    // It starts with the title there is, and Esc leaves all as it was.
    ed.type_keys("A<Esc>");
    assert!(ed.git_view.wanted.is_none());
    ed.type_keys("A<CR>");
    assert_eq!(ed.git_view.wanted.take(), Some(amend("Third | c")));
    ed.type_keys("A!<CR>");
    assert_eq!(ed.git_view.wanted.take(), Some(amend("Third | c!")));
    ed.git_answered(Answer::Did(amend("New"), Ok(())));
    assert_eq!(message(&ed), "amended: New");
    ed.run_ex("Amend");
    assert_eq!(message(&ed), ":Amend needs a message");
    let (folder, result) = (dir.0.clone(), Ok(Status::parse(&dir.0, b"# branch.head main\0", b"")));
    ed.git_answered(Answer::Looked(Looked { folder, result }));
    ed.type_keys("A");
    assert_eq!(message(&ed), "there is no commit to amend yet");
}

#[test]
fn the_keys_are_listed() {
    let (mut ed, _dir) = page("keys");
    let screen = |ed: &mut Editor| draw(ed).content.iter().map(|c| c.symbol()).collect::<String>();
    ed.type_keys("G");
    let before = panel(&mut ed);
    ed.type_keys("?");
    let shown = screen(&mut ed);
    for key in ["a → stage or unstage", "r → rewrite a message", "P → push", "q → close"] {
        assert!(shown.contains(key), "{key}: {shown}");
    }
    // Along the bottom, with the page still there above it.
    assert_eq!(panel(&mut ed)[..4], before[..4]);
    // Closing the list leaves the page and what was selected.
    for key in ["?", "?q", "?<Esc>"] {
        ed.type_keys(key);
        assert!(ed.git_shown());
        assert_eq!(panel(&mut ed), before);
    }
    // Any other key closes it and does what it does.
    ed.type_keys("g?s<CR>");
    assert_eq!(ed.git_view.wanted.take(), Some(Do::Stash(String::new())));
    // A click on it only closes it.
    ed.type_keys("?");
    draw(&mut ed);
    click(&mut ed, 78, 17);
    assert!(ed.git_view.wanted.is_none());
    assert_eq!(panel(&mut ed), before);
}

#[test]
fn a_short_screen_scrolls_the_keys() {
    let (mut ed, _dir) = page("keys-short");
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(60, 10)).unwrap();
    let mut text = |ed: &mut Editor| {
        term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
        let all = term.backend().buffer().content.iter();
        all.map(|c| c.symbol()).collect::<String>()
    };
    ed.type_keys("?");
    let shown = text(&mut ed);
    assert!(shown.contains("stage or unstage") && shown.contains('↓') && !shown.contains("q → close"));
    ed.type_keys(&"j".repeat(40));
    let shown = text(&mut ed);
    assert!(!shown.contains("stage or unstage") && shown.contains("q → close"));
    ed.type_keys(&"k".repeat(40));
    assert!(text(&mut ed).contains("stage or unstage"));
}

#[test]
fn rewriting() {
    let (mut ed, _dir) = three_commits("rewrite");
    let rewrite = |id: &str, count, title: &str| Do::Rewrite {
        head: "c3full".into(),
        id: id.into(),
        count,
        title: title.into(),
    };
    ed.type_keys("gr");
    assert_eq!(message(&ed), "r on a commit rewrites its message");
    ed.type_keys("Gr<Esc>");
    assert!(ed.git_view.wanted.is_none());
    ed.type_keys("r<CR>");
    assert_eq!(message(&ed), "not rewritten: the message is the same");
    ed.type_keys("r | more<CR>");
    assert_eq!(ed.git_view.wanted.take(), Some(rewrite("c1", 3, "First | more")));
    ed.type_keys("kkr!<CR>");
    assert_eq!(ed.git_view.wanted.take(), Some(rewrite("c3", 1, "Third | c!")));
    ed.git_answered(Answer::Did(rewrite("c1", 3, "New"), Ok(())));
    assert_eq!(message(&ed), "rewritten: New");
    ed.run_ex("Rewrite c1");
    assert_eq!(message(&ed), ":Rewrite needs a commit and a message");
    ed.run_ex("Rewrite zz New");
    assert_eq!(message(&ed), "zz isn't one of the commits listed");
    assert!(ed.git_view.wanted.is_none());
}

#[test]
fn stashing() {
    let (mut ed, dir) = page("stash");
    ed.type_keys("s<Esc>");
    assert!(ed.git_view.wanted.is_none());
    ed.type_keys("sHalf | done<CR>");
    assert_eq!(ed.git_view.wanted.take(), Some(Do::Stash("Half | done".into())));
    ed.type_keys("s<CR>");
    assert_eq!(ed.git_view.wanted.take(), Some(Do::Stash(String::new())));
    looked(&mut ed, &dir.0, "# branch.head main\0? new.txt\0");
    ed.type_keys("s");
    assert!(message(&ed).starts_with("only new files"));
    looked(&mut ed, &dir.0, "# branch.head main\0");
    ed.type_keys("s");
    assert_eq!(message(&ed), "no changes to stash");
    // What isn't saved would be left behind.
    ed.run_ex(&format!("e {}", dir.0.join("same.txt").display()));
    ed.focus = Focus::Editor;
    ed.type_keys("ox<Esc>");
    looked(&mut ed, &dir.0, "# branch.head main\x001 .M N... 1 1 1 a b same.txt\0");
    ed.run_ex("Stash x");
    assert!(message(&ed).starts_with("same.txt has unsaved changes"));
    assert!(ed.git_view.wanted.is_none());
}

/// The page on a branch with these header lines.
fn branch(name: &str, headers: &str, remotes: &[&str]) -> (Editor, Folder) {
    let (mut ed, dir) = page(name);
    let status = format!("# branch.oid c3full\0# branch.head main\0{headers}");
    let mut status = Status::parse(&dir.0, status.as_bytes(), b"c3\tThird\0");
    status.remotes = remotes.iter().map(|r| r.to_string()).collect();
    let folder = dir.0.clone();
    let result = Ok(status);
    ed.git_answered(Answer::Looked(Looked { folder, result }));
    (ed, dir)
}

fn push(new_on: Option<&str>) -> Do {
    Do::Push {
        head: "c3full".into(),
        branch: "main".into(),
        new_on: new_on.map(str::to_string),
        to: "origin/main".into(),
        dropping: None,
    }
}

fn pull(merge: bool) -> Do {
    let from = "origin/main".into();
    Do::Pull { from, merge }
}

fn whole_screen(ed: &mut Editor) -> String {
    draw(ed).content.iter().map(|c| c.symbol()).collect()
}

#[test]
fn pushing() {
    let (mut ed, _dir) = branch("push", "# branch.upstream origin/main\0# branch.ab +2 -0\0", &[]);
    // Nothing is in the way, so nothing is asked.
    ed.type_keys("P");
    assert!(ed.ide.menu.is_none());
    assert_eq!(ed.git_view.wanted.take(), Some(push(None)));
    ed.git_answered(Answer::Did(push(None), Ok(())));
    assert_eq!(message(&ed), "pushed main to origin/main");
    ed.git_answered(Answer::Did(push(None), Err(Problem::Failed("no network".into()))));
    assert_eq!(message(&ed), "push failed: no network");
    let (mut ed, _dir) = branch("push-new", "", &["other", "origin"]);
    ed.type_keys("P");
    assert_eq!(ed.git_view.wanted.take(), Some(push(Some("origin"))));
}

#[test]
fn a_push_with_commits_in_the_way_asks() {
    let force = |n| Do::Push {
        head: "c3full".into(),
        branch: "main".into(),
        new_on: None,
        to: "origin/main".into(),
        dropping: Some(n),
    };
    let (mut ed, dir) = branch("behind", "# branch.upstream origin/main\0# branch.ab +1 -2\0", &[]);
    ed.type_keys("P");
    let text = whole_screen(&mut ed);
    for want in [
        "origin/main has 2 commits that main doesn't",
        "Cancel",
        "Pull them in",
        "Force push, dropping them",
    ] {
        assert!(text.contains(want), "{want}");
    }
    // Enter takes the first, which changes nothing; so does Esc.
    ed.type_keys("<CR>");
    ed.type_keys("P<Esc>");
    assert!(ed.git_view.wanted.is_none());
    ed.type_keys("P<Down><CR>");
    assert_eq!(ed.git_view.wanted.take(), Some(pull(true)));
    ed.type_keys("P<Down><Down><CR>");
    assert_eq!(ed.git_view.wanted.take(), Some(force(2)));

    // The same when only the push finds out.
    ed.git_answered(Answer::Did(push(None), Err(Problem::Behind(1))));
    assert!(whole_screen(&mut ed).contains("origin/main has 1 commit that main doesn't"));
    ed.type_keys("<Down><Down><CR>");
    assert_eq!(ed.git_view.wanted.take(), Some(force(1)));
    // Not over what is being typed elsewhere.
    ed.focus = Focus::Editor;
    ed.git_answered(Answer::Did(push(None), Err(Problem::Behind(1))));
    assert!(ed.ide.menu.is_none());
    assert_eq!(
        message(&ed),
        "push failed: the remote branch has commits that aren't here"
    );
    drop(dir);
}

#[test]
fn when_there_is_nothing_to_push() {
    let follows = "# branch.upstream origin/main\0# branch.ab ";
    for (name, headers, remotes, want) in [
        ("none", String::new(), &[][..], "this repository has no remote"),
        ("which", String::new(), &["a", "b"][..], "several remotes"),
        ("same", format!("{follows}+0 -0\0"), &[][..], "nothing to push"),
        (
            "off",
            "# branch.head (detached)\0".into(),
            &["origin"][..],
            "not on a branch",
        ),
    ] {
        let (mut ed, _dir) = branch(&format!("push-{name}"), &headers, remotes);
        ed.type_keys("P<Down><CR>");
        assert!(message(&ed).starts_with(want), "{name}: {}", message(&ed));
        assert!(ed.git_view.wanted.is_none());
    }
}

#[test]
fn pulling() {
    let (mut ed, _dir) = branch("pull", "# branch.upstream origin/main\0# branch.ab +0 -1\0", &[]);
    ed.type_keys("p");
    assert_eq!(ed.git_view.wanted.take(), Some(pull(false)));
    ed.git_answered(Answer::Did(pull(false), Ok(())));
    assert_eq!(message(&ed), "pulled: up to date with origin/main");
    ed.git_answered(Answer::Did(pull(false), Err(Problem::Failed("no network".into()))));
    assert_eq!(message(&ed), "pull failed: no network");
    let (mut ed, _dir) = branch("pull-none", "", &["origin"]);
    ed.type_keys("p");
    assert_eq!(message(&ed), "main follows no remote branch to pull from");
    assert!(ed.git_view.wanted.is_none());
}

#[test]
fn squashing_asks_first() {
    let (mut ed, _dir) = three_commits("squash");
    ed.type_keys("gS");
    assert!(message(&ed).starts_with("S on a commit"));
    ed.type_keys("G");
    ed.type_keys("kkS");
    assert!(message(&ed).starts_with("nothing newer"));
    ed.type_keys("GS");
    let text: String = draw(&mut ed).content.iter().map(|c| c.symbol()).collect();
    assert!(text.contains("Squash the last 3 commits into one? Already pushed: 2"));
    // Enter takes the first, which keeps them; so does Esc.
    ed.type_keys("<CR>");
    ed.type_keys("S<Esc>");
    assert!(ed.git_view.wanted.is_none());
    ed.type_keys("S<Down><CR>");
    let (head, oldest) = ("c3full".into(), "c1".into());
    let want = Do::Squash { head, oldest, count: 3 };
    assert_eq!(ed.git_view.wanted.take(), Some(want));
}

/// The first `n` rows of the main area, without what is only there to line up.
fn main_area(ed: &mut Editor, n: u16) -> Vec<String> {
    let buf = draw(ed);
    let row = |y: u16| (0..50).map(|x| buf[(x, y)].symbol()).collect::<String>();
    let words = |s: String| s.split_whitespace().collect::<Vec<_>>().join(" ");
    (0..n)
        .map(|y| words(row(y).replace('╱', " ").replace('│', " │ ")))
        .collect()
}

/// The page with a commit folded out: one file changed in two places, one new, one that
/// isn't text and one only renamed.
fn commit(name: &str) -> (Editor, Folder) {
    let (mut ed, dir) = page(name);
    ed.run_ex("set nonu nornu dockside=right filetreewidth=26");
    let mut moved = file("to.txt", State::Renamed, false);
    moved.from = Some("from.txt".into());
    let files = vec![
        file("long.txt", State::Modified, false),
        file("made.txt", State::Added, false),
        file("photo", State::Modified, false),
        moved,
    ];
    ed.type_keys("G");
    ed.git_answered(Answer::Files("abc1234".into(), Ok(files.clone())));
    let old: String = (1..=30).map(|i| format!("{i}\n")).collect();
    let new = old.replace("10\n", "ten\n").replace("25\n", "");
    let bytes = |t: &str| Some(t.as_bytes().to_vec());
    let texts = [
        (bytes(&old), bytes(&new)),
        (None, bytes("hello\n")),
        (bytes("a\0b"), bytes("a\0c")),
        (bytes("same\n"), bytes("same\n")),
    ];
    let parts = files.into_iter().zip(texts).map(|(c, t)| Part::new(c, Ok(t))).collect();
    ed.git_answered(Answer::Commit("abc1234".into(), parts));
    (ed, dir)
}

const WHOLE: [&str; 17] = [
    "M long.txt",
    "⋯",
    "7 │ 7",
    "8 │ 8",
    "9 │ 9",
    "10 │ ten",
    "11 │ 11",
    "12 │ 12",
    "13 │ 13",
    "⋯",
    "22 │ 22",
    "23 │ 23",
    "24 │ 24",
    "25 │",
    "26 │ 26",
    "27 │ 27",
    "28 │ 28",
];

/// The main area's rows under the titles.
fn under_titles(ed: &mut Editor, n: usize) -> Vec<String> {
    let rows = main_area(ed, 19);
    let at = rows
        .iter()
        .position(|r| r.contains("before abc1234"))
        .expect("two versions");
    rows[at + 1..].iter().take(n).cloned().collect()
}

#[test]
fn a_commit_shows_all_its_files() {
    let (mut ed, _dir) = commit("whole");
    let rows = under_titles(&mut ed, 17);
    assert_eq!(rows, WHOLE);
    let list = panel(&mut ed);
    let at = list.iter().position(|r| r == "▾ abc1234 First").unwrap();
    assert_eq!(
        list[at + 1..at + 5],
        ["M long.txt", "A made.txt", "M photo", "R to.txt"]
    );
    // The page keeps the keys, until l goes over to scroll.
    assert_eq!(ed.focus, Focus::Git);
    ed.type_keys("l");
    assert_eq!(ed.focus, Focus::Editor);
    ed.type_keys("G");
    let rows = under_titles(&mut ed, 17).join("\n");
    let end = "⋯\n\nA made.txt\n│ hello\n\nM photo\nnot UTF-8 text\n\nR from.txt → to.txt\nonly its name changed";
    assert!(rows.contains(end), "{rows}");
    // Between the changes, round to the first.
    ed.type_keys("gnnn");
    assert!(under_titles(&mut ed, 17).contains(&"│ hello".to_string()));
    ed.type_keys("n");
    // With a quarter of the page above it.
    assert_eq!(under_titles(&mut ed, 6), WHOLE[1..7]);
}

#[test]
fn the_main_area_follows_the_selection() {
    let (mut ed, _dir) = commit("follow");
    ed.type_keys("j");
    // One file is there from start to end.
    let rows = under_titles(&mut ed, 17);
    assert!(
        rows.contains(&"10 │ ten".to_string()) && !rows.contains(&"⋯".to_string()),
        "{rows:?}"
    );
    ed.type_keys("jj");
    assert_eq!(under_titles(&mut ed, 2), ["M photo", "not UTF-8 text"]);
    ed.type_keys("kkk");
    assert_eq!(under_titles(&mut ed, 17), WHOLE);
    assert_eq!(ed.focus, Focus::Git);
    // Enter goes into a file, and Esc back to the list.
    ed.type_keys("j<CR>");
    assert_eq!(ed.focus, Focus::Editor);
    draw(&mut ed);
    ed.type_keys("<Esc>");
    assert!(ed.git_shown() && ed.focus == Focus::Git);
    // Closed: Enter on the commit shows it again, and then folds it.
    ed.type_keys("k");
    assert_eq!(under_titles(&mut ed, 17), WHOLE);
    ed.type_keys("<CR>");
    let text = main_area(&mut ed, 19).join("\n");
    assert!(!text.contains("before abc1234"), "{text}");
    assert!(panel(&mut ed).contains(&"▸ abc1234 First".to_string()));
}

#[test]
fn without_the_dock_a_file_of_a_commit_opens_from_the_box() {
    let (mut ed, _dir) = commit("boxed");
    ed.run_ex("set nodock");
    let boxed = |ed: &mut Editor| {
        let buf = draw(ed);
        buf.content.iter().any(|c| c.symbol() == "╭")
    };
    assert!(boxed(&mut ed) && ed.focus == Focus::Git);
    ed.type_keys("j<CR>");
    assert!(!boxed(&mut ed) && ed.focus == Focus::Editor && !ed.git_shown());
    assert!(under_titles(&mut ed, 17).contains(&"10 │ ten".to_string()));
    // Back to the list for the next file.
    ed.type_keys("<Esc>");
    assert!(boxed(&mut ed) && ed.focus == Focus::Git);
    ed.type_keys("<Esc>");
    assert!(!boxed(&mut ed) && ed.focus == Focus::Editor);
}

#[test]
fn a_commit_doesnt_cover_what_is_being_done() {
    let (mut ed, _dir) = page("late");
    let c = file("made.txt", State::Added, false);
    ed.git_answered(Answer::Files("abc1234".into(), Ok(vec![c.clone()])));
    ed.type_keys("G<Esc>");
    let part = Part::new(c, Ok((None, Some(b"hello\n".to_vec()))));
    ed.git_answered(Answer::Commit("abc1234".into(), vec![part]));
    assert!(!main_area(&mut ed, 19).join("\n").contains("hello"));
}

#[test]
fn the_same_keys_go_between_changes_in_a_commit() {
    let (mut ed, _dir) = commit("jump");
    // The two in the first file are a quarter of the page down. At the new file's the
    // end is in view, so it is further down.
    let places = ["10 │ ten", "25 │", "26 │ 26"];
    let at = |ed: &mut Editor| under_titles(ed, 5)[4].clone();
    // From the list, and in the main area.
    for keys in ["", "lg"] {
        ed.type_keys(keys);
        let focus = ed.focus;
        for want in places.iter().chain(&places[..1]) {
            ed.type_keys(">");
            assert_eq!(at(&mut ed), *want);
        }
        for want in [places[2], places[1]] {
            ed.type_keys("<");
            assert_eq!(at(&mut ed), want);
        }
        assert_eq!(ed.focus, focus);
        ed.run_action(Action::Named("diff.put_back"));
        assert_eq!(message(&ed), "only a change in the file itself can be put back");
    }
    // A file without lines to show has none.
    ed.type_keys("<Esc>");
    draw(&mut ed);
    ed.type_keys("jjj>");
    assert_eq!(message(&ed), "no changed lines here");
}

const TWO_STAGED: &str = "# branch.head main\0\
    1 M. N... 100644 100644 100644 aa bb a.txt\0\
    1 M. N... 100644 100644 100644 aa bb b.txt\0\
    1 .M N... 100644 100644 100644 aa bb c.txt\0";

/// The page with two staged files and one that isn't.
fn two_staged(name: &str) -> (Editor, Folder) {
    let (mut ed, dir) = start(name);
    ed.run_ex("set nonu nornu dockside=right filetreewidth=26");
    ed.run_ex("Git");
    looked(&mut ed, &dir.0, TWO_STAGED);
    draw(&mut ed);
    (ed, dir)
}

/// Answers what was asked for last: each file went from `old` to its text here.
fn read_group(ed: &mut Editor, staged: bool, files: &[(&str, &str)]) {
    let part = |(path, new): &(&str, &str)| {
        let texts = (Some(b"old\n".to_vec()), Some(format!("{new}\n").into_bytes()));
        Part::new(file(path, State::Modified, staged), Ok(texts))
    };
    let parts = std::sync::Arc::new(files.iter().map(part).collect());
    let asked = ed.git_view.group_asked.0;
    ed.git_answered(Answer::Group(asked, Group { staged, parts, more: 0 }));
}

fn has(ed: &mut Editor, what: &str) -> bool {
    main_area(ed, 19).iter().any(|r| r == what)
}

#[test]
fn enter_on_a_heading_shows_all_its_files() {
    let (mut ed, dir) = two_staged("group");
    ed.type_keys("g");
    assert_eq!(ed.git_view.group_asked.0, 0, "only Enter shows them");
    ed.type_keys("<CR>");
    read_group(&mut ed, true, &[("a.txt", "one"), ("b.txt", "two")]);
    assert!(has(&mut ed, "M a.txt") && has(&mut ed, "old │ one"));
    assert!(has(&mut ed, "M b.txt") && has(&mut ed, "old │ two"));
    // The page keeps the keys, and the main area follows the selection.
    assert_eq!(ed.focus, Focus::Git);
    ed.type_keys("j");
    assert!(has(&mut ed, "old │ one") && !has(&mut ed, "old │ two"));
    ed.type_keys("j");
    assert!(has(&mut ed, "old │ two") && !has(&mut ed, "old │ one"));

    // The one shown was unstaged: the selection is on what is there now.
    let less = TWO_STAGED.replace(
        "M. N... 100644 100644 100644 aa bb b",
        ".M N... 100644 100644 100644 aa bb b",
    );
    ed.git_answered(Answer::Did(
        Do::Unstage(vec![file("b.txt", State::Modified, true)]),
        Ok(()),
    ));
    looked(&mut ed, &dir.0, &less);
    assert_eq!(ed.git_view.group_asked, (2, false));
    read_group(&mut ed, true, &[("a.txt", "one")]);
    assert!(has(&mut ed, "old │ one") && !has(&mut ed, "old │ two"));
    // An answer to an older question is not shown.
    let late = Group {
        staged: true,
        parts: Default::default(),
        more: 0,
    };
    ed.git_answered(Answer::Group(1, late));
    assert!(has(&mut ed, "old │ one"));

    // Enter on it again closes it.
    ed.type_keys("g");
    assert!(has(&mut ed, "M a.txt"));
    ed.type_keys("<CR>");
    assert!(!has(&mut ed, "M a.txt") && ed.focus == Focus::Git);
    ed.type_keys("j");
    assert!(!has(&mut ed, "old │ one"));

    // The others in the same way, until there are none.
    ed.type_keys("gjjj<CR>");
    read_group(&mut ed, false, &[("b.txt", "two"), ("c.txt", "three")]);
    assert!(has(&mut ed, "old │ two") && has(&mut ed, "old │ three"));
    looked(&mut ed, &dir.0, "# branch.head main\0");
    assert!(!has(&mut ed, "old │ three"));
}

#[test]
fn a_heading_in_the_box_closes_it() {
    let (mut ed, _dir) = two_staged("group-box");
    ed.run_ex("set nodock");
    let boxed = |ed: &mut Editor| draw(ed).content.iter().any(|c| c.symbol() == "╭");
    assert!(boxed(&mut ed));
    for (keys, staged, name) in [("g<CR>", true, "a.txt"), ("gjjjj<CR>", false, "c.txt")] {
        ed.type_keys(keys);
        read_group(&mut ed, staged, &[(name, "one"), ("z.txt", "two")]);
        // The box makes way, and the changes have the keys.
        assert!(!boxed(&mut ed) && !ed.git_shown() && ed.focus == Focus::Editor);
        let whole = main_area(&mut ed, 19).join("\n");
        assert!(
            whole.contains(name) && whole.contains("old │ one") && whole.contains("old │ two"),
            "{whole}"
        );
        ed.type_keys(">");
        assert_eq!(ed.focus, Focus::Editor);
        ed.type_keys("q");
        assert!(boxed(&mut ed) && ed.focus == Focus::Git);
    }
    // Left before git answered: nothing is covered.
    ed.type_keys("g<CR><Esc>");
    read_group(&mut ed, true, &[("a.txt", "one")]);
    assert!(!has(&mut ed, "old │ one"));
}

#[test]
fn adding_and_switching_repositories_by_mouse_and_keyboard() {
    let (mut ed, dir) = start("switch");
    let first = dir.0.join("alpha");
    let second = dir.0.join("beta project");
    fs::create_dir_all(first.join(".git")).unwrap();
    fs::create_dir_all(&second).unwrap();
    // A linked worktree has a file here instead of a directory.
    fs::write(second.join(".git"), "gitdir: elsewhere").unwrap();
    ed.run_ex("Git");
    looked(&mut ed, &first, STATUS);
    draw(&mut ed);
    click(&mut ed, 58, 0);
    ed.type_keys(&format!("{}<CR>", second.display()));
    assert!(ed.git_view.status().is_none());
    // A look that started before the switch must not redirect an action.
    looked(&mut ed, &first, STATUS);
    assert!(ed.git_view.status().is_none());
    looked(&mut ed, &second, "# branch.head work\0? main.rs\0");
    let rows = panel(&mut ed);
    assert!(rows[0].starts_with("Git · beta project"), "{rows:?}");
    assert!(rows[2].starts_with("○ alpha"));
    assert!(rows[3].starts_with("● beta project"));
    assert_eq!(rows[4], "+ Add repository…");
    ed.type_keys("ga");
    assert!(ed.git_view.wanted.is_none());
    click(&mut ed, 60, 2);
    assert!(ed.git_view.status().is_none());
    looked(&mut ed, &first, STATUS);
    assert!(panel(&mut ed)[2].starts_with("● alpha"));
    ed.type_keys("gj<CR>");
    looked(&mut ed, &second, "# branch.head work\0? main.rs\0");
    ed.type_keys("a");
    let Some(Do::Stage(files)) = ed.git_view.wanted.take() else {
        panic!("expected stage")
    };
    assert_eq!(files[0].path, "main.rs");
    ed.run_ex(&format!("Git {}", second.display()));
    assert_eq!(panel(&mut ed)[4], "+ Add repository…");
    ed.run_ex(&format!("Git {}", dir.0.display()));
    assert_eq!(ed.git_view.status().unwrap().root, second);
}

#[test]
fn git_confirmations_belong_to_the_original_repository() {
    let (mut discard, a) = page("discard-switch");
    discard.type_keys("Gkkd<Down>");
    let (mut squash, b) = three_commits("squash-switch");
    squash.type_keys("GS<Down>");
    let (mut push, c) = branch("push-switch", "# branch.upstream origin/main\0# branch.ab +1 -2\0", &[]);
    push.type_keys("P<Down><Down>");
    for (mut ed, dir) in [(discard, a), (squash, b), (push, c)] {
        assert!(ed.ide.menu.is_some());
        looked(&mut ed, &dir.0.join("other"), STATUS);
        ed.type_keys("<CR>");
        assert!(ed.git_view.wanted.is_none());
        assert!(message(&ed).contains("repository changed"), "{}", message(&ed));
    }
}

#[test]
fn git_commands_reject_a_different_worktree_even_with_the_same_commits() {
    for (i, keys) in ["cnew", "A amended", "Gr rewritten", "swork", ":Commit typed"]
        .iter()
        .enumerate()
    {
        let (mut ed, dir) = three_commits(&format!("command-switch-{i}"));
        ed.type_keys(keys);
        assert!(matches!(ed.mode, mmte::editor::Mode::CmdLine { .. }), "{keys}");
        let folder = dir.0.join("other");
        let mut status = ed.git_view.status().unwrap().clone();
        status.root = folder.clone();
        ed.git_answered(Answer::Looked(Looked {
            folder,
            result: Ok(status),
        }));
        ed.type_keys("<CR>");
        assert!(ed.git_view.wanted.is_none(), "{keys}");
        assert!(message(&ed).contains("repository changed"), "{keys}: {}", message(&ed));
    }
}
