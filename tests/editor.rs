//! Files, persistent undo, global marks,
//! quitting, and the phase gates.

use std::fs;
use std::path::{Path, PathBuf};

use mmte::document::Document;
use mmte::editor::{Editor, Mode};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mmte-it-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn open(dir: &Path, file: &str) -> Editor {
    let state = dir.join("state");
    let mut ed = Editor::new(Document::open(&dir.join(file), Some(state.join("undo"))).unwrap());
    ed.set_state_dir(Some(state));
    ed.regs.use_clipboard = false;
    ed
}

/// Phase 1 gate: edit and save a file; undo survives a restart.
#[test]
fn undo_survives_restart() {
    let dir = scratch("gate1");
    fs::write(dir.join("notes.txt"), "first line\n").unwrap();
    let mut ed = open(&dir, "notes.txt");
    ed.type_keys("osecond line<Esc>:wq<CR>");
    assert!(ed.quit);
    assert_eq!(
        fs::read_to_string(dir.join("notes.txt")).unwrap(),
        "first line\nsecond line\n"
    );

    let mut ed = open(&dir, "notes.txt");
    ed.type_keys("u");
    assert_eq!(ed.doc.text.to_string(), "first line");
    ed.type_keys(":w<CR>");
    assert_eq!(fs::read_to_string(dir.join("notes.txt")).unwrap(), "first line\n");
}

#[test]
fn quit_guards_unsaved_changes() {
    let dir = scratch("quit");
    fs::write(dir.join("a.txt"), "a\n").unwrap();
    let mut ed = open(&dir, "a.txt");
    ed.type_keys("x:q<CR>");
    assert!(!ed.quit);
    assert!(ed.message.as_ref().unwrap().error);
    ed.type_keys(":q!<CR>");
    assert!(ed.quit);
}

#[test]
fn global_marks_cross_files_and_restarts() {
    let dir = scratch("marks");
    fs::write(dir.join("a.txt"), "a1\na2\na3\n").unwrap();
    fs::write(dir.join("b.txt"), "b1\nb2\n").unwrap();
    let mut ed = open(&dir, "a.txt");
    ed.type_keys("jjmA");
    // Lines added above the mark move it.
    ed.type_keys("ggOnew<Esc>:w<CR>");
    let b = dir.join("b.txt").display().to_string();
    ed.type_keys(&format!(":e {b}<CR>"));
    assert_eq!(ed.doc.text.to_string(), "b1\nb2");
    ed.type_keys("'A");
    assert_eq!(ed.doc.text.line(ed.line()).to_string(), "a3");
    ed.type_keys(":q<CR>");
    assert!(ed.quit);

    // A new session in the other file still knows the mark.
    let mut ed = open(&dir, "b.txt");
    ed.type_keys("`A");
    assert!(ed.doc.path.as_ref().unwrap().ends_with("a.txt"));
    assert_eq!(ed.line(), 3);
}

#[test]
fn edit_parks_changed_files() {
    let dir = scratch("edit");
    fs::write(dir.join("a.txt"), "a\n").unwrap();
    fs::write(dir.join("b.txt"), "b\n").unwrap();
    let mut ed = open(&dir, "a.txt");
    let a = dir.join("a.txt").display().to_string();
    let b = dir.join("b.txt").display().to_string();
    // 'hidden' (on by default): the changed file waits in the background.
    ed.type_keys(&format!("x:e {b}<CR>"));
    assert_eq!(ed.doc.text.to_string(), "b");
    ed.type_keys(":q<CR>");
    assert!(!ed.quit);
    assert!(ed.message.as_ref().unwrap().text.starts_with("E162"));
    // Coming back finds it as it was, undo included; Ctrl-o goes back too.
    ed.type_keys(&format!(":e {a}<CR>"));
    assert_eq!(ed.doc.text.to_string(), "");
    ed.type_keys("u");
    assert_eq!(ed.doc.text.to_string(), "a");
    ed.type_keys("x:wa<CR>");
    assert_eq!(fs::read_to_string(&a).unwrap(), "\n");

    // Without 'hidden', E37, unless forced.
    ed.type_keys(&format!(":set nohidden<CR>ix<Esc>:e {b}<CR>"));
    assert_eq!(ed.doc.text.to_string(), "x");
    assert!(ed.message.as_ref().unwrap().text.starts_with("E37"));
    ed.type_keys(&format!(":e! {b}<CR>"));
    assert_eq!(ed.doc.text.to_string(), "b");
    ed.type_keys(":q<CR>");
    assert!(ed.quit, "the forced switch dropped a.txt's changes");
}

#[test]
fn jump_list_across_files() {
    let dir = scratch("jumps");
    fs::write(dir.join("a.txt"), "1\n2\n3\n4\n5\n").unwrap();
    fs::write(dir.join("b.txt"), "b1\nb2\n").unwrap();
    let mut ed = open(&dir, "a.txt");
    let b = dir.join("b.txt").display().to_string();
    ed.type_keys("3G");
    // Global marks jump across files and go on the jump list.
    ed.type_keys(&format!(":e {b}<CR>jmBgg"));
    ed.type_keys(&format!(":e {}<CR>", dir.join("a.txt").display()));
    assert_eq!(ed.line(), 2, "the parked file keeps its cursor");
    ed.type_keys("`B");
    assert!(ed.doc.path.as_ref().unwrap().ends_with("b.txt"));
    ed.type_keys("<C-o>");
    assert!(ed.doc.path.as_ref().unwrap().ends_with("a.txt"));
    assert_eq!(ed.line(), 2);
    ed.type_keys("<Tab>");
    assert!(ed.doc.path.as_ref().unwrap().ends_with("b.txt"));
    assert_eq!(ed.line(), 1);
}

#[test]
fn write_as_and_x() {
    let dir = scratch("write");
    let mut ed = Editor::new(Document::empty());
    let path = dir.join("new.txt").display().to_string();
    ed.type_keys(&format!("ihello<Esc>:w {path}<CR>"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "hello\n");
    ed.type_keys(":x<CR>");
    assert!(ed.quit);
}

#[test]
fn search_highlight_and_noh() {
    let mut ed = Editor::new(Document::empty());
    ed.type_keys("ifoo bar foo<Esc>0/foo<CR>");
    assert!(ed.hl_search);
    assert_eq!(ed.col(), 8);
    ed.type_keys(":noh<CR>");
    assert!(!ed.hl_search);
    ed.type_keys("n");
    assert!(ed.hl_search);
}

#[test]
fn recording_shows_and_stops() {
    let mut ed = Editor::new(Document::empty());
    ed.type_keys("qa");
    assert_eq!(ed.recording.as_ref().map(|r| r.0), Some('a'));
    ed.type_keys("ihi<Esc>q");
    assert!(ed.recording.is_none());
    assert_eq!(ed.regs.get('a').unwrap().text, "ihi\u{1b}");
}

#[test]
fn modes_and_pending_keys() {
    let mut ed = Editor::new(Document::empty());
    ed.type_keys("2d");
    assert_eq!(ed.pending, "2d");
    ed.type_keys("<Esc>");
    assert!(ed.pending.is_empty());
    ed.type_keys("v");
    assert!(matches!(ed.mode, Mode::Visual(_)));
    ed.type_keys("<Esc>:");
    assert!(matches!(ed.mode, Mode::CmdLine { kind: ':', .. }));
}

#[test]
fn set_options() {
    let mut ed = Editor::new(Document::empty());
    ed.type_keys(":set ts=8 et<CR>i<Tab><Esc>");
    assert_eq!(ed.doc.text.to_string(), "        ");
    ed.type_keys(":set ts?<CR>");
    assert_eq!(ed.message.as_ref().unwrap().text, "  tabstop=8");
}

/// A config folder with these files, loaded the way main.rs does.
fn configured(name: &str, files: &[(&str, &str)], doc_file: &str, text: &str) -> Editor {
    let dir = scratch(name);
    for (f, t) in files {
        fs::write(dir.join(f), t).unwrap();
    }
    let cfg = mmte::config::Config::load(&dir);
    let mut doc = Document::empty();
    doc.path = Some(dir.join(doc_file));
    doc.text = ropey::Rope::from_str(text);
    let mut ed = Editor::new(doc);
    ed.regs.use_clipboard = false;
    ed.apply_config(&cfg);
    ed
}

const BINDINGS: &str = r#"
[keys]
leader = "space"

[keys.normal]
"<leader>w" = ":s/a/A/g"
"<leader>e" = { keys = "x" }
"<leader>ed" = "lsp.definition"
Q = { keys = "dd" }
"<leader>r" = "config.reload"

[keys.insert]
jk = { keys = "<Esc>" }
"#;

#[test]
fn key_bindings() {
    let mut ed = configured("keys", &[("config.toml", BINDINGS)], "a.txt", "abc\nline two\nthird");
    // An ex command binding.
    ed.type_keys(" w");
    assert_eq!(ed.doc.text.line(0).to_string(), "Abc\n");
    // Not a binding after all: the space moves right, then x deletes.
    ed.type_keys(" x");
    assert_eq!(ed.doc.text.line(0).to_string(), "Ac\n");
    // A key binding to keys, which are not bound again.
    ed.type_keys("Q");
    assert_eq!(ed.doc.text.to_string(), "line two\nthird");
    // Insert mode: jk leaves; a lone j is typed once the next key shows it isn't jk.
    ed.type_keys("0ijjajk");
    assert_eq!(ed.doc.text.line(0).to_string(), "jjaline two\n");
    assert!(matches!(ed.mode, Mode::Normal));
    // An LSP action in a file with no language server says so.
    ed.type_keys(" ed");
    assert!(ed.message.as_ref().unwrap().text.contains("no language server"));
    // " e" is a binding and the start of " ed": it waits, then runs after 'timeoutlen'.
    ed.opts.timeoutlen = 0;
    ed.type_keys("0 e");
    assert_eq!(ed.map_pending, " e");
    std::thread::sleep(std::time::Duration::from_millis(2));
    ed.on_timeout();
    assert!(ed.map_pending.is_empty());
    assert_eq!(ed.doc.text.line(0).to_string(), "jaline two\n");
    // Bindings apply only at the start of a command: here Q is just an invalid motion.
    ed.type_keys("dQ");
    assert_eq!(ed.doc.text.line(0).to_string(), "jaline two\n");
    // Macros record typed keys and replay them through bindings.
    ed.type_keys("qaQq");
    assert_eq!(ed.doc.text.to_string(), "third");
    ed.type_keys("Oone<CR>two<Esc>gg@a");
    assert_eq!(ed.doc.text.to_string(), "two\nthird");
    ed.type_keys(" r");
    assert!(ed.reload_requested);
}

#[test]
fn smart_indent() {
    let cfg = "[options]\nsmart_indent = true\nexpand_tab = true\nshift_width = 2\ntab_stop = 2\n";
    let mut ed = configured("smartindent", &[("config.toml", cfg)], "a.c", "");
    // Typed in full here, with the closing brackets.
    ed.opts.autopairs = false;
    ed.type_keys("iint f() {<CR>return (<CR>1<CR>);<CR>}<Esc>");
    assert_eq!(ed.doc.text.to_string(), "int f() {\n  return (\n    1\n  );\n}");
    // Enter between a pair puts the closing bracket on its own line.
    let mut ed = configured("smartindent2", &[("config.toml", cfg)], "a.c", "x = {}");
    ed.type_keys("$i<CR>a: 1<Esc>");
    assert_eq!(ed.doc.text.to_string(), "x = {\n  a: 1\n}");
    // o after an opening bracket indents.
    ed.type_keys("ggob<Esc>");
    assert_eq!(ed.doc.text.line(1).to_string(), "  b\n");
}

#[test]
fn per_language_settings() {
    let langs = "[[language]]\nname = \"rust\"\ntab_width = 2\nexpand_tab = true\n";
    let cfg = "[options]\ntab_stop = 8\n";
    let ed = configured(
        "perlang",
        &[("config.toml", cfg), ("languages.toml", langs)],
        "m.rs",
        "",
    );
    assert_eq!(ed.language.as_deref(), Some("rust"));
    assert_eq!((ed.opts.tabstop, ed.opts.shiftwidth, ed.opts.expandtab), (2, 2, true));
    let ed = configured(
        "perlang2",
        &[("config.toml", cfg), ("languages.toml", langs)],
        "m.txt",
        "",
    );
    assert_eq!((ed.opts.tabstop, ed.opts.expandtab), (8, false));
}

#[test]
fn config_problems_show_on_start() {
    let cfg = "theme = \"missing\"\n[options]\nscrolloff = 2\nwhat = 1\n";
    let ed = configured("cfgerr", &[("config.toml", cfg)], "a.txt", "");
    let msg = ed.message.as_ref().unwrap();
    assert!(msg.error && msg.text.contains("and 1 more"), "{}", msg.text);
    assert_eq!(ed.opts.scrolloff, 2, "the good options still apply");
}

#[test]
fn unnamedplus_puts_from_plus() {
    let cfg = "[options]\nclipboard = \"unnamedplus\"\n";
    let mut ed = configured("clip", &[("config.toml", cfg)], "a.txt", "one\ntwo");
    ed.type_keys("yyjp");
    assert_eq!(ed.doc.text.to_string(), "one\ntwo\none");
    assert_eq!(ed.regs.get('+').unwrap().text, "one");
}

/// The default config mmte ships must load cleanly, with the example
/// languages.toml beside it.
#[test]
fn default_config_loads() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/config");
    assert!(!dir.join("config.toml").exists());
    let cfg = mmte::config::Config::load_or_default(&dir, mmte::plugins::BUILT_IN);
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
    assert_eq!(cfg.theme.name, "default");
    assert!(cfg.options.smartindent && cfg.options.clipboard_has("unnamedplus"));
    assert_eq!(cfg.options.signcolumn, "yes");
    assert_eq!(cfg.languages.get("rust").unwrap().tab_width, Some(4));
    // Grammars and plugins are opt in.
    assert!(cfg.install.is_empty() && cfg.plugins.is_empty());
    use mmte::keymap::{Action, Lookup, MapMode};
    let named = |mode, keys: &str| match cfg.keymap.lookup(mode, &mmte::keys::parse(keys)) {
        Lookup::Exact(Action::Named(n), _) => Some(*n),
        _ => None,
    };
    assert_eq!(named(MapMode::Normal, " ff"), Some("find.files"));
    assert_eq!(named(MapMode::Normal, " em"), Some("lsp.format"));
    assert_eq!(named(MapMode::Normal, "]b"), Some("buffer.next"));
    assert_eq!(
        named(MapMode::Visual, " em"),
        Some("lsp.format"),
        "the leader applies in Visual too"
    );
    assert_eq!(named(MapMode::Insert, "<C-s>"), Some("lsp.signature_help"));
    assert!(cfg.tool_path.is_empty());

    // Its examples work when turned on: comments that are a setting or a section.
    let is_example = |l: &str| {
        let word = l.split(" = ").next().unwrap_or(l);
        let name = word.chars().all(|c| c.is_ascii_lowercase() || c == '_');
        l.starts_with('[') && l.ends_with(']') || l.contains(" = ") && (name || l.starts_with('"'))
    };
    let on: Vec<&str> = mmte::config::DEFAULT_CONFIG
        .lines()
        .map(|l| l.strip_prefix("# ").filter(|l| is_example(l)).unwrap_or(l))
        .collect();
    let on = on.join("\n").replace("[\"changes\"]", "[\"changes\", \"debug\"]");
    let tmp = scratch("default-on");
    fs::write(tmp.join("config.toml"), on).unwrap();
    let cfg = mmte::config::Config::load_with(&tmp, mmte::plugins::BUILT_IN);
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
    assert_eq!(cfg.plugins, ["changes", "debug"]);
    assert_eq!(cfg.install.len(), 7);
    assert_eq!(cfg.tool_path.len(), 1);
    assert!(cfg.plugin_config.contains_key("debug"));
    let problems = mmte::plugins::check_configs(mmte::plugins::BUILT_IN, &cfg);
    assert!(problems.is_empty(), "{problems:?}");
    let does = |mode, keys: &str| match cfg.keymap.lookup(mode, &mmte::keys::parse(keys)) {
        Lookup::Exact(a, _) => a.clone(),
        _ => panic!("nothing on {keys:?}"),
    };
    assert_eq!(does(MapMode::Normal, " w"), Action::Ex("w".into()));
    assert_eq!(does(MapMode::Normal, " q"), Action::Ex("q".into()));
    assert_eq!(does(MapMode::Normal, " m"), Action::Ex("terminal make".into()));
    assert_eq!(does(MapMode::Normal, " a"), Action::Keys("ggVG".into()));
    assert_eq!(does(MapMode::Normal, " M"), Action::Run("make".into()));
    assert_eq!(cfg.keymap.mouse.len(), 1);
    assert_eq!(cfg.keymap.mouse[0].action, Action::Named("filetree.toggle"));
}

/// First start writes the default config; anything already there is left alone.
#[test]
fn default_config_is_installed_once() {
    use mmte::config::{DEFAULT_CONFIG, install_default};
    let dir = scratch("install").join("new/mmte");
    assert_eq!(install_default(&dir), Ok(true));
    assert_eq!(fs::read_to_string(dir.join("config.toml")).unwrap(), DEFAULT_CONFIG);
    fs::write(dir.join("config.toml"), "theme = \"terminal\"\n").unwrap();
    assert_eq!(install_default(&dir), Ok(false));
    assert_eq!(
        fs::read_to_string(dir.join("config.toml")).unwrap(),
        "theme = \"terminal\"\n"
    );

    // A symlink, even to nothing, counts as there.
    let linked = scratch("install-link");
    std::os::unix::fs::symlink(linked.join("elsewhere.toml"), linked.join("config.toml")).unwrap();
    assert_eq!(install_default(&linked), Ok(false));
    assert!(!linked.join("elsewhere.toml").exists());

    // No config.toml at all: the editor runs on the built-in one.
    let empty = scratch("install-none");
    let cfg = mmte::config::Config::load_or_default(&empty, &[]);
    assert!(cfg.options.expandtab && cfg.options.tabstop == 2);
    assert!(!mmte::config::Config::load(&empty).options.expandtab);
}

/// `:E` lists the file's folder in the main area; the tree takes keys while it
/// has focus. Enter opens folders and files; `J` and `-` go up a level.
#[test]
fn explore_and_file_tree() {
    use mmte::explorer::{Explorer, Focus};
    let dir = scratch("explore");
    fs::create_dir_all(dir.join("sub")).unwrap();
    fs::write(dir.join("a.txt"), "a\n").unwrap();
    fs::write(dir.join("b.txt"), "b\n").unwrap();
    fs::write(dir.join("sub/c.txt"), "c\n").unwrap();
    let mut ed = open(&dir, "a.txt");

    ed.type_keys(":E<CR>");
    let ex = ed.explore.as_ref().expect("listing open");
    assert_eq!(ex.entries[ex.selected].name, "a.txt", "starts on the file being edited");
    ed.type_keys("j<CR>");
    assert!(ed.explore.is_none() && ed.doc.path.as_ref().unwrap().ends_with("b.txt"));
    // q closes the listing and leaves the file as it was.
    ed.type_keys(":E<CR>q");
    assert!(ed.explore.is_none() && ed.doc.path.as_ref().unwrap().ends_with("b.txt"));
    // `:` still runs commands from the listing.
    ed.type_keys(&format!(":E<CR>:E {}<CR>", dir.join("sub").display()));
    assert!(ed.explore.as_ref().unwrap().dir.ends_with("sub"));
    ed.type_keys("-");
    assert!(!ed.explore.as_ref().unwrap().dir.ends_with("sub"));
    ed.type_keys("q");

    // The tree: keys go to it while it has focus, then back to the file.
    ed.tree = Some(Explorer::open(&dir));
    ed.type_keys(":set filetree<CR>");
    ed.focus = Focus::Tree;
    ed.type_keys("gg<CR>");
    assert!(
        ed.tree
            .as_ref()
            .unwrap()
            .dir
            .ends_with(dir.parent().unwrap().file_name().unwrap())
    );
    ed.type_keys("J");
    ed.tree = Some(Explorer::open(&dir));
    ed.type_keys("G");
    assert_eq!(ed.tree.as_ref().unwrap().entries.last().unwrap().name, "b.txt");
    ed.type_keys("kk<CR>j<CR>");
    assert!(ed.doc.path.as_ref().unwrap().ends_with("c.txt"));
    assert_eq!(ed.focus, Focus::Editor, "opening a file moves to it");
    ed.type_keys("dd");
    assert_eq!(ed.doc.text.to_string(), "", "keys edit the file again");
    ed.focus = Focus::Tree;
    ed.type_keys("<Esc>");
    assert_eq!(ed.focus, Focus::Editor);
    assert!(!ed.tree_shown(), "Esc hides the tree");
}

/// After the leader key, the keymap helper lists what each next key does, and
/// waits for it instead of timing out.
#[test]
fn keymap_helper_after_leader() {
    let dir = scratch("keyhelp");
    fs::write(
        dir.join("config.toml"),
        "[keys.normal]\nleader = \"space\"\n\"<leader>ed\" = \"lsp.definition\"\n\"<leader>ej\" = \"diagnostic.next\"\n\"<leader>w\" = \":w\"\n",
    )
    .unwrap();
    let cfg = mmte::config::Config::load(&dir);
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
    let mut ed = open(&dir, "a.txt");
    ed.apply_config(&cfg);
    assert!(ed.keymap_help().is_none());
    ed.type_keys(" ");
    let help = ed.keymap_help().unwrap();
    assert_eq!(
        help,
        vec![
            ("e".to_string(), "+lsp/diagnostic".to_string(), true),
            ("w".to_string(), ":w".to_string(), false)
        ]
    );
    assert!(ed.deadline().is_none(), "waits for the next key");
    ed.type_keys("e");
    let help = ed.keymap_help().unwrap();
    assert_eq!(help[0], ("d".to_string(), "lsp.definition".to_string(), false));
    ed.type_keys("<Esc>");
    assert!(ed.keymap_help().is_none() && ed.map_pending.is_empty());
    assert_eq!(ed.cursor, 0, "Esc cancelled without moving");
    // Backspace takes back one key; at the leader itself it cancels.
    ed.type_keys(" e<BS>");
    assert_eq!(ed.map_pending, " ");
    ed.type_keys("<BS>");
    assert!(ed.map_pending.is_empty() && ed.keymap_help().is_none());
    assert_eq!(ed.cursor, 0);
}

/// `name` in a binding sets the keymap helper's text; a table with only a name
/// labels a group; bad tables are reported.
#[test]
fn keymap_helper_names() {
    let dir = scratch("keynames");
    fs::write(
        dir.join("config.toml"),
        r#"[keys.normal]
leader = "space"
"<leader>t" = { do = "filetree.toggle", name = "File tree" }
"<leader>w" = { do = ":w", name = "Save" }
"<leader>q" = ":q"
"<leader>g" = { run = "echo log", in = "background", name = "Log" }
"<leader>e" = { name = "LSP" }
"<leader>ed" = { do = "lsp.definition", name = "Go to definition" }
"<leader>eh" = "lsp.hover"
"<leader>z" = { do = "nope" }
"<leader>y" = { keys = "yy", run = "x" }
"<leader>x" = { do = "lsp.hover", desc = "typo" }
"#,
    )
    .unwrap();
    let cfg = mmte::config::Config::load(&dir);
    assert_eq!(cfg.errors.len(), 3, "{:?}", cfg.errors);
    assert!(cfg.errors.iter().any(|e| e.contains("no action called \"nope\"")));
    assert!(cfg.errors.iter().any(|e| e.contains("use one of do, keys and run")));
    assert!(cfg.errors.iter().any(|e| e.contains("unknown field \"desc\"")));
    let mut ed = open(&dir, "a.txt");
    ed.apply_config(&cfg);
    ed.type_keys(" ");
    let help: Vec<(String, String)> = ed.keymap_help().unwrap().into_iter().map(|(k, t, _)| (k, t)).collect();
    let pair = |k: &str, t: &str| (k.to_string(), t.to_string());
    assert_eq!(
        help,
        vec![
            pair("e", "+LSP"),
            pair("g", "Log"),
            pair("q", ":q"),
            pair("t", "File tree"),
            pair("w", "Save")
        ]
    );
    ed.type_keys("e");
    let help: Vec<String> = ed.keymap_help().unwrap().into_iter().map(|(_, t, _)| t).collect();
    assert_eq!(help, ["Go to definition", "lsp.hover"]);
    // `do` runs the action as the plain form does.
    ed.type_keys("<Esc> t");
    assert!(ed.tree_shown());
}

/// Backspace and Ctrl-h are separate keys: a Ctrl-h binding leaves Backspace
/// alone, and Ctrl-h with no binding acts as Backspace.
#[test]
fn backspace_is_not_ctrl_h() {
    let dir = scratch("bs");
    fs::write(dir.join("a.txt"), "abc\n").unwrap();
    fs::write(
        dir.join("config.toml"),
        "[keys.normal]\n\"<C-h>\" = \":set filetree\"\n",
    )
    .unwrap();
    let cfg = mmte::config::Config::load(&dir);
    let mut ed = open(&dir, "a.txt");
    ed.apply_config(&cfg);
    ed.type_keys("$<BS>");
    assert_eq!(ed.cursor, 1, "Backspace moved left");
    assert!(!ed.opts.filetree, "and did not run the Ctrl-h binding");
    ed.type_keys("<C-h>");
    assert!(ed.opts.filetree);
    // window.left only moves into a tree already shown; it never opens one.
    ed.type_keys(":set nofiletree<CR>");
    ed.run_action(mmte::keymap::Action::Named("window.left"));
    assert!(ed.tree.is_none() && ed.focus == mmte::explorer::Focus::Editor);
    ed.run_action(mmte::keymap::Action::Named("filetree.toggle"));
    assert!(ed.tree_shown() && ed.focus == mmte::explorer::Focus::Tree);
    ed.run_action(mmte::keymap::Action::Named("window.right"));
    assert!(ed.tree_shown() && ed.focus == mmte::explorer::Focus::Editor);
    ed.run_action(mmte::keymap::Action::Named("window.left"));
    assert_eq!(ed.focus, mmte::explorer::Focus::Tree);
    ed.run_action(mmte::keymap::Action::Named("filetree.toggle"));
    assert!(!ed.tree_shown() && ed.focus == mmte::explorer::Focus::Editor);
    // Unbound in Insert mode: Ctrl-h deletes like Backspace.
    ed.type_keys("A<C-h><Esc>");
    assert_eq!(ed.doc.text.to_string(), "ab");
}

/// An older config's `[terminal]` gets a word on what replaced it.
#[test]
fn terminal_table_is_gone() {
    let dir = scratch("termcfg");
    fs::write(dir.join("config.toml"), "[terminal]\ncommand = [\"echo\"]\n").unwrap();
    let cfg = mmte::config::Config::load(&dir);
    assert_eq!(cfg.errors.len(), 1, "{:?}", cfg.errors);
    assert!(cfg.errors[0].contains("[terminal] is gone"), "{:?}", cfg.errors);
}

fn message_text(ed: &Editor) -> String {
    ed.message.as_ref().map(|m| m.text.clone()).unwrap_or_default()
}

/// `:w` won't overwrite what another program wrote since mmte read the file;
/// `:w!` will. Writing over a different file that exists needs `!` too.
#[test]
fn write_refuses_files_changed_on_disk() {
    let dir = scratch("changed");
    fs::write(dir.join("a.txt"), "one\n").unwrap();
    let mut ed = open(&dir, "a.txt");
    ed.type_keys("Aed<Esc>");
    // Another program writes the file, as git checkout would.
    fs::write(dir.join("a.txt"), "theirs, longer\n").unwrap();
    ed.type_keys(":w<CR>");
    assert!(message_text(&ed).starts_with("W12:"), "{}", message_text(&ed));
    assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "theirs, longer\n");
    // :wq doesn't quit past it either.
    ed.type_keys(":wq<CR>");
    assert!(!ed.quit);
    ed.type_keys(":w!<CR>");
    assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "oneed\n");
    // Written by mmte: no longer counts as changed.
    ed.type_keys("x:w<CR>");
    assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "onee\n");

    fs::write(dir.join("b.txt"), "b\n").unwrap();
    ed.type_keys(
        ":w b.txt<CR>"
            .replace("b.txt", &dir.join("b.txt").display().to_string())
            .as_str(),
    );
    assert!(message_text(&ed).starts_with("E13:"), "{}", message_text(&ed));
    assert_eq!(fs::read_to_string(dir.join("b.txt")).unwrap(), "b\n");
    ed.type_keys(&format!(":w! {}<CR>", dir.join("b.txt").display()));
    assert_eq!(fs::read_to_string(dir.join("b.txt")).unwrap(), "onee\n");

    // Only an explicit overwrite may recreate an externally deleted file.
    fs::remove_file(dir.join("b.txt")).unwrap();
    ed.type_keys("x:w<CR>");
    assert!(message_text(&ed).contains("deleted"), "{}", message_text(&ed));
    assert!(!dir.join("b.txt").exists());
    ed.run_ex("wq");
    assert!(!ed.quit && ed.doc.is_modified());
    assert!(!dir.join("b.txt").exists());
    ed.run_ex("w!");
    assert_eq!(fs::read_to_string(dir.join("b.txt")).unwrap(), "one\n");
}

/// A write that fails leaves the buffer with the name it had.
#[test]
fn a_failed_write_keeps_the_name() {
    let dir = scratch("failed-name");
    fs::write(dir.join("a.txt"), "one\n").unwrap();
    let mut ed = open(&dir, "a.txt");
    ed.type_keys("Ax<Esc>");
    ed.run_ex(&format!("w {}", dir.join("missing/b.txt").display()));
    assert!(message_text(&ed).starts_with("E212:"), "{}", message_text(&ed));
    assert_eq!(ed.doc.path.as_deref(), Some(dir.join("a.txt").as_path()));
    assert!(ed.doc.is_modified());
    // `:w` still knows what is on disk for the old name.
    ed.run_ex("w");
    assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "onex\n");

    // A buffer without a name still has none.
    let mut ed = Editor::new(Document::empty());
    ed.regs.use_clipboard = false;
    ed.type_keys("ihi<Esc>");
    ed.run_ex(&format!("w {}", dir.join("missing/c.txt").display()));
    assert_eq!((&ed.doc.path, &ed.regs.file_name), (&None, &None));
}

/// What follows a `|` is a command of its own, not part of the file's name.
#[test]
fn a_bar_ends_the_file_name() {
    let dir = scratch("bar");
    let read = |f: &str| fs::read_to_string(dir.join(f)).unwrap();
    fs::write(dir.join("a.txt"), "one\n").unwrap();
    let mut ed = open(&dir, "a.txt");
    ed.type_keys("Ax<Esc>:w | q<CR>");
    assert_eq!(read("a.txt"), "onex\n");
    assert!(ed.quit);
    assert_eq!(ed.doc.path.as_deref(), Some(dir.join("a.txt").as_path()));

    // A write that fails stops there: nothing unsaved is dropped.
    let mut ed = open(&dir, "a.txt");
    ed.type_keys("Ay<Esc>");
    ed.run_ex(&format!("w {} | q!", dir.join("missing/b.txt").display()));
    assert!(message_text(&ed).starts_with("E212:"), "{}", message_text(&ed));
    assert!(!ed.quit && ed.doc.is_modified());

    // With a backslash it is part of the name.
    ed.run_ex(&format!("w {}/b\\|c.txt", dir.display()));
    assert_eq!(read("b|c.txt"), "onexy\n");
}

/// Text from the terminal goes where the selection was, also at the end of the lines.
#[test]
fn pasting_over_the_end_of_a_line() {
    for (keys, want) in [
        ("wve", "one X\ntwo"),
        ("e<C-v>j", "onX two\ntw"),
        ("$<C-v>", "one twX\ntwo"),
    ] {
        let mut ed = Editor::new(Document::empty());
        ed.doc.text = ropey::Rope::from_str("one two\ntwo");
        ed.regs.use_clipboard = false;
        ed.type_keys(keys);
        ed.handle_paste("X");
        assert_eq!(ed.doc.text.to_string(), want, "{keys}");
    }
}

/// What a command does with the file name typed after it.
#[test]
fn typed_file_names() {
    let dir = scratch("names");
    let read = |f: &str| fs::read_to_string(dir.join(f)).unwrap();
    let at = |f: &str| dir.join(f).display().to_string();
    let files = || {
        let all = fs::read_dir(&dir).unwrap().flatten();
        let mut names: Vec<_> = all.map(|e| e.file_name().into_string().unwrap()).collect();
        names.sort();
        names
    };
    fs::write(dir.join("a.txt"), "one\n").unwrap();

    // `%` is the file's own name.
    let mut ed = open(&dir, "a.txt");
    ed.run_ex("w %.bak");
    assert_eq!(read("a.txt.bak"), "one\n");
    let mut ed = open(&dir, "a.txt");
    ed.run_ex("1w %.part");
    assert_eq!(read("a.txt.part"), "one\n");
    // With a backslash it is just that, and so is a space.
    ed.run_ex(&format!("w {}", at("5\\%\\ b.txt")));
    assert_eq!(read("5% b.txt"), "one\n");
    // A space needs none, nor does a plus sign.
    for name in ["c d.txt", "+page.txt"] {
        ed.run_ex(&format!("w {}", at(name)));
        assert_eq!(read(name), "one\n");
    }

    // What mmte doesn't do is an error, and not the name of a new file.
    let before = files();
    let mut ed = open(&dir, "a.txt");
    for line in [
        "w !cat",
        "w >> b.txt",
        "w >>b.txt",
        "w ++x=y b.txt",
        "wq !cat",
        "x >> b.txt",
        "e +2 b.txt",
        "sp !cat",
        "w %:r.b",
    ] {
        ed.message = None;
        ed.run_ex(line);
        assert!(
            ed.message.as_ref().is_some_and(|m| m.error),
            "{line}: {}",
            message_text(&ed)
        );
        assert_eq!(ed.doc.path.as_deref(), Some(dir.join("a.txt").as_path()), "{line}");
        assert!(!ed.quit, "{line}");
    }
    assert_eq!(files(), before);
    let mut ed = Editor::new(Document::empty());
    ed.run_ex("w %.bak");
    assert!(message_text(&ed).starts_with("E499:"), "{}", message_text(&ed));
}

/// Tab gives a name that the command then takes as it is.
#[test]
fn completed_names_open_that_file() {
    let dir = scratch("complete");
    fs::write(dir.join("100% a|b.txt"), "it\n").unwrap();
    for typed in ["100", "100\\%"] {
        let mut ed = Editor::new(Document::empty());
        ed.regs.use_clipboard = false;
        ed.type_keys(&format!(":e {}/{typed}<Tab><CR>", dir.display()));
        assert_eq!(ed.doc.text.to_string(), "it", "{typed}: {}", message_text(&ed));
    }
}

/// `~/` is the home folder. Only reads, as that is the real one.
#[test]
fn home_in_a_typed_name() {
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    for line in ["e ~/mmte-no-such-file", "sp ~/mmte-no-such-file"] {
        let mut ed = Editor::new(Document::empty());
        ed.regs.use_clipboard = false;
        ed.run_ex(line);
        assert_eq!(ed.doc.path, Some(home.join("mmte-no-such-file")), "{line}");
    }
}

/// `:{range}w` writes those lines only, and the buffer stays as it was.
#[test]
fn writing_a_range() {
    let dir = scratch("range");
    let read = |f: &str| fs::read_to_string(dir.join(f)).unwrap();
    fs::write(dir.join("a.txt"), "1\n2\n3\n").unwrap();
    let mut ed = open(&dir, "a.txt");
    let part = dir.join("part.txt").display().to_string();
    ed.type_keys("Ax<Esc>");
    ed.run_ex(&format!("1w {part}"));
    assert_eq!(read("part.txt"), "1x\n");
    assert_eq!(ed.doc.path.as_deref(), Some(dir.join("a.txt").as_path()));
    assert!(ed.doc.is_modified());
    // Over a file that exists only with `!`.
    ed.run_ex(&format!("2,3w {part}"));
    assert!(message_text(&ed).starts_with("E13:"), "{}", message_text(&ed));
    assert_eq!(read("part.txt"), "1x\n");
    ed.run_ex(&format!("2,3w! {part}"));
    assert_eq!(read("part.txt"), "2\n3\n");

    // Its own file too: without a name, that is where the lines would go.
    ed.run_ex("2w");
    assert!(message_text(&ed).starts_with("E13:"), "{}", message_text(&ed));
    assert_eq!(read("a.txt"), "1\n2\n3\n");
    ed.run_ex("2w!");
    assert_eq!(read("a.txt"), "2\n");
    // The other lines are only here now, so nothing may read the file again.
    assert!(ed.doc.is_modified());
    ed.run_ex("w");
    assert_eq!(read("a.txt"), "1x\n2\n3\n");
    // Every line is a plain write.
    ed.type_keys("x");
    ed.run_ex("%w");
    assert_eq!(read("a.txt"), "1\n2\n3\n");
    assert!(!ed.doc.is_modified());

    // Quitting after writing part of the file would lose the rest.
    ed.run_ex("1wq");
    assert!(message_text(&ed).starts_with("E481:"), "{}", message_text(&ed));
    assert!(!ed.quit);

    // Line endings are the file's own.
    fs::write(dir.join("crlf.txt"), "1\r\n2\r\n").unwrap();
    let mut ed = open(&dir, "crlf.txt");
    ed.run_ex(&format!("1w! {part}"));
    assert_eq!(read("part.txt"), "1\r\n");
    fs::write(dir.join("no-eol.txt"), "1\r\n2").unwrap();
    let mut ed = open(&dir, "no-eol.txt");
    ed.run_ex(&format!("1w! {part}"));
    assert_eq!(read("part.txt"), "1\r\n");
    ed.run_ex(&format!("2w! {part}"));
    assert_eq!(read("part.txt"), "2");
    ed.run_ex(&format!("%w! {part}"));
    assert_eq!(read("part.txt"), "1\r\n2");
}

/// Undo files are named after the whole path, which can be longer than a file
/// name may be. The history is kept all the same.
#[test]
fn long_paths_save_and_keep_their_history() {
    let dir = fs::canonicalize(scratch("long")).unwrap();
    let mut deep = dir.clone();
    while deep.display().to_string().len() < 272 {
        let room = 272 - deep.display().to_string().len();
        deep = deep.join("d".repeat((room - 1).clamp(1, 60)));
    }
    fs::create_dir_all(&deep).unwrap();
    let file = deep.join("notes.x");
    assert_eq!(file.display().to_string().len(), 280);
    fs::write(&file, "one\n").unwrap();
    let mut ed = open(&dir, file.to_str().unwrap());
    ed.type_keys("Ax<Esc>:wq<CR>");
    assert!(ed.quit, "{}", message_text(&ed));
    assert_eq!(fs::read_to_string(&file).unwrap(), "onex\n");

    let mut ed = open(&dir, file.to_str().unwrap());
    ed.type_keys("u");
    assert_eq!(ed.doc.text.to_string(), "one");
}

/// The file is what counts: without its undo history it is still saved.
#[test]
fn a_failed_undo_file_is_only_a_note() {
    let dir = scratch("undo-fails");
    fs::write(dir.join("a.txt"), "one\n").unwrap();
    // A file where the folder for undo history should be.
    fs::write(dir.join("state"), "").unwrap();
    let mut ed = Editor::new(Document::open(&dir.join("a.txt"), Some(dir.join("state/undo"))).unwrap());
    ed.regs.use_clipboard = false;
    ed.type_keys("Ax<Esc>:w<CR>");
    let m = ed.message.as_ref().unwrap();
    assert!(
        !m.error && m.text.contains("written (undo history not saved: "),
        "{}",
        m.text
    );
    assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "onex\n");
    ed.type_keys("x:wq<CR>");
    assert!(ed.quit);
}

/// Undo history is as private as its file, in a folder only the user opens.
#[test]
fn undo_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let dir = scratch("undo-private");
    let secret = dir.join(".env");
    fs::write(&secret, "KEY=1\n").unwrap();
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o600)).unwrap();
    let mut ed = open(&dir, ".env");
    ed.type_keys("Ax<Esc>:w<CR>");
    assert_eq!(mode(&secret), 0o600, "the file keeps its permissions");
    let undo = dir.join("state/undo");
    assert_eq!(mode(&undo), 0o700);
    let files: Vec<_> = fs::read_dir(&undo).unwrap().flatten().map(|e| e.path()).collect();
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(mode(&files[0]), 0o600);
}

/// An editor on a file called `name`, with the default languages.
fn commenting(name: &str, text: &str) -> Editor {
    let dir = std::env::temp_dir().join(format!("mmte-comment-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), text).unwrap();
    let mut ed = Editor::new(mmte::document::Document::open(&dir.join(name), None).unwrap());
    ed.regs.use_clipboard = false;
    ed.apply_config(&mmte::config::Config::load(&dir));
    ed
}

#[test]
fn toggle_comments() {
    let code = "fn f() {\n    /// é\n\n    a();\n        b();\n}\n";
    let mut ed = commenting("a.rs", code);
    // At the shallowest indent, blank lines left alone, doc comments as text.
    ed.type_keys("jgc3j");
    let done = "fn f() {\n    // /// é\n\n    // a();\n    //     b();\n}\n";
    assert_eq!(ed.doc.full_text(), done);
    ed.type_keys("u");
    assert_eq!(ed.doc.full_text(), code);
    ed.type_keys("Vjjjgc");
    assert_eq!(ed.doc.full_text(), done);
    ed.type_keys("gcG");
    assert_eq!(
        ed.doc.full_text().matches("// ").count(),
        8,
        "one line isn't commented, so all are"
    );
    ed.type_keys("ugc3j");
    assert_eq!(ed.doc.full_text(), code);
    // `.` and counts.
    ed.type_keys("gggccG.");
    assert!(ed.doc.full_text().starts_with("// fn f() {\n    ///") && ed.doc.full_text().ends_with("\n// }\n"));

    let mut ed = commenting("a.md", "hi\n");
    ed.type_keys("gcc");
    assert_eq!(ed.doc.full_text(), "<!-- hi -->\n");
    ed.type_keys("gcc");
    assert_eq!(ed.doc.full_text(), "hi\n");

    let mut ed = commenting("a.json", "1\n");
    ed.type_keys("gcc");
    assert_eq!(ed.doc.full_text(), "1\n");
    assert!(ed.message.as_ref().unwrap().text.contains("no comment style for json"));
}

#[test]
fn window_keys_go_around() {
    use mmte::explorer::Focus;
    let mut ed = commenting("around.txt", "hi\n");
    let go = |ed: &mut Editor, name| {
        ed.run_action(mmte::keymap::Action::Named(name));
        ed.focus
    };
    // No tree: nowhere to go.
    assert_eq!(go(&mut ed, "window.right"), Focus::Editor);
    assert_eq!(go(&mut ed, "window.left"), Focus::Editor);
    ed.run_ex("set filetree");
    ed.sync_filetree();
    for name in ["window.left", "window.right"] {
        assert_eq!(go(&mut ed, name), Focus::Tree, "{name}");
        assert_eq!(go(&mut ed, name), Focus::Editor, "{name}");
    }
}

/// Only `:terminal` shows a program; `run` is for the background.
#[test]
fn run_is_for_the_background() {
    let dir = scratch("runbind");
    let keys = "[keys.normal]\nQ = { run = \"make\" }\nR = { run = \"make\", in = \"popup\" }\nS = { run = \"make\", in = \"background\" }\n";
    fs::write(dir.join("config.toml"), keys).unwrap();
    let cfg = mmte::config::Config::load(&dir);
    assert_eq!(cfg.errors.len(), 2, "{:?}", cfg.errors);
    assert!(
        cfg.errors.iter().all(|e| e.contains("do = \":terminal make\"")),
        "{:?}",
        cfg.errors
    );
    assert_eq!(cfg.keymap.normal.len(), 1);
}

/// The default config lists the built-in keys for everywhere, for the panes and for the agent.
#[test]
fn default_config_lists_the_global_keys() {
    use mmte::keymap::{AGENT_KEYS, GLOBAL_KEYS, PANE_KEYS};
    let config: toml::Table = toml::from_str(mmte::config::DEFAULT_CONFIG).unwrap();
    for (section, built_in) in [("global", GLOBAL_KEYS), ("panes", PANE_KEYS), ("agent", AGENT_KEYS)] {
        let listed = config["keys"][section].as_table().unwrap();
        assert_eq!(listed.len(), built_in.len(), "{section}");
        for (key, action) in built_in {
            assert_eq!(listed[*key].as_str(), Some(*action), "{key}");
        }
    }
}

fn text(ed: &Editor) -> String {
    ed.doc.text.to_string()
}

fn message(ed: &Editor) -> String {
    ed.message.as_ref().map(|m| m.text.clone()).unwrap_or_default()
}

/// Files a and b, two lines each; a is open.
fn two_files(name: &str) -> (PathBuf, Editor) {
    let dir = scratch(name);
    fs::write(dir.join("a.txt"), "a1\na2\n").unwrap();
    fs::write(dir.join("b.txt"), "b1\nb2\n").unwrap();
    let ed = open(&dir, "a.txt");
    (dir, ed)
}

/// Line ends that were not all the same become so when the one that differs is deleted.
#[test]
fn undo_after_mixed_line_ends() {
    let dir = scratch("mixed");
    let file = dir.join("a.txt");
    let disk = || fs::read_to_string(&file).unwrap();
    fs::write(&file, "one\ntwo\r\nthree\r\nfour\r\n").unwrap();
    let mut ed = open(&dir, "a.txt");
    ed.type_keys("G0x:w<CR>ggdd:w<CR>");
    assert_eq!(disk(), "two\r\nthree\r\nour\r\n");

    for _ in 0..2 {
        // Not saved, so the next one finds the same.
        let mut ed = open(&dir, "a.txt");
        assert_eq!(text(&ed), "two\nthree\nour");
        assert!(!ed.doc.is_modified());
        ed.type_keys("uuu");
        assert_eq!(text(&ed), "one\ntwo\r\nthree\r\nfour\r");
        ed.type_keys("<C-r><C-r><C-r>");
        assert_eq!(text(&ed), "two\nthree\nour");
        assert!(!ed.doc.is_modified());
    }

    // An old text saved has whole line ends, not doubled ones.
    let mut ed = open(&dir, "a.txt");
    ed.type_keys("uuu:w<CR>");
    assert_eq!(disk(), "one\r\ntwo\r\nthree\r\nfour\r\n");
    let mut ed = open(&dir, "a.txt");
    assert_eq!(text(&ed), "one\ntwo\nthree\nfour");
    ed.type_keys("u");
    assert_eq!(
        text(&ed),
        "one\ntwo\nthree\nfour",
        "no history, rather than a wrong one"
    );

    // The usual ones keep theirs.
    fs::write(&file, "one\r\ntwo\r\n").unwrap();
    let mut ed = open(&dir, "a.txt");
    ed.type_keys("x:w<CR>");
    let mut ed = open(&dir, "a.txt");
    ed.type_keys("u");
    assert_eq!(text(&ed), "one\ntwo");

    // Doubled ones are left as they are.
    fs::write(&file, "one\r\r\ntwo\r\n").unwrap();
    let mut ed = open(&dir, "a.txt");
    ed.type_keys(":w<CR>");
    assert_eq!(disk(), "one\r\r\ntwo\r\n");
}

#[test]
fn undo_after_a_command_that_changed_files() {
    let (dir, mut ed) = two_files("g-switch");
    let b = dir.join("b.txt").display().to_string();
    ed.run_ex(&format!("g/a/norm x:e {b}"));
    ed.run_ex(&format!("g/a/s/a/c/ | e {b}"));
    ed.run_ex(&format!("g/./e {b}"));
    assert_eq!(text(&ed), "b1\nb2");
    // Each a step of its own.
    ed.type_keys("xjx");
    assert_eq!(text(&ed), "1\n2");
    ed.type_keys("u");
    assert_eq!(text(&ed), "1\nb2");
    ed.type_keys("u");
    assert_eq!(text(&ed), "b1\nb2");

    // The file it left has its steps too, and `:norm` stops at the first line.
    let (dir, mut ed) = two_files("norm-switch");
    let b = dir.join("b.txt").display().to_string();
    ed.run_ex(&format!("e {b}"));
    ed.type_keys("mB");
    ed.run_ex(&format!("e {}", dir.join("a.txt").display()));
    ed.run_ex("%norm x'B");
    assert_eq!(text(&ed), "b1\nb2");
    ed.type_keys("xu");
    assert_eq!(text(&ed), "b1\nb2");
    ed.run_ex("bp");
    assert_eq!(text(&ed), "1\na2");
    ed.type_keys("x");
    assert_eq!(text(&ed), "\na2");
    ed.type_keys("u");
    assert_eq!(text(&ed), "1\na2");
    ed.type_keys("u");
    assert_eq!(text(&ed), "a1\na2");

    // Under `:g` its lines are still followed after a `:norm`.
    let (_, mut ed) = two_files("g-norm");
    ed.run_ex("g/a/norm Ox");
    assert_eq!(text(&ed), "x\na1\nx\na2");
    ed.type_keys("u");
    assert_eq!(text(&ed), "a1\na2");
}

#[test]
fn read_only_files_need_a_bang() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, mut ed) = two_files("read-only");
    let a = dir.join("a.txt");
    let disk = |f: &str| fs::read_to_string(dir.join(f)).unwrap();
    for f in ["a.txt", "b.txt"] {
        fs::set_permissions(dir.join(f), fs::Permissions::from_mode(0o444)).unwrap();
    }
    ed.type_keys("x");
    for cmd in ["w", "x", "wq", "wa", "wqa"] {
        ed.run_ex(cmd);
        assert!(message(&ed).contains("is read-only"), "{cmd}: {}", message(&ed));
        assert!(!ed.quit && ed.doc.is_modified() && disk("a.txt") == "a1\na2\n", "{cmd}");
    }
    // In the background too.
    ed.run_ex(&format!("e {}", dir.join("b.txt").display()));
    ed.run_ex("wa");
    assert!(message(&ed).contains("is read-only"), "{}", message(&ed));
    ed.run_ex("bp");
    ed.run_ex("w!");
    assert_eq!(disk("a.txt"), "1\na2\n");
    assert_eq!(
        fs::metadata(&a).unwrap().permissions().mode() & 0o777,
        0o444,
        "it stays read-only"
    );
}

#[test]
fn a_named_text_gets_its_language() {
    let langs = "[[language]]\nname = \"rust\"\ntab_width = 2\nexpand_tab = true\n";
    let named = |name: &str, keys: &str| {
        let files = [("config.toml", "[options]\ntab_stop = 8\n"), ("languages.toml", langs)];
        let mut ed = configured(&format!("named-{name}"), &files, "x.log", "");
        ed.run_ex("enew");
        ed.type_keys("ifn a() {}<Esc>");
        ed.type_keys(keys);
        let file = scratch("named-out").join(name);
        ed.run_ex(&format!("w {}", file.display()));
        assert!(message(&ed).contains("written"), "{}", message(&ed));
        assert!(!ed.doc.is_modified());
        (ed.language.clone(), ed.opts.tabstop, ed.opts.wrap)
    };
    assert_eq!(named("m.rs", ""), (Some("rust".into()), 2, false));
    assert_eq!(named("n.txt", ""), (None, 8, true));
    // What was set for the text stays.
    assert_eq!(named("o.txt", ":set nowrap<CR>"), (None, 8, false));
    assert_eq!(named("p.log", ":set ts=3<CR>"), (None, 3, false));
}

#[test]
fn a_search_that_takes_too_much_says_so() {
    let dir = scratch("hard-search");
    let line = "a".repeat(60_000);
    fs::write(dir.join("a.txt"), format!("ax\n{line}\nax\n")).unwrap();
    let mut ed = open(&dir, "a.txt");
    let before = text(&ed);
    for cmd in [
        r"%s/\(a\+\)\+x/b/",
        r"g/\(a\+\)\+x/d",
        r"1;/\(a\+\)\+x/d",
        r"2,3s/\(a\+\)\+x/b/c",
    ] {
        ed.run_ex(cmd);
        assert!(message(&ed).contains("too much work"), "{cmd}: {}", message(&ed));
        assert!(text(&ed) == before && !ed.doc.is_modified(), "{cmd} changed something");
        assert_eq!(ed.mode, Mode::Normal);
    }
    ed.type_keys("gg0/\\(a\\+\\)\\+x<CR>");
    assert!(message(&ed).contains("too much work"), "{}", message(&ed));
}

#[test]
fn a_letter_that_becomes_two() {
    let dir = scratch("sharp-s");
    fs::write(dir.join("a.txt"), "straße x\n").unwrap();
    for (keys, want, col) in [
        ("gUU", "STRASSE X", 0),
        ("VU", "STRASSE X", 0),
        ("fß~", "straSSe x", 6),
        ("fß~~", "straSSE x", 7),
        ("fß<C-v>U", "straSSe x", 4),
        (":s/.*/\\U&/<CR>", "STRASSE X", 0),
        (":s/a\\(ß\\)/a\\u\\1/<CR>", "straSSe x", 0),
    ] {
        let mut ed = open(&dir, "a.txt");
        ed.type_keys(keys);
        assert_eq!((text(&ed).as_str(), ed.col()), (want, col), "{keys}");
        // Each `~` is a step.
        ed.type_keys("uu");
        assert_eq!(text(&ed), "straße x", "{keys}");
    }
}

/// It runs in the file's folder, and gets a path that leads to the file from there.
#[test]
fn formatters_get_the_files_path() {
    let script = "cat > /dev/null; test -e \"$0\" && test -e lib.rs && echo found";
    let cmd = mmte::languages::Command {
        command: "sh".into(),
        args: vec!["-c".into(), script.into(), "{file}".into()],
        ..Default::default()
    };
    // Tests run in the project's folder.
    let file = Path::new("src/lib.rs");
    assert_eq!(
        mmte::ide::run_formatter(&cmd, "x", Some(file), &[]),
        Ok("found\n".into())
    );
}

/// An editor whose toml files are formatted by `script`, run as `sh -c script FILE`.
fn formatting(dir: &Path, script: &str) -> Editor {
    fs::write(dir.join("a.toml"), "a = 1\n").unwrap();
    let args = format!("[\"-c\", {script:?}, \"{{file}}\"]");
    let language = format!(
        "[[language]]\nname = \"toml\"\nformat_on_save = true\nformatter = {{ command = \"sh\", args = {args} }}\n"
    );
    fs::write(dir.join("languages.toml"), language).unwrap();
    let cfg = mmte::config::Config::load(dir);
    assert!(cfg.errors.is_empty(), "{:?}", cfg.errors);
    let mut ed = open(dir, "a.toml");
    ed.apply_config(&cfg);
    ed.regs.use_clipboard = false;
    ed
}

/// A formatter takes time, in which another program may write the file.
#[test]
fn a_write_during_the_save_is_kept() {
    for all in [false, true] {
        let dir = scratch("during");
        let mut ed = formatting(&dir, "cat; echo 'theirs = 1' >> \"$0\"");
        ed.type_keys("ggOmine = 1<Esc>");
        ed.run_ex(if all { "wa" } else { "w" });
        assert!(message_text(&ed).contains("W12:"), "{}", message_text(&ed));
        let read = || fs::read_to_string(dir.join("a.toml")).unwrap();
        assert_eq!(read(), "a = 1\ntheirs = 1\n");
        assert!(ed.doc.is_modified(), "ours is still here, unsaved");
        assert!(ed.doc.text.to_string().contains("mine = 1"));
        ed.run_ex("wq");
        assert!(!ed.quit);
        ed.run_ex(if all { "wa!" } else { "w!" });
        assert_eq!(read(), "mine = 1\na = 1\n");
    }
}

/// One that changes the file itself prints nothing, which isn't an empty file.
#[test]
fn a_formatter_that_prints_nothing_empties_nothing() {
    let dir = scratch("prints-nothing");
    for script in ["cat > /dev/null", "cat > /dev/null; echo"] {
        let mut ed = formatting(&dir, script);
        ed.type_keys("ggOmine = 1<Esc>");
        ed.run_ex("w");
        assert!(message_text(&ed).contains("printed nothing"), "{}", message_text(&ed));
        assert_eq!(ed.doc.text.to_string(), "mine = 1\na = 1");
        assert_eq!(fs::read_to_string(dir.join("a.toml")).unwrap(), "mine = 1\na = 1\n");
    }
    // An empty file may stay one.
    let mut ed = formatting(&dir, "cat");
    ed.run_ex("%d");
    ed.run_ex("w");
    assert!(!message_text(&ed).contains("not formatted"), "{}", message_text(&ed));
}

/// Another file with the same time and size is another file; the same one with other
/// permissions isn't.
#[test]
fn what_counts_as_changed_on_disk() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("twins");
    let path = dir.join("a.txt");
    fs::write(&path, "ours\n").unwrap();
    let time = fs::metadata(&path).unwrap().modified().unwrap();
    let mut ed = open(&dir, "a.txt");
    ed.type_keys("Ax<Esc>");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    for _ in 0..3 {
        ed.check_disk();
    }
    ed.run_ex("w");
    assert_eq!(fs::read_to_string(&path).unwrap(), "oursx\n", "{}", message_text(&ed));
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o755);

    fs::write(&path, "ours\n").unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(time)
        .unwrap();
    let mut ed = open(&dir, "a.txt");
    ed.type_keys("Ax<Esc>");
    fs::write(dir.join("new"), "them\n").unwrap();
    fs::File::options()
        .write(true)
        .open(dir.join("new"))
        .unwrap()
        .set_modified(time)
        .unwrap();
    fs::rename(dir.join("new"), &path).unwrap();
    ed.run_ex("w");
    assert!(message_text(&ed).starts_with("W12:"), "{}", message_text(&ed));
    assert_eq!(fs::read_to_string(&path).unwrap(), "them\n");
}

/// Deleting past where the typing started, or joining the lines, before Esc.
#[test]
fn block_insert_after_deleting_more_than_was_typed() {
    for (text, keys, want) in [
        ("one two", "$<C-v>A<BS><Esc>", "one tw"),
        ("one two", "$<C-v>s<C-u><Esc>", ""),
        ("one two", "$<C-v>c<C-w><Esc>", "one "),
        ("one two\nthree four", "j$<C-v>A<BS><BS><Esc>", "one two\nthree fo"),
        ("abc\nabc", "$<C-v>jA<Del>x<Esc>", "abcxabc"),
        // Taking the indent away moves it too.
        ("  a", "$<C-v>A<C-d><Esc>", "a"),
        ("    ", "<C-v>$A<C-d><Esc>", ""),
        ("abc\nabc", "j<C-v>I<BS><Esc>", "abcabc"),
        // What is typed after that goes to the other lines too, and no more of it.
        ("abc\nabc", "$<C-v>jA<BS>xy<Esc>", "abxy\nabcxy"),
        ("abc\nabc", "$<C-v>jAxy<BS>z<Esc>", "abcxz\nabcxz"),
    ] {
        let mut ed = Editor::new(Document::empty());
        ed.doc.text = ropey::Rope::from_str(text);
        ed.regs.use_clipboard = false;
        ed.type_keys(keys);
        assert_eq!(ed.doc.text.to_string(), want, "{keys}");
        ed.type_keys("u");
        assert_eq!(ed.doc.text.to_string(), text, "{keys}u");
    }
}

fn draw(ed: &mut Editor) {
    let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(60, 20)).unwrap();
    term.draw(|f| mmte::ui::draw(f, ed)).unwrap();
}

fn bound(table: &str, key: &str, action: &str) -> mmte::keymap::Keymap {
    let table = toml::from_str(&format!("[{table}]\n\"{key}\" = \"{action}\"\n")).unwrap();
    let mut errors = Vec::new();
    let keys = mmte::keymap::Keymap::parse(&table, &mut errors);
    assert!(errors.is_empty(), "{errors:?}");
    keys
}

/// A command bound in Visual mode ends it, with the selection in `'<,'>`.
#[test]
fn commands_bound_in_visual_mode() {
    let text = "foo a\nfoo b\nbar c\nfoo d\n";
    for (command, keys, want) in [
        // What was selected is gone after it.
        (":g/foo/d", "GVggQ", "bar c"),
        (":%d", "GVggQ", ""),
        (":'<,'>s/foo/new/", "VjQ", "new a\nnew b\nbar c\nfoo d"),
        (":'<,'>d", "jVjQ", "foo a\nfoo d"),
        (":s/foo/new/", "VjQ", "foo a\nnew b\nbar c\nfoo d"),
    ] {
        let mut ed = Editor::new(Document::empty());
        ed.doc.text = ropey::Rope::from_str(text.trim_end());
        ed.regs.use_clipboard = false;
        ed.keymap = bound("visual", "Q", command);
        ed.type_keys(keys);
        draw(&mut ed);
        assert_eq!(ed.doc.text.to_string(), want, "{command}");
        assert_eq!(ed.mode, Mode::Normal, "{command}");
        ed.type_keys("u");
        assert_eq!(ed.doc.text.to_string(), text.trim_end(), "{command}");
        ed.type_keys("gv<Esc>");
        draw(&mut ed);
    }
}

/// The completion menu goes when a key leaves Insert mode, or takes the text away.
#[test]
fn keys_bound_while_the_completion_menu_is_open() {
    for (action, after) in [("search.toggle", "<Esc><Esc>ggdG"), (":%d", "")] {
        let mut ed = Editor::new(Document::empty());
        ed.doc.text = ropey::Rope::from_str("alphabet one\nalphabet two");
        ed.regs.use_clipboard = false;
        ed.opts.set("autocomplete").unwrap();
        ed.keymap = bound("insert", "<C-t>", action);
        ed.type_keys("Goalph");
        draw(&mut ed);
        assert!(ed.ide.completion.is_some());
        ed.type_keys("<C-t>");
        draw(&mut ed);
        ed.type_keys(after);
        draw(&mut ed);
        assert!(ed.ide.completion.is_none(), "{action}");
        assert_eq!(ed.doc.text.to_string(), "", "{action}");
    }
}

/// `]x` means nothing, so it does nothing: it isn't `]` and then `x`.
#[test]
fn bracket_keys_without_a_meaning() {
    for keys in ["]x", "[s", "3]D", "d]d", "]p", "v]d<Esc>", "]<Esc>"] {
        let mut ed = Editor::new(Document::empty());
        ed.doc.text = ropey::Rope::from_str("one\ntwo");
        ed.regs.use_clipboard = false;
        // `]` starts a binding too.
        ed.keymap = bound("normal", "]b", "buffer.next");
        ed.type_keys("yl");
        ed.type_keys(keys);
        assert_eq!(ed.doc.text.to_string(), "one\ntwo", "{keys}");
        assert_eq!(ed.mode, Mode::Normal, "{keys}");
        // And what comes after is a command again.
        ed.type_keys("x");
        assert_eq!(ed.doc.text.to_string(), "ne\ntwo", "{keys}");
    }
}

#[test]
fn a_formatter_that_reads_a_prefix_cannot_truncate_a_save() {
    let dir = scratch("short-format");
    let mut ed = formatting(&dir, "head -c 32");
    let data = "# payload\n".repeat(131072);
    ed.doc.insert(0, &data);
    ed.run_ex("wq");
    assert_eq!(fs::read_to_string(dir.join("a.toml")).unwrap(), data + "a = 1\n");
    assert!(message_text(&ed).contains("not formatted"));
}

#[test]
fn permissions_changed_by_a_formatter_are_respected() {
    let dir = scratch("chmod-format");
    let mut ed = formatting(&dir, "chmod 444 a.toml; cat");
    ed.type_keys("A0<Esc>:wq<CR>");
    assert!(!ed.quit && ed.doc.is_modified());
    assert_eq!(fs::read_to_string(dir.join("a.toml")).unwrap(), "a = 1\n");
}

#[test]
fn identical_text_cannot_share_history_across_paths() {
    let dir = scratch("undo-percent");
    fs::create_dir(dir.join("a")).unwrap();
    let files = [("a/b", "first"), ("a%b", "second")];
    for (file, before) in files {
        fs::write(dir.join(file), format!("{before}\n")).unwrap();
        let mut ed = open(&dir, file);
        ed.type_keys("ccsame<Esc>:w<CR>");
        assert_eq!(fs::read(dir.join(file)).unwrap(), b"same\n");
    }
    for (file, before) in files {
        let mut ed = open(&dir, file);
        ed.type_keys("u");
        assert_eq!(ed.doc.text.to_string(), before);
    }
}

#[test]
fn formatting_respects_a_missing_final_newline() {
    let dir = scratch("format-no-eol");
    let _ = formatting(&dir, "cat; echo");
    let file = dir.join("a.toml");
    fs::write(&file, "a = 1").unwrap();
    let mut ed = open(&dir, "a.toml");
    ed.apply_config(&mmte::config::Config::load(&dir));
    ed.type_keys("A0<Esc>:w<CR>:w<CR>");
    assert_eq!(fs::read(&file).unwrap(), b"a = 10");
    assert_eq!(ed.doc.full_text(), "a = 10");
    let mut reopened = open(&dir, "a.toml");
    reopened.type_keys("u");
    assert_eq!(reopened.doc.full_text(), "a = 1");
}

#[test]
fn deletion_during_format_and_parked_saves_needs_consent() {
    let dir = scratch("removed-during");
    let mut ed = formatting(&dir, "cat; mv a.toml moved.toml");
    ed.type_keys("A0<Esc>:wq<CR>");
    assert!(!ed.quit && ed.doc.is_modified());
    assert!(message_text(&ed).contains("deleted"), "{}", message_text(&ed));
    assert_eq!(fs::read(dir.join("moved.toml")).unwrap(), b"a = 1\n");
    assert!(!dir.join("a.toml").exists());
    ed.run_ex(&format!("e {}", dir.join("other.txt").display()));
    ed.run_ex("wa");
    assert!(!dir.join("a.toml").exists());
    assert!(message_text(&ed).contains("deleted"));
    ed.run_ex("bp");
    ed.run_ex(&format!("w {}", dir.join("saved.txt").display()));
    assert_eq!(fs::read(dir.join("saved.txt")).unwrap(), b"a = 10\n");
}
