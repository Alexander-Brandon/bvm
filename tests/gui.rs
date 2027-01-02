//! The mouse editing style: typing, selecting, GUI keys, hovering and the
//! right-click menu.

use std::path::Path;
use std::time::Duration;

use mmte::api::{Host, Plugin, PluginSpec};
use mmte::config::Config;
use mmte::document::{Diagnostic, Document};
use mmte::editor::{Editor, Mode};
use mmte::explorer::{Explorer, Focus};
use ratatui_core::layout::Position;
use ratatui_crossterm::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers as Mods, MouseButton, MouseEvent, MouseEventKind as Kind,
};
use ropey::Rope;

fn config(style: &str, keys: &str) -> Config {
    let mut cfg = Config::load(Path::new("/nonexistent"));
    let opts = "showtabline=0 scrolloff=0 nonu nornu signcolumn=no ts=4 sw=4 et noautocomplete";
    for o in opts.split(' ') {
        cfg.options.set(o).unwrap();
    }
    cfg.options.set(&format!("editorStyle={style}")).unwrap();
    let mut errors = Vec::new();
    cfg.keymap = mmte::keymap::Keymap::parse(&keys.parse().unwrap(), &mut errors);
    assert!(errors.is_empty(), "{errors:?}");
    cfg
}

fn editor(text: &str) -> Editor {
    let mut doc = Document::empty();
    doc.text = Rope::from_str(text);
    let mut ed = Editor::new(doc);
    ed.regs.use_clipboard = false;
    ed.apply_config(&config("mouse", ""));
    ed.settle_style();
    screen(&mut ed);
    ed
}

fn screen(ed: &mut Editor) -> Vec<String> {
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(60, 14)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    let buf = term.backend().buffer();
    (0..14)
        .map(|y| (0..60).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect()
}

#[test]
fn the_dock_is_on_unless_turned_off() {
    let docked = |ed: &mut Editor| screen(ed)[0].ends_with("│ ≡ ");
    let dir = std::env::temp_dir().join(format!("mmte-gui-dock-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let start = |options: &str| {
        std::fs::write(dir.join("config.toml"), format!("[options]\n{options}\n")).unwrap();
        let cfg = Config::load(&dir);
        assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
        let mut ed = Editor::new(Document::empty());
        ed.regs.use_clipboard = false;
        ed.apply_config(&cfg);
        ed.settle_style();
        ed
    };
    let mut ed = start("editor_style = \"mouse\"");
    assert!(docked(&mut ed));
    // Turned off by hand it stays off, for the next file too.
    ed.run_ex("set nodock");
    ed.run_ex(&format!("e {}", dir.join("other").display()));
    assert!(!docked(&mut ed));
    for options in [
        "dock = false\neditor_style = \"mouse\"",
        "editor_style = \"mouse\"\ndock = false",
        "editor_style = \"keyboard\"",
    ] {
        assert!(!docked(&mut start(options)), "{options}");
    }
    // mmte's own config leaves it to the style.
    std::fs::remove_file(dir.join("config.toml")).unwrap();
    let mut ed = Editor::new(Document::empty());
    ed.regs.use_clipboard = false;
    ed.apply_config(&Config::load(&dir));
    assert!(!docked(&mut ed));
    ed.run_ex("set editorstyle=mouse");
    assert!(docked(&mut ed));
    std::fs::remove_dir_all(dir).unwrap();
}

fn press(ed: &mut Editor, code: KeyCode, mods: Mods) {
    ed.handle_key(KeyEvent::new(code, mods));
    screen(ed);
}

fn ctrl(ed: &mut Editor, c: char) {
    press(ed, KeyCode::Char(c), Mods::CONTROL);
}

fn mouse(ed: &mut Editor, kind: Kind, x: u16, y: u16, modifiers: Mods) {
    ed.handle_mouse(MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers,
    });
    screen(ed);
}

fn drag(ed: &mut Editor, from: (u16, u16), to: (u16, u16)) {
    mouse(ed, Kind::Down(MouseButton::Left), from.0, from.1, Mods::NONE);
    if from != to {
        mouse(ed, Kind::Drag(MouseButton::Left), to.0, to.1, Mods::NONE);
    }
    mouse(ed, Kind::Up(MouseButton::Left), to.0, to.1, Mods::NONE);
}

fn text(ed: &Editor) -> String {
    ed.doc.text.to_string()
}

fn picked(ed: &Editor) -> String {
    let (s, e) = ed.selection().unwrap_or((0, 0));
    ed.doc.text.slice(s..e).to_string()
}

#[test]
fn typing_always_inserts() {
    let mut ed = editor("");
    ed.type_keys("dd one two");
    assert_eq!((text(&ed).as_str(), &ed.mode), ("dd one two", &Mode::Insert));
    ed.type_keys("<Esc>:x");
    assert_eq!(text(&ed), "dd one two:x", "Esc doesn't leave typing");
    assert!(screen(&mut ed)[12].contains("EDIT"));
    // Undo goes back a word at a time, and redo forward.
    ctrl(&mut ed, 'z');
    assert_eq!(text(&ed), "dd one ");
    ctrl(&mut ed, 'z');
    assert_eq!(text(&ed), "dd ");
    ctrl(&mut ed, 'y');
    assert_eq!(text(&ed), "dd one ");
    ed.type_keys("!");
    ctrl(&mut ed, 'z');
    ctrl(&mut ed, 'z');
    ctrl(&mut ed, 'z');
    assert_eq!(text(&ed), "");
    ctrl(&mut ed, 'z');
    assert_eq!(ed.message.as_ref().unwrap().text, "Nothing to undo");
}

#[test]
fn moving_and_selecting() {
    let mut ed = editor("one two\n  three\nfour");
    press(&mut ed, KeyCode::Right, Mods::CONTROL);
    assert_eq!(ed.cursor, 3);
    press(&mut ed, KeyCode::Right, Mods::CONTROL | Mods::SHIFT);
    assert_eq!(picked(&ed), " two");
    press(&mut ed, KeyCode::Left, Mods::NONE);
    assert_eq!((ed.cursor, ed.selection()), (3, None), "to the selection's start");
    press(&mut ed, KeyCode::End, Mods::SHIFT);
    press(&mut ed, KeyCode::Right, Mods::SHIFT);
    assert_eq!(picked(&ed), " two\n");
    press(&mut ed, KeyCode::Down, Mods::SHIFT);
    assert_eq!(picked(&ed), " two\n  three\n");
    // Typing replaces it, and one undo brings it back.
    ed.type_keys("X");
    assert_eq!(text(&ed), "oneXfour");
    ctrl(&mut ed, 'z');
    assert_eq!(text(&ed), "one two\n  three\nfour");
    press(&mut ed, KeyCode::Home, Mods::CONTROL);
    press(&mut ed, KeyCode::Down, Mods::NONE);
    press(&mut ed, KeyCode::Home, Mods::NONE);
    assert_eq!(ed.col(), 2, "the text first");
    press(&mut ed, KeyCode::Home, Mods::NONE);
    assert_eq!(ed.col(), 0);
    ctrl(&mut ed, 'a');
    assert_eq!(picked(&ed), text(&ed));
    press(&mut ed, KeyCode::Backspace, Mods::NONE);
    assert_eq!(text(&ed), "");
}

#[test]
fn clipboard() {
    let mut ed = editor("one two\nend\n");
    press(&mut ed, KeyCode::Right, Mods::CONTROL | Mods::SHIFT);
    ctrl(&mut ed, 'c');
    assert_eq!(picked(&ed), "one", "still selected");
    press(&mut ed, KeyCode::End, Mods::NONE);
    ctrl(&mut ed, 'v');
    assert_eq!(text(&ed), "one twoone\nend\n");
    // Nothing selected: the line, which goes back in above.
    ctrl(&mut ed, 'x');
    assert_eq!(text(&ed), "end\n");
    press(&mut ed, KeyCode::Left, Mods::NONE);
    ctrl(&mut ed, 'v');
    assert_eq!(text(&ed), "one twoone\nend\n");
    assert_eq!((ed.line(), ed.col()), (1, 2));
    // Pasting from the terminal replaces the selection too.
    ctrl(&mut ed, 'a');
    ed.handle_paste("x\r\ny");
    ctrl(&mut ed, 'z');
    assert_eq!(text(&ed), "one twoone\nend\n");
}

#[test]
fn lines() {
    let mut ed = editor("a\nb\nc");
    press(&mut ed, KeyCode::Down, Mods::SHIFT);
    press(&mut ed, KeyCode::Right, Mods::SHIFT);
    assert_eq!(picked(&ed), "a\nb");
    press(&mut ed, KeyCode::Tab, Mods::NONE);
    assert_eq!(text(&ed), "    a\n    b\nc");
    press(&mut ed, KeyCode::BackTab, Mods::SHIFT);
    assert_eq!((text(&ed).as_str(), picked(&ed).as_str()), ("a\nb\nc", "a\nb"));
    press(&mut ed, KeyCode::Down, Mods::ALT);
    assert_eq!((text(&ed).as_str(), picked(&ed).as_str()), ("c\na\nb", "a\nb"));
    press(&mut ed, KeyCode::Up, Mods::ALT);
    assert_eq!((text(&ed).as_str(), picked(&ed).as_str()), ("a\nb\nc", "a\nb"));
    ctrl(&mut ed, 'z');
    assert_eq!(text(&ed), "c\na\nb", "one undo step");
    // Deleting by the word.
    let mut ed = editor("one two");
    press(&mut ed, KeyCode::End, Mods::NONE);
    press(&mut ed, KeyCode::Backspace, Mods::ALT);
    assert_eq!(text(&ed), "one ");
    press(&mut ed, KeyCode::Home, Mods::NONE);
    press(&mut ed, KeyCode::Delete, Mods::CONTROL);
    assert_eq!(text(&ed), " ");
}

#[test]
fn comments() {
    let dir = std::env::temp_dir().join(format!("mmte-gui-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.rs");
    std::fs::write(&path, "one\ntwo\n").unwrap();
    let mut ed = editor("");
    ed.run_ex(&format!("e {}", path.display()));
    ed.settle_style();
    press(&mut ed, KeyCode::Right, Mods::NONE);
    // As terminals send Ctrl-/, and as it is spelled.
    ctrl(&mut ed, '7');
    assert_eq!((text(&ed).as_str(), ed.col()), ("// one\ntwo", 4));
    ctrl(&mut ed, '/');
    assert_eq!((text(&ed).as_str(), ed.col()), ("one\ntwo", 1));
    ed.type_keys("X");
    ctrl(&mut ed, 's');
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "oXne\ntwo\n");
    assert!(!ed.doc.is_modified());
    // Another file and back, still typing.
    ed.run_ex(&format!("e {}", dir.join("b.txt").display()));
    ed.type_keys("hi");
    assert_eq!((text(&ed).trim_end(), &ed.mode), ("hi", &Mode::Insert));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn finding() {
    let mut ed = editor("cat dog cat\ncat");
    ctrl(&mut ed, 'f');
    ed.type_keys("cat<CR>");
    assert_eq!((picked(&ed).as_str(), ed.cursor), ("cat", 11));
    press(&mut ed, KeyCode::F(3), Mods::NONE);
    assert_eq!(ed.selection(), Some((12, 15)));
    press(&mut ed, KeyCode::F(3), Mods::SHIFT);
    assert_eq!(ed.selection(), Some((8, 11)));
    ed.type_keys("cow");
    assert_eq!(text(&ed), "cat dog cow\ncat");
    // Commands from Ctrl-E, and Esc out of them.
    ctrl(&mut ed, 'e');
    ed.type_keys("%s/cat/ant/g<CR>");
    assert_eq!(text(&ed), "ant dog cow\nant");
    ctrl(&mut ed, 'e');
    ed.type_keys("<Esc>z");
    assert!(text(&ed).contains('z') && ed.mode == Mode::Insert);
    ctrl(&mut ed, 'e');
    ed.type_keys("norm dd<CR>");
    assert_eq!(ed.doc.len_lines(), 1, ":norm keys are Normal mode's");
}

#[test]
fn mouse_selects() {
    let mut ed = editor("one two\nthree\nfour\n");
    drag(&mut ed, (1, 0), (5, 0));
    assert_eq!((picked(&ed).as_str(), &ed.mode), ("ne t", &Mode::Insert));
    drag(&mut ed, (3, 1), (1, 0));
    assert_eq!((picked(&ed).as_str(), ed.cursor), ("ne two\nthr", 1));
    ed.type_keys("X");
    assert_eq!(text(&ed), "oXee\nfour\n");
    // A click past the end of a line goes to its end.
    drag(&mut ed, (30, 0), (30, 0));
    assert_eq!((ed.cursor, ed.selection()), (4, None));
    mouse(&mut ed, Kind::Down(MouseButton::Left), 2, 1, Mods::SHIFT);
    assert_eq!(picked(&ed), "\nfo");
    let mut ed = editor("one two\nthree\nfour\n");
    drag(&mut ed, (5, 0), (5, 0));
    drag(&mut ed, (5, 0), (5, 0));
    assert_eq!(picked(&ed), "two");
    drag(&mut ed, (5, 0), (5, 0));
    assert_eq!(picked(&ed), "one two\n");
}

#[test]
fn wheel_leaves_the_cursor() {
    let lines: String = (1..=50).map(|i| format!("line{i}\n")).collect();
    let mut ed = editor(&lines);
    ed.type_keys("ab");
    press(&mut ed, KeyCode::Home, Mods::SHIFT);
    for _ in 0..5 {
        mouse(&mut ed, Kind::ScrollDown, 3, 3, Mods::NONE);
    }
    assert_eq!((ed.view.top, ed.cursor, picked(&ed).as_str()), (15, 0, "ab"));
    assert!(screen(&mut ed)[0].starts_with("line16"));
    drag(&mut ed, (2, 1), (2, 1));
    assert_eq!((ed.view.top, ed.line(), ed.col()), (15, 16, 2));
    for _ in 0..5 {
        mouse(&mut ed, Kind::ScrollUp, 3, 3, Mods::NONE);
    }
    press(&mut ed, KeyCode::Left, Mods::NONE);
    assert!(ed.view.top > 0, "typing brings the cursor back into view");
}

fn problem(ed: &mut Editor, start: usize, end: usize, message: &str) {
    ed.doc.diagnostics.push(Diagnostic {
        start,
        end,
        severity: 1,
        message: message.into(),
        source: None,
        code: None,
    });
}

#[test]
fn hovering_shows_problems() {
    let mut ed = editor("one two three\nend");
    problem(&mut ed, 4, 7, "bad word");
    problem(&mut ed, 4, 13, "bad pair");
    let rest = |ed: &mut Editor, x, y| {
        let changed = ed.pointer_moved(Position::new(x, y));
        std::thread::sleep(Duration::from_millis(320));
        ed.on_timeout();
        let s = screen(ed).concat();
        (changed, s.contains("bad word"), s.contains("bad pair"))
    };
    assert_eq!(rest(&mut ed, 1, 0), (false, false, false));
    assert!(ed.deadline().is_none());
    assert!(!ed.pointer_moved(Position::new(5, 0)));
    ed.on_timeout();
    assert!(!screen(&mut ed).concat().contains("bad"), "not before it rests");
    assert_eq!(rest(&mut ed, 5, 0), (false, true, true));
    assert_eq!((ed.cursor, ed.focus), (0, Focus::Editor));
    // Into the popup it stays; Ctrl-C there copies it.
    assert!(!ed.pointer_moved(Position::new(6, 1)));
    assert!(screen(&mut ed).concat().contains("bad word"));
    ctrl(&mut ed, 'c');
    assert_eq!(ed.regs.get('+').unwrap().text, "bad word\nbad pair");
    assert_eq!(rest(&mut ed, 9, 0), (false, false, true));
    assert!(ed.pointer_moved(Position::new(1, 5)), "left both: it closes");
    rest(&mut ed, 9, 0);
    ed.type_keys("x");
    assert!(!screen(&mut ed).concat().contains("bad"), "a key closes it");
    // The keyboard style never looks at the pointer.
    ed.run_ex("set editorstyle=keyboard mouse");
    ed.settle_style();
    assert_eq!(rest(&mut ed, 9, 0), (false, false, false));
}

#[test]
fn right_click_menu() {
    let mut ed = editor("one two\nend");
    drag(&mut ed, (0, 0), (3, 0));
    mouse(&mut ed, Kind::Down(MouseButton::Right), 1, 0, Mods::NONE);
    let s = screen(&mut ed);
    assert!(
        s[1].contains("Undo") && s[3].contains("Cut") && s[3].contains("Ctrl-X"),
        "{s:?}"
    );
    assert_eq!(picked(&ed), "one", "a click in the selection keeps it");
    drag(&mut ed, (3, 3), (3, 3));
    assert_eq!(text(&ed), " two\nend");
    // Outside it the cursor moves there; a click beside the menu closes it.
    mouse(&mut ed, Kind::Down(MouseButton::Right), 2, 1, Mods::NONE);
    assert_eq!((ed.line(), ed.col()), (1, 2));
    drag(&mut ed, (50, 10), (50, 10));
    assert!(!screen(&mut ed).concat().contains("Ctrl-X"));
    assert_eq!((ed.line(), ed.col()), (1, 2));
    // From the keyboard.
    press(&mut ed, KeyCode::F(10), Mods::SHIFT);
    ed.type_keys("<Down><Down><Down><Down><CR>");
    assert_eq!(text(&ed), " two\nenoned");
}

#[test]
fn file_tree() {
    let mut ed = editor("text");
    ed.tree = Some(Explorer::open(&std::env::temp_dir()));
    ctrl(&mut ed, 'b');
    assert_eq!(ed.focus, Focus::Tree);
    let before = ed.tree.as_ref().unwrap().selected;
    press(&mut ed, KeyCode::Up, Mods::NONE);
    assert_eq!(ed.tree.as_ref().unwrap().selected, before - 1);
    ed.handle_paste("x");
    ctrl(&mut ed, 'b');
    assert!(!ed.tree_shown() && ed.focus == Focus::Editor);
    ed.type_keys("a");
    assert_eq!(text(&ed), "atext");
}

#[test]
fn switching_styles() {
    let mut ed = editor("one");
    ed.type_keys("x");
    ed.run_ex("set editorstyle=keyboard");
    ed.settle_style();
    assert_eq!(ed.mode, Mode::Normal);
    ed.type_keys("u");
    assert_eq!(text(&ed), "one");
    ed.type_keys("vl:<C-u>set editorstyle=mouse<CR>");
    ed.type_keys("y");
    assert_eq!((text(&ed).len(), &ed.mode), (4, &Mode::Insert));
    ed.run_ex("set editorstyle=other");
    assert!(ed.message.as_ref().unwrap().error);
}

#[test]
fn own_key_bindings() {
    let mut ed = editor("one\ntwo");
    let keys = "[normal]\n\"<C-d>\" = \":d\"\n[insert]\njk = { keys = \"<Esc>\" }\n[mouse]\n\"<M-k>\" = \":d\"\n";
    ed.apply_config(&config("mouse", keys));
    ed.settle_style();
    ed.type_keys("jk<C-d>");
    assert_eq!(text(&ed), "jkone\ntwo", "the keyboard style's don't apply");
    press(&mut ed, KeyCode::Char('k'), Mods::ALT);
    assert_eq!(text(&ed), "two");
}

fn cmd(ed: &mut Editor, c: char, shift: bool) {
    let mods = if shift { Mods::SUPER | Mods::SHIFT } else { Mods::SUPER };
    press(ed, KeyCode::Char(c), mods);
}

fn files(name: &str) -> (Editor, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("mmte-gui-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut ed = editor("");
    for f in ["b.txt", "a.txt"] {
        std::fs::write(dir.join(f), "one\n").unwrap();
        ed.run_ex(&format!("e {}", dir.join(f).display()));
        ed.settle_style();
    }
    (ed, dir)
}

#[test]
fn cmd_keys_in_both_styles() {
    let (mut ed, dir) = files("cmd");
    ed.type_keys("x");
    cmd(&mut ed, 'z', false);
    assert_eq!(text(&ed), "one");
    cmd(&mut ed, 'z', true);
    assert_eq!(text(&ed), "xone");
    ctrl(&mut ed, 'z');
    // The shifted key itself, as terminals that report it send it.
    press(&mut ed, KeyCode::Char('Z'), Mods::CONTROL);
    assert_eq!(text(&ed), "xone");
    cmd(&mut ed, 's', false);
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "xone\n");
    press(&mut ed, KeyCode::Right, Mods::SUPER);
    assert_eq!(ed.col(), 4);
    cmd(&mut ed, 't', false);
    assert_eq!(text(&ed), "xone", "other keys with Cmd type nothing");

    ed.run_ex("set editorstyle=keyboard");
    ed.settle_style();
    ed.type_keys("0iy");
    cmd(&mut ed, 's', false);
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "yxone\n");
    cmd(&mut ed, 'z', false);
    assert_eq!((text(&ed).as_str(), &ed.mode), ("xone", &Mode::Normal));
    cmd(&mut ed, 'z', true);
    assert_eq!(text(&ed), "yxone");
    ed.type_keys("0vl");
    cmd(&mut ed, 'x', false);
    assert_eq!(
        (text(&ed).as_str(), ed.regs.get('+').unwrap().text.as_str()),
        ("one", "yx")
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn unsaved_changes_are_asked_about() {
    let (mut ed, dir) = files("unsaved");
    let on_disk = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();
    ed.type_keys("x");
    ctrl(&mut ed, 'q');
    let s = screen(&mut ed);
    assert!(s.concat().contains("Save changes to") && !ed.quit, "{s:?}");
    // Cancel, by key and by mouse: nothing happens, and typing goes on.
    ed.type_keys("<Esc>");
    ctrl(&mut ed, 'w');
    let s = screen(&mut ed);
    let row = |s: &[String], t: &str| s.iter().position(|r| r.contains(t)).unwrap() as u16;
    let y = row(&s, "Cancel");
    drag(&mut ed, (10, y), (10, y));
    ed.type_keys("y");
    assert_eq!((text(&ed).as_str(), on_disk("a.txt").as_str()), ("xyone", "one\n"));
    // Save closes the file; the next one's changes are dropped.
    ctrl(&mut ed, 'w');
    ed.type_keys("<CR>");
    assert_eq!((on_disk("a.txt").as_str(), text(&ed).as_str()), ("xyone\n", "one"));
    ed.type_keys("z");
    ctrl(&mut ed, 'q');
    let y = row(&screen(&mut ed), "Don't save");
    drag(&mut ed, (10, y), (10, y));
    assert!(ed.quit);
    assert_eq!(on_disk("b.txt"), "one\n");
    // Without a name, saving asks for one.
    let mut ed = editor("");
    ed.type_keys("x");
    ctrl(&mut ed, 'q');
    ed.type_keys("<CR>");
    assert!(matches!(&ed.mode, Mode::CmdLine { text, .. } if text == "w ") && !ed.quit);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn double_click_past_the_end() {
    // The file's last line has no newline, so nothing at all is there.
    for (content, y) in [
        ("one two", 0),
        ("one two\nx", 0),
        ("x\none two", 1),
        ("", 0),
        ("x\n", 1),
    ] {
        let mut ed = editor(content);
        drag(&mut ed, (30, y), (30, y));
        drag(&mut ed, (30, y), (30, y));
        let word = if content.contains("two") { "two" } else { "" };
        assert_eq!(picked(&ed), word, "{content:?}");
    }
}

/// Has something to say about every word but `quiet`, at once or when told to.
struct Says;

static SAYS: PluginSpec = PluginSpec {
    name: "says",
    actions: &["says.late"],
    new: |_| Ok(Box::new(Says)),
    ..PluginSpec::NONE
};

impl Plugin for Says {
    fn action(&mut self, _: &str, h: &mut dyn Host) {
        h.hover("late");
    }
    fn wants_hover(&self) -> bool {
        true
    }
    fn hover(&mut self, line: usize, col: usize, h: &mut dyn Host) {
        if !h.line(line).starts_with("quiet") {
            h.hover(&format!("said {line}:{col}\nmore"));
        }
    }
}

#[test]
fn hovering_over_words_for_a_plugin() {
    let mut ed = editor("one two three\nquiet");
    let mut cfg = config("mouse", "");
    ed.plugins = mmte::plugins::Plugins::new(&[&SAYS]);
    cfg.plugins = vec!["says".into()];
    ed.apply_config(&cfg);
    ed.plugin_action("says.late");
    problem(&mut ed, 8, 13, "bad word");
    let rest = |ed: &mut Editor, x, y| {
        ed.pointer_moved(Position::new(x, y));
        std::thread::sleep(Duration::from_millis(320));
        ed.on_timeout();
        let s = screen(ed).concat();
        (s.contains("said 0:5"), s.contains("bad word"), s.contains("late"))
    };
    assert_eq!(rest(&mut ed, 5, 0), (true, false, false));
    // It stays on the same word, and Ctrl-C copies it.
    assert!(!ed.pointer_moved(Position::new(6, 0)));
    assert!(screen(&mut ed).concat().contains("said 0:5"));
    ctrl(&mut ed, 'c');
    assert_eq!(ed.regs.get('+').unwrap().text, "said 0:5\nmore");
    rest(&mut ed, 5, 0);
    assert!(ed.pointer_moved(Position::new(3, 0)), "between words it closes");
    assert!(ed.deadline().is_none());
    // A problem comes first, and beside the text there is nothing.
    assert_eq!(rest(&mut ed, 9, 0), (false, true, false));
    assert_eq!(rest(&mut ed, 40, 0), (false, false, false));
    // An answer that comes later shows, unless the pointer has moved.
    assert_eq!(rest(&mut ed, 1, 1), (false, false, false));
    ed.plugin_action("says.late");
    assert!(screen(&mut ed).concat().contains("late"));
    rest(&mut ed, 40, 0);
    rest(&mut ed, 1, 1);
    ed.pointer_moved(Position::new(40, 0));
    ed.plugin_action("says.late");
    assert!(!screen(&mut ed).concat().contains("late"));
}

/// The mouse style's cursor can be after the last character, the keyboard style's can't.
#[test]
fn leaving_the_mouse_style_at_the_end_of_the_file() {
    for keys in ["ciw", "ysiw)", "x", "yiw"] {
        let mut ed = Editor::new(Document::empty());
        ed.doc.text = ropey::Rope::from_str("abc");
        ed.regs.use_clipboard = false;
        ed.run_ex("set editorstyle=mouse");
        ed.type_keys("<End><C-e>set editorstyle=keyboard<CR>");
        assert_eq!(ed.cursor, 2);
        ed.type_keys(keys);
    }
}
