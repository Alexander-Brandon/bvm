//! The Git page and the marks in the file tree, from written-out git output.
//! git itself is never run here.

use std::fs;
use std::path::{Path, PathBuf};

use bvm::config::Config;
use bvm::diff::{New, Versions};
use bvm::document::Document;
use bvm::editor::Editor;
use bvm::explorer::{Explorer, Focus};
use bvm::git::{Problem, Status};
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
    (0..18)
        .map(|y| {
            (51..80)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim()
                .to_string()
        })
        .collect()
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
        "Git  main ↑1",
        "Staged",
        "M one.txt src",
        "Changes",
        "D gone.txt",
        "? new.txt",
        "Last commits",
        "abc1234 First",
    ];
    assert_eq!(rows[..8], want);
    // The selection stays on its file when the list changes.
    ed.type_keys("G");
    ed.type_keys("kk");
    looked(&mut ed, &dir.0, "# branch.head main\0? new.txt\0");
    assert_eq!(panel(&mut ed)[..3], ["Git  main", "Changes", "? new.txt"]);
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
    ed.type_keys("gjjj<CR>");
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
    click(&mut ed, 60, 5);
    click(&mut ed, 60, 5);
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
