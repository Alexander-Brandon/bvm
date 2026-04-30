//! Highlighting with real grammars, compiled in as dev-dependencies at the same
//! revisions the registry pins, so these tests need no network or installed grammars.

use std::path::PathBuf;
use std::rc::Rc;

use mmte::document::Document;
use mmte::editor::Editor;
use mmte::languages::Languages;
use mmte::syntax::{Runtime, Syntax};
use mmte::theme::Theme;
use ratatui_core::style::{Color, Modifier};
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
    rt.add_grammar(
        "python",
        tree_sitter_python::LANGUAGE.into(),
        Some(tree_sitter_python::HIGHLIGHTS_QUERY),
        None,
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
        let whole = ed.syntax.as_mut().unwrap().whole_tree(&ed.doc);
        let incremental = whole.unwrap().root_node().to_sexp();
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
            let incremental = ed
                .syntax
                .as_mut()
                .unwrap()
                .whole_tree(&ed.doc)
                .unwrap()
                .root_node()
                .to_sexp();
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

#[test]
fn growing_and_shrinking_a_selection() {
    use mmte::keymap::Action::Named;
    let mut ed = editor("a.rs", "fn f() {\n    g(a + b, é);\n}\n");
    let picked = |ed: &mut Editor| {
        ed.type_keys("\"zy");
        let text = ed.regs.get('z').unwrap().text.clone();
        ed.type_keys("gv");
        text
    };
    ed.type_keys("j6|");
    ed.type_keys("l");
    let mut seen = Vec::new();
    for _ in 0..5 {
        ed.run_action(Named("select.grow"));
        seen.push(picked(&mut ed));
    }
    assert_eq!(seen[..4], ["a", "a + b", "(a + b, é)", "g(a + b, é)"]);

    // Back the way it came, down to only the cursor.
    for want in ["g(a + b, é)", "(a + b, é)", "a + b", "a"] {
        ed.run_action(Named("select.shrink"));
        assert_eq!(picked(&mut ed), want);
    }
    ed.run_action(Named("select.shrink"));
    assert_eq!((ed.mode.label(), ed.line(), ed.col()), ("NORMAL", 1, 6));

    // Without a grammar it says so.
    let mut ed = editor("a.txt", "one two");
    ed.run_action(Named("select.grow"));
    assert!(ed.message.unwrap().text.starts_with("no syntax to go by"));
}

/// Text that is easy to take for something else when read from the middle: code in strings,
/// comments and fences, and pieces much longer than a window.
fn big_sample(lang: &str) -> String {
    let mut s = String::new();
    let code = "fn no() {\n    let x = 1;\n}\n\nclass No:\n    x = 'a'\n\n# No\n\n";
    for i in 0..2 {
        match lang {
            "rust" => {
                s += &format!("/* {i}\n{code}*/\nconst TEXT_{i}: &str = \"\n{code}\";\n\nimpl Thing{i} {{\n");
                for k in 0..250 {
                    s += &format!("    /// Doc {k}.\n    pub fn f{k}(&self, n: u32) -> u32 {{\n        // no\n");
                    s += &format!(
                        "        let t = r#\"\nlet no = {k}; /*\n\"#;\n        t.len() as u32 + n + {k}\n    }}\n\n"
                    );
                }
                s += &format!("}}\n\nconst LIST_{i}: &[(u32, &str)] = &[\n");
                (0..2000).for_each(|k| s += &format!("    ({k}, \"text {k}\"),\n"));
                s += "];\n\n";
            }
            "python" => {
                s += &format!("TEXT_{i} = \"\"\"\n{code}\"\"\"\n\n\nclass Thing{i}(Base):\n");
                for k in 0..250 {
                    s += &format!("    @decorated\n    def f{k}(self, n=1):\n        '''Doc.\n\n{code}        '''\n");
                    s += &format!(
                        "        if n > {k}:  # note\n            return f\"a {{n}} b\"\n        return None\n\n"
                    );
                }
                s += &format!("\nLIST_{i} = [\n");
                (0..2000).for_each(|k| s += &format!("    ({k}, \"text {k}\"),\n"));
                s += "]\n\n";
            }
            _ => {
                s += &format!("# Part {i}\n\nSome **bold** text, `code` and a [link](a.md).\n\n");
                s += &format!("```rust\n{code}let y = {i};\n```\n\n~~~\n{code}~~~\n\n");
                (0..1000).for_each(|k| s += &format!("- item *{k}*\n  more of it\n"));
                s += "\n| a | b |\n| - | - |\n";
                (0..2000).for_each(|k| s += &format!("| {k} | **b** |\n"));
                s += "\n## Under it\n\n> quoted `text`\n> goes on\n\n";
            }
        }
    }
    s
}

/// What differs between the colours of a text parsed whole and in windows.
fn differing_lines(
    lang: &str,
    whole: (&mut Syntax, &mut Document),
    parts: (&mut Syntax, &mut Document),
) -> Vec<String> {
    let rt = runtime();
    let theme = Theme::load("default", None).unwrap();
    let lines = whole.1.text.len_lines();
    let all = whole
        .0
        .highlights(whole.1, 0, lines, &rt, &theme, 0)
        .expect("highlights");
    let mut out = Vec::new();
    // A screen here and there, not in order, so that no window serves the next one.
    let screens = lines / 40;
    for n in (0..screens).step_by(5).map(|n| n * 37 % screens * 40) {
        let some = parts.0.highlights(parts.1, n, 40, &rt, &theme, 0).expect("highlights");
        for l in n..n + 40 {
            let text = whole.1.text.line(l).to_string();
            let col = (0..text.chars().count()).find(|&c| all.get(l, c) != some.get(l, c));
            out.extend(col.map(|c| format!("{lang} {}:{}: {}", l + 1, c + 1, text.trim_end())));
        }
    }
    out
}

fn windows_match_a_whole_parse(lang: &str) {
    let rt = runtime();
    let text = big_sample(lang);
    let doc = || {
        let mut d = Document::empty();
        d.text = Rope::from_str(&text);
        d
    };
    let (mut a, mut b) = (doc(), doc());
    let mut whole = Syntax::with_windows_over(usize::MAX, rt.grammar(lang).unwrap(), &mut a).unwrap();
    let mut parts = Syntax::with_windows_over(0, rt.grammar(lang).unwrap(), &mut b).unwrap();
    let diff = differing_lines(lang, (&mut whole, &mut a), (&mut parts, &mut b));
    assert!(
        diff.is_empty(),
        "{} lines:\n{}",
        diff.len(),
        diff[..diff.len().min(20)].join("\n")
    );

    // The places it starts from move with the text.
    let mut state: u64 = 0x2545_f491_4f6c_dd1d;
    let mut edits = 0;
    while edits < 40 {
        state = state
            .wrapping_mul(0x5851_f42d_4c95_7f2d)
            .wrapping_add(0x1405_7b7e_f767_814f);
        let line = (state >> 33) as usize % (a.text.len_lines() - 10);
        let text = a.text.line(line).to_string();
        edits += usize::from(text == "\n" || text.contains("text "));
        for d in [&mut a, &mut b] {
            let at = d.text.line_to_char(line);
            if text == "\n" {
                d.insert(at, "\n\n");
            } else if text.contains("text ") {
                d.remove(at, at + text.chars().count());
            }
        }
    }
    assert_eq!(a.text, b.text);
    let diff = differing_lines(lang, (&mut whole, &mut a), (&mut parts, &mut b));
    assert!(
        diff.is_empty(),
        "{} lines, edited:\n{}",
        diff.len(),
        diff[..diff.len().min(20)].join("\n")
    );
}

#[test]
fn windows_match_a_whole_parse_in_rust() {
    windows_match_a_whole_parse("rust");
}

#[test]
fn windows_match_a_whole_parse_in_python() {
    windows_match_a_whole_parse("python");
}

#[test]
fn windows_match_a_whole_parse_in_markdown() {
    windows_match_a_whole_parse("markdown");
}

/// Growing a selection picks the same in a big text, out to all of it.
#[test]
fn growing_a_selection_in_a_big_text() {
    use mmte::keymap::Action::Named;
    let text = big_sample("rust");
    let steps = |windows_over: usize| {
        let mut ed = editor("a.rs", "");
        ed.doc.text = Rope::from_str(&text);
        let g = runtime().grammar("rust").unwrap();
        ed.syntax = Some(Syntax::with_windows_over(windows_over, g, &mut ed.doc).unwrap());
        let mut seen = Vec::new();
        for line in [40, 2500, 8000] {
            ed.type_keys(&format!("<Esc>{line}G$"));
            for _ in 0..12 {
                ed.run_action(Named("select.grow"));
                seen.push((ed.anchor, ed.cursor));
            }
        }
        seen
    };
    let whole = steps(usize::MAX);
    assert!(whole.iter().any(|(a, c)| c - a > 100_000), "{whole:?}");
    assert_eq!(steps(0), whole);
}

#[test]
fn picker_highlights_distant_results_and_prefers_unsaved_buffers() {
    use mmte::api::Preview;
    use mmte::ide::{Menu, MenuAction};
    let path = std::env::temp_dir().join(format!("mmte-preview-{}.rs", std::process::id()));
    let mut text = "// 日本語 comment\r\n".repeat(30_000);
    text.push_str("fn distant() {}\r\n");
    std::fs::write(&path, text).unwrap();
    let mut ed = editor("untitled.rs", "fn old() {}");
    let mut menu = Menu::new(
        "Files",
        vec![("distant".into(), "".into()), ("open".into(), "".into())],
        MenuAction::Files {
            paths: vec![path.clone(), ed.doc.path.clone().unwrap()],
        },
    );
    menu.preview = true;
    menu.previews = vec![
        Some(Preview::File {
            path: path.clone(),
            line: 30000,
        }),
        Some(Preview::File {
            path: ed.doc.path.clone().unwrap(),
            line: 0,
        }),
    ];
    ed.ide.menu = Some(menu);
    ed.doc.insert(0, "fn unsaved() {}\n");
    for (index, expected) in ["30001 fn distant() {}", "   1 fn unsaved() {}"].iter().enumerate() {
        ed.ide.menu.as_mut().unwrap().selected = index;
        ed.refresh_picker_preview(6);
        let row = ed
            .ide
            .preview
            .as_ref()
            .unwrap()
            .2
            .iter()
            .find(|row| row.iter().map(|(s, _)| s.as_str()).collect::<String>() == *expected)
            .expect("preview should include requested line");
        assert!(
            row.iter()
                .any(|(text, style)| text.starts_with("fn") && style.fg == Some(KEYWORD))
        );
    }
    std::fs::remove_file(path).unwrap();
}
