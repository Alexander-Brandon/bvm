//! The live `:s` preview: what it shows while typing, and that it leaves no trace.

use mmte::document::{Document, PosEncoding};
use mmte::editor::{Editor, Mode};
use ropey::Rope;

const TEXT: &str = "foo bar foo\nbaz foo\nqux\nfoo\n  end foo foo";

fn editor(text: &str, preview: bool) -> Editor {
    let mut ed = Editor::new(Document::empty());
    ed.doc.text = Rope::from_str(text);
    ed.regs.use_clipboard = false;
    ed.opts.subpreview = preview;
    ed
}

/// Everything a preview could disturb, for comparing two editors.
fn state(ed: &Editor) -> (String, usize, Option<(String, bool)>, bool, bool) {
    (
        ed.doc.text.to_string(),
        ed.cursor,
        ed.message.as_ref().map(|m| (m.text.clone(), m.error)),
        ed.hl_search,
        ed.doc.is_modified(),
    )
}

#[test]
fn shows_the_change_while_typing() {
    let mut ed = editor(TEXT, true);
    ed.type_keys(":%s/foo/X");
    assert!(matches!(ed.mode, Mode::CmdLine { .. }));
    assert_eq!(ed.doc.text.to_string(), "X bar foo\nbaz X\nqux\nX\n  end X foo");
    // Each replacement is marked, in order.
    let marked: Vec<String> = ed
        .sub_spans
        .iter()
        .map(|&(s, e)| ed.doc.text.slice(s..e).to_string())
        .collect();
    assert_eq!(marked, ["X", "X", "X", "X"]);
    ed.type_keys("/g");
    assert_eq!(ed.doc.text.to_string(), "X bar X\nbaz X\nqux\nX\n  end X X");
    assert_eq!(ed.sub_spans.len(), 6);
    // Backspace takes the flag back off the preview too.
    ed.type_keys("<BS>");
    assert_eq!(ed.doc.text.to_string(), "X bar foo\nbaz X\nqux\nX\n  end X foo");
}

#[test]
fn only_a_pattern_marks_its_matches() {
    let mut ed = editor(TEXT, true);
    ed.type_keys(":2,$s/fo");
    assert_eq!(ed.doc.text.to_string(), TEXT, "nothing replaced yet");
    let marked: Vec<String> = ed
        .sub_spans
        .iter()
        .map(|&(s, e)| ed.doc.text.slice(s..e).to_string())
        .collect();
    assert_eq!(marked, ["fo", "fo", "fo", "fo"]);
    // An unfinished escape or a bad pattern shows nothing and complains about nothing.
    ed.type_keys("\\");
    assert_eq!(ed.sub_spans.len(), 4);
    ed.type_keys("<C-u>%s/\\(");
    assert!(ed.sub_spans.is_empty());
    assert!(ed.message.is_none());
}

#[test]
fn escape_leaves_no_trace() {
    let mut ed = editor(TEXT, true);
    ed.type_keys("/qux<CR>ma");
    let before = state(&ed);
    let search = ed.regs.last_search.clone();
    ed.type_keys(":%s/o\\n/#/g");
    assert_ne!(ed.doc.text.to_string(), TEXT, "the preview joined lines");
    ed.type_keys("<Esc>");
    assert_eq!(state(&ed), before);
    assert_eq!(ed.regs.last_search, search);
    // Nothing went into undo history, and mark a is where it was.
    ed.type_keys("u");
    assert_eq!(ed.doc.text.to_string(), TEXT);
    ed.type_keys("`a");
    assert_eq!(ed.cursor, before.1);
}

#[test]
fn a_language_server_never_sees_the_preview() {
    let mut ed = editor(TEXT, true);
    ed.doc.lsp_encoding = Some(PosEncoding::Utf16);
    ed.type_keys(":%s/foo/X/g");
    ed.lsp_sync();
    ed.type_keys("<Esc>");
    assert!(ed.doc.take_lsp_changes().is_empty());
    ed.type_keys(":%s/foo/X/g<CR>");
    assert!(!ed.doc.take_lsp_changes().is_empty());
}

/// Enter after a preview does exactly what it does with the preview off.
#[test]
fn enter_matches_no_preview() {
    let texts = [TEXT, "a\na\nb\n", "x\n\ny  y\n", "one\ttwo\nthree", ""];
    let commands = [
        ":s/foo/X/<CR>",
        ":%s/foo/X/g<CR>",
        ":%s/o\\n/#/g<CR>",
        ":%s/a\\n//<CR>",
        ":%s/$/;/<CR>",
        ":%s/^/> /g<CR>",
        ":%s/\\(\\w\\+\\) \\(\\w\\+\\)/\\2 \\1/<CR>",
        ":%s/o/\\r/g<CR>",
        ":%s/x*/-/g<CR>",
        ":%s/foo/X/gn<CR>",
        ":2,3s/./&&/g<CR>",
        ":%s/nomatch/X/<CR>",
        ":%s/foo/X/g<CR>u",
        ":%s/foo/X/<CR>:&&<CR>",
        ":%s/o/0/g 2<CR>",
        ":%s/foo/X<BS><BS><BS>Y/g<CR>",
        "/bar<CR>:%s//Z/<CR>",
        ":%s/[/X/<CR>",
    ];
    for text in texts {
        for cmd in commands {
            let mut with = editor(text, true);
            let mut without = editor(text, false);
            with.type_keys(cmd);
            without.type_keys(cmd);
            assert_eq!(state(&with), state(&without), "{cmd:?} on {text:?}");
            // One undo step either way.
            with.type_keys("u");
            without.type_keys("u");
            assert_eq!(state(&with), state(&without), "{cmd:?} then u on {text:?}");
        }
    }
}

/// Time per key on a large file: `cargo test --release --test subpreview -- --ignored --nocapture`.
#[test]
#[ignore]
fn large_file_timing() {
    let text = "let foo = bar(foo, 42); // foo\n".repeat(50_000);
    let mut ed = editor(&text, true);
    ed.type_keys(":%s/foo/qux/");
    for key in ["g", "<BS>", "g"] {
        let t = std::time::Instant::now();
        ed.type_keys(key);
        println!("{key}: {:?}, {} spans", t.elapsed(), ed.sub_spans.len());
    }
    let t = std::time::Instant::now();
    ed.type_keys("<Esc>");
    println!("Esc: {:?}", t.elapsed());
    assert_eq!(ed.doc.text.to_string(), text);
}

#[test]
fn what_follows_a_bar_waits_for_enter() {
    let mut ed = editor("foo\nbar", true);
    ed.type_keys(":%s/foo/X/ | 2d");
    assert_eq!(ed.doc.text.to_string(), "X\nbar");
    ed.type_keys("<CR>");
    assert_eq!(ed.doc.text.to_string(), "X");
    // A command that only starts like it previews nothing.
    ed.type_keys(":%sort/X/Y/");
    assert_eq!(ed.doc.text.to_string(), "X");
}
