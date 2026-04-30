//! The theme page: every value open to change, on one file until it is saved. And the
//! themes to choose from.

use std::path::{Path, PathBuf};

use mmte::api::PluginSpec;
use mmte::config::Config;
use mmte::document::Document;
use mmte::editor::{Editor, Mode};
use mmte::explorer::Focus;
use mmte::plugins::Plugins;
use mmte::theme_view::Item;
use ratatui_core::buffer::Buffer;
use ratatui_core::style::Color;
use ratatui_crossterm::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind as Kind};
use ropey::Rope;

const DUSK: Color = Color::Rgb(0x27, 0x28, 0x39);
const NEW: Color = Color::Rgb(0x12, 0x34, 0x56);

fn editor(style: &str) -> Editor {
    let mut doc = Document::empty();
    doc.text = Rope::from_str("one\ntwo\n");
    let mut ed = Editor::new(doc);
    ed.regs.use_clipboard = false;
    let mut cfg = Config::load(Path::new("/nonexistent"));
    for o in "showtabline=0 nonu nornu signcolumn=no nocursorline mouse ftw=34 dock dockside=bottom".split(' ') {
        cfg.options.set(o).unwrap();
    }
    cfg.options.set(&format!("editorstyle={style}")).unwrap();
    ed.apply_config(&cfg);
    ed.settle_style();
    ed
}

fn draw(ed: &mut Editor) -> Buffer {
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(90, 30)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
    term.backend().buffer().clone()
}

/// The page's rows, right of its line.
fn page(ed: &mut Editor) -> Vec<String> {
    let buf = draw(ed);
    (0..28)
        .map(|y| (57..90).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

/// Selects `item` by moving down to it.
fn select(ed: &mut Editor, item: Item) {
    let name = format!("{item:?}");
    ed.type_keys("g");
    for _ in 0..400 {
        if ed.theme_view.selected() == Some(&item) {
            return;
        }
        ed.type_keys("j");
    }
    panic!("no {name}");
}

fn click(ed: &mut Editor, x: u16, y: u16) {
    draw(ed);
    for kind in [Kind::Down(MouseButton::Left), Kind::Up(MouseButton::Left)] {
        ed.handle_mouse(MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        });
    }
}

fn background() -> Item {
    Item::Value("ui", "background".into(), "fg")
}

#[test]
fn starts_as_the_theme_in_use_and_goes_when_closed() {
    let mut ed = editor("keyboard");
    let before = draw(&mut ed);
    ed.type_keys(":Theme<CR>");
    let buf = draw(&mut ed);
    assert_eq!(buf[(0, 0)], before[(0, 0)], "the same until something changes");
    assert!(page(&mut ed)[0].contains("Theme: default ▾ "));
    select(&mut ed, background());
    ed.type_keys("<CR>12345");
    assert_eq!(draw(&mut ed)[(0, 0)].bg, DUSK, "not before the sixth digit");
    ed.type_keys("6");
    assert_eq!(draw(&mut ed)[(0, 0)].bg, NEW, "live from the sixth");
    ed.type_keys("<CR>");
    let buf = draw(&mut ed);
    assert_eq!((buf[(0, 0)].bg, buf[(20, 9)].bg), (NEW, NEW));
    // The status line isn't the file, and the theme itself hasn't changed.
    assert_eq!(buf[(40, 28)].bg, before[(40, 28)].bg);
    assert_eq!(ed.theme.base.bg, Some(DUSK));
    // Esc goes back to the text and keeps the page; its keys are the file's again.
    ed.type_keys("<Esc>x");
    assert_eq!(ed.doc.text.to_string().lines().next(), Some("ne"));
    assert!(ed.theme_shown() && draw(&mut ed)[(0, 0)].bg == NEW);
    ed.type_keys(":Theme<CR>q");
    assert!(!ed.theme_shown() && ed.focus == Focus::Editor);
    assert_eq!(draw(&mut ed)[(0, 0)].bg, DUSK);
    // Opened again, it is a fresh copy.
    ed.type_keys(":Theme<CR>");
    assert!(!ed.theme_view.changed());
    assert_eq!(draw(&mut ed)[(0, 0)].bg, DUSK);
}

#[test]
fn only_the_file_it_was_opened_on() {
    let dir = std::env::temp_dir().join(format!("mmte-theme-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for f in ["a.txt", "b.txt"] {
        std::fs::write(dir.join(f), "text\n").unwrap();
    }
    let mut ed = editor("keyboard");
    ed.run_ex(&format!("e {}", dir.join("a.txt").display()));
    ed.type_keys(":Theme<CR>");
    select(&mut ed, background());
    ed.type_keys("<CR>123456<CR><Esc>");
    ed.run_ex(&format!("vs {}", dir.join("b.txt").display()));
    let buf = draw(&mut ed);
    let name = |ed: &Editor| ed.doc.path.as_ref().unwrap().file_name().unwrap().to_owned();
    assert_eq!(name(&ed), "b.txt");
    let row: Vec<Color> = (0..56).map(|x| buf[(x, 5)].bg).collect();
    assert!(row.contains(&NEW) && row.contains(&DUSK), "one of each: {row:?}");
    ed.run_ex("only");
    assert_eq!(draw(&mut ed)[(0, 0)].bg, DUSK);
    ed.run_ex(&format!("e {}", dir.join("a.txt").display()));
    assert_eq!(draw(&mut ed)[(0, 0)].bg, NEW);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn every_value_can_be_changed() {
    let mut ed = editor("keyboard");
    ed.type_keys(":Theme<CR>");
    // Fold every key out, then change each colour and switch in turn.
    let mut seen = 0;
    let mut last = None;
    while ed.theme_view.selected() != last.as_ref() || last.is_none() {
        draw(&mut ed);
        last = ed.theme_view.selected().cloned();
        let item = last.clone().unwrap();
        match &item {
            Item::Key(..) => ed.type_keys("<CR>"),
            Item::Value(.., v) if !matches!(*v, "fg" | "bg") => {
                let old = ed.theme_view.value(&item);
                ed.type_keys("<CR>");
                assert_ne!(ed.theme_view.value(&item), old, "{item:?}");
                seen += 1;
            }
            _ => {
                ed.type_keys("<CR>a1B2c3<CR>");
                assert_eq!(ed.theme_view.value(&item), "#a1b2c3", "{item:?}");
                seen += 1;
            }
        }
        ed.type_keys("j");
    }
    assert!(seen > 600, "{seen}");
    // And all of it can be taken back.
    for _ in 0..seen {
        assert!(ed.theme_view.changed());
        ed.type_keys("u");
    }
    assert!(!ed.theme_view.changed());
    assert_eq!(ed.theme_view.value(&background()), "#272839");
    let kind = Item::Value("ui", "menu.kind".into(), "fg");
    assert_eq!(ed.theme_view.value(&kind), "#7fa6f0");
}

#[test]
fn typing_a_colour() {
    let mut ed = editor("keyboard");
    ed.type_keys(":Theme<CR>");
    let azure = Item::Palette("azure".into());
    let keyword = Item::Value("ui", "menu.kind".into(), "fg");
    select(&mut ed, azure.clone());
    assert_eq!(ed.theme_view.value(&azure), "#7fa6f0");
    // Too short is refused and stays to be finished; Esc puts the old one back.
    ed.type_keys("<CR>12<CR>");
    assert!(page(&mut ed)[1].contains("Needs 6 hex digits"));
    ed.type_keys("3456<Esc>");
    assert_eq!(ed.theme_view.value(&azure), "#7fa6f0");
    // A palette colour reaches what uses it, and can't be taken out.
    ed.type_keys("<CR>123456<CR>");
    assert_eq!(ed.theme_view.value(&keyword), "#123456");
    ed.type_keys("<CR><C-u><CR>");
    assert!(page(&mut ed)[1].contains("can't be empty"));
    ed.type_keys("<Esc>u");
    assert_eq!(ed.theme_view.value(&azure), "#7fa6f0");
    // A key with nothing of its own keeps its parent's look when changed, and
    // goes back to it when emptied. Pasting works, # and all.
    select(&mut ed, Item::Key("syntax", "comment".into()));
    ed.type_keys("<CR>");
    let comment = Item::Value("syntax", "comment".into(), "fg");
    select(&mut ed, comment.clone());
    ed.type_keys("<CR>");
    ed.handle_paste("#ABCDEF\n");
    ed.type_keys("<CR>");
    assert_eq!(ed.theme_view.value(&comment), "#abcdef");
    let italic = Item::Value("syntax", "comment".into(), "italic");
    assert_eq!(ed.theme_view.value(&italic), "on");
    ed.type_keys("<CR><C-u><CR>");
    assert_eq!(ed.theme_view.value(&comment), "");
}

#[test]
fn with_the_mouse_in_the_mouse_style() {
    let mut ed = editor("mouse");
    ed.run_ex("Theme");
    let rows = page(&mut ed);
    let y = rows.iter().position(|r| r.contains("azure")).unwrap() as u16;
    click(&mut ed, 60, y);
    ed.type_keys("123456");
    // Clicking another value keeps a whole colour.
    click(&mut ed, 60, y + 1);
    assert_eq!(ed.theme_view.value(&Item::Palette("azure".into())), "#123456");
    ed.type_keys("<Esc>");
    // Back in the text, typing goes there.
    click(&mut ed, 1, 0);
    ed.type_keys("z");
    assert_eq!((ed.doc.text.to_string().contains('z'), &ed.mode), (true, &Mode::Insert));
    assert!(ed.theme_shown());
    // One view at a time.
    ed.focus_tree();
    assert!(!ed.theme_shown());
}

const MINE: &str = "# My own.\n[palette]\nyellow = \"#ffff00\" # sunny\n\n[ui]\nbackground = \"#101010\"\n\n\
    [syntax]\nstring = \"yellow\"\n";

static DAWN: PluginSpec = PluginSpec {
    name: "dawn",
    about: "a theme",
    themes: &[("sunrise", "[ui]\nbackground = \"#abcdef\"\n"), ("mine", "[ui]\n")],
    new: mmte::api::themes_only,
    ..PluginSpec::NONE
};

/// An editor with a config folder of its own, which has the theme `mine`.
fn with_themes(name: &str, config: &str) -> (Editor, PathBuf) {
    let dir = std::env::temp_dir().join(format!("mmte-themes-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("themes")).unwrap();
    std::fs::write(dir.join("themes/mine.toml"), MINE).unwrap();
    std::fs::write(dir.join("config.toml"), config).unwrap();
    let specs: &[&'static PluginSpec] = &[&DAWN];
    let mut ed = editor("keyboard");
    ed.plugins = Plugins::new(specs);
    let mut cfg = Config::load_with(&dir, specs);
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
    for o in "showtabline=0 nonu nornu signcolumn=no nocursorline mouse ftw=34 dock dockside=bottom".split(' ') {
        cfg.options.set(o).unwrap();
    }
    ed.apply_config(&cfg);
    (ed, dir)
}

fn yellow() -> Item {
    Item::Palette("yellow".into())
}

fn said(ed: &Editor) -> String {
    ed.message.as_ref().map(|m| m.text.clone()).unwrap_or_default()
}

#[test]
fn choosing_one() {
    let (mut ed, dir) = with_themes("choose", "plugins = [\"dawn\"]\n");
    let names: Vec<String> = ed.themes().into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["default", "mine", "sunrise", "terminal"]);
    assert_eq!(ed.themes()[1].1, "themes folder (another plugin dawn)");
    ed.type_keys(":Themes<CR>sunr<CR>");
    assert_eq!(
        (ed.theme.name.as_str(), ed.theme.base.bg),
        ("sunrise", Some(Color::Rgb(0xab, 0xcd, 0xef)))
    );
    // From the page, which goes on with the one chosen.
    ed.type_keys(":Theme<CR>tmine<CR>");
    assert_eq!(ed.theme.name, "mine");
    assert!(page(&mut ed)[0].contains("Theme: mine"));
    assert_eq!(ed.theme_view.value(&yellow()), "#ffff00");
    // It is what mmte starts with from now on, and all else in config.toml is as it was.
    let config = || std::fs::read_to_string(dir.join("config.toml")).unwrap();
    assert_eq!(config(), "theme = \"mine\"\nplugins = [\"dawn\"]\n");
    assert_eq!(Config::load_with(&dir, &[&DAWN]).theme.name, "mine");
    // `:colorscheme` only tries one.
    ed.type_keys(":colorscheme terminal<CR>");
    assert!(ed.theme.name == "terminal" && config().contains("mine"));
    // And by a click on its title.
    click(&mut ed, 62, 0);
    assert!(ed.ide.menu.is_some());
    ed.type_keys("defau<CR>");
    assert_eq!(ed.theme.name, "default");
    assert!(config().starts_with("theme = \"default\"\n"));
    // Not when config.toml is being worked on and can't be read.
    std::fs::write(dir.join("config.toml"), "theme = ").unwrap();
    ed.type_keys(":Themes<CR>mine<CR>");
    assert_eq!((ed.theme.name.as_str(), config().as_str()), ("mine", "theme = "));
    assert!(said(&ed).contains("only on until mmte quits"));
    // One of a plugin can be what mmte starts with, but only while the plugin is on.
    std::fs::write(dir.join("config.toml"), "theme = \"sunrise\"\nplugins = [\"dawn\"]\n").unwrap();
    assert_eq!(Config::load_with(&dir, &[&DAWN]).theme.name, "sunrise");
    std::fs::write(dir.join("config.toml"), "theme = \"sunrise\"\n").unwrap();
    assert_eq!(Config::load_with(&dir, &[&DAWN]).errors.len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn changing_one_in_place() {
    let (mut ed, dir) = with_themes("place", "theme = \"mine\"\n");
    let file = dir.join("themes/mine.toml");
    ed.type_keys(":Theme<CR>");
    select(&mut ed, yellow());
    ed.type_keys("<CR>ff0000<CR>");
    assert!(page(&mut ed)[0].contains("(not saved)"));
    // Only a save keeps it.
    ed.type_keys("q");
    assert!(said(&ed).contains("unsaved changes to mine are gone"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), MINE);
    ed.type_keys(":Theme<CR>");
    select(&mut ed, yellow());
    ed.type_keys("<CR>ff0000<CR>s");
    assert!(said(&ed).starts_with("saved "), "{}", said(&ed));
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        MINE.replace("ffff00", "ff0000")
    );
    assert!(!page(&mut ed)[0].contains("(not saved)"));
    assert_eq!(ed.theme.syntax("string").unwrap().fg, Some(Color::Rgb(255, 0, 0)));
    // Undo reaches past the save, and is a change again.
    ed.type_keys("u");
    assert!(ed.theme_view.changed());
    // Changed by something else since: not without being told to.
    std::fs::write(&file, "[ui]\n").unwrap();
    ed.type_keys("s");
    assert!(said(&ed).contains("changed elsewhere"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "[ui]\n");
    ed.type_keys(":Theme_Save!<CR>");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), MINE);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn changing_a_copy() {
    let (mut ed, dir) = with_themes("copy", "theme = \"mine\"\n");
    let new = dir.join("themes/new.toml");
    ed.type_keys(":Theme<CR>cMine<CR>");
    assert!(said(&ed).contains("theme called mine already"));
    ed.type_keys("c../x<CR>");
    assert!(said(&ed).contains("letters, digits"));
    ed.type_keys("cnew<CR>");
    assert!(page(&mut ed)[0].contains("Theme: new ▾ (not saved)"));
    select(&mut ed, yellow());
    ed.type_keys("<CR>00ff00<CR>");
    assert!(!new.exists() && ed.theme.name == "mine", "not before it is saved");
    ed.type_keys("s");
    assert_eq!(std::fs::read_to_string(&new).unwrap(), MINE.replace("ffff00", "00ff00"));
    assert_eq!(std::fs::read_to_string(dir.join("themes/mine.toml")).unwrap(), MINE);
    assert_eq!(ed.theme.name, "new");
    assert_eq!(Config::load(&dir).theme.name, "new", "what mmte starts with now");
    // In one go, and from one of mmte's own, which stays as it is.
    ed.type_keys(":colorscheme default<CR>:Theme_Save other<CR>");
    assert_eq!(ed.theme.name, "other");
    assert!(dir.join("themes/other.toml").exists() && !dir.join("themes/default.toml").exists());
    // Changed in place, one of mmte's own gets a file that is used from then on.
    ed.type_keys(":colorscheme default<CR>");
    select(&mut ed, background());
    ed.type_keys("<CR>123456<CR>s");
    assert_eq!(Config::load(&dir).errors, [""; 0]);
    ed.type_keys("q:colorscheme default<CR>");
    assert_eq!(ed.theme.base.bg, Some(NEW));
    let _ = std::fs::remove_dir_all(dir);
}
