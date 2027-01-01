//! Plugins compiled into this binary (see `mmte plugin sync` in [`crate::sync`]).
//!
//! mmte holds every [`PluginSpec`] it was built with. Those listed in config.toml's
//! `plugins` are enabled; each is created from its `[plugin.<name>]` table on
//! its first action, command or listed event. Every call into a plugin is
//! wrapped in `catch_unwind`: a panic undoes the plugin's partial edit, and the
//! plugin stays stopped until `:restart`.

pub mod changes;
pub mod debug;

use crate::textobj::Range;
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::api::{
    Command, Edit, Event, EventKind, Filter, Highlight, Host, Item, Page, Picker, PickerEvent, Plugin, PluginSpec,
    PopupText, Program, Row, Sender, Sign, VirtualText,
};

use crate::config::Config;
use crate::document::Document;
use crate::editor::{Editor, Mode};
use crate::grammar::VisualKind;
use crate::ide::{Menu, MenuAction, Popup, PopupKind};
use crate::theme::{PluginTheme, Theme};

/// Delivers a plugin's background value to the main loop: the plugin's index
/// and the value. Returns false once the main loop has gone.
pub type Notify = Arc<dyn Fn(usize, Box<dyn Any + Send>) -> bool + Send + Sync>;

enum State {
    /// Not created yet, or dropped because its config changed.
    Idle,
    Live(Box<dyn Plugin>),
    /// Taken out while a call into it runs.
    Busy,
    /// Panicked; the reason.
    Failed(String),
}

struct Entry {
    spec: &'static PluginSpec,
    /// Listed in config.toml's `plugins`.
    enabled: bool,
    config: toml::Table,
    state: State,
    /// Why it wouldn't start with that config, when last tried.
    refused: Option<String>,
}

/// Whether a plugin is in effect, and if not, why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    On,
    /// Not listed in config.toml's `plugins`.
    Off,
    /// Panicked, and stopped until `:restart`.
    Stopped(String),
    /// Its `new` failed, most likely over its `[plugin.<name>]` table.
    Refused(String),
    /// Listed, but not in this binary.
    Missing(String),
}

/// A plugin as the plugins page shows it.
pub struct Info {
    pub name: String,
    pub about: &'static str,
    pub status: Status,
    pub commands: &'static [&'static str],
    pub actions: &'static [&'static str],
    pub motions: &'static [&'static str],
    pub objects: &'static [char],
    pub themes: Vec<&'static str>,
    /// Its `[plugin.<name>]` table, on one line.
    pub settings: String,
    /// Keys it shares with mmte, config.toml or another plugin.
    pub warnings: Vec<String>,
    pub origin: &'static str,
}

/// What the main loop last told plugins about, to send events for what changed.
#[derive(Clone, PartialEq)]
struct Seen {
    doc: u64,
    version: u64,
    cursor: usize,
    mode: crate::api::Mode,
}

/// The plugins that come with mmte, in every build. Off until listed in
/// config.toml's `plugins`; a plugin of your own by the same name replaces one.
pub static BUILT_IN: &[&PluginSpec] = &[&changes::PLUGIN, &debug::PLUGIN];

#[derive(Default)]
pub struct Plugins {
    entries: Vec<Entry>,
    notify: Option<Notify>,
    /// `~/.local/state/mmte/plugins`: one panic log per plugin.
    pub log_dir: Option<PathBuf>,
    seen: Option<Seen>,
    /// Picker events for a plugin that was busy when they happened (it closed
    /// its own picker by opening another), delivered when its call returns.
    deferred: Vec<(usize, u64, PickerMsg)>,
    /// Each live plugin's statusline text, refreshed before every frame.
    pub status: Vec<String>,
    /// The motion keys and object chars the enabled plugins claim.
    pub claims: crate::grammar::Claims,
    /// The enabled plugins in config.toml's order, which decides who wins a
    /// name or key two of them claim.
    order: Vec<usize>,
    /// config.toml's folder and its `plugins`, some of which may not be built in.
    dir: PathBuf,
    listed: Vec<String>,
    /// Crates in the config folder's `plugins/`, when last looked at.
    crates: Vec<String>,
    warnings: Vec<String>,
    /// What the session keeps for each plugin, by its name. A live plugin's own is newer.
    saved: BTreeMap<String, String>,
}

/// A setting as config.toml would have it. The toml crate is built without its
/// own way to write values.
pub(crate) fn setting(v: &toml::Value) -> String {
    let all = |parts: Vec<String>| parts.join(", ");
    match v {
        toml::Value::String(s) => format!("{s:?}"),
        toml::Value::Integer(n) => n.to_string(),
        toml::Value::Float(n) => n.to_string(),
        toml::Value::Boolean(b) => b.to_string(),
        toml::Value::Datetime(d) => d.to_string(),
        toml::Value::Array(a) => format!("[{}]", all(a.iter().map(setting).collect())),
        toml::Value::Table(t) => {
            let pairs = t.iter().map(|(k, v)| format!("{k} = {}", setting(v)));
            format!("{{ {} }}", all(pairs.collect()))
        }
    }
}

/// A plugin's themes, with its name.
pub(crate) fn themes_of(spec: &'static PluginSpec) -> impl Iterator<Item = PluginTheme> {
    spec.themes.iter().map(|(name, text)| (spec.name, *name, *text))
}

impl Plugins {
    pub fn new(specs: &[&'static PluginSpec]) -> Plugins {
        Plugins {
            entries: specs
                .iter()
                .map(|spec| Entry {
                    spec,
                    enabled: false,
                    config: toml::Table::new(),
                    state: State::Idle,
                    refused: None,
                })
                .collect(),
            ..Default::default()
        }
    }

    /// Plugins were shown file `id` for a moment: the next tick tells them that
    /// another file is the current one.
    pub(crate) fn saw_file(&mut self, id: u64) {
        if let Some(seen) = &mut self.seen {
            seen.doc = id;
        }
    }

    pub fn set_notify(&mut self, notify: Notify) {
        self.notify = Some(notify);
    }

    /// Enables the plugins `cfg` lists. One whose `[plugin.<name>]` table changed
    /// is dropped, to be created again from the new table on next use.
    pub fn configure(&mut self, cfg: &Config) {
        for e in &mut self.entries {
            let enabled = cfg.plugins.iter().any(|n| n == e.spec.name);
            let config = cfg.plugin_config.get(e.spec.name).cloned().unwrap_or_default();
            if let (true, State::Live(p)) = (!enabled || config != e.config, &e.state) {
                if let Ok(Some(text)) = guarded(|| p.save()) {
                    self.saved.insert(e.spec.name.to_string(), text);
                }
                e.state = State::Idle;
            }
            if config != e.config {
                e.refused = None;
            }
            e.enabled = enabled;
            e.config = config;
        }
        self.dir = cfg.dir.clone();
        self.listed = cfg.plugins.clone();
        self.warnings = claim_warnings(&self.specs(), cfg);
        self.order = cfg
            .plugins
            .iter()
            .filter_map(|n| self.entries.iter().position(|e| e.spec.name == n.as_str()))
            .collect();
        self.update_claims();
    }

    /// Looks for what only shows on trying: settings an unused plugin won't
    /// start with, and crates in the config folder.
    pub(crate) fn inspect(&mut self) {
        for e in self.entries.iter_mut().filter(|e| e.enabled) {
            if matches!(e.state, State::Idle) {
                e.refused = match guarded(|| (e.spec.new)(&e.config)) {
                    Ok(Ok(_)) => None,
                    Ok(Err(msg)) => Some(msg),
                    Err(msg) => Some(format!("panicked while starting: {msg}")),
                };
            }
        }
        let found = std::fs::read_dir(self.dir.join("plugins"));
        self.crates = found
            .into_iter()
            .flatten()
            .flatten()
            .filter(|d| d.path().join("Cargo.toml").exists())
            .map(|d| d.file_name().to_string_lossy().into_owned())
            .collect();
        self.crates.sort();
    }

    /// Every plugin this binary has, config.toml lists or the config folder holds.
    pub fn infos(&self) -> Vec<Info> {
        // Those listed first, in the order that decides who wins a key.
        let rest = (0..self.entries.len()).filter(|i| !self.order.contains(i));
        let mut out: Vec<Info> = self
            .order
            .iter()
            .copied()
            .chain(rest)
            .map(|i| {
                let e = &self.entries[i];
                let status = match (&e.state, &e.refused) {
                    _ if !e.enabled => Status::Off,
                    (State::Failed(why), _) => Status::Stopped(format!("Crashed: {why}. :restart loads it again")),
                    (State::Idle, Some(why)) => Status::Refused(why.clone()),
                    _ => Status::On,
                };
                let ours = crate::sync::comes_with_mmte(&self.dir, e.spec.name);
                let names = |w: &str| {
                    w.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
                        .any(|w| w == e.spec.name)
                };
                Info {
                    name: e.spec.name.to_string(),
                    about: e.spec.about,
                    status,
                    commands: e.spec.commands,
                    actions: e.spec.actions,
                    motions: e.spec.motions,
                    objects: e.spec.objects,
                    themes: e.spec.themes.iter().map(|(n, _)| *n).collect(),
                    settings: e
                        .config
                        .iter()
                        .map(|(k, v)| format!("{k} = {}", setting(v)))
                        .collect::<Vec<_>>()
                        .join(", "),
                    warnings: self.warnings.iter().filter(|w| names(w)).cloned().collect(),
                    origin: if ours { "Comes with mmte" } else { "One of your own" },
                }
            })
            .collect();
        let known = |n: &String| self.entries.iter().any(|e| e.spec.name == n.as_str());
        let mut other = |name: &String, status, origin| {
            out.push(Info {
                name: name.clone(),
                about: "",
                status,
                commands: &[],
                actions: &[],
                motions: &[],
                objects: &[],
                themes: Vec::new(),
                settings: String::new(),
                warnings: Vec::new(),
                origin,
            })
        };
        for n in self.listed.iter().filter(|n| !known(n)) {
            if crate::sync::plugin_dir(&self.dir, n).join("Cargo.toml").exists() {
                other(
                    n,
                    Status::Missing("Run mmte plugin sync to build it in".into()),
                    "One of your own",
                );
            } else {
                let why = format!("In config.toml, but there is no plugins/{n} folder with a Cargo.toml");
                other(n, Status::Missing(why), "Not found");
            }
        }
        for n in self.crates.iter().filter(|n| !known(n) && !self.listed.contains(n)) {
            other(
                n,
                Status::Off,
                "One of your own, not built in: run mmte plugin sync once it is listed",
            );
        }
        out
    }

    /// Where plugins have something running that quitting would end.
    pub(crate) fn busy(&self) -> Vec<String> {
        let live = self.entries.iter().filter_map(|e| match &e.state {
            State::Live(p) => Some(p),
            _ => None,
        });
        live.filter_map(|p| guarded(|| p.busy()).ok().flatten()).collect()
    }

    /// What the session keeps for the plugins.
    pub(crate) fn save(&self) -> BTreeMap<String, String> {
        let mut all = self.saved.clone();
        for e in &self.entries {
            let State::Live(p) = &e.state else { continue };
            match guarded(|| p.save()) {
                Ok(Some(text)) => drop(all.insert(e.spec.name.to_string(), text)),
                Ok(None) => drop(all.remove(e.spec.name)),
                Err(_) => {}
            }
        }
        all
    }

    /// Hands plugins what a session kept, now or when they start.
    pub(crate) fn load(&mut self, saved: BTreeMap<String, String>) {
        self.saved = saved;
        for e in &mut self.entries {
            if let State::Live(p) = &mut e.state {
                let text = self.saved.get(e.spec.name).map_or("", String::as_str);
                if let Err(msg) = guarded(|| p.load(text)) {
                    e.state = State::Failed(msg);
                }
            }
        }
    }

    /// The plugin that has something to say about what the pointer rests on.
    pub(crate) fn wants_hover(&self) -> Option<usize> {
        self.order.iter().copied().find(|i| match &self.entries[*i].state {
            State::Live(p) => guarded(|| p.wants_hover()).unwrap_or(false),
            _ => false,
        })
    }

    /// The enabled plugins' themes.
    pub(crate) fn themes(&self) -> impl Iterator<Item = PluginTheme> + '_ {
        self.order.iter().flat_map(|&i| themes_of(self.entries[i].spec))
    }

    /// The enabled plugins' pages, with whose they are.
    pub(crate) fn pages(&self) -> impl Iterator<Item = (&'static str, Page)> + '_ {
        let specs = self.order.iter().map(|i| self.entries[*i].spec);
        specs.filter_map(|s| Some((s.name, s.page?)))
    }

    /// The keys a plugin's page has of its own.
    pub(crate) fn page_keys(&self, name: &str) -> &'static [(&'static str, &'static str)] {
        let entry = self.enabled(name).map(|i| &self.entries[i]);
        match entry.map(|e| &e.state) {
            Some(State::Live(p)) => guarded(|| p.page_keys()).unwrap_or_default(),
            _ => &[],
        }
    }

    pub(crate) fn enabled(&self, name: &str) -> Option<usize> {
        self.order.iter().copied().find(|i| self.entries[*i].spec.name == name)
    }

    /// Drops every plugin, which ends what it started. What they keep in the session
    /// can still be saved after this.
    pub fn stop(&mut self) {
        self.saved = self.save();
        for e in &mut self.entries {
            if matches!(e.state, State::Live(_)) {
                e.state = State::Idle;
            }
        }
    }

    /// Every compiled-in plugin's spec.
    pub fn specs(&self) -> Vec<&'static PluginSpec> {
        self.entries.iter().map(|e| e.spec).collect()
    }

    /// Each compiled-in plugin's name, and whether config.toml enables it.
    pub fn list(&self) -> impl Iterator<Item = (&'static str, bool)> + '_ {
        self.entries.iter().map(|e| (e.spec.name, e.enabled))
    }

    fn find(&self, matches: impl Fn(&PluginSpec) -> bool) -> Option<usize> {
        self.order.iter().copied().find(|&i| matches(self.entries[i].spec))
    }

    /// The enabled plugin with this action.
    pub fn action_owner(&self, name: &str) -> Option<usize> {
        self.find(|s| s.actions.contains(&name))
    }

    /// The enabled plugin with this ex command; names match exactly.
    pub fn command_owner(&self, name: &str) -> Option<usize> {
        self.find(|s| s.commands.contains(&name))
    }

    /// Ex command names of the enabled plugins, for completion.
    pub fn command_names(&self) -> Vec<&'static str> {
        self.entries
            .iter()
            .filter(|e| e.enabled)
            .flat_map(|e| e.spec.commands.iter().copied())
            .collect()
    }

    /// The enabled plugin that claims these motion keys; the first listed wins.
    pub fn motion_owner(&self, keys: &str) -> Option<usize> {
        self.find(|s| s.motions.contains(&keys))
    }

    /// The enabled plugin that claims this text object char.
    pub fn object_owner(&self, c: char) -> Option<usize> {
        self.find(|s| s.objects.contains(&c))
    }

    fn update_claims(&mut self) {
        let mut claims = crate::grammar::Claims::default();
        for e in self.order.iter().map(|&i| &self.entries[i]) {
            for m in e.spec.motions {
                if !claims.motions.iter().any(|k| k == m) {
                    claims.motions.push(m.to_string());
                }
            }
            for c in e.spec.objects {
                if !claims.objects.contains(c) {
                    claims.objects.push(*c);
                }
            }
        }
        self.claims = claims;
    }

    fn listens(&self, kind: EventKind) -> bool {
        self.entries.iter().any(|e| e.enabled && e.spec.events.contains(&kind))
    }
}

/// Every spec rule mmte checks, plus names two plugins both claim.
pub fn check_specs(specs: &[&PluginSpec]) -> Vec<String> {
    let mut errors: Vec<String> = specs.iter().flat_map(|s| crate::api::check_spec(s)).collect();
    for (i, a) in specs.iter().enumerate() {
        for b in &specs[..i] {
            if a.name == b.name {
                errors.push(format!("two plugins are called {:?}", a.name));
            }
            for c in a.commands.iter().filter(|c| b.commands.contains(c)) {
                errors.push(format!("{} and {} both define :{c}", b.name, a.name));
            }
            for (f, _) in a.formats.iter().filter(|(f, _)| b.formats.iter().any(|(o, _)| o == f)) {
                errors.push(format!("{} and {} both have a format called {f:?}", b.name, a.name));
            }
            for (t, _) in a.themes.iter().filter(|(t, _)| b.themes.iter().any(|(o, _)| o == t)) {
                errors.push(format!("{} and {} both have a theme called {t:?}", b.name, a.name));
            }
        }
        for c in a
            .commands
            .iter()
            .filter(|c| crate::ex::command_names().any(|b| b == **c))
        {
            errors.push(format!("{}: :{c} is a built-in command", a.name));
        }
        for (name, text) in a.themes {
            if Theme::builtin_names().any(|b| b == *name) {
                errors.push(format!("{}: theme {name:?} is one of mmte's", a.name));
            }
            if let Err(e) = Theme::parse(name, text) {
                errors.push(format!("{}: theme {name:?}: {e}", a.name));
            }
        }
    }
    errors
}

/// Overlaps between the motion keys and object chars that `cfg`'s plugins
/// claim and mmte's keys, `cfg`'s key bindings, or each other. They aren't
/// errors: a claim wins over mmte's own keys, a binding wins in Normal mode,
/// and the first plugin listed wins over a later one.
pub fn claim_warnings(specs: &[&'static PluginSpec], cfg: &Config) -> Vec<String> {
    use crate::grammar::{Parsed, parse};
    use crate::keymap::MapMode;
    let mut out = Vec::new();
    // In config.toml's order: the order that decides who wins.
    let enabled: Vec<&PluginSpec> = cfg
        .plugins
        .iter()
        .filter_map(|n| specs.iter().find(|s| s.name == n.as_str()).copied())
        .collect();
    for (i, s) in enabled.iter().enumerate() {
        let n = s.name;
        for m in s.motions {
            if let Some(first) = enabled[..i].iter().find(|o| o.motions.contains(m)) {
                out.push(format!(
                    "{n} and {} both claim the motion {m}; {} is listed first and wins",
                    first.name, first.name
                ));
                continue;
            }
            match parse(m, false) {
                Parsed::Done(_) => out.push(format!("{n}'s motion {m} replaces mmte's {m}")),
                Parsed::Incomplete => out.push(format!(
                    "{n}'s motion {m} starts longer mmte keys; after {m}, mmte waits for the next key, and Enter runs {m} alone"
                )),
                Parsed::Invalid => {}
            }
            for (mode, name) in [(MapMode::Normal, "Normal"), (MapMode::Visual, "Visual")] {
                for b in cfg.keymap.for_mode(mode) {
                    if b.keys == *m {
                        out.push(format!(
                            "config.toml binds {m} in {name} mode, so the binding runs there instead of {n}'s motion (which still works after an operator)"
                        ));
                    } else if b.keys.starts_with(m) {
                        out.push(format!(
                            "config.toml binds keys starting with {m} in {name} mode, so {n}'s motion {m} runs there only after timeoutlen"
                        ));
                    }
                }
            }
        }
        for c in s.objects {
            if let Some(first) = enabled[..i].iter().find(|o| o.objects.contains(c)) {
                out.push(format!(
                    "{n} and {} both claim the text object i{c}/a{c}; {} is listed first and wins",
                    first.name, first.name
                ));
            } else if "wWsp\"'`t()b{}B[]<>".contains(*c) {
                out.push(format!("{n}'s text object i{c}/a{c} replaces mmte's"));
            }
        }
    }
    out
}

/// Runs `new` for each plugin `cfg` enables, as `mmte plugin check` does, so a
/// bad `[plugin.<name>]` table shows before the plugin is first used.
pub fn check_configs(specs: &[&'static PluginSpec], cfg: &Config) -> Vec<String> {
    let mut errors = Vec::new();
    for spec in specs.iter().filter(|s| cfg.plugins.iter().any(|n| n == s.name)) {
        let table = cfg.plugin_config.get(spec.name).cloned().unwrap_or_default();
        match guarded(|| (spec.new)(&table)) {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => errors.push(format!("plugin.{}: {e}", spec.name)),
            Err(p) => errors.push(format!("plugin.{}: panicked while starting: {p}", spec.name)),
        }
    }
    errors
}

// ---- panics --------------------------------------------------------------------

thread_local! {
    static IN_PLUGIN: Cell<usize> = const { Cell::new(0) };
    static LAST_PANIC: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Keeps panics inside plugin calls from reaching the hook already installed
/// (mmte's restores the terminal and prints, which would wreck the screen):
/// their message and place are kept for the error and the log instead.
pub fn install_panic_hook() {
    let prev = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if IN_PLUGIN.with(Cell::get) > 0 {
            let at = info.location().map(|l| format!(" at {}:{}", l.file(), l.line()));
            let text = format!("{}{}", payload_text(info.payload()), at.unwrap_or_default());
            LAST_PANIC.with(|p| *p.borrow_mut() = Some(text));
        } else {
            prev(info);
        }
    }));
}

fn payload_text(p: &(dyn Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic".into())
}

/// Runs `f`, turning a panic into its message.
fn guarded<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    IN_PLUGIN.with(|n| n.set(n.get() + 1));
    let r = panic::catch_unwind(AssertUnwindSafe(f));
    IN_PLUGIN.with(|n| n.set(n.get() - 1));
    r.map_err(|p| {
        LAST_PANIC
            .with(|l| l.borrow_mut().take())
            .unwrap_or_else(|| payload_text(&*p))
    })
}

// ---- the editor side -------------------------------------------------------------

/// Items as a picker keeps them: label and detail, and previews beside.
fn split_items(items: Vec<Item>) -> (Vec<(String, String)>, Vec<Option<crate::api::Preview>>) {
    items.into_iter().map(|i| ((i.label, i.detail), i.preview)).unzip()
}

/// A [`PickerEvent`] that can wait: owned, for [`Plugins::deferred`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerMsg {
    Chosen(Vec<usize>, String),
    Query(String),
    Closed,
}

impl PickerMsg {
    fn event(&self) -> PickerEvent<'_> {
        match self {
            PickerMsg::Chosen(items, action) => PickerEvent::Chosen { items, action },
            PickerMsg::Query(q) => PickerEvent::Query(q),
            PickerMsg::Closed => PickerEvent::Closed,
        }
    }
}

fn api_mode(m: &Mode) -> crate::api::Mode {
    match m {
        Mode::Normal => crate::api::Mode::Normal,
        Mode::Insert => crate::api::Mode::Insert,
        Mode::Replace => crate::api::Mode::Replace,
        Mode::Visual(VisualKind::Char) => crate::api::Mode::Visual,
        Mode::Visual(VisualKind::Line) => crate::api::Mode::VisualLine,
        Mode::Visual(VisualKind::Block) => crate::api::Mode::VisualBlock,
        Mode::CmdLine { .. } => crate::api::Mode::Command,
    }
}

/// The editor as one plugin sees it.
struct PluginHost<'a> {
    ed: &'a mut Editor,
    index: usize,
}

impl PluginHost<'_> {
    /// This plugin's decorations in the current file.
    fn decorations(&mut self) -> &mut crate::decorations::Decorations {
        self.ed.doc.decorations.entry(self.index).or_default()
    }

    /// Drops this plugin's entry once it holds nothing.
    fn tidy_decorations(&mut self) {
        if self.ed.doc.decorations.get(&self.index).is_some_and(|d| d.is_empty()) {
            self.ed.doc.decorations.remove(&self.index);
        }
    }
}

struct DocEdit<'a> {
    doc: &'a mut Document,
}

impl DocEdit<'_> {
    fn pos(&self, (line, col): (usize, usize)) -> usize {
        let line = line.min(self.doc.len_lines() - 1);
        self.doc.line_start(line) + col.min(self.doc.line_len(line))
    }
}

impl Edit for DocEdit<'_> {
    fn replace(&mut self, from: (usize, usize), to: (usize, usize), text: &str) {
        let start = self.pos(from);
        let end = self.pos(to).max(start);
        self.doc.replace(start, end, text);
    }
}

/// Signs by position, as [`crate::decorations`] keeps them.
fn place_signs(doc: &Document, signs: Vec<Sign>) -> Vec<(usize, String, String, u64)> {
    let shown = signs.into_iter().filter(|s| s.line < doc.len_lines());
    shown
        .map(|s| (doc.line_start(s.line), s.text, s.style, s.tag))
        .collect()
}

fn place_highlights(doc: &Document, highlights: Vec<Highlight>) -> Vec<(usize, usize, String)> {
    let pos = |(line, col): (usize, usize)| {
        let line = line.min(doc.len_lines() - 1);
        doc.line_start(line) + col.min(doc.line_len(line))
    };
    highlights
        .into_iter()
        .map(|h| (pos(h.from), pos(h.to), h.style))
        .filter(|(from, to, _)| from < to)
        .collect()
}

impl Host for PluginHost<'_> {
    fn line_count(&self) -> usize {
        self.ed.doc.len_lines()
    }
    fn line(&self, n: usize) -> String {
        if n >= self.ed.doc.len_lines() {
            return String::new();
        }
        let mut s = self.ed.doc.text.line(n).to_string();
        if s.ends_with('\n') {
            s.pop();
        }
        s
    }
    fn cursor(&self) -> (usize, usize) {
        (self.ed.line(), self.ed.col())
    }
    fn mode(&self) -> crate::api::Mode {
        api_mode(&self.ed.mode)
    }
    fn path(&self) -> Option<&Path> {
        self.ed.doc.path.as_deref()
    }
    fn language(&self) -> Option<&str> {
        self.ed.language.as_deref()
    }
    fn configured_language_server(&self) -> Option<&str> {
        let lang = self.ed.language.as_deref()?;
        let server = self.ed.runtime.as_ref()?.languages.get(lang)?.server.as_ref()?;
        Some(&server.command)
    }
    fn edit(&mut self, f: &mut dyn FnMut(&mut dyn Edit)) {
        let ed = &mut *self.ed;
        // Inside an open step (Insert mode), the edit joins it.
        let open = ed.doc.step_open();
        ed.doc.begin(ed.cursor);
        f(&mut DocEdit { doc: &mut ed.doc });
        if !open {
            ed.doc.commit();
        }
        ed.set_cursor(ed.cursor);
    }
    fn set_cursor(&mut self, line: usize, col: usize) {
        let ed = &mut *self.ed;
        let line = line.min(ed.doc.len_lines() - 1);
        let pos = ed.doc.line_start(line) + col.min(ed.doc.line_len(line));
        ed.set_cursor(pos);
    }
    fn message(&mut self, text: &str) {
        self.ed.info(text);
    }
    fn error(&mut self, text: &str) {
        self.ed.error(text);
    }
    fn ex(&mut self, cmd: &str) {
        self.ed.run_ex(cmd);
    }
    fn feed_keys(&mut self, keys: &str) {
        self.ed.type_keys(keys);
    }
    fn sender(&self) -> Sender {
        let index = self.index;
        match self.ed.plugins.notify.clone() {
            Some(n) => Sender::new(move |v| n(index, v)),
            None => Sender::new(|_| false),
        }
    }
    fn popup(&mut self, text: PopupText) {
        let ed = &mut *self.ed;
        let lines = match text {
            PopupText::Markdown(md) => ed.render_markdown(&md, ed.popup_width()),
            PopupText::Plain(text) => ed.plain_lines(&text),
        };
        ed.ide.popup = Some(Popup {
            kind: PopupKind::Plugin,
            lines,
            scroll: 0,
        });
    }
    fn picker(&mut self, p: Picker) {
        if p.items.is_empty() && p.filter == Filter::None {
            return self.ed.error(format!("{}: nothing to choose from", p.title));
        }
        let mut actions = Vec::new();
        for (notation, action) in p.actions {
            let k = crate::keys::parse(&notation);
            let mut chars = k.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => actions.push((c, action)),
                _ => return self.ed.error(format!("{}: {notation:?} is not one key", p.title)),
            }
        }
        let action = MenuAction::Plugin {
            index: self.index,
            id: p.id,
            actions,
        };
        let mut menu = Menu::new(p.title, Vec::new(), action);
        menu.filter = p.filter;
        menu.multi = p.multi;
        menu.preview = p.preview;
        let (items, previews) = split_items(p.items);
        menu.set_items(items, previews, false);
        self.ed.open_menu(menu);
    }
    fn set_signs(&mut self, signs: Vec<Sign>) {
        self.decorations().signs = place_signs(&self.ed.doc, signs);
        self.tidy_decorations();
    }
    fn set_highlights(&mut self, highlights: Vec<Highlight>) {
        self.decorations().highlights = place_highlights(&self.ed.doc, highlights);
        self.tidy_decorations();
    }
    fn open(&mut self, path: &Path, line: usize, col: usize) -> bool {
        let ed = &mut *self.ed;
        if ed.mode != ed.rest_mode() || ed.ide.menu.is_some() || ed.confirm.is_some() {
            return false;
        }
        ed.open_at(path, line, col);
        if ed.page_view.pressing {
            ed.focus = crate::explorer::Focus::Editor;
        }
        ed.doc
            .path
            .as_deref()
            .is_some_and(|p| crate::buffers::same_file(p, path))
    }
    fn terminal(&mut self, program: Program) -> Result<u32, String> {
        self.ed.run_program(&program, self.index)
    }
    fn refresh_lsp(&mut self) {
        self.ed.lsp_refresh();
    }
    fn hover(&mut self, text: &str) {
        self.ed.show_hover(text);
    }
    fn toggle_page(&mut self) {
        let spec = self.ed.plugins.entries[self.index].spec;
        if let Some(page) = spec.page {
            self.ed.toggle_page(spec.name, page);
        }
    }
    fn signs(&self, path: &Path) -> Option<Vec<Sign>> {
        let doc = self.ed.open_doc(path)?;
        let signs = doc.decorations.get(&self.index).map_or(&[][..], |d| &d.signs);
        let line = |pos: usize| doc.line_of(pos.min(doc.text.len_chars()));
        Some(
            signs
                .iter()
                .map(|(p, t, s, tag)| Sign::new(line(*p), t, s).tag(*tag))
                .collect(),
        )
    }
    fn decorate(&mut self, path: &Path, signs: Vec<Sign>, highlights: Vec<Highlight>) -> bool {
        let index = self.index;
        let Some(doc) = self.ed.open_doc_mut(path) else {
            return false;
        };
        let mut d = doc.decorations.remove(&index).unwrap_or_default();
        d.signs = place_signs(doc, signs);
        d.highlights = place_highlights(doc, highlights);
        if !d.is_empty() {
            doc.decorations.insert(index, d);
        }
        true
    }
    fn set_virtual_text(&mut self, text: Vec<VirtualText>) {
        let doc = &self.ed.doc;
        let text = text
            .into_iter()
            .filter(|v| v.line < doc.len_lines() && !v.text.is_empty())
            .map(|v| (doc.line_start(v.line), v.text, v.style))
            .collect();
        self.decorations().virtual_text = text;
        self.tidy_decorations();
    }
    fn picker_items(&mut self, id: u64, items: Vec<Item>, append: bool) {
        let Some(menu) = self.ed.ide.menu.as_mut() else { return };
        if !matches!(menu.action, MenuAction::Plugin { index, id: mine, .. } if index == self.index && mine == id) {
            return;
        }
        let (items, previews) = split_items(items);
        menu.set_items(items, previews, append);
    }
}

impl Editor {
    /// Calls plugin `i`, creating it first if needed. Reports why it can't run.
    pub(crate) fn call_plugin(&mut self, i: usize, f: impl FnOnce(&mut dyn Plugin, &mut dyn Host)) {
        let Some(e) = self.plugins.entries.get_mut(i).filter(|e| e.enabled) else {
            return;
        };
        let name = e.spec.name;
        let mut plugin = match std::mem::replace(&mut e.state, State::Busy) {
            State::Live(p) => p,
            State::Idle => match guarded(|| {
                let mut p = (e.spec.new)(&e.config)?;
                if let Some(text) = self.plugins.saved.get(name) {
                    p.load(text);
                }
                Ok::<_, String>(p)
            }) {
                Ok(Ok(p)) => p,
                Ok(Err(msg)) => {
                    e.state = State::Idle;
                    e.refused = Some(msg.clone());
                    return self.error(format!("plugin.{name}: {msg}"));
                }
                Err(msg) => return self.plugin_failed(i, msg),
            },
            State::Busy => {
                e.state = State::Busy;
                return self.error(format!("{name} is already running"));
            }
            State::Failed(why) => {
                e.state = State::Failed(why);
                return self.error(format!("{name} stopped after a panic (:restart to load it again)"));
            }
        };
        let (doc, cp) = (self.doc.id, self.doc.checkpoint());
        let mut host = PluginHost { ed: self, index: i };
        match guarded(|| f(&mut *plugin, &mut host)) {
            Ok(()) => {
                self.plugins.entries[i].state = State::Live(plugin);
                self.deliver_deferred(i);
            }
            Err(msg) => {
                // Undo a half-made edit, unless the plugin switched files.
                if self.doc.id == doc {
                    self.doc.rollback(cp);
                    self.set_cursor(self.cursor);
                }
                self.plugin_failed(i, msg);
            }
        }
    }

    /// A position from a plugin's line and column, kept inside the text.
    fn plugin_pos(&self, (line, col): (usize, usize)) -> usize {
        let line = line.min(self.last_line());
        self.doc.line_start(line) + col.min(self.doc.line_len(line))
    }

    /// Asks the plugin that claims `keys` where its motion goes.
    pub(crate) fn plugin_motion(&mut self, keys: &str, count: usize) -> Option<crate::ops::Dest> {
        let i = self.plugins.motion_owner(keys)?;
        let mut out = None;
        self.call_plugin(i, |p, h| out = p.motion(keys, count, &*h));
        let j = out?;
        Some(crate::ops::Dest {
            pos: self.plugin_pos(j.to),
            linewise: j.kind == crate::api::JumpKind::Lines,
            inclusive: j.kind == crate::api::JumpKind::Inclusive,
            jump: j.jump,
            keep_col: false,
            to_end: false,
            x: None,
        })
    }

    /// The text a text object covers from `at`: mmte's own, or a plugin's.
    pub(crate) fn select_object(&mut self, at: usize, obj: crate::grammar::Object, count: usize) -> Option<Range> {
        if !obj.plugin {
            return crate::textobj::select(&self.doc, at, obj, count);
        }
        let i = self.plugins.object_owner(obj.kind)?;
        // The plugin sees `at` as the cursor.
        let cursor = std::mem::replace(&mut self.cursor, at);
        let mut out = None;
        self.call_plugin(i, |p, h| out = p.object(obj.kind, obj.inner, count, &*h));
        self.cursor = cursor;
        let span = out?;
        if span.lines {
            let (a, b) = (span.from.0.min(span.to.0), span.from.0.max(span.to.0));
            let b = b.min(self.last_line());
            return Some(Range {
                start: self.doc.line_start(a.min(b)),
                end: self.doc.line_start(b) + self.doc.line_len(b),
                linewise: true,
            });
        }
        let (s, e) = (self.plugin_pos(span.from), self.plugin_pos(span.to));
        Some(Range {
            start: s.min(e),
            end: s.max(e),
            linewise: false,
        })
    }

    fn plugin_failed(&mut self, i: usize, msg: String) {
        let name = self.plugins.entries[i].spec.name;
        self.plugins.entries[i].state = State::Failed(msg.clone());
        let mut text = format!("{name} panicked and was stopped: {msg}");
        if let Some(dir) = &self.plugins.log_dir {
            let log = dir.join(format!("{name}.log"));
            if append_log(&log, &msg).is_ok() {
                text = format!("{text} (see {})", log.display());
            }
        }
        self.error(text);
    }

    /// Runs a plugin's action. Returns false when no enabled plugin has it.
    pub fn plugin_action(&mut self, name: &str) -> bool {
        let Some(i) = self.plugins.action_owner(name) else {
            return false;
        };
        self.call_plugin(i, |p, h| p.action(name, h));
        true
    }

    /// Runs a plugin's ex command. Returns false when no enabled plugin has it.
    pub(crate) fn plugin_command(&mut self, cmd: &Command) -> bool {
        let Some(i) = self.plugins.command_owner(cmd.name) else {
            return false;
        };
        self.call_plugin(i, |p, h| p.command(cmd, h));
        true
    }

    /// The rows of a plugin's page. This starts the plugin, unless it has refused to.
    pub(crate) fn plugin_page(&mut self, name: &str) -> Vec<Row> {
        let Some(i) = self.plugins.enabled(name) else {
            return Vec::new();
        };
        let e = &self.plugins.entries[i];
        if matches!(e.state, State::Idle) && e.refused.is_none() {
            self.call_plugin(i, |_, _| {});
        }
        let e = &self.plugins.entries[i];
        let note = |text: &str| vec![Row::new(crate::api::RowKind::Note, text)];
        match &e.state {
            State::Live(p) => match guarded(|| p.page()) {
                Ok(rows) => rows,
                Err(msg) => {
                    self.plugin_failed(i, msg);
                    Vec::new()
                }
            },
            State::Failed(_) => note("stopped after a panic"),
            _ => note(e.refused.as_deref().unwrap_or("not running")),
        }
    }

    pub(crate) fn plugin_page_key(&mut self, name: &str, row: usize, key: char) {
        if let Some(i) = self.plugins.enabled(name) {
            self.call_plugin(i, |p, h| p.page_key(row, key, h));
        }
    }

    /// The pointer rests on a word of the current file.
    pub(crate) fn plugin_hover(&mut self, line: usize, col: usize) {
        if let Some(i) = self.plugins.wants_hover() {
            self.call_plugin(i, |p, h| p.hover(line, col, h));
        }
    }

    /// Offers a click beside `line` to the plugins that want them.
    pub(crate) fn plugin_gutter_click(&mut self, line: usize) -> bool {
        self.plugins.order.clone().into_iter().any(|i| {
            let e = &self.plugins.entries[i];
            let mut used = false;
            if e.spec.gutter && !matches!(e.state, State::Failed(_)) {
                self.call_plugin(i, |p, h| used = p.gutter_click(line, h));
            }
            used
        })
    }

    /// Sends `ev` to every enabled plugin that lists its kind.
    pub fn plugin_event(&mut self, ev: &Event) {
        let kind = ev.kind();
        for i in 0..self.plugins.entries.len() {
            let e = &self.plugins.entries[i];
            if e.enabled && e.spec.events.contains(&kind) && !matches!(e.state, State::Failed(_)) {
                self.call_plugin(i, |p, h| p.event(ev, h));
            }
        }
    }

    /// Completion belongs to the plugin that started the program, not to all plugins.
    pub(crate) fn plugin_program_finished(&mut self, i: usize, pid: u32, status: i32) {
        // Idle when its settings changed since: the new instance is told.
        let state = self.plugins.entries.get(i).map(|e| &e.state);
        if matches!(state, Some(State::Live(_) | State::Idle)) {
            self.call_plugin(i, |p, h| p.program_finished(pid, status, h));
        }
    }

    /// Sends a picker event to plugin `i`: now, or once its running call returns.
    /// A closed picker of a stopped plugin is dropped quietly; a choice reports it.
    pub(crate) fn plugin_picker_event(&mut self, i: usize, id: u64, msg: PickerMsg) {
        match self.plugins.entries.get(i).map(|e| &e.state) {
            Some(State::Busy) => self.plugins.deferred.push((i, id, msg)),
            Some(State::Live(_)) => self.call_plugin(i, |p, h| p.picker(id, msg.event(), h)),
            Some(State::Failed(_)) if msg != PickerMsg::Closed => {
                self.call_plugin(i, |p, h| p.picker(id, msg.event(), h))
            }
            _ => {}
        }
    }

    fn deliver_deferred(&mut self, i: usize) {
        while let Some(at) = self.plugins.deferred.iter().position(|(j, ..)| *j == i) {
            let (_, id, msg) = self.plugins.deferred.remove(at);
            self.plugin_picker_event(i, id, msg);
        }
    }

    /// Hands a value sent from another thread to its plugin.
    pub fn plugin_message(&mut self, i: usize, msg: Box<dyn Any + Send>) {
        if matches!(self.plugins.entries.get(i).map(|e| &e.state), Some(State::Live(_))) {
            self.call_plugin(i, |p, h| p.message(msg, h));
        }
    }

    /// Sends the events for what a batch of keys changed: a new file, the text,
    /// the cursor, the mode. The main loop calls it once per batch.
    pub fn plugin_tick(&mut self) {
        let now = Seen {
            doc: self.doc.id,
            version: self.doc.version,
            cursor: self.cursor,
            mode: api_mode(&self.mode),
        };
        let Some(before) = self.plugins.seen.replace(now.clone()) else {
            if self.plugins.listens(EventKind::Open) {
                let path = self.doc.path.clone();
                self.plugin_event(&Event::Open { path: path.as_deref() });
            }
            return;
        };
        if before.doc != now.doc {
            if self.plugins.listens(EventKind::Open) {
                let path = self.doc.path.clone();
                self.plugin_event(&Event::Open { path: path.as_deref() });
            }
        } else if before.version != now.version && self.plugins.listens(EventKind::TextChanged) {
            self.plugin_event(&Event::TextChanged);
        }
        if before.cursor != now.cursor && self.plugins.listens(EventKind::CursorMoved) {
            self.plugin_event(&Event::CursorMoved);
        }
        if before.mode != now.mode && self.plugins.listens(EventKind::ModeChanged) {
            self.plugin_event(&Event::ModeChanged {
                from: before.mode,
                to: now.mode,
            });
        }
        // What the plugins themselves changed counts as seen.
        self.plugins.seen = Some(Seen {
            doc: self.doc.id,
            version: self.doc.version,
            cursor: self.cursor,
            mode: api_mode(&self.mode),
        });
    }

    /// Sends a write event for the current file, when a plugin listens for it.
    pub(crate) fn plugin_write_event(&mut self, before: bool) {
        let kind = if before {
            EventKind::BeforeWrite
        } else {
            EventKind::Write
        };
        self.git_view.stale |= !before;
        if !self.plugins.listens(kind) {
            return;
        }
        let Some(path) = self.doc.path.clone() else { return };
        let ev = if before {
            Event::BeforeWrite { path: &path }
        } else {
            Event::Write { path: &path }
        };
        self.plugin_event(&ev);
    }

    /// Asks each live plugin for its statusline text.
    pub fn refresh_plugin_status(&mut self) {
        let mut out = Vec::new();
        for i in 0..self.plugins.entries.len() {
            if !matches!(self.plugins.entries[i].state, State::Live(_)) {
                continue;
            }
            let State::Live(plugin) = std::mem::replace(&mut self.plugins.entries[i].state, State::Busy) else {
                unreachable!()
            };
            let host = PluginHost { ed: self, index: i };
            match guarded(|| plugin.status(&host)) {
                Ok(s) => {
                    out.extend(s.filter(|s| !s.is_empty()));
                    self.plugins.entries[i].state = State::Live(plugin);
                }
                Err(msg) => self.plugin_failed(i, msg),
            }
        }
        self.plugins.status = out;
    }
}

fn append_log(path: &Path, msg: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        crate::fsutil::private_dir(dir)?;
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    writeln!(f, "[{secs}] panicked: {msg}")
}
