//! Language server client: JSON-RPC over a child process's stdin and stdout.
//!
//! No async runtime. Each server gets a writer thread, which owns its stdin, and
//! a reader thread, which parses `Content-Length` framed messages and hands each
//! to the main loop through a callback (in the editor, a channel send). Only the
//! main loop touches [`Client`], so it needs no locks.
//!
//! Messages are `serde_json::Value`s, read with small helpers, rather than typed
//! structs: only a few fields of each message are used, and a server that sends
//! something unexpected costs a missing feature, not a parse error.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::document::PosEncoding;
use crate::languages::Language;

/// A longer message is a broken one: a big project's symbols are a few MB.
const MAX_MESSAGE: u64 = 256 * 1024 * 1024;
/// The longest header, or line of something else, that is taken at once.
const MAX_LINE: u64 = 64 * 1024;

/// What reader threads send to the main loop.
#[derive(Debug)]
pub enum Incoming {
    Message {
        server: usize,
        msg: Value,
    },
    /// The server's stdout closed: it exited or crashed.
    Exited {
        server: usize,
    },
    /// It sent something that isn't the protocol, after which nothing can be read.
    Garbled {
        server: usize,
    },
    /// The initialization deadline expired. Ignore if the server is now ready or gone.
    InitializeTimeout {
        server: usize,
    },
}

/// Delivers messages from reader threads; the main loop wakes on each.
pub type Notify = Arc<dyn Fn(Incoming) + Send + Sync>;

/// The id and version of each open document at some moment.
pub type Versions = Vec<(u64, u64)>;

/// What a request was for, so its reply can be routed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pending {
    Initialize,
    Shutdown,
    /// Going to a definition, or whatever else `what` names.
    Goto {
        what: &'static str,
        /// In another window, leaving the cursor in this one.
        beside: bool,
    },
    Hover,
    /// `ticket` tells a reply to the latest request from a stale one.
    Completion {
        ticket: u64,
    },
    Formatting {
        doc_id: u64,
        version: u64,
    },
    References,
    /// The symbols of the document `doc_id`.
    Symbols {
        doc_id: u64,
    },
    /// The project's, for a query.
    ProjectSymbols,
    /// `seen` is what the documents were when asking, to refuse a stale answer.
    Rename {
        seen: Versions,
    },
    CodeAction {
        seen: Versions,
    },
    /// The rest of a completion that was accepted, such as its import. `before` is the
    /// text of document `doc_id` until then, which the answer is about.
    Import {
        doc_id: u64,
        before: ropey::Rope,
    },
    /// What else changes when a file is renamed.
    RenameFile {
        ticket: u64,
        seen: Versions,
    },
    SignatureHelp {
        ticket: u64,
    },
}

/// What the editor must act on, from [`Client::receive`]. Everything else
/// (progress, configuration requests, log messages) the client handles itself.
#[derive(Debug)]
pub enum Event {
    /// The server finished starting; documents waiting for it can be opened.
    Ready { server: usize },
    Reply {
        server: usize,
        pending: Pending,
        result: Result<Value, String>,
    },
    Diagnostics {
        server: usize,
        uri: String,
        diagnostics: Vec<Value>,
    },
    /// `workspace/applyEdit`: apply it, then answer with [`Client::reply`].
    ApplyEdit { server: usize, id: Value, edit: Value },
    /// `window/showMessage` with type error (1) or warning (2), and the text.
    Message { error: bool, text: String },
    Exited {
        server: usize,
        name: String,
        language: String,
        /// It never finished starting.
        early: bool,
        /// A client-side reason, such as the initialize deadline.
        reason: Option<String>,
        /// The ids of the documents that were open on it.
        docs: Vec<u64>,
    },
}

pub struct Server {
    pub id: usize,
    /// The command, for messages: `rust-analyzer`.
    pub name: String,
    pub language: String,
    /// What it was started with.
    pub(crate) command: crate::languages::Command,
    pub root: PathBuf,
    pub encoding: PosEncoding,
    /// `capabilities` from the `initialize` reply.
    pub caps: Value,
    pub ready: bool,
    initialize_timeout: Duration,
    /// Dropped at readiness or exit, so the timer does not outlive the handshake.
    initialize_timer: Option<Sender<()>>,
    /// Messages written before `initialize` finished, sent once it does.
    queued: Vec<Value>,
    out: Sender<Vec<u8>>,
    child: Child,
    next_id: i64,
    pending: HashMap<i64, Pending>,
    /// Documents open on the server: uri → (document id, version sent).
    pub open: HashMap<String, (u64, i64)>,
    /// `$/progress` in flight: token → "title message percentage".
    pub progress: HashMap<String, String>,
    settings: Option<Value>,
}

/// With `MMTE_LSP_TRACE=<file>` set, every message in and out is appended there.
fn trace(dir: &str, server: &str, msg: &Value) {
    use std::sync::OnceLock;
    static FILE: OnceLock<Option<std::sync::Mutex<std::fs::File>>> = OnceLock::new();
    let file = FILE.get_or_init(|| {
        let path = std::env::var_os("MMTE_LSP_TRACE")?;
        let f = std::fs::OpenOptions::new().create(true).append(true).open(path).ok()?;
        Some(std::sync::Mutex::new(f))
    });
    if let Some(f) = file {
        if let Ok(mut f) = f.lock() {
            let _ = writeln!(f, "{dir} {server} {msg}");
        }
    }
}

impl Server {
    fn write(&mut self, msg: Value) {
        if !self.ready && msg.get("method").and_then(Value::as_str) != Some("initialize") {
            self.queued.push(msg);
            return;
        }
        trace("->", &self.name, &msg);
        let body = msg.to_string();
        let mut frame = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
        frame.extend_from_slice(body.as_bytes());
        // A closed pipe means the server is gone; its reader reports that.
        let _ = self.out.send(frame);
    }

    /// Whether it takes a changed document only as a whole.
    pub fn whole_text(&self) -> bool {
        let sync = self.caps.get("textDocumentSync");
        let kind = sync.and_then(|s| s.get("change").unwrap_or(s).as_u64());
        kind == Some(1)
    }

    pub fn notify(&mut self, method: &str, params: Value) {
        self.write(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    /// Sends a request; returns its id, for [`Server::cancel`].
    pub fn request(&mut self, method: &str, params: Value, pending: Pending) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, pending);
        self.write(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    /// Drops interest in a request and tells the server it may stop working on it.
    pub fn cancel(&mut self, id: i64) {
        if self.pending.remove(&id).is_some() {
            self.notify("$/cancelRequest", json!({"id": id}));
        }
    }

    /// Cancels every request waiting for a reply of the same kind as `like`.
    pub fn cancel_like(&mut self, like: impl Fn(&Pending) -> bool) {
        let ids: Vec<i64> = self
            .pending
            .iter()
            .filter(|(_, p)| like(p))
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.cancel(id);
        }
    }

    pub fn reply(&mut self, id: Value, result: Value) {
        self.write(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    /// Whether the server offers a feature: a capability that is present and not `false`.
    pub fn supports(&self, cap: &str) -> bool {
        self.caps
            .get(cap)
            .is_some_and(|v| !v.is_null() && *v != Value::Bool(false))
    }

    /// Characters that open completion (`.`, `::`) or signature help (`(`, `,`).
    pub fn trigger_chars(&self, cap: &str) -> Vec<String> {
        self.caps
            .pointer(&format!("/{cap}/triggerCharacters"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|c| c.as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    }

    /// One line for the status bar while the server reports work in progress.
    pub fn status(&self) -> Option<String> {
        if !self.ready {
            return Some(format!("{}: starting", self.name));
        }
        let mut items: Vec<&String> = self.progress.values().collect();
        items.sort();
        items.first().map(|p| format!("{}: {p}", self.name))
    }
}

#[derive(Default)]
pub struct Client {
    /// Indexed by server id; `None` once a server exits.
    pub servers: Vec<Option<Server>>,
    notify: Option<Notify>,
    /// Where server stderr goes: `<log_dir>/<language>.log`. When another server takes over
    /// from one that failed to start, that one's is kept as `<language>-<server>.log`.
    pub log_dir: Option<PathBuf>,
    pub tool_path: Vec<PathBuf>,
    pub trust: crate::trust::WorkspaceTrust,
    /// The one selected server per document, including servers still initializing.
    pub(crate) owners: HashMap<u64, usize>,
    /// Only documents reached through navigation may keep an outside provider.
    pub(crate) dependencies: HashSet<u64>,
    /// The command and root of the server that led to each of those. Kept when servers
    /// stop, so that the file goes back to that project's.
    pub(crate) origins: HashMap<u64, (crate::languages::Command, PathBuf)>,
    pub(crate) wire_ids: HashMap<u64, String>,
    /// The server whose answer is being followed to another file.
    pub(crate) sent_by: Option<usize>,
    /// The current file is in a folder that isn't there yet, so no server can run in it.
    pub(crate) no_folder: bool,
    /// (resolved command, root) pairs whose server failed to start, so it isn't retried
    /// on every keystroke. `:lsp restart` clears it.
    failed: HashSet<(crate::languages::Command, PathBuf)>,
    /// Languages whose missing server was mentioned.
    pub hinted: HashSet<String>,
}

impl Client {
    /// Language servers start only once the client can deliver their messages.
    pub fn set_notify(&mut self, notify: Notify) {
        self.notify = Some(notify);
    }

    pub fn enabled(&self) -> bool {
        self.notify.is_some()
    }

    pub fn get(&mut self, id: usize) -> Option<&mut Server> {
        self.servers.get_mut(id).and_then(Option::as_mut)
    }

    pub fn running(&self) -> impl Iterator<Item = &Server> {
        self.servers.iter().flatten()
    }

    /// The server for a file of `lang`, started if needed. `Ok(None)` when the
    /// language has no server configured or the client is off.
    pub fn server_for(&mut self, lang: &Language, file: &Path) -> Result<Option<usize>, String> {
        self.trust.reset_prompt();
        self.no_folder = false;
        let Some(notify) = self.notify.clone() else {
            return Ok(None);
        };
        // A new file in a folder that isn't there yet.
        let no_folder = absolute(file).parent().is_some_and(|dir| !dir.is_dir());
        let mut error = None;
        for (cmd, roots) in lang.server_candidates(&self.tool_path) {
            let root = find_root(file, roots);
            if self.failed.contains(&(cmd.clone(), root.clone())) {
                continue;
            }
            let scope = crate::trust::scope(&root);
            // A project trusted already has its server now. Anything else waits for the
            // file to be saved, when it is known what it belongs to.
            if !root.is_dir() || no_folder && !self.trust.trusted(&scope) {
                self.no_folder = true;
                return Ok(None);
            }
            if !self.trust.allow(&scope) {
                return Ok(None);
            }
            match self.run(lang, &cmd, root, notify.clone()) {
                Ok(id) => return Ok(Some(id)),
                Err(e) => error = Some(e),
            }
        }
        error.map_or(Ok(None), Err)
    }

    /// The running server for `cmd` in `root`, or a new one. Its trust was checked.
    fn run(
        &mut self,
        lang: &Language,
        cmd: &crate::languages::Command,
        root: PathBuf,
        notify: Notify,
    ) -> Result<usize, String> {
        // One server can be for several languages, such as C and C++.
        if let Some(s) = self.running().find(|s| s.command == *cmd && s.root == root) {
            return Ok(s.id);
        }
        let key = (cmd.clone(), root.clone());
        let started = self.start(lang, cmd, root, notify);
        if started.is_err() {
            self.failed.insert(key);
        }
        started
    }

    /// Starts the server of a file in the background, if its project is trusted already.
    /// Asks nothing, and leaves what is known of the current file alone.
    pub(crate) fn start_trusted(&mut self, lang: &Language, file: &Path) {
        let Some(notify) = self.notify.clone() else { return };
        for (cmd, roots) in lang.server_candidates(&self.tool_path) {
            let root = find_root(file, roots);
            if self.failed.contains(&(cmd.clone(), root.clone())) {
                continue;
            }
            if !root.is_dir() || !self.trust.trusted(&crate::trust::scope(&root)) {
                return;
            }
            if self.run(lang, &cmd, root, notify.clone()).is_ok() {
                return;
            }
        }
    }

    /// The server that led to the open dependency `doc`, started again if it was stopped
    /// and its project is still trusted.
    pub(crate) fn origin_server(&mut self, doc: u64, lang: &Language) -> Option<usize> {
        let (cmd, root) = self.origins.get(&doc)?.clone();
        let usable = lang.server_candidates(&self.tool_path).iter().any(|(c, _)| *c == cmd)
            && !self.failed.contains(&(cmd.clone(), root.clone()))
            && root.is_dir()
            && self.trust.trusted(&crate::trust::scope(&root));
        let notify = self.notify.clone().filter(|_| usable)?;
        self.run(lang, &cmd, root, notify).ok()
    }

    /// The document can belong to a different repository than its provider.
    pub(crate) fn document_scope(&self, lang: &Language, file: &Path, owner: Option<usize>) -> Option<PathBuf> {
        let candidates = lang.server_candidates(&self.tool_path);
        let provider = owner.and_then(|id| self.servers.get(id)?.as_ref());
        let (_, roots) = provider
            .and_then(|server| candidates.iter().find(|(cmd, _)| *cmd == server.command))
            .or_else(|| candidates.first())?;
        Some(crate::trust::scope(&find_root(file, roots)))
    }

    /// Existing server for the first usable candidate, without starting anything.
    /// Used when reloading configuration for the background documents.
    pub(crate) fn existing_for(&self, lang: &Language, file: &Path) -> Option<usize> {
        for (cmd, roots) in lang.server_candidates(&self.tool_path) {
            let root = find_root(file, roots);
            if self.failed.contains(&(cmd.clone(), root.clone())) {
                continue;
            }
            if !self.trust.trusted(&crate::trust::scope(&root)) {
                return None;
            }
            return self
                .running()
                .find(|s| s.command == cmd && s.root == root)
                .map(|s| s.id);
        }
        None
    }

    /// Whether `server`, which runs already, can take a file of `lang` from outside its
    /// workspace: the source of a dependency. Nothing new is started for it then.
    pub(crate) fn takes(&self, server: usize, lang: &Language) -> bool {
        let candidates = lang.server_candidates(&self.tool_path);
        self.running()
            .any(|s| s.id == server && candidates.iter().any(|(cmd, _)| *cmd == s.command))
    }

    /// Whether `owner` has `file` as the source of a dependency: see [`Client::takes`].
    pub(crate) fn library(&self, owner: usize, lang: &Language, file: &Path) -> bool {
        let candidates = lang.server_candidates(&self.tool_path);
        let root = candidates.first().map(|(_, roots)| find_root(file, roots));
        root.is_some_and(|r| !self.trust.trusted(&crate::trust::scope(&r))) && self.takes(owner, lang)
    }

    /// A replaced provider is not allowed to keep running with no documents
    /// assigned to it. Remove its slot before processing any late messages.
    pub(crate) fn retire_if_unused(&mut self, id: usize) -> bool {
        if self.owners.values().any(|owner| *owner == id) {
            return false;
        }
        if let Some(mut server) = self.servers.get_mut(id).and_then(Option::take) {
            if server.ready {
                server.request("shutdown", Value::Null, Pending::Shutdown);
                server.notify("exit", Value::Null);
                // Let didClose and shutdown drain without blocking the editor.
                thread::spawn(move || {
                    let until = Instant::now() + Duration::from_millis(300);
                    while Instant::now() < until {
                        if !matches!(server.child.try_wait(), Ok(None)) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    server.kill();
                });
            } else {
                server.kill();
            }
            return true;
        }
        false
    }

    /// Installers can make a previously broken executable usable.
    pub fn retry_failed(&mut self) {
        self.failed.clear();
    }

    fn start(
        &mut self,
        lang: &Language,
        cmd: &crate::languages::Command,
        root: PathBuf,
        notify: Notify,
    ) -> Result<usize, String> {
        let program = crate::languages::find_program(&cmd.command, &self.tool_path)
            .ok_or_else(|| format!("{}: not found on PATH (mmte health lists what's missing)", cmd.command))?;
        let stderr = match &self.log_dir {
            Some(dir) => crate::fsutil::private_dir(dir)
                .and_then(|_| std::fs::File::create(dir.join(format!("{}.log", lang.name))))
                .map_or(Stdio::null(), Stdio::from),
            None => Stdio::null(),
        };
        let mut process = Command::new(&program);
        process
            .args(&cmd.args)
            .current_dir(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr);
        // A wrapper can start another process that inherits stdin/stdout. On Unix,
        // give the server its own group so a timeout ends both rather than leaving
        // the pipe threads stuck on a child of the timed-out server.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            process.process_group(0);
        }
        let mut child = process.spawn().map_err(|e| format!("{}: {e}", cmd.command))?;
        let id = self.servers.len();
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let (out, out_rx) = mpsc::channel::<Vec<u8>>();
        thread::spawn(move || write_loop(stdin, out_rx));
        let reader_notify = notify.clone();
        thread::spawn(move || read_loop(id, stdout, reader_notify));
        let initialize_timeout = Duration::from_millis(lang.initialize_timeout_ms.unwrap_or(30_000));
        let (initialize_timer, cancel) = mpsc::channel();
        thread::spawn(move || {
            if cancel.recv_timeout(initialize_timeout) == Err(mpsc::RecvTimeoutError::Timeout) {
                notify(Incoming::InitializeTimeout { server: id });
            }
        });

        let settings = cmd
            .config
            .as_deref()
            .and_then(|c| serde_json::from_str::<Value>(c).ok());
        let mut server = Server {
            id,
            name: cmd.command.rsplit('/').next().unwrap_or(&cmd.command).to_string(),
            language: lang.name.clone(),
            root: root.clone(),
            encoding: PosEncoding::Utf16,
            caps: Value::Null,
            ready: false,
            initialize_timeout,
            initialize_timer: Some(initialize_timer),
            queued: Vec::new(),
            out,
            child,
            next_id: 1,
            pending: HashMap::new(),
            open: HashMap::new(),
            progress: HashMap::new(),
            settings: settings.clone(),
            command: cmd.clone(),
        };
        let root_uri = path_to_uri(&root);
        let folder = root
            .file_name()
            .map_or("root".into(), |n| n.to_string_lossy().to_string());
        let mut params = json!({
            "processId": std::process::id(),
            "clientInfo": {"name": "mmte", "version": env!("CARGO_PKG_VERSION")},
            "rootUri": root_uri,
            "rootPath": root.display().to_string(),
            "workspaceFolders": [{"uri": root_uri, "name": folder}],
            "capabilities": capabilities(),
        });
        if let Some(s) = settings {
            params["initializationOptions"] = s;
        }
        server.request("initialize", params, Pending::Initialize);
        self.servers.push(Some(server));
        Ok(id)
    }

    /// Ends a failed server, removes its slot before returning an event, and caches
    /// only startup failures. An initialization timer and reader can both report the
    /// same exit; just the first one can remove the slot.
    fn exit_server(&mut self, server: usize, reason: Option<String>) -> Vec<Event> {
        let Some(mut s) = self.servers.get_mut(server).and_then(Option::take) else {
            return Vec::new();
        };
        s.initialize_timer.take();
        // EOF can mean the child closed stdout without exiting. On Unix kill the
        // group before reaping the leader, so its PID cannot have been reused.
        s.kill();
        // One that worked before it stopped may again, for the next file.
        if !s.ready {
            self.failed.insert((s.command.clone(), s.root.clone()));
        }
        vec![Event::Exited {
            server,
            name: s.name,
            language: s.language,
            early: !s.ready,
            reason,
            docs: s.open.values().map(|(id, _)| *id).collect(),
        }]
    }

    /// Handles one message from a reader thread or the initialization deadline.
    /// Returns what the editor must do.
    pub fn receive(&mut self, incoming: Incoming) -> Vec<Event> {
        let (id, msg) = match incoming {
            Incoming::Message { server, msg } => (server, msg),
            Incoming::Exited { server } => return self.exit_server(server, None),
            Incoming::Garbled { server } => {
                return self.exit_server(server, Some("sent a message mmte can't read".into()));
            }
            Incoming::InitializeTimeout { server } => {
                let Some(s) = self.get(server).filter(|s| !s.ready) else {
                    return Vec::new();
                };
                let reason = format!("initialize timed out after {} ms", s.initialize_timeout.as_millis());
                return self.exit_server(server, Some(reason));
            }
        };
        let Some(server) = self.get(id) else { return Vec::new() };
        trace("<-", &server.name, &msg);
        let method = msg.get("method").and_then(Value::as_str).map(str::to_string);
        let msg_id = msg.get("id").cloned();
        match (method, msg_id) {
            // A reply to one of ours.
            (None, Some(rid)) => {
                let Some(pending) = rid.as_i64().and_then(|r| server.pending.remove(&r)) else {
                    return Vec::new(); // cancelled or unknown
                };
                let result = match msg.get("error") {
                    Some(e) => Err(e.get("message").and_then(Value::as_str).unwrap_or("error").to_string()),
                    None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
                };
                if pending == Pending::Initialize {
                    return match result {
                        Ok(result) => server.initialized(result),
                        Err(error) => self.exit_server(id, Some(format!("initialize failed: {error}"))),
                    };
                }
                vec![Event::Reply {
                    server: id,
                    pending,
                    result,
                }]
            }
            // A request from the server.
            (Some(method), Some(rid)) => {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                match method.as_str() {
                    "workspace/applyEdit" => {
                        return vec![Event::ApplyEdit {
                            server: id,
                            id: rid,
                            edit: params.get("edit").cloned().unwrap_or(Value::Null),
                        }];
                    }
                    "workspace/configuration" => {
                        let items = params
                            .get("items")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        let answers: Vec<Value> = items
                            .iter()
                            .map(|item| {
                                let section = item.get("section").and_then(Value::as_str).unwrap_or("");
                                lookup_section(server.settings.as_ref(), section)
                            })
                            .collect();
                        server.reply(rid, Value::Array(answers));
                    }
                    "workspace/workspaceFolders" => {
                        let uri = path_to_uri(&server.root);
                        server.reply(rid, json!([{"uri": uri, "name": "root"}]));
                    }
                    // registerCapability, workDoneProgress/create, showMessageRequest
                    // and anything unknown: a null result is always acceptable.
                    _ => server.reply(rid, Value::Null),
                }
                Vec::new()
            }
            // A notification.
            (Some(method), None) => {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                match method.as_str() {
                    "textDocument/publishDiagnostics" => {
                        let uri = params.get("uri").and_then(Value::as_str).unwrap_or("").to_string();
                        let diagnostics = params
                            .get("diagnostics")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        vec![Event::Diagnostics {
                            server: id,
                            uri,
                            diagnostics,
                        }]
                    }
                    "$/progress" => {
                        let token = params.get("token").map(|t| t.to_string()).unwrap_or_default();
                        let value = params.get("value").cloned().unwrap_or(Value::Null);
                        match value.get("kind").and_then(Value::as_str) {
                            Some("end") => {
                                server.progress.remove(&token);
                            }
                            Some(_) => {
                                let old = server.progress.get(&token).cloned().unwrap_or_default();
                                let title = value.get("title").and_then(Value::as_str).map(str::to_string);
                                let title = title.unwrap_or_else(|| old.split(" · ").next().unwrap_or("").to_string());
                                let mut text = title;
                                if let Some(m) = value.get("message").and_then(Value::as_str) {
                                    text = format!("{text} · {m}");
                                }
                                if let Some(p) = value.get("percentage").and_then(Value::as_u64) {
                                    text = format!("{text} {p}%");
                                }
                                server.progress.insert(token, text);
                            }
                            None => {}
                        }
                        Vec::new()
                    }
                    "window/showMessage" => {
                        let level = params.get("type").and_then(Value::as_u64).unwrap_or(4);
                        let text = params.get("message").and_then(Value::as_str).unwrap_or("").to_string();
                        if level <= 2 {
                            let text = format!("{}: {}", server.name, text.lines().next().unwrap_or(""));
                            vec![Event::Message {
                                error: level == 1,
                                text,
                            }]
                        } else {
                            Vec::new()
                        }
                    }
                    _ => Vec::new(),
                }
            }
            (None, None) => Vec::new(),
        }
    }

    /// Asks every server to stop and waits briefly for them to go. Their slots
    /// stay empty rather than being reused, so a late message from an old
    /// server can't be taken for a new one's.
    pub fn shutdown_all(&mut self) {
        self.owners.clear();
        self.dependencies.clear();
        self.wire_ids.clear();
        let mut stopping: Vec<Server> = self.servers.iter_mut().filter_map(Option::take).collect();
        for s in &mut stopping {
            if s.ready {
                s.request("shutdown", Value::Null, Pending::Shutdown);
                s.notify("exit", Value::Null);
            }
        }
        let until = Instant::now() + Duration::from_millis(300);
        for s in &mut stopping {
            while Instant::now() < until && matches!(s.child.try_wait(), Ok(None)) {
                thread::sleep(Duration::from_millis(10));
            }
            if matches!(s.child.try_wait(), Ok(None)) {
                s.kill();
            }
        }
    }

    /// Stops the servers and forgets which failed, so the next file starts fresh.
    pub fn restart(&mut self) {
        self.shutdown_all();
        self.failed.clear();
    }

    /// Every server, for `:lsp`: name, language, root and state.
    pub fn describe(&self) -> Vec<String> {
        self.running()
            .map(|s| {
                let state = if s.ready { "running" } else { "starting" };
                let enc = match s.encoding {
                    PosEncoding::Utf8 => "utf-8",
                    PosEncoding::Utf16 => "utf-16",
                };
                format!("{} ({}) {state}, {enc}, {}", s.name, s.language, s.root.display())
            })
            .collect()
    }
}

impl Server {
    fn kill(&mut self) {
        // SAFETY (Unix): start created this process group and this Child owns its
        // still-unreaped leader. The negative PID targets only that group.
        #[cfg(unix)]
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        // Also kill the child directly if the group signal failed.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn initialized(&mut self, result: Value) -> Vec<Event> {
        self.initialize_timer.take();
        self.caps = result.get("capabilities").cloned().unwrap_or(Value::Null);
        self.encoding = match self.caps.get("positionEncoding").and_then(Value::as_str) {
            Some("utf-8") => PosEncoding::Utf8,
            _ => PosEncoding::Utf16,
        };
        self.ready = true;
        self.notify("initialized", json!({}));
        if let Some(s) = self.settings.clone() {
            self.notify("workspace/didChangeConfiguration", json!({"settings": s}));
        }
        for msg in std::mem::take(&mut self.queued) {
            self.write(msg);
        }
        vec![Event::Ready { server: self.id }]
    }
}

/// What the client tells servers it can do. Snippets are off, so completions
/// arrive as plain text; documentation and edits come with each item.
fn capabilities() -> Value {
    json!({
        "general": {"positionEncodings": ["utf-8", "utf-16"]},
        "textDocument": {
            "synchronization": {"didSave": true, "dynamicRegistration": false},
            "publishDiagnostics": {"relatedInformation": false, "versionSupport": false},
            "completion": {
                "completionItem": {
                    "snippetSupport": false,
                    "documentationFormat": ["markdown", "plaintext"],
                    "insertReplaceSupport": true,
                    "labelDetailsSupport": true,
                    "deprecatedSupport": true,
                    // Servers offer names that still need an import only with this.
                    "resolveSupport": {"properties": ["additionalTextEdits"]},
                },
                "contextSupport": true,
            },
            "hover": {"contentFormat": ["markdown", "plaintext"]},
            "signatureHelp": {
                "signatureInformation": {
                    "documentationFormat": ["markdown", "plaintext"],
                    "parameterInformation": {"labelOffsetSupport": true},
                    "activeParameterSupport": true,
                },
            },
            "definition": {"linkSupport": true},
            "declaration": {"linkSupport": true},
            "typeDefinition": {"linkSupport": true},
            "implementation": {"linkSupport": true},
            "references": {},
            "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
            "formatting": {},
            "rename": {"prepareSupport": false},
            "codeAction": {
                "codeActionLiteralSupport": {
                    "codeActionKind": {"valueSet": [
                        "", "quickfix", "refactor", "refactor.extract", "refactor.inline",
                        "refactor.rewrite", "source", "source.organizeImports",
                    ]},
                },
                "isPreferredSupport": true,
                "disabledSupport": true,
            },
        },
        "workspace": {
            "applyEdit": true,
            "workspaceEdit": {"documentChanges": true},
            "workspaceFolders": true,
            "fileOperations": {"willRename": true},
            "configuration": true,
            "symbol": {},
            "didChangeConfiguration": {"dynamicRegistration": false},
        },
        "window": {"workDoneProgress": true, "showMessage": {}},
    })
}

/// The part of the server's settings a `workspace/configuration` item asks for:
/// `section = "rust-analyzer"` returns `settings["rust-analyzer"]`.
fn lookup_section(settings: Option<&Value>, section: &str) -> Value {
    let Some(mut v) = settings else { return Value::Null };
    if section.is_empty() {
        return v.clone();
    }
    for part in section.split('.') {
        match v.get(part) {
            Some(next) => v = next,
            None => return Value::Null,
        }
    }
    v.clone()
}

fn write_loop(mut stdin: ChildStdin, rx: mpsc::Receiver<Vec<u8>>) {
    while let Ok(frame) = rx.recv() {
        if stdin.write_all(&frame).and_then(|_| stdin.flush()).is_err() {
            return;
        }
    }
}

fn read_loop(server: usize, stdout: impl Read, notify: Notify) {
    let mut r = BufReader::new(stdout);
    loop {
        match read_message(&mut r) {
            Ok(Some(msg)) => notify(Incoming::Message { server, msg }),
            Ok(None) => continue, // a frame that wasn't JSON: skip it
            Err(e) => {
                notify(match e.kind() {
                    std::io::ErrorKind::InvalidData => Incoming::Garbled { server },
                    _ => Incoming::Exited { server },
                });
                return;
            }
        }
    }
}

/// Reads one `Content-Length` framed message. `Ok(None)` for a body that isn't
/// JSON; `Err` at end of stream, or for a length that is missing or more than any
/// message has. Memory is only taken for what was sent, not for what the length says.
pub fn read_message(r: &mut impl BufRead) -> std::io::Result<Option<Value>> {
    let mut len = None;
    let mut line = Vec::new();
    loop {
        line.clear();
        if r.by_ref().take(MAX_LINE).read_until(b'\n', &mut line)? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        let l = String::from_utf8_lossy(&line);
        let l = l.trim_end();
        if l.is_empty() {
            if len.is_some() {
                break;
            }
            continue;
        }
        if let Some((k, v)) = l.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                let n = v.trim().parse::<u64>().ok().filter(|n| *n <= MAX_MESSAGE);
                len = Some(n.ok_or(std::io::ErrorKind::InvalidData)?);
            }
        }
    }
    let len = len.unwrap_or(0);
    let mut body = Vec::new();
    if r.by_ref().take(len).read_to_end(&mut body)? as u64 != len {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    Ok(serde_json::from_slice(&body).ok())
}

/// The project folder for a file: the nearest folder above it holding one of
/// `markers`, else the nearest holding `.git`, else the file's own folder. The home folder
/// is one only for the files directly in it: a stray `package.json` or a repository for
/// dotfiles there would make everything in it one project.
pub fn find_root(file: &Path, markers: &[String]) -> PathBuf {
    let file = real_file_path(file);
    let dir = file.parent().map_or_else(|| PathBuf::from("/"), Path::to_path_buf);
    let repo = crate::trust::repository(&dir);
    root_in(&dir, markers, repo.as_deref(), crate::trust::home().as_deref())
}

fn root_in(dir: &Path, markers: &[String], repo: Option<&Path>, home: Option<&Path>) -> PathBuf {
    // Language project markers take priority only inside the nearest repository.
    // Never let a marker in an outer repository make an inner repo inherit trust.
    let root = dir
        .ancestors()
        .take_while(|d| match repo {
            Some(r) => d.starts_with(r),
            None => !home.is_some_and(|h| h.starts_with(d)),
        })
        .find(|d| markers.iter().any(|m| d.join(m).exists()))
        .map(Path::to_path_buf)
        .or_else(|| repo.map(Path::to_path_buf))
        .unwrap_or_else(|| dir.to_path_buf());
    root.canonicalize().unwrap_or(root)
}

fn absolute(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|d| d.join(p))
            .unwrap_or_else(|_| p.to_path_buf())
    }
}

/// Resolves as much of a new file's path as exists. Otherwise opening a not-yet-saved
/// file through a symlink could borrow the lexical repository's trust and change
/// its LSP URI at the first save.
fn real_file_path(path: &Path) -> PathBuf {
    let path = absolute(path);
    let real = path.ancestors().find_map(|dir| {
        let real = dir.canonicalize().ok()?;
        let rest = path.strip_prefix(dir).ok()?;
        // Joining an empty path would add a slash.
        Some(if rest.as_os_str().is_empty() {
            real
        } else {
            real.join(rest)
        })
    });
    real.unwrap_or(path)
}

/// `file://` URI of a path, with everything outside the unreserved set escaped.
pub fn path_to_uri(path: &Path) -> String {
    let path = real_file_path(path);
    let mut out = String::from("file://");
    for b in path.to_string_lossy().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?, 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    Some(PathBuf::from(String::from_utf8(out).ok()?))
}

// ---- reading parts of messages ------------------------------------------------

/// (line, character) of an LSP position.
pub fn position(v: &Value) -> Option<(usize, usize)> {
    Some((
        v.get("line")?.as_u64()? as usize,
        v.get("character")?.as_u64()? as usize,
    ))
}

pub fn range(v: &Value) -> Option<((usize, usize), (usize, usize))> {
    Some((position(v.get("start")?)?, position(v.get("end")?)?))
}

pub fn pos_json(p: (usize, usize)) -> Value {
    json!({"line": p.0, "character": p.1})
}

/// A place in a file, from a `Location` or a `LocationLink`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub uri: String,
    pub start: (usize, usize),
    pub end: (usize, usize),
}

/// The places in a definition or references reply: one, a list, or links.
pub fn locations(v: &Value) -> Vec<Location> {
    let one = |l: &Value| -> Option<Location> {
        let uri = l.get("uri").or_else(|| l.get("targetUri"))?.as_str()?.to_string();
        let r = l.get("targetSelectionRange").or_else(|| l.get("range"))?;
        let (start, end) = range(r)?;
        Some(Location { uri, start, end })
    };
    match v {
        Value::Array(a) => a.iter().filter_map(one).collect(),
        Value::Object(_) => one(v).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// A function, type or the like.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    pub kind: &'static str,
    /// What it is inside of, or empty.
    pub inside: String,
    pub place: Location,
}

/// The symbols in a reply, in either of the shapes servers use: `DocumentSymbol`,
/// which nests and is about the document `uri`, or `SymbolInformation`, a flat list
/// where each says where it is.
pub fn symbols(v: &Value, uri: &str) -> Vec<Symbol> {
    fn add(v: &Value, uri: &str, inside: &str, out: &mut Vec<Symbol>) {
        for s in v.as_array().into_iter().flatten() {
            let text = |key: &str| s.get(key).and_then(Value::as_str);
            let Some(name) = text("name") else { continue };
            let place = match s.get("location") {
                Some(l) => locations(l).pop(),
                None => s.get("selectionRange").and_then(range).map(|(start, end)| Location {
                    uri: uri.to_string(),
                    start,
                    end,
                }),
            };
            if let Some(place) = place {
                out.push(Symbol {
                    name: name.to_string(),
                    kind: symbol_kind(s.get("kind").and_then(Value::as_u64).unwrap_or(0)),
                    inside: text("containerName").unwrap_or(inside).to_string(),
                    place,
                });
            }
            if let Some(children) = s.get("children") {
                add(children, uri, name, out);
            }
        }
    }
    let mut out = Vec::new();
    add(v, uri, "", &mut out);
    out
}

fn symbol_kind(k: u64) -> &'static str {
    const NAMES: [&str; 26] = [
        "file",
        "module",
        "namespace",
        "package",
        "class",
        "method",
        "property",
        "field",
        "constructor",
        "enum",
        "interface",
        "fn",
        "variable",
        "constant",
        "string",
        "number",
        "boolean",
        "array",
        "object",
        "key",
        "null",
        "enum member",
        "struct",
        "event",
        "operator",
        "type param",
    ];
    NAMES.get((k as usize).wrapping_sub(1)).copied().unwrap_or("")
}

/// The text of `MarkupContent`, a `MarkedString`, or a list of them, as markdown.
pub fn markup(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(markup)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        Value::Object(o) => match (o.get("language"), o.get("value"), o.get("kind")) {
            (Some(lang), Some(val), _) => {
                format!(
                    "```{}\n{}\n```",
                    lang.as_str().unwrap_or(""),
                    val.as_str().unwrap_or("")
                )
            }
            (_, Some(val), Some(kind)) if kind == "plaintext" => {
                // Plain text shown as markdown must not have its symbols read as markup.
                val.as_str().unwrap_or("").to_string()
            }
            (_, Some(val), _) => val.as_str().unwrap_or("").to_string(),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

/// A text edit: replace `start..end` (server positions) with `text`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub start: (usize, usize),
    pub end: (usize, usize),
    pub text: String,
}

pub fn edits(v: &Value) -> Vec<Edit> {
    let Some(a) = v.as_array() else { return Vec::new() };
    a.iter()
        .filter_map(|e| {
            // InsertReplaceEdit: use its insert range, which ends at the cursor.
            let r = e.get("range").or_else(|| e.get("insert"))?;
            let (start, end) = range(r)?;
            let text = e.get("newText")?.as_str()?.to_string();
            Some(Edit { start, end, text })
        })
        .collect()
}

/// What a `WorkspaceEdit` changes in one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEdits {
    pub uri: String,
    /// The version of the open document the edits are for, when the server says.
    pub version: Option<i64>,
    pub edits: Vec<Edit>,
}

/// The edits of a `WorkspaceEdit`, per file, in the order given. File
/// creates, renames and deletes are left out and counted in the second value.
pub fn workspace_edit(v: &Value) -> (Vec<FileEdits>, usize) {
    let mut out = Vec::new();
    let mut skipped = 0;
    if let Some(changes) = v.get("documentChanges").and_then(Value::as_array) {
        for c in changes {
            match (c.get("textDocument"), c.get("edits")) {
                (Some(td), Some(e)) => out.push(FileEdits {
                    uri: td.get("uri").and_then(Value::as_str).unwrap_or("").to_string(),
                    version: td.get("version").and_then(Value::as_i64),
                    edits: edits(e),
                }),
                _ => skipped += 1,
            }
        }
    } else if let Some(changes) = v.get("changes").and_then(Value::as_object) {
        for (uri, e) in changes {
            out.push(FileEdits {
                uri: uri.clone(),
                version: None,
                edits: edits(e),
            });
        }
    }
    (out, skipped)
}

/// Puts `(start, end, text)` edits, all relative to the same text, in the order
/// to apply them: last first, so the offsets of those still to come stay valid.
/// Edits at the same place end up in the text in the server's order, and an
/// insert goes before text replaced from the same start.
pub(crate) fn back_to_front<T>(mut spans: Vec<(usize, usize, T)>) -> impl Iterator<Item = (usize, usize, T)> {
    // Stable, which keeps the server's order for ties.
    spans.sort_by_key(|(start, end, _)| (*start, *end));
    spans.into_iter().rev()
}

/// Applies edits given in (line, byte column) positions to a string, as one
/// server's reply describes them: all relative to the text before any of them.
/// Used for files that aren't open in the editor.
pub fn apply_to_string(text: &str, edits: &[Edit], enc: PosEncoding) -> String {
    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let offset = |(line, col): (usize, usize)| -> usize {
        let Some(&ls) = line_starts.get(line) else {
            return text.len();
        };
        let le = text[ls..].find('\n').map_or(text.len(), |i| ls + i);
        let line_text = &text[ls..le];
        let mut units = 0;
        for (i, ch) in line_text.char_indices() {
            if units >= col {
                return ls + i;
            }
            units += match enc {
                PosEncoding::Utf8 => ch.len_utf8(),
                PosEncoding::Utf16 => ch.len_utf16(),
            };
        }
        le
    };
    let spans: Vec<(usize, usize, &str)> = edits
        .iter()
        .map(|e| (offset(e.start), offset(e.end), e.text.as_str()))
        .collect();
    let mut out = text.to_string();
    for (s, e, t) in back_to_front(spans) {
        if s <= e && e <= out.len() {
            out.replace_range(s..e, t);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_home_folder_is_not_a_project() {
        let home = std::env::temp_dir().join(format!("mmte-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        for d in ["docs", "app/src", "repo/.git", "repo/src"] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        let home = home.canonicalize().unwrap();
        for d in ["", "app", "repo"] {
            std::fs::write(home.join(d).join("package.json"), "{}").unwrap();
        }
        let markers = ["package.json".to_string()];
        let root = |d: &str, repo: Option<&Path>| root_in(&home.join(d), &markers, repo, Some(&home));
        assert_eq!(root("docs", None), home.join("docs"));
        assert_eq!(root("app/src", None), home.join("app"));
        assert_eq!(root("repo/src", Some(&home.join("repo"))), home.join("repo"));
        // For a file directly in it there is nothing else.
        assert_eq!(root("", None).components().count(), home.components().count());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn framing() {
        let a = r#"{"jsonrpc":"2.0","id":1,"result":null}"#;
        let b = r#"{"jsonrpc":"2.0","method":"x","params":{"s":"é"}}"#;
        let raw = format!(
            "Content-Length: {}\r\nContent-Type: application/json\r\n\r\n{a}Content-Length: {}\r\n\r\n{b}",
            a.len(),
            b.len()
        );
        let mut r = BufReader::new(raw.as_bytes());
        assert_eq!(read_message(&mut r).unwrap().unwrap()["id"], 1);
        assert_eq!(read_message(&mut r).unwrap().unwrap()["params"]["s"], "é");
        assert!(read_message(&mut r).is_err());
    }

    /// Each of these took the memory the length asked for, which ended the editor.
    #[test]
    fn broken_framing() {
        let read = |raw: &str| read_message(&mut raw.as_bytes()).map_err(|e| e.kind());
        let garbled = Err(std::io::ErrorKind::InvalidData);
        for len in [
            "18446744073709551615",
            "4611686018427387904",
            "9999999999999",
            "99999999999999999999999",
            "-1",
            "x",
            "",
        ] {
            assert_eq!(read(&format!("Content-Length: {len}\r\n\r\n{{}}")), garbled, "{len:?}");
        }
        // Cut short, by an exit.
        let ended = Err(std::io::ErrorKind::UnexpectedEof);
        assert_eq!(read(&format!("Content-Length: {MAX_MESSAGE}\r\n\r\n{{}}")), ended);
        assert_eq!(read("Content-Length: 9"), ended);
        // Something else printed first is passed over, whatever it is.
        let noise = "x".repeat(MAX_LINE as usize * 2);
        let raw = [noise.as_bytes(), b"\xff\n\r\nContent-Length: 2\r\n\r\n{}"].concat();
        assert_eq!(read_message(&mut &raw[..]).unwrap(), Some(json!({})));
        assert_eq!(read("Content-Length: 2\r\n\r\n{x"), Ok(None));
    }

    #[test]
    fn symbols_in_both_shapes() {
        let at = |l: usize| json!({"start": {"line": l, "character": 3}, "end": {"line": l, "character": 6}});
        let nested = json!([{
            "name": "Dog", "kind": 23, "range": at(0), "selectionRange": at(1),
            "children": [{"name": "bark", "kind": 6, "range": at(2), "selectionRange": at(2)}],
        }]);
        let flat = json!([
            {"name": "run", "kind": 12, "containerName": "main", "location": {"uri": "file:///b", "range": at(4)}},
            {"name": "nowhere", "kind": 12, "location": {"uri": "file:///b"}},
        ]);
        let short = |v: &Value| -> Vec<String> {
            let line = |s: &Symbol| {
                format!(
                    "{} {} [{}] {}:{}",
                    s.kind, s.name, s.inside, s.place.uri, s.place.start.0
                )
            };
            symbols(v, "file:///a").iter().map(line).collect()
        };
        assert_eq!(
            short(&nested),
            ["struct Dog [] file:///a:1", "method bark [Dog] file:///a:2"]
        );
        assert_eq!(short(&flat), ["fn run [main] file:///b:4"]);
        assert!(symbols(&Value::Null, "file:///a").is_empty());
    }

    #[test]
    fn uris() {
        let p = Path::new("/tmp/a b/ü#.rs");
        let u = path_to_uri(p);
        // On macOS /tmp is a symlink to /private/tmp.
        let tmp = Path::new("/tmp").canonicalize().unwrap();
        assert_eq!(u, format!("file://{}/a%20b/%C3%BC%23.rs", tmp.display()));
        assert_eq!(uri_to_path(&u).unwrap(), tmp.join("a b/ü#.rs"));
        assert_eq!(uri_to_path("file:///x%2"), Some(PathBuf::from("/x%2")));
    }

    #[test]
    fn edits_to_a_string() {
        let text = "fn a() {\n    é = 1;\n}\n";
        let e = vec![
            Edit {
                start: (1, 4),
                end: (1, 5),
                text: "x".into(),
            },
            Edit {
                start: (0, 3),
                end: (0, 4),
                text: "bb".into(),
            },
        ];
        assert_eq!(
            apply_to_string(text, &e, PosEncoding::Utf16),
            "fn bb() {\n    x = 1;\n}\n"
        );
        let e8 = vec![Edit {
            start: (1, 4),
            end: (1, 6),
            text: "y".into(),
        }];
        assert_eq!(
            apply_to_string(text, &e8, PosEncoding::Utf8),
            "fn a() {\n    y = 1;\n}\n"
        );
    }

    #[test]
    fn edits_at_one_place() {
        let edit = |from, to, text: &str| Edit {
            start: (0, from),
            end: (0, to),
            text: text.into(),
        };
        let apply = |text: &str, e: &[Edit]| apply_to_string(text, e, PosEncoding::Utf16);
        // Inserts end up in the order the server gave them.
        assert_eq!(apply("x", &[edit(0, 0, "A"), edit(0, 0, "B")]), "ABx");
        // An insert goes before the text replaced there, whichever comes first.
        let (insert, replace) = (edit(1, 1, "I"), edit(1, 2, "R"));
        assert_eq!(apply("abc", &[insert.clone(), replace.clone()]), "aIRc");
        assert_eq!(apply("abc", &[replace, insert]), "aIRc");
    }

    #[test]
    fn location_shapes() {
        let loc = json!({"uri": "file:///a", "range": {"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 4}}});
        let link = json!([{"targetUri": "file:///b", "targetRange": {"start": {"line": 0, "character": 0}, "end": {"line": 9, "character": 0}},
            "targetSelectionRange": {"start": {"line": 3, "character": 4}, "end": {"line": 3, "character": 8}}}]);
        assert_eq!(locations(&loc)[0].start, (1, 2));
        assert_eq!(
            locations(&link)[0],
            Location {
                uri: "file:///b".into(),
                start: (3, 4),
                end: (3, 8)
            }
        );
        assert!(locations(&Value::Null).is_empty());
    }

    #[test]
    fn markup_forms() {
        assert_eq!(markup(&json!({"kind": "markdown", "value": "*x*"})), "*x*");
        assert_eq!(
            markup(&json!([{"language": "rust", "value": "fn f()"}, "doc"])),
            "```rust\nfn f()\n```\n\ndoc"
        );
    }
}
