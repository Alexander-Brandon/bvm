//! The mouse, with 'mouse' on: clicks, dragging and the wheel.
//!
//! Drawing a frame records what is where ([`Spot`]), and a click is looked up
//! in the last frame drawn. The mouse goes around the key handling, so macros
//! and `.` never see it.

use std::io::{self, Write};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use ratatui_core::layout::{Position, Rect};
use ratatui_crossterm::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::editor::{Editor, Mode};
use crate::explorer::Focus;
use crate::grammar::{Object, VisualKind};
use crate::ide::PopupKind;
use crate::keys;
use crate::panel::{self, View};
use crate::pointer::{Context, Hover, Word};
use crate::shell::{Pane, Span};
use crate::textobj;

/// Lines one step of the wheel scrolls.
pub(crate) const WHEEL_LINES: usize = 3;
/// Clicks on one cell closer together than this are a double or triple click.
const MULTI_CLICK: Duration = Duration::from_millis(400);

/// Button presses and releases, movement while a button is held, and positions
/// past column 223. Movement with no button held (1003) is a lot of events, so
/// only the mouse style asks for it; crossterm's EnableMouseCapture always does.
const CAPTURE_ON: &[u8] = b"\x1b[?1000h\x1b[?1002h\x1b[?1006h";
const CAPTURE_OFF: &[u8] = b"\x1b[?1006l\x1b[?1002l\x1b[?1000l";

const MOTION_ON: &[u8] = b"\x1b[?1003h";
/// 1003 off can turn 1002 off too, so that is asked for again.
const MOTION_OFF: &[u8] = b"\x1b[?1003l\x1b[?1002h";

/// Which mouse events the terminal is asked to send.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd)]
pub(crate) enum Capture {
    Off,
    Buttons,
    /// Movement with no button held too.
    Motion,
}

/// What the terminal was last asked for.
static CAPTURED: AtomicU8 = AtomicU8::new(Capture::Off as u8);

/// Asks the terminal to send mouse events, or to stop. Writes nothing when that
/// is how it is already.
pub(crate) fn capture(want: Capture) -> io::Result<()> {
    let was = CAPTURED.swap(want as u8, Ordering::SeqCst);
    if was == want as u8 {
        return Ok(());
    }
    let mut out = io::stdout();
    if was == Capture::Off as u8 {
        out.write_all(CAPTURE_ON)?;
    }
    if was == Capture::Motion as u8 {
        out.write_all(MOTION_OFF)?;
    }
    match want {
        Capture::Off => out.write_all(CAPTURE_OFF)?,
        Capture::Buttons => {}
        Capture::Motion => out.write_all(MOTION_ON)?,
    }
    out.flush()
}

/// Something on screen the mouse can act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Spot {
    /// A window's text, with the width of its signs and line numbers.
    Text {
        window: u32,
        gutter: u16,
    },
    /// The row under a window with its file's name.
    Name(u32),
    /// The line between two windows side by side.
    Border,
    /// A file in the buffer row, by its place there.
    Tab(usize),
    /// The dock, or a view's icon there.
    Dock(Option<View>),
    /// The file tree, or `:Explore`'s listing: a title row, then the entries.
    Listing {
        tree: bool,
    },
    /// The control panel's search.
    Search,
    /// The control panel's plugins page.
    Plugins,
    /// The control panel's theme page.
    Theme,
    /// The control panel's sessions page.
    Sessions,
    /// The control panel's Git page.
    Git,
    /// A plugin's page in the control panel.
    Page,
    /// What a program in a pane shows, and the title row over it.
    Pane(Pane),
    PaneBar(Pane),
    /// An agent's tab, the mark that closes it, and the one that adds a tab.
    AgentTab(usize),
    AgentClose(usize),
    AgentAdd,
    /// The half of the split without the keys, and the line between the two.
    AgentHalf(usize),
    AgentSplit,
    /// The part of a window with an older version, and the side-by-side view's title
    /// row and the mark there that closes it.
    Diff(u32),
    DiffBar(u32),
    DiffClose(u32),
    /// The row under it: to the change before or after, and the line with all of them.
    DiffStep(u32, bool),
    DiffMap(u32),
    /// The bar about several cursors, or an action on it.
    Cursors(Option<&'static str>),
    /// The line between the agent and the code.
    AgentRule,
    /// The picker's box, and the rows of its list.
    Picker,
    PickerRows,
    /// The completion menu, from item `first`.
    Completion {
        first: usize,
    },
    /// The popup by the cursor.
    Popup,
    /// The problems shown beside the pointer.
    Hover,
    /// The right-click menu's rows.
    Context,
    /// The keys that `?` lists.
    Keys,
    /// Drawn over the rest, with nothing to click.
    Cover,
}

/// What moving the mouse does while the button is held.
#[derive(Debug, Clone)]
enum Drag {
    /// Selects from what was pressed: the first and last char of it.
    Select {
        window: u32,
        doc: u64,
        unit: Unit,
        from: (usize, usize),
    },
    /// Moves the border between two windows (see `Layout::border_at`).
    Border(Vec<usize>),
    /// Moves the control panel to the other side.
    Panel,
    /// Changes the control panel's width.
    PanelWidth,
    /// Changes the terminal pane's height.
    TerminalHeight,
    /// Moves the agent to the other side, so the control panel too.
    Agent,
    /// Changes the agent's width.
    AgentWidth,
    /// Moves the line between two agents side by side.
    AgentSplit,
    /// Selects in a pane, from what was pressed.
    PaneText(Pane, Unit, Span),
    /// Moves the dock to another edge. Released on the icon that was pressed,
    /// it was a click on it.
    Dock(Option<View>),
}

/// A button held since it was pressed over a program that asked for the mouse.
#[derive(Debug, Clone, Copy)]
struct Passed {
    pane: Pane,
    /// Which agent's tab it was.
    tab: u64,
    area: Rect,
    button: MouseButton,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unit {
    Char,
    Word,
    Line,
}

impl Unit {
    /// What a drag takes whole, if anything.
    fn kind(self) -> Option<VisualKind> {
        match self {
            Unit::Char => None,
            Unit::Word => Some(VisualKind::Char),
            Unit::Line => Some(VisualKind::Line),
        }
    }
}

#[derive(Default)]
pub struct Mouse {
    /// Where things are in the frame last drawn; later ones are on top.
    spots: Vec<(Rect, Spot)>,
    pub(crate) trust_buttons: Option<(Rect, Rect)>,
    drag: Option<Drag>,
    /// The press that went to a program in a pane, which gets the rest of it too.
    passed: Option<Passed>,
    /// The position option a drag has changed, saved when it ends.
    moved: Option<&'static str>,
    /// The screen without the status and command lines, and what the dock
    /// leaves of it.
    pub(crate) screen: Rect,
    pub(crate) inside_dock: Rect,
    /// The last press: when, where, and which click in a row it was.
    last: Option<(Instant, Position, u8)>,
    /// Text was clicked and no key typed since: 'scrolloff' waits, so the text
    /// doesn't move under the pointer.
    pub(crate) hold: bool,
    /// The mouse style's view was scrolled away from the cursor, which was here
    /// in this document; it stays until the cursor moves.
    pub(crate) adrift: Option<(u64, usize)>,
    /// Where the pointer rests on a problem, and when to show it.
    pub(crate) rest: Option<(Position, Instant)>,
    /// The word a plugin was asked about, and where the pointer was.
    pub(crate) asked: Option<(Position, Word)>,
    pub(crate) hover: Option<Hover>,
    pub(crate) context: Option<Context>,
}

impl Mouse {
    pub(crate) fn clear_spots(&mut self) {
        self.spots.clear();
        self.trust_buttons = None;
    }

    pub(crate) fn trust_choice(&self, at: Position) -> Option<bool> {
        let (yes, no) = self.trust_buttons?;
        if yes.contains(at) {
            Some(true)
        } else if no.contains(at) {
            Some(false)
        } else {
            None
        }
    }

    pub(crate) fn add_spot(&mut self, rect: Rect, spot: Spot) {
        self.spots.push((rect, spot));
    }

    pub(crate) fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub(crate) fn close_pointer(&mut self) {
        self.rest = None;
        self.asked = None;
        self.hover = None;
        self.context = None;
    }

    pub(crate) fn spot_at(&self, at: Position) -> Option<(Rect, Spot)> {
        self.spots.iter().rev().find(|(r, _)| r.contains(at)).copied()
    }

    /// A key was typed.
    pub(crate) fn key_typed(&mut self) {
        self.last = None;
        self.hold = false;
        self.adrift = None;
        self.drag = None;
        self.close_pointer();
    }

    /// Which click in a row a press at `at` is: 1, 2 or 3, then 1 again.
    fn count_click(&mut self, at: Position) -> u8 {
        let now = Instant::now();
        let n = match self.last {
            Some((when, place, n)) if place == at && now - when < MULTI_CLICK => n % 3 + 1,
            _ => 1,
        };
        self.last = Some((now, at, n));
        n
    }

    /// What was clicked is gone from the screen: the next click is a first one.
    fn opened(&mut self) {
        self.last = None;
        self.hold = false;
    }
}

/// Scrolls a list `rows` tall, keeping the selected item in view.
fn scroll_list(top: &mut usize, selected: &mut usize, len: usize, rows: usize, down: bool) {
    *top = if down {
        (*top + WHEEL_LINES).min(len.saturating_sub(rows))
    } else {
        top.saturating_sub(WHEEL_LINES)
    };
    *selected = (*selected)
        .clamp(*top, *top + rows.max(1) - 1)
        .min(len.saturating_sub(1));
}

impl Editor {
    pub fn handle_mouse(&mut self, ev: MouseEvent) {
        if self.pass_held(ev) {
            return;
        }
        if self.lsp.trust.pending.is_some() {
            if ev.kind == MouseEventKind::Down(MouseButton::Left) {
                // The buttons are drawn by the trust overlay, not ordinary mouse spots.
                if let Some(answer) = self.mouse.trust_choice(Position::new(ev.column, ev.row)) {
                    self.answer_workspace_trust(answer);
                }
            }
            return;
        }
        // A command line or a `:s///c` question is for the keys to finish.
        self.settle_style();
        if !(self.opts.mouse || self.gui()) || self.confirm.is_some() || matches!(self.mode, Mode::CmdLine { .. }) {
            self.mouse.drag = None;
            self.mouse.close_pointer();
            return;
        }
        let at = Position::new(ev.column, ev.row);
        if self.pass_mouse(ev) {
            return self.settle_style();
        }
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) => self.mouse_down(at, ev.modifiers),
            MouseEventKind::Down(MouseButton::Right) if self.gui() => self.right_click(at),
            MouseEventKind::Moved => {
                self.pointer_moved(at);
            }
            MouseEventKind::Drag(MouseButton::Left) => self.mouse_drag(at),
            MouseEventKind::Up(MouseButton::Left) => self.mouse_up(at),
            MouseEventKind::ScrollUp => self.mouse_wheel(at, false),
            MouseEventKind::ScrollDown => self.mouse_wheel(at, true),
            _ => {}
        }
        self.settle_style();
    }

    /// What a button does until it is let go belongs to the program it was pressed over,
    /// wherever the pointer is by then. Returns whether it was that.
    fn pass_held(&mut self, ev: MouseEvent) -> bool {
        let Some(held) = self.mouse.passed else { return false };
        let ours = match ev.kind {
            MouseEventKind::Drag(b) | MouseEventKind::Up(b) => b == held.button,
            MouseEventKind::Down(_) => false,
            _ => return false,
        };
        let shell = match held.pane {
            Pane::Terminal => Some(&mut self.shell),
            Pane::Agent => self.agent.tabs_mut().iter_mut().find(|t| t.id == held.tab),
        };
        let kind = if ours { ev.kind } else { MouseEventKind::Up(held.button) };
        if let Some(shell) = shell {
            shell.pass_mouse(MouseEvent { kind, ..ev }, held.area);
        }
        if !matches!(kind, MouseEventKind::Drag(_)) {
            self.mouse.passed = None;
        }
        ours
    }

    /// Tells the program with the keys that the pointer is over it, if it asked for that.
    pub(crate) fn pass_motion(&mut self, at: Position) -> bool {
        let Some((area, Spot::Pane(pane))) = self.mouse.spot_at(at) else {
            return false;
        };
        if self.active_pane() != Some(pane) || !self.pane(pane).wants_motion() {
            return false;
        }
        let ev = MouseEvent {
            kind: MouseEventKind::Moved,
            column: at.x,
            row: at.y,
            modifiers: KeyModifiers::NONE,
        };
        self.mouse.close_pointer();
        self.pane_mut(pane).pass_mouse(ev, area);
        true
    }

    /// Gives a press over a pane to its program, if that asked for the mouse.
    /// With Shift it is mmte's, to select text. Returns whether it went there.
    fn pass_mouse(&mut self, ev: MouseEvent) -> bool {
        let MouseEventKind::Down(button) = ev.kind else {
            return false;
        };
        let at = Position::new(ev.column, ev.row);
        let (pane, half, area) = match self.mouse.spot_at(at) {
            Some((area, Spot::Pane(pane))) => (pane, None, area),
            Some((area, Spot::AgentHalf(i))) => (Pane::Agent, Some(i), area),
            _ => return false,
        };
        if ev.modifiers.contains(KeyModifiers::SHIFT) || self.ide.menu.is_some() || self.mouse.context.is_some() {
            return false;
        }
        let shell = match half {
            Some(i) => &mut self.agent.tabs_mut()[i],
            None => self.pane_mut(pane),
        };
        if !shell.wants_mouse() {
            return false;
        }
        let tab = shell.id;
        self.mouse.drag = None;
        self.mouse.last = None;
        self.failed = false;
        self.message = None;
        self.keys_help = None;
        self.focus_pane(pane);
        if let Some(i) = half {
            self.agent.select(i);
        }
        self.pane_mut(pane).pass_mouse(ev, area);
        self.mouse.passed = Some(Passed {
            pane,
            tab,
            area,
            button,
        });
        true
    }

    /// Opens the menu, at the selection or else moving the cursor there.
    fn right_click(&mut self, at: Position) {
        self.mouse.close_pointer();
        if self.ide.menu.is_some() {
            return;
        }
        let Some((rect, Spot::Text { window, gutter })) = self.mouse.spot_at(at) else {
            return;
        };
        if !self.click_window(window) || self.explore.is_some() {
            return;
        }
        self.settle_style();
        self.mouse.hold = true;
        let pos = self.text_at(rect, gutter, at);
        if !self.selection().is_some_and(|(s, e)| s <= pos && pos < e) {
            self.gui_click(pos, false);
        }
        self.open_context_menu(Some(at));
    }

    fn mouse_down(&mut self, at: Position, held: KeyModifiers) {
        match self.mouse.spot_at(at) {
            Some((rect, Spot::Context)) => return self.choose_context((at.y - rect.y) as usize),
            Some((_, Spot::Hover)) => return,
            _ => {}
        }
        let menu_open = self.mouse.context.is_some();
        self.mouse.close_pointer();
        if menu_open {
            return;
        }
        let clicks = self.mouse.count_click(at);
        self.mouse.drag = None;
        self.failed = false;
        self.resizing = false;
        self.cancel_keys();
        self.keys_help = None;
        let spot = self.mouse.spot_at(at);
        if self.ide.menu.is_some() {
            return self.click_picker(at, spot, clicks);
        }
        let Some((rect, spot)) = spot else { return };
        match spot {
            Spot::Popup | Spot::Keys | Spot::Cover | Spot::Picker | Spot::PickerRows => return,
            Spot::Completion { first } => {
                let row = first + (at.y - rect.y) as usize;
                if let Some(m) = self.ide.completion.as_mut().filter(|m| row < m.shown.len()) {
                    m.selected = row;
                    self.accept_completion();
                }
                return;
            }
            _ => {}
        }
        self.ide.popup = None;
        self.ide.completion = None;
        self.message = None;
        match spot {
            Spot::Text { window, gutter } => {
                if self.click_window(window) && self.explore.is_none() {
                    let line = self.line_at_row((self.without_prediction(at).y - rect.y) as usize);
                    if let Some(line) = line.filter(|_| at.x < rect.x + gutter && held.is_empty()) {
                        if self.plugin_gutter_click(line) {
                            return;
                        }
                    }
                    self.click_text(window, rect, gutter, at, clicks, held);
                }
            }
            Spot::Diff(window) | Spot::DiffBar(window) => {
                self.click_window(window);
            }
            Spot::DiffStep(window, _) | Spot::DiffMap(window) => {
                let focus = self.focus;
                let here = window == self.windows.focused();
                if !self.click_window(window) || self.explore.is_some() {
                    return;
                }
                if here && focus == Focus::Git {
                    // The list keeps the keys, as for its own.
                    self.focus = focus;
                }
                match spot {
                    Spot::DiffStep(_, next) => self.diff_action(if next { "diff.next" } else { "diff.prev" }),
                    _ => self.click_changes(at.x - rect.x, rect.width),
                }
            }
            Spot::Cursors(action) => {
                self.focus = Focus::Editor;
                if let Some(name) = action {
                    self.cancel_keys();
                    self.run_action(crate::keymap::Action::Named(name));
                }
            }
            Spot::DiffClose(window) => {
                if self.click_window(window) {
                    self.close_diff();
                }
            }
            Spot::Name(window) => {
                self.click_window(window);
                self.mouse.drag = self.windows.border_at(at).map(Drag::Border);
            }
            Spot::Border => self.mouse.drag = self.windows.border_at(at).map(Drag::Border),
            Spot::Tab(i) => self.click_tab(i),
            Spot::AgentTab(i) => {
                self.focus_pane(Pane::Agent);
                self.agent.select(i);
                self.mouse.drag = Some(Drag::Agent);
            }
            Spot::AgentClose(i) => self.close_agent(i),
            Spot::AgentAdd => self.new_agent(""),
            Spot::AgentSplit => self.mouse.drag = Some(Drag::AgentSplit),
            Spot::Pane(_) | Spot::AgentHalf(_) => {
                let pane = match spot {
                    Spot::Pane(pane) => pane,
                    _ => Pane::Agent,
                };
                self.focus_pane(pane);
                if let Spot::AgentHalf(i) = spot {
                    self.agent.select(i);
                }
                let unit = match clicks {
                    1 => Unit::Char,
                    2 => Unit::Word,
                    _ => Unit::Line,
                };
                let from = self.pane_mut(pane).press(unit, rect, at);
                self.mouse.drag = from.map(|from| Drag::PaneText(pane, unit, from));
            }
            Spot::PaneBar(pane) => {
                self.focus_pane(pane);
                self.mouse.drag = Some(match pane {
                    Pane::Terminal => Drag::TerminalHeight,
                    Pane::Agent => Drag::Agent,
                });
            }
            Spot::AgentRule => self.mouse.drag = Some(Drag::AgentWidth),
            Spot::Dock(icon) => self.mouse.drag = Some(Drag::Dock(icon)),
            Spot::Listing { tree } => self.click_listing(tree, rect, at, clicks),
            Spot::Theme => {
                if self.press_panel(rect, at) {
                    return;
                }
                self.leave_mode();
                self.explore = None;
                self.click_theme(at.y - rect.y);
            }
            Spot::Sessions => {
                if self.press_panel(rect, at) {
                    return;
                }
                self.leave_mode();
                self.explore = None;
                self.click_sessions(at.y - rect.y, clicks);
                if self.focus == Focus::Editor {
                    self.mouse.opened();
                }
            }
            Spot::Git => {
                if self.press_panel(rect, at) {
                    return;
                }
                self.leave_mode();
                self.explore = None;
                self.click_git(at.y - rect.y, at.x, clicks);
                if self.focus == Focus::Editor {
                    self.mouse.opened();
                }
            }
            Spot::Page => {
                if self.press_panel(rect, at) {
                    return;
                }
                self.leave_mode();
                self.explore = None;
                self.click_page(at.y - rect.y, clicks);
                if self.focus == Focus::Editor {
                    self.mouse.opened();
                }
            }
            Spot::Plugins => {
                if self.press_panel(rect, at) {
                    return;
                }
                self.leave_mode();
                self.explore = None;
                self.click_plugins(at.y - rect.y);
            }
            Spot::Search => {
                if self.press_panel(rect, at) {
                    return;
                }
                self.leave_mode();
                self.explore = None;
                self.click_search(at.y - rect.y);
                if self.focus == Focus::Editor {
                    self.mouse.opened();
                }
            }
            _ => {}
        }
    }

    /// Ends Insert, Replace or Visual mode, as Esc does.
    pub(crate) fn leave_mode(&mut self) {
        if self.gui() {
            return self.pause_typing();
        }
        match self.mode {
            Mode::Insert | Mode::Replace => self.finish_insert(),
            Mode::Visual(kind) => self.exit_visual(kind),
            _ => {}
        }
    }

    /// Moves to a window that was clicked. Returns whether it is still there.
    fn click_window(&mut self, id: u32) -> bool {
        if id != self.windows.focused() {
            self.leave_mode();
            self.focus_window(id);
        }
        self.focus = Focus::Editor;
        self.settle_style();
        id == self.windows.focused()
    }

    /// The char shown at a screen position, `area` being its window's text.
    /// Outside of it, the place there would be if the text went on.
    fn text_at(&self, area: Rect, gutter: u16, at: Position) -> usize {
        let at = self.without_prediction(at);
        let row = i32::from(at.y) - i32::from(area.y);
        // One column at a time past the sides: the next window may be there.
        let x = i32::from(at.x.min(area.right())) - i32::from(area.x + gutter);
        let x = if at.x < area.x { -1 } else { x.max(0) };
        if let Some(pos) = self.wrapped_pos_at(row as isize, x.max(0) as usize) {
            return pos;
        }
        let line = self.line_near_row(row as isize);
        let col = self.view.left.saturating_add_signed(x as isize);
        self.doc.line_start(line) + self.col_for_display(line, col, self.max_col(line))
    }

    fn click_text(&mut self, window: u32, area: Rect, gutter: u16, at: Position, clicks: u8, held: KeyModifiers) {
        self.mouse.hold = true;
        // Terminals don't report Cmd with a click.
        let both = KeyModifiers::CONTROL | KeyModifiers::ALT;
        if held.contains(both) {
            let pos = self.text_at(area, gutter, at);
            return self.cursor_step(false, |ed| ed.click_cursor(pos));
        }
        if self.choosing() {
            // It moves the one that was picked.
            let pos = self.text_at(area, gutter, at);
            return self.cursor_step(false, |ed| ed.set_cursor(pos));
        }
        if self.many_cursors() {
            self.cursor_step(false, |ed| ed.clear_cursors());
        }
        let definition = held.intersects(both);
        if definition {
            self.leave_mode();
            self.settle_style();
        }
        if self.gui() || definition {
            let pos = self.text_at(area, gutter, at);
            if definition {
                if self.gui() {
                    self.gui_click(pos, false);
                } else {
                    self.set_cursor(pos);
                }
                return self.ide_action("lsp.definition");
            }
            let (unit, from) = match clicks {
                1 => (Unit::Char, (pos, pos)),
                2 => (Unit::Word, self.word_around(pos)),
                _ => (Unit::Line, (pos, pos)),
            };
            self.gui_click(pos, held.contains(KeyModifiers::SHIFT));
            let from = match (unit, self.selection()) {
                (Unit::Char, Some((s, e))) => {
                    let anchor = if s == self.cursor { e } else { s };
                    (anchor, anchor)
                }
                _ => from,
            };
            if unit != Unit::Char {
                self.gui_drag(unit.kind(), from, pos);
            }
            // The view doesn't follow a selection past what was in it.
            self.stay_put();
            self.mouse.drag = Some(Drag::Select {
                window,
                doc: self.doc.id,
                unit,
                from,
            });
            return;
        }
        let typing = matches!(self.mode, Mode::Insert | Mode::Replace);
        if !typing || clicks > 1 {
            self.leave_mode();
        }
        let pos = self.text_at(area, gutter, at);
        let (unit, from) = match clicks {
            1 => {
                self.set_cursor(pos);
                if typing {
                    self.restart_insert();
                    // Backspace can't put back what was replaced somewhere else.
                    self.replaced.clear();
                }
                (Unit::Char, (self.cursor, self.cursor))
            }
            2 => (Unit::Word, self.word_around(pos)),
            _ => (Unit::Line, (pos, pos)),
        };
        if unit != Unit::Char {
            self.select_from(unit, from, pos);
        }
        self.mouse.drag = Some(Drag::Select {
            window,
            doc: self.doc.id,
            unit,
            from,
        });
    }

    /// The first and last char of the word at `pos`, or of the blanks there.
    pub(crate) fn word_around(&self, pos: usize) -> (usize, usize) {
        // Past the end of a line, its last word. The end of the file has no char.
        let line = self.doc.line_of(pos);
        let (start, len) = (self.doc.line_start(line), self.doc.line_len(line));
        let pos = pos.min(start + len.saturating_sub(1));
        let word = Object {
            kind: 'w',
            inner: true,
            plugin: false,
        };
        match textobj::select(&self.doc, pos, word, 1) {
            Some(r) if r.end > r.start => (r.start, r.end - 1),
            _ => (pos, pos),
        }
    }

    /// Selects in Visual mode from what was pressed to what is at `pos`.
    fn select_from(&mut self, unit: Unit, from: (usize, usize), pos: usize) {
        let (first, last) = match unit {
            Unit::Word => self.word_around(pos),
            _ => (pos, pos),
        };
        let (anchor, cursor) = if pos < from.0 { (from.1, first) } else { (from.0, last) };
        self.mode = Mode::Visual(match unit {
            Unit::Line => VisualKind::Line,
            _ => VisualKind::Char,
        });
        // Through set_cursor, which keeps it on a char.
        self.set_cursor(anchor);
        self.anchor = self.cursor;
        self.set_cursor(cursor);
    }

    fn mouse_up(&mut self, at: Position) {
        let drag = self.mouse.drag.take();
        if let Some(name) = self.mouse.moved.take() {
            self.save_position(name);
        } else if matches!(drag, Some(Drag::Panel)) {
            // A click on the theme page's title, which names the theme.
            if self
                .mouse
                .spot_at(at)
                .is_some_and(|(r, s)| s == Spot::Theme && r.y == at.y)
            {
                self.pick_theme();
            }
        }
        if let Some(Drag::Dock(Some(view))) = drag {
            if self.mouse.spot_at(at).map(|(_, s)| s) == Some(Spot::Dock(Some(view))) {
                self.click_view(view);
                self.mouse.opened();
            }
        }
    }

    /// Where the panel or the dock is dragged to.
    fn drag_position(&mut self, name: &'static str, now: String, to: String) {
        if now != to {
            self.set_position(name, &to);
            self.mouse.moved = Some(name);
        }
    }

    fn mouse_drag(&mut self, at: Position) {
        let place =
            |ed: &Editor, wanted: fn(&Spot) -> bool| ed.mouse.spots.iter().find(|(_, s)| wanted(s)).map(|(r, _)| *r);
        match self.mouse.drag.clone() {
            Some(drag @ (Drag::Panel | Drag::Agent)) => {
                // Past two thirds of the way, so a small slip doesn't move it.
                let screen = self.mouse.screen;
                let third = screen.width / 3;
                let left = if at.x < screen.x + third {
                    true
                } else if at.x >= screen.right() - third {
                    false
                } else {
                    return;
                };
                // The agent is always across from the panel.
                let panel_left = left == matches!(drag, Drag::Panel);
                let side = if panel_left { "left" } else { "right" };
                self.drag_position("panelside", self.opts.panelside.clone(), side.into());
            }
            Some(Drag::PanelWidth) => {
                let Some(rect) = place(self, |s| {
                    matches!(
                        s,
                        Spot::Listing { tree: true }
                            | Spot::Search
                            | Spot::Plugins
                            | Spot::Theme
                            | Spot::Sessions
                            | Spot::Git
                            | Spot::Page
                    )
                }) else {
                    return;
                };
                let width = if self.opts.panelside == "left" {
                    (at.x + 1).saturating_sub(rect.x)
                } else {
                    rect.right().saturating_sub(at.x)
                };
                let width = width.clamp(panel::MIN_WIDTH, panel::max_width(self.mouse.inside_dock));
                // Compared with the width drawn, which the option can exceed.
                self.drag_position("filetreewidth", rect.width.to_string(), width.to_string());
            }
            Some(Drag::Dock(_)) => {
                if place(self, |s| matches!(s, Spot::Dock(_))).is_some_and(|r| r.contains(at)) {
                    return;
                }
                // Off the strip: no longer a click.
                self.mouse.drag = Some(Drag::Dock(None));
                let side = panel::nearest_edge(self.mouse.screen, at);
                self.drag_position("dockside", self.opts.dockside.clone(), side.into());
            }
            Some(Drag::PaneText(pane, unit, from)) => {
                let area = self.mouse.spots.iter().find(|(_, s)| *s == Spot::Pane(pane));
                if let Some((area, _)) = area.copied() {
                    self.pane_mut(pane).drag(unit, from, area, at);
                }
            }
            Some(Drag::AgentWidth) => {
                if let Some(r) = place(self, |s| *s == Spot::PaneBar(Pane::Agent)) {
                    let width = if self.agent_on_left() {
                        (at.x + 1).saturating_sub(r.x)
                    } else {
                        r.right().saturating_sub(at.x)
                    };
                    let width = Pane::Agent.fitting(width, self.agent.drawn.1);
                    self.drag_position("agentwidth", (r.width + 1).to_string(), width.to_string());
                }
            }
            Some(Drag::AgentSplit) => {
                if let Some(r) = place(self, |s| *s == Spot::PaneBar(Pane::Agent)) {
                    // Rounded up, so that the line ends up on the column.
                    let x = at.x.clamp(r.x, r.right()) - r.x;
                    self.agent.line = (x as u32 * 1000).div_ceil(r.width as u32) as u16;
                }
            }
            Some(Drag::TerminalHeight) => {
                if let Some(r) = place(self, |s| *s == Spot::Pane(Pane::Terminal)) {
                    let height = Pane::Terminal.fitting(r.bottom().saturating_sub(at.y), self.shell.drawn.1);
                    // Compared with the height drawn, as the option can be 0.
                    self.drag_position("terminalheight", (r.height + 1).to_string(), height.to_string());
                }
            }
            Some(Drag::Border(path)) => self.windows.drag_border(&path, at),
            Some(Drag::Select {
                window,
                doc,
                unit,
                from,
            }) => {
                let area = self.mouse.spots.iter().find_map(|(r, s)| match s {
                    Spot::Text { window: w, gutter } if *w == window => Some((*r, *gutter)),
                    _ => None,
                });
                let Some((area, gutter)) = area else { return };
                if self.windows.focused() != window || self.doc.id != doc {
                    self.mouse.drag = None;
                    return;
                }
                if self.gui() {
                    let pos = self.text_at(area, gutter, at);
                    self.mouse.adrift = None;
                    return self.gui_drag(unit.kind(), from, pos);
                }
                // Still on the char that was pressed.
                let selecting = matches!(self.mode, Mode::Visual(_));
                if !selecting && self.text_at(area, gutter, at) == from.0 {
                    return;
                }
                if !selecting {
                    self.leave_mode();
                }
                let pos = self.text_at(area, gutter, at);
                self.select_from(unit, from, pos);
            }
            None => {}
        }
    }

    fn click_tab(&mut self, i: usize) {
        self.leave_mode();
        self.focus = Focus::Editor;
        let current = self.tabs().get(i).is_some_and(|t| t.current);
        if current {
            self.leave_versions();
            self.explore = None;
        } else {
            self.goto_tab(i + 1);
            self.mouse.opened();
        }
    }

    /// A press on the panel's line, which changes its width, or on its title
    /// row, which moves it. Returns whether it was on the line.
    fn press_panel(&mut self, rect: Rect, at: Position) -> bool {
        if !self.opts.dock {
            // A box in the middle: nothing to drag.
            return false;
        }
        let rule = if self.opts.panelside == "left" {
            rect.right() - 1
        } else {
            rect.x
        };
        if at.x == rule {
            self.mouse.drag = Some(Drag::PanelWidth);
            return true;
        }
        if at.y == rect.y {
            self.mouse.drag = Some(Drag::Panel);
        }
        false
    }

    fn click_listing(&mut self, tree: bool, rect: Rect, at: Position, clicks: u8) {
        if tree && self.press_panel(rect, at) {
            return;
        }
        self.leave_mode();
        self.focus = if tree { Focus::Tree } else { Focus::Editor };
        // While `:Explore` is up it takes the keys, so a click in the tree closes it.
        if tree {
            self.explore = None;
        }
        let listing = if tree { &mut self.tree } else { &mut self.explore };
        let Some(ex) = listing else { return };
        if at.y == rect.y {
            return;
        }
        let row = ex.top + (at.y - rect.y) as usize - 1;
        if row >= ex.entries.len() {
            return;
        }
        ex.selected = row;
        if clicks == 2 {
            self.listing_key(keys::ENTER);
            self.mouse.opened();
        }
    }

    /// A press while a picker is open; one outside its box closes it.
    fn click_picker(&mut self, at: Position, spot: Option<(Rect, Spot)>, clicks: u8) {
        match spot {
            Some((rect, Spot::PickerRows)) => {
                let Some(menu) = &mut self.ide.menu else { return };
                let row = menu.top + (at.y - rect.y) as usize;
                if row >= menu.shown.len() {
                    return;
                }
                menu.selected = row;
                // A question takes one click.
                let question = menu.action.is_question();
                if clicks == 2 || question {
                    self.choose_with("open");
                    self.mouse.opened();
                }
            }
            Some((_, Spot::Picker)) => {}
            _ => self.close_menu(),
        }
    }

    /// The wheel scrolls what is under the pointer and leaves the focus alone.
    fn mouse_wheel(&mut self, at: Position, down: bool) {
        let Some((rect, spot)) = self.mouse.spot_at(at) else {
            return;
        };
        if spot == Spot::Hover {
            if let Some(h) = &mut self.mouse.hover {
                let last = h.lines.len().saturating_sub(rect.height as usize);
                h.scroll = if down {
                    (h.scroll + WHEEL_LINES).min(last)
                } else {
                    h.scroll.saturating_sub(WHEEL_LINES)
                };
            }
            return;
        }
        self.mouse.close_pointer();
        // Something else is under the pointer now.
        self.mouse.last = None;
        if let Some(menu) = &mut self.ide.menu {
            if spot == Spot::PickerRows {
                let rows = rect.height as usize;
                scroll_list(&mut menu.top, &mut menu.selected, menu.shown.len(), rows, down);
            }
            return;
        }
        match spot {
            Spot::Diff(w) | Spot::DiffBar(w) | Spot::DiffStep(w, _) | Spot::DiffMap(w) | Spot::Name(w)
                if self.shows_versions(w) =>
            {
                if let Some(d) = self.diff.as_mut() {
                    let by = WHEEL_LINES as isize;
                    d.wheel(if down { by } else { -by });
                }
            }
            Spot::Text { window, .. } | Spot::Name(window) | Spot::Diff(window) | Spot::DiffBar(window)
                if window != self.windows.focused() =>
            {
                self.with_window(window, |ed| ed.scroll_lines(down, WHEEL_LINES));
            }
            Spot::Text { .. } | Spot::Name(_) | Spot::Diff(_) | Spot::DiffBar(_) | Spot::Cursors(_)
                if self.explore.is_none() =>
            {
                // These stay beside the cursor, which may be scrolled away.
                self.ide.completion = None;
                self.ide.popup = None;
                if self.gui() {
                    // The cursor and the selection stay where they are.
                    let by = WHEEL_LINES as isize;
                    if self.wheel_diff(if down { by } else { -by }) {
                        return self.stay_put();
                    }
                    self.set_top(self.step(self.top(), if down { by } else { -by }));
                    return self.stay_put();
                }
                let before = self.cursor;
                self.scroll_lines(down, WHEEL_LINES);
                if self.cursor != before && matches!(self.mode, Mode::Insert | Mode::Replace) {
                    self.restart_insert();
                    self.replaced.clear();
                }
            }
            Spot::Listing { tree } => {
                let listing = if tree { &mut self.tree } else { &mut self.explore };
                if let Some(ex) = listing {
                    let rows = (rect.height as usize).saturating_sub(1);
                    scroll_list(&mut ex.top, &mut ex.selected, ex.entries.len(), rows, down);
                }
            }
            Spot::Keys => {
                let by = WHEEL_LINES as isize;
                self.scroll_keys_help(if down { by } else { -by });
            }
            Spot::Plugins => self.scroll_plugins(down),
            Spot::Pane(pane) => self.pane_mut(pane).wheel(down, rect, at),
            Spot::AgentHalf(i) => self.agent.tabs_mut()[i].wheel(down, rect, at),
            Spot::Theme => self.scroll_theme(down),
            Spot::Git => {
                let v = &mut self.git_view;
                let rows = rect.height.saturating_sub(v.head()) as usize;
                scroll_list(&mut v.top, &mut v.selected, v.rows.len(), rows, down);
            }
            Spot::Page => {
                let len = self.page_rows().len();
                let rows = (rect.height as usize).saturating_sub(1);
                let v = &mut self.page_view;
                scroll_list(&mut v.top, &mut v.selected, len, rows, down);
            }
            Spot::Sessions => {
                let list = self.session_rows();
                let mut selected = self.selected_session(&list);
                let rows = (rect.height as usize).saturating_sub(1);
                scroll_list(&mut self.session_view.top, &mut selected, list.len(), rows, down);
                if let Some(info) = list.get(selected) {
                    self.session_view.selected = info.id.clone();
                }
            }
            Spot::Search => {
                let rows = rect.height.saturating_sub(crate::search::HEAD) as usize;
                let v = &mut self.finds;
                scroll_list(&mut v.top, &mut v.selected, v.rows.len(), rows, down);
            }
            Spot::Popup => {
                if let Some(p) = self.ide.popup.as_mut().filter(|p| p.kind != PopupKind::Signature) {
                    // No further than the last line at the bottom.
                    let last = p.lines.len().saturating_sub(rect.height as usize).max(p.scroll);
                    p.scroll = if down {
                        (p.scroll + WHEEL_LINES).min(last)
                    } else {
                        p.scroll.saturating_sub(WHEEL_LINES)
                    };
                }
            }
            _ => {}
        }
    }
}
