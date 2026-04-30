//! Pasting from the terminal, Ctrl-C, and the clipboard actions.

use mmte::document::Document;
use mmte::editor::{Editor, Mode};
use mmte::keymap::Action;
use ropey::Rope;

fn editor(text: &str) -> Editor {
    let mut doc = Document::empty();
    doc.text = Rope::from_str(text);
    let mut ed = Editor::new(doc);
    ed.regs.use_clipboard = false;
    ed
}

fn text(ed: &Editor) -> String {
    ed.doc.text.to_string()
}

fn act(ed: &mut Editor, name: &'static str) {
    ed.run_action(Action::Named(name));
}

#[test]
fn paste_in_normal_mode() {
    let mut ed = editor("abc\ndef");
    ed.type_keys("l");
    ed.handle_paste("X\r\nY");
    assert_eq!((text(&ed).as_str(), &ed.mode), ("aX\nYbc\ndef", &Mode::Normal));
    assert_eq!((ed.line(), ed.col()), (1, 1), "after what was pasted");
    ed.type_keys("u");
    assert_eq!(text(&ed), "abc\ndef", "one undo step");
    // An unfinished command is dropped rather than eating the text.
    ed.type_keys("2d");
    ed.handle_paste("w");
    assert_eq!(text(&ed), "awbc\ndef");
    ed.type_keys("x");
    assert_eq!(text(&ed), "awc\ndef");
    let mut ed = editor("");
    ed.handle_paste("one\n");
    assert_eq!(text(&ed), "one\n");
}

#[test]
fn paste_over_a_selection() {
    for (keys, pasted, want) in [
        ("wv", "X", "one X\ntwo b\nend"),
        ("v$", "X", "Xtwo b\nend"),
        ("Vj", "X\nY\n", "X\nY\nend"),
        ("V", "X", "X\ntwo b\nend"),
        ("l<C-v>jl", "X", "oX a\nt b\nend"),
    ] {
        let mut ed = editor("one a\ntwo b\nend");
        ed.type_keys("yl");
        ed.type_keys(keys);
        ed.handle_paste(pasted);
        assert_eq!((text(&ed).as_str(), &ed.mode), (want, &Mode::Normal), "{keys}");
        assert_eq!(ed.regs.get('"').unwrap().text, "o", "registers stay as they were");
        ed.type_keys("u");
        assert_eq!(text(&ed), "one a\ntwo b\nend", "{keys}: one undo step");
    }
}

#[test]
fn ctrl_c_copies() {
    let mut ed = editor("one two\nend");
    ed.type_keys("wve<C-c>");
    assert_eq!(ed.mode, Mode::Normal);
    assert_eq!(ed.regs.get('+').unwrap().text, "two");
    assert_eq!((text(&ed).as_str(), ed.col()), ("one two\nend", 6), "the cursor stays");
    // With nothing selected it leaves the clipboard alone.
    ed.type_keys("i<C-c><C-c>");
    assert_eq!(ed.regs.get('+').unwrap().text, "two");
}

#[test]
fn clipboard_actions() {
    let mut ed = editor("one two\nend");
    act(&mut ed, "clipboard.paste");
    assert!(ed.message.as_ref().unwrap().error, "nothing there yet");
    act(&mut ed, "clipboard.copy");
    assert!(ed.message.as_ref().unwrap().error, "nothing selected");
    ed.type_keys("vw");
    ed.type_keys("h");
    act(&mut ed, "clipboard.copy");
    assert_eq!(
        (&ed.mode, ed.regs.get('+').unwrap().text.as_str()),
        (&Mode::Normal, "one ")
    );
    ed.type_keys("V");
    act(&mut ed, "clipboard.cut");
    assert_eq!(text(&ed), "end");
    ed.type_keys("0");
    act(&mut ed, "clipboard.paste");
    assert_eq!(text(&ed), "one two\nend", "a cut line goes back as a line");
    ed.type_keys("i");
    act(&mut ed, "clipboard.paste");
    assert_eq!((text(&ed).as_str(), &ed.mode), ("one two\none two\nend", &Mode::Insert));
}

#[test]
fn paste_with_a_list_open() {
    let mut ed = editor("abc");
    act(&mut ed, "find.grep");
    ed.handle_paste("quer\ny");
    assert_eq!(ed.ide.menu.as_ref().unwrap().query, "quer");
    ed.type_keys("<Esc>");
    ed.explore("/");
    ed.handle_paste("x");
    assert_eq!(text(&ed), "abc", "not into the file behind the listing");
}
