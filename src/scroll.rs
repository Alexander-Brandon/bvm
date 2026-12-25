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
        self.view.top = match to {
            ScrollTo::Top => line.saturating_sub(off),
            ScrollTo::Middle => line.saturating_sub((h - 1) / 2),
            ScrollTo::Bottom => (line + off + 1).saturating_sub(h),
        };
    }

    /// `Ctrl-e` (down) and `Ctrl-y`: the view moves `count` lines; the cursor
    /// moves only as far as it must to stay in view.
    pub(crate) fn scroll_lines(&mut self, down: bool, count: usize) {
        let by = isize::try_from(count).unwrap_or(isize::MAX);
        if self.scroll_diff_lines(if down { by } else { -by }) {
            return;
        }
        let last = self.last_line();
        let h = self.view.height.max(1);
        let off = self.scroll_margin();
        let line = self.line();
        if down {
            self.view.top = (self.view.top + count).min(last);
            let min = (self.view.top + off).min(last);
            if line < min {
                self.goto_line(min);
            }
        } else {
            self.view.top = self.view.top.saturating_sub(count);
            let max = (self.view.top + h - 1).saturating_sub(off);
            if line > max {
                self.goto_line(max);
            }
        }
    }
}
