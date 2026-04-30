//! Marks lines changed since the file was opened or last saved: a sign beside
//! each added, changed or removed line, and the counts in the status line.
//!
//! It keeps each file's lines as they were when first opened or last saved,
//! and after each batch of keys compares the text with them, line by line.
//! Switching back to a file that was open in the background keeps its marks.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::api::{Event, EventKind, Host, Plugin, PluginSpec, Sign, toml};

pub static PLUGIN: PluginSpec = PluginSpec {
    name: "changes",
    about: "Marks lines changed since the last save",
    actions: &[],
    commands: &[],
    events: &[EventKind::Open, EventKind::Write, EventKind::TextChanged],
    new,
    ..PluginSpec::NONE
};

/// Past this many lines differing on each side, the lines between are all
/// marked changed rather than compared one by one.
const MAX_COMPARE: usize = 2_000;

fn new(cfg: &toml::Table) -> Result<Box<dyn Plugin>, String> {
    if let Some(key) = cfg.keys().next() {
        return Err(format!("unknown key {key:?}"));
    }
    Ok(Box::new(Changes::default()))
}

#[derive(Default)]
struct Changes {
    /// Each file's lines when opened or saved; `None` is the unnamed buffer.
    saved: HashMap<Option<PathBuf>, Vec<String>>,
    /// Lines added, changed and removed in the current file.
    counts: (usize, usize, usize),
}

/// How the current text differs from the saved one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    Added,
    Changed,
    /// Lines were removed after this one (before the first line for line 0
    /// when `above`).
    Removed {
        above: bool,
    },
}

fn lines(h: &dyn Host) -> Vec<String> {
    (0..h.line_count()).map(|n| h.line(n)).collect()
}

/// The longest common subsequence of `a` and `b`, as matched index pairs.
fn common(a: &[String], b: &[String]) -> Vec<(usize, usize)> {
    let (n, m) = (a.len(), b.len());
    // len[i][j]: the longest common run of a[i..] and b[j..].
    let mut len = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            len[i][j] = if a[i] == b[j] {
                len[i + 1][j + 1] + 1
            } else {
                len[i + 1][j].max(len[i][j + 1])
            };
        }
    }
    let (mut i, mut j, mut pairs) = (0, 0, Vec::new());
    while i < n && j < m {
        if a[i] == b[j] {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if len[i + 1][j] >= len[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}

/// The mark for each line of `new` that differs from `old`.
fn diff(old: &[String], new: &[String]) -> Vec<(usize, Mark)> {
    // Lines the same at both ends need no comparing.
    let pre = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let post = old[pre..]
        .iter()
        .rev()
        .zip(new[pre..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (a, b) = (&old[pre..old.len() - post], &new[pre..new.len() - post]);
    let mut pairs = if a.len().max(b.len()) <= MAX_COMPARE {
        common(a, b)
    } else {
        Vec::new()
    };
    // A last pair past both ends closes the final run.
    pairs.push((a.len(), b.len()));
    let mut marks = Vec::new();
    let (mut i, mut j) = (0, 0);
    for (pi, pj) in pairs {
        // Between matches: old lines i..pi went, new lines j..pj came.
        let (gone, came) = (pi - i, pj - j);
        for k in 0..came {
            let mark = if k < gone { Mark::Changed } else { Mark::Added };
            marks.push((pre + j + k, mark));
        }
        if gone > came {
            // Removed lines show on the line before them, or the first line.
            let at = pre + pj;
            let mark = match at.checked_sub(1) {
                Some(line) if came == 0 => (line, Mark::Removed { above: false }),
                Some(_) => (at - 1, Mark::Changed),
                None => (0, Mark::Removed { above: true }),
            };
            if !marks.iter().any(|(l, _)| *l == mark.0) {
                marks.push(mark);
            }
        }
        (i, j) = (pi + 1, pj + 1);
    }
    marks.retain(|(l, _)| *l < new.len());
    marks
}

impl Changes {
    /// The text now is the saved text, as after a write.
    fn remember(&mut self, h: &dyn Host) {
        self.saved.insert(h.path().map(PathBuf::from), lines(h));
    }

    fn refresh(&mut self, h: &mut dyn Host) {
        let key = h.path().map(PathBuf::from);
        let now = lines(h);
        // Not seen before: the text now is the start.
        let old = self.saved.entry(key).or_insert_with(|| now.clone());
        let marks = diff(old, &now);
        self.counts = (0, 0, 0);
        let signs = marks
            .into_iter()
            .map(|(line, mark)| {
                let (text, style) = match mark {
                    Mark::Added => {
                        self.counts.0 += 1;
                        ("▎", "sign.added")
                    }
                    Mark::Changed => {
                        self.counts.1 += 1;
                        ("▎", "sign.changed")
                    }
                    Mark::Removed { above } => {
                        self.counts.2 += 1;
                        (if above { "▔" } else { "▁" }, "sign.removed")
                    }
                };
                Sign::new(line, text, style)
            })
            .collect();
        h.set_signs(signs);
    }
}

impl Plugin for Changes {
    fn event(&mut self, ev: &Event, h: &mut dyn Host) {
        match ev {
            // Open also comes when a background file is shown again: a file
            // seen before keeps the text it was opened with.
            Event::Open { .. } | Event::TextChanged => self.refresh(h),
            Event::Write { .. } => {
                self.remember(h);
                self.refresh(h);
            }
            _ => {}
        }
    }

    fn status(&self, _h: &dyn Host) -> Option<String> {
        let (a, c, r) = self.counts;
        let parts: Vec<String> = [('+', a), ('~', c), ('-', r)]
            .into_iter()
            .filter(|(_, n)| *n > 0)
            .map(|(s, n)| format!("{s}{n}"))
            .collect();
        (!parts.is_empty()).then(|| parts.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::testing::FakeHost;

    fn v(s: &str) -> Vec<String> {
        s.split('\n').map(str::to_string).collect()
    }

    #[test]
    fn diff_finds_added_changed_and_removed_lines() {
        let old = v("a\nb\nc\nd\ne");
        assert_eq!(diff(&old, &old), []);
        // A line added after b.
        assert_eq!(diff(&old, &v("a\nb\nnew\nc\nd\ne")), [(2, Mark::Added)]);
        // c changed, and far below, e changed: only those two.
        assert_eq!(
            diff(&old, &v("a\nb\nC\nd\nE")),
            [(2, Mark::Changed), (4, Mark::Changed)]
        );
        // c and d removed: marked on b.
        assert_eq!(diff(&old, &v("a\nb\ne")), [(1, Mark::Removed { above: false })]);
        // a removed: marked above the new first line.
        assert_eq!(diff(&old, &v("b\nc\nd\ne")), [(0, Mark::Removed { above: true })]);
        // Two lines replaced by three: two changed, one added.
        assert_eq!(
            diff(&old, &v("a\nX\nY\nZ\nd\ne")),
            [(1, Mark::Changed), (2, Mark::Changed), (3, Mark::Added)]
        );
    }

    #[test]
    fn signs_follow_edits_and_saving_clears_them() {
        let mut p = (PLUGIN.new)(&toml::Table::new()).unwrap();
        let mut h = FakeHost::new("one\ntwo\nthree");
        p.event(&Event::Open { path: None }, &mut h);
        assert!(h.signs.is_empty());

        h.lines = v("one\n2\nthree\nfour");
        p.event(&Event::TextChanged, &mut h);
        assert_eq!(
            h.signs,
            [Sign::new(1, "▎", "sign.changed"), Sign::new(3, "▎", "sign.added")]
        );
        assert_eq!(p.status(&h).as_deref(), Some("+1 ~1"));

        // Shown again after another file: the marks stay.
        p.event(&Event::Open { path: None }, &mut h);
        assert_eq!(h.signs.len(), 2);

        let path = std::path::Path::new("f.txt");
        p.event(&Event::Write { path }, &mut h);
        assert!(h.signs.is_empty());
        assert_eq!(p.status(&h), None);
    }

    #[test]
    fn unknown_config_is_an_error() {
        assert!((PLUGIN.new)(&"colour = 1".parse().unwrap()).is_err());
    }
}
