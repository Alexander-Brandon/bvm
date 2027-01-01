//! `:s///c`: each match in turn, asking before it is replaced.
//!
//! y replaces it, n skips it, a replaces it and all the rest, l replaces it and
//! stops, q or Esc stops, Ctrl-e and Ctrl-y scroll. Everything replaced is one
//! undo step.

use crate::editor::Editor;
use crate::keys::{self, ctrl};
use crate::regex::{Match, Regex};

pub(crate) struct ConfirmSub {
    re: Regex,
    replacement: String,
    global: bool,
    /// Where the search goes on from, and the last line it covers; both move
    /// as replacements add or remove lines.
    line: usize,
    col: usize,
    end: usize,
    /// End of the previous match on this line, so an empty match there is skipped.
    prev_end: Option<usize>,
    /// A match on this line was answered: without `g` the line is done.
    answered_on_line: bool,
    /// The match being asked about, and its line's text.
    current: Option<(Match, Vec<char>)>,
    subs: usize,
    changed_lines: usize,
    changed_this_line: bool,
    last_changed: Option<usize>,
    saved_cursor: usize,
    /// The commands after its `|`, for when every match is answered.
    pub(crate) then: Option<(String, Option<crate::git_view::GitTarget>)>,
}

impl Editor {
    /// Starts asking about each match of `re` in lines `l1..=l2`. `not_found` is the error
    /// when there are none, unless that is fine.
    pub(crate) fn start_confirm(
        &mut self,
        re: Regex,
        replacement: String,
        global: bool,
        l1: usize,
        l2: usize,
        not_found: Option<String>,
    ) {
        self.doc.begin(self.cursor);
        self.confirm = Some(ConfirmSub {
            re,
            replacement,
            global,
            line: l1,
            col: 0,
            end: l2,
            prev_end: None,
            answered_on_line: false,
            current: None,
            subs: 0,
            changed_lines: 0,
            changed_this_line: false,
            last_changed: None,
            saved_cursor: self.cursor,
            then: None,
        });
        if !self.confirm_next() {
            let done = self.confirm.take().map_or(Ok(()), |st| st.re.finished());
            self.doc.commit();
            if let Some(e) = done.err().or(not_found) {
                self.error(e);
            }
        }
    }

    /// Finds the next match and asks about it; `false` when there are no more.
    fn confirm_next(&mut self) -> bool {
        let Some(mut st) = self.confirm.take() else {
            return false;
        };
        let found = self.find_confirm_match(&mut st);
        self.confirm = Some(st);
        found
    }

    fn find_confirm_match(&mut self, st: &mut ConfirmSub) -> bool {
        let last = self.doc.len_lines() - 1;
        let mut misses = crate::ex::Misses::default();
        loop {
            if st.line > st.end || st.line > last {
                return false;
            }
            if st.answered_on_line && !st.global {
                next_line(st);
                continue;
            }
            let text = self.sub_line_text(st.line);
            let Some(m) = st.re.find_at(&text, st.col.min(text.len())) else {
                if st.re.gave_up() {
                    return false;
                }
                let Some(next) = self.next_to_try(&st.re, st.line + 1, st.end, &mut misses) else {
                    return false;
                };
                next_line(st);
                st.line = next;
                continue;
            };
            let ends_nl = true;
            // A match can't start at the next line's first char, and after
            // another match there is no empty match at the end of the line.
            let eol = text.len() - usize::from(ends_nl);
            if (ends_nl && m.start >= text.len()) || (m.start == m.end && m.start == eol && st.answered_on_line) {
                next_line(st);
                continue;
            }
            if m.start == m.end && st.prev_end == Some(m.start) {
                st.col = m.start + 1;
                if st.col > text.len() {
                    next_line(st);
                }
                continue;
            }
            let ls = self.doc.line_start(st.line);
            let (s, e) = (ls + m.start, ls + m.end);
            let prompt = format!("replace with {} (y/n/a/q/l/^E/^Y)?", st.replacement);
            st.current = Some((m, text));
            self.inc_match = Some((s, e.max(s + 1)));
            self.set_cursor(s);
            self.info(prompt);
            return true;
        }
    }

    /// Replaces the match being asked about and moves on past it.
    fn confirm_replace(&mut self) {
        let Some(st) = self.confirm.as_mut() else { return };
        let Some((m, text)) = st.current.take() else { return };
        let ls = self.doc.line_start(st.line);
        let rep = crate::ex::expand_replacement(&st.replacement, &m, &text);
        let before = self.doc.len_lines();
        let was_last = st.line == before - 1;
        // The last line's end is not in the text: a match there replaces nothing past it.
        let real_end = (ls + m.end)
            .min(self.doc.line_start(st.line) + self.doc.line_len(st.line) + usize::from(st.line < before - 1));
        self.doc.replace(ls + m.start, real_end, &rep);
        let after_lines = self.doc.len_lines();
        st.end = (st.end + after_lines).saturating_sub(before);
        st.subs += 1;
        if !st.changed_this_line {
            st.changed_this_line = true;
            st.changed_lines += 1;
        }
        let after = ls + m.start + rep.chars().count();
        st.line = self.doc.line_of(after);
        st.col = after - self.doc.line_start(st.line);
        st.prev_end = Some(st.col);
        st.last_changed = Some(st.line);
        // A match that took the line break joins the next line in; matching goes on there.
        let joined = m.end == text.len() && text.last() == Some(&'\n') && m.end > m.start;
        st.answered_on_line = !joined;
        // The end of the last line has no line after it: nothing more to match.
        if joined && was_last {
            next_line(st);
        }
    }

    fn confirm_skip(&mut self) {
        let Some(st) = self.confirm.as_mut() else { return };
        let Some((m, _)) = st.current.take() else { return };
        st.col = m.end;
        st.prev_end = Some(m.end);
        st.answered_on_line = true;
    }

    /// A key while a `:s///c` asks.
    pub(crate) fn confirm_key(&mut self, c: char) {
        match c {
            'y' => {
                self.confirm_replace();
                if !self.confirm_next() {
                    self.confirm_done(false);
                }
            }
            'l' => {
                self.confirm_replace();
                self.confirm_done(false);
            }
            'n' => {
                self.confirm_skip();
                if !self.confirm_next() {
                    self.confirm_done(false);
                }
            }
            'a' => {
                self.confirm_replace();
                while self.confirm_next() {
                    self.confirm_replace();
                }
                self.confirm_done(false);
            }
            'q' | keys::ESC => self.confirm_done(true),
            c if c == ctrl('c') => self.confirm_done(true),
            c if c == ctrl('e') || c == ctrl('y') => self.scroll_lines(c == ctrl('e'), 1),
            _ => {}
        }
    }

    /// Ends the prompt. Quitting leaves the cursor on the match it asked about;
    /// running out of matches leaves it at the start of the last changed line.
    fn confirm_done(&mut self, quit: bool) {
        let Some(st) = self.confirm.take() else { return };
        self.inc_match = None;
        self.message = None;
        self.doc.commit();
        if st.last_changed.is_some() {
            self.doc.marks.insert('\'', st.saved_cursor);
        }
        match st.last_changed {
            _ if quit && st.current.is_some() => {}
            Some(line) => self.set_cursor(self.doc.line_start(line.min(self.last_line()))),
            None => self.set_cursor(st.saved_cursor),
        }
        if st.subs > 2 {
            let ln = if st.changed_lines == 1 { "line" } else { "lines" };
            self.info(format!("{} substitutions on {} {ln}", st.subs, st.changed_lines));
        }
        if let Err(e) = st.re.finished() {
            return self.error(e);
        }
        if let Some((then, target)) = st.then.filter(|_| !quit) {
            self.run_ex_at(&then, target.as_ref());
        }
    }
}

fn next_line(st: &mut ConfirmSub) {
    st.line += 1;
    st.col = 0;
    st.prev_end = None;
    st.answered_on_line = false;
    st.changed_this_line = false;
}
