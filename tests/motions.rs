//! Plugin motions and text objects, driven through the editor: the test
//! `indent` plugin, and a test plugin whose keys overlap mmte's own.

#[path = "fixtures/indent.rs"]
mod indent;

use std::fs;
use std::path::{Path, PathBuf};

use mmte::api::{Host, Jump, JumpKind, Plugin, PluginSpec};
use mmte::config::Config;
use mmte::document::Document;
use mmte::editor::Editor;
use mmte::plugins::{Plugins, claim_warnings};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mmte-motions-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("cfg")).unwrap();
    dir
}

fn editor(dir: &Path, text: &str, config: &str, specs: &[&'static PluginSpec]) -> (Editor, Config) {
    fs::write(dir.join("cfg/config.toml"), config).unwrap();
    fs::write(dir.join("file.txt"), text).unwrap();
    let cfg = Config::load_with(&dir.join("cfg"), specs);
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
    let mut ed = Editor::new(Document::open(&dir.join("file.txt"), None).unwrap());
    ed.plugins = Plugins::new(specs);
    ed.set_state_dir(Some(dir.join("state")));
    ed.regs.use_clipboard = false;
    ed.apply_config(&cfg);
    (ed, cfg)
}

fn text(ed: &Editor) -> String {
    ed.doc.text.to_string()
}

fn at(ed: &Editor) -> (usize, usize) {
    (ed.line(), ed.col())
}

const CODE: &str = "def f():\n    if x:\n        a()\n\n        b()\n    c()\n\ndef g():\n    pass";
const INDENT: &str = "plugins = [\"indent\"]\n";

#[test]
fn indent_objects_with_operators_and_visual_mode() {
    let dir = scratch("objects");
    let (mut ed, _) = editor(&dir, CODE, INDENT, &[&indent::PLUGIN]);

    ed.type_keys("jjdii");
    assert_eq!(text(&ed), "def f():\n    if x:\n    c()\n\ndef g():\n    pass");
    ed.type_keys("u");
    assert_eq!(text(&ed), CODE);

    ed.type_keys("ggjjdai");
    assert_eq!(text(&ed), "def f():\n    c()\n\ndef g():\n    pass");
    ed.type_keys("u");

    // Counts multiply and go out a level: 2 x 1 levels = the def with its body.
    ed.type_keys("ggjjd2ai");
    assert_eq!(text(&ed), "\ndef g():\n    pass");
    ed.type_keys("u");

    // `ii` in Visual mode makes a line selection.
    ed.type_keys("ggjjviid");
    assert_eq!(text(&ed), "def f():\n    if x:\n    c()\n\ndef g():\n    pass");
    ed.type_keys("u");
    ed.type_keys("ggjjyii");
    assert_eq!(ed.regs.get('"').unwrap().text, "        a()\n\n        b()");
}

#[test]
fn indent_motions_and_repeat() {
    let dir = scratch("moves");
    let (mut ed, _) = editor(&dir, CODE, INDENT, &[&indent::PLUGIN]);
    ed.type_keys("jj]i");
    assert_eq!(at(&ed), (5, 4));
    ed.type_keys("[i");
    assert_eq!(at(&ed), (0, 0));
    ed.type_keys("jj2]i");
    assert_eq!(at(&ed), (7, 0));
    // Nowhere to go: nothing moves.
    ed.type_keys("[i[i");
    assert_eq!(at(&ed), (7, 0));
    // `d]i` takes whole lines, and `.` asks the plugin again from the new place.
    ed.type_keys("ggjjd]i");
    assert_eq!(text(&ed), "def f():\n    if x:\n\ndef g():\n    pass");

    let dir = scratch("repeat");
    let (mut ed, _) = editor(&dir, "a:\n  b\n  c\nd:\n  e", INDENT, &[&indent::PLUGIN]);
    ed.type_keys("jdii");
    assert_eq!(text(&ed), "a:\nd:\n  e");
    ed.type_keys("G.");
    assert_eq!(text(&ed), "a:\nd:");
}

#[test]
fn bindings_win_in_normal_mode_only() {
    let dir = scratch("bound");
    let config = "plugins = [\"indent\"]\n[keys.normal]\n\"]i\" = { keys = \"G\" }\n";
    let (mut ed, cfg) = editor(&dir, CODE, config, &[&indent::PLUGIN]);
    ed.type_keys("jj]i");
    assert_eq!(ed.line(), 8);
    ed.type_keys("ggjjd]i");
    assert_eq!(text(&ed), "def f():\n    if x:\n\ndef g():\n    pass");
    let warnings = claim_warnings(&[&indent::PLUGIN], &cfg);
    assert!(
        warnings.iter().any(|w| w.contains("binds ]i in Normal mode")),
        "{warnings:?}"
    );
    // The editor says so on a warning line when it loads the config.
    let (ed, _) = editor(&dir, CODE, config, &[&indent::PLUGIN]);
    let msg = ed.message.as_ref().unwrap();
    assert!(
        !msg.error && msg.text.starts_with("warning: config.toml binds ]i"),
        "{}",
        msg.text
    );
}

// A plugin claiming `g` alone (which starts mmte's `gg`), `ga` (longer than its
// own `g`) and `w` (mmte's own), plus `Q`, a jump.
struct Keys;

impl Plugin for Keys {
    fn motion(&mut self, keys: &str, _count: usize, h: &dyn Host) -> Option<Jump> {
        let (line, _) = h.cursor();
        Some(match keys {
            "g" => Jump {
                to: (line, h.line(line).chars().count().saturating_sub(1)),
                kind: JumpKind::Inclusive,
                jump: false,
            },
            "ga" => Jump::to(2, 0),
            "w" => Jump::to(line + 1, 1),
            "Q" => Jump {
                to: (h.line_count() - 1, 0),
                kind: JumpKind::Exclusive,
                jump: true,
            },
            _ => return None,
        })
    }
}

static KEYS: PluginSpec = PluginSpec {
    name: "keys",
    motions: &["g", "ga", "w", "Q"],
    new: |_| Ok(Box::new(Keys)),
    ..PluginSpec::NONE
};

#[test]
fn claims_win_and_wait_for_longer_keys() {
    let dir = scratch("claims");
    let config = "plugins = [\"keys\"]\n";
    let (mut ed, cfg) = editor(&dir, "one two\nthree\nfour\nfive", config, &[&KEYS]);

    // The longer claim, then mmte's longer `gg`.
    ed.type_keys("ga");
    assert_eq!(at(&ed), (2, 0));
    ed.type_keys("gg");
    assert_eq!(at(&ed), (0, 0));
    // `g` alone waits, with no timeout; Enter runs it.
    ed.type_keys("g");
    std::thread::sleep(std::time::Duration::from_millis(5));
    ed.on_timeout();
    assert_eq!(at(&ed), (0, 0));
    ed.type_keys("<CR>");
    assert_eq!(at(&ed), (0, 6));
    // A key that continues nothing runs `g`, then itself.
    // (`gj` would be mmte's own; `gh` isn't anything.)
    ed.type_keys("gg0g");
    ed.type_keys("h");
    assert_eq!(at(&ed), (0, 5));
    // The claim replaces mmte's `w`.
    ed.type_keys("ggw");
    assert_eq!(at(&ed), (1, 1));
    // After an operator: `dg` waits too, then deletes through the line's end.
    ed.type_keys("gg0dg<CR>");
    assert_eq!(text(&ed), "\nthree\nfour\nfive");
    // A jump: Ctrl-o comes back.
    ed.type_keys("jQ");
    assert_eq!(at(&ed), (3, 0));
    ed.type_keys("<C-o>");
    assert_eq!(ed.line(), 1);

    let warnings = claim_warnings(&[&KEYS], &cfg);
    assert!(
        warnings.iter().any(|w| w.contains("motion w replaces mmte's w")),
        "{warnings:?}"
    );
    assert!(
        warnings.iter().any(|w| w.contains("motion g starts longer mmte keys")),
        "{warnings:?}"
    );
}

#[test]
fn two_plugins_claiming_one_key() {
    static OTHER: PluginSpec = PluginSpec {
        name: "other",
        motions: &["]i"],
        objects: &['i'],
        new: |_| Ok(Box::new(Keys)),
        ..PluginSpec::NONE
    };
    let dir = scratch("two");
    let config = "plugins = [\"indent\", \"other\"]\n";
    let (mut ed, cfg) = editor(&dir, CODE, config, &[&OTHER, &indent::PLUGIN]);
    // indent is listed first in config.toml, so its `]i` runs.
    ed.type_keys("jj]i");
    assert_eq!(at(&ed), (5, 4));
    let warnings = claim_warnings(&[&OTHER, &indent::PLUGIN], &cfg);
    assert!(
        warnings
            .iter()
            .any(|w| w == "other and indent both claim the motion ]i; indent is listed first and wins"),
        "{warnings:?}"
    );
}

struct Boom;

impl Plugin for Boom {
    fn motion(&mut self, _: &str, _: usize, _: &dyn Host) -> Option<Jump> {
        panic!("no way out")
    }
}

#[test]
fn a_panicking_motion_moves_nothing() {
    static BOOM: PluginSpec = PluginSpec {
        name: "boom",
        motions: &["]x"],
        new: |_| Ok(Box::new(Boom)),
        ..PluginSpec::NONE
    };
    mmte::plugins::install_panic_hook();
    let dir = scratch("boom");
    let (mut ed, _) = editor(&dir, "one\ntwo", "plugins = [\"boom\"]\n", &[&BOOM]);
    ed.type_keys("jd]x");
    assert_eq!((text(&ed), ed.line()), ("one\ntwo".to_string(), 1));
    let msg = ed.message.as_ref().map(|m| m.text.clone()).unwrap_or_default();
    assert!(msg.contains("boom panicked and was stopped: no way out"), "{msg}");
    // Stopped: the next try says so instead of running it.
    ed.type_keys("]x");
    let msg = ed.message.as_ref().map(|m| m.text.clone()).unwrap_or_default();
    assert!(msg.contains("stopped after a panic"), "{msg}");
}
