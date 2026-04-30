//! Highlighting with real grammars, compiled in as dev-dependencies at the same
//! revisions the registry pins, so these tests need no network or installed grammars.

use std::path::PathBuf;
use std::rc::Rc;

use bvm::document::Document;
use bvm::editor::Editor;
use bvm::languages::Languages;
use bvm::syntax::Runtime;
use bvm::theme::Theme;
use ratatui::style::{Color, Modifier};
use ropey::Rope;

fn runtime() -> Rc<Runtime> {
    let rt = Runtime::new(Languages::load(None).unwrap(), PathBuf::from("/nonexistent"));
    rt.add_grammar(
        "rust",
        tree_sitter_rust::LANGUAGE.into(),
        Some(tree_sitter_rust::HIGHLIGHTS_QUERY),
        Some(tree_sitter_rust::INJECTIONS_QUERY),
    )
    .unwrap();
    rt.add_grammar(
        "markdown",
        tree_sitter_md::LANGUAGE.into(),
        Some(tree_sitter_md::HIGHLIGHT_QUERY_BLOCK),
        Some(tree_sitter_md::INJECTION_QUERY_BLOCK),
    )
    .unwrap();
    rt.add_grammar(
        "markdown_inline",
        tree_sitter_md::INLINE_LANGUAGE.into(),
        Some(tree_sitter_md::HIGHLIGHT_QUERY_INLINE),
        Some(tree_sitter_md::INJECTION_QUERY_INLINE),
    )
    .unwrap();
    Rc::new(rt)
}

fn editor(file: &str, text: &str) -> Editor {
    let mut doc = Document::empty();
    doc.path = Some(PathBuf::from(file));
    doc.text = Rope::from_str(text);
    let mut ed = Editor::new(doc);
    ed.runtime = Some(runtime());
    ed.theme = Theme::load("default", None).unwrap();
    ed.attach_language();
    ed
}

// Colours of the default theme.
const KEYWORD: Color = Color::Rgb(0xa9, 0x9a, 0xf2); // iris
const STRING: Color = Color::Rgb(0x9f, 0xd0, 0x8f); // leaf
const FUNCTION: Color = Color::Rgb(0x7f, 0xa6, 0xf0); // azure
const COMMENT: Color = Color::Rgb(0x76, 0x7a, 0x9a); // smoke
const NUMBER: Color = Color::Rgb(0xe9, 0xc9, 0x7c); // amber

fn fg(ed: &mut Editor, line: usize, col: usize) -> Option<Color> {
    let h = ed.highlights(0, 40).expect("highlights");
    h.get(line, col).fg
}

#[test]
fn rust_with_the_users_theme() {
    let mut ed = editor("main.rs", "fn main() {\n    let s = \"hi\"; // note\n    s.len();\n}");
    assert_eq!(ed.language.as_deref(), Some("rust"));
    assert_eq!(fg(&mut ed, 0, 0), Some(KEYWORD), "fn keyword");
    assert_eq!(fg(&mut ed, 0, 3), Some(FUNCTION), "function name");
    assert_eq!(fg(&mut ed, 1, 12), Some(STRING), "string");
    let comment = ed.highlights(0, 40).unwrap().get(1, 20);
    assert_eq!(comment.fg, Some(COMMENT));
    assert!(comment.add_modifier.contains(Modifier::ITALIC));
    // A method call is a method, not a property: the last matching pattern wins.
    assert_eq!(fg(&mut ed, 2, 6), Some(FUNCTION), "method call");
}

#[test]
fn edits_rehighlight() {
    let mut ed = editor("a.rs", "let x = 1;");
    assert_eq!(fg(&mut ed, 0, 8), Some(NUMBER));
    ed.type_keys("I// <Esc>");
    let h = ed.highlights(0, 40).unwrap();
    assert_eq!(h.get(0, 8).fg, Some(COMMENT), "now a comment");
    ed.type_keys("u");
    assert_eq!(fg(&mut ed, 0, 8), Some(NUMBER), "undo brings it back");
}

/// After any edits, the incrementally updated tree must equal a fresh parse.
#[test]
fn incremental_parse_matches_fresh_parse() {
    let text = "fn a(x: u8) -> u8 {\n    let s = \"é日\";\n    x + 1\n}\n\nstruct P { q: i32 }\n";
    let edits = [
        "jA // tail<Esc>",
        "ggdd",
        "Gofn b() {}<Esc>",
        "u",
        "<C-r>",
        "2Gcwlet<Esc>",
        "ggJ",
        "3Gx.....",
        "uuu",
        "gg0i日本 <Esc>",
        ":%s/x/yy/g<CR>",
        "Gdgg",
        "u",
        "ggVGd",
        "u",
        "<C-v>jjIab<Esc>",
    ];
    let mut ed = editor("t.rs", text);
    let lang: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
    for keys in edits {
        ed.type_keys(keys);
        ed.highlights(0, 40);
        let s = ed.syntax.as_ref().unwrap();
        let incremental = s.tree().unwrap().root_node().to_sexp();
        let mut p = tree_sitter::Parser::new();
        p.set_language(&lang).unwrap();
        let fresh = p.parse(ed.doc.text.to_string(), None).unwrap().root_node().to_sexp();
        assert_eq!(
            incremental,
            fresh,
            "after {keys:?} the text is {:?}",
            ed.doc.text.to_string()
        );
    }
}

#[test]
fn markdown_injections() {
    let text = "# Title\n\nSome **bold** text.\n\n```rust\nfn f() { let x = 1; }\n```\n";
    let mut ed = editor("notes.md", text);
    assert_eq!(ed.language.as_deref(), Some("markdown"));
    let h = ed.highlights(0, 40).unwrap();
    let title = h.get(0, 2);
    assert_eq!(title.fg, Some(FUNCTION));
    assert!(title.add_modifier.contains(Modifier::BOLD), "heading");
    assert!(
        h.get(2, 7).add_modifier.contains(Modifier::BOLD),
        "inline grammar: **bold**"
    );
    assert_eq!(h.get(5, 0).fg, Some(KEYWORD), "rust fn inside the fence");
    assert_eq!(h.get(5, 13).fg, None, "@none clears the code block colour");
    assert_eq!(h.get(5, 17).fg, Some(NUMBER), "number inside the fence");
}

#[test]
fn plain_without_a_grammar() {
    let mut ed = editor("notes.txt", "hello");
    assert!(ed.language.is_none() && ed.syntax.is_none());
    assert!(ed.highlights(0, 10).is_none());
    // A known language whose grammar isn't installed shows plain, without an error.
    let ed = editor("x.lua", "local x = 1");
    assert_eq!(ed.language.as_deref(), Some("lua"));
    assert!(ed.syntax.is_none() && ed.message.is_none());
}

#[test]
fn colorscheme_switches_theme() {
    let mut ed = editor("main.rs", "fn main() {}");
    assert_eq!(fg(&mut ed, 0, 0), Some(KEYWORD));
    ed.type_keys(":colo terminal<CR>");
    assert_eq!(fg(&mut ed, 0, 0), Some(Color::Magenta));
    ed.type_keys(":colorscheme nope<CR>");
    assert!(ed.message.as_ref().unwrap().error);
}

/// Random editing keys, then the same check as above, many times over.
#[test]
fn random_edits_keep_the_tree_in_sync() {
    const KEYS: &[&str] = &[
        "x",
        "dd",
        "dw",
        "cwab<Esc>",
        "o{ é<Esc>",
        "O}<Esc>",
        "p",
        "P",
        "J",
        "u",
        "<C-r>",
        ".",
        "j",
        "k",
        "w",
        "b",
        "$",
        "0",
        "G",
        "gg",
        "i\"<Esc>",
        "a日本<Esc>",
        ">>",
        "<<",
        "~",
        "rX",
        "yyp",
        "v3ld",
        "Vjd",
        "<C-v>jIx<Esc>",
        ":s/e/EE/g<CR>",
        "A;<CR>let q = 1;<Esc>",
        "3x",
        "D",
        "ciw()<Esc>",
        "di(",
        "xp",
        "2u",
    ];
    let mut state: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state as usize
    };
    let lang: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
    let mut p = tree_sitter::Parser::new();
    p.set_language(&lang).unwrap();
    let rounds: usize = std::env::var("FUZZ_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    for round in 0..rounds {
        let mut ed = editor(
            "r.rs",
            "fn a(x: u8) -> u8 {\n    let s = \"é\";\n    x + 1\n}\nstruct P { q: i32 }",
        );
        let keys: String = (0..12).map(|_| KEYS[next() % KEYS.len()]).collect();
        for chunk in keys.split_inclusive("<Esc>") {
            ed.type_keys(chunk);
            ed.type_keys("<Esc>");
            ed.highlights(0, 40);
            let incremental = ed.syntax.as_ref().unwrap().tree().unwrap().root_node().to_sexp();
            let fresh = p.parse(ed.doc.text.to_string(), None).unwrap().root_node().to_sexp();
            assert_eq!(
                incremental,
                fresh,
                "round {round}, keys {keys:?}, text {:?}",
                ed.doc.text.to_string()
            );
        }
    }
}
