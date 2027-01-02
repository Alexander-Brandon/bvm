//! Sessions: what was open comes back.

use std::path::{Path, PathBuf};

use mmte::document::Document;
use mmte::editor::Editor;
use mmte::explorer::Focus;
use mmte::keymap::Action;
use mmte::session::{Start, sessions};

/// A folder with files a, b and c of 50 numbered lines, and one for mmte's state.
fn folders(name: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("mmte-session-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (work, state) = (dir.join("work"), dir.join("state"));
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    for f in ["a", "b", "c"] {
        let text: String = (1..=50).map(|n| format!("{f}{n}\n")).collect();
        std::fs::write(work.join(f), text).unwrap();
    }
    (work, state)
}

fn editor(state: &Path) -> Editor {
    let mut ed = Editor::new(Document::empty());
    ed.set_state_dir(Some(state.to_path_buf()));
    ed.run_ex("set dock dockside=bottom");
    screen(&mut ed);
    ed
}

fn screen(ed: &mut Editor) -> Vec<String> {
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    let buf = term.backend().buffer();
    (0..30)
        .map(|y| (0..100).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

fn name(ed: &Editor) -> String {
    let path = ed.doc.path.as_ref().expect("a file");
    path.file_name().unwrap().to_string_lossy().into_owned()
}

fn labels(ed: &mut Editor) -> Vec<String> {
    ed.tabs().into_iter().map(|t| t.label).collect()
}

fn text(ed: &Editor) -> String {
    ed.doc.text.to_string()
}

fn message(ed: &Editor) -> String {
    ed.message.as_ref().map(|m| m.text.clone()).unwrap_or_default()
}

/// A mmte started in `work`.
fn start(work: &Path, state: &Path, how: Start) -> Editor {
    let mut ed = editor(state);
    ed.start_session(how, work);
    screen(&mut ed);
    ed
}

fn open(ed: &mut Editor, work: &Path, file: &str) {
    ed.run_ex(&format!("e {}", work.join(file).display()));
}

/// As when the terminal window is closed: only what was saved before is left.
fn crash(mut ed: Editor) {
    assert!(ed.save_session());
    drop(ed);
}

fn quit(mut ed: Editor) {
    ed.run_ex("qa!");
    assert!(ed.quit);
    ed.end_session();
}

/// The files mmte keeps for sessions, by their endings.
fn kept(state: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for dir in std::fs::read_dir(state.join("sessions"))
        .into_iter()
        .flatten()
        .flatten()
    {
        for f in std::fs::read_dir(dir.path()).into_iter().flatten().flatten() {
            let name = f.file_name().into_string().unwrap();
            out.push(name.rsplit('.').next().unwrap().to_string());
        }
    }
    out.sort();
    out
}

/// a and c side by side with b open behind them, the cursor in c.
fn busy(work: &Path, state: &Path) -> Editor {
    let mut ed = start(work, state, Start::Last);
    for f in ["a", "b"] {
        ed.run_ex(&format!("e {}", work.join(f).display()));
    }
    ed.type_keys("7Gl");
    ed.run_ex(&format!("e {}", work.join("a").display()));
    ed.type_keys("40G");
    screen(&mut ed);
    ed.run_ex(&format!("vsplit {}", work.join("c").display()));
    ed.type_keys("20Gl");
    screen(&mut ed);
    ed
}

#[test]
fn files_cursors_and_splits_come_back() {
    let (work, state) = folders("back");
    let mut ed = busy(&work, &state);
    ed.run_action(Action::Named("plugins.toggle"));
    let before = screen(&mut ed);
    quit(ed);

    let mut ed = start(&work, &state, Start::Last);
    assert_eq!((name(&ed), ed.line(), ed.col()), ("c".into(), 19, 1));
    assert_eq!(labels(&mut ed), ["a", "b", "c"]);
    assert_eq!(ed.windows.count(), 2);
    // The same rows of both files, and the control panel's page.
    let after = screen(&mut ed);
    assert_eq!(after[1..27], before[1..27]);
    ed.run_action(Action::Named("window.left"));
    assert_eq!((name(&ed), ed.line()), ("a".into(), 39));
    ed.run_action(Action::Named("buffer.2"));
    assert_eq!((name(&ed), ed.line(), ed.col()), ("b".into(), 6, 1));
}

#[test]
fn unsaved_changes_come_back() {
    let (work, state) = folders("unsaved");
    let on_disk = std::fs::read_to_string(work.join("a")).unwrap();
    let mut ed = start(&work, &state, Start::Last);
    open(&mut ed, &work, "b");
    ed.type_keys("ccé wide 界<Esc>");
    open(&mut ed, &work, "a");
    ed.type_keys("GOnew<Esc>ggdd");
    // Still being typed.
    ed.type_keys("ohalf");
    let (a, cursor) = (text(&ed), ed.cursor);
    crash(ed);
    assert_eq!(std::fs::read_to_string(work.join("a")).unwrap(), on_disk);

    let ed = start(&work, &state, Start::Last);
    assert_eq!((name(&ed), text(&ed)), ("a".into(), a.clone()));
    assert!(ed.cursor.abs_diff(cursor) <= 1);
    assert!(ed.doc.is_modified());
    assert_eq!(message(&ed), "resumed 2 files, 2 with unsaved changes");
    // It comes back again and again, until it is saved.
    crash(ed);
    let mut ed = start(&work, &state, Start::Last);
    assert_eq!(text(&ed), a);
    // Undo goes back to the file, and redo to the changes.
    ed.type_keys("u");
    assert_eq!(text(&ed) + "\n", on_disk);
    assert!(!ed.doc.is_modified());
    ed.type_keys("<C-r>");
    ed.run_ex("w");
    assert_eq!(std::fs::read_to_string(work.join("a")).unwrap(), a.clone() + "\n");
    open(&mut ed, &work, "b");
    assert!(text(&ed).starts_with("é wide 界\nb2\n"));
    crash(ed);
    assert_eq!(kept(&state), ["copy", "json", "lock"], "only b's copy is left");
    let ed = start(&work, &state, Start::Last);
    assert_eq!(message(&ed), "resumed 2 files, 1 with unsaved changes");
}

#[test]
fn changes_dropped_on_purpose_stay_dropped() {
    let (work, state) = folders("dropped");
    let mut ed = start(&work, &state, Start::Last);
    open(&mut ed, &work, "a");
    ed.type_keys("dd");
    assert!(ed.save_session());
    assert_eq!(kept(&state), ["copy", "json", "lock"]);
    quit(ed);
    assert_eq!(kept(&state), ["json", "lock"]);
    let mut ed = start(&work, &state, Start::Last);
    assert!(text(&ed).starts_with("a1\n") && !ed.doc.is_modified());
    // Closing the file drops them too.
    open(&mut ed, &work, "b");
    ed.type_keys("dd");
    ed.save_session();
    ed.run_ex("bd!");
    crash(ed);
    assert_eq!(kept(&state), ["json", "lock"]);
}

#[test]
fn a_file_with_changes_that_was_changed_or_deleted_since() {
    let (work, state) = folders("conflict");
    let mut ed = start(&work, &state, Start::Last);
    open(&mut ed, &work, "a");
    ed.type_keys("ccmine<Esc>");
    open(&mut ed, &work, "b");
    ed.type_keys("ccalso mine<Esc>");
    crash(ed);
    std::fs::write(work.join("a"), "theirs\n").unwrap();
    std::fs::remove_file(work.join("b")).unwrap();

    let mut ed = start(&work, &state, Start::Last);
    assert!(text(&ed).starts_with("also mine\nb2\n"), "deleted, but not lost");
    ed.run_ex("1w");
    assert!(message(&ed).contains("deleted"));
    ed.run_ex("w");
    assert!(message(&ed).contains("deleted"));
    assert!(!work.join("b").exists());
    open(&mut ed, &work, "a");
    assert!(text(&ed).starts_with("mine\na2\n"));
    // Saving doesn't quietly replace what the other program wrote.
    ed.run_ex("w");
    assert!(message(&ed).starts_with("W12"), "{}", message(&ed));
    assert_eq!(std::fs::read_to_string(work.join("a")).unwrap(), "theirs\n");
    ed.type_keys("u");
    assert_eq!(text(&ed), "theirs");
}

#[test]
fn a_buffer_without_a_name() {
    let (work, state) = folders("noname");
    let mut ed = start(&work, &state, Start::Last);
    ed.type_keys("ijust a note<Esc>");
    crash(ed);
    let ed = start(&work, &state, Start::Last);
    assert!(ed.doc.path.is_none() && ed.doc.is_modified());
    assert_eq!(text(&ed), "just a note");
}

#[test]
fn writing_all_and_quitting_keeps_text_without_a_name() {
    for command in ["wqa", "xa"] {
        let (work, state) = folders(&format!("noname-{command}"));
        let mut ed = start(&work, &state, Start::Last);
        ed.type_keys("ijust a note<Esc>");
        // The same with the note in the background.
        open(&mut ed, &work, "a");
        ed.type_keys("ccmine<Esc>");
        ed.run_ex(command);
        assert!(!ed.quit);
        let said = message(&ed);
        assert!(
            said.starts_with("E32: ") && said.ends_with("keeps it in the session)"),
            "{said}"
        );
        assert!(
            std::fs::read_to_string(work.join("a"))
                .unwrap()
                .starts_with("mine\na2\n")
        );

        ed.run_ex(&format!("{command}!"));
        assert!(ed.quit);
        ed.end_session();
        drop(ed);
        let mut ed = start(&work, &state, Start::Last);
        assert_eq!(name(&ed), "a");
        assert!(!ed.doc.is_modified());
        assert_eq!(ed.modified_parked(), ["[No Name]"]);
        // In its old place, and it can be shown.
        assert_eq!(labels(&mut ed), ["[No Name]", "a"]);
        ed.run_ex("bn");
        assert_eq!(text(&ed), "just a note");
        // Dropped on purpose, it is gone.
        ed.run_ex("qa!");
        ed.end_session();
        drop(ed);
        assert!(start(&work, &state, Start::Last).modified_parked().is_empty());
    }
    // The note is the only thing open.
    let (work, state) = folders("noname-only");
    let mut ed = start(&work, &state, Start::Last);
    ed.type_keys("ijust a note<Esc>");
    ed.run_ex("wqa");
    assert!(!ed.quit);
    ed.run_ex("wqa!");
    ed.end_session();
    drop(ed);
    let ed = start(&work, &state, Start::Last);
    assert_eq!(text(&ed), "just a note");
    assert!(ed.doc.is_modified());
}

#[test]
fn writing_all_without_a_session_says_what_is_lost() {
    let mut ed = Editor::new(Document::empty());
    ed.type_keys("ijust a note<Esc>:wqa<CR>");
    assert!(!ed.quit);
    assert_eq!(
        message(&ed),
        "E32: Some text has no file name (:w NAME saves it, :wqall! loses it)"
    );
    ed.run_ex("wqa!");
    assert!(ed.quit);
}

#[test]
fn a_new_one_and_a_named_one() {
    let (work, state) = folders("named");
    let mut ed = start(&work, &state, Start::Last);
    open(&mut ed, &work, "a");
    ed.type_keys("ccfirst<Esc>");
    ed.run_ex("session name one");
    crash(ed);
    // A new one starts empty and leaves the other alone.
    let mut ed = start(&work, &state, Start::New(Some("two".into())));
    assert!(ed.doc.path.is_none() && !ed.doc.is_modified());
    open(&mut ed, &work, "b");
    ed.type_keys("ccsecond<Esc>");
    // Going to another and back takes the unsaved changes along.
    ed.run_ex("session one");
    assert!(name(&ed) == "a" && text(&ed).starts_with("first\n"));
    assert_eq!(labels(&mut ed), ["a"]);
    ed.run_ex("session two");
    assert!(name(&ed) == "b" && text(&ed).starts_with("second\n"));
    ed.run_ex("session none");
    assert!(message(&ed).contains("no session called none"));
    assert_eq!(name(&ed), "b");
    ed.run_ex("session new");
    assert!(ed.doc.path.is_none());
    ed.run_ex("session two");
    crash(ed);

    let ed = start(&work, &state, Start::Last);
    assert_eq!(name(&ed), "b", "the last used");
    drop(ed);
    let mut ed = start(&work, &state, Start::Named("one".into()));
    assert!(text(&ed).starts_with("first\n"));
    // The list, with this one first.
    ed.run_ex("session");
    let rows = screen(&mut ed).join("\n");
    for part in [
        "Sessions (2)",
        "one: a",
        "two: b",
        "1 unsaved, this one",
        "1 unsaved, just now",
    ] {
        assert!(rows.contains(part), "{part} in\n{rows}");
    }
    ed.type_keys("two<CR>");
    assert_eq!(name(&ed), "b");
    let ed = start(&work, &state, Start::Choose);
    assert!(ed.doc.path.is_none() && ed.ide.menu.is_some());
}

#[test]
fn two_at_once() {
    let (work, state) = folders("two");
    let mut first = start(&work, &state, Start::Last);
    open(&mut first, &work, "a");
    first.type_keys("ccfirst<Esc>");
    first.save_session();
    // The second gets one of its own, and can't take the first's.
    let mut second = start(&work, &state, Start::Last);
    assert!(second.doc.path.is_none());
    assert!(message(&second).contains("open in another mmte"));
    open(&mut second, &work, "a");
    assert!(text(&second).starts_with("a1\n"));
    first.run_ex("session name mine");
    second.run_ex("session mine");
    assert!(message(&second).contains("open in another mmte"));
    second.type_keys("ccsecond<Esc>");
    crash(first);
    crash(second);
    let all = sessions(&state, &work);
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|s| s.unsaved.len() == 1 && !s.busy));
    let ed = start(&work, &state, Start::Named("mine".into()));
    assert!(text(&ed).starts_with("first\n"));
}

#[test]
fn a_file_named_on_the_command_line() {
    let (work, state) = folders("single");
    let mut ed = busy(&work, &state);
    ed.save_session();
    quit(ed);
    // Without unsaved changes it leaves nothing, and the folder's stays.
    let file = work.join("b");
    let run = || {
        let mut ed = Editor::new(Document::open(&file, None).unwrap());
        ed.set_state_dir(Some(state.clone()));
        screen(&mut ed);
        ed.start_session(Start::File(file.clone()), &work);
        ed
    };
    let mut ed = run();
    assert!(ed.save_session());
    assert_eq!(kept(&state), ["json", "lock", "lock"]);
    ed.type_keys("cckeep me<Esc>");
    crash(ed);
    assert_eq!(kept(&state), ["copy", "json", "json", "lock", "lock"]);
    let ed = start(&work, &state, Start::Last);
    assert_eq!(name(&ed), "c", "the folder's own");
    drop(ed);
    let ed = run();
    assert!(text(&ed).starts_with("keep me\n"));
    quit(ed);
    assert_eq!(kept(&state), ["json", "lock"]);
    // One that has unsaved changes in the folder's session says so.
    let mut ed = start(&work, &state, Start::Last);
    open(&mut ed, &work, "b");
    ed.type_keys("dd");
    crash(ed);
    assert!(message(&run()).contains("has unsaved changes to this file"));
}

#[test]
fn turned_off_broken_or_empty() {
    let (work, state) = folders("off");
    let mut ed = editor(&state);
    ed.opts.set("nosession").unwrap();
    ed.start_session(Start::Last, &work);
    open(&mut ed, &work, "a");
    assert!(!ed.save_session());
    ed.end_session();
    assert!(kept(&state).is_empty());

    quit(busy(&work, &state));
    let dir = std::fs::read_dir(state.join("sessions"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let json = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "json"))
        .unwrap();
    let a = work.join("a");
    let odd = format!(
        "{{\"files\": [1, {{}}, {{\"path\": {a:?}, \"line\": 9e99, \"copy\": \"../x\", \"disk\": [1]}}], \"windows\": {{\"parts\": [3, {{\"parts\": []}}]}}}}"
    );
    std::fs::write(&json, odd).unwrap();
    let ed = start(&work, &state, Start::Last);
    assert_eq!(name(&ed), "a");
    drop(ed);
    for bad in ["{\"files\": [", "{\"files\": 3}", "", "{\"files\": []}"] {
        std::fs::write(&json, bad).unwrap();
        assert!(start(&work, &state, Start::Last).doc.path.is_none(), "{bad}");
    }
    // With every file closed there is nothing to come back to.
    let mut ed = start(&work, &state, Start::New(None));
    open(&mut ed, &work, "a");
    ed.save_session();
    let before = sessions(&state, &work).len();
    ed.run_ex("bd");
    ed.save_session();
    assert_eq!(sessions(&state, &work).len(), before - 1);
}

#[test]
fn old_ones_go_but_not_with_unsaved_changes() {
    let (work, state) = folders("old");
    for i in 0..24 {
        let mut ed = start(&work, &state, Start::New((i == 0).then(|| "named".into())));
        open(&mut ed, &work, "a");
        if i == 1 {
            ed.type_keys("dd");
        }
        crash(ed);
    }
    quit(start(&work, &state, Start::Last));
    let all = sessions(&state, &work);
    assert_eq!(all.len(), 22);
    assert!(all.iter().any(|s| s.name.is_some()) && all.iter().any(|s| !s.unsaved.is_empty()));
}

#[test]
fn a_restart_takes_everything_along() {
    let (work, state) = folders("restart");
    let mut ed = busy(&work, &state);
    ed.run_ex("session name mine");
    ed.run_ex("restart");
    assert!(ed.quit && ed.restart_requested);
    ed.save_for_restart();
    ed.end_session();
    // However it was started, and in the same session.
    let mut ed = start(&work, &state, Start::File(work.join("b")));
    assert_eq!((name(&ed), ed.windows.count()), ("c".into(), 2));
    ed.type_keys("dd");
    crash(ed);
    let all = sessions(&state, &work);
    assert_eq!((all.len(), all[0].unsaved.len()), (1, 1));
    // Once.
    let ed = start(&work, &state, Start::New(None));
    assert!(ed.doc.path.is_none());
}

fn restarted(mut ed: Editor, work: &Path, state: &Path, how: Start) -> Editor {
    ed.run_ex("restart");
    assert!(ed.quit && ed.restart_requested, "{}", message(&ed));
    ed.save_for_restart();
    ed.end_session();
    drop(ed);
    start(work, state, how)
}

#[test]
fn a_restart_keeps_unsaved_changes() {
    let (work, state) = folders("restart-unsaved");
    let on_disk = std::fs::read_to_string(work.join("a")).unwrap();
    let mut ed = busy(&work, &state);
    // In the current file, and in one behind it.
    ed.type_keys("dd");
    let c = text(&ed);
    open(&mut ed, &work, "a");
    ed.type_keys("ggccchanged<Esc>");
    let a = text(&ed);
    // However mmte was started, and one restart after another.
    let ed = restarted(ed, &work, &state, Start::New(None));
    let mut ed = restarted(ed, &work, &state, Start::New(None));
    assert_eq!((name(&ed), text(&ed)), ("a".into(), a));
    assert!(ed.doc.is_modified());
    assert_eq!(std::fs::read_to_string(work.join("a")).unwrap(), on_disk);
    ed.type_keys("u");
    assert_eq!(text(&ed) + "\n", on_disk);
    open(&mut ed, &work, "c");
    assert_eq!(text(&ed), c);
    assert_eq!(sessions(&state, &work).len(), 1);
    // Quitting on purpose still drops them.
    quit(ed);
    assert_eq!(kept(&state), ["json", "lock"]);
}

#[test]
fn a_restart_keeps_text_without_a_file() {
    let (work, state) = folders("restart-unnamed");
    let mut ed = start(&work, &state, Start::Last);
    ed.type_keys("inotes<Esc>");
    let ed = restarted(ed, &work, &state, Start::Last);
    assert!(ed.doc.path.is_none() && ed.doc.is_modified());
    assert_eq!(text(&ed), "notes");
}

#[test]
fn a_restart_of_one_file_keeps_its_changes() {
    let (work, state) = folders("restart-file");
    let file = || Start::File(work.join("a"));
    let mut ed = start(&work, &state, file());
    open(&mut ed, &work, "a");
    ed.type_keys("dd");
    let a = text(&ed);
    let mut ed = restarted(ed, &work, &state, file());
    assert_eq!((name(&ed), text(&ed)), ("a".into(), a.clone()));
    ed.run_ex("w");
    // With nothing unsaved it has no session, and opens all the same.
    let ed = restarted(ed, &work, &state, file());
    assert_eq!((name(&ed), text(&ed), ed.doc.is_modified()), ("a".into(), a, false));
    assert!(sessions(&state, &work).is_empty());
}

#[test]
fn a_restart_stays_when_changes_cant_be_kept() {
    let (work, state) = folders("restart-off");
    let mut ed = editor(&state);
    ed.opts.set("nosession").unwrap();
    ed.start_session(Start::Last, &work);
    open(&mut ed, &work, "a");
    ed.type_keys("dd");
    ed.run_ex("restart");
    assert!(!ed.quit && message(&ed).starts_with("E37: No copy could be kept"));
    ed.run_ex("restart!");
    assert!(ed.quit && ed.restart_requested);
}

/// The rows of the sessions page under its title, without the empty ones.
fn page(ed: &mut Editor) -> Vec<String> {
    let rows = screen(ed);
    let at = rows[0].find("│ Sessions").expect("the page");
    let at = rows[0][..at].chars().count() + 1;
    rows[1..27]
        .iter()
        .map(|r| {
            r.chars()
                .skip(at)
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|r| !r.is_empty())
        .collect()
}

fn names(state: &Path, work: &Path) -> Vec<String> {
    let mut all: Vec<String> = sessions(state, work).into_iter().filter_map(|s| s.name).collect();
    all.sort();
    all
}

#[test]
fn session_makes_one_or_goes_to_it() {
    let (work, state) = folders("goto");
    let mut ed = start(&work, &state, Start::Last);
    ed.type_keys(":Session api<CR>");
    assert_eq!(message(&ed), "a new session: api");
    open(&mut ed, &work, "a");
    ed.type_keys("ccmine<Esc>");
    ed.type_keys(":Session web<CR>");
    assert!(ed.doc.path.is_none() && !ed.doc.is_modified());
    // Going back finds it as it was, and an empty one is there too.
    ed.type_keys(":Session api<CR>");
    assert_eq!(message(&ed), "session api");
    assert!(name(&ed) == "a" && text(&ed).starts_with("mine\n") && ed.doc.is_modified());
    ed.type_keys(":Session web<CR>");
    assert_eq!(message(&ed), "session web");
    assert!(ed.doc.path.is_none());
    assert_eq!(names(&state, &work), ["api", "web"]);
    ed.type_keys(":Session web<CR>");
    assert_eq!(message(&ed), "this is the session you are in");
    // The empty one is also the last used.
    crash(ed);
    let mut ed = start(&work, &state, Start::Last);
    assert!(ed.doc.path.is_none());
    ed.run_ex("Session web");
    assert_eq!(message(&ed), "this is the session you are in");
}

#[test]
fn session_delete() {
    let (work, state) = folders("delete");
    let mut ed = start(&work, &state, Start::Last);
    let on_disk = std::fs::read_to_string(work.join("a")).unwrap();
    for (session, file) in [("one", "a"), ("two", "b"), ("three", "c")] {
        ed.run_ex(&format!("Session {session}"));
        open(&mut ed, &work, file);
    }
    ed.type_keys(":Session_Delete two<CR>");
    assert_eq!(message(&ed), "deleted session two");
    assert_eq!(
        (names(&state, &work), name(&ed)),
        (vec!["one".into(), "three".into()], "c".into())
    );
    ed.run_ex("Session_Delete two");
    assert!(message(&ed).contains("no session called two"));
    ed.run_ex("Session_Delete");
    assert!(message(&ed).starts_with("E471"));

    // Unsaved changes need a !, and only mmte's copy goes.
    ed.run_ex("Session one");
    ed.type_keys("dd");
    ed.run_ex("Session three");
    ed.run_ex("Session_Delete one");
    assert!(message(&ed).starts_with("E37: one has unsaved changes"));
    ed.run_ex("Session_Delete! one");
    assert_eq!(names(&state, &work), ["three"]);
    assert_eq!(kept(&state), ["json", "lock"]);
    assert_eq!(std::fs::read_to_string(work.join("a")).unwrap(), on_disk);

    // The one that is open: on to the last used, or a new one.
    ed.run_ex("Session four");
    open(&mut ed, &work, "a");
    ed.type_keys("dd");
    ed.run_ex("Session_Delete four");
    assert!(message(&ed).starts_with("E37") && name(&ed) == "a");
    ed.run_ex("Session_Delete! four");
    assert_eq!((message(&ed).as_str(), name(&ed)), ("deleted session four", "c".into()));
    ed.run_ex("Session_Delete three");
    assert!(ed.doc.path.is_none() && !ed.doc.is_modified());
    ed.save_session();
    assert!(sessions(&state, &work).is_empty());

    // Not from under another mmte.
    ed.run_ex("Session mine");
    let mut other = start(&work, &state, Start::New(None));
    other.run_ex("Session_Delete! mine");
    assert!(message(&other).contains("open in another mmte"));
    assert_eq!(names(&state, &work), ["mine"]);
}

#[test]
fn the_sessions_page() {
    let (work, state) = folders("page");
    let mut ed = start(&work, &state, Start::Last);
    open(&mut ed, &work, "a");
    ed.run_ex("Session web");
    open(&mut ed, &work, "b");
    ed.type_keys("dd");
    // This session remembers another page of the panel.
    ed.run_action(Action::Named("plugins.toggle"));
    ed.run_ex("Session api");
    ed.run_ex("Session");
    assert_eq!(ed.focus, Focus::Sessions);
    assert_eq!(page(&mut ed), ["api", "web +", "a"]);
    // From one to the next, with the page and its order staying.
    ed.type_keys("j<CR>");
    assert_eq!((name(&ed), ed.focus), ("b".into(), Focus::Editor));
    assert_eq!(page(&mut ed), ["api", "web +", "a"]);
    ed.run_ex("Session");
    ed.type_keys("G<CR>");
    assert_eq!((name(&ed), ed.focus), ("a".into(), Focus::Editor));
    assert_eq!(page(&mut ed), ["api", "web +", "a"]);

    // n asks for a name, and d asks first.
    ed.run_ex("Session");
    ed.type_keys("nbig one<CR>");
    assert_eq!(page(&mut ed), ["api", "big one", "web +", "a"]);
    ed.run_ex("Session");
    ed.type_keys("Gkd<CR>");
    assert_eq!(page(&mut ed), ["api", "big one", "web +", "a"], "Enter keeps it");
    ed.type_keys("dj<CR>");
    assert_eq!(page(&mut ed), ["api", "big one", "a"]);
    assert_eq!(ed.focus, Focus::Sessions);
    ed.type_keys("q");
    assert!(!ed.sessions_shown() && ed.focus == Focus::Editor);

    // One that another mmte has open says so and stays shut.
    let mut other = start(&work, &state, Start::Named("api".into()));
    ed.run_ex("Session");
    assert_eq!(page(&mut ed), ["api in use", "big one", "a"]);
    ed.type_keys("g<CR>");
    assert!(message(&ed).contains("open in another mmte"));
    other.run_ex("Session_Delete api");
    ed.type_keys("g<CR>");
    assert_eq!(message(&ed), "that session is gone");
    // The other mmte went on to the last used one.
    assert_eq!(page(&mut ed), ["big one", "a in use"]);

    ed.opts.set("nosession").unwrap();
    ed.run_ex("Session x");
    assert!(message(&ed).starts_with("sessions are off"));
}

#[test]
fn the_sessions_page_with_the_mouse() {
    use ratatui_crossterm::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind as Kind};
    let (work, state) = folders("mouse");
    let mut ed = start(&work, &state, Start::Last);
    ed.run_ex("set mouse dockside=right");
    ed.run_ex("Session one");
    open(&mut ed, &work, "a");
    ed.run_ex("Session two");
    let click = |ed: &mut Editor, column, row| {
        screen(ed);
        for kind in [Kind::Down(MouseButton::Left), Kind::Up(MouseButton::Left)] {
            let modifiers = KeyModifiers::NONE;
            ed.handle_mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers,
            });
        }
    };
    let rows = screen(&mut ed);
    let icon = rows
        .iter()
        .position(|r| r.ends_with("│ S "))
        .expect("its icon in the dock") as u16;
    click(&mut ed, 98, icon);
    assert!(ed.sessions_shown());
    assert_eq!(page(&mut ed)[0].split(' ').next(), Some("one"));
    click(&mut ed, 80, 1);
    assert!(ed.doc.path.is_none(), "a click only selects");
    click(&mut ed, 80, 1);
    assert_eq!(name(&ed), "a");
    click(&mut ed, 98, icon);
    assert!(!ed.sessions_shown());
}

#[test]
fn the_default_one_is_called_after_the_repository() {
    let (work, state) = folders("repo");
    // One from before the folder was a repository.
    let mut ed = start(&work, &state, Start::Last);
    open(&mut ed, &work, "a");
    crash(ed);
    assert!(names(&state, &work).is_empty());
    std::fs::create_dir(work.join(".git")).unwrap();
    let mut ed = start(&work, &state, Start::Last);
    assert_eq!(name(&ed), "a", "the same session");
    assert_eq!(page_of(&mut ed), ["work"]);
    ed.save_session();
    // A second mmte at the same time doesn't take the name again.
    let mut second = start(&work, &state, Start::Last);
    open(&mut second, &work, "b");
    crash(second);
    assert_eq!(names(&state, &work), ["work"]);
    // One with a name keeps it, and --new without one has none.
    ed.run_ex("session name mine");
    quit(ed);
    let ed = start(&work, &state, Start::Last);
    assert_eq!(names(&state, &work), ["mine"]);
    quit(ed);
    let mut ed = start(&work, &state, Start::New(None));
    open(&mut ed, &work, "c");
    assert!(ed.save_session());
    assert_eq!(names(&state, &work), ["mine"]);

    // From a folder further down it is the repository's name too.
    let sub = work.join("deep/er");
    std::fs::create_dir_all(&sub).unwrap();
    let mut ed = start(&sub, &state, Start::Last);
    assert_eq!(page_of(&mut ed), ["work"]);
}

/// Opens the sessions page for its rows.
fn page_of(ed: &mut Editor) -> Vec<String> {
    ed.run_ex("Session");
    page(ed)
}

#[test]
fn breakpoints_come_back() {
    let (work, state) = folders("breakpoints");
    let begin = |how: Start| {
        let mut ed = editor(&state);
        ed.plugins = mmte::plugins::Plugins::new(mmte::plugins::BUILT_IN);
        let mut cfg = mmte::config::Config::load(Path::new("/nonexistent"));
        cfg.plugins = vec!["debug".into()];
        ed.plugins.configure(&cfg);
        ed.start_session(how, &work);
        ed.plugin_tick();
        ed
    };
    let signs = |ed: &mut Editor| -> Vec<String> {
        let rows = screen(ed).into_iter();
        let marked = rows.filter(|r| r.contains('●') || r.contains('◆'));
        marked
            .map(|r| r.split_whitespace().take(3).collect::<Vec<_>>().join(" "))
            .collect()
    };
    let mut ed = begin(Start::Last);
    open(&mut ed, &work, "a");
    ed.plugin_tick();
    ed.type_keys("3G");
    ed.run_ex("DebugBreak");
    ed.type_keys("5G");
    ed.run_ex("DebugBreak n > 1");
    // Two lines above them move them.
    ed.type_keys("ggOnew<CR>new<Esc>");
    ed.plugin_tick();
    let there = signs(&mut ed);
    assert!(
        there.len() == 2 && there[0].starts_with('●') && there[0].ends_with("a3"),
        "{there:?}"
    );
    assert!(there[1].starts_with('◆') && there[1].ends_with("a5"), "{there:?}");
    crash(ed);

    let mut ed = begin(Start::Last);
    assert_eq!(signs(&mut ed).len(), 2);
    assert_eq!(name(&ed), "a");
    assert!(signs(&mut ed)[1].ends_with("a5"));
    // After quitting too, in the order mmte does it.
    ed.quit = true;
    ed.plugins.stop();
    ed.end_session();
    let mut ed = begin(Start::Last);
    ed.plugin_tick();
    assert_eq!(signs(&mut ed).len(), 2);
    // Another session has its own.
    ed.run_ex("Session other");
    open(&mut ed, &work, "a");
    ed.plugin_tick();
    assert!(signs(&mut ed).is_empty());
}

#[test]
fn deleted_original_keeps_its_recovered_line_endings() {
    let (work, state) = folders("missing-endings");
    let file = work.join("a");
    std::fs::write(&file, "a\r\nb").unwrap();
    let mut ed = start(&work, &state, Start::Last);
    open(&mut ed, &work, "a");
    ed.type_keys("Ax<Esc>");
    crash(ed);
    std::fs::remove_file(&file).unwrap();
    let mut ed = start(&work, &state, Start::Last);
    ed.run_ex("wq");
    assert!(!ed.quit && ed.doc.is_modified() && !file.exists());
    ed.run_ex("w!");
    assert_eq!(std::fs::read(&file).unwrap(), b"ax\r\nb");
}
