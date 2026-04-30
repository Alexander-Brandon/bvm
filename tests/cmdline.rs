//! Command-line history and Tab completion.

use std::path::PathBuf;

use mmte::document::Document;
use mmte::editor::{Editor, Mode};
use ropey::Rope;

fn editor() -> Editor {
    let mut ed = Editor::new(Document::empty());
    ed.doc.text = Rope::from_str("one\ntwo\nthree");
    ed.regs.use_clipboard = false;
    ed
}

fn line(ed: &Editor) -> String {
    match &ed.mode {
        Mode::CmdLine { kind, text } => format!("{kind}{text}"),
        _ => String::new(),
    }
}

#[test]
fn up_and_down_match_what_was_typed() {
    let mut ed = editor();
    ed.type_keys(":set nu<CR>:s/x/y/<CR>:set ts=4<CR>:nohl<CR>");
    ed.type_keys(":s<Up>");
    assert_eq!(line(&ed), ":set ts=4");
    ed.type_keys("<Up>");
    assert_eq!(line(&ed), ":s/x/y/");
    ed.type_keys("<Up>");
    assert_eq!(line(&ed), ":set nu");
    ed.type_keys("<Up>");
    assert_eq!(line(&ed), ":set nu", "nothing older starts with s");
    ed.type_keys("<Down><Down>");
    assert_eq!(line(&ed), ":set ts=4");
    ed.type_keys("<Down>");
    assert_eq!(line(&ed), ":s", "past the newest: the line as typed");
    // Ctrl-p takes every entry, whatever was typed.
    ed.type_keys("<C-p>");
    assert_eq!(line(&ed), ":nohl");
    // Typing ends browsing: Up then starts again from the new text.
    ed.type_keys("<Esc>:set<Up>x<Up>");
    assert_eq!(line(&ed), ":set ts=4x");
}

#[test]
fn searches_have_their_own_history() {
    let mut ed = editor();
    ed.type_keys("/two<CR>:set nu<CR>?thr<CR>");
    ed.type_keys("/<Up>");
    assert_eq!(line(&ed), "/thr");
    ed.type_keys("<Up>");
    assert_eq!(line(&ed), "/two");
    ed.type_keys("<Esc>:<Up>");
    assert_eq!(line(&ed), ":set nu");
}

#[test]
fn history_is_kept_between_sessions() {
    let dir: PathBuf = std::env::temp_dir().join(format!("mmte-hist-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut a = editor();
    a.set_state_dir(Some(dir.clone()));
    a.regs.use_clipboard = false;
    let mut b = editor();
    b.set_state_dir(Some(dir.clone()));
    b.regs.use_clipboard = false;
    a.type_keys(":set nu<CR>");
    b.type_keys(":set ts=8<CR>");
    // A third session sees both, newest last.
    let mut c = editor();
    c.set_state_dir(Some(dir.clone()));
    c.regs.use_clipboard = false;
    c.type_keys(":<Up>");
    assert_eq!(line(&c), ":set ts=8");
    c.type_keys("<Up>");
    assert_eq!(line(&c), ":set nu");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tab_completes_commands_options_and_themes() {
    let mut ed = editor();
    ed.type_keys(":colo<Tab>");
    assert_eq!(line(&ed), ":colorscheme");
    ed.type_keys(" <Tab>");
    assert_eq!(line(&ed), ":colorscheme default");
    assert_eq!(ed.wild.as_ref().unwrap().items, ["default", "terminal"]);
    ed.type_keys("<Tab>");
    assert_eq!(line(&ed), ":colorscheme terminal");
    ed.type_keys("<Tab>");
    assert_eq!(line(&ed), ":colorscheme ", "past the last: as typed");
    ed.type_keys("<S-Tab>");
    assert_eq!(line(&ed), ":colorscheme terminal");
    ed.type_keys("<Esc>:set hls<Tab>");
    assert_eq!(line(&ed), ":set hlsearch");
    ed.type_keys("<Esc>:set nohls<Tab>");
    assert_eq!(line(&ed), ":set nohlsearch");
    // A range before the command is kept.
    ed.type_keys("<Esc>:1,2subs<Tab>");
    assert_eq!(line(&ed), ":1,2substitute");
    // Typing after a completion keeps it and goes on.
    ed.type_keys("<Esc>:noh<Tab><CR>");
    assert!(ed.wild.is_none());
    assert!(!matches!(ed.mode, Mode::CmdLine { .. }));
}

#[test]
fn tab_completes_paths() {
    let mut ed = editor();
    // Tests run in the package folder.
    ed.type_keys(":e sr<Tab>");
    assert_eq!(line(&ed), ":e src/");
    ed.type_keys("cmdl<Tab>");
    assert_eq!(line(&ed), ":e src/cmdline.rs");
    ed.type_keys("<Esc>:e Cargo.<Tab>");
    assert_eq!(line(&ed), ":e Cargo.lock");
    ed.type_keys("<Tab>");
    assert_eq!(line(&ed), ":e Cargo.toml");
    // Hidden files only when asked for.
    ed.type_keys("<Esc>:e .gi<Tab>");
    assert!(line(&ed).starts_with(":e .git"));
    ed.type_keys("<Esc>:E sr<Tab>");
    assert_eq!(line(&ed), ":E src/");
    ed.type_keys("<Esc>:e zzz_nothing<Tab>");
    assert_eq!(line(&ed), ":e zzz_nothing");
}

#[test]
fn a_command_name_with_an_underscore() {
    let mut ed = editor();
    ed.type_keys(":Session_<Tab>");
    assert_eq!(line(&ed), ":Session_Delete");
    // Elsewhere it can still be what a pattern is put between.
    ed.type_keys("<Esc>:g_two_d<CR>");
    assert_eq!(ed.doc.text.to_string(), "one\nthree");
    ed.type_keys(":%s_e_E_g<CR>");
    assert_eq!(ed.doc.text.to_string(), "onE\nthrEE");
}
