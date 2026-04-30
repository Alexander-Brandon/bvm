//! What `/` finds besides the very text typed, where it goes from there, and the count of
//! matches.

use mmte::document::Document;
use mmte::editor::Editor;
use ropey::Rope;

fn with(text: &str) -> Editor {
    let mut ed = Editor::new(Document::empty());
    ed.doc.text = Rope::from_str(text);
    ed.regs.use_clipboard = false;
    ed
}

/// The keys, and the text and cursor after them.
fn check(cases: &[(&str, &str, &str, (usize, usize))]) {
    let mut wrong = Vec::new();
    for (text, keys, want, at) in cases {
        let mut ed = with(text);
        ed.type_keys(keys);
        let line = ed.doc.line_of(ed.cursor);
        let got = (ed.doc.text.to_string(), (line, ed.cursor - ed.doc.line_start(line)));
        if got != (want.to_string(), *at) {
            wrong.push(format!("{keys} on {text:?}: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn plain_letters_find_accents_and_curly_quotes() {
    let names = "x Pávlovna\ncan’t\n“Yes”\nPavlovna";
    check(&[
        (names, "/Pavlovna<CR>", names, (0, 2)),
        (names, "/Pavlovna<CR>n", names, (3, 0)),
        (names, "/PAVLOVNA\\c<CR>", names, (0, 2)),
        (names, "/can't<CR>", names, (1, 0)),
        (names, "/\"yes\"<CR>", names, (2, 0)),
        // One typed with its accent is only that.
        (names, "/Pávlovna<CR>n", names, (0, 2)),
        (names, "$/Pàvlovna<CR>", names, (0, 9)),
        (names, ":set nofoldaccents<CR>/Pavlovna<CR>", names, (3, 0)),
        // What changes text takes only what was typed.
        ("é e", ":s/e/X/g<CR>", "é X", (0, 0)),
        ("é\ne\nf", ":g/e/d<CR>", "é\nf", (1, 0)),
        ("a\né\ne\nf", ":/e/d<CR>", "a\né\nf", (2, 0)),
    ]);
}

#[test]
fn phrases_go_on_in_the_next_line() {
    let text = "old Prince\n   Andrew said\nPrince Andrew";
    check(&[
        (text, "/Prince Andrew<CR>", text, (0, 4)),
        (text, "/Prince Andrew<CR>n", text, (2, 0)),
        (text, "G$?Prince Andrew<CR>n", text, (0, 4)),
        (text, "/Prince Andrew said<CR>", text, (0, 4)),
        (text, "/Prince\\n *Andrew<CR>", text, (0, 4)),
        (text, "/Prince Andrew<CR>dgn", "old  said\nPrince Andrew", (0, 4)),
        (text, "d/Andrew said<CR>", "Andrew said\nPrince Andrew", (0, 0)),
        // Not across an empty line, and a space at the end is one.
        ("a b\nc\n\nd", "/c d<CR>", "a b\nc\n\nd", (0, 0)),
        ("one\none two", "/one <CR>", "one\none two", (1, 0)),
        // Commands work on one line.
        ("a\nb", ":%s/a b/x/e<CR>", "a\nb", (0, 0)),
    ]);
}

#[test]
fn offsets() {
    let text = "a two b\nc two d\ne\nf two g";
    check(&[
        (text, "/two/e<CR>", text, (0, 4)),
        (text, "/two/e<CR>n", text, (1, 4)),
        (text, "/two/e<CR>nN", text, (0, 4)),
        (text, "/two/e+1<CR>", text, (0, 5)),
        (text, "/two/e-1<CR>", text, (0, 3)),
        (text, "/two/s+1<CR>", text, (0, 3)),
        (text, "/two/b-1<CR>n", text, (1, 1)),
        (text, "/two/+1<CR>", text, (1, 0)),
        (text, "/two/+<CR>n", text, (2, 0)),
        (text, "/two/-1<CR>nn", text, (2, 0)),
        (text, "G?two?e<CR>", text, (1, 4)),
        // On its own it goes on as before, and a new search doesn't.
        (text, "/two/e<CR>/<CR>", text, (1, 4)),
        (text, "/two/e<CR>/two<CR>", text, (1, 2)),
        (text, "/two<CR>//e<CR>", text, (1, 4)),
        // After an operator: with the last char, or whole lines.
        (text, "d/two/e<CR>", " b\nc two d\ne\nf two g", (0, 0)),
        (text, "d/two/+1<CR>", "e\nf two g", (0, 0)),
        (text, "c/two/e<CR>x<Esc>j0.", "x b\nx d\ne\nf two g", (1, 0)),
        (text, "v/two/e<CR>d", " b\nc two d\ne\nf two g", (0, 0)),
        // A path is just text, and so is a sign with a backslash.
        ("x\n/usr/bin", "/usr/bin<CR>", "x\n/usr/bin", (1, 1)),
        ("x\n5 km/s", "/km/s<CR>", "x\n5 km/s", (1, 2)),
        ("x\na/e", "/a\\/e<CR>", "x\na/e", (1, 0)),
    ]);
}

#[test]
fn counts_the_matches() {
    let count = |ed: &mut Editor| {
        while ed.deadline().is_some() {
            ed.on_timeout();
        }
        ed.match_count()
    };
    let mut ed = with("one two\none\ntwo one\nONE ona");
    assert_eq!(count(&mut ed), None);
    ed.type_keys("/one<CR>");
    assert_eq!(count(&mut ed).as_deref(), Some("2 of 4"));
    ed.type_keys("n");
    assert_eq!(count(&mut ed).as_deref(), Some("3 of 4"));
    ed.type_keys("l");
    assert_eq!(count(&mut ed).as_deref(), Some("3 of 4"));
    ed.type_keys("0");
    assert_eq!(count(&mut ed).as_deref(), Some("4 matches"));
    // A change makes it wrong, until the next search.
    ed.type_keys("x");
    assert_eq!(count(&mut ed), None);
    ed.type_keys("n");
    assert_eq!(count(&mut ed).as_deref(), Some("3 of 4"));
    ed.type_keys("/ona<CR>");
    assert_eq!(count(&mut ed).as_deref(), Some("1 of 1"));
    ed.type_keys("gg");
    assert_eq!(count(&mut ed).as_deref(), Some("1 match"));
    ed.type_keys(":noh<CR>");
    assert_eq!(count(&mut ed), None);
    // Nothing found, nothing to say.
    ed.type_keys("/nothing<CR>");
    assert_eq!(count(&mut ed), None);
}
