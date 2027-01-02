//! Plugins driven through the editor: commands, actions, events, messages,
//! config checks and panics.

#[path = "fixtures/trim.rs"]
mod trim;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mmte::api::{
    Command, Event, EventKind, Filter, Highlight, Host, Item, Picker, PickerEvent, Plugin, PluginSpec, PopupText,
    Preview, Sign,
};
use mmte::config::Config;
use mmte::document::Document;
use mmte::editor::Editor;
use mmte::plugins::{Plugins, check_configs, check_specs};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mmte-plugins-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("cfg")).unwrap();
    dir
}

/// An editor on `dir/file.txt` holding `text`, with `specs` built in and `config` as config.toml.
fn editor(dir: &Path, text: &str, config: &str, specs: &[&'static PluginSpec]) -> (Editor, Config) {
    fs::write(dir.join("cfg/config.toml"), config).unwrap();
    fs::write(dir.join("file.txt"), text).unwrap();
    let cfg = Config::load_with(&dir.join("cfg"), specs);
    let mut ed = Editor::new(Document::open(&dir.join("file.txt"), None).unwrap());
    ed.plugins = Plugins::new(specs);
    ed.set_state_dir(Some(dir.join("state")));
    ed.regs.use_clipboard = false;
    ed.apply_config(&cfg);
    (ed, cfg)
}

fn message(ed: &Editor) -> String {
    ed.message.as_ref().map(|m| m.text.clone()).unwrap_or_default()
}

const TRIM: &str = "plugins = [\"trim\"]\n";

#[test]
fn trim_command_on_ranges() {
    let dir = scratch("range");
    let (mut ed, cfg) = editor(&dir, "a  \nb\t\nc \nd\n", TRIM, &[&trim::PLUGIN]);
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);

    ed.type_keys(":Trim<CR>");
    assert_eq!(ed.doc.text.to_string(), "a\nb\t\nc \nd");
    assert_eq!(message(&ed), "trimmed 1 lines");

    ed.type_keys(":%Trim<CR>");
    assert_eq!(ed.doc.text.to_string(), "a\nb\nc\nd");
    assert_eq!(message(&ed), "trimmed 2 lines");
    // One undo step per command.
    ed.type_keys("u");
    assert_eq!(ed.doc.text.to_string(), "a\nb\t\nc \nd");

    ed.type_keys("ggjVj:Trim<CR>");
    assert_eq!(ed.doc.text.to_string(), "a\nb\nc\nd");

    ed.type_keys(":Trim now<CR>");
    assert!(ed.message.as_ref().unwrap().error);
    assert_eq!(message(&ed), "Trim takes no arguments");
}

#[test]
fn trim_action_from_a_key_binding() {
    let dir = scratch("action");
    let config = format!(
        "{TRIM}[keys.normal]\nleader = \"space\"\n\"<leader>ft\" = {{ do = \"trim.buffer\", name = \"Trim file\" }}\n"
    );
    let (mut ed, cfg) = editor(&dir, "x \ny\t\n", &config, &[&trim::PLUGIN]);
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
    ed.type_keys(" ft");
    assert_eq!(ed.doc.text.to_string(), "x\ny");
    assert_eq!(message(&ed), "trimmed 2 lines");
}

#[test]
fn trim_on_save() {
    let dir = scratch("save");
    let config = format!("{TRIM}[plugin.trim]\non_save = true\n");
    let (mut ed, cfg) = editor(&dir, "x  \n", &config, &[&trim::PLUGIN]);
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
    ed.type_keys(":w<CR>");
    assert_eq!(fs::read_to_string(dir.join("file.txt")).unwrap(), "x\n");
    assert!(message(&ed).contains("written"), "{}", message(&ed));
}

/// `:wa` saves files in the background like the one shown.
#[test]
fn trim_on_save_of_every_file() {
    let dir = scratch("save-all");
    let config = format!("{TRIM}[plugin.trim]\non_save = true\n");
    let (mut ed, _) = editor(&dir, "one  \ntwo\n", &config, &[&trim::PLUGIN]);
    let other = dir.join("other.txt");
    fs::write(&other, "x\ny\n").unwrap();
    ed.type_keys("jA \t<Esc>");
    ed.run_ex(&format!("e {}", other.display()));
    ed.type_keys("A  <Esc>j");
    let id = ed.doc.id;
    ed.run_ex("wa");
    assert_eq!(fs::read_to_string(dir.join("file.txt")).unwrap(), "one\ntwo\n");
    assert_eq!(fs::read_to_string(&other).unwrap(), "x\ny\n");
    assert_eq!(message(&ed), "1 more file written");
    // The file shown and its cursor are as they were.
    assert_eq!((ed.doc.id, ed.line()), (id, 1));
    assert!(ed.modified_parked().is_empty() && !ed.doc.is_modified());
    // What the plugin did can be undone there too, and the cursor is still in the text.
    ed.run_ex(&format!("e {}", dir.join("file.txt").display()));
    assert_eq!(ed.line(), 1);
    ed.type_keys("u");
    assert_eq!(ed.doc.text.to_string(), "one  \ntwo \t");
}

#[test]
fn unlisted_and_unbuilt_plugins() {
    let dir = scratch("unlisted");
    // Built in but not listed: off.
    let (mut ed, _) = editor(&dir, "x \n", "", &[&trim::PLUGIN]);
    ed.type_keys(":Trim<CR>");
    assert!(message(&ed).starts_with("E492"), "{}", message(&ed));

    // Listed but not built in; a key binding to its action; settings for an unlisted plugin.
    let config = "plugins = [\"trim\"]\n[plugin.other]\nx = 1\n[keys.normal]\nQ = \"trim.buffer\"\n";
    let (_, cfg) = editor(&dir, "", config, &[]);
    assert_eq!(cfg.errors.len(), 3, "{:?}", cfg.errors);
    assert!(cfg.errors[0].contains("isn't built into this mmte"), "{:?}", cfg.errors);
}

#[test]
fn bad_plugin_config() {
    let dir = scratch("badcfg");
    let config = format!("{TRIM}[plugin.trim]\non_save = \"yes\"\n");
    let (mut ed, cfg) = editor(&dir, "x \n", &config, &[&trim::PLUGIN]);
    let errors = check_configs(&[&trim::PLUGIN], &cfg);
    assert_eq!(errors, ["plugin.trim: on_save must be true or false"]);
    ed.type_keys(":Trim<CR>");
    assert_eq!(message(&ed), "plugin.trim: on_save must be true or false");
    assert_eq!(ed.doc.text.to_string(), "x ");
}

// ---- a plugin that panics mid-edit ----------------------------------------------

static BOOM: PluginSpec = PluginSpec {
    name: "boom",
    actions: &[],
    commands: &["Boom"],
    events: &[],
    new: |_| Ok(Box::new(Boom)),
    ..PluginSpec::NONE
};

struct Boom;

impl Plugin for Boom {
    fn command(&mut self, _cmd: &Command, h: &mut dyn Host) {
        h.edit(&mut |e| {
            e.replace((0, 0), (0, 0), "half-made ");
            panic!("boom at line 1");
        });
    }
}

#[test]
fn a_panic_is_rolled_back_and_stops_the_plugin() {
    let dir = scratch("panic");
    let (mut ed, cfg) = editor(&dir, "keep\n", "plugins = [\"boom\"]\n", &[&BOOM]);
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
    ed.type_keys(":Boom<CR>");
    assert_eq!(ed.doc.text.to_string(), "keep");
    assert!(!ed.doc.is_modified());
    assert!(
        message(&ed).starts_with("boom panicked and was stopped: boom at line 1"),
        "{}",
        message(&ed)
    );
    let log = fs::read_to_string(dir.join("state/plugins/boom.log")).unwrap();
    assert!(log.contains("boom at line 1"), "{log}");
    // Nothing to undo: the partial edit left no step behind.
    ed.type_keys("u");
    assert_eq!(ed.doc.text.to_string(), "keep");

    ed.type_keys(":Boom<CR>");
    assert!(message(&ed).contains("stopped after a panic"), "{}", message(&ed));
    // The editor itself carries on.
    ed.type_keys("Ahi<Esc>");
    assert_eq!(ed.doc.text.to_string(), "keephi");
}

// ---- events, lazy creation and background messages --------------------------------

static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

static PROBE: PluginSpec = PluginSpec {
    name: "probe",
    actions: &["probe.send"],
    commands: &[],
    events: &[
        EventKind::Open,
        EventKind::TextChanged,
        EventKind::CursorMoved,
        EventKind::ModeChanged,
        EventKind::Write,
    ],
    new: |_| {
        LOG.lock().unwrap().push("new".into());
        Ok(Box::new(Probe))
    },
    ..PluginSpec::NONE
};

struct Probe;

impl Plugin for Probe {
    fn action(&mut self, _name: &str, h: &mut dyn Host) {
        let s = h.sender();
        std::thread::spawn(move || s.send(42u32)).join().unwrap();
    }
    fn event(&mut self, ev: &Event, h: &mut dyn Host) {
        let text = match ev {
            Event::Open { path } => format!("open {}", path.unwrap().file_name().unwrap().to_string_lossy()),
            Event::ModeChanged { from, to } => format!("mode {from:?}->{to:?}"),
            Event::Write { .. } => format!("write {}", h.line(0)),
            other => format!("{:?}", other.kind()),
        };
        LOG.lock().unwrap().push(text);
    }
    fn message(&mut self, msg: Box<dyn std::any::Any + Send>, h: &mut dyn Host) {
        let n = msg.downcast::<u32>().unwrap();
        h.message(&format!("got {n}"));
    }
    fn status(&self, h: &dyn Host) -> Option<String> {
        Some(format!("probe {}", h.line_count()))
    }
}

#[test]
fn events_messages_and_status() {
    let dir = scratch("events");
    let (mut ed, cfg) = editor(&dir, "one\ntwo\n", "plugins = [\"probe\"]\n", &[&PROBE]);
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
    let take = || std::mem::take(&mut *LOG.lock().unwrap());
    // Lazy: nothing runs until the first event.
    assert!(take().is_empty());

    ed.plugin_tick();
    assert_eq!(take(), ["new", "open file.txt"]);

    ed.type_keys("j");
    ed.plugin_tick();
    assert_eq!(take(), ["CursorMoved"]);

    ed.type_keys("ix");
    ed.plugin_tick();
    assert_eq!(take(), ["TextChanged", "CursorMoved", "mode Normal->Insert"]);
    ed.type_keys("<Esc>:w<CR>");
    assert_eq!(take(), ["write one"]);

    let inbox = Arc::new(Mutex::new(Vec::new()));
    let sink = inbox.clone();
    ed.plugins.set_notify(Arc::new(move |i, v| {
        sink.lock().unwrap().push((i, v));
        true
    }));
    ed.run_action(mmte::keymap::Action::Named("probe.send"));
    let (i, v) = inbox.lock().unwrap().pop().unwrap();
    ed.plugin_message(i, v);
    assert_eq!(message(&ed), "got 42");

    ed.refresh_plugin_status();
    assert_eq!(ed.plugins.status, ["probe 2"]);
}

#[test]
fn spec_rules() {
    static BAD: PluginSpec = PluginSpec {
        name: "bad",
        actions: &["other.thing", "bad."],
        commands: &["lower", "Explore", "Trim"],
        events: &[],
        new: |_| Err("never".into()),
        ..PluginSpec::NONE
    };
    let errors = check_specs(&[&trim::PLUGIN, &BAD]);
    assert_eq!(errors.len(), 5, "{errors:?}");
    assert!(check_specs(&[&trim::PLUGIN, &BOOM, &PROBE]).is_empty());
}

// ---- popups and pickers ----------------------------------------------------------

static PICKS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Held by each test that reads `PICKS`, so tests running at once don't take
/// each other's picks.
static PICKING: Mutex<()> = Mutex::new(());

fn picking() -> std::sync::MutexGuard<'static, ()> {
    PICKING.lock().unwrap_or_else(|e| e.into_inner())
}

static PICK: PluginSpec = PluginSpec {
    name: "pick",
    actions: &["pick.more"],
    commands: &["Pick", "Repick", "Pop", "Files", "Grep"],
    events: &[],
    new: |_| Ok(Box::new(Pick)),
    ..PluginSpec::NONE
};

struct Pick;

fn three(id: u64) -> Picker {
    Picker {
        actions: vec![("<C-v>".into(), "split".into())],
        ..Picker::new(
            id,
            "Three",
            vec![Item::new("a"), Item::new("b").detail("bee"), Item::new("c")],
        )
    }
}

impl Plugin for Pick {
    fn command(&mut self, cmd: &Command, h: &mut dyn Host) {
        match cmd.name {
            "Pick" => h.picker(three(7)),
            "Repick" => h.picker(three(8)),
            "Pop" => h.popup(PopupText::Plain("one\ntwo".into())),
            "Files" => {
                let files = ["src/main.rs", "src/syntax/mod.rs", "README.md"];
                let items = files
                    .iter()
                    .map(|f| Item::new(*f).preview(Preview::Text(format!("inside {f}"))))
                    .collect();
                h.picker(Picker {
                    filter: Filter::Fuzzy,
                    multi: true,
                    preview: true,
                    ..Picker::new(9, "Files", items)
                })
            }
            _ => h.picker(Picker {
                filter: Filter::Live,
                ..Picker::new(11, "Grep", Vec::new())
            }),
        }
    }
    fn action(&mut self, _name: &str, h: &mut dyn Host) {
        h.picker_items(7, vec![Item::new("d")], true);
    }
    fn picker(&mut self, id: u64, ev: PickerEvent, h: &mut dyn Host) {
        if let PickerEvent::Query(q) = ev {
            h.picker_items(id, vec![Item::new(format!("hit {q}"))], false);
        }
        let text = match ev {
            PickerEvent::Chosen { items, action } => format!("{id} chose {items:?} {action}"),
            PickerEvent::Closed => format!("{id} closed"),
            other => format!("{id} {other:?}"),
        };
        PICKS.lock().unwrap().push(text);
    }
}

#[test]
fn pickers_report_choices_and_closing() {
    let _turn = picking();
    let dir = scratch("pickers");
    fs::write(dir.join("other.txt"), "x\n").unwrap();
    let (mut ed, cfg) = editor(&dir, "text\n", "plugins = [\"pick\"]\n", &[&PICK]);
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
    let take = || std::mem::take(&mut *PICKS.lock().unwrap());

    ed.type_keys(":Pick<CR>");
    let menu = ed.ide.menu.as_ref().unwrap();
    assert_eq!(menu.items[1], ("b".to_string(), "bee".to_string()));
    ed.type_keys("j<CR>");
    assert!(ed.ide.menu.is_none());
    assert_eq!(take(), ["7 chose [1] open"]);

    ed.type_keys(":Pick<CR><Esc>");
    assert_eq!(take(), ["7 closed"]);

    ed.type_keys(":Pick<CR><C-v>");
    assert_eq!(take(), ["7 chose [0] split"]);

    // More items while it's open.
    ed.type_keys(":Pick<CR>");
    ed.run_action(mmte::keymap::Action::Named("pick.more"));
    assert_eq!(ed.ide.menu.as_ref().unwrap().items.len(), 4);
    // A second picker from the same plugin closes the first; the plugin hears
    // that once its own call has returned.
    ed.run_ex("Repick");
    assert_eq!(take(), ["7 closed"]);
    // Switching files closes it too.
    ed.run_ex("e other.txt");
    assert_eq!(take(), ["8 closed"]);
    assert!(ed.ide.menu.is_none());
}

fn labels(ed: &Editor) -> Vec<String> {
    let m = ed.ide.menu.as_ref().unwrap();
    m.shown.iter().map(|(i, _)| m.items[*i].0.clone()).collect()
}

#[test]
fn fuzzy_multi_select_and_preview() {
    let _turn = picking();
    let dir = scratch("fuzzy");
    let (mut ed, _) = editor(&dir, "text\n", "plugins = [\"pick\"]\n", &[&PICK]);
    let take = || std::mem::take(&mut *PICKS.lock().unwrap());

    ed.type_keys(":Files<CR>synmod");
    assert_eq!(labels(&ed), ["src/syntax/mod.rs"]);
    // Letters that move a plain list go into the query here.
    ed.type_keys("<BS><BS><BS><BS><BS><BS>rs");
    assert_eq!(labels(&ed), ["src/main.rs", "src/syntax/mod.rs"]);
    ed.refresh_picker_preview(5);
    let (_, _, lines) = ed.ide.preview.as_ref().unwrap();
    assert_eq!(lines[0][0].0, "inside src/main.rs");
    // Tab marks and moves on; marks survive a new query.
    ed.type_keys("<Tab><C-u>READ<Tab>");
    assert_eq!(ed.ide.menu.as_ref().unwrap().marked.len(), 2);
    ed.type_keys("<CR>");
    assert_eq!(take(), ["9 chose [0, 2] open"]);

    ed.type_keys(":Files<CR>zzz<CR>");
    // Nothing matches, so Enter has nothing to choose and the picker stays.
    assert!(ed.ide.menu.is_some());
    ed.type_keys("<Esc>");
    assert_eq!(take(), ["9 closed"]);
}

#[test]
fn live_picker_asks_the_plugin() {
    let _turn = picking();
    let dir = scratch("live");
    let (mut ed, _) = editor(&dir, "text\n", "plugins = [\"pick\"]\n", &[&PICK]);
    let take = || std::mem::take(&mut *PICKS.lock().unwrap());
    ed.type_keys(":Grep<CR>fo");
    // Not sent until the keys pause.
    assert!(take().is_empty());
    assert!(ed.deadline().is_some());
    ed.send_picker_query(true);
    assert_eq!(take(), ["11 Query(\"fo\")"]);
    assert_eq!(labels(&ed), ["hit fo"]);
    ed.type_keys("<CR>");
    assert_eq!(take(), ["11 chose [0] open"]);
}

#[test]
fn file_preview() {
    let dir = scratch("filepreview");
    let (mut ed, _) = editor(&dir, "one\ntwo\nthree\nfour\n", "plugins = [\"pick\"]\n", &[&PICK]);
    let mut menu = mmte::ide::Menu::new(
        "x",
        vec![("f".into(), String::new())],
        mmte::ide::MenuAction::Buffers { ids: vec![ed.doc.id] },
    );
    menu.preview = true;
    menu.previews = vec![Some(Preview::File {
        path: dir.join("file.txt"),
        line: 2,
    })];
    ed.ide.menu = Some(menu);
    ed.refresh_picker_preview(3);
    let (_, _, lines) = ed.ide.preview.as_ref().unwrap();
    let text: Vec<String> = lines
        .iter()
        .map(|l| l.iter().map(|(s, _)| s.as_str()).collect())
        .collect();
    assert_eq!(text, ["   2 two", "   3 three", "   4 four"]);
}

#[test]
fn plugin_popup() {
    let dir = scratch("popup");
    let (mut ed, _) = editor(&dir, "text\n", "plugins = [\"pick\"]\n", &[&PICK]);
    ed.type_keys(":Pop<CR>");
    let p = ed.ide.popup.as_ref().unwrap();
    assert_eq!(p.kind, mmte::ide::PopupKind::Plugin);
    let text: Vec<String> = p
        .lines
        .iter()
        .map(|l| l.iter().map(|(s, _)| s.as_str()).collect())
        .collect();
    assert_eq!(text, ["one", "two"]);
    // Any key closes it and goes through.
    ed.type_keys("x");
    assert!(ed.ide.popup.is_none());
    assert_eq!(ed.doc.text.to_string(), "ext");
}

fn screen(ed: &mut Editor, w: u16, h: u16) -> String {
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(w, h)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    let buf = term.backend().buffer();
    (0..h)
        .map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn picker_draws_query_marks_and_preview() {
    let _turn = picking();
    let dir = scratch("draw");
    let (mut ed, _) = editor(&dir, "text\n", "plugins = [\"pick\"]\n", &[&PICK]);
    ed.type_keys(":Files<CR>rs<Tab>");
    let all = screen(&mut ed, 130, 30);
    // A rectangle: the title and counts in the top border, the keys in the bottom one.
    assert!(all.contains("╭─ Files ───"), "{all}");
    assert!(all.contains(" 2/3 · 1 marked ─╮"), "{all}");
    assert!(all.contains("╰─ Ctrl-j/k · Tab marks · Enter · Esc ───"), "{all}");
    // A column of padding inside the border.
    assert!(all.contains("│ > rs▏"), "{all}");
    assert!(all.contains("│ ● src/main.rs"), "{all}");
    // The highlighted row is the second; its preview shows beside the list.
    assert!(all.contains("inside src/syntax/mod.rs"), "{all}");
    // Half of 130 is 65, under the 70-column minimum, so 70 wide.
    let row = all.lines().find(|l| l.contains("╭─ Files")).unwrap();
    assert_eq!(row.trim_start_matches(['~', ' ']).trim_end().chars().count(), 70);

    // Narrower than 120 columns: no preview pane.
    let all = screen(&mut ed, 100, 30);
    assert!(!all.contains("inside src/"), "{all}");
    let _ = std::mem::take(&mut *PICKS.lock().unwrap());
}

// ---- the plugins page ------------------------------------------------------------

fn page(ed: &mut Editor) -> Vec<String> {
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(100, 34)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    let buf = term.backend().buffer();
    let row = |y| (0..100).map(|x| buf[(x, y)].symbol()).collect::<String>();
    let side = |r: String| r.split_once('│').map(|(_, r)| r.trim().to_string());
    (0..32).filter_map(|y| side(row(y))).collect()
}

/// The first line of the page that starts with `text`, and its row.
fn find(rows: &[String], text: &str) -> (usize, String) {
    let i = rows.iter().position(|r| r.starts_with(text));
    let i = i.unwrap_or_else(|| panic!("no {text:?} in {rows:#?}"));
    (i, rows[i].clone())
}

#[test]
fn page_shows_what_is_in_effect() {
    let dir = scratch("page");
    let config = "plugins = [\"trim\", \"gone\", \"debug\"]\n[plugin.trim]\non_save = true\n[plugin.debug]\nbad = 1\n[keys.normal]\n\"gt\" = \"trim.buffer\"\n";
    fs::create_dir_all(dir.join("cfg/plugins/mine")).unwrap();
    fs::write(dir.join("cfg/plugins/mine/Cargo.toml"), "").unwrap();
    let mut specs = mmte::plugins::BUILT_IN.to_vec();
    specs.push(&trim::PLUGIN);
    let (mut ed, _) = editor(&dir, "a\n", config, &specs);
    ed.run_ex("set dock dockside=bottom");
    ed.type_keys(":Plugins<CR>");
    assert!(ed.plugins_shown());
    let rows = page(&mut ed);
    assert_eq!(rows[0], "Plugins");
    let on = find(&rows, "In effect (1)").0;
    let broken = find(&rows, "Not working (2)").0;
    let off = find(&rows, "Off (2)").0;
    let (trim, line) = find(&rows, "▸ trim");
    assert!(on < trim && trim < broken && line.ends_with(" on"), "{rows:#?}");
    assert_eq!(rows[trim + 1], "Strips trailing spaces");
    let (gone, line) = find(&rows, "▸ gone");
    assert!(broken < gone && gone < off && line.ends_with("not built"), "{rows:#?}");
    // Its settings are refused, though nothing has used it yet.
    let (debug, line) = find(&rows, "▸ debug");
    assert!(
        line.ends_with("bad settings") && rows[debug + 1].contains("unknown key \"bad\""),
        "{rows:#?}"
    );
    assert!(find(&rows, "▸ changes").0 > off && find(&rows, "▸ mine").0 > off);

    // Enter shows what the selected plugin adds; again hides it.
    ed.type_keys("<CR>");
    let all = page(&mut ed).join(" ");
    for part in [
        "Command: :Trim",
        "trim.buffer (gt)",
        "on_save = true",
        "One of your own",
    ] {
        assert!(all.contains(part), "{part}: {all}");
    }
    ed.type_keys("<CR>");
    assert!(!page(&mut ed).join(" ").contains(":Trim"));
    ed.type_keys("G");
    assert_eq!(ed.plugin_view.selected, "mine");
    ed.type_keys("q");
    assert!(!ed.plugins_shown());
    ed.type_keys("x");
    assert_eq!(ed.doc.text.to_string().trim_end(), "", "keys go to the file again");
}

#[test]
fn page_follows_the_config_and_crashes() {
    let dir = scratch("page-live");
    let specs: &[&'static PluginSpec] = &[&trim::PLUGIN, &BOOM];
    let docked = || {
        let mut cfg = Config::load_with(&dir.join("cfg"), specs);
        for o in ["dock", "dockside=bottom"] {
            cfg.options.set(o).unwrap();
        }
        cfg
    };
    let (mut ed, _) = editor(&dir, "a\n", "plugins = [\"boom\"]\n", specs);
    ed.run_ex("set dock dockside=bottom");
    ed.type_keys(":Plugins<CR>");
    assert!(find(&page(&mut ed), "▸ boom").1.ends_with(" on"));
    ed.run_ex("Boom");
    let rows = page(&mut ed);
    let (at, line) = find(&rows, "▸ boom");
    assert!(
        line.ends_with("stopped") && rows[at + 1].starts_with("Crashed"),
        "{rows:#?}"
    );
    fs::write(dir.join("cfg/config.toml"), "plugins = [\"trim\"]\n").unwrap();
    ed.apply_config(&docked());
    let rows = page(&mut ed);
    assert!(find(&rows, "▸ trim").1.ends_with(" on") && find(&rows, "▸ boom").1.ends_with("off"));
    // A click shows a plugin's details; another hides them.
    use ratatui_crossterm::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    ed.run_ex("set mouse");
    let row = find(&rows, "▸ boom").0 as u16;
    for shown in [true, false] {
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            ed.handle_mouse(MouseEvent {
                kind,
                column: 80,
                row,
                modifiers: KeyModifiers::NONE,
            });
        }
        assert_eq!(page(&mut ed).join(" ").contains("Command: :Boom"), shown);
    }
    // Nothing in effect is said outright.
    fs::write(dir.join("cfg/config.toml"), "").unwrap();
    ed.apply_config(&docked());
    let rows = page(&mut ed);
    assert_eq!(rows[find(&rows, "In effect (0)").0 + 1], "None");
    // One view at a time.
    ed.focus_tree();
    assert!(!ed.plugins_shown() && ed.tree_shown());
}

/// Tries what a plugin can do outside the current file.
struct Reach;

static REACH: PluginSpec = PluginSpec {
    name: "reach",
    actions: &["reach.open", "reach.draw", "reach.read"],
    new: |_| Ok(Box::new(Reach)),
    ..PluginSpec::NONE
};

impl Plugin for Reach {
    fn action(&mut self, name: &str, h: &mut dyn Host) {
        let file = h.path().unwrap().with_file_name("file.txt");
        match name {
            "reach.open" => {
                let went = h.open(&file, 2, 1);
                h.message(&format!("{went}"));
            }
            "reach.draw" => {
                let signs = vec![Sign::new(1, "x", "error"), Sign::new(99, "y", "error")];
                let light = vec![Highlight::new((1, 0), (1, usize::MAX), "error")];
                assert!(h.decorate(&file, signs, light));
                assert!(!h.decorate(Path::new("/no/such/file"), Vec::new(), Vec::new()));
            }
            _ => {
                let lines: Vec<usize> = h.signs(&file).unwrap().iter().map(|s| s.line).collect();
                assert!(h.signs(Path::new("/no/such/file")).is_none());
                h.message(&format!("{lines:?}"));
            }
        }
    }

    fn busy(&self) -> Option<String> {
        Some("the reach".into())
    }
}

#[test]
fn plugins_reach_other_files_and_are_asked_before_quitting() {
    let dir = scratch("reach");
    let (mut ed, _) = editor(&dir, "a\nbb\ncc\n", "plugins = [\"reach\"]\n", &[&REACH]);
    // Not started yet, so nothing to ask about.
    assert_eq!(ed.plugins.list().next(), Some(("reach", true)));
    let other = dir.join("other.txt");
    fs::write(&other, "z\n").unwrap();
    ed.run_ex(&format!("e {}", other.display()));
    assert!(ed.plugin_action("reach.draw"));
    assert!(ed.doc.decorations.is_empty(), "drawn in the other file");
    ed.plugin_action("reach.read");
    assert_eq!(message(&ed), "[1]");

    // Not while typing.
    ed.type_keys("i");
    ed.plugin_action("reach.open");
    assert_eq!(
        (message(&ed).as_str(), ed.doc.text.to_string().as_str()),
        ("false", "z")
    );
    ed.type_keys("<Esc>");
    ed.plugin_action("reach.open");
    assert_eq!((message(&ed).as_str(), ed.line(), ed.col()), ("true", 2, 1));
    ed.type_keys("ggOnew<Esc>");
    ed.plugin_action("reach.read");
    assert_eq!(message(&ed), "[2]");
    ed.run_ex("w");

    ed.run_ex("qa");
    assert!(!ed.quit);
    assert_eq!(ed.ide.menu.as_ref().unwrap().title, "Still running in the reach");
    // The first answer keeps mmte open.
    ed.type_keys("<CR>");
    assert!(!ed.quit);
    ed.run_ex("qa");
    ed.type_keys("j<CR>");
    assert!(ed.quit);
    ed.plugins.stop();
    ed.quit = false;
    ed.run_ex("qa");
    assert!(ed.quit, "nothing runs any more");
}

/// A plugin that panics is caught only while panics unwind. `cargo test`
/// ignores the profile's setting, so this reads it.
#[test]
fn release_builds_unwind() {
    let manifest: toml::Table = include_str!("../Cargo.toml").parse().unwrap();
    for (name, profile) in manifest["profile"].as_table().unwrap() {
        let panic = profile.get("panic").and_then(|p| p.as_str());
        assert_ne!(panic, Some("abort"), "profile {name}");
    }
    assert_eq!(manifest["profile"]["release"]["panic"].as_str(), Some("unwind"));
}

#[test]
fn post_write_edits_prevent_quitting() {
    struct After;
    impl Plugin for After {
        fn event(&mut self, ev: &Event, host: &mut dyn Host) {
            if matches!(ev, Event::Write { .. }) {
                host.edit(&mut |edit| {
                    edit.replace((0, 0), (0, 0), "post ");
                });
            }
        }
    }
    static AFTER: PluginSpec = PluginSpec {
        name: "after",
        events: &[EventKind::Write],
        new: |_| Ok(Box::new(After)),
        ..PluginSpec::NONE
    };
    for command in ["wq", "wq!", "wqa", "wqa!"] {
        let dir = scratch("post-write");
        let (mut ed, _) = editor(&dir, "one\n", "plugins = [\"after\"]", &[&AFTER]);
        ed.plugin_tick();
        ed.type_keys("A!<Esc>");
        ed.run_ex(command);
        assert!(!ed.quit && ed.doc.is_modified());
        assert_eq!(ed.doc.text.to_string(), "post one!");
        assert_eq!(fs::read_to_string(dir.join("file.txt")).unwrap(), "one!\n");
    }
}
