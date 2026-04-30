//! Finding text in a big file fast: the text that every match of a pattern has (see
//! [`crate::regex::Regex::literal`]). Only the lines that have it need the pattern itself
//! tried on them.
//!
//! Forward byte-exact searches of four bytes or more reuse a memmem finder across chunks.
//! Other searches check 64 places at a time for the two bytes of the text
//! that are likely rarest, then a third where both are, and compares the rest only there.
//! What is the same text in other bytes (an accent, a curly quote, a line break for a
//! space) has a char outside ASCII or a line break in it, so it is looked for around those.

use std::sync::LazyLock;

use memchr::memmem::Finder;
use ropey::RopeSlice;

use crate::regex::{plain, same};

/// Places looked at in one go; the compiler turns each into a few vector instructions.
const BLOCK: usize = 64;
/// Bytes of the text that are used: any part of it will do.
const MOST: usize = 64;
/// Stands for a space that can be a line break, in the text given to [`Literal::new`].
pub(crate) const GAP: char = '\n';
/// The letters that have others with accents.
const WITH_ACCENTS: &str = "acdeghijklnorstuwyz";

/// For each char from [`Marks::FIRST`] on, the plain one it is like, or 0.
static LIKE: LazyLock<[u8; 6 * 64]> = LazyLock::new(|| {
    std::array::from_fn(|n| {
        let c = char::from_u32(Marks::FIRST + n as u32).unwrap_or_default();
        u8::try_from(plain(c)).ok().filter(u8::is_ascii).unwrap_or(0)
    })
});

/// A set of bytes.
#[derive(Debug, Clone, Copy, Default)]
struct Bytes([u64; 4]);

impl Bytes {
    fn add(&mut self, b: u8) {
        self.0[b as usize / 64] |= 1 << (b % 64);
    }

    fn has(&self, b: u8) -> bool {
        self.0[b as usize / 64] >> (b % 64) & 1 == 1
    }
}

/// Which chars count as the same.
#[derive(Debug, Clone, Copy)]
struct Same {
    ignore_case: bool,
    accents: bool,
}

/// Where the same text in other bytes can be.
#[derive(Debug, Clone, Default)]
struct Marks {
    /// The first bytes of the chars outside ASCII that can be in it.
    leads: Bytes,
    /// For a look at many at once: all of them are from the first to the second or one of
    /// the last two. `None` when there are none.
    around: Option<(u8, u8, [u8; 2])>,
    /// A bit for each char of two bytes from [`Marks::FIRST`] on: whether it can be in it.
    two: [u64; 6],
    /// With [`GAP`]s: for each byte, a bit for every one of them that it can be right before
    /// as a line break, and right after.
    gaps: Option<Box<[[u8; 256]; 2]>>,
    /// The letters before each: for a look at many at once.
    beside: Vec<[u8; 2]>,
}

/// One text to look for.
#[derive(Debug, Clone)]
struct Needle {
    /// Its chars, with [`GAP`]s.
    chars: Vec<char>,
    /// Its bytes, with spaces for those; in small letters to ignore case.
    text: Vec<u8>,
    forward: Option<Box<Finder<'static>>>,
    /// Where in `text` the bytes that are looked for first are, and what each can be.
    rare: [(usize, [u8; 2]); 3],
    marks: Option<Marks>,
}

/// Text to look for: any of a few.
#[derive(Debug, Clone)]
pub struct Literal {
    needles: Vec<Needle>,
    same: Same,
    /// The most bytes that a needle can have in a chunk without being all in it.
    edge: usize,
}

/// What a scan came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scan {
    /// Text that starts at this byte.
    At(usize),
    Nothing,
    /// Told to stop with everything before this byte looked at (after it, going back).
    Stopped(usize),
}

/// The text ended before it was clear whether it matches.
struct Ended;

/// Roughly how common a byte is in text and code: higher is more.
fn commonness(b: u8) -> u8 {
    const LETTERS: &[u8] = b"zqjxkvwybghfmpudclsnrioate";
    match b {
        b' ' => 60,
        b'a'..=b'z' => 20 + LETTERS.iter().position(|l| *l == b).unwrap_or(0) as u8,
        b'0' => 32,
        b'1' => 30,
        b'2'..=b'9' => 24,
        b'.' | b',' | b'-' | b'_' | b':' | b'/' | b'"' | b'=' | b'(' | b')' => 28,
        b'A'..=b'Z' => 15,
        0x80.. => 12,
        _ => 10,
    }
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

impl Needle {
    fn new(text: &str, how: Same) -> Option<Needle> {
        let mut size = 0;
        let mut chars: Vec<char> = text
            .chars()
            .take_while(|c| {
                size += c.len_utf8();
                size <= MOST
            })
            .collect();
        while chars.last() == Some(&GAP) {
            chars.pop();
        }
        if chars.is_empty() {
            return None;
        }
        let shown: String = chars.iter().map(|c| if *c == GAP { ' ' } else { *c }).collect();
        let mut text = shown.into_bytes();
        if how.ignore_case {
            text.make_ascii_lowercase();
        }
        let cases = |b: u8| [b, if how.ignore_case { b.to_ascii_uppercase() } else { b }];
        let mut order: Vec<usize> = (0..text.len()).collect();
        order.sort_by_key(|i| commonness(text[*i]));
        // Twice the same letter says less than two.
        let second = order.iter().copied().find(|i| text[*i] != text[order[0]]);
        let second = second.or(order.get(1).copied()).unwrap_or(order[0]);
        let third = order.iter().copied().find(|i| *i != order[0] && *i != second);
        let rare = [order[0], second, third.unwrap_or(second)].map(|i| (i, cases(text[i])));
        // The byte comparison folds only ASCII. Marks handles other equivalents separately.
        let forward = (text.len() >= 4 && (!how.ignore_case || !text.iter().any(u8::is_ascii_alphabetic)))
            .then(|| Box::new(Finder::new(&text).into_owned()));
        Some(Needle {
            forward,
            rare,
            text,
            marks: Marks::of(&chars, how),
            chars,
        })
    }

    /// Whether the text is at `start`.
    fn is_here(&self, hay: &[u8], start: usize, ignore_case: bool) -> bool {
        let here = &hay[start..start + self.text.len()];
        if ignore_case {
            here.eq_ignore_ascii_case(&self.text)
        } else {
            here == self.text
        }
    }

    /// The first place in `hay` with these very bytes (but for the case), or the last one.
    fn find_in(&self, hay: &[u8], last: bool, ignore_case: bool) -> Option<usize> {
        if !last {
            if let Some(finder) = &self.forward {
                return finder.find(hay);
            }
        }
        let places = (hay.len() + 1).checked_sub(self.text.len())?;
        let [(i, a), (j, b), _] = self.rare;
        let is = |p: usize| {
            (hay[p + i] == a[0] || hay[p + i] == a[1])
                && (hay[p + j] == b[0] || hay[p + j] == b[1])
                && self.is_here(hay, p, ignore_case)
        };
        if places < BLOCK {
            return if last {
                (0..places).rev().find(|p| is(*p))
            } else {
                (0..places).find(|p| is(*p))
            };
        }
        // The last block goes over some places again, to end where they do.
        let blocks = places.div_ceil(BLOCK);
        for n in 0..blocks {
            let start = if last {
                (places - BLOCK).saturating_sub(n * BLOCK)
            } else {
                (n * BLOCK).min(places - BLOCK)
            };
            if self.maybe(hay, start) {
                let mut block = start..start + BLOCK;
                let found = if last {
                    block.rev().find(|p| is(*p))
                } else {
                    block.find(|p| is(*p))
                };
                if found.is_some() {
                    return found;
                }
            }
        }
        None
    }

    /// Whether the rare bytes are where they should be for any of the places from `start`.
    fn maybe(&self, hay: &[u8], start: usize) -> bool {
        let [(i, a), (j, b), (k, c)] = self.rare;
        let from = |at: usize| hay[start + at..].first_chunk::<BLOCK>();
        let (Some(x), Some(y), Some(z)) = (from(i), from(j), from(k)) else {
            return true;
        };
        let mut hit = false;
        for n in 0..BLOCK {
            hit |= ((x[n] == a[0]) | (x[n] == a[1])) & ((y[n] == b[0]) | (y[n] == b[1]));
        }
        if !hit {
            return false;
        }
        hit = false;
        for n in 0..BLOCK {
            let two = ((x[n] == a[0]) | (x[n] == a[1])) & ((y[n] == b[0]) | (y[n] == b[1]));
            hit |= two & ((z[n] == c[0]) | (z[n] == c[1]));
        }
        hit
    }

    /// Goes along `want` and `text` side by side, both in either direction, and past blanks
    /// first with `skip`. Returns how many bytes of `text` that took if they match.
    fn walk<'a>(
        want: impl Iterator<Item = &'a char>,
        text: impl Iterator<Item = char>,
        skip: bool,
        how: Same,
    ) -> Result<Option<usize>, Ended> {
        let mut text = text.peekable();
        let mut size = 0;
        let mut skip = skip;
        for w in want {
            if *w == GAP {
                // One space, or a line break and the blanks around it.
                let mut blanks = 0;
                let mut tab = false;
                while let Some(c) = text.next_if(|c| is_blank(*c)) {
                    blanks += 1;
                    tab |= c == '\t';
                }
                size += blanks;
                match text.peek() {
                    None => return Err(Ended),
                    Some('\n') => {
                        text.next();
                        size += 1;
                        skip = true;
                    }
                    Some(_) if blanks == 1 && !tab => {}
                    Some(_) => return Ok(None),
                }
                continue;
            }
            while skip && text.next_if(|c| is_blank(*c)).is_some() {
                size += 1;
            }
            skip = false;
            match text.next() {
                None => return Err(Ended),
                Some(c) if same(*w, c, how.ignore_case, how.accents) => size += c.len_utf8(),
                Some(_) => return Ok(None),
            }
        }
        Ok(Some(size))
    }

    /// Where the text starts that has the char at byte `p` of `chunk`, the first such place
    /// or the last one. The chunk starts at byte `at` of `text`.
    fn around(&self, chunk: &str, p: usize, at: usize, text: RopeSlice, last: bool, how: Same) -> Option<usize> {
        let c = chunk[p..].chars().next()?;
        let next = p + c.len_utf8();
        let gap = c == GAP;
        let like = if how.accents { plain(c) } else { c };
        let mut best: Option<usize> = None;
        for (i, w) in self.chars.iter().enumerate() {
            let fits = match *w {
                GAP => gap,
                w => !gap && (same(w, like, how.ignore_case, false) || same(w, c, how.ignore_case, false)),
            };
            if !fits {
                continue;
            }
            let (before, after) = (|| self.chars[..i].iter().rev(), || self.chars[i + 1..].iter());
            // Most are ruled out by the bytes next to it.
            let bytes = chunk.as_bytes();
            let beside = |i: Option<usize>, b: Option<&u8>| match (i.and_then(|i| self.chars.get(i)), b) {
                (Some(&GAP), Some(b)) => matches!(b, b' ' | b'\t' | b'\n'),
                (Some(w), Some(b)) => *b >= 0x80 || w.eq_ignore_ascii_case(&char::from(*b)),
                _ => true,
            };
            let before_it = p.checked_sub(1).map(|p| &bytes[p]);
            if !(gap || beside(Some(i + 1), bytes.get(next)) && beside(i.checked_sub(1), before_it)) {
                continue;
            }
            // The chunk nearly always has all of it.
            let ahead = Needle::walk(after(), chunk[next..].chars(), gap, how).unwrap_or_else(|_| {
                let rest = text.byte_slice(at + next..);
                Needle::walk(after(), rest.chars(), gap, how).unwrap_or(None)
            });
            if ahead.is_none() {
                continue;
            }
            let back = Needle::walk(before(), chunk[..p].chars().rev(), gap, how).unwrap_or_else(|_| {
                let rest = text.byte_slice(..at + p);
                let back = rest.chars_at(rest.len_chars()).reversed();
                Needle::walk(before(), back, gap, how).unwrap_or(None)
            });
            if let Some(size) = back {
                let start = at + p - size;
                best = Some(best.map_or(start, |b| if last { b.max(start) } else { b.min(start) }));
            }
        }
        best
    }

    /// Like [`Needle::find_in`], for the text in other bytes, by the [`Marks`] in `part` of
    /// `chunk`. It can start before the chunk or end after it. Returns the place in `text`.
    fn find_marked(
        &self,
        chunk: &str,
        part: std::ops::Range<usize>,
        at: usize,
        text: RopeSlice,
        last: bool,
        how: Same,
    ) -> Option<usize> {
        let marks = self.marks.as_ref()?;
        let bytes = chunk.as_bytes();
        // Often there is nothing to look for in the whole of it.
        let ascii = bytes[part.clone()].iter().fold(0, |all, b| all | b) < 0x80;
        let accents = marks.around.is_some() && !ascii;
        if marks.beside.is_empty() && !accents {
            return None;
        }
        let mut best = None;
        let mut start = part.start;
        while start < part.end {
            let end = part.end.min(start + BLOCK);
            let mut hits = [0; BLOCK];
            let some = accents && marks.leads_in(&bytes[start..end], &mut hits);
            if marks.breaks_in(bytes, start, &mut hits) || some {
                for (n, word) in hits.chunks_exact(8).enumerate() {
                    let mut word = u64::from_le_bytes(word.try_into().unwrap_or_default());
                    while word != 0 {
                        let p = start + n * 8 + word.trailing_zeros() as usize / 8;
                        word &= word - 1;
                        if p >= end || !marks.may_be(bytes, p) {
                            continue;
                        }
                        if let Some(found) = self.around(chunk, p, at, text, last, how) {
                            if !last {
                                return Some(found);
                            }
                            best = best.max(Some(found));
                        }
                    }
                }
            }
            start = end;
        }
        best
    }
}

impl Marks {
    const FIRST: u32 = 0xc0;

    fn of(chars: &[char], how: Same) -> Option<Marks> {
        let mut leads = Bytes::default();
        let mut any = false;
        if how.ignore_case && chars.iter().any(|c| c.eq_ignore_ascii_case(&'k')) {
            // The Kelvin sign.
            leads.add(0xe2);
            any = true;
        }
        if how.accents && chars.iter().any(|c| WITH_ACCENTS.contains(c.to_ascii_lowercase())) {
            (0xc3..=0xc8).chain([0xe1]).for_each(|b| leads.add(b));
            any = true;
        }
        if how.accents && chars.iter().any(|c| matches!(c, '\'' | '"')) {
            leads.add(0xe2);
            any = true;
        }
        for c in chars.iter().filter(|c| !c.is_ascii()) {
            leads.add(c.encode_utf8(&mut [0; 4]).as_bytes()[0]);
        }
        let mut own = Bytes::default();
        for c in chars.iter().filter(|c| c.is_ascii()) {
            own.add(c.to_ascii_lowercase() as u8);
            own.add(c.to_ascii_uppercase() as u8);
        }
        let mut two = [0; 6];
        let mut add = |n: usize| two[n / 64] |= 1u64 << (n % 64);
        if how.accents {
            let like = LIKE.iter().enumerate();
            like.filter(|l| own.has(*l.1)).for_each(|(n, _)| add(n));
        }
        let typed = chars
            .iter()
            .filter_map(|c| (*c as usize).checked_sub(Marks::FIRST as usize));
        typed.filter(|n| *n < LIKE.len()).for_each(add);
        let (mut gaps, mut beside) = (None, Vec::new());
        if chars.contains(&GAP) {
            // More than there are bits for share the last one.
            let bit = |n: usize| 1u8 << n.min(7);
            let mut sets = Box::new([[0u8; 256]; 2]);
            for (n, (i, _)) in chars.iter().enumerate().filter(|c| *c.1 == GAP).enumerate() {
                let next_to = [chars[i - 1], chars[i + 1]];
                // One outside ASCII is let through anyway.
                let b = u8::try_from(next_to[0]).unwrap_or(b' ');
                let both = [b.to_ascii_lowercase(), b.to_ascii_uppercase()];
                if !beside.contains(&both) {
                    beside.push(both);
                }
                for (set, c) in sets.iter_mut().zip(next_to) {
                    for b in (0x80..=0xff).chain([b' ', b'\t']) {
                        set[b as usize] |= bit(n);
                    }
                    if c.is_ascii() {
                        set[c.to_ascii_lowercase() as usize] |= bit(n);
                        set[c.to_ascii_uppercase() as usize] |= bit(n);
                    }
                }
            }
            gaps = Some(sets);
            any = true;
        }
        let mut around = (0xc3, 0xc8, [0xe1, 0xe1]);
        if (0..=0xff).any(|b| leads.has(b) && !matches!(b, 0xc3..=0xc8 | 0xe1)) {
            around = match (0xc0..=0xff).filter(|b| leads.has(*b)).count() {
                1 if leads.has(0xe2) => (0xe2, 0xe2, [0xe2, 0xe2]),
                _ if (0..=0xff).all(|b| !leads.has(b) || matches!(b, 0xc3..=0xc8 | 0xe1 | 0xe2)) => {
                    (0xc3, 0xc8, [0xe1, 0xe2])
                }
                _ => (0xc0, 0xff, [0xe2, 0xe2]),
            };
        }
        any.then_some(Marks {
            around: (0..=0xff).any(|b| leads.has(b)).then_some(around),
            leads,
            two,
            gaps,
            beside,
        })
    }

    /// Puts a 1 in `hits` for each of `bytes` that may be one of the `leads`. Returns whether
    /// there are any.
    fn leads_in(&self, bytes: &[u8], hits: &mut [u8; BLOCK]) -> bool {
        let Some((from, to, [a, b])) = self.around else {
            return false;
        };
        let span = to - from;
        let mut any = 0;
        let is = |c: u8| u8::from(c.wrapping_sub(from) <= span) | u8::from(c == a) | u8::from(c == b);
        if let Some(block) = bytes.first_chunk::<BLOCK>() {
            for n in 0..BLOCK {
                hits[n] = is(block[n]);
                any |= hits[n];
            }
        } else {
            for (hit, c) in hits.iter_mut().zip(bytes) {
                *hit = is(*c);
                any |= *hit;
            }
        }
        any != 0
    }

    /// The same for each line break that may stand for a space, in the block at `start`.
    fn breaks_in(&self, hay: &[u8], start: usize, hits: &mut [u8; BLOCK]) -> bool {
        if self.beside.is_empty() {
            return false;
        }
        // By what is before it: that rules most out. In front of the chunk can be anything.
        let mut wide = [b' '; BLOCK + 1];
        let to = hay.len().min(start + BLOCK);
        match start.checked_sub(1) {
            Some(from) => wide[..to - from].copy_from_slice(&hay[from..to]),
            None => wide[1..=to].copy_from_slice(&hay[..to]),
        }
        let (Some(before), Some(here)) = (wide.first_chunk::<BLOCK>(), wide.last_chunk::<BLOCK>()) else {
            return true;
        };
        // In bytes, as the compiler makes better use of those than of `bool`.
        let is = |b: u8, c: u8| u8::from(b == c);
        let mut fits = [0; BLOCK];
        for n in 0..BLOCK {
            fits[n] = is(before[n], b' ') | is(before[n], b'\t') | (before[n] >> 7);
        }
        for [x, x2] in &self.beside {
            for n in 0..BLOCK {
                fits[n] |= is(before[n], *x) | is(before[n], *x2);
            }
        }
        let mut any = 0;
        for n in 0..BLOCK {
            let hit = is(here[n], b'\n') & fits[n];
            hits[n] |= hit;
            any |= hit;
        }
        any != 0
    }

    /// Whether the text may be around the byte at `p`, by the ones next to it.
    fn may_be(&self, hay: &[u8], p: usize) -> bool {
        match (hay[p], &self.gaps) {
            (b'\n', Some(beside)) => {
                let before = p.checked_sub(1).map_or(0xff, |p| beside[0][hay[p] as usize]);
                before != 0 && before & hay.get(p + 1).map_or(0xff, |b| beside[1][*b as usize]) != 0
            }
            (b @ 0xc3..=0xdf, _) => {
                let c = (u32::from(b & 0x1f) << 6 | u32::from(hay[p + 1] & 0x3f)) - Marks::FIRST;
                self.two
                    .get(c as usize / 64)
                    .map_or(self.leads.has(b), |set| set >> (c % 64) & 1 == 1)
            }
            (b, _) => b >= 0x80 && self.leads.has(b),
        }
    }
}

impl Literal {
    /// Looks for any of `texts`; `None` when one is empty. With `ignore_case` they have to
    /// be ASCII. With `accents` a plain letter or quote stands for those like it too.
    pub fn new(texts: &[String], ignore_case: bool, accents: bool) -> Option<Literal> {
        debug_assert!(!ignore_case || texts.iter().all(|t| t.is_ascii()));
        let how = Same { ignore_case, accents };
        let needles: Vec<Needle> = texts.iter().map(|t| Needle::new(t, how)).collect::<Option<_>>()?;
        let edge = needles.iter().map(|n| n.text.len()).max()? - 1;
        Some(Literal {
            needles,
            same: how,
            edge,
        })
    }

    /// If the usual probes all pass on a near miss, test the mismatching byte first.
    pub(crate) fn adapt(&mut self, sample: &[u8]) {
        for n in &mut self.needles {
            if !self.same.ignore_case || n.forward.is_some() || n.text.len() < 4 {
                continue;
            }
            for window in sample.windows(n.text.len()) {
                if n.rare.iter().all(|&(i, pair)| pair.contains(&window[i])) {
                    if let Some(i) = window
                        .iter()
                        .zip(&n.text)
                        .position(|(&a, &b)| !a.eq_ignore_ascii_case(&b))
                    {
                        let b = n.text[i];
                        n.rare[1] = (i, [b, b.to_ascii_uppercase()]);
                    }
                    break;
                }
            }
        }
    }

    /// The first place in `chunk`, which starts at byte `at` of `text`, or the last one.
    fn find_in(&self, chunk: &str, at: usize, text: RopeSlice, last: bool) -> Option<usize> {
        let how = self.same;
        let bytes = chunk.as_bytes();
        // Only what is before the first one so far matters, or after the last one.
        let mut best: Option<usize> = None;
        for n in &self.needles {
            // One that began in a chunk before is the first already.
            let here = best.map(|b| b.saturating_sub(at));
            let (from, to) = match here {
                Some(b) if last => (b, bytes.len()),
                Some(b) => (0, (b + n.text.len()).min(bytes.len())),
                None => (0, bytes.len()),
            };
            if let Some(p) = n.find_in(&bytes[from..to], last, how.ignore_case) {
                best = Some(at + from + p);
            }
            let part = match best.map(|b| b.saturating_sub(at)) {
                Some(b) if last => b..bytes.len(),
                Some(b) => 0..b,
                None => 0..bytes.len(),
            };
            let marked = n.find_marked(chunk, part, at, text, last, how);
            if marked.is_some_and(|m| best.is_none_or(|b| if last { m > b } else { m < b })) {
                best = marked;
            }
        }
        best
    }

    /// The same for the ends of two chunks next to each other.
    fn find_across(&self, join: &[u8], last: bool) -> Option<usize> {
        let found = self
            .needles
            .iter()
            .filter_map(|n| n.find_in(join, last, self.same.ignore_case));
        if last { found.max() } else { found.min() }
    }

    /// The first place in `text`. `stop` is asked after each chunk, with how far the scan
    /// has come and the bytes that took.
    pub fn find(&self, text: RopeSlice, mut stop: impl FnMut(usize, usize) -> bool) -> Scan {
        let edge = self.edge;
        // The end of what came before, for text that starts there.
        let mut before: Vec<u8> = Vec::new();
        let mut at = 0;
        for part in text.chunks() {
            let chunk = part.as_bytes();
            if !before.is_empty() {
                let old = before.len();
                before.extend_from_slice(&chunk[..edge.min(chunk.len())]);
                if let Some(p) = self.find_across(&before, false) {
                    return Scan::At(at + p - old);
                }
                before.truncate(old);
            }
            if let Some(p) = self.find_in(part, at, text, false) {
                return Scan::At(p);
            }
            if chunk.len() >= edge {
                before.clear();
            }
            before.extend_from_slice(&chunk[chunk.len().saturating_sub(edge)..]);
            before.drain(..before.len().saturating_sub(edge));
            at += chunk.len();
            if stop(at, chunk.len()) {
                return Scan::Stopped(at);
            }
        }
        Scan::Nothing
    }

    /// The last place in `text`; [`Literal::find`] the other way.
    pub fn rfind(&self, text: RopeSlice, mut stop: impl FnMut(usize, usize) -> bool) -> Scan {
        let edge = self.edge;
        // The start of what comes after.
        let mut after: Vec<u8> = Vec::new();
        let mut join: Vec<u8> = Vec::new();
        let mut best: Option<usize> = None;
        let mut at = text.len_bytes();
        let mut chunks = text.chunks_at_byte(at).0;
        // At the end this may be before the last chunk or after it.
        while chunks.next().is_some() {}
        while let Some(part) = chunks.prev() {
            let chunk = part.as_bytes();
            at -= chunk.len();
            let tail = chunk.len().saturating_sub(edge);
            if !after.is_empty() {
                join.clear();
                join.extend_from_slice(&chunk[tail..]);
                join.extend_from_slice(&after);
                best = best.max(self.find_across(&join, true).map(|p| at + tail + p));
            }
            best = best.max(self.find_in(part, at, text, true));
            // One that starts further up can have another after it there.
            if let Some(p) = best.filter(|p| *p >= at) {
                return Scan::At(p);
            }
            join.clear();
            join.extend_from_slice(&chunk[..edge.min(chunk.len())]);
            join.extend_from_slice(&after);
            join.truncate(edge);
            std::mem::swap(&mut join, &mut after);
            if best.is_none() && stop(at, chunk.len()) {
                return Scan::Stopped(at);
            }
        }
        Scan::Nothing
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ropey::{Rope, RopeBuilder};

    fn one(text: &str, fold: bool) -> Option<Literal> {
        Literal::new(&[text.to_string()], fold, false)
    }

    #[test]
    fn a_near_miss_changes_the_probe_but_not_what_matches() {
        let mut lit = one("example_function_inpus", true).unwrap();
        let sample = b"example_function_input";
        lit.adapt(sample);
        let needle = &lit.needles[0];
        assert_eq!(needle.rare[1].0, sample.len() - 1);
        assert_eq!(needle.find_in(sample, false, true), None);
        assert_eq!(needle.find_in(b"EXAMPLE_FUNCTION_INPUS", false, true), Some(0));
    }

    #[test]
    fn forward_finder_requires_four_exact_bytes() {
        for (text, fold, prepared) in [
            ("abc", false, false),
            ("abcd", false, true),
            ("éé", false, true),
            ("12a4", true, false),
            ("1234", true, true),
        ] {
            let lit = one(text, fold).unwrap();
            let needle = &lit.needles[0];
            assert_eq!(needle.forward.is_some(), prepared);
            let hay = format!("{}-{text}", if fold { text.to_ascii_uppercase() } else { text.into() });
            assert_eq!(needle.find_in(hay.as_bytes(), false, fold), Some(0));
            assert_eq!(needle.find_in(hay.as_bytes(), true, fold), Some(text.len() + 1));
        }
    }

    /// Accents, line breaks for spaces and several texts at once, against the pattern
    /// tried on every line, in ropes of many shapes.
    #[test]
    fn finds_the_same_text_in_other_bytes() {
        const CHARS: &[char] = &[
            'z', 'k', 'Z', 'ź', 'Ž', '\u{212a}', '\'', '’', ' ', ' ', '\t', '\n', '\n',
        ];
        const TYPED: &[&str] = &["z", "z", "k", "Z", "'", "ź", "z z", "k z", "z z k"];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 32) as usize % n
        };
        let mut found = 0;
        for round in 0..8_000 {
            let len = if round % 10 == 0 { 3_000 } else { next(80) };
            let rare = if round % 10 == 0 { 1 + next(12) } else { 1 + next(3) };
            let text: String = (0..len)
                .map(|_| if next(rare) == 0 { CHARS[next(CHARS.len())] } else { 'x' })
                .collect();
            let mut rope = Rope::from_str(&text);
            for _ in 0..next(4) {
                rope.insert(next(rope.len_chars() + 1), "z z\n");
            }
            let word = |n: usize, next: &mut dyn FnMut(usize) -> usize| {
                (0..n).map(|_| TYPED[next(TYPED.len())]).collect::<String>()
            };
            let mut pattern = word(1 + next(3), &mut next);
            for _ in 0..next(3) {
                pattern = format!("{pattern}\\|{}", word(1 + next(2), &mut next));
            }
            let (fold, accents) = (next(2) == 0, next(3) > 0);
            let re = crate::regex::Regex::for_search(&pattern, fold, false, accents).unwrap();
            // A typed accent ends the text when case doesn't matter.
            let Some(lit) = re.literal() else { continue };
            let has = |l: &usize| {
                let line = rope.line(*l).chars().collect::<Vec<_>>();
                let end = rope.line_to_char((l + 1 + re.breaks()).min(rope.len_lines()));
                let text: Vec<char> = rope.slice(rope.line_to_char(*l)..end).chars().collect();
                re.find_to(&text, line.len().saturating_sub(1)).is_some()
            };
            let lines: Vec<usize> = (0..rope.len_lines()).filter(has).collect();
            let line = |s: Scan| match s {
                Scan::At(b) => Some(rope.byte_to_line(b)),
                _ => None,
            };
            let (first, last) = (
                line(lit.find(rope.slice(..), |_, _| false)),
                line(lit.rfind(rope.slice(..), |_, _| false)),
            );
            // It can say yes too often, for text that is not all of the pattern.
            let all = fold && !pattern.is_ascii();
            let fine = |scan: Option<usize>, want: Option<&usize>, over: fn(usize, usize) -> bool| match (scan, want) {
                (Some(s), Some(w)) => s == *w || all && over(s, *w),
                (scan, None) => scan.is_none() || all,
                _ => false,
            };
            assert!(
                fine(first, lines.first(), |s, w| s < w),
                "{pattern:?} {fold} {accents} first {first:?}, not {lines:?}: {text:?}"
            );
            assert!(
                fine(last, lines.last(), |s, w| s > w),
                "{pattern:?} {fold} {accents} last {last:?}, not {lines:?}: {text:?}"
            );
            found += usize::from(!lines.is_empty());
        }
        assert!(found > 2_000, "{found}");
    }

    /// Each letter with others is one of those that the scan looks for around them.
    #[test]
    fn letters_with_others() {
        for c in ('\u{80}'..='\u{ffff}').filter(|c| plain(*c) != *c) {
            let p = plain(c);
            assert!(
                WITH_ACCENTS.contains(p.to_ascii_lowercase()) || "'\"".contains(p),
                "{c} is like {p}"
            );
            let lit = one(&p.to_string(), false).unwrap();
            assert_eq!(
                lit.find(Rope::from_str(&c.to_string()).slice(..), |_, _| false),
                Scan::Nothing
            );
            let lit = Literal::new(&[p.to_string()], false, true).unwrap();
            assert_eq!(
                lit.find(Rope::from_str(&c.to_string()).slice(..), |_, _| false),
                Scan::At(0),
                "{c}"
            );
        }
        // None left out.
        for p in WITH_ACCENTS.chars().flat_map(|c| [c, c.to_ascii_uppercase()]) {
            assert!(('\u{80}'..='\u{ffff}').any(|c| plain(c) == p), "{p}");
        }
        let all: String = "Hélène Pávlovna’s “Čapek” ŻÓŁĆ ñ ß æ — ж".chars().map(plain).collect();
        assert_eq!(all, "Helene Pavlovna's \"Capek\" ZOLC n ß æ — ж");
    }

    /// Text and needle against trying every place, in ropes of many shapes.
    #[test]
    fn finds_what_trying_every_place_does() {
        const CHARS: &[char] = &['a', 'b', 'k', 'K', 'A', '\u{212a}', 'é', ' ', '\n'];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 32) as usize % n
        };
        let mut found = 0;
        for round in 0..6_000 {
            // Mostly filler, so that the text is rare; past a chunk's size now and then.
            let len = if round % 10 == 0 { 3_000 } else { next(200) };
            let rare = 1 + next(40);
            let mut text = String::new();
            for _ in 0..len {
                text.push(if next(rare) == 0 { CHARS[next(CHARS.len())] } else { 'x' });
            }
            let fold = next(2) == 0;
            let kinds: &[char] = if fold { &['a', 'b', 'k', 'x', ' '] } else { CHARS };
            let needle: String = (0..1 + next(4)).map(|_| kinds[next(kinds.len())]).collect();
            if needle.contains('\n') {
                continue;
            }
            let mut rope = Rope::from_str(&text);
            for _ in 0..next(4) {
                // Edits leave small chunks.
                let p = next(rope.len_chars() + 1);
                rope.insert(p, "a");
            }
            let text = rope.to_string();
            let lower = |s: &str| s.chars().flat_map(char::to_lowercase).collect::<String>();
            let has = |s: &str| {
                if fold {
                    lower(s).contains(&lower(&needle))
                } else {
                    s.contains(&needle)
                }
            };
            let lines: Vec<usize> = (0..rope.len_lines())
                .filter(|l| has(&rope.line(*l).to_string()))
                .collect();
            let lit = Literal::new(&[needle.clone()], fold, false).unwrap();
            let line = |s: Scan| match s {
                Scan::At(b) => Some(rope.byte_to_line(b)),
                _ => None,
            };
            assert_eq!(
                line(lit.find(rope.slice(..), |_, _| false)),
                lines.first().copied(),
                "{needle:?} in {text:?}"
            );
            assert_eq!(
                line(lit.rfind(rope.slice(..), |_, _| false)),
                lines.last().copied(),
                "{needle:?} in {text:?}"
            );
            // And in a part of it.
            let from = rope.line_to_byte(next(rope.len_lines()));
            let part = rope.byte_slice(from..);
            let first = rope.byte_to_line(from);
            let line = |s: Scan| match s {
                Scan::At(b) => Some(rope.byte_to_line(from + b)),
                _ => None,
            };
            let mut want = lines.iter().copied().filter(|l| *l >= first);
            assert_eq!(line(lit.find(part, |_, _| false)), want.clone().next());
            assert_eq!(line(lit.rfind(part, |_, _| false)), want.next_back());
            found += usize::from(!lines.is_empty());
        }
        assert!(found > 1_000, "{found}");
    }

    #[test]
    fn across_the_edge_of_a_chunk() {
        let text = ".".repeat(5_000);
        for needle in ["needle", "kelvin\u{212a}", "é"] {
            for at in 0..2_100 {
                let mut b = RopeBuilder::new();
                b.append(&text[..at]);
                b.append(needle);
                b.append(&text[at..]);
                let rope = b.finish();
                let lit = one(needle, false).unwrap();
                for s in [
                    lit.find(rope.slice(..), |_, _| false),
                    lit.rfind(rope.slice(..), |_, _| false),
                ] {
                    assert!(
                        matches!(s, Scan::At(p) if (at..at + needle.len()).contains(&p)),
                        "{at}: {s:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn kelvin_and_stopping() {
        let rope = Rope::from_str("a \u{212a}\u{212a}g\n");
        assert!(matches!(
            one("kkg", true).unwrap().find(rope.slice(..), |_, _| false),
            Scan::At(_)
        ));
        assert!(matches!(
            one("kk", true).unwrap().rfind(rope.slice(..), |_, _| false),
            Scan::At(_)
        ));
        assert_eq!(
            one("kkg", false).unwrap().find(rope.slice(..), |_, _| false),
            Scan::Nothing
        );
        assert!(one("", true).is_none());
        let rope = Rope::from_str(&"x".repeat(5_000));
        let lit = one("y", false).unwrap();
        assert!(matches!(lit.find(rope.slice(..), |_, _| true), Scan::Stopped(n) if n > 0 && n < 5_000));
        assert!(matches!(lit.rfind(rope.slice(..), |_, _| true), Scan::Stopped(n) if n > 0 && n < 5_000));
    }
}
