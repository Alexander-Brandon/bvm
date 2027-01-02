//! Editor state and input handling, independent of the terminal so tests can
//! drive it with key strings. Motions and operators live in `ops.rs`, ex
//! commands in `ex.rs`.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use ratatui_crossterm::crossterm::event::{KeyEvent, KeyEventKind};
use unicode_width::UnicodeWidthChar;

use crate::config::Config;
use crate::document::Document;
use crate::grammar::{self, Act, Cmd, InsertAt, Parsed, VisualKind};
use crate::keymap::{Action, Builtin, Keymap, Lookup, MapMode};
use crate::keys::{self, ctrl};
use crate::motion;
use crate::options::Options;
use crate::registers::Registers;
use crate::syntax::{Highlights, Runtime, Syntax};
use crate::theme::Theme;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Insert,
    Replace,
    Visual(VisualKind),
    /// Typing an ex command (`:`) or a search (`/`, `?`).
    CmdLine {
        kind: char,
        text: String,
    },
}

impl Mode {
    pub fn label(&self) -> &'static str {
        match self {
            Mode::Normal => "NORMAL",
            Mode::Insert => "INSERT",
            Mode::Replace => "REPLACE",
            Mode::Visual(VisualKind::Char) => "VISUAL",
            Mode::Visual(VisualKind::Line) => "V-LINE",
            Mode::Visual(VisualKind::Block) => "V-BLOCK",
            Mode::CmdLine { .. } => "COMMAND",
        }
    }
}

#[derive(Clone)]
pub struct Message {
    pub text: String,
    pub error: bool,
}

/// What part of the document is on screen. Updated by the renderer.
#[derive(Debug, Clone, Copy, Default)]
pub struct View {
    pub top: usize,
    /// How many rows of that line are above the window, when lines wrap.
    pub(crate) skip: usize,
    /// Leftmost display column shown.
    pub left: usize,
    pub height: usize,
    pub width: usize,
}

/// The size of a Visual selection, for repeating a Visual operator with `.`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VisualSpan {
    pub kind: VisualKind,
    pub lines: usize,
    /// Chars on a one-line selection, the end column on a longer one, or the block width.
    pub cols: usize,
    pub to_end: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct Repeat {
    pub cmd: Cmd,
    /// Keys typed in Insert or Replace mode after the command.
    pub insert: Option<String>,
    pub visual: Option<VisualSpan>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InsertKind {
    Plain,
    OpenBelow,
    OpenAbove,
    /// Visual-block `I`, `A` or `c`: copy the first line's text to the others.
    Block {
        first: usize,
        last: usize,
        vcol: usize,
        to_end: bool,
        append: bool,
        home: usize,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct InsertSession {
    pub cmd: Option<Cmd>,
    pub keys: String,
    pub count: usize,
    pub kind: InsertKind,
    pub start: usize,
    pub visual: Option<VisualSpan>,
    /// How many lines there were. A block is the same lines only while there still are.
    pub lines: usize,
}

/// Where the command line came from, so Enter knows what to do with it.
#[derive(Debug, Clone, Default)]
pub(crate) struct CmdLineCtx {
    git_target: Option<crate::git_view::GitTarget>,
    pub op: Option<Cmd>,
    pub count: Option<usize>,
    pub visual: Option<VisualKind>,
    pub saved_cursor: usize,
}

/// An uppercase mark: a position in some file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalMark {
    pub path: PathBuf,
    pub line: usize,
    pub col: usize,
}

pub struct Editor {
    pub doc: Document,
    pub mode: Mode,
    /// Cursor as a char index into the document.
    pub cursor: usize,
    /// Display column `j` and `k` aim for; `usize::MAX` after `$`.
    pub(crate) want_col: usize,
    /// The column on screen that moving by rows of wrapped lines keeps to, while the
    /// cursor is at this place.
    pub(crate) want_x: Option<(usize, usize)>,
    pub opts: Options,
    /// What the terminal said it can do at startup.
    pub caps: crate::termcaps::Caps,
    pub regs: Registers,
    /// Keys of the Normal or Visual command being typed.
    pub pending: String,
    /// The other end of the Visual selection.
    pub anchor: usize,
    pub(crate) last_visual: Option<(VisualKind, usize, usize, bool)>,
    pub(crate) last_find: Option<(grammar::FindKind, char)>,
    /// Last search pattern and whether it went forward.
    pub(crate) search: Option<(String, bool)>,
    /// Highlight search matches (cleared by `:noh` until the next search).
    pub hl_search: bool,
    /// Live match while typing a search, for the renderer.
    pub inc_match: Option<(usize, usize)>,
    pub(crate) typed: crate::find::Typed,
    pub(crate) last_offset: Option<crate::find::LastOffset>,
    pub(crate) tally: Option<crate::find::Tally>,
    /// The keys a search stops for; `None` in tests, where it never does.
    pub(crate) waiting: Option<std::sync::Arc<crate::find::Waiting>>,
    pub(crate) last_sub: Option<(String, String, String)>,
    /// While `:g` runs: the substitutions and lines its `:s` commands changed.
    pub(crate) global: Option<(usize, usize)>,
    /// A `:s///c` asking about each match; it takes every key until done.
    pub(crate) confirm: Option<crate::confirm::ConfirmSub>,
    /// A `:s` shown while it is typed, taken back before the next key.
    pub(crate) sub_preview: Option<crate::ex::SubPreview>,
    /// What the previewed `:s` replaced (or matched), as char ranges, in order.
    pub sub_spans: Vec<(usize, usize)>,
    /// Set while a preview runs: `:s` records its replacements here.
    pub(crate) sub_record: Option<Vec<(usize, usize)>>,
    pub(crate) dot: Option<Repeat>,
    /// Register being recorded into and the keys so far.
    pub recording: Option<(char, String)>,
    pub(crate) last_macro: Option<char>,
    pub(crate) insert: Option<InsertSession>,
    pub(crate) insert_pending: Option<char>,
    /// Line whose white space was only auto-indent, removed if left untouched.
    pub(crate) auto_indent_line: Option<usize>,
    pub(crate) replaced: Vec<Option<char>>,
    pub(crate) cmd_ctx: CmdLineCtx,
    /// `:` and search history.
    pub history: crate::cmdline::History,
    pub(crate) hist_nav: Option<crate::cmdline::HistoryNav>,
    /// A Tab completion being stepped through, shown above the command line.
    pub wild: Option<crate::cmdline::Wild>,
    /// Above zero while feeding keys from a macro, so they aren't recorded again.
    pub(crate) replaying: usize,
    /// True while `.` replays a change, so it doesn't replace itself.
    pub(crate) repeating: bool,
    /// Start of a linewise motion's region, for operators that return the cursor there.
    pub(crate) op_start: Option<usize>,
    /// Set when a command fails; stops a running macro.
    pub(crate) failed: bool,
    pub global_marks: HashMap<char, GlobalMark>,
    pub(crate) state_dir: Option<PathBuf>,
    pub(crate) undo_dir: Option<PathBuf>,
    /// Moves a file or folder to the Trash, its path added at the end. Empty, as in
    /// tests, moves nothing: only the app itself sets the real one.
    pub trash_command: Vec<String>,
    pub message: Option<Message>,
    /// Set by input, deadlines and background work that changes the display.
    pub(crate) redraw: bool,
    pub view: View,
    pub mouse: crate::mouse::Mouse,
    /// The cursors besides this one (see [`crate::cursors`]).
    pub(crate) cursors: crate::cursors::Cursors,
    /// The mouse style's selection (see [`crate::gui`]), whether the style was
    /// on when last looked at, and the line last copied with nothing selected.
    pub(crate) select: Option<crate::gui::Select>,
    pub(crate) gui_on: bool,
    pub(crate) copied_line: Option<String>,
    /// The control panel's search, and whether its selected result was opened.
    pub finds: crate::search::SearchView,
    pub shell: crate::shell::Shell,
    /// The pane with the keys, when the screen is too small to show it. They go nowhere
    /// then: its program would get them unseen, and the file isn't what they are for.
    pub(crate) crowded_out: Option<crate::shell::Pane>,
    pub(crate) finished_programs: Vec<(usize, u32, i32)>,
    pub agent: crate::agents::Agents,
    pub(crate) finds_opened: bool,
    /// The control panel's plugins page.
    pub plugin_view: crate::plugin_view::PluginView,
    pub session_view: crate::session_view::SessionView,
    pub git_view: crate::git_view::GitView,
    /// The keys of a listing or page, while `?` shows them.
    pub(crate) keys_help: Option<crate::keys_help::KeysHelp>,
    /// Two versions of a file side by side (see [`crate::diff`]).
    pub(crate) diff: Option<crate::diff::Diff>,
    pub page_view: crate::page_view::PageView,
    /// The control panel's theme page.
    pub theme_view: crate::theme_view::ThemeView,
    /// Splits: the windows without the cursor (see [`crate::windows`]).
    pub windows: crate::windows::Windows,
    /// Keys resize the window until one ends it (`window.resize`).
    pub resizing: bool,
    pub quit: bool,
    pub theme: Theme,
    pub predict: crate::predict::Predict,
    /// mmte changed config.toml or the theme's file itself, and has that in effect
    /// already: they needn't be read again.
    pub(crate) config_written: bool,
    /// Goes up when the theme changes, so cached highlights are redrawn.
    pub theme_gen: u64,
    pub keymap: Keymap,
    /// Grammars and languages; `None` until a config is applied (and in tests).
    pub runtime: Option<Rc<Runtime>>,
    pub syntax: Option<Syntax>,
    /// The buffer's language, from its name or `#!` line.
    pub language: Option<String>,
    /// Options as config.toml sets them, before per-language settings.
    pub(crate) config_opts: Options,
    /// config.toml's options as written, before positions saved from dragging.
    pub(crate) written_opts: Options,
    /// Keys typed so far that may be a key binding.
    pub map_pending: String,
    map_deadline: Option<Instant>,
    /// What the pending keys mean on their own: a plugin's motion that a
    /// longer key could still extend. Enter runs it; a key that extends
    /// nothing runs it and then itself.
    pub(crate) grammar_fallback: Option<grammar::Cmd>,
    /// Above zero while feeding keys from a binding, so they aren't bound again.
    noremap: usize,
    /// Set by the config.reload action; the main loop reloads and clears it.
    pub reload_requested: bool,
    /// `:restart`: run the binary again once the main loop ends.
    pub restart_requested: bool,
    /// `:wqa!` quit with text that has no file name: it stays in the session.
    pub(crate) quit_keeps: bool,
    pub lsp: crate::lsp::Client,
    pub ide: crate::ide::Ide,
    /// Files open in the background (see [`crate::buffers`]).
    pub parked: Vec<crate::buffers::Parked>,
    pub(crate) disk_group: usize,
    pub(crate) wrap_cache: std::cell::RefCell<crate::wrap::Cache>,
    pub(crate) jumps: Vec<crate::buffers::Jump>,
    pub(crate) jump_idx: usize,
    /// A file's rename that waits for language servers (see [`crate::file_ops`]).
    pub(crate) renaming: Option<crate::file_ops::Renaming>,
    pub(crate) rename_ticket: u64,
    /// What `select.grow` selected (see [`crate::grow`]).
    pub(crate) grown: Option<crate::grow::Grown>,
    /// The file tree, while 'filetree' is on (see [`crate::explorer`]).
    pub tree: Option<crate::explorer::Explorer>,
    /// `:Explore`'s listing, shown in the main area in place of the file.
    pub explore: Option<crate::explorer::Explorer>,
    pub focus: crate::explorer::Focus,
    /// The control panel's view when last drawn, and the file it was over.
    pub(crate) view_drawn: Option<(crate::panel::View, u64)>,
    /// The plugins compiled into this binary (see [`crate::plugins`]).
    pub plugins: crate::plugins::Plugins,
    /// Each file's buffer number, less one: numbers are never reused.
    pub(crate) numbered: Vec<crate::buffers::Numbered>,
    /// What is kept for next time (see [`crate::session`]).
    pub(crate) session: Option<crate::session::Session>,
    /// The tab line's order and names, worked out again when the open files change.
    pub(crate) tab_cache: crate::buffers::TabCache,
}

/// Cells a char takes when it starts at display column `col`.
pub fn char_width(c: char, col: usize, tabstop: usize) -> usize {
    match c {
        '\t' => tabstop - col % tabstop,
        '\n' => 1,
        c if c.is_control() => 2, // drawn as ^X
        c => c.width().unwrap_or(0),
    }
}

impl Editor {
    /// Whether frames are sent as synchronized updates: `termsync`, and for
    /// `auto` what the terminal said.
    pub fn sync_output(&self) -> bool {
        match self.opts.termsync.as_str() {
            "yes" => true,
            "no" => false,
            _ => self.caps.sync,
        }
    }

    pub fn new(doc: Document) -> Self {
        let mut regs = Registers::default();
        regs.file_name = doc.path.as_ref().map(|p| p.display().to_string());
        let mut ed = Editor {
            doc,
            mode: Mode::Normal,
            cursor: 0,
            want_col: 0,
            want_x: None,
            opts: Options::default(),
            caps: Default::default(),
            regs,
            pending: String::new(),
            anchor: 0,
            last_visual: None,
            last_find: None,
            search: None,
            hl_search: false,
            inc_match: None,
            typed: Default::default(),
            last_offset: None,
            tally: None,
            waiting: None,
            sub_preview: None,
            global: None,
            confirm: None,
            history: Default::default(),
            hist_nav: None,
            wild: None,
            sub_spans: Vec::new(),
            sub_record: None,
            last_sub: None,
            dot: None,
            recording: None,
            last_macro: None,
            insert: None,
            insert_pending: None,
            auto_indent_line: None,
            replaced: Vec::new(),
            cmd_ctx: CmdLineCtx::default(),
            replaying: 0,
            repeating: false,
            op_start: None,
            failed: false,
            global_marks: HashMap::new(),
            state_dir: None,
            undo_dir: None,
            trash_command: Vec::new(),
            message: None,
            redraw: true,
            windows: Default::default(),
            resizing: false,
            view: View::default(),
            mouse: Default::default(),
            cursors: Default::default(),
            select: None,
            gui_on: false,
            copied_line: None,
            finds: Default::default(),
            shell: Default::default(),
            crowded_out: None,
            finished_programs: Vec::new(),
            agent: Default::default(),
            finds_opened: false,
            plugin_view: Default::default(),
            session_view: Default::default(),
            git_view: Default::default(),
            keys_help: None,
            diff: None,
            page_view: Default::default(),
            theme_view: Default::default(),
            quit: false,
            theme: Theme::load("default", None).expect("built-in theme"),
            theme_gen: 0,
            config_written: false,
            predict: Default::default(),
            keymap: Keymap::default(),
            runtime: None,
            syntax: None,
            language: None,
            config_opts: Options::default(),
            written_opts: Options::default(),
            map_pending: String::new(),
            map_deadline: None,
            grammar_fallback: None,
            noremap: 0,
            reload_requested: false,
            restart_requested: false,
            quit_keeps: false,
            lsp: Default::default(),
            ide: Default::default(),
            parked: Vec::new(),
            disk_group: 0,
            wrap_cache: Default::default(),
            jumps: Vec::new(),
            renaming: None,
            rename_ticket: 0,
            grown: None,
            jump_idx: 0,
            tree: None,
            explore: None,
            focus: crate::explorer::Focus::Editor,
            view_drawn: None,
            plugins: Default::default(),
            numbered: Vec::new(),
            session: None,
            tab_cache: Default::default(),
        };
        ed.want_col = ed.cursor_display_col();
        // The first file is buffer 1.
        if let Some(p) = ed.doc.path.clone() {
            ed.number_of(ed.doc.id, Some(&p));
        }
        ed
    }

    /// Where undo files and global marks are kept; `None` keeps everything in memory.
    /// Applies a loaded config: options, theme, key bindings, languages.
    pub fn apply_config(&mut self, cfg: &Config) {
        self.config_opts = cfg.options.clone();
        self.written_opts = cfg.options.clone();
        self.load_positions();
        self.theme = cfg.theme.clone();
        self.theme_gen += 1;
        let v = &self.theme_view;
        let same = v.draft.name == self.theme.name && v.draft.text == self.theme.text;
        if v.open && !v.changed() && !same {
            self.start_draft();
        }
        self.keymap = cfg.keymap.clone();
        self.lsp.tool_path = cfg.tool_path.clone();
        self.plugins.configure(cfg);
        self.predict.configure(cfg.predict.clone());
        if self.plugin_view.open {
            self.plugins.inspect();
        }
        let first = self.runtime.is_none();
        self.runtime = Some(Rc::new(Runtime::new(cfg.languages.clone(), cfg.dir.clone())));
        self.windows.detach_all();
        if !self.config_opts.undofile {
            self.undo_dir = None;
        }
        let mut untrusted = None;
        if first {
            self.attach_language();
        } else {
            self.attach_syntax();
            untrusted = self.lsp_attach_quietly();
        }
        self.lsp_reconcile_parked();
        if let Some(first) = cfg.errors.first() {
            let more = match cfg.errors.len() {
                1 => String::new(),
                n => format!(" (and {} more: run mmte health)", n - 1),
            };
            self.error(format!("{first}{more}"));
        } else {
            // A plugin's key that config.toml, mmte or another plugin already
            // uses: config.toml wins over a plugin, a plugin over mmte. Say so.
            let warnings = crate::plugins::claim_warnings(&self.plugins.specs(), cfg);
            if let Some(first) = warnings.first() {
                let more = match warnings.len() {
                    1 => String::new(),
                    n => format!(" (and {} more: run mmte plugin check)", n - 1),
                };
                self.info(format!("warning: {first}{more}"));
            }
        }
        // It won't be asked about again, so nothing above may hide it.
        if let (Some(hint), Some(m)) = (untrusted, self.message.as_mut()) {
            if !m.text.contains(&hint) {
                m.text = format!("{hint}; {}", m.text);
            }
        }
    }

    /// Detects the buffer's language and sets up highlighting, per-language
    /// options and its language server. Runs when a config is applied and
    /// whenever another file is opened.
    pub fn attach_language(&mut self) {
        self.attach_syntax();
        self.lsp_attach();
    }

    fn attach_syntax(&mut self) {
        self.windows.detach(self.doc.id);
        let (new, message) = self.attach_doc();
        self.opts = new.opts;
        self.language = new.language;
        self.syntax = new.syntax;
        self.regs.unnamed_plus = self.opts.clipboard_has("unnamedplus") || self.opts.clipboard_has("unnamed");
        self.regs.osc52 = self.opts.clipboard_has("osc52");
        match message {
            Some(Ok(text)) => self.info(text),
            Some(Err(e)) => self.error(e),
            None => {}
        }
    }

    /// The current document's language, options and syntax tree, and anything
    /// worth saying about them.
    pub(crate) fn attach_doc(&mut self) -> (crate::windows::Attached, Option<Result<String, String>>) {
        let (mut a, lang) = self.attach_options();
        let (Some(rt), Some(lang)) = (self.runtime.clone(), lang) else {
            return (a, None);
        };
        let mut message = None;
        match rt.grammar(&lang.name).and_then(|g| Syntax::new(g, &mut self.doc)) {
            Ok(s) => {
                if s.gave_up {
                    message = Some(Ok(format!(
                        "{}: too slow to parse, showing it plain",
                        self.doc.display_name()
                    )));
                }
                a.syntax = Some(s);
            }
            // A grammar that isn't installed is normal; one that is but won't load is worth saying.
            Err(e) if rt.library_path(&lang.name).exists() => message = Some(Err(e)),
            Err(_) => {}
        }
        (a, message)
    }

    /// The same without the syntax tree, and the language's settings.
    pub(crate) fn attach_options(&self) -> (crate::windows::Attached, Option<crate::languages::Language>) {
        let mut a = crate::windows::Attached {
            opts: self.config_opts.clone(),
            language: None,
            syntax: None,
        };
        if !a.opts.wrap_chosen {
            let end = self.doc.path.as_ref().and_then(|p| p.extension());
            let end = end.map(|e| e.to_string_lossy().to_lowercase());
            a.opts.wrap = matches!(end.as_deref(), Some("md" | "markdown" | "txt" | "text"));
        }
        let Some(rt) = self.runtime.clone() else {
            return (a, None);
        };
        let first_line: String = self.doc.text.line(0).chars().take(200).collect();
        let Some(lang) = rt.languages.detect(self.doc.path.as_deref(), &first_line) else {
            return (a, None);
        };
        let lang = lang.clone();
        a.language = Some(lang.name.clone());
        if let Some(n) = lang.tab_width {
            a.opts.tabstop = n;
            a.opts.shiftwidth = lang.shift_width.unwrap_or(n);
        }
        if let Some(n) = lang.shift_width {
            a.opts.shiftwidth = n;
        }
        if let Some(e) = lang.expand_tab {
            a.opts.expandtab = e;
        }
        (a, Some(lang))
    }

    /// Syntax styles for the visible lines, when the buffer has a grammar.
    pub fn highlights(&mut self, first: usize, count: usize) -> Option<Rc<Highlights>> {
        if self.syntax.as_ref().is_some_and(|s| !s.is_for(&self.doc)) {
            self.attach_language();
        }
        let rt = self.runtime.clone()?;
        let syntax = self.syntax.as_mut()?;
        syntax.highlights(&mut self.doc, first, count, &rt, &self.theme, self.theme_gen)
    }

    pub fn set_state_dir(&mut self, dir: Option<PathBuf>) {
        self.undo_dir = dir.as_ref().map(|d| d.join("undo"));
        self.lsp.log_dir = dir.as_ref().map(|d| d.join("lsp"));
        self.lsp.trust.set_dir(dir.as_ref().map(|d| d.join("lsp-trust")));
        self.plugins.log_dir = dir.as_ref().map(|d| d.join("plugins"));
        self.state_dir = dir;
        self.load_global_marks();
        self.load_history();
        self.regs.use_clipboard = self.state_dir.is_some();
    }

    // ---- cursor geometry -----------------------------------------------------

    pub fn line(&self) -> usize {
        self.doc.line_of(self.cursor)
    }

    /// Cursor column in chars within its line.
    pub fn col(&self) -> usize {
        self.cursor - self.doc.line_start(self.line())
    }

    pub(crate) fn col_of(&self, pos: usize) -> usize {
        pos - self.doc.line_start(self.doc.line_of(pos))
    }

    pub(crate) fn line_end(&self, line: usize) -> usize {
        self.doc.line_start(line) + self.doc.line_len(line)
    }

    pub(crate) fn last_line(&self) -> usize {
        self.doc.len_lines() - 1
    }

    /// Display column of char column `col` on `line`.
    pub fn display_col(&self, line: usize, col: usize) -> usize {
        self.display_prefix(line, col, usize::MAX).1
    }

    /// Characters and cells before either limit. Skip whole runs of ordinary
    /// ASCII, but measure tabs and Unicode at their actual display columns.
    pub(crate) fn display_prefix(&self, line: usize, chars: usize, cells: usize) -> (usize, usize) {
        let (mut n, mut col) = (0, 0);
        for chunk in self.doc.text.line(line).chunks() {
            if n == chars {
                break;
            }
            let count = chunk.len().min(chars - n);
            if count >= 64 && chunk.as_bytes()[..count].iter().all(|b| (b' '..=b'~').contains(b)) {
                let skip = count.min(cells - col);
                n += skip;
                col += skip;
                if skip < count {
                    break;
                }
                continue;
            }
            for c in chunk.chars().take(chars - n) {
                let next = col + char_width(c, col, self.opts.tabstop);
                if next > cells {
                    return (n, col);
                }
                n += 1;
                col = next;
            }
        }
        (n, col)
    }

    /// Display column where the char at `pos` ends.
    pub(crate) fn display_end(&self, pos: usize) -> usize {
        let line = self.doc.line_of(pos);
        let col = self.col_of(pos);
        let start = self.display_col(line, col);
        start
            + self
                .doc
                .char_at(pos)
                .filter(|c| *c != '\n')
                .map_or(1, |c| char_width(c, start, self.opts.tabstop))
    }

    /// Char column on `line` that covers display column `target`, limited to `max_col`.
    pub(crate) fn col_for_display(&self, line: usize, target: usize, max_col: usize) -> usize {
        self.display_prefix(line, max_col, target).0
    }

    /// Last column the cursor may sit on: past the end only in Insert and Replace.
    pub(crate) fn max_col(&self, line: usize) -> usize {
        let len = self.doc.line_len(line);
        if matches!(self.mode, Mode::Insert | Mode::Replace) {
            len
        } else {
            len.saturating_sub(1)
        }
    }

    /// Moves to `pos`, kept on a valid column, and remembers its display column.
    pub(crate) fn set_cursor(&mut self, pos: usize) {
        let pos = pos.min(self.doc.text.len_chars());
        let line = self.doc.line_of(pos);
        let start = self.doc.line_start(line);
        self.cursor = start + (pos - start).min(self.max_col(line));
        self.want_col = self.cursor_display_col();
        self.want_x = None;
    }

    /// Display column the cursor shows at. Outside Insert mode a tab shows the
    /// cursor on its last cell, and `j`/`k` aim for that column.
    pub fn cursor_display_col(&self) -> usize {
        let line = self.line();
        let col = self.display_col(line, self.col());
        let on_tab = self.doc.char_at(self.cursor) == Some('\t');
        if on_tab && !matches!(self.mode, Mode::Insert | Mode::Replace) {
            self.display_end(self.cursor) - 1
        } else {
            col
        }
    }

    /// Moves to `line`, at the remembered display column.
    pub(crate) fn goto_line(&mut self, line: usize) {
        let line = line.min(self.last_line());
        let max = self.max_col(line);
        let col = if self.want_col == usize::MAX {
            max
        } else {
            self.col_for_display(line, self.want_col, max)
        };
        self.cursor = self.doc.line_start(line) + col;
        self.want_x = None;
    }

    pub(crate) fn goto_first_non_blank(&mut self, line: usize) {
        let line = line.min(self.last_line());
        self.set_cursor(motion::first_non_blank(&self.doc, line));
    }

    /// The indent a new line gets from `line`: same width, rebuilt with tabs
    /// unless 'expandtab'.
    pub(crate) fn auto_indent(&self, line: usize) -> String {
        let n = self.indent_of(line).chars().count();
        let width = self.display_col(line, n);
        self.make_indent(width)
    }

    pub(crate) fn indent_of(&self, line: usize) -> String {
        self.doc
            .text
            .line(line)
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect()
    }

    // ---- messages ------------------------------------------------------------

    pub(crate) fn info(&mut self, text: impl Into<String>) {
        self.redraw = true;
        self.message = Some(Message {
            text: text.into(),
            error: false,
        });
    }

    pub(crate) fn error(&mut self, text: impl Into<String>) {
        self.redraw = true;
        self.message = Some(Message {
            text: text.into(),
            error: true,
        });
        self.failed = true;
    }

    /// A command that could not run: no message, but a running macro stops.
    pub(crate) fn fail(&mut self) {
        self.failed = true;
    }

    // ---- input ---------------------------------------------------------------

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        use ratatui_crossterm::crossterm::event::{KeyCode, KeyModifiers};
        if self.lsp.trust.pending.is_some() {
            // Nothing that ordinary typing could hit says yes.
            let plain = key.kind == KeyEventKind::Press && key.modifiers.is_empty();
            match key.code {
                KeyCode::Char('n') | KeyCode::Esc if plain => self.answer_workspace_trust(false),
                // A queued key must neither change nor accept a choice before the first full frame.
                _ if !self.lsp.trust.presented => {}
                KeyCode::BackTab if key.kind == KeyEventKind::Press => self.lsp.trust.yes ^= true,
                KeyCode::Tab | KeyCode::Left | KeyCode::Right if plain => self.lsp.trust.yes ^= true,
                KeyCode::Enter if plain => self.answer_workspace_trust(self.lsp.trust.yes),
                _ => {}
            }
            self.redraw = true;
            return;
        }
        if self.global_key(key) {
            return self.settle_style();
        }
        if let Some(pane) = self.active_pane() {
            return self.pane_key(pane, key, false);
        }
        if key.modifiers.contains(KeyModifiers::SUPER) {
            self.failed = false;
            self.settle_style();
            self.cmd_key(key);
            return self.settle_style();
        }
        let shift = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
        let redo = key.code == KeyCode::Char('Z') || (key.code == KeyCode::Char('z') && key.modifiers.contains(shift));
        let encoded = if self.gui() && redo && key.modifiers.contains(KeyModifiers::CONTROL) {
            Some(ctrl('y'))
        } else {
            keys::encode(key)
        };
        if let Some(c) = encoded {
            self.failed = false;
            self.settle_style();
            // Terminals send Alt+key as Esc then the key, and it is read that way here.
            if key
                .modifiers
                .contains(ratatui_crossterm::crossterm::event::KeyModifiers::ALT)
            {
                if self.search_active() && self.ide.menu.is_none() && !self.gui() {
                    // Not Esc and then a key for the file.
                    return;
                }
                if self.gui() {
                    // One key there, since Esc does something by itself.
                    let plain = self.ide.menu.is_none() && self.confirm.is_none() && self.gui_typing();
                    if let Some(c) = keys::alt(c).filter(|_| plain) {
                        self.feed(c);
                    }
                    return self.settle_style();
                }
                self.feed(keys::ESC);
            }
            self.feed(c);
            self.settle_style();
        }
    }

    /// Feeds written keys (`ciw<Esc>`), as typed.
    pub fn type_keys(&mut self, notation: &str) {
        for c in keys::parse(notation).chars() {
            self.failed = false;
            self.settle_style();
            self.feed(c);
        }
        self.settle_style();
    }

    pub fn handle_paste(&mut self, text: &str) {
        if self.lsp.trust.pending.is_some() {
            return;
        }
        if let Some(pane) = self.active_pane() {
            return self.pane_paste(pane, text);
        }
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        self.mouse.key_typed();
        self.settle_style();
        if self.confirm.is_some() {
            return;
        }
        if self.ide.menu.is_some() {
            return self.paste_query(&text);
        }
        if self.search_active() {
            return self.paste_search(&text);
        }
        if self.theme_typing() {
            return self.paste_color(&text);
        }
        if self.fans_out() && !matches!(self.mode, Mode::CmdLine { .. }) && !self.listing_active() {
            self.message = None;
            return self.everywhere(|ed| {
                let text = ed.own_part(&text);
                ed.handle_paste(&text);
            });
        }
        match self.mode {
            Mode::Insert if self.gui() => {
                if !self.listing_active() {
                    self.message = None;
                    self.ide.popup = None;
                    self.gui_paste(&text);
                }
            }
            Mode::Insert | Mode::Replace => {
                self.doc.insert(self.cursor, &text);
                self.cursor += text.chars().count();
                self.auto_indent_line = None;
                if let Some(s) = &mut self.insert {
                    s.keys.push_str(&text);
                }
            }
            Mode::CmdLine { .. } => {
                if let Mode::CmdLine { text: t, .. } = &mut self.mode {
                    t.push_str(&text.replace('\n', " "));
                }
            }
            // A file listing has nowhere to put it.
            Mode::Normal if self.listing_active() => {}
            Mode::Normal | Mode::Visual(_) => {
                self.cancel_keys();
                self.ide.popup = None;
                self.message = None;
                self.paste_over(&text);
            }
        }
    }

    /// One key, as a char from `keys`.
    pub fn feed(&mut self, c: char) {
        // The rest of a macro or mapping that opened an untrusted file still runs. It can't
        // answer the question, as only `handle_key` does.
        if self.mouse.context.is_some() {
            return self.context_key(c);
        }
        if c == ctrl('c') && self.copy_hover() {
            return;
        }
        self.mouse.key_typed();
        if self.replaying == 0 {
            if let Some((reg, keys)) = &mut self.recording {
                let stops = c == 'q'
                    && self.confirm.is_none()
                    && self.pending.is_empty()
                    && self.map_pending.is_empty()
                    && matches!(self.mode, Mode::Normal | Mode::Visual(_));
                if stops {
                    let (reg, keys) = (*reg, std::mem::take(keys));
                    self.recording = None;
                    self.cursors.set_macro(reg, &keys);
                    self.regs.set_macro(reg, keys);
                    return;
                }
                keys.push(c);
            }
        }
        if self.confirm.is_some() {
            return self.confirm_key(c);
        }
        self.feed_mapped(c);
    }

    /// The keymap helper's contents. While a sequence starting with the leader
    /// key is being typed in Normal or Visual mode: the keys that can come next,
    /// each with its `name` from the config or else its action. A key that starts
    /// longer bindings shows `+` and its group's name, or the kinds of action.
    pub fn keymap_help(&self) -> Option<Vec<(String, String, bool)>> {
        let leader = self.keymap.leader?;
        if !self.map_pending.starts_with(leader) || !matches!(self.mode, Mode::Normal | Mode::Visual(_)) {
            return None;
        }
        let mode = if matches!(self.mode, Mode::Normal) {
            MapMode::Normal
        } else {
            MapMode::Visual
        };
        let next = self.keymap.continuations(mode, &self.map_pending);
        if next.is_empty() {
            return None;
        }
        let label = |a: &crate::keymap::Action| match a {
            crate::keymap::Action::Named(n) => n.to_string(),
            crate::keymap::Action::Ex(cmd) => format!(":{cmd}"),
            crate::keymap::Action::Keys(k) => k.chars().map(keys::display).collect(),
            crate::keymap::Action::Run(command) => format!("run {command}"),
        };
        let shown = |c: char| if c == ' ' { "␣".to_string() } else { keys::display(c) };
        Some(
            next.into_iter()
                .map(|(c, bindings, group)| {
                    let prefix = format!("{}{c}", self.map_pending);
                    let group_name = self
                        .keymap
                        .groups
                        .iter()
                        .find(|(m, k, _)| *m == mode && *k == prefix)
                        .map(|(_, _, n)| n.clone());
                    let text = if let (true, Some(n)) = (group, group_name) {
                        format!("+{n}")
                    } else if group {
                        // `+lsp/diagnostic`: the kinds of action under this key.
                        let mut kinds: Vec<String> = Vec::new();
                        for b in &bindings {
                            let kind = match &b.action {
                                crate::keymap::Action::Named(n) => n.split('.').next().unwrap_or(n).to_string(),
                                a => label(a),
                            };
                            if !kinds.contains(&kind) {
                                kinds.push(kind);
                            }
                        }
                        format!("+{}", kinds.join("/"))
                    } else {
                        bindings[0].name.clone().unwrap_or_else(|| label(&bindings[0].action))
                    };
                    (shown(c), text, group)
                })
                .collect(),
        )
    }

    /// Bindings apply at the start of a Normal or Visual command, and in Insert mode.
    fn map_mode(&self) -> Option<MapMode> {
        if self.noremap > 0 {
            return None;
        }
        let mode = match self.mode {
            Mode::Normal if self.pending.is_empty() => MapMode::Normal,
            Mode::Visual(_) if self.pending.is_empty() => MapMode::Visual,
            Mode::Insert if self.gui_typing() => MapMode::Mouse,
            Mode::Insert | Mode::Replace if self.insert_pending.is_none() => MapMode::Insert,
            _ => return None,
        };
        (!self.keymap.for_mode(mode).is_empty()).then_some(mode)
    }

    fn feed_mapped(&mut self, c: char) {
        let bound = self.map_mode().is_some_and(|mode| {
            let keys = format!("{}{c}", self.map_pending);
            !matches!(self.keymap.lookup(mode, &keys), Lookup::None)
        });
        let gui = self.gui_typing() && self.ide.menu.is_none();
        let c = if (bound || gui) && !self.resizing {
            c
        } else {
            keys::without_shift(c)
        };
        if self.ide.menu.is_some() {
            return self.menu_key(c);
        }
        if self.resizing && self.resize_key(c) {
            return;
        }
        if self.map_pending.is_empty() && self.popup_key(c) {
            return;
        }
        if self.keys_help.is_some() && self.keys_help_key(keys::without_shift(c)) {
            return;
        }
        if self.map_pending.is_empty() && self.theme_typing() {
            return self.theme_key(keys::without_shift(c));
        }
        if self.map_pending.is_empty() && self.search_active() {
            // Before bindings, or a space in the query would be the leader key.
            if self.gui_typing() && self.gui_command(c) || self.search_key(c) {
                return;
            }
        }
        let Some(mode) = self.map_mode() else {
            return self.dispatch(c);
        };
        // While the keymap helper is up, Esc drops the leader sequence and
        // Backspace takes back its last key.
        if (c == keys::ESC || c == keys::BS) && self.keymap_help().is_some() {
            if c == keys::BS {
                self.map_pending.pop();
            } else {
                self.map_pending.clear();
            }
            self.map_deadline = None;
            return;
        }
        self.map_pending.push(c);
        match self.keymap.lookup(mode, &self.map_pending) {
            Lookup::Exact(action, false) => {
                let action = action.clone();
                self.map_pending.clear();
                self.map_deadline = None;
                self.run_action(action);
            }
            Lookup::Prefix if self.keymap_help().is_some() => {
                // The keymap helper is up: wait for the next key.
                self.map_deadline = None;
            }
            Lookup::Exact(_, true) | Lookup::Prefix => {
                self.map_deadline = Some(Instant::now() + Duration::from_millis(self.opts.timeoutlen as u64));
            }
            Lookup::None => self.flush_map_pending(),
        }
    }

    /// The typed keys turned out not to be a binding: the first goes through as
    /// itself, and the rest are looked at again, since one may start a binding.
    /// Keys for `:norm`: as typed, stopping at an error, and an unfinished
    /// command ended as by Esc. `noremap` skips key bindings.
    pub(crate) fn normal_keys(&mut self, keys: &str, noremap: bool) {
        if self.replaying > 100 {
            return self.error("E169: Command too recursive");
        }
        if noremap {
            self.noremap += 1;
        }
        self.failed = false;
        self.replaying += 1;
        if self.gui() && self.mode == Mode::Insert {
            // The keys are the keyboard style's, from Normal mode.
            self.pause_typing();
            self.mode = Mode::Normal;
        }
        for c in keys.chars() {
            self.feed(c);
            if self.failed || self.quit {
                break;
            }
        }
        if !self.map_pending.is_empty() {
            self.flush_map_pending();
        }
        if self.mode != Mode::Normal || !self.pending.is_empty() {
            self.feed(keys::ESC);
        }
        self.replaying -= 1;
        if noremap {
            self.noremap -= 1;
        }
    }

    fn flush_map_pending(&mut self) {
        self.map_deadline = None;
        let keys = std::mem::take(&mut self.map_pending);
        let mut chars = keys.chars();
        if let Some(first) = chars.next() {
            self.dispatch(first);
        }
        for c in chars {
            self.feed_mapped(c);
        }
    }

    /// Forgets the keys of an unfinished command or binding.
    pub(crate) fn cancel_keys(&mut self) {
        self.pending.clear();
        self.map_pending.clear();
        self.map_deadline = None;
        self.grammar_fallback = None;
        if self.insert_pending.take().is_some() {
            if let Some(s) = &mut self.insert {
                s.keys.pop();
            }
        }
    }

    /// The next time the event loop needs to wake.
    pub fn deadline(&self) -> Option<Instant> {
        self.deadlines().0
    }

    /// Wake for terminal updates too, but let terminal_tick decide if they need a frame.
    pub(crate) fn deadlines(&self) -> (Option<Instant>, Option<Instant>) {
        let rest = self.mouse.rest.map(|(_, due)| due);
        let redraw = [
            (self.typed.paused || self.is_counting()).then(Instant::now),
            self.map_deadline,
            self.ide.query_due,
            self.ide.loader.deadline(),
            self.renaming.as_ref().map(|r| r.until),
            rest,
            self.finds.deadline(),
            self.predict.due(),
        ]
        .into_iter()
        .flatten()
        .min();
        let wake = [redraw, self.shell.deadline(), self.agent.deadline()]
            .into_iter()
            .flatten()
            .min();
        (wake, redraw)
    }

    /// 'timeoutlen' passed: run the binding typed so far, or let the keys through.
    pub fn on_timeout(&mut self) {
        self.send_picker_query(false);
        self.pointer_rested();
        self.search_tick();
        self.rename_overdue();
        if self.typed.paused {
            self.update_incsearch();
        }
        self.go_on_counting();
        if self.map_deadline.is_none_or(|d| d > Instant::now()) {
            return;
        }
        self.map_deadline = None;
        let mode = self.map_mode();
        let exact = mode.and_then(|m| match self.keymap.lookup(m, &self.map_pending) {
            Lookup::Exact(a, _) => Some(a.clone()),
            _ => None,
        });
        match exact {
            Some(action) => {
                self.map_pending.clear();
                self.run_action(action);
            }
            None => self.flush_map_pending(),
        }
    }

    pub fn run_action(&mut self, action: Action) {
        if self.gui_typing() && !matches!(action, Action::Keys(_)) {
            self.pause_typing();
        }
        match action {
            Action::Keys(keys) => {
                self.noremap += 1;
                for c in keys.chars() {
                    self.dispatch(c);
                }
                self.noremap -= 1;
            }
            Action::Ex(cmd) => self.run_bound(&cmd),
            Action::Named(name) => match crate::keymap::builtin(name) {
                Some(Builtin::Ex(cmd)) => self.run_bound(cmd),
                Some(Builtin::ReloadConfig) => self.reload_requested = true,
                Some(Builtin::Ide) => self.ide_action(name),
                Some(Builtin::FileTree) => self.filetree_action(name),
                Some(Builtin::Window) => self.window_action(name),
                Some(Builtin::Resize) => self.resize_action(name),
                Some(Builtin::Cursor) => self.cursor_action(name),
                Some(Builtin::Clipboard) => self.clipboard_action(name),
                Some(Builtin::Search) => self.search_action(name),
                Some(Builtin::Plugins) => self.toggle_plugins(),
                Some(Builtin::Theme) => self.theme_action(name),
                Some(Builtin::Sessions) => self.toggle_sessions(),
                Some(Builtin::Git) => self.toggle_git(),
                Some(Builtin::Diff) => self.diff_action(name),
                Some(Builtin::Pane) => self.pane_action(name),
                Some(Builtin::Find) => self.find_action(name),
                Some(Builtin::Grow) => self.grow_action(name),
                Some(Builtin::DockPick) => self.pick_view(),
                Some(Builtin::Tab(n)) => self.goto_tab(n),
                Some(Builtin::AgentTab(n)) => self.goto_agent(n),
                None => {
                    if !self.plugin_action(name) {
                        self.error(format!("no action called {name}"));
                    }
                }
            },
            Action::Run(command) => {
                if let Err(e) = self.run_in_background(&command) {
                    self.error(e);
                }
            }
        }
    }

    /// Runs a command that a key is bound to. As with `:`, that ends Visual mode, and
    /// the selection is `'<,'>`: the text it is in may be gone after the command.
    fn run_bound(&mut self, cmd: &str) {
        if let Mode::Visual(kind) = self.mode {
            self.exit_visual(kind);
        }
        self.run_ex(cmd);
    }

    /// Runs a shell command in mmte's folder, with no screen.
    fn run_in_background(&self, command: &str) -> Result<(), String> {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", command]);
        let mut child = cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("can't run {command}: {e}"))?;
        // Reap it whenever it ends, without holding up the editor.
        std::thread::spawn(move || child.wait());
        Ok(())
    }

    fn dispatch(&mut self, c: char) {
        // Ctrl-h not taken by a binding is Backspace.
        let c = if c == keys::ctrl('h') { keys::BS } else { c };
        let gui = self.gui_typing();
        let ready = self.mode == Mode::Normal && self.pending.is_empty();
        if (ready || gui) && self.listing_active() {
            if gui && self.gui_command(c) {
                return;
            }
            return self.listing_key(keys::without_shift(c));
        }
        if self.search_active() {
            return; // No meaning there, and not a key for the file.
        }
        // In a comparison these are for its changes. A macro or `:norm` still indents.
        if ready && matches!(c, '>' | '<') && self.replaying == 0 && self.steps_changes() {
            self.message = None;
            return self.step_change(c);
        }
        if self.cursors_key(c) {
            return;
        }
        if gui {
            return self.gui_key(c);
        }
        match self.mode {
            Mode::Normal | Mode::Visual(_) => self.command_key(c),
            Mode::Insert | Mode::Replace => self.insert_key(c),
            Mode::CmdLine { .. } => self.cmdline_key(c),
        }
    }

    pub(crate) fn feed_all(&mut self, keys: &str) {
        self.replaying += 1;
        for c in keys.chars() {
            self.feed(c);
            if self.failed {
                break;
            }
        }
        self.replaying -= 1;
    }

    pub(crate) fn command_key(&mut self, c: char) {
        if self.pending.is_empty() && self.replaying == 0 {
            self.message = None;
        }
        let fallback = match (c, self.grammar_fallback.take()) {
            // Enter ends a plugin's motion that a longer key could have extended.
            (keys::ENTER, Some(cmd)) => {
                self.pending.clear();
                return self.run(cmd);
            }
            (_, f) => f,
        };
        self.pending.push(c);
        let visual = matches!(self.mode, Mode::Visual(_));
        let claims = &self.plugins.claims;
        match grammar::parse_with(&self.pending, visual, claims, false) {
            Parsed::Incomplete => {
                let now =
                    (!claims.motions.is_empty()).then(|| grammar::parse_with(&self.pending, visual, claims, true));
                if let Some(Parsed::Done(cmd)) = now {
                    self.grammar_fallback = Some(cmd);
                }
            }
            Parsed::Invalid => {
                self.pending.clear();
                match fallback {
                    // The keys before `c` were a plugin's motion; `c` starts anew.
                    Some(cmd) => {
                        self.run(cmd);
                        self.dispatch(c);
                    }
                    None => self.fail(),
                }
            }
            Parsed::Done(cmd) => {
                self.pending.clear();
                self.run(cmd);
            }
        }
    }

    /// Runs one parsed Normal or Visual command.
    pub(crate) fn run(&mut self, cmd: Cmd) {
        if let Mode::Visual(kind) = self.mode {
            self.run_visual(cmd, kind);
            return;
        }
        let changes = is_change(&cmd.act);
        self.doc.begin(self.cursor);
        match cmd.act.clone() {
            Act::Insert(at) => self.start_insert(at, &cmd),
            Act::Repeat => {
                self.repeat_last(cmd.count);
                return;
            }
            Act::Record(r) => {
                self.recording = Some((r, String::new()));
            }
            Act::Execute(r) => self.execute_register(r, cmd.count1()),
            Act::CommandLine => {
                let text = match cmd.count {
                    Some(1) => ".".to_string(),
                    Some(n) => format!(".,.+{}", n - 1),
                    None => String::new(),
                };
                self.open_cmdline(':', text, None, None);
            }
            Act::SearchPrompt(forward) => {
                self.open_cmdline(if forward { '/' } else { '?' }, String::new(), None, None);
                self.cmd_ctx.count = cmd.count;
            }
            Act::OperateSearch(op, forward) => {
                let pending = Cmd {
                    act: Act::Operate(op, grammar::Target::Lines),
                    ..cmd.clone()
                };
                self.open_cmdline(if forward { '/' } else { '?' }, String::new(), Some(pending), None);
            }
            Act::Visual(kind) => {
                self.anchor = self.cursor;
                self.mode = Mode::Visual(kind);
            }
            Act::ReselectVisual => self.reselect_visual(),
            Act::Escape => {}
            Act::Undo => self.undo_redo(true, cmd.count1()),
            Act::Redo => self.undo_redo(false, cmd.count1()),
            Act::JumpOlder => self.jump_through(false, cmd.count1()),
            Act::JumpNewer => self.jump_through(true, cmd.count1()),
            Act::WriteQuit => self.run_ex("x"),
            Act::QuitDiscard => self.run_ex("q!"),
            Act::RepeatSubstitute => self.run_ex("s"),
            _ => self.run_normal(&cmd),
        }
        // A change that did not open Insert mode is complete: remember it for `.`.
        let entered_insert = matches!(self.mode, Mode::Insert | Mode::Replace);
        if entered_insert {
            if let Some(s) = &mut self.insert {
                s.cmd.get_or_insert_with(|| cmd.clone());
            }
        }
        if !entered_insert {
            self.doc.commit();
        }
        if changes && !entered_insert && !self.failed && !self.repeating {
            self.dot = Some(Repeat {
                cmd,
                insert: None,
                visual: None,
            });
        }
    }

    fn undo_redo(&mut self, undo: bool, count: usize) {
        for i in 0..count {
            let result = if undo { self.doc.undo() } else { self.doc.redo() };
            match result {
                Some((before, top)) => {
                    // Back to where the cursor was when the change was on
                    // that line, otherwise to the first changed line.
                    let top = top.min(self.doc.text.len_chars());
                    if undo && self.doc.line_of(before.min(self.doc.text.len_chars())) == self.doc.line_of(top) {
                        self.set_cursor(before);
                    } else {
                        self.goto_first_non_blank(self.doc.line_of(top));
                        let _ = i;
                    }
                }
                None => {
                    self.error(if undo {
                        "Already at oldest change"
                    } else {
                        "Already at newest change"
                    });
                    self.failed = i == 0;
                    return;
                }
            }
        }
    }

    // ---- Insert and Replace mode ---------------------------------------------

    pub(crate) fn start_insert(&mut self, at: InsertAt, cmd: &Cmd) {
        let line = self.line();
        let start = self.doc.line_start(line);
        let len = self.doc.line_len(line);
        let mut kind = InsertKind::Plain;
        let pos = match at {
            InsertAt::Before => self.cursor,
            InsertAt::After => {
                if len > 0 {
                    self.cursor + 1
                } else {
                    self.cursor
                }
            }
            InsertAt::LineStart => {
                let fnb = motion::first_non_blank(&self.doc, line);
                if self.doc.char_at(fnb).is_some_and(|c| c == ' ' || c == '\t') {
                    start + len
                } else {
                    fnb
                }
            }
            InsertAt::Column0 => start,
            InsertAt::LineEnd => start + len,
            InsertAt::LastInsert => self.doc.mark('^').unwrap_or(self.cursor),
            InsertAt::Below => {
                kind = InsertKind::OpenBelow;
                self.open_line(true)
            }
            InsertAt::Above => {
                kind = InsertKind::OpenAbove;
                self.open_line(false)
            }
        };
        self.begin_insert(pos, Some(cmd.clone()), cmd.count1(), kind);
        if kind == InsertKind::Plain {
            self.doc.restart_step_at(self.cursor);
        }
    }

    /// Opens a new line below or above the cursor line, with auto-indent.
    /// Returns where typing starts.
    pub(crate) fn open_line(&mut self, below: bool) -> usize {
        let line = self.line();
        let mut indent = if self.opts.autoindent {
            self.auto_indent(line)
        } else {
            String::new()
        };
        let text = self.doc.text.line(line).to_string();
        if below && self.opts.smartindent && text.trim_end().ends_with(['{', '(', '[']) {
            let width = self.display_col(line, self.indent_of(line).chars().count());
            indent = self.make_indent(width + self.opts.shiftwidth);
        }
        let n = indent.chars().count();
        let pos = if below {
            let end = self.line_end(line);
            self.doc.insert(end, &format!("\n{indent}"));
            end + 1 + n
        } else {
            let start = self.doc.line_start(line);
            self.doc.insert(start, &format!("{indent}\n"));
            start + n
        };
        if n > 0 {
            self.auto_indent_line = Some(self.doc.line_of(pos));
        }
        pos
    }

    pub(crate) fn begin_insert(&mut self, pos: usize, cmd: Option<Cmd>, count: usize, kind: InsertKind) {
        self.mode = Mode::Insert;
        self.set_cursor(pos);
        self.insert = Some(InsertSession {
            cmd,
            keys: String::new(),
            count,
            kind,
            start: self.cursor,
            visual: None,
            lines: self.doc.len_lines(),
        });
    }

    pub(crate) fn insert_key(&mut self, c: char) {
        let live = self.replaying == 0 && !self.repeating && self.insert_pending.is_none() && !self.fanning();
        if live && c == keys::S_TAB && self.take_prediction() {
            return;
        }
        if live && self.mode == Mode::Insert && self.completion_key(c) {
            return;
        }
        self.insert_key_inner(c);
        if live {
            self.after_insert_key(c);
        }
    }

    fn insert_key_inner(&mut self, c: char) {
        if let Some(p) = self.insert_pending.take() {
            if let Some(s) = &mut self.insert {
                s.keys.push(c);
            }
            match p {
                // Ctrl-R {register}: insert its text.
                'r' => {
                    if let Some(reg) = self.regs.get(c) {
                        let mut text = reg.text;
                        if reg.kind != crate::registers::RegKind::Char {
                            text.push('\n');
                        }
                        self.type_text(&text);
                    }
                }
                // Ctrl-V {char}: insert it literally.
                _ => self.type_text(&c.to_string()),
            }
            return;
        }
        if c != keys::ESC && c != ctrl('c') {
            if let Some(s) = &mut self.insert {
                s.keys.push(c);
            }
        }
        match c {
            keys::ESC => self.finish_insert(),
            c if c == ctrl('c') => self.finish_insert(),
            c if c == ctrl('r') => self.insert_pending = Some('r'),
            c if c == ctrl('v') => self.insert_pending = Some('v'),
            keys::ENTER | '\n' => self.insert_newline(),
            keys::BS => {
                self.insert_backspace();
                self.block_start_moved();
            }
            keys::DEL => {
                if self.cursor < self.doc.text.len_chars() {
                    self.doc.remove(self.cursor, self.cursor + 1);
                }
            }
            c if c == ctrl('w') => {
                self.delete_word_before();
                self.block_start_moved();
            }
            c if c == ctrl('u') => {
                let line = self.line();
                let start = self.doc.line_start(line);
                let indent_end = start + self.indent_of(line).chars().count();
                let typed_from = self
                    .insert
                    .as_ref()
                    .map(|s| s.start)
                    .filter(|s| *s >= start && *s < self.cursor);
                let from = match typed_from {
                    Some(s) => s,
                    None if self.cursor > indent_end => indent_end,
                    None => start,
                };
                self.doc.remove(from, self.cursor);
                self.cursor = from;
                self.block_start_moved();
            }
            c if c == ctrl('t') || c == ctrl('d') => {
                let line = self.line();
                let before = self.doc.line_len(line);
                self.shift_lines(line, line, c == ctrl('t'), 1, true);
                let after = self.doc.line_len(line);
                self.cursor = (self.cursor + after)
                    .saturating_sub(before)
                    .max(self.doc.line_start(line));
                self.block_start_moved();
            }
            keys::TAB => {
                if self.opts.expandtab {
                    let col = self.display_col(self.line(), self.col());
                    let n = self.opts.tabstop - col % self.opts.tabstop;
                    self.type_text(&" ".repeat(n));
                } else {
                    self.type_text("\t");
                }
            }
            keys::LEFT | keys::RIGHT | keys::UP | keys::DOWN | keys::HOME | keys::END => {
                let line = self.line();
                match c {
                    keys::LEFT if self.col() > 0 => self.set_cursor(self.cursor - 1),
                    keys::RIGHT if self.col() < self.max_col(line) => self.set_cursor(self.cursor + 1),
                    keys::UP => self.goto_line(line.saturating_sub(1)),
                    keys::DOWN => self.goto_line(line + 1),
                    keys::HOME => self.set_cursor(self.doc.line_start(line)),
                    keys::END => self.set_cursor(self.line_end(line)),
                    _ => {}
                }
                self.restart_insert();
            }
            c if c.is_control() && c != '\t' => {}
            c if ('\u{e000}'..='\u{e0ff}').contains(&c) => {}
            c => {
                if self.mode == Mode::Replace {
                    self.replace_char(c);
                } else if !self.type_pair(c) {
                    self.smart_outdent(c);
                    self.type_text(&c.to_string());
                }
            }
        }
    }

    /// The cursor moved in Insert mode: that starts a new undo step and a new
    /// text to repeat.
    pub(crate) fn restart_insert(&mut self) {
        self.doc.commit();
        self.doc.begin(self.cursor);
        if let Some(s) = &mut self.insert {
            s.keys.clear();
            s.count = 1;
            s.kind = InsertKind::Plain;
        }
    }

    pub(crate) fn type_text(&mut self, s: &str) {
        self.doc.insert(self.cursor, s);
        self.cursor += s.chars().count();
        self.want_col = self.display_col(self.line(), self.col());
        self.auto_indent_line = None;
    }

    fn replace_char(&mut self, c: char) {
        let old = self.doc.char_at(self.cursor).filter(|ch| *ch != '\n');
        if old.is_some() {
            self.doc.remove(self.cursor, self.cursor + 1);
        }
        self.replaced.push(old);
        self.type_text(&c.to_string());
    }

    fn insert_newline(&mut self) {
        let line = self.line();
        // The new line's indent: the width of the indent before the cursor.
        let mut width = if self.opts.autoindent {
            let n = self.indent_of(line).chars().count().min(self.col());
            self.display_col(line, n)
        } else {
            0
        };
        let ls = self.doc.line_start(line);
        let before: String = self.doc.text.slice(ls..self.cursor).chars().collect();
        let opener = self.opts.smartindent && before.trim_end().ends_with(['{', '(', '[']);
        // Enter between a bracket pair puts the closing one on its own line.
        let closer = opener && {
            let after = self.doc.char_at(self.cursor);
            let open = before.trim_end().chars().last();
            matches!(
                (open, after),
                (Some('{'), Some('}')) | (Some('('), Some(')')) | (Some('['), Some(']'))
            )
        };
        if opener {
            width += self.opts.shiftwidth;
        }
        let indent = self.make_indent(width);
        // Leaving a line that holds only auto-indent removes that indent.
        if self.auto_indent_line == Some(line) && motion::is_blank_line(&self.doc, line) {
            let start = self.doc.line_start(line);
            self.doc.remove(start, self.cursor);
            self.cursor = start;
        }
        if self.mode == Mode::Replace {
            self.replaced.push(None);
        }
        // White space before the cursor is dropped when auto-indent applies.
        self.type_text(&format!("\n{indent}"));
        if closer {
            let close_indent = self.make_indent(width - self.opts.shiftwidth);
            self.doc.insert(self.cursor, &format!("\n{close_indent}"));
        }
        if !indent.is_empty() {
            self.auto_indent_line = Some(self.line());
        }
    }

    /// With 'smartindent', a closing bracket typed on a blank line moves it out one level.
    fn smart_outdent(&mut self, c: char) {
        if !self.opts.smartindent || self.mode != Mode::Insert || !matches!(c, '}' | ')' | ']') {
            return;
        }
        let line = self.line();
        let ls = self.doc.line_start(line);
        let blank_before = self
            .doc
            .text
            .slice(ls..self.cursor)
            .chars()
            .all(|ch| ch == ' ' || ch == '\t');
        if !blank_before || self.cursor == ls {
            return;
        }
        let width = self.display_col(line, self.cursor - ls);
        let indent = self.make_indent(width.saturating_sub(self.opts.shiftwidth));
        self.doc.replace(ls, self.cursor, &indent);
        self.cursor = ls + indent.chars().count();
    }

    /// Deleting went past where a block's typing started: it starts there now.
    fn block_start_moved(&mut self) {
        let at = self.cursor;
        if let Some(s) = self
            .insert
            .as_mut()
            .filter(|s| matches!(s.kind, InsertKind::Block { .. }))
        {
            s.start = s.start.min(at);
        }
    }

    fn insert_backspace(&mut self) {
        if self.mode == Mode::Replace {
            if self.cursor == 0 {
                return;
            }
            match self.replaced.pop() {
                Some(Some(orig)) => {
                    self.doc.replace(self.cursor - 1, self.cursor, &orig.to_string());
                    self.cursor -= 1;
                }
                Some(None) => {
                    self.doc.remove(self.cursor - 1, self.cursor);
                    self.cursor -= 1;
                }
                None => self.cursor -= 1,
            }
            return;
        }
        if self.delete_pair() {
            return;
        }
        if self.cursor > 0 {
            self.doc.remove(self.cursor - 1, self.cursor);
            self.cursor -= 1;
            self.want_col = self.display_col(self.line(), self.col());
        }
    }

    fn delete_word_before(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let start = self.doc.line_start(self.line());
        if self.cursor == start {
            self.insert_backspace();
            return;
        }
        let mut p = self.cursor;
        while p > start && matches!(self.doc.text.char(p - 1), ' ' | '\t') {
            p -= 1;
        }
        if p > start {
            let word = crate::regex::is_word_char(self.doc.text.char(p - 1));
            while p > start {
                let ch = self.doc.text.char(p - 1);
                if ch == ' ' || ch == '\t' || crate::regex::is_word_char(ch) != word {
                    break;
                }
                p -= 1;
            }
        }
        self.doc.remove(p, self.cursor);
        self.cursor = p;
    }

    pub(crate) fn finish_insert(&mut self) {
        self.ide.completion = None;
        let Some(sess) = self.insert.take() else {
            self.mode = Mode::Normal;
            return;
        };
        let line = self.line();
        if self.auto_indent_line == Some(line) && motion::is_blank_line(&self.doc, line) {
            let start = self.doc.line_start(line);
            let end = self.line_end(line);
            self.doc.remove(start, end);
            self.cursor = start;
        }
        self.auto_indent_line = None;
        // A count repeats what was typed: `3ia<Esc>`, `2ofoo<Esc>`.
        if sess.count > 1 && !sess.keys.is_empty() {
            let mode = self.mode.clone();
            for _ in 1..sess.count {
                match sess.kind {
                    InsertKind::OpenBelow | InsertKind::OpenAbove => {
                        let pos = self.open_line(true);
                        self.cursor = pos;
                    }
                    _ => {}
                }
                self.mode = mode.clone();
                for k in sess.keys.chars() {
                    self.insert_key_inner(k);
                }
                let l = self.line();
                if self.auto_indent_line == Some(l) && motion::is_blank_line(&self.doc, l) {
                    let start = self.doc.line_start(l);
                    let end = self.line_end(l);
                    self.doc.remove(start, end);
                    self.cursor = start;
                }
                self.auto_indent_line = None;
            }
        }
        if let InsertKind::Block {
            first,
            last,
            vcol,
            to_end,
            append,
            ..
        } = sess.kind
        {
            if self.doc.len_lines() == sess.lines {
                self.finish_block_insert(sess.start, (first, last), vcol, to_end, append);
            }
        }
        self.regs.last_inserted = Some(sess.keys.clone());
        self.doc.marks.insert('^', self.cursor);
        self.mode = Mode::Normal;
        self.replaced.clear();
        self.doc.commit();
        let col = self.col();
        let back = if col > 0 { self.cursor - 1 } else { self.cursor };
        self.set_cursor(back);
        if let Some(cmd) = sess.cmd {
            if !self.repeating {
                self.dot = Some(Repeat {
                    cmd,
                    insert: Some(sess.keys),
                    visual: sess.visual,
                });
            }
        }
        if let InsertKind::Block { first, home, .. } = sess.kind {
            let first = first.min(self.last_line());
            let max = self.max_col(first);
            let col = self.col_for_display(first, home, max);
            self.set_cursor(self.doc.line_start(first) + col);
        }
    }

    fn finish_block_insert(&mut self, start: usize, lines: (usize, usize), vcol: usize, to_end: bool, append: bool) {
        let (first, last) = lines;
        if self.doc.line_of(start) != first || self.cursor < start || self.doc.line_of(self.cursor) != first {
            return;
        }
        let text = self.doc.text.slice(start..self.cursor).to_string();
        if text.is_empty() {
            return;
        }
        for line in (first + 1..=last).rev() {
            let len = self.doc.line_len(line);
            let ls = self.doc.line_start(line);
            if to_end {
                self.doc.insert(ls + len, &text);
                continue;
            }
            let width = self.display_col(line, len);
            if width < vcol {
                // `A` pads short lines; `I` leaves them alone.
                if append {
                    let pad = " ".repeat(vcol - width);
                    self.doc.insert(ls + len, &format!("{pad}{text}"));
                }
                continue;
            }
            let col = self.col_for_display(line, vcol, len);
            self.doc.insert(ls + col, &text);
        }
    }

    // ---- the command line ----------------------------------------------------

    pub(crate) fn open_cmdline(&mut self, kind: char, text: String, op: Option<Cmd>, visual: Option<VisualKind>) {
        self.cmd_ctx = CmdLineCtx {
            git_target: (kind == ':' && self.git_shown()).then(|| self.git_view.target()),
            op,
            count: None,
            visual,
            saved_cursor: self.cursor,
        };
        self.mode = Mode::CmdLine { kind, text };
        self.inc_match = None;
        self.hist_nav = None;
        self.wild = None;
    }

    pub(crate) fn cmdline_key(&mut self, c: char) {
        // The document goes back to how it was before any key is handled.
        self.end_sub_preview();
        let Mode::CmdLine { kind, text } = &mut self.mode else {
            return;
        };
        let kind = *kind;
        if let Some(p) = self.insert_pending.take() {
            if p == 'r' {
                if let Some(reg) = self.regs.get(c) {
                    text.push_str(&reg.text.replace('\n', "\r"));
                }
            } else if p == 'v' {
                // Ctrl-v: the next key goes in as it is.
                text.push(c);
            }
            self.update_incsearch();
            self.update_sub_preview();
            return;
        }
        // Any other key ends browsing history or stepping through completions.
        let browsing = matches!(c, keys::UP | keys::DOWN) || c == ctrl('p') || c == ctrl('n');
        if !browsing {
            self.hist_nav = None;
        }
        let completing = matches!(c, keys::TAB | keys::S_TAB) && kind == ':'
            || self.wild.is_some() && (c == ctrl('p') || c == ctrl('n'));
        if !completing {
            self.wild = None;
        }
        match c {
            _ if completing => self.complete(c == keys::TAB || c == ctrl('n')),
            keys::UP | keys::DOWN => self.history_step(c == keys::UP, true),
            c if c == ctrl('p') || c == ctrl('n') => self.history_step(c == ctrl('p'), false),
            keys::ESC => {
                self.mode = Mode::Normal;
                self.inc_match = None;
                self.cursor = self.cmd_ctx.saved_cursor;
            }
            c if c == ctrl('c') => {
                self.mode = Mode::Normal;
                self.inc_match = None;
                self.cursor = self.cmd_ctx.saved_cursor;
            }
            keys::ENTER | '\n' => {
                let text = std::mem::take(text);
                self.mode = Mode::Normal;
                self.inc_match = None;
                self.cmdline_done(kind, text);
            }
            keys::BS => {
                if text.pop().is_none() {
                    self.mode = Mode::Normal;
                    self.inc_match = None;
                }
            }
            c if c == ctrl('u') => text.clear(),
            c if c == ctrl('w') => {
                let trimmed = text.trim_end().len();
                text.truncate(trimmed);
                while text.chars().last().is_some_and(crate::regex::is_word_char) {
                    text.pop();
                }
            }
            c if c == ctrl('r') => self.insert_pending = Some('r'),
            c if c == ctrl('v') => self.insert_pending = Some('v'),
            c if c.is_control() && c != '\t' => {}
            c if ('\u{e000}'..='\u{e0ff}').contains(&c) => {}
            c => text.push(c),
        }
        self.update_incsearch();
        self.update_sub_preview();
    }

    /// Shows where the search typed so far leads. One that takes long goes on in
    /// [`Editor::on_timeout`].
    fn update_incsearch(&mut self) {
        self.typed.paused = false;
        self.inc_match = None;
        let Mode::CmdLine { kind, text } = &self.mode else {
            return;
        };
        if !self.opts.incsearch || (*kind != '/' && *kind != '?') || text.is_empty() {
            return;
        }
        let pattern = match self.gui() {
            true => text.as_str(),
            false => crate::find::split_offset(text, *kind).0,
        };
        let (pattern, forward) = (pattern.to_string(), *kind == '/');
        if pattern.is_empty() {
            return;
        }
        let from = self.cmd_ctx.saved_cursor;
        if let Ok(Some(m)) = self.find_match(&pattern, forward, from, 1, true) {
            self.inc_match = Some(m);
        }
    }

    fn cmdline_done(&mut self, kind: char, text: String) {
        let visual = self.cmd_ctx.visual.take();
        let op = self.cmd_ctx.op.take();
        self.remember(kind, &text);
        if kind == ':' {
            if !text.trim().is_empty() {
                self.regs.last_command = Some(text.clone());
            }
            let target = self.cmd_ctx.git_target.take();
            self.run_ex_at(&text, target.as_ref());
            return;
        }
        let forward = kind == '/';
        let (typed, mut offset) = match self.gui() {
            true => (text.as_str(), None),
            false => crate::find::split_offset(&text, kind),
        };
        let pattern = if typed.is_empty() {
            // On its own it goes where the last one did.
            let last = self.last_offset.as_ref().filter(|o| {
                let same = self.search.as_ref().is_some_and(|s| s.0 == o.pattern);
                same && text.is_empty()
            });
            offset = offset.or(last.map(|o| o.offset));
            match &self.search {
                Some((p, _)) => p.clone(),
                None => {
                    self.error("E35: No previous regular expression");
                    return;
                }
            }
        } else {
            typed.to_string()
        };
        let motion = grammar::Motion::Search {
            pattern,
            forward,
            offset,
        };
        let cmd = match op {
            Some(c) => {
                let Act::Operate(o, _) = c.act else { return };
                Cmd {
                    act: Act::Operate(o, grammar::Target::Motion(motion)),
                    ..c
                }
            }
            None => Cmd {
                count: self.cmd_ctx.count.take(),
                register: None,
                act: Act::Move(motion),
            },
        };
        if let Some(kind) = visual {
            self.mode = Mode::Visual(kind);
        }
        self.run(cmd);
        if self.gui() && !self.failed {
            self.select_match();
        }
    }

    // ---- repeat and macros ---------------------------------------------------

    fn repeat_last(&mut self, count: Option<usize>) {
        let Some(mut rep) = self.dot.clone() else { return };
        if count.is_some() {
            rep.cmd.count = count;
        }
        // "1p... repeats with the next numbered register.
        if let Some(r @ '1'..='8') = rep.cmd.register {
            if matches!(rep.cmd.act, Act::Put { .. }) {
                let next = (r as u8 + 1) as char;
                rep.cmd.register = Some(next);
            }
        }
        self.dot = Some(rep.clone());
        self.repeating = true;
        if let Some(span) = rep.visual {
            self.select_span(span);
        }
        self.run(rep.cmd.clone());
        if let Some(keys) = &rep.insert {
            if matches!(self.mode, Mode::Insert | Mode::Replace) {
                for k in keys.chars() {
                    self.insert_key(k);
                }
                self.finish_insert();
            }
        }
        self.repeating = false;
        self.dot = Some(rep);
    }

    fn execute_register(&mut self, name: char, count: usize) {
        let name = if name == '@' {
            match self.last_macro {
                Some(r) => r,
                None => {
                    self.error("E748: No previously used register");
                    return;
                }
            }
        } else {
            name
        };
        if name == ':' {
            self.last_macro = Some(':');
            if let Some(cmd) = self.regs.last_command.clone() {
                for _ in 0..count {
                    self.run_ex(&cmd);
                }
            }
            return;
        }
        let Some(reg) = self.regs.get(name) else {
            self.fail();
            return;
        };
        self.last_macro = Some(name);
        if self.replaying > 100 {
            self.error("E169: Command too recursive");
            return;
        }
        let mut keys = reg.text;
        if reg.kind != crate::registers::RegKind::Char {
            keys.push('\n');
        }
        let all = keys.repeat(count);
        self.feed_all(&all);
    }

    // ---- global marks --------------------------------------------------------

    fn marks_file(&self) -> Option<PathBuf> {
        self.state_dir.as_ref().map(|d| d.join("marks"))
    }

    fn load_global_marks(&mut self) {
        let Some(file) = self.marks_file() else { return };
        let Ok(text) = fs::read_to_string(file) else { return };
        for line in text.lines() {
            let mut parts = line.splitn(4, '\t');
            let (Some(name), Some(l), Some(c), Some(path)) = (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let (Some(name), Ok(line), Ok(col)) = (name.chars().next(), l.parse(), c.parse()) else {
                continue;
            };
            self.global_marks.insert(
                name,
                GlobalMark {
                    path: PathBuf::from(path),
                    line,
                    col,
                },
            );
        }
        self.sync_doc_global_marks();
    }

    /// Puts global marks that belong to the open file into its mark table, so they move with edits.
    pub(crate) fn sync_doc_global_marks(&mut self) {
        let Some(path) = self.doc.path.as_ref().and_then(|p| fs::canonicalize(p).ok()) else {
            return;
        };
        for (name, m) in &self.global_marks {
            if m.path == path {
                let line = m.line.min(self.doc.len_lines() - 1);
                let pos = self.doc.line_start(line) + m.col.min(self.doc.line_len(line));
                self.doc.marks.insert(*name, pos);
            }
        }
    }

    /// Copies the open file's global marks back and writes the marks file.
    pub fn save_global_marks(&mut self) {
        if let Some(path) = self.doc.path.as_ref().and_then(|p| fs::canonicalize(p).ok()) {
            for (name, pos) in &self.doc.marks {
                if name.is_ascii_uppercase() {
                    let line = self.doc.line_of(*pos);
                    let col = pos - self.doc.line_start(line);
                    self.global_marks.insert(
                        *name,
                        GlobalMark {
                            path: path.clone(),
                            line,
                            col,
                        },
                    );
                }
            }
        }
        let Some(file) = self.marks_file() else { return };
        let mut names: Vec<_> = self.global_marks.keys().copied().collect();
        names.sort();
        let text: String = names
            .iter()
            .map(|n| {
                let m = &self.global_marks[n];
                format!("{n}\t{}\t{}\t{}\n", m.line, m.col, m.path.display())
            })
            .collect();
        if let Some(dir) = file.parent() {
            let _ = crate::fsutil::private_dir(dir);
        }
        let _ = fs::write(file, text);
    }

    // ---- scrolling -----------------------------------------------------------

    /// Moves the view so the cursor stays 'scrolloff' lines from the edges.
    pub fn scroll_to_cursor(&mut self, height: usize, width: usize) {
        self.view.height = height;
        self.view.width = width;
        if height == 0 || width == 0 {
            return;
        }
        let off = if self.mouse.hold {
            0
        } else {
            self.opts.scrolloff.min(height.saturating_sub(1) / 2)
        };
        let last = self.last_line();
        let diff = self.scroll_diff(height, off);
        if self.is_adrift() {
            self.view.top = self.view.top.min(last);
            self.set_top(self.top());
            return;
        }
        if diff {
            // Filler counts too, so that has seen to it.
        } else {
            let at = self.place_of(self.cursor);
            let top = self.top();
            let down = self.rows_between(top, at, height);
            if down.is_none_or(|d| d < off) {
                self.set_top(self.step(at, -(off as isize)));
            } else if down.is_some_and(|d| d + off >= height) {
                self.set_top(self.step(at, -((height - 1 - off) as isize)));
            } else {
                self.set_top(top);
            }
        }
        if self.wraps() {
            self.view.left = 0;
            return;
        }

        let col = self.cursor_display_col();
        if col < self.view.left {
            self.view.left = col;
        } else {
            // All of a wide char, where there is room for it. A tab's cursor is on its end.
            let c = self.doc.char_at(self.cursor).filter(|c| *c != '\t');
            let cells = c.map_or(1, |c| char_width(c, col, 1)).clamp(1, width);
            self.view.left = self.view.left.max((col + cells).saturating_sub(width));
        }
    }
}

/// Commands that change text, which `.` repeats.
fn is_change(act: &Act) -> bool {
    use grammar::Op;
    matches!(
        act,
        Act::Operate(op, _) if *op != Op::Yank
    ) || matches!(
        act,
        Act::Wrap(..)
            | Act::Unwrap(_)
            | Act::Rewrap(..)
            | Act::DeleteChar
            | Act::DeleteCharBefore
            | Act::DeleteToEnd
            | Act::Put { .. }
            | Act::Join { .. }
            | Act::Replace(_)
            | Act::ToggleCaseChar
            | Act::Increment { .. }
    )
}
