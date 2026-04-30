//! The control panel's search: typing, results by file, opening them, and the
//! panel showing one view at a time.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use mmte::config::Config;
use mmte::document::Document;
use mmte::editor::{Editor, Mode};
use mmte::explorer::Focus;
use mmte::search::Row;
use ratatui_crossterm::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers as Mods, MouseButton, MouseEvent, MouseEventKind as Kind,
};

fn project(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mmte-search-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    for (f, text) in [
        ("a.txt", "one\nneedle here\n\tand a Needle\n"),
        ("sub/b.txt", "é needle\n"),
        ("c.txt", "nothing\n"),
    ] {
        let p = dir.join(f);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
    dir
}

fn editor(dir: &Path, style: &str) -> Editor {
    let mut ed = Editor::new(Document::open(&dir.join("c.txt"), None).unwrap());
    ed.regs.use_clipboard = false;
    let mut cfg = Config::load(Path::new("/nonexistent"));
    for o in "showtabline=0 scrolloff=0 nonu nornu signcolumn=no noautocomplete dock dockside=bottom".split(' ') {
        cfg.options.set(o).unwrap();
    }
    cfg.options.set(&format!("editorstyle={style}")).unwrap();
    let keys = "[normal]\nleader = \"space\"\n\"<leader>s\" = \"search.toggle\"\n\"<leader>n\" = \"search.next_result\"\n\"<leader>p\" = \"search.prev_result\"\n\"<leader>t\" = \"filetree.toggle\"\n[visual]\n\"<leader>s\" = \"search.toggle\"";
    let mut errors = Vec::new();
    cfg.keymap = mmte::keymap::Keymap::parse(&keys.parse().unwrap(), &mut errors);
    assert!(errors.is_empty(), "{errors:?}");
    ed.apply_config(&cfg);
    ed.settle_style();
    ed.search_in(dir);
    screen(&mut ed);
    ed
}

fn screen(ed: &mut Editor) -> Vec<String> {
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(80, 16)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    let buf = term.backend().buffer();
    (0..16)
        .map(|y| (0..80).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect()
}

/// Waits out the pause after typing, then runs the search.
fn wait(ed: &mut Editor) {
    std::thread::sleep(Duration::from_millis(130));
    ed.search_tick();
}

fn click(ed: &mut Editor, x: u16, y: u16) {
    for kind in [Kind::Down(MouseButton::Left), Kind::Up(MouseButton::Left)] {
        ed.handle_mouse(MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: Mods::NONE,
        });
    }
}

/// Where `text` is on screen.
fn find(ed: &mut Editor, text: &str) -> (u16, u16) {
    let s = screen(ed);
    let y = s
        .iter()
        .position(|r| r.contains(text))
        .unwrap_or_else(|| panic!("{text}: {s:#?}"));
    let x = s[y].split(text).next().unwrap().chars().count();
    (x as u16, y as u16)
}

fn at(ed: &Editor) -> (String, usize, usize) {
    let name = ed.doc.path.as_ref().unwrap().file_name().unwrap();
    (name.to_string_lossy().into_owned(), ed.line(), ed.col())
}

#[test]
fn type_move_and_open() {
    let dir = project("open");
    let mut ed = editor(&dir, "keyboard");
    // The space is part of the query, not the leader key.
    ed.type_keys("<Space>sneedle h");
    assert_eq!((ed.finds.query.as_str(), &ed.focus), ("needle h", &Focus::Search));
    ed.type_keys("<BS><BS>");
    wait(&mut ed);
    assert_eq!(ed.finds.count(), (3, 2));
    let rows = [
        Row::File(0),
        Row::Hit(0, 0),
        Row::Hit(0, 1),
        Row::File(1),
        Row::Hit(1, 0),
    ];
    assert_eq!(ed.finds.rows, rows);
    let s = screen(&mut ed).join("\n");
    assert!(
        s.contains("3 in 2 files") && s.contains("▾ a.txt") && s.contains("▾ b.txt sub"),
        "{s}"
    );
    // The first result is ready to open; the panel stays up with the rest.
    ed.type_keys("<CR>");
    assert_eq!(at(&ed), ("a.txt".into(), 1, 0));
    assert_eq!((&ed.focus, ed.search_shown()), (&Focus::Editor, true));
    // On from there without going back to the panel, past the file names.
    ed.type_keys("<Space>n");
    assert_eq!(at(&ed), ("a.txt".into(), 2, 7));
    ed.type_keys("<Space>n");
    assert_eq!(at(&ed), ("b.txt".into(), 0, 2));
    ed.type_keys("<Space>n");
    assert_eq!(at(&ed), ("b.txt".into(), 0, 2));
    ed.type_keys("<Space>p");
    assert_eq!(at(&ed), ("a.txt".into(), 2, 7));
    ed.type_keys("<C-o>");
    assert_eq!(at(&ed).0, "b.txt");
    // A capital makes case count.
    ed.type_keys("<Space>s<C-u>Needle");
    wait(&mut ed);
    assert_eq!(ed.finds.count(), (1, 1));
    ed.type_keys("<C-u>zzz");
    wait(&mut ed);
    assert!(screen(&mut ed).join("\n").contains("Nothing found"));
    ed.type_keys("<Esc>x");
    assert_eq!((ed.finds.query.as_str(), &ed.focus), ("zzz", &Focus::Editor));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn one_view_at_a_time() {
    let dir = project("views");
    let mut ed = editor(&dir, "keyboard");
    ed.type_keys("<Space>s");
    assert!(ed.search_shown() && !ed.tree_shown());
    ed.type_keys("<Esc><Space>t");
    assert!(!ed.search_shown() && ed.tree_shown() && ed.focus == Focus::Tree);
    ed.type_keys("<Esc><Space>s");
    assert!(ed.search_shown() && !ed.tree_shown() && ed.focus == Focus::Search);
    // The selected text becomes the query.
    ed.type_keys("<Esc>");
    ed.run_ex(&format!("e {}", dir.join("a.txt").display()));
    ed.type_keys("jve<Space>s");
    assert_eq!((ed.finds.query.as_str(), &ed.mode), ("needle", &Mode::Normal));
    assert_eq!(ed.finds.count(), (3, 2));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn mouse_and_folds() {
    let dir = project("mouse");
    let mut ed = editor(&dir, "mouse");
    ed.handle_key(KeyEvent::new(KeyCode::Char('t'), Mods::CONTROL));
    ed.handle_paste("needle\nsecond line");
    wait(&mut ed);
    assert_eq!((ed.finds.query.as_str(), ed.finds.count()), ("needle", (3, 2)));
    // One click opens, with the match selected.
    let (x, y) = find(&mut ed, "é needle");
    click(&mut ed, x, y);
    assert_eq!((at(&ed), &ed.focus), (("b.txt".into(), 0, 8), &Focus::Editor));
    assert_eq!(ed.selection(), Some((2, 8)));
    ed.type_keys("X");
    assert_eq!(ed.doc.text.to_string().trim_end(), "é X");
    // A click on a file's name folds it.
    let (x, y) = find(&mut ed, "▾ a.txt");
    click(&mut ed, x, y);
    assert_eq!(ed.finds.rows, [Row::File(0), Row::File(1), Row::Hit(1, 0)]);
    click(&mut ed, x, y);
    assert_eq!(ed.finds.rows.len(), 5);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn saving_searches_again() {
    let dir = project("save");
    let mut ed = editor(&dir, "keyboard");
    ed.type_keys("<Space>sneedle");
    wait(&mut ed);
    ed.type_keys("<CR>");
    // Edited but not saved: a result still opens on its line, which has moved.
    ed.type_keys("ggOnew<Esc>");
    ed.type_keys("<Space>n");
    assert_eq!(at(&ed), ("a.txt".into(), 3, 7));
    ed.type_keys("dd:w<CR>");
    wait(&mut ed);
    assert_eq!(ed.finds.count(), (2, 2));
    assert_eq!(ed.finds.files[0].hits[0].line, 2);
    let _ = fs::remove_dir_all(dir);
}

fn message(ed: &Editor) -> String {
    ed.message.as_ref().map(|m| m.text.clone()).unwrap_or_default()
}

#[test]
fn replacing_in_every_file() {
    let dir = project("replace");
    let mut ed = editor(&dir, "keyboard");
    let read = |f: &str| fs::read_to_string(dir.join(f)).unwrap();
    // One of the files is open, with a change that isn't saved.
    ed.run_ex(&format!("e {}", dir.join("a.txt").display()));
    ed.type_keys("Aneedle<Esc>");
    ed.type_keys(" sneedle");
    wait(&mut ed);
    // Shown while it is typed, and nothing is changed yet.
    ed.type_keys("<C-r>pin");
    let shown = screen(&mut ed).join("\n");
    assert!(
        shown.contains("needlepin here") && shown.contains("Needlepin"),
        "{shown}"
    );
    ed.type_keys("<CR>");
    let shown = screen(&mut ed).join("\n");
    assert!(shown.contains("4 places in 2 files"), "{shown}");
    // Enter leaves them.
    ed.type_keys("<CR>");
    assert_eq!(read("sub/b.txt"), "é needle\n");

    ed.run_ex("Replace pin");
    ed.type_keys("j<CR>");
    assert_eq!(message(&ed), "replaced 4 places in 2 files (1 open: :wa saves)");
    assert_eq!(read("sub/b.txt"), "é pin\n");
    assert_eq!(
        read("a.txt"),
        "one\nneedle here\n\tand a Needle\n",
        "open, so not saved"
    );
    assert_eq!(ed.doc.full_text(), "onepin\npin here\n\tand a pin\n");

    // Back again, but for a file that changed since.
    fs::write(dir.join("sub/b.txt"), "mine\n").unwrap();
    ed.run_ex("Replace_Undo");
    assert_eq!(
        message(&ed),
        "put back 1 file (1 open: :wa saves); 1 file changed since and stayed"
    );
    assert_eq!(ed.doc.full_text(), "oneneedle\nneedle here\n\tand a Needle\n");
    assert_eq!(read("sub/b.txt"), "mine\n");
}

#[test]
fn replacing_is_refused() {
    let dir = project("replace-not");
    let mut ed = editor(&dir, "keyboard");
    ed.run_ex("Replace x");
    assert!(message(&ed).starts_with("nothing to replace"), "{}", message(&ed));
    ed.type_keys(" sneedle");
    ed.run_ex("Replace x");
    assert!(message(&ed).starts_with("still searching"), "{}", message(&ed));
    wait(&mut ed);
    ed.run_ex("Replace x");
    // A file gets another one while mmte asks.
    fs::write(dir.join("sub/b.txt"), "needle needle\n").unwrap();
    ed.type_keys("j<CR>");
    assert!(message(&ed).starts_with("nothing was replaced"), "{}", message(&ed));
    assert_eq!(fs::read_to_string(dir.join("sub/b.txt")).unwrap(), "needle needle\n");
}
