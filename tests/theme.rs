//! The theme page: a temporary theme on one file, every value open to change.

use std::path::Path;

use bvm::config::Config;
use bvm::document::Document;
use bvm::editor::{Editor, Mode};
use bvm::explorer::Focus;
use bvm::theme_view::Item;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind as Kind};
use ratatui::style::Color;
use ropey::Rope;

const DUSK: Color = Color::Rgb(0x27, 0x28, 0x39);
const NEW: Color = Color::Rgb(0x12, 0x34, 0x56);

fn editor(style: &str) -> Editor {
    let mut doc = Document::empty();
    doc.text = Rope::from_str("one\ntwo\n");
    let mut ed = Editor::new(doc);
    ed.regs.use_clipboard = false;
    let mut cfg = Config::load(Path::new("/nonexistent"));
    for o in "showtabline=0 nonu nornu signcolumn=no nocursorline mouse ftw=34".split(' ') {
        cfg.options.set(o).unwrap();
    }
    cfg.options.set(&format!("editorstyle={style}")).unwrap();
    ed.apply_config(&cfg);
    ed.settle_style();
    ed
}

fn draw(ed: &mut Editor) -> Buffer {
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 30)).unwrap();
    term.draw(|f| bvm::ui::draw(f, ed)).unwrap();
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
    assert!(page(&mut ed)[0].contains("Theme: default (temporary)"));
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
    let dir = std::env::temp_dir().join(format!("bvm-theme-{}", std::process::id()));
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
