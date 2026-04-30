//! Two versions of a file side by side. What git would answer is written out here.

use std::fs;
use std::path::{Path, PathBuf};

use mmte::config::Config;
use mmte::diff::{New, Versions};
use mmte::document::Document;
use mmte::editor::Editor;
use mmte::explorer::Focus;
use mmte::git::{Problem, Status, parse_files};
use mmte::git_view::{Answer, Looked};
use mmte::keymap::Action;
use ratatui_core::buffer::Buffer;
use ratatui_crossterm::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind as Kind};

const W: u16 = 81;

struct File(PathBuf);

impl Drop for File {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.0.parent().unwrap());
    }
}

/// An editor on a file with `now` in it, beside `old`.
fn start(name: &str, old: Option<&str>, now: &str) -> (Editor, File) {
    let dir = std::env::temp_dir().join(format!("mmte-diff-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.canonicalize().unwrap().join("f.txt");
    fs::write(&path, now).unwrap();
    let mut ed = Editor::new(Document::empty());
    ed.regs.use_clipboard = false;
    let mut cfg = Config::load(Path::new("/nonexistent"));
    for o in "mouse showtabline=0 scrolloff=0 nonu nornu signcolumn=no".split(' ') {
        cfg.options.set(o).unwrap();
    }
    ed.apply_config(&cfg);
    ed.run_ex(&format!("e {}", path.display()));
    draw(&mut ed);
    ed.git_answered(Answer::Versions(Ok(live(&path, old))));
    draw(&mut ed);
    (ed, File(path))
}

fn live(path: &Path, old: Option<&str>) -> Versions {
    Versions {
        path: path.to_path_buf(),
        titles: ["last commit".into(), "now".into()],
        commit: Some("c1".into()),
        old: old.map(|t| t.as_bytes().to_vec()),
        new: New::Open,
    }
}

fn draw(ed: &mut Editor) -> Buffer {
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(W, 13)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    term.backend().buffer().clone()
}

/// The first `n` rows under the titles, both sides, filler as `/`.
fn sides(ed: &mut Editor, n: u16) -> Vec<(String, String)> {
    let buf = draw(ed);
    let part = |y: u16, from: u16, to: u16| {
        let s: String = (from..to).map(|x| buf[(x, y)].symbol()).collect();
        let s = s.trim_end().to_string();
        if s.starts_with('╱') { "/".into() } else { s }
    };
    (1..=n).map(|y| (part(y, 0, 40), part(y, 41, W))).collect()
}

fn pairs(want: &[(&str, &str)]) -> Vec<(String, String)> {
    want.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

fn mouse(ed: &mut Editor, kind: Kind, x: u16, y: u16) {
    ed.handle_mouse(MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    });
    draw(ed);
}

fn click(ed: &mut Editor, x: u16, y: u16) {
    mouse(ed, Kind::Down(MouseButton::Left), x, y);
    mouse(ed, Kind::Up(MouseButton::Left), x, y);
}

fn act(ed: &mut Editor, name: &'static str) {
    ed.run_action(Action::Named(name));
    draw(ed);
}

#[test]
fn lines_match_up_and_follow_edits() {
    let (mut ed, _f) = start("edits", Some("a\nb\nc\nd\n"), "a\nB\nd\ne\n");
    let want = [("a", "a"), ("b", "B"), ("c", "/"), ("d", "d"), ("/", "e"), ("~", "~")];
    assert_eq!(sides(&mut ed, 6), pairs(&want));
    let buf = draw(&mut ed);
    for (x, y, key) in [
        (0, 2, "diff.changed"),
        (41, 2, "diff.changed"),
        (0, 3, "diff.removed"),
        (41, 5, "diff.added"),
        // To the edge, not just under the text.
        (39, 3, "diff.removed"),
    ] {
        assert_eq!(buf[(x, y)].bg, ed.theme.ui(key).bg.unwrap(), "{key}");
    }
    assert_eq!(ed.line(), 1, "on the first change");
    // Typing in the file compares again.
    ed.type_keys("rb");
    assert_eq!(sides(&mut ed, 3), pairs(&[("a", "a"), ("b", "b"), ("c", "/")]));
    ed.type_keys("oc<Esc>");
    let want = [("a", "a"), ("b", "b"), ("c", "c"), ("d", "d"), ("/", "e")];
    assert_eq!(sides(&mut ed, 5), pairs(&want));
}

#[test]
fn clicks_and_the_cursor_land_on_the_right_line() {
    let (mut ed, _f) = start("clicks", Some("x\ny\na\nb\n"), "a\nb\nc\n");
    let want = [("x", "/"), ("y", "/"), ("a", "a"), ("b", "b"), ("/", "c")];
    assert_eq!(sides(&mut ed, 5), pairs(&want));
    click(&mut ed, 41, 4);
    assert_eq!(ed.line(), 1);
    // Filler takes the line after it.
    click(&mut ed, 41, 1);
    assert_eq!(ed.line(), 0);
    // The older side can't be edited, nor take the cursor.
    click(&mut ed, 41, 4);
    click(&mut ed, 0, 1);
    assert_eq!(ed.line(), 1);
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(W, 13)).unwrap();
    term.draw(|f| mmte::ui::draw(f, &mut ed)).unwrap();
    term.backend_mut().assert_cursor_position((41, 4));
    // The mark in the title row closes it.
    click(&mut ed, W - 2, 0);
    assert!(draw(&mut ed)[(0, 0)].symbol() == "a");
}

#[test]
fn both_sides_scroll_together_through_what_is_gone() {
    // 30 lines gone from between two that stayed: more than fits.
    let gone: String = (1..=30).map(|i| format!("gone{i}\n")).collect();
    let (mut ed, _f) = start("scroll", Some(&format!("a\n{gone}b\n")), "a\nb\n");
    ed.type_keys("gg");
    assert_eq!(sides(&mut ed, 2), pairs(&[("a", "a"), ("gone1", "/")]));
    for _ in 0..4 {
        mouse(&mut ed, Kind::ScrollDown, 5, 5);
    }
    let rows = sides(&mut ed, 9);
    assert_eq!(rows[0], ("gone12".into(), "/".into()));
    assert!(rows.iter().all(|r| r.1 == "/"));
    // A key that moves the cursor brings it back into view.
    ed.type_keys("j");
    assert_eq!(sides(&mut ed, 9)[8], ("b".into(), "b".into()));
}

/// Asks for the change at the cursor to be put back, git then saying that the last
/// commit has `old`.
fn put_back(ed: &mut Editor, f: &File, old: &str) {
    act(ed, "diff.put_back");
    ed.git_answered(Answer::Versions(Ok(live(&f.0, Some(old)))));
    draw(ed);
}

#[test]
fn jumping_and_putting_back() {
    let old = "a\nb\nc\nd\ne\n";
    let (mut ed, f) = start("jump", Some(old), "a\nB\nc\ne\nf\n");
    act(&mut ed, "diff.next");
    assert_eq!(ed.line(), 3, "where d was");
    act(&mut ed, "diff.put_back");
    assert_eq!(ed.doc.full_text(), "a\nB\nc\ne\nf\n", "not before git has answered");
    ed.git_answered(Answer::Versions(Ok(live(&f.0, Some(old)))));
    draw(&mut ed);
    assert_eq!(ed.doc.full_text(), "a\nB\nc\nd\ne\nf\n");
    act(&mut ed, "diff.prev");
    assert_eq!(ed.line(), 1);
    put_back(&mut ed, &f, old);
    act(&mut ed, "diff.next");
    put_back(&mut ed, &f, old);
    assert_eq!(ed.doc.full_text(), "a\nb\nc\nd\ne\n");
    act(&mut ed, "diff.put_back");
    assert_eq!(ed.message.as_ref().unwrap().text, "no change on this line");
    ed.type_keys("uuu");
    assert_eq!(ed.doc.full_text(), "a\nB\nc\ne\nf\n");
}

#[test]
fn nothing_is_put_back_from_an_old_commit() {
    let (mut ed, f) = start("behind", Some("a\nb\n"), "a\nB\n");
    // Committed since, so there is nothing to undo.
    put_back(&mut ed, &f, "a\nB\n");
    assert_eq!(ed.doc.full_text(), "a\nB\n");
    assert!(ed.message.as_ref().unwrap().text.starts_with("not put back"));
    assert_eq!(sides(&mut ed, 2), pairs(&[("a", "a"), ("B", "B")]));
    // Nor after typing while git was looking, nor once git has failed.
    ed.git_answered(Answer::Versions(Ok(live(&f.0, Some("a\nb\n")))));
    draw(&mut ed);
    act(&mut ed, "diff.put_back");
    ed.type_keys("ox<Esc>");
    ed.git_answered(Answer::Versions(Ok(live(&f.0, Some("a\nb\n")))));
    assert_eq!(ed.doc.full_text(), "a\nB\nx\n");
    ed.type_keys("k");
    act(&mut ed, "diff.put_back");
    ed.git_answered(Answer::Versions(Err(Problem::Failed("odd".into()))));
    ed.git_answered(Answer::Versions(Ok(live(&f.0, Some("a\nb\n")))));
    assert_eq!(ed.doc.full_text(), "a\nB\nx\n");
}

#[test]
fn text_that_is_not_utf8_is_refused() {
    let (mut ed, f) = start("latin", Some("caf\n"), "café\n");
    let mut odd = live(&f.0, None);
    odd.old = Some(b"caf\xe9\n".to_vec());
    act(&mut ed, "diff.put_back");
    ed.git_answered(Answer::Versions(Ok(odd)));
    assert_eq!(ed.doc.full_text(), "café\n");
    assert_eq!(
        ed.message.as_ref().unwrap().text,
        "not UTF-8 text, so it can't be compared"
    );
}

/// Two versions of f.txt from a commit, opened from the Git page: 40 lines, the
/// 5th and the 38th changed.
fn commit_file(ed: &mut Editor, f: &File) {
    ed.run_ex("Git");
    let old: String = (1..=40).map(|i| format!("{i}\n")).collect();
    let new = old.replace("\n5\n", "\nfive\n").replace("38\n", "final\n");
    ed.git_answered(Answer::Versions(Ok(Versions {
        path: f.0.clone(),
        titles: ["before abc1234".into(), "f.txt at abc1234".into()],
        commit: None,
        old: Some(old.into_bytes()),
        new: New::Text(Some(new.into_bytes())),
    })));
    draw(ed);
}

fn has(ed: &mut Editor, what: &str) -> bool {
    let buf = draw(ed);
    let row = |y: u16| (0..W).map(|x| buf[(x, y)].symbol()).collect::<String>();
    (0..13).any(|y| row(y).contains(what))
}

#[test]
fn a_commit_keeps_both_its_sides_in_a_window_without_the_cursor() {
    let (mut ed, f) = start("split", Some("x\n"), "x\n");
    ed.run_ex("Diff");
    ed.run_ex("split");
    draw(&mut ed);
    commit_file(&mut ed, &f);
    assert!(has(&mut ed, "five"));
    ed.run_action(Action::Named("window.down"));
    ed.run_action(Action::Named("window.up"));
    ed.run_ex("Git");
    ed.run_ex("Git");
    // To the other one, whichever way that is.
    let there = |ed: &mut Editor| {
        let buf = draw(ed);
        (0..10).find(|y| buf[(0, *y)].symbol() == "x").expect("the file")
    };
    let y = there(&mut ed);
    click(&mut ed, 0, y);
    assert!(has(&mut ed, "five") && has(&mut ed, "at abc1234"));
    // The wheel scrolls each on its own.
    mouse(&mut ed, Kind::ScrollDown, 0, y);
    assert!(has(&mut ed, "five"));
}

#[test]
fn n_goes_around() {
    let (mut ed, f) = start("around", Some("x\n"), "x\n");
    ed.run_ex("Diff");
    commit_file(&mut ed, &f);
    for (key, want) in [
        ("n", "final"),
        ("n", "five"),
        ("N", "final"),
        ("N", "five"),
        ("n", "final"),
    ] {
        assert!(!has(&mut ed, want));
        ed.type_keys(key);
        assert!(has(&mut ed, want), "{key} to {want}");
    }
    // Scrolled by hand, it goes on from what is in view.
    ed.type_keys("g");
    ed.type_keys("n");
    assert!(has(&mut ed, "final") || has(&mut ed, "five"));
}

#[test]
fn a_late_answer_does_not_cover_what_is_typed() {
    let (mut ed, f) = start("late", Some("x\n"), "x\n");
    ed.run_ex("Diff");
    ed.run_ex("Git");
    // Back in the file before git answers.
    ed.run_action(Action::Named("git.toggle"));
    ed.type_keys("i");
    ed.git_answered(Answer::Versions(Ok(Versions {
        path: f.0.clone(),
        titles: ["before".into(), "after".into()],
        commit: None,
        old: Some(b"1\n".to_vec()),
        new: New::Text(Some(b"2\n".to_vec())),
    })));
    assert!(!has(&mut ed, "before"));
    ed.type_keys("y<Esc>");
    assert_eq!(ed.doc.full_text(), "yx\n");
}

#[test]
fn going_to_a_place_uncovers_the_file() {
    let (mut ed, f) = start("place", Some("x\n"), "x\ny\n");
    ed.run_ex("Diff");
    for way in [":2<CR>".to_string(), format!(":e {}<CR>", f.0.display())] {
        ed.type_keys("gg");
        commit_file(&mut ed, &f);
        assert!(has(&mut ed, "abc1234"));
        ed.type_keys(&way);
        assert!(!has(&mut ed, "abc1234"), "{way}");
        assert_eq!(ed.focus, Focus::Editor);
    }
}

#[test]
fn a_file_opened_in_another_split_leaves_the_comparison() {
    let (mut ed, f) = start("beside", Some("old\n"), "new\n");
    ed.run_ex("split");
    draw(&mut ed);
    let other = f.0.with_file_name("g.txt");
    fs::write(&other, "other\n").unwrap();
    ed.run_ex(&format!("Explore {}", f.0.parent().unwrap().display()));
    ed.type_keys("G<CR>");
    assert_eq!(ed.doc.path.as_deref().unwrap().file_name().unwrap(), "g.txt");
    assert!(has(&mut ed, "last commit") && has(&mut ed, "other"));
}

#[test]
fn paging_shows_every_row() {
    // Lines 11 to 40 of 80 are gone.
    let old: String = (1..=80).map(|i| format!("line{i}.\n")).collect();
    let now: String = (1..=10).chain(41..=80).map(|i| format!("line{i}.\n")).collect();
    for (style, keys) in [
        ("keyboard", ["<C-f>", "<C-d>"]),
        ("mouse", ["<PageDown>", "<PageDown>"]),
    ] {
        for key in keys {
            let (mut ed, _f) = start(&format!("page-{style}"), Some(&old), &now);
            // `sides` reads fixed columns.
            ed.run_ex(&format!("set nodock editorstyle={style}"));
            ed.settle_style();
            ed.type_keys("<C-Home>");
            if style == "keyboard" {
                ed.type_keys("gg");
            }
            let mut seen = std::collections::BTreeSet::new();
            for _ in 0..40 {
                for (left, _) in sides(&mut ed, 9) {
                    seen.insert(left);
                }
                ed.type_keys(key);
            }
            for i in 1..=80 {
                assert!(seen.contains(&format!("line{i}.")), "{key} skips line {i}");
            }
        }
    }
}

#[test]
fn places_in_the_window_count_filler() {
    let gone: String = (1..=5).map(|i| format!("gone{i}\n")).collect();
    let rest: String = (1..=40).map(|i| format!("r{i}\n")).collect();
    let (mut ed, _f) = start("places", Some(&format!("a\n{gone}{rest}")), &format!("a\n{rest}"));
    ed.type_keys("gg");
    draw(&mut ed);
    // Nine rows: a, five of filler, r1 to r3.
    ed.type_keys("L");
    assert_eq!(ed.line(), 3);
    assert_eq!(sides(&mut ed, 1), pairs(&[("a", "a")]), "nothing scrolled");
    ed.type_keys("H");
    assert_eq!(ed.line(), 0);
    ed.type_keys("2Gzz");
    assert_eq!(sides(&mut ed, 5)[4], ("r1".into(), "r1".into()));
    ed.type_keys("zb");
    assert_eq!(sides(&mut ed, 9)[6], ("r1".into(), "r1".into()), "as far as there is");
    ed.type_keys("zt");
    assert_eq!(sides(&mut ed, 1), pairs(&[("r1", "r1")]));
}

#[test]
fn a_new_file_and_one_that_is_not_text() {
    let (mut ed, f) = start("new", None, "a\nb\n");
    assert_eq!(sides(&mut ed, 3), pairs(&[("/", "a"), ("/", "b"), ("~", "~")]));
    ed.run_ex("Diff");
    let mut odd = live(&f.0, None);
    odd.old = Some(vec![1, 0, 2]);
    ed.git_answered(Answer::Versions(Ok(odd)));
    assert_eq!(
        ed.message.as_ref().unwrap().text,
        "not UTF-8 text, so it can't be compared"
    );
    ed.git_answered(Answer::Versions(Err(Problem::NotInstalled)));
    assert_eq!(ed.message.as_ref().unwrap().text, "git isn't installed");
    assert_eq!(draw(&mut ed)[(0, 0)].symbol(), "a");
}

#[test]
fn it_goes_when_another_file_is_opened() {
    let (mut ed, f) = start("gone", Some("old\n"), "new\n");
    // Beside a second window, only its own window has it.
    ed.run_ex("split");
    draw(&mut ed);
    ed.run_ex("only");
    let other = f.0.with_file_name("g.txt");
    fs::write(&other, "other\n").unwrap();
    ed.run_ex(&format!("e {}", other.display()));
    assert_eq!(draw(&mut ed)[(0, 0)].symbol(), "o");
    // An answer for a file that isn't here any more is dropped.
    ed.git_answered(Answer::Versions(Ok(live(&f.0, Some("old\n")))));
    assert_eq!(draw(&mut ed)[(0, 0)].symbol(), "o");
}

#[test]
fn a_narrow_window_shows_the_file_only() {
    let (mut ed, _f) = start("narrow", Some("a\nb\n"), "b\n");
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(30, 12)).unwrap();
    term.draw(|f| mmte::ui::draw(f, &mut ed)).unwrap();
    assert_eq!(term.backend().buffer()[(0, 0)].symbol(), "b");
    assert_eq!(sides(&mut ed, 2), pairs(&[("a", "/"), ("b", "b")]));
}

#[test]
fn a_file_of_a_commit() {
    let (mut ed, f) = start("commit", Some("x\n"), "x\n");
    ed.run_ex("Diff");
    let root = f.0.parent().unwrap().to_path_buf();
    ed.run_ex("Git");
    let status = Status::parse(&root, b"# branch.head main\0", b"abc1234\tFirst\0");
    ed.git_answered(Answer::Looked(Looked {
        folder: root,
        result: Ok(status),
    }));
    ed.git_answered(Answer::Files(
        "abc1234".into(),
        Ok(parse_files(b"M\0src/f.txt\0A\0n.txt\0")),
    ));
    let buf = draw(&mut ed);
    let text: String = buf.content.iter().map(|c| c.symbol()).collect();
    assert!(text.contains("▾ abc1234 First") && text.contains("  M f.txt src") && text.contains("  A n.txt"));
    let old: String = (1..=40).map(|i| format!("{i}\n")).collect();
    let versions = Versions {
        path: f.0.clone(),
        titles: ["before abc1234".into(), "f.txt at abc1234".into()],
        commit: None,
        old: Some(old.clone().into_bytes()),
        new: New::Text(Some(old.replace("30\n", "thirty\n").into_bytes())),
    };
    ed.git_answered(Answer::Versions(Ok(versions)));
    let rows = sides(&mut ed, 9);
    assert!(rows.contains(&("30".into(), "thirty".into())), "{rows:?}");
    ed.type_keys("g");
    assert_eq!(sides(&mut ed, 1), pairs(&[("1", "1")]));
    mouse(&mut ed, Kind::ScrollDown, 60, 5);
    assert_eq!(sides(&mut ed, 1), pairs(&[("4", "4")]));
    // Nothing typed here reaches the file, and Esc goes back to the page.
    ed.type_keys("ddx<Esc>");
    draw(&mut ed);
    assert_eq!(ed.doc.full_text(), "x\n");
    assert!(ed.git_shown() && ed.focus == Focus::Git);
}

#[test]
fn random_keys_never_panic() {
    const KEYS: &[&str] = &[
        "j",
        "k",
        "gg",
        "G",
        "dd",
        "p",
        "ox<Esc>",
        "u",
        "<C-r>",
        "<C-d>",
        "<C-u>",
        "<C-e>",
        "<C-y>",
        "<C-f>",
        "<C-b>",
        "zt",
        "zz",
        "zb",
        "Vjd",
        "ggdG",
        "yyp",
        "5J",
        ":split<CR>",
        ":close<CR>",
        ":Diff<CR>",
        ":vsplit<CR>",
    ];
    let mut n: usize = 12345;
    let mut next = move || {
        n = n.wrapping_mul(1_103_515_245).wrapping_add(12345) & 0x7fff_ffff;
        n >> 8
    };
    for style in ["keyboard", "mouse"] {
        let old: String = (1..=60).map(|i| format!("line {i}\n")).collect();
        let now: String = (1..=60).filter(|i| i % 7 > 2).map(|i| format!("line {i}\n")).collect();
        let (mut ed, f) = start(&format!("random-{style}"), Some(&old), &now);
        ed.run_ex(&format!("set editorstyle={style}"));
        ed.settle_style();
        for _ in 0..1500 {
            match next() % 9 {
                0 => mouse(&mut ed, Kind::ScrollDown, (next() % 81) as u16, 5),
                1 => mouse(&mut ed, Kind::ScrollUp, (next() % 81) as u16, 5),
                2 => click(&mut ed, (next() % 81) as u16, (next() % 12) as u16),
                3 => act(&mut ed, ["diff.next", "diff.prev", "diff.put_back"][next() % 3]),
                4 => ed.git_answered(Answer::Versions(Ok(live(&f.0, Some(&old))))),
                _ => ed.type_keys(KEYS[next() % KEYS.len()]),
            }
            draw(&mut ed);
        }
    }
}

/// The bar under both sides.
fn bar(ed: &mut Editor) -> String {
    let buf = draw(ed);
    (0..W).map(|x| buf[(x, 10)].symbol()).collect()
}

#[test]
fn next_and_previous_by_key_and_by_mouse() {
    let old: String = (1..=100).map(|i| format!("{i}\n")).collect();
    let now = old.replace("\n20\n", "\ntwenty\n").replace("\n80\n", "\n");
    let (mut ed, _f) = start("bar", Some(&old), &now);
    let lines = [19, 79];
    ed.type_keys("gg");
    assert!(bar(&mut ed).starts_with(" < prev  2 changes  next > "));
    for (key, line) in [(">", 19), (">", 79), (">", 19), ("<", 79), ("<", 19)] {
        ed.type_keys(key);
        draw(&mut ed);
        assert_eq!(ed.line(), line, "{key}");
    }
    assert!(bar(&mut ed).starts_with(" < prev  1 of 2  next > "));
    click(&mut ed, 18, 10);
    assert_eq!(ed.line(), 79);
    click(&mut ed, 3, 10);
    assert_eq!(ed.line(), 19);
    // Each has its mark, and this one another.
    let row: Vec<char> = bar(&mut ed).chars().collect();
    let marks: Vec<usize> = (0..row.len()).filter(|i| "◆■".contains(row[*i])).collect();
    assert_eq!((marks.len(), row[marks[0]], row[marks[1]]), (2, '◆', '■'));
    for i in [1, 0] {
        click(&mut ed, marks[i] as u16, 10);
        assert_eq!(ed.line(), lines[i]);
    }
    // Between them: that part of the file.
    click(&mut ed, (marks[0] + marks[1]) as u16 / 2, 10);
    assert!((45..=54).contains(&ed.line()), "{}", ed.line());
    // Nothing was indented, but that still works on a selection, and when it is closed.
    assert_eq!(ed.doc.full_text(), now);
    ed.type_keys("ggV>");
    assert!(ed.doc.full_text().starts_with(' ') || ed.doc.full_text().starts_with('\t'));
    ed.type_keys("u");
    ed.run_ex("Diff");
    ed.type_keys("gg>>");
    assert_ne!(ed.doc.full_text(), now);
}

#[test]
fn the_bar_in_a_commit() {
    let (mut ed, f) = start("commit-bar", Some("x\n"), "x\n");
    ed.run_ex("Diff");
    commit_file(&mut ed, &f);
    assert!(bar(&mut ed).contains("1 of 2") && has(&mut ed, "five"));
    for (key, want) in [(">", "final"), (">", "five"), ("<", "final")] {
        ed.type_keys(key);
        assert!(has(&mut ed, want), "{key}");
    }
    let row: Vec<char> = bar(&mut ed).chars().collect();
    let mark = row.iter().position(|c| *c == '■').unwrap();
    click(&mut ed, mark as u16, 10);
    assert!(has(&mut ed, "five") && bar(&mut ed).contains("1 of 2"));
    click(&mut ed, 18, 10);
    assert!(has(&mut ed, "final"));
    // The end of the line is the end of the file.
    ed.type_keys("g");
    let end = bar(&mut ed)
        .chars()
        .collect::<Vec<_>>()
        .iter()
        .rposition(|c| *c == '─')
        .unwrap();
    click(&mut ed, end as u16, 10);
    assert!(has(&mut ed, "40"));
}

#[test]
fn staging_the_change_at_the_cursor() {
    let old = "a\nb\nc\n";
    let (mut ed, _f) = start("stage", Some(old), "a\nB\nc\n");
    let said = |ed: &Editor| ed.message.as_ref().unwrap().text.clone();
    act(&mut ed, "diff.next");
    ed.git_answered(Answer::Part(Ok(true)));
    assert_eq!(said(&ed), "staged this change");
    ed.type_keys("gg");
    act(&mut ed, "diff.stage");
    assert_eq!(said(&ed), "no change on this line");
    ed.type_keys("jx");
    act(&mut ed, "diff.stage");
    assert!(said(&ed).starts_with("save the file first"), "{}", said(&ed));
}
