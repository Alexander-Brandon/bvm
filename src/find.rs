//! `/`, `?`, `n` and `N`: the next match in the file, fast enough to look for on every key
//! in a file of hundreds of megabytes.
//!
//! Only lines with the text that every match has are tried ([`crate::scan`]). A search that
//! is being typed goes on from what the key before found out, and one that takes long is
//! done a slice at a time, so that a key never waits for it.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ropey::RopeSlice;

use crate::editor::{Editor, Message, Mode};
use crate::regex::Regex;
use crate::scan::{Literal, Scan};

/// How long a search goes on before what was typed is drawn and new keys are read.
const SLICE: Duration = Duration::from_millis(25);
/// Bytes between two looks at whether to stop.
const EVERY: usize = 256 << 10;

/// Keys that were read but not handled yet. The input thread adds them, the main loop
/// takes them off, and a search that is running looks.
pub struct Waiting {
    keys: AtomicUsize,
    /// Those of them that stop any search: Esc and `Ctrl-c`.
    stops: AtomicUsize,
    every: usize,
}

impl Default for Waiting {
    fn default() -> Self {
        Waiting::looking_every(EVERY)
    }
}

impl Waiting {
    /// With a look after `bytes`, for tests.
    pub fn looking_every(bytes: usize) -> Waiting {
        Waiting {
            keys: AtomicUsize::new(0),
            stops: AtomicUsize::new(0),
            every: bytes,
        }
    }

    pub fn arrived(&self, stops: bool) {
        self.stops.fetch_add(usize::from(stops), Ordering::Relaxed);
        self.keys.fetch_add(1, Ordering::Relaxed);
    }

    pub fn taken(&self, stops: bool) {
        self.stops.fetch_sub(usize::from(stops), Ordering::Relaxed);
        self.keys.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Where a search goes from the match it finds: what is typed after a second `/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offset {
    /// `e`, `e+1`: chars from the end of the match.
    End(isize),
    /// `s+1`, `b-1`: chars from its start.
    Start(isize),
    /// `+1`, `-2`: lines from the one it is on.
    Lines(isize),
}

/// Splits what was typed after `/` (or `?`, which `sign` is) into the pattern and where to
/// go from the match. Only what can be nothing else counts: `/usr/bin` has no offset.
pub(crate) fn split_offset(typed: &str, sign: char) -> (&str, Option<Offset>) {
    let Some((pattern, rest)) = typed.rsplit_once(sign) else {
        return (typed, None);
    };
    if pattern.chars().rev().take_while(|c| *c == '\\').count() % 2 == 1 {
        return (typed, None);
    }
    let number = |s: &str| {
        let (sign, digits) = match (s.strip_prefix('+'), s.strip_prefix('-')) {
            (Some(d), _) => (1, d),
            (_, Some(d)) => (-1, d),
            _ => return None,
        };
        if digits.is_empty() {
            return Some(sign);
        }
        let plain = digits.bytes().all(|b| b.is_ascii_digit());
        digits.parse::<isize>().ok().filter(|_| plain).map(|n| sign * n)
    };
    let offset = match rest.strip_prefix(['e', 's', 'b']) {
        Some("") if rest == "e" => Some(Offset::End(0)),
        Some(n) if rest.starts_with('e') => number(n).map(Offset::End),
        Some(n) => number(n).map(Offset::Start),
        None => number(rest).map(Offset::Lines),
    };
    match offset {
        Some(_) => (pattern, offset),
        None => (typed, None),
    }
}

/// The offset of the last search, for `n` and `N`.
#[derive(Debug, Clone)]
pub(crate) struct LastOffset {
    /// It is for searches with this pattern only.
    pub(crate) pattern: String,
    pub(crate) offset: Offset,
    /// The document, its version, where the cursor went and the match it went there for:
    /// from there the next search starts at the match.
    landed: Option<(u64, u64, usize, usize)>,
}

/// The matches of the last search in the whole file, counted a slice at a time.
#[derive(Debug)]
pub(crate) struct Tally {
    pattern: String,
    options: [bool; 3],
    doc: u64,
    version: u64,
    /// Those found so far, in order.
    found: Vec<(usize, usize)>,
    /// The line to go on from; `None` at the end.
    next: Option<usize>,
}

impl Tally {
    /// More than these are not counted.
    const MOST: usize = 100_000;
    /// How long to count before keys and the screen get their turn.
    const SLICE: Duration = Duration::from_millis(8);

    /// `3 of 120`, or `120 matches` when the cursor is on none.
    fn shown(&self, cursor: usize) -> String {
        let n = self.found.len();
        let more = if self.next.is_some() || n >= Tally::MOST {
            "+"
        } else {
            ""
        };
        let before = self.found.partition_point(|m| m.0 <= cursor);
        let on = before.checked_sub(1).map(|i| self.found[i]);
        match on.filter(|m| cursor < m.1.max(m.0 + 1)) {
            Some(_) => format!("{before} of {n}{more}"),
            None if n == 1 && more.is_empty() => "1 match".to_string(),
            None => format!("{n}{more} matches"),
        }
    }
}

/// What a search depends on besides the text typed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Place {
    doc: u64,
    version: u64,
    from: usize,
    forward: bool,
    smart: bool,
    ignorecase: bool,
    smartcase: bool,
    foldaccents: bool,
    wrapscan: bool,
}

/// What is known about the search being typed.
#[derive(Debug, Default)]
pub(crate) struct Typed {
    place: Option<Place>,
    /// For each text searched for, how many lines on from the cursor's there is no
    /// match before: where to go on. The cursor's own line is looked at each time.
    reached: Vec<(String, usize)>,
    /// Stopped for a key or a frame; [`Editor::on_timeout`] goes on.
    pub(crate) paused: bool,
}

/// Text that stands for itself, so what doesn't have it doesn't have a longer one either.
fn is_plain(pattern: &str) -> bool {
    !pattern.contains(['\\', '.', '*', '[', ']', '^', '$', '~', '/', '?'])
}

impl Typed {
    fn start_of(&self, place: &Place, pattern: &str) -> usize {
        if self.place.as_ref() != Some(place) {
            return 1;
        }
        // A space at the end is one: with a word after it, it can be a line break.
        let known = |text: &str| {
            text == pattern || is_plain(pattern) && is_plain(text) && pattern.starts_with(text) && !text.ends_with(' ')
        };
        let steps = self.reached.iter().filter(|(text, _)| known(text)).map(|r| r.1);
        steps.max().unwrap_or(1)
    }

    fn keep(&mut self, place: Place, pattern: &str, step: usize) {
        if self.place.as_ref() != Some(&place) {
            self.reached.clear();
            self.place = Some(place);
        }
        match self.reached.iter_mut().find(|(text, _)| text == pattern) {
            Some(r) => r.1 = step,
            None => self.reached.push((pattern.to_string(), step)),
        }
    }
}

/// Decides when a search has to stop.
struct Stop {
    waiting: Option<Arc<Waiting>>,
    typing: bool,
    until: Instant,
    /// Bytes since the last look.
    bytes: usize,
}

#[derive(PartialEq)]
enum Why {
    /// To go on later; only while typing.
    Pause,
    Cancel,
}

impl Stop {
    /// Whether the time is up or a key is waiting; never in tests, unless they say so.
    fn is_due(&self) -> bool {
        let keys = self.waiting.as_ref().map(|w| w.keys.load(Ordering::Relaxed));
        keys.is_some_and(|k| k > 0 || Instant::now() >= self.until)
    }

    /// Whether to stop, `bytes` further on. `on` says that there is progress to keep:
    /// without it a search would start at the same place again and again.
    fn now(&mut self, bytes: usize, on: bool) -> Option<Why> {
        // In tests nothing stops a search, unless they say so.
        let w = self.waiting.as_ref()?;
        self.bytes += bytes;
        if self.bytes < w.every {
            return None;
        }
        if self.typing {
            if on && self.is_due() {
                return Some(Why::Pause);
            }
        } else if w.stops.load(Ordering::Relaxed) > 0 {
            return Some(Why::Cancel);
        }
        self.bytes = 0;
        None
    }
}

/// How looking through some lines ended.
enum Lines {
    /// The line, and the match's columns in it.
    Found(usize, (usize, usize)),
    Nothing,
    /// The line to go on from.
    Paused(usize),
    Cancelled,
}

/// A match, as positions.
struct Hit {
    start: usize,
    end: usize,
    /// It is past the end of the file, or its start.
    wrapped: bool,
}

/// Length of a line in chars, without its newline.
fn len_of(chars: &[char]) -> usize {
    chars.len() - usize::from(chars.last() == Some(&'\n'))
}

/// Where the last match on a line can start.
fn last_start(re: &Regex, chars: &[char], limit: usize) -> usize {
    if re.breaks() > 0 { limit } else { chars.len() }
}

fn read(line: RopeSlice, chars: &mut Vec<char>) {
    for chunk in line.chunks() {
        chars.extend(chunk.chars());
    }
}

/// The first match on a line, or the last one. The line is up to `limit`; for a pattern
/// that needs them, the next ones follow in `chars`.
fn on_line(re: &Regex, chars: &[char], limit: usize, forward: bool) -> Result<Option<(usize, usize)>, String> {
    let to = last_start(re, chars, limit);
    let hit = if forward {
        re.find_to(chars, to).map(|m| (m.start, m.end)).filter(|m| m.0 <= limit)
    } else {
        re.find_all_to(chars, to).into_iter().rev().find(|m| m.0 <= limit)
    };
    re.finished()?;
    Ok(hit)
}

impl Editor {
    /// Lets a search stop for keys, which `waiting` counts.
    pub fn set_waiting(&mut self, waiting: Arc<Waiting>) {
        self.waiting = Some(waiting);
    }

    /// Reads line `l` into `chars`, and those after it that a match can go on in. Returns
    /// the length of the line, without its newline.
    fn read_lines(&self, re: &Regex, l: usize, chars: &mut Vec<char>) -> usize {
        self.read_on(re, l, self.doc.text.line(l), chars)
    }

    /// The same with the `line` at hand.
    fn read_on(&self, re: &Regex, l: usize, line: RopeSlice, chars: &mut Vec<char>) -> usize {
        chars.clear();
        read(line, chars);
        let limit = len_of(chars);
        if re.breaks() == 0 {
            return limit;
        }
        for l in l + 1..self.doc.len_lines().min(l + 1 + re.breaks()) {
            read(self.doc.text.line(l), chars);
        }
        limit
    }

    /// Every match that starts on line `l`, as positions.
    fn matches_from(&self, re: &Regex, l: usize) -> Vec<(usize, usize)> {
        let mut chars = Vec::new();
        let limit = self.read_lines(re, l, &mut chars);
        let ls = self.doc.line_start(l);
        let mut found = re.find_all_to(&chars, last_start(re, &chars, limit));
        found.iter_mut().for_each(|m| *m = (ls + m.0, ls + m.1));
        found
    }

    /// The matches on line `l`, as positions, with those from the lines before that go on
    /// in it.
    pub(crate) fn matches_on(&self, re: &Regex, l: usize) -> Vec<(usize, usize)> {
        let ls = self.doc.line_start(l);
        let mut found = Vec::new();
        for before in l.saturating_sub(re.breaks())..l {
            found.extend(self.matches_from(re, before).into_iter().filter(|m| m.1 > ls));
        }
        found.extend(self.matches_from(re, l));
        found
    }

    /// Whether there is more to count, for the main loop.
    pub(crate) fn is_counting(&self) -> bool {
        let t = self.tally.as_ref().filter(|t| t.next.is_some());
        t.is_some_and(|t| self.hl_search && (t.doc, t.version) == (self.doc.id, self.doc.version))
    }

    /// Starts to count the matches of `pattern`, unless that is done.
    pub(crate) fn count_matches(&mut self, pattern: &str) {
        let options = [self.opts.ignorecase, self.opts.smartcase, self.opts.foldaccents];
        let (doc, version) = (self.doc.id, self.doc.version);
        let same = |t: &Tally| t.pattern == pattern && t.options == options && (t.doc, t.version) == (doc, version);
        if !self.tally.as_ref().is_some_and(same) {
            self.tally = Some(Tally {
                pattern: pattern.to_string(),
                options,
                doc,
                version,
                found: Vec::new(),
                next: Some(0),
            });
        }
    }

    /// Counts for a while, or until a key comes.
    pub(crate) fn go_on_counting(&mut self) {
        if !self.is_counting() {
            return;
        }
        let Some(mut t) = self.tally.take() else { return };
        // Without it when the pattern takes too much work.
        if self.count_on(&mut t).is_ok() {
            self.tally = Some(t);
        }
    }

    fn count_on(&self, t: &mut Tally) -> Result<(), String> {
        let re = self.compile(&t.pattern, true)?.quick();
        let last = self.doc.len_lines() - 1;
        let mut stop = Stop {
            waiting: self.waiting.clone(),
            typing: true,
            until: Instant::now() + Tally::SLICE,
            bytes: 0,
        };
        let mut lines = 0;
        while let Some(l) = t.next {
            // Lines with matches take longer than their bytes say.
            lines += 1;
            if lines % 64 == 0 && stop.is_due() {
                return Ok(());
            }
            match self.look_through(&re, (l, last), true, &mut stop)? {
                Lines::Found(l, _) => {
                    let limit = self.doc.line_start(l) + self.doc.line_len(l);
                    let found = self.matches_from(&re, l).into_iter();
                    t.found.extend(found.filter(|m| m.0 <= limit));
                    re.finished()?;
                    t.next = Some(l + 1).filter(|l| *l <= last && t.found.len() < Tally::MOST);
                    t.found.truncate(Tally::MOST);
                }
                Lines::Paused(l) => {
                    t.next = Some(l);
                    return Ok(());
                }
                Lines::Nothing | Lines::Cancelled => t.next = None,
            }
        }
        Ok(())
    }

    /// How many matches the last search has, while they are marked, and which one the
    /// cursor is on.
    pub fn match_count(&self) -> Option<String> {
        let t = self.tally.as_ref().filter(|_| self.hl_search)?;
        let now = (t.doc, t.version) == (self.doc.id, self.doc.version);
        let last = self.search.as_ref().is_some_and(|s| s.0 == t.pattern);
        // Nothing yet for a search that found something: the first is still to come.
        (now && last && !t.found.is_empty()).then(|| t.shown(self.cursor))
    }

    /// Where the next search for `pattern` starts: the match that an offset led away from.
    pub(crate) fn search_from(&self, pattern: &str) -> usize {
        let last = self.last_offset.as_ref().filter(|o| o.pattern == pattern);
        match last.and_then(|o| o.landed) {
            Some((doc, version, at, from)) if (doc, version, at) == (self.doc.id, self.doc.version, self.cursor) => {
                from
            }
            _ => self.cursor,
        }
    }

    /// Where `offset` leads from a match, and keeps that for the next search. Only a move
    /// has a cursor that goes there.
    pub(crate) fn offset_from(&mut self, (start, end): (usize, usize), offset: Offset, pattern: &str) -> usize {
        let last = self.doc.text.len_chars().saturating_sub(1);
        let to = match offset {
            Offset::End(n) => end.max(start + 1).saturating_sub(1).saturating_add_signed(n).min(last),
            Offset::Start(n) => start.saturating_add_signed(n).min(last),
            Offset::Lines(n) => {
                let l = self.doc.line_of(start).saturating_add_signed(n);
                self.doc.line_start(l.min(self.last_line()))
            }
        };
        // The cursor can't be on a line's end in Normal mode.
        let (l, ls) = (self.doc.line_of(to), self.doc.line_start(self.doc.line_of(to)));
        let on = to.min(ls + self.doc.line_len(l).saturating_sub(1));
        self.last_offset = Some(LastOffset {
            pattern: pattern.to_string(),
            offset,
            landed: Some((self.doc.id, self.doc.version, on, start)),
        });
        to
    }

    /// The search being typed has more of the file to look through.
    pub fn search_paused(&self) -> bool {
        self.typed.paused
    }

    /// The `count`th match after (or before) `from`, as `(start, end)` positions. While
    /// the search is typed, `None` can also mean that it was [paused](Self::search_paused).
    pub(crate) fn find_match(
        &mut self,
        pattern: &str,
        forward: bool,
        from: usize,
        count: usize,
        smart: bool,
    ) -> Result<Option<(usize, usize)>, String> {
        // One rope chunk near the cursor is enough to spot repetitive input.
        let mut re = if self.doc.text.len_bytes() >= 256 * 1024 {
            let o = &self.opts;
            // At a chunk boundary, sample the side we are about to scan.
            let at = if forward {
                from
            } else {
                from.checked_sub(1).unwrap_or_else(|| self.doc.text.len_chars())
            };
            let sample = self.doc.text.chunk_at_char(at).0.as_bytes();
            Regex::for_sample(pattern, o.ignorecase, smart && o.smartcase, o.foldaccents, sample)?
        } else {
            self.compile(pattern, smart)?
        };
        let typing = matches!(self.mode, Mode::CmdLine { .. });
        if typing {
            re = re.quick();
        }
        let mut pos = from;
        let mut found = None;
        let mut wrapped = false;
        for _ in 0..count {
            let Some(hit) = self.next_match(&re, pattern, forward, pos, smart, typing)? else {
                return Ok(None);
            };
            wrapped |= hit.wrapped;
            pos = hit.start;
            found = Some((hit.start, hit.end));
        }
        if wrapped && !typing {
            self.message = Some(Message {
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

    /// The first match past `from`, all the way round to it again with 'wrapscan'.
    fn next_match(
        &mut self,
        re: &Regex,
        pattern: &str,
        forward: bool,
        from: usize,
        smart: bool,
        typing: bool,
    ) -> Result<Option<Hit>, String> {
        let lines = self.doc.len_lines();
        let own = self.doc.line_of(from);
        let own_start = self.doc.line_start(own);
        let col = from - own_start;

        // All matches on the line of `from`: it is both the first and the last looked at.
        let line = self.doc.text.line(own);
        let missing = |l: &Literal| re.breaks() == 0 && l.find(line, |_, _| false) == Scan::Nothing;
        let mut limit = 0;
        let mut on_own = Vec::new();
        if !re.literal().is_some_and(missing) {
            let mut chars = Vec::new();
            limit = self.read_lines(re, own, &mut chars);
            on_own = re.find_all_to(&chars, last_start(re, &chars, limit));
            re.finished()?;
        }
        let hit = |ls: usize, limit: usize, (s, e): (usize, usize), wrapped: bool| Hit {
            start: ls + s.min(limit),
            end: ls + e,
            wrapped,
        };
        let first = if forward {
            on_own.iter().find(|m| m.0 > col && m.0 <= limit)
        } else {
            on_own.iter().rev().find(|m| m.0 < col)
        };
        if let Some(m) = first {
            return Ok(Some(hit(own_start, limit, *m, false)));
        }

        let place = Place {
            doc: self.doc.id,
            version: self.doc.version,
            from,
            forward,
            smart,
            ignorecase: self.opts.ignorecase,
            smartcase: self.opts.smartcase,
            foldaccents: self.opts.foldaccents,
            wrapscan: self.opts.wrapscan,
        };
        let mut stop = Stop {
            waiting: self.waiting.clone(),
            typing,
            until: Instant::now() + SLICE,
            bytes: 0,
        };
        // The other lines are 1 to `lines - 1` steps away; those from `turn` on are past
        // the end of the file, or its start.
        let turn = if forward { lines - own } else { own + 1 };
        let mut step = self.typed.start_of(&place, pattern);
        while step < lines {
            let wrapped = step >= turn;
            if wrapped && !self.opts.wrapscan {
                step = lines;
                break;
            }
            let last = if wrapped { lines - 1 } else { turn - 1 };
            let at = |step: usize| {
                if forward {
                    (own + step) % lines
                } else {
                    (own + lines - step) % lines
                }
            };
            let (a, b) = (at(step), at(last));
            let result = self.look_through(re, (a.min(b), a.max(b)), forward, &mut stop)?;
            let steps_to = |l: usize| {
                if forward {
                    (l + lines - own) % lines
                } else {
                    (own + lines - l) % lines
                }
            };
            match result {
                Lines::Found(l, m) => {
                    if typing {
                        self.typed.keep(place, pattern, steps_to(l));
                    }
                    return Ok(Some(hit(self.doc.line_start(l), self.doc.line_len(l), m, wrapped)));
                }
                Lines::Nothing => step = last + 1,
                Lines::Paused(l) => {
                    self.typed.keep(place, pattern, steps_to(l));
                    self.typed.paused = true;
                    return Ok(None);
                }
                Lines::Cancelled => return Err("Search stopped".into()),
            }
        }
        if typing {
            self.typed.keep(place, pattern, step);
        }
        if !self.opts.wrapscan {
            return Ok(None);
        }
        let last = if forward {
            on_own.iter().find(|m| m.0 <= col)
        } else {
            on_own.iter().rev().find(|m| m.0 >= col && m.0 <= limit)
        };
        Ok(last.map(|m| hit(own_start, limit, *m, true)))
    }

    /// The first line from `top` to `bottom` with a match, or the last one going back.
    fn look_through(
        &self,
        re: &Regex,
        (mut top, mut bottom): (usize, usize),
        forward: bool,
        stop: &mut Stop,
    ) -> Result<Lines, String> {
        let text = &self.doc.text;
        let lines = self.doc.len_lines();
        let mut chars = Vec::new();
        let begin = if forward { top } else { bottom };
        let Some(literal) = re.literal() else {
            let mut each = text.lines_at(if forward { top } else { bottom + 1 });
            for i in 0..=bottom - top {
                let l = if forward { top + i } else { bottom - i };
                let Some(line) = (if forward { each.next() } else { each.prev() }) else {
                    break;
                };
                match stop.now(line.len_bytes() + 1, l != begin) {
                    Some(Why::Pause) => return Ok(Lines::Paused(l)),
                    Some(Why::Cancel) => return Ok(Lines::Cancelled),
                    None => {}
                }
                let limit = self.read_on(re, l, line, &mut chars);
                if let Some(m) = on_line(re, &chars, limit, forward)? {
                    return Ok(Lines::Found(l, m));
                }
            }
            return Ok(Lines::Nothing);
        };
        // A match can go on this many lines past the one it starts on.
        let more = re.breaks();
        // Where the line begun with is over, and so is what starts there.
        let edge = text.line_to_byte(if forward { (begin + 1 + more).min(lines) } else { begin });
        // Going back, the last line is tried before a scan, which has to go on past it then.
        let mut try_first = !forward && more > 0;
        // Lines to try without a scan before each: when those pass over nothing, as with
        // text that is on every line, they only take time.
        let (mut direct, mut wait) = (0, 0);
        loop {
            let l = if try_first {
                bottom
            } else if direct > 0 {
                direct -= 1;
                if forward { top } else { bottom }
            } else {
                let from = text.line_to_byte(top);
                let past = match (forward, more) {
                    (true, _) | (_, 0) => bottom + 1 + more,
                    _ => bottom + more,
                };
                let part = text.byte_slice(from..text.line_to_byte(past.min(lines)));
                let mut why = None;
                let mut asked = |at: usize, bytes: usize| {
                    let on = if forward { from + at >= edge } else { from + at < edge };
                    why = stop.now(bytes, on);
                    why.is_some()
                };
                let scan = if forward {
                    literal.find(part, &mut asked)
                } else {
                    literal.rfind(part, &mut asked)
                };
                match scan {
                    Scan::Nothing => return Ok(Lines::Nothing),
                    Scan::Stopped(_) if why == Some(Why::Cancel) => return Ok(Lines::Cancelled),
                    // Told to stop once it was all done.
                    Scan::Stopped(at) if at == if forward { part.len_bytes() } else { 0 } => {
                        return Ok(Lines::Nothing);
                    }
                    Scan::Stopped(at) => {
                        // What starts further up may not be over there.
                        let l = text.byte_to_line(from + at);
                        return Ok(Lines::Paused(if forward { l - more } else { l.min(bottom) }));
                    }
                    Scan::At(at) => {
                        let l = text.byte_to_line(from + at);
                        if l == if forward { top } else { bottom } && (forward || more == 0) {
                            wait = (wait * 2).clamp(8, 64);
                            direct = wait;
                        } else {
                            wait = 0;
                        }
                        l
                    }
                }
            };
            if forward && l > bottom {
                return Ok(Lines::Nothing);
            }
            if try_first || forward || more == 0 {
                let line = text.line(l);
                match stop.now(line.len_bytes(), l != begin) {
                    Some(Why::Pause) => return Ok(Lines::Paused(l)),
                    Some(Why::Cancel) => return Ok(Lines::Cancelled),
                    None => {}
                }
                let limit = self.read_on(re, l, line, &mut chars);
                if let Some(m) = on_line(re, &chars, limit, forward)? {
                    return Ok(Lines::Found(l, m));
                }
                if l == if forward { bottom } else { top } {
                    return Ok(Lines::Nothing);
                }
            }
            if forward {
                top = l + 1;
            } else if more == 0 {
                bottom = l - 1;
            } else if try_first {
                // Now for what is further up.
                try_first = false;
            } else {
                bottom = l.min(bottom - 1);
                try_first = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Document;

    /// The same search without any of the shortcuts: every line, one after the other.
    fn plainly(ed: &Editor, pattern: &str, forward: bool, from: usize, count: usize) -> Option<(usize, usize)> {
        let re = ed.compile(pattern, true).ok()?;
        let lines = ed.doc.len_lines();
        let mut pos = from;
        let mut found = None;
        for _ in 0..count {
            let own = ed.doc.line_of(pos);
            let col = pos - ed.doc.line_start(own);
            found = (0..=lines).find_map(|step| {
                let raw = if forward { own + step } else { own + lines - step };
                let l = raw % lines;
                let wrapped = if forward { raw >= lines } else { step > own };
                if wrapped && !ed.opts.wrapscan {
                    return None;
                }
                let mut chars = Vec::new();
                let limit = ed.read_lines(&re, l, &mut chars);
                let all = re.find_all_to(&chars, super::last_start(&re, &chars, limit));
                let fits = |m: &&(usize, usize)| match (step, forward) {
                    (0, true) => m.0 > col && m.0 <= limit,
                    (0, false) => m.0 < col,
                    (s, true) if s == lines => m.0 <= col,
                    (s, false) if s == lines => m.0 >= col && m.0 <= limit,
                    _ => m.0 <= limit,
                };
                let m = if forward {
                    all.iter().find(fits)
                } else {
                    all.iter().rev().find(fits)
                }?;
                let ls = ed.doc.line_start(l);
                Some((ls + m.0.min(limit), ls + m.1))
            });
            pos = found?.0;
        }
        found
    }

    struct Random(u64);

    impl Random {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 32) as usize % n
        }
    }

    fn settle(ed: &mut Editor) {
        for _ in 0..10_000 {
            if !ed.search_paused() {
                return;
            }
            assert!(ed.deadline().is_some());
            ed.on_timeout();
        }
        panic!("the search gets nowhere");
    }

    fn random_searches(stopping: bool, rounds: usize) {
        const CHARS: &[char] = &[
            'z', 'z', 'q', 'Z', 'k', 'K', '\u{212a}', 'é', 'ź', 'Ž', ' ', ' ', '\t', '\n', '\n',
        ];
        const KEYS: &[&str] = &[
            "z", "z", "q", "Z", "k", "é", " ", "z", "[xq]", ".", "z*", "^", "$", "\\|", "\\zs", "z z", " z", "\\n",
        ];
        let mut r = Random(0x9e37_79b9_7f4a_7c15 + stopping as u64);
        let (mut found, mut paused) = (0, 0);
        for round in 0..rounds {
            let mut ed = Editor::new(Document::empty());
            ed.regs.use_clipboard = false;
            if stopping {
                let waiting = Waiting::looking_every(1);
                // A key that is never taken: every look says to stop.
                waiting.arrived(false);
                ed.set_waiting(Arc::new(waiting));
            }
            ed.opts.ignorecase = r.below(3) > 0;
            ed.opts.smartcase = r.below(3) > 0;
            ed.opts.foldaccents = r.below(3) > 0;
            ed.opts.wrapscan = r.below(4) > 0;
            // Now and then enough for more than one chunk.
            let len = if round % 20 == 0 { 4_000 } else { r.below(60) };
            let rare = 1 + r.below(12);
            let text: String = (0..len)
                .map(|_| {
                    if r.below(rare) == 0 {
                        CHARS[r.below(CHARS.len())]
                    } else {
                        'x'
                    }
                })
                .collect();
            ed.doc.insert(0, &text);
            for _ in 0..4 {
                let last = ed.doc.text.len_chars();
                ed.set_cursor(r.below(last + 1));
                let from = ed.cursor;
                let forward = r.below(2) == 0;
                let count = 1 + r.below(3) / 2 * r.below(4);
                if count > 1 {
                    ed.type_keys(&count.to_string());
                }
                ed.type_keys(if forward { "/" } else { "?" });
                let mut typed: Vec<&str> = Vec::new();
                let mut history = String::new();
                for _ in 0..1 + r.below(6) {
                    if r.below(5) == 0 && typed.last().is_some_and(|k| k.chars().count() == 1) && typed.len() > 1 {
                        typed.pop();
                        ed.type_keys("<BS>");
                        history.push('<');
                    } else {
                        let key = KEYS[r.below(KEYS.len())];
                        typed.push(key);
                        history.push_str(key);
                        ed.type_keys(key);
                    }
                    // Sometimes the next key comes before the search is over.
                    if ed.search_paused() {
                        paused += 1;
                        if r.below(2) == 0 {
                            continue;
                        }
                        settle(&mut ed);
                    }
                    let pattern = typed.concat();
                    let want = plainly(&ed, &pattern, forward, from, 1);
                    assert_eq!(
                        ed.inc_match, want,
                        "{history:?} from {from}, forward {forward}: {text:?}"
                    );
                    found += usize::from(want.is_some());
                }
                let pattern = typed.concat();
                if let Ok(re) = ed.compile(&pattern, true) {
                    ed.hl_search = true;
                    ed.count_matches(&pattern);
                    while ed.is_counting() {
                        ed.go_on_counting();
                    }
                    let all: Vec<_> = (0..ed.doc.len_lines())
                        .flat_map(|l| {
                            let limit = ed.doc.line_start(l) + ed.doc.line_len(l);
                            ed.matches_from(&re, l).into_iter().filter(move |m| m.0 <= limit)
                        })
                        .collect();
                    assert_eq!(ed.tally.as_ref().unwrap().found, all, "{pattern:?} in {text:?}");
                }
                let same = |ed: &Editor, want: Option<(usize, usize)>, before: usize, what: &str| {
                    // The cursor can't be on a line's end in Normal mode.
                    let mut to = ed.doc.len_lines();
                    if let Some((s, _)) = want {
                        let l = ed.doc.line_of(s);
                        to =
                            ed.doc.line_start(l) + (s - ed.doc.line_start(l)).min(ed.doc.line_len(l).saturating_sub(1));
                    }
                    let to = if want.is_some() { to } else { before };
                    assert_eq!(
                        ed.cursor, to,
                        "{what} {pattern:?}, count {count}, from {before}: {text:?}"
                    );
                };
                let want = plainly(&ed, &pattern, forward, from, count);
                ed.type_keys("<CR>");
                same(&ed, want, from, "enter");
                if ed.search.is_none() {
                    continue;
                }
                for key in ["n", "N"] {
                    let before = ed.cursor;
                    let want = plainly(&ed, &pattern, forward == (key == "n"), before, 1);
                    ed.type_keys(key);
                    same(&ed, want, before, key);
                }
                let at = r.below(ed.doc.text.len_chars() + 1);
                ed.doc.insert(at, ["z", "\n", "qzz"][r.below(3)]);
            }
        }
        assert!(
            found > rounds && (paused > rounds / 2) == stopping,
            "{found} found, {paused} paused"
        );
    }

    #[test]
    fn same_as_every_line_in_turn() {
        random_searches(false, 1_500);
    }

    #[test]
    fn same_when_stopped_at_every_look() {
        random_searches(true, 800);
    }

    fn with(text: &str) -> Editor {
        let mut ed = Editor::new(Document::empty());
        ed.regs.use_clipboard = false;
        ed.doc.insert(0, text);
        ed.set_cursor(0);
        ed
    }

    #[test]
    fn sampled_search_finds_matches_beyond_the_sample() {
        let prefix = "example_function_input DEBUG\n".repeat(10_000);
        let mut ed = with(&format!("{prefix}EXAMPLE_FUNCTION_INPUS\nexample_function ÉRROR\n"));
        ed.opts.ignorecase = true;
        ed.opts.foldaccents = true;
        ed.type_keys("/example_function_inpus<CR>");
        assert_eq!(ed.cursor, prefix.len());
        ed.set_cursor(0);
        ed.type_keys("/example_function.*ERROR<CR>");
        assert_eq!(ed.cursor, prefix.len() + "EXAMPLE_FUNCTION_INPUS\n".len());
    }

    #[test]
    fn sampled_reverse_search_keeps_match_order_and_wraps() {
        let tail = "example_function_input DEBUG\n".repeat(10_000);
        let mut ed = with(&format!(
            "example_function ERROR\nEXAMPLE_FUNCTION_INPUS\nexample_function ÉRROR\n{tail}"
        ));
        ed.opts.ignorecase = true;
        ed.opts.foldaccents = true;
        ed.type_keys("G?example_function_inpus<CR>");
        assert_eq!(ed.line(), 1);
        ed.type_keys("G?example_function.*ERROR<CR>");
        assert_eq!(ed.line(), 2);
        ed.type_keys("n");
        assert_eq!(ed.line(), 0);
        ed.type_keys("n");
        assert_eq!(ed.line(), 2);
        ed.type_keys("N");
        assert_eq!(ed.line(), 0);
    }

    #[test]
    fn the_preview_minds_capitals() {
        let mut ed = with("a\nfoo\nFoo\n");
        (ed.opts.ignorecase, ed.opts.smartcase) = (true, true);
        ed.type_keys("/Foo");
        assert_eq!(ed.inc_match, Some((6, 9)));
        ed.type_keys("<CR>");
        assert_eq!(ed.cursor, 6);
    }

    #[test]
    fn esc_stops_a_search_and_the_cursor_stays() {
        let mut ed = with(&"line\n".repeat(20_000));
        ed.doc.insert(100_000, "zzqq");
        let waiting = Arc::new(Waiting::looking_every(1_000));
        ed.set_waiting(waiting.clone());
        ed.set_cursor(7);
        ed.type_keys("/zzqq<CR>");
        assert_eq!(ed.cursor, 100_000);
        ed.set_cursor(7);
        // Another key doesn't stop it; Esc does.
        waiting.arrived(false);
        ed.type_keys("n");
        assert_eq!(ed.cursor, 100_000);
        // From a new place: what the typing found out is no help here.
        ed.set_cursor(8);
        waiting.arrived(true);
        ed.type_keys("n");
        assert_eq!(ed.cursor, 8);
        assert_eq!(ed.message.as_ref().unwrap().text, "Search stopped");
        waiting.taken(true);
        ed.type_keys("n");
        assert_eq!(ed.cursor, 100_000);
    }
}
