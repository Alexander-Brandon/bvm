//! Splits: opening, moving between, drawing and closing windows.

use std::fs;
use std::path::PathBuf;

use mmte::document::Document;
use mmte::editor::{Editor, Mode};
use mmte::explorer::Focus;
use mmte::keymap::Action;

/// Files a, b and c of 40 numbered lines; a is shown, the others are not open.
fn editor(name: &str) -> (Editor, PathBuf) {
    let dir = std::env::temp_dir().join(format!("mmte-windows-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for f in ["a", "b", "c"] {
        let text: String = (1..=40).map(|i| format!("{f}{i}\n")).collect();
        fs::write(dir.join(format!("{f}.txt")), text).unwrap();
    }
    let mut ed = Editor::new(Document::open(&dir.join("a.txt"), None).unwrap());
    ed.regs.use_clipboard = false;
    ed.run_ex("set showtabline=0 scrolloff=0 nornu");
    (ed, dir)
}

fn screen(ed: &mut Editor, w: u16, h: u16) -> Vec<String> {
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(w, h)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    let buf = term.backend().buffer();
    (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect()
}

fn go(ed: &mut Editor, name: &'static str) {
    ed.run_action(Action::Named(name));
    screen(ed, 100, 30);
}

fn file(ed: &Editor) -> String {
    ed.doc
        .path
        .as_ref()
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn message(ed: &Editor) -> String {
    ed.message.as_ref().map(|m| m.text.clone()).unwrap_or_default()
}

#[test]
fn side_by_side() {
    let (mut ed, dir) = editor("side");
    screen(&mut ed, 61, 10);
    ed.run_ex(&format!("vs {}", dir.join("b.txt").display()));
    let s = screen(&mut ed, 61, 10);
    // 30 columns, a line, 30 columns; the names on the last row of each.
    assert_eq!(s[0], format!("{:<30}│{}", "    1 a1", "    1 b1"));
    assert!(s[7].contains("a.txt") && s[7].ends_with("b.txt"), "{s:?}");
    assert_eq!(file(&ed), "b.txt");

    // Each keeps its own cursor and view.
    ed.type_keys("30G");
    screen(&mut ed, 61, 10);
    ed.run_action(Action::Named("window.left"));
    assert_eq!((file(&ed), ed.line()), ("a.txt".into(), 0));
    let s = screen(&mut ed, 61, 10);
    assert!(s[0].starts_with("    1 a1") && s[0].ends_with("│    3 b27"), "{s:?}");
    ed.run_action(Action::Named("window.right"));
    assert_eq!((file(&ed), ed.line()), ("b.txt".into(), 29));

    // Closing gives the room back and keeps the file.
    ed.run_ex("q");
    assert!(!ed.quit);
    assert_eq!(
        (file(&ed), ed.windows.count(), ed.buffers().len()),
        ("a.txt".into(), 1, 2)
    );
    assert!(!screen(&mut ed, 61, 10)[0].contains('│'));
    ed.run_ex("q");
    assert!(ed.quit);
}

#[test]
fn moving_around() {
    let (mut ed, _) = editor("move");
    screen(&mut ed, 100, 30);
    // 0 | 1 over 2 | 3
    ed.run_ex("vs");
    ed.run_ex("vs");
    screen(&mut ed, 100, 30);
    go(&mut ed, "window.left");
    ed.run_ex("sp");
    screen(&mut ed, 100, 30);
    let at = |ed: &Editor| ed.windows.focused();
    let (low, high, first, last) = (3, 1, 0, 2);
    assert_eq!(at(&ed), low);
    for (key, to) in [
        ("window.up", high),
        ("window.up", low),
        ("window.down", high),
        ("window.right", last),
        ("window.right", first),
        ("window.left", last),
        ("window.left", high),
        ("window.left", first),
    ] {
        go(&mut ed, key);
        assert_eq!(at(&ed), to, "{key}");
    }
    // Nothing above or below the full-height ones.
    go(&mut ed, "window.down");
    assert_eq!(at(&ed), first);

    // The tree is the leftmost, both ways round.
    ed.run_ex("set dock dockside=bottom filetree");
    ed.sync_filetree();
    screen(&mut ed, 130, 30);
    ed.run_action(Action::Named("window.left"));
    assert_eq!(ed.focus, Focus::Tree);
    ed.run_action(Action::Named("window.left"));
    assert_eq!((ed.focus, at(&ed)), (Focus::Editor, last));
    ed.run_action(Action::Named("window.right"));
    assert_eq!(ed.focus, Focus::Tree);
    ed.run_action(Action::Named("window.right"));
    assert_eq!((ed.focus, at(&ed)), (Focus::Editor, first));

    // Too small for them all: the one with the cursor, and they come back.
    let s = screen(&mut ed, 24, 8);
    assert!(!s[0].contains('│'), "{s:?}");
    assert_eq!(ed.windows.count(), 4);
    ed.run_ex("only");
    assert_eq!((ed.windows.count(), at(&ed)), (1, first));
    ed.run_ex("close");
    assert!(message(&ed).starts_with("E444"));
}

#[test]
fn one_file_in_two_windows() {
    let (mut ed, _) = editor("same");
    screen(&mut ed, 61, 12);
    ed.type_keys("20G");
    ed.run_ex("vs");
    ed.type_keys("gg");
    // Lines added above in one move the other along with its text.
    ed.type_keys("Onew<CR>new<Esc>");
    let s = screen(&mut ed, 61, 12);
    assert!(s[0].contains("│    1 new"), "{s:?}");
    ed.run_action(Action::Named("window.left"));
    assert_eq!(ed.doc.text.line(ed.line()).to_string(), "a20\n");
    ed.type_keys("u");
    ed.run_action(Action::Named("window.right"));
    ed.type_keys("dG");
    screen(&mut ed, 61, 12);
    ed.run_action(Action::Named("window.left"));
    assert_eq!(ed.cursor, 0);
    ed.type_keys("u");

    // A previewed :s that is taken back leaves the other window alone.
    ed.type_keys("20G");
    ed.run_action(Action::Named("window.right"));
    ed.type_keys(":%s/a/long text<BS>");
    screen(&mut ed, 61, 12);
    ed.type_keys("<Esc>");
    ed.run_action(Action::Named("window.left"));
    assert_eq!(ed.doc.text.line(ed.line()).to_string(), "a20\n");

    // Read again: both windows show the new copy, at the same line.
    ed.run_action(Action::Named("window.right"));
    ed.run_ex("e!");
    screen(&mut ed, 61, 12);
    ed.run_action(Action::Named("window.left"));
    assert_eq!((ed.windows.count(), ed.line()), (2, 19));
    ed.run_action(Action::Named("window.right"));
    assert_eq!(ed.windows.count(), 2);
}

#[test]
fn no_room_and_deleted_buffers() {
    let (mut ed, dir) = editor("room");
    screen(&mut ed, 61, 10);
    ed.run_ex("vs");
    screen(&mut ed, 61, 10);
    ed.run_ex("vs");
    assert_eq!((message(&ed).as_str(), ed.windows.count()), ("E36: Not enough room", 2));
    // As many as fit, with no other limit.
    screen(&mut ed, 400, 100);
    for _ in 0..12 {
        ed.run_ex("vs");
        screen(&mut ed, 400, 100);
    }
    assert_eq!(ed.windows.count(), 14);
    ed.run_ex("only");

    // Deleting a file closes the other windows on it.
    ed.run_ex(&format!("vs {}", dir.join("b.txt").display()));
    ed.run_ex("sp");
    ed.run_ex("bd");
    assert_eq!((file(&ed), ed.windows.count()), ("a.txt".into(), 2));
    // Changes shown elsewhere survive :e! of another file.
    ed.type_keys("x");
    ed.run_ex(&format!("e! {}", dir.join("c.txt").display()));
    assert_eq!(ed.modified_parked().len(), 1);
    // An unnamed file with changes can't be lost by closing its window.
    ed.run_ex("only");
    let mut ed = Editor::new(Document::empty());
    ed.run_ex(&format!("vs {}", dir.join("b.txt").display()));
    ed.run_action(Action::Named("window.left"));
    ed.type_keys("ihi<Esc>");
    ed.run_ex("q");
    assert!(message(&ed).starts_with("E37"));
    ed.run_action(Action::Named("window.right"));
    ed.run_ex("only");
    assert!(message(&ed).starts_with("E445"));
    assert_eq!(ed.windows.count(), 2);
}

#[test]
fn random_window_commands() {
    let (mut ed, dir) = editor("random");
    let cfg = mmte::config::Config::load(&dir);
    ed.apply_config(&cfg);
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 20) as usize % n
    };
    let open = |f: &str, how: &str| format!("{how} {}", dir.join(f).display());
    for i in 0..1000 {
        match next(26) {
            0 | 1 => ed.run_ex("vs"),
            2 | 3 => ed.run_ex("sp"),
            4 => ed.run_ex("close"),
            5 if next(6) == 0 => ed.run_ex("only"),
            6 => ed.run_action(Action::Named("window.left")),
            7 => ed.run_action(Action::Named("window.right")),
            8 => ed.run_action(Action::Named("window.up")),
            9 => ed.run_action(Action::Named("window.down")),
            10 => ed.run_ex(&open(["a.txt", "b.txt", "c.txt"][next(3)], "e")),
            11 => ed.run_ex(&open(["a.txt", "b.txt", "c.txt"][next(3)], "e!")),
            12 => ed.run_ex("e!"),
            13 if next(4) == 0 => ed.run_ex("bd!"),
            14 => ed.type_keys("dd"),
            15 => ed.type_keys("dG"),
            16 => ed.type_keys("u"),
            17 => ed.type_keys("onew<CR>line<Esc>"),
            // Rows of wrapped lines, taller than some windows.
            23 => ed.type_keys("oa long line of words <Esc>yy20pgJgJgJ3gj<C-e>"),
            24 => ed.run_ex("set wrap!"),
            18 => ed.type_keys("G"),
            19 => ed.type_keys("gg"),
            20 => ed.type_keys(":%s/new/older"),
            21 | 22 => {
                ed.run_action(Action::Named("window.resize"));
                ed.type_keys(["hhh", "jj", "kkk", "ll", "="][next(5)]);
            }
            _ => ed.run_ex("bn"),
        }
        let (w, h) = ([30, 80, 200][next(3)], [6, 24, 60][next(3)]);
        screen(&mut ed, w, h);
        if ed.mode != Mode::Normal || ed.resizing {
            ed.type_keys("<Esc>");
        }
        // Every window shows an open file, at a place inside it.
        let others: Vec<(u32, u64)> = ed.windows.others().collect();
        assert_eq!(others.len() + 1, ed.windows.count());
        for (id, doc) in others {
            assert_ne!(id, ed.windows.focused());
            let docs = std::iter::once(&ed.doc).chain(ed.parked.iter().map(|p| &p.doc));
            let doc = docs
                .into_iter()
                .find(|d| d.id == doc)
                .unwrap_or_else(|| panic!("step {i}: file gone"));
            let (cursor, top) = doc.places[&id];
            assert!(cursor.max(top) <= doc.text.len_chars(), "step {i}");
        }
        let places = std::iter::once(&ed.doc).chain(ed.parked.iter().map(|p| &p.doc));
        assert_eq!(
            places.map(|d| d.places.len()).sum::<usize>(),
            ed.windows.count() - 1,
            "step {i}"
        );
        assert!(ed.cursor <= ed.doc.text.len_chars());
    }
}

#[test]
fn resizing() {
    let (mut ed, _) = editor("resize");
    ed.run_action(Action::Named("window.resize"));
    assert!(!ed.resizing && message(&ed) == "Only one window");
    // The column of the line between two side by side.
    let line = |ed: &mut Editor, w: u16| screen(ed, w, 24)[0].chars().position(|c| c == '│').unwrap();
    screen(&mut ed, 101, 24);
    ed.run_ex("vs");
    assert_eq!(line(&mut ed, 101), 50);
    // The last window has its left border moved; the first its right one.
    ed.run_action(Action::Named("window.resize"));
    assert!(screen(&mut ed, 101, 24)[22].contains("RESIZE"));
    ed.type_keys("hh<Left>");
    assert_eq!(line(&mut ed, 101), 38);
    ed.type_keys("l<Esc>");
    assert!(!ed.resizing);
    assert_eq!((line(&mut ed, 101), ed.cursor), (42, 0));
    ed.run_action(Action::Named("window.left"));
    ed.run_action(Action::Named("window.resize_right"));
    assert_eq!(line(&mut ed, 101), 46);

    // Kept as a share of the screen.
    assert_eq!(line(&mut ed, 201), 92);
    assert_eq!(line(&mut ed, 101), 46);
    // It stops while both are still readable.
    ed.run_action(Action::Named("window.resize"));
    ed.type_keys(&"h".repeat(40));
    assert_eq!(line(&mut ed, 101), 20);
    ed.type_keys(&"l".repeat(40));
    assert_eq!(line(&mut ed, 101), 80);
    ed.type_keys("=");
    assert_eq!(line(&mut ed, 101), 50);
    // Any other key ends it and does its own work.
    ed.type_keys("3G");
    assert_eq!((ed.resizing, ed.line()), (false, 2));

    // One above the other: only that line of windows changes.
    ed.run_ex("sp");
    let name = |ed: &mut Editor| {
        let s = screen(ed, 101, 24);
        s.iter().position(|l| l.contains("a.txt")).unwrap()
    };
    let before = name(&mut ed);
    ed.run_action(Action::Named("window.resize_up"));
    assert_eq!((name(&mut ed), line(&mut ed, 101)), (before - 2, 50));
    ed.run_action(Action::Named("window.resize_left"));
    assert_eq!((name(&mut ed), line(&mut ed, 101)), (before - 2, 46));

    // Shift+arrow is the arrow until something is bound to it.
    ed.type_keys("gg<S-Down>");
    assert_eq!(ed.line(), 1);
    ed.type_keys("i<S-Right>x<Esc>u");
    assert_eq!(ed.doc.text.line(1).to_string(), "a2\n");
}
