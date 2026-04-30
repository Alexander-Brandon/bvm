//! The language server client against a scripted server (`tests/fake_lsp.py`),
//! run as a real process over pipes. Skipped when `python3` isn't installed.
//!
//! The fake server keeps its own copy of each document from mmte's changes and
//! reports it back as a diagnostic, so these tests can check that the copy stays
//! the same as mmte's text through any edit, in both position encodings.

#[path = "fixtures/servers.rs"]
mod servers;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use mmte::document::{Document, PosEncoding};
use mmte::editor::{Editor, Mode};
use mmte::ide::PopupKind;
use mmte::keymap::Action;
use mmte::lsp::Incoming;

struct Session {
    ed: Editor,
    rx: Receiver<Incoming>,
    dir: PathBuf,
}

fn have_python() -> bool {
    std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mmte-lsp-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

impl Session {
    fn start(name: &str, text: &str, encoding: &str) -> Option<Session> {
        if !have_python() {
            eprintln!("skipping: python3 not found");
            return None;
        }
        let dir = scratch(name);
        let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_lsp.py");
        let languages = format!(
            "[[language]]\nname = \"rust\"\nroots = [\"Cargo.toml\"]\nserver = {{ command = \"python3\", args = [\"-I\", {:?}, {:?}] }}\n",
            fake.display().to_string(),
            encoding
        );
        fs::write(dir.join("languages.toml"), languages).unwrap();
        fs::write(dir.join("Cargo.toml"), "").unwrap();
        fs::write(dir.join("main.rs"), text).unwrap();
        fs::write(dir.join("another.rs"), "fn other() {}\n").unwrap();
        let cfg = mmte::config::Config::load(&dir);
        assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
        let mut ed = Editor::new(Document::open(&dir.join("main.rs"), None).unwrap());
        ed.regs.use_clipboard = false;
        let (tx, rx) = mpsc::channel();
        ed.lsp.set_notify(Arc::new(move |m| drop(tx.send(m))));
        ed.lsp.log_dir = Some(dir.join("logs"));
        ed.apply_config(&cfg);
        let mut s = Session { ed, rx, dir };
        s.wait("the server to open the file", |ed| ed.doc.lsp_encoding.is_some());
        Some(s)
    }

    /// Handles server messages until `done`, or fails after a few seconds.
    fn wait(&mut self, what: &str, done: impl Fn(&Editor) -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            self.ed.lsp_sync();
            if done(&self.ed) {
                return;
            }
            if Instant::now() > until {
                let log = fs::read_to_string(self.dir.join("logs/rust.log")).unwrap_or_default();
                panic!(
                    "timed out waiting for {what}; message: {:?}; server log:\n{log}",
                    self.ed.message.as_ref().map(|m| &m.text)
                );
            }
            if let Ok(m) = self.rx.recv_timeout(Duration::from_millis(50)) {
                if std::env::var("LSP_DEBUG").is_ok() {
                    eprintln!("<- {}", format!("{m:?}").chars().take(300).collect::<String>());
                }
                self.ed.handle_lsp(m);
            }
        }
    }

    /// Waits until the server's copy of the document is the same as mmte's.
    fn in_step(&mut self) {
        self.wait("the server's copy to match", |ed| {
            mirror(ed).as_deref() == Some(ed.doc.full_text().as_str())
        });
    }

    fn action(&mut self, name: &'static str) {
        self.ed.run_action(Action::Named(name));
    }

    fn keys(&mut self, k: &str) {
        self.ed.type_keys(k);
        self.ed.lsp_sync();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.ed.lsp.shutdown_all();
    }
}

fn mirror(ed: &Editor) -> Option<String> {
    ed.doc
        .diagnostics
        .iter()
        .find(|d| d.source.as_deref() == Some("mirror"))
        .map(|d| d.message.clone())
}

fn real_diagnostics(ed: &Editor) -> Vec<&mmte::document::Diagnostic> {
    ed.doc
        .diagnostics
        .iter()
        .filter(|d| d.source.as_deref() != Some("mirror"))
        .collect()
}

fn popup_text(ed: &Editor) -> String {
    let p = ed.ide.popup.as_ref().expect("a popup");
    p.lines
        .iter()
        .map(|l| l.iter().map(|(t, _)| t.as_str()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

const TEXT: &str = "fn target() {}\n\nfn main() {\n    let héllo = \"😀 ok\";\n    target();\n}\n";

/// Random edits through the editor, in both encodings: after each, the server's
/// copy must equal mmte's text. Multi-byte and astral chars make UTF-8 and UTF-16
/// columns differ from char columns.
#[test]
fn sync_survives_random_edits() {
    for enc in ["utf-8", "utf-16"] {
        let Some(mut s) = Session::start(&format!("sync-{enc}"), TEXT, enc) else {
            return;
        };
        let want = if enc == "utf-8" {
            PosEncoding::Utf8
        } else {
            PosEncoding::Utf16
        };
        assert_eq!(s.ed.doc.lsp_encoding, Some(want));
        s.in_step();
        let ops = [
            "x",
            "dd",
            "u",
            "<C-r>",
            "o😀 é漢<Esc>",
            "ix<Esc>",
            "J",
            "yyp",
            "P",
            "w",
            "j",
            "k",
            "$",
            "0",
            "G",
            "gg",
            "~",
            "ciwnew<Esc>",
            "Ah, 😀<Esc>",
            "dw",
            "3x",
            "u",
            "u",
            ">>",
            "<<",
            ":s/o/0/g<CR>",
            "Vjd",
            "u",
            "<C-v>jI|<Esc>",
            "rX",
            "A<CR><BS>z<Esc>",
            "ddu<C-r>u",
        ];
        let mut seed = 99u64;
        for round in 0..120 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let op = ops[((seed >> 33) % ops.len() as u64) as usize];
            s.keys(op);
            if round % 3 == 0 {
                s.in_step();
            }
        }
        s.in_step();
        // Reading the file again sends all of it.
        s.keys(":w<CR>");
        fs::write(s.dir.join("main.rs"), "fn changed() {}\n").unwrap();
        s.keys(":e!<CR>");
        s.in_step();
        assert_eq!(mirror(&s.ed).unwrap(), "fn changed() {}\n");
    }
}

#[test]
fn diagnostics_marks_and_jumps() {
    let Some(mut s) = Session::start("diag", "fn a() {\n    bad;\n    meh;\n}\n", "utf-16") else {
        return;
    };
    s.wait("diagnostics", |ed| real_diagnostics(ed).len() == 2);
    let d = real_diagnostics(&s.ed);
    assert_eq!((d[0].severity, d[0].message.as_str()), (1, "bad is an error"));
    assert_eq!(s.ed.doc.text.slice(d[0].start..d[0].end).to_string(), "bad");
    assert_eq!(d[1].severity, 2);

    s.action("diagnostic.next");
    assert_eq!((s.ed.line(), s.ed.col()), (1, 4));
    assert!(s.ed.message.as_ref().unwrap().text.contains("bad is an error"));
    s.action("diagnostic.next");
    assert_eq!(s.ed.line(), 2);
    s.action("diagnostic.prev");
    assert_eq!(s.ed.line(), 1);

    s.action("diagnostic.float");
    let text = popup_text(&s.ed);
    assert!(text.contains("bad is an error") && text.contains("[fake F1]"), "{text}");
    // Any key closes it; Esc is used up doing so.
    s.keys("<Esc>");
    assert!(s.ed.ide.popup.is_none());

    // Marks move with edits before the server reports again.
    s.ed.type_keys("ggOx<Esc>");
    let d = real_diagnostics(&s.ed);
    assert_eq!(s.ed.doc.text.slice(d[0].start..d[0].end).to_string(), "bad");
    s.keys("jjdd");
    s.wait("the error to go", |ed| real_diagnostics(ed).len() == 1);
}

#[test]
fn definition_hover_and_jump_back() {
    let Some(mut s) = Session::start("goto", TEXT, "utf-8") else {
        return;
    };
    s.keys("5G^");
    assert_eq!(s.ed.line(), 4);
    s.action("lsp.definition");
    s.wait("the jump", |ed| ed.line() == 0);
    assert_eq!(s.ed.col(), 3);
    s.keys("<C-o>");
    assert_eq!(s.ed.line(), 4);

    s.action("lsp.hover");
    s.wait("hover", |ed| ed.ide.popup.is_some());
    assert_eq!(popup_text(&s.ed), "fn target()\n\nDocs for target.");
    s.keys("j");
    assert!(s.ed.ide.popup.is_none(), "a key closes hover and still moves");
    assert_eq!(s.ed.line(), 5);

    // To another file, keeping this one's changes, and back.
    s.keys("Oother<Esc>");
    s.action("lsp.definition");
    s.wait("the other file", |ed| {
        ed.doc.path.as_ref().unwrap().ends_with("another.rs")
    });
    assert_eq!(s.ed.col(), 3);
    s.keys("<C-o>");
    assert!(s.ed.doc.path.as_ref().unwrap().ends_with("main.rs"));
    assert!(
        s.ed.doc.text.to_string().contains("other\n"),
        "changes kept in the background"
    );
}

#[test]
fn completion_menu() {
    let Some(mut s) = Session::start("complete", "fn main() {\n    \n}\n", "utf-16") else {
        return;
    };
    s.keys(":set et<CR>jAal");
    s.wait("completions", |ed| {
        ed.ide
            .completion
            .as_ref()
            .is_some_and(|m| m.items.iter().any(|i| i.label == "alphabet"))
    });
    let m = s.ed.ide.completion.as_ref().unwrap();
    let labels: Vec<&str> = m.shown.iter().map(|i| m.items[*i].label.as_str()).collect();
    assert_eq!(labels[..2], ["alpha", "alphabet"]);
    // Tab moves, Enter takes it; its import goes in at the top.
    s.keys("<Tab><CR>");
    assert!(s.ed.ide.completion.is_none());
    assert_eq!(s.ed.doc.text.to_string(), "use letters;\nfn main() {\n    alphabet\n}");
    assert_eq!((s.ed.line(), s.ed.col()), (2, 12));
    s.keys(";<Esc>");
    s.in_step();

    // A server edit replaces the whole word, even the part after the cursor.
    s.keys("otail<Esc>^i");
    s.keys("be");
    s.wait("the server's items", |ed| {
        ed.ide
            .completion
            .as_ref()
            .is_some_and(|m| m.items.iter().any(|i| i.label == "beta"))
    });
    let m = s.ed.ide.completion.as_ref().unwrap();
    assert_eq!(m.items[m.shown[0]].label, "beta");
    s.keys("<CR><Esc>");
    assert_eq!(s.ed.doc.text.line(3).to_string(), "    beta_value\n");
    s.in_step();

    // Ctrl-e hides; Enter is a newline again.
    s.keys("oal");
    s.wait("the server's items", |ed| {
        ed.ide
            .completion
            .as_ref()
            .is_some_and(|m| m.items.iter().any(|i| i.label == "alpha"))
    });
    s.keys("<C-e><CR>x<Esc>");
    assert_eq!(s.ed.doc.text.line(4).to_string(), "    al\n");

    // `.` repeats an accepted completion as typed text.
    s.keys("oal");
    s.wait("the server's items", |ed| {
        ed.ide
            .completion
            .as_ref()
            .is_some_and(|m| m.items.iter().any(|i| i.label == "alpha"))
    });
    s.keys("<CR><Esc>j.");
    let text = s.ed.doc.text.to_string();
    assert_eq!(text.matches("alpha").count(), 3, "{text}");
    assert_eq!(s.ed.mode, Mode::Normal);
    s.in_step();
}

#[test]
fn buffer_words_without_a_server() {
    let dir = scratch("words");
    fs::write(dir.join("notes.txt"), "elephant elegant\n").unwrap();
    let mut ed = Editor::new(Document::open(&dir.join("notes.txt"), None).unwrap());
    ed.type_keys("Gonew ele");
    let m = ed.ide.completion.as_ref().expect("menu");
    let labels: Vec<&str> = m.shown.iter().map(|i| m.items[*i].label.as_str()).collect();
    assert_eq!(labels, ["elegant", "elephant"]);
    ed.type_keys("<S-Tab><CR>");
    assert_eq!(ed.doc.text.line(1).to_string(), "new elephant");
    // Paths complete after a slash.
    fs::create_dir_all(dir.join("sub")).unwrap();
    fs::write(dir.join("sub/file.md"), "").unwrap();
    ed.type_keys(&format!(" {}/sub/fi", dir.display()));
    let m = ed.ide.completion.as_ref().expect("menu");
    assert_eq!(m.items[m.shown[0]].label, "file.md");
    ed.type_keys("<CR><Esc>");
    assert!(ed.doc.text.to_string().ends_with("/sub/file.md"));
}

#[test]
fn format_rename_actions_references_signature() {
    let Some(mut s) = Session::start(
        "edits",
        "fn f(a: i32, b: i32) {}   \nfn g() {  \n    f(1, 2)\n}\n",
        "utf-16",
    ) else {
        return;
    };
    s.keys("jj$");
    s.action("lsp.format");
    s.wait("formatting", |ed| !ed.doc.text.to_string().contains("   \n"));
    assert_eq!(
        s.ed.doc.text.to_string(),
        "fn f(a: i32, b: i32) {}\nfn g() {\n    f(1, 2)\n}"
    );
    assert_eq!(s.ed.line(), 2, "the cursor stays on its line");
    s.keys("u");
    assert!(s.ed.doc.text.to_string().contains("{}   \n"), "one undo step");
    s.keys("<C-r>");
    s.in_step();

    // Rename every `f`.
    s.keys("gg4|");
    s.keys(":rename call<CR>");
    s.wait("the rename", |ed| ed.doc.text.to_string().contains("call(1, 2)"));
    assert!(s.ed.doc.text.to_string().starts_with("fn call(a"));
    s.in_step();

    // References: a list; Enter goes to the one chosen.
    s.keys("gg6|");
    s.action("lsp.references");
    s.wait("references", |ed| ed.ide.menu.is_some());
    assert_eq!(s.ed.ide.menu.as_ref().unwrap().items.len(), 2);
    s.keys("j<CR>");
    assert!(s.ed.ide.menu.is_none());
    assert_eq!((s.ed.line(), s.ed.col()), (2, 4));

    // Code actions: chosen from a list, applied as an edit.
    s.action("lsp.code_action");
    s.wait("code actions", |ed| ed.ide.menu.is_some());
    s.keys("<CR>");
    assert_eq!(s.ed.doc.text.line(2).to_string(), "    call(1, 2);\n");
    s.in_step();

    // Signature help while typing arguments, the active one marked.
    s.keys("o    f(1");
    s.wait("signature help", |ed| {
        ed.ide.popup.as_ref().is_some_and(|p| p.kind == PopupKind::Signature)
    });
    let active = |ed: &Editor| -> String {
        let p = ed.ide.popup.as_ref().unwrap();
        let hot = ed
            .theme
            .base
            .patch(ed.theme.ui("popup"))
            .patch(ed.theme.ui("signature.active"));
        p.lines[0]
            .iter()
            .filter(|(_, st)| *st == hot)
            .map(|(t, _)| t.clone())
            .collect()
    };
    assert_eq!(popup_text(&s.ed).lines().next(), Some("f(a: i32, b: i32)"));
    assert_eq!(active(&s.ed), "a: i32");
    s.keys(", ");
    s.wait("the second argument", |ed| active(ed) == "b: i32");
    s.keys("2)");
    s.wait("signature help to close", |ed| ed.ide.popup.is_none());
    s.keys("<Esc>");
}

#[test]
fn restart_and_info() {
    let Some(mut s) = Session::start("restart", TEXT, "utf-16") else {
        return;
    };
    s.keys(":lsp<CR>");
    assert!(
        s.ed.message
            .as_ref()
            .unwrap()
            .text
            .contains("python3 (rust) running, utf-16")
    );
    s.keys(":lsp restart<CR>");
    s.wait("the server to come back", |ed| ed.doc.lsp_encoding.is_some());
    s.keys("x");
    s.in_step();
    s.keys(":lsp stop<CR>");
    assert!(s.ed.ide.server.is_none());
    s.action("lsp.hover");
    assert!(s.ed.message.as_ref().unwrap().text.contains("no language server"));
}

#[test]
fn problems_in_files_that_are_not_open() {
    let Some(mut s) = Session::start("problems", "meh\nbreak_other bad\n", "utf-16") else {
        return;
    };
    let other = fs::canonicalize(&s.dir).unwrap().join("another.rs");
    let raw = s.dir.join("another.rs");
    s.wait("the other file's problem", |ed| {
        !ed.ide.problems.get(&raw).is_empty() || !ed.ide.problems.get(&other).is_empty()
    });
    // An edit not yet answered still moves this file's.
    s.ed.type_keys("Onew<Esc>");
    s.action("diagnostic.list");
    let menu = s.ed.ide.menu.as_ref().expect("a list");
    assert_eq!(menu.title, "Problems (3)");
    let labels: Vec<&str> = menu.items.iter().map(|(l, _)| l.as_str()).collect();
    assert!(
        labels[0].starts_with("E ") && labels[0].ends_with("another.rs:1 other is broken"),
        "{labels:?}"
    );
    assert!(labels[1].ends_with("main.rs:3 bad is an error"), "{labels:?}");
    assert!(
        labels[2].starts_with("W ") && labels[2].ends_with("main.rs:2 meh is a warning"),
        "{labels:?}"
    );
    // Typing filters; Enter goes there, and the problem shows at once.
    s.ed.type_keys("broken<CR>");
    assert!(s.ed.doc.path.as_ref().unwrap().ends_with("another.rs"));
    assert_eq!(s.ed.cursor, 3);
    assert_eq!(s.ed.doc.diagnostics.iter().filter(|d| d.severity == 1).count(), 1);

    s.ed.run_ex("lsp stop");
    s.action("diagnostic.list");
    assert_eq!(s.ed.message.as_ref().unwrap().text, "no problems");
}

#[test]
fn type_definition_and_implementation() {
    let text = "struct Foo;\nimpl Foo {}\nimpl Foo {}\nfn f(x: Foo) {}\n";
    let Some(mut s) = Session::start("typedef", text, "utf-8") else {
        return;
    };
    s.keys("G0fF");
    s.action("lsp.type_definition");
    s.wait("the jump", |ed| ed.cursor == 7);
    s.action("lsp.implementation");
    s.wait("the list", |ed| ed.ide.menu.is_some());
    assert_eq!(s.ed.ide.menu.as_ref().unwrap().title, "Implementations (2)");
    s.ed.type_keys("j<CR>");
    assert_eq!(s.ed.line(), 2);
}

#[test]
fn definition_in_another_window() {
    let text = "fn there() {}\n\nfn main() { there(); other(); }\n";
    let Some(mut s) = Session::start("beside", text, "utf-8") else {
        return;
    };
    s.keys("jjft");
    let from = s.ed.cursor;
    s.action("lsp.definition_beside");
    s.wait("the split", |ed| ed.windows.count() == 2);
    // The cursor stays; the new window is at the definition.
    assert_eq!((s.ed.windows.focused(), s.ed.cursor), (0, from));
    let (id, _) = s.ed.windows.others().next().unwrap();
    assert_eq!(s.ed.doc.places[&id].0, 3);
    // Again, for one in another file: the same window is used.
    s.keys("fo");
    s.action("lsp.definition_beside");
    s.wait("the other file", |ed| {
        ed.windows.others().next().is_some_and(|(_, d)| d != ed.doc.id)
    });
    assert_eq!((s.ed.windows.count(), s.ed.windows.focused()), (2, 0));
    s.action("window.right");
    assert!(s.ed.doc.path.as_ref().unwrap().ends_with("another.rs"));
}

/// `:wa` tells the server about files in the background too, and formats them.
#[test]
fn saving_every_file() {
    let Some(mut s) = Session::start("save-all", "fn main() {}\n", "utf-16") else {
        return;
    };
    // A formatter for the language, run on save.
    let languages = fs::read_to_string(s.dir.join("languages.toml")).unwrap()
        + "formatter = { command = \"sed\", args = [\"s/  */ /g\"] }\nformat_on_save = true\n";
    fs::write(s.dir.join("languages.toml"), languages).unwrap();
    let cfg = mmte::config::Config::load(&s.dir);
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
    s.ed.apply_config(&cfg);

    s.keys("GA  // a<Esc>");
    let other = s.dir.join("another.rs");
    s.ed.run_ex(&format!("e {}", other.display()));
    s.wait("the server to open the other file", |ed| ed.doc.lsp_encoding.is_some());
    s.keys("A  // b<Esc>");
    s.ed.run_ex("wa");
    assert_eq!(fs::read_to_string(&other).unwrap(), "fn other() {} // b\n");
    let main = fs::read_to_string(s.dir.join("main.rs")).unwrap();
    assert_eq!(main, "fn main() {} // a\n");
    let log = s.dir.join("logs/rust.log");
    s.wait("both saves", |_| {
        let log = fs::read_to_string(&log).unwrap_or_default();
        log.contains("saved main.rs") && log.contains("saved another.rs")
    });
    // The server saw the formatter's change to the file in the background.
    s.ed.run_ex(&format!("e {}", s.dir.join("main.rs").display()));
    s.in_step();
}

/// Text typed between asking for a rename and the answer moves what the answer
/// is about: nothing is changed, rather than the wrong places.
#[test]
fn a_stale_rename_is_refused() {
    let Some(mut s) = Session::start("stale", "fn f() {}\nfn g() { f() }\n", "utf-16") else {
        return;
    };
    s.keys("4|:rename call<CR>");
    // Typed before the answer is read.
    s.keys("Oabcdef<Esc>");
    let typed = "abcdef\nfn f() {}\nfn g() { f() }";
    s.wait("the answer", |ed| ed.message.is_some() || ed.doc.text != typed);
    assert_eq!(s.ed.doc.text.to_string(), typed);
    let m = s.ed.message.as_ref().unwrap();
    assert!(m.error && m.text.contains("changed since"), "{}", m.text);
    // Asked again, it works.
    s.keys("j4|:rename call<CR>");
    s.wait("the rename", |ed| ed.doc.text.to_string().contains("g() { call() }"));
    s.in_step();
}

/// A code action chosen after the text changed is refused too.
#[test]
fn a_stale_code_action_is_refused() {
    let Some(mut s) = Session::start("stale-action", "fn f() {}\nlet x = 1\n", "utf-16") else {
        return;
    };
    s.keys("j");
    s.action("lsp.code_action");
    s.wait("code actions", |ed| ed.ide.menu.is_some());
    // As reading a file changed on disk does, with the list open.
    s.ed.doc.insert(0, "// new\n");
    s.keys("<CR>");
    assert_eq!(s.ed.doc.text.to_string(), "// new\nfn f() {}\nlet x = 1");
    let m = s.ed.message.as_ref().unwrap();
    assert!(m.error && m.text.contains("changed since"), "{}", m.text);
}

impl Session {
    /// The server asks for `edit`; returns what mmte says about it.
    fn server_edits(&mut self, edit: serde_json::Value) -> String {
        self.ed.message = None;
        self.ed.handle_lsp(Incoming::Message {
            server: 0,
            msg: serde_json::json!({"id": 900, "method": "workspace/applyEdit", "params": {"edit": edit}}),
        });
        self.ed.message.as_ref().map(|m| m.text.clone()).unwrap_or_default()
    }

    /// A `TextDocumentEdit` that puts `text` at the start of `file`.
    fn at_start(&self, file: &str, version: Option<i64>, text: &str) -> serde_json::Value {
        let start = serde_json::json!({"line": 0, "character": 0});
        serde_json::json!({
            "textDocument": {"uri": mmte::lsp::path_to_uri(&self.dir.join(file)), "version": version},
            "edits": [{"range": {"start": start, "end": start}, "newText": text}],
        })
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.dir.join(file)).unwrap()
    }
}

#[test]
fn workspace_edits_are_all_or_nothing() {
    use serde_json::json;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let Some(mut s) = Session::start("all-or-nothing", "fn main() {}\n", "utf-16") else {
        return;
    };
    let main = "fn main() {}";
    let other = "fn other() {}\n";

    // The last file isn't there: those before it stay as they are.
    let changes = [
        s.at_start("main.rs", None, "A"),
        s.at_start("another.rs", None, "B"),
        s.at_start("missing.rs", None, "C"),
    ];
    let said = s.server_edits(json!({"documentChanges": changes}));
    assert!(said.contains("missing.rs"), "{said}");
    assert_eq!(
        (s.ed.doc.text.to_string().as_str(), s.read("another.rs").as_str()),
        (main, other)
    );

    // The last one can't be written: the one before it gets its text back.
    let locked = s.dir.join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::write(locked.join("l.rs"), "locked\n").unwrap();
    let mode = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
    mode(&locked.join("l.rs"), 0o444);
    mode(&locked, 0o555);
    let changes = [
        s.at_start("main.rs", None, "A"),
        s.at_start("another.rs", None, "B"),
        s.at_start("locked/l.rs", None, "C"),
    ];
    let said = s.server_edits(json!({"documentChanges": changes}));
    mode(&locked, 0o755);
    assert!(said.contains("l.rs") && said.contains("nothing was changed"), "{said}");
    assert_eq!(
        (s.ed.doc.text.to_string().as_str(), s.read("another.rs").as_str()),
        (main, other)
    );

    // An old version of an open file.
    let said = s.server_edits(json!({"documentChanges": [
        s.at_start("another.rs", None, "B"),
        s.at_start("main.rs", Some(-1), "A"),
    ]}));
    assert!(said.contains("changed since"), "{said}");
    assert_eq!(
        (s.ed.doc.text.to_string().as_str(), s.read("another.rs").as_str()),
        (main, other)
    );

    // It works: the file on disk is replaced whole, and what mmte can't do is said.
    let ino = |s: &Session| fs::metadata(s.dir.join("another.rs")).unwrap().ino();
    let before = ino(&s);
    let said = s.server_edits(json!({"documentChanges": [
        {"kind": "create", "uri": "file:///nowhere"},
        s.at_start("main.rs", Some(0), "A"),
        s.at_start("another.rs", None, "B"),
    ]}));
    assert!(said.starts_with("left out 1 file operation:"), "{said}");
    assert_eq!(s.ed.doc.text.to_string(), "Afn main() {}");
    assert_eq!(s.read("another.rs"), "Bfn other() {}\n");
    assert_ne!(ino(&s), before, "a new file renamed over it");
    s.in_step();

    // A CRLF file keeps its line endings.
    fs::write(s.dir.join("another.rs"), "a\r\nb\r\n").unwrap();
    s.server_edits(json!({"documentChanges": [s.at_start("another.rs", None, "x\n")]}));
    assert_eq!(s.read("another.rs"), "x\r\na\r\nb\r\n");
}

/// A server isn't told that all of its edit was made when a rename was left out.
#[test]
fn a_partly_made_edit_is_not_applied() {
    use serde_json::json;
    let Some(mut s) = Session::start("partly", "fn main() {}\n", "utf-16") else {
        return;
    };
    let log = s.dir.join("logs/rust.log");
    let answer = |s: &mut Session| {
        let mut last = serde_json::Value::Null;
        let until = Instant::now() + Duration::from_secs(10);
        while last.is_null() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
            let text = fs::read_to_string(&log).unwrap_or_default();
            let line = text.lines().rfind(|l| l.starts_with("answer "));
            last = line.map_or(last, |l| {
                serde_json::from_str(&l["answer ".len()..]).unwrap_or_default()
            });
        }
        s.ed.message = None;
        last
    };
    let rename = json!({"kind": "rename", "oldUri": "file:///old", "newUri": "file:///new"});
    s.server_edits(json!({"documentChanges": [s.at_start("main.rs", None, "A"), rename]}));
    let got = answer(&mut s);
    assert_eq!(got["applied"], false, "{got}");
    let why = got["failureReason"].as_str().unwrap_or_default();
    assert!(why.starts_with("left out 1 file operation:"), "{got}");
    assert_eq!(s.ed.doc.text.to_string(), "Afn main() {}");
}

/// The open picker's rows: label and detail.
fn menu_rows(ed: &Editor) -> Vec<String> {
    let m = ed.ide.menu.as_ref().expect("a menu");
    m.shown
        .iter()
        .map(|(i, _)| format!("{} | {}", m.items[*i].0, m.items[*i].1))
        .collect()
}

#[test]
fn symbols_in_the_file() {
    let text = "struct Dog;\n    fn bark() {}\n    fn béep() {}\n";
    let Some(mut s) = Session::start("symbols", text, "utf-16") else {
        return;
    };
    s.action("lsp.symbols");
    s.wait("the symbols", |ed| ed.ide.menu.is_some());
    assert_eq!(
        menu_rows(&s.ed),
        ["Dog | struct  :1", "bark | fn in Dog  :2", "béep | fn in Dog  :3"]
    );
    s.keys("bép");
    assert_eq!(menu_rows(&s.ed), ["béep | fn in Dog  :3"]);
    s.keys("<CR>");
    assert_eq!((s.ed.line(), s.ed.col()), (2, 7));
    s.keys("<C-o>");
    assert_eq!(s.ed.line(), 0);
}

#[test]
fn symbols_in_the_project() {
    let Some(mut s) = Session::start("project-symbols", TEXT, "utf-16") else {
        return;
    };
    let other = s.dir.join("another.rs");
    s.ed.run_ex(&format!("e {}", other.display()));
    s.in_step();
    s.action("lsp.project_symbols");
    s.wait("all symbols", |ed| menu_rows(ed).len() == 3);
    s.keys("targ");
    s.ed.send_picker_query(true);
    s.wait("one symbol", |ed| menu_rows(ed).len() == 1);
    let row = menu_rows(&s.ed).remove(0);
    assert!(row.starts_with("target | fn  ") && row.ends_with("main.rs:1"), "{row}");

    // The answer to `slow` comes after the one to `main`, and is dropped.
    s.keys("<C-u>slow");
    s.ed.send_picker_query(true);
    s.keys("<C-u>main");
    s.ed.send_picker_query(true);
    s.wait("the later query's", |ed| menu_rows(ed)[0].starts_with("main"));
    for _ in 0..5 {
        if let Ok(m) = s.rx.recv_timeout(Duration::from_millis(50)) {
            s.ed.handle_lsp(m);
        }
    }
    assert_eq!(menu_rows(&s.ed).len(), 1);
    s.keys("<CR>");
    assert!(s.ed.doc.path.as_ref().unwrap().ends_with("main.rs"));
    assert_eq!((s.ed.line(), s.ed.col()), (2, 3));
}

#[test]
fn no_symbols_from_a_server_without_them() {
    let Some(mut s) = Session::start("no-symbols", TEXT, "utf-8") else {
        return;
    };
    for (action, what) in [("lsp.symbols", "symbols"), ("lsp.project_symbols", "project symbols")] {
        s.action(action);
        let m = s.ed.message.as_ref().unwrap();
        assert!(
            m.error && m.text.ends_with(&format!("doesn't offer {what}")),
            "{}",
            m.text
        );
        assert!(s.ed.ide.menu.is_none());
    }
}

#[test]
fn a_renamed_file_is_opened_again() {
    let Some(mut s) = Session::start("renamed", "fn bad() {}\n", "utf-16") else {
        return;
    };
    s.in_step();
    s.keys("ix<Esc>");
    let dir = s.dir.display().to_string();
    s.ed.run_ex(&format!("Rename {dir}/main.rs {dir}/new.rs"));
    assert!(s.ed.doc.diagnostics.is_empty());
    s.in_step();
    s.keys("ofn more() {}<Esc>");
    s.in_step();
    assert!(s.ed.doc.path.as_ref().unwrap().ends_with("new.rs"));
    let log = fs::read_to_string(s.dir.join("logs/rust.log")).unwrap();
    assert_eq!(log.matches("closed main.rs").count(), 1, "{log}");
}

#[test]
fn another_servers_exit_changes_nothing_here() {
    let Some(mut s) = Session::start("two-servers", "fn a() {}\n", "utf-8") else {
        return;
    };
    let fake = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_lsp.py");
    let one = |lang: &str| {
        format!(
            "[[language]]\nname = \"{lang}\"\nserver = {{ command = \"python3\", args = [\"-I\", \"{fake}\", \"utf-8\", \"{lang}\"] }}\n"
        )
    };
    fs::write(s.dir.join("languages.toml"), one("rust") + &one("lua")).unwrap();
    s.ed.apply_config(&mmte::config::Config::load(&s.dir));
    s.in_step();
    let rust = s.ed.ide.server.unwrap();
    fs::write(s.dir.join("b.lua"), "local b = 1\n").unwrap();
    s.keys(&format!(":e {}<CR>", s.dir.join("b.lua").display()));
    s.in_step();
    assert_ne!(s.ed.ide.server, Some(rust));
    s.ed.handle_lsp(mmte::lsp::Incoming::Exited { server: rust });
    s.keys("x");
    s.in_step();
    assert_eq!(mirror(&s.ed).unwrap(), "ocal b = 1\n");
}

fn offers(ed: &Editor, label: &str) -> bool {
    let m = ed.ide.completion.as_ref();
    m.is_some_and(|m| m.items.iter().any(|i| i.label == label))
}

#[test]
fn an_import_that_comes_later() {
    let Some(mut s) = Session::start("resolve", "fn main() {\n    \n}\n", "utf-8") else {
        return;
    };
    s.keys(":set et<CR>jAla");
    s.wait("completions", |ed| offers(ed, "lazy"));
    // What is typed before the answer comes stays, and the cursor with it.
    s.keys("<CR>();");
    s.wait("the import", |ed| ed.doc.text.to_string().starts_with("use lazy;"));
    assert_eq!(s.ed.doc.text.to_string(), "use lazy;\nfn main() {\n    lazy();\n}");
    assert_eq!((s.ed.line(), s.ed.col()), (2, 11));
    s.keys("x<Esc>");
    s.in_step();
    // One step, as it was one insert.
    s.keys("u");
    assert_eq!(s.ed.doc.text.to_string(), "fn main() {\n    \n}");
    s.in_step();
}

#[test]
fn an_import_is_left_out_when_the_text_above_changed() {
    let Some(mut s) = Session::start("resolve-late", "// top\nfn main() {\n    \n}\n", "utf-8") else {
        return;
    };
    s.keys(":set et<CR>jjAla");
    s.wait("completions", |ed| offers(ed, "lazy"));
    s.keys("<CR><Esc>");
    s.ed.doc.remove(0, 1);
    s.wait("the answer", |ed| ed.message.as_ref().is_some_and(|m| m.error));
    let said = &s.ed.message.as_ref().unwrap().text;
    assert!(said.starts_with("the import wasn't added"), "{said}");
    assert_eq!(s.ed.doc.text.to_string(), "/ top\nfn main() {\n    lazy\n}");
}

#[test]
fn renaming_a_file_updates_what_names_it() {
    let Some(mut s) = Session::start("rename-file", "mod another;\nfn main() {}\n", "utf-8") else {
        return;
    };
    s.in_step();
    let dir = s.dir.display().to_string();
    s.ed.run_ex(&format!("Rename {dir}/another.rs {dir}/other.rs"));
    assert!(s.dir.join("another.rs").exists(), "not before the server has answered");
    s.wait("the rename", |ed| ed.doc.text.to_string().starts_with("mod other;"));
    assert!(s.dir.join("other.rs").exists() && !s.dir.join("another.rs").exists());
    let said = &s.ed.message.as_ref().unwrap().text;
    assert!(said.ends_with("other.rs; updated 1 place (:wa saves them)"), "{said}");
    s.in_step();

    // Without an answer the file is renamed all the same, a little later.
    s.ed.run_ex(&format!("Rename {dir}/other.rs {dir}/never.rs"));
    s.ed.run_ex(&format!("Rename {dir}/Cargo.toml {dir}/x.toml"));
    assert_eq!(s.ed.message.as_ref().unwrap().text, "still renaming another file");
    let until = Instant::now() + Duration::from_secs(10);
    while !s.dir.join("never.rs").exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
        s.ed.on_timeout();
    }
    assert!(s.dir.join("never.rs").exists());
    let m = s.ed.message.as_ref().unwrap();
    assert!(m.error && m.text.contains("took too long"), "{}", m.text);
    // A file of another language is no concern of this server.
    s.ed.run_ex(&format!("Rename {dir}/Cargo.toml {dir}/x.toml"));
    assert!(s.dir.join("x.toml").exists());
}

/// An editor on a new file, with a plugin on that offers servers in `<dir>/servers`.
fn with_offers(name: &str, file: &str, languages: &str) -> Option<Session> {
    if !have_python() {
        eprintln!("skipping: python3 not found");
        return None;
    }
    let dir = scratch(name);
    let folder = dir.join("servers");
    fs::create_dir_all(&folder).unwrap();
    let config = format!("plugins = [\"servers\"]\n[plugin.servers]\nfolder = {folder:?}\n");
    fs::write(dir.join("config.toml"), config).unwrap();
    fs::write(dir.join("languages.toml"), languages).unwrap();
    fs::write(dir.join(file), "a = 1\n").unwrap();
    let cfg = mmte::config::Config::load_with(&dir, &[&servers::PLUGIN]);
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
    let mut ed = Editor::new(Document::open(&dir.join(file), None).unwrap());
    ed.plugins = mmte::plugins::Plugins::new(&[&servers::PLUGIN]);
    ed.regs.use_clipboard = false;
    let (tx, rx) = mpsc::channel();
    ed.lsp.set_notify(Arc::new(move |m| drop(tx.send(m))));
    ed.lsp.log_dir = Some(dir.join("logs"));
    ed.apply_config(&cfg);
    Some(Session { ed, rx, dir })
}

/// Installs the stand-in server as `command`, one that takes only whole documents.
fn install(dir: &Path, command: &str) {
    use std::os::unix::fs::PermissionsExt;
    let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_lsp.py");
    let path = dir.join("servers").join(command);
    let part = path.with_extension("part");
    fs::write(
        &part,
        format!("#!/bin/sh\nexec python3 -I '{}' utf-16 whole\n", fake.display()),
    )
    .unwrap();
    fs::set_permissions(&part, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(part, path).unwrap();
}

fn said(s: &Session) -> &str {
    s.ed.message.as_ref().map_or("", |m| m.text.as_str())
}

#[test]
fn an_offered_server_starts_once_installed() {
    let Some(mut s) = with_offers("offered", "a.toml", "") else {
        return;
    };
    let hint = "no language server for toml: get mmte-test-first";
    assert_eq!(said(&s), hint);
    // Once is enough, unless something is asked of it.
    s.ed.message = None;
    s.ed.attach_language();
    assert_eq!(said(&s), "");
    s.action("lsp.hover");
    assert_eq!(said(&s), hint);
    s.keys(":lsp<CR>");
    assert_eq!(said(&s), hint);
    s.ed.lsp_look_again();
    assert!(s.ed.ide.server.is_none());

    // Any of them will do.
    install(&s.dir, "mmte-test-second");
    s.ed.lsp_look_again();
    s.wait("the server to open the file", |ed| ed.doc.lsp_encoding.is_some());
    s.keys("ohello = \"é\"<Esc>");
    s.in_step();
    s.keys("ggdd");
    s.in_step();

    // Stopped is stopped.
    s.keys(":lsp stop<CR>");
    s.ed.lsp_look_again();
    assert!(s.ed.ide.server.is_none());
}

#[test]
fn languages_toml_comes_before_offers() {
    let own = "[[language]]\nname = \"toml\"\nserver = \"mmte-no-such-server\"\n";
    let Some(mut s) = with_offers("offered-own", "a.toml", own) else {
        return;
    };
    install(&s.dir, "mmte-test-first");
    s.ed.lsp.restart();
    s.ed.attach_language();
    assert!(s.ed.ide.server.is_none());
    assert!(said(&s).contains("mmte-no-such-server: not found"), "{}", said(&s));
}

#[test]
fn one_server_for_several_languages() {
    let Some(mut s) = with_offers("offered-shared", "a.c", "") else {
        return;
    };
    install(&s.dir, "mmte-test-c");
    s.ed.lsp_look_again();
    s.wait("the server to open the file", |ed| ed.doc.lsp_encoding.is_some());
    fs::write(s.dir.join("b.cpp"), "int b;\n").unwrap();
    let other = s.dir.join("b.cpp").display().to_string();
    s.ed.run_ex(&format!("edit {other}"));
    s.wait("the other file to open", |ed| ed.doc.lsp_encoding.is_some());
    assert_eq!(s.ed.lsp.running().count(), 1);
}

#[test]
fn a_language_only_a_plugin_knows() {
    let Some(mut s) = with_offers("offered-new", "a.svelte", "") else {
        return;
    };
    install(&s.dir, "mmte-test-new");
    s.ed.lsp_look_again();
    s.wait("the server to open the file", |ed| ed.doc.lsp_encoding.is_some());
    assert_eq!(s.ed.language.as_deref(), Some("svelte"));
}
