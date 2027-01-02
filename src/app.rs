//! Starting mmte: the command line, the terminal and the main loop.
//!
//! One main loop owns all editor state. Other threads only feed it messages over
//! a channel, so editor state needs no locks (see the architecture plan).

use std::io::{self, stdout};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};
use std::{env, process, thread};

use ratatui_core::layout::Position;
use ratatui_core::terminal::Terminal;
use ratatui_crossterm::CrosstermBackend;
use ratatui_crossterm::crossterm::cursor::SetCursorStyle;
use ratatui_crossterm::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyModifiers, KeyboardEnhancementFlags,
    MouseEventKind, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui_crossterm::crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
    enable_raw_mode,
};
use ratatui_crossterm::crossterm::{execute, queue};

use crate::api::PluginSpec;

use crate::config::{self, Config};
use crate::document::Document;
use crate::editor::{Editor, Mode};
use crate::find::Waiting;
use crate::screen::CursorShape;
use crate::session::Start;
use crate::{install, mouse, ui};

/// Everything the main loop reacts to.
enum Msg {
    Term(Event),
    Lsp(crate::lsp::Incoming),
    /// What the control panel's search or `find.grep` found.
    Search(crate::search::Found),
    Files(Box<crate::picker::Menu>),
    Preview(crate::picker::Loaded),
    /// What the model that `[predict]` names answered.
    Predict(crate::predict::Incoming),
    /// What git said about the files.
    Git(Box<crate::git_view::Answer>),
    /// The program in the terminal or the agent's pane printed something, or ended.
    Shell,
    /// A value a plugin sent from another thread, for that plugin.
    Plugin(usize, Box<dyn std::any::Any + Send>),
    /// The binary on disk changed: `mmte plugin sync` installed a new one.
    Rebuilt,
}

const USAGE: &str = "usage: mmte [file | folder]
       mmte --new [name]
       mmte --session [name]
       mmte grammar list | sync | build <language>...
       mmte plugin sync | list | check
       mmte config default | init
       mmte health";

/// Runs mmte with `plugins` compiled in: what `main` calls. The plugins that
/// come with mmte are added, unless one of `plugins` has the same name.
pub fn run(plugins: &[&'static PluginSpec]) {
    let mut all = plugins.to_vec();
    for b in crate::plugins::BUILT_IN {
        if !plugins.iter().any(|p| p.name == b.name) {
            all.push(*b);
        }
    }
    let plugins = &all[..];
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("-h" | "--help") => {
            println!("{USAGE}");
            return;
        }
        Some("-V" | "--version") => {
            println!("mmte {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        _ => {}
    }
    // No stand-in such as `.mmte/` in the current folder: config there could
    // run commands, and compiled grammars there would be loaded into mmte.
    let Some(cfg_dir) = config::config_dir() else {
        eprintln!("mmte: set HOME or XDG_CONFIG_HOME; mmte keeps its config there");
        process::exit(1);
    };
    match args.first().map(String::as_str) {
        Some("grammar") => process::exit(install::grammar_command(
            &args[1..],
            &Config::load_with(&cfg_dir, plugins),
        )),
        Some("plugin") => process::exit(crate::sync::plugin_command(&args[1..], &cfg_dir, plugins)),
        Some("config") => process::exit(config_command(&args[1..], &cfg_dir)),
        Some("health") if args.len() == 1 => {
            let cfg = Config::load_with(&cfg_dir, plugins);
            let code = install::health(&cfg);
            println!();
            crate::sync::list(&cfg, plugins);
            let problems = crate::plugins::check_configs(plugins, &cfg);
            for p in &problems {
                println!("  {p}");
            }
            for w in crate::plugins::claim_warnings(plugins, &cfg) {
                println!("  warning: {w}");
            }
            process::exit(if problems.is_empty() { code } else { 1 });
        }
        _ => {}
    }
    let Some(start) = start_for(&args) else {
        eprintln!("{USAGE}");
        process::exit(2);
    };

    // Taken now: after `mmte plugin sync` this path holds the new binary.
    let exe = env::current_exe().ok();
    // First start: put the default config where it can be edited.
    let installed = config::install_default(&cfg_dir);
    let cfg = Config::load_or_default(&cfg_dir, plugins);
    let undo_dir = state_dir().filter(|_| cfg.options.undofile).map(|d| d.join("undo"));
    let mut args = args;
    let mut start = start;
    let mut at = None;
    if let Start::File(path) = &mut start {
        // `file:12`, as compilers print it.
        if let Some((file, line, col)) = crate::finder::split_place(&path.to_string_lossy()) {
            // Not for `:restart`, which goes back to where the cursor was.
            args = vec![file.to_string_lossy().into_owned()];
            *path = file;
            at = Some((line, col));
        }
    }
    let path = match &start {
        Start::File(path) => Some(path.clone()),
        _ => None,
    };
    // A folder opens as a listing of its files.
    let folder = path.as_ref().filter(|p| p.is_dir()).cloned();
    let doc = match path.as_ref().filter(|_| folder.is_none()) {
        Some(p) => Document::open(p, undo_dir).unwrap_or_else(|e| {
            eprintln!("mmte: {}: {e}", p.display());
            process::exit(1);
        }),
        None => Document::empty(),
    };

    // Before anything is changed: a panic must not leave the shell in this state.
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        leave_terminal();
        report(info);
    }));
    let mut terminal = match enter_terminal() {
        Ok(t) => t,
        Err(e) => {
            leave_terminal();
            eprintln!("mmte: can't use this terminal: {e}");
            process::exit(1);
        }
    };
    // After that hook, so a plugin's panic doesn't reach it.
    crate::plugins::install_panic_hook();
    // Before the input thread starts, or crossterm would read the replies.
    let caps = crate::termcaps::probe();
    let _ = terminal.clear();
    let _ = execute!(stdout(), EnableBracketedPaste);
    // Cmd and other keys the old codes can't tell apart.
    if caps.keyboard {
        let _ = keyboard(true);
    }
    let (tx, rx) = mpsc::channel();
    let mut editor = Editor::new(doc);
    editor.caps = caps;
    editor.plugins = crate::plugins::Plugins::new(plugins);
    let plugin_tx = tx.clone();
    editor.plugins.set_notify(std::sync::Arc::new(move |i, v| {
        plugin_tx.send(Msg::Plugin(i, v)).is_ok()
    }));
    if let Some(dir) = state_dir() {
        crate::fsutil::secure_state_dir(&dir);
    }
    editor.set_state_dir(state_dir());
    editor.trash_command = crate::file_ops::trash_command();
    // Language server messages wake the main loop like keys do.
    let lsp_tx = tx.clone();
    editor
        .lsp
        .set_notify(std::sync::Arc::new(move |m| drop(lsp_tx.send(Msg::Lsp(m)))));
    let search_tx = tx.clone();
    editor
        .finds
        .set_notify(std::sync::Arc::new(move |f| drop(search_tx.send(Msg::Search(f)))));
    let files_tx = tx.clone();
    editor.ide.files.notify = Some(Arc::new(move |menu| drop(files_tx.send(Msg::Files(menu)))));
    let preview_tx = tx.clone();
    editor.ide.loader.notify = Some(Arc::new(move |result| drop(preview_tx.send(Msg::Preview(result)))));
    let predict_tx = tx.clone();
    editor
        .predict
        .set_notify(std::sync::Arc::new(move |m| drop(predict_tx.send(Msg::Predict(m)))));
    let git_tx = tx.clone();
    editor
        .git_view
        .set_notify(std::sync::Arc::new(move |a| drop(git_tx.send(Msg::Git(Box::new(a))))));
    let shell_tx = tx.clone();
    let notify = std::sync::Arc::new(move || drop(shell_tx.send(Msg::Shell)));
    editor.shell.set_notify(notify.clone());
    editor.agent.set_notify(notify);
    editor.apply_config(&cfg);
    if cfg.errors.is_empty() {
        let path = home_relative(&cfg_dir.join("config.toml"));
        match installed {
            Ok(true) => editor.info(format!("wrote the default config to {path}")),
            Ok(false) => {}
            Err(e) => editor.error(format!("{e}; using the built-in default config")),
        }
    }
    editor.sync_filetree();
    if let Some(dir) = &folder {
        editor.explore(&dir.to_string_lossy());
    }
    editor.start_session(start, &env::current_dir().unwrap_or_default());
    if let Some((line, col)) = at {
        editor.go_to(line, col);
    }
    if let Some(exe) = &exe {
        watch_exe(exe.clone(), tx.clone());
    }
    if let Some(dir) = editor.state_dir.as_ref().map(|state| state.join("edits")) {
        if std::fs::read_dir(&dir).is_ok_and(|mut entries| {
            entries.any(|e| e.is_ok_and(|e| e.path().extension().is_some_and(|x| x == "json")))
        }) {
            editor.error(format!(
                "Pending workspace edits or interrupted save. Recovery plans in {}",
                dir.display()
            ));
        }
    }
    let result = main_loop(&mut terminal, &mut editor, cfg, plugins, tx, rx);
    leave_terminal();
    editor.lsp.shutdown_all();
    editor.finds.stop();
    editor.predict.stop();
    editor.ide.grep.stop();
    editor.shell.stop();
    editor.agent.stop();
    editor.plugins.stop();
    if result.is_err() || !editor.restart_requested {
        editor.end_session();
    }
    if let Err(e) = result {
        eprintln!("mmte: {e}");
        process::exit(1);
    }
    if editor.restart_requested {
        if let Some(exe) = exe {
            editor.save_for_restart();
            editor.end_session();
            restart(&exe, &args);
        }
    }
}

type Screen = Terminal<CrosstermBackend<io::Stdout>>;

fn enter_terminal() -> io::Result<Screen> {
    enable_raw_mode()?;
    execute!(stdout(), EnterAlternateScreen)?;
    Terminal::new(CrosstermBackend::new(stdout()))
}

/// Gives the terminal back as it was, on a normal exit and in a panic alike. Goes on
/// past what fails, to undo as much as it can.
fn leave_terminal() {
    let _ = mouse::capture(mouse::Capture::Off);
    let _ = keyboard(false);
    let _ = execute!(stdout(), DisableBracketedPaste, SetCursorStyle::DefaultUserShape);
    let _ = disable_raw_mode();
    let _ = execute!(stdout(), LeaveAlternateScreen);
}

/// Asks the terminal for the kitty keyboard protocol's codes, or for the old
/// ones again. Does nothing when that is how it is already.
fn keyboard(on: bool) -> io::Result<()> {
    static ON: AtomicBool = AtomicBool::new(false);
    if ON.swap(on, Ordering::SeqCst) == on {
        return Ok(());
    }
    if on {
        // Without the shifted keys, Alt with a capital would arrive as the
        // small letter.
        let flags =
            KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS;
        execute!(stdout(), PushKeyboardEnhancementFlags(flags))
    } else {
        execute!(stdout(), PopKeyboardEnhancementFlags)
    }
}

/// `:restart`: runs the binary again in this process, with the same arguments.
#[cfg(unix)]
fn restart(exe: &std::path::Path, args: &[String]) {
    use std::os::unix::process::CommandExt;
    let e = process::Command::new(exe).args(args).exec();
    eprintln!("mmte: can't restart {}: {e}", exe.display());
    process::exit(1);
}

#[cfg(not(unix))]
fn restart(exe: &std::path::Path, args: &[String]) {
    match process::Command::new(exe).args(args).status() {
        Ok(s) => process::exit(s.code().unwrap_or(1)),
        Err(e) => {
            eprintln!("mmte: can't restart {}: {e}", exe.display());
            process::exit(1);
        }
    }
}

/// Polls the binary's modification time; sends [`Msg::Rebuilt`] once when it changes.
fn watch_exe(exe: PathBuf, tx: mpsc::Sender<Msg>) {
    let modified = |p: &PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let seen = modified(&exe);
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(1));
            if modified(&exe) != seen {
                let _ = tx.send(Msg::Rebuilt);
                return;
            }
        }
    });
}

/// `$XDG_STATE_HOME/mmte`, falling back to `~/.local/state/mmte`. Holds undo files, global marks and command-line history.
pub(crate) fn state_dir() -> Option<PathBuf> {
    let state = env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(crate::fsutil::own_folder(&state))
}

/// Polls the config files' modification times. Cheap, and needs no file-watching crate.
/// Sends `()` on its channel when one changes; stops once the receiver is gone.
fn watch_config(files: Vec<(PathBuf, Option<std::time::SystemTime>)>, tx: mpsc::Sender<()>) {
    thread::spawn(move || {
        let mut files = files;
        loop {
            thread::sleep(Duration::from_millis(500));
            let mut changed = false;
            for (path, seen) in &mut files {
                let now = std::fs::metadata(path.as_path()).and_then(|m| m.modified()).ok();
                if now != *seen {
                    *seen = now;
                    changed = true;
                }
            }
            if changed && tx.send(()).is_err() {
                return;
            }
        }
    });
}

/// `mmte config default | init`.
fn config_command(args: &[String], cfg_dir: &std::path::Path) -> i32 {
    let path = home_relative(&cfg_dir.join("config.toml"));
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["default"] => {
            print!("{}", config::DEFAULT_CONFIG);
            0
        }
        ["init"] => match config::install_default(cfg_dir) {
            Ok(true) => {
                println!("wrote the default config to {path}");
                0
            }
            Ok(false) => {
                println!("{path} is already there; left as it is");
                0
            }
            Err(e) => {
                eprintln!("mmte: {e}");
                1
            }
        },
        _ => {
            eprintln!("usage: mmte config default | init");
            2
        }
    }
}

/// `path` with the home folder as `~`.
pub(crate) fn home_relative(path: &std::path::Path) -> String {
    match env::var_os("HOME").map(PathBuf::from) {
        Some(home) if path.starts_with(&home) => {
            format!("~/{}", path.strip_prefix(&home).unwrap_or(path).display())
        }
        _ => path.display().to_string(),
    }
}

fn reload(ed: &mut Editor, old: Config, plugins: &[&'static PluginSpec]) -> Config {
    let cfg = Config::load_or_default(&old.dir, plugins);
    if cfg.unreadable {
        ed.message = Some(crate::editor::Message {
            text: format!("{} (keeping the previous config)", cfg.errors.join("; ")),
            error: true,
        });
        // Watch the files again, but keep running on the old settings.
        return Config {
            unreadable: false,
            ..old
        };
    }
    ed.message = None;
    ed.apply_config(&cfg);
    if cfg.errors.is_empty() {
        // What applying it had to say still counts, such as how to trust a project.
        let said = ed.message.take();
        ed.message = Some(crate::editor::Message {
            error: said.as_ref().is_some_and(|m| m.error),
            text: said.map_or("config reloaded".into(), |m| format!("config reloaded; {}", m.text)),
        });
    }
    ed.plugin_event(&crate::api::Event::ConfigReloaded);
    cfg
}

/// Whether a search that is running stops for `ev`, and whether any does. The pointer
/// moving is no reason to.
fn waits(ev: &Event) -> Option<bool> {
    match ev {
        Event::Key(k) => {
            let ctrl_c = k.code == KeyCode::Char('c') && k.modifiers == KeyModifiers::CONTROL;
            Some(k.code == KeyCode::Esc || ctrl_c)
        }
        Event::Mouse(m) if m.kind == MouseEventKind::Moved => None,
        _ => Some(false),
    }
}

/// Where the pointer went, when that is all that happened.
fn moved(msg: &Msg) -> Option<Position> {
    match msg {
        Msg::Term(Event::Mouse(ev)) if ev.kind == MouseEventKind::Moved => Some(Position::new(ev.column, ev.row)),
        _ => None,
    }
}

fn is_alt(ev: &Event, c: char) -> bool {
    matches!(ev, Event::Key(k) if k.code == KeyCode::Char(c) && k.modifiers == KeyModifiers::ALT)
}

/// Drops the rest of a graphics reply that came after the probe gave up. crossterm
/// reads `ESC _ Gi=31;OK ESC \` as keys, which would edit the file. (It drops the
/// other replies itself.)
fn skip_reply() {
    while let Ok(true) = event::poll(Duration::from_millis(50)) {
        if event::read().map_or(true, |ev| is_alt(&ev, '\\')) {
            return;
        }
    }
}

fn main_loop(
    terminal: &mut Screen,
    ed: &mut Editor,
    mut cfg: Config,
    plugins: &[&'static PluginSpec],
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
) -> io::Result<()> {
    let input = tx;
    let waiting = Arc::new(Waiting::default());
    ed.set_waiting(waiting.clone());
    let arriving = waiting.clone();
    let late_replies = !ed.caps.answered;
    thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if late_replies && is_alt(&ev, '_') {
                skip_reply();
                continue;
            }
            if let Some(stops) = waits(&ev) {
                arriving.arrived(stops);
            }
            if input.send(Msg::Term(ev)).is_err() {
                break;
            }
        }
    });
    // A new watcher replaces the old one on reload, as the theme file may change.
    let (watch_tx, mut watch_rx) = mpsc::channel();
    watch_config(cfg.watched(), watch_tx);

    let mut shape_now = None;
    let mut disk_checked = Instant::now();
    let mut session_saved = Instant::now();
    // The first file's Open event.
    ed.plugin_tick();
    loop {
        ed.settle_style();
        if std::mem::take(&mut ed.redraw) {
            // Queued, not sent: the terminal holds output back from the frame's first bytes.
            let sync = ed.sync_output();
            if sync {
                queue!(stdout(), BeginSynchronizedUpdate)?;
            }
            terminal.draw(|f| ui::draw(f, ed))?;
            let motion = ed.active_pane().is_some_and(|p| ed.pane(p).wants_motion());
            mouse::capture(if ed.gui() || ed.opts.mouse && motion {
                mouse::Capture::Motion
            } else if ed.opts.mouse || ed.lsp.trust.pending.is_some() {
                mouse::Capture::Buttons
            } else {
                mouse::Capture::Off
            })?;
            // Bar in Insert, underline in Replace, block elsewhere; in the
            // terminal pane, what the program there asked for.
            let pane = ed.active_pane().map(|p| ed.pane(p));
            let shape = match ed.mode {
                _ if pane.is_some() => match pane.and_then(|p| p.emulator()).map(|e| e.screen.cursor_shape) {
                    Some(CursorShape::Beam) => 1,
                    Some(CursorShape::Underline) => 2,
                    _ => 0,
                },
                Mode::Insert => 1,
                Mode::Replace => 2,
                _ => 0,
            };
            if shape_now != Some(shape) {
                let style = match shape {
                    1 => SetCursorStyle::SteadyBar,
                    2 => SetCursorStyle::SteadyUnderScore,
                    _ => SetCursorStyle::SteadyBlock,
                };
                execute!(stdout(), style)?;
                shape_now = Some(shape);
            }
            // The terminal shows the whole frame at once.
            if sync {
                execute!(stdout(), EndSynchronizedUpdate)?;
            }
        }

        // Wake for housekeeping even when the next editor deadline is far away.
        // A housekeeping wakeup alone doesn't need another frame.
        let (wake, redraw) = ed.deadlines();
        let poll = Duration::from_millis(250);
        let wait = wake.map_or(poll, |d| d.saturating_duration_since(Instant::now()).min(poll));
        let first = match rx.recv_timeout(wait) {
            Ok(m) => Some(m),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Err(io::Error::other("input thread stopped")),
        };
        ed.on_timeout();
        let config_changed = watch_rx.try_iter().count() > 0;
        let mut batch = first.into_iter().chain(rx.try_iter()).peekable();
        while let Some(msg) = batch.next() {
            if let Some(at) = moved(&msg) {
                // Only where it ended up counts.
                if batch.peek().and_then(moved).is_none() {
                    ed.redraw |= ed.pointer_moved(at);
                }
                continue;
            }
            if let Msg::Term(ev) = &msg {
                if let Some(stops) = waits(ev) {
                    waiting.taken(stops);
                }
            }
            // Read below, once a batch, or a program that never stops printing
            // would keep this loop from ending.
            ed.redraw |= !matches!(msg, Msg::Shell);
            match msg {
                Msg::Shell => {}
                Msg::Term(Event::Key(key)) => ed.handle_key(key),
                Msg::Term(Event::Mouse(ev)) => ed.handle_mouse(ev),
                Msg::Term(Event::Paste(text)) => ed.handle_paste(&text),
                Msg::Term(_) => {} // resize: the next draw picks up the new size
                Msg::Lsp(m) => ed.handle_lsp(m),
                Msg::Search(found) => ed.search_found(found),
                Msg::Files(menu) => ed.files_found(*menu),
                Msg::Preview(result) => ed.ide.loader.loaded(result),
                Msg::Predict(m) => ed.prediction_arrived(m),
                Msg::Git(answer) => ed.git_answered(*answer),
                Msg::Plugin(i, v) => ed.plugin_message(i, v),
                Msg::Rebuilt => {
                    ed.message = Some(crate::editor::Message {
                        text: "mmte rebuilt; :restart to load".into(),
                        error: false,
                    })
                }
            }
            if ed.quit {
                return Ok(());
            }
        }
        if disk_checked.elapsed() >= Duration::from_millis(500) {
            disk_checked = Instant::now();
            ed.check_disk();
        }
        // The terminal window can close at any time.
        if session_saved.elapsed() >= Duration::from_secs(2) {
            session_saved = Instant::now();
            ed.session_tick();
            ed.lsp_look_again();
        }
        ed.terminal_tick();
        // One didChange per batch of keys, not one per key.
        ed.lsp_sync();
        ed.predict_tick();
        ed.plugin_tick();
        ed.sync_filetree();
        ed.git_tick();
        let written = std::mem::take(&mut ed.config_written);
        ed.redraw |= redraw.is_some_and(|d| d <= Instant::now());
        if config_changed || ed.reload_requested || written {
            ed.redraw = true;
            if config_changed || ed.reload_requested {
                cfg = reload(ed, cfg, plugins);
            } else {
                cfg.theme = ed.theme.clone();
            }
            ed.reload_requested = false;
            // The old watcher stops when its receiver is dropped here.
            let (watch_tx, rx2) = mpsc::channel();
            watch_rx = rx2;
            watch_config(cfg.watched(), watch_tx);
        }
    }
}

/// What the command line asks to open, or `None` when it makes no sense.
fn start_for(args: &[String]) -> Option<Start> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Some(match args[..] {
        [] => Start::Last,
        ["--new"] => Start::New(None),
        ["--new", name] => Start::New(Some(name.into())),
        ["--session"] => Start::Choose,
        ["--session", name] => Start::Named(name.into()),
        [path] => Start::File(path.into()),
        _ => return None,
    })
}

#[cfg(test)]
mod start_tests {
    use super::*;

    #[test]
    fn command_lines() {
        let start = |line: &str| start_for(&line.split_whitespace().map(String::from).collect::<Vec<_>>());
        assert_eq!(start(""), Some(Start::Last));
        assert_eq!(start("--new"), Some(Start::New(None)));
        assert_eq!(start("--new x"), Some(Start::New(Some("x".into()))));
        assert_eq!(start("--session"), Some(Start::Choose));
        assert_eq!(start("--session x"), Some(Start::Named("x".into())));
        assert_eq!(start("a.txt"), Some(Start::File("a.txt".into())));
        assert_eq!(start("a.txt b.txt"), None);
        assert_eq!(start("--new x y"), None);
    }

    #[test]
    fn a_reload_still_says_what_is_not_trusted() {
        let dir = env::temp_dir().join(format!("mmte-reload-{}", process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join("a.toml"), "a = 1\n").unwrap();
        let old = Config::load(&dir);
        let mut ed = Editor::new(crate::document::Document::open(&dir.join("a.toml"), None).unwrap());
        ed.lsp.set_notify(Arc::new(|_| {}));
        ed.apply_config(&old);
        let text = |ed: &Editor| ed.message.as_ref().unwrap().text.clone();
        let old = reload(&mut ed, old, &[]);
        assert_eq!(text(&ed), "config reloaded");
        let server = "[[language]]\nname = \"toml\"\nserver = \"sh\"\n";
        std::fs::write(dir.join("languages.toml"), server).unwrap();
        reload(&mut ed, old, &[]);
        assert!(text(&ed).starts_with("config reloaded; "), "{}", text(&ed));
        assert!(text(&ed).contains(":lsp trust"), "{}", text(&ed));
        let _ = std::fs::remove_dir_all(dir);
    }
}
