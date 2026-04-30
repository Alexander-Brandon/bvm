//! Predictions, with small stand-ins for a model: a server in the test, a script, a plugin.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use mmte::api::PluginSpec;
use mmte::api::predict::{Answer, Format, Reply, Request};
use mmte::config::Config;
use mmte::document::Document;
use mmte::editor::Editor;
use mmte::plugins::Plugins;
use mmte::predict::Incoming;
use ratatui_crossterm::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind as Kind};
use ropey::Rope;
use serde_json::{Value, json};

struct Test {
    ed: Editor,
    from_model: Receiver<Incoming>,
    dir: PathBuf,
}

impl Drop for Test {
    fn drop(&mut self) {
        self.ed.predict.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Test {
    fn new(name: &str, style: &str, text: &str, predict: &str) -> Test {
        Test::with(name, style, text, predict, &[])
    }

    fn with(name: &str, style: &str, text: &str, predict: &str, specs: &[&'static PluginSpec]) -> Test {
        let dir = std::env::temp_dir().join(format!("mmte-predict-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let names: Vec<_> = specs.iter().map(|s| s.name).collect();
        let config = format!("plugins = {names:?}\n[predict]\ndelay = 0\n{predict}\n");
        std::fs::write(dir.join("config.toml"), config).unwrap();
        let mut doc = Document::empty();
        doc.text = Rope::from_str(text);
        let mut ed = Editor::new(doc);
        ed.plugins = Plugins::new(specs);
        ed.regs.use_clipboard = false;
        let mut cfg = Config::load_with(&dir, specs);
        assert_eq!(cfg.errors, Vec::<String>::new());
        for o in "showtabline=0 nonu nornu signcolumn=no nocursorline noautocomplete mouse".split(' ') {
            cfg.options.set(o).unwrap();
        }
        cfg.options.set(&format!("editorstyle={style}")).unwrap();
        ed.apply_config(&cfg);
        ed.settle_style();
        let (tx, from_model) = channel();
        ed.predict.set_notify(std::sync::Arc::new(move |m| drop(tx.send(m))));
        Test { ed, from_model, dir }
    }

    /// Types `keys`, then lets the pause after them pass.
    fn keys(&mut self, keys: &str) {
        self.ed.predict_tick();
        self.ed.type_keys(keys);
        self.ed.predict_tick();
        std::thread::sleep(Duration::from_millis(2));
        self.ed.predict_tick();
    }

    /// Takes answers until the prediction is `want`.
    fn wait(&mut self, want: Option<&str>) {
        let end = Instant::now() + Duration::from_secs(10);
        while self.ed.prediction() != want {
            assert!(Instant::now() < end, "{:?}, not {want:?}", self.ed.prediction());
            if let Ok(m) = self.from_model.recv_timeout(Duration::from_millis(20)) {
                self.ed.prediction_arrived(m);
            }
        }
    }

    /// Takes answers until there is a message.
    fn message(&mut self) -> String {
        for _ in 0..500 {
            if let Some(m) = &self.ed.message {
                return m.text.clone();
            }
            if let Ok(m) = self.from_model.recv_timeout(Duration::from_millis(20)) {
                self.ed.prediction_arrived(m);
            }
        }
        panic!("no message");
    }

    fn text(&self) -> String {
        self.ed.doc.text.to_string()
    }

    fn screen(&mut self) -> Vec<String> {
        let mut term = ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(20, 8)).unwrap();
        term.draw(|f| mmte::ui::draw(f, &mut self.ed)).unwrap();
        let buf = term.backend().buffer();
        (0..6)
            .map(|y| (0..20).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .map(|l| l.trim_end().to_string())
            .collect()
    }
}

/// A server that gives each request's body and connection to the test.
fn server() -> (String, Receiver<(Value, TcpStream)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("url = \"http://{}/ask\"", listener.local_addr().unwrap());
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let stream = stream.unwrap();
            let mut r = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            assert_eq!(line, "POST /ask HTTP/1.1\r\n");
            while line != "\r\n" {
                line.clear();
                r.read_line(&mut line).unwrap();
                if let Some(n) = line.strip_prefix("Content-Length: ") {
                    length = n.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            r.read_exact(&mut body).unwrap();
            if tx.send((serde_json::from_slice(&body).unwrap(), stream)).is_err() {
                return;
            }
        }
    });
    (url, rx)
}

const OK: &str = "HTTP/1.1 200 OK\r\n\r\n";

fn next(asked: &Receiver<(Value, TcpStream)>) -> (Value, TcpStream) {
    asked.recv_timeout(Duration::from_secs(10)).expect("a request")
}

fn say(to: &mut TcpStream, text: &str) {
    to.write_all(text.as_bytes()).unwrap();
}

#[test]
fn asks_shows_and_takes() {
    let (url, asked) = server();
    let settings = format!("{url}\nlines_before = 1\nlines_after = 1\nsettings = {{ model = \"m\" }}");
    let mut t = Test::new("asks", "keyboard", "one\n(\ntwo\n", &settings);
    t.keys("jAa");
    let (body, mut to) = next(&asked);
    assert_eq!(
        body,
        json!({"prompt": "(a", "suffix": "\n", "model": "m", "stream": true})
    );
    say(&mut to, &format!("{OK}{{\"response\":\"b\\r\\u001b\"}}\n"));
    t.wait(Some("b"));
    say(&mut to, "{\"response\":\")\\nc\",\"done\":true}\n");
    t.wait(Some("b)\nc"));
    assert_eq!(t.text(), "one\n(a\ntwo\n");
    assert_eq!(t.screen()[..4], ["one", "(ab)", "c", "two"]);
    t.ed.type_keys("<S-Tab>");
    assert_eq!(t.text(), "one\n(ab)\nc\ntwo\n");
    assert_eq!(t.ed.prediction(), None);
    // An undo step of its own.
    t.ed.type_keys("<Esc>u");
    assert_eq!(t.text(), "one\n(a\ntwo\n");
}

#[test]
fn in_the_middle_of_a_line_and_the_mouse() {
    let (url, asked) = server();
    let mut t = Test::new("middle", "mouse", "f()\ntwo\nthree\n", &url);
    t.keys("<Right><Right>x");
    let (body, mut to) = next(&asked);
    assert_eq!(
        (&body["prompt"], &body["suffix"]),
        (&json!("f(x"), &json!(")\ntwo\nthree\n"))
    );
    say(&mut to, &format!("{OK}{{\"response\":\",\\n  y\",\"done\":true}}\n"));
    t.wait(Some(",\n  y"));
    assert_eq!(t.screen()[..4], ["f(x,", "  y)", "two", "three"]);
    for kind in [Kind::Down(MouseButton::Left), Kind::Up(MouseButton::Left)] {
        t.ed.handle_mouse(MouseEvent {
            kind,
            column: 2,
            row: 3,
            modifiers: KeyModifiers::NONE,
        });
    }
    assert_eq!((t.ed.line(), t.ed.prediction()), (2, None));
    // Without one, Shift-Tab is what it was.
    t.keys("<Tab><S-Tab>");
    next(&asked);
    t.keys("<Up><Up><End>z");
    let (_, mut to) = next(&asked);
    say(&mut to, &format!("{OK}{{\"response\":\"!\",\"done\":true}}\n"));
    t.wait(Some("!"));
    t.ed.type_keys("<S-Tab>");
    assert!(t.text().starts_with("f(x)z!\n"), "{}", t.text());
}

#[test]
fn typing_what_it_says_keeps_it() {
    let (url, asked) = server();
    let mut t = Test::new("typing", "keyboard", "\n", &url);
    t.keys("ia");
    let (_, mut to) = next(&asked);
    say(
        &mut to,
        &format!("{OK}data: {{\"choices\":[{{\"text\":\"bcd\"}}]}}\n\n"),
    );
    t.wait(Some("bcd"));
    t.keys("b");
    assert_eq!(t.ed.prediction(), Some("cd"));
    say(&mut to, "data: {\"choices\":[{\"text\":\"e\"}]}\n\ndata: [DONE]\n\n");
    t.wait(Some("cde"));
    assert!(asked.try_recv().is_err());
    // Anything else drops it and asks again.
    t.keys("x");
    assert_eq!(t.ed.prediction(), None);
    assert_eq!(next(&asked).0["prompt"], "abx");
    t.keys("<Esc>");
    assert_eq!(t.ed.prediction(), None);
}

#[test]
fn a_new_request_closes_the_last() {
    let (url, asked) = server();
    let mut t = Test::new("cancel", "keyboard", "\n", &url);
    t.keys("ia");
    let (_, mut first) = next(&asked);
    t.keys("b");
    let (_, mut second) = next(&asked);
    first.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    assert_eq!(first.read(&mut [0; 8]).unwrap_or(0), 0);
    say(&mut second, &format!("{OK}{{\"response\":\"c\",\"done\":true}}\n"));
    t.wait(Some("c"));
}

#[test]
fn errors_are_shown_once() {
    let (url, asked) = server();
    let mut t = Test::new("errors", "keyboard", "\n", &url);
    t.keys("ia");
    let why = "{\"error\":\"can't fill in\"}";
    let answer = format!("HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\n\r\n{why}", why.len());
    say(&mut next(&asked).1, &answer);
    assert_eq!(t.message(), "predictions: can't fill in");
    t.ed.message = None;
    t.keys("b");
    say(&mut next(&asked).1, &answer);
    let m = t.from_model.recv_timeout(Duration::from_secs(10)).unwrap();
    t.ed.prediction_arrived(m);
    assert!(t.ed.message.is_none());
}

#[test]
fn what_is_never_sent() {
    let (url, asked) = server();
    let mut t = Test::new("never", "keyboard", "\n", &url);
    t.ed.doc.path = Some("/x/.env".into());
    t.keys("ia");
    t.ed.doc.path = None;
    // The start of a file, and a macro.
    t.keys("<BS>");
    t.keys("<Esc>qqia");
    t.keys("<Esc>q");
    std::thread::sleep(Duration::from_millis(100));
    assert!(asked.try_recv().is_err());
    t.keys("ab");
    assert!(next(&asked).0["prompt"].as_str().unwrap().ends_with('b'));
}

#[test]
fn all_of_the_file_or_some_lines() {
    let (url, asked) = server();
    let text = "x\n".repeat(1000);
    for (lines, before, after) in [("\"all\"", 501, 500), ("3", 3, 3)] {
        let settings = format!("{url}\nlines_before = {lines}\nlines_after = {lines}");
        let mut t = Test::new(&format!("all-{before}"), "keyboard", &text, &settings);
        t.keys("501GAy");
        let body = next(&asked).0;
        let count = |k: &str| body[k].as_str().unwrap().lines().count();
        assert_eq!((count("prompt"), count("suffix")), (before, after));
    }
}

fn script(dir: &str, text: &str) -> String {
    let file = std::env::temp_dir().join(format!("mmte-predict-{}-{dir}.sh", std::process::id()));
    std::fs::write(&file, text).unwrap();
    format!("command = [\"sh\", {:?}]", file.to_str().unwrap())
}

#[test]
fn a_program_answers_by_number() {
    // Answers with the id, after one for a request that was never made.
    let program = script(
        "answers",
        r#"while read -r line; do
  case $line in *'"cancel"'*) continue;; esac
  id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
  echo '{"id":99,"response":"no","done":true}'
  echo "{\"id\":$id,\"response\":\"n$id\",\"done\":true}"
done
"#,
    );
    let mut t = Test::new("program", "keyboard", "\n", &program);
    t.keys("ia");
    t.wait(Some("n1"));
    t.keys("b");
    t.wait(Some("n2"));
}

#[test]
fn a_program_that_keeps_ending_is_given_up() {
    let mut t = Test::new("ends", "keyboard", "\n", &script("ends", "read -r line\n"));
    t.keys("i");
    for _ in 0..4 {
        t.keys("a");
        let m = t.from_model.recv_timeout(Duration::from_secs(10)).unwrap();
        t.ed.prediction_arrived(m);
    }
    assert!(t.message().contains("keeps ending"));
    t.keys("a");
    assert!(t.from_model.recv_timeout(Duration::from_millis(100)).is_err());
}

struct Upper;

impl mmte::api::Plugin for Upper {
    fn predict(&mut self, ask: &Request, answer: Answer) {
        let text = ask.before.to_uppercase();
        std::thread::spawn(move || answer.send(Ok(Reply { text, done: true })));
    }
}

static UPPER: PluginSpec = PluginSpec {
    name: "upper",
    formats: &[(
        "odd",
        Format {
            before: "pre",
            after: "post",
            text: &["out.0"],
            done: &["stop"],
            ..Format::STANDARD
        },
    )],
    new: |_| Ok(Box::new(Upper)),
    ..PluginSpec::NONE
};

#[test]
fn plugins_answer_and_bring_formats() {
    let mut t = Test::with("plugin", "keyboard", "\n", "plugin = \"upper\"", &[&UPPER]);
    t.keys("iab");
    t.wait(Some("AB"));

    let (url, asked) = server();
    let mut t = Test::with(
        "format",
        "keyboard",
        "\n",
        &format!("{url}\nformat = \"odd\""),
        &[&UPPER],
    );
    t.keys("ia");
    let (body, mut to) = next(&asked);
    assert_eq!(body, json!({"pre": "a", "post": "\n", "stream": true}));
    say(&mut to, &format!("{OK}{{\"out\":[\"z\"],\"stop\":true}}"));
    drop(to);
    t.wait(Some("z"));
}

#[test]
fn off_without_a_table() {
    let cfg = Config::load(Path::new("/nonexistent"));
    assert!(cfg.predict.is_none());
}
