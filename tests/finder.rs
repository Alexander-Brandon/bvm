//! The built-in finders: files, open files and grep. Grep uses ripgrep (rg),
//! which is optional, or grep without it.

use std::fs;
use std::path::{Path, PathBuf};

use bvm::document::Document;
use bvm::editor::Editor;
use bvm::finder::GrepTool;

fn project(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bvm-finder-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    for (f, text) in [
        ("src/main.rs", "fn main() {\n    run();\n}\n"),
        ("src/syntax/mod.rs", "pub fn run() {}\n"),
        ("README.md", "# demo\n"),
        ("ignored/junk.txt", "run();\n"),
        ("target/out.rs", "run();\n"),
        (".gitignore", "ignored/\ntarget/\n"),
    ] {
        let p = dir.join(f);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
    // rg reads .gitignore only inside a git repository.
    fs::create_dir_all(dir.join(".git")).unwrap();
    dir
}

fn editor(dir: &Path) -> Editor {
    let mut ed = Editor::new(Document::open(&dir.join("README.md"), None).unwrap());
    ed.regs.use_clipboard = false;
    ed
}

fn shown(ed: &Editor) -> Vec<String> {
    let m = ed.ide.menu.as_ref().unwrap();
    m.shown.iter().map(|(i, _)| m.items[*i].0.clone()).collect()
}

#[test]
fn files_fuzzy_and_open_several() {
    let dir = project("files");
    let mut ed = editor(&dir);
    ed.find_files(&dir);
    let all = shown(&ed);
    assert!(all.contains(&"src/main.rs".to_string()), "{all:?}");
    assert!(!all.iter().any(|f| f.starts_with("ignored/")), "{all:?}");
    ed.type_keys("synmod");
    assert_eq!(shown(&ed), ["src/syntax/mod.rs"]);
    // Mark two and open both; the first marked is shown, the other parked.
    ed.type_keys("<C-u>rs<Tab><Tab><CR>");
    assert_eq!(ed.doc.path.as_ref().unwrap(), &dir.join("src/main.rs"));
    let open: Vec<usize> = ed.buffers().iter().map(|b| b.number).collect();
    assert_eq!(open.len(), 3);
}

#[test]
fn buffers_filter_as_you_type() {
    let dir = project("buffers");
    let mut ed = editor(&dir);
    ed.run_ex(&format!("e {}", dir.join("src/main.rs").display()));
    ed.run_action(bvm::keymap::Action::Named("find.buffers"));
    ed.type_keys("READ<CR>");
    assert_eq!(ed.doc.path.as_ref().unwrap(), &dir.join("README.md"));
}

fn grep_jumps_to_the_hit(tool: GrepTool) {
    let dir = project(&format!("grep-{tool:?}"));
    fs::write(dir.join("src/wide.rs"), "// é Run();\n").unwrap();
    let mut ed = editor(&dir);
    ed.find_grep_with(&dir, tool);
    ed.type_keys("run();");
    ed.send_picker_query(true);
    let mut hits = shown(&ed);
    hits.sort();
    // No capital: case is ignored. target/ is never searched; grep, unlike
    // rg, doesn't read .gitignore.
    let expected: &[&str] = match tool {
        GrepTool::Rg => &["src/main.rs:2", "src/wide.rs:1"],
        GrepTool::Grep => &["ignored/junk.txt:1", "src/main.rs:2", "src/wide.rs:1"],
    };
    assert_eq!(hits, expected, "{tool:?}");
    ed.type_keys("<C-u>Run();");
    ed.send_picker_query(true);
    assert_eq!(shown(&ed), ["src/wide.rs:1"], "{tool:?}");
    ed.type_keys("<CR>");
    assert_eq!(ed.doc.path.as_ref().unwrap(), &dir.join("src/wide.rs"));
    // The column counts chars: é is one.
    assert_eq!((ed.line(), ed.col()), (0, 5), "{tool:?}");
    // Ctrl-o goes back to where the search started.
    ed.type_keys("<C-o>");
    assert_eq!(ed.doc.path.as_ref().unwrap(), &dir.join("README.md"));
}

#[test]
fn grep_with_rg() {
    grep_jumps_to_the_hit(GrepTool::Rg);
}

#[test]
fn grep_with_grep() {
    grep_jumps_to_the_hit(GrepTool::Grep);
}

#[test]
fn ctrl_j_and_k_move_in_pickers() {
    let dir = project("ctrljk");
    let mut ed = editor(&dir);
    ed.find_files(&dir);
    ed.type_keys("rs");
    let m = ed.ide.menu.as_ref().unwrap();
    assert_eq!(m.selected, 0);
    ed.type_keys("<C-j>");
    assert_eq!(ed.ide.menu.as_ref().unwrap().selected, 1);
    ed.type_keys("<C-k>");
    assert_eq!(ed.ide.menu.as_ref().unwrap().selected, 0);
    // Still open: Ctrl-j moves rather than choosing.
    assert_eq!(ed.ide.menu.as_ref().unwrap().query, "rs");
}
