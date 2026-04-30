//! 'wrap': long lines over several rows, how they are drawn, and moving, scrolling and
//! clicking in them.

use std::fs;

use mmte::document::Document;
use mmte::editor::Editor;
use mmte::keymap::Action;
use ratatui_core::{backend::TestBackend, terminal::Terminal};
use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ropey::Rope;

const TEXT: &str = "one two three four five six\nab\n  seven eight nine ten eleven\nend";

fn editor(text: &str) -> Editor {
    let mut doc = Document::empty();
    doc.text = Rope::from_str(text);
    let mut ed = Editor::new(doc);
    ed.regs.use_clipboard = false;
    ed.run_ex("set showtabline=0 scrolloff=0 nornu nonu signcolumn=no wrap");
    ed
}

/// The text rows of a window `w` wide, and where the cursor is in it.
fn screen(ed: &mut Editor, w: u16, rows: u16) -> (Vec<String>, (u16, u16)) {
    let mut term = Terminal::new(TestBackend::new(w, rows + 2)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    let at = term.get_cursor_position().unwrap();
    let buf = term.backend().buffer();
    let row = |y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>();
    let text = (0..rows).map(|y| row(y).trim_end().to_string()).collect();
    (text, (at.x, at.y))
}

fn cursor(ed: &mut Editor) -> (u16, u16) {
    screen(ed, 12, 8).1
}

#[test]
fn drawn_on_several_rows() {
    let mut ed = editor(TEXT);
    let (rows, _) = screen(&mut ed, 12, 9);
    assert_eq!(
        rows,
        [
            "one two",
            "three four",
            "five six",
            "ab",
            "  seven",
            "  eight",
            "  nine ten",
            "  eleven",
            "end"
        ]
    );
}

#[test]
fn numbers_are_on_the_first_row() {
    let mut ed = editor(TEXT);
    ed.run_ex("set nu");
    let (rows, at) = screen(&mut ed, 16, 5);
    assert_eq!(
        rows,
        ["  1 one two", "    three four", "    five six", "  2 ab", "  3   seven"]
    );
    assert_eq!(at, (4, 0));
}

#[test]
fn without_it_lines_go_past_the_edge() {
    let mut ed = editor(TEXT);
    ed.run_ex("set nowrap");
    let (rows, _) = screen(&mut ed, 12, 4);
    assert_eq!(rows, ["one two thre", "ab", "  seven eigh", "end"]);
    ed.type_keys("$");
    assert_eq!(screen(&mut ed, 12, 4).1, (11, 0));

    // A wide char at the edge is shown whole.
    let mut ed = editor("abcd語語語");
    ed.run_ex("set nowrap");
    ed.type_keys("$");
    let (rows, at) = screen(&mut ed, 8, 1);
    assert!(rows[0].starts_with("cd語") && rows[0].contains("語 語 語"), "{rows:?}");
    assert_eq!(at, (6, 0));
}

#[test]
fn wrap_limit_follows_the_window_and_survives_toggling() {
    let text = "x".repeat(141);
    let mut ed = editor(&text);
    ed.run_ex("set textWrapMaxLength=40");
    let (rows, _) = screen(&mut ed, 160, 4);
    assert_eq!(rows, ["x".repeat(40), "x".repeat(40), "x".repeat(40), "x".repeat(21)]);
    ed.type_keys("gj");
    assert_eq!(ed.cursor, 40);
    ed.run_action(Action::Named("wrap.toggle"));
    assert_eq!(screen(&mut ed, 160, 4).0[0], text);
    ed.run_action(Action::Named("wrap.toggle"));
    assert_eq!(screen(&mut ed, 160, 4).1, (0, 1));
    ed.run_ex("set textWrapMaxLength=140");
    assert_eq!(screen(&mut ed, 160, 4).0[0], "x".repeat(140));
    assert_eq!(screen(&mut ed, 31, 6).0[0], "x".repeat(30));
    ed.run_ex("set textWrapMaxLength=0");
    assert_eq!(screen(&mut ed, 160, 4).0[0], text);
    assert_eq!(ed.doc.text, text.as_str());
}

#[test]
fn wrap_limit_counts_display_columns_and_keeps_words_together() {
    let mut ed = editor("語語語\none two three");
    ed.opts
        .set_from_config("textWrapMaxLength", &toml::Value::Integer(5))
        .unwrap();
    let (rows, _) = screen(&mut ed, 30, 5);
    assert_eq!(rows, ["語 語", "語", "one", "two", "three"]);
}

#[test]
fn toggle_wrap_keeps_the_cursor_visible_on_a_long_line() {
    let text = format!("{}\t語END", "a".repeat(10_000));
    let mut ed = editor(&text);
    let toggle = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::ALT);
    ed.type_keys("$");
    let wrapped = screen(&mut ed, 24, 4);
    assert!(wrapped.0[3].ends_with("END"));
    let cursor = ed.cursor;
    ed.handle_key(toggle);
    let (rows, at) = screen(&mut ed, 24, 4);
    assert!(!ed.opts.wrap);
    assert!(rows[0].ends_with("語 END"), "{rows:?}");
    assert_eq!(at, (23, 0));
    ed.handle_key(toggle);
    assert_eq!(screen(&mut ed, 24, 4), wrapped);
    assert_eq!(ed.view.left, 0);
    assert_eq!(ed.cursor, cursor);
    assert_eq!(ed.doc.text, text.as_str());
}

#[test]
fn by_rows_and_by_lines() {
    let mut ed = editor(TEXT);
    cursor(&mut ed);
    ed.type_keys("4l");
    // The column is kept through a short row.
    for (keys, at) in [
        ("gj", (4, 1)),
        ("gj", (4, 2)),
        ("gj", (1, 3)),
        ("gj", (4, 4)),
        ("gk", (1, 3)),
        ("2gk", (4, 1)),
        // By lines, the column is the line's.
        ("j", (1, 3)),
        ("k", (4, 1)),
        ("gk", (4, 0)),
    ] {
        ed.type_keys(keys);
        assert_eq!(cursor(&mut ed), at, "{keys}");
    }
    // Past the end of the text: nowhere to go.
    ed.type_keys("Ggj");
    assert_eq!(ed.line(), 3);
    // An operator takes the text up to there, not lines.
    ed.type_keys("gg0wdgj");
    assert_eq!(ed.doc.text.line(0), "one e four five six\n");
    // Without wrapping they are j and k.
    ed.run_ex("set nowrap");
    ed.type_keys("gg0dgj");
    assert_eq!(ed.doc.text.line(0), "  seven eight nine ten eleven\n");
}

#[test]
fn a_line_taller_than_the_window() {
    let text: String = (10..40).map(|i| format!("word{i} ")).collect();
    let mut ed = editor(&format!("{text}\nend"));
    let top = |ed: &mut Editor| screen(ed, 8, 5).0[0].clone();
    assert_eq!(top(&mut ed), "word10");
    ed.type_keys("3<C-e>");
    assert_eq!(top(&mut ed), "word13");
    assert_eq!((ed.line(), ed.col()), (0, 21));
    ed.type_keys("<C-y>");
    assert_eq!(top(&mut ed), "word12");
    ed.type_keys("<C-d>");
    assert_eq!((top(&mut ed), ed.col()), ("word14".into(), 35));
    ed.type_keys("<C-u>");
    assert_eq!((top(&mut ed), ed.col()), ("word12".into(), 21));
    ed.type_keys("<C-f>");
    assert_eq!(top(&mut ed), "word15");
    ed.type_keys("<C-b>");
    assert_eq!(top(&mut ed), "word12");
    // The cursor's row, not the start of its line.
    ed.type_keys("10gjzt");
    let at = ed.col();
    assert_eq!(top(&mut ed), format!("word{}", 10 + at / 7));
    ed.type_keys("zz");
    assert_eq!(top(&mut ed), format!("word{}", 8 + at / 7));
    ed.type_keys("zb");
    assert_eq!(top(&mut ed), format!("word{}", 6 + at / 7));
    ed.type_keys("$");
    assert_eq!(screen(&mut ed, 8, 5).0[4], "word39");
    ed.type_keys("G");
    let (rows, at) = screen(&mut ed, 8, 5);
    assert_eq!((rows[3].as_str(), rows[4].as_str(), at), ("word39", "end", (2, 4)));
    // `$` still holds after G.
    ed.type_keys("gg0");
    assert_eq!(top(&mut ed), "word10");
}

#[test]
fn lines_in_view() {
    let mut ed = editor(TEXT);
    screen(&mut ed, 12, 6);
    for (keys, line) in [("L", 2), ("M", 0), ("H", 0)] {
        ed.type_keys(keys);
        assert_eq!(ed.line(), line, "{keys}");
    }
    // The first line that starts in view.
    ed.type_keys("<C-e>H");
    assert_eq!(ed.line(), 1);

    // In a line taller than the window they stay in view, and nothing scrolls.
    let text: String = (10..60).map(|i| format!("word{i} ")).collect();
    for (so, rows) in [(0, [0, 2, 4]), (1, [1, 2, 3])] {
        let mut ed = editor(&format!("{text}\nend"));
        ed.run_ex(&format!("set so={so}"));
        screen(&mut ed, 8, 5);
        ed.type_keys("20<C-e>");
        let (before, _) = screen(&mut ed, 8, 5);
        for (keys, row) in ["H", "M", "L"].into_iter().zip(rows) {
            ed.type_keys(keys);
            let (now, at) = screen(&mut ed, 8, 5);
            assert_eq!((&now, at), (&before, (0, row)), "{keys} with so={so}");
        }
    }
}

#[test]
fn typing_at_the_end_of_a_row() {
    let mut ed = editor("");
    let mut at = |keys: &str| {
        ed.type_keys(keys);
        screen(&mut ed, 8, 3)
    };
    assert_eq!(at("iabc def").1, (7, 0));
    assert_eq!(at(" ").1, (7, 0));
    let (rows, cursor) = at("g");
    assert_eq!((rows[0].as_str(), rows[1].as_str(), cursor), ("abc def", "g", (1, 1)));
}

#[test]
fn wide_chars_and_tabs() {
    let mut ed = editor("日本語の文\n\ta b cd");
    ed.run_ex("set ts=4");
    let (rows, _) = screen(&mut ed, 8, 4);
    // Each wide char is followed by the empty cell it covers.
    let rows: Vec<String> = rows.iter().map(|r| r.replace("  ", "_").replace(' ', "")).collect();
    assert_eq!((rows[0].as_str(), rows[1].as_str()), ("日本語", "の文"));
    ed.type_keys("$");
    assert_eq!(screen(&mut ed, 8, 4).1, (2, 1));
    ed.type_keys("j$");
    assert_eq!(screen(&mut ed, 8, 4).1, (5, 3));
}

fn mouse(ed: &mut Editor, kind: MouseEventKind, x: u16, y: u16) {
    ed.handle_mouse(MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    });
    screen(ed, 12, 8);
}

#[test]
fn clicks_and_the_wheel() {
    let left = MouseButton::Left;
    for style in ["keyboard", "mouse"] {
        let mut ed = editor(TEXT);
        ed.run_ex(&format!("set mouse editorstyle={style}"));
        ed.settle_style();
        screen(&mut ed, 12, 8);
        for (x, y, line, col) in [(2, 1, 0, 10), (4, 2, 0, 23), (4, 5, 2, 10), (0, 5, 2, 8), (1, 3, 1, 1)] {
            mouse(&mut ed, MouseEventKind::Down(left), x, y);
            mouse(&mut ed, MouseEventKind::Up(left), x, y);
            assert_eq!((ed.line(), ed.col()), (line, col), "{style} {x},{y}");
        }
        // From one row to another.
        mouse(&mut ed, MouseEventKind::Down(left), 0, 1);
        mouse(&mut ed, MouseEventKind::Drag(left), 2, 2);
        mouse(&mut ed, MouseEventKind::Up(left), 2, 2);
        ed.type_keys(if style == "mouse" { "<BS>" } else { "d" });
        let rest = if style == "mouse" { "ve six\n" } else { "e six\n" };
        assert_eq!(ed.doc.text.line(0).to_string(), format!("one two {rest}"));
        ed.run_ex("set wrap");
        mouse(&mut ed, MouseEventKind::ScrollDown, 1, 1);
        assert_eq!(screen(&mut ed, 12, 8).0[0], "  seven", "{style}");
    }
}

#[test]
fn arrows_home_and_end_in_the_mouse_style() {
    let mut ed = editor(TEXT);
    ed.run_ex("set editorstyle=mouse");
    ed.settle_style();
    cursor(&mut ed);
    for (keys, at) in [
        ("<Right><Right><Down>", (2, 1)),
        ("<End>", (10, 1)),
        ("<Home>", (0, 1)),
        // Again: the line's.
        ("<Home>", (0, 0)),
        ("<End>", (7, 0)),
        ("<End>", (8, 2)),
        ("<Down>", (2, 3)),
        ("<Down>", (7, 4)),
        ("<Up><Up>", (8, 2)),
    ] {
        ed.type_keys(keys);
        assert_eq!(cursor(&mut ed), at, "{keys}");
    }
}

#[test]
fn more_cursors_and_splits() {
    let mut ed = editor(TEXT);
    cursor(&mut ed);
    ed.run_action(Action::Named("cursor.down"));
    ed.type_keys("gj");
    ed.type_keys("ix<Esc>");
    // Each a row down: in its own line, or in the next one.
    assert_eq!(ed.doc.text.line(0), "one two xthree four five six\n");
    assert_eq!(ed.doc.text.line(2).to_string(), "x  seven eight nine ten eleven\n");

    // Each window wraps to its own width, and keeps its place.
    let mut ed = editor(TEXT);
    screen(&mut ed, 41, 9);
    ed.run_ex("vs");
    screen(&mut ed, 25, 7);
    ed.type_keys("2<C-e>");
    let (rows, _) = screen(&mut ed, 25, 7);
    assert_eq!(rows[0], format!("{:<12}│{}", "one two", "five six"));
    let (rows, _) = screen(&mut ed, 25, 7);
    assert_eq!(rows[0], format!("{:<12}│{}", "one two", "five six"));
}

#[test]
fn on_for_prose() {
    let dir = std::env::temp_dir().join(format!("mmte-wrap-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let wraps = |config: &str, file: &str| {
        fs::write(dir.join("config.toml"), config).unwrap();
        fs::write(dir.join(file), "text\n").unwrap();
        let mut ed = Editor::new(Document::open(&dir.join(file), None).unwrap());
        ed.apply_config(&mmte::config::Config::load(&dir));
        ed.opts.wrap
    };
    assert!(wraps("", "a.md") && wraps("", "a.TXT"));
    assert!(!wraps("", "a.rs") && !wraps("", "a"));
    assert!(wraps("[options]\nwrap = true\n", "a.rs"));
    assert!(!wraps("[options]\nwrap = false\n", "a.md"));

    // `:set` is for the file it is typed in.
    fs::write(dir.join("config.toml"), "").unwrap();
    let mut ed = Editor::new(Document::open(&dir.join("a.md"), None).unwrap());
    ed.apply_config(&mmte::config::Config::load(&dir));
    ed.run_ex("set nowrap");
    ed.run_ex(&format!("e {}", dir.join("a.TXT").display()));
    assert!(ed.opts.wrap);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn completions_are_under_the_word() {
    let mut ed = editor("alphabet one two three ");
    ed.type_keys("Aalp");
    let (rows, at) = screen(&mut ed, 24, 6);
    assert_eq!((rows[1].as_str(), at), ("alp", (3, 1)), "{rows:?}");
    assert!(
        rows[2].starts_with(" alphabet") || rows[2].starts_with("alphabet"),
        "{rows:?}"
    );
}

#[test]
fn problems_on_a_continued_row() {
    let mut ed = editor(TEXT);
    ed.run_ex("set editorstyle=mouse");
    ed.settle_style();
    // On "four", in the second row.
    ed.doc.diagnostics = vec![mmte::document::Diagnostic {
        start: 14,
        end: 18,
        severity: 1,
        message: "wrong".into(),
        source: None,
        code: None,
    }];
    screen(&mut ed, 12, 8);
    let mut shows = |x, y| {
        ed.pointer_moved((x, y).into());
        std::thread::sleep(std::time::Duration::from_millis(320));
        ed.on_timeout();
        screen(&mut ed, 12, 8).0.iter().any(|r| r.contains("wrong"))
    };
    assert!(shows(7, 1));
    assert!(!shows(1, 0) && !shows(3, 2));
}

#[test]
fn end_and_home_on_an_empty_first_line() {
    let mut ed = editor("\nab");
    ed.run_ex("set editorstyle=mouse");
    ed.settle_style();
    cursor(&mut ed);
    ed.type_keys("<End>");
    assert_eq!(cursor(&mut ed), (0, 0));
    ed.type_keys("<Home>");
    assert_eq!(cursor(&mut ed), (0, 0));
}

/// Wherever the view is, `H`, `M` and `L` leave it there.
#[test]
fn screen_motions_never_scroll() {
    let text = format!("{TEXT}\n{}\n\n{TEXT}", "some more words ".repeat(12));
    let mut seed = 7u64;
    let mut next = |n: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    for round in 0..300 {
        let mut ed = editor(&text);
        ed.run_ex(&format!("set so={}", next(4)));
        let (w, h) = (8 + next(20) as u16, 3 + next(8) as u16);
        screen(&mut ed, w, h);
        for _ in 0..8 {
            ed.type_keys(["<C-e>", "<C-d>", "3gj", "<C-y>", "w", "gk", "zz"][next(7) as usize]);
            let (before, _) = screen(&mut ed, w, h);
            let keys = ["H", "M", "L"][next(3) as usize];
            // The end of the text can always be scrolled up to the margin.
            if before.iter().any(|r| r == "~") || ed.doc.len_lines() == 1 {
                continue;
            }
            ed.type_keys(keys);
            let (now, _) = screen(&mut ed, w, h);
            let at_the_end = now.iter().any(|r| r == "~");
            assert!(
                now == before || at_the_end,
                "round {round}, {keys} in {w}x{h}: {before:?} to {now:?}"
            );
        }
    }
}
