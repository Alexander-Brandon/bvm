//! Searches with a `git` that prints nothing for 6 seconds: no key may wait for
//! it, and every time limit holds. On its own, as it changes PATH for the
//! whole process.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use mmte::document::Document;
use mmte::editor::Editor;
use mmte::keymap::Action;

#[test]
fn a_silent_search_never_blocks_a_key() {
    let dir = std::env::temp_dir().join(format!("mmte-slow-search-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("bin")).unwrap();
    fs::write(dir.join("a.txt"), "needle\n").unwrap();
    let git = dir.join("bin/git");
    // Not `exec`: `sleep` outlives a killed `git` and holds its output open.
    fs::write(&git, "#!/bin/sh\nsleep 6\n").unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var("PATH").unwrap();
    // SAFETY: the only test in this program, and no other thread runs yet.
    unsafe { std::env::set_var("PATH", format!("{}:{path}", dir.join("bin").display())) };

    let mut ed = Editor::new(Document::open(&dir.join("a.txt"), None).unwrap());
    ed.regs.use_clipboard = false;
    let (tx, rx) = mpsc::channel();
    ed.finds.set_notify(Arc::new(move |f| drop(tx.send(f))));

    // `find.files` gives up on git after its limit, then walks the folder.
    let files = {
        let dir = dir.clone();
        std::thread::spawn(move || {
            let start = Instant::now();
            (mmte::finder::list_files(&dir), start.elapsed())
        })
    };

    let mut slowest = Duration::ZERO;
    let mut timed = |ed: &mut Editor, f: &dyn Fn(&mut Editor)| {
        let start = Instant::now();
        f(ed);
        slowest = slowest.max(start.elapsed());
    };
    timed(&mut ed, &|ed| ed.run_action(Action::Named("find.grep")));
    for key in ["n", "e", "<BS>", "e", "<C-u>", "x", "y"] {
        timed(&mut ed, &|ed| ed.type_keys(key));
        // The pause after which a search starts, stopping the one before.
        std::thread::sleep(Duration::from_millis(60));
        timed(&mut ed, &|ed| ed.on_timeout());
    }
    // Closed while searching, and opened again.
    timed(&mut ed, &|ed| ed.type_keys("<Esc>"));
    assert!(ed.ide.menu.is_none());
    timed(&mut ed, &|ed| ed.run_action(Action::Named("find.grep")));
    timed(&mut ed, &|ed| ed.type_keys("z"));
    std::thread::sleep(Duration::from_millis(60));
    let start = Instant::now();
    timed(&mut ed, &|ed| ed.on_timeout());
    assert!(slowest < Duration::from_millis(100), "a key took {slowest:?}");

    // Only the last search answers, once its time is up.
    let found = rx.recv_timeout(Duration::from_secs(8)).expect("an answer");
    let took = start.elapsed();
    assert!(took < Duration::from_millis(5800), "the search took {took:?}");
    ed.search_found(found);
    assert!(rx.try_recv().is_err());
    assert!(ed.ide.menu.as_ref().unwrap().items.is_empty());

    let (files, took) = files.join().unwrap();
    assert!(files.contains(&"a.txt".to_string()), "{files:?}");
    assert!(took < Duration::from_millis(3500), "listing took {took:?}");
}
