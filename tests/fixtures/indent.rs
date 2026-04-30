//! Indentation as a text object and a motion, for Python, YAML and anything
//! else without brackets:
//!
//! - `ii`: the lines around the cursor indented at least as far as its line.
//! - `ai`: those and the line above them, like the `if` or `def` they belong to.
//!   A count goes out that many levels: `d2ai`.
//! - `]i` and `[i`: the next and previous line indented less, out of the block.

use mmte::api::{Host, Jump, JumpKind, Plugin, PluginSpec, Span, toml};

pub static PLUGIN: PluginSpec = PluginSpec {
    name: "indent",
    about: "Selects and moves by indented block",
    motions: &["]i", "[i"],
    objects: &['i'],
    new,
    ..PluginSpec::NONE
};

struct Indent;

fn new(cfg: &toml::Table) -> Result<Box<dyn Plugin>, String> {
    match cfg.keys().next() {
        Some(k) => Err(format!("unknown key {k:?}")),
        None => Ok(Box::new(Indent)),
    }
}

/// A line's indent in columns, tabs counting 8; `None` for a blank line.
fn indent(line: &str) -> Option<usize> {
    let mut width = 0;
    for c in line.chars() {
        match c {
            ' ' => width += 1,
            '\t' => width += 8 - width % 8,
            _ => return Some(width),
        }
    }
    None
}

fn first_non_blank(line: &str) -> usize {
    line.chars().take_while(|c| c.is_whitespace()).count()
}

/// The indent that `n` belongs to: its own, or for a blank line the next
/// non-blank line's below, else above.
fn level(h: &dyn Host, n: usize) -> Option<usize> {
    let ind = |i| indent(&h.line(i));
    ind(n)
        .or_else(|| (n + 1..h.line_count()).find_map(ind))
        .or_else(|| (0..n).rev().find_map(ind))
}

/// The lines around `n` indented at least `min`, blank lines inside
/// included and those at the edges left out.
fn block(h: &dyn Host, n: usize, min: usize) -> (usize, usize) {
    let inside = |i: usize| indent(&h.line(i)).is_none_or(|w| w >= min);
    let (mut a, mut b) = (n, n);
    while a > 0 && inside(a - 1) {
        a -= 1;
    }
    while b + 1 < h.line_count() && inside(b + 1) {
        b += 1;
    }
    while a < b && indent(&h.line(a)).is_none() {
        a += 1;
    }
    while b > a && indent(&h.line(b)).is_none() {
        b -= 1;
    }
    (a, b)
}

/// The nearest non-blank line above `n` indented less than `min`.
fn header(h: &dyn Host, n: usize, min: usize) -> Option<usize> {
    (0..n).rev().find(|&i| indent(&h.line(i)).is_some_and(|w| w < min))
}

impl Plugin for Indent {
    fn object(&mut self, c: char, inner: bool, count: usize, h: &dyn Host) -> Option<Span> {
        if c != 'i' {
            return None;
        }
        let (line, _) = h.cursor();
        let mut min = level(h, line)?;
        let (mut a, mut b) = block(h, line, min);
        // A count goes out a level each time, to the block around the header.
        for _ in 1..count {
            let Some(top) = header(h, a, min) else { break };
            min = indent(&h.line(top))?;
            (a, b) = block(h, top, min);
        }
        if !inner {
            a = header(h, a, min).unwrap_or(a);
        }
        Some(Span {
            from: (a, 0),
            to: (b, 0),
            lines: true,
        })
    }

    fn motion(&mut self, keys: &str, count: usize, h: &dyn Host) -> Option<Jump> {
        let forward = match keys {
            "]i" => true,
            "[i" => false,
            _ => return None,
        };
        let (mut line, _) = h.cursor();
        for _ in 0..count {
            let min = level(h, line)?;
            let less = |i: &usize| indent(&h.line(*i)).is_some_and(|w| w < min);
            line = if forward {
                (line + 1..h.line_count()).find(less)?
            } else {
                (0..line).rev().find(less)?
            };
        }
        Some(Jump {
            to: (line, first_non_blank(&h.line(line))),
            kind: JumpKind::Lines,
            jump: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mmte::api::testing::FakeHost;

    const CODE: &str = "def f():\n    if x:\n        a()\n\n        b()\n    c()\n\ndef g():\n    pass";

    fn host(line: usize) -> FakeHost {
        let mut h = FakeHost::new(CODE);
        h.cursor = (line, 8);
        h
    }

    fn lines(s: Option<Span>) -> Option<(usize, usize)> {
        s.map(|s| (s.from.0, s.to.0))
    }

    #[test]
    fn inner_and_around() {
        let h = host(2);
        assert_eq!(lines(Indent.object('i', true, 1, &h)), Some((2, 4)));
        assert_eq!(lines(Indent.object('i', false, 1, &h)), Some((1, 4)));
        // Out a level: the whole body of f, then f with its def.
        assert_eq!(lines(Indent.object('i', true, 2, &h)), Some((1, 5)));
        assert_eq!(lines(Indent.object('i', false, 2, &h)), Some((0, 5)));
        // A blank line takes the next line's indent.
        assert_eq!(lines(Indent.object('i', true, 1, &host(3))), Some((2, 4)));
    }

    #[test]
    fn out_of_the_block() {
        let h = host(2);
        let to = |keys, n| Indent.motion(keys, n, &h).map(|j| j.to);
        assert_eq!(to("]i", 1), Some((5, 4)));
        assert_eq!(to("]i", 2), Some((7, 0)));
        assert_eq!(to("[i", 1), Some((1, 4)));
        assert_eq!(to("[i", 2), Some((0, 0)));
        assert_eq!(to("[i", 3), None);
    }
}
