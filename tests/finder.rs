//! The built-in finders: files, open files and grep, in and out of a repository.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use mmte::document::Document;
use mmte::editor::Editor;
use mmte::finder::list_files;

fn git(dir: &Path, args: &[&str]) {
    let who = ["-c", "user.name=a", "-c", "user.email=a@example.com"];
    let ran = Command::new("git")
        .args(who)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        ran.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&ran.stderr)
    );
}

fn write(dir: &Path, name: &str, text: &str) {
    let p = dir.join(name);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

/// What `find.grep` lists for `query` under `dir`, sorted.
fn grep(dir: &Path, query: &str) -> Vec<String> {
    let mut ed = Editor::new(Document::empty());
    ed.regs.use_clipboard = false;
    ed.find_grep(dir);
    ed.type_keys(query);
    ed.send_picker_query(true);
    let mut hits = shown(&ed);
    hits.sort();
    hits
}

fn project(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mmte-finder-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    for (f, text) in [
        ("src/main.rs", "fn main() {\n    run();\n}\n"),
        ("src/syntax/mod.rs", "pub fn run() {}\n"),
        ("README.md", "# demo\n"),
        ("ignored/junk.txt", "run();\n"),
        ("target/out.rs", "run();\n"),
        (".gitignore", "ignored/\ntarget/\n"),
    ] {
        write(&dir, f, text);
    }
    git(&dir, &["init", "-q"]);
    git(&dir, &["add", "README.md", "src/main.rs"]);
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
    ed.run_action(mmte::keymap::Action::Named("find.buffers"));
    ed.type_keys("READ<CR>");
    assert_eq!(ed.doc.path.as_ref().unwrap(), &dir.join("README.md"));
}

#[test]
fn grep_jumps_to_the_hit() {
    let dir = project("grep");
    write(&dir, "src/wide.rs", "// é Run();\n");
    let mut ed = editor(&dir);
    ed.find_grep(&dir);
    ed.type_keys("run();");
    ed.send_picker_query(true);
    // No capital: case is ignored. One file is tracked, the other new.
    assert_eq!(shown(&ed), ["src/main.rs:2", "src/wide.rs:1"]);
    use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    ed.type_keys("<C-u>");
    ed.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::SHIFT));
    ed.type_keys("un();");
    assert_eq!(ed.ide.menu.as_ref().unwrap().query, "Run();");
    ed.send_picker_query(true);
    assert_eq!(shown(&ed), ["src/wide.rs:1"]);
    ed.type_keys("<CR>");
    assert_eq!(ed.doc.path.as_ref().unwrap(), &dir.join("src/wide.rs"));
    // The column counts chars: é is one.
    assert_eq!((ed.line(), ed.col()), (0, 5));
    // Ctrl-o goes back to where the search started.
    ed.type_keys("<C-o>");
    assert_eq!(ed.doc.path.as_ref().unwrap(), &dir.join("README.md"));
}

#[test]
fn what_a_repository_shows() {
    let dir = project("repo");
    write(&dir, ".github/ci.yml", "run();\n");
    write(&dir, "src/gone.rs", "run();\n");
    write(&dir, "src/a b:c é.rs", "-run();\n");
    git(&dir, &["add", "src/gone.rs"]);
    fs::remove_file(dir.join("src/gone.rs")).unwrap();
    // Two repositories inside this one: a new folder, and a submodule.
    for name in ["other", "module"] {
        write(&dir, &format!("{name}/x.rs"), "run();\n");
        git(&dir.join(name), &["init", "-q"]);
        git(&dir.join(name), &["add", "."]);
        git(&dir.join(name), &["commit", "-qm", "x"]);
    }
    git(&dir, &["-c", "advice.addEmbeddedRepo=false", "add", "module"]);

    let all = [".github/ci.yml:1", "src/a b:c é.rs:1", "src/main.rs:2"];
    assert_eq!(grep(&dir, "run();"), all);
    let files = [
        ".github/ci.yml",
        ".gitignore",
        "README.md",
        "src/a b:c é.rs",
        "src/main.rs",
        "src/syntax/mod.rs",
    ];
    assert_eq!(list_files(&dir), files);
    // From a folder inside, names are from there.
    assert_eq!(grep(&dir.join("src"), "run();"), ["a b:c é.rs:1", "main.rs:2"]);
    assert_eq!(list_files(&dir.join("src")), ["a b:c é.rs", "main.rs", "syntax/mod.rs"]);
    // In the other repositories, theirs.
    assert_eq!(grep(&dir.join("module"), "run();"), ["x.rs:1"]);
    assert_eq!(list_files(&dir.join("other")), ["x.rs"]);
    // From an ignored folder, what is there.
    assert_eq!(grep(&dir.join("ignored"), "run();"), ["junk.txt:1"]);
    assert_eq!(list_files(&dir.join("ignored")), ["junk.txt"]);
    assert_eq!(grep(&dir, "nowhere"), [""; 0]);

    // A query that looks like an option, and a name with all sorts in it.
    let mut ed = editor(&dir);
    ed.find_grep(&dir);
    ed.type_keys("-run");
    ed.send_picker_query(true);
    assert_eq!(shown(&ed), ["src/a b:c é.rs:1"]);
    ed.type_keys("<CR>");
    assert_eq!(ed.doc.path.as_ref().unwrap(), &dir.join("src/a b:c é.rs"));
}

#[test]
fn a_file_in_a_conflict_is_listed_once() {
    let dir = project("conflict");
    git(&dir, &["commit", "-qm", "x"]);
    git(&dir, &["checkout", "-qb", "side"]);
    write(&dir, "README.md", "one\n");
    git(&dir, &["commit", "-qam", "one"]);
    git(&dir, &["checkout", "-q", "-"]);
    write(&dir, "README.md", "two\n");
    git(&dir, &["commit", "-qam", "two"]);
    let merge = Command::new("git")
        .args(["merge", "side"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(!merge.status.success());
    let files = list_files(&dir);
    assert_eq!(files.iter().filter(|f| *f == "README.md").count(), 1, "{files:?}");
}

#[test]
fn grep_without_a_repository() {
    let dir = project("plain");
    fs::remove_dir_all(dir.join(".git")).unwrap();
    write(&dir, "sub/node_modules/x.js", "run();\n");
    write(&dir, ".hidden", "run();\n");
    // `target` and `node_modules` are left out, ignored or not.
    fs::remove_file(dir.join(".gitignore")).unwrap();
    assert_eq!(
        grep(&dir, "run();"),
        [".hidden:1", "ignored/junk.txt:1", "src/main.rs:2"]
    );
    assert!(list_files(&dir).contains(&"src/main.rs".to_string()));
}

/// Neither the user's git settings nor the folder's change the output or run a program.
#[cfg(unix)]
#[test]
fn git_settings_change_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let dir = project("settings");
    write(&dir, "src/more.rs", "// É run();\n// r.n();\n");
    let ran = dir.join("ignored/ran");
    let program = dir.join("ignored/program");
    write(
        &dir,
        "ignored/program",
        &format!("#!/bin/sh\ntouch '{}'\n", ran.display()),
    );
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let program = program.to_string_lossy();
    write(&dir, ".gitattributes", "*.rs diff=mine\n");
    for (name, value) in [
        ("color.grep", "always"),
        ("color.ui", "always"),
        ("grep.column", "true"),
        ("grep.fullName", "true"),
        ("grep.patternType", "perl"),
        ("grep.fallbackToNoIndex", "true"),
        ("submodule.recurse", "true"),
        ("core.quotePath", "true"),
        ("diff.mine.textconv", &program),
        ("core.fsmonitor", &program),
    ] {
        git(&dir, &["config", name, value]);
    }
    assert_eq!(grep(&dir, "run();"), ["src/main.rs:2", "src/more.rs:1"]);
    assert_eq!(grep(&dir, "r.n"), ["src/more.rs:2"]);
    assert_eq!(grep(&dir.join("src"), "r.n"), ["more.rs:2"]);
    assert_eq!(list_files(&dir.join("src")), ["main.rs", "more.rs", "syntax/mod.rs"]);
    assert!(!ran.exists());
}

/// The line is not kept whole, and one that matches past what is kept still opens.
#[test]
fn a_very_long_line() {
    let dir = project("long");
    let long = format!("{{\"needle\": \"{}\"}}\n", "x".repeat(50 << 20));
    write(&dir, "early.json", &long);
    write(&dir, "late.json", &format!("{}needle\n", "x".repeat(20_000)));
    let mut ed = editor(&dir);
    ed.find_grep(&dir);
    ed.type_keys("needle");
    ed.send_picker_query(true);
    assert_eq!(shown(&ed), ["early.json:1", "late.json:1"]);
    let menu = ed.ide.menu.as_ref().unwrap();
    assert!(menu.items.iter().all(|i| i.1.len() < 10_000));
    ed.type_keys("<Down><CR>");
    assert_eq!(ed.doc.path.as_ref().unwrap(), &dir.join("late.json"));
    assert_eq!((ed.line(), ed.col()), (0, 0));
    let _ = fs::remove_dir_all(dir);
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
