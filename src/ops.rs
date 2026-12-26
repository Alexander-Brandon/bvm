//! Motions, operators, Visual mode, put, join and search.

use crate::editor::{Editor, InsertKind, Mode, Repeat, VisualSpan};
use crate::grammar::{Act, Cmd, FindKind, Motion, Object, Op, Target, VisualKind};
use crate::motion;
use crate::regex::Regex;
use crate::registers::{RegKind, Register};

/// Where a motion lands and how an operator treats the text up to it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Dest {
    pub pos: usize,
    pub linewise: bool,
    pub inclusive: bool,
    /// Sets the `'` mark before moving.
    pub jump: bool,
    /// Lands on the remembered column (`j`, `k`, `G`) instead of `pos`'s column.
    pub keep_col: bool,
    /// `$`: remember "end of line" as the column.
    pub to_end: bool,
    /// `gj`: the column on screen to remember.
    pub x: Option<usize>,
}

impl Dest {
    fn at(pos: usize) -> Self {
        Dest {
            pos,
            linewise: false,
            inclusive: false,
            jump: false,
            keep_col: false,
            to_end: false,
            x: None,
        }
    }
    fn incl(pos: usize) -> Self {
        Dest {
            inclusive: true,
            ..Dest::at(pos)
        }
    }
    fn line(pos: usize) -> Self {
        Dest {
            linewise: true,
            ..Dest::at(pos)
        }
    }
    fn jump(self) -> Self {
        Dest { jump: true, ..self }
    }
}

/// Text an operator works on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Region {
    /// `start..end` in chars.
    Chars(usize, usize),
    /// Lines `first..=last`.
    Lines(usize, usize),
    /// Lines `first..=last`, display columns `left..right`; `to_end` after `$`.
    Block {
        first: usize,
        last: usize,
        left: usize,
        right: usize,
        to_end: bool,
    },
}

impl Editor {
    // ---- motions -------------------------------------------------------------

    /// Works out where a motion goes. `op` is the pending operator, which changes
    /// a few motions (`cw`, `dw` at the end of a line, `l` past the last char).
    pub(crate) fn eval_motion(&mut self, m: &Motion, count: Option<usize>, op: Option<Op>) -> Option<Dest> {
        let n = count.unwrap_or(1).max(1);
        if let Motion::Plugin(keys) = m {
            return self.plugin_motion(keys, n);
        }
        let doc = &self.doc;
        let line = self.line();
        let col = self.col();
        let ls = doc.line_start(line);
        let len = doc.line_len(line);
        let total = doc.text.len_chars();
        let last = self.last_line();
        Some(match m {
            Motion::Left => {
                if col == 0 {
                    return None;
                }
                Dest::at(self.cursor - n.min(col))
            }
            Motion::Right => {
                let max = if op.is_some() { len } else { len.saturating_sub(1) };
                if col >= max {
                    return None;
                }
                Dest::at(ls + (col + n).min(max))
            }
            Motion::SpaceRight => {
                let mut p = self.cursor;
                for _ in 0..n {
                    let l = doc.line_of(p);
                    let end = self.line_end(l);
                    let max = if op.is_some() {
                        end
                    } else {
                        end.saturating_sub(1).max(doc.line_start(l))
                    };
                    if p < max {
                        p += 1;
                    } else if l < last {
                        p = doc.line_start(l + 1);
                    } else {
                        break;
                    }
                }
                if p == self.cursor {
                    return None;
                }
                Dest::at(p)
            }
            Motion::BackLeft => {
                let mut p = self.cursor;
                for _ in 0..n {
                    let l = doc.line_of(p);
                    if p > doc.line_start(l) {
                        p -= 1;
                    } else if l > 0 {
                        let pl = l - 1;
                        p = doc.line_start(pl) + doc.line_len(pl).saturating_sub(1);
                    } else {
                        break;
                    }
                }
                if p == self.cursor {
                    return None;
                }
                Dest::at(p)
            }
            Motion::RowDown | Motion::RowUp if self.wraps() => {
                let rows = isize::try_from(n).unwrap_or(isize::MAX);
                let (pos, x) = self.row_dest(if *m == Motion::RowDown { rows } else { -rows })?;
                Dest {
                    x: Some(x),
                    ..Dest::at(pos)
                }
            }
            Motion::Down | Motion::Up | Motion::RowDown | Motion::RowUp => {
                let target = if matches!(m, Motion::Down | Motion::RowDown) {
                    if line >= last {
                        return None;
                    }
                    (line + n).min(last)
                } else {
                    if line == 0 {
                        return None;
                    }
                    line.saturating_sub(n)
                };
                Dest {
                    keep_col: true,
                    ..Dest::line(doc.line_start(target))
                }
            }
            Motion::WordForward(big) => return self.word_forward_dest(n, *big, op),
            Motion::WordBackward(big) => {
                if self.cursor == 0 {
                    return None;
                }
                let mut p = self.cursor;
                for _ in 0..n {
                    p = motion::word_backward(doc, p, *big);
                }
                Dest::at(p)
            }
            Motion::WordEnd(big) => {
                let mut p = self.cursor;
                for i in 0..n {
                    match motion::word_end(doc, p, *big) {
                        Some(q) => p = q,
                        None if i > 0 => break,
                        // With an operator, `e` at the end still reaches the last char.
                        None if op.is_some() && total > 0 => {
                            p = total - 1;
                            break;
                        }
                        None => return None,
                    }
                }
                Dest::incl(p)
            }
            Motion::WordEndBackward(big) => {
                let mut p = self.cursor;
                for _ in 0..n {
                    match motion::word_end_backward(doc, p, *big) {
                        Some(q) => p = q,
                        None => {
                            p = 0;
                            break;
                        }
                    }
                }
                if p == self.cursor {
                    return None;
                }
                Dest::incl(p)
            }
            Motion::LineStart => Dest::at(ls),
            Motion::FirstNonBlank => Dest::at(motion::first_non_blank(doc, line)),
            Motion::LineEnd => {
                let l = line + n - 1;
                if l > last {
                    return None;
                }
                let s = doc.line_start(l);
                let ll = doc.line_len(l);
                let d = if ll == 0 { Dest::at(s) } else { Dest::incl(s + ll - 1) };
                Dest { to_end: true, ..d }
            }
            Motion::LastNonBlank => {
                let l = (line + n - 1).min(last);
                let s = doc.line_start(l);
                let mut e = s + doc.line_len(l);
                while e > s && matches!(doc.text.char(e - 1), ' ' | '\t') {
                    e -= 1;
                }
                Dest::incl(e.saturating_sub(1).max(s))
            }
            Motion::Column => {
                let c = self.col_for_display(line, n - 1, len.saturating_sub(1));
                let mut d = Dest::at(ls + c);
                d.keep_col = false;
                self.want_col = n - 1;
                d
            }
            Motion::LastLine | Motion::FirstLine => {
                let target = match (count, m) {
                    (Some(c), _) => c.max(1) - 1,
                    (None, Motion::LastLine) => last,
                    (None, _) => 0,
                }
                .min(last);
                Dest {
                    keep_col: true,
                    ..Dest::line(doc.line_start(target))
                }
                .jump()
            }
            Motion::LineDown | Motion::LineDownFirst => {
                let steps = if *m == Motion::LineDown { n } else { n - 1 };
                if line + steps > last {
                    return None;
                }
                Dest::line(motion::first_non_blank(doc, line + steps))
            }
            Motion::LineUp => {
                if line < n {
                    return None;
                }
                Dest::line(motion::first_non_blank(doc, line - n))
            }
            Motion::Find(kind, c) => {
                self.last_find = Some((*kind, *c));
                return self.find_dest(*kind, *c, n, false);
            }
            Motion::RepeatFind | Motion::RepeatFindReverse => {
                let (kind, c) = self.last_find?;
                let kind = if *m == Motion::RepeatFind {
                    kind
                } else {
                    match kind {
                        FindKind::To => FindKind::BackTo,
                        FindKind::Till => FindKind::BackTill,
                        FindKind::BackTo => FindKind::To,
                        FindKind::BackTill => FindKind::Till,
                    }
                };
                return self.find_dest(kind, c, n, true);
            }
            Motion::MatchPair => {
                if let Some(c) = count {
                    if c > 100 {
                        return None;
                    }
                    let target = ((c * (last + 1)).div_ceil(100)).max(1) - 1;
                    return Some(
                        Dest {
                            keep_col: true,
                            ..Dest::line(doc.line_start(target))
                        }
                        .jump(),
                    );
                }
                Dest::incl(motion::match_pair(doc, self.cursor)?).jump()
            }
            Motion::ParagraphForward => {
                let mut l = line;
                for _ in 0..n {
                    match motion::paragraph_forward(doc, l) {
                        Some(next) => l = next,
                        None => {
                            // No empty line below: the end of the buffer, inclusive.
                            if self.cursor + 1 >= total && l == line {
                                return None;
                            }
                            return Some(Dest::incl(total.saturating_sub(1)).jump());
                        }
                    }
                }
                Dest::at(doc.line_start(l)).jump()
            }
            Motion::ParagraphBackward => {
                let mut l = line;
                for _ in 0..n {
                    match motion::paragraph_backward(doc, l) {
                        Some(prev) => l = prev,
                        None => {
                            if self.cursor == 0 {
                                return None;
                            }
                            return Some(Dest::at(0).jump());
                        }
                    }
                }
                Dest::at(doc.line_start(l)).jump()
            }
            Motion::SentenceForward => {
                let mut p = self.cursor;
                for _ in 0..n {
                    p = motion::sentence_forward(doc, p);
                }
                Dest::at(p).jump()
            }
            Motion::SentenceBackward => {
                let mut p = self.cursor;
                for _ in 0..n {
                    p = motion::sentence_backward(doc, p);
                }
                Dest::at(p).jump()
            }
            Motion::ScreenTop | Motion::ScreenMiddle | Motion::ScreenBottom => {
                let height = self.view.height.max(1);
                let (top, bottom) = self.lines_in_view();
                let off = self.opts.scrolloff.min(height.saturating_sub(1) / 2);
                let target = match m {
                    Motion::ScreenTop => {
                        let t = top + n - 1;
                        if top > 0 { t.max(top + off) } else { t }
                    }
                    Motion::ScreenBottom => {
                        let b = bottom.saturating_sub(n - 1);
                        if bottom < last {
                            b.min(bottom.saturating_sub(off))
                        } else {
                            b
                        }
                    }
                    _ => self.wrapped_middle().map_or(top + (bottom - top) / 2, |p| p.line),
                }
                .clamp(top, bottom);
                let pos = motion::first_non_blank(doc, target);
                Dest::line(self.wrapped_in_view(pos, off, m).unwrap_or(pos)).jump()
            }
            Motion::SearchNext | Motion::SearchPrevious => {
                let Some((pattern, forward)) = self.search.clone() else {
                    self.error("E35: No previous regular expression");
                    return None;
                };
                let forward = forward == (*m == Motion::SearchNext);
                return self.search_dest(&pattern, forward, n, true);
            }
            Motion::SearchWord { forward } => {
                let Some(word) = self.word_under_cursor() else {
                    self.error("E348: No string under cursor");
                    return None;
                };
                let escaped: String = word
                    .chars()
                    .flat_map(|c| {
                        if "\\/.*$^~[]".contains(c) {
                            vec!['\\', c]
                        } else {
                            vec![c]
                        }
                    })
                    .collect();
                let pattern = if word.chars().all(crate::regex::is_word_char) {
                    format!("\\<{escaped}\\>")
                } else {
                    escaped
                };
                self.search = Some((pattern.clone(), *forward));
                self.regs.last_search = Some(pattern.clone());
                // `*` and `#` don't use 'smartcase'.
                return self.search_dest(&pattern, *forward, n, false);
            }
            Motion::Plugin(_) => unreachable!("answered above"),
            Motion::Search { pattern, forward } => {
                self.search = Some((pattern.clone(), *forward));
                self.regs.last_search = Some(pattern.clone());
                return self.search_dest(pattern, *forward, n, true);
            }
            Motion::Mark { name, exact } => {
                let name = match name {
                    '`' => '\'',
                    c => *c,
                };
                let Some(pos) = self.doc.mark(name) else {
                    if name.is_ascii_uppercase() && op.is_none() {
                        self.jump_global_mark(name, *exact);
                        return None;
                    }
                    self.error("E20: Mark not set");
                    return None;
                };
                if *exact {
                    Dest::at(pos).jump()
                } else {
                    Dest::line(motion::first_non_blank(&self.doc, self.doc.line_of(pos))).jump()
                }
            }
        })
    }

    fn word_forward_dest(&mut self, n: usize, big: bool, op: Option<Op>) -> Option<Dest> {
        let doc = &self.doc;
        let total = doc.text.len_chars();
        if op.is_none() && self.cursor + 1 >= total {
            return None;
        }
        // `cw` on a word changes to its end, like `ce`, but stays on a one-char word.
        let on_word = doc.char_at(self.cursor).is_some_and(|c| !c.is_whitespace());
        if op == Some(Op::Change) && on_word {
            let mut p = self.cursor;
            for i in 0..n {
                let at_end = motion::word_end(doc, p, big).is_none_or(|e| {
                    let next = doc.char_at(p + 1);
                    next.is_none_or(|c| c.is_whitespace() || class_of(c, big) != class_of(doc.text.char(p), big))
                        || e == p
                });
                if i == 0 && at_end {
                    continue;
                }
                match motion::word_end(doc, p, big) {
                    Some(e) => p = e,
                    None => break,
                }
            }
            return Some(Dest::incl(p));
        }
        let mut p = self.cursor;
        for i in 0..n {
            if p >= total {
                break;
            }
            let prev = p;
            p = motion::word_forward(doc, p, big);
            // With an operator, the last word stops at the end of its line.
            if op.is_some() && i == n - 1 {
                let pl = doc.line_of(prev);
                if p >= total || doc.line_of(p) > pl {
                    let end = doc.line_start(pl) + doc.line_len(pl);
                    if end > prev || p >= total {
                        p = end.max(prev);
                    }
                }
            }
        }
        if op.is_none() {
            p = p.min(total.saturating_sub(1));
        }
        Some(Dest::at(p))
    }

    fn find_dest(&mut self, kind: FindKind, c: char, n: usize, repeat: bool) -> Option<Dest> {
        let forward = matches!(kind, FindKind::To | FindKind::Till);
        let till = matches!(kind, FindKind::Till | FindKind::BackTill);
        let mut from = self.cursor;
        // `;` after `t` skips the char right next to the cursor.
        if repeat && till && n == 1 {
            let next = if forward {
                self.cursor + 1
            } else {
                self.cursor.wrapping_sub(1)
            };
            if self.doc.char_at(next) == Some(c) && self.doc.line_of(next) == self.line() {
                from = next;
            }
        }
        let p = motion::find_char(&self.doc, from, c, forward, n)?;
        let p = match (till, forward) {
            (true, true) => p - 1,
            (true, false) => p + 1,
            _ => p,
        };
        Some(if forward { Dest::incl(p) } else { Dest::at(p) })
    }

    /// The keyword under or after the cursor, or failing that the non-blank run there (`*`, `#`).
    fn word_under_cursor(&self) -> Option<String> {
        let line = self.line();
        let chars: Vec<char> = self.doc.text.line(line).chars().take(self.doc.line_len(line)).collect();
        let col = self.col();
        let pick = |pred: &dyn Fn(char) -> bool| {
            let start = (col..chars.len()).find(|&i| pred(chars[i]))?;
            let mut s = start;
            while s > 0 && pred(chars[s - 1]) {
                s -= 1;
            }
            let mut e = start;
            while e < chars.len() && pred(chars[e]) {
                e += 1;
            }
            Some(chars[s..e].iter().collect::<String>())
        };
        pick(&crate::regex::is_word_char).or_else(|| pick(&|c: char| !c.is_whitespace()))
    }

    /// Searches `count` times from the cursor. `smart` applies 'smartcase'.
    fn search_dest(&mut self, pattern: &str, forward: bool, count: usize, smart: bool) -> Option<Dest> {
        self.hl_search = true;
        match self.find_match(pattern, forward, self.cursor, count, smart) {
            Ok(Some((start, _))) => Some(Dest::at(start).jump()),
            Ok(None) => {
                let msg = if self.opts.wrapscan {
                    format!("E486: Pattern not found: {pattern}")
                } else if forward {
                    format!("E385: Search hit BOTTOM without match for: {pattern}")
                } else {
                    format!("E384: Search hit TOP without match for: {pattern}")
                };
                self.error(msg);
                None
            }
            Err(e) => {
                self.error(e);
                None
            }
        }
    }

    pub(crate) fn compile(&self, pattern: &str, smart: bool) -> Result<Regex, String> {
        Regex::new(pattern, self.opts.ignorecase, smart && self.opts.smartcase)
    }

    /// Line `l` as chars, with its `\n` when one follows.
    pub(crate) fn line_chars(&self, l: usize) -> Vec<char> {
        self.doc.text.line(l).chars().collect()
    }

    /// The `count`th match after (or before) `from`, as `(start, end)` positions.
    /// The match `gn` (or `gN`) takes: one under the cursor, else the next
    /// (previous) one. `beyond` (Visual mode) wants one past the cursor.
    pub(crate) fn search_match(&mut self, forward: bool, beyond: bool) -> Option<(usize, usize)> {
        let Some(pattern) = self.search.as_ref().map(|s| s.0.clone()) else {
            self.error("E35: No previous regular expression");
            return None;
        };
        let re = self.compile(&pattern, true).ok()?;
        let line = self.line();
        let col = self.col();
        let ls = self.doc.line_start(line);
        let chars = self.line_chars(line);
        let under = re.find_all(&chars).into_iter().find(|&(s, e)| {
            if beyond {
                if forward { e > col + 1 } else { s < col }
            } else {
                s <= col && col < e.max(s + 1)
            }
        });
        let under = if forward || !beyond {
            under
        } else {
            re.find_all(&chars).into_iter().rev().find(|&(s, _)| s < col)
        };
        if let Some((s, e)) = under {
            return Some((ls + s, ls + e));
        }
        match self.find_match(&pattern, forward, self.cursor, 1, true) {
            Ok(m) => m,
            Err(e) => {
                self.error(e);
                None
            }
        }
    }

    pub(crate) fn find_match(
        &mut self,
        pattern: &str,
        forward: bool,
        from: usize,
        count: usize,
        smart: bool,
    ) -> Result<Option<(usize, usize)>, String> {
        let mut re = self.compile(pattern, smart)?;
        if matches!(self.mode, Mode::CmdLine { .. }) {
            // Searching while it is typed.
            re = re.quick();
        }
        let lines = self.doc.len_lines();
        let mut pos = from;
        let mut found = None;
        let mut wrapped = false;
        for _ in 0..count {
            let start_line = self.doc.line_of(pos);
            let col = self.col_of(pos);
            let mut hit = None;
            for step in 0..=lines {
                let raw = if forward {
                    start_line + step
                } else {
                    start_line + lines - step
                };
                let l = raw % lines;
                let crossed = if forward {
                    start_line + step >= lines
                } else {
                    step > start_line
                };
                if crossed && !self.opts.wrapscan {
                    break;
                }
                let chars = self.line_chars(l);
                let matches = re.find_all(&chars);
                re.finished()?;
                let ls = self.doc.line_start(l);
                let limit = self.doc.line_len(l);
                let pick = if step == 0 {
                    if forward {
                        matches.iter().find(|m| m.0 > col && m.0 <= limit).copied()
                    } else {
                        matches.iter().rev().find(|m| m.0 < col).copied()
                    }
                } else if step == lines {
                    // Back on the starting line after wrapping around.
                    if forward {
                        matches.iter().find(|m| m.0 <= col).copied()
                    } else {
                        matches.iter().rev().find(|m| m.0 >= col && m.0 <= limit).copied()
                    }
                } else if forward {
                    matches.iter().find(|m| m.0 <= limit).copied()
                } else {
                    matches.iter().rev().find(|m| m.0 <= limit).copied()
                };
                if let Some((s, e)) = pick {
                    wrapped |= crossed;
                    hit = Some((ls + s.min(limit), ls + e));
                    break;
                }
            }
            match hit {
                Some(h) => {
                    pos = h.0;
                    found = Some(h);
                }
                None => return Ok(None),
            }
        }
        if wrapped && !matches!(self.mode, Mode::CmdLine { .. }) {
            self.message = Some(crate::editor::Message {
                text: if forward {
                    "search hit BOTTOM, continuing at TOP".into()
                } else {
                    "search hit TOP, continuing at BOTTOM".into()
                },
                error: true,
            });
        }
        Ok(found)
    }

    fn jump_global_mark(&mut self, name: char, exact: bool) {
        let Some(m) = self.global_marks.get(&name).cloned() else {
            self.error("E20: Mark not set");
            return;
        };
        self.push_jump();
        if !self.edit_file(&m.path.display().to_string(), false) {
            return;
        }
        let line = m.line.min(self.last_line());
        if exact {
            self.set_cursor(self.doc.line_start(line) + m.col);
        } else {
            self.goto_first_non_blank(line);
        }
    }

    /// Applies a motion as a cursor move.
    pub(crate) fn move_by(&mut self, d: Dest) {
        if d.jump {
            self.doc.marks.insert('\'', self.cursor);
            self.push_jump();
        }
        if d.keep_col {
            self.goto_line(self.doc.line_of(d.pos));
        } else {
            self.set_cursor(d.pos);
        }
        if d.to_end {
            self.want_col = usize::MAX;
        }
        self.want_x = d.x.map(|x| (self.cursor, x));
    }

    // ---- Normal mode commands --------------------------------------------------

    pub(crate) fn run_normal(&mut self, cmd: &Cmd) {
        let count = cmd.count1();
        let reg = cmd.register;
        let line = self.line();
        match &cmd.act {
            Act::Move(m) => match self.eval_motion(m, cmd.count, None) {
                Some(d) => self.move_by(d),
                None => self.fail(),
            },
            Act::Operate(op, target) => self.operate(*op, target, cmd.count, reg),
            Act::DeleteChar => {
                if self.doc.line_len(line) == 0 {
                    return;
                }
                self.operate(Op::Delete, &Target::Motion(Motion::Right), cmd.count, reg);
            }
            Act::DeleteCharBefore => {
                if self.col() == 0 {
                    return self.fail();
                }
                self.operate(Op::Delete, &Target::Motion(Motion::Left), cmd.count, reg);
            }
            Act::DeleteToEnd => self.operate(Op::Delete, &Target::Motion(Motion::LineEnd), cmd.count, reg),
            Act::ChangeToEnd => self.operate(Op::Change, &Target::Motion(Motion::LineEnd), cmd.count, reg),
            Act::YankToEnd => self.operate(Op::Yank, &Target::Motion(Motion::LineEnd), cmd.count, reg),
            Act::Substitute => {
                if self.doc.line_len(line) == 0 {
                    self.begin_insert(self.cursor, Some(cmd.clone()), 1, InsertKind::Plain);
                    return;
                }
                self.operate(Op::Change, &Target::Motion(Motion::Right), cmd.count, reg);
            }
            Act::SubstituteLine => self.operate(Op::Change, &Target::Lines, cmd.count, reg),
            Act::Put { before, cursor_after } => self.put(reg, *before, count, *cursor_after),
            Act::Join { spaces } => {
                let lines = count.max(2);
                if line + lines - 1 > self.last_line() {
                    if line == self.last_line() {
                        return self.fail();
                    }
                    self.join_lines(line, self.last_line(), *spaces);
                } else {
                    self.join_lines(line, line + lines - 1, *spaces);
                }
            }
            Act::Replace(c) => self.replace_chars(*c, count),
            Act::ReplaceMode => {
                self.mode = Mode::Replace;
                self.replaced.clear();
                self.insert = Some(crate::editor::InsertSession {
                    cmd: Some(cmd.clone()),
                    keys: String::new(),
                    count,
                    kind: InsertKind::Plain,
                    start: self.cursor,
                    visual: None,
                });
            }
            Act::ToggleCaseChar => {
                let len = self.doc.line_len(line);
                if len == 0 {
                    return self.fail();
                }
                let end = (self.col() + count).min(len) + self.doc.line_start(line);
                let text: String = self.doc.text.slice(self.cursor..end).chars().map(toggle_case).collect();
                let at = self.cursor;
                self.doc.replace(at, end, &text);
                self.set_cursor(at + text.chars().count());
            }
            Act::SetMark(c) => {
                let name = if *c == '`' { '\'' } else { *c };
                self.doc.marks.insert(name, self.cursor);
                if name.is_ascii_uppercase() {
                    self.save_global_marks();
                }
            }
            Act::HalfPage { down } => self.scroll_half(*down, cmd.count),
            Act::Scroll(to, fnb) => self.scroll_to(*to, cmd.count, *fnb),
            Act::SelectMatch { forward } => match self.search_match(*forward, false) {
                Some((s, e)) => {
                    let last = e.max(s + 1) - 1;
                    let (anchor, cursor) = if *forward { (s, last) } else { (last, s) };
                    self.anchor = anchor;
                    self.mode = Mode::Visual(VisualKind::Char);
                    self.set_cursor(cursor);
                }
                None => self.fail(),
            },
            Act::ScrollLines { down } => self.scroll_lines(*down, count),
            Act::Increment { subtract, .. } => {
                self.doc.begin(self.cursor);
                self.increment(count, *subtract);
            }
            Act::Wrap(target, around) => self.wrap_target(target, cmd.count, around),
            Act::Unwrap(what) => self.replace_pair(*what, count, None),
            Act::Rewrap(what, around) => self.replace_pair(*what, count, Some(around)),
            Act::Page { down } => {
                let h = self.view.height.max(3) - 2;
                let off = self.opts.scrolloff.min(h / 2);
                let rows = isize::try_from(h.saturating_mul(count)).unwrap_or(isize::MAX);
                if self.scroll_diff_lines(if *down { rows } else { -rows }) {
                    // In rows, as filler takes some of them.
                } else if *down {
                    let at = self.place_of(self.cursor);
                    self.set_top(self.step(self.top(), rows));
                    self.goto_place(at.max(self.step(self.top(), off as isize)));
                } else {
                    let at = self.place_of(self.cursor);
                    self.set_top(self.step(self.top(), -rows));
                    let bottom = self.view.height.saturating_sub(1).saturating_sub(off);
                    self.goto_place(at.min(self.step(self.top(), bottom as isize)));
                }
            }
            _ => {}
        }
    }

    fn scroll_half(&mut self, down: bool, count: Option<usize>) {
        let half = count.unwrap_or((self.view.height / 2).max(1));
        let rows = isize::try_from(half).unwrap_or(isize::MAX);
        let by = if down { rows } else { -rows };
        if self.half_diff(by) {
            return;
        }
        let at = self.place_of(self.cursor);
        let to = self.step(at, by);
        if to == at {
            return self.fail();
        }
        self.set_top(self.step(self.top(), by));
        self.goto_place(to);
    }

    fn replace_chars(&mut self, c: char, count: usize) {
        let line = self.line();
        let col = self.col();
        let len = self.doc.line_len(line);
        if col + count > len {
            return self.fail();
        }
        let start = self.cursor;
        if c == crate::keys::ENTER || c == '\n' {
            // r<CR> replaces the chars with one line break.
            self.doc.replace(start, start + count, "\n");
            self.set_cursor(start + 1);
            return;
        }
        self.doc.replace(start, start + count, &c.to_string().repeat(count));
        self.set_cursor(start + count - 1);
    }

    // ---- operators -------------------------------------------------------------

    pub(crate) fn operate(&mut self, op: Op, target: &Target, count: Option<usize>, reg: Option<char>) {
        let n = count.unwrap_or(1).max(1);
        let mut big = false;
        let region = match target {
            Target::Lines => {
                // `5dd` near the end takes what is left; `5yy` fails.
                let first = self.line();
                if op == Op::Yank && first + n - 1 > self.last_line() {
                    return self.fail();
                }
                Region::Lines(first, (first + n - 1).min(self.last_line()))
            }
            Target::Object(obj) => match self.object_region(*obj, n) {
                Some(r) => r,
                None => return self.fail(),
            },
            Target::Match { forward } => match self.search_match(*forward, false) {
                Some((s, e)) => Region::Chars(s, e),
                None => return self.fail(),
            },
            Target::Motion(m) => {
                big = matches!(
                    m,
                    Motion::MatchPair
                        | Motion::SentenceForward
                        | Motion::SentenceBackward
                        | Motion::ParagraphForward
                        | Motion::ParagraphBackward
                        | Motion::SearchNext
                        | Motion::SearchPrevious
                        | Motion::Search { .. }
                        | Motion::Mark { exact: true, .. }
                );
                let Some(d) = self.eval_motion(m, count, Some(op)) else {
                    return self.fail();
                };
                if d.jump {
                    self.doc.marks.insert('\'', self.cursor);
                }
                self.motion_region(d)
            }
        };
        // Case operators leave the cursor where a linewise motion started it.
        self.op_start = match (target, region) {
            (Target::Motion(_), Region::Lines(..)) => Some(self.cursor.min(self.region_start_pos(region))),
            _ => None,
        };
        self.apply_op(op, region, reg, 1, big, None);
        self.op_start = None;
    }

    fn region_start_pos(&self, r: Region) -> usize {
        match r {
            Region::Lines(a, _) if a < self.line() => {
                let max = self.max_col(a);
                self.doc.line_start(a) + self.col_for_display(a, self.want_col, max)
            }
            _ => self.cursor,
        }
    }

    pub(crate) fn object_region(&mut self, obj: Object, count: usize) -> Option<Region> {
        let r = self.select_object(self.cursor, obj, count)?;
        if r.linewise {
            let first = self.doc.line_of(r.start);
            let last = self.doc.line_of(r.end);
            return Some(Region::Lines(first, last));
        }
        if r.start == r.end && obj.kind != 'w' && obj.kind != 'W' {
            // An empty inner object: `ci(` still works on `()`.
            return Some(Region::Chars(r.start, r.end));
        }
        Some(Region::Chars(r.start, r.end))
    }

    /// The text between the cursor and a motion's destination, with the rules
    /// for exclusive motions that end in column 0.
    pub(crate) fn motion_region(&self, d: Dest) -> Region {
        let doc = &self.doc;
        if d.linewise {
            let a = self.line();
            let b = doc.line_of(d.pos);
            return Region::Lines(a.min(b), a.max(b));
        }
        let (s, mut e) = if d.pos < self.cursor {
            (d.pos, self.cursor)
        } else {
            (self.cursor, d.pos)
        };
        if d.inclusive {
            e = (e + 1).min(doc.text.len_chars());
            if d.pos < self.cursor {
                // Inclusive backward motions keep the char under the cursor out.
                e = self.cursor;
            }
        }
        let sl = doc.line_of(s);
        let el = doc.line_of(e);
        if !d.inclusive && el > sl && e == doc.line_start(el) {
            // Ends in column 0: if it started at or before the first non-blank, the
            // whole lines go; otherwise stop at the end of the line before.
            let fnb = motion::first_non_blank(doc, sl);
            if s <= fnb && !motion::is_blank_line(doc, sl) || s == doc.line_start(sl) {
                return Region::Lines(sl, el - 1);
            }
            e -= 1;
        }
        Region::Chars(s, e)
    }

    /// The text of a region, as it goes into a register.
    pub(crate) fn region_register(&self, r: Region) -> Register {
        match r {
            Region::Chars(s, e) => Register::new(self.doc.text.slice(s..e).to_string(), RegKind::Char),
            Region::Lines(a, b) => {
                let s = self.doc.line_start(a);
                let e = self.line_end(b);
                Register::new(self.doc.text.slice(s..e).to_string(), RegKind::Line)
            }
            Region::Block { first, last, .. } => {
                let rows: Vec<String> = (first..=last)
                    .map(|l| {
                        let (s, e, pad) = self.block_cols(l, r);
                        let mut t = self.doc.text.slice(s..e).to_string();
                        t.push_str(&" ".repeat(pad));
                        t
                    })
                    .collect();
                Register::new(rows.join("\n"), RegKind::Block)
            }
        }
    }

    /// Char range of a block on one line, and spaces needed to pad it to full width.
    pub(crate) fn block_cols(&self, line: usize, r: Region) -> (usize, usize, usize) {
        let Region::Block {
            left, right, to_end, ..
        } = r
        else {
            return (0, 0, 0);
        };
        let ls = self.doc.line_start(line);
        let len = self.doc.line_len(line);
        let width = self.display_col(line, len);
        if width <= left {
            return (ls + len, ls + len, 0);
        }
        let sc = self.col_for_display(line, left, len);
        if to_end {
            return (ls + sc, ls + len, 0);
        }
        let mut ec = sc;
        let ts = self.opts.tabstop;
        let mut w = self.display_col(line, sc);
        while ec < len && w < right {
            w += crate::editor::char_width(self.doc.text.char(ls + ec), w, ts);
            ec += 1;
        }
        let pad = right.saturating_sub(w.max(left)).min(right - left) * usize::from(ec == len && w < right);
        (ls + sc, ls + ec, if ec == len { 0 } else { pad })
    }

    /// Runs an operator over a region. `amount` is the shift count for `>` and `<`.
    pub(crate) fn apply_op(
        &mut self,
        op: Op,
        region: Region,
        reg: Option<char>,
        amount: usize,
        big: bool,
        visual: Option<VisualSpan>,
    ) {
        let (first, last) = match region {
            Region::Chars(s, e) => (self.doc.line_of(s), self.doc.line_of(e.saturating_sub(1).max(s))),
            Region::Lines(a, b) => (a, b),
            Region::Block { first, last, .. } => (first, last),
        };
        // Mark the changed text.
        let (ms, me) = match region {
            Region::Chars(s, e) => (s, e.saturating_sub(1).max(s)),
            Region::Lines(a, b) => (self.doc.line_start(a), self.line_end(b)),
            Region::Block { first, last, .. } => (self.doc.line_start(first), self.doc.line_start(last)),
        };
        self.doc.marks.insert('[', ms);
        self.doc.marks.insert(']', me);
        match op {
            Op::Yank => {
                let r = self.region_register(region);
                self.regs.yank(reg, r);
                match region {
                    Region::Chars(s, _) => self.set_cursor(s),
                    Region::Lines(a, _) => {
                        if a < self.line() {
                            self.goto_line(a);
                        }
                    }
                    Region::Block { first, left, .. } => {
                        let col = self.col_for_display(first, left, self.max_col(first));
                        self.set_cursor(self.doc.line_start(first) + col);
                    }
                }
            }
            Op::Delete => {
                let r = self.region_register(region);
                self.regs.delete(reg, r, big);
                self.delete_region(region);
            }
            Op::Change => {
                let r = self.region_register(region);
                self.regs.delete(reg, r, big);
                let cmd = None;
                match region {
                    Region::Chars(s, e) => {
                        self.doc.remove(s, e);
                        self.mode = Mode::Insert;
                        self.set_cursor(s);
                        self.begin_insert(s, cmd, 1, InsertKind::Plain);
                    }
                    Region::Lines(a, b) => {
                        let indent = if self.opts.autoindent {
                            self.indent_of(a)
                        } else {
                            String::new()
                        };
                        let s = self.doc.line_start(a);
                        let e = self.line_end(b);
                        self.doc.replace(s, e, &indent);
                        let pos = s + indent.chars().count();
                        self.begin_insert(pos, cmd, 1, InsertKind::Plain);
                        if !indent.is_empty() {
                            self.auto_indent_line = Some(a);
                        }
                    }
                    Region::Block {
                        first,
                        last,
                        left,
                        to_end,
                        ..
                    } => {
                        self.delete_region(region);
                        let col = self.col_for_display(first, left, self.doc.line_len(first));
                        let pos = self.doc.line_start(first) + col;
                        let kind = InsertKind::Block {
                            first,
                            last,
                            vcol: left,
                            to_end,
                            append: true,
                            home: left,
                        };
                        self.begin_insert(pos, cmd, 1, kind);
                    }
                }
                if let Some(s) = &mut self.insert {
                    s.visual = visual;
                }
            }
            Op::Indent | Op::Outdent => {
                self.shift_lines(first, last, op == Op::Indent, amount, false);
                self.goto_line(first);
            }
            Op::Reindent => {
                self.reindent(first, last);
                self.goto_first_non_blank(first);
            }
            Op::Lower | Op::Upper | Op::ToggleCase | Op::Rot13 => {
                // One char can become two.
                let f: fn(char) -> String = match op {
                    Op::Lower => |c| c.to_lowercase().collect(),
                    Op::Upper => |c| c.to_uppercase().collect(),
                    Op::ToggleCase => toggle_case,
                    _ => |c| rot13(c).into(),
                };
                self.map_region(region, f);
                match region {
                    Region::Chars(s, _) => self.set_cursor(s),
                    Region::Lines(a, _) => match self.op_start {
                        Some(p) => self.set_cursor(p),
                        None => self.set_cursor(self.doc.line_start(a)),
                    },
                    Region::Block { first, left, .. } => {
                        let col = self.col_for_display(first, left, self.max_col(first));
                        self.set_cursor(self.doc.line_start(first) + col);
                    }
                }
            }
            Op::Format => {
                let end_line = self.format_lines(first, last);
                self.goto_first_non_blank(end_line);
            }
            Op::Comment => {
                self.toggle_comment(first, last);
                self.goto_first_non_blank(first);
            }
        }
    }

    pub(crate) fn delete_region(&mut self, region: Region) {
        match region {
            Region::Chars(s, e) => {
                self.doc.remove(s, e);
                self.set_cursor(s);
            }
            Region::Lines(a, b) => {
                let lines = self.doc.len_lines();
                let s = self.doc.line_start(a);
                let e = self.line_end(b);
                if b + 1 < lines {
                    self.doc.remove(s, e + 1);
                } else if a > 0 {
                    self.doc.remove(s - 1, e);
                } else {
                    self.doc.remove(s, e);
                }
                // 'nostartofline': stay in the remembered column.
                self.goto_line(a.min(self.last_line()));
            }
            Region::Block { first, last, left, .. } => {
                for l in (first..=last).rev() {
                    let (s, e, _) = self.block_cols(l, region);
                    self.doc.remove(s, e);
                }
                let col = self.col_for_display(first, left, self.max_col(first));
                self.set_cursor(self.doc.line_start(first) + col);
            }
        }
    }

    fn map_region(&mut self, region: Region, f: fn(char) -> String) {
        let ranges: Vec<(usize, usize)> = match region {
            Region::Chars(s, e) => vec![(s, e)],
            Region::Lines(a, b) => vec![(self.doc.line_start(a), self.line_end(b))],
            Region::Block { first, last, .. } => (first..=last)
                .map(|l| self.block_cols(l, region))
                .map(|(s, e, _)| (s, e))
                .collect(),
        };
        for (s, e) in ranges {
            let old = self.doc.text.slice(s..e).to_string();
            let new: String = old.chars().map(f).collect();
            if new != old {
                self.doc.replace(s, e, &new);
            }
        }
    }

    /// Shifts lines by 'shiftwidth' × `amount`. Empty lines are left alone unless `all`.
    pub(crate) fn shift_lines(&mut self, first: usize, last: usize, right: bool, amount: usize, all: bool) {
        let sw = if self.opts.shiftwidth == 0 {
            self.opts.tabstop
        } else {
            self.opts.shiftwidth
        };
        for l in first..=last {
            if self.doc.line_len(l) == 0 && !all {
                continue;
            }
            let indent = self.indent_of(l);
            let n = indent.chars().count();
            let width = self.display_col(l, n);
            let new = if right {
                width + sw * amount
            } else {
                width.saturating_sub(sw * amount)
            };
            let s = self.doc.line_start(l);
            let text = self.make_indent(new);
            if text != indent {
                self.doc.replace(s, s + n, &text);
            }
        }
    }

    pub(crate) fn make_indent(&self, width: usize) -> String {
        if self.opts.expandtab {
            " ".repeat(width)
        } else {
            let ts = self.opts.tabstop;
            format!("{}{}", "\t".repeat(width / ts), " ".repeat(width % ts))
        }
    }

    /// `=`: each line takes the indent of the nearest non-blank line above the range.
    /// Language-aware indent arrives with tree-sitter in phase 3.
    fn reindent(&mut self, first: usize, last: usize) {
        let base = (0..first)
            .rev()
            .find(|&l| !motion::is_blank_line(&self.doc, l))
            .map(|l| self.indent_of(l))
            .unwrap_or_default();
        for l in first..=last {
            if self.doc.line_len(l) == 0 {
                continue;
            }
            let indent = self.indent_of(l);
            let s = self.doc.line_start(l);
            if indent != base {
                self.doc.replace(s, s + indent.chars().count(), &base);
            }
        }
    }

    /// `gc`: the language's comment marks around each line, blank ones left
    /// alone, or taken off when every line has them.
    pub(crate) fn toggle_comment(&mut self, first: usize, last: usize) {
        let lang = self.language.clone().unwrap_or_else(|| "this file".into());
        let style = self
            .runtime
            .as_ref()
            .and_then(|rt| rt.languages.get(&lang)?.comment.clone());
        let Some(style) = style else {
            return self.error(format!(
                "no comment style for {lang} (`comment` in languages.toml sets one)"
            ));
        };
        let (open, close) = style.split_once("%s").unwrap_or((&style, ""));
        let (open, close) = (open.trim(), close.trim());
        let lines: Vec<(usize, String)> = (first..=last)
            .filter(|&l| !motion::is_blank_line(&self.doc, l))
            .map(|l| {
                let s = self.doc.line_start(l);
                (l, self.doc.text.slice(s..s + self.doc.line_len(l)).to_string())
            })
            .filter(|(_, t)| !t.trim().is_empty())
            .collect();
        let commented = lines.iter().all(|(_, t)| comment_body(t, open, close).is_some());
        let indent = lines
            .iter()
            .map(|(_, t)| t.chars().take_while(|c| c.is_whitespace()).count())
            .min()
            .unwrap_or(0);
        for (l, text) in &lines {
            let new = if commented {
                comment_body(text, open, close).unwrap_or_default()
            } else {
                let at = text.char_indices().nth(indent).map_or(text.len(), |(i, _)| i);
                let space = if close.is_empty() { "" } else { " " };
                format!("{}{open} {}{space}{close}", &text[..at], &text[at..])
            };
            let s = self.doc.line_start(*l);
            self.doc.replace(s, s + text.chars().count(), &new);
        }
    }

    /// `gq`: rewraps each paragraph in the lines at 'textwidth' (79 when 0).
    /// Returns the last line of the result.
    fn format_lines(&mut self, first: usize, last: usize) -> usize {
        let tw = if self.opts.textwidth == 0 {
            79
        } else {
            self.opts.textwidth
        };
        let mut l = first;
        let mut end = last;
        while l <= end {
            if motion::is_blank_line(&self.doc, l) {
                l += 1;
                continue;
            }
            let mut pe = l;
            while pe < end && !motion::is_blank_line(&self.doc, pe + 1) {
                pe += 1;
            }
            let indent = self.indent_of(l);
            let iw = self.display_col(l, indent.chars().count());
            let s = self.doc.line_start(l);
            let e = self.line_end(pe);
            let text = self.doc.text.slice(s..e).to_string();
            let mut out_lines: Vec<String> = Vec::new();
            let mut cur = String::new();
            let mut cur_w = iw;
            for word in text.split_whitespace() {
                let ww = unicode_width::UnicodeWidthStr::width(word);
                let sep = if cur.is_empty() {
                    0
                } else if self.opts.joinspaces && cur.ends_with(['.', '!', '?']) {
                    2
                } else {
                    1
                };
                if !cur.is_empty() && cur_w + sep + ww > tw {
                    out_lines.push(format!("{indent}{cur}"));
                    cur.clear();
                    cur_w = iw;
                }
                if !cur.is_empty() {
                    cur.push_str(&" ".repeat(sep));
                    cur_w += sep;
                }
                cur.push_str(word);
                cur_w += ww;
            }
            if !cur.is_empty() {
                out_lines.push(format!("{indent}{cur}"));
            }
            let new = out_lines.join("\n");
            let old_count = pe - l + 1;
            let new_count = out_lines.len().max(1);
            self.doc.replace(s, e, &new);
            end = end + new_count - old_count;
            l += new_count;
        }
        end.min(self.last_line())
    }

    // ---- put and join ----------------------------------------------------------

    pub(crate) fn put(&mut self, name: Option<char>, before: bool, count: usize, cursor_after: bool) {
        let name = name.unwrap_or('"');
        let Some(reg) = self.regs.get(name) else {
            self.error(format!("E353: Nothing in register {name}"));
            return;
        };
        self.put_register(&reg, before, count, cursor_after);
    }

    pub(crate) fn put_register(&mut self, reg: &Register, before: bool, count: usize, cursor_after: bool) {
        let line = self.line();
        match reg.kind {
            RegKind::Char => {
                let text = reg.text.repeat(count);
                let at = if before || self.doc.line_len(line) == 0 {
                    self.cursor
                } else {
                    self.cursor + 1
                };
                self.doc.insert(at, &text);
                let n = text.chars().count();
                self.doc.marks.insert('[', at);
                self.doc.marks.insert(']', at + n.saturating_sub(1));
                if cursor_after {
                    self.set_cursor_insertish(at + n);
                } else if text.contains('\n') {
                    self.set_cursor(at);
                } else {
                    self.set_cursor((at + n).saturating_sub(1).max(at));
                }
            }
            RegKind::Line => {
                let mut text = String::new();
                for _ in 0..count {
                    text.push_str(&reg.text);
                    text.push('\n');
                }
                let rows = reg.text.split('\n').count() * count;
                let first = if before {
                    let s = self.doc.line_start(line);
                    self.doc.insert(s, &text);
                    line
                } else {
                    let e = self.line_end(line);
                    text.pop();
                    self.doc.insert(e, &format!("\n{text}"));
                    line + 1
                };
                self.doc.marks.insert('[', self.doc.line_start(first));
                self.doc.marks.insert(']', self.doc.line_start(first + rows - 1));
                if cursor_after {
                    let next = (first + rows).min(self.last_line());
                    self.set_cursor(self.doc.line_start(next));
                } else {
                    self.goto_first_non_blank(first);
                }
            }
            RegKind::Block => {
                let rows: Vec<&str> = reg.text.split('\n').collect();
                let width = rows
                    .iter()
                    .map(|r| unicode_width::UnicodeWidthStr::width(*r))
                    .max()
                    .unwrap_or(0);
                let col = if before || self.doc.line_len(line) == 0 {
                    self.display_col(line, self.col())
                } else {
                    self.display_end(self.cursor)
                };
                for (i, row) in rows.iter().enumerate() {
                    let l = line + i;
                    if l > self.last_line() {
                        let end = self.doc.text.len_chars();
                        self.doc.insert(end, "\n");
                    }
                    let ls = self.doc.line_start(l);
                    let len = self.doc.line_len(l);
                    let w = self.display_col(l, len);
                    let mut piece = row.repeat(count);
                    if w < col {
                        self.doc.insert(ls + len, &" ".repeat(col - w));
                        let len = self.doc.line_len(l);
                        self.doc.insert(ls + len, &piece);
                        continue;
                    }
                    let c = self.col_for_display(l, col, len);
                    if c < len {
                        // Pad short rows so the text after the block stays aligned.
                        let rw = unicode_width::UnicodeWidthStr::width(*row);
                        piece = format!("{row}{}", " ".repeat(width - rw)).repeat(count);
                    }
                    self.doc.insert(ls + c, &piece);
                }
                let c = self.col_for_display(line, col, self.doc.line_len(line));
                self.set_cursor(self.doc.line_start(line) + c);
            }
        }
    }

    /// Text pasted in Normal mode goes in at the cursor, and in Visual mode in
    /// place of the selection. One undo step; no register changes.
    pub(crate) fn paste_over(&mut self, text: &str) {
        self.doc.begin(self.cursor);
        let mut text = text;
        let (start, end) = match self.mode {
            Mode::Visual(kind) => {
                let region = self.visual_region(kind);
                self.exit_visual(kind);
                match region {
                    Region::Chars(s, e) => (s, e),
                    Region::Lines(a, b) => {
                        // The last line's own newline stays.
                        text = text.strip_suffix('\n').unwrap_or(text);
                        (self.doc.line_start(a), self.line_end(b))
                    }
                    Region::Block { .. } => {
                        self.delete_region(region);
                        (self.cursor, self.cursor)
                    }
                }
            }
            _ => (self.cursor, self.cursor),
        };
        self.doc.remove(start, end);
        self.doc.insert(start, text);
        self.set_cursor_insertish(start + text.chars().count());
        self.doc.commit();
    }

    /// `clipboard.copy`, `clipboard.cut` and `clipboard.paste`.
    pub(crate) fn clipboard_action(&mut self, name: &str) {
        let text = !self.listing_active() && !self.search_active() && self.ide.menu.is_none();
        if self.fans_out() && text && !matches!(self.mode, Mode::CmdLine { .. }) {
            return self.everywhere(|ed| ed.clipboard_action(name));
        }
        if name == "clipboard.paste" {
            let Some(reg) = self.regs.get('+') else {
                return self.error("The clipboard is empty");
            };
            if self.gui_typing() && !self.search_active() && !self.listing_active() && self.ide.menu.is_none() {
                self.settle_style();
                return self.gui_paste_register(&reg);
            }
            let mut text = reg.text;
            if reg.kind == RegKind::Line {
                text.push('\n');
            }
            return self.handle_paste(&text);
        }
        if self.gui_typing() {
            return self.gui_copy(name == "clipboard.cut");
        }
        if !matches!(self.mode, Mode::Visual(_)) {
            return self.error("Nothing selected");
        }
        self.cancel_keys();
        let keys = match name {
            "clipboard.copy" => crate::keys::ctrl('c').to_string(),
            _ => "\"+d".into(),
        };
        self.run_action(crate::keymap::Action::Keys(keys));
    }

    /// Sets the cursor where Normal mode allows; used after `gp`.
    fn set_cursor_insertish(&mut self, pos: usize) {
        let pos = pos.min(self.doc.text.len_chars());
        self.cursor = pos;
        let line = self.line();
        let max = self.max_col(line);
        if self.col() > max {
            self.cursor = self.doc.line_start(line) + max;
        }
        self.want_col = self.display_col(line, self.col());
    }

    /// `J` and `gJ` over lines `first..=last`.
    pub(crate) fn join_lines(&mut self, first: usize, last: usize, spaces: bool) {
        let mut cursor = self.cursor;
        for _ in first..last {
            let end = self.line_end(first);
            let next = first + 1;
            let ns = self.doc.line_start(next);
            if !spaces {
                self.doc.remove(end, ns);
                cursor = end;
                continue;
            }
            let indent = self.indent_of(next).chars().count();
            let rest_empty = self.doc.line_len(next) == indent;
            let next_char = self.doc.char_at(ns + indent);
            let prev_char = if end > self.doc.line_start(first) {
                self.doc.char_at(end - 1)
            } else {
                None
            };
            let sep =
                if rest_empty || prev_char.is_none() || matches!(prev_char, Some(' ' | '\t')) || next_char == Some(')')
                {
                    ""
                } else if self.opts.joinspaces && matches!(prev_char, Some('.' | '!' | '?')) {
                    "  "
                } else {
                    " "
                };
            self.doc.replace(end, ns + indent, sep);
            cursor = end;
        }
        self.set_cursor(cursor);
    }

    // ---- Visual mode -----------------------------------------------------------

    pub(crate) fn visual_region(&self, kind: VisualKind) -> Region {
        self.region_between(kind, self.anchor, self.cursor, self.want_col)
    }

    /// What is selected from `anchor` to `cursor`, whose remembered column is `want_col`.
    pub(crate) fn region_between(&self, kind: VisualKind, anchor: usize, cursor: usize, want_col: usize) -> Region {
        let (a, b) = (anchor.min(cursor), anchor.max(cursor));
        match kind {
            VisualKind::Char => {
                let mut e = (b + 1).min(self.doc.text.len_chars());
                if want_col == usize::MAX && self.doc.line_of(b) < self.last_line() {
                    e = self.line_end(self.doc.line_of(b)) + 1;
                }
                Region::Chars(a, e)
            }
            VisualKind::Line => Region::Lines(self.doc.line_of(a), self.doc.line_of(b)),
            VisualKind::Block => {
                let (la, lc) = (self.doc.line_of(anchor), self.doc.line_of(cursor));
                let va = self.display_col(la, self.col_of(anchor));
                // On a line shorter than the remembered column, the block still
                // reaches that column.
                let (vc, vc_end) = if want_col != usize::MAX && want_col >= self.display_end(cursor) {
                    (want_col, want_col + 1)
                } else {
                    (self.display_col(lc, self.col_of(cursor)), self.display_end(cursor))
                };
                let left = va.min(vc);
                let right = self.display_end(anchor).max(vc_end);
                Region::Block {
                    first: la.min(lc),
                    last: la.max(lc),
                    left,
                    right,
                    to_end: want_col == usize::MAX,
                }
            }
        }
    }

    fn visual_span(&self, kind: VisualKind) -> VisualSpan {
        let region = self.visual_region(kind);
        match region {
            Region::Chars(s, e) => {
                let lines = self.doc.line_of(e.saturating_sub(1).max(s)) - self.doc.line_of(s) + 1;
                let cols = if lines == 1 {
                    e - s
                } else {
                    self.col_of(e.saturating_sub(1)) + 1
                };
                VisualSpan {
                    kind,
                    lines,
                    cols,
                    to_end: self.want_col == usize::MAX,
                }
            }
            Region::Lines(a, b) => VisualSpan {
                kind,
                lines: b - a + 1,
                cols: 0,
                to_end: false,
            },
            Region::Block {
                first,
                last,
                left,
                right,
                to_end,
            } => VisualSpan {
                kind,
                lines: last - first + 1,
                cols: right - left,
                to_end,
            },
        }
    }

    /// Selects a region the size of `span` from the cursor, to repeat a Visual operator.
    pub(crate) fn select_span(&mut self, span: VisualSpan) {
        let line = self.line();
        let last = self.last_line();
        let end_line = (line + span.lines.saturating_sub(1)).min(last);
        self.anchor = self.cursor;
        match span.kind {
            VisualKind::Char if span.lines == 1 => {
                let end = (self.cursor + span.cols.saturating_sub(1))
                    .min(self.line_end(line).saturating_sub(1).max(self.cursor));
                self.cursor = end;
            }
            VisualKind::Char => {
                let ls = self.doc.line_start(end_line);
                self.cursor = ls
                    + span
                        .cols
                        .saturating_sub(1)
                        .min(self.doc.line_len(end_line).saturating_sub(1));
            }
            VisualKind::Line => self.cursor = self.doc.line_start(end_line),
            VisualKind::Block => {
                let vc = self.display_col(line, self.col()) + span.cols.saturating_sub(1);
                let len = self.doc.line_len(end_line);
                let c = self.col_for_display(end_line, vc, len.saturating_sub(1));
                self.cursor = self.doc.line_start(end_line) + c;
            }
        }
        if span.to_end {
            self.want_col = usize::MAX;
        }
        self.mode = Mode::Visual(span.kind);
    }

    pub(crate) fn exit_visual(&mut self, kind: VisualKind) {
        let (a, b) = if self.anchor <= self.cursor {
            (self.anchor, self.cursor)
        } else {
            (self.cursor, self.anchor)
        };
        let (a, b) = if kind == VisualKind::Line {
            (
                self.doc.line_start(self.doc.line_of(a)),
                self.line_end(self.doc.line_of(b)),
            )
        } else {
            (a, b)
        };
        self.doc.marks.insert('<', a);
        self.doc.marks.insert('>', b);
        self.last_visual = Some((kind, self.anchor, self.cursor, self.want_col == usize::MAX));
        self.mode = Mode::Normal;
    }

    pub(crate) fn reselect_visual(&mut self) {
        let Some((kind, anchor, cursor, to_end)) = self.last_visual else {
            return self.fail();
        };
        let max = self.doc.text.len_chars().saturating_sub(1);
        if let Mode::Visual(k) = self.mode {
            self.last_visual = Some((k, self.anchor, self.cursor, self.want_col == usize::MAX));
        }
        self.anchor = anchor.min(max);
        self.mode = Mode::Visual(kind);
        self.set_cursor(cursor.min(max));
        if to_end {
            self.want_col = usize::MAX;
        }
    }

    pub(crate) fn run_visual(&mut self, cmd: Cmd, kind: VisualKind) {
        let count = cmd.count1();
        let reg = cmd.register;
        self.doc.begin(self.cursor);
        let span = self.visual_span(kind);
        let region = self.visual_region(kind);
        let mut change = true;
        match &cmd.act {
            Act::Move(m) => {
                change = false;
                match self.eval_motion(m, cmd.count, None) {
                    Some(d) => self.move_by(d),
                    None => self.fail(),
                }
            }
            Act::Escape => {
                change = false;
                self.exit_visual(kind);
            }
            Act::VisualCopy => {
                change = false;
                let text = self.region_register(region);
                self.regs.yank(Some('+'), text);
                self.exit_visual(kind);
                self.info("copied");
            }
            Act::Visual(k) => {
                change = false;
                if *k == kind {
                    self.exit_visual(kind);
                } else {
                    self.mode = Mode::Visual(*k);
                }
            }
            Act::ReselectVisual => {
                change = false;
                self.reselect_visual();
            }
            Act::VisualSwap { block_corner } => {
                change = false;
                if *block_corner && kind == VisualKind::Block {
                    let (la, lc) = (self.doc.line_of(self.anchor), self.line());
                    let va = self.display_col(la, self.col_of(self.anchor));
                    let vc = self.display_col(lc, self.col());
                    let ca = self.col_for_display(la, vc, self.max_col(la));
                    let cc = self.col_for_display(lc, va, self.max_col(lc));
                    self.anchor = self.doc.line_start(la) + ca;
                    self.set_cursor(self.doc.line_start(lc) + cc);
                } else {
                    std::mem::swap(&mut self.anchor, &mut self.cursor);
                    self.want_col = self.cursor_display_col();
                }
            }
            Act::VisualObject(obj) => {
                change = false;
                // A fresh selection takes the object; a bigger one grows past the cursor.
                let from = if self.cursor > self.anchor {
                    self.cursor + 1
                } else {
                    self.cursor
                };
                match self.select_object(from.min(self.doc.text.len_chars().saturating_sub(1)), *obj, count) {
                    Some(r) if r.end > r.start => {
                        if self.cursor == self.anchor || self.anchor > r.start {
                            self.anchor = r.start;
                        }
                        if r.linewise && kind == VisualKind::Char {
                            self.mode = Mode::Visual(VisualKind::Line);
                        }
                        let end = if r.linewise {
                            self.doc.line_start(self.doc.line_of(r.end))
                        } else {
                            r.end - 1
                        };
                        self.cursor = end;
                        self.want_col = self.cursor_display_col();
                    }
                    _ => self.fail(),
                }
            }
            Act::CommandLine => {
                self.exit_visual(kind);
                self.open_cmdline(':', "'<,'>".into(), None, None);
                return;
            }
            Act::SearchPrompt(forward) => {
                self.open_cmdline(if *forward { '/' } else { '?' }, String::new(), None, Some(kind));
                return;
            }
            Act::HalfPage { down } => {
                change = false;
                self.scroll_half(*down, cmd.count);
            }
            Act::Scroll(to, fnb) => {
                change = false;
                self.scroll_to(*to, cmd.count, *fnb);
            }
            Act::SelectMatch { forward } => {
                change = false;
                match self.search_match(*forward, true) {
                    Some((s, e)) => self.set_cursor(if *forward { e.max(s + 1) - 1 } else { s }),
                    None => self.fail(),
                }
            }
            Act::ScrollLines { down } => {
                change = false;
                self.scroll_lines(*down, count);
            }
            Act::Increment { subtract, progressive } => {
                self.exit_visual(kind);
                self.increment_region(region, kind, count, *subtract, *progressive);
            }
            Act::VisualOperate(op) => {
                let amount = if matches!(op, Op::Indent | Op::Outdent) {
                    count
                } else {
                    1
                };
                let region = match (op, region) {
                    (
                        Op::Indent | Op::Outdent | Op::Reindent | Op::Format | Op::Comment,
                        Region::Block { first, last, .. },
                    ) => Region::Lines(first, last),
                    (_, r) => r,
                };
                change = *op != Op::Yank;
                self.exit_visual(kind);
                self.apply_op(*op, region, reg, amount, false, Some(span));
                if *op == Op::Yank {
                    let first = self.visual_first();
                    self.set_cursor(first);
                }
            }
            Act::VisualDeleteLines | Act::VisualYankLines | Act::VisualChangeLines => {
                let op = match cmd.act {
                    Act::VisualDeleteLines => Op::Delete,
                    Act::VisualYankLines => Op::Yank,
                    _ => Op::Change,
                };
                change = op != Op::Yank;
                self.exit_visual(kind);
                // In a block, `D` and `C` work to the end of each line; elsewhere on whole lines.
                let region = match region {
                    Region::Block {
                        first,
                        last,
                        left,
                        right,
                        ..
                    } if op != Op::Yank => Region::Block {
                        first,
                        last,
                        left,
                        right,
                        to_end: true,
                    },
                    Region::Block { first, last, .. } => Region::Lines(first, last),
                    Region::Chars(s, e) => {
                        Region::Lines(self.doc.line_of(s), self.doc.line_of(e.saturating_sub(1).max(s)))
                    }
                    r => r,
                };
                self.apply_op(op, region, reg, 1, false, Some(span));
            }
            Act::VisualWrap(around) => {
                self.exit_visual(kind);
                self.wrap_region(region, around);
            }
            Act::VisualReplace(c) => {
                self.exit_visual(kind);
                let c = *c;
                let ranges: Vec<(usize, usize)> = match region {
                    Region::Chars(s, e) => vec![(s, e)],
                    Region::Lines(a, b) => vec![(self.doc.line_start(a), self.line_end(b))],
                    Region::Block { first, last, .. } => (first..=last)
                        .map(|l| self.block_cols(l, region))
                        .map(|(s, e, _)| (s, e))
                        .collect(),
                };
                for (s, e) in ranges {
                    let old = self.doc.text.slice(s..e).to_string();
                    let new: String = old.chars().map(|ch| if ch == '\n' { ch } else { c }).collect();
                    self.doc.replace(s, e, &new);
                }
                let first = self.visual_first_of(region);
                self.set_cursor(first);
            }
            Act::VisualJoin { spaces } => {
                self.exit_visual(kind);
                let (a, b) = match region {
                    Region::Chars(s, e) => (self.doc.line_of(s), self.doc.line_of(e.saturating_sub(1).max(s))),
                    Region::Lines(a, b) | Region::Block { first: a, last: b, .. } => (a, b),
                };
                let b = if b == a { (a + 1).min(self.last_line()) } else { b };
                if a == b {
                    self.fail();
                } else {
                    self.join_lines(a, b, *spaces);
                }
            }
            Act::VisualPut { keep_register } => {
                self.exit_visual(kind);
                let name = reg.unwrap_or('"');
                let Some(put) = self.regs.get(name) else {
                    self.error(format!("E353: Nothing in register {name}"));
                    return;
                };
                let removed = self.region_register(region);
                match region {
                    Region::Lines(a, b) => {
                        let s = self.doc.line_start(a);
                        let e = self.line_end(b);
                        let text = vec![put.text.as_str(); count].join("\n");
                        self.doc.replace(s, e, &text);
                        self.goto_first_non_blank(a);
                    }
                    Region::Chars(s, e) if put.kind == RegKind::Line => {
                        let text = vec![put.text.as_str(); count].join("\n");
                        self.doc.replace(s, e, &format!("\n{text}\n"));
                        self.goto_first_non_blank(self.doc.line_of(s) + 1);
                    }
                    Region::Chars(s, e) => {
                        self.doc.remove(s, e);
                        self.set_cursor(s);
                        self.put_register(&put, true, count, false);
                    }
                    Region::Block { .. } => {
                        self.delete_region(region);
                        self.put_register(&put, true, count, false);
                    }
                }
                if !keep_register {
                    self.regs.delete(None, removed, false);
                }
            }
            Act::VisualInsert { append } => {
                self.exit_visual(kind);
                match region {
                    Region::Block {
                        first,
                        last,
                        left,
                        right,
                        to_end,
                    } => {
                        let vcol = if *append { right } else { left };
                        let pos = if *append && to_end {
                            self.line_end(first)
                        } else {
                            let len = self.doc.line_len(first);
                            let w = self.display_col(first, len);
                            if w < vcol {
                                let pad = " ".repeat(vcol - w);
                                let e = self.line_end(first);
                                self.doc.insert(e, &pad);
                            }
                            let len = self.doc.line_len(first);
                            self.doc.line_start(first) + self.col_for_display(first, vcol, len)
                        };
                        let kind = InsertKind::Block {
                            first,
                            last,
                            vcol,
                            to_end: *append && to_end,
                            append: *append,
                            home: left,
                        };
                        self.begin_insert(pos, None, 1, kind);
                        return;
                    }
                    Region::Chars(s, e) => {
                        let pos = if *append { e } else { s };
                        self.begin_insert(pos, None, 1, InsertKind::Plain);
                    }
                    Region::Lines(a, b) => {
                        let pos = if *append {
                            self.line_end(b)
                        } else {
                            self.doc.line_start(a)
                        };
                        self.begin_insert(pos, None, 1, InsertKind::Plain);
                    }
                }
                return;
            }
            _ => change = false,
        }
        let entered_insert = matches!(self.mode, Mode::Insert | Mode::Replace);
        if !entered_insert {
            self.doc.commit();
            if change && !self.failed && !self.repeating {
                self.dot = Some(Repeat {
                    cmd: cmd.clone(),
                    insert: None,
                    visual: Some(span),
                });
            }
        } else if let Some(s) = &mut self.insert {
            if s.cmd.is_none() && !matches!(s.kind, InsertKind::Block { .. }) {
                s.cmd = Some(cmd.clone());
                s.visual = Some(span);
            } else if s.cmd.is_none() {
                s.visual = Some(span);
            }
            if matches!(cmd.act, Act::VisualOperate(Op::Change) | Act::VisualChangeLines) {
                s.cmd = Some(cmd.clone());
                s.visual = Some(span);
            }
        }
    }

    fn visual_first(&self) -> usize {
        let (kind, anchor, cursor, _) = self
            .last_visual
            .unwrap_or((VisualKind::Char, self.cursor, self.cursor, false));
        let a = anchor.min(cursor);
        if kind == VisualKind::Line {
            self.doc.line_start(self.doc.line_of(a))
        } else {
            a
        }
    }

    fn visual_first_of(&self, r: Region) -> usize {
        match r {
            Region::Chars(s, _) => s,
            Region::Lines(a, _) => self.doc.line_start(a),
            Region::Block { first, left, .. } => {
                self.doc.line_start(first) + self.col_for_display(first, left, self.doc.line_len(first))
            }
        }
    }
}

fn class_of(c: char, big: bool) -> u8 {
    if c.is_whitespace() {
        0
    } else if big || crate::regex::is_word_char(c) {
        2
    } else {
        1
    }
}

/// `line` without its comment marks and the space inside each, or `None` when
/// it isn't commented. Doc comments (`///`, `//!`, `---`) are text here, so
/// commenting code out and back leaves them as they were.
fn comment_body(line: &str, open: &str, close: &str) -> Option<String> {
    let start = line.len() - line.trim_start().len();
    let rest = line[start..].strip_prefix(open)?;
    if close.is_empty() && open.len() > 1 {
        let last = open.chars().last();
        if rest.starts_with('!') || rest.chars().next() == last {
            return None;
        }
    }
    let rest = rest.strip_prefix(' ').unwrap_or(rest);
    let rest = if close.is_empty() {
        rest
    } else {
        let body = rest.trim_end().strip_suffix(close)?;
        body.strip_suffix(' ').unwrap_or(body)
    };
    Some(format!("{}{rest}", &line[..start]))
}

pub(crate) fn toggle_case(c: char) -> String {
    if c.is_lowercase() {
        c.to_uppercase().collect()
    } else if c.is_uppercase() {
        c.to_lowercase().collect()
    } else {
        c.into()
    }
}

fn rot13(c: char) -> char {
    match c {
        'a'..='z' => (((c as u8 - b'a') + 13) % 26 + b'a') as char,
        'A'..='Z' => (((c as u8 - b'A') + 13) % 26 + b'A') as char,
        c => c,
    }
}
