//! The buffer list: `:ls`, `:b`, `:bn`, `:bp`, `:bd`.

use std::fs;
use std::path::PathBuf;

use mmte::document::Document;
use mmte::editor::Editor;

/// Files a, b and c opened in that order; c is shown.
fn three_files(name: &str) -> (Editor, PathBuf) {
    let dir = std::env::temp_dir().join(format!("mmte-buffers-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for f in ["a.txt", "b.txt", "c.txt"] {
        fs::write(dir.join(f), format!("{f}\n")).unwrap();
    }
    let mut ed = Editor::new(Document::open(&dir.join("a.txt"), None).unwrap());
    ed.regs.use_clipboard = false;
    for f in ["b.txt", "c.txt"] {
        ed.run_ex(&format!("e {}", dir.join(f).display()));
    }
    (ed, dir)
}

fn shown(ed: &Editor) -> String {
    ed.doc
        .path
        .as_ref()
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into()
}

fn message(ed: &Editor) -> String {
    ed.message.as_ref().map(|m| m.text.clone()).unwrap_or_default()
}

#[test]
fn numbers_and_cycling() {
    let (mut ed, _) = three_files("cycle");
    let list = ed.buffers();
    let numbers: Vec<(usize, bool)> = list.iter().map(|b| (b.number, b.current)).collect();
    assert_eq!(numbers, [(1, false), (2, false), (3, true)]);

    ed.run_ex("bn");
    assert_eq!(shown(&ed), "a.txt");
    ed.run_ex("bp");
    assert_eq!(shown(&ed), "c.txt");
    ed.run_ex("bp 2");
    assert_eq!(shown(&ed), "a.txt");
    ed.run_ex("b 2");
    assert_eq!(shown(&ed), "b.txt");
    ed.run_ex("b c.txt");
    assert_eq!(shown(&ed), "c.txt");
    ed.run_ex("b txt");
    assert!(message(&ed).starts_with("E93"), "{}", message(&ed));
    ed.run_ex("b 9");
    assert!(message(&ed).starts_with("E86"), "{}", message(&ed));
}

#[test]
fn ls_opens_a_picker_on_the_previous_file() {
    let (mut ed, _) = three_files("ls");
    ed.type_keys(":ls<CR>");
    let menu = ed.ide.menu.as_ref().unwrap();
    assert_eq!(menu.items.len(), 3);
    assert!(menu.items[2].0.contains("% "), "{:?}", menu.items);
    // b was shown before c.
    assert_eq!(menu.selected, 1);
    ed.type_keys("<CR>");
    assert_eq!(shown(&ed), "b.txt");
    ed.type_keys(":ls<CR>gg<CR>");
    assert_eq!(shown(&ed), "a.txt");
}

#[test]
fn delete_buffers() {
    let (mut ed, _) = three_files("delete");
    ed.type_keys("x");
    ed.run_ex("bd");
    assert!(message(&ed).starts_with("E89"), "{}", message(&ed));
    assert_eq!(shown(&ed), "c.txt");
    // Forced: c's change is dropped and b, shown before it, comes back.
    ed.run_ex("bd!");
    assert_eq!(shown(&ed), "b.txt");
    assert_eq!(ed.buffers().len(), 2);
    ed.run_ex("bd 1");
    assert_eq!(ed.buffers().iter().map(|b| b.number).collect::<Vec<_>>(), [2]);
    // The last one gives way to an empty buffer.
    ed.run_ex("bd");
    assert!(ed.doc.path.is_none());
    assert!(ed.buffers().is_empty());
    // Numbers are never reused.
    ed.run_ex("b a");
    assert!(message(&ed).starts_with("E94"), "{}", message(&ed));
}

/// Two looks: a change is only taken once it has stopped changing.
fn look(ed: &mut Editor) {
    ed.check_disk();
    ed.check_disk();
}

#[test]
fn files_changed_elsewhere() {
    let (mut ed, dir) = three_files("disk");
    let (b, c) = (dir.join("b.txt"), dir.join("c.txt"));
    fs::write(&c, "one\ntwo\nthree\n").unwrap();
    ed.check_disk();
    assert_eq!(ed.doc.full_text(), "c.txt\n", "may still be being written");
    ed.check_disk();
    assert_eq!(ed.doc.full_text(), "one\ntwo\nthree\n");
    assert!(message(&ed).contains("read again"), "{}", message(&ed));
    assert!(!ed.doc.is_modified());

    // The cursor stays on its line, and undo goes back past the reload.
    ed.type_keys("Gx");
    ed.run_ex("w");
    fs::write(&c, "zero\none\ntwo\nhree\n").unwrap();
    look(&mut ed);
    assert_eq!(ed.line(), 3);
    ed.type_keys("u");
    assert_eq!(ed.doc.full_text(), "one\ntwo\nhree\n");
    assert!(ed.doc.is_modified());

    // Unsaved changes are kept, with one warning; :w still refuses.
    fs::write(&c, "theirs, longer than before\n").unwrap();
    look(&mut ed);
    assert!(message(&ed).starts_with("W12"), "{}", message(&ed));
    assert_eq!(ed.doc.full_text(), "one\ntwo\nhree\n");
    ed.message = None;
    look(&mut ed);
    assert!(ed.message.is_none());
    ed.run_ex("w");
    assert!(message(&ed).starts_with("W12"), "{}", message(&ed));
    ed.run_ex("e!");
    assert_eq!(ed.doc.full_text(), "theirs, longer than before\n");

    // A file in the background, and never in the middle of a command.
    fs::write(&b, "b, changed\r\n").unwrap();
    fs::write(&c, "again\n").unwrap();
    ed.type_keys("d");
    look(&mut ed);
    assert_eq!(ed.doc.full_text(), "theirs, longer than before\n");
    ed.type_keys("<Esc>");
    look(&mut ed);
    assert_eq!(ed.doc.full_text(), "again\n");
    ed.run_ex(&format!("e {}", b.display()));
    assert_eq!(ed.doc.full_text(), "b, changed\n");
    ed.type_keys("x");
    ed.run_ex("w");
    assert_eq!(fs::read(&b).unwrap(), b", changed\r\n");

    // Not text any more, deleted, or turned off: left as it was.
    fs::write(&b, [0xff, 0xfe, 0]).unwrap();
    look(&mut ed);
    assert!(message(&ed).contains("can't be read"), "{}", message(&ed));
    assert_eq!(ed.doc.full_text(), ", changed\n");
    fs::remove_file(&b).unwrap();
    look(&mut ed);
    ed.run_ex("set noautoread");
    fs::write(&b, "off\n").unwrap();
    look(&mut ed);
    assert_eq!(ed.doc.full_text(), ", changed\n");
}

fn rows(ed: &mut Editor, w: u16, h: u16) -> Vec<String> {
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(w, h)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    let buf = term.backend().buffer();
    (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect()
}

#[test]
fn tabs_along_the_top() {
    let (mut ed, dir) = three_files("tabs");
    ed.type_keys("x");
    let r = rows(&mut ed, 60, 8);
    assert_eq!(r[0], " 1 a.txt  2 b.txt  3 c.txt +");
    assert!(r[1].ends_with(" .txt"), "the text starts below: {r:?}");
    assert_eq!(ed.view.height, 5);

    // By place, after a closed file too, though buffer numbers have a gap.
    ed.run_ex("bd 1");
    assert_eq!(rows(&mut ed, 60, 8)[0], " 1 b.txt  2 c.txt +");
    ed.run_action(mmte::keymap::Action::Named("buffer.1"));
    assert_eq!(shown(&ed), "b.txt");
    ed.run_action(mmte::keymap::Action::Named("buffer.7"));
    assert_eq!(
        (shown(&ed), message(&ed)),
        ("b.txt".into(), "no buffer at place 7".into())
    );

    // The same name twice gets its folder.
    fs::create_dir(dir.join("sub")).unwrap();
    ed.run_ex(&format!("e {}", dir.join("sub/c.txt").display()));
    let here = dir.file_name().unwrap().to_string_lossy().into_owned();
    let labels: Vec<String> = ed.tabs().into_iter().map(|t| t.label).collect();
    assert_eq!(
        labels,
        ["b.txt".to_string(), format!("{here}/c.txt"), "sub/c.txt".into()]
    );

    // Hidden, and shown for one file only when asked.
    ed.run_ex("set showtabline=0");
    assert!(!rows(&mut ed, 60, 8)[0].contains("b.txt"));
    // Kept when another file is shown, like the other editor-wide options.
    ed.run_ex("set noautoread termsync=no");
    ed.run_ex("bn");
    assert_eq!(
        (ed.opts.showtabline, ed.opts.autoread, ed.opts.termsync.as_str()),
        (0, false, "no")
    );
    ed.run_ex("bd! 2");
    ed.run_ex("bd! 3");
    ed.run_ex("bd! 4");
    ed.run_ex("set showtabline=1");
    assert_eq!(ed.tabs().len(), 1);
    assert!(!rows(&mut ed, 60, 8)[0].contains("[No Name]"));
    ed.run_ex("set showtabline=2");
    assert_eq!(rows(&mut ed, 60, 8)[0], " 1 [No Name]");
}

#[test]
fn tabs_that_do_not_fit() {
    let (mut ed, _) = three_files("narrow");
    // Each takes 9 columns.
    assert_eq!(rows(&mut ed, 27, 8)[0], " 1 a.txt  2 b.txt  3 c.txt");
    assert_eq!(rows(&mut ed, 20, 8)[0], "< 2 b.txt  3 c.txt");
    ed.run_action(mmte::keymap::Action::Named("buffer.1"));
    assert_eq!(rows(&mut ed, 20, 8)[0], " 1 a.txt  2 b.txt  >");
    ed.run_action(mmte::keymap::Action::Named("buffer.2"));
    assert_eq!(rows(&mut ed, 12, 8)[0], "< 2 b.txt  >");
    for w in 8..40 {
        rows(&mut ed, w, 8);
    }
}

/// `:wa` writes what it can and names every file it couldn't; `:wqa` then stays open.
#[test]
fn writing_all_goes_on_after_a_failure() {
    let (mut ed, dir) = three_files("write-all");
    fs::write(dir.join("d.txt"), "d.txt\n").unwrap();
    ed.run_ex(&format!("e {}", dir.join("d.txt").display()));
    ed.run_ex("set noautoread");
    for f in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        ed.run_ex(&format!("b {f}"));
        ed.type_keys("Imy <Esc>");
    }
    // One in the background and the current one.
    for f in ["a.txt", "d.txt"] {
        fs::write(dir.join(f), "changed by another program\n").unwrap();
    }
    let read = |f: &str| fs::read_to_string(dir.join(f)).unwrap();
    for command in ["wa", "wqa"] {
        ed.message = None;
        ed.run_ex(command);
        assert_eq!(read("b.txt"), "my b.txt\n", "{command}");
        assert_eq!(read("c.txt"), "my c.txt\n", "{command}");
        assert_eq!(read("a.txt"), "changed by another program\n", "{command}");
        assert_eq!(read("d.txt"), "changed by another program\n", "{command}");
        let said = message(&ed);
        assert!(said.starts_with("2 files not written: "), "{said}");
        assert!(said.contains("a.txt\"") && said.contains("d.txt\""), "{said}");
        assert!(ed.message.as_ref().unwrap().error);
        assert!(!ed.quit, "{command}");
    }
    ed.run_ex("wa!");
    assert_eq!(
        (read("a.txt"), read("d.txt")),
        ("my a.txt\n".into(), "my d.txt\n".into())
    );
}

fn labels(ed: &mut Editor) -> Vec<String> {
    ed.tabs().into_iter().map(|t| t.label).collect()
}

/// A note without a file name, then files a and b; b is shown.
fn note_and_files(name: &str) -> (Editor, PathBuf) {
    let (_, dir) = three_files(name);
    let mut ed = Editor::new(Document::empty());
    ed.regs.use_clipboard = false;
    ed.type_keys("inote<Esc>");
    for f in ["a.txt", "b.txt"] {
        ed.run_ex(&format!("e {}", dir.join(f).display()));
    }
    (ed, dir)
}

#[test]
fn text_without_a_name_can_be_gone_back_to() {
    let (mut ed, dir) = note_and_files("unnamed");
    let on_note = |ed: &Editor| ed.doc.path.is_none() && ed.doc.text == "note";
    assert_eq!(labels(&mut ed), ["[No Name]", "a.txt", "b.txt"]);
    assert_eq!(rows(&mut ed, 60, 8)[0], " 1 [No Name] +  2 a.txt  3 b.txt");
    for command in ["bn", "bp 2", "b 1", "b [No Name]"] {
        ed.run_ex(command);
        assert!(on_note(&ed), "{command}");
        assert_eq!(message(&ed), "\"[No Name]\" [Modified] 1L");
        ed.run_ex("b b.txt");
    }
    ed.run_action(mmte::keymap::Action::Named("buffer.1"));
    assert!(on_note(&ed));
    ed.run_ex("b b.txt");
    ed.type_keys(":ls<CR>");
    let menu = ed.ide.menu.as_ref().unwrap();
    assert_eq!((menu.items[0].0.as_str(), menu.selected), ("  1   [No Name] [+]", 0));
    ed.type_keys("<CR>");
    assert!(on_note(&ed));

    // With a name it stays where it was, also if the file had a number before.
    ed.run_ex("b a.txt");
    ed.run_ex("bd");
    ed.run_ex("b 1");
    ed.run_ex(&format!("w! {}", dir.join("a.txt").display()));
    assert_eq!(labels(&mut ed), ["a.txt", "b.txt"]);
    assert_eq!(ed.buffers().iter().map(|b| b.number).collect::<Vec<_>>(), [1, 3]);
    assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "note\n");
    ed.run_ex("q");
    assert!(ed.quit);
}

#[test]
fn closing_text_without_a_name() {
    let (mut ed, _) = note_and_files("unnamed-close");
    ed.run_ex("bd 1");
    assert!(message(&ed).starts_with("E89"), "{}", message(&ed));
    ed.run_ex("b 1");
    ed.run_ex("bd");
    assert!(message(&ed).starts_with("E89"), "{}", message(&ed));
    // b was shown before it.
    ed.run_ex("bd!");
    assert_eq!(shown(&ed), "b.txt");
    assert_eq!(labels(&mut ed), ["a.txt", "b.txt"]);

    // From the background, and as the one that is gone back to.
    let (mut ed, _) = note_and_files("unnamed-close-2");
    ed.run_ex("bd! 1");
    assert_eq!(labels(&mut ed), ["a.txt", "b.txt"]);
    let (mut ed, _) = note_and_files("unnamed-close-3");
    ed.run_ex("bd");
    ed.run_ex("bd");
    assert_eq!(ed.doc.text, "note");
}

#[test]
fn an_empty_buffer_without_a_name_goes() {
    let (_, dir) = three_files("blank");
    let mut ed = Editor::new(Document::empty());
    assert_eq!(labels(&mut ed), ["[No Name]"]);
    ed.run_ex(&format!("e {}", dir.join("a.txt").display()));
    assert_eq!(labels(&mut ed), ["a.txt"]);
    assert_eq!(ed.buffers()[0].number, 1);
}

#[test]
fn jumps_in_text_without_a_name() {
    let (_, dir) = three_files("unnamed-jumps");
    let mut ed = Editor::new(Document::empty());
    ed.regs.use_clipboard = false;
    ed.type_keys("ione<CR>two<CR>three<Esc>ggG");
    ed.type_keys("mA");
    ed.run_ex(&format!("e {}", dir.join("a.txt").display()));
    ed.type_keys("<C-o>");
    assert_eq!((ed.doc.path.is_none(), ed.line()), (true, 0));
    // Once it is closed its places are left out.
    ed.run_ex("b a.txt");
    ed.run_ex("bd! 1");
    ed.type_keys("<C-o>");
    assert_eq!(shown(&ed), "a.txt");
}

#[test]
fn writing_over_a_file_that_is_open() {
    let (mut ed, dir) = three_files("write-over");
    let path = |f: &str| dir.join(f).display().to_string();
    // c is shown, a and b are in the background.
    ed.type_keys("x");
    ed.run_ex(&format!("w! {}", path("b.txt")));
    assert_eq!(fs::read_to_string(dir.join("b.txt")).unwrap(), ".txt\n");
    assert_eq!(labels(&mut ed), ["a.txt", "b.txt"]);
    assert_eq!(ed.doc.text.to_string(), ".txt");
    ed.type_keys("u");
    assert_eq!(ed.doc.text.to_string(), "c.txt");
    ed.run_ex("w");
    assert_eq!(fs::read_to_string(dir.join("b.txt")).unwrap(), "c.txt\n");

    // Not over changes that are nowhere else.
    ed.run_ex(&format!("e {}", path("a.txt")));
    ed.type_keys("x");
    ed.run_ex(&format!("e {}", path("b.txt")));
    ed.run_ex(&format!("w! {}", path("a.txt")));
    assert!(message(&ed).contains("unsaved changes"), "{}", message(&ed));
    assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "a.txt\n");
    assert_eq!(shown(&ed), "b.txt");
    ed.run_ex("bn");
    ed.run_ex("bp");
    assert_eq!(ed.buffers().len(), 2);

    // Nor when that file was never saved.
    ed.run_ex(&format!("e {}", path("new.txt")));
    ed.type_keys("ihi<Esc>");
    ed.run_ex(&format!("e {}", path("b.txt")));
    ed.run_ex(&format!("w {}", path("new.txt")));
    assert!(message(&ed).contains("unsaved changes"), "{}", message(&ed));
    assert!(!dir.join("new.txt").exists());
}

#[test]
fn hidden_disk_checks_rotate_and_visible_splits_stay_current() {
    let (mut ed, dir) = three_files("rotate");
    for n in 0..20 {
        let path = dir.join(format!("extra{n}"));
        fs::write(&path, "original").unwrap();
        ed.run_ex(&format!("e {}", path.display()));
    }
    let visible = ed.doc.id;
    ed.run_ex(&format!("vs {}", dir.join("a.txt").display()));
    assert!(ed.windows.others().any(|(_, id)| id == visible));
    for p in &ed.parked {
        fs::write(p.doc.path.as_ref().unwrap(), "new content").unwrap();
    }
    look(&mut ed);
    let changed = |p: &mmte::buffers::Parked| p.doc.text == "new content";
    assert!(changed(ed.parked.iter().find(|p| p.doc.id == visible).unwrap()));
    assert!(ed.parked.iter().any(|p| !changed(p)));
    for _ in 0..3 {
        ed.check_disk();
    }
    assert!(ed.parked.iter().all(changed));
}
