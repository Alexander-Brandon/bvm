//! Plugin decorations drawn in the editor: signs side by side with
//! diagnostics', highlights, virtual text, `signcolumn`, and buffers.

use std::fs;
use std::path::PathBuf;

use mmte::api::{Highlight, Host, Plugin, PluginSpec, Sign, VirtualText, toml};
use mmte::config::Config;
use mmte::document::{Diagnostic, Document};
use mmte::editor::Editor;
use mmte::plugins::Plugins;

/// `deco.mark` puts two signs and virtual text on line 1, and highlights
/// `two` on line 2; `deco.clear` takes them all away.
static DECO: PluginSpec = PluginSpec {
    name: "deco",
    actions: &["deco.mark", "deco.clear"],
    commands: &[],
    events: &[],
    new: |_: &toml::Table| Ok(Box::new(Deco)),
    ..PluginSpec::NONE
};

struct Deco;

impl Plugin for Deco {
    fn action(&mut self, name: &str, h: &mut dyn Host) {
        if name == "deco.clear" {
            h.set_signs(Vec::new());
            h.set_highlights(Vec::new());
            h.set_virtual_text(Vec::new());
            return;
        }
        h.set_signs(vec![Sign::new(0, "+", "sign.added"), Sign::new(0, "~", "sign.changed")]);
        h.set_highlights(vec![Highlight::new((1, 0), (1, 3), "search")]);
        h.set_virtual_text(vec![VirtualText::new(0, "you, 2 days ago", "comment")]);
    }
}

fn editor(name: &str) -> (Editor, PathBuf) {
    let dir = std::env::temp_dir().join(format!("mmte-deco-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("cfg")).unwrap();
    fs::write(dir.join("cfg/config.toml"), "plugins = [\"deco\"]\n").unwrap();
    fs::write(dir.join("file.txt"), "one\ntwo\nthree\n").unwrap();
    fs::write(dir.join("other.txt"), "other\n").unwrap();
    let cfg = Config::load_with(&dir.join("cfg"), &[&DECO]);
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
    let mut ed = Editor::new(Document::open(&dir.join("file.txt"), None).unwrap());
    ed.plugins = Plugins::new(&[&DECO]);
    ed.set_state_dir(Some(dir.join("state")));
    ed.regs.use_clipboard = false;
    ed.apply_config(&cfg);
    (ed, dir)
}

fn screen(ed: &mut Editor) -> Vec<String> {
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(50, 8)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    let buf = term.backend().buffer().clone();
    (0..8)
        .map(|y| (0..50).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
        .collect()
}

fn run(ed: &mut Editor, action: &'static str) {
    ed.run_action(mmte::keymap::Action::Named(action));
}

#[test]
fn signs_highlights_and_virtual_text() {
    let (mut ed, _dir) = editor("draw");
    // The sign column is there, empty, before any sign: text starts after it.
    let s = screen(&mut ed);
    assert!(s[0].starts_with("    1 one"), "{s:?}");

    run(&mut ed, "deco.mark");
    let s = screen(&mut ed);
    // Two signs side by side widen the column to two slots, for every line.
    assert!(s[0].starts_with("+ ~   1 one  you, 2 days ago"), "{s:?}");
    assert!(s[1].starts_with("      1 two"), "{s:?}");

    // A diagnostic's sign comes first; a third sign doesn't fit and isn't drawn.
    ed.doc.diagnostics.push(Diagnostic {
        start: 0,
        end: 3,
        severity: 1,
        message: "bad".into(),
        source: None,
        code: None,
    });
    let s = screen(&mut ed);
    assert!(s[0].starts_with("E + "), "{s:?}");

    // The highlight is drawn in the theme's `search` style.
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(50, 8)).unwrap();
    term.draw(|f| mmte::ui::draw(f, &mut ed)).unwrap();
    let search = ed.theme.ui("search");
    let cell = &term.backend().buffer()[(8, 1)];
    assert_eq!(cell.symbol(), "t");
    assert_eq!(Some(cell.bg), search.bg, "highlight on 'two'");
    assert_ne!(Some(term.backend().buffer()[(11, 1)].bg), search.bg, "not past it");

    // signcolumn=no takes the column away.
    ed.type_keys(":set signcolumn=no<CR>");
    let s = screen(&mut ed);
    assert!(s[0].starts_with("  1 one  you, 2 days ago"), "{s:?}");
    ed.type_keys(":set signcolumn=maybe<CR>");
    assert!(ed.message.as_ref().unwrap().error);
}

#[test]
fn decorations_follow_edits_and_stay_with_their_file() {
    let (mut ed, dir) = editor("buffers");
    ed.run_ex("set showtabline=0"); // only the text's rows
    run(&mut ed, "deco.mark");
    // A line opened above moves the signs and virtual text down with "one".
    ed.type_keys("Onew<Esc>");
    let s = screen(&mut ed);
    assert!(s[1].starts_with("+ ~   1 one  you, 2 days ago"), "{s:?}");

    // Away and back: they are still there.
    ed.run_ex(&format!("e {}", dir.join("other.txt").display()));
    let s = screen(&mut ed);
    assert!(s[0].starts_with("    1 other"), "{s:?}");
    ed.run_ex("b file.txt");
    let s = screen(&mut ed);
    assert!(s[1].contains("you, 2 days ago"), "{s:?}");

    // Deleting the line takes its signs and text with it; the column shrinks back.
    ed.type_keys("jdd");
    let s = screen(&mut ed);
    assert!(!s.iter().any(|l| l.contains("you, 2 days")), "{s:?}");
    assert!(s[0].starts_with("    1 new") || s[0].starts_with("    0 new"), "{s:?}");

    // An empty list clears a plugin's decorations.
    run(&mut ed, "deco.mark");
    run(&mut ed, "deco.clear");
    assert!(ed.doc.decorations.is_empty());
}

#[test]
fn changes_plugin_in_the_editor() {
    let dir = std::env::temp_dir().join(format!("mmte-deco-{}-changes", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("cfg")).unwrap();
    fs::write(dir.join("cfg/config.toml"), "plugins = [\"changes\"]\n").unwrap();
    fs::write(dir.join("file.txt"), "one\ntwo\nthree\n").unwrap();
    fs::write(dir.join("other.txt"), "other\n").unwrap();
    let cfg = Config::load_with(&dir.join("cfg"), &[&mmte::plugins::changes::PLUGIN]);
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
    let mut ed = Editor::new(Document::open(&dir.join("file.txt"), None).unwrap());
    ed.plugins = Plugins::new(&[&mmte::plugins::changes::PLUGIN]);
    ed.set_state_dir(Some(dir.join("state")));
    ed.regs.use_clipboard = false;
    ed.apply_config(&cfg);
    // The main loop sends events after each batch of keys.
    let keys = |ed: &mut Editor, k: &str| {
        ed.type_keys(k);
        ed.plugin_tick();
    };
    keys(&mut ed, "");
    keys(&mut ed, "jciwTWO<Esc>Gofour<Esc>");
    let s = screen(&mut ed);
    assert!(s[0].starts_with("    "), "{s:?}");
    assert!(s[1].starts_with("▎ "), "{s:?}");
    assert!(s[3].starts_with("▎ "), "{s:?}");
    assert!(s[6].contains("+1 ~1"), "{s:?}");
    // Away and back: still marked.
    keys(&mut ed, &format!(":e {}<CR>", dir.join("other.txt").display()));
    keys(&mut ed, ":b file.txt<CR>");
    assert!(screen(&mut ed)[1].starts_with("▎ "));
    // Saving clears them.
    keys(&mut ed, ":w<CR>");
    let s = screen(&mut ed);
    assert!(!s.iter().take(5).any(|l| l.starts_with('▎')), "{s:?}");
}
