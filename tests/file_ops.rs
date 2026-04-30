//! Making, renaming and deleting files from the file tree. The Trash is a folder
//! of the test's own.

use std::fs;
use std::path::{Path, PathBuf};

use mmte::document::Document;
use mmte::editor::Editor;
use mmte::explorer::Explorer;

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Dir {
    fn join(&self, p: &str) -> PathBuf {
        self.0.join("files").join(p)
    }

    fn read(&self, p: &str) -> String {
        fs::read_to_string(self.join(p)).unwrap()
    }

    fn there(&self, p: &str) -> bool {
        self.join(p).exists()
    }

    fn trashed(&self, p: &str) -> bool {
        self.0.join("trash").join(p).exists()
    }
}

/// An editor on `a.txt`, with the listing up. There are also `b.txt`, `sub/c.txt` and
/// `two words.txt`, each with its own name as text.
fn editor(name: &str) -> (Editor, Dir) {
    let dir = std::env::temp_dir().join(format!("mmte-file-ops-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("files/sub")).unwrap();
    fs::create_dir_all(dir.join("trash")).unwrap();
    let dir = Dir(dir.canonicalize().unwrap());
    for f in ["a.txt", "b.txt", "sub/c.txt", "two words.txt"] {
        fs::write(dir.join(f), format!("{f}\n")).unwrap();
    }
    let mut ed = Editor::new(Document::empty());
    ed.regs.use_clipboard = false;
    ed.set_state_dir(Some(dir.0.join("state")));
    let script = format!("mv \"$1\" '{}'", dir.0.join("trash").display());
    ed.trash_command = ["sh", "-c", &script, "sh"].map(String::from).to_vec();
    open(&mut ed, &dir, "a.txt");
    ed.explore("");
    (ed, dir)
}

fn open(ed: &mut Editor, dir: &Dir, f: &str) {
    ed.run_ex(&format!("e {}", dir.join(f).display()));
}

fn message(ed: &Editor) -> String {
    ed.message.as_ref().map(|m| m.text.clone()).unwrap_or_default()
}

fn names(ex: &Option<Explorer>) -> Vec<String> {
    ex.as_ref().unwrap().entries.iter().map(|e| e.name.clone()).collect()
}

fn select(ed: &mut Editor, name: &str) {
    let ex = ed.explore.as_mut().unwrap();
    ex.selected = ex.entries.iter().position(|e| e.name == name).unwrap();
}

fn labels(ed: &mut Editor) -> Vec<String> {
    ed.tabs().into_iter().map(|t| t.label).collect()
}

#[test]
fn new_files_and_folders() {
    let (mut ed, dir) = editor("new");
    ed.type_keys("anew file.txt<CR>");
    assert_eq!(dir.read("new file.txt"), "");
    let ex = ed.explore.as_ref().unwrap();
    assert_eq!(ex.entries[ex.selected].name, "new file.txt");
    ed.type_keys("adeep/er/x.txt<CR>");
    assert_eq!(dir.read("deep/er/x.txt"), "");
    ed.type_keys("aempty/<CR>");
    assert!(dir.join("empty").is_dir());

    // One that is there stays as it is.
    ed.type_keys("ab.txt<CR>");
    assert!(message(&ed).ends_with("b.txt exists already"), "{}", message(&ed));
    assert_eq!(dir.read("b.txt"), "b.txt\n");
    ed.type_keys("asub/<CR>");
    assert!(message(&ed).starts_with("E13"));
}

#[test]
fn a_renamed_file_keeps_everything() {
    let (mut ed, dir) = editor("rename");
    open(&mut ed, &dir, "b.txt");
    open(&mut ed, &dir, "a.txt");
    // Saved once, then changed again; a mark, and the cursor at the end.
    ed.type_keys("Aone<Esc>mA");
    ed.run_ex("w");
    ed.type_keys("Atwo<Esc>");
    ed.explore("");
    select(&mut ed, "a.txt");
    ed.type_keys("r");
    let line = match &ed.mode {
        mmte::editor::Mode::CmdLine { text, .. } => text.clone(),
        m => panic!("{m:?}"),
    };
    assert_eq!(line, "Rename a.txt a.txt");
    ed.type_keys("<C-u>Rename a.txt sub/z.txt<CR>");
    assert!(!dir.there("a.txt"));
    assert_eq!(dir.read("sub/z.txt"), "a.txtone\n");
    assert!(ed.explore.is_some());
    assert_eq!(ed.doc.path.as_deref(), Some(dir.join("sub/z.txt").as_path()));
    assert_eq!(ed.doc.full_text(), "a.txtonetwo\n");
    assert_eq!(labels(&mut ed), ["z.txt", "b.txt"]);

    ed.type_keys("q");
    ed.run_ex("w");
    assert_eq!(dir.read("sub/z.txt"), "a.txtonetwo\n");
    // The history from before is there for a new mmte too.
    let undo = dir.0.join("state/undo");
    let mut doc = Document::open(&dir.join("sub/z.txt"), Some(undo)).unwrap();
    doc.undo();
    assert_eq!(doc.full_text(), "a.txtone\n");
    assert_eq!(ed.global_marks[&'A'].path, dir.join("sub/z.txt"));
}

#[test]
fn undo_history_of_a_file_that_is_not_open() {
    let (mut ed, dir) = editor("undo");
    open(&mut ed, &dir, "sub/c.txt");
    ed.type_keys("Ax<Esc>");
    ed.run_ex("w");
    open(&mut ed, &dir, "b.txt");
    ed.run_ex("bd! c.txt");
    ed.explore("");
    ed.type_keys(":Rename sub sub2<CR>");
    open(&mut ed, &dir, "sub2/c.txt");
    ed.type_keys("u");
    assert_eq!(ed.doc.full_text(), "sub/c.txt\n");
}

#[test]
fn a_renamed_folder_takes_its_open_files_along() {
    let (mut ed, dir) = editor("folder");
    open(&mut ed, &dir, "sub/c.txt");
    ed.type_keys("Ax<Esc>");
    open(&mut ed, &dir, "b.txt");
    ed.explore("");
    ed.type_keys(":Rename sub deep/er<CR>");
    assert_eq!(dir.read("deep/er/c.txt"), "sub/c.txt\n");
    assert_eq!(labels(&mut ed), ["a.txt", "c.txt", "b.txt"]);
    ed.run_ex("b c.txt");
    assert_eq!(ed.doc.path.as_deref(), Some(dir.join("deep/er/c.txt").as_path()));
    assert_eq!(ed.doc.full_text(), "sub/c.txtx\n");
    ed.run_ex("w");
    assert_eq!(dir.read("deep/er/c.txt"), "sub/c.txtx\n");

    ed.explore(&dir.join("").display().to_string());
    ed.type_keys(":Rename deep deep/in<CR>");
    assert_eq!(message(&ed), "a folder can't go into itself");
    assert!(dir.there("deep/er/c.txt") && !dir.there("deep/in"));
}

#[test]
fn names_a_rename_takes_and_refuses() {
    let (mut ed, dir) = editor("names");
    // Nothing is overwritten.
    ed.type_keys(":Rename a.txt b.txt<CR>");
    assert!(message(&ed).starts_with("E13"), "{}", message(&ed));
    assert_eq!(
        (dir.read("a.txt"), dir.read("b.txt")),
        ("a.txt\n".into(), "b.txt\n".into())
    );
    ed.type_keys(":Rename a.txt sub<CR>");
    assert!(message(&ed).starts_with("E13"), "{}", message(&ed));

    // Only the case, and spaces.
    ed.type_keys(":Rename a.txt A.txt<CR>");
    assert!(names(&ed.explore).contains(&"A.txt".to_string()));
    assert!(ed.doc.path.as_ref().unwrap().ends_with("A.txt"));
    select(&mut ed, "two words.txt");
    ed.type_keys("r<BS><BS><BS>md<CR>");
    assert_eq!(dir.read("two words.md"), "two words.txt\n");
    // Into a folder.
    ed.type_keys(":Rename b.txt sub/<CR>");
    assert_eq!(dir.read("sub/b.txt"), "b.txt\n");

    // One that isn't there yet is made; a folder takes the name.
    ed.type_keys(":Rename sub/b.txt new/er/<CR>");
    assert_eq!(dir.read("new/er/b.txt"), "b.txt\n", "{}", message(&ed));
    ed.type_keys(":Rename new/er newest/<CR>");
    assert_eq!(dir.read("newest/b.txt"), "b.txt\n", "{}", message(&ed));

    ed.type_keys(":Rename gone.txt x<CR>");
    assert!(message(&ed).starts_with("no file or folder"), "{}", message(&ed));
    ed.type_keys(":Rename one<CR>");
    assert!(message(&ed).starts_with("two names"), "{}", message(&ed));
    // The way up is no file.
    for key in ["r", "d"] {
        ed.type_keys("gg");
        ed.type_keys(key);
        assert_eq!(message(&ed), "select a file or folder first");
        assert!(ed.ide.menu.is_none());
    }
    ed.type_keys(":Rename .. x<CR>");
    assert!(message(&ed).starts_with("no file or folder"), "{}", message(&ed));

    // A name that is taken by text not saved yet.
    open(&mut ed, &dir, "later.txt");
    ed.explore(&dir.join("").display().to_string());
    ed.type_keys(":Rename A.txt later.txt<CR>");
    assert!(message(&ed).ends_with("not saved yet"), "{}", message(&ed));
    assert!(dir.there("A.txt"));
}

#[test]
fn deleting_moves_to_the_trash() {
    let (mut ed, dir) = editor("trash");
    select(&mut ed, "b.txt");
    ed.type_keys("d");
    assert!(ed.ide.menu.as_ref().unwrap().title.ends_with("b.txt?"));
    // Enter alone keeps it.
    ed.type_keys("<CR>");
    assert!(dir.there("b.txt"));
    ed.type_keys("dj<CR>");
    assert!(!dir.there("b.txt") && dir.trashed("b.txt"));
    assert!(!names(&ed.explore).contains(&"b.txt".to_string()));

    // The shown file: unchanged, so it closes, and the listing stays.
    open(&mut ed, &dir, "sub/c.txt");
    open(&mut ed, &dir, "a.txt");
    ed.explore("");
    select(&mut ed, "a.txt");
    ed.type_keys("dj<CR>");
    assert!(dir.trashed("a.txt") && ed.explore.is_some());
    assert_eq!(labels(&mut ed), ["c.txt"]);

    // A folder with unsaved text in it: that stays, and can be saved again.
    ed.type_keys("q");
    ed.type_keys("Ax<Esc>");
    ed.explore(&dir.join("").display().to_string());
    select(&mut ed, "sub");
    ed.type_keys("d");
    let items = &ed.ide.menu.as_ref().unwrap().items;
    assert_eq!(
        items[1].0,
        "Move it to the Trash, with all that is in it (1 file with unsaved changes stay open)"
    );
    ed.type_keys("j<CR>");
    assert!(!dir.there("sub") && dir.trashed("sub/c.txt"));
    ed.type_keys("q");
    ed.type_keys("u");
    assert!(ed.doc.is_modified());
    assert_eq!(ed.doc.full_text(), "sub/c.txt\n");
}

#[test]
fn a_trash_that_fails_deletes_nothing() {
    let (mut ed, dir) = editor("no-trash");
    for (command, why) in [
        (vec!["sh", "-c", "echo no room >&2; exit 1", "sh"], "no room"),
        (vec!["true"], "it is still there"),
        (vec!["/no/such/program"], "/no/such/program: "),
    ] {
        ed.trash_command = command.into_iter().map(String::from).collect();
        select(&mut ed, "a.txt");
        ed.type_keys("dj<CR>");
        assert!(
            message(&ed).contains(&format!("to the Trash: {why}")),
            "{}",
            message(&ed)
        );
        assert!(dir.there("a.txt"));
        assert_eq!(ed.doc.full_text(), "a.txt\n");
        assert_eq!(labels(&mut ed), ["a.txt"]);
    }
}

#[test]
fn a_link_goes_and_not_what_it_names() {
    let (mut ed, dir) = editor("link");
    std::os::unix::fs::symlink(dir.join("sub"), dir.join("link")).unwrap();
    ed.type_keys("R");
    select(&mut ed, "link");
    ed.type_keys("dj<CR>");
    assert!(fs::symlink_metadata(dir.join("link")).is_err());
    assert_eq!(dir.read("sub/c.txt"), "sub/c.txt\n");
}

#[test]
fn the_folder_mmte_runs_in_stays() {
    let (mut ed, _dir) = editor("here");
    let here = std::env::current_dir().unwrap();
    let name = here.file_name().unwrap().to_string_lossy().into_owned();
    ed.explore(&here.parent().unwrap().display().to_string());
    select(&mut ed, &name);
    ed.type_keys("d");
    assert!(ed.ide.menu.is_none());
    assert!(message(&ed).starts_with("mmte is running in"), "{}", message(&ed));
    assert!(Path::new(&here).exists());
}
