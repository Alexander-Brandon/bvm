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
    fs::create_dir_all(dir.join(".git")).unwrap();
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
        ed.lsp.trust.grant(&dir).unwrap();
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
    ed.lsp.trust.grant(&dir).unwrap();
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

#[cfg(unix)]
fn script(dir: &Path, command: &str, contents: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("servers").join(command);
    fs::write(&path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
#[test]
fn non_executable_offer_does_not_shadow_next_server() {
    let Some(mut s) = with_offers("non-executable", "a.toml", "") else {
        return;
    };
    script(&s.dir, "mmte-test-first", "#!/bin/sh\nexit 1\n", 0o644);
    install(&s.dir, "mmte-test-second");
    s.ed.lsp_look_again();
    s.wait("second server to open", |ed| ed.doc.lsp_encoding.is_some());
    assert_eq!(s.ed.lsp.running().next().unwrap().name, "mmte-test-second");
}

#[cfg(unix)]
#[test]
fn early_exit_falls_back_once_and_does_not_respawn() {
    let Some(mut s) = with_offers("early-exit", "a.toml", "") else {
        return;
    };
    script(&s.dir, "mmte-test-first", "#!/bin/sh\nexit 1\n", 0o755);
    install(&s.dir, "mmte-test-second");
    s.ed.lsp_look_again();
    s.wait("fallback to open", |ed| ed.doc.lsp_encoding.is_some());
    assert_eq!(s.ed.lsp.running().next().unwrap().name, "mmte-test-second");
    assert_eq!(s.ed.lsp.servers.len(), 2);
    for _ in 0..5 {
        s.ed.lsp_look_again();
    }
    assert_eq!(s.ed.lsp.servers.len(), 2);
}

#[cfg(unix)]
#[test]
fn successful_installer_recovers_broken_offer_without_restart() {
    let Some(mut s) = with_offers("installer-recovery", "a.toml", "") else {
        return;
    };
    script(&s.dir, "mmte-test-first", "#!/bin/sh\nexit 1\n", 0o755);
    install(&s.dir, "replacement");
    s.ed.lsp_look_again();
    s.wait("broken server exit", |ed| ed.ide.server.is_none());
    assert!(s.ed.ide.server_failed);
    for _ in 0..5 {
        s.ed.lsp_look_again();
    }
    assert_eq!(s.ed.lsp.servers.len(), 1);
    s.ed.run_ex("TestInstall fail");
    let until = Instant::now() + Duration::from_secs(3);
    while said(&s) != "installer exit 17" && Instant::now() < until {
        s.ed.terminal_tick();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(said(&s), "installer exit 17");
    assert_eq!(s.ed.lsp.servers.len(), 1);
    s.ed.run_ex("TestInstall");
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until && s.ed.ide.server.is_none() {
        s.ed.terminal_tick();
        std::thread::sleep(Duration::from_millis(10));
    }
    s.wait("repaired server to open", |ed| ed.doc.lsp_encoding.is_some());
    assert_eq!(s.ed.lsp.servers.len(), 2);
    // Further ticks do not emit another completion or restart.
    s.ed.message = None;
    for _ in 0..5 {
        s.ed.terminal_tick();
        s.ed.lsp_look_again();
    }
    assert_eq!(s.ed.lsp.servers.len(), 2);
    assert_eq!(said(&s), "");
    s.ed.run_ex("lsp stop");
    s.ed.run_ex("TestInstall");
    let until = Instant::now() + Duration::from_secs(3);
    while said(&s) != "installer exit 0" && Instant::now() < until {
        s.ed.terminal_tick();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(said(&s), "installer exit 0");
    assert!(s.ed.ide.server.is_none(), "install must not undo a deliberate stop");
}

#[cfg(unix)]
#[test]
fn managed_offer_search_is_isolated() {
    use mmte::api::{LanguageServer, ManagedServer};
    use mmte::languages::Languages;
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("managed-prefix");
    let a = dir.join("pyright");
    let b = dir.join("basedpyright");
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    for name in ["mmte-test-pyright", "mmte-test-basedpyright"] {
        let p = b.join(name);
        fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let offer = |command, bin: &Path| ManagedServer {
        server: LanguageServer {
            language: "python",
            command,
            args: &[],
            roots: &[],
            config: None,
            hint: String::new(),
            files: &[],
        },
        bin: Some(bin.to_path_buf()),
        health_args: None,
        named_only: false,
    };
    let mut l = Languages::load(None).unwrap();
    l.offer_managed(vec![
        offer("mmte-test-pyright", &a),
        offer("mmte-test-basedpyright", &b),
    ]);
    let python = l.get("python").unwrap();
    let (cmd, _) = python.server_in(&[]).unwrap();
    assert_eq!(Path::new(&cmd.command), b.join("mmte-test-basedpyright"));
    let p = a.join("mmte-test-pyright");
    fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(Path::new(&python.server_in(&[]).unwrap().0.command), p);
    let _ = fs::remove_dir_all(dir);
}

/// Installs the stand-in server so that [`crash`] can end it.
#[cfg(unix)]
fn install_mortal(dir: &Path, command: &str) {
    let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_lsp.py");
    let pid = dir.join(format!("{command}.pid"));
    let text = format!(
        "#!/bin/sh\necho $$ > '{}'\nexec python3 -I '{}' utf-16 whole\n",
        pid.display(),
        fake.display()
    );
    script(dir, command, &text, 0o755);
}

#[cfg(unix)]
fn crash(s: &mut Session, command: &str) {
    let pid = fs::read_to_string(s.dir.join(format!("{command}.pid"))).unwrap();
    let kill = std::process::Command::new("kill").args(["-9", pid.trim()]).status();
    assert!(kill.unwrap().success());
    s.wait("the crash", |ed| ed.ide.server.is_none());
}

#[cfg(unix)]
#[test]
fn a_server_that_crashed_starts_again_for_the_next_file() {
    let Some(mut s) = with_offers("crashed", "a.toml", "") else {
        return;
    };
    install_mortal(&s.dir, "mmte-test-first");
    // Installed too, but the first one works.
    install(&s.dir, "mmte-test-second");
    s.ed.lsp_look_again();
    s.wait("the server to open the file", |ed| ed.doc.lsp_encoding.is_some());
    crash(&mut s, "mmte-test-first");
    for _ in 0..5 {
        s.ed.lsp_look_again();
    }
    assert!(s.ed.ide.server.is_none(), "not by itself");
    let other = s.dir.join("b.toml");
    fs::write(&other, "b = 1\n").unwrap();
    s.ed.run_ex(&format!("edit {}", other.display()));
    s.wait("the other file to open", |ed| ed.doc.lsp_encoding.is_some());
    let names: Vec<&str> = s.ed.lsp.running().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["mmte-test-first"]);
}

#[cfg(unix)]
#[test]
fn why_a_server_was_passed_over_is_kept() {
    let Some(mut s) = with_offers("passed-over", "a.toml", "") else {
        return;
    };
    script(
        &s.dir,
        "mmte-test-first",
        "#!/bin/sh\necho 'no libfoo' >&2\nexit 1\n",
        0o755,
    );
    install(&s.dir, "mmte-test-second");
    s.ed.lsp_look_again();
    s.wait("the fallback", |ed| ed.ide.server == Some(1));
    assert_eq!(
        said(&s),
        "trying another server, as mmte-test-first failed to start: no libfoo"
    );
    let log = fs::read_to_string(s.dir.join("logs/toml-mmte-test-first.log")).unwrap();
    assert_eq!(log, "no libfoo\n");
}

#[cfg(unix)]
#[test]
fn an_install_outlives_a_change_of_settings() {
    let Some(mut s) = with_offers("install-reload", "a.toml", "") else {
        return;
    };
    script(&s.dir, "mmte-test-first", "#!/bin/sh\nexit 1\n", 0o755);
    s.ed.lsp_look_again();
    s.wait("the broken server to end", |ed| ed.ide.server.is_none());
    install(&s.dir, "replacement");
    s.ed.run_ex("TestInstall");
    let config = s.dir.join("config.toml");
    let changed = fs::read_to_string(&config).unwrap() + "changed = true\n";
    fs::write(config, changed).unwrap();
    s.ed.apply_config(&mmte::config::Config::load_with(&s.dir, &[&servers::PLUGIN]));
    let until = Instant::now() + Duration::from_secs(3);
    while s.ed.ide.server.is_none() && Instant::now() < until {
        s.ed.terminal_tick();
        std::thread::sleep(Duration::from_millis(10));
    }
    s.wait("the repaired server", |ed| ed.doc.lsp_encoding.is_some());
}

#[cfg(unix)]
#[test]
fn languages_toml_finds_what_a_plugin_installs() {
    use mmte::api::{LanguageServer, ManagedServer};
    use mmte::languages::Languages;
    let dir = scratch("named");
    fs::create_dir_all(dir.join("servers")).unwrap();
    for name in ["mmte-test-named", "mmte-test-alias"] {
        script(&dir, name, "#!/bin/sh\nexit 0\n", 0o755);
    }
    let own = "[[language]]\nname = \"python\"\nserver = \"mmte-test-named\"\n\
               [[language]]\nname = \"vue\"\nserver = \"mmte-test-named\"\n\
               [[language]]\nname = \"lua\"\nserver = \"mmte-test-alias\"\n\
               [[language]]\nname = \"toml\"\nformatter = \"mmte-test-alias\"\n\
               [[language]]\nname = \"json\"\nformatter = \"sh\"\n";
    let mut l = Languages::load(Some(own)).unwrap();
    l.offer_managed(vec![ManagedServer {
        server: LanguageServer {
            language: "python",
            command: "mmte-test-named",
            args: &[],
            roots: &[],
            config: None,
            hint: String::new(),
            files: &[],
        },
        bin: Some(dir.join("servers")),
        health_args: None,
        named_only: true,
    }]);
    let found = |name: &str| l.get(name).unwrap().server_in(&[]).unwrap().0.command;
    let installed = dir.join("servers/mmte-test-named").display().to_string();
    assert_eq!(found("python"), installed);
    assert_eq!(found("vue"), installed, "for a language it isn't offered for");
    let alias = dir.join("servers/mmte-test-alias");
    assert_eq!(Path::new(&found("lua")), alias, "one that came with another");
    let formatter = l.get("toml").unwrap().formatter_dirs(&[]);
    assert_eq!(formatter, [dir.join("servers")]);
    let on_path = l.get("json").unwrap().formatter_dirs(&[]);
    assert!(on_path.is_empty(), "PATH comes before plugins' folders");
    assert!(l.get("python").unwrap().offered.is_empty());
    let _ = fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn fallback_spawn_failure_keeps_the_first_log() {
    let Some(mut s) = with_offers("fallback-spawn-fail", "a.toml", "") else {
        return;
    };
    script(
        &s.dir,
        "mmte-test-first",
        "#!/bin/sh\necho 'first failed for reason X' >&2\nexit 1\n",
        0o755,
    );
    script(&s.dir, "mmte-test-second", "#!/no/such/interpreter\n", 0o755);
    s.ed.lsp_look_again();
    s.wait("the broken first server", |ed| ed.ide.server.is_none());
    let log = fs::read_to_string(s.dir.join("logs/toml-mmte-test-first.log")).unwrap();
    assert_eq!(log, "first failed for reason X\n");
}

#[cfg(unix)]
#[test]
fn fallback_keeps_non_utf8_stderr() {
    let Some(mut s) = with_offers("fallback-binary-log", "a.toml", "") else {
        return;
    };
    script(
        &s.dir,
        "mmte-test-first",
        "#!/bin/sh\nprintf '\\377' >&2\nexit 1\n",
        0o755,
    );
    install(&s.dir, "mmte-test-second");
    s.ed.lsp_look_again();
    s.wait("the fallback", |ed| ed.ide.server == Some(1));
    let log = fs::read(s.dir.join("logs/toml-mmte-test-first.log")).unwrap();
    assert_eq!(log, [0xff]);
}

#[cfg(unix)]
#[test]
fn hung_initialize_is_reaped_and_falls_back_once() {
    let Some(mut s) = with_offers(
        "hung-initialize",
        "a.toml",
        "[[language]]\nname = \"toml\"\ninitialize_timeout_ms = 30000\n",
    ) else {
        return;
    };
    let pidfile = s.dir.join("hung.pid");
    script(
        &s.dir,
        "mmte-test-first",
        &format!(
            "#!/bin/sh\necho $$ > {:?}\necho 'still loading' >&2\nexec sleep 45\n",
            pidfile
        ),
        0o755,
    );
    install(&s.dir, "mmte-test-second");
    s.ed.lsp_look_again();
    // Exercise fallback independently of process startup latency. The explicit
    // server test below covers delivery of the real timer event.
    let log = s.dir.join("logs/toml.log");
    s.wait("the hung server's startup diagnostic", |_| {
        fs::read_to_string(&log).unwrap_or_default() == "still loading\n"
    });
    s.ed.handle_lsp(Incoming::InitializeTimeout { server: 0 });
    assert_eq!(s.ed.ide.server, Some(1));
    let status = said(&s);
    assert!(status.contains("initialize timed out after 30000 ms"), "{status}");
    assert!(status.contains("still loading"), "{status}");
    assert_eq!(
        fs::read_to_string(s.dir.join("logs/toml-mmte-test-first.log")).unwrap(),
        "still loading\n"
    );
    let pid = fs::read_to_string(&pidfile).unwrap();
    let pid: i32 = pid.trim().parse().unwrap();
    // The child's PID should not refer to a living process or zombie.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    s.in_step();
    // The old reader may report EOF, or an initialize response already in flight.
    s.ed.handle_lsp(Incoming::Exited { server: 0 });
    s.ed.handle_lsp(Incoming::InitializeTimeout { server: 0 });
    s.ed.handle_lsp(Incoming::Message {
        server: 0,
        msg: serde_json::json!({"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}),
    });
    // A timer already queued when the next server becomes ready is harmless too.
    s.ed.handle_lsp(Incoming::InitializeTimeout { server: 1 });
    assert_eq!(s.ed.ide.server, Some(1));
    assert_eq!(s.ed.lsp.servers.len(), 2);
    for _ in 0..5 {
        s.ed.lsp_look_again();
    }
    s.keys("A# edited<Esc>");
    s.in_step();
    assert_eq!(s.ed.lsp.servers.len(), 2);
}

#[cfg(unix)]
#[test]
fn explicit_hung_initialize_never_uses_another_offer() {
    let Some(mut s) = with_offers("explicit-hung", "a.toml", "") else {
        return;
    };
    script(&s.dir, "mmte-test-first", "#!/bin/sh\nexec sleep 45\n", 0o755);
    install(&s.dir, "mmte-test-second");
    fs::write(
        s.dir.join("languages.toml"),
        "[[language]]\nname = \"toml\"\nserver = \"mmte-test-first\"\ninitialize_timeout_ms = 700\n",
    )
    .unwrap();
    let started = Instant::now();
    s.ed.apply_config(&mmte::config::Config::load_with(&s.dir, &[&servers::PLUGIN]));
    assert_eq!(s.ed.ide.server, Some(0));
    s.wait("explicit server to time out", |ed| ed.ide.server.is_none());
    assert!(started.elapsed() >= Duration::from_millis(700));
    assert!(said(&s).contains("initialize timed out after 700 ms"));
    for _ in 0..5 {
        s.ed.lsp_look_again();
        s.ed.attach_language();
    }
    assert!(s.ed.ide.server.is_none());
    assert_eq!(s.ed.lsp.servers.len(), 1);
}

#[test]
fn startup_deadline_has_a_validated_language_override() {
    use mmte::languages::Languages;
    for n in [0, -1, 3_600_001] {
        let bad = format!("[[language]]\nname = \"rust\"\ninitialize_timeout_ms = {n}");
        assert!(Languages::load(Some(&bad)).is_err());
    }
    let good = "[[language]]\nname = \"rust\"\ninitialize_timeout_ms = 45000";
    let lang = Languages::load(Some(good)).unwrap();
    assert_eq!(lang.get("rust").unwrap().initialize_timeout_ms, Some(45_000));
    assert_eq!(lang.get("python").unwrap().initialize_timeout_ms, None);
}

#[test]
fn config_reload_hands_off_current_and_parked_documents() {
    let Some(mut s) = Session::start("ownership", "fn original() {}\n", "utf-8") else {
        return;
    };
    s.in_step();
    let old = s.ed.ide.server.unwrap();
    let first = s.ed.doc.id;
    s.ed.run_ex(&format!("e {}", s.dir.join("another.rs").display()));
    s.in_step();
    let other = s.ed.doc.id;
    assert_eq!(s.ed.lsp.get(old).unwrap().open.len(), 2);
    let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_lsp.py");
    let cfg = format!(
        "[[language]]\nname=\"rust\"\nroots=[\"Cargo.toml\"]\nserver={{command=\"python3\",args=[\"-I\",{:?},\"utf-16\"]}}\n",
        fake.display().to_string()
    );
    fs::write(s.dir.join("languages.toml"), cfg).unwrap();
    s.ed.apply_config(&mmte::config::Config::load(&s.dir));
    let new = s.ed.ide.server.unwrap();
    assert_ne!(old, new);
    // Old provider retires immediately; its late diagnostics cannot affect either buffer.
    assert!(s.ed.lsp.get(old).is_none());
    s.keys("o// changed while initializing<Esc>");
    s.in_step();
    assert_eq!(s.ed.doc.lsp_encoding, Some(PosEncoding::Utf16));
    let open = &s.ed.lsp.get(new).unwrap().open;
    assert_eq!(open.len(), 2);
    assert!(open.values().any(|(id, _)| *id == first));
    assert!(open.values().any(|(id, _)| *id == other));
    s.keys("o// second edit<Esc>");
    s.in_step();
    fs::write(s.dir.join("languages.toml"), "").unwrap();
    s.ed.apply_config(&mmte::config::Config::load(&s.dir));
    assert!(s.ed.ide.server.is_none());
    assert!(s.ed.lsp.get(new).is_none());
    assert!(s.ed.doc.lsp_encoding.is_none());
    assert!(s.ed.doc.diagnostics.is_empty());
    assert!(
        s.ed.parked
            .iter()
            .all(|p| p.doc.lsp_encoding.is_none() && p.doc.diagnostics.is_empty())
    );
}

#[test]
fn workspace_trust_requires_visible_explicit_consent_and_remembers_exact_root() {
    use ratatui_core::{backend::TestBackend, terminal::Terminal};
    use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    if !have_python() {
        return;
    }
    let dir = scratch("trust");
    let state = dir.join("state");
    let project = dir.join("project");
    fs::create_dir_all(project.join(".git")).unwrap();
    fs::write(project.join("main.rs"), "fn main() {}\n").unwrap();
    fs::write(project.join("Cargo.toml"), "").unwrap();
    let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_lsp.py");
    let cfg = format!(
        "[[language]]\nname=\"rust\"\nroots=[\"Cargo.toml\"]\nserver={{command=\"python3\",args=[\"-I\",{:?}]}}\n",
        fake.display().to_string()
    );
    fs::write(dir.join("languages.toml"), cfg).unwrap();
    let config = mmte::config::Config::load(&dir);
    let make = |path: &Path| {
        let mut ed = Editor::new(Document::open(path, None).unwrap());
        ed.set_state_dir(Some(state.clone()));
        ed.regs.use_clipboard = false;
        let (tx, rx) = mpsc::channel();
        ed.lsp.set_notify(Arc::new(move |m| drop(tx.send(m))));
        ed.apply_config(&config);
        (ed, rx)
    };
    let mut term = Terminal::new(TestBackend::new(100, 25)).unwrap();
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let (y, n) = (key(KeyCode::Char('y')), key(KeyCode::Char('n')));
    let (tab, enter) = (key(KeyCode::Tab), key(KeyCode::Enter));
    let (mut ed, rx) = make(&project.join("main.rs"));
    assert!(ed.lsp.running().next().is_none());
    // Blind key, macro, paste cannot grant consent.
    ed.handle_key(tab);
    ed.handle_key(enter);
    ed.type_keys("<Tab><CR>");
    ed.handle_paste("y");
    assert!(ed.lsp.running().next().is_none());
    // Nor does typing once it shows, such as `yy`.
    term.draw(|f| mmte::ui::draw(f, &mut ed)).unwrap();
    let screen: String = term.backend().buffer().content.iter().map(|c| c.symbol()).collect();
    assert!(screen.contains("Trust this workspace?"), "{screen}");
    ed.handle_key(y);
    ed.handle_key(y);
    assert!(ed.lsp.running().next().is_none());
    ed.handle_key(n);
    assert!(ed.lsp.running().next().is_none());
    ed.type_keys("o// restricted edit<Esc>");
    assert!(ed.doc.full_text().contains("restricted edit"));
    ed.apply_config(&config);
    assert!(ed.lsp.running().next().is_none());
    ed.run_ex("lsp trust");
    term.draw(|f| mmte::ui::draw(f, &mut ed)).unwrap();
    // Enter alone is the safe answer.
    ed.handle_key(enter);
    assert!(ed.lsp.running().next().is_none());
    ed.run_ex("lsp trust");
    term.draw(|f| mmte::ui::draw(f, &mut ed)).unwrap();
    ed.type_keys("<Tab><CR>");
    assert!(ed.lsp.running().next().is_none());
    ed.handle_key(tab);
    ed.handle_key(enter);
    let mut s = Session {
        ed,
        rx,
        dir: dir.clone(),
    };
    s.in_step();
    assert!(s.ed.lsp.trust.trusted(&project.canonicalize().unwrap()));
    s.ed.lsp.shutdown_all();
    drop(s);
    let (mut ed, _) = make(&project.join("main.rs"));
    assert!(ed.lsp.running().next().is_some(), "trusted root remembered");
    // Revoke and re-open in a separate editor.
    ed.run_ex("lsp restrict");
    assert!(ed.lsp.running().next().is_none());
    let (mut ed, _) = make(&project.join("main.rs"));
    assert!(ed.lsp.running().next().is_none(), "revoked trust not remembered");
    term.draw(|f| mmte::ui::draw(f, &mut ed)).unwrap();
    // A real mouse event on the modal's button works in the keyboard style too.
    use ratatui_crossterm::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let buf = term.backend().buffer();
    let (column, row) = (0..25)
        .rev() // the title says it too
        .find_map(|row| {
            let line: String = (0..100).map(|x| buf[(x, row)].symbol()).collect();
            line.chars()
                .collect::<Vec<_>>()
                .windows(7)
                .position(|w| w.iter().collect::<String>() == " Trust ")
                .map(|x| (x as u16 + 1, row))
        })
        .expect("Trust button");
    ed.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    });
    assert!(ed.lsp.running().next().is_some());
    ed.lsp.shutdown_all();
    let nested = project.join("nested");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("Cargo.toml"), "").unwrap();
    fs::write(nested.join("main.rs"), "").unwrap();
    let (mut ed, _) = make(&nested.join("main.rs"));
    assert!(ed.lsp.running().next().is_some(), "one answer for the repository");
    ed.lsp.shutdown_all();
    fs::create_dir(nested.join(".git")).unwrap();
    let (mut ed, _) = make(&nested.join("main.rs"));
    assert!(
        ed.lsp.running().next().is_none(),
        "a repository in it has an answer of its own"
    );
    ed.lsp.shutdown_all();
}

#[test]
fn saving_as_in_another_workspace_does_not_send_it_to_the_old_provider() {
    let Some(mut s) = Session::start("save-as-trust", "fn a() {}\n", "utf-8") else {
        return;
    };
    s.in_step();
    let old = s.ed.ide.server.unwrap();
    let nested = s.dir.join("other-project");
    fs::create_dir_all(nested.join(".git")).unwrap();
    fs::write(nested.join("Cargo.toml"), "").unwrap();
    let target = nested.join("new.rs");
    s.ed.run_ex(&format!("w {}", target.display()));
    assert!(target.exists());
    assert!(s.ed.ide.server.is_none());
    assert!(s.ed.doc.lsp_encoding.is_none());
    assert!(s.ed.lsp.get(old).unwrap().open.is_empty());
    assert!(!s.ed.lsp.trust.trusted(&nested.canonicalize().unwrap()));
}

/// Like [`with_offers`], with nothing trusted and a state folder.
fn untrusted(name: &str, file: &str) -> Option<Session> {
    let mut s = with_offers(name, file, "")?;
    s.ed = Editor::new(Document::open(&s.dir.join(file), None).unwrap());
    s.ed.plugins = mmte::plugins::Plugins::new(&[&servers::PLUGIN]);
    s.ed.regs.use_clipboard = false;
    s.ed.set_state_dir(Some(s.dir.join("state")));
    let (tx, rx) = mpsc::channel();
    s.rx = rx;
    s.ed.lsp.set_notify(Arc::new(move |m| drop(tx.send(m))));
    s.ed.apply_config(&mmte::config::Config::load_with(&s.dir, &[&servers::PLUGIN]));
    Some(s)
}

/// Draws a frame and returns whether it asks about trust.
fn asks(ed: &mut Editor) -> bool {
    use ratatui_core::{backend::TestBackend, terminal::Terminal};
    let mut term = Terminal::new(TestBackend::new(100, 25)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    let screen: String = term.backend().buffer().content.iter().map(|c| c.symbol()).collect();
    screen.contains("Trust this workspace?")
}

/// Types `text` as real keys, with a frame after each.
fn press(ed: &mut Editor, text: &str) {
    use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    for c in text.chars() {
        let code = match c {
            '\t' => KeyCode::Tab,
            '\n' => KeyCode::Enter,
            '\x1b' => KeyCode::Esc,
            c => KeyCode::Char(c),
        };
        ed.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        asks(ed);
    }
}

fn running(s: &Session) -> usize {
    s.ed.lsp.running().count()
}

#[test]
fn a_question_of_trust_waits_while_typing() {
    let Some(mut s) = untrusted("trust-typing", "a.toml") else {
        return;
    };
    press(&mut s.ed, "o# tr");
    install(&s.dir, "mmte-test-first");
    s.ed.lsp_look_again();
    assert!(!asks(&mut s.ed));
    assert!(said(&s).contains(":lsp trust starts"), "{}", said(&s));
    press(&mut s.ed, "y it\t\nnow\x1b");
    assert_eq!(s.ed.doc.full_text().lines().nth(1), Some("# try it\t"));
    // Nor does a changed config ask.
    s.ed.apply_config(&mmte::config::Config::load_with(&s.dir, &[&servers::PLUGIN]));
    assert!(!asks(&mut s.ed));
    assert_eq!(running(&s), 0);
    s.ed.run_ex("lsp trust");
    assert!(asks(&mut s.ed));
    press(&mut s.ed, "\t\n");
    assert_eq!(running(&s), 1);
    s.in_step();
}

#[test]
fn a_macro_goes_on_in_an_untrusted_file() {
    let Some(mut s) = untrusted("trust-macro", "a.toml") else {
        return;
    };
    install(&s.dir, "mmte-test-first");
    fs::create_dir_all(s.dir.join("sub/.git")).unwrap();
    let other = s.dir.join("sub/b.toml");
    fs::write(&other, "b = 1\nc = 2\n").unwrap();
    s.keys(&format!(":e {}<CR>dd", other.display()));
    assert_eq!(s.ed.doc.full_text(), "c = 2\n");
    assert!(asks(&mut s.ed));
    assert_eq!(running(&s), 0);
}

#[test]
fn taking_trust_back_does_not_depend_on_device_numbers() {
    let Some(mut s) = untrusted("trust-saved", "a.toml") else {
        return;
    };
    install(&s.dir, "mmte-test-first");
    s.ed.lsp_look_again();
    s.ed.run_ex("lsp trust");
    asks(&mut s.ed);
    press(&mut s.ed, "\t\n");
    assert_eq!(running(&s), 1);
    let saved = s.dir.join("state/lsp-trust");
    let root = s.dir.canonicalize().unwrap();
    let again = || {
        let mut t = mmte::trust::WorkspaceTrust::default();
        t.set_dir(Some(saved.clone()));
        t.trusted(&root)
    };
    assert!(again());
    // What is saved is the path, the inode and when the folder was made.
    let entry = fs::read_dir(&saved).unwrap().next().unwrap().unwrap().path();
    use std::os::unix::fs::MetadataExt;
    let text = fs::read_to_string(&entry).unwrap();
    let meta = fs::metadata(&root).unwrap();
    let inode = meta.ino();
    let born = meta.created().ok().map(|t| {
        let since = t.duration_since(std::time::UNIX_EPOCH).unwrap();
        since.as_nanos().to_string()
    });
    let time = born.clone().unwrap_or("null".into());
    assert_eq!(text, format!("[{:?},{inode},{time}]", root.display().to_string()));
    // A new folder can get the inode of a deleted one.
    if let Some(born) = born {
        fs::write(&entry, text.replace(&born, "1")).unwrap();
        assert!(!again());
    }
    // Another folder at that path isn't what was trusted, but its entry still goes.
    fs::write(&entry, text.replace(&inode.to_string(), "1")).unwrap();
    assert!(!again());
    s.ed.run_ex("lsp restrict");
    assert_eq!(fs::read_dir(&saved).unwrap().count(), 0);
}

#[test]
fn a_file_in_a_folder_to_come_gets_its_server_once_saved() {
    let Some(mut s) = untrusted("trust-folder", "a.toml") else {
        return;
    };
    install(&s.dir, "mmte-test-first");
    fs::remove_dir(s.dir.join(".git")).unwrap();
    let file = s.dir.join("new/b.toml");
    s.ed.run_ex(&format!("e {}", file.display()));
    assert!(!asks(&mut s.ed), "there is nothing to trust yet");
    s.ed.run_ex("lsp");
    assert!(said(&s).contains("until the file is saved"), "{}", said(&s));
    fs::create_dir(s.dir.join("new")).unwrap();
    press(&mut s.ed, "ib = 1\x1b");
    s.ed.run_ex("w");
    assert!(said(&s).contains("written"), "{}", said(&s));
    assert!(asks(&mut s.ed));
    press(&mut s.ed, "\t\n");
    assert_eq!(running(&s), 1);
}

/// The server that led to a dependency's source has it, rather than another one that
/// would need an answer.
#[test]
fn a_dependency_stays_with_the_server_that_led_to_it() {
    let Some(mut s) = Session::start("trust-dep", "library\n", "utf-8") else {
        return;
    };
    let dep = s.dir.join("dep");
    fs::create_dir_all(dep.join(".git")).unwrap();
    fs::write(dep.join("Cargo.toml"), "").unwrap();
    fs::write(dep.join("lib.rs"), "fn library() {}\n").unwrap();
    let server = s.ed.ide.server;
    s.action("lsp.definition");
    s.wait("the dependency", |ed| {
        ed.doc.path.as_ref().unwrap().ends_with("dep/lib.rs")
    });
    s.in_step();
    assert!(!asks(&mut s.ed));
    assert_eq!((s.ed.ide.server, running(&s)), (server, 1));
    // Also when coming back to it, and after a reload.
    s.keys("<C-o>");
    s.ed.apply_config(&mmte::config::Config::load(&s.dir));
    s.ed.run_ex(&format!("e {}", dep.join("lib.rs").display()));
    assert!(!asks(&mut s.ed));
    assert_eq!((s.ed.ide.server, running(&s)), (server, 1));
    // Opened by name, it is asked about.
    fs::write(dep.join("more.rs"), "").unwrap();
    s.ed.run_ex(&format!("e {}", dep.join("more.rs").display()));
    assert!(asks(&mut s.ed));
    assert_eq!(running(&s), 1);
}

#[test]
fn zsh_says_why_it_has_no_server() {
    let Some(mut s) = untrusted("zsh-says", ".zshrc") else {
        return;
    };
    s.ed.run_ex("lsp");
    assert!(said(&s).contains("lsp_zsh = true"), "{}", said(&s));
}

#[test]
fn nested_repository_without_its_own_language_marker_needs_trust() {
    let Some(mut s) = Session::start("nested-no-marker", "fn a() {}\n", "utf-8") else {
        return;
    };
    s.in_step();
    let old = s.ed.ide.server.unwrap();
    let sub = s.dir.join("nested");
    fs::create_dir_all(sub.join(".git")).unwrap();
    let doc = sub.join("main.rs");
    fs::write(&doc, "fn nested() {}\n").unwrap();
    // The outer Cargo.toml must not determine the root of the nested repository.
    assert_eq!(
        mmte::lsp::find_root(&doc, &["Cargo.toml".into()]),
        sub.canonicalize().unwrap()
    );
    s.ed.run_ex(&format!("e {}", doc.display()));
    assert!(asks(&mut s.ed));
    assert!(s.ed.ide.server.is_none());
    assert!(s.ed.lsp.get(old).is_some());
}

#[test]
fn new_file_in_symlinked_directory_uses_the_real_workspace() {
    let Some(mut s) = Session::start("trust-symlink-new-file", "fn a() {}\n", "utf-8") else {
        return;
    };
    s.in_step();
    let repo = s.dir.join("nested");
    let target = repo.join("src");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(&target).unwrap();
    let alias = s.dir.join("alias");
    std::os::unix::fs::symlink(&target, &alias).unwrap();
    let file = alias.join("new.rs");
    assert!(!file.exists());
    assert_eq!(
        mmte::lsp::find_root(&file, &["Cargo.toml".into()]),
        repo.canonicalize().unwrap()
    );
    let canonical = target.canonicalize().unwrap().join("new.rs");
    assert_eq!(mmte::lsp::path_to_uri(&file), mmte::lsp::path_to_uri(&canonical));
    s.ed.run_ex(&format!("e {}", file.display()));
    assert!(asks(&mut s.ed));
    assert!(s.ed.ide.server.is_none());
}

#[test]
fn a_new_folder_in_a_trusted_project_has_its_server_at_once() {
    let Some(mut s) = Session::start("new-folder", "fn a() {}\n", "utf-8") else {
        return;
    };
    s.in_step();
    let server = s.ed.ide.server;
    let file = s.dir.join("src/new/mod.rs");
    s.ed.run_ex(&format!("e {}", file.display()));
    assert!(!asks(&mut s.ed));
    assert_eq!(s.ed.ide.server, server);
    s.keys("ifn b() {}<Esc>");
    s.in_step();
    // Saving it changes nothing for the server.
    let uri = mmte::lsp::path_to_uri(&file);
    fs::create_dir_all(s.dir.join("src/new")).unwrap();
    s.ed.run_ex("w");
    assert!(file.exists());
    assert_eq!(mmte::lsp::path_to_uri(&file), uri);
    s.in_step();
    assert_eq!((s.ed.ide.server, running(&s)), (server, 1));
}

/// The folder isn't there, but a link on the way to it is.
#[test]
fn a_new_folder_through_a_link_belongs_to_where_it_leads() {
    let Some(mut s) = Session::start("new-folder-link", "fn a() {}\n", "utf-8") else {
        return;
    };
    s.in_step();
    let repo = s.dir.join("nested");
    fs::create_dir_all(repo.join(".git")).unwrap();
    std::os::unix::fs::symlink(&repo, s.dir.join("link")).unwrap();
    let file = s.dir.join("link/new/mod.rs");
    s.ed.run_ex(&format!("e {}", file.display()));
    // That one isn't trusted, so it waits for the file.
    assert!(!asks(&mut s.ed));
    assert!(s.ed.ide.server.is_none());
    fs::create_dir_all(repo.join("new")).unwrap();
    s.keys("ifn b() {}<Esc>");
    s.ed.run_ex("w");
    assert!(asks(&mut s.ed));
    assert!(s.ed.ide.server.is_none());
}

#[test]
fn first_save_rechecks_a_new_repository_before_notifying_the_outer_server() {
    let Some(mut s) = Session::start("first-save-repo", "fn a() {}\n", "utf-8") else {
        return;
    };
    let outer = s.ed.ide.server.unwrap();
    let repo = s.dir.join("new");
    let file = repo.join("main.rs");
    s.ed.run_ex(&format!("e {}", file.display()));
    assert_eq!(s.ed.ide.server, Some(outer));
    s.keys("ifn b() {}<Esc>");
    s.in_step();
    fs::create_dir_all(repo.join(".git")).unwrap();
    s.ed.run_ex("w");
    assert!(file.exists());
    assert!(asks(&mut s.ed));
    assert!(s.ed.ide.server.is_none());
    assert!(
        !s.ed
            .lsp
            .get(outer)
            .unwrap()
            .open
            .contains_key(&mmte::lsp::path_to_uri(&file))
    );
}

#[test]
fn restricting_a_dependency_preserves_the_originating_projects_trust() {
    let Some(mut s) = Session::start("restrict-dependency", "library\n", "utf-8") else {
        return;
    };
    let dep = s.dir.join("dep");
    fs::create_dir_all(dep.join(".git")).unwrap();
    fs::write(dep.join("lib.rs"), "fn library() {}\n").unwrap();
    s.action("lsp.definition");
    s.wait("the dependency", |ed| {
        ed.doc.path.as_ref().unwrap().ends_with("dep/lib.rs")
    });
    s.in_step();
    s.ed.run_ex("lsp restrict");
    assert!(s.ed.lsp.trust.trusted(&s.dir.canonicalize().unwrap()));
    assert!(s.ed.ide.server.is_none());
    assert!(!asks(&mut s.ed));
    s.keys("<C-o>");
    assert!(s.ed.ide.server.is_some());
    s.in_step();
}

#[test]
fn writing_a_parked_new_repo_defers_its_trust_question_until_focus() {
    let Some(mut s) = Session::start("first-save-parked", "fn a() {}\n", "utf-8") else {
        return;
    };
    let outer = s.ed.ide.server.unwrap();
    let repo = s.dir.join("new");
    let file = repo.join("lib.rs");
    s.ed.run_ex(&format!("e {}", file.display()));
    s.keys("ifn b() {}<Esc>");
    s.in_step();
    s.ed.run_ex(&format!("e {}", s.dir.join("main.rs").display()));
    fs::create_dir_all(repo.join(".git")).unwrap();
    s.ed.run_ex("wa");
    assert!(file.exists());
    assert!(!asks(&mut s.ed));
    assert_eq!(s.ed.ide.server, Some(outer));
    assert!(
        !s.ed
            .lsp
            .get(outer)
            .unwrap()
            .open
            .contains_key(&mmte::lsp::path_to_uri(&file))
    );
    s.ed.run_ex(&format!("e {}", file.display()));
    assert!(asks(&mut s.ed));
    assert!(s.ed.ide.server.is_none());
}

/// A restart, or reading it again, doesn't make a dependency's source a project of its own.
#[test]
fn a_dependency_goes_back_to_the_project_that_led_to_it() {
    let Some(mut s) = Session::start("dependency-restart", "library\n", "utf-8") else {
        return;
    };
    let root = s.ed.lsp.running().next().unwrap().root.clone();
    let dep = s.dir.join("dep");
    fs::create_dir_all(dep.join(".git")).unwrap();
    fs::write(dep.join("Cargo.toml"), "").unwrap();
    fs::write(dep.join("lib.rs"), "fn library() {}\n").unwrap();
    s.action("lsp.definition");
    s.wait("the dependency", |ed| {
        ed.doc.path.as_ref().unwrap().ends_with("dep/lib.rs")
    });
    s.in_step();
    for command in ["e!", "lsp restart", "e!"] {
        s.ed.run_ex(command);
        assert!(!asks(&mut s.ed), "{command}");
        assert_eq!(running(&s), 1, "{command}");
        assert_eq!(s.ed.lsp.running().next().unwrap().root, root, "{command}");
        s.in_step();
    }
    // Trusted itself, it is a project like any other.
    s.ed.lsp.trust.grant(&dep).unwrap();
    s.ed.run_ex("lsp restart");
    assert_ne!(s.ed.lsp.running().next().unwrap().root, root);
}

#[test]
fn writing_all_gives_a_file_on_screen_its_new_server() {
    let Some(mut s) = Session::start("wall-split", "fn a() {}\n", "utf-8") else {
        return;
    };
    let file = s.dir.join("new/lib.rs");
    let main = s.dir.join("main.rs");
    s.ed.run_ex(&format!("e {}", file.display()));
    s.keys("ifn b() {}<Esc>");
    s.in_step();
    s.ed.run_ex("split");
    s.ed.run_ex(&format!("e {}", main.display()));
    fs::create_dir(s.dir.join("new")).unwrap();
    fs::write(s.dir.join("new/Cargo.toml"), "").unwrap();
    s.ed.run_ex("wa");
    assert!(file.exists());
    assert!(!asks(&mut s.ed));
    assert!(s.ed.doc.path.as_ref().unwrap().ends_with("main.rs"));
    let uri = mmte::lsp::path_to_uri(&file);
    s.wait("the new project's server", |ed| {
        let mut servers = ed.lsp.running();
        servers.any(|r| r.root.ends_with("new") && r.open.contains_key(&uri))
    });
}

#[test]
fn a_key_before_the_first_frame_cannot_preselect_trust() {
    use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let Some(mut s) = untrusted("early-trust-key", "a.toml") else {
        return;
    };
    install(&s.dir, "mmte-test-first");
    s.ed.lsp_look_again();
    for code in [KeyCode::Tab, KeyCode::BackTab, KeyCode::Left, KeyCode::Right] {
        s.ed.run_ex("lsp trust");
        s.ed.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        assert!(asks(&mut s.ed));
        press(&mut s.ed, "\n");
        assert_eq!(running(&s), 0, "{code:?}");
    }
}

#[test]
fn first_save_reopens_a_changed_uri_on_the_same_server() {
    let Some(mut s) = Session::start("save-uri", "fn a() {}\n", "utf-8") else {
        return;
    };
    let file = s.dir.join("new/mod.rs");
    s.ed.run_ex(&format!("e {}", file.display()));
    s.keys("ifn b() {}<Esc>");
    s.in_step();
    let owner = s.ed.ide.server.unwrap();
    let old = mmte::lsp::path_to_uri(&file);
    fs::create_dir(s.dir.join("real")).unwrap();
    std::os::unix::fs::symlink(s.dir.join("real"), s.dir.join("new")).unwrap();
    s.ed.run_ex("w");
    assert!(file.exists());
    let new = mmte::lsp::path_to_uri(&file);
    assert_ne!(old, new);
    assert_eq!(s.ed.ide.server, Some(owner));
    let server = s.ed.lsp.get(owner).unwrap();
    assert!(!server.open.contains_key(&old));
    assert!(server.open.contains_key(&new));
    let log = s.dir.join("logs/rust.log");
    s.wait("close and save", |_| {
        let text = fs::read_to_string(&log).unwrap_or_default();
        text.contains("closed mod.rs") && text.contains("saved mod.rs")
    });
    s.keys("A // updated<Esc>");
    s.in_step();
}

/// A length no message has stops that server. The text stays, and `:lsp restart` works.
#[test]
fn a_garbled_message_stops_only_the_server() {
    let Some(mut s) = Session::start("garbled", "fn main() {}\n", "garbled") else {
        return;
    };
    s.keys("ofn more() {}<Esc>");
    s.action("lsp.hover");
    s.wait("the server to be stopped", |ed| ed.ide.server.is_none());
    let said = s.ed.message.as_ref().unwrap().text.clone();
    assert!(said.contains("can't read"), "{said}");
    assert_eq!(s.ed.doc.text.to_string(), "fn main() {}\nfn more() {}");
    s.keys(":lsp restart<CR>");
    s.wait("another server", |ed| {
        ed.ide.server.is_some() && ed.doc.lsp_encoding.is_some()
    });
}
