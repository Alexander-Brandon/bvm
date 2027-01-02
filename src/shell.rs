//! The panes that run a program: the terminal, a shell below the code, and the
//! agents, shells for AI agents beside it, across from the control panel, with a tab
//! each (see [`crate::agents`]).
//! Cmd-Option-B is the agent's Cmd-J, and `[keys.agent]` has keys for its tabs; otherwise what follows is true of both.
//!
//! While it has the keys, the shell gets all of them but those of `[keys.global]` and
//! `[keys.panes]`, which are, unless the config has others: Cmd-J, which hides it,
//! Cmd-Up, which goes back to the code, Shift-Cmd with H, J, K and L, which resize
//! the panes, and Ctrl keys bound to `window.left` and the like, when there is
//! something that way. On a screen too small to show it, it takes none until there is
//! room again or the code gets the keys. A program that asks for the mouse gets that too,
//! but with Shift, which selects text here. Hiding it leaves the shell running. [`crate::pty`] runs it, [`crate::screen`] keeps what it has drawn.

use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use crate::api::Program;
use ratatui_core::layout::{Position, Rect};
use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::chord::Chord;
use crate::editor::{Editor, Mode};
use crate::explorer::Focus;
use crate::ide::{Menu, MenuAction};
use crate::keymap::{Action, Lookup, MapMode};
use crate::mouse::{Unit, WHEEL_LINES};
use crate::pty::Pty;
use crate::registers::{RegKind, Register};
use crate::screen::{Cell, Emulator, Modes, MouseMode, Part, Screen};

/// Rows of the smallest pane, its title included, and the rows the code keeps.
const MIN_HEIGHT: u16 = 4;
const MIN_TEXT: u16 = 4;
/// The same for the agent's columns, its line included.
pub(crate) const MIN_WIDTH: u16 = 20;
pub(crate) const MIN_TEXT_WIDTH: u16 = 30;
/// How the message about a pane that has the keys but doesn't fit starts.
pub(crate) const NO_ROOM: &str = "Not enough room for the";
/// Output waiting to be shown; past this the program waits too.
const MAX_WAITING: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Terminal,
    Agent,
}

impl Pane {
    pub(crate) const ALL: [Pane; 2] = [Pane::Terminal, Pane::Agent];

    pub(crate) fn focus(self) -> Focus {
        match self {
            Pane::Terminal => Focus::Terminal,
            Pane::Agent => Focus::Agent,
        }
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            Pane::Terminal => "Terminal",
            Pane::Agent => "Agent",
        }
    }

    /// The option with its height or width.
    pub(crate) fn size_option(self) -> &'static str {
        match self {
            Pane::Terminal => "terminalheight",
            Pane::Agent => "agentwidth",
        }
    }

    /// Rows or columns a key changes that by.
    fn step(self) -> u16 {
        match self {
            Pane::Terminal => 2,
            Pane::Agent => 4,
        }
    }

    fn min_size(self) -> u16 {
        match self {
            Pane::Terminal => MIN_HEIGHT,
            Pane::Agent => MIN_WIDTH,
        }
    }

    /// The size nearest to `size` that leaves room for the pane and the text, when
    /// there is room for `most`.
    pub(crate) fn fitting(self, size: u16, most: u16) -> u16 {
        size.clamp(self.min_size(), most.max(self.min_size()))
    }
}

/// Output on its way from the thread that reads it.
#[derive(Default)]
struct Inbox {
    state: Mutex<Waiting>,
    room: Condvar,
}

#[derive(Default)]
struct Waiting {
    bytes: Vec<u8>,
    /// There won't be any more.
    ended: bool,
    /// Nobody wants any more: it is thrown away.
    closed: bool,
}

impl Inbox {
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A cell in the shell's output: its row's number (see [`Screen::top_line`]) and
/// its column.
pub type Place = (usize, usize);
/// The first and the last cell of something.
pub type Span = (Place, Place);

/// Ends a word for a double click: paths and addresses are taken whole.
fn ends_word(c: &Cell) -> bool {
    c.part != Part::Tail && (c.c.is_whitespace() || "\"'`()[]{}<>|,;".contains(c.c))
}

/// The char, word or line that is at `at`.
fn around(screen: &Screen, unit: Unit, at: Place) -> Span {
    let (mut first, mut last) = (at, at);
    let row = |n: usize| screen.line(n);
    match unit {
        Unit::Char => {
            let part = |col: usize| row(at.0).and_then(|r| r.cells.get(col)).map(|c| c.part);
            match part(at.1) {
                Some(Part::Tail) => first.1 = at.1.saturating_sub(1),
                Some(Part::Wide) => last.1 += 1,
                _ => {}
            }
        }
        Unit::Word => {
            let cells = row(at.0).map_or(&[][..], |r| &r.cells);
            if cells.get(at.1).is_some_and(|c| !ends_word(c)) {
                let before = cells[..at.1].iter().rev().take_while(|c| !ends_word(c)).count();
                let after = cells[at.1 + 1..].iter().take_while(|c| !ends_word(c)).count();
                (first.1, last.1) = (at.1 - before, at.1 + after);
            }
        }
        Unit::Line => {
            // All the rows a long line takes.
            while first.0 > 0 && row(first.0 - 1).is_some_and(|r| r.wrapped) {
                first.0 -= 1;
            }
            while row(last.0).is_some_and(|r| r.wrapped) {
                last.0 += 1;
            }
            (first.1, last.1) = (0, screen.size().1 - 1);
        }
    }
    (first, last)
}

/// The text of `span`; a line that takes several rows is one line.
fn text_of(screen: &Screen, (first, last): Span) -> String {
    let mut out = String::new();
    for n in first.0..=last.0 {
        let Some(row) = screen.line(n) else { continue };
        let from = if n == first.0 { first.1 } else { 0 };
        let to = if n == last.0 { last.1 + 1 } else { row.cells.len() };
        let line = out.len();
        for c in row.cells.iter().take(to).skip(from) {
            if !matches!(c.part, Part::Tail | Part::Filler) {
                out.push(c.c);
                out.extend(c.marks.as_deref());
            }
        }
        let ends = to >= row.cells.len();
        if ends && !row.wrapped {
            out.truncate(line + out[line..].trim_end().len());
        }
        if n < last.0 && !row.wrapped {
            out.push('\n');
        }
    }
    out
}

pub(crate) type Notify = Arc<dyn Fn() + Send + Sync>;

/// Reads until the program is gone, calling `notify` when there is something
/// and there was nothing before.
fn read_output(mut from: impl Read, inbox: &Inbox, notify: Option<Notify>) {
    let wake = || {
        if let Some(n) = &notify {
            n();
        }
    };
    let mut buf = vec![0; 64 * 1024];
    loop {
        let n = match from.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            // How some systems say that the other end is closed.
            Err(_) => 0,
        };
        let mut w = inbox.lock();
        while w.bytes.len() > MAX_WAITING && !w.closed {
            w = inbox.room.wait(w).unwrap_or_else(|e| e.into_inner());
        }
        if w.closed {
            // Read on all the same: macOS keeps a program from ending until
            // what it printed last has been read.
            if n == 0 {
                return;
            }
            continue;
        }
        let first = w.bytes.is_empty();
        w.bytes.extend_from_slice(&buf[..n]);
        w.ended = n == 0;
        drop(w);
        if first || n == 0 {
            wake();
        }
        if n == 0 {
            return;
        }
    }
}

struct Running {
    pty: Pty,
    emulator: Emulator,
    inbox: Arc<Inbox>,
    /// To the thread that writes, as a program that doesn't read would block it.
    input: Sender<Vec<u8>>,
    since: Instant,
}

impl Running {
    fn start(
        mut cmd: Command,
        env: &[(String, Option<String>)],
        rows: usize,
        cols: usize,
        notify: Option<Notify>,
    ) -> std::io::Result<Running> {
        cmd.env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .env("TERM_PROGRAM", "mmte");
        // True of the terminal mmte is in, not of this one.
        for name in [
            "TERM_PROGRAM_VERSION",
            "TMUX",
            "TMUX_PANE",
            "WEZTERM_PANE",
            "KITTY_WINDOW_ID",
            "LINES",
            "COLUMNS",
        ] {
            cmd.env_remove(name);
        }
        for (name, value) in env {
            match value {
                Some(v) => cmd.env(name, v),
                None => cmd.env_remove(name),
            };
        }
        let mut pty = Pty::spawn(cmd, rows, cols)?;
        let files = pty.file.try_clone().and_then(|r| Ok((r, pty.file.try_clone()?)));
        let (reader, mut writer) = files.inspect_err(|_| pty.hang_up())?;
        let inbox = Arc::new(Inbox::default());
        let to = inbox.clone();
        thread::spawn(move || read_output(reader, &to, notify));
        let (input, typed) = mpsc::channel::<Vec<u8>>();
        thread::spawn(move || {
            for bytes in typed {
                if writer.write_all(&bytes).is_err() {
                    return;
                }
            }
        });
        Ok(Running {
            pty,
            emulator: Emulator::new(rows, cols),
            inbox,
            input,
            since: Instant::now(),
        })
    }

    fn send(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            let _ = self.input.send(bytes);
        }
    }
}

#[derive(Default)]
pub struct Shell {
    /// Which agent tab it is.
    pub(crate) id: u64,
    pub shown: bool,
    /// Present in the last frame, including either half of a split.
    pub(crate) visible: bool,
    /// Rows the terminal was last drawn with, and the most there was room for.
    pub(crate) drawn: (u16, u16),
    /// What to run instead of `$SHELL`.
    pub program: Option<String>,
    /// A command for the shell to run, instead of taking them from the keys.
    pub(crate) command: Option<String>,
    /// It is instead the name of a program run without a shell, once.
    direct: bool,
    /// Plugin that started a direct program, if any.
    owner: Option<usize>,
    /// Rows scrolled back from the newest.
    pub back: usize,
    /// Selected with the mouse, until something is typed.
    selected: Option<Span>,
    running: Option<Running>,
    /// Typed before the pane was first drawn, which is when the shell starts.
    early: Vec<u8>,
    notify: Option<Notify>,
    /// The command has ended with this status. What it printed stays until Enter.
    ended: Option<i32>,
    /// The shell whose pane this command has taken for as long as it runs.
    under: Option<Box<Shell>>,
}

impl Shell {
    /// An agent's tab, with a command to run or an empty one for a plain shell.
    pub(crate) fn for_agent(id: u64, command: &str, program: Option<String>, notify: Option<Notify>) -> Shell {
        let mut new = Shell::default();
        new.id = id;
        new.command = Some(command.trim().to_string()).filter(|c| !c.is_empty());
        new.program = program;
        new.notify = notify;
        new
    }

    pub(crate) fn set_notify(&mut self, notify: Notify) {
        self.notify = Some(notify);
    }

    pub fn emulator(&self) -> Option<&Emulator> {
        self.running.as_ref().map(|r| &r.emulator)
    }

    pub fn running(&self) -> bool {
        self.running.is_some()
    }

    /// Something runs in it that quitting would end: a command, not a shell that
    /// waits for one.
    pub fn busy(&mut self) -> bool {
        if self.under.as_mut().is_some_and(|u| u.busy()) {
            return true;
        }
        let command = self.command.is_some();
        let Some(r) = &mut self.running else { return false };
        r.pty.ended().is_none() && (command || r.pty.busy())
    }

    /// What the title row says once a command has ended.
    pub(crate) fn result(&self) -> Option<String> {
        Some(match self.ended? {
            0 => "done, Enter closes".into(),
            code => format!("ended with status {code}, Enter closes"),
        })
    }

    /// Nothing has been printed, or a full-screen program has cleaned up.
    fn blank(&self) -> bool {
        self.emulator().is_none_or(|e| {
            let row = |y| {
                e.screen
                    .row(y, 0)
                    .is_none_or(|r| r.cells.iter().all(|c| c.c.is_whitespace()))
            };
            e.screen.history_len() == 0 && (0..e.screen.size().0).all(row)
        })
    }

    fn program(&self) -> String {
        let set = self.program.clone().or_else(|| std::env::var("SHELL").ok());
        set.filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into())
    }

    /// What runs in it, for messages.
    pub(crate) fn name(&self) -> String {
        let program = self.program();
        let command = self.command.as_deref();
        let command = command.and_then(|c| {
            if self.direct {
                Some(c)
            } else {
                c.split_whitespace().next()
            }
        });
        let path = Path::new(command.unwrap_or(&program));
        path.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    /// Gives the shell this much room, starting it if it isn't running.
    pub(crate) fn fit(&mut self, rows: usize, cols: usize) -> Result<(), String> {
        if let Some(r) = &mut self.running {
            if r.emulator.screen.size() != (rows.max(1), cols.max(2)) {
                r.emulator.resize(rows, cols);
                let (rows, cols) = r.emulator.screen.size();
                r.pty.resize(rows, cols);
                self.back = self.back.min(r.emulator.screen.history_len());
                // The text may be on other rows now.
                self.selected = None;
            }
            return Ok(());
        }
        if self.direct {
            return Ok(());
        }
        let program = self.program();
        let mut cmd = Command::new(&program);
        if let Some(c) = &self.command {
            cmd.args(["-c", c]);
        }
        self.back = 0;
        self.selected = None;
        let started = Running::start(cmd, &[], rows.max(1), cols.max(2), self.notify.clone());
        let early = std::mem::take(&mut self.early);
        let started = started.map_err(|e| format!("can't start {program}: {e}"))?;
        started.send(early);
        self.running = Some(started);
        Ok(())
    }

    /// What the program asked for; the defaults before it starts.
    fn modes(&self) -> Modes {
        self.emulator().map(|e| e.screen.modes.clone()).unwrap_or_default()
    }

    /// Sends something typed, and goes back to the newest output.
    fn send(&mut self, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        self.back = 0;
        self.selected = None;
        match &self.running {
            Some(r) => r.send(bytes),
            None => self.early.extend(bytes),
        }
    }

    /// The pane's own colours, for programs that ask.
    pub(crate) fn set_colors(&mut self, fg: Option<(u8, u8, u8)>, bg: Option<(u8, u8, u8)>) {
        if let Some(r) = &mut self.running {
            r.emulator.screen.foreground = fg;
            r.emulator.screen.background = bg;
        }
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.running.as_ref()?.emulator.deadline()
    }

    /// Drain even hidden panes so their programs can continue to write.
    fn read(&mut self, scrollback: usize) -> bool {
        let Some(r) = &mut self.running else { return false };
        let screen = &mut r.emulator.screen;
        let trimmed = screen.history_len() > scrollback;
        screen.set_history_limit(scrollback);
        if trimmed {
            self.back = self.back.min(scrollback);
            if self.selected.is_some_and(|(first, _)| screen.line(first.0).is_none()) {
                self.selected = None;
            }
        }
        let bytes = std::mem::take(&mut r.inbox.lock().bytes);
        if !bytes.is_empty() {
            r.inbox.room.notify_all();
        } else if r.emulator.deadline().is_none_or(|d| d > Instant::now()) {
            return trimmed;
        }
        let (before, alternate) = (r.emulator.screen.top_line(), r.emulator.screen.alternate());
        r.emulator.feed(&bytes);
        if r.emulator.deadline().is_some_and(|d| d <= Instant::now()) {
            r.emulator.finish_update();
        }
        if r.emulator.screen.alternate() != alternate {
            self.selected = None;
        }
        let new = r.emulator.screen.top_line().saturating_sub(before);
        let kept = r.emulator.screen.history_len();
        if self.back > 0 {
            // What is being looked at stays where it is.
            self.back = (self.back + new).min(kept);
        }
        let replies = r.emulator.take_replies();
        r.send(replies);
        true
    }

    /// Ends the shell and what runs in it.
    pub fn stop(&mut self) {
        if let Some(mut r) = self.running.take() {
            r.inbox.lock().closed = true;
            r.inbox.room.notify_all();
            r.pty.hang_up();
        }
        if let Some(under) = &mut self.under {
            under.stop();
        }
    }

    /// Takes the pane's rows off the bottom of `area`, when that leaves room for
    /// text. A `height` of 0 is a third.
    pub(crate) fn split(&mut self, height: usize, area: &mut Rect) -> Option<Rect> {
        if area.height < MIN_HEIGHT + MIN_TEXT {
            return None;
        }
        let height = match height {
            0 => area.height / 3,
            n => n.min(u16::MAX as usize) as u16,
        };
        self.drawn.1 = area.height - MIN_TEXT;
        self.drawn.0 = Pane::Terminal.fitting(height, self.drawn.1);
        area.height -= self.drawn.0;
        Some(Rect {
            y: area.bottom(),
            height: self.drawn.0,
            ..*area
        })
    }

    /// The cell at `at`, or the nearest one to it in the pane's text, `area`.
    fn cell_at(&self, area: Rect, at: Position) -> Option<Place> {
        let screen = &self.emulator()?.screen;
        let (rows, cols) = screen.size();
        let row = (at.y.saturating_sub(area.y) as usize).min(rows - 1);
        let col = (at.x.saturating_sub(area.x) as usize).min(cols - 1);
        Some(((screen.top_line() + row).checked_sub(self.back)?, col))
    }

    /// A press in the text: selects the word or line there, or nothing yet.
    /// Returns what a drag starts from.
    pub(crate) fn press(&mut self, unit: Unit, area: Rect, at: Position) -> Option<Span> {
        self.selected = None;
        let place = self.cell_at(area, at)?;
        let span = around(&self.emulator()?.screen, unit, place);
        self.selected = (unit != Unit::Char).then_some(span);
        Some(span)
    }

    /// Selects from what was pressed to `at`. Past the pane's top or bottom, it
    /// scrolls.
    pub(crate) fn drag(&mut self, unit: Unit, from: Span, area: Rect, at: Position) {
        if at.y < area.y {
            self.scroll(true, 1);
        } else if at.y >= area.bottom() {
            self.scroll(false, 1);
        }
        let Some(place) = self.cell_at(area, at) else { return };
        let Some(e) = self.emulator() else { return };
        let to = around(&e.screen, unit, place);
        // Still on the char that was pressed.
        if self.selected.is_some() || to != from {
            self.selected = Some((from.0.min(to.0), from.1.max(to.1)));
        }
    }

    /// Whether the cell in row `row` of the pane is selected.
    pub(crate) fn is_selected(&self, row: usize, col: usize) -> bool {
        let (Some((first, last)), Some(e)) = (self.selected, self.emulator()) else {
            return false;
        };
        let place = (e.screen.top_line() + row).checked_sub(self.back);
        place.is_some_and(|n| (first..=last).contains(&(n, col)))
    }

    pub fn selected_text(&self) -> Option<String> {
        Some(text_of(&self.emulator()?.screen, self.selected?))
    }

    /// All of the output that is kept.
    pub(crate) fn text(&self) -> String {
        let Some(screen) = self.emulator().map(|e| &e.screen) else {
            return String::new();
        };
        let (rows, cols) = screen.size();
        let top = screen.top_line();
        text_of(screen, ((top - screen.history_len(), 0), (top + rows, cols)))
    }

    /// The program asked for the mouse, and what it shows now is in view.
    pub(crate) fn wants_mouse(&self) -> bool {
        self.back == 0 && self.ended.is_none() && self.modes().mouse != MouseMode::Off
    }

    /// It asked for movement with no button held too.
    pub(crate) fn wants_motion(&self) -> bool {
        self.wants_mouse() && self.modes().mouse == MouseMode::Motion
    }

    /// Sends a button or a movement in the pane's text, `area`, to the program, as far
    /// as it asked for that.
    pub(crate) fn pass_mouse(&mut self, ev: MouseEvent, area: Rect) {
        let Some(r) = &self.running else { return };
        let (modes, (rows, cols)) = (&r.emulator.screen.modes, r.emulator.screen.size());
        let wanted = match ev.kind {
            MouseEventKind::Down(_) | MouseEventKind::Up(_) => MouseMode::Clicks,
            MouseEventKind::Drag(_) => MouseMode::Drags,
            _ => MouseMode::Motion,
        };
        if modes.mouse < wanted {
            return;
        }
        self.selected = None;
        let row = (ev.row.saturating_sub(area.y) as usize).min(rows - 1);
        let col = (ev.column.saturating_sub(area.x) as usize).min(cols - 1);
        r.send(encode_mouse(ev, row, col, modes));
    }

    /// The wheel turned at `at`, in the pane's text, `area`.
    pub(crate) fn wheel(&mut self, down: bool, area: Rect, at: Position) {
        let Some(r) = &self.running else { return };
        let screen = &r.emulator.screen;
        if !screen.alternate() {
            return self.scroll(!down, WHEEL_LINES);
        }
        // A full-screen program scrolls itself.
        if screen.modes.mouse != MouseMode::Off {
            let (rows, cols) = screen.size();
            let row = (at.y.saturating_sub(area.y) as usize).min(rows - 1);
            let col = (at.x.saturating_sub(area.x) as usize).min(cols - 1);
            let kind = if down {
                MouseEventKind::ScrollDown
            } else {
                MouseEventKind::ScrollUp
            };
            let turned = MouseEvent {
                kind,
                column: at.x,
                row: at.y,
                modifiers: KeyModifiers::NONE,
            };
            return r.send(encode_mouse(turned, row, col, &screen.modes));
        }
        if screen.modes.alt_scroll {
            let code = if down { KeyCode::Down } else { KeyCode::Up };
            r.send(encode(KeyEvent::new(code, KeyModifiers::NONE), &screen.modes).repeat(WHEEL_LINES));
        }
    }

    fn scroll(&mut self, up: bool, by: usize) {
        let Some(e) = self.emulator() else { return };
        self.back = if up {
            (self.back + by).min(e.screen.history_len())
        } else {
            self.back.saturating_sub(by)
        };
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The bytes for what the mouse did over a cell, counted from 0, for a program that
/// asked for that. Without its newer format, a cell too far away has none.
fn encode_mouse(ev: MouseEvent, row: usize, col: usize, modes: &Modes) -> Vec<u8> {
    let number = |b| match b {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    };
    let up = matches!(ev.kind, MouseEventKind::Up(_));
    let button = match ev.kind {
        // The older format doesn't say which one was let go.
        MouseEventKind::Up(_) if !modes.sgr_mouse => 3,
        MouseEventKind::Down(b) | MouseEventKind::Up(b) => number(b),
        MouseEventKind::Drag(b) => 32 + number(b),
        MouseEventKind::Moved => 32 + 3,
        MouseEventKind::ScrollUp => 64,
        MouseEventKind::ScrollDown => 65,
        MouseEventKind::ScrollLeft => 66,
        MouseEventKind::ScrollRight => 67,
    };
    let held = |m, n| if ev.modifiers.contains(m) { n } else { 0 };
    let button = button + held(KeyModifiers::SHIFT, 4) + held(KeyModifiers::ALT, 8) + held(KeyModifiers::CONTROL, 16);
    if modes.sgr_mouse {
        let end = if up { 'm' } else { 'M' };
        return format!("\x1b[<{button};{};{}{end}", col + 1, row + 1).into_bytes();
    }
    match (u8::try_from(col + 33), u8::try_from(row + 33)) {
        (Ok(x), Ok(y)) => vec![0x1b, b'[', b'M', button + 32, x, y],
        _ => Vec::new(),
    }
}

/// The bytes a terminal sends for a key.
pub fn encode(key: KeyEvent, modes: &Modes) -> Vec<u8> {
    let held = |m| key.modifiers.contains(m);
    let (shift, alt, ctrl) = (
        held(KeyModifiers::SHIFT),
        held(KeyModifiers::ALT),
        held(KeyModifiers::CONTROL),
    );
    let mods = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    // Arrows and the like: `ESC [ A`, or `ESC O A` when a program asked for that.
    let letter = |c: char, short: bool| match mods {
        1 if short => format!("\x1bO{c}"),
        1 => format!("\x1b[{c}"),
        _ => format!("\x1b[1;{mods}{c}"),
    };
    let number = |n: u8| match mods {
        1 => format!("\x1b[{n}~"),
        _ => format!("\x1b[{n};{mods}~"),
    };
    let app = modes.app_cursor;
    let plain = match key.code {
        KeyCode::Up => return letter('A', app).into(),
        KeyCode::Down => return letter('B', app).into(),
        KeyCode::Right => return letter('C', app).into(),
        KeyCode::Left => return letter('D', app).into(),
        KeyCode::Home => return letter('H', app).into(),
        KeyCode::End => return letter('F', app).into(),
        KeyCode::Insert => return number(2).into(),
        KeyCode::Delete => return number(3).into(),
        KeyCode::PageUp => return number(5).into(),
        KeyCode::PageDown => return number(6).into(),
        KeyCode::F(n @ 1..=4) => return letter((b'P' + n - 1) as char, true).into(),
        KeyCode::F(n @ 5..=12) => {
            return number([15, 17, 18, 19, 20, 21, 23, 24][n as usize - 5]).into();
        }
        KeyCode::BackTab => return b"\x1b[Z".to_vec(),
        KeyCode::Tab if shift => return b"\x1b[Z".to_vec(),
        KeyCode::Enter => "\r".into(),
        KeyCode::Tab => "\t".into(),
        KeyCode::Esc => "\x1b".into(),
        KeyCode::Backspace if ctrl => "\x08".into(),
        KeyCode::Backspace => "\x7f".into(),
        KeyCode::Char(c) if ctrl => match c.to_ascii_lowercase() {
            c @ ('a'..='z' | '[' | ']' | '\\' | '^' | '_') => ((c as u8 & 0x1f) as char).to_string(),
            ' ' | '@' | '2' => "\0".into(),
            // How Ctrl with these arrives without the kitty protocol.
            c @ '3'..='7' => ((c as u8 - b'3' + 0x1b) as char).to_string(),
            '/' => "\x1f".into(),
            '?' | '8' => "\x7f".into(),
            c => c.to_string(),
        },
        KeyCode::Char(c) if shift => c.to_uppercase().collect(),
        KeyCode::Char(c) => c.to_string(),
        _ => return Vec::new(),
    };
    if alt { format!("\x1b{plain}") } else { plain }.into()
}

impl Editor {
    pub fn pane(&self, pane: Pane) -> &Shell {
        match pane {
            Pane::Terminal => &self.shell,
            Pane::Agent => self.agent.tab(),
        }
    }

    pub(crate) fn pane_mut(&mut self, pane: Pane) -> &mut Shell {
        match pane {
            Pane::Terminal => &mut self.shell,
            Pane::Agent => self.agent.tab_mut(),
        }
    }

    pub(crate) fn pane_shown(&self, pane: Pane) -> bool {
        match pane {
            Pane::Terminal => self.shell.shown,
            Pane::Agent => self.agent.shown,
        }
    }

    fn show_pane(&mut self, pane: Pane, shown: bool) {
        match pane {
            Pane::Terminal => self.shell.shown = shown,
            Pane::Agent => self.agent.shown = shown,
        }
    }

    /// The pane that gets the keys now, if one does.
    pub fn active_pane(&self) -> Option<Pane> {
        let pane = self.focused_pane()?;
        (self.pane_shown(pane) && !self.asking()).then_some(pane)
    }

    /// The pane that has focus, though something over it may take the keys.
    pub(crate) fn focused_pane(&self) -> Option<Pane> {
        Pane::ALL.into_iter().find(|p| p.focus() == self.focus)
    }

    /// Something that takes keys before anything else is up.
    fn asking(&self) -> bool {
        self.ide.menu.is_some() || self.confirm.is_some() || matches!(self.mode, Mode::CmdLine { .. })
    }

    /// The agent is on the left: always across from the control panel.
    pub(crate) fn agent_on_left(&self) -> bool {
        self.opts.panelside != "left"
    }

    /// Quits, or asks first when that would end something running in a pane. Agents
    /// are no reason to ask before a restart.
    pub(crate) fn quit_or_ask(&mut self, restart: bool) {
        let panes = [
            (self.shell.busy(), "the terminal"),
            (!restart && self.agent.busy(), "the agent pane"),
        ];
        let mut places: Vec<String> = panes.iter().filter(|p| p.0).map(|p| p.1.to_string()).collect();
        places.extend(self.plugins.busy());
        if places.is_empty() {
            return self.quit_editor(restart);
        }
        let place = places.join(" and ");
        let what = if restart { "Restart" } else { "Quit" };
        // First what loses nothing, as Enter takes it.
        let items = ["Keep mmte open".to_string(), format!("{what} and end it")];
        let items = items.map(|i| (i, String::new())).to_vec();
        let title = format!("Still running in {place}");
        self.open_menu(Menu::new(title, items, MenuAction::Running { restart }));
    }

    /// Moves into a pane, showing it first if it is hidden.
    pub(crate) fn focus_pane(&mut self, pane: Pane) {
        self.cancel_keys();
        self.leave_mode();
        self.mouse.close_pointer();
        self.ide.popup = None;
        self.ide.completion = None;
        self.explore = None;
        self.resizing = false;
        if pane == Pane::Agent {
            self.agent.open(&self.opts.agent_commands());
        }
        self.show_pane(pane, true);
        self.focus = pane.focus();
    }

    pub(crate) fn hide_pane(&mut self, pane: Pane) {
        self.show_pane(pane, false);
        if self.focus == pane.focus() {
            self.focus = Focus::Editor;
        }
    }

    /// `:terminal make`: runs a command in the terminal pane, in
    /// mmte's folder. A shell there goes on underneath, and is back afterwards.
    pub(crate) fn run_in_terminal(&mut self, command: &str) {
        if self.shell.under.is_some() {
            if self.shell.ended.is_some() {
                self.end_command();
            } else if self.shell.command.as_deref() == Some(command) {
                return self.focus_pane(Pane::Terminal);
            } else {
                let name = self.shell.name();
                return self.error(format!("{name} is still running in the terminal"));
            }
        }
        self.cover_shell(command);
        self.focus_pane(Pane::Terminal);
    }

    /// Puts a command over the shell in the terminal pane.
    fn cover_shell(&mut self, command: &str) {
        let mut new = Shell::default();
        new.command = Some(command.into());
        new.program = self.shell.program.clone();
        new.notify = self.shell.notify.clone();
        let under = std::mem::replace(&mut self.shell, new);
        self.shell.under = Some(Box::new(under));
    }

    /// Runs a program in the terminal pane for a plugin, shown but without the keys.
    /// Returns its process.
    pub(crate) fn run_program(&mut self, p: &Program, owner: usize) -> Result<u32, String> {
        let (program, args) = p.args.split_first().ok_or("no program was named")?;
        if self.shell.under.is_some() {
            // It may be over without the pane knowing yet.
            let running = self.shell.running.as_mut();
            if self.shell.ended.is_none() && running.is_some_and(|r| r.pty.ended().is_none()) {
                return Err(format!("{} is still running in the terminal", self.shell.name()));
            }
            self.end_command();
        }
        let mut cmd = Command::new(program);
        cmd.args(args).current_dir(&p.dir);
        // The first frame that shows it gives it the pane's size.
        let (rows, cols) = self.shell.emulator().map_or((24, 80), |e| e.screen.size());
        let running = Running::start(cmd, &p.env, rows, cols, self.shell.notify.clone())
            .map_err(|e| format!("can't start {program}: {e}"))?;
        let pid = running.pty.id();
        self.cover_shell(&p.name);
        self.shell.direct = true;
        self.shell.owner = Some(owner);
        self.shell.running = Some(running);
        self.shell.shown = true;
        Ok(pid)
    }

    /// Gives the terminal back to the shell a command took it from, and the keys
    /// to the code.
    fn end_command(&mut self) {
        let Some(under) = self.shell.under.take() else { return };
        // A new command may replace an ended program before terminal_tick sees it.
        if self.shell.ended.is_none() {
            if let (Some(owner), Some(r)) = (self.shell.owner, &mut self.shell.running) {
                if let Some(status) = r.pty.ended() {
                    self.finished_programs.push((owner, r.pty.id(), status));
                }
            }
        }
        let shown = self.shell.shown && under.shown;
        self.shell = *under;
        self.shell.shown = shown;
        if self.focus == Focus::Terminal {
            self.focus = Focus::Editor;
        }
    }

    /// Into a pane, or hides it from there. What runs in it goes on.
    fn toggle_pane(&mut self, pane: Pane) {
        if self.pane_shown(pane) && self.focus == pane.focus() {
            self.hide_pane(pane);
        } else {
            self.focus_pane(pane);
        }
    }

    /// `terminal.toggle`, `agent.wider` and the like.
    pub(crate) fn pane_action(&mut self, name: &str) {
        if self.agent_action(name) {
            return;
        }
        let pane = if name.starts_with("agent.") {
            Pane::Agent
        } else {
            Pane::Terminal
        };
        match name {
            "terminal.toggle" | "agent.toggle" => self.toggle_pane(pane),
            "pane.leave" => {
                if self.active_pane().is_some() {
                    self.focus = Focus::Editor;
                }
            }
            // The one with the keys, or the terminal.
            "pane.bigger" | "pane.smaller" => {
                self.resize_pane(self.active_pane().unwrap_or(Pane::Terminal), name == "pane.bigger");
            }
            // The line beside the agent goes that way, whichever side it is on.
            "agent.line_left" | "agent.line_right" => {
                self.resize_pane(Pane::Agent, (name == "agent.line_right") == self.agent_on_left());
            }
            _ => self.resize_pane(pane, matches!(name, "terminal.taller" | "agent.wider")),
        }
    }

    pub(crate) fn resize_pane(&mut self, pane: Pane, bigger: bool) {
        if !self.pane_shown(pane) {
            return;
        }
        let drawn = match pane {
            Pane::Terminal => &mut self.shell.drawn,
            Pane::Agent => &mut self.agent.drawn,
        };
        let now = drawn.0;
        let step = pane.step();
        let to = pane.fitting(if bigger { now + step } else { now.saturating_sub(step) }, drawn.1);
        if to != now {
            // For keys that come before the next frame.
            drawn.0 = to;
            self.set_position(pane.size_option(), &to.to_string());
            self.save_position(pane.size_option());
        }
    }

    /// A key of `[keys.global]`, `[keys.panes]` or `[keys.agent]`, or one built in like them.
    /// Returns whether `key` was one.
    pub(crate) fn global_key(&mut self, key: KeyEvent) -> bool {
        if self.asking() {
            return false;
        }
        let active = self.active_pane();
        let full = self.caps.keyboard;
        match self.keymap.chord(Chord::of(key, full), active) {
            Some(Some(action)) => {
                self.mouse.key_typed();
                self.failed = false;
                if active.is_none() {
                    self.cancel_keys();
                }
                self.run_action(action);
            }
            // Turned off, so in a pane it is the program's.
            Some(None) => {
                if let Some(pane) = active {
                    self.pane_key(pane, key, true);
                }
            }
            // Where the terminal can't report Cmd there must still be a way out.
            // Ctrl-\ arrives as Ctrl-4 there.
            None if !full && key.modifiers.contains(KeyModifiers::CONTROL) => {
                if !matches!(key.code, KeyCode::Char('\\' | '4')) {
                    return false;
                }
                self.mouse.key_typed();
                self.toggle_pane(active.unwrap_or(Pane::Terminal));
            }
            None => return false,
        }
        true
    }

    pub(crate) fn say_crowded_out(&mut self, pane: Pane) {
        let name = pane.title().to_lowercase();
        self.error(format!("{NO_ROOM} {name}: make the screen bigger, or hide it"));
    }

    /// A key for the program in a pane.
    pub(crate) fn pane_key(&mut self, pane: Pane, key: KeyEvent, raw: bool) {
        self.message = None;
        let copy = matches!(key.code, KeyCode::Char('c' | 'C'))
            && key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER);
        if copy {
            if let Some(text) = self.pane(pane).selected_text() {
                // The next Ctrl-C is the program's again.
                self.pane_mut(pane).selected = None;
                self.regs.yank(Some('+'), Register::new(text, RegKind::Char));
                return self.info("copied");
            }
        }
        if key.modifiers.contains(KeyModifiers::SUPER) {
            // The clipboard's text; the other keys with Cmd mean nothing to a shell.
            if key.code == KeyCode::Char('v') {
                if let Some(reg) = self.regs.get('+') {
                    self.pane_paste(pane, &reg.text);
                }
            }
            return;
        }
        if let Some((dx, dy)) = self.window_key(key).filter(|_| !raw) {
            if self.leave_pane(pane, dx, dy) {
                return self.mouse.key_typed();
            }
        }
        if self.crowded_out == Some(pane) {
            return self.say_crowded_out(pane);
        }
        let shell = self.pane_mut(pane);
        let page = match key.code {
            KeyCode::PageUp => Some(true),
            KeyCode::PageDown => Some(false),
            _ => None,
        };
        let screen = shell.emulator().map(|e| &e.screen);
        if let Some(up) = page.filter(|_| key.modifiers == KeyModifiers::SHIFT) {
            if let Some(screen) = screen.filter(|s| !s.alternate()) {
                let by = screen.size().0.saturating_sub(1).max(1);
                return shell.scroll(up, by);
            }
        }
        if shell.ended.is_some() {
            if matches!(key.code, KeyCode::Enter | KeyCode::Esc) {
                self.end_command();
            }
            return;
        }
        let new_line = pane == Pane::Agent && key.code == KeyCode::Enter && key.modifiers == KeyModifiers::SHIFT;
        let bytes = if new_line {
            // A new line in the prompt: terminals have no code of their own for
            // it, and agents take the one for Option-Enter.
            b"\x1b\r".to_vec()
        } else {
            encode(key, &shell.modes())
        };
        shell.send(bytes);
    }

    /// The way a key with Ctrl moves between windows, when it is bound to that.
    fn window_key(&self, key: KeyEvent) -> Option<(i32, i32)> {
        if key.modifiers != KeyModifiers::CONTROL {
            return None;
        }
        let mode = if self.gui() { MapMode::Mouse } else { MapMode::Normal };
        let typed = crate::keys::encode(key)?.to_string();
        match self.keymap.lookup(mode, &typed) {
            Lookup::Exact(Action::Named(name), _) => match *name {
                "window.left" => Some((-1, 0)),
                "window.right" => Some((1, 0)),
                "window.up" => Some((0, -1)),
                "window.down" => Some((0, 1)),
                _ => None,
            },
            _ => None,
        }
    }

    pub(crate) fn pane_paste(&mut self, pane: Pane, text: &str) {
        if self.crowded_out == Some(pane) {
            return self.say_crowded_out(pane);
        }
        let shell = self.pane_mut(pane);
        // A line at a time, as Enter would send them.
        let mut text = text.replace("\r\n", "\r").replace('\n', "\r");
        if shell.modes().bracketed_paste {
            // The end marker inside the text would let the rest run as typed.
            text = format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', ""));
        }
        shell.send(text.into_bytes());
    }

    /// Takes in what the programs in the panes printed. A pane whose program has
    /// ended closes, and so does an agent's tab.
    pub fn terminal_tick(&mut self) {
        let agents: Vec<u64> = self.agent.tabs().iter().map(|t| t.id).collect();
        self.tick_shell(None);
        for id in agents {
            self.tick_shell(Some(id));
        }
        for (owner, pid, status) in std::mem::take(&mut self.finished_programs) {
            self.plugin_program_finished(owner, pid, status);
        }
    }

    /// Does that for the terminal, or the agent with an id.
    fn tick_shell(&mut self, agent: Option<u64>) {
        let tab = agent.and_then(|id| self.agent.find(id));
        let shell = match tab {
            Some(i) => &mut self.agent.tabs_mut()[i],
            None => &mut self.shell,
        };
        let changed = shell.read(self.opts.scrollback);
        self.redraw |= changed && shell.visible;
        if let Some(under) = &mut shell.under {
            under.read(self.opts.scrollback);
        }
        let Some(r) = &mut shell.running else { return };
        let status = r.pty.ended();
        let all_read = r.inbox.lock().ended;
        if status.is_none() && !all_read {
            return;
        }
        if shell.under.is_some() {
            // EOF is not an exit status. A program can close its streams and
            // continue running; wait for the actual status on a later tick.
            let Some(status) = status else { return };
            if shell.ended.is_none() {
                if let Some(owner) = shell.owner {
                    self.finished_programs.push((owner, r.pty.id(), status));
                }
            }
            self.redraw |= shell.ended != Some(status);
            shell.ended = Some(status);
            if status == 0 && all_read && shell.blank() {
                self.redraw = true;
                self.end_command();
            }
            return;
        }
        self.redraw = true;
        let quick = r.since.elapsed() < Duration::from_secs(1);
        shell.stop();
        let name = shell.name();
        let command = shell.command.is_some();
        match tab {
            Some(i) => self.remove_agent(i),
            None => self.hide_pane(Pane::Terminal),
        }
        match status {
            // The shell's way to say that there is no such program.
            Some(127) if command => {
                self.error(format!("can't find {name}; agents in config.toml sets what runs there"));
            }
            Some(code) if code != 0 && quick => self.error(format!("{name} ended at once, with status {code}")),
            _ => {}
        }
    }
}

#[cfg(all(test, unix))]
#[test]
fn only_visible_agent_output_requests_a_frame() {
    use ratatui_core::{backend::TestBackend, terminal::Terminal};
    let mut ed = Editor::new(crate::document::Document::empty());
    ed.agent.program = Some("/bin/sh".into());
    ed.opts.agents = vec!["cat".into(), "cat".into()];
    ed.opts.agentwidth = 61;
    let mut term = Terminal::new(TestBackend::new(120, 24)).unwrap();
    for (command, visible) in [("agent", false), ("agent split", true), ("agent split", false)] {
        ed.run_ex(command);
        term.draw(|f| crate::ui::draw(f, &mut ed)).unwrap();
        ed.redraw = false;
        let r = ed.agent.tabs()[1].running.as_ref().unwrap();
        r.inbox.lock().bytes.extend_from_slice(b"log\r\n");
        ed.terminal_tick();
        assert_eq!(ed.redraw, visible);
        assert_eq!(
            ed.agent.tabs()[1].emulator().unwrap().screen.row(0, 0).unwrap().text(),
            "log"
        );
    }
}
