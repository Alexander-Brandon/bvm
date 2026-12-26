//! Random key sequences and mouse events must never panic (debug builds also trap overflow).
//! Set FUZZ_ROUNDS for a longer run.

use std::path::PathBuf;
use std::rc::Rc;

use bvm::document::Document;
use bvm::editor::Editor;
use bvm::languages::Languages;
use bvm::syntax::Runtime;
use ropey::Rope;

/// Rust and Markdown grammars, so rounds also exercise highlighting and injections.
fn runtime() -> Rc<Runtime> {
    let rt = Runtime::new(Languages::load(None).unwrap(), PathBuf::from("/nonexistent"));
    let add = |name, lang: tree_sitter_language::LanguageFn, hl, inj| {
        rt.add_grammar(name, lang.into(), Some(hl), Some(inj)).unwrap()
    };
    add(
        "rust",
        tree_sitter_rust::LANGUAGE,
        tree_sitter_rust::HIGHLIGHTS_QUERY,
        tree_sitter_rust::INJECTIONS_QUERY,
    );
    add(
        "markdown",
        tree_sitter_md::LANGUAGE,
        tree_sitter_md::HIGHLIGHT_QUERY_BLOCK,
        tree_sitter_md::INJECTION_QUERY_BLOCK,
    );
    add(
        "markdown_inline",
        tree_sitter_md::INLINE_LANGUAGE,
        tree_sitter_md::HIGHLIGHT_QUERY_INLINE,
        tree_sitter_md::INJECTION_QUERY_INLINE,
    );
    Rc::new(rt)
}

const TEXTS: &[&str] = &[
    "",
    "x",
    "one two three\nfour five six\n    seven eight\n\nnine ten",
    "fn main() {\n\tlet x = foo(a, [b]);\n\tif x { \"s\" }\n}\n\n",
    "\t\t\n  \n\n<a><b>t</b></a> é 日本 x\n(a(b)c) 'q' \"w\"",
    "# T\n\n*a* **b** `c`\n\n```rust\nfn f() { \"é\" }\n```\n\n- [x](y)\n",
];
const FILES: &[&str] = &["a.rs", "b.md", "c.txt"];

/// Keys weighted toward commands, with a few prefixes and specials.
const KEYS: &[&str] = &[
    "h",
    "j",
    "k",
    "l",
    "w",
    "b",
    "e",
    "W",
    "B",
    "E",
    "0",
    "^",
    "$",
    "gg",
    "G",
    "f",
    "t",
    "F",
    "T",
    ";",
    ",",
    "%",
    "{",
    "}",
    "(",
    ")",
    "+",
    "-",
    "_",
    "|",
    "ge",
    "d",
    "c",
    "y",
    ">",
    "<",
    "=",
    "gu",
    "gU",
    "g~",
    "gq",
    "i",
    "a",
    "I",
    "A",
    "o",
    "O",
    "x",
    "X",
    "D",
    "C",
    "s",
    "S",
    "Y",
    "p",
    "P",
    "J",
    "gJ",
    "r",
    "R",
    "~",
    "u",
    "<C-r>",
    ".",
    "v",
    "V",
    "<C-v>",
    "o",
    "iw",
    "aw",
    "ip",
    "i(",
    "a\"",
    "it",
    "q",
    "qa",
    "@a",
    "@@",
    "ma",
    "'a",
    "`a",
    "\"a",
    "\"_",
    "\"1",
    "2",
    "3",
    "10",
    "/e<CR>",
    "?o<CR>",
    "n",
    "N",
    "*",
    "#",
    ":s/e/X/g<CR>",
    ":%s/\\n//<CR>",
    ":2,3d<CR>",
    ":m0<CR>",
    ":t$<CR>",
    ":j<CR>",
    ":>",
    "<CR>",
    "<Esc>",
    "<BS>",
    "<Tab>",
    "<C-w>",
    "<C-u>",
    "<C-d>",
    "<C-t>",
    " ",
    "<Left>",
    "<Down>",
    "z",
    "é",
    "日",
    "\"",
    "'",
    "gv",
    "gi",
    "gp",
    "<C-f>",
    "<C-b>",
    "H",
    "M",
    "L",
    "&",
    "@:",
    "ZQ",
    ":u<CR>",
];

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 as usize
    }
}

/// More cursors, however things are.
fn add_cursors(ed: &mut Editor, rng: &mut Rng, log: &mut Vec<String>) {
    const ACTIONS: &[&str] = &[
        "cursor.next_match",
        "cursor.next_match",
        "cursor.all_matches",
        "cursor.lines",
        "cursor.next",
        "cursor.prev",
        "cursor.remove",
        "cursor.undo",
        "cursor.undo",
        "cursor.up",
        "cursor.down",
        "cursor.down",
    ];
    let name = ACTIONS[rng.next() % ACTIONS.len()];
    log.push(name.to_string());
    ed.run_action(bvm::keymap::Action::Named(name));
    let len = ed.doc.text.len_chars();
    for p in &ed.doc.carets {
        assert!(p.at[0] <= len, "another cursor past the end");
    }
}

/// Random mouse events between random keys, in splits and with a picker or the
/// buffer row up. Some events come before the next frame is drawn.
fn mouse_rounds(rounds: usize, style: &str) {
    use ratatui::crossterm::event::{KeyCode, KeyEvent};
    use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind as Kind};
    const KINDS: &[Kind] = &[
        Kind::Down(MouseButton::Left),
        Kind::Down(MouseButton::Left),
        Kind::Drag(MouseButton::Left),
        Kind::Drag(MouseButton::Left),
        Kind::Up(MouseButton::Left),
        Kind::ScrollDown,
        Kind::ScrollUp,
        Kind::Down(MouseButton::Right),
        Kind::Moved,
    ];
    const EXTRA: &[&str] = &[
        ":vs<CR>",
        ":sp<CR>",
        ":close<CR>",
        ":only<CR>",
        ":ls<CR>",
        ":E<CR>",
        ":Plugins<CR>",
        ":Theme<CR>",
        ":Session<CR>",
        ":Git<CR>",
        ":Diff<CR>",
        ":Theme<CR><CR>12ab<CR>",
        ":set nu!<CR>",
        ":e b<CR>",
        ":e a<CR>",
        ":set filetree!<CR>",
        ":set dock!<CR>",
        ":set dockside=bottom<CR>",
        ":set panelside=left<CR>",
    ];
    let (w, h) = (64, 16);
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
    for round in 0..rounds {
        let mut doc = Document::empty();
        doc.text = Rope::from_str(TEXTS[round % TEXTS.len()]);
        let mut ed = Editor::new(doc);
        ed.regs.use_clipboard = false;
        ed.plugins = bvm::plugins::Plugins::new(bvm::plugins::BUILT_IN);
        ed.run_ex(&format!("set mouse showtabline=2 editorstyle={style}"));
        ed.opts.wrap = round / TEXTS.len() % 2 == 1;
        ed.settle_style();
        let mut log = Vec::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for _ in 0..60 {
                match rng.next() % 8 {
                    0 => {
                        let keys = EXTRA[rng.next() % EXTRA.len()];
                        log.push(format!("<Esc>{keys}"));
                        ed.type_keys("<Esc>");
                        ed.type_keys(keys);
                    }
                    1 if rng.next() % 16 == 0 => {
                        let text = ["e", "x", "日", "zz"][rng.next() % 4];
                        log.push(format!("search {text}"));
                        ed.search_for(text.into());
                    }
                    1 if rng.next() % 4 == 0 => {
                        let text = ["x", "a\nb\n", "\n", ""][rng.next() % 4];
                        log.push(format!("paste {text:?}"));
                        ed.handle_paste(text);
                    }
                    2 if style == "mouse" => {
                        const CODES: &[KeyCode] = &[
                            KeyCode::Left,
                            KeyCode::Right,
                            KeyCode::Up,
                            KeyCode::Down,
                            KeyCode::Home,
                            KeyCode::End,
                            KeyCode::PageUp,
                            KeyCode::PageDown,
                            KeyCode::Backspace,
                            KeyCode::Delete,
                            KeyCode::Enter,
                            KeyCode::Tab,
                            KeyCode::BackTab,
                            KeyCode::F(3),
                            KeyCode::F(4),
                            KeyCode::F(10),
                        ];
                        let code = match rng.next() % 3 {
                            // Not Ctrl-Q or Ctrl-S, which quit and write.
                            0 => KeyCode::Char(
                                ['a', 'c', 'x', 'v', 'z', 'y', '/', 'f', 'g', 'o', 'e', 't'][rng.next() % 12],
                            ),
                            _ => CODES[rng.next() % CODES.len()],
                        };
                        let mods = KeyModifiers::from_bits_truncate((rng.next() % 8) as u8);
                        log.push(format!("{mods:?} {code:?}"));
                        ed.handle_key(KeyEvent::new(code, mods));
                        if let Some((s, e)) = ed.selection() {
                            assert!(s < e && e <= ed.doc.text.len_chars(), "selection out of the text");
                        }
                    }
                    1 | 2 => {
                        let keys = KEYS[rng.next() % KEYS.len()];
                        log.push(keys.to_string());
                        ed.type_keys(keys);
                    }
                    _ => {
                        let ev = MouseEvent {
                            kind: KINDS[rng.next() % KINDS.len()],
                            column: (rng.next() % (w as usize + 2)) as u16,
                            row: (rng.next() % (h as usize + 2)) as u16,
                            modifiers: KeyModifiers::NONE,
                        };
                        log.push(format!("{:?} {},{}", ev.kind, ev.column, ev.row));
                        ed.handle_mouse(ev);
                    }
                }
                if rng.next() % 6 == 0 {
                    add_cursors(&mut ed, &mut rng, &mut log);
                }
                if rng.next() % 4 > 0 {
                    ed.sync_filetree();
                    term.draw(|f| bvm::ui::draw(f, &mut ed)).unwrap();
                }
                let len = ed.doc.text.len_chars();
                assert!(ed.cursor <= len, "cursor past the end");
                if matches!(ed.mode, bvm::editor::Mode::Visual(_)) {
                    assert!(ed.anchor <= len, "anchor past the end");
                }
            }
        }));
        if result.is_err() {
            panic!("mouse round {round} panicked after {log:#?}");
        }
    }
}

#[test]
fn random_input_never_panics() {
    // Random keys can type `:w name`; keep any such files out of the project.
    let dir = std::env::temp_dir().join(format!("bvm-fuzz-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_current_dir(&dir).unwrap();
    // For the control panel's search to find.
    for (i, text) in TEXTS.iter().enumerate() {
        std::fs::write(format!("t{i}.txt"), text).unwrap();
    }
    let rounds: usize = std::env::var("FUZZ_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1500);
    std::thread::scope(|s| {
        s.spawn(|| mouse_rounds(rounds / 2, "keyboard"));
        s.spawn(|| mouse_rounds(rounds / 2, "mouse"));
        s.spawn(|| key_rounds(rounds, false));
        s.spawn(|| key_rounds(rounds, true));
    });
    let _ = std::fs::remove_dir_all(&dir);
}

fn key_rounds(rounds: usize, cursors: bool) {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let rt = runtime();
    for round in 0..rounds {
        let text = TEXTS[round % TEXTS.len()];
        let keys: String = (0..60).map(|_| KEYS[rng.next() % KEYS.len()]).collect();
        let mut doc = Document::empty();
        doc.text = Rope::from_str(text);
        doc.path = Some(PathBuf::from(FILES[round % FILES.len()]));
        let mut ed = Editor::new(doc);
        ed.runtime = Some(rt.clone());
        ed.attach_language();
        ed.view.height = 5;
        ed.opts.wrap = round / TEXTS.len() % 2 == 1;
        ed.regs.use_clipboard = false;
        let mut log = Vec::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for chunk in keys.split_inclusive("<Esc>") {
                if cursors {
                    add_cursors(&mut ed, &mut rng, &mut log);
                    add_cursors(&mut ed, &mut rng, &mut log);
                }
                ed.type_keys(chunk);
                ed.scroll_to_cursor(5, 20);
                ed.highlights(ed.view.top, 5);
            }
            ed.scroll_to_cursor(5, 20);
            assert!(ed.cursor <= ed.doc.text.len_chars(), "cursor past the end");
        }));
        if result.is_err() {
            panic!("round {round} panicked on {text:?} with keys {keys:?} {log:?}");
        }
    }
}
