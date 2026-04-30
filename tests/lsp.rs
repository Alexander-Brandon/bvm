//! The language server client against a scripted server (`tests/fake_lsp.py`),
//! run as a real process over pipes. Skipped when `python3` isn't installed.
//!
//! The fake server keeps its own copy of each document from bvm's changes and
//! reports it back as a diagnostic, so these tests can check that the copy stays
//! the same as bvm's text through any edit, in both position encodings.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use bvm::document::{Document, PosEncoding};
use bvm::editor::{Editor, Mode};
use bvm::ide::PopupKind;
use bvm::keymap::Action;
use bvm::lsp::Incoming;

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
    let dir = std::env::temp_dir().join(format!("bvm-lsp-{}-{name}", std::process::id()));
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
        let cfg = bvm::config::Config::load(&dir);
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

    /// Waits until the server's copy of the document is the same as bvm's.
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

fn real_diagnostics(ed: &Editor) -> Vec<&bvm::document::Diagnostic> {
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
/// copy must equal bvm's text. Multi-byte and astral chars make UTF-8 and UTF-16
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
