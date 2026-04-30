//! More than one cursor: every key happens at each of them.

use std::path::Path;

use mmte::config::Config;
use mmte::document::Document;
use mmte::editor::{Editor, Mode};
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

fn editor(style: &str, text: &str) -> Editor {
    let mut doc = Document::empty();
    doc.text = Rope::from_str(text);
    let mut ed = Editor::new(doc);
    ed.regs.use_clipboard = false;
    ed.apply_config(&config(style, ""));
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

fn text(ed: &Editor) -> String {
    ed.doc.text.to_string()
}

/// The main cursor first.
fn places(ed: &Editor) -> Vec<usize> {
    let mut at = vec![ed.cursor];
    at.extend(ed.doc.carets.iter().map(|p| p.at[0]));
    at.sort();
    at
}

const CMD: Mods = Mods::SUPER;

fn act(ed: &mut Editor, name: &'static str) {
    ed.run_action(mmte::keymap::Action::Named(name));
    screen(ed);
}

fn cmd(ed: &mut Editor, c: char) {
    let mods = if c.is_uppercase() { CMD | Mods::SHIFT } else { CMD };
    press(ed, KeyCode::Char(c), mods);
}

/// Cursors on this line and the `n` below.
fn down(ed: &mut Editor, n: usize) {
    for _ in 0..n {
        press(ed, KeyCode::Down, CMD | Mods::ALT);
    }
}

/// Text, cursors below the first, keys, and what comes out.
#[test]
fn each_key_happens_at_every_cursor() {
    let cases: &[(&str, usize, &str, &str)] = &[
        ("a\nb\nc", 2, "ix<Esc>", "xa\nxb\nxc"),
        ("a\nb\nc", 2, "Axyz<BS><BS><Esc>", "ax\nbx\ncx"),
        ("a\nb", 1, "ofoo<Esc>", "a\nfoo\nb\nfoo"),
        ("a\nb", 1, "Ofoo<Esc>", "foo\na\nfoo\nb"),
        ("ab\ncd", 1, "li<CR><Esc>", "a\nb\nc\nd"),
        ("one two\nthree four", 1, "dw", "two\nfour"),
        ("one two\nthree four", 1, "cwx<Esc>", "x two\nx four"),
        ("one two\nthree four", 1, "wD", "one \nthree "),
        ("a\nb\nc\nd", 1, "dd", "c\nd"),
        ("a\nb\nc\nd", 1, "yyp", "a\na\nb\nb\nc\nd"),
        ("ab\ncd", 1, "ylp", "aab\nccd"),
        ("ab x\ncd y", 1, "yw$p", "ab xab \ncd ycd "),
        ("abc\ndef", 1, "vld", "c\nf"),
        ("abc\ndef", 1, "vlcX<Esc>", "Xc\nXf"),
        ("f(a)\ng(b)", 1, "f(ci(z<Esc>", "f(z)\ng(z)"),
        ("aa\nbb", 1, "xu", "aa\nbb"),
        ("aa\nbb", 1, "x.", "\n"),
        ("aa\nbb", 1, "cwx<Esc>u", "aa\nbb"),
        ("aa\nbb", 1, "Rxy<BS><Esc>", "xa\nxb"),
        ("1\n5\n9", 2, "<C-a>", "2\n6\n10"),
        ("a\nb\nc\nd", 2, "3iz<Esc>", "zzza\nzzzb\nzzzc\nd"),
        ("a b\na b", 1, "/b<CR>x", "a \na "),
        ("ab\ncd", 1, "qqxqu", "ab\ncd"),
        ("abc\ndef", 1, "qqxq@q", "c\nf"),
    ];
    for (before, n, keys, after) in cases {
        let mut ed = editor("keyboard", before);
        down(&mut ed, *n);
        assert_eq!(ed.cursor_count(), n + 1, "{before:?} {keys}");
        ed.type_keys(keys);
        screen(&mut ed);
        assert_eq!(text(&ed), *after, "{before:?} {keys}");
    }
}

#[test]
fn twelve_insert_and_delete_alike() {
    let mut ed = editor("keyboard", &["let a = 1;"; 12].join("\n"));
    down(&mut ed, 11);
    assert_eq!(ed.cursor_count(), 12);
    ed.type_keys("wcwname<Esc>");
    assert_eq!(text(&ed), ["let name = 1;"; 12].join("\n"));
    ed.type_keys("A // x<BS>y<C-w>");
    assert_eq!(text(&ed), ["let name = 1; // "; 12].join("\n"));
    ed.type_keys("<Esc>");
    assert_eq!(ed.cursor_count(), 12);
    ed.type_keys("u");
    assert_eq!(text(&ed), ["let name = 1;"; 12].join("\n"));
    ed.type_keys("u");
    assert_eq!(text(&ed), ["let a = 1;"; 12].join("\n"));
    assert_eq!(ed.cursor_count(), 12);
    ed.type_keys("<C-r>");
    assert_eq!(text(&ed), ["let name = 1;"; 12].join("\n"));
    ed.type_keys("<Esc>");
    assert_eq!(ed.cursor_count(), 1);
}

/// Several on one line move along with what the others type.
#[test]
fn several_on_a_line() {
    let mut ed = editor("keyboard", "a, a, a");
    act(&mut ed, "cursor.all_matches");
    assert_eq!(ed.cursor_count(), 3);
    ed.type_keys("cbig<Esc>");
    assert_eq!(text(&ed), "big, big, big");
    ed.type_keys("a!<BS>?<Esc>");
    assert_eq!(text(&ed), "big?, big?, big?");
    ed.type_keys("u");
    assert_eq!(text(&ed), "big, big, big");
}

#[test]
fn matches_one_at_a_time() {
    let mut ed = editor("keyboard", "cat dog\ncats cat\ncat");
    act(&mut ed, "cursor.next_match");
    assert_eq!((ed.cursor_count(), ed.anchor, ed.cursor), (1, 0, 2));
    // A selected word has only whole words as its matches.
    act(&mut ed, "cursor.next_match");
    assert_eq!(places(&ed), [2, 15]);
    act(&mut ed, "cursor.next_match");
    assert_eq!(places(&ed), [2, 15, 19]);
    act(&mut ed, "cursor.next_match");
    assert_eq!(ed.cursor_count(), 3);
    ed.type_keys("cfox<Esc>");
    assert_eq!(text(&ed), "fox dog\ncats fox\nfox");

    // A selection has them all.
    let mut ed = editor("keyboard", "cat cats");
    ed.type_keys("vll");
    act(&mut ed, "cursor.next_match");
    assert_eq!(places(&ed), [2, 6]);
}

#[test]
fn one_on_each_selected_line() {
    let mut ed = editor("keyboard", "aa\nbb\ncc\ndd");
    ed.type_keys("Vjj");
    act(&mut ed, "cursor.lines");
    assert_eq!((places(&ed), ed.mode.clone()), (vec![0, 3, 6], Mode::Normal));
    ed.type_keys("I- <Esc>");
    assert_eq!(text(&ed), "- aa\n- bb\n- cc\ndd");
}

#[test]
fn cursors_that_meet_become_one() {
    let mut ed = editor("keyboard", "ab\ncd\nef");
    down(&mut ed, 2);
    ed.type_keys("gg");
    assert_eq!(ed.cursor_count(), 1);
    ed.type_keys("x");
    assert_eq!(text(&ed), "b\ncd\nef");
}

/// Each pastes what it copied; what comes from elsewhere goes in at all.
#[test]
fn copy_and_paste() {
    let mut ed = editor("keyboard", "one 1\ntwo 2");
    down(&mut ed, 1);
    ed.type_keys("\"+yiwA <Esc>\"+p");
    assert_eq!(text(&ed), "one 1 one\ntwo 2 two");
    ed.handle_paste("!");
    assert_eq!(text(&ed), "one 1 on!e\ntwo 2 tw!o");
}

#[test]
fn mouse_style() {
    let mut ed = editor("mouse", "red\nred\nblue");
    cmd(&mut ed, 'd');
    cmd(&mut ed, 'd');
    assert_eq!(ed.cursor_count(), 2);
    ed.type_keys("tan");
    assert_eq!(text(&ed), "tan\ntan\nblue");
    press(&mut ed, KeyCode::Left, Mods::SHIFT);
    ctrl(&mut ed, 'c');
    press(&mut ed, KeyCode::Home, Mods::NONE);
    ctrl(&mut ed, 'v');
    assert_eq!(text(&ed), "ntan\nntan\nblue");
    press(&mut ed, KeyCode::Backspace, Mods::NONE);
    assert_eq!(text(&ed), "tan\ntan\nblue");
    for _ in 0..8 {
        ctrl(&mut ed, 'z');
    }
    assert_eq!(text(&ed), "red\nred\nblue");
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert_eq!(ed.cursor_count(), 1);
    // Lines selected: one at the end of each.
    ctrl(&mut ed, 'a');
    cmd(&mut ed, 'l');
    ed.type_keys(";");
    assert_eq!(text(&ed), "red;\nred;\nblue;");
}

#[test]
fn clicking() {
    for style in ["keyboard", "mouse"] {
        let mut ed = editor(style, "abc\ndef\nghi");
        ed.opts.set("mouse").unwrap();
        let left = Kind::Down(MouseButton::Left);
        let both = Mods::CONTROL | Mods::ALT;
        // The control panel may be beside the text.
        let row = screen(&mut ed)[1].clone();
        let x = row.find("def").unwrap() as u16;
        mouse(&mut ed, left, x + 1, 1, both);
        mouse(&mut ed, left, x + 2, 2, both);
        assert_eq!(places(&ed), [0, 5, 10], "{style}");
        // The one that was clicked goes.
        mouse(&mut ed, left, x + 1, 1, both);
        assert_eq!(places(&ed), [0, 10], "{style}");
        mouse(&mut ed, left, x, 1, Mods::NONE);
        assert_eq!(places(&ed), [4], "{style}");
    }
}

#[test]
fn drawn_and_counted() {
    let mut ed = editor("keyboard", "abc\ndef");
    down(&mut ed, 1);
    let rows = screen(&mut ed);
    assert!(rows.iter().any(|r| r.contains("NORMAL  2 cursors")), "{rows:#?}");
}

/// The word chosen from the completion menu goes in at every cursor.
#[test]
fn completion_goes_in_everywhere() {
    let mut ed = editor("keyboard", "elephant\n1\n2");
    ed.opts.set("autocomplete").unwrap();
    ed.type_keys("j");
    down(&mut ed, 1);
    ed.type_keys("A ele");
    assert!(ed.ide.completion.as_ref().is_some_and(|m| !m.shown.is_empty()));
    ed.type_keys("<CR>!<Esc>");
    assert_eq!(text(&ed), "elephant\n1 elephant!\n2 elephant!");
    ed.type_keys("u");
    assert_eq!(text(&ed), "elephant\n1\n2");
}

/// A word being typed isn't offered to itself, at any cursor; elsewhere in the file it is.
#[test]
fn the_word_at_a_cursor_is_not_offered() {
    let mut ed = editor("keyboard", "one");
    ed.opts.set("autocomplete").unwrap();
    ed.type_keys("Ix<CR>y<Esc>");
    assert_eq!(text(&ed), "x\nyone");

    let mut ed = editor("keyboard", "one\none");
    ed.opts.set("autocomplete").unwrap();
    down(&mut ed, 1);
    ed.type_keys("Ix<CR>y<Esc>");
    assert_eq!(text(&ed), "x\nyone\nx\nyone");

    let mut ed = editor("keyboard", "one\nxone");
    ed.opts.set("autocomplete").unwrap();
    ed.type_keys("Ix");
    let m = ed.ide.completion.as_ref().expect("a menu");
    let labels: Vec<&str> = m.shown.iter().map(|i| m.items[*i].label.as_str()).collect();
    assert_eq!(labels, ["xone"]);
}

/// The most there can be, in a long file.
#[test]
fn many_are_fast_enough() {
    let mut ed = editor("keyboard", &["let a = 1;"; 1500].join("\n"));
    act(&mut ed, "cursor.all_matches");
    assert_eq!(ed.cursor_count(), 1001);
    let start = std::time::Instant::now();
    ed.type_keys("cabcd<BS><Esc>");
    let took = start.elapsed();
    println!("took {took:?}");
    assert!(text(&ed).starts_with("abc a = 1;\nabc a = 1;"));
    assert!(took.as_secs() < 5, "{took:?}");
}

/// One is picked, moved or taken away, and then all go on together.
#[test]
fn managing_one() {
    let mut ed = editor("keyboard", "abcd\nefgh\nijkl");
    down(&mut ed, 2);
    assert_eq!((places(&ed), ed.cursor), (vec![0, 5, 10], 10));
    // Round to the first, and on to the second.
    act(&mut ed, "cursor.next");
    assert_eq!((ed.cursor, ed.cursor_number()), (0, 1));
    assert!(screen(&mut ed).iter().any(|r| r.contains("CARET 1 of 3")));
    ed.type_keys(".");
    assert_eq!(ed.cursor, 5);
    ed.type_keys("2l");
    assert_eq!(places(&ed), [0, 7, 10]);
    ed.type_keys(",");
    assert_eq!(ed.cursor, 0);
    // Esc keeps them all; another would leave one.
    ed.type_keys("<Esc>i-<Esc>");
    assert_eq!(text(&ed), "-abcd\nef-gh\n-ijkl");
    assert_eq!(ed.cursor_count(), 3);

    // x takes one away; a command that isn't a movement is for all the others.
    act(&mut ed, "cursor.next");
    ed.type_keys("x");
    assert_eq!(ed.cursor_count(), 2);
    assert_eq!(text(&ed), "-abcd\nef-gh\n-ijkl");
    ed.type_keys("D");
    assert_eq!(text(&ed), "\nef-gh\n");
    act(&mut ed, "cursor.remove");
    assert_eq!(ed.cursor_count(), 1);
}

#[test]
fn a_click_moves_the_picked_one() {
    let mut ed = editor("mouse", "abcd\nefgh");
    down(&mut ed, 1);
    cmd(&mut ed, ',');
    assert_eq!(ed.cursor, 0);
    let x = screen(&mut ed)[0].find("abcd").unwrap() as u16;
    let left = MouseButton::Left;
    mouse(&mut ed, Kind::Down(left), x + 2, 0, Mods::NONE);
    mouse(&mut ed, Kind::Up(left), x + 2, 0, Mods::NONE);
    assert_eq!(places(&ed), [2, 5]);
    press(&mut ed, KeyCode::Right, Mods::NONE);
    assert_eq!(places(&ed), [3, 5]);
    ed.type_keys("!");
    assert_eq!(text(&ed), "abc!d\n!efgh");
}

/// The starter config's keys, typed.
#[test]
fn leader_keys() {
    let start: toml::Table = mmte::config::DEFAULT_CONFIG.parse().unwrap();
    let mut ed = editor("keyboard", "cat 1\ncat 2\ncat 3");
    let mut errors = Vec::new();
    ed.keymap = mmte::keymap::Keymap::parse(start["keys"].as_table().unwrap(), &mut errors);
    assert!(errors.is_empty(), "{errors:?}");
    ed.type_keys("j cb ca");
    assert_eq!(places(&ed), [0, 6, 12]);
    ed.type_keys("<Esc>gg cd cd cd");
    assert_eq!(places(&ed), [2, 8, 14]);
    ed.type_keys(" c.x<Esc>cdog<Esc>");
    assert_eq!(text(&ed), "cat 1\ndog 2\ndog 3");
    ed.type_keys("<Esc>ggVG clA;<Esc>");
    assert_eq!(text(&ed), "cat 1;\ndog 2;\ndog 3;");
}

#[test]
fn undoing_cursor_changes() {
    let mut ed = editor("keyboard", "abcd\nefgh\nijkl");
    down(&mut ed, 2);
    // Dropping them all, by Esc or as they met.
    for keys in ["<Esc>", "gg"] {
        ed.type_keys(keys);
        assert_eq!(ed.cursor_count(), 1);
        act(&mut ed, "cursor.undo");
        assert_eq!((places(&ed), ed.cursor), (vec![0, 5, 10], 10));
    }
    // While one is picked, u is for the cursors and not the text.
    act(&mut ed, "cursor.next");
    ed.type_keys("lx");
    assert_eq!(places(&ed), [5, 10]);
    ed.type_keys("u");
    assert_eq!(places(&ed), [1, 5, 10]);
    ed.type_keys("u");
    assert_eq!(places(&ed), [0, 5, 10]);
    assert!(ed.choosing());
    // Then the ones that were added, last first.
    ed.type_keys("u");
    assert_eq!(places(&ed), [0, 5]);
    ed.type_keys("u");
    assert_eq!(places(&ed), [0]);
    assert!(!ed.choosing());
    act(&mut ed, "cursor.undo");
    assert_eq!(places(&ed), [0]);

    // An edit starts afresh.
    down(&mut ed, 1);
    ed.type_keys("x");
    act(&mut ed, "cursor.undo");
    assert_eq!((ed.cursor_count(), text(&ed)), (2, "bcd\nfgh\nijkl".to_string()));
}

/// The bar's row on the screen and what it says.
fn bar(ed: &mut Editor) -> Option<(u16, String)> {
    let rows = screen(ed);
    let y = rows.iter().position(|r| r.contains("< prev"))?;
    Some((y as u16, rows[y].clone()))
}

fn click_bar(ed: &mut Editor, what: &str) {
    let (y, row) = bar(ed).unwrap();
    let x = row.split(what).next().unwrap().chars().count();
    assert!(row.contains(what), "{what} in {row:?}");
    mouse(ed, Kind::Down(MouseButton::Left), x as u16, y, Mods::NONE);
    mouse(ed, Kind::Up(MouseButton::Left), x as u16, y, Mods::NONE);
}

#[test]
fn the_bar() {
    for style in ["keyboard", "mouse"] {
        let mut ed = editor(style, "abcd\nefgh\nijkl");
        ed.opts.set("mouse").unwrap();
        assert_eq!(bar(&mut ed), None, "one cursor");
        down(&mut ed, 2);
        let (_, row) = bar(&mut ed).unwrap();
        assert!(row.contains("3 cursors") && row.contains("clear") && !row.contains("remove"));
        let at = row.find("next >");
        click_bar(&mut ed, "next >");
        assert_eq!((ed.choosing(), ed.cursor), (true, 0), "{style}");
        let (_, row) = bar(&mut ed).unwrap();
        assert!(row.contains("Caret 1 of 3") && row.contains("done"), "{row}");
        // The status line has only the mode then.
        let rows = screen(&mut ed);
        assert!(rows.iter().any(|r| r.starts_with(" CARET  ")), "{rows:#?}");
        assert_eq!(rows.iter().filter(|r| r.contains("1 of 3")).count(), 1);
        assert_eq!(row.find("next >"), at, "it stays under the pointer");
        click_bar(&mut ed, "next >");
        assert_eq!(ed.cursor, 5);
        click_bar(&mut ed, "< prev");
        assert_eq!(ed.cursor, 0);
        click_bar(&mut ed, "remove");
        assert_eq!(places(&ed), [5, 10]);
        click_bar(&mut ed, "undo");
        assert_eq!(places(&ed), [0, 5, 10]);
        click_bar(&mut ed, "done");
        assert_eq!((ed.choosing(), ed.cursor_count()), (false, 3));
        click_bar(&mut ed, "clear");
        assert_eq!((ed.cursor_count(), bar(&mut ed)), (1, None));
        assert_eq!(text(&ed), "abcd\nefgh\nijkl");
    }
}

/// Without the mouse there is nothing to click, and the row is the text's.
#[test]
fn no_bar_without_the_mouse() {
    let mut ed = editor("keyboard", "a\nb");
    ed.opts.set("nomouse").unwrap();
    down(&mut ed, 1);
    assert_eq!(bar(&mut ed), None);
}

/// Clicked while typing, it ends that first.
#[test]
fn the_bar_while_typing() {
    let mut ed = editor("keyboard", "ab\ncd");
    ed.opts.set("mouse").unwrap();
    down(&mut ed, 1);
    ed.type_keys("i-");
    click_bar(&mut ed, "next >");
    assert_eq!((ed.choosing(), ed.mode.clone()), (true, Mode::Normal));
    ed.type_keys("l<Esc>x");
    assert_eq!(text(&ed), "-b\ncd");
}

/// The mouse style's undo is for the cursors when they changed last, else the text.
#[test]
fn undo_brings_dropped_cursors_back() {
    let mut ed = editor("mouse", "abcd\nefgh\nijkl");
    let x = screen(&mut ed)[0].find("abcd").unwrap() as u16;
    down(&mut ed, 2);
    ed.type_keys("-");
    assert_eq!(places(&ed), [1, 7, 13]);
    // A click, Esc and the bar.
    for how in 0..3 {
        match how {
            0 => {
                mouse(&mut ed, Kind::Down(MouseButton::Left), x + 3, 1, Mods::NONE);
                mouse(&mut ed, Kind::Up(MouseButton::Left), x + 3, 1, Mods::NONE);
            }
            1 => press(&mut ed, KeyCode::Esc, Mods::NONE),
            _ => click_bar(&mut ed, "clear"),
        }
        assert_eq!(ed.cursor_count(), 1, "{how}");
        cmd(&mut ed, 'z');
        assert_eq!(places(&ed), [1, 7, 13], "{how}");
        assert_eq!(text(&ed), "-abcd\n-efgh\n-ijkl");
    }
    // Then what was typed, at all of them.
    cmd(&mut ed, 'z');
    assert_eq!((text(&ed), ed.cursor_count()), ("abcd\nefgh\nijkl".to_string(), 3));

    // An edit after dropping them is undone as always.
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    ed.type_keys("!");
    ctrl(&mut ed, 'z');
    assert_eq!((text(&ed), ed.cursor_count()), ("abcd\nefgh\nijkl".to_string(), 1));

    // So is one before a word was selected.
    ed.type_keys("!");
    cmd(&mut ed, 'd');
    cmd(&mut ed, 'z');
    assert_eq!(text(&ed), "abcd\nefgh\nijkl");
}
