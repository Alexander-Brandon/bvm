//! `?` lists the keys of whatever listing or page has the focus.

use std::path::Path;

use mmte::api::{Host, Page, Plugin, PluginSpec, Row, RowKind};
use mmte::config::Config;
use mmte::document::Document;
use mmte::editor::{Editor, Mode};
use mmte::explorer::Focus;
use mmte::keymap::Action;
use mmte::plugins::Plugins;

struct Paged;

impl Plugin for Paged {
    fn action(&mut self, _: &str, h: &mut dyn Host) {
        h.toggle_page();
    }
    fn page(&self) -> Vec<Row> {
        vec![Row::new(RowKind::Note, "a row")]
    }
    fn page_keys(&self) -> &'static [(&'static str, &'static str)] {
        &[("x", "own key")]
    }
    fn page_key(&mut self, _: usize, key: char, h: &mut dyn Host) {
        h.message(&format!("got {key}"));
    }
}

static PAGED: PluginSpec = PluginSpec {
    name: "paged",
    page: Some(Page {
        icon: "p",
        name: "Paged",
    }),
    actions: &["paged.page"],
    new: |_| Ok(Box::new(Paged)),
    ..PluginSpec::NONE
};

fn start() -> Editor {
    let mut ed = Editor::new(Document::empty());
    ed.regs.use_clipboard = false;
    ed.apply_config(&Config::load(Path::new("/nonexistent")));
    ed
}

fn screen(ed: &mut Editor) -> String {
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(100, 24)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    let all = term.backend().buffer().content.iter();
    all.map(|c| c.symbol()).collect()
}

#[test]
fn every_page_lists_its_keys() {
    for (action, key) in [
        ("filetree.toggle", "a → new file or folder"),
        ("plugins.toggle", "Enter → show or hide details"),
        ("theme.toggle", "u → undo"),
        ("sessions.toggle", "n → new"),
        ("git.toggle", "a → stage or unstage"),
    ] {
        let mut ed = start();
        ed.run_action(Action::Named(action));
        let focus = ed.focus;
        assert!(focus != Focus::Editor && !screen(&mut ed).contains(key), "{action}");
        ed.type_keys("?");
        assert!(screen(&mut ed).contains(key), "{action}");
        // Closing the list stays on the page.
        ed.type_keys("<Esc>");
        assert!(ed.focus == focus && !screen(&mut ed).contains(key), "{action}");
        // It does not outlive the page.
        ed.type_keys("?");
        ed.run_action(Action::Named(action));
        assert!(!screen(&mut ed).contains(key), "{action}");
        ed.run_action(Action::Named(action));
        assert!(!screen(&mut ed).contains(key), "{action}");
    }
}

#[test]
fn explore_lists_its_keys() {
    let mut ed = start();
    ed.explore("");
    ed.type_keys("?");
    assert!(screen(&mut ed).contains("- → folder above"));
    // Every key fits, so this one moves.
    ed.type_keys("gg?j");
    assert_eq!(ed.explore.as_ref().unwrap().selected, 1);
    assert!(!screen(&mut ed).contains("folder above"));
}

#[test]
fn the_leader_key_takes_its_place() {
    let mut ed = start();
    let mut errors = Vec::new();
    let keys = "[normal]\nleader = \"space\"\n\"<leader>w\" = { do = \":w\", name = \"Save\" }\n";
    ed.keymap = mmte::keymap::Keymap::parse(&keys.parse().unwrap(), &mut errors);
    assert!(errors.is_empty(), "{errors:?}");
    ed.run_action(Action::Named("filetree.toggle"));
    ed.type_keys("? ");
    let shown = screen(&mut ed);
    assert!(shown.contains("w → Save") && !shown.contains("folder above"));
}

#[test]
fn a_plugins_page_lists_its_own_keys_too() {
    let dir = std::env::temp_dir().join(format!("mmte-keys-help-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), "plugins = [\"paged\"]\n").unwrap();
    let cfg = Config::load_with(&dir, &[&PAGED]);
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
    let mut ed = start();
    ed.plugins = Plugins::new(&[&PAGED]);
    ed.apply_config(&cfg);
    ed.run_action(Action::Named("paged.page"));
    assert_eq!(ed.focus, Focus::Page);
    screen(&mut ed);
    ed.type_keys("?");
    let shown = screen(&mut ed);
    assert!(shown.contains("x → own key") && shown.contains("q → close"));
    ed.type_keys("x");
    assert_eq!(ed.message.as_ref().unwrap().text, "got x");
}

/// Where `?` is text or a search it stays that.
#[test]
fn a_file_and_the_search_keep_it() {
    let mut ed = start();
    ed.type_keys("?");
    assert!(matches!(ed.mode, Mode::CmdLine { .. }));
    ed.type_keys("<Esc>");
    ed.run_action(Action::Named("search.toggle"));
    ed.type_keys("a?");
    assert!(screen(&mut ed).contains("a?"));
}
