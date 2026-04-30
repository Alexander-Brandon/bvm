//! The agent panel: a tab for each agent, every one a [`Shell`] of its own that goes
//! on while another is in front, and two of them side by side when it is split.
//!
//! The tabs come from the `agents` option, in its order, when the panel first opens.
//! Once the last of them has been closed, it opens with those again.

use std::time::Instant;

use ratatui_core::layout::Rect;

use crate::editor::Editor;
use crate::ide::{Menu, MenuAction};
use crate::shell::{MIN_TEXT_WIDTH, MIN_WIDTH, Notify, Pane, Shell};

/// Columns of the smallest half of a split.
const MIN_HALF: u16 = 20;

pub struct Agents {
    pub shown: bool,
    /// Columns the panel was last drawn with, and the most there was room for.
    pub(crate) drawn: (u16, u16),
    /// What to run instead of `$SHELL`.
    pub program: Option<String>,
    notify: Option<Notify>,
    /// Never empty. Until the panel first opens, one that nothing runs in.
    tabs: Vec<Shell>,
    opened: bool,
    /// The tab that gets the keys.
    active: usize,
    /// The ids of the two tabs side by side, left and right; the active one is
    /// always one of them.
    split: Option<[u64; 2]>,
    /// Both were drawn: there was room.
    pub(crate) both: bool,
    /// Where the line between them is, in thousandths of the width.
    pub(crate) line: u16,
    last_id: u64,
}

impl Default for Agents {
    fn default() -> Self {
        Agents {
            shown: false,
            drawn: (0, 0),
            program: None,
            notify: None,
            tabs: vec![Shell::default()],
            opened: false,
            active: 0,
            split: None,
            both: false,
            line: 500,
            last_id: 0,
        }
    }
}

impl Agents {
    pub(crate) fn set_notify(&mut self, notify: Notify) {
        self.notify = Some(notify);
    }

    pub fn active(&self) -> usize {
        self.active
    }

    pub(crate) fn tab(&self) -> &Shell {
        &self.tabs[self.active]
    }

    pub(crate) fn tab_mut(&mut self) -> &mut Shell {
        &mut self.tabs[self.active]
    }

    pub(crate) fn tabs_mut(&mut self) -> &mut [Shell] {
        &mut self.tabs
    }

    pub fn tabs(&self) -> &[Shell] {
        &self.tabs
    }

    pub(crate) fn find(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    /// What each tab is called: its program, with a number from the second on.
    pub fn names(&self) -> Vec<String> {
        let names: Vec<String> = self.tabs.iter().map(Shell::name).collect();
        let number = |i: usize| names[..=i].iter().filter(|n| **n == names[i]).count();
        (0..names.len())
            .map(|i| match number(i) {
                1 => names[i].clone(),
                n => format!("{} {n}", names[i]),
            })
            .collect()
    }

    pub fn running(&self) -> bool {
        self.tabs.iter().any(Shell::running)
    }

    pub(crate) fn busy(&mut self) -> bool {
        self.tabs.iter_mut().any(Shell::busy)
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.tabs.iter().filter_map(Shell::deadline).min()
    }

    pub(crate) fn stop(&mut self) {
        self.tabs.iter_mut().for_each(Shell::stop);
    }

    fn add(&mut self, command: &str) {
        self.last_id += 1;
        let tab = Shell::for_agent(self.last_id, command, self.program.clone(), self.notify.clone());
        self.tabs.push(tab);
    }

    /// Makes the tabs, unless they are there.
    pub(crate) fn open(&mut self, commands: &[String]) {
        if !std::mem::replace(&mut self.opened, true) {
            self.tabs.clear();
            commands.iter().for_each(|c| self.add(c));
            self.active = 0;
        }
    }

    /// Gives a tab the keys. One that isn't in the split takes the place there of
    /// the one that had them.
    pub(crate) fn select(&mut self, i: usize) {
        let (old, new) = (self.tabs[self.active].id, self.tabs[i].id);
        if let Some(pair) = self.split.as_mut().filter(|p| !p.contains(&new)) {
            pair.iter_mut().filter(|id| **id == old).for_each(|id| *id = new);
        }
        self.active = i;
    }

    /// Closes a tab, ending what runs in it. Returns whether it was the last.
    fn remove(&mut self, i: usize) -> bool {
        let id = self.tabs[i].id;
        let other = self
            .split
            .filter(|p| p.contains(&id))
            .map(|[l, r]| if l == id { r } else { l });
        if other.is_some() {
            self.split = None;
        }
        self.tabs.remove(i);
        if self.tabs.is_empty() {
            self.tabs.push(Shell::default());
            (self.active, self.opened) = (0, false);
            return true;
        }
        // The other half, or else the one that is in its place now.
        let next = other.filter(|_| i == self.active).and_then(|id| self.find(id));
        let next = next.unwrap_or(self.active - usize::from(i < self.active));
        self.active = next.min(self.tabs.len() - 1);
        false
    }

    /// The tabs side by side, if it is split.
    pub fn halves(&self) -> Option<[usize; 2]> {
        let [l, r] = self.split?;
        Some([self.find(l)?, self.find(r)?])
    }

    /// The two halves and the line between them, when `body` has room.
    pub(crate) fn place_halves(&self, body: Rect) -> Option<[Rect; 3]> {
        if body.width < 2 * MIN_HALF + 1 {
            return None;
        }
        let left = (body.width as u32 * self.line as u32 / 1000) as u16;
        let left = left.clamp(MIN_HALF, body.width - 1 - MIN_HALF);
        let part = |x, width| Rect { x, width, ..body };
        Some([
            part(body.x, left),
            part(body.x + left, 1),
            part(body.x + left + 1, body.width - left - 1),
        ])
    }

    /// To the half that way. Returns whether there is one.
    pub(crate) fn step(&mut self, dx: i32) -> bool {
        let Some([l, r]) = self.halves().filter(|_| self.both) else {
            return false;
        };
        let to = if dx > 0 { r } else { l };
        let moved = dx != 0 && to != self.active;
        if moved {
            self.active = to;
        }
        moved
    }

    /// Takes the panel's columns off a side of `area`, when that leaves room for
    /// text. A `width` of 0 is two fifths.
    pub(crate) fn split_side(&mut self, width: usize, left: bool, area: &mut Rect) -> Option<Rect> {
        if area.width < MIN_WIDTH + MIN_TEXT_WIDTH || area.height < 2 {
            return None;
        }
        let width = match width {
            0 => area.width / 5 * 2,
            n => n.min(u16::MAX as usize) as u16,
        };
        self.drawn.1 = area.width - MIN_TEXT_WIDTH;
        self.drawn.0 = Pane::Agent.fitting(width, self.drawn.1);
        let mut side = Rect {
            width: self.drawn.0,
            ..*area
        };
        area.width -= side.width;
        if left {
            area.x += side.width;
        } else {
            side.x = area.right();
        }
        Some(side)
    }
}

impl Editor {
    /// `:agent`, with what comes after it.
    pub(crate) fn agent_command(&mut self, arg: &str) {
        match arg {
            "" => self.focus_pane(Pane::Agent),
            "split" => self.split_agents(),
            "close" => self.close_agent(self.agent.active()),
            command => self.new_agent(command),
        }
    }

    /// `agent.next_tab` and the others about tabs. Returns whether `name` is one.
    pub(crate) fn agent_action(&mut self, name: &str) -> bool {
        match name {
            "agent.new_tab" => self.new_agent(""),
            "agent.split" => self.split_agents(),
            "agent.next_tab" | "agent.prev_tab" | "agent.close_tab" if !self.agent.shown => {
                self.info("the agent panel is closed");
            }
            "agent.next_tab" | "agent.prev_tab" => {
                let len = self.agent.tabs().len();
                let by = if name == "agent.next_tab" { 1 } else { len - 1 };
                self.agent.select((self.agent.active() + by) % len);
            }
            "agent.close_tab" => self.close_agent(self.agent.active()),
            _ => return false,
        }
        true
    }

    /// `agent.1` and the like: the tab at place `n`, from 1.
    pub(crate) fn goto_agent(&mut self, n: usize) {
        if !self.agent.shown {
            return self.info("the agent panel is closed");
        }
        if n > self.agent.tabs().len() {
            return self.info(format!("there is no agent tab {n}"));
        }
        self.agent.select(n - 1);
    }

    /// A tab that runs `command`, or a plain shell when that is empty.
    pub(crate) fn new_agent(&mut self, command: &str) {
        self.focus_pane(Pane::Agent);
        self.agent.add(command);
        self.agent.select(self.agent.tabs().len() - 1);
    }

    /// Puts the active tab and the next one side by side, or goes back to one.
    fn split_agents(&mut self) {
        self.focus_pane(Pane::Agent);
        let agents = &mut self.agent;
        if agents.split.take().is_some() {
            return;
        }
        let (len, i) = (agents.tabs.len(), agents.active);
        if len < 2 {
            return self.info("a split needs two agent tabs");
        }
        // In the order of the tabs.
        let mut pair = [i, (i + 1) % len];
        pair.sort_unstable();
        agents.split = Some(pair.map(|i| agents.tabs[i].id));
        // One more for the line beside the code. Not drawn yet, it has no width.
        if (1..2 * MIN_HALF + 2).contains(&agents.drawn.0) {
            self.info("make the agent panel wider to see both");
        }
    }

    /// Closes a tab, asking first when something runs in it.
    pub(crate) fn close_agent(&mut self, i: usize) {
        if !self.agent.shown {
            return self.info("the agent panel is closed");
        }
        if !self.agent.tabs_mut()[i].busy() {
            return self.remove_agent(i);
        }
        // First what loses nothing, as Enter takes it.
        let items = ["Keep it open", "Close it and end the program"].map(|i| (i.into(), String::new()));
        let title = format!("Still running: {}", self.agent.names()[i]);
        let id = self.agent.tabs()[i].id;
        self.open_menu(Menu::new(title, items.to_vec(), MenuAction::CloseAgent { id }));
    }

    pub(crate) fn remove_agent(&mut self, i: usize) {
        if self.agent.remove(i) {
            self.hide_pane(Pane::Agent);
        }
    }
}
