//! The interface between mmte and its plugins.
//!
//! A plugin is a library crate that exports one `static PLUGIN: PluginSpec` and
//! implements [`Plugin`]. `mmte plugin sync` compiles the plugins listed in
//! config.toml into the mmte binary, so calls are plain synchronous Rust calls.
//! A plugin reaches the editor only through [`Host`].
//!
//! Positions are 0-based lines and char columns throughout.

pub mod predict;

use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use toml;

pub mod testing;

/// What mmte knows about a plugin before it is created: its names are checked
/// against config.toml without running any plugin code.
///
/// End a spec with `..PluginSpec::NONE`, so fields added in later versions of
/// mmte come with a default instead of breaking the plugin:
///
/// ```
/// # use mmte::api::*;
/// # fn new(_: &toml::Table) -> Result<Box<dyn Plugin>, String> { unimplemented!() }
/// pub static PLUGIN: PluginSpec = PluginSpec {
///     name: "mine",
///     actions: &["mine.run"],
///     new,
///     ..PluginSpec::NONE
/// };
/// ```
pub struct PluginSpec {
    /// The crate's name, as listed in config.toml's `plugins`.
    pub name: &'static str,
    /// What it does, in a few words, for mmte's plugins page.
    pub about: &'static str,
    /// Actions for key bindings. Each starts with the plugin's name and a dot: `"trim.buffer"`.
    pub actions: &'static [&'static str],
    /// Ex commands. Each starts with a capital letter: `"Trim"`.
    pub commands: &'static [&'static str],
    /// Events the plugin wants to hear about.
    pub events: &'static [EventKind],
    /// Creates the plugin from its `[plugin.<name>]` table, on first use. An
    /// `Err` is reported like any other config error.
    pub new: fn(&toml::Table) -> Result<Box<dyn Plugin>, String>,
    /// Motion keys, such as `"]a"` and `"[a"`: they move alone, after an
    /// operator (`d]a`) and in Visual mode. Answered by [`Plugin::motion`].
    pub motions: &'static [&'static str],
    /// Text object chars: `'a'` gives `ia` and `aa`. Answered by [`Plugin::object`].
    pub objects: &'static [char],
    /// A page of its own in the control panel, filled by [`Plugin::page`].
    pub page: Option<Page>,
    /// Clicks on signs and line numbers go to [`Plugin::gutter_click`].
    pub gutter: bool,
    /// Themes, by name, each the text of a theme file: `("dawn", include_str!("dawn.toml"))`.
    /// They are there to choose while the plugin is on. A file of that name in the
    /// user's themes folder wins.
    pub themes: &'static [(&'static str, &'static str)],
    /// Formats of model servers, by name, for `format` in config.toml's `[predict]`.
    pub formats: &'static [(&'static str, predict::Format)],
    /// Language servers for mmte to use while the plugin is on, from its `[plugin.<name>]`
    /// table. Called whenever the config is read, without creating the plugin.
    pub servers: Option<ServersFn>,
    /// Like servers, but each offer has its own optional installation directory.
    /// Prefer this when installing servers into isolated package prefixes.
    pub managed_servers: Option<ManagedServersFn>,
}

/// See [`PluginSpec::servers`].
pub type ServersFn = fn(&toml::Table) -> Result<Servers, String>;

/// What [`PluginSpec::servers`] gives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Servers {
    /// Where to look for programs, after config.toml's `tool_path` and before PATH.
    pub folders: Vec<PathBuf>,
    /// Of those for the same language, the first that is installed is used. One in
    /// languages.toml comes before all of them.
    pub list: Vec<LanguageServer>,
}

/// A language server that may be installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageServer {
    /// mmte's name for the language, as `mmte grammar list` has it, or a new one.
    pub language: &'static str,
    /// The files of a new language: `"*.rb"` for an extension, `"Dockerfile.*"`
    /// for a filename prefix when no language has the extension, else a whole name.
    pub files: &'static [&'static str],
    pub command: &'static str,
    pub args: &'static [&'static str],
    /// Files that mark the folder of a project.
    pub roots: &'static [&'static str],
    /// Its settings, as JSON.
    pub config: Option<&'static str>,
    /// How to get one, shown when none is installed: `":Get installs it"`.
    pub hint: String,
}

/// A server with a private executable directory. Existing Servers offers remain
/// supported, but this directory is never added to the shared tool search path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedServer {
    pub server: LanguageServer,
    /// User tool_path still has priority, then this directory, then PATH.
    pub bin: Option<PathBuf>,
    /// Optional noninteractive version/health command arguments. None means
    /// only executable discovery is checked; not all LSPs implement --version.
    pub health_args: Option<&'static [&'static str]>,
    /// Never used by itself, only found in `bin` when languages.toml names its command.
    pub named_only: bool,
}

pub type ManagedServersFn = fn(&toml::Table) -> Result<Vec<ManagedServer>, String>;

/// A plugin's page in the control panel, and its icon in the dock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page {
    /// One column wide.
    pub icon: &'static str,
    pub name: &'static str,
}

/// A row of a plugin's page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Row {
    pub text: String,
    /// Shown dimmed at the right; the text is cut to leave it room.
    pub detail: String,
    pub kind: RowKind,
}

impl Row {
    pub fn new(kind: RowKind, text: impl Into<String>) -> Row {
        Row {
            text: text.into(),
            detail: String::new(),
            kind,
        }
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Row {
        self.detail = detail.into();
        self
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RowKind {
    #[default]
    Item,
    /// The one in use, such as the open file in the file tree.
    Current,
    Title,
    /// Dimmed, such as a hint.
    Note,
}

impl PluginSpec {
    /// A spec with nothing in it, for the `..PluginSpec::NONE` that ends every spec.
    pub const NONE: PluginSpec = PluginSpec {
        name: "",
        about: "",
        actions: &[],
        commands: &[],
        events: &[],
        new: no_new,
        motions: &[],
        objects: &[],
        page: None,
        gutter: false,
        themes: &[],
        formats: &[],
        servers: None,
        managed_servers: None,
    };
}

fn no_new(_: &toml::Table) -> Result<Box<dyn Plugin>, String> {
    Err("the plugin's spec has no `new`".into())
}

/// [`PluginSpec::new`] for a plugin that only has themes.
pub fn themes_only(_: &toml::Table) -> Result<Box<dyn Plugin>, String> {
    struct Themes;
    impl Plugin for Themes {}
    Ok(Box::new(Themes))
}

/// Where a motion goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Jump {
    /// Line and char column.
    pub to: (usize, usize),
    /// How an operator takes the text up to it.
    pub kind: JumpKind,
    /// Counts as a jump: Ctrl-o comes back, and so does `''`.
    pub jump: bool,
}

impl Jump {
    /// An exclusive motion to `to`, like `w`, that isn't a jump.
    pub fn to(line: usize, col: usize) -> Jump {
        Jump {
            to: (line, col),
            kind: JumpKind::Exclusive,
            jump: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JumpKind {
    /// Up to `to`, not including it, like `w`.
    Exclusive,
    /// Up to and including `to`, like `e`.
    Inclusive,
    /// Whole lines, like `j`.
    Lines,
}

/// What a text object covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub from: (usize, usize),
    /// Not included. With `lines`, any column on the last line.
    pub to: (usize, usize),
    /// Whole lines, like `ip`: from `from`'s line through `to`'s.
    pub lines: bool,
}

/// A running plugin. Anything not overridden does nothing.
pub trait Plugin {
    /// One of the spec's actions was run, by a key binding or otherwise.
    fn action(&mut self, name: &str, h: &mut dyn Host) {
        let _ = (name, h);
    }
    /// One of the spec's ex commands was run.
    fn command(&mut self, cmd: &Command, h: &mut dyn Host) {
        let _ = (cmd, h);
    }
    /// One of the spec's events happened.
    fn event(&mut self, ev: &Event, h: &mut dyn Host) {
        let _ = (ev, h);
    }
    /// A program started by this plugin through Host::terminal has exited.
    /// Called once, with its process ID and exit code (-1 for a signal). When its settings
    /// changed in the meantime, this is a new instance that didn't start the program.
    fn program_finished(&mut self, pid: u32, status: i32, h: &mut dyn Host) {
        let _ = (pid, status, h);
    }
    /// A value sent through [`Host::sender`], usually from another thread.
    fn message(&mut self, msg: Box<dyn Any + Send>, h: &mut dyn Host) {
        let _ = (msg, h);
    }
    /// Text for the statusline. Called every frame, so it must be cheap.
    fn status(&self, h: &dyn Host) -> Option<String> {
        let _ = h;
        None
    }
    /// Where something runs that quitting mmte would end, such as `"the debugger"`:
    /// mmte then asks before it quits. A plugin is dropped when mmte quits, restarts
    /// or turns it off, which is when to end what it started.
    fn busy(&self) -> Option<String> {
        None
    }
    /// Predicts the text between the request's two, with `plugin` in config.toml's
    /// `[predict]` naming this one. Takes the time it needs on a thread of its own.
    fn predict(&mut self, ask: &predict::Request, answer: predict::Answer) {
        let _ = (ask, answer);
    }
    /// The rows of the spec's page. Called every frame it is shown, so it must be cheap.
    fn page(&self) -> Vec<Row> {
        Vec::new()
    }
    /// A key on `row` of the page that mmte has no use for itself. Enter and a double
    /// click are `'\n'`.
    fn page_key(&mut self, row: usize, key: char, h: &mut dyn Host) {
        let _ = (row, key, h);
    }
    /// What [`Plugin::page_key`] does with which keys, for the list that `?` shows there:
    /// `("d", "delete")`. mmte adds its own keys, and `?` never reaches the plugin.
    fn page_keys(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }
    /// A click beside `line` of the current file, with [`PluginSpec::gutter`] set.
    /// Returns whether it was used; else it moves the cursor, as without the plugin.
    fn gutter_click(&mut self, line: usize, h: &mut dyn Host) -> bool {
        let _ = (line, h);
        false
    }
    /// Whether [`Plugin::hover`] has something to say now. Called whenever the pointer
    /// moves, so it must be cheap.
    fn wants_hover(&self) -> bool {
        false
    }
    /// The pointer rests on a word at `line` and `col` of the current file. What to show
    /// there goes to [`Host::hover`], now or later.
    fn hover(&mut self, line: usize, col: usize, h: &mut dyn Host) {
        let _ = (line, col, h);
    }
    /// What to keep in the session for [`Plugin::load`]. Called every few seconds.
    fn save(&self) -> Option<String> {
        None
    }
    /// Another session was opened, or the plugin was started in one: `saved` replaces what
    /// it had, and is empty when nothing was kept. Its files are opened after this.
    fn load(&mut self, saved: &str) {
        let _ = saved;
    }
    /// Something happened in a picker this plugin opened with [`Host::picker`].
    fn picker(&mut self, id: u64, ev: PickerEvent, h: &mut dyn Host) {
        let _ = (id, ev, h);
    }
    /// Where one of the spec's motions goes from the cursor; `None` when it
    /// has nowhere to go. `count` is 1 unless one was typed. The file can be
    /// read through `h` but not changed.
    fn motion(&mut self, keys: &str, count: usize, h: &dyn Host) -> Option<Jump> {
        let _ = (keys, count, h);
        None
    }
    /// What one of the spec's text objects covers around the cursor: `inner`
    /// for `i`, else `a`. `None` when there's nothing to take.
    fn object(&mut self, c: char, inner: bool, count: usize, h: &dyn Host) -> Option<Span> {
        let _ = (c, inner, count, h);
        None
    }
}

/// An ex command as typed: `:'<,'>Trim! args`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command<'a> {
    pub name: &'a str,
    /// The rest of the line after the name and `!`, with leading white space removed.
    pub args: &'a str,
    pub bang: bool,
    /// The range, 0-based and inclusive; the cursor's line by default.
    pub lines: (usize, usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventKind {
    Open,
    BeforeWrite,
    Write,
    TextChanged,
    CursorMoved,
    ModeChanged,
    ConfigReloaded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event<'a> {
    /// A file was opened, or mmte started with no file.
    Open {
        path: Option<&'a Path>,
    },
    /// About to write; edits made here are saved.
    BeforeWrite {
        path: &'a Path,
    },
    Write {
        path: &'a Path,
    },
    /// Once per batch of keys.
    TextChanged,
    /// Once per batch of keys.
    CursorMoved,
    ModeChanged {
        from: Mode,
        to: Mode,
    },
    ConfigReloaded,
}

impl Event<'_> {
    pub fn kind(&self) -> EventKind {
        match self {
            Event::Open { .. } => EventKind::Open,
            Event::BeforeWrite { .. } => EventKind::BeforeWrite,
            Event::Write { .. } => EventKind::Write,
            Event::TextChanged => EventKind::TextChanged,
            Event::CursorMoved => EventKind::CursorMoved,
            Event::ModeChanged { .. } => EventKind::ModeChanged,
            Event::ConfigReloaded => EventKind::ConfigReloaded,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    Normal,
    Insert,
    Replace,
    Visual,
    VisualLine,
    VisualBlock,
    /// Typing an ex command or a search.
    Command,
}

/// The editor as plugins see it.
pub trait Host {
    fn line_count(&self) -> usize;
    /// Line `n` without its newline; empty past the end.
    fn line(&self, n: usize) -> String;
    /// The cursor's line and char column.
    fn cursor(&self) -> (usize, usize);
    fn mode(&self) -> Mode;
    fn path(&self) -> Option<&Path>;
    fn language(&self) -> Option<&str>;
    /// The command explicitly set for this file's language in languages.toml,
    /// not an offered server, resolved executable, or running process.
    fn configured_language_server(&self) -> Option<&str> {
        None
    }

    /// Runs `f` to change the text; all its changes are one undo step.
    fn edit(&mut self, f: &mut dyn FnMut(&mut dyn Edit));
    fn set_cursor(&mut self, line: usize, col: usize);
    fn message(&mut self, text: &str);
    fn error(&mut self, text: &str);
    /// Runs an ex command, without the `:`.
    fn ex(&mut self, cmd: &str);
    /// Written keys (`ciw<Esc>`), as if typed.
    fn feed_keys(&mut self, keys: &str);
    /// Hands values from other threads back to [`Plugin::message`].
    fn sender(&self) -> Sender;

    /// Goes to a line and char column of a file, opening it if needed; `Ctrl-o` comes
    /// back. Returns false when it can't, or while the user is typing or choosing
    /// something, which moving would disturb.
    fn open(&mut self, path: &Path, line: usize, col: usize) -> bool;

    /// Shows this plugin's page in the control panel, or hides it.
    fn toggle_page(&mut self);

    /// Runs a program in the terminal pane, in place of the shell there until it is over
    /// and closed. The keys stay where they are. Returns its process, or why it can't.
    fn terminal(&mut self, program: Program) -> Result<u32, String>;
    /// Retry missing/failed language servers after a successful tool installation.
    /// Leaves healthy servers and an explicitly stopped current server alone.
    fn refresh_lsp(&mut self) {}
    /// Shows text beside the pointer, for [`Plugin::hover`]; nothing once it has moved.
    fn hover(&mut self, text: &str);

    /// Shows text in a box by the cursor, or centred when too tall to fit
    /// there. Esc or any other key closes it; Ctrl-d and Ctrl-u scroll.
    fn popup(&mut self, text: PopupText);
    /// Opens a picker in place of any open one. Its choice, or its closing,
    /// comes back through [`Plugin::picker`].
    fn picker(&mut self, p: Picker);
    /// Replaces, or with `append` adds to, the items of this plugin's open
    /// picker `id`. Does nothing once that picker has closed.
    fn picker_items(&mut self, id: u64, items: Vec<Item>, append: bool);

    /// Replaces this plugin's signs in the current file. mmte moves them with
    /// edits, and drops a sign when its line is deleted.
    fn set_signs(&mut self, signs: Vec<Sign>);
    /// Replaces this plugin's highlights in the current file.
    fn set_highlights(&mut self, highlights: Vec<Highlight>);
    /// This plugin's signs in an open file, on the lines where edits have moved
    /// them; `None` when the file isn't open.
    fn signs(&self, path: &Path) -> Option<Vec<Sign>>;
    /// Replaces this plugin's signs and highlights in any open file, shown or not.
    /// Returns false when the file isn't open.
    fn decorate(&mut self, path: &Path, signs: Vec<Sign>, highlights: Vec<Highlight>) -> bool;
    /// Replaces this plugin's virtual text in the current file.
    fn set_virtual_text(&mut self, text: Vec<VirtualText>);
}

/// A mark in the sign column beside a line, like git's `+`. Diagnostics'
/// signs come first; two on one line sit side by side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sign {
    pub line: usize,
    /// Up to two columns, such as `"+"` or `"▎"`; more is cut.
    pub text: String,
    /// A theme key, such as `"sign.added"`.
    pub style: String,
    /// Anything the plugin wants to know it by in [`Host::signs`]; 0 unless set.
    pub tag: u64,
}

/// A program for [`Host::terminal`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Program {
    /// For the pane's title and messages.
    pub name: String,
    /// The program itself, then its arguments. No shell reads them.
    pub args: Vec<String>,
    pub dir: PathBuf,
    /// Added to mmte's environment, or with `None` taken from it.
    pub env: Vec<(String, Option<String>)>,
}

impl Sign {
    pub fn new(line: usize, text: impl Into<String>, style: impl Into<String>) -> Sign {
        Sign {
            line,
            text: text.into(),
            style: style.into(),
            tag: 0,
        }
    }

    pub fn tag(mut self, tag: u64) -> Sign {
        self.tag = tag;
        self
    }
}

/// A span drawn in a style over its syntax colours, and under the selection
/// and search matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Highlight {
    /// Line and char column where it starts.
    pub from: (usize, usize),
    /// Where it ends, not included.
    pub to: (usize, usize),
    /// A theme key: a `[ui]` one such as `"search"`, or a syntax one such as `"comment"`.
    pub style: String,
}

impl Highlight {
    pub fn new(from: (usize, usize), to: (usize, usize), style: impl Into<String>) -> Highlight {
        Highlight {
            from,
            to,
            style: style.into(),
        }
    }
}

/// Text drawn after a line's end that isn't in the file, like git blame: the
/// cursor can't move into it, and yanking, searching and saving ignore it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualText {
    pub line: usize,
    pub text: String,
    /// A theme key, such as `"comment"`.
    pub style: String,
}

impl VirtualText {
    pub fn new(line: usize, text: impl Into<String>, style: impl Into<String>) -> VirtualText {
        VirtualText {
            line,
            text: text.into(),
            style: style.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopupText {
    Plain(String),
    /// Rendered with the theme, highlighted when the markdown grammar is installed.
    Markdown(String),
}

/// A list to choose from. mmte draws it, reads its keys and filters it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picker {
    pub title: String,
    /// The plugin's own tag, handed back with every [`PickerEvent`].
    pub id: u64,
    pub items: Vec<Item>,
    pub filter: Filter,
    /// Show each item's [`Item::preview`] beside the list.
    pub preview: bool,
    /// Tab marks items; [`PickerEvent::Chosen`] then carries every marked one.
    pub multi: bool,
    /// Extra keys, written like `<C-v>`, and the action each reports: `("<C-v>", "split")`.
    /// Enter reports `"open"`.
    pub actions: Vec<(String, String)>,
}

impl Picker {
    pub fn new(id: u64, title: impl Into<String>, items: Vec<Item>) -> Picker {
        Picker {
            title: title.into(),
            id,
            items,
            ..Picker::default()
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Filter {
    /// A plain menu: j and k move.
    #[default]
    None,
    /// mmte matches the typed query against the labels.
    Fuzzy,
    /// Each query goes to the plugin as [`PickerEvent::Query`]; it supplies the items.
    Live,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Item {
    pub label: String,
    /// Shown dimmed after the label; may be empty.
    pub detail: String,
    pub preview: Option<Preview>,
}

impl Item {
    pub fn new(label: impl Into<String>) -> Item {
        Item {
            label: label.into(),
            ..Item::default()
        }
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Item {
        self.detail = detail.into();
        self
    }

    pub fn preview(mut self, preview: Preview) -> Item {
        self.preview = Some(preview);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preview {
    /// The file around `line` (0-based), highlighted.
    File {
        path: PathBuf,
        line: usize,
    },
    Text(String),
}

/// What happened in a picker. Each picker ends with exactly one `Chosen` or `Closed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PickerEvent<'a> {
    /// The marked items, or the one under the cursor when none are marked.
    Chosen { items: &'a [usize], action: &'a str },
    /// The query changed, in a [`Filter::Live`] picker.
    Query(&'a str),
    /// Closed without a choice: Esc, a file switch, another picker.
    Closed,
}

pub trait Edit {
    /// Replaces the text from `from` up to `to` (line, char column; `to` not
    /// included) with `text`. Positions are in the text as it is when called.
    fn replace(&mut self, from: (usize, usize), to: (usize, usize), text: &str);
}

/// Sends values to the plugin's [`Plugin::message`]. Cheap to clone; can be
/// moved to other threads.
#[derive(Clone)]
pub struct Sender(Arc<dyn Fn(Box<dyn Any + Send>) -> bool + Send + Sync>);

impl Sender {
    /// For mmte and test hosts: `f` delivers a value and returns whether it could.
    pub fn new(f: impl Fn(Box<dyn Any + Send>) -> bool + Send + Sync + 'static) -> Sender {
        Sender(Arc::new(f))
    }

    /// Queues `value` for the plugin. Returns false once mmte has exited.
    pub fn send<T: Any + Send>(&self, value: T) -> bool {
        (self.0)(Box::new(value))
    }
}

impl std::fmt::Debug for Sender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sender")
    }
}

/// Why a spec breaks the rules mmte checks when it loads plugins.
pub fn check_spec(spec: &PluginSpec) -> Vec<String> {
    let mut errors = Vec::new();
    let n = spec.name;
    if n.is_empty() || !n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        errors.push(format!("plugin name {n:?} must be letters, digits, - and _"));
    }
    for a in spec.actions {
        let ok = a
            .strip_prefix(n)
            .and_then(|r| r.strip_prefix('.'))
            .is_some_and(|r| !r.is_empty());
        if !ok {
            errors.push(format!("{n}: action {a:?} must start with \"{n}.\""));
        }
    }
    for c in spec.commands {
        let ok = c.chars().next().is_some_and(|c| c.is_ascii_uppercase()) && c.chars().all(|c| c.is_ascii_alphabetic());
        if !ok {
            errors.push(format!("{n}: command {c:?} must be letters, starting with a capital"));
        }
    }
    for (i, m) in spec.motions.iter().enumerate() {
        let first = m.chars().next();
        if first.is_none_or(|c| c.is_ascii_digit() && c != '0' || c == '"') {
            errors.push(format!("{n}: motion {m:?} can't be empty or start with a count or \""));
        } else if m.chars().any(char::is_control) {
            errors.push(format!("{n}: motion {m:?} must be printable keys"));
        }
        if spec.motions[..i].contains(m) {
            errors.push(format!("{n}: motion {m:?} is listed twice"));
        }
    }
    for (i, c) in spec.objects.iter().enumerate() {
        if c.is_control() || c.is_whitespace() {
            errors.push(format!("{n}: text object {c:?} must be a printable char"));
        }
        if spec.objects[..i].contains(c) {
            errors.push(format!("{n}: text object {c:?} is listed twice"));
        }
    }
    for (i, (f, _)) in spec.formats.iter().enumerate() {
        if f.is_empty() || spec.formats[..i].iter().any(|(o, _)| o == f) {
            errors.push(format!("{n}: format {f:?} has no name, or one that is listed twice"));
        }
    }
    for (i, (t, _)) in spec.themes.iter().enumerate() {
        if t.is_empty() || !t.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            errors.push(format!("{n}: theme name {t:?} must be letters, digits, - and _"));
        }
        if spec.themes[..i].iter().any(|(o, _)| o == t) {
            errors.push(format!("{n}: theme {t:?} is listed twice"));
        }
    }
    errors
}
