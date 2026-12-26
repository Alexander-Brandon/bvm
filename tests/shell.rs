//! The terminal and agent panes: keys to and from the program, their place, and
//! ending it.
#![cfg(unix)]

use std::time::{Duration, Instant};

use bvm::bvm_api::{Host, Plugin, PluginSpec, Program};
use bvm::document::Document;
use bvm::editor::Editor;
use bvm::explorer::Focus;
use bvm::screen::{Emulator, Modes};
use bvm::shell::{Pane, encode};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers as Mods, MouseButton, MouseEvent, MouseEventKind};
use ropey::Rope;

/// It reads no config of the user's. `/bin/sh` is a different shell on each
/// system; BVM_TEST_SHELL tries another.
fn shell_program() -> String {
    std::env::var("BVM_TEST_SHELL").unwrap_or_else(|_| "/bin/sh".into())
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
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 24)).unwrap();
    term.draw(|f| bvm::ui::draw(f, ed)).unwrap();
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
    let pane = if ed.active_pane() == Some(Pane::Agent) {
        &ed.agent
    } else {
        &ed.shell
    };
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
    let dir = std::env::temp_dir().join(format!("bvm-shell-{}", std::process::id()));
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
    ed.run_action(bvm::keymap::Action::Named("terminal.shorter"));
    assert_eq!(title(&mut ed), 15);
    // As far as there is room, and back at once.
    for _ in 0..30 {
        shift_cmd(&mut ed, 'k');
    }
    assert_eq!(title(&mut ed), 4);
    shift_cmd(&mut ed, 'j');
    assert_eq!(title(&mut ed), 6);

    // The next bvm starts with that height.
    let mut next = editor();
    next.set_state_dir(Some(dir.clone()));
    next.apply_config(&bvm::config::Config::load(std::path::Path::new("/nonexistent")));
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
        rows[0].starts_with(" Agent") && rows[0].contains("the code"),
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
    ed.run_action(bvm::keymap::Action::Named("window.right"));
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
    assert_eq!(bvm::options::Options::default().agentcommand, "");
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
    drag(&mut ed, (5, 0), (25, 0));
    assert_eq!((rule(&mut ed), ed.opts.panelside.as_str()), (Some(23), "right"));
    drag(&mut ed, (5, 0), (55, 0));
    assert_eq!((rule(&mut ed), ed.opts.panelside.as_str()), (Some(36), "left"));
    assert_eq!(ed.active_pane(), Some(Pane::Agent));
    drag(&mut ed, (45, 0), (3, 0));
    assert_eq!((rule(&mut ed), ed.opts.panelside.as_str()), (Some(23), "right"));
}

#[test]
fn resizing_a_window_beside_the_agent() {
    let action = |ed: &mut Editor, name| ed.run_action(bvm::keymap::Action::Named(name));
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
fn window_keys() -> bvm::keymap::Keymap {
    let table = toml::from_str(
        "[normal]\n\"<C-h>\" = \"window.left\"\n\"<C-j>\" = \"window.down\"\n\"<C-k>\" = \"window.up\"\n\"<C-l>\" = \"window.right\"\n",
    );
    let mut errors = Vec::new();
    let keys = bvm::keymap::Keymap::parse(&table.unwrap(), &mut errors);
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
    ed.run_action(bvm::keymap::Action::Named("plugins.toggle"));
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
    ed.keymap = bvm::keymap::Keymap::parse(&table.unwrap(), &mut Vec::new());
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
        ed.keymap = bvm::keymap::Keymap::parse(&toml::from_str(toml).unwrap(), &mut errors);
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
    ed.plugins = bvm::plugins::Plugins::new(&[&RUNS]);
    let mut cfg = bvm::config::Config::load(std::path::Path::new("/nonexistent"));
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
