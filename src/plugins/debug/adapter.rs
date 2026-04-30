//! The connection to a debug adapter: a program that controls the one being
//! debugged, and speaks the Debug Adapter Protocol over its stdin and stdout.
//!
//! As with language servers, a writer thread owns the adapter's stdin and a reader
//! thread hands each message to the main loop through a callback. Only the main loop
//! touches [`Adapter`], so it needs no locks.
//!
//! The order of a session: [`Event::Ready`], then the caller asks for `launch`, then
//! [`Event::Configure`], when breakpoints are sent and `configurationDone` ends the
//! setup. Dropping an [`Adapter`] ends it and the program it started.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How long an adapter gets to end its program and itself before it is killed.
const GRACE: Duration = Duration::from_secs(1);
/// The longest message read; a longer one means the stream is broken.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;
/// The longest header line, for the same reason.
const MAX_LINE: u64 = 64 * 1024;

/// What the reader thread sends to the main loop, for [`Adapter::receive`].
#[derive(Debug)]
pub struct Incoming {
    /// The [`Adapter::id`] it is from.
    adapter: u64,
    /// `None` when the adapter closed its stdout: it ended.
    msg: Option<Value>,
}

/// What the debugger must act on.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The adapter said what it can do ([`Adapter::can`]): `launch` can be asked for.
    Ready,
    /// The adapter takes breakpoints now, until `configurationDone`.
    Configure,
    /// The answer to the request with this number.
    Reply {
        seq: i64,
        command: String,
        result: Result<Value, String>,
    },
    /// Anything else that happened, such as `stopped`, `output` or `exited`.
    Happened { name: String, body: Value },
    /// The adapter wants a program run in a terminal, and waits for [`Adapter::ran`].
    Terminal {
        request: i64,
        args: Vec<String>,
        dir: PathBuf,
        /// To add to the environment, or without a value to take from it.
        env: Vec<(String, Option<String>)>,
    },
    /// The adapter is gone. An error unless it was asked to stop.
    Ended { error: Option<String> },
}

pub struct Adapter {
    /// Different for every adapter started, so a late message from an old one
    /// can't be taken for a new one's.
    pub id: u64,
    /// The command, for messages.
    pub name: String,
    /// What the adapter can do, from its first answer.
    caps: Value,
    ready: bool,
    /// Requests made before it was ready, sent once it is.
    queued: Vec<Value>,
    /// `None` once closed.
    out: Option<Sender<Vec<u8>>>,
    child: Child,
    next_seq: i64,
    /// Requests without an answer yet, and what each asked for.
    pending: HashMap<i64, String>,
    /// The process of the program the adapter started, while it runs.
    program: Option<i32>,
    /// mmte started that in a terminal, so nothing ends with the adapter by itself.
    terminal: bool,
    stopping: bool,
    ended: bool,
}

impl Adapter {
    /// Starts an adapter in `dir`. What it prints as errors goes to the file `log`.
    pub fn start(
        command: &str,
        args: &[String],
        dir: &Path,
        log: Option<File>,
        notify: impl Fn(Incoming) + Send + Sync + 'static,
    ) -> Result<Adapter, String> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let program = find_program(command, &path).ok_or_else(|| format!("{command}: not found"))?;
        let mut child = Command::new(program)
            .args(args)
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(log.map_or(Stdio::null(), Stdio::from))
            // Of its own, to end it with whatever it started.
            .process_group(0)
            .spawn()
            .map_err(|e| format!("{command}: {e}"))?;
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let (out, frames) = mpsc::channel();
        thread::spawn(move || write_loop(stdin, frames));
        let notify = Arc::new(notify);
        let pid = child.id();
        let on_exit = notify.clone();
        thread::spawn(move || read_loop(id, stdout, &*notify));
        thread::spawn(move || watch(id, pid, &*on_exit));

        let mut adapter = Adapter {
            id,
            name: command.rsplit('/').next().unwrap_or(command).to_string(),
            caps: Value::Null,
            ready: false,
            queued: Vec::new(),
            out: Some(out),
            child,
            next_seq: 1,
            pending: HashMap::new(),
            program: None,
            terminal: false,
            stopping: false,
            ended: false,
        };
        let hello = adapter.message(
            "initialize",
            json!({
                "clientID": "mmte",
                "clientName": "mmte",
                "adapterID": adapter.name,
                "pathFormat": "path",
                "linesStartAt1": true,
                "columnsStartAt1": true,
                "supportsRunInTerminalRequest": true,
            }),
        );
        adapter.write(&hello);
        Ok(adapter)
    }

    /// Whether the adapter has a feature, such as `supportsConditionalBreakpoints`.
    pub fn can(&self, feature: &str) -> bool {
        self.caps[feature] == true
    }

    /// Asks for something. Returns the number its [`Event::Reply`] will have.
    pub fn request(&mut self, command: &str, arguments: Value) -> i64 {
        let msg = self.message(command, arguments);
        if self.ready {
            self.write(&msg);
        } else {
            self.queued.push(msg);
        }
        self.next_seq - 1
    }

    /// Asks the adapter to end the program and itself; [`Event::Ended`] follows.
    /// One that doesn't react is killed when the [`Adapter`] is dropped.
    pub fn stop(&mut self) {
        if std::mem::replace(&mut self.stopping, true) {
            return;
        }
        self.queued.clear();
        if self.ready {
            self.request("disconnect", json!({ "terminateDebuggee": true }));
        }
        // An adapter also ends when its input does.
        self.out = None;
    }

    /// Handles one message from the reader thread.
    pub fn receive(&mut self, incoming: Incoming) -> Vec<Event> {
        if incoming.adapter != self.id || self.ended {
            return Vec::new();
        }
        let Some(msg) = incoming.msg else {
            return vec![self.end()];
        };
        match msg["type"].as_str() {
            Some("response") => self.reply(&msg),
            Some("event") => {
                let body = msg["body"].clone();
                match msg["event"].as_str() {
                    None => return Vec::new(),
                    Some("initialized") => return vec![Event::Configure],
                    // Only one it started: a program it was pointed at isn't ours to end.
                    Some("process") if body["startMethod"] == "launch" => {
                        let pid = body["systemProcessId"].as_i64();
                        self.program = pid.and_then(|p| i32::try_from(p).ok()).filter(|p| *p > 1);
                    }
                    Some("exited") => self.program = None,
                    // What it can do may change once it knows the program.
                    Some("capabilities") => {
                        if let (Some(caps), Some(new)) = (self.caps.as_object_mut(), body["capabilities"].as_object()) {
                            caps.extend(new.clone());
                        }
                    }
                    Some(_) => {}
                }
                let name = msg["event"].as_str().unwrap_or_default().to_string();
                vec![Event::Happened { name, body }]
            }
            Some("request") if msg["command"] == "runInTerminal" => {
                let asked = &msg["arguments"];
                let args = asked["args"].as_array().into_iter().flatten();
                let env = asked["env"].as_object().into_iter().flatten();
                vec![Event::Terminal {
                    request: msg["seq"].as_i64().unwrap_or(0),
                    args: args.filter_map(|a| a.as_str().map(str::to_string)).collect(),
                    dir: asked["cwd"].as_str().unwrap_or(".").into(),
                    env: env.map(|(k, v)| (k.clone(), v.as_str().map(str::to_string))).collect(),
                }]
            }
            // It asks mmte to do something else. It waits for an answer, so it gets one.
            Some("request") => {
                let command = msg["command"].as_str().unwrap_or_default();
                self.answer(
                    msg["seq"].as_i64().unwrap_or(0),
                    command,
                    Err("mmte can't do this".into()),
                );
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Answers [`Event::Terminal`] with the program's process, or why it didn't start.
    pub fn ran(&mut self, request: i64, result: Result<u32, String>) {
        if let Ok(pid) = &result {
            // To end it if the adapter crashes.
            self.program = i32::try_from(*pid).ok().filter(|p| *p > 1);
            self.terminal = true;
        }
        self.answer(request, "runInTerminal", result.map(|pid| json!({ "processId": pid })));
    }

    fn answer(&mut self, request: i64, command: &str, result: Result<Value, String>) {
        let mut msg = json!({
            "seq": self.take_seq(),
            "type": "response",
            "request_seq": request,
            "command": command,
            "success": result.is_ok(),
        });
        match result {
            Ok(body) => msg["body"] = body,
            Err(e) => msg["message"] = json!(e),
        }
        self.write(&msg);
    }

    fn reply(&mut self, msg: &Value) -> Vec<Event> {
        let seq = msg["request_seq"].as_i64().unwrap_or(0);
        // Not an answer to anything asked.
        let Some(command) = self.pending.remove(&seq) else {
            return Vec::new();
        };
        let result = match msg["success"] == true {
            true => Ok(msg["body"].clone()),
            false => Err(error_text(msg)),
        };
        if command == "disconnect" && self.stopping && result.is_ok() {
            // The program is over, and there is nothing left to do. Some adapters
            // stay all the same, so this doesn't wait for them to go.
            self.kill();
            return vec![self.end()];
        }
        if command != "initialize" {
            return vec![Event::Reply { seq, command, result }];
        }
        match result {
            Ok(caps) => {
                self.caps = if caps.is_object() { caps } else { json!({}) };
                self.ready = true;
                for msg in std::mem::take(&mut self.queued) {
                    self.write(&msg);
                }
                vec![Event::Ready]
            }
            Err(e) => {
                self.ended = true;
                self.stop();
                let error = Some(format!("{} didn't start: {e}", self.name));
                vec![Event::Ended { error }]
            }
        }
    }

    fn end(&mut self) -> Event {
        self.ended = true;
        self.out = None;
        // It should have ended the program, but not when it crashed.
        if !self.stopping || self.terminal {
            self.kill_program();
        }
        let error = (!self.stopping).then(|| match self.ready {
            true => format!("{} ended unexpectedly", self.name),
            false => format!("{} ended before it was ready", self.name),
        });
        Event::Ended { error }
    }

    /// Ends the adapter, whatever it started, and its program, unless they are over.
    fn kill(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            // SAFETY: only sends a signal, to the group made in `start`. Its leader
            // hasn't been waited for, so the number is still its own.
            unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) };
            let _ = self.child.wait();
        }
        self.kill_program();
    }

    fn kill_program(&mut self) {
        if let Some(pid) = self.program.take() {
            // SAFETY: only sends a signal, to a program this adapter said it started
            // and hasn't said is over.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }

    fn take_seq(&mut self) -> i64 {
        self.next_seq += 1;
        self.next_seq - 1
    }

    fn message(&mut self, command: &str, arguments: Value) -> Value {
        let seq = self.take_seq();
        self.pending.insert(seq, command.to_string());
        json!({ "seq": seq, "type": "request", "command": command, "arguments": arguments })
    }

    fn write(&self, msg: &Value) {
        let body = msg.to_string();
        if let Some(out) = &self.out {
            // When the adapter is gone, the reader thread says so.
            let _ = out.send(format!("Content-Length: {}\r\n\r\n{body}", body.len()).into_bytes());
        }
    }
}

impl Drop for Adapter {
    fn drop(&mut self) {
        self.stop();
        let until = Instant::now() + GRACE;
        while matches!(self.child.try_wait(), Ok(None)) {
            if Instant::now() > until {
                return self.kill();
            }
            thread::sleep(Duration::from_millis(5));
        }
        if self.terminal {
            self.kill_program();
        }
    }
}

/// Why a request failed, as the adapter says it.
fn error_text(msg: &Value) -> String {
    let error = &msg["body"]["error"];
    let Some(format) = error["format"].as_str() else {
        return msg["message"].as_str().unwrap_or("no reason given").to_string();
    };
    // `{name}` stands for one of the variables that come with it.
    let mut text = format.to_string();
    for (name, value) in error["variables"].as_object().into_iter().flatten() {
        text = text.replace(&format!("{{{name}}}"), value.as_str().unwrap_or_default());
    }
    text
}

/// Where a command is: a path as it is, a name on `path` or among Apple's command
/// line tools, which are not on it.
fn find_program(command: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    if command.contains('/') {
        return Some(PathBuf::from(command)).filter(|p| p.is_file());
    }
    std::env::split_paths(path)
        .chain([PathBuf::from("/Library/Developer/CommandLineTools/usr/bin")])
        .map(|dir| dir.join(command))
        .find(|p| p.is_file())
}

fn write_loop(mut stdin: ChildStdin, frames: Receiver<Vec<u8>>) {
    for frame in frames {
        if stdin.write_all(&frame).and_then(|()| stdin.flush()).is_err() {
            return;
        }
    }
}

fn read_loop(adapter: u64, stdout: impl Read, notify: impl Fn(Incoming)) {
    let mut r = BufReader::new(stdout);
    loop {
        match read_message(&mut r) {
            Ok(Some(msg)) => notify(Incoming {
                adapter,
                msg: Some(msg),
            }),
            Ok(None) => {} // not JSON: the next one may be
            Err(_) => return notify(Incoming { adapter, msg: None }),
        }
    }
}

/// Says when the adapter's process is over. The end of its stdout says so too, but
/// doesn't come while a program it started still has that open.
fn watch(adapter: u64, pid: u32, notify: impl Fn(Incoming)) {
    loop {
        // SAFETY: `info` is only written to. WNOWAIT leaves the process to be waited
        // for by its owner, so its number isn't used again before that.
        let result = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT)
        };
        if result == 0 {
            break;
        }
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return; // the owner was first
        }
    }
    // What it said last is still being read.
    thread::sleep(Duration::from_millis(100));
    notify(Incoming { adapter, msg: None });
}

/// Reads one message: headers, an empty line, and as many bytes as they say.
/// `Ok(None)` for one that isn't JSON; an error at the end of the stream.
fn read_message(r: &mut impl BufRead) -> io::Result<Option<Value>> {
    let mut len = None;
    loop {
        let mut line = Vec::new();
        if r.by_ref().take(MAX_LINE).read_until(b'\n', &mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let line = String::from_utf8_lossy(&line);
        let line = line.trim();
        if line.is_empty() && len.is_some() {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            if key.eq_ignore_ascii_case("content-length") {
                len = value.trim().parse::<usize>().ok();
            }
        }
    }
    let len = len.filter(|n| *n <= MAX_MESSAGE).ok_or(io::ErrorKind::InvalidData)?;
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_read_one_by_one() {
        let text = "a line of noise\n\nContent-Length: 7\r\n\r\n{\"a\":1}\
                    content-length: 3\r\nOther: x\r\n\r\n???Content-Length: 8\r\n\r\n{\"b\":\"\u{e9}\"}";
        let text = text.replace("Content-Length: 8", "Content-Length: 10");
        let mut r = text.as_bytes();
        assert_eq!(read_message(&mut r).unwrap(), Some(json!({"a": 1})));
        assert_eq!(read_message(&mut r).unwrap(), None);
        assert_eq!(read_message(&mut r).unwrap(), Some(json!({"b": "é"})));
        assert!(read_message(&mut r).is_err());
        for bad in ["Content-Length: 99999999999\r\n\r\n{}", "Content-Length: 9\r\n\r\n{}"] {
            assert!(read_message(&mut bad.as_bytes()).is_err(), "{bad}");
        }
    }

    #[test]
    fn reasons_for_a_failure() {
        let long = json!({"message": "short", "body": {"error": {"format": "no {file}", "variables": {"file": "a"}}}});
        assert_eq!(error_text(&long), "no a");
        assert_eq!(error_text(&json!({"message": "short"})), "short");
        assert_eq!(error_text(&json!({})), "no reason given");
    }
}
