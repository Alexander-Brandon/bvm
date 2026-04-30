//! 'autopairs': the closing bracket or quote comes by itself. The `ys`, `cs` and `ds`
//! commands are in tests/golden.rs.

use mmte::document::Document;
use mmte::editor::Editor;
use ropey::Rope;

/// An editor on `text`, where `|` is the cursor, in Insert mode there.
fn typing(text: &str) -> Editor {
    let at = text.find('|').expect("a cursor");
    let mut doc = Document::empty();
    doc.text = Rope::from_str(&text.replace('|', ""));
    let mut ed = Editor::new(doc);
    ed.regs.use_clipboard = false;
    ed.opts.autocomplete = false;
    ed.type_keys("i");
    ed.cursor = text[..at].chars().count();
    ed
}

/// The text with `|` at the cursor.
fn shown(ed: &Editor) -> String {
    let mut text = ed.doc.text.to_string();
    let at = text.char_indices().nth(ed.cursor).map_or(text.len(), |(i, _)| i);
    text.insert(at, '|');
    text
}

fn check(cases: &[(&str, &str, &str)]) {
    for (text, keys, want) in cases {
        let mut ed = typing(text);
        ed.type_keys(keys);
        assert_eq!(shown(&ed), *want, "{keys} in {text}");
    }
}

#[test]
fn closed_as_typed() {
    check(&[
        ("f|", "(", "f(|)"),
        ("f|", "(a)", "f(a)|"),
        ("|", "[{", "[{|}]"),
        ("x = |;", "\"a\"", "x = \"a\"|;"),
        ("|", "'", "'|'"),
        ("|", "`x`", "`x`|"),
        ("(|)", "<BS>", "|"),
        ("\"|\"", "<BS>", "|"),
        ("(a|)", "<BS>", "(|)"),
        ("(|]", "<BS>", "|]"),
        ("a)|", "<BS>", "a|"),
        ("|", "(<CR>", "(\n|)"),
    ]);
}

#[test]
fn typed_as_it_is() {
    check(&[
        // Before a word, and an apostrophe.
        ("|abc", "(", "(|abc"),
        ("|_a", "[", "[|_a"),
        ("|", "don't", "don't|"),
        // After a backslash, for both halves.
        ("\\|", "(", "\\(|"),
        ("\"a\\|\"", "\"", "\"a\\\"|\""),
        // The end of a text that is open.
        ("\"abc |", "\"", "\"abc \"|"),
        // Three of them.
        ("|", "```", "```|"),
        ("|", ")", ")|"),
        // As typed after Ctrl-v.
        ("|", "<C-v>(", "(|"),
    ]);
    let mut ed = typing("|");
    ed.handle_paste("f(");
    assert_eq!(shown(&ed), "f(|");
    let mut ed = typing("|ab");
    ed.type_keys("<Esc>R(");
    assert_eq!(shown(&ed), "(|b");
    let mut ed = typing("|");
    ed.run_ex("set noautopairs");
    ed.type_keys("(");
    assert_eq!(shown(&ed), "(|");
}

#[test]
fn lifetimes() {
    let mut ed = typing("|");
    ed.language = Some("rust".into());
    ed.type_keys("&'a (&'b");
    assert_eq!(shown(&ed), "&'a (&'b|)");
}

#[test]
fn undone_and_repeated_as_one() {
    let mut ed = typing("|\n");
    ed.type_keys("f(a)<Esc>");
    ed.type_keys("j.");
    assert_eq!(ed.doc.text, "f(a)\nf(a)");
    ed.type_keys("u");
    assert_eq!(ed.doc.text, "f(a)\n");
    ed.type_keys("u");
    assert_eq!(ed.doc.text, "\n");
    // A macro does what the keys did.
    ed.type_keys("ggqqi[x]<Esc>qj@q");
    assert_eq!(ed.doc.text, "[x]\n[x]");
}

#[test]
fn at_every_cursor() {
    let mut ed = typing("|a\nb\nc");
    ed.type_keys("<Esc>");
    ed.run_action(mmte::keymap::Action::Named("cursor.down"));
    ed.run_action(mmte::keymap::Action::Named("cursor.down"));
    ed.type_keys("A(x");
    assert_eq!(ed.doc.text, "a(x)\nb(x)\nc(x)");
    ed.type_keys(")<BS><Esc>");
    assert_eq!(ed.doc.text, "a(x\nb(x\nc(x");
    ed.type_keys("0ysiw\"");
    assert_eq!(ed.doc.text, "\"a\"(x\n\"b\"(x\n\"c\"(x");
    ed.type_keys("lds\"");
    assert_eq!(ed.doc.text, "a(x\nb(x\nc(x");
    ed.type_keys("yss]");
    assert_eq!(ed.doc.text, "[a(x]\n[b(x]\n[c(x]");
    ed.type_keys("u");
    assert_eq!(ed.doc.text, "a(x\nb(x\nc(x");
}

#[test]
fn around_a_selection_in_the_mouse_style() {
    let mut ed = typing("|one two");
    ed.type_keys("<Esc>");
    ed.run_ex("set editorstyle=mouse");
    ed.settle_style();
    ed.type_keys("<S-Right><S-Right><S-Right>(");
    assert_eq!(ed.doc.text, "(one) two");
    // Still selected: another goes inside, and then a letter replaces it.
    ed.type_keys("\"");
    assert_eq!(ed.doc.text, "(\"one\") two");
    ed.type_keys("x");
    assert_eq!(ed.doc.text, "(\"x\") two");
    ed.type_keys("<End> [");
    assert_eq!(ed.doc.text, "(\"x\") two []");
    ed.type_keys("<BS>");
    assert_eq!(ed.doc.text, "(\"x\") two ");
    ed.type_keys("<C-z><C-z><C-z><C-z><C-z><C-z>");
    assert_eq!(ed.doc.text, "one two");
}
