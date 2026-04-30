//! Scrolling that keeps the cursor's line: `zt` `zz` `zb` (and `z<CR>` `z.`
//! `z-`), and `Ctrl-e` / `Ctrl-y`, which move the view a line at a time.

use crate::editor::Editor;
use crate::grammar::ScrollTo;

impl Editor {
    /// Lines kept above and below the cursor, as 'scrolloff' allows in this height.
    fn scroll_margin(&self) -> usize {
        self.opts.scrolloff.min(self.view.height.max(1).saturating_sub(1) / 2)
    }

    /// `zt`, `zz`, `zb`: the cursor's line (or line `count`) at the top, middle
    /// or bottom of the window. `first_non_blank` is the `z<CR>` `z.` `z-` form.
    pub(crate) fn scroll_to(&mut self, to: ScrollTo, count: Option<usize>, first_non_blank: bool) {
        if let Some(n) = count {
            self.goto_line(n.max(1) - 1);
        }
        let line = self.line();
        if first_non_blank {
            self.goto_first_non_blank(line);
        }
        let h = self.view.height.max(1);
        let off = self.scroll_margin();
        let down = match to {
            ScrollTo::Top => off,
            ScrollTo::Middle => (h - 1) / 2,
            ScrollTo::Bottom => h.saturating_sub(off + 1),
        };
        if self.place_in_diff(line, down) {
            return;
        }
        self.set_top(self.step(self.place_of(self.cursor), -(down as isize)));
    }

    /// `Ctrl-e` (down) and `Ctrl-y`: the view moves `count` lines; the cursor
    /// moves only as far as it must to stay in view.
    pub(crate) fn scroll_lines(&mut self, down: bool, count: usize) {
        let by = isize::try_from(count).unwrap_or(isize::MAX);
        if self.scroll_diff_lines(if down { by } else { -by }) {
            return;
        }
        let off = self.scroll_margin();
        let at = self.place_of(self.cursor);
        self.set_top(self.step(self.top(), if down { by } else { -by }));
        if down {
            let min = self.step(self.top(), off as isize);
            if at < min {
                self.goto_place(min);
            }
        } else {
            let rows = (self.view.height.max(1) - 1).saturating_sub(off);
            let max = self.step(self.top(), rows as isize);
            if at > max {
                self.goto_place(max);
            }
        }
    }
}
