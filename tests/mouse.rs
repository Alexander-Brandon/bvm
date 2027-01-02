//! The mouse: clicks, selecting, the wheel, lists and split borders.

use std::fs;
use std::path::{Path, PathBuf};

use mmte::api::{Host, Page, Plugin, PluginSpec, Row, RowKind};
use mmte::config::Config;
use mmte::document::Document;
use mmte::editor::{Editor, Mode};
use mmte::explorer::Focus;
use mmte::grammar::VisualKind;
use mmte::keymap::Action;
use ratatui_crossterm::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind as Kind};
use ropey::Rope;

const LEFT: MouseButton = MouseButton::Left;

fn editor(text: &str) -> Editor {
    let mut doc = Document::empty();
    doc.text = Rope::from_str(text);
    let mut ed = Editor::new(doc);
    ed.regs.use_clipboard = false;
    // Through a config, so every file opened gets the same options.
    let mut cfg = Config::load(Path::new("/nonexistent"));
    for o in "mouse showtabline=0 scrolloff=0 nonu nornu signcolumn=no ts=4".split(' ') {
        cfg.options.set(o).unwrap();
    }
    ed.apply_config(&cfg);
    screen(&mut ed);
    ed
}

/// An editor on files a, b and c of 40 numbered lines, all open, a shown.
fn files(name: &str) -> (Editor, PathBuf) {
    let dir = std::env::temp_dir().join(format!("mmte-mouse-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let mut ed = editor("");
    for f in ["a", "b", "c"] {
        let text: String = (1..=40).map(|i| format!("{f}{i}\n")).collect();
        let path = dir.join(format!("{f}.txt"));
        fs::write(&path, text).unwrap();
        ed.run_ex(&format!("e {}", path.display()));
    }
    ed.run_ex(&format!("e {}", dir.join("a.txt").display()));
    screen(&mut ed);
    (ed, dir)
}

/// Draws a 61x20 screen: text on rows 0 to 17.
fn screen(ed: &mut Editor) -> Vec<String> {
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(61, 20)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    let buf = term.backend().buffer();
    (0..20)
        .map(|y| (0..61).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect()
}

fn mouse(ed: &mut Editor, kind: Kind, x: u16, y: u16) {
    ed.handle_mouse(MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    });
    screen(ed);
}

fn click(ed: &mut Editor, x: u16, y: u16) {
    mouse(ed, Kind::Down(LEFT), x, y);
    mouse(ed, Kind::Up(LEFT), x, y);
}

fn drag(ed: &mut Editor, from: (u16, u16), to: (u16, u16)) {
    mouse(ed, Kind::Down(LEFT), from.0, from.1);
    mouse(ed, Kind::Drag(LEFT), to.0, to.1);
    mouse(ed, Kind::Up(LEFT), to.0, to.1);
}

fn at(ed: &Editor) -> (usize, usize) {
    (ed.line() + 1, ed.col() + 1)
}

/// What `y` would take in Visual mode.
fn selected(ed: &mut Editor) -> String {
    assert!(matches!(ed.mode, Mode::Visual(_)), "not selecting: {:?}", ed.mode);
    ed.type_keys("y");
    ed.regs.get('"').unwrap().text
}

fn file(ed: &Editor) -> String {
    let p = ed.doc.path.as_ref().unwrap();
    p.file_name().unwrap().to_string_lossy().into_owned()
}

#[test]
fn click_lands_on_the_char() {
    let mut ed = editor("\tab\n日本x\nlong");
    for (x, y, want) in [
        (2, 0, (1, 1)),  // inside the tab
        (4, 0, (1, 2)),  // just past it
        (50, 0, (1, 3)), // past the end
        (1, 1, (2, 1)),  // the right half of a wide char
        (2, 1, (2, 2)),  // the next one
        (4, 1, (2, 3)),  // after both
        (0, 15, (3, 1)), // below the text
        (3, 19, (3, 1)), // the command line: nothing
    ] {
        click(&mut ed, x, y);
        assert_eq!(at(&ed), want, "click at {x},{y}");
        assert_eq!(ed.mode, Mode::Normal);
    }

    // Line numbers and signs: `nu` takes four columns, signs two.
    ed.run_ex("set nu signcolumn=yes");
    screen(&mut ed);
    click(&mut ed, 6 + 2, 2);
    assert_eq!(at(&ed), (3, 3));
    click(&mut ed, 1, 1);
    assert_eq!(at(&ed), (2, 1), "the gutter goes to the line's start");
}

#[test]
fn click_in_a_view_scrolled_sideways() {
    let mut ed = editor(&format!("{}\n", "0123456789".repeat(10)));
    ed.type_keys("$");
    screen(&mut ed);
    let left = ed.view.left;
    assert!(left > 0);
    click(&mut ed, 5, 0);
    assert_eq!(at(&ed), (1, left + 6));
    assert_eq!(ed.view.left, left);
}

#[test]
fn nothing_happens_with_mouse_off() {
    let mut ed = editor("one two\nthree\n");
    ed.run_ex("set nomouse");
    click(&mut ed, 2, 1);
    mouse(&mut ed, Kind::ScrollDown, 2, 1);
    assert_eq!((at(&ed), ed.view.top), ((1, 1), 0));
}

#[test]
fn drag_selects() {
    let mut ed = editor("one two three\nfour five\n");
    drag(&mut ed, (4, 0), (6, 0));
    assert_eq!(selected(&mut ed), "two");
    drag(&mut ed, (3, 1), (8, 0));
    assert_eq!(selected(&mut ed), "three\nfour", "backwards, both ends included");
    // Pressing alone selects nothing, and a click ends a selection.
    drag(&mut ed, (0, 0), (3, 0));
    click(&mut ed, 5, 1);
    assert_eq!((ed.mode.clone(), at(&ed)), (Mode::Normal, (2, 6)));
    ed.type_keys("gv");
    assert_eq!(selected(&mut ed), "one ");
}

#[test]
fn double_and_triple_click() {
    let mut ed = editor("one two three\nfour five\n\n");
    click(&mut ed, 5, 0);
    click(&mut ed, 5, 0);
    assert_eq!(selected(&mut ed), "two");

    click(&mut ed, 6, 1);
    mouse(&mut ed, Kind::Down(LEFT), 6, 1);
    mouse(&mut ed, Kind::Drag(LEFT), 5, 0);
    assert_eq!(selected(&mut ed), "two three\nfour five", "whole words both ways");

    for _ in 0..3 {
        click(&mut ed, 1, 1);
    }
    assert_eq!(ed.mode, Mode::Visual(VisualKind::Line));
    assert_eq!(selected(&mut ed), "four five");

    click(&mut ed, 0, 2);
    click(&mut ed, 0, 2);
    assert_eq!(at(&ed), (3, 1), "no word on an empty line");
}

/// Two clicks with the text moved in between are on two different words.
#[test]
fn clicks_around_a_scroll_are_no_double_click() {
    let (mut ed, _dir) = files("scrolled");
    click(&mut ed, 1, 5);
    mouse(&mut ed, Kind::ScrollDown, 1, 5);
    click(&mut ed, 1, 5);
    assert_eq!((ed.mode.clone(), at(&ed)), (Mode::Normal, (9, 2)));
    ed.type_keys("<C-e>");
    screen(&mut ed);
    click(&mut ed, 1, 5);
    assert_eq!((ed.mode.clone(), at(&ed)), (Mode::Normal, (10, 2)));
}

#[test]
fn clicking_in_insert_mode() {
    let mut ed = editor("one\ntwo\n");
    ed.type_keys("iab");
    click(&mut ed, 40, 1);
    assert_eq!((ed.mode.clone(), at(&ed)), (Mode::Insert, (2, 4)), "past the last char");
    ed.type_keys("cd<Esc>");
    assert_eq!(ed.doc.text.to_string(), "abone\ntwocd\n");
    ed.type_keys("u");
    assert_eq!(ed.doc.text.to_string(), "abone\ntwo\n", "two undo steps");
    // Dragging leaves Insert mode.
    ed.type_keys("i");
    drag(&mut ed, (0, 0), (1, 0));
    assert_eq!(selected(&mut ed), "ab");
}

#[test]
fn the_mouse_is_not_recorded() {
    let mut ed = editor("one\ntwo\nthree\n");
    ed.type_keys("qax");
    click(&mut ed, 0, 1);
    ed.type_keys("q");
    assert_eq!(ed.regs.get('a').unwrap().text, "x");
    // It drops a command half typed, and `.` still repeats the last change.
    ed.type_keys("d");
    click(&mut ed, 0, 2);
    ed.type_keys(".");
    assert_eq!(ed.doc.text.to_string(), "ne\ntwo\nhree\n");
}

#[test]
fn text_stays_put_under_the_pointer() {
    let text: String = (1..=60).map(|i| format!("line {i}\n")).collect();
    let mut ed = editor(&text);
    ed.run_ex("set scrolloff=5");
    ed.type_keys("30G");
    screen(&mut ed);
    let top = ed.view.top;
    click(&mut ed, 0, 0);
    click(&mut ed, 0, 0);
    assert_eq!((ed.view.top, ed.line()), (top, top), "both clicks hit the same line");
    ed.type_keys("<Esc>");
    screen(&mut ed);
    assert_eq!(ed.view.top, top - 5, "the margin is back with the next key");
}

#[test]
fn wheel_scrolls_the_window_under_it() {
    let (mut ed, dir) = files("wheel");
    ed.run_ex(&format!("vs {}", dir.join("b.txt").display()));
    screen(&mut ed);
    ed.type_keys("i");
    mouse(&mut ed, Kind::ScrollDown, 5, 5);
    let s = screen(&mut ed);
    assert!(s[0].starts_with("a4 ") && s[0].contains("│b1 "), "{s:?}");
    assert_eq!((file(&ed), ed.mode.clone()), ("b.txt".into(), Mode::Insert));
    mouse(&mut ed, Kind::ScrollDown, 40, 5);
    assert_eq!((ed.view.top, at(&ed)), (3, (4, 1)));
    mouse(&mut ed, Kind::ScrollUp, 40, 5);
    mouse(&mut ed, Kind::ScrollUp, 40, 5);
    assert_eq!(ed.view.top, 0);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn click_moves_between_windows() {
    let (mut ed, dir) = files("focus");
    ed.run_ex(&format!("vs {}", dir.join("b.txt").display()));
    screen(&mut ed);
    ed.type_keys("ix");
    click(&mut ed, 1, 4);
    assert_eq!(
        (file(&ed), at(&ed), ed.mode.clone()),
        ("a.txt".into(), (5, 2), Mode::Normal)
    );
    // The row with the name works too, and Insert mode ended properly.
    click(&mut ed, 40, 17);
    assert_eq!(file(&ed), "b.txt");
    ed.type_keys("u");
    assert!(!ed.doc.is_modified());
    // A drag stays in the window it began in.
    drag(&mut ed, (31, 1), (2, 3));
    assert_eq!((file(&ed), at(&ed)), ("b.txt".into(), (4, 1)));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn drag_split_borders() {
    let (mut ed, dir) = files("border");
    ed.run_ex("vs");
    ed.run_ex("sp");
    let bar = |ed: &mut Editor| screen(ed)[0].chars().position(|c| c == '│').unwrap();
    assert_eq!(bar(&mut ed), 30);
    drag(&mut ed, (30, 3), (24, 5));
    assert_eq!(bar(&mut ed), 24);
    // No further than the smallest window.
    drag(&mut ed, (24, 3), (2, 3));
    assert_eq!(bar(&mut ed), 20);
    // Between the two on the right: the row with the upper one's name.
    let name = |ed: &mut Editor| screen(ed).iter().position(|r| r[24..].contains("a.txt")).unwrap();
    assert_eq!(name(&mut ed), 8);
    drag(&mut ed, (40, 8), (40, 11));
    assert_eq!((name(&mut ed), bar(&mut ed)), (11, 20));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn buffer_row() {
    let (mut ed, dir) = files("tabs");
    ed.run_ex("set showtabline=1");
    let s = screen(&mut ed);
    let x = s[0].find("c.txt").unwrap() as u16;
    ed.type_keys("i");
    click(&mut ed, x, 0);
    assert_eq!((file(&ed), ed.mode.clone()), ("c.txt".into(), Mode::Normal));
    click(&mut ed, 60, 0);
    assert_eq!(file(&ed), "c.txt", "past the last file");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn file_listing() {
    let (mut ed, dir) = files("tree");
    // `:Explore`: a title, `../`, then a, b and c.
    ed.explore(&dir.to_string_lossy());
    screen(&mut ed);
    click(&mut ed, 2, 3);
    let ex = ed.explore.as_ref().unwrap();
    assert_eq!(ex.entries[ex.selected].name, "b.txt");
    click(&mut ed, 2, 3);
    assert_eq!(file(&ed), "b.txt");
    // The next click there is on the text, not a triple click.
    click(&mut ed, 2, 3);
    assert_eq!((ed.mode.clone(), at(&ed)), (Mode::Normal, (4, 2)));

    // The tree takes the focus, and a click in the text gives it back.
    ed.tree = Some(mmte::explorer::Explorer::open(&dir));
    ed.run_ex("set dock dockside=bottom filetree filetreewidth=20");
    screen(&mut ed);
    click(&mut ed, 43, 4);
    assert_eq!((ed.focus, ed.tree.as_ref().unwrap().selected), (Focus::Tree, 3));
    click(&mut ed, 43, 15);
    assert_eq!(ed.tree.as_ref().unwrap().selected, 3, "below the last file");
    click(&mut ed, 1, 2);
    assert_eq!((ed.focus, at(&ed)), (Focus::Editor, (3, 2)));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn picker() {
    let (mut ed, dir) = files("picker");
    ed.run_action(Action::Named("buffer.list"));
    let s = screen(&mut ed);
    let y = s.iter().position(|r| r.contains("  3 ")).unwrap() as u16;
    let x = 20;
    click(&mut ed, x, y);
    assert!(ed.ide.menu.is_some(), "one click only selects");
    click(&mut ed, x, y);
    assert_eq!((file(&ed), ed.ide.menu.is_none()), ("c.txt".into(), true));
    // A click beside the box closes it and does nothing else.
    ed.run_action(Action::Named("buffer.list"));
    screen(&mut ed);
    let before = at(&ed);
    click(&mut ed, 3, 17);
    assert_eq!((ed.ide.menu.is_none(), at(&ed)), (true, before));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn panel_moves_and_resizes() {
    let (mut ed, dir) = files("panel");
    ed.tree = Some(mmte::explorer::Explorer::open(&dir));
    ed.run_ex("set dock dockside=bottom filetree filetreewidth=20");
    let s = screen(&mut ed);
    // On the right by default, its line towards the text.
    assert_eq!(s[2].chars().nth(41), Some('│'), "{s:?}");
    assert!(s[2].starts_with("a3") && s[2].contains("a.txt"), "{s:?}");
    // Its line changes the width and leaves the focus alone.
    drag(&mut ed, (41, 5), (36, 5));
    assert_eq!((ed.opts.filetreewidth, ed.focus), (25, Focus::Editor));
    drag(&mut ed, (36, 5), (0, 5));
    assert_eq!(ed.opts.filetreewidth, 30, "half the screen at most");
    drag(&mut ed, (31, 5), (60, 5));
    assert_eq!(ed.opts.filetreewidth, 8, "and no narrower than this");
    ed.run_ex("set filetreewidth=20");
    screen(&mut ed);
    // The title row moves it; a click or a small slip doesn't.
    drag(&mut ed, (45, 0), (40, 3));
    assert_eq!((ed.opts.panelside.as_str(), ed.focus), ("right", Focus::Tree));
    drag(&mut ed, (45, 0), (5, 3));
    assert_eq!(ed.opts.panelside, "left");
    let s = screen(&mut ed);
    assert_eq!(s[2].chars().nth(19), Some('│'), "{s:?}");
    drag(&mut ed, (19, 5), (24, 5));
    assert_eq!(ed.opts.filetreewidth, 25);
    // Another file keeps it all.
    ed.run_ex(&format!("e {}", dir.join("b.txt").display()));
    assert_eq!((ed.opts.panelside.as_str(), ed.opts.filetreewidth), ("left", 25));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn dock() {
    let (mut ed, dir) = files("dock");
    ed.tree = Some(mmte::explorer::Explorer::open(&dir));
    assert!(!screen(&mut ed)[0].contains('≡'), "off by default");
    ed.run_action(Action::Named("dock.toggle"));
    assert!(screen(&mut ed)[0].ends_with("│ ≡ "));
    // Its icon shows the panel and moves into it, then hides it.
    click(&mut ed, 59, 0);
    assert!(ed.tree_shown() && ed.focus == Focus::Tree);
    click(&mut ed, 59, 0);
    assert!(!ed.tree_shown() && ed.focus == Focus::Editor);
    click(&mut ed, 59, 9);
    assert!(!ed.tree_shown(), "beside the icon");
    // Pressing the icon and letting go elsewhere on the strip does nothing.
    drag(&mut ed, (59, 0), (59, 6));
    assert!(!ed.tree_shown() && ed.opts.dockside == "right");
    // Dragged to each edge, from the icon too. It goes by the nearest one.
    for (from, to, side) in [
        ((59, 0), (30, 1), "top"),
        ((30, 0), (30, 16), "bottom"),
        ((3, 17), (1, 8), "left"),
    ] {
        drag(&mut ed, from, to);
        assert_eq!(ed.opts.dockside, side);
        let s = screen(&mut ed);
        let shown = match side {
            "top" => s[0].starts_with(" ≡  /  G ") && s[1].starts_with("a1"),
            "bottom" => s[17].starts_with(" ≡  /  G ") && s[0].starts_with("a1"),
            _ => s[0].starts_with(" ≡ │a1"),
        };
        assert!(shown && !ed.tree_shown(), "{side}: {s:?}");
    }
    // Clicks in the text still land right beside it.
    click(&mut ed, 5, 3);
    assert_eq!(at(&ed), (4, 2));
    ed.run_action(Action::Named("dock.toggle"));
    assert!(screen(&mut ed)[0].starts_with("a1"));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn dock_picker() {
    let (mut ed, dir) = files("dock-picker");
    ed.tree = Some(mmte::explorer::Explorer::open(&dir));
    let pick = |ed: &mut Editor| ed.run_action(Action::Named("dock.pick"));
    // It lists the views without turning the dock on.
    pick(&mut ed);
    let s = screen(&mut ed).join("\n");
    for name in ["≡  Files", "/  Search", "G  Git", "S  Sessions", "A  Agent"] {
        assert!(s.contains(name), "{name}: {s}");
    }
    assert!(!ed.opts.dock && !ed.tree_shown());
    ed.type_keys("<Esc>");
    assert!(ed.ide.menu.is_none() && !ed.tree_shown());
    // Typing filters, and Enter opens the view and moves into it.
    pick(&mut ed);
    ed.type_keys("files<CR>");
    assert!(ed.tree_shown() && ed.focus == Focus::Tree && !ed.opts.dock);
    // From inside the panel, on to another view.
    pick(&mut ed);
    ed.type_keys("sessions<CR>");
    assert!(!ed.tree_shown() && ed.focus == Focus::Sessions);
    // The open one is marked, and choosing it hides it.
    pick(&mut ed);
    ed.type_keys("sessions");
    let s = screen(&mut ed);
    assert!(
        s.iter().any(|l| l.contains("S  Sessions") && l.contains("open")),
        "{s:?}"
    );
    ed.type_keys("<CR>");
    assert_eq!(ed.focus, Focus::Editor);
    let _ = fs::remove_dir_all(dir);
}

/// The left, top, right and bottom of the box on screen, if there is one.
fn boxed(s: &[String]) -> Option<(usize, usize, usize, usize)> {
    let col = |r: &String, c: char| r.chars().position(|x| x == c);
    let top = s.iter().position(|r| r.contains('╭'))?;
    let bottom = s.iter().position(|r| r.contains('╰'))?;
    Some((col(&s[top], '╭')?, top, col(&s[top], '╮')?, bottom))
}

#[test]
fn without_the_dock_pages_are_boxes() {
    let (mut ed, dir) = files("boxes");
    ed.tree = Some(mmte::explorer::Explorer::open(&dir));
    let plain = screen(&mut ed);
    let run = |ed: &mut Editor, name| ed.run_action(Action::Named(name));
    for (action, title, focus) in [
        ("search.toggle", "Search", Focus::Search),
        ("git.toggle", "Git", Focus::Git),
        ("plugins.toggle", "Plugins", Focus::Plugins),
        ("theme.toggle", "Theme: default", Focus::Theme),
        ("sessions.toggle", "Sessions", Focus::Sessions),
        ("filetree.toggle", "mmte-mouse-", Focus::Tree),
    ] {
        run(&mut ed, action);
        let s = screen(&mut ed);
        let (left, top, right, bottom) = boxed(&s).unwrap_or_else(|| panic!("{action}: {s:?}"));
        assert!(s[top].contains(title), "{action}: {s:?}");
        // The folder's path fills the border.
        assert!(focus == Focus::Tree || s[top].contains("──"), "{action}: {s:?}");
        assert!(
            s[bottom].contains("Enter") && s[bottom].contains("Esc"),
            "{action}: {s:?}"
        );
        for row in &s[top + 1..bottom] {
            let at = |x: usize| row.chars().nth(x);
            assert_eq!((at(left), at(right)), (Some('│'), Some('│')), "{action}: {s:?}");
        }
        // The code stays where it was, under it.
        assert_eq!((s[0].as_str(), &s[17]), (plain[0].as_str(), &plain[17]), "{action}");
        assert_eq!(ed.focus, focus);
        // Esc closes it, and one press of the key opens it again.
        ed.type_keys("<Esc>");
        assert_eq!(screen(&mut ed)[..18], plain[..18], "{action}");
        run(&mut ed, action);
        assert!(boxed(&screen(&mut ed)).is_some(), "{action}");
        run(&mut ed, action);
        assert_eq!(screen(&mut ed)[..18], plain[..18], "{action}");
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_boxed_page_closes_when_it_is_left() {
    let (mut ed, dir) = files("boxed-tree");
    ed.tree = Some(mmte::explorer::Explorer::open(&dir));
    let toggle = |ed: &mut Editor| ed.run_action(Action::Named("filetree.toggle"));
    let shown = |ed: &mut Editor| boxed(&screen(ed)).is_some() && ed.tree_shown();
    // Opening a file from it, by key and with the mouse.
    toggle(&mut ed);
    assert!(shown(&mut ed));
    ed.type_keys("j<CR>");
    assert!(!shown(&mut ed) && !ed.tree_shown());
    assert_eq!((file(&ed), ed.focus), ("b.txt".into(), Focus::Editor));
    toggle(&mut ed);
    let s = screen(&mut ed);
    let (left, top, ..) = boxed(&s).unwrap();
    let y = s.iter().position(|r| r.contains(" c.txt")).unwrap() as u16;
    // Its border does nothing, not even as a panel's line would.
    drag(&mut ed, (left as u16, y), (2, y));
    drag(&mut ed, (left as u16 + 4, top as u16), (2, y));
    assert!(shown(&mut ed) && ed.opts.panelside == "right");
    click(&mut ed, left as u16 + 4, y);
    click(&mut ed, left as u16 + 4, y);
    assert!(!shown(&mut ed) && file(&ed) == "c.txt");
    // A click beside it, going to a window, and another file by its name.
    toggle(&mut ed);
    screen(&mut ed);
    click(&mut ed, 2, 17);
    assert!(!shown(&mut ed) && ed.focus == Focus::Editor);
    toggle(&mut ed);
    assert!(shown(&mut ed));
    ed.run_action(Action::Named("window.left"));
    assert!(!shown(&mut ed) && !ed.tree_shown());
    toggle(&mut ed);
    assert!(shown(&mut ed));
    ed.type_keys(&format!(":e {}<CR>", dir.join("a.txt").display()));
    assert!(!shown(&mut ed) && file(&ed) == "a.txt" && ed.focus == Focus::Editor);
    // The option opens it, and turning the dock on puts it at the side.
    ed.run_ex("set filetree");
    assert!(shown(&mut ed) && ed.focus == Focus::Tree);
    ed.run_ex("set dock");
    assert!(boxed(&screen(&mut ed)).is_none() && ed.tree_shown());
    // Left at the side it stays, until the dock goes.
    ed.run_action(Action::Named("window.left"));
    screen(&mut ed);
    assert!(ed.tree_shown() && ed.focus == Focus::Editor);
    ed.run_ex("set nodock");
    assert!(!shown(&mut ed) && !ed.tree_shown());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn unsaved_colours_outlive_the_boxed_theme_page() {
    let (mut ed, dir) = files("boxed-theme");
    let toggle = |ed: &mut Editor| ed.run_action(Action::Named("theme.toggle"));
    toggle(&mut ed);
    screen(&mut ed);
    ed.type_keys("<CR>123456<CR>");
    assert!(ed.theme_view.changed());
    // Out of the way for a look at the code, and back with them.
    ed.type_keys("<Esc>");
    assert!(boxed(&screen(&mut ed)).is_none() && ed.theme_view.changed());
    screen(&mut ed);
    assert_eq!(ed.focus, Focus::Editor);
    toggle(&mut ed);
    assert!(boxed(&screen(&mut ed)).is_some() && ed.theme_view.changed());
    ed.type_keys("q");
    assert!(boxed(&screen(&mut ed)).is_none() && !ed.theme_shown());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn dragged_positions_are_kept() {
    let (mut ed, dir) = files("kept");
    let state = dir.join("state");
    let config = |side: &str| {
        let mut cfg = Config::load(Path::new("/nonexistent"));
        for o in ["mouse", "dock", side] {
            cfg.options.set(o).unwrap();
        }
        cfg
    };
    let start = |ed: &mut Editor, side: &str| {
        ed.set_state_dir(Some(state.clone()));
        ed.regs.use_clipboard = false;
        ed.apply_config(&config(side));
        screen(ed);
    };
    start(&mut ed, "dockside=right");
    drag(&mut ed, (59, 5), (0, 5));
    assert_eq!(ed.opts.dockside, "left");
    let mut next = editor("");
    start(&mut next, "dockside=right");
    assert_eq!(next.opts.dockside, "left", "kept by the next mmte");
    let mut next = editor("");
    start(&mut next, "dockside=bottom");
    assert_eq!(next.opts.dockside, "bottom", "config.toml changed since");
    // `:set` is for this session only.
    next.run_ex("set panelside=left");
    let mut next = editor("");
    start(&mut next, "dockside=right");
    assert_eq!(next.opts.panelside, "right");
    let _ = fs::remove_dir_all(dir);
}

/// A plugin with a page of 30 rows, which says what was pressed and clicked.
struct Paged;

static PAGED: PluginSpec = PluginSpec {
    name: "paged",
    actions: &["paged.page"],
    new: |_| Ok(Box::new(Paged)),
    page: Some(Page {
        icon: "P",
        name: "Paged",
    }),
    gutter: true,
    ..PluginSpec::NONE
};

impl Plugin for Paged {
    fn action(&mut self, _: &str, h: &mut dyn Host) {
        h.toggle_page();
    }
    fn page(&self) -> Vec<Row> {
        let row = |n: usize| Row::new(RowKind::Item, format!("row {n} with a long name")).detail(format!("d{n}"));
        (0..30).map(row).collect()
    }
    fn page_key(&mut self, row: usize, key: char, h: &mut dyn Host) {
        h.message(&format!("{key:?} on {row}"));
        if key == '\n' {
            let path = h.path().unwrap().to_path_buf();
            h.open(&path, row, 0);
        }
    }
    fn gutter_click(&mut self, line: usize, h: &mut dyn Host) -> bool {
        h.message(&format!("beside {line}"));
        line != 5
    }
}

fn message(ed: &Editor) -> String {
    ed.message.as_ref().map(|m| m.text.clone()).unwrap_or_default()
}

#[test]
fn a_plugins_page_and_clicks_beside_lines() {
    let (mut ed, dir) = files("paged");
    ed.plugins = mmte::plugins::Plugins::new(&[&PAGED]);
    let config = |plugins: &str| {
        fs::write(dir.join("config.toml"), plugins).unwrap();
        let mut cfg = Config::load_with(&dir, &[&PAGED]);
        for o in "mouse dock showtabline=0 scrolloff=0 nu nornu signcolumn=no filetreewidth=20".split(' ') {
            cfg.options.set(o).unwrap();
        }
        cfg
    };
    ed.apply_config(&config(""));
    let icon = |ed: &mut Editor| screen(ed).iter().position(|r| r.ends_with("│ P "));
    assert_eq!(icon(&mut ed), None, "the plugin is off");
    click(&mut ed, 1, 3);
    assert_eq!((message(&ed).as_str(), at(&ed)), ("", (4, 1)));

    ed.apply_config(&config("plugins = [\"paged\"]"));
    let y = icon(&mut ed).expect("its icon in the dock") as u16;
    click(&mut ed, 59, y);
    assert_eq!(ed.focus, Focus::Page);
    // The dock has the last 4 columns, and the page the 20 before them.
    let page = |ed: &mut Editor| -> Vec<String> {
        let rows = screen(ed).into_iter().take(18);
        rows.map(|r| r.chars().skip(38).take(18).collect()).collect()
    };
    let rows = page(&mut ed);
    assert_eq!(rows[0].trim(), "Paged");
    assert_eq!(rows[1].trim(), "row 0 with a … d0");
    // Moving with keys, which scrolls; other keys go to the plugin.
    ed.type_keys("Gk");
    assert_eq!(page(&mut ed)[17].trim(), "row 28 with … d28");
    ed.type_keys("x");
    assert_eq!((message(&ed).as_str(), ed.focus), ("'x' on 28", Focus::Page));
    ed.type_keys("g");
    assert_eq!(page(&mut ed)[1].trim(), "row 0 with a … d0");
    mouse(&mut ed, Kind::ScrollDown, 45, 5);
    assert_eq!(page(&mut ed)[1].trim(), "row 3 with a … d3");
    // A click selects, and a double click is Enter, which goes to the code here.
    click(&mut ed, 45, 2);
    assert_eq!((at(&ed), ed.focus), ((4, 1), Focus::Page));
    click(&mut ed, 45, 2);
    assert_eq!(
        (message(&ed).as_str(), at(&ed), ed.focus),
        ("'\\n' on 4", (5, 1), Focus::Editor)
    );

    // Beside a line; the plugin doesn't want line 6, so the cursor goes there.
    let top = ed.view.top as u16;
    click(&mut ed, 1, 2 - top);
    assert_eq!((message(&ed).as_str(), at(&ed)), ("beside 2", (5, 1)));
    click(&mut ed, 1, 5 - top);
    assert_eq!((message(&ed).as_str(), at(&ed)), ("beside 5", (6, 1)));

    // One page at a time, and none once the plugin is off.
    ed.run_action(Action::Named("sessions.toggle"));
    assert!(ed.sessions_shown() && !page(&mut ed)[0].contains("Paged"));
    ed.plugin_action("paged.page");
    assert!(!ed.sessions_shown() && page(&mut ed)[0].contains("Paged"));
    ed.type_keys("q");
    assert_eq!(ed.focus, Focus::Editor);
    assert!(!page(&mut ed)[0].contains("Paged"));
    ed.plugin_action("paged.page");
    ed.apply_config(&config(""));
    assert!(!page(&mut ed)[0].contains("Paged"));
    ed.type_keys("j");
    assert_eq!(at(&ed), (7, 1), "keys go to the code again");
    let _ = fs::remove_dir_all(dir);
}
