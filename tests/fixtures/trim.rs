//! Strips trailing spaces and tabs: `:Trim` on a range, `trim.buffer` on the
//! whole file, and before each write when `on_save = true`.

use mmte::api::{Command, Event, EventKind, Host, Plugin, PluginSpec, toml};

pub static PLUGIN: PluginSpec = PluginSpec {
    name: "trim",
    about: "Strips trailing spaces",
    actions: &["trim.buffer"],
    commands: &["Trim"],
    events: &[EventKind::BeforeWrite],
    new,
    ..PluginSpec::NONE
};

struct Trim {
    on_save: bool,
}

fn new(cfg: &toml::Table) -> Result<Box<dyn Plugin>, String> {
    let mut on_save = false;
    for (key, value) in cfg {
        match key.as_str() {
            "on_save" => on_save = value.as_bool().ok_or("on_save must be true or false")?,
            other => return Err(format!("unknown key {other:?}")),
        }
    }
    Ok(Box::new(Trim { on_save }))
}

/// Trims lines `first..=last` as one undo step; returns how many changed.
fn trim_lines(h: &mut dyn Host, first: usize, last: usize) -> usize {
    // Read first: the edit closure can't read through `h` while it edits.
    let cuts: Vec<(usize, usize, usize)> = (first..=last)
        .filter_map(|n| {
            let line = h.line(n);
            let len = line.chars().count();
            let keep = line.trim_end_matches([' ', '\t']).chars().count();
            (keep < len).then_some((n, keep, len))
        })
        .collect();
    if !cuts.is_empty() {
        h.edit(&mut |e| {
            for &(n, keep, len) in &cuts {
                e.replace((n, keep), (n, len), "");
            }
        });
    }
    cuts.len()
}

fn whole_file(h: &mut dyn Host) -> usize {
    let last = h.line_count().saturating_sub(1);
    trim_lines(h, 0, last)
}

impl Plugin for Trim {
    fn action(&mut self, _name: &str, h: &mut dyn Host) {
        let n = whole_file(h);
        h.message(&format!("trimmed {n} lines"));
    }

    fn command(&mut self, cmd: &Command, h: &mut dyn Host) {
        if !cmd.args.trim().is_empty() {
            return h.error("Trim takes no arguments");
        }
        let n = trim_lines(h, cmd.lines.0, cmd.lines.1);
        h.message(&format!("trimmed {n} lines"));
    }

    fn event(&mut self, ev: &Event, h: &mut dyn Host) {
        if matches!(ev, Event::BeforeWrite { .. }) && self.on_save {
            whole_file(h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mmte::api::testing::FakeHost;

    fn plugin(cfg: &str) -> Box<dyn Plugin> {
        (PLUGIN.new)(&cfg.parse().unwrap()).unwrap()
    }

    #[test]
    fn trims_a_range_as_one_undo_step() {
        let mut h = FakeHost::new("a  \nb\t\nc ");
        let cmd = Command {
            name: "Trim",
            args: "",
            bang: false,
            lines: (0, 1),
        };
        plugin("").command(&cmd, &mut h);
        assert_eq!(h.lines, ["a", "b", "c "]);
        assert_eq!(h.undo_steps, 1);
        assert_eq!(h.messages, ["trimmed 2 lines"]);
    }

    #[test]
    fn on_save_trims_before_write() {
        let path = std::path::Path::new("f.txt");
        let mut h = FakeHost::new("x  ");
        plugin("").event(&Event::BeforeWrite { path }, &mut h);
        assert_eq!(h.lines, ["x  "]);
        plugin("on_save = true").event(&Event::BeforeWrite { path }, &mut h);
        assert_eq!(h.lines, ["x"]);
    }

    #[test]
    fn bad_config_is_an_error() {
        assert!((PLUGIN.new)(&"on_save = 1".parse().unwrap()).is_err());
        assert!((PLUGIN.new)(&"onsave = true".parse().unwrap()).is_err());
    }
}
