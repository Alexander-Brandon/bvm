//! Predictions: what might be typed next, as dim text after the cursor. mmte has no model.
//! It asks the one that `[predict]` in config.toml names, over HTTP, as a program that
//! reads and writes lines of JSON, or through a plugin, and shows what comes back.
//!
//! One request is open at a time, and nothing waits for it. An answer is only ever text:
//! it is cleaned of codes for the terminal, and is in the file only once it is taken.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Shutdown, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::api::predict::{Answer, Format, ReadFn, Reply, Request, WriteFn};
use serde_json::{Map, Value, json};

use crate::editor::{Editor, Mode};
use crate::keys::ctrl;

const CONNECT_TIME: Duration = Duration::from_secs(2);
/// For the next piece: a server may have to load its model first.
const ANSWER_TIME: Duration = Duration::from_secs(60);
/// The most text of one prediction, in bytes.
const MAX_TEXT: usize = 64 * 1024;
/// The most of an answer that is read, the rest of its JSON included.
const MAX_ANSWER: u64 = 16 * 1024 * 1024;
/// How often a program that ended is started again.
const MAX_RESTARTS: usize = 3;

// ---- config ---------------------------------------------------------------------

/// How much of the file goes along, in lines; `None` is all of it.
type Lines = Option<usize>;

/// [`Format`], or its names from config.toml.
#[derive(Debug, Clone)]
struct Names {
    before: String,
    after: String,
    path: Option<String>,
    language: Option<String>,
    text: Vec<String>,
    done: Vec<String>,
    write: Option<WriteFn>,
    read: Option<ReadFn>,
}

impl From<Format> for Names {
    fn from(f: Format) -> Names {
        let all = |l: &[&str]| l.iter().map(|s| s.to_string()).collect();
        Names {
            before: f.before.into(),
            after: f.after.into(),
            path: f.path.map(Into::into),
            language: f.language.map(Into::into),
            text: all(f.text),
            done: all(f.done),
            write: f.write,
            read: f.read,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Url {
    host: String,
    port: u16,
    path: String,
}

impl Url {
    fn parse(url: &str) -> Result<Url, String> {
        if url.starts_with("https://") {
            return Err("https:// isn't supported: use a command or a plugin for that server".into());
        }
        let rest = url.strip_prefix("http://").ok_or("url must start with http://")?;
        if rest.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err("url can't have spaces in it".into());
        }
        let (place, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let port_at = match place.rfind(']') {
            // An IPv6 address has colons of its own.
            Some(end) => place[end..].find(':').map(|i| end + i),
            None => place.find(':'),
        };
        let (host, port) = match port_at {
            Some(i) => (&place[..i], place[i + 1..].parse().map_err(|_| "url has a bad port")?),
            None => (place, 80),
        };
        if host.is_empty() || host.contains(['@', '?', '#']) {
            return Err("url must be http://host:port/path".into());
        }
        Ok(Url {
            host: host.into(),
            port,
            path: if path.is_empty() { "/".into() } else { path.into() },
        })
    }

    /// The host without the brackets of an IPv6 address.
    fn name(&self) -> &str {
        self.host.trim_start_matches('[').trim_end_matches(']')
    }

    fn is_local(&self) -> bool {
        self.name() == "localhost" || self.name().parse::<IpAddr>().is_ok_and(|a| a.is_loopback())
    }
}

#[derive(Debug, Clone)]
enum Via {
    Url(Url),
    Command(Vec<String>),
    Plugin(String),
}

/// config.toml's `[predict]`.
#[derive(Debug, Clone)]
pub struct Settings {
    via: Via,
    names: Names,
    delay: Duration,
    lines_before: Lines,
    lines_after: Lines,
    exclude: Vec<String>,
    settings: toml::Table,
}

/// Reads `[predict]`. `formats` are those of the plugins that are on, and `plugins` their names.
pub(crate) fn parse(v: &toml::Value, formats: &[(&str, Format)], plugins: &[String]) -> Result<Settings, String> {
    let t = v.as_table().ok_or("must be a table")?;
    let string = |v: &toml::Value, k: &str| v.as_str().map(str::to_string).ok_or(format!("{k} must be a string"));
    let strings = |v: &toml::Value, k: &str| {
        let list = v
            .as_array()
            .and_then(|a| a.iter().map(|s| s.as_str().map(str::to_string)).collect());
        list.ok_or(format!("{k} must be a list of strings"))
    };
    let lines = |v: &toml::Value, k: &str, least: i64| match (v.as_integer(), v.as_str()) {
        (Some(n), _) if n >= least => Ok(Some(n as usize)),
        (_, Some("all")) => Ok(None),
        _ => Err(format!("{k} must be a number from {least} up, or \"all\"")),
    };
    let mut via = Vec::new();
    let mut names = None;
    let mut fields = None;
    let mut out = Settings {
        via: Via::Command(Vec::new()),
        names: Format::STANDARD.into(),
        delay: Duration::from_millis(150),
        lines_before: Some(200),
        lines_after: Some(50),
        exclude: [".env", ".env.*", "*.pem", "*.key"].map(String::from).to_vec(),
        settings: toml::Table::new(),
    };
    for (key, v) in t {
        match key.as_str() {
            "url" => via.push(Via::Url(Url::parse(&string(v, key)?)?)),
            "command" => {
                let command: Vec<String> = strings(v, key)?;
                if command.first().is_none_or(String::is_empty) {
                    return Err("command must name a program".into());
                }
                via.push(Via::Command(command));
            }
            "plugin" => {
                let name = string(v, key)?;
                if !plugins.contains(&name) {
                    return Err(format!("plugin {name:?} isn't in plugins"));
                }
                via.push(Via::Plugin(name));
            }
            "format" => {
                let name = string(v, key)?;
                let format = formats.iter().find(|(n, _)| *n == name);
                names = Some(
                    format
                        .ok_or(format!("no plugin that is on has a format called {name:?}"))?
                        .1,
                );
            }
            "delay" => match v.as_integer() {
                Some(n @ 0..=10_000) => out.delay = Duration::from_millis(n as u64),
                _ => return Err("delay must be 0 to 10000 milliseconds".into()),
            },
            "lines_before" => out.lines_before = lines(v, key, 1)?,
            "lines_after" => out.lines_after = lines(v, key, 0)?,
            "exclude" => out.exclude = strings(v, key)?,
            "settings" => out.settings = v.as_table().ok_or("settings must be a table")?.clone(),
            "fields" => fields = Some(v.as_table().ok_or("fields must be a table")?),
            _ => return Err(format!("unknown key {key:?}")),
        }
    }
    let one = "needs one of url, command and plugin";
    out.via = via.pop().filter(|_| via.is_empty()).ok_or(one)?;
    if (names.is_some() || fields.is_some()) && !matches!(out.via, Via::Url(_)) {
        return Err("format and fields are for a url".into());
    }
    if names.is_some() && fields.is_some() {
        return Err("format and fields can't both be set".into());
    }
    if let Some(f) = names {
        out.names = f.into();
    }
    for (key, v) in fields.into_iter().flatten() {
        let name = string(v, key)?;
        match key.as_str() {
            "before" => out.names.before = name,
            "after" => out.names.after = name,
            "path" => out.names.path = Some(name),
            "language" => out.names.language = Some(name),
            "text" => out.names.text = vec![name],
            "done" => out.names.done = vec![name],
            _ => return Err(format!("unknown field {key:?}")),
        }
    }
    Ok(out)
}

/// Whether `pattern`, where `*` is any text and `?` any char, is all of `text`. Case is
/// ignored, as some disks do.
fn matches(pattern: &str, text: &str) -> bool {
    let lower = |s: &str| s.to_lowercase().chars().collect::<Vec<_>>();
    let (p, t) = (lower(pattern), lower(text));
    let (mut i, mut j) = (0, 0);
    // After the last `*`, and how far that has reached.
    let mut star = None;
    while j < t.len() {
        if i < p.len() && p[i] == '*' {
            star = Some((i + 1, j));
            i += 1;
        } else if i < p.len() && (p[i] == '?' || p[i] == t[j]) {
            (i, j) = (i + 1, j + 1);
        } else if let Some((after, reached)) = star {
            star = Some((after, reached + 1));
            (i, j) = (after, reached + 1);
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

impl Settings {
    /// `path` is never sent. The file a link leads to counts too.
    fn excludes(&self, path: &Path) -> bool {
        let real = std::fs::canonicalize(path).ok();
        [Some(path), real.as_deref()].into_iter().flatten().any(|p| {
            let name = p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
            let all = p.to_string_lossy();
            self.exclude.iter().any(|x| matches(x, &name) || matches(x, &all))
        })
    }

    /// The request as JSON, by the server's names.
    fn body(&self, ask: &Request, for_server: bool) -> Map<String, Value> {
        let mut body: Map<String, Value> = self
            .settings
            .iter()
            .map(|(k, v)| (k.clone(), crate::languages::toml_to_json(v)))
            .collect();
        body.entry("stream").or_insert(Value::Bool(true));
        for (name, value) in [(&self.names.path, &ask.path), (&self.names.language, &ask.language)] {
            if let Some(name) = name {
                body.insert(name.clone(), json!(value));
            }
        }
        // Without text after the cursor a server can take the text before it for a chat
        // message, and answer that.
        let after = if for_server && ask.after.is_empty() {
            "\n"
        } else {
            &ask.after
        };
        body.insert(self.names.after.clone(), after.into());
        body.insert(self.names.before.clone(), ask.before.as_str().into());
        body
    }
}

// ---- answers --------------------------------------------------------------------

/// The value at `path`, such as `choices.0.text`.
fn at<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(v, |v, part| match v {
        Value::Array(a) => a.get(part.parse::<usize>().ok()?),
        v => v.get(part),
    })
}

/// The message of an answer's `error`: text, or an object with a `message`.
fn error_in(v: &Value) -> Option<String> {
    let e = v.get("error").filter(|e| !e.is_null())?;
    let text = e.as_str().or_else(|| e.get("message")?.as_str());
    Some(text.map_or_else(|| e.to_string(), str::to_string))
}

impl Names {
    fn reply(&self, v: &Value) -> Result<Reply, String> {
        if let Some(e) = error_in(v) {
            return Err(e);
        }
        let text = self.text.iter().find_map(|p| at(v, p)?.as_str());
        let done = self.done.iter().filter_map(|p| at(v, p));
        Ok(Reply {
            text: text.unwrap_or_default().to_string(),
            done: done.into_iter().any(|d| d.is_string() || *d == Value::Bool(true)),
        })
    }
}

/// Something about request `id`.
#[derive(Debug)]
pub struct Incoming {
    id: u64,
    what: What,
}

#[derive(Debug)]
enum What {
    Reply(Reply),
    Error(String),
    /// Nothing more comes, though the answer didn't say so.
    Over,
    /// The program with this number ended.
    Ended(u64),
}

pub type Notify = Arc<dyn Fn(Incoming) + Send + Sync>;

// ---- over HTTP ------------------------------------------------------------------

/// Bytes sent in chunks, each after its length.
struct Chunked<R> {
    from: R,
    left: u64,
    over: bool,
}

impl<R: BufRead> Read for Chunked<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.left == 0 && !self.over {
            let mut line = short_line(&mut self.from)?;
            if line.is_empty() {
                // The end of the chunk before.
                line = short_line(&mut self.from)?;
            }
            let size = line.split(';').next().unwrap_or_default().trim();
            self.left = u64::from_str_radix(size, 16).map_err(io::Error::other)?;
            self.over = self.left == 0;
        }
        if self.over {
            return Ok(0);
        }
        let most = buf.len().min(self.left.min(usize::MAX as u64) as usize);
        let n = self.from.read(&mut buf[..most])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n as u64;
        Ok(n)
    }
}

/// A line of the head of an answer, or of a chunk.
fn short_line(r: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    if r.take(16 * 1024).read_line(&mut line)? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(line.trim_end().to_string())
}

/// The connection of a request, for closing it from outside.
#[derive(Default)]
struct Line {
    closed: bool,
    stream: Option<TcpStream>,
}

fn connect(url: &Url) -> io::Result<TcpStream> {
    let mut last = io::Error::other("no such host");
    for addr in (url.name(), url.port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, CONNECT_TIME) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Sends `body` and hands `tell` each piece of the answer until that returns `false`.
fn post(
    url: &Url,
    body: &str,
    names: &Names,
    line: &Mutex<Line>,
    tell: &dyn Fn(Result<Reply, String>) -> bool,
) -> Result<(), String> {
    let place = format!("{}:{}", url.host, url.port);
    let stream = connect(url).map_err(|e| format!("can't reach {place}: {e}"))?;
    let failed = |e: io::Error| format!("{place}: {e}");
    let _ = stream.set_nodelay(true);
    stream.set_read_timeout(Some(ANSWER_TIME)).map_err(failed)?;
    stream.set_write_timeout(Some(ANSWER_TIME)).map_err(failed)?;
    {
        let mut line = line.lock().unwrap_or_else(|e| e.into_inner());
        if line.closed {
            return Ok(());
        }
        line.stream = Some(stream.try_clone().map_err(failed)?);
    }
    let head = format!(
        "POST {} HTTP/1.1\r\nHost: {place}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n",
        url.path,
        body.len()
    );
    (&stream).write_all(head.as_bytes()).map_err(failed)?;
    (&stream).write_all(body.as_bytes()).map_err(failed)?;

    let mut r = BufReader::new(&stream);
    let mut status = short_line(&mut r).map_err(failed)?;
    let (mut chunked, mut length);
    loop {
        (chunked, length) = (false, None);
        for _ in 0..200 {
            let header = short_line(&mut r).map_err(failed)?;
            let Some((name, value)) = header.split_once(':') else {
                break;
            };
            match name.to_ascii_lowercase().as_str() {
                "transfer-encoding" => chunked = value.to_ascii_lowercase().contains("chunked"),
                "content-length" => length = value.trim().parse::<u64>().ok(),
                _ => {}
            }
        }
        // 100 Continue and the like come before the real one.
        if !status.split(' ').nth(1).is_some_and(|code| code.starts_with('1')) {
            break;
        }
        status = short_line(&mut r).map_err(failed)?;
    }
    let body: Box<dyn Read> = if chunked {
        Box::new(Chunked {
            from: r,
            left: 0,
            over: false,
        })
    } else {
        Box::new(r.take(length.unwrap_or(MAX_ANSWER)))
    };
    let body = BufReader::new(body.take(MAX_ANSWER));
    let (_, status) = status.split_once(' ').ok_or(format!("{place} doesn't speak HTTP"))?;
    if !status.starts_with('2') {
        let mut text = String::new();
        let _ = body.take(MAX_TEXT as u64).read_to_string(&mut text);
        let why = serde_json::from_str(&text).ok().and_then(|v| error_in(&v));
        return Err(why.unwrap_or(format!("{place} answered {status}")));
    }
    read_answer(body, names, tell).map_err(failed)
}

/// Reads an answer: lines of JSON, with `data:` before each or not, or one JSON value.
fn read_answer(mut body: impl BufRead, names: &Names, tell: &dyn Fn(Result<Reply, String>) -> bool) -> io::Result<()> {
    // Lines that aren't JSON by themselves.
    let mut rest = String::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        if body.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim();
        let data = text.strip_prefix("data:").map(str::trim);
        if data == Some("[DONE]") {
            tell(Ok(Reply {
                done: true,
                ..Default::default()
            }));
            return Ok(());
        }
        let skip = [":", "event:", "id:", "retry:"].iter().any(|p| text.starts_with(p));
        let text = data.unwrap_or(text);
        if text.is_empty() || skip {
            continue;
        }
        let reply = match names.read {
            Some(read) => read(text),
            None => match serde_json::from_str::<Value>(text) {
                Ok(v) if v.is_object() && rest.is_empty() => names.reply(&v),
                _ => {
                    rest.push_str(text);
                    rest.push('\n');
                    continue;
                }
            },
        };
        let over = reply.as_ref().map_or(true, |r| r.done);
        if !tell(reply) || over {
            return Ok(());
        }
    }
    if !rest.is_empty() {
        let whole = serde_json::from_str::<Value>(&rest);
        tell(
            whole
                .map_err(|_| "the answer isn't JSON".to_string())
                .and_then(|v| names.reply(&v)),
        );
    }
    Ok(())
}

// ---- a program ------------------------------------------------------------------

struct Program {
    number: u64,
    child: Child,
    /// Lines for it to read. There is room for a few: one that doesn't read gets no more.
    lines: mpsc::SyncSender<String>,
}

impl Program {
    fn start(command: &[String], tools: &[PathBuf], log: Option<&Path>, notify: Notify) -> Result<Program, String> {
        static NUMBER: AtomicU64 = AtomicU64::new(1);
        let name = &command[0];
        let program = crate::languages::find_program(name, tools).ok_or(format!("{name}: not found on PATH"))?;
        let stderr = log
            .and_then(|f| {
                crate::fsutil::private_dir(f.parent()?).ok()?;
                std::fs::File::create(f).ok()
            })
            .map_or(Stdio::null(), Stdio::from);
        let mut child = Command::new(program)
            .args(&command[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()
            .map_err(|e| format!("{name}: {e}"))?;
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let mut stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let (lines, to_write) = mpsc::sync_channel::<String>(8);
        std::thread::spawn(move || {
            for line in to_write {
                if stdin.write_all(line.as_bytes()).and_then(|()| stdin.flush()).is_err() {
                    return;
                }
            }
        });
        std::thread::spawn(move || {
            let names = Names::from(Format::STANDARD);
            let mut from = BufReader::new(stdout);
            let mut line = Vec::new();
            loop {
                line.clear();
                // A line past the limit is cut, and then isn't JSON.
                match (&mut from).take(MAX_ANSWER).read_until(b'\n', &mut line) {
                    Ok(n) if n > 0 => {}
                    _ => break,
                }
                let Ok(v) = serde_json::from_slice::<Value>(&line) else {
                    continue;
                };
                let Some(id) = v.get("id").and_then(Value::as_u64) else {
                    continue;
                };
                let what = names.reply(&v).map_or_else(What::Error, What::Reply);
                notify(Incoming { id, what });
            }
            notify(Incoming {
                id: 0,
                what: What::Ended(number),
            });
        });
        Ok(Program { number, child, lines })
    }

    /// Closes its input, which says that it is over, and ends it if it goes on.
    fn stop(self) {
        let Program { mut child, lines, .. } = self;
        drop(lines);
        for _ in 0..20 {
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

// ---- in the editor --------------------------------------------------------------

/// A prediction, as far as it has come.
struct Guess {
    id: u64,
    text: String,
    /// Chars of it that were typed since.
    typed: usize,
    done: bool,
}

/// The file, its version, its length and the cursor: what a prediction is for.
type Seen = (u64, u64, usize, usize);

#[derive(Default)]
pub struct Predict {
    cfg: Option<Settings>,
    notify: Option<Notify>,
    last_id: u64,
    /// The one request that is wanted, for threads to look at: 0 is none.
    wanted: Arc<AtomicU64>,
    line: Arc<Mutex<Line>>,
    program: Option<Program>,
    restarts: usize,
    /// It can't work until the config is read again.
    broken: bool,
    guess: Option<Guess>,
    seen: Seen,
    due: Option<Instant>,
    /// The last thing that went wrong, which is said once.
    problem: Option<String>,
    warned: bool,
    /// Where it was drawn: its window's text, the cursor's row, and the rows it added.
    pub(crate) drawn: Option<(ratatui_core::layout::Rect, u16, u16)>,
}

/// Without `\r` and what a terminal could take for a code.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect()
}

impl Predict {
    /// Nothing is asked before there is somewhere for answers to go.
    pub fn set_notify(&mut self, notify: Notify) {
        self.notify = Some(notify);
    }

    pub(crate) fn configure(&mut self, cfg: Option<Settings>) {
        self.drop_guess();
        if let Some(p) = self.program.take() {
            std::thread::spawn(|| p.stop());
        }
        self.cfg = cfg;
        self.due = None;
        (self.restarts, self.broken, self.problem) = (0, false, None);
    }

    pub fn stop(&mut self) {
        self.drop_guess();
        if let Some(p) = self.program.take() {
            p.stop();
        }
    }

    pub(crate) fn due(&self) -> Option<Instant> {
        self.due
    }

    /// Forgets the prediction, and tells the model if it is still at it.
    fn drop_guess(&mut self) {
        let Some(g) = self.guess.take() else { return };
        self.wanted.store(0, Ordering::SeqCst);
        if g.done {
            return;
        }
        let line = std::mem::take(&mut self.line);
        let mut line = line.lock().unwrap_or_else(|e| e.into_inner());
        line.closed = true;
        if let Some(s) = line.stream.take() {
            let _ = s.shutdown(Shutdown::Both);
        }
        if let Some(p) = &self.program {
            let _ = p.lines.try_send(format!("{}\n", json!({"cancel": g.id})));
        }
    }
}

impl Editor {
    /// This is a place and a moment for predictions.
    fn predicts(&self) -> bool {
        self.predict.cfg.is_some()
            && self.predict.notify.is_some()
            && !self.predict.broken
            && self.mode == Mode::Insert
            && self.cursor_count() == 1
            && self.recording.is_none()
            && self.replaying == 0
            && self.insert_pending.is_none()
            && self.confirm.is_none()
            && self.ide.menu.is_none()
            && self.focused_pane().is_none()
            && !self.listing_active()
            && self.live_diff().is_none()
            && self.selection().is_none()
    }

    fn seen_now(&self) -> Seen {
        (self.doc.id, self.doc.version, self.doc.text.len_chars(), self.cursor)
    }

    /// Follows what happened to the text since the last call. A prediction stays when
    /// what was typed is what it says next.
    fn follow_prediction(&mut self) {
        let now = self.seen_now();
        let then = std::mem::replace(&mut self.predict.seen, now);
        if !self.predicts() {
            self.predict.drop_guess();
            self.predict.due = None;
            return;
        }
        if now == then {
            return;
        }
        if now.0 != then.0 || now.1 == then.1 {
            // Another file, or only the cursor moved.
            self.predict.drop_guess();
            self.predict.due = None;
            return;
        }
        let typed = now.3.checked_sub(then.3).filter(|n| *n > 0 && now.2 == then.2 + n);
        if let (Some(n), Some(g)) = (typed, &mut self.predict.guess) {
            let next = g.text.chars().skip(g.typed).take(n);
            if next.eq(self.doc.text.slice(then.3..now.3).chars()) {
                g.typed += n;
                if !g.done || g.typed < g.text.chars().count() {
                    return;
                }
            }
        }
        self.predict.drop_guess();
        let delay = self.predict.cfg.as_ref().map(|c| c.delay).unwrap_or_default();
        self.predict.due = Some(Instant::now() + delay);
    }

    /// Between keys: follows the text, and asks when typing has stopped.
    pub fn predict_tick(&mut self) {
        self.follow_prediction();
        if self.predict.due.is_some_and(|d| d <= Instant::now()) {
            self.predict.due = None;
            self.ask_prediction();
        }
    }

    fn prediction_request(&self, cfg: &Settings) -> Option<Request> {
        let path = self.doc.path.as_deref();
        if path.is_some_and(|p| cfg.excludes(p)) {
            return None;
        }
        let (line, text) = (self.line(), &self.doc.text);
        let from = match cfg.lines_before {
            Some(n) => self.doc.line_start((line + 1).saturating_sub(n)),
            None => 0,
        };
        let to = match cfg.lines_after {
            Some(0) => self.cursor,
            Some(n) if n < text.len_lines() - line => text.line_to_char(line + n),
            _ => text.len_chars(),
        };
        let ask = Request {
            before: text.slice(from..self.cursor).to_string(),
            after: text.slice(self.cursor..to).to_string(),
            path: path.map(crate::ide::rel_path),
            language: self.language.clone(),
            cut_before: from > 0,
            cut_after: to < text.len_chars(),
        };
        (!ask.before.is_empty()).then_some(ask)
    }

    fn ask_prediction(&mut self) {
        let Some(cfg) = self.predict.cfg.clone() else { return };
        let Some(notify) = self.predict.notify.clone() else {
            return;
        };
        let Some(ask) = self.prediction_request(&cfg) else {
            return;
        };
        let p = &mut self.predict;
        p.last_id += 1;
        let id = p.last_id;
        p.wanted.store(id, Ordering::SeqCst);
        p.guess = Some(Guess {
            id,
            text: String::new(),
            typed: 0,
            done: false,
        });
        let wanted = p.wanted.clone();
        let tell = move |reply: Result<Reply, String>| {
            let still = wanted.load(Ordering::SeqCst) == id;
            if still {
                let what = reply.map_or_else(What::Error, What::Reply);
                notify(Incoming { id, what });
            }
            still
        };
        match &cfg.via {
            Via::Url(url) => {
                if !url.is_local() && !std::mem::replace(&mut p.warned, true) {
                    let host = url.name().to_string();
                    self.info(format!("Predictions send this code to {host}, unencrypted"));
                }
                let p = &mut self.predict;
                let body = match cfg.names.write {
                    Some(write) => write(&ask, &cfg.settings),
                    None => Value::Object(cfg.body(&ask, true)).to_string(),
                };
                p.line = Arc::default();
                let (url, names, line) = (url.clone(), cfg.names.clone(), p.line.clone());
                let notify = p.notify.clone();
                std::thread::spawn(move || {
                    if let Err(e) = post(&url, &body, &names, &line, &tell) {
                        tell(Err(e));
                    } else if let Some(notify) = notify {
                        notify(Incoming { id, what: What::Over });
                    }
                });
            }
            Via::Command(command) => {
                if p.program.is_none() {
                    let log = self.state_dir.as_ref().map(|d| d.join("predict/program.log"));
                    let notify = p.notify.clone().expect("checked");
                    match Program::start(command, &self.lsp.tool_path, log.as_deref(), notify) {
                        Ok(program) => p.program = Some(program),
                        Err(e) => {
                            p.broken = true;
                            return self.prediction_failed(e);
                        }
                    }
                }
                let mut body = cfg.body(&ask, false);
                body.insert("id".into(), id.into());
                body.insert(
                    "file".into(),
                    json!({
                        "path": ask.path,
                        "language": ask.language,
                        "cut_before": ask.cut_before,
                        "cut_after": ask.cut_after,
                    }),
                );
                let line = format!("{}\n", Value::Object(body));
                let sent = p.program.as_ref().is_some_and(|p| p.lines.try_send(line).is_ok());
                if !sent {
                    self.prediction_failed(format!("{} doesn't read what it is asked", command[0]));
                }
            }
            Via::Plugin(name) => match self.plugins.enabled(name) {
                Some(i) => self.call_plugin(i, |p, _| p.predict(&ask, Answer::new(tell))),
                None => self.prediction_failed(format!("plugin {name} isn't on")),
            },
        }
    }

    /// Says what went wrong, once for as long as it is the same.
    fn prediction_failed(&mut self, why: String) {
        self.predict.drop_guess();
        let why = clean(&why).replace('\n', " ");
        if self.predict.problem.as_ref() != Some(&why) {
            // Not `error`, which stops a macro: this isn't about a command.
            self.message = Some(crate::editor::Message {
                text: format!("predictions: {why}"),
                error: true,
            });
            self.predict.problem = Some(why);
        }
    }

    /// Something came from the model.
    pub fn prediction_arrived(&mut self, msg: Incoming) {
        if let What::Ended(number) = msg.what {
            return self.predictor_ended(number);
        }
        self.follow_prediction();
        let Some(g) = self.predict.guess.as_mut().filter(|g| g.id == msg.id && !g.done) else {
            return;
        };
        match msg.what {
            What::Reply(reply) => {
                g.text.push_str(&clean(&reply.text));
                g.done = reply.done;
                let mut cut = g.text.len() > MAX_TEXT;
                if cut {
                    let end = (0..=MAX_TEXT).rev().find(|i| g.text.is_char_boundary(*i));
                    g.text.truncate(end.unwrap_or(0));
                }
                cut &= !g.done;
                let nothing = g.done && g.text.chars().count() <= g.typed;
                self.predict.problem = None;
                if nothing {
                    self.predict.drop_guess();
                } else if cut {
                    // Stops the model, but keeps what there is.
                    let g = self.predict.guess.take().expect("there");
                    self.predict.guess = Some(Guess {
                        text: String::new(),
                        ..g
                    });
                    self.predict.drop_guess();
                    self.predict.guess = Some(Guess { done: true, ..g });
                }
            }
            What::Error(e) => self.prediction_failed(e),
            What::Over => {
                g.done = true;
                if g.text.chars().count() <= g.typed {
                    self.predict.drop_guess();
                }
            }
            What::Ended(_) => {}
        }
    }

    fn predictor_ended(&mut self, number: u64) {
        let p = &mut self.predict;
        if p.program.as_ref().is_none_or(|p| p.number != number) {
            return;
        }
        if let Some(mut program) = p.program.take() {
            let _ = program.child.wait();
        }
        p.restarts += 1;
        // The next request starts it again.
        if p.restarts > MAX_RESTARTS {
            p.broken = true;
            self.prediction_failed("the program keeps ending, so no more are asked for".into());
        } else if self.predict.guess.as_ref().is_some_and(|g| !g.done) {
            self.predict.drop_guess();
        }
    }

    /// What is left of the prediction at the cursor.
    pub fn prediction(&self) -> Option<&str> {
        let g = self.predict.guess.as_ref()?;
        if self.predict.seen != self.seen_now() || !self.predicts() {
            return None;
        }
        let from = g.text.char_indices().nth(g.typed)?.0;
        Some(&g.text[from..])
    }

    /// Shift-Tab: puts the prediction in the file, as an undo step of its own. Returns
    /// whether there was one.
    pub(crate) fn take_prediction(&mut self) -> bool {
        self.follow_prediction();
        let Some(text) = self.prediction().map(str::to_string) else {
            return false;
        };
        self.predict.drop_guess();
        self.ide.completion = None;
        self.doc.commit();
        self.doc.begin(self.cursor);
        self.type_text(&text);
        self.doc.commit();
        self.doc.begin(self.cursor);
        // `.` types it again as it is, with no indent or closing bracket added.
        if let Some(s) = &mut self.insert {
            s.keys.extend(text.chars().flat_map(|c| [ctrl('v'), c]));
        }
        true
    }

    /// Where `at` was on screen before a prediction moved the lines below it down.
    pub(crate) fn without_prediction(&self, mut at: ratatui_core::layout::Position) -> ratatui_core::layout::Position {
        if let Some((area, y, rows)) = self.predict.drawn {
            if area.contains(at) && at.y > y {
                at.y -= rows.min(at.y - y);
            }
        }
        at
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn standard() -> Names {
        Format::STANDARD.into()
    }

    fn read(body: &str, names: &Names) -> Vec<Result<Reply, String>> {
        let got = RefCell::new(Vec::new());
        read_answer(body.as_bytes(), names, &|r| {
            got.borrow_mut().push(r);
            true
        })
        .unwrap();
        got.into_inner()
    }

    fn piece(text: &str, done: bool) -> Result<Reply, String> {
        Ok(Reply {
            text: text.into(),
            done,
        })
    }

    #[test]
    fn reads_both_common_formats() {
        let lines = "{\"response\":\"a\",\"done\":false}\n{\"response\":\"b\",\"thinking\":\"x\",\"done\":true}\n{\"response\":\"c\"}\n";
        assert_eq!(read(lines, &standard()), [piece("a", false), piece("b", true)]);
        let events = ": hi\nevent: x\ndata: {\"choices\":[{\"text\":\"a\",\"finish_reason\":null}]}\n\n\
                      data: {\"choices\":[],\"usage\":{}}\n\ndata: [DONE]\n\n";
        assert_eq!(
            read(events, &standard()),
            [piece("a", false), piece("", false), piece("", true)]
        );
        let whole = "{\n  \"choices\": [\n    {\"text\": \"a\", \"finish_reason\": \"stop\"}\n  ]\n}";
        assert_eq!(read(whole, &standard()), [piece("a", true)]);
        for e in ["{\"error\":\"no model\"}", "{\"error\":{\"message\":\"no model\"}}"] {
            assert_eq!(read(e, &standard()), [Err("no model".to_string())]);
        }
        assert_eq!(read("<html>", &standard()), [Err("the answer isn't JSON".to_string())]);
    }

    #[test]
    fn chunks_are_put_together() {
        let from = BufReader::new("4\r\n{\"a\"\r\n3;x=y\r\n:1}\r\n0\r\n\r\n".as_bytes());
        let mut text = String::new();
        let mut r = Chunked {
            from,
            left: 0,
            over: false,
        };
        r.read_to_string(&mut text).unwrap();
        assert_eq!(text, "{\"a\":1}");
        let mut cut = Chunked {
            from: BufReader::new("9\r\nabc".as_bytes()),
            left: 0,
            over: false,
        };
        assert!(cut.read_to_string(&mut text).is_err());
    }

    #[test]
    fn urls() {
        let u = Url::parse("http://[::1]:8080/a/b?c=1").unwrap();
        assert_eq!(
            (u.name(), u.port, u.path.as_str(), u.is_local()),
            ("::1", 8080, "/a/b?c=1", true)
        );
        let u = Url::parse("http://example.test").unwrap();
        assert_eq!((u.port, u.path.as_str(), u.is_local()), (80, "/", false));
        assert!(Url::parse("http://localhost:1/x").unwrap().is_local());
        for bad in [
            "https://a/b",
            "a/b",
            "http://",
            "http://a:b/",
            "http://u@a/",
            "http://a/b\r\nX: y",
        ] {
            assert!(Url::parse(bad).is_err(), "{bad}");
        }
    }

    fn config(text: &str) -> Result<Settings, String> {
        parse(&toml::Value::Table(text.parse().unwrap()), &[], &[])
    }

    #[test]
    fn config_problems() {
        for (text, why) in [
            ("", "one of url"),
            ("url = \"http://a/\"\ncommand = [\"x\"]", "one of url"),
            ("command = []", "name a program"),
            ("plugin = \"x\"", "isn't in plugins"),
            ("url = \"http://a/\"\nformat = \"x\"", "no plugin"),
            ("command = [\"x\"]\nfields = { text = \"t\" }", "for a url"),
            ("url = \"http://a/\"\nlines_before = 0", "\"all\""),
            ("url = \"http://a/\"\nlines_after = \"some\"", "\"all\""),
            ("url = \"http://a/\"\nmodel = \"m\"", "unknown key"),
        ] {
            let e = config(text).unwrap_err();
            assert!(e.contains(why), "{text}: {e}");
        }
        let c = config("command = [\"x\"]\nlines_before = \"all\"\nlines_after = 0").unwrap();
        assert_eq!((c.lines_before, c.lines_after), (None, Some(0)));
    }

    #[test]
    fn requests() {
        let c = config(
            "url = \"http://a/\"\n[fields]\nbefore = \"pre\"\npath = \"file\"\n[settings]\nmodel = \"m\"\nsuffix = \"no\"\noptions = { n = 1 }",
        )
        .unwrap();
        let ask = Request {
            before: "a".into(),
            path: Some("f.x".into()),
            ..Default::default()
        };
        assert_eq!(
            Value::Object(c.body(&ask, true)),
            json!({"pre": "a", "suffix": "\n", "file": "f.x", "model": "m", "options": {"n": 1}, "stream": true})
        );
        assert_eq!(c.body(&ask, false)["suffix"], "");
    }

    #[test]
    fn excluded_files() {
        let c = config("command = [\"x\"]").unwrap();
        for no in ["/a/.env", "/a/.env.local", "KEYS/My.PEM", "x.key"] {
            assert!(c.excludes(Path::new(no)), "{no}");
        }
        for yes in ["/a/env", "a.key.rs", "/a/.environment"] {
            assert!(!c.excludes(Path::new(yes)), "{yes}");
        }
        assert!(matches("*/private/*", "/x/private/y") && matches("a?c", "abc") && !matches("a?c", "ac"));
        assert!(matches("*a*b", "xaxbxb") && !matches("*a*b", "xaxbx"));
    }
}
