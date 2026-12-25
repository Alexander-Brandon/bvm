//! The Git page and the marks in the file tree, from written-out git output.
//! git itself is never run here.

use std::fs;
use std::path::{Path, PathBuf};

use bvm::config::Config;
use bvm::diff::{New, Versions};
use bvm::document::Document;
use bvm::editor::Editor;
use bvm::explorer::{Explorer, Focus};
use bvm::git::{Change, Do, Problem, State, Status};
use bvm::git_view::{Answer, Looked};
use bvm::keymap::Action;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind as Kind};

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
    let dir = std::env::temp_dir().join(format!("bvm-git-{}-{name}", std::process::id()));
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
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
    term.draw(|f| bvm::ui::draw(f, ed)).unwrap();
    term.backend().buffer().clone()
}

/// The panel's rows, which have the last 29 columns.
fn panel(ed: &mut Editor) -> Vec<String> {
    let buf = draw(ed);
    let row = |y: u16| (51..80).map(|x| buf[(x, y)].symbol()).collect::<String>();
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
    assert_eq!(panel(&mut ed)[..2], ["Git", "Looking…"]);
    looked(&mut ed, &dir.0, STATUS);
    let rows = panel(&mut ed);
    let want = [
        "Git main ↑1",
        "Staged -",
        "M one.txt src -",
        "✓ Commit 1 file…",
        "Changes +",
        "D gone.txt +",
        "? new.txt +",
        "Last commits",
        "abc1234 First",
    ];
    assert_eq!(rows[..9], want);
    // The selection stays on its file when the list changes.
    ed.type_keys("G");
    ed.type_keys("kk");
    looked(&mut ed, &dir.0, "# branch.head main\0? new.txt\0");
    assert_eq!(panel(&mut ed)[..3], ["Git main", "Changes +", "? new.txt +"]);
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
    click(&mut ed, 60, 6);
    click(&mut ed, 60, 6);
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
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 20)).unwrap();
        term.draw(|f| bvm::ui::draw(f, &mut ed)).unwrap();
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
        ed.type_keys("s");
        assert_eq!(ed.git_view.wanted.take(), want, "row {row}");
        // The mark is in the last column but one; the row's name only selects.
        click(&mut ed, 60, row as u16 + 1);
        assert_eq!(ed.git_view.wanted.take(), None);
        click(&mut ed, 78, row as u16 + 1);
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
    ed.type_keys("gs");
    let new = file("new.txt", State::Untracked, false);
    assert_eq!(ed.git_view.wanted.take(), Some(Do::Stage(vec![new])));
    ed.type_keys("jd");
    assert!(message(&ed).starts_with("in conflict") && ed.git_view.wanted.is_none());
}

#[test]
fn discarding_asks_first() {
    let (mut ed, dir) = page("discard");
    ed.type_keys("gjd");
    assert_eq!(message(&ed), "staged: s unstages it first");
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
    assert_eq!(message(&ed), "nothing is staged (s stages a file)");
    // Without the page it isn't clear to which repository.
    ed.run_action(Action::Named("plugins.toggle"));
    ed.run_ex("Commit x");
    assert!(message(&ed).starts_with("open the Git page first") && ed.git_view.wanted.is_none());
}
