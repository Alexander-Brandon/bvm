//! The terminal screen: what programs print, and what should be there after.

use mmte::screen::{Emulator, MouseMode, Part};
use ratatui_core::style::{Color, Modifier, Style};

fn fed(rows: usize, cols: usize, text: &str) -> Emulator {
    let mut e = Emulator::new(rows, cols);
    e.feed(text.as_bytes());
    e
}

fn rows(e: &Emulator) -> Vec<String> {
    (0..e.screen.size().0)
        .map(|i| e.screen.row(i, 0).unwrap().text())
        .collect()
}

/// Everything, from the oldest row kept, with wrapped rows joined.
fn all_text(e: &Emulator) -> String {
    let (n, back) = (e.screen.size().0, e.screen.history_len());
    let mut out = String::new();
    for i in 0..n + back {
        let row = e.screen.row(i, back).unwrap();
        out.push_str(&row.text());
        if row.wrapped {
            // A space where the line wraps is part of it.
            let blank = |c: &&mmte::screen::Cell| c.c == ' ' && c.part == Part::Whole;
            let cells = row.cells.iter().rev().filter(|c| c.part != Part::Filler);
            out.extend(cells.take_while(blank).map(|_| ' '));
        } else {
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

#[test]
fn output_in_pieces_of_any_size() {
    // A small full-screen list, whose marker then moves down a row.
    let text = "\x1b[?1049h\x1b[2J\x1b[H\x1b[7m list \x1b[m\x1b[2;1H> é日本\x1b[3;3Htwo\x1b[K\
                \x1b[4;1H\x1b(0qqq\x1b(B ok\x1b[2;1H \x1b[3;1H>";
    for size in 1..=text.len() {
        let mut e = Emulator::new(4, 12);
        text.as_bytes().chunks(size).for_each(|b| e.feed(b));
        assert_eq!(rows(&e), [" list", "  é日本", "> two", "─── ok"], "in pieces of {size}");
        assert_eq!(e.screen.cursor(), (2, 1), "in pieces of {size}");
    }
}

#[test]
fn wrapping_and_history() {
    let e = fed(3, 5, "abcdefg\r\n1\r\n2\r\n3");
    assert_eq!(rows(&e), ["1", "2", "3"]);
    assert_eq!(e.screen.history_len(), 2);
    assert_eq!(all_text(&e), "abcdefg\n1\n2\n3");
    // A full row wraps only once there is more, so this makes no empty row.
    assert_eq!(rows(&fed(3, 5, "abcde\r\nx")), ["abcde", "x", ""]);
    // Clearing to the row's end then leaves its last character.
    assert_eq!(rows(&fed(2, 5, "abcde\x1b[K\r\nx")), ["abcde", "x"]);
    let mut e = Emulator::with_history(2, 5, 3);
    e.feed(b"1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7");
    assert_eq!(all_text(&e), "3\n4\n5\n6\n7");
}

#[test]
fn a_new_width_loses_nothing() {
    let text = "a long line of text here\r\nshort\r\n\r\n日本語 wide\r\n$ ";
    let mut e = fed(8, 30, text);
    let before = all_text(&e);
    for (r, c) in [(8, 7), (3, 11), (8, 2), (2, 40), (8, 30)] {
        e.resize(r, c);
        assert_eq!(all_text(&e), before, "at {r}x{c}");
        // The cursor stays after the prompt.
        let (row, col) = e.screen.cursor();
        assert!(row < r && (col == 2 || c == 2), "at {r}x{c}: {row} {col}");
    }
    assert_eq!(rows(&fed(8, 30, text))[..5], rows(&e)[rows(&e).len() - 8..][..5]);
}

#[test]
fn shorter_keeps_the_prompt_in_view() {
    let mut e = fed(6, 10, "1\r\n2\r\n3\r\n4\r\n$ ");
    e.resize(3, 10);
    assert_eq!(rows(&e), ["3", "4", "$"]);
    assert_eq!(e.screen.cursor(), (2, 2));
    assert_eq!(all_text(&e), "1\n2\n3\n4\n$");
}

#[test]
fn full_screen_programs_put_the_text_back() {
    let mut e = fed(3, 10, "$ app\r\n\x1b[?1049h\x1b[Hfull\r\n\n\n\n");
    assert!(e.screen.alternate());
    assert_eq!(e.screen.history_len(), 0);
    e.resize(4, 6);
    e.feed(b"\x1b[?1049l");
    assert!(!e.screen.alternate());
    assert_eq!(rows(&e), ["$ app", "", "", ""]);
    assert_eq!(e.screen.cursor(), (1, 0));
}

#[test]
fn wide_characters() {
    // One that doesn't fit goes to the next row, and half of one never stays.
    let e = fed(2, 5, "abcd日");
    assert_eq!(rows(&e), ["abcd", "日"]);
    assert_eq!(e.screen.row(0, 0).unwrap().cells[4].part, Part::Filler);
    assert_eq!(rows(&fed(1, 6, "日本\x1b[2Gx")), [" x本"]);
    assert_eq!(rows(&fed(1, 6, "e\u{301}x")), ["e\u{301}x"]);
}

#[test]
fn scrolling_regions() {
    let e = fed(4, 5, "a\r\nb\r\nc\r\nd\x1b[2;3r\x1b[3;1H\n");
    assert_eq!(rows(&e), ["a", "c", "", "d"]);
    // Only what leaves the top of the screen is kept.
    assert_eq!(e.screen.history_len(), 0);
    assert_eq!(
        rows(&fed(4, 5, "a\r\nb\r\nc\r\nd\x1b[2;3r\x1b[2;1H\x1bM")),
        ["a", "", "b", "d"]
    );
}

#[test]
fn styles_and_line_drawing() {
    let e = fed(1, 9, "\x1b[1;31ma\x1b[22;39mb\x1b[48;2;1;2;3mc\x1b[m\x1b(0q\x1b(Bq");
    let cells = &e.screen.row(0, 0).unwrap().cells;
    let bold_red = Style::new().fg(Color::Indexed(1)).add_modifier(Modifier::BOLD);
    assert_eq!(cells[0].style, bold_red);
    assert_eq!(cells[1].style, Style::new());
    assert_eq!(cells[2].style, Style::new().bg(Color::Rgb(1, 2, 3)));
    assert_eq!(e.screen.row(0, 0).unwrap().text(), "abc─q");
}

#[test]
fn modes_and_answers() {
    let mut e = fed(5, 20, "\x1b[?2004h\x1b[?1002h\x1b[?1006h\x1b[?25l\x1b]0;title\x07");
    let m = &e.screen.modes;
    assert!(m.bracketed_paste && m.sgr_mouse && !m.show_cursor);
    assert_eq!(m.mouse, MouseMode::Drags);
    assert_eq!(e.screen.title, "title");
    e.screen.background = Some((0, 16, 255));
    e.feed(b"\x1b[2;3H\x1b[6n\x1b[?2004$p\x1b]11;?\x1b\\");
    assert_eq!(
        String::from_utf8(e.take_replies()).unwrap(),
        "\x1b[2;3R\x1b[?2004;1$y\x1b]11;rgb:0000/1010/ffff\x1b\\"
    );
    assert!(e.take_replies().is_empty());
}

#[test]
fn an_update_shows_all_at_once() {
    let mut e = fed(1, 9, "\x1b[?2026hnew");
    assert_eq!(rows(&e), [""]);
    assert!(e.deadline().is_some());
    e.finish_update();
    assert_eq!(rows(&e), ["new"]);
    assert!(e.deadline().is_none());
}

#[test]
fn an_endless_code_is_given_up() {
    let mut e = fed(1, 9, "\x1b]0;");
    for _ in 0..40 {
        e.feed(&[b'x'; 64 * 1024]);
    }
    e.feed(b"\x07\r\x1b[2Kok");
    assert_eq!(rows(&e), ["ok"]);
}

/// Random output and sizes: no panic, and every row stays as wide as the screen.
#[test]
fn random_output() {
    const BITS: [&str; 24] = [
        "a",
        "word ",
        "日本",
        "e\u{301}",
        "👍",
        "\r\n",
        "\n",
        "\r",
        "\t",
        "\x08",
        "\x1b[",
        "\x1b",
        ";",
        "?",
        "1",
        "7",
        "99999",
        "\x1bM",
        "\x1b[?1049h",
        "\x1b[?1049l",
        "\x1b[2;4r",
        "\x1b[?6h",
        "\x1b[4h",
        "\x1b[?7l",
    ];
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut pick = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 8) as usize % n
    };
    for _ in 0..1500 {
        let mut e = Emulator::with_history(1 + pick(6), 1 + pick(12), pick(20));
        for _ in 0..60 {
            match pick(12) {
                0 => e.resize(pick(8), pick(14)),
                1 => e.feed(&[pick(256) as u8]),
                2..=4 => e.feed(&[b'@' + pick(63) as u8]),
                _ => e.feed(BITS[pick(BITS.len())].as_bytes()),
            }
            let (r, c) = e.screen.size();
            let (row, col) = e.screen.cursor();
            assert!(row < r && col < c);
            assert!((0..r).all(|i| e.screen.row(i, 0).unwrap().cells.len() == c));
            assert!(e.screen.row(r, 0).is_none());
        }
    }
}

#[test]
fn short_history_rows_release_unused_cells() {
    let e = fed(2, 80, "short\r\nsecond\r\n");
    let row = e.screen.row(0, 1).unwrap();
    assert_eq!(row.text(), "short");
    assert!(row.cells.capacity() < 40);
    assert_eq!(e.screen.row(0, 0).unwrap().cells.len(), 80);
}
