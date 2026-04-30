//! Debugging in mmte: breakpoints, starting a program, stepping through it and
//! looking at its variables. A debug adapter ([`adapter`]) does the work; this keeps
//! track of the session and shows it.
//!
//! Nothing starts by itself, and what is started comes only from config.toml or the
//! command line, never from the project.
//!
//! The lines of breakpoints are those of their signs, which mmte moves with edits.

pub mod adapter;

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use self::adapter::{Adapter, Incoming};
use crate::api::{
    Command, EventKind, Highlight, Host, Mode, Page, Plugin, PluginSpec, PopupText, Program, Row, RowKind, Sign, toml,
};
use serde_json::{Map, Value, json};

pub static PLUGIN: PluginSpec = PluginSpec {
    name: "debug",
    about: "Runs a program step by step, through a debug adapter",
    actions: &[
        "debug.continue",
        "debug.breakpoint",
        "debug.over",
        "debug.into",
        "debug.out",
        "debug.pause",
        "debug.stop",
        "debug.variables",
        "debug.where",
        "debug.output",
        "debug.page",
        "debug.value",
    ],
    commands: &[
        "Debug",
        "DebugBreak",
        "DebugOver",
        "DebugInto",
        "DebugOut",
        "DebugPause",
        "DebugStop",
        "DebugVars",
        "DebugWhere",
        "DebugOutput",
        "DebugPage",
        "DebugValue",
    ],
    events: &[EventKind::Open, EventKind::TextChanged, EventKind::ConfigReloaded],
    new,
    page: Some(Page {
        icon: "D",
        name: "Debugger",
    }),
    gutter: true,
    ..PluginSpec::NONE
};

const BREAKPOINT: &str = "●";
/// One that stops only when its condition is true.
const CONDITIONAL: &str = "◆";
/// A breakpoint the program has no code for.
const NOWHERE: &str = "○";
const ARROW: &str = "▶";
/// How much of what the program prints is kept.
const MAX_OUTPUT: usize = 256 * 1024;
/// Variables shown at once, and parts of each.
const MAX_VARS: usize = 100;
const MAX_PARTS: usize = 20;

/// The `[plugin.debug]` table.
#[derive(Default)]
struct Config {
    /// The adapter's command and its arguments.
    adapter: Vec<String>,
    /// What `:Debug` starts when nothing else is named, and with what.
    program: Option<String>,
    args: Vec<String>,
    /// More for the adapter's `launch` request, as it wants it.
    launch: Map<String, Value>,
}

fn new(cfg: &toml::Table) -> Result<Box<dyn Plugin>, String> {
    let strings = |key: &str, v: &toml::Value| -> Result<Vec<String>, String> {
        let list = v.as_array().map(Vec::as_slice).unwrap_or(std::slice::from_ref(v));
        let texts = list.iter().map(|s| s.as_str().map(str::to_string));
        texts
            .collect::<Option<_>>()
            .ok_or_else(|| format!("{key} must be text, or a list of texts"))
    };
    let mut config = Config::default();
    for (key, v) in cfg {
        match key.as_str() {
            "adapter" => config.adapter = strings(key, v)?,
            "program" => config.program = Some(v.as_str().ok_or("program must be text")?.to_string()),
            "args" => config.args = strings(key, v)?,
            "launch" => match to_json(v) {
                Value::Object(o) => config.launch = o,
                _ => return Err("launch must be a table".into()),
            },
            _ => return Err(format!("unknown key {key:?}")),
        }
    }
    Ok(Box::new(Debug {
        config,
        ..Debug::default()
    }))
}

fn to_json(v: &toml::Value) -> Value {
    match v {
        toml::Value::String(s) => json!(s),
        toml::Value::Integer(n) => json!(n),
        toml::Value::Float(n) => json!(n),
        toml::Value::Boolean(b) => json!(b),
        toml::Value::Datetime(d) => json!(d.to_string()),
        toml::Value::Array(a) => a.iter().map(to_json).collect(),
        toml::Value::Table(t) => Value::Object(t.iter().map(|(k, v)| (k.clone(), to_json(v))).collect()),
    }
}

/// The words of a command line; quotes keep one with spaces together.
fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in text.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_whitespace() => out.extend(word.take()),
            _ => word.get_or_insert_default().push(c),
        }
    }
    out.extend(word);
    out
}

fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Breakpoint {
    /// The tag of its sign, which finds it again when that has moved.
    id: u64,
    line: usize,
    condition: Option<String>,
    /// The program has no code there.
    nowhere: bool,
}

impl Breakpoint {
    fn new(line: usize, condition: Option<String>) -> Breakpoint {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Breakpoint {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            line,
            condition,
            nowhere: false,
        }
    }

    fn sign(&self) -> &'static str {
        match &self.condition {
            _ if self.nowhere => NOWHERE,
            Some(_) => CONDITIONAL,
            None => BREAKPOINT,
        }
    }
}

/// Where the program stopped.
#[derive(Debug, Clone, Default)]
struct Stop {
    thread: i64,
    /// `breakpoint`, `step`, or what went wrong.
    why: String,
    /// The innermost function with source to show, or the innermost of all.
    frame: Option<i64>,
    function: String,
    place: Option<(PathBuf, usize)>,
}

/// A function the program is in.
struct Frame {
    id: Option<i64>,
    function: String,
    place: Option<(PathBuf, usize)>,
}

impl Frame {
    fn new(f: &Value) -> Frame {
        // Libraries often come without their source.
        let place = || {
            let path = Path::new(f["source"]["path"].as_str()?).canonicalize().ok()?;
            let line = f["line"].as_u64().filter(|l| *l > 0)?;
            Some((path, line as usize - 1))
        };
        Frame {
            id: f["id"].as_i64(),
            function: f["name"].as_str().unwrap_or("?").to_string(),
            place: place(),
        }
    }
}

/// A variable on the page, or a part of the one above it that is less deep.
struct Node {
    id: u64,
    text: String,
    depth: usize,
    /// The names down to it, by which it stays open from one stop to the next.
    path: String,
    /// The adapter's number for its parts; 0 without any.
    inside: i64,
}

/// What Enter on a row of the page is about.
enum Target {
    Nothing,
    Frame(usize),
    Variable(u64),
    Breakpoint(PathBuf, usize),
}

enum State {
    Starting,
    Running,
    Stopped(Stop),
    /// Asked to end.
    Ending,
}

/// What a request was for.
enum Want {
    Launch,
    /// The lines sent for a file.
    Breakpoints(PathBuf, Vec<usize>),
    /// Going on from here.
    Resume(Stop),
    Threads,
    Frames,
    Scopes,
    Variables,
    /// The parts of a variable, by its place in [`Session::vars`].
    Parts(usize),
    /// The same for the page: all, or the parts of a [`Node`].
    PageScopes,
    PageVariables(Option<u64>),
    /// What an expression is, for the pointer resting on it or else for a popup.
    Value {
        expression: String,
        hover: bool,
    },
    /// The parts of that, to go under this text.
    ValueParts {
        text: String,
        hover: bool,
    },
}

struct Variable {
    text: String,
    parts: Vec<String>,
}

struct Session {
    adapter: Adapter,
    /// The program's name.
    name: String,
    state: State,
    /// Breakpoints were sent: changes to them are sent too.
    configured: bool,
    want: HashMap<i64, Want>,
    /// The adapter's numbers for breakpoints.
    ids: HashMap<i64, (PathBuf, usize)>,
    vars: Vec<Variable>,
    /// The functions the program is in, innermost first: the one that is shown, and
    /// the one that was when it stopped.
    frames: Vec<Frame>,
    frame: usize,
    first: usize,
    /// The variables on the page, each before its parts.
    nodes: Vec<Node>,
    next_node: u64,
    /// The paths of variables whose parts are shown.
    open: BTreeSet<String>,
    /// Running, but only for one step: the page stays as it is for that moment.
    stepping: bool,
    /// The program has the terminal pane, and prints there.
    terminal: bool,
    exit_code: Option<i64>,
}

impl Session {
    fn ask(&mut self, command: &str, arguments: Value, want: Want) {
        let seq = self.adapter.request(command, arguments);
        self.want.insert(seq, want);
    }

    fn end(&mut self) {
        self.state = State::Ending;
        self.want.clear();
        self.adapter.stop();
    }

    /// Drops questions about where the program was.
    fn moved_on(&mut self) {
        self.want.retain(|_, w| {
            !matches!(
                w,
                Want::Frames
                    | Want::Scopes
                    | Want::Variables
                    | Want::Parts(_)
                    | Want::PageScopes
                    | Want::PageVariables(_)
                    | Want::Value { .. }
                    | Want::ValueParts { .. }
                    | Want::Resume(_)
            )
        });
    }

    fn waits_for_variables(&self) -> bool {
        let part = |w: &Want| matches!(w, Want::Scopes | Want::Variables | Want::Parts(_));
        self.want.values().any(part)
    }

    /// Shows the function at `i` in the call stack, and asks for its variables.
    fn choose(&mut self, i: usize) {
        let (State::Stopped(stop), Some(f)) = (&mut self.state, self.frames.get(i)) else {
            return;
        };
        stop.frame = f.id;
        stop.function = f.function.clone();
        stop.place = f.place.clone();
        self.frame = i;
        self.want
            .retain(|_, w| !matches!(w, Want::PageScopes | Want::PageVariables(_)));
        match f.id {
            Some(id) => self.ask("scopes", json!({ "frameId": id }), Want::PageScopes),
            None => self.nodes.clear(),
        }
    }

    fn ask_inside(&mut self, inside: i64, of: Option<u64>) {
        let args = json!({ "variablesReference": inside });
        self.ask("variables", args, Want::PageVariables(of));
    }

    /// Puts variables on the page, at the end or under the one they are parts of, and
    /// asks for the parts of those that were open before.
    fn add_nodes(&mut self, of: Option<u64>, all: &[Value]) {
        let (mut at, mut depth, mut path) = (self.nodes.len(), 0, String::new());
        if let Some(id) = of {
            let Some(i) = self.nodes.iter().position(|n| n.id == id) else {
                return;
            };
            (at, depth, path) = (i + 1, self.nodes[i].depth + 1, self.nodes[i].path.clone());
        }
        let mut new = Vec::new();
        for v in all.iter().take(MAX_VARS) {
            self.next_node += 1;
            new.push(Node {
                id: self.next_node,
                text: variable_text(v),
                depth,
                path: format!("{path}\n{}", v["name"].as_str().unwrap_or_default()),
                inside: v["variablesReference"].as_i64().unwrap_or(0),
            });
        }
        if all.len() > MAX_VARS {
            self.next_node += 1;
            new.push(Node {
                id: self.next_node,
                text: format!("... and {} more", all.len() - MAX_VARS),
                depth,
                path: String::new(),
                inside: 0,
            });
        }
        let open: Vec<(i64, u64)> = new
            .iter()
            .filter(|n| n.inside > 0 && self.open.contains(&n.path))
            .map(|n| (n.inside, n.id))
            .collect();
        self.nodes.splice(at..at, new);
        for (inside, id) in open {
            self.ask_inside(inside, Some(id));
        }
    }

    /// Shows a variable's parts, or hides them.
    fn toggle_node(&mut self, id: u64) {
        let Some(i) = self.nodes.iter().position(|n| n.id == id) else {
            return;
        };
        let (inside, depth, path) = (self.nodes[i].inside, self.nodes[i].depth, self.nodes[i].path.clone());
        if inside == 0 {
            return;
        }
        if self.open.remove(&path) {
            let parts = self.nodes[i + 1..].iter().take_while(|n| n.depth > depth).count();
            self.nodes.drain(i + 1..i + 1 + parts);
            // An answer still on its way would open it again.
            self.want
                .retain(|_, w| !matches!(w, Want::PageVariables(Some(n)) if *n == id));
        } else {
            self.open.insert(path);
            self.ask_inside(inside, Some(id));
        }
    }
}

/// The adapter's numbers for the scopes with a function's own variables.
fn local_scopes(body: &Value) -> Vec<i64> {
    let scopes = body["scopes"].as_array().map_or(&[][..], Vec::as_slice);
    let local = |s: &&Value| matches!(s["presentationHint"].as_str(), Some("locals" | "arguments"));
    let mut wanted: Vec<&Value> = scopes.iter().filter(local).collect();
    if wanted.is_empty() {
        wanted.extend(scopes.first());
    }
    wanted.iter().filter_map(|s| s["variablesReference"].as_i64()).collect()
}

#[derive(Default)]
struct Debug {
    config: Config,
    /// By file; the lines are up to date with the signs in it after [`Debug::sync`].
    breakpoints: BTreeMap<PathBuf, Vec<Breakpoint>>,
    /// The files whose signs are from here, and not from before a reload.
    drawn: BTreeSet<PathBuf>,
    /// The line shown as the one the program is at.
    arrow: Option<(PathBuf, usize)>,
    session: Option<Session>,
    /// What was started last, for starting it again.
    last: Option<(String, Vec<String>)>,
    /// What the last program printed.
    output: String,
}

/// The current file, by the one name it has here.
fn current(h: &dyn Host) -> Option<PathBuf> {
    h.path()?.canonicalize().ok()
}

impl Debug {
    // ---- breakpoints -------------------------------------------------------------

    /// Takes over the lines a file's signs have moved to. Without any, the file was
    /// just opened and has yet to get them, unless `edited`: then they were deleted.
    fn sync(&mut self, path: &Path, edited: bool, h: &dyn Host) {
        let Some(signs) = h.signs(path).filter(|_| self.drawn.contains(path)) else {
            return;
        };
        if signs.is_empty() && !edited {
            return;
        }
        let mut old = self.breakpoints.remove(path).unwrap_or_default();
        let mut found: Vec<Breakpoint> = Vec::new();
        for s in signs.iter().filter(|s| s.text != ARROW) {
            if let Some(i) = old.iter().position(|b| b.id == s.tag) {
                let line = s.line;
                found.push(Breakpoint {
                    line,
                    ..old.swap_remove(i)
                });
            }
        }
        tidy(&mut found);
        if !found.is_empty() {
            self.breakpoints.insert(path.to_path_buf(), found);
        }
        if self.arrow.as_ref().is_some_and(|(p, _)| p == path) {
            let line = signs.iter().find(|s| s.text == ARROW).map(|s| s.line);
            self.arrow = line.map(|l| (path.to_path_buf(), l));
        }
    }

    /// Shows a file's breakpoints, and the line the program is at.
    fn draw(&mut self, path: &Path, h: &mut dyn Host) {
        let mut signs: Vec<Sign> = Vec::new();
        for b in self.breakpoints.get(path).into_iter().flatten() {
            signs.push(Sign::new(b.line, b.sign(), "debug.breakpoint").tag(b.id));
        }
        let mut highlights = Vec::new();
        if let Some((_, line)) = self.arrow.as_ref().filter(|(p, _)| p == path) {
            signs.push(Sign::new(*line, ARROW, "debug.arrow"));
            highlights.push(Highlight::new((*line, 0), (*line, usize::MAX), "debug.line"));
        }
        if h.decorate(path, signs, highlights) {
            self.drawn.insert(path.to_path_buf());
        }
    }

    /// Sets or removes a breakpoint in the current file; with a condition, sets it.
    fn toggle(&mut self, line: usize, condition: Option<String>, h: &mut dyn Host) {
        match current(h) {
            Some(path) => self.toggle_in(path, line, condition, h),
            None => h.error("a breakpoint needs a saved file"),
        }
    }

    fn toggle_in(&mut self, path: PathBuf, line: usize, condition: Option<String>, h: &mut dyn Host) {
        self.sync(&path, false, h);
        let list = self.breakpoints.entry(path.clone()).or_default();
        match list.iter().position(|b| b.line == line) {
            Some(i) if condition.is_none() => drop(list.remove(i)),
            Some(i) => list[i] = Breakpoint::new(line, condition),
            None => list.push(Breakpoint::new(line, condition)),
        }
        tidy(list);
        if list.is_empty() {
            self.breakpoints.remove(&path);
        }
        self.draw(&path, h);
        self.send_breakpoints(&path);
        self.check_conditions(h);
    }

    /// Says so when the adapter would stop whether a condition is true or not.
    fn check_conditions(&self, h: &mut dyn Host) {
        let mut all = self.breakpoints.values().flatten();
        let adapter = self.session.as_ref().filter(|s| s.configured).map(|s| &s.adapter);
        if adapter.is_some_and(|a| !a.can("supportsConditionalBreakpoints")) && all.any(|b| b.condition.is_some()) {
            h.error("this adapter stops at every breakpoint, whatever its condition");
        }
    }

    /// Tells the adapter every breakpoint of a file, which replaces those it had.
    fn send_breakpoints(&mut self, path: &Path) {
        let Some(s) = self.session.as_mut().filter(|s| s.configured) else {
            return;
        };
        if matches!(s.state, State::Ending) {
            return;
        }
        let list = self.breakpoints.get(path).map_or(&[][..], Vec::as_slice);
        let lines: Vec<usize> = list.iter().map(|b| b.line).collect();
        let wanted = list.iter().map(|b| match &b.condition {
            Some(c) => json!({ "line": b.line + 1, "condition": c }),
            None => json!({ "line": b.line + 1 }),
        });
        let wanted: Vec<Value> = wanted.collect();
        s.ask(
            "setBreakpoints",
            json!({
                "source": { "path": path.to_string_lossy(), "name": file_name(path) },
                "breakpoints": wanted,
            }),
            Want::Breakpoints(path.to_path_buf(), lines),
        );
    }

    /// The adapter said where a breakpoint is, or that it has no place.
    fn place(&mut self, path: &Path, line: usize, answer: &Value) -> usize {
        let nowhere = answer["verified"] != true;
        // It may be on the next line with code.
        let new = answer["line"].as_u64().filter(|l| !nowhere && *l > 0);
        let new = new.map_or(line, |l| l as usize - 1);
        if let Some(list) = self.breakpoints.get_mut(path) {
            if let Some(b) = list.iter_mut().find(|b| b.line == line) {
                (b.line, b.nowhere) = (new, nowhere);
            }
            tidy(list);
        }
        new
    }

    // ---- the session -------------------------------------------------------------

    /// `:Debug PROGRAM ARGS`, or without any, the last one or config.toml's.
    fn start(&mut self, line: &str, h: &mut dyn Host) {
        match self.session.as_ref().map(|s| &s.state) {
            Some(State::Ending) => return h.error("the last program is still ending (:DebugStop kills it)"),
            Some(_) => return h.error("already debugging (:DebugStop ends it)"),
            None => {}
        }
        let mut typed = words(line).into_iter();
        let (program, args) = match (typed.next(), &self.last, &self.config.program) {
            (Some(program), ..) => (program, typed.collect()),
            (None, Some(last), _) => last.clone(),
            (None, None, Some(program)) => (program.clone(), self.config.args.clone()),
            _ => return h.error("name the program: :Debug path/to/program, or program = \"...\" in [plugin.debug]"),
        };
        let Some((command, command_args)) = self.config.adapter.split_first() else {
            return h.error("[plugin.debug] in config.toml needs adapter = \"...\", the debug adapter's command");
        };
        let dir = std::env::current_dir().unwrap_or_default();
        let path = match program.strip_prefix("~/").zip(std::env::var_os("HOME")) {
            Some((rest, home)) => Path::new(&home).join(rest),
            None => dir.join(&program),
        };
        if !path.is_file() {
            return h.error(&format!("{program} isn't there: build it first"));
        }
        let name = file_name(&path);
        let older = self.newer_source(&path, h);

        let sender = h.sender();
        let adapter = Adapter::start(command, command_args, &dir, None, move |m| {
            let _ = sender.send(m);
        });
        let adapter = match adapter {
            Ok(a) => a,
            Err(e) => return h.error(&e),
        };
        let mut launch = self.config.launch.clone();
        launch.insert("program".into(), json!(path.to_string_lossy()));
        launch.insert("args".into(), json!(args));
        launch.insert("cwd".into(), json!(dir.to_string_lossy()));
        let mut session = Session {
            adapter,
            name: name.clone(),
            state: State::Starting,
            configured: false,
            want: HashMap::new(),
            ids: HashMap::new(),
            vars: Vec::new(),
            frames: Vec::new(),
            frame: 0,
            first: 0,
            nodes: Vec::new(),
            next_node: 0,
            open: BTreeSet::new(),
            stepping: false,
            terminal: false,
            exit_code: None,
        };
        session.ask("launch", Value::Object(launch), Want::Launch);
        self.session = Some(session);
        self.last = Some((program, args));
        self.output.clear();
        match older {
            Some(file) => h.error(&format!(
                "{name} was built before {file} was last saved: build it again"
            )),
            None => h.message(&format!("debugging {name}")),
        }
    }

    /// A file open here or with breakpoints that was saved after the program was built.
    fn newer_source(&self, program: &Path, h: &dyn Host) -> Option<String> {
        let time = |p: &Path| -> Option<SystemTime> { p.metadata().ok()?.modified().ok() };
        let built = time(program)?;
        let here = current(h);
        let mut files = self.breakpoints.keys().chain(&here);
        files.find(|f| time(f).is_some_and(|t| t > built)).map(|f| file_name(f))
    }

    fn stop(&mut self, h: &mut dyn Host) {
        match &mut self.session {
            None => h.error("nothing is being debugged"),
            // It was asked before: dropping it kills it.
            Some(s) if matches!(s.state, State::Ending) => self.over("debugging stopped", h),
            Some(s) => {
                s.end();
                self.show_line(None, h);
            }
        }
    }

    /// The session is gone.
    fn over(&mut self, text: &str, h: &mut dyn Host) {
        self.session = None;
        self.show_line(None, h);
        for path in self.breakpoints.keys().cloned().collect::<Vec<_>>() {
            self.sync(&path, false, h);
            for b in self.breakpoints.get_mut(&path).into_iter().flatten() {
                b.nowhere = false;
            }
            self.draw(&path, h);
        }
        h.message(text);
    }

    /// The program's place, or why there is none to work with.
    fn stopped(&mut self, h: &mut dyn Host) -> Option<Stop> {
        match self.session.as_ref().map(|s| &s.state) {
            Some(State::Stopped(stop)) => return Some(stop.clone()),
            Some(_) => h.error("the program isn't stopped (:DebugPause stops it)"),
            None => h.error("nothing is being debugged (:Debug starts)"),
        }
        None
    }

    fn resume(&mut self, command: &str, h: &mut dyn Host) {
        let Some(stop) = self.stopped(h) else { return };
        let Some(s) = &mut self.session else { return };
        s.moved_on();
        s.state = State::Running;
        s.stepping = command != "continue";
        s.ask(command, json!({ "threadId": stop.thread }), Want::Resume(stop));
        // A step is over at once, and the line would only flicker.
        if command == "continue" {
            self.show_line(None, h);
        }
    }

    /// Moves the line shown as the one the program is at.
    fn show_line(&mut self, place: Option<(PathBuf, usize)>, h: &mut dyn Host) {
        let old = self.arrow.take().map(|(p, _)| p);
        let new = place.as_ref().map(|(p, _)| p.clone());
        for path in old.iter().chain(&new) {
            self.sync(path, false, h);
        }
        self.arrow = place;
        for path in old.iter().chain(new.iter().filter(|n| Some(*n) != old.as_ref())) {
            self.draw(path, h);
        }
    }

    /// Goes to where the program stopped and says why.
    fn show_stop(&mut self, h: &mut dyn Host) {
        self.go(true, h);
    }

    /// Goes to the function that is shown, which the program `stopped` in or which was chosen.
    fn go(&mut self, stopped: bool, h: &mut dyn Host) {
        let Some(State::Stopped(stop)) = self.session.as_ref().map(|s| &s.state) else {
            return;
        };
        let stop = stop.clone();
        let name = short_name(&stop.function);
        let mut text = match stopped {
            true => format!("stopped in {name} ({})", stop.why),
            false => format!("{name} has no source to show"),
        };
        if let Some((path, line)) = &stop.place {
            let at = format!("{}:{}", file_name(path), line + 1);
            text = match stopped {
                true => format!("stopped at {at} ({})", stop.why),
                false => format!("{name} at {at}"),
            };
            if h.open(path, *line, 0) {
                let indent = h.line(*line).chars().take_while(|c| c.is_whitespace()).count();
                h.set_cursor(*line, indent);
            }
        }
        self.show_line(stop.place, h);
        h.message(&text);
    }

    fn variables(&mut self, h: &mut dyn Host) {
        let Some(stop) = self.stopped(h) else { return };
        let (Some(s), Some(frame)) = (&mut self.session, stop.frame) else {
            return h.error("there are no variables here");
        };
        s.want
            .retain(|_, w| !matches!(w, Want::Scopes | Want::Variables | Want::Parts(_)));
        s.vars.clear();
        s.ask("scopes", json!({ "frameId": frame }), Want::Scopes);
    }

    fn show_variables(&self, h: &mut dyn Host) {
        let Some(s) = &self.session else { return };
        let mut text = String::new();
        for v in &s.vars {
            text += &format!("{}\n", v.text);
            for p in &v.parts {
                text += &format!("    {p}\n");
            }
        }
        if text.is_empty() {
            return h.message("no variables here");
        }
        h.popup(PopupText::Plain(text));
    }

    /// Asks what an expression is in the function that is shown.
    fn evaluate(&mut self, expression: String, hover: bool, h: &mut dyn Host) {
        let Some(stop) = self.stopped(h) else { return };
        let Some(s) = &mut self.session else { return };
        s.want
            .retain(|_, w| !matches!(w, Want::Value { .. } | Want::ValueParts { .. }));
        // `repl` would take the adapter's own commands too.
        let context = if hover { "hover" } else { "watch" };
        let args = json!({ "expression": expression, "frameId": stop.frame, "context": context });
        s.ask("evaluate", args, Want::Value { expression, hover });
    }

    // ---- what the adapter says ---------------------------------------------------

    fn handle(&mut self, ev: adapter::Event, h: &mut dyn Host) {
        use adapter::Event;
        let Some(s) = &mut self.session else { return };
        match ev {
            Event::Ready => {}
            Event::Terminal {
                request,
                args,
                dir,
                env,
            } => {
                let name = s.name.clone();
                let result = h.terminal(Program { name, args, dir, env });
                s.terminal = result.is_ok();
                s.adapter.ran(request, result);
            }
            Event::Configure => {
                s.configured = true;
                let done = s.adapter.can("supportsConfigurationDoneRequest");
                for path in self.breakpoints.keys().cloned().collect::<Vec<_>>() {
                    self.sync(&path, false, h);
                    self.send_breakpoints(&path);
                }
                self.check_conditions(h);
                if let Some(s) = self.session.as_mut().filter(|_| done) {
                    s.adapter.request("configurationDone", json!({}));
                }
            }
            Event::Reply { seq, result, .. } => {
                if let Some(want) = s.want.remove(&seq) {
                    self.answer(want, result, h);
                }
            }
            Event::Happened { name, body } => self.happened(&name, &body, h),
            Event::Ended { error: Some(e) } => {
                self.over("", h);
                h.error(&e);
            }
            Event::Ended { error: None } => {
                let text = match s.exit_code {
                    Some(code) => format!("{} ended with code {code}", s.name),
                    None => "debugging stopped".into(),
                };
                self.over(&text, h);
            }
        }
    }

    fn happened(&mut self, name: &str, body: &Value, h: &mut dyn Host) {
        let Some(s) = &mut self.session else { return };
        let ending = matches!(s.state, State::Ending);
        match name {
            "stopped" if !ending => {
                let text = |key: &str| body[key].as_str().filter(|t| !t.is_empty());
                let reason = text("reason").unwrap_or("stopped");
                // For these the reason says it all; for others the details matter.
                let known = ["breakpoint", "step", "pause", "entry"].contains(&reason);
                let more = text("text").or(text("description")).filter(|_| !known);
                let thread = body["threadId"].as_i64().unwrap_or(0);
                s.moved_on();
                s.state = State::Stopped(Stop {
                    thread,
                    why: more.unwrap_or(reason).to_string(),
                    ..Stop::default()
                });
                let args = json!({ "threadId": thread, "startFrame": 0, "levels": 50 });
                s.ask("stackTrace", args, Want::Frames);
            }
            "continued" if matches!(s.state, State::Stopped(_)) => {
                s.moved_on();
                s.state = State::Running;
                s.stepping = false;
                self.show_line(None, h);
            }
            "output" if matches!(body["category"].as_str(), Some("stdout" | "stderr")) => {
                self.output += body["output"].as_str().unwrap_or_default();
                if self.output.len() > MAX_OUTPUT {
                    let from = (self.output.len() - MAX_OUTPUT / 2..).find(|i| self.output.is_char_boundary(*i));
                    self.output.drain(..from.unwrap_or(0));
                }
            }
            "exited" => s.exit_code = body["exitCode"].as_i64(),
            "terminated" if !ending => {
                s.end();
                self.show_line(None, h);
            }
            // Only good news: while a program loads, an adapter can say that a
            // breakpoint has no place, and not say when it has one again.
            "breakpoint" if !ending && body["breakpoint"]["verified"] == true => {
                let b = &body["breakpoint"];
                let known = b["id"].as_i64().and_then(|id| Some((id, s.ids.get(&id)?.clone())));
                if let Some((id, (path, line))) = known {
                    self.sync(&path, false, h);
                    let line = self.place(&path, line, b);
                    if let Some(s) = &mut self.session {
                        s.ids.insert(id, (path.clone(), line));
                    }
                    self.draw(&path, h);
                }
            }
            _ => {}
        }
    }

    fn answer(&mut self, want: Want, result: Result<Value, String>, h: &mut dyn Host) {
        let Some(s) = &mut self.session else { return };
        match (want, result) {
            (Want::Launch, Ok(_)) => {
                if matches!(s.state, State::Starting) {
                    s.state = State::Running;
                }
            }
            (Want::Launch, Err(e)) => {
                h.error(&format!("can't debug {}: {e}", s.name));
                // Ending says nothing more, so that stays to be read.
                s.adapter.stop();
                self.session = None;
            }
            (Want::Breakpoints(path, lines), Ok(body)) => {
                let answers = body["breakpoints"].as_array().cloned().unwrap_or_default();
                self.sync(&path, false, h);
                for (line, answer) in lines.into_iter().zip(&answers) {
                    let why = answer["message"].as_str().filter(|_| answer["verified"] != true);
                    let at = self
                        .breakpoints
                        .get(&path)
                        .into_iter()
                        .flatten()
                        .find(|b| b.line == line);
                    if let (Some(why), Some(_)) = (why, at.and_then(|b| b.condition.as_ref())) {
                        h.error(&format!("line {}: {why}", line + 1));
                    }
                    let line = self.place(&path, line, answer);
                    if let (Some(s), Some(id)) = (&mut self.session, answer["id"].as_i64()) {
                        s.ids.insert(id, (path.clone(), line));
                    }
                }
                self.draw(&path, h);
            }
            (Want::Resume(stop), Err(e)) => {
                let place = stop.place.clone();
                s.state = State::Stopped(stop);
                self.show_line(place, h);
                h.error(&e);
            }
            (Want::Resume(_), Ok(_)) => {}
            (Want::Threads, Ok(body)) => match body["threads"][0]["id"].as_i64() {
                Some(id) => drop(s.adapter.request("pause", json!({ "threadId": id }))),
                None => h.error("the program has no threads to stop"),
            },
            (Want::Frames, Ok(body)) => {
                let frames = body["stackFrames"].as_array().map_or(&[][..], Vec::as_slice);
                s.frames = frames.iter().map(Frame::new).collect();
                s.first = s.frames.iter().position(|f| f.place.is_some()).unwrap_or(0);
                s.choose(s.first);
                self.show_stop(h);
            }
            (Want::Scopes, Ok(body)) => {
                for scope in local_scopes(&body) {
                    let args = json!({ "variablesReference": scope });
                    s.ask("variables", args, Want::Variables);
                }
                if !s.waits_for_variables() {
                    self.show_variables(h);
                }
            }
            (Want::Variables, Ok(body)) => {
                for v in body["variables"].as_array().into_iter().flatten() {
                    if s.vars.len() == MAX_VARS {
                        break;
                    }
                    s.vars.push(Variable {
                        text: variable_text(v),
                        parts: Vec::new(),
                    });
                    let inside = v["variablesReference"].as_i64().unwrap_or(0);
                    if inside > 0 {
                        let args = json!({ "variablesReference": inside });
                        s.ask("variables", args, Want::Parts(s.vars.len() - 1));
                    }
                }
                if !s.waits_for_variables() {
                    self.show_variables(h);
                }
            }
            (Want::Parts(i), result) => {
                let body = result.unwrap_or_default();
                let all = body["variables"].as_array().map_or(&[][..], Vec::as_slice);
                if let Some(v) = s.vars.get_mut(i) {
                    v.parts = all.iter().take(MAX_PARTS).map(variable_text).collect();
                    if all.len() > MAX_PARTS {
                        v.parts.push(format!("... and {} more", all.len() - MAX_PARTS));
                    }
                }
                if !s.waits_for_variables() {
                    self.show_variables(h);
                }
            }
            (Want::PageScopes, Ok(body)) => {
                s.nodes.clear();
                for scope in local_scopes(&body) {
                    s.ask_inside(scope, None);
                }
            }
            (Want::PageVariables(of), Ok(body)) => {
                let all = body["variables"].as_array().map_or(&[][..], Vec::as_slice);
                s.add_nodes(of, all);
            }
            (Want::Value { expression, hover }, Ok(body)) => {
                let text = format!("{expression} = {}", body["result"].as_str().unwrap_or_default());
                match body["variablesReference"].as_i64() {
                    Some(inside) if inside > 0 => {
                        let args = json!({ "variablesReference": inside });
                        s.ask("variables", args, Want::ValueParts { text, hover });
                    }
                    _ => show_value(&text, hover, h),
                }
            }
            (Want::ValueParts { mut text, hover }, result) => {
                let body = result.unwrap_or_default();
                let all = body["variables"].as_array().map_or(&[][..], Vec::as_slice);
                for part in all.iter().take(MAX_PARTS) {
                    text += &format!("\n    {}", variable_text(part));
                }
                if all.len() > MAX_PARTS {
                    text += &format!("\n    ... and {} more", all.len() - MAX_PARTS);
                }
                show_value(&text, hover, h);
            }
            // The pointer was on a word that isn't a variable.
            (Want::Value { hover: true, .. }, Err(_)) => {}
            // Not asked for by anyone, so only the page says it.
            (Want::PageScopes, Err(e)) => {
                s.nodes.clear();
                s.add_nodes(None, &[json!({ "name": "can't read them", "value": e })]);
            }
            (_, Err(e)) => h.error(&e),
        }
    }

    fn run(&mut self, what: &str, args: &str, h: &mut dyn Host) {
        match what {
            "debug.continue" => match &self.session {
                Some(s) if args.is_empty() && matches!(s.state, State::Stopped(_)) => self.resume("continue", h),
                _ => self.start(args, h),
            },
            "debug.breakpoint" => {
                let condition = Some(args.to_string()).filter(|c| !c.is_empty());
                self.toggle(h.cursor().0, condition, h);
            }
            "debug.value" => {
                let (line, col) = h.cursor();
                let typed = Some(args.to_string()).filter(|a| !a.is_empty());
                match typed.or_else(|| expression_at(&h.line(line), col)) {
                    Some(e) => self.evaluate(e, false, h),
                    None => h.error("no variable here"),
                }
            }
            _ if !args.is_empty() => h.error(&format!("{what} takes nothing more")),
            "debug.over" => self.resume("next", h),
            "debug.into" => self.resume("stepIn", h),
            "debug.out" => self.resume("stepOut", h),
            "debug.pause" => match &mut self.session {
                Some(s) if matches!(s.state, State::Running) => s.ask("threads", json!({}), Want::Threads),
                _ => h.error("no program is running"),
            },
            "debug.stop" => self.stop(h),
            "debug.variables" => self.variables(h),
            "debug.where" => {
                if self.stopped(h).is_some() {
                    if let Some(s) = self.session.as_mut().filter(|s| s.frame != s.first) {
                        s.choose(s.first);
                    }
                    self.show_stop(h);
                }
            }
            "debug.output" if self.output.is_empty() && self.session.as_ref().is_some_and(|s| s.terminal) => {
                h.message("the program prints in the terminal");
            }
            "debug.output" if self.output.is_empty() => h.message("the program has printed nothing"),
            "debug.output" => h.popup(PopupText::Plain(self.output.clone())),
            "debug.page" => h.toggle_page(),
            _ => {}
        }
    }

    // ---- the page ----------------------------------------------------------------

    /// The page's rows, and what each is about.
    fn rows(&self) -> Vec<(Row, Target)> {
        let title = |text: &str| (Row::new(RowKind::Title, text), Target::Nothing);
        let note = |text: &str| (Row::new(RowKind::Note, text), Target::Nothing);
        let place = |path: &Path, line: usize| format!("{}:{}", file_name(path), line + 1);
        let mut rows = vec![match self.state_text() {
            Some(text) => (Row::new(RowKind::Item, text), Target::Nothing),
            None => note(":Debug PROGRAM starts"),
        }];
        let shown = self.session.as_ref().filter(|s| match s.state {
            State::Stopped(_) => true,
            State::Running => s.stepping,
            _ => false,
        });
        if let Some(s) = shown {
            rows.push(title("Variables"));
            if s.nodes.is_empty() {
                rows.push(note("none here"));
            }
            for n in &s.nodes {
                let mark = match (n.inside, s.open.contains(&n.path)) {
                    (0, _) => " ",
                    (_, true) => "▾",
                    (_, false) => "▸",
                };
                let text = format!("{}{mark} {}", "  ".repeat(n.depth), n.text);
                rows.push((Row::new(RowKind::Item, text), Target::Variable(n.id)));
            }
            rows.push(title("Call stack"));
            for (i, f) in s.frames.iter().enumerate() {
                let kind = match (i == s.frame, &f.place) {
                    (true, _) => RowKind::Current,
                    (_, None) => RowKind::Note,
                    _ => RowKind::Item,
                };
                let at = f.place.as_ref().map_or(String::new(), |(p, l)| place(p, *l));
                rows.push((Row::new(kind, short_name(&f.function)).detail(at), Target::Frame(i)));
            }
        }
        rows.push(title("Breakpoints"));
        if self.breakpoints.is_empty() {
            rows.push(note("none: click beside a line"));
        }
        for (path, list) in &self.breakpoints {
            for b in list {
                let mut text = format!("{} {}", b.sign(), place(path, b.line));
                if let Some(c) = &b.condition {
                    text += &format!(" if {c}");
                }
                rows.push((Row::new(RowKind::Item, text), Target::Breakpoint(path.clone(), b.line)));
            }
        }
        rows
    }

    fn state_text(&self) -> Option<String> {
        let s = self.session.as_ref()?;
        let state = match &s.state {
            State::Starting => "starting",
            State::Running => "running",
            State::Stopped(_) => "stopped",
            State::Ending => "ending",
        };
        Some(format!("{}: {state}", s.name))
    }
}

/// A function's name without its arguments, and with only the last part of where it is.
fn short_name(name: &str) -> &str {
    let name = name.split('(').next().filter(|n| !n.is_empty()).unwrap_or(name);
    // `<` starts a type, whose own `::` say nothing about the function.
    if name.contains('<') {
        return name;
    }
    let mut parts = name.rmatch_indices("::");
    let from = parts.nth(1).map_or(0, |(i, sep)| i + sep.len());
    &name[from..]
}

fn show_value(text: &str, hover: bool, h: &mut dyn Host) {
    match hover {
        true => h.hover(text),
        false => h.popup(PopupText::Plain(text.into())),
    }
}

/// The variable at `col`, with what it is a part of: `a.b` on the `b` of `a.b.c`.
fn expression_at(line: &str, col: usize) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    let part = |i: usize| chars.get(i).is_some_and(|c| c.is_alphanumeric() || *c == '_');
    if !part(col) {
        return None;
    }
    let mut end = col;
    while part(end) {
        end += 1;
    }
    let mut start = col;
    loop {
        while start > 0 && part(start - 1) {
            start -= 1;
        }
        let before: String = chars[start.saturating_sub(2)..start].iter().collect();
        let joined = match before.as_str() {
            "->" | "::" => 2,
            b if b.ends_with('.') => 1,
            _ => break,
        };
        // Else it is a range, or a part of something that isn't only names.
        if start <= joined || !part(start - joined - 1) {
            break;
        }
        start -= joined;
    }
    let name = !chars[start].is_ascii_digit();
    name.then(|| chars[start..end].iter().collect())
}

/// By line, with one on each.
fn tidy(list: &mut Vec<Breakpoint>) {
    list.sort_by_key(|b| b.line);
    list.dedup_by_key(|b| b.line);
}

fn variable_text(v: &Value) -> String {
    let text = |key: &str| v[key].as_str().unwrap_or_default().replace('\n', " ");
    format!("{} = {}", text("name"), text("value"))
}

impl Plugin for Debug {
    fn action(&mut self, name: &str, h: &mut dyn Host) {
        self.run(name, "", h);
    }

    fn command(&mut self, cmd: &Command, h: &mut dyn Host) {
        let place = PLUGIN.commands.iter().position(|c| *c == cmd.name);
        if let Some(i) = place {
            self.run(PLUGIN.actions[i], cmd.args.trim(), h);
        }
    }

    fn event(&mut self, ev: &crate::api::Event, h: &mut dyn Host) {
        if !matches!(ev, crate::api::Event::TextChanged) {
            // Also those in other windows, which don't have their signs yet either when
            // a session was opened.
            for path in self.breakpoints.keys().cloned().collect::<Vec<_>>() {
                self.sync(&path, false, h);
                self.draw(&path, h);
            }
        }
        let Some(path) = current(h) else { return };
        let edited = matches!(ev, crate::api::Event::TextChanged);
        let ours = self.breakpoints.contains_key(&path) || self.arrow.as_ref().is_some_and(|(p, _)| *p == path);
        if ours {
            self.sync(&path, edited, h);
            // Typing leaves the signs as they are.
            if !edited || h.mode() == Mode::Normal {
                self.draw(&path, h);
            }
        }
    }

    fn message(&mut self, msg: Box<dyn Any + Send>, h: &mut dyn Host) {
        let Ok(msg) = msg.downcast::<Incoming>() else { return };
        let Some(s) = &mut self.session else { return };
        for ev in s.adapter.receive(*msg) {
            self.handle(ev, h);
        }
    }

    fn status(&self, _h: &dyn Host) -> Option<String> {
        self.state_text()
    }

    fn page(&self) -> Vec<Row> {
        self.rows().into_iter().map(|(row, _)| row).collect()
    }

    /// Enter goes to a function or a breakpoint, or shows a variable's parts; `d`
    /// removes a breakpoint.
    fn page_keys(&self) -> &'static [(&'static str, &'static str)] {
        &[("Enter", "go there, fold out"), ("d", "delete breakpoint")]
    }

    fn page_key(&mut self, row: usize, key: char, h: &mut dyn Host) {
        let Some((_, target)) = self.rows().into_iter().nth(row) else {
            return;
        };
        match (key, target) {
            ('\n', Target::Breakpoint(path, line)) => drop(h.open(&path, line, 0)),
            ('d', Target::Breakpoint(path, line)) => self.toggle_in(path, line, None, h),
            ('\n', Target::Frame(i)) if self.stopped(h).is_some() => {
                if let Some(s) = &mut self.session {
                    s.choose(i);
                }
                self.go(false, h);
            }
            ('\n', Target::Variable(id)) if self.stopped(h).is_some() => {
                if let Some(s) = &mut self.session {
                    s.toggle_node(id);
                }
            }
            _ => {}
        }
    }

    fn gutter_click(&mut self, line: usize, h: &mut dyn Host) -> bool {
        self.toggle(line, None, h);
        true
    }

    fn wants_hover(&self) -> bool {
        self.session.as_ref().is_some_and(|s| {
            matches!(&s.state, State::Stopped(stop) if stop.frame.is_some())
                && s.adapter.can("supportsEvaluateForHovers")
        })
    }

    /// Only in the file of the function that is shown: elsewhere the same name is most
    /// likely another variable.
    fn hover(&mut self, line: usize, col: usize, h: &mut dyn Host) {
        let Some(State::Stopped(stop)) = self.session.as_ref().map(|s| &s.state) else {
            return;
        };
        if stop.place.as_ref().map(|(p, _)| p) == current(h).as_ref() {
            if let Some(e) = expression_at(&h.line(line), col) {
                self.evaluate(e, true, h);
            }
        }
    }

    /// The breakpoints, as `{path: [[line, condition], ...]}`.
    fn save(&self) -> Option<String> {
        let files = self.breakpoints.iter().map(|(path, list)| {
            let list: Vec<Value> = list.iter().map(|b| json!([b.line, b.condition])).collect();
            (path.to_string_lossy().into_owned(), Value::Array(list))
        });
        let files: Map<String, Value> = files.collect();
        (!files.is_empty()).then(|| Value::Object(files).to_string())
    }

    fn load(&mut self, saved: &str) {
        let files: Map<String, Value> = serde_json::from_str(saved).unwrap_or_default();
        let old: Vec<PathBuf> = std::mem::take(&mut self.breakpoints).into_keys().collect();
        self.drawn.clear();
        for (path, list) in files {
            let one = |b: &Value| {
                let line = usize::try_from(b[0].as_u64()?).ok()?;
                Some(Breakpoint::new(line, b[1].as_str().map(str::to_string)))
            };
            let mut list: Vec<Breakpoint> = list.as_array().into_iter().flatten().filter_map(one).collect();
            tidy(&mut list);
            if !list.is_empty() {
                self.breakpoints.insert(path.into(), list);
            }
        }
        // For a program that is being debugged all the while.
        let all: BTreeSet<PathBuf> = old.into_iter().chain(self.breakpoints.keys().cloned()).collect();
        for path in all {
            self.send_breakpoints(&path);
        }
    }

    fn busy(&self) -> Option<String> {
        let s = self.session.as_ref()?;
        (!matches!(s.state, State::Ending)).then(|| "the debugger".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expressions_under_the_pointer() {
        let line = "let é = self.size.rows + a->b[i] - 0..n * 1.5 + m::N;";
        for (on, expected) in [
            ("let", Some("let")),
            ("é", Some("é")),
            ("self", Some("self")),
            ("size", Some("self.size")),
            ("rows", Some("self.size.rows")),
            ("b[", Some("a->b")),
            ("i]", Some("i")),
            ("n *", Some("n")),
            ("5 ", None),
            ("N;", Some("m::N")),
            ("= ", None),
        ] {
            let col = line[..line.find(on).unwrap()].chars().count();
            assert_eq!(expression_at(line, col).as_deref(), expected, "{on}");
        }
        assert_eq!(expression_at("", 0), None);
        assert_eq!(expression_at(".a", 1).as_deref(), Some("a"));
    }

    #[test]
    fn names_of_functions() {
        for (name, short) in [
            ("main", "main"),
            ("app::run(args=0x1, n=2)", "app::run"),
            ("one::two::three::four", "three::four"),
            ("<one::Two as three::Four>::five", "<one::Two as three::Four>::five"),
            ("(anonymous)", "(anonymous)"),
        ] {
            assert_eq!(short_name(name), short);
        }
    }
}
