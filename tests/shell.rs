//! The terminal and agent panes: keys to and from the program, their place, and
//! ending it.
#![cfg(unix)]

use std::time::{Duration, Instant};

use mmte::api::{Host, Plugin, PluginSpec, Program};
use mmte::document::Document;
use mmte::editor::Editor;
use mmte::explorer::Focus;
use mmte::screen::{Emulator, Modes};
use mmte::shell::{Pane, encode};
use ratatui_crossterm::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers as Mods, MouseButton, MouseEvent, MouseEventKind,
};
use ropey::Rope;

/// It reads no config of the user's. `/bin/sh` is a different shell on each
/// system; MMTE_TEST_SHELL tries another.
fn shell_program() -> String {
    std::env::var("MMTE_TEST_SHELL").unwrap_or_else(|_| "/bin/sh".into())
}

fn editor() -> Editor {
    let mut doc = Document::empty();
    doc.text = Rope::from_str("the code\n");
    let mut ed = Editor::new(doc);
    ed.regs.use_clipboard = false;
    ed.opts.set("mouse").unwrap();
    ed.caps.keyboard = true;
    ed.shell.program = Some(shell_program());
    ed
}

/// Draws a 60x24 screen.
fn screen(ed: &mut Editor) -> Vec<String> {
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(60, 24)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    let buf = term.backend().buffer();
    (0..24)
        .map(|y| (0..60).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .map(|row| row.trim_end().to_string())
        .collect()
}

fn until(ed: &mut Editor, what: &str, done: impl Fn(&Editor, &[String]) -> bool) {
    let start = Instant::now();
    loop {
        ed.terminal_tick();
        let rows = screen(ed);
        if done(ed, &rows) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "no {what}:\n{}",
            rows.join("\n")
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn until_row(ed: &mut Editor, row: &str) {
    until(ed, row, |_, rows| rows.iter().any(|r| r == row));
}

fn press(ed: &mut Editor, code: KeyCode, mods: Mods) {
    ed.handle_key(KeyEvent::new(code, mods));
}

fn cmd_j(ed: &mut Editor) {
    press(ed, KeyCode::Char('j'), Mods::SUPER);
    screen(ed);
}

/// Whether the shell in the active pane waits for a command, with nothing
/// typed yet.
fn at_prompt(ed: &Editor) -> bool {
    let pane = ed.pane(ed.active_pane().unwrap_or(Pane::Terminal));
    let Some(e) = pane.emulator() else { return false };
    e.screen.row(e.screen.cursor().0, 0).unwrap().text().ends_with('$')
}

/// Gives the shell a command. Typed before the prompt is there, it would be
/// shown twice or have the prompt after it, depending on the shell.
fn command(ed: &mut Editor, text: &str) {
    until(ed, "prompt", |ed, _| at_prompt(ed));
    for c in text.chars() {
        press(ed, KeyCode::Char(c), Mods::NONE);
    }
    // Shown now, so the next command can't take this prompt for its own.
    until(ed, "echo", |ed, _| !at_prompt(ed));
    press(ed, KeyCode::Enter, Mods::NONE);
}

/// Types a line into a program.
fn line(ed: &mut Editor, text: &str) {
    for c in text.chars() {
        press(ed, KeyCode::Char(c), Mods::NONE);
    }
    press(ed, KeyCode::Enter, Mods::NONE);
}

fn mouse(ed: &mut Editor, kind: MouseEventKind, x: u16, y: u16) {
    ed.handle_mouse(MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: Mods::NONE,
    });
    screen(ed);
}

#[test]
fn typing_hiding_and_exit() {
    let mut ed = editor();
    screen(&mut ed);
    assert!(!ed.shell.running(), "nothing runs until asked for");
    cmd_j(&mut ed);
    assert!((ed.active_pane() == Some(Pane::Terminal)) && ed.shell.running());
    command(&mut ed, "echo sum-$((40+2))");
    until_row(&mut ed, "sum-42");
    let rows = screen(&mut ed);
    assert!(rows[0].contains("the code"), "{rows:?}");
    assert!(rows[15].starts_with(" Terminal"), "{rows:?}");
    assert!(rows[22].contains("TERMINAL"), "{rows:?}");
    assert_eq!(ed.doc.text.to_string(), "the code\n");

    // Hidden, the shell goes on, and the keys are the editor's again.
    command(&mut ed, "x=kept");
    cmd_j(&mut ed);
    assert!(!ed.shell.shown && ed.shell.running());
    ed.type_keys("x");
    assert_eq!(ed.doc.text.to_string(), "he code\n");
    cmd_j(&mut ed);
    command(&mut ed, "echo $x-$x");
    until_row(&mut ed, "kept-kept");

    command(&mut ed, "exit");
    until(&mut ed, "end", |ed, _| !ed.shell.running());
    assert!(!ed.shell.shown && ed.focus == Focus::Editor);
    // And a new one can start.
    ed.run_ex("terminal");
    command(&mut ed, "echo a$((1+1))");
    until_row(&mut ed, "a2");
}

#[test]
fn moving_between_the_code_and_the_pane() {
    let mut ed = editor();
    screen(&mut ed);
    ed.type_keys("i");
    cmd_j(&mut ed);
    // Cmd-Up leaves it in view.
    press(&mut ed, KeyCode::Up, Mods::SUPER);
    assert!(ed.shell.shown && ed.focus == Focus::Editor);
    ed.type_keys("x");
    assert_eq!(ed.doc.text.to_string(), "he code\n", "Insert mode had ended");
    // Cmd-J from the code goes into it, and doesn't hide it.
    cmd_j(&mut ed);
    assert!((ed.active_pane() == Some(Pane::Terminal)));
    mouse(&mut ed, MouseEventKind::Down(MouseButton::Left), 5, 0);
    assert!(ed.shell.shown && ed.focus == Focus::Editor);
    mouse(&mut ed, MouseEventKind::Down(MouseButton::Left), 5, 18);
    assert!((ed.active_pane() == Some(Pane::Terminal)));

    // Without Cmd, Ctrl-\ does it; with Cmd, that is the shell's.
    press(&mut ed, KeyCode::Char('\\'), Mods::CONTROL);
    assert!(ed.shell.shown);
    ed.caps.keyboard = false;
    press(&mut ed, KeyCode::Char('4'), Mods::CONTROL);
    assert!(!ed.shell.shown);
}

#[test]
fn the_shell_knows_its_size() {
    let mut ed = editor();
    cmd_j(&mut ed);
    // 22 rows without the status lines: a third is the pane's, one its title.
    command(&mut ed, "stty size");
    until_row(&mut ed, "6 60");
    // Dragged by its title row.
    mouse(&mut ed, MouseEventKind::Down(MouseButton::Left), 5, 15);
    mouse(&mut ed, MouseEventKind::Drag(MouseButton::Left), 5, 10);
    mouse(&mut ed, MouseEventKind::Up(MouseButton::Left), 5, 10);
    command(&mut ed, "stty size");
    until_row(&mut ed, "11 60");
    // The code keeps some rows.
    mouse(&mut ed, MouseEventKind::Down(MouseButton::Left), 5, 10);
    mouse(&mut ed, MouseEventKind::Drag(MouseButton::Left), 5, 0);
    assert!(screen(&mut ed)[4].starts_with(" Terminal"));
}

#[test]
fn control_c_reaches_the_program() {
    let mut ed = editor();
    cmd_j(&mut ed);
    command(&mut ed, "echo go; sleep 60; echo $?-status");
    until_row(&mut ed, "go");
    press(&mut ed, KeyCode::Char('c'), Mods::CONTROL);
    until(&mut ed, "prompt after ^C", |ed, rows| {
        at_prompt(ed) && rows.iter().any(|r| r.starts_with("^C"))
    });
    command(&mut ed, "echo ba''ck");
    until_row(&mut ed, "back");
}

#[test]
fn scrolling_back() {
    let mut ed = editor();
    cmd_j(&mut ed);
    command(&mut ed, "i=0; while [ $i -lt 50 ]; do i=$((i+1)); echo n$i; done");
    until_row(&mut ed, "n50");
    for _ in 0..5 {
        mouse(&mut ed, MouseEventKind::ScrollUp, 5, 18);
    }
    assert_eq!(ed.shell.back, 15);
    assert!(!screen(&mut ed).iter().any(|r| r == "n50"));
    press(&mut ed, KeyCode::PageDown, Mods::SHIFT);
    assert_eq!(ed.shell.back, 10);
    // Typing goes back to the newest.
    press(&mut ed, KeyCode::Char(' '), Mods::NONE);
    assert_eq!(ed.shell.back, 0);
    until_row(&mut ed, "n50");
}

/// Runs a program that takes the whole pane, switches on `modes` and shows the keys it gets.
fn full_screen(ed: &mut Editor, modes: &str) {
    command(
        ed,
        &format!("stty -icanon -echo; printf '\\033[?1049h{modes}'; cat -uv"),
    );
    until(ed, "full screen", |ed, _| {
        ed.shell.emulator().is_some_and(|e| e.screen.alternate())
    });
}

#[test]
fn the_wheel_goes_to_a_program_that_asked_for_the_mouse() {
    let mut ed = editor();
    cmd_j(&mut ed);
    full_screen(&mut ed, r"\033[?1000h\033[?1006h");
    // The pane's text starts at row 16.
    mouse(&mut ed, MouseEventKind::ScrollUp, 5, 18);
    mouse(&mut ed, MouseEventKind::ScrollDown, 0, 16);
    until_row(&mut ed, "^[[<64;6;3M^[[<65;1;1M");
}

#[test]
fn buttons_go_to_a_program_that_asked_for_the_mouse() {
    let left = MouseButton::Left;
    let mut ed = editor();
    cmd_j(&mut ed);
    full_screen(&mut ed, r"\033[?1002h\033[?1006h");
    mouse(&mut ed, MouseEventKind::Down(left), 5, 18);
    mouse(&mut ed, MouseEventKind::Drag(left), 6, 18);
    // Let go over the code: still the program's, at its nearest cell.
    mouse(&mut ed, MouseEventKind::Up(left), 7, 2);
    until_row(&mut ed, "^[[<0;6;3M^[[<32;7;3M^[[<0;8;1m");
    assert_eq!(ed.active_pane(), Some(Pane::Terminal));

    // Keys while it is held don't keep the release from it.
    line(&mut ed, "");
    mouse(&mut ed, MouseEventKind::Down(MouseButton::Right), 0, 16);
    press(&mut ed, KeyCode::Char('k'), Mods::NONE);
    press(&mut ed, KeyCode::Up, Mods::SUPER);
    ed.type_keys(":");
    mouse(&mut ed, MouseEventKind::Up(MouseButton::Right), 1, 16);
    ed.type_keys("<Esc>");
    until(&mut ed, "the release", |_, rows| {
        rows.iter().any(|r| r.ends_with("^[[<2;1;1Mk^[[<2;2;1m"))
    });

    // With Shift it selects, as without a program that wants it.
    let y = screen(&mut ed).iter().position(|r| r.starts_with("^[[<0;6")).unwrap() as u16;
    for (kind, x) in [(MouseEventKind::Down(left), 0), (MouseEventKind::Drag(left), 3)] {
        ed.handle_mouse(MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: Mods::SHIFT,
        });
    }
    assert_eq!(ed.shell.selected_text().as_deref(), Some("^[[<"));
    mouse(&mut ed, MouseEventKind::Up(left), 3, y);
    assert_eq!(ed.doc.text.to_string(), "the code\n");
}

#[test]
fn a_program_gets_no_more_of_the_mouse_than_it_asked_for() {
    let left = MouseButton::Left;
    for (modes, want) in [
        // Presses only, in the older format, where a release has no button.
        (r"\033[?1000h", "^[[M !!^[[M#\"!"),
        (r"\033[?1003h\033[?1006h", "^[[<0;1;1M^[[<32;2;1M^[[<0;2;1m^[[<35;3;1M"),
    ] {
        let mut ed = editor();
        cmd_j(&mut ed);
        full_screen(&mut ed, modes);
        mouse(&mut ed, MouseEventKind::Down(left), 0, 16);
        mouse(&mut ed, MouseEventKind::Drag(left), 1, 16);
        mouse(&mut ed, MouseEventKind::Up(left), 1, 16);
        mouse(&mut ed, MouseEventKind::Moved, 2, 16);
        until_row(&mut ed, want);
    }
}

/// On a screen that gets too small for the pane, its keys must not reach the file.
#[test]
fn keys_for_a_pane_without_room() {
    let small = |ed: &mut Editor, height| {
        let mut term =
            ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(60, height)).unwrap();
        term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    };
    let said = |ed: &Editor| ed.message.as_ref().map(|m| m.text.clone()).unwrap_or_default();
    let mut ed = editor();
    cmd_j(&mut ed);
    until(&mut ed, "prompt", |ed, _| at_prompt(ed));
    small(&mut ed, 8);
    assert!(
        said(&ed).starts_with("Not enough room for the terminal"),
        "{}",
        said(&ed)
    );
    line(&mut ed, "xdd:%d");
    ed.handle_paste("pasted\n");
    small(&mut ed, 8);
    assert!(
        said(&ed).starts_with("Not enough room for the terminal"),
        "{}",
        said(&ed)
    );
    assert_eq!(ed.doc.text.to_string(), "the code\n");

    // With room again the keys are the program's, which got none of those.
    screen(&mut ed);
    assert_eq!(said(&ed), "");
    assert!(at_prompt(&ed));
    command(&mut ed, "echo ba''ck");
    until_row(&mut ed, "back");

    // Going to the code, by key or by a click, is a choice.
    small(&mut ed, 8);
    mouse(&mut ed, MouseEventKind::Down(MouseButton::Left), 0, 0);
    assert_eq!(ed.focus, Focus::Editor);
    cmd_j(&mut ed);
    small(&mut ed, 8);
    press(&mut ed, KeyCode::Char('j'), Mods::SUPER);
    assert!(!ed.shell.shown);
    ed.type_keys("x");
    assert_eq!(ed.doc.text.to_string(), "he code\n");
}

#[test]
fn the_wheel_in_the_older_mouse_format() {
    let mut ed = editor();
    cmd_j(&mut ed);
    full_screen(&mut ed, r"\033[?1000h");
    mouse(&mut ed, MouseEventKind::ScrollUp, 5, 18);
    mouse(&mut ed, MouseEventKind::ScrollDown, 0, 16);
    until_row(&mut ed, "^[[M`&#^[[Ma!!");
}

#[test]
fn the_wheel_is_arrow_keys_without_the_mouse() {
    let mut ed = editor();
    cmd_j(&mut ed);
    full_screen(&mut ed, "");
    mouse(&mut ed, MouseEventKind::ScrollUp, 5, 18);
    until_row(&mut ed, "^[[A^[[A^[[A");
}

#[test]
fn output_without_end_and_stopping() {
    let mut ed = editor();
    cmd_j(&mut ed);
    command(&mut ed, "echo pid=$$; while :; do echo again; done");
    until_row(&mut ed, "again");
    let e = ed.shell.emulator().unwrap();
    let (rows, back) = (e.screen.size().0, e.screen.history_len());
    let pid = (0..rows + back)
        .filter_map(|i| e.screen.row(i, back))
        .find_map(|r| r.text().strip_prefix("pid=")?.parse::<i32>().ok())
        .unwrap();
    // SAFETY: signal 0 only asks whether the process is there.
    let alive = || unsafe { libc::kill(pid, 0) } == 0;
    assert!(alive());
    let start = Instant::now();
    ed.shell.stop();
    assert!(!alive() && start.elapsed() < Duration::from_secs(3));
}

#[test]
fn pasting() {
    let mut ed = editor();
    cmd_j(&mut ed);
    ed.handle_paste("echo one-$((1))\necho two-$((2))\n");
    // Both lines are there at once, so a prompt may come before the output.
    until(&mut ed, "output", |_, rows| rows.iter().any(|r| r.ends_with("two-2")));
    assert!(screen(&mut ed).iter().any(|r| r.ends_with("one-1")));
    assert_eq!(ed.doc.text.to_string(), "the code\n");
}

#[test]
fn a_shell_that_cannot_start() {
    let mut ed = editor();
    ed.shell.program = Some("/no/such/shell".into());
    cmd_j(&mut ed);
    assert!(!ed.shell.shown && ed.focus == Focus::Editor);
    assert!(ed.message.as_ref().unwrap().text.contains("/no/such/shell"));
}

#[test]
fn keys_as_bytes() {
    let sent = |code, mods| String::from_utf8(encode(KeyEvent::new(code, mods), &Modes::default())).unwrap();
    let char = KeyCode::Char;
    for (code, mods, want) in [
        (char('a'), Mods::NONE, "a"),
        (char('é'), Mods::NONE, "é"),
        (char('a'), Mods::SHIFT, "A"),
        (char('c'), Mods::CONTROL, "\x03"),
        (char(' '), Mods::CONTROL, "\0"),
        (char('\\'), Mods::CONTROL, "\x1c"),
        (char('4'), Mods::CONTROL, "\x1c"),
        (char('b'), Mods::ALT, "\x1bb"),
        (KeyCode::Enter, Mods::NONE, "\r"),
        (KeyCode::Esc, Mods::NONE, "\x1b"),
        (KeyCode::Backspace, Mods::NONE, "\x7f"),
        (KeyCode::Backspace, Mods::ALT, "\x1b\x7f"),
        (KeyCode::BackTab, Mods::SHIFT, "\x1b[Z"),
        (KeyCode::Up, Mods::NONE, "\x1b[A"),
        (KeyCode::Left, Mods::ALT, "\x1b[1;3D"),
        (KeyCode::Right, Mods::CONTROL | Mods::SHIFT, "\x1b[1;6C"),
        (KeyCode::Delete, Mods::NONE, "\x1b[3~"),
        (KeyCode::F(1), Mods::NONE, "\x1bOP"),
        (KeyCode::F(5), Mods::SHIFT, "\x1b[15;2~"),
        (KeyCode::F(12), Mods::NONE, "\x1b[24~"),
    ] {
        assert_eq!(sent(code, mods), want, "{code:?} {mods:?}");
    }
    let mut e = Emulator::new(2, 9);
    e.feed(b"\x1b[?1h");
    let up = KeyEvent::new(KeyCode::Up, Mods::NONE);
    assert_eq!(encode(up, &e.screen.modes), b"\x1bOA");
}

fn drag(ed: &mut Editor, from: (u16, u16), to: (u16, u16)) {
    mouse(ed, MouseEventKind::Down(MouseButton::Left), from.0, from.1);
    mouse(ed, MouseEventKind::Drag(MouseButton::Left), to.0, to.1);
    mouse(ed, MouseEventKind::Up(MouseButton::Left), to.0, to.1);
}

#[test]
fn selecting_and_copying() {
    let mut ed = editor();
    cmd_j(&mut ed);
    // Cleared first, so the rows are known. The pane's text starts at row 16.
    command(
        &mut ed,
        "clear; printf 'one two\\nsee /tmp/a-b.txt:3, ok\\n\\346\\227\\245 x\\n'; sleep 60",
    );
    until(&mut ed, "output", |_, rows| {
        rows[16] == "one two" && rows[18].ends_with('x')
    });
    let selected = |ed: &Editor| ed.shell.selected_text();
    let down = MouseEventKind::Down(MouseButton::Left);

    drag(&mut ed, (4, 16), (2, 17));
    assert_eq!(selected(&ed).unwrap(), "two\nsee");
    drag(&mut ed, (2, 17), (4, 16));
    assert_eq!(selected(&ed).unwrap(), "two\nsee", "backwards");
    // Half of a wide character is all of it.
    drag(&mut ed, (1, 18), (3, 18));
    assert_eq!(selected(&ed).unwrap(), "日 x");
    // A click takes it away; on the same place again it takes the word, then the line.
    mouse(&mut ed, down, 6, 17);
    assert_eq!(selected(&ed), None);
    mouse(&mut ed, down, 6, 17);
    assert_eq!(selected(&ed).unwrap(), "/tmp/a-b.txt:3");
    mouse(&mut ed, down, 6, 17);
    assert_eq!(selected(&ed).unwrap(), "see /tmp/a-b.txt:3, ok");

    // Ctrl-C copies, and the program goes on; the next one is for the program.
    press(&mut ed, KeyCode::Char('c'), Mods::CONTROL);
    assert_eq!(ed.regs.get('+').unwrap().text, "see /tmp/a-b.txt:3, ok");
    assert_eq!(selected(&ed), None);
    assert!(!screen(&mut ed).iter().any(|r| r.contains("^C")));
    press(&mut ed, KeyCode::Char('c'), Mods::CONTROL);
    until(&mut ed, "^C", |_, rows| rows.iter().any(|r| r.contains("^C")));
}

#[test]
fn a_selection_stays_on_its_text() {
    let mut ed = editor();
    cmd_j(&mut ed);
    command(
        &mut ed,
        "clear; echo keep me; read x; for i in 1 2 3 4 5 6 7 8 9; do echo n$i; done",
    );
    until(&mut ed, "output", |_, rows| rows[16] == "keep me");
    drag(&mut ed, (0, 16), (6, 16));
    assert_eq!(ed.shell.selected_text().unwrap(), "keep me");
    // Typing drops it, so what follows is selected again before the output comes.
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(ed.shell.selected_text(), None);
    drag(&mut ed, (0, 16), (6, 16));
    until(&mut ed, "end", |ed, _| {
        ed.shell.emulator().unwrap().screen.history_len() > 0
    });
    until_row(&mut ed, "n9");
    assert_eq!(ed.shell.selected_text().unwrap(), "keep me");
    // Dragging past the top scrolls back.
    drag(&mut ed, (0, 17), (0, 10));
    assert_eq!(ed.shell.back, 1);
}

#[test]
fn a_long_line_copies_as_one() {
    let mut ed = editor();
    cmd_j(&mut ed);
    let long = "0123456789".repeat(7);
    command(&mut ed, &format!("clear; echo {long}; sleep 60"));
    until(&mut ed, "output", |_, rows| rows[17] == "0123456789");
    for _ in 0..3 {
        mouse(&mut ed, MouseEventKind::Down(MouseButton::Left), 3, 17);
    }
    assert_eq!(ed.shell.selected_text().unwrap(), long);
}

#[test]
fn resizing_with_keys() {
    let dir = std::env::temp_dir().join(format!("mmte-shell-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let title = |ed: &mut Editor| screen(ed).iter().position(|r| r.starts_with(" Terminal")).unwrap();
    let shift_cmd = |ed: &mut Editor, c| press(ed, KeyCode::Char(c), Mods::SUPER | Mods::SHIFT);

    let mut ed = editor();
    ed.set_state_dir(Some(dir.clone()));
    cmd_j(&mut ed);
    assert_eq!(title(&mut ed), 15);
    // Two before the next frame count as two.
    shift_cmd(&mut ed, 'K');
    shift_cmd(&mut ed, 'K');
    assert_eq!(title(&mut ed), 11);
    command(&mut ed, "stty size");
    until_row(&mut ed, "10 60");
    shift_cmd(&mut ed, 'J');
    assert_eq!(title(&mut ed), 13);
    assert!((ed.active_pane() == Some(Pane::Terminal)), "still in the pane");
    // From the code too, with a key of the user's own.
    press(&mut ed, KeyCode::Up, Mods::SUPER);
    ed.run_action(mmte::keymap::Action::Named("terminal.shorter"));
    assert_eq!(title(&mut ed), 15);
    // As far as there is room, and back at once.
    for _ in 0..30 {
        shift_cmd(&mut ed, 'k');
    }
    assert_eq!(title(&mut ed), 4);
    shift_cmd(&mut ed, 'j');
    assert_eq!(title(&mut ed), 6);

    // The next mmte starts with that height.
    let mut next = editor();
    next.set_state_dir(Some(dir.clone()));
    next.apply_config(&mmte::config::Config::load(std::path::Path::new("/nonexistent")));
    cmd_j(&mut next);
    assert_eq!(title(&mut next), 6);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn agent(command: &str) -> Editor {
    let mut ed = editor();
    ed.agent.program = Some(shell_program());
    ed.opts.agentcommand = command.into();
    ed
}

fn cmd_option_b(ed: &mut Editor) {
    press(ed, KeyCode::Char('b'), Mods::SUPER | Mods::ALT);
    screen(ed);
}

/// The screen's column with the line beside the agent, on row 3.
fn rule(ed: &mut Editor) -> Option<usize> {
    screen(ed)[3].chars().position(|c| c == '│')
}

#[test]
fn the_agent_pane() {
    let mut ed = agent("echo agent-$((40+2)); cat");
    screen(&mut ed);
    cmd_option_b(&mut ed);
    assert_eq!(ed.active_pane(), Some(Pane::Agent));
    until(&mut ed, "output", |_, rows| rows[1].starts_with("agent-42"));
    // On the left, with two fifths of the 60 columns.
    let rows = screen(&mut ed);
    assert!(
        rows[0].starts_with(" echo × │ +") && rows[0].contains("the code"),
        "{rows:?}"
    );
    assert!(rows[22].contains("AGENT"), "{rows:?}");
    assert_eq!(rule(&mut ed), Some(23));
    line(&mut ed, "hello");
    // Once as typed, once from the program.
    until(&mut ed, "answer", |_, rows| {
        rows[2].starts_with("hello") && rows[3].starts_with("hello")
    });
    assert_eq!(ed.doc.text.to_string(), "the code\n");

    // Cmd with the arrow towards the code leaves it open; the key hides it from
    // inside, and the program goes on.
    press(&mut ed, KeyCode::Right, Mods::SUPER);
    assert!(ed.agent.shown && ed.focus == Focus::Editor);
    cmd_option_b(&mut ed);
    assert_eq!(ed.active_pane(), Some(Pane::Agent), "into it first");
    cmd_option_b(&mut ed);
    assert!(!ed.agent.shown && ed.agent.running() && ed.focus == Focus::Editor);
    cmd_option_b(&mut ed);
    assert!(screen(&mut ed)[3].starts_with("hello"));

    // Shift-Enter isn't Enter alone.
    press(&mut ed, KeyCode::Enter, Mods::SHIFT);
    until(&mut ed, "Esc", |_, rows| rows.iter().any(|r| r.starts_with("^[")));
    // Its program ending closes the pane.
    press(&mut ed, KeyCode::Char('d'), Mods::CONTROL);
    until(&mut ed, "end", |ed, _| !ed.agent.running());
    assert!(!ed.agent.shown && ed.focus == Focus::Editor);
}

#[test]
fn the_agent_is_across_from_the_panel_and_resizes() {
    let mut ed = agent("cat");
    cmd_option_b(&mut ed);
    let shift_cmd = |ed: &mut Editor, c| press(ed, KeyCode::Char(c), Mods::SUPER | Mods::SHIFT);
    shift_cmd(&mut ed, 'k');
    assert_eq!(rule(&mut ed), Some(27));
    shift_cmd(&mut ed, 'j');
    assert_eq!(rule(&mut ed), Some(23));
    drag(&mut ed, (23, 5), (25, 5));
    assert_eq!(rule(&mut ed), Some(25));
    drag(&mut ed, (25, 5), (59, 5));
    assert_eq!(rule(&mut ed), Some(29), "the code keeps 30 columns");
    ed.opts.set("panelside=left").unwrap();
    assert_eq!(rule(&mut ed), Some(30));
    drag(&mut ed, (30, 5), (35, 5));
    assert_eq!(rule(&mut ed), Some(35));
    press(&mut ed, KeyCode::Left, Mods::SUPER);
    assert_eq!(ed.focus, Focus::Editor);
    // `window.right` goes into it, past the last window.
    ed.run_action(mmte::keymap::Action::Named("window.right"));
    assert_eq!(ed.active_pane(), Some(Pane::Agent));
}

#[test]
fn both_panes_and_the_dock() {
    let mut ed = agent("echo from-agent; cat");
    ed.opts.set("dock").unwrap();
    ed.opts.set("dockside=bottom").unwrap();
    let rows = screen(&mut ed);
    let at = rows[21]
        .find(" A")
        .expect("an icon, without its name as the names don't fit") as u16;
    let at = rows[21][..at as usize].chars().count() as u16 + 1;
    let click = |ed: &mut Editor| {
        mouse(ed, MouseEventKind::Down(MouseButton::Left), at, 21);
        mouse(ed, MouseEventKind::Up(MouseButton::Left), at, 21);
    };
    click(&mut ed);
    assert_eq!(ed.active_pane(), Some(Pane::Agent));
    until(&mut ed, "output", |_, rows| rows[1].starts_with("from-agent"));
    // The terminal goes under the code only, and each has its own keys.
    cmd_j(&mut ed);
    assert_eq!(ed.active_pane(), Some(Pane::Terminal));
    command(&mut ed, "echo in-$((3+4))");
    until(&mut ed, "both", |_, rows| {
        rows[1].starts_with("from-agent") && rows.iter().any(|r| r.ends_with("│in-7"))
    });
    click(&mut ed);
    assert!(!ed.agent.shown && ed.shell.shown);
}

#[test]
fn an_agent_that_is_not_there() {
    let mut ed = agent("no-such-agent --flag");
    cmd_option_b(&mut ed);
    until(&mut ed, "end", |ed, _| !ed.agent.running());
    let text = &ed.message.as_ref().unwrap().text;
    assert!(text.starts_with("can't find no-such-agent;"), "{text}");
    assert!(!ed.agent.shown);
}

#[test]
fn the_agent_pane_starts_nothing_by_itself() {
    assert_eq!(mmte::options::Options::default().agentcommand, "");
    let mut ed = agent("");
    cmd_option_b(&mut ed);
    command(&mut ed, "echo shell-$((1+1))");
    until(&mut ed, "a shell", |_, rows| {
        rows.iter().any(|r| r.starts_with("shell-2"))
    });
}

#[test]
fn quitting_asks_while_something_runs() {
    let asked = |ed: &mut Editor| screen(ed).join("\n").contains("Still running in");
    // A shell that waits for a command is no reason to ask.
    let mut ed = editor();
    cmd_j(&mut ed);
    command(&mut ed, "echo up");
    until_row(&mut ed, "up");
    press(&mut ed, KeyCode::Up, Mods::SUPER);
    ed.run_ex("q");
    assert!(ed.quit);

    for (ex, restart) in [("q", false), ("qa", false), ("restart", true)] {
        let mut ed = editor();
        cmd_j(&mut ed);
        command(&mut ed, "echo go; sleep 60");
        until_row(&mut ed, "go");
        let start = Instant::now();
        while !ed.shell.busy() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Hidden or not.
        cmd_j(&mut ed);
        ed.run_ex(ex);
        assert!(!ed.quit && asked(&mut ed), "{ex}");
        press(&mut ed, KeyCode::Enter, Mods::NONE);
        assert!(!ed.quit && !asked(&mut ed) && ed.shell.running(), "Enter keeps it open");
        ed.run_ex(ex);
        press(&mut ed, KeyCode::Down, Mods::NONE);
        press(&mut ed, KeyCode::Enter, Mods::NONE);
        assert!(ed.quit && ed.restart_requested == restart, "{ex}");
    }

    // An agent's command counts for as long as it is there, and `!` doesn't ask.
    let mut ed = agent("cat");
    cmd_option_b(&mut ed);
    press(&mut ed, KeyCode::Up, Mods::SUPER);
    ed.run_ex("q");
    assert!(!ed.quit && screen(&mut ed).join("\n").contains("Still running in the agent pane "));
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(!ed.quit);
    ed.run_ex("q!");
    assert!(ed.quit);

    // Nor does a restart, for agents.
    let mut ed = agent("cat");
    cmd_option_b(&mut ed);
    press(&mut ed, KeyCode::Up, Mods::SUPER);
    assert!(ed.agent.running());
    ed.run_ex("restart");
    assert!(ed.quit && ed.restart_requested && !asked(&mut ed));
}

#[test]
fn unsaved_changes_and_running_programs_are_two_questions() {
    let mut ed = agent("cat");
    ed.opts.set("editorstyle=mouse").unwrap();
    ed.settle_style();
    screen(&mut ed);
    ed.type_keys("x");
    cmd_option_b(&mut ed);
    press(&mut ed, KeyCode::Up, Mods::SUPER);
    press(&mut ed, KeyCode::Char('q'), Mods::CONTROL);
    assert!(screen(&mut ed).join("\n").contains("Save changes"));
    press(&mut ed, KeyCode::Down, Mods::NONE);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert!(!ed.quit && screen(&mut ed).join("\n").contains("Still running in"));
    press(&mut ed, KeyCode::Down, Mods::NONE);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert!(ed.quit);
}

#[test]
fn the_agent_resizes_from_the_code_and_near_its_line() {
    let shift_cmd = |ed: &mut Editor, c| press(ed, KeyCode::Char(c), Mods::SUPER | Mods::SHIFT);
    let mut ed = agent("cat");
    cmd_option_b(&mut ed);
    assert_eq!(rule(&mut ed), Some(23));
    shift_cmd(&mut ed, 'l');
    assert_eq!(rule(&mut ed), Some(27), "from the agent");
    press(&mut ed, KeyCode::Right, Mods::SUPER);
    shift_cmd(&mut ed, 'H');
    assert_eq!((rule(&mut ed), &ed.focus), (Some(23), &Focus::Editor));
    cmd_j(&mut ed);
    shift_cmd(&mut ed, 'l');
    assert_eq!(rule(&mut ed), Some(27), "from the terminal");
    assert_eq!(ed.active_pane(), Some(Pane::Terminal));

    // A column beside the line will do.
    drag(&mut ed, (26, 5), (20, 5));
    assert_eq!(rule(&mut ed), Some(20));
    drag(&mut ed, (21, 5), (25, 5));
    assert_eq!(rule(&mut ed), Some(25));
    // Further away it isn't the line.
    drag(&mut ed, (28, 5), (20, 5));
    assert_eq!(rule(&mut ed), Some(25));

    // On the right, the keys still move the line their way.
    ed.opts.set("panelside=left").unwrap();
    let before = rule(&mut ed).unwrap();
    shift_cmd(&mut ed, 'h');
    assert_eq!(rule(&mut ed), Some(before - 4));
    shift_cmd(&mut ed, 'l');
    assert_eq!(rule(&mut ed), Some(before));

    // Hidden, there is nothing to resize.
    cmd_option_b(&mut ed);
    cmd_option_b(&mut ed);
    let width = ed.opts.agentwidth;
    shift_cmd(&mut ed, 'h');
    assert_eq!((ed.agent.shown, ed.opts.agentwidth), (false, width));
}

#[test]
fn dragging_the_agents_title_moves_it_across() {
    let mut ed = agent("cat");
    cmd_option_b(&mut ed);
    assert_eq!(rule(&mut ed), Some(23));
    // A small slip leaves it there.
    drag(&mut ed, (2, 0), (25, 0));
    assert_eq!((rule(&mut ed), ed.opts.panelside.as_str()), (Some(23), "right"));
    drag(&mut ed, (2, 0), (55, 0));
    assert_eq!((rule(&mut ed), ed.opts.panelside.as_str()), (Some(36), "left"));
    assert_eq!(ed.active_pane(), Some(Pane::Agent));
    drag(&mut ed, (39, 0), (3, 0));
    assert_eq!((rule(&mut ed), ed.opts.panelside.as_str()), (Some(23), "right"));
}

#[test]
fn resizing_a_window_beside_the_agent() {
    let action = |ed: &mut Editor, name| ed.run_action(mmte::keymap::Action::Named(name));
    let mut ed = agent("cat");
    screen(&mut ed);
    action(&mut ed, "window.resize");
    assert!(!ed.resizing, "there is nothing beside it");
    cmd_option_b(&mut ed);
    press(&mut ed, KeyCode::Right, Mods::SUPER);
    action(&mut ed, "window.resize_right");
    assert_eq!(rule(&mut ed), Some(27));
    action(&mut ed, "window.resize");
    press(&mut ed, KeyCode::Char('h'), Mods::NONE);
    assert_eq!(rule(&mut ed), Some(23));
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(!ed.resizing);
    // On the right, the line still goes the way of the key.
    ed.opts.set("panelside=left").unwrap();
    assert_eq!(rule(&mut ed), Some(36));
    action(&mut ed, "window.resize_left");
    assert_eq!(rule(&mut ed), Some(32));
}

/// The default config's keys for moving between windows.
fn window_keys() -> mmte::keymap::Keymap {
    let table = toml::from_str(
        "[normal]\n\"<C-h>\" = \"window.left\"\n\"<C-j>\" = \"window.down\"\n\"<C-k>\" = \"window.up\"\n\"<C-l>\" = \"window.right\"\n",
    );
    let mut errors = Vec::new();
    let keys = mmte::keymap::Keymap::parse(&table.unwrap(), &mut errors);
    assert!(errors.is_empty(), "{errors:?}");
    keys
}

#[test]
fn control_hjkl_move_between_the_panes() {
    let ctrl = |ed: &mut Editor, c| {
        press(ed, KeyCode::Char(c), Mods::CONTROL);
        screen(ed);
    };
    let mut ed = agent("cat");
    ed.keymap = window_keys();
    cmd_option_b(&mut ed);
    cmd_j(&mut ed);
    // The agent is left of both the code and the terminal.
    ctrl(&mut ed, 'h');
    assert_eq!(ed.focus, Focus::Agent);
    ctrl(&mut ed, 'l');
    assert_eq!(ed.focus, Focus::Editor);
    ctrl(&mut ed, 'j');
    assert_eq!(ed.focus, Focus::Terminal);
    ctrl(&mut ed, 'k');
    assert_eq!(ed.focus, Focus::Editor);
    ctrl(&mut ed, 'h');
    assert_eq!(ed.focus, Focus::Agent);

    // Nothing is above the agent, so its program gets the key.
    ctrl(&mut ed, 'k');
    assert_eq!(ed.focus, Focus::Agent);
    until(&mut ed, "the key", |_, rows| rows[1].starts_with("^K"));

    // Without the bindings every key is the program's.
    ed.keymap = Default::default();
    ctrl(&mut ed, 'l');
    assert_eq!(ed.focus, Focus::Agent);
    until(&mut ed, "both keys", |_, rows| rows[1].starts_with("^K^L"));
}

#[test]
fn control_l_goes_to_the_panel_beside_the_terminal() {
    let mut ed = editor();
    ed.keymap = window_keys();
    ed.opts.set("dock").unwrap();
    ed.run_action(mmte::keymap::Action::Named("plugins.toggle"));
    screen(&mut ed);
    cmd_j(&mut ed);
    press(&mut ed, KeyCode::Char('l'), Mods::CONTROL);
    assert_eq!(ed.focus, Focus::Plugins);
    press(&mut ed, KeyCode::Char('h'), Mods::CONTROL);
    assert_eq!(ed.focus, Focus::Editor);
}

#[test]
fn a_command_in_the_terminal() {
    let mut ed = editor();
    // With no shell there: its output stays until Enter.
    ed.run_ex("terminal echo one | tr o 0; exit 3");
    assert_eq!(ed.active_pane(), Some(Pane::Terminal));
    until(&mut ed, "the end", |_, rows| {
        rows.iter().any(|r| r.contains("ended with status 3, Enter closes"))
    });
    until_row(&mut ed, "0ne");
    // Cmd-J hides and shows it, and other keys do nothing.
    cmd_j(&mut ed);
    assert!(!ed.shell.shown);
    cmd_j(&mut ed);
    press(&mut ed, KeyCode::Char('x'), Mods::NONE);
    until_row(&mut ed, "0ne");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert!(!ed.shell.shown && !ed.shell.running() && ed.focus == Focus::Editor);

    // A shell is still there afterwards, and one that prints nothing closes itself.
    cmd_j(&mut ed);
    command(&mut ed, "X=kept");
    ed.run_ex("terminal read x");
    line(&mut ed, "");
    until(&mut ed, "the shell", |ed, _| ed.focus == Focus::Editor);
    assert!(ed.shell.shown && ed.shell.running());
    cmd_j(&mut ed);
    command(&mut ed, "echo $X-1");
    until_row(&mut ed, "kept-1");
}

#[test]
fn a_binding_opens_a_program_in_the_terminal() {
    let mut ed = editor();
    let table = toml::from_str("[normal]\nQ = \":terminal cat\"\nR = { do = \":terminal cat -u\" }\n");
    ed.keymap = mmte::keymap::Keymap::parse(&table.unwrap(), &mut Vec::new());
    ed.type_keys("Q");
    screen(&mut ed);
    assert_eq!(ed.active_pane(), Some(Pane::Terminal));
    line(&mut ed, "hi");
    until_row(&mut ed, "hi");
    // From the code the same key goes back to it, and another has to wait.
    press(&mut ed, KeyCode::Up, Mods::SUPER);
    ed.type_keys("Q");
    assert_eq!(ed.active_pane(), Some(Pane::Terminal));
    until_row(&mut ed, "hi");
    press(&mut ed, KeyCode::Up, Mods::SUPER);
    ed.type_keys("R");
    assert_eq!(ed.focus, Focus::Editor);
    assert!(ed.message.as_ref().unwrap().text.contains("cat is still running"));
    // Quitting would end it.
    ed.run_ex("q");
    assert!(!ed.quit);
}

#[test]
fn the_panes_keys_can_be_changed() {
    let keys = |ed: &mut Editor, toml: &str| {
        let mut errors = Vec::new();
        ed.keymap = mmte::keymap::Keymap::parse(&toml::from_str(toml).unwrap(), &mut errors);
        errors
    };
    let mut ed = agent("cat");
    let errors = keys(
        &mut ed,
        "[normal]\n\"<C-h>\" = \"window.left\"\n\"<C-k>\" = \"window.up\"\n\
         [global]\n\"<C-t>\" = \"terminal.toggle\"\n\"<M-Up>\" = \"pane.bigger\"\n\"<Cmd-M-b>\" = \"none\"\n\"<F5>\" = \":agent\"\n\
         [panes]\n\"<C-k>\" = \"none\"\n\"<C-g>\" = \"pane.leave\"\n",
    );
    assert!(errors.is_empty(), "{errors:?}");
    // The new key opens it, from Insert mode too, and the old one doesn't.
    cmd_j(&mut ed);
    assert!(!ed.shell.shown);
    ed.type_keys("i");
    press(&mut ed, KeyCode::Char('t'), Mods::CONTROL);
    assert_eq!(ed.active_pane(), Some(Pane::Terminal));
    let title = |ed: &mut Editor| screen(ed).iter().position(|r| r.starts_with(" Terminal")).unwrap();
    let before = title(&mut ed);
    press(&mut ed, KeyCode::Up, Mods::ALT);
    assert_eq!(title(&mut ed), before - 2);
    // One that wasn't changed is as it was.
    press(&mut ed, KeyCode::Char('j'), Mods::SUPER | Mods::SHIFT);
    assert_eq!(title(&mut ed), before);
    press(&mut ed, KeyCode::Char('g'), Mods::CONTROL);
    assert_eq!(ed.focus, Focus::Editor);
    press(&mut ed, KeyCode::Char('t'), Mods::CONTROL);
    press(&mut ed, KeyCode::Char('t'), Mods::CONTROL);
    assert!(!ed.shell.shown);

    // Turned off, a key does nothing in the code and is the program's in a pane.
    cmd_option_b(&mut ed);
    assert!(!ed.agent.shown);
    press(&mut ed, KeyCode::F(5), Mods::NONE);
    assert_eq!(ed.active_pane(), Some(Pane::Agent));
    screen(&mut ed);
    press(&mut ed, KeyCode::Char('k'), Mods::CONTROL);
    until(&mut ed, "the key", |_, rows| rows[1].starts_with("^K"));

    // What can't work is reported.
    let errors = keys(
        &mut ed,
        "[normal]\n\"<Cmd-x>\" = \":w\"\n[global]\nj = \":w\"\n\"<C-a>\" = { keys = \"x\" }\n\"<C-b>\" = \"no.such\"\n",
    );
    assert_eq!(errors.len(), 4, "{errors:?}");
    assert!(
        errors.iter().any(|e| e.contains("keys with Cmd go in [keys.global]")),
        "{errors:?}"
    );
}

/// Runs a program in the terminal and says how that went.
struct Runs;

static RUNS: PluginSpec = PluginSpec {
    name: "runs",
    actions: &["runs.cat", "runs.missing"],
    new: |_| Ok(Box::new(Runs)),
    ..PluginSpec::NONE
};

impl Plugin for Runs {
    fn action(&mut self, name: &str, h: &mut dyn Host) {
        let script = "echo $ONE-${TERM_PROGRAM-none}-$PWD; exec cat";
        let program = match name {
            "runs.cat" => "/bin/sh",
            _ => "/no/such/program",
        };
        let result = h.terminal(Program {
            name: "my app".into(),
            args: [program, "-c", script].map(String::from).to_vec(),
            dir: "/".into(),
            env: vec![("ONE".into(), Some("a b".into())), ("TERM_PROGRAM".into(), None)],
        });
        match result {
            Ok(pid) => h.message(&format!("process {pid}")),
            Err(e) => h.error(&e),
        }
    }
}

#[test]
fn a_plugins_program_in_the_terminal() {
    let mut ed = editor();
    ed.plugins = mmte::plugins::Plugins::new(&[&RUNS]);
    let mut cfg = mmte::config::Config::load(std::path::Path::new("/nonexistent"));
    cfg.plugins = vec!["runs".into()];
    ed.plugins.configure(&cfg);
    let message = |ed: &Editor| ed.message.as_ref().map(|m| m.text.clone()).unwrap_or_default();
    ed.plugin_action("runs.missing");
    assert!(message(&ed).starts_with("can't start /no/such/program"));
    assert!(!ed.shell.shown);

    // Shown, but the keys stay with the code. A shell that was there comes back.
    cmd_j(&mut ed);
    command(&mut ed, "X=kept");
    cmd_j(&mut ed);
    ed.plugin_action("runs.cat");
    let pid: i32 = message(&ed).strip_prefix("process ").unwrap().parse().unwrap();
    assert_eq!((ed.shell.shown, ed.focus), (true, Focus::Editor));
    until_row(&mut ed, "a b-none-/");
    ed.plugin_action("runs.cat");
    assert_eq!(message(&ed), "my app is still running in the terminal");
    cmd_j(&mut ed);
    line(&mut ed, "typed");
    until(&mut ed, "the echo", |_, rows| {
        rows.iter().filter(|r| *r == "typed").count() == 2
    });
    assert!(ed.shell.busy());
    // Over, it can be run again at once, before the pane has noticed.
    // SAFETY: only sends a signal, to the program started above.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    let start = Instant::now();
    while ed.shell.busy() && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(5));
    }
    ed.plugin_action("runs.cat");
    assert!(message(&ed).starts_with("process "), "{}", message(&ed));
    until_row(&mut ed, "a b-none-/");
    cmd_j(&mut ed);
    press(&mut ed, KeyCode::Char('d'), Mods::CONTROL);
    until(&mut ed, "the end", |_, rows| {
        rows.iter().any(|r| r.contains("done, Enter closes"))
    });
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    cmd_j(&mut ed);
    command(&mut ed, "echo $X-1");
    until_row(&mut ed, "kept-1");
}

#[test]
fn places_in_the_output() {
    let dir = std::env::temp_dir().join(format!("mmte-shell-places-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    let mut ed = editor();
    ed.find_places(&dir);
    assert_eq!(ed.message.as_ref().unwrap().text, "no file:line in the terminal");
    cmd_j(&mut ed);
    until(&mut ed, "a prompt", |ed, _| at_prompt(ed));
    line(&mut ed, "echo a.txt:1 a.txt:3:2");
    until(&mut ed, "the output", |ed, _| {
        let screen = &ed.shell.emulator().unwrap().screen;
        (0..screen.size().0).any(|i| screen.row(i, 0).is_some_and(|r| r.text() == "a.txt:1 a.txt:3:2"))
    });
    ed.find_places(&dir);
    assert_eq!(ed.ide.menu.as_ref().unwrap().items[0].0, "a.txt:3");
    // Out of the terminal, into the file.
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert!(ed.active_pane().is_none());
    assert_eq!((ed.line(), ed.col()), (2, 1));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A panel with these tabs, opened on a screen wide enough for a split.
fn agents(commands: &[&str], width: usize) -> Editor {
    let mut ed = agent("");
    ed.opts.agents = commands.iter().map(|c| c.to_string()).collect();
    ed.opts.agentwidth = width;
    cmd_option_b(&mut ed);
    ed
}

fn cmd_option(ed: &mut Editor, c: char) {
    press(ed, KeyCode::Char(c), Mods::SUPER | Mods::ALT);
    screen(ed);
}

fn click(ed: &mut Editor, x: usize, y: u16) {
    mouse(ed, MouseEventKind::Down(MouseButton::Left), x as u16, y);
    mouse(ed, MouseEventKind::Up(MouseButton::Left), x as u16, y);
}

/// The column of `what` in the row of tabs.
fn tab_at(ed: &mut Editor, what: &str) -> usize {
    let row = &screen(ed)[0];
    let at = row.find(what).unwrap_or_else(|| panic!("no {what} in {row}"));
    row[..at].chars().count()
}

#[test]
fn h_l_and_digits_change_tabs_in_the_agent_pane_only() {
    let mut ed = agents(&["cat", "cat", "cat"], 40);
    for (c, tab) in [('l', 1), ('l', 2), ('l', 0), ('h', 2), ('h', 1)] {
        cmd_option(&mut ed, c);
        assert_eq!(ed.agent.active(), tab, "{c}");
    }
    // By place; one that isn't there changes nothing.
    for (c, tab) in [('3', 2), ('1', 0), ('4', 0), ('9', 0), ('2', 1)] {
        cmd_option(&mut ed, c);
        assert_eq!(ed.agent.active(), tab, "{c}");
    }
    // Not from the code or the terminal.
    press(&mut ed, KeyCode::Up, Mods::SUPER);
    assert_eq!(ed.focus, Focus::Editor);
    cmd_option(&mut ed, 'l');
    cmd_option(&mut ed, '3');
    assert_eq!(ed.agent.active(), 1);
    cmd_j(&mut ed);
    assert_eq!(ed.active_pane(), Some(Pane::Terminal));
    cmd_option(&mut ed, 'l');
    assert_eq!(ed.agent.active(), 1);

    // Another key in the config takes the place of the usual one.
    let config = "[agent]\n\"<M-l>\" = \"agent.next_tab\"\n";
    let mut errors = Vec::new();
    ed.keymap = mmte::keymap::Keymap::parse(&toml::from_str(config).unwrap(), &mut errors);
    assert!(errors.is_empty(), "{errors:?}");
    cmd_option_b(&mut ed);
    assert_eq!(ed.active_pane(), Some(Pane::Agent));
    cmd_option(&mut ed, 'l');
    assert_eq!(ed.agent.active(), 1);
    press(&mut ed, KeyCode::Char('l'), Mods::ALT);
    assert_eq!(ed.agent.active(), 2);
}

#[test]
fn a_tab_for_each_agent_in_order() {
    let mut ed = agents(&["echo first; cat", "cat"], 30);
    assert_eq!(ed.agent.names(), ["echo", "cat"]);
    assert_eq!(ed.agent.active(), 0);
    assert!(ed.agent.tabs().iter().all(|t| t.running()), "all start at once");
    until(&mut ed, "the first", |_, rows| rows[1].starts_with("first"));
    assert!(screen(&mut ed)[0].starts_with(" echo × │ cat × │ + "));

    // Each has its own keys and output, and goes on while hidden.
    cmd_option(&mut ed, '.');
    line(&mut ed, "second");
    until(&mut ed, "the second", |_, rows| rows[2].starts_with("second"));
    cmd_option(&mut ed, '.');
    assert!(
        ed.agent.active() == 0 && screen(&mut ed)[1].starts_with("first"),
        "round"
    );
    cmd_option(&mut ed, ',');
    assert!(ed.agent.active() == 1 && screen(&mut ed)[2].starts_with("second"));

    let at = tab_at(&mut ed, "echo");
    click(&mut ed, at, 0);
    assert_eq!((ed.agent.active(), ed.active_pane()), (0, Some(Pane::Agent)));
    // From the code, the keys stay there.
    press(&mut ed, KeyCode::Up, Mods::SUPER);
    cmd_option(&mut ed, '.');
    assert_eq!((ed.agent.active(), &ed.focus), (1, &Focus::Editor));
}

#[test]
fn adding_and_closing_agents() {
    let mut ed = agents(&["cat"], 30);
    let plus = tab_at(&mut ed, "+");
    click(&mut ed, plus, 0);
    assert_eq!((ed.agent.tabs().len(), ed.agent.active()), (2, 1));
    command(&mut ed, "echo shell-$((1+1))");
    until(&mut ed, "a shell", |_, rows| {
        rows.iter().any(|r| r.starts_with("shell-2"))
    });
    ed.run_ex("agent cat");
    screen(&mut ed);
    assert_eq!((&ed.agent.names()[2], ed.agent.active()), (&"cat 2".to_string(), 2));

    // One that runs is only closed after a question; Enter keeps it.
    ed.run_ex("agent close");
    assert!(screen(&mut ed).join("\n").contains("Still running: cat 2"));
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(ed.agent.tabs().len(), 3);
    ed.run_ex("agent close");
    press(&mut ed, KeyCode::Down, Mods::NONE);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(ed.agent.tabs().len(), 2);
    // A shell that waits is closed at once, by its mark.
    until(&mut ed, "the prompt", |ed, _| at_prompt(ed));
    let mark = screen(&mut ed)[0]
        .chars()
        .enumerate()
        .filter(|(_, c)| *c == '×')
        .nth(1)
        .unwrap()
        .0;
    let start = Instant::now();
    while ed.agent.tabs().len() > 1 {
        // It can be a moment before it is seen to wait.
        assert!(start.elapsed() < Duration::from_secs(5));
        press(&mut ed, KeyCode::Esc, Mods::NONE);
        click(&mut ed, mark, 0);
    }
    assert_eq!(ed.agent.names(), ["cat"]);

    // The last one ending closes the panel, which then opens as the config says.
    press(&mut ed, KeyCode::Char('d'), Mods::CONTROL);
    until(&mut ed, "end", |ed, _| !ed.agent.shown);
    assert_eq!(ed.focus, Focus::Editor);
    ed.opts.agents = vec!["cat".into(), "cat".into()];
    cmd_option_b(&mut ed);
    assert_eq!(ed.agent.names(), ["cat", "cat 2"]);
}

#[test]
fn an_agent_that_is_missing_leaves_the_others() {
    let mut ed = agents(&["no-such-agent", "cat"], 30);
    until(&mut ed, "end", |ed, _| ed.agent.tabs().len() == 1);
    assert!(
        ed.message
            .as_ref()
            .unwrap()
            .text
            .starts_with("can't find no-such-agent;")
    );
    assert!(ed.agent.shown && ed.agent.names() == ["cat"]);
    assert_eq!(ed.active_pane(), Some(Pane::Agent));
}

/// Draws a 120x24 screen.
fn wide(ed: &mut Editor) -> Vec<String> {
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(120, 24)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    let buf = term.backend().buffer();
    (0..24)
        .map(|y| (0..120).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

#[test]
fn two_agents_side_by_side() {
    let lines = |ed: &mut Editor| -> Vec<usize> {
        let row = &wide(ed)[5];
        row.chars()
            .enumerate()
            .filter(|(_, c)| *c == '│')
            .map(|(x, _)| x)
            .collect()
    };
    let key = |ed: &mut Editor, c, mods| {
        press(ed, KeyCode::Char(c), mods);
        wide(ed);
    };
    let mut ed = agents(&["echo one; cat", "echo two; cat", "echo three; cat"], 61);
    ed.keymap = window_keys();
    assert_eq!(lines(&mut ed), [60]);
    key(&mut ed, '\\', Mods::SUPER | Mods::ALT);
    assert_eq!(ed.agent.halves(), Some([0, 1]));
    assert_eq!(lines(&mut ed), [30, 60]);
    let start = Instant::now();
    loop {
        ed.terminal_tick();
        let row = wide(&mut ed)[1].clone();
        if row.starts_with("one") && row.contains("│two") {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "{row}");
        std::thread::sleep(Duration::from_millis(5));
    }

    // Ctrl-L goes to the other half, then to the code, and Ctrl-H back the same way.
    key(&mut ed, 'l', Mods::CONTROL);
    assert_eq!((ed.agent.active(), &ed.focus), (1, &Focus::Agent));
    key(&mut ed, 'l', Mods::CONTROL);
    assert_eq!(ed.focus, Focus::Editor);
    ed.run_action(mmte::keymap::Action::Named("window.left"));
    assert_eq!((ed.agent.active(), &ed.focus), (1, &Focus::Agent));
    key(&mut ed, 'h', Mods::CONTROL);
    assert_eq!(ed.agent.active(), 0);

    // A tab that isn't shown takes the place of the active one.
    key(&mut ed, ',', Mods::SUPER | Mods::ALT);
    assert_eq!((ed.agent.active(), ed.agent.halves()), (2, Some([2, 1])));

    let event = |ed: &mut Editor, kind, x| {
        ed.handle_mouse(MouseEvent {
            kind,
            column: x,
            row: 5,
            modifiers: Mods::NONE,
        });
        wide(ed);
    };
    let (down, up) = (
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    );
    // The line between them moves, but leaves both 20 columns.
    for (to, at) in [(35, 35), (3, 20), (58, 39)] {
        let from = lines(&mut ed)[0] as u16;
        event(&mut ed, down, from);
        event(&mut ed, MouseEventKind::Drag(MouseButton::Left), to);
        event(&mut ed, up, to);
        assert_eq!(lines(&mut ed), [at, 60]);
    }
    // The line beside the code still sets the width of both.
    event(&mut ed, down, 60);
    event(&mut ed, MouseEventKind::Drag(MouseButton::Left), 70);
    event(&mut ed, up, 70);
    assert_eq!(lines(&mut ed)[1], 70);
    // A click in the other half goes there.
    event(&mut ed, down, 60);
    event(&mut ed, up, 60);
    assert_eq!(ed.agent.active(), 1);

    // Too narrow for two, it shows the active one.
    ed.opts.agentwidth = 30;
    assert_eq!(lines(&mut ed), [29]);
    ed.opts.agentwidth = 61;
    assert_eq!(lines(&mut ed).len(), 2);
    // Closing a half leaves the other.
    press(&mut ed, KeyCode::Char('d'), Mods::CONTROL);
    let start = Instant::now();
    while ed.agent.tabs().len() == 3 && start.elapsed() < Duration::from_secs(10) {
        ed.terminal_tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        (ed.agent.tabs().len(), ed.agent.halves(), ed.agent.active()),
        (2, None, 1)
    );
    assert_eq!(lines(&mut ed), [60]);
    key(&mut ed, '\\', Mods::SUPER | Mods::ALT);
    key(&mut ed, '\\', Mods::SUPER | Mods::ALT);
    assert_eq!(ed.agent.halves(), None);
}

#[test]
fn the_wheel_goes_to_the_agent_under_the_pointer() {
    let program = r"stty -icanon -echo; printf '\033[?1049h\033[?1003h\033[?1006h'; cat -uv";
    let mut ed = agents(&["cat", program], 61);
    wide(&mut ed);
    press(&mut ed, KeyCode::Char('\\'), Mods::SUPER | Mods::ALT);
    let mut sent = false;
    let start = Instant::now();
    loop {
        ed.terminal_tick();
        let row = wide(&mut ed)[1].clone();
        let ready = ed.agent.tabs()[1].emulator().is_some_and(|e| e.screen.modes.sgr_mouse);
        if ready && !sent {
            // The second half starts after the line at column 30, below the tabs.
            ed.handle_mouse(MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: 33,
                row: 4,
                modifiers: Mods::NONE,
            });
            sent = true;
        }
        if row.contains("│^[[<64;3;4M") {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "{row}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn more_agents_than_fit() {
    let mut ed = agents(&["cat"; 6], 30);
    let row = screen(&mut ed)[0].clone();
    assert!(row.starts_with(" cat × │ cat 2 × │> + "), "{row}");
    cmd_option(&mut ed, ',');
    let row = screen(&mut ed)[0].clone();
    assert!(row.starts_with('<') && row.contains(" cat 6 × │ + "), "{row}");
    let at = tab_at(&mut ed, "cat 5");
    click(&mut ed, at, 0);
    assert_eq!(ed.agent.active(), 4);
}

#[test]
fn scrollback_changes_apply_to_running_and_inactive_tabs() {
    let log = "i=0; while [ $i -lt 60 ]; do i=$((i+1)); echo n$i; done; cat";
    let mut ed = agents(&[log, log], 30);
    let history = |ed: &Editor, i: usize| ed.agent.tabs()[i].emulator().unwrap().screen.history_len();
    until(&mut ed, "both logs", |ed, _| {
        ed.agent.tabs().iter().all(|tab| {
            let screen = &tab.emulator().unwrap().screen;
            screen.row(screen.size().0 - 2, 0).unwrap().text() == "n60"
        })
    });
    let top = |ed: &Editor| ed.agent.tabs()[0].emulator().unwrap().screen.top_line();
    let before = top(&ed);
    for _ in 0..4 {
        mouse(&mut ed, MouseEventKind::ScrollUp, 5, 5);
    }
    assert!(ed.agent.tabs()[0].back > 2);
    for limit in [2, 0] {
        ed.run_ex(&format!("set scrollback={limit}"));
        ed.terminal_tick();
        assert_eq!([history(&ed, 0), history(&ed, 1)], [limit; 2]);
        assert_eq!(ed.agent.tabs()[0].back, limit);
        assert_eq!(top(&ed), before);
    }
}
