//! The plugin, against the stand-in adapter ([`crate::stand_in`]).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use mmte::api::testing::FakeHost;
use mmte::api::{Command, Event, Host, Plugin, PopupText, toml};
use mmte::plugins::debug::PLUGIN;

use crate::stand_in;

struct Test {
    p: Box<dyn Plugin>,
    h: FakeHost,
    file: PathBuf,
}

fn table(text: &str) -> toml::Table {
    toml::from_str(text).unwrap()
}

/// A file with lines 1 to 9, and a program newer than it.
fn test(name: &str, how: &str) -> Test {
    let dir = std::env::temp_dir().join(format!("mmte-debug-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.canonicalize().unwrap().join("main.src");
    let text: Vec<String> = (1..10).map(|n| format!("  line {n}")).collect();
    std::fs::write(&file, text.join("\n")).unwrap();
    std::fs::write(dir.join("app"), "").unwrap();
    let app = dir.join("app");
    let (adapter, how) = stand_in::command(how);
    let adapter: Vec<String> = std::iter::once(adapter).chain(how).collect();
    let config = format!("adapter = {adapter:?}\nprogram = {app:?}\nargs = [\"one\"]");
    let mut h = FakeHost::new(&text.join("\n"));
    h.path = Some(file.clone());
    Test {
        p: (PLUGIN.new)(&table(&config)).unwrap(),
        h,
        file,
    }
}

impl Test {
    fn run(&mut self, line: &str) {
        let (name, args) = line.split_once(' ').unwrap_or((line, ""));
        let cmd = Command {
            name,
            args,
            bang: false,
            lines: (0, 0),
        };
        self.p.command(&cmd, &mut self.h);
    }

    fn breakpoint(&mut self, line: usize) {
        self.h.cursor = (line - 1, 0);
        self.run("DebugBreak");
    }

    /// Hands over what the adapter says until `done`.
    fn wait(&mut self, what: &str, done: impl Fn(&Test) -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        while !done(self) {
            assert!(
                Instant::now() < until,
                "{what}: {:?} {:?}",
                self.h.messages,
                self.h.errors
            );
            for m in self.h.take_sent() {
                self.p.message(m, &mut self.h);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn says(&mut self, text: &str) {
        self.wait(text, |t| t.h.messages.last().is_some_and(|m| m == text));
    }

    fn fails(&mut self, text: &str) {
        self.wait(text, |t| t.h.errors.last().is_some_and(|m| m == text));
    }

    /// The signs, as `line:sign` with lines from 1.
    fn signs(&self) -> String {
        let signs = self.h.signs.iter().map(|s| format!("{}:{}", s.line + 1, s.text));
        signs.collect::<Vec<_>>().join(" ")
    }

    /// The page, a row to a line.
    fn page(&self) -> String {
        let rows = self.p.page().into_iter();
        let rows = rows.map(|r| format!("{} {}", r.text, r.detail).trim_end().to_string());
        rows.collect::<Vec<_>>().join("\n")
    }

    /// A key on the row of the page that starts with `text`.
    fn press(&mut self, text: &str, key: char) {
        let row = self.p.page().iter().position(|r| r.text.trim_start().starts_with(text));
        let row = row.unwrap_or_else(|| panic!("no {text} in\n{}", self.page()));
        self.p.page_key(row, key, &mut self.h);
    }

    fn shows(&mut self, page: &str) {
        let what = format!("expected\n{page}\nfound\n{}\n", self.page());
        self.wait(&what, |t| t.page() == page);
    }

    fn status(&self) -> String {
        self.p.status(&self.h).unwrap_or_default()
    }
}

#[test]
fn from_start_to_end() {
    let mut t = test("whole", "debug");
    t.breakpoint(6);
    t.breakpoint(4);
    assert_eq!(t.signs(), "4:● 6:●");
    assert!(t.p.busy().is_none());
    t.run("Debug");
    assert_eq!(
        (t.status(), t.p.busy()),
        ("app: starting".into(), Some("the debugger".into()))
    );
    t.says("stopped at main.src:4 (breakpoint)");
    assert_eq!(t.status(), "app: stopped");
    // On the first letter of the line, past the function without source.
    assert_eq!(t.h.cursor, (3, 2));
    assert_eq!(t.signs(), "4:● 6:● 4:▶");
    assert_eq!((t.h.highlights.len(), t.h.highlights[0].from), (1, (3, 0)));

    t.run("DebugVars");
    t.wait("variables", |t| !t.h.popups.is_empty());
    let text = "n = 4\np = Point\n    x = 1\n    y = 2\n";
    assert_eq!(t.h.popups, [PopupText::Plain(text.into())]);

    t.run("DebugOver");
    t.says("stopped at main.src:5 (step)");
    assert_eq!(t.signs(), "4:● 6:● 5:▶");
    // A step that fails leaves it where it was.
    t.run("DebugInto");
    t.fails("can't step here");
    assert_eq!((t.status(), t.signs()), ("app: stopped".into(), "4:● 6:● 5:▶".into()));
    t.run("Debug");
    t.says("stopped at main.src:6 (breakpoint)");
    t.run("Debug");
    t.says("app ended with code 3");
    assert_eq!((t.signs(), t.status()), ("4:● 6:●".into(), String::new()));
    assert!(t.h.highlights.is_empty() && t.p.busy().is_none());
    t.run("DebugOutput");
    assert_eq!(t.h.popups[1], PopupText::Plain("args [\"one\"]\n".into()));

    // Again, with other arguments; then the same without naming them.
    let app = t.file.with_file_name("app");
    for line in [format!("Debug {} 'two words' x", app.display()), "Debug".into()] {
        t.run(&line);
        t.says("stopped at main.src:4 (breakpoint)");
        t.run("DebugOutput");
        let printed = PopupText::Plain("args [\"two words\",\"x\"]\n".into());
        assert_eq!(t.h.popups.last(), Some(&printed));
        t.run("DebugStop");
        t.says("debugging stopped");
    }
}

#[test]
fn breakpoints_where_there_is_no_code() {
    let mut t = test("nowhere", "debug");
    t.breakpoint(1);
    t.breakpoint(2);
    t.breakpoint(8);
    t.run("Debug");
    t.says("stopped at main.src:3 (breakpoint)");
    assert_eq!(t.signs(), "1:○ 3:● 8:● 3:▶");
    // Changed while it is stopped.
    t.breakpoint(8);
    t.breakpoint(5);
    assert_eq!(t.signs(), "1:○ 3:● 5:● 3:▶");
    t.run("Debug");
    t.says("stopped at main.src:5 (breakpoint)");
    t.run("Debug");
    t.says("app ended with code 3");
    assert_eq!(t.signs(), "1:● 3:● 5:●");
}

#[test]
fn a_breakpoint_keeps_the_place_it_was_given() {
    let mut t = test("doubt", "doubt");
    t.breakpoint(1);
    t.breakpoint(4);
    t.breakpoint(6);
    t.run("Debug");
    t.says("stopped at main.src:4 (breakpoint)");
    assert_eq!(t.signs(), "1:○ 4:● 6:● 4:▶");
}

#[test]
fn the_page() {
    let mut t = test("page", "debug");
    let empty = ":Debug PROGRAM starts\nBreakpoints\nnone: click beside a line";
    assert_eq!(t.page(), empty);
    t.run("DebugPage");
    assert!(t.h.page);
    // A click beside a line sets a breakpoint, and another removes it. The cursor stays.
    for line in [3, 5, 6, 6] {
        assert!(t.p.gutter_click(line, &mut t.h));
    }
    assert_eq!((t.signs().as_str(), t.h.cursor), ("4:● 6:●", (0, 0)));
    assert_eq!(
        t.page(),
        ":Debug PROGRAM starts\nBreakpoints\n● main.src:4\n● main.src:6"
    );

    t.run("Debug");
    t.says("stopped at main.src:4 (breakpoint)");
    let rest = "Call stack\ninner\nmain main.src:4\nBreakpoints\n● main.src:4\n● main.src:6";
    t.shows(&format!("app: stopped\nVariables\n  n = 4\n▸ p = Point\n{rest}"));
    // Parts of parts.
    t.press("▸ p", '\n');
    t.shows(&format!(
        "app: stopped\nVariables\n  n = 4\n▾ p = Point\n    x = 1\n  ▸ y = 2\n{rest}"
    ));
    t.press("▸ y", '\n');
    let open = "▾ p = Point\n    x = 1\n  ▾ y = 2\n      deep = 3";
    t.shows(&format!("app: stopped\nVariables\n  n = 4\n{open}\n{rest}"));
    // What was open stays open after a step.
    t.run("DebugOver");
    assert!(t.page().starts_with("app: running\nVariables\n  n = 4"));
    let rest = rest.replacen("main main.src:4", "main main.src:5", 1);
    t.shows(&format!("app: stopped\nVariables\n  n = 5\n{open}\n{rest}"));
    t.press("▾ p", '\n');
    t.shows(&format!("app: stopped\nVariables\n  n = 5\n▸ p = Point\n{rest}"));

    // Another function in the call stack, and back.
    t.press("inner", '\n');
    assert_eq!(t.h.messages.last().unwrap(), "inner has no source to show");
    assert_eq!(t.signs(), "4:● 6:●");
    t.shows(&format!(
        "app: stopped\nVariables\n  can't read them = no such function\n{rest}"
    ));
    t.press("main", '\n');
    assert_eq!(t.h.messages.last().unwrap(), "main at main.src:5");
    assert_eq!(t.signs(), "4:● 6:● 5:▶");
    t.press("inner", '\n');
    t.run("DebugWhere");
    assert_eq!(t.h.messages.last().unwrap(), "stopped at main.src:5 (step)");
    t.shows(&format!("app: stopped\nVariables\n  n = 5\n▸ p = Point\n{rest}"));

    // Breakpoints: going to one, and removing it.
    t.press("● main.src:6", '\n');
    assert_eq!(t.h.cursor, (5, 0));
    t.press("● main.src:6", 'd');
    assert_eq!(t.signs(), "4:● 5:▶");
    t.press("● main.src:4", 'x');
    t.press("Variables", '\n');
    assert!(t.h.errors.is_empty(), "{:?}", t.h.errors);
    t.run("Debug");
    assert_eq!(t.page(), "app: running\nBreakpoints\n● main.src:4");
    t.says("app ended with code 3");
    assert_eq!(t.page(), ":Debug PROGRAM starts\nBreakpoints\n● main.src:4");
}

#[test]
fn conditions() {
    let mut t = test("conditions", "debug");
    t.breakpoint(6);
    t.h.cursor = (3, 0);
    t.run("DebugBreak n > 9");
    assert_eq!(t.signs(), "4:◆ 6:●");
    assert!(t.page().ends_with("◆ main.src:4 if n > 9\n● main.src:6"));
    // The condition stays with its line, past another breakpoint that goes.
    t.h.signs.remove(1);
    t.h.signs[0].line = 7;
    t.p.event(&Event::TextChanged, &mut t.h);
    assert!(t.page().ends_with("Breakpoints\n◆ main.src:8 if n > 9"));
    t.breakpoint(5);
    t.run("Debug");
    t.says("stopped at main.src:5 (breakpoint)");
    t.h.cursor = (5, 0);
    t.run("DebugBreak bad");
    t.fails("line 6: can't read that");
    assert_eq!(t.signs(), "5:● 6:○ 8:◆ 5:▶");
    // Without a condition the command removes it, and with one it is changed.
    t.run("DebugBreak");
    t.h.cursor = (7, 0);
    t.run("DebugBreak n > 10");
    assert!(t.page().ends_with("● main.src:5\n◆ main.src:8 if n > 10"));
    t.run("Debug");
    t.says("app ended with code 3");

    let mut t = test("plain", "plain");
    t.run("DebugBreak n > 9");
    t.run("Debug");
    t.fails("this adapter stops at every breakpoint, whatever its condition");
}

#[test]
fn values() {
    let mut t = test("values", "debug");
    t.h.lines[2] = "  let q = p.x + n".into();
    t.breakpoint(4);
    assert!(!t.p.wants_hover());
    t.run("DebugValue n");
    t.fails("nothing is being debugged (:Debug starts)");
    t.run("Debug");
    t.says("stopped at main.src:4 (breakpoint)");
    assert!(t.p.wants_hover());
    let popup = |t: &mut Test, text: &str| {
        let text = PopupText::Plain(text.into());
        t.wait("the popup", |t| t.h.popups.last() == Some(&text));
    };
    t.run("DebugValue p");
    popup(&mut t, "p = Point\n    x = 1\n    y = 2");
    t.h.cursor = (2, 12);
    t.run("DebugValue");
    popup(&mut t, "p.x = 1");
    t.h.cursor = (2, 0);
    t.run("DebugValue");
    t.fails("no variable here");
    t.run("DebugValue what");
    t.fails("no such variable");
    // Under the pointer: nothing for what isn't a variable.
    let errors = t.h.errors.len();
    t.p.hover(2, 6, &mut t.h);
    t.p.hover(2, 2, &mut t.h);
    t.p.hover(2, 16, &mut t.h);
    t.wait("the value", |t| !t.h.hovers.is_empty());
    assert_eq!((t.h.hovers.join("|").as_str(), t.h.errors.len()), ("n = 4", errors));
    // Nor in another file.
    let other = t.file.with_file_name("app");
    t.h.path = Some(other);
    t.p.hover(2, 16, &mut t.h);
    t.run("DebugVars");
    popup(&mut t, "n = 4\np = Point\n    x = 1\n    y = 2\n");
    assert_eq!(t.h.hovers.len(), 1);
}

#[test]
fn breakpoints_are_kept() {
    let mut t = test("kept", "debug");
    assert_eq!(t.p.save(), None);
    t.breakpoint(4);
    t.h.cursor = (5, 0);
    t.run("DebugBreak n > 9");
    let saved = t.p.save().unwrap();

    let mut next = test("kept", "debug");
    next.p.load(&saved);
    assert!(next.page().ends_with("● main.src:4\n◆ main.src:6 if n > 9"));
    assert_eq!(next.signs(), "", "the file isn't open yet");
    let path = next.file.clone();
    next.p.event(&Event::Open { path: Some(&path) }, &mut next.h);
    assert_eq!(next.signs(), "4:● 6:◆");
    next.run("Debug");
    next.says("stopped at main.src:4 (breakpoint)");
    // Another session, while it is stopped: its breakpoints are the only ones.
    next.p.load("");
    assert_eq!(next.p.save(), None);
    next.run("Debug");
    next.says("app ended with code 3");
    for bad in ["{", "[1]", "{\"/a\": [[-1, 2], 3, []], \"/b\": 4}"] {
        next.p.load(bad);
        assert_eq!(next.p.save(), None, "{bad}");
    }

    // After a reload, signs from before are replaced and not mistaken for its own.
    let mut again = test("kept", "debug");
    again.h.signs = t.h.signs.clone();
    again.p.load(&saved);
    again.p.event(&Event::ConfigReloaded, &mut again.h);
    assert_eq!(again.signs(), "4:● 6:◆");
    again.breakpoint(4);
    assert_eq!(again.signs(), "6:◆");
}

#[test]
fn in_the_terminal() {
    let mut t = test("terminal", "terminal");
    t.breakpoint(4);
    t.run("Debug");
    t.says("stopped at main.src:4 (breakpoint)");
    let p = &t.h.programs[0];
    assert_eq!((p.name.as_str(), p.args.last().unwrap().as_str()), ("app", "program"));
    t.run("DebugOutput");
    t.says("the program prints in the terminal");
}

#[test]
fn breakpoints_move_with_the_text() {
    let mut t = test("move", "debug");
    t.breakpoint(4);
    t.breakpoint(6);
    // As mmte does when two lines are added above, and the last one's line deleted.
    t.h.signs.truncate(1);
    t.h.signs[0].line = 5;
    t.p.event(&Event::TextChanged, &mut t.h);
    t.run("Debug");
    t.says("stopped at main.src:6 (breakpoint)");
    t.run("DebugStop");
    t.says("debugging stopped");
    // Opened again: mmte has no signs for it yet.
    t.h.signs.clear();
    t.p.event(&Event::Open { path: None }, &mut t.h);
    assert_eq!(t.signs(), "6:●");
    // Every line deleted.
    t.h.signs.clear();
    t.p.event(&Event::TextChanged, &mut t.h);
    t.p.event(&Event::Open { path: None }, &mut t.h);
    assert_eq!(t.signs(), "");
}

#[test]
fn pausing_a_program_that_runs_on() {
    let mut t = test("pause", "run on");
    t.breakpoint(4);
    t.run("Debug");
    t.says("stopped at main.src:4 (breakpoint)");
    t.run("Debug");
    assert_eq!((t.status(), t.signs()), ("app: running".into(), "4:●".into()));
    t.run("DebugOver");
    t.fails("the program isn't stopped (:DebugPause stops it)");
    t.run("DebugPause");
    t.says("stopped at main.src:4 (pause)");
    // Back to it from somewhere else.
    t.h.cursor = (0, 0);
    t.run("DebugWhere");
    assert_eq!(t.h.cursor, (3, 2));
    drop(t.p); // as when mmte quits
}

#[test]
fn what_can_go_wrong() {
    let mut t = test("wrong", "debug");
    for (line, error) in [
        ("DebugOver", "nothing is being debugged (:Debug starts)"),
        ("DebugStop", "nothing is being debugged"),
        ("DebugPause", "no program is running"),
        ("DebugStop now", "debug.stop takes nothing more"),
        ("Debug no/such", "no/such isn't there: build it first"),
    ] {
        t.run(line);
        t.fails(error);
    }
    assert!(t.p.busy().is_none());
    let app = t.file.with_file_name("app").display().to_string();
    t.run(&format!("Debug {app} bad"));
    t.run("Debug");
    t.fails("already debugging (:DebugStop ends it)");
    t.fails("can't debug app: can't run that");
    assert!(t.p.busy().is_none());
    // The source was saved after the program was built.
    let later = std::time::SystemTime::now() + Duration::from_secs(5);
    let source = std::fs::File::options().append(true).open(&t.file).unwrap();
    source.set_modified(later).unwrap();
    t.run(&format!("Debug {app}"));
    t.fails("app was built before main.src was last saved: build it again");
    t.says("app ended with code 3");
    t.h.path = None;
    t.run("DebugBreak");
    t.fails("a breakpoint needs a saved file");

    let mut t = test("crash", "crash");
    t.run("Debug");
    t.fails(&format!("{} ended unexpectedly", stand_in::name()));
    assert!(t.p.busy().is_none());
    // One that doesn't react is killed when asked twice.
    let mut t = test("hang", "hang");
    t.run("Debug");
    t.wait("the start", |t| t.status() == "app: running");
    t.run("DebugStop");
    assert_eq!(t.status(), "app: ending");
    t.run("DebugStop");
    t.says("debugging stopped");
}

#[test]
fn settings() {
    let new = |text: &str| (PLUGIN.new)(&table(text)).err();
    assert_eq!(new(""), None);
    assert_eq!(new("adapter = \"a\"\nlaunch = { list = [1, true] }"), None);
    assert_eq!(new("adapter = 3").unwrap(), "adapter must be text, or a list of texts");
    assert_eq!(new("launch = 3").unwrap(), "launch must be a table");
    assert_eq!(new("speed = 3").unwrap(), "unknown key \"speed\"");
    assert!(mmte::api::check_spec(&PLUGIN).is_empty());
    assert_eq!(PLUGIN.actions.len(), PLUGIN.commands.len());
    // Without an adapter, it says what is missing.
    let mut h = FakeHost::new("");
    let mut p = (PLUGIN.new)(&table("program = \"x\"")).unwrap();
    p.action("debug.continue", &mut h);
    assert!(h.errors[0].contains("needs adapter = "));
    assert!(h.path().is_none());
}
