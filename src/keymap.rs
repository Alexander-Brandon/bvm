//! Key bindings from config.toml: key sequences mapped to actions, per mode.
//!
//! ```toml
//! [keys]
//! leader = "space"
//!
//! [keys.normal]
//! "<leader>ed" = "lsp.definition"           # a named action
//! "<leader>w" = ":w"                        # an ex command
//! "Q" = { keys = "gqap" }                   # keys, not remapped again
//! "<leader>r" = ":terminal make run"        # a program, in the terminal pane
//! "<leader>m" = { run = "make", in = "background" }
//! "<leader>t" = { do = "filetree.toggle", name = "File tree" }  # named for the keymap helper
//! "<leader>e" = { name = "LSP" }            # names the group of <leader>e bindings
//! ```
//!
//! `name` works on any table form; the keymap helper shows it in place of the action.
//!
//! Bindings are checked only at the start of a command, so `d` then a bound key
//! is still a plain operator and motion. A sequence that is both a binding and
//! the start of a longer one waits 'timeoutlen' for the next key.

use crate::chord::Chord;
use crate::keys;
use crate::shell::Pane;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Keys fed to the editor as if typed, without applying bindings again.
    Keys(String),
    /// An ex command, without the `:`.
    Ex(String),
    Named(&'static str),
    /// A shell command, run in the background in mmte's folder. `:terminal` runs one
    /// that is to be seen.
    Run(String),
}

/// What a named action does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Builtin {
    Ex(&'static str),
    ReloadConfig,
    /// Language server and diagnostic actions (see [`crate::ide`]).
    Ide,
    /// Moving between windows (see [`crate::windows`]).
    Window,
    /// Changing their sizes.
    Resize,
    /// The file tree and `:Explore` (see [`crate::explorer`]).
    FileTree,
    /// Shows the file on the tab at this place, from 1 (see [`crate::buffers`]).
    Tab(usize),
    /// Goes to the agent's tab at this place, from 1 (see [`crate::agents`]).
    AgentTab(usize),
    /// More cursors (see `cursors.rs`).
    Cursor,
    /// Copy, cut and paste with the system clipboard.
    Clipboard,
    /// The control panel's search (see [`crate::search`]).
    Search,
    /// Its plugins page (see [`crate::plugin_view`]).
    Plugins,
    /// Its theme page (see [`crate::theme_view`]).
    Theme,
    /// Its sessions page (see [`crate::session_view`]).
    Sessions,
    /// Its Git page (see [`crate::git_view`]).
    Git,
    /// The file beside its last commit (see [`crate::diff`]).
    Diff,
    /// The terminal and the agent (see [`crate::shell`]).
    Pane,
    /// Pickers for files, open files and text (see [`crate::finder`]).
    Find,
    /// Selecting by syntax (see [`crate::grow`]).
    Grow,
    /// The dock's views as a picker (see [`crate::panel`]).
    DockPick,
}

pub const ACTIONS: &[(&str, Builtin)] = &[
    ("file.write", Builtin::Ex("w")),
    ("file.write_quit", Builtin::Ex("wq")),
    ("editor.quit", Builtin::Ex("q")),
    ("editor.force_quit", Builtin::Ex("q!")),
    ("search.clear", Builtin::Ex("noh")),
    ("search.toggle", Builtin::Search),
    ("plugins.toggle", Builtin::Plugins),
    ("theme.toggle", Builtin::Theme),
    ("theme.pick", Builtin::Theme),
    ("theme.copy", Builtin::Theme),
    ("theme.save", Builtin::Theme),
    ("sessions.toggle", Builtin::Sessions),
    ("git.toggle", Builtin::Git),
    ("diff.toggle", Builtin::Diff),
    ("diff.next", Builtin::Diff),
    ("diff.prev", Builtin::Diff),
    ("diff.put_back", Builtin::Diff),
    ("diff.stage", Builtin::Diff),
    ("terminal.toggle", Builtin::Pane),
    ("terminal.taller", Builtin::Pane),
    ("terminal.shorter", Builtin::Pane),
    ("agent.toggle", Builtin::Pane),
    ("agent.next_tab", Builtin::Pane),
    ("agent.prev_tab", Builtin::Pane),
    ("agent.new_tab", Builtin::Pane),
    ("agent.1", Builtin::AgentTab(1)),
    ("agent.2", Builtin::AgentTab(2)),
    ("agent.3", Builtin::AgentTab(3)),
    ("agent.4", Builtin::AgentTab(4)),
    ("agent.5", Builtin::AgentTab(5)),
    ("agent.6", Builtin::AgentTab(6)),
    ("agent.7", Builtin::AgentTab(7)),
    ("agent.8", Builtin::AgentTab(8)),
    ("agent.9", Builtin::AgentTab(9)),
    ("agent.close_tab", Builtin::Pane),
    ("agent.split", Builtin::Pane),
    ("agent.wider", Builtin::Pane),
    ("agent.narrower", Builtin::Pane),
    ("agent.line_left", Builtin::Pane),
    ("agent.line_right", Builtin::Pane),
    ("pane.bigger", Builtin::Pane),
    ("pane.smaller", Builtin::Pane),
    ("pane.leave", Builtin::Pane),
    ("search.next_result", Builtin::Search),
    ("search.prev_result", Builtin::Search),
    ("line.move_down", Builtin::Ex("m +1")),
    ("line.move_up", Builtin::Ex("m -2")),
    ("config.reload", Builtin::ReloadConfig),
    ("find.files", Builtin::Find),
    ("find.buffers", Builtin::Find),
    ("find.grep", Builtin::Find),
    ("find.places", Builtin::Find),
    ("buffer.list", Builtin::Ex("ls")),
    ("buffer.next", Builtin::Ex("bn")),
    ("buffer.prev", Builtin::Ex("bp")),
    ("buffer.delete", Builtin::Ex("bd")),
    ("buffer.1", Builtin::Tab(1)),
    ("buffer.2", Builtin::Tab(2)),
    ("buffer.3", Builtin::Tab(3)),
    ("buffer.4", Builtin::Tab(4)),
    ("buffer.5", Builtin::Tab(5)),
    ("buffer.6", Builtin::Tab(6)),
    ("buffer.7", Builtin::Tab(7)),
    ("buffer.8", Builtin::Tab(8)),
    ("buffer.9", Builtin::Tab(9)),
    ("lsp.definition", Builtin::Ide),
    ("lsp.definition_beside", Builtin::Ide),
    ("lsp.declaration", Builtin::Ide),
    ("lsp.type_definition", Builtin::Ide),
    ("lsp.implementation", Builtin::Ide),
    ("lsp.hover", Builtin::Ide),
    ("lsp.references", Builtin::Ide),
    ("lsp.symbols", Builtin::Ide),
    ("lsp.project_symbols", Builtin::Ide),
    ("lsp.rename", Builtin::Ide),
    ("lsp.code_action", Builtin::Ide),
    ("lsp.signature_help", Builtin::Ide),
    ("lsp.format", Builtin::Ide),
    ("diagnostic.next", Builtin::Ide),
    ("diagnostic.prev", Builtin::Ide),
    ("diagnostic.float", Builtin::Ide),
    ("diagnostic.list", Builtin::Ide),
    ("select.grow", Builtin::Grow),
    ("select.shrink", Builtin::Grow),
    ("cursor.next_match", Builtin::Cursor),
    ("cursor.all_matches", Builtin::Cursor),
    ("cursor.lines", Builtin::Cursor),
    ("cursor.up", Builtin::Cursor),
    ("cursor.down", Builtin::Cursor),
    ("cursor.next", Builtin::Cursor),
    ("cursor.prev", Builtin::Cursor),
    ("cursor.remove", Builtin::Cursor),
    ("cursor.undo", Builtin::Cursor),
    ("cursor.done", Builtin::Cursor),
    ("cursor.clear", Builtin::Cursor),
    ("clipboard.copy", Builtin::Clipboard),
    ("clipboard.cut", Builtin::Clipboard),
    ("clipboard.paste", Builtin::Clipboard),
    ("wrap.toggle", Builtin::Ex("set wrap!")),
    ("dock.toggle", Builtin::Ex("set dock!")),
    ("dock.pick", Builtin::DockPick),
    ("filetree.toggle", Builtin::FileTree),
    ("filetree.focus", Builtin::FileTree),
    ("window.left", Builtin::Window),
    ("window.right", Builtin::Window),
    ("window.up", Builtin::Window),
    ("window.down", Builtin::Window),
    ("window.split_right", Builtin::Ex("vsplit")),
    ("window.split_below", Builtin::Ex("split")),
    ("window.resize", Builtin::Resize),
    ("window.resize_left", Builtin::Resize),
    ("window.resize_right", Builtin::Resize),
    ("window.resize_up", Builtin::Resize),
    ("window.resize_down", Builtin::Resize),
    ("window.equal", Builtin::Resize),
    ("window.close", Builtin::Ex("close")),
    ("window.only", Builtin::Ex("only")),
];

pub fn builtin(name: &str) -> Option<Builtin> {
    ACTIONS.iter().find(|(n, _)| *n == name).map(|(_, b)| *b)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapMode {
    Normal,
    Visual,
    Insert,
    /// The mouse style, which has only one.
    Mouse,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    /// Encoded keys (see [`keys`]), leader already substituted.
    pub keys: String,
    pub action: Action,
    /// What the keymap helper shows for it, from `name = "..."`.
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Keymap {
    /// The `<leader>` key, when the config names one.
    pub leader: Option<char>,
    /// Names for groups of bindings (`"<leader>e" = { name = "LSP" }`): the
    /// mode, the keys that start the group, and the name.
    pub groups: Vec<(MapMode, String, String)>,
    pub normal: Vec<Binding>,
    pub visual: Vec<Binding>,
    pub insert: Vec<Binding>,
    pub mouse: Vec<Binding>,
    /// `[keys.global]`: keys that work everywhere, the terminal and agent panes
    /// included.
    pub global: ChordMap,
    /// `[keys.panes]`: keys that work in those two only, and come first there.
    pub panes: ChordMap,
    /// `[keys.agent]`: keys that work in the agent pane only, before those.
    pub agent: ChordMap,
}

/// Single keys of one section. `None` is `"none"`: a built-in key turned off.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChordMap(Vec<(Chord, Option<Action>)>);

/// What `[keys.global]`, `[keys.panes]` and `[keys.agent]` have without a config.
pub const GLOBAL_KEYS: &[(&str, &str)] = &[
    ("<M-z>", "wrap.toggle"),
    ("<Cmd-j>", "terminal.toggle"),
    ("<Cmd-M-b>", "agent.toggle"),
    ("<Cmd-M-.>", "agent.next_tab"),
    ("<Cmd-M-,>", "agent.prev_tab"),
    ("<Cmd-M-n>", "agent.new_tab"),
    ("<Cmd-M-bslash>", "agent.split"),
    ("<Cmd-S-k>", "pane.bigger"),
    ("<Cmd-S-j>", "pane.smaller"),
    ("<Cmd-S-h>", "agent.line_left"),
    ("<Cmd-S-l>", "agent.line_right"),
    ("<Cmd-M-Up>", "cursor.up"),
    ("<Cmd-M-Down>", "cursor.down"),
];
pub const PANE_KEYS: &[(&str, &str)] = &[
    ("<Cmd-Up>", "pane.leave"),
    ("<Cmd-Left>", "window.left"),
    ("<Cmd-Right>", "window.right"),
];
pub const AGENT_KEYS: &[(&str, &str)] = &[
    ("<Cmd-M-h>", "agent.prev_tab"),
    ("<Cmd-M-l>", "agent.next_tab"),
    ("<Cmd-M-1>", "agent.1"),
    ("<Cmd-M-2>", "agent.2"),
    ("<Cmd-M-3>", "agent.3"),
    ("<Cmd-M-4>", "agent.4"),
    ("<Cmd-M-5>", "agent.5"),
    ("<Cmd-M-6>", "agent.6"),
    ("<Cmd-M-7>", "agent.7"),
    ("<Cmd-M-8>", "agent.8"),
    ("<Cmd-M-9>", "agent.9"),
];

impl ChordMap {
    /// What a key does: the config's word on it, else the built-in one, unless
    /// the config has that action on another key. The inner `None` is `"none"`.
    fn get(&self, built_in: &[(&str, &'static str)], chord: Chord) -> Option<Option<Action>> {
        if let Some((_, action)) = self.0.iter().find(|(c, _)| *c == chord) {
            return Some(action.clone());
        }
        let (_, name) = built_in.iter().find(|(k, _)| Chord::parse(k) == Ok(chord))?;
        let action = Some(Action::Named(name));
        (!self.0.iter().any(|(_, a)| *a == action)).then_some(action)
    }

    fn read(&mut self, section: &str, t: &toml::Table, plugin_actions: &[&'static str], errors: &mut Vec<String>) {
        for (key, v) in t {
            let none = v.as_str() == Some("none");
            let read = Chord::parse(key).and_then(|chord| {
                let action = match none {
                    true => None,
                    false => parse_action(v, plugin_actions)?.0,
                };
                match action {
                    Some(Action::Keys(_)) => Err("keys can't be used here; use do".to_string()),
                    None if !none => Err("nothing to do".into()),
                    action => Ok((chord, action)),
                }
            });
            match read {
                Ok(binding) => self.0.push(binding),
                Err(e) => errors.push(format!("keys.{section}.{key:?}: {e}")),
            }
        }
    }
}

pub enum Lookup<'a> {
    None,
    /// The keys start one or more bindings.
    Prefix,
    /// A binding; `true` when longer bindings also start with these keys.
    Exact(&'a Action, bool),
}

impl Keymap {
    pub fn for_mode(&self, mode: MapMode) -> &[Binding] {
        match mode {
            MapMode::Normal => &self.normal,
            MapMode::Visual => &self.visual,
            MapMode::Insert => &self.insert,
            MapMode::Mouse => &self.mouse,
        }
    }

    /// Bindings that continue `typed`, one per next key: the action when that key
    /// ends a binding, else the actions of the longer bindings it starts.
    pub fn continuations(&self, mode: MapMode, typed: &str) -> Vec<(char, Vec<&Binding>, bool)> {
        let mut out: Vec<(char, Vec<&Binding>, bool)> = Vec::new();
        for b in self.for_mode(mode) {
            let Some(rest) = b.keys.strip_prefix(typed) else {
                continue;
            };
            let mut chars = rest.chars();
            let Some(next) = chars.next() else { continue };
            let group = chars.next().is_some();
            match out.iter_mut().find(|(c, _, _)| *c == next) {
                Some(entry) => {
                    entry.1.push(b);
                    entry.2 |= group;
                }
                None => out.push((next, vec![b], group)),
            }
        }
        out.sort_by_key(|(c, _, _)| (c.to_ascii_lowercase(), *c));
        out
    }

    /// What a key of `[keys.global]` does, or in a pane one of `[keys.panes]` or
    /// `[keys.agent]`. The inner `None` is a key that is turned off.
    pub fn chord(&self, chord: Chord, pane: Option<Pane>) -> Option<Option<Action>> {
        let agent = (pane == Some(Pane::Agent)).then(|| self.agent.get(AGENT_KEYS, chord));
        let panes = || pane.and_then(|_| self.panes.get(PANE_KEYS, chord));
        agent
            .flatten()
            .or_else(panes)
            .or_else(|| self.global.get(GLOBAL_KEYS, chord))
    }

    pub fn lookup(&self, mode: MapMode, typed: &str) -> Lookup<'_> {
        let mut exact = None;
        let mut longer = false;
        for b in self.for_mode(mode) {
            if b.keys == typed {
                exact = Some(&b.action);
            } else if b.keys.starts_with(typed) {
                longer = true;
            }
        }
        match (exact, longer) {
            (Some(a), l) => Lookup::Exact(a, l),
            (None, true) => Lookup::Prefix,
            (None, false) => Lookup::None,
        }
    }

    /// Reads `[keys]` from config.toml. Bad entries are skipped and reported.
    pub fn parse(t: &toml::Table, errors: &mut Vec<String>) -> Keymap {
        Keymap::parse_with(t, &[], errors)
    }

    /// [`Keymap::parse`], also accepting the actions of enabled plugins.
    pub fn parse_with(t: &toml::Table, plugin_actions: &[&'static str], errors: &mut Vec<String>) -> Keymap {
        let mut map = Keymap::default();
        let mut leader = '\\';
        let leader_in = |t: &toml::Table| t.get("leader").and_then(|v| v.as_str()).map(str::to_string);
        // `leader` may sit in [keys] or, as in the plan's example, in [keys.normal].
        let normal = t.get("normal").and_then(|v| v.as_table());
        if let Some(l) = leader_in(t).or_else(|| normal.and_then(leader_in)) {
            match parse_leader(&l) {
                Some(c) => {
                    leader = c;
                    map.leader = Some(c);
                }
                None => errors.push(format!("keys.leader: {l:?} is not one key")),
            }
        }
        for (section, v) in t {
            let mode = match section.as_str() {
                "leader" => continue,
                "global" | "panes" | "agent" => {
                    let map = match section.as_str() {
                        "global" => &mut map.global,
                        "panes" => &mut map.panes,
                        _ => &mut map.agent,
                    };
                    match v.as_table() {
                        Some(t) => map.read(section, t, plugin_actions, errors),
                        None => errors.push(format!("keys.{section} must be a table")),
                    }
                    continue;
                }
                "normal" => MapMode::Normal,
                "visual" => MapMode::Visual,
                "insert" => MapMode::Insert,
                "mouse" => MapMode::Mouse,
                other => {
                    errors.push(format!(
                        "keys.{other}: sections are normal, visual, insert, mouse, global, panes and agent"
                    ));
                    continue;
                }
            };
            let Some(entries) = v.as_table() else {
                errors.push(format!("keys.{section} must be a table"));
                continue;
            };
            for (lhs, rhs) in entries {
                if lhs == "leader" {
                    continue;
                }
                let small = lhs.to_ascii_lowercase();
                if small.contains("<cmd-") || small.contains("<d-") {
                    errors.push(format!("keys.{section}.{lhs:?}: keys with Cmd go in [keys.global]"));
                    continue;
                }
                let keys = keys::parse(
                    &lhs.replace("<leader>", &leader.to_string())
                        .replace("<Leader>", &leader.to_string()),
                );
                let keys = if mode == MapMode::Mouse { with_alt(&keys) } else { keys };
                if keys.is_empty() {
                    errors.push(format!("keys.{section}: empty key sequence"));
                    continue;
                }
                match parse_action(rhs, plugin_actions) {
                    Ok((None, Some(name))) => map.groups.push((mode, keys, name)),
                    Ok((None, None)) => errors.push(format!("keys.{section}.{lhs:?}: nothing to do")),
                    Ok((Some(action), name)) => {
                        let list = match mode {
                            MapMode::Normal => &mut map.normal,
                            MapMode::Visual => &mut map.visual,
                            MapMode::Insert => &mut map.insert,
                            MapMode::Mouse => &mut map.mouse,
                        };
                        list.push(Binding { keys, action, name });
                    }
                    Err(e) => errors.push(format!("keys.{section}.{lhs:?}: {e}")),
                }
            }
        }
        map
    }
}

/// `<M-x>` parses as Esc then x, which is one key in the mouse style.
fn with_alt(keys: &str) -> String {
    let mut out = String::new();
    let mut chars = keys.chars().peekable();
    while let Some(c) = chars.next() {
        let alt = chars.peek().filter(|_| c == keys::ESC).and_then(|k| keys::alt(*k));
        out.push(alt.unwrap_or(c));
        if alt.is_some() {
            chars.next();
        }
    }
    out
}

fn parse_leader(s: &str) -> Option<char> {
    let k = match s.to_ascii_lowercase().as_str() {
        "space" => " ".to_string(),
        _ => keys::parse(s),
    };
    let mut chars = k.chars();
    let c = chars.next()?;
    chars.next().is_none().then_some(c)
}

/// An action, and the name the keymap helper shows. A table with only `name`
/// names a group and has no action.
fn parse_action(v: &toml::Value, plugin_actions: &[&'static str]) -> Result<(Option<Action>, Option<String>), String> {
    if let Some(s) = v.as_str() {
        return named_or_ex(s, plugin_actions).map(|a| (Some(a), None));
    }
    let t = v.as_table().ok_or("expected an action name or a table")?;
    if let Some(bad) = t
        .keys()
        .find(|k| !matches!(k.as_str(), "do" | "keys" | "run" | "in" | "name"))
    {
        return Err(format!("unknown field {bad:?} (fields are do, keys, run, in and name)"));
    }
    let name = match t.get("name") {
        Some(n) => Some(n.as_str().ok_or("name must be a string")?.to_string()),
        None => None,
    };
    let actions = ["do", "keys", "run"].iter().filter(|k| t.contains_key(**k)).count();
    if actions > 1 {
        return Err("use one of do, keys and run".into());
    }
    if let Some(d) = t.get("do") {
        let d = d.as_str().ok_or("do must be a string")?;
        return Ok((Some(named_or_ex(d, plugin_actions)?), name));
    }
    if actions == 0 {
        return match name {
            Some(n) => Ok((None, Some(n))),
            None => Err("a table needs do, keys or run, or a name for a group".into()),
        };
    }
    table_action(t).map(|a| (Some(a), name))
}

/// `"lsp.definition"` or `":w"`.
fn named_or_ex(s: &str, plugin_actions: &[&'static str]) -> Result<Action, String> {
    if let Some(cmd) = s.strip_prefix(':') {
        return Ok(Action::Ex(cmd.to_string()));
    }
    let name = ACTIONS
        .iter()
        .map(|(n, _)| *n)
        .chain(plugin_actions.iter().copied())
        .find(|n| *n == s)
        .ok_or_else(|| format!("no action called {s:?} (use \":cmd\" for an ex command or {{ keys = \"...\" }})"))?;
    Ok(Action::Named(name))
}

fn table_action(t: &toml::Table) -> Result<Action, String> {
    if let Some(k) = t.get("keys") {
        let k = k.as_str().ok_or("keys must be a string")?;
        return Ok(Action::Keys(keys::parse(k)));
    }
    if let Some(r) = t.get("run") {
        let command = r.as_str().ok_or("run must be a string")?.to_string();
        return match t.get("in").map(|v| v.as_str()) {
            Some(Some("background")) => Ok(Action::Run(command)),
            None | Some(Some("popup")) => Err(format!("use do = \":terminal {command}\"")),
            _ => Err("in must be \"background\"".into()),
        };
    }
    Err("a table needs do, keys or run".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_lookup() {
        let t: toml::Table = r#"
            [normal]
            leader = "space"
            "<leader>ed" = "lsp.definition"
            "<leader>e" = ":noh"
            "<C-PageDown>" = "line.move_down"
            "<leader>gg" = { run = "make test", in = "background" }
            Q = { keys = "gqap" }
            [insert]
            jk = { keys = "<Esc>" }
        "#
        .parse()
        .unwrap();
        let mut errors = Vec::new();
        let m = Keymap::parse(&t, &mut errors);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(matches!(m.lookup(MapMode::Normal, " "), Lookup::Prefix));
        assert!(matches!(m.lookup(MapMode::Normal, " e"), Lookup::Exact(Action::Ex(c), true) if c == "noh"));
        assert!(matches!(
            m.lookup(MapMode::Normal, " ed"),
            Lookup::Exact(Action::Named("lsp.definition"), false)
        ));
        assert!(matches!(m.lookup(MapMode::Normal, "x"), Lookup::None));
        assert!(matches!(
            m.lookup(MapMode::Normal, &keys::parse("<C-PageDown>")),
            Lookup::Exact(..)
        ));
        assert!(matches!(m.lookup(MapMode::Insert, "j"), Lookup::Prefix));
        assert!(matches!(m.lookup(MapMode::Insert, "jk"), Lookup::Exact(Action::Keys(k), false) if k == "\x1b"));

        let bad: toml::Table = "[normal]\nx = \"no.such\"\ny = 3\n[other]\n".parse().unwrap();
        let mut errors = Vec::new();
        Keymap::parse(&bad, &mut errors);
        assert_eq!(errors.len(), 3, "{errors:?}");
    }
}
