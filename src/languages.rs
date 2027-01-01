//! Languages: the grammar registry shipped in the binary, plus the user's
//! languages.toml, and detecting a file's language.
//!
//! Both files use one schema. A `[[language]]` in languages.toml whose name is in
//! the registry overrides the keys it sets; any other name adds a language, so a
//! grammar the registry lacks needs only an entry with `repo` and `rev`.

use std::path::Path;

const REGISTRY: &str = include_str!("../runtime/grammars.toml");

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Language {
    pub name: String,
    /// Grammar source: repo URL and pinned commit. A language without one has no highlighting.
    pub repo: Option<String>,
    pub rev: Option<String>,
    /// Folder in the repo holding `src/`.
    pub path: Option<String>,
    /// Entry point; `tree_sitter_<name>` unless set.
    pub symbol: Option<String>,
    pub extensions: Vec<String>,
    pub filenames: Vec<String>,
    pub shebangs: Vec<String>,
    pub aliases: Vec<String>,
    /// Files that mark a project root, for the language server (phase 4).
    pub roots: Vec<String>,
    pub requires: Vec<String>,
    pub highlights: Vec<String>,
    pub injections: Vec<String>,
    pub server: Option<Command>,
    /// Time allowed for initialize, not indexing.
    pub initialize_timeout_ms: Option<u64>,
    /// Protocol identity can differ from the syntax grammar's name.
    pub lsp_id: Option<String>,
    /// Exact file basenames whose protocol identity differs from the default.
    pub lsp_ids: std::collections::BTreeMap<String, String>,
    /// Allow Bash language servers on Zsh files despite incomplete support.
    pub lsp_zsh: bool,
    /// Where a plugin installs that server, if one does.
    pub server_bin: Option<std::path::PathBuf>,
    /// Every folder plugins install servers in, for a `server` or `formatter` that no
    /// plugin offers but that came with one it does.
    pub managed_bins: Vec<std::path::PathBuf>,
    /// Servers a plugin knows for it, used when `server` isn't set.
    pub offered: Vec<Offered>,
    pub formatter: Option<Command>,
    pub tab_width: Option<usize>,
    pub shift_width: Option<usize>,
    pub expand_tab: Option<bool>,
    /// How `gc` comments a line: `//`, or with `%s` for the text, `<!-- %s -->`.
    pub comment: Option<String>,
    /// Run the formatter command when writing the file.
    pub format_on_save: bool,
}

/// A language server a plugin knows, which may not be installed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Offered {
    pub command: Command,
    pub managed_bin: Option<std::path::PathBuf>,
    pub health_args: Option<&'static [&'static str]>,
    pub roots: Vec<String>,
    /// How to get one.
    pub hint: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Command {
    pub command: String,
    pub args: Vec<String>,
    /// For a server: its settings, as JSON. Sent as `initializationOptions` and
    /// in answer to `workspace/configuration`.
    pub config: Option<String>,
}

impl Language {
    pub fn symbol(&self) -> String {
        self.symbol
            .clone()
            .unwrap_or_else(|| format!("tree_sitter_{}", self.name))
    }

    /// The grammar and the language server need not recognize the same dialect.
    /// Bash diagnostics are not reliable for Zsh. Opt-in is explicit even when
    /// the user selected a Bash server for their ordinary shell scripts.
    pub fn lsp_allowed(&self, path: &Path, first_line: &str) -> bool {
        if self.name != "bash" || self.lsp_zsh {
            return true;
        }
        let file = path.file_name().and_then(|f| f.to_str()).unwrap_or("");
        let ext = path.extension().and_then(|f| f.to_str()).unwrap_or("");
        !(ext.eq_ignore_ascii_case("zsh")
            || matches!(file, ".zshrc" | ".zprofile" | ".zshenv" | ".zlogin" | ".zlogout")
            || shebang(first_line) == Some("zsh"))
    }

    /// LSP's protocol identity, independent of Tree-sitter grammar selection.
    pub fn lsp_language_id(&self, path: &Path) -> &str {
        let filename = path.file_name().and_then(|f| f.to_str()).unwrap_or("");
        if let Some(id) = self.lsp_ids.get(filename).or(self.lsp_id.as_ref()) {
            return id;
        }
        if self.name == "json" {
            let ext = path.extension().and_then(|f| f.to_str()).unwrap_or("");
            let is_config =
                filename.ends_with(".json") && (filename.starts_with("tsconfig.") || filename.starts_with("jsconfig."));
            let vscode_config = path.parent().and_then(Path::file_name).is_some_and(|p| p == ".vscode")
                && matches!(
                    filename,
                    "settings.json" | "launch.json" | "tasks.json" | "extensions.json"
                );
            if ext.eq_ignore_ascii_case("jsonc") || is_config || vscode_config {
                return "jsonc";
            }
        }
        match self.name.as_str() {
            "bash" => "shellscript",
            "tsx" => "typescriptreact",
            "markdown_inline" => "markdown",
            n => n,
        }
    }

    /// The folders to look in for a command languages.toml names, before PATH. Those of
    /// plugins only count when it is nowhere else: pip's have a `python` too.
    fn dirs_for(&self, cmd: &Command, first: &[std::path::PathBuf]) -> Vec<std::path::PathBuf> {
        let mut dirs = first.to_vec();
        if find_program(&cmd.command, first).is_none() {
            dirs.extend(self.managed_bins.iter().cloned());
        }
        dirs
    }

    /// The folders to look in for its formatter, before PATH.
    pub fn formatter_dirs(&self, first: &[std::path::PathBuf]) -> Vec<std::path::PathBuf> {
        match &self.formatter {
            Some(cmd) => self.dirs_for(cmd, first),
            None => first.to_vec(),
        }
    }

    /// Its server and the files that mark a project: the one it is set to, else the first
    /// offered that is installed, looked for in `first` and then on PATH.
    pub fn server_in(&self, first: &[std::path::PathBuf]) -> Option<(Command, &[String])> {
        self.server_candidates(first).into_iter().next()
    }

    /// Ordered, resolved candidates. Keep the explicit override exclusive, even if missing.
    /// Keep the actual launch path in the command so two packages exporting the same
    /// executable name cannot be confused when launching or reusing a server.
    pub fn server_candidates(&self, first: &[std::path::PathBuf]) -> Vec<(Command, &[String])> {
        let resolve = |cmd: &Command, managed: Option<&std::path::Path>, first: &[std::path::PathBuf]| {
            let dirs = first
                .iter()
                .cloned()
                .chain(managed.map(Path::to_path_buf))
                .collect::<Vec<_>>();
            find_program(&cmd.command, &dirs).map(|path| Command {
                command: path.to_string_lossy().into_owned(),
                ..cmd.clone()
            })
        };
        if let Some(c) = &self.server {
            // One a plugin offers is only looked for where that one is installed.
            let found = match &self.server_bin {
                Some(bin) => resolve(c, Some(bin), first),
                None => resolve(c, None, &self.dirs_for(c, first)),
            };
            return vec![(found.unwrap_or_else(|| c.clone()), &self.roots)];
        }
        self.offered
            .iter()
            .filter_map(|o| {
                let cmd = resolve(&o.command, o.managed_bin.as_deref(), first)?;
                let roots = if self.roots.is_empty() { &o.roots } else { &self.roots };
                Some((cmd, roots.as_slice()))
            })
            .collect()
    }

    /// Probe declared for a resolved offer. Explicit overrides retain their
    /// existing --version check; offers without one are only located.
    pub fn health_args_for(&self, resolved: &Command, first: &[std::path::PathBuf]) -> Option<&'static [&'static str]> {
        if self.server.is_some() {
            return Some(&["--version"]);
        }
        self.offered.iter().find_map(|offer| {
            let mut dirs = first.to_vec();
            dirs.extend(offer.managed_bin.clone());
            let p = find_program(&offer.command.command, &dirs)?;
            (p == Path::new(&resolved.command) && offer.command.args == resolved.args)
                .then_some(offer.health_args)
                .flatten()
        })
    }

    /// Whether `name` (a code fence tag, an injection name) means this language.
    pub fn answers_to(&self, name: &str) -> bool {
        let name = name.trim().to_ascii_lowercase();
        self.name == name || self.aliases.iter().chain(&self.extensions).any(|a| *a == name)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Languages {
    pub list: Vec<Language>,
}

impl Languages {
    /// The registry with `user` (the text of languages.toml) applied on top.
    pub fn load(user: Option<&str>) -> Result<Languages, String> {
        let mut list = parse(REGISTRY, "grammar").map_err(|e| format!("built-in registry: {e}"))?;
        if let Some(text) = user {
            for lang in parse_overrides(text)? {
                match list.iter_mut().find(|l| l.name == lang.0.name) {
                    Some(existing) => apply(existing, &lang.1).map_err(|e| format!("language {}: {e}", lang.0.name))?,
                    None => list.push(lang.0),
                }
            }
        }
        Ok(Languages { list })
    }

    /// Adds what a plugin offers, with the languages that are new.
    pub fn offer(&mut self, servers: Vec<crate::api::LanguageServer>) {
        self.offer_managed(
            servers
                .into_iter()
                .map(|server| crate::api::ManagedServer {
                    server,
                    bin: None,
                    health_args: None,
                    named_only: false,
                })
                .collect(),
        );
    }

    /// The same, for servers that are each installed in a folder of their own.
    pub fn offer_managed(&mut self, servers: Vec<crate::api::ManagedServer>) {
        let strings = |l: &[&str]| l.iter().map(|s| s.to_string()).collect();
        // languages.toml may name any of them, for any language.
        for lang in self.list.iter_mut().filter(|l| l.server_bin.is_none()) {
            let Some(set) = &lang.server else { continue };
            let known = servers.iter().find(|s| s.server.command == set.command);
            lang.server_bin = known.and_then(|s| s.bin.clone());
        }
        for lang in &mut self.list {
            if lang.server.is_none() && lang.formatter.is_none() {
                continue;
            }
            for bin in servers.iter().filter_map(|s| s.bin.as_ref()) {
                if !lang.managed_bins.contains(bin) {
                    lang.managed_bins.push(bin.clone());
                }
            }
        }
        for crate::api::ManagedServer {
            server: s,
            bin,
            health_args,
            named_only: _,
        } in servers.into_iter().filter(|s| !s.named_only)
        {
            let at = self.list.iter().position(|l| l.name == s.language).unwrap_or_else(|| {
                self.list.push(Language {
                    name: s.language.into(),
                    ..Language::default()
                });
                self.list.len() - 1
            });
            let lang = &mut self.list[at];
            // languages.toml may have named it only to change a setting.
            if lang.extensions.is_empty() && lang.filenames.is_empty() {
                for f in s.files {
                    match f.strip_prefix("*.") {
                        Some(e) => lang.extensions.push(e.into()),
                        None => lang.filenames.push(f.to_string()),
                    }
                }
            }
            lang.offered.push(Offered {
                command: Command {
                    command: s.command.into(),
                    args: strings(s.args),
                    config: s.config.map(str::to_string),
                },
                managed_bin: bin,
                health_args,
                roots: strings(s.roots),
                hint: s.hint,
            });
        }
    }

    pub fn get(&self, name: &str) -> Option<&Language> {
        self.list.iter().find(|l| l.name == name)
    }

    /// A language by name or alias, for injections and code fences.
    pub fn find(&self, name: &str) -> Option<&Language> {
        self.get(name).or_else(|| self.list.iter().find(|l| l.answers_to(name)))
    }

    /// The language of a file, from its name, then its extension, then a `#!` line.
    pub fn detect(&self, path: Option<&Path>, first_line: &str) -> Option<&Language> {
        if let Some(path) = path {
            let file = path.file_name().and_then(|f| f.to_str()).unwrap_or("");
            if let Some(l) = self.list.iter().find(|l| l.filenames.iter().any(|f| f == file)) {
                return Some(l);
            }
            if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                if let Some(l) = self.list.iter().find(|l| l.extensions.iter().any(|e| e == ext)) {
                    return Some(l);
                }
                // Exact case wins first (.C is C++); otherwise use the lower-case extension.
                let lower = ext.to_ascii_lowercase();
                if lower != ext {
                    if let Some(l) = self.list.iter().find(|l| l.extensions.iter().any(|e| e == &lower)) {
                        return Some(l);
                    }
                }
            }
            // `Dockerfile.*` comes last: Dockerfile.md is Markdown.
            if let Some(l) = self.list.iter().find(|l| {
                l.filenames.iter().any(|f| {
                    f.strip_suffix('*')
                        .is_some_and(|prefix| !prefix.is_empty() && file.starts_with(prefix))
                })
            }) {
                return Some(l);
            }
        }
        let interpreter = shebang(first_line)?;
        self.list.iter().find(|l| l.shebangs.iter().any(|s| *s == interpreter))
    }
}

/// `#!/usr/bin/env python3 -u` and `#!/bin/bash` give `python3` and `bash`.
fn shebang(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("#!")?;
    let mut words = rest.split_whitespace();
    let first = words.next()?;
    let prog = first.rsplit('/').next()?;
    if prog == "env" {
        words
            .find(|w| !w.starts_with('-'))
            .map(|w| w.rsplit('/').next().unwrap_or(w))
    } else {
        Some(prog)
    }
}

const KEYS: &[&str] = &[
    "name",
    "repo",
    "rev",
    "path",
    "symbol",
    "extensions",
    "filenames",
    "shebangs",
    "aliases",
    "roots",
    "requires",
    "highlights",
    "injections",
    "server",
    "initialize_timeout_ms",
    "lsp_id",
    "lsp_ids",
    "lsp_zsh",
    "formatter",
    "tab_width",
    "shift_width",
    "expand_tab",
    "comment",
    "format_on_save",
];

fn parse(text: &str, array: &str) -> Result<Vec<Language>, String> {
    Ok(parse_overrides_in(text, array)?.into_iter().map(|(l, _)| l).collect())
}

fn parse_overrides(text: &str) -> Result<Vec<(Language, toml::Table)>, String> {
    parse_overrides_in(text, "language")
}

/// Each entry as a full language and as the raw table, so an override can apply
/// only the keys it sets.
fn parse_overrides_in(text: &str, array: &str) -> Result<Vec<(Language, toml::Table)>, String> {
    let table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    for key in table.keys() {
        if key != array {
            return Err(format!("unknown key {key:?}: entries go in [[{array}]]"));
        }
    }
    let Some(entries) = table.get(array) else {
        return Ok(Vec::new());
    };
    let entries = entries
        .as_array()
        .ok_or_else(|| format!("{array} must be an array of tables ([[{array}]])"))?;
    let mut out = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        let t = e
            .as_table()
            .ok_or_else(|| format!("[[{array}]] #{} is not a table", i + 1))?;
        let name = t
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("[[{array}]] #{} needs a name", i + 1))?;
        let mut lang = Language {
            name: name.to_string(),
            ..Language::default()
        };
        apply(&mut lang, t).map_err(|e| format!("language {name}: {e}"))?;
        out.push((lang, t.clone()));
    }
    Ok(out)
}

fn apply(lang: &mut Language, t: &toml::Table) -> Result<(), String> {
    for (k, v) in t {
        if !KEYS.contains(&k.as_str()) {
            return Err(format!("unknown key {k:?}"));
        }
        let string = || {
            v.as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("{k} must be a string"))
        };
        let list = || -> Result<Vec<String>, String> {
            v.as_array()
                .and_then(|a| a.iter().map(|x| x.as_str().map(str::to_string)).collect())
                .ok_or_else(|| format!("{k} must be a list of strings"))
        };
        let number = || {
            v.as_integer()
                .filter(|n| *n > 0)
                .map(|n| n as usize)
                .ok_or_else(|| format!("{k} must be a positive number"))
        };
        match k.as_str() {
            "name" => {}
            "repo" => lang.repo = Some(string()?),
            "rev" => lang.rev = Some(string()?),
            "path" => lang.path = Some(string()?),
            "symbol" => lang.symbol = Some(string()?),
            "extensions" => lang.extensions = list()?,
            "filenames" => lang.filenames = list()?,
            "shebangs" => lang.shebangs = list()?,
            "aliases" => lang.aliases = list()?,
            "roots" => lang.roots = list()?,
            "requires" => lang.requires = list()?,
            "highlights" => lang.highlights = list()?,
            "injections" => lang.injections = list()?,
            "server" => lang.server = Some(command(v).map_err(|e| format!("server: {e}"))?),
            "initialize_timeout_ms" => {
                lang.initialize_timeout_ms = Some(
                    v.as_integer()
                        .filter(|n| (1..=3_600_000).contains(n))
                        .ok_or("initialize_timeout_ms must be between 1 and 3600000")? as u64,
                );
            }
            "lsp_id" => {
                let id = string()?;
                if id.trim().is_empty() {
                    return Err("lsp_id must not be empty".into());
                }
                lang.lsp_id = Some(id);
            }
            "lsp_ids" => {
                let ids = v.as_table().ok_or("lsp_ids must map file names to language IDs")?;
                lang.lsp_ids = ids
                    .iter()
                    .map(|(file, value)| {
                        let id = value
                            .as_str()
                            .filter(|id| !id.trim().is_empty())
                            .ok_or("lsp_ids values must be nonempty strings")?;
                        if file.is_empty() || file.contains('/') || file.contains('\\') {
                            return Err("lsp_ids keys must be file basenames");
                        }
                        Ok((file.clone(), id.to_string()))
                    })
                    .collect::<Result<_, _>>()?;
            }
            "lsp_zsh" => lang.lsp_zsh = v.as_bool().ok_or("lsp_zsh must be true or false")?,
            "formatter" => lang.formatter = Some(command(v).map_err(|e| format!("formatter: {e}"))?),
            "tab_width" => lang.tab_width = Some(number()?),
            "shift_width" => lang.shift_width = Some(number()?),
            "expand_tab" => lang.expand_tab = Some(v.as_bool().ok_or("expand_tab must be true or false")?),
            "comment" => lang.comment = Some(string()?).filter(|s| !s.trim().is_empty() && s.trim() != "%s"),
            "format_on_save" => lang.format_on_save = v.as_bool().ok_or("format_on_save must be true or false")?,
            _ => unreachable!(),
        }
    }
    Ok(())
}

/// `{ command = "rustfmt", args = ["--emit=stdout"] }`, or just `"rustfmt"`.
fn command(v: &toml::Value) -> Result<Command, String> {
    if let Some(s) = v.as_str() {
        return Ok(Command {
            command: s.to_string(),
            ..Command::default()
        });
    }
    let t = v.as_table().ok_or("expected a string or { command, args }")?;
    let mut c = Command::default();
    for (k, v) in t {
        match k.as_str() {
            "command" => c.command = v.as_str().ok_or("command must be a string")?.to_string(),
            "args" => {
                c.args = v
                    .as_array()
                    .and_then(|a| a.iter().map(|x| x.as_str().map(str::to_string)).collect())
                    .ok_or("args must be a list of strings")?
            }
            "config" => c.config = Some(toml_to_json(v).to_string()),
            _ => return Err(format!("unknown key {k:?}")),
        }
    }
    if c.command.is_empty() {
        return Err("missing command".into());
    }
    Ok(c)
}

/// TOML settings as JSON, for a language server.
pub fn toml_to_json(v: &toml::Value) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        toml::Value::String(s) => J::String(s.clone()),
        toml::Value::Integer(i) => J::from(*i),
        toml::Value::Float(f) => serde_json::Number::from_f64(*f).map_or(J::Null, J::Number),
        toml::Value::Boolean(b) => J::Bool(*b),
        toml::Value::Datetime(d) => J::String(d.to_string()),
        toml::Value::Array(a) => J::Array(a.iter().map(toml_to_json).collect()),
        toml::Value::Table(t) => J::Object(t.iter().map(|(k, v)| (k.clone(), toml_to_json(v))).collect()),
    }
}

/// Finds a program in the `first` folders (config.toml's `tool_path`), then on
/// PATH. `~/` means the home folder.
pub fn find_program(cmd: &str, first: &[std::path::PathBuf]) -> Option<std::path::PathBuf> {
    let cmd = expand_home(cmd);
    if cmd.contains('/') {
        let p = std::path::PathBuf::from(cmd);
        return executable(&p).then(|| absolute_program(p));
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    first
        .iter()
        .cloned()
        .chain(std::env::split_paths(&path))
        .map(|d| d.join(&cmd))
        .find(|p| executable(p))
        .map(absolute_program)
}

fn absolute_program(p: std::path::PathBuf) -> std::path::PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().map_or(p.clone(), |dir| dir.join(p))
    }
}

fn executable(p: &Path) -> bool {
    let Ok(meta) = p.metadata() else { return false };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Runs `program --version`, or with other `args`, for at most two seconds: whether it
/// was done by then. `Err` holds the first line it printed when it failed: a rustup stub
/// for a component that isn't installed, say.
pub fn check_runs(program: &std::path::Path, args: &[&str]) -> Result<bool, String> {
    use std::process::{Command, Stdio};
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => return Ok(true),
            Ok(Some(_)) => {
                let mut err = String::new();
                if let Some(mut e) = child.stderr.take() {
                    let _ = std::io::Read::read_to_string(&mut e, &mut err);
                }
                let line = err
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("exited with an error");
                return Err(line.trim().to_string());
            }
            // It started, but some are slow to, or take no notice of --version.
            Ok(None) if std::time::Instant::now() > until => {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(false);
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
            Err(e) => return Err(e.to_string()),
        }
    }
}

pub fn expand_home(s: &str) -> String {
    match (s.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => format!("{}/{rest}", home.to_string_lossy()),
        _ => s.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_valid() {
        let l = Languages::load(None).unwrap();
        for lang in &l.list {
            assert!(
                lang.repo.is_some() && lang.rev.as_ref().unwrap().len() == 40,
                "{}",
                lang.name
            );
            assert!(!lang.highlights.is_empty(), "{}", lang.name);
            for q in lang.highlights.iter().chain(&lang.injections) {
                if let Some((other, _)) = q.split_once(':') {
                    assert!(l.get(other).is_some(), "{}: {q}", lang.name);
                }
            }
            for r in &lang.requires {
                assert!(l.get(r).is_some(), "{}: requires {r}", lang.name);
            }
        }
    }

    #[test]
    fn detection() {
        let l = Languages::load(None).unwrap();
        let name = |p: &str, first: &str| l.detect(Some(Path::new(p)), first).map(|l| l.name.as_str());
        assert_eq!(name("src/main.rs", ""), Some("rust"));
        assert_eq!(name("MAIN.PY", ""), Some("python"));
        assert_eq!(name("source.C", ""), Some("cpp"));
        assert_eq!(name("source.c", ""), Some("c"));
        assert_eq!(name("Cargo.lock", ""), Some("toml"));
        assert_eq!(name("/home/u/.zshrc", ""), Some("bash"));
        assert_eq!(name("script", "#!/usr/bin/env python3"), Some("python"));
        assert_eq!(name("run", "#!/bin/sh -e"), Some("bash"));
        assert_eq!(name("notes.txt", "hello"), None);
        assert_eq!(l.find("JS").map(|l| l.name.as_str()), Some("javascript"));
        assert_eq!(l.find("sh").map(|l| l.name.as_str()), Some("bash"));
    }

    #[test]
    fn protocol_identity_is_independent_of_grammar() {
        let l = Languages::load(None).unwrap();
        for (name, id) in [
            ("settings.jsonc", "jsonc"),
            ("SETTINGS.JSONC", "jsonc"),
            ("tsconfig.json", "jsonc"),
            ("tsconfig.build.json", "jsonc"),
            ("jsconfig.json", "jsonc"),
            (".vscode/settings.json", "jsonc"),
            ("strict.json", "json"),
            ("settings.json", "json"),
            ("tsconfiguration.json", "json"),
        ] {
            let path = Path::new(name);
            let lang = l.detect(Some(path), "").unwrap();
            assert_eq!(lang.name, "json", "{name} keeps its grammar");
            assert_eq!(lang.lsp_language_id(path), id, "{name}");
        }
        let l = Languages::load(Some(
            r#"
            [[language]]
            name = "json"
            lsp_ids = { "custom.json" = "jsonc", "tsconfig.json" = "json" }
            [[language]]
            name = "markdown"
            lsp_id = "markdown-custom"
        "#,
        ))
        .unwrap();
        let json = l.get("json").unwrap();
        assert_eq!(json.lsp_language_id(Path::new("custom.json")), "jsonc");
        assert_eq!(json.lsp_language_id(Path::new("tsconfig.json")), "json");
        assert_eq!(json.lsp_language_id(Path::new("strict.json")), "json");
        assert_eq!(
            l.get("markdown").unwrap().lsp_language_id(Path::new("README.md")),
            "markdown-custom"
        );
    }

    #[test]
    fn zsh_keeps_highlighting_but_requires_lsp_opt_in() {
        let l = Languages::load(None).unwrap();
        for (name, shebang) in [
            ("test.zsh", ""),
            ("test.ZSH", ""),
            (".zshrc", ""),
            (".zprofile", ""),
            (".zshenv", ""),
            (".zlogin", ""),
            (".zlogout", ""),
            ("script", "#!/usr/bin/env zsh"),
            ("script.sh", "#!/bin/zsh"),
            ("script.sh", "#!/usr/bin/env -S zsh -f"),
        ] {
            let path = Path::new(name);
            let lang = l.detect(Some(path), shebang).unwrap();
            assert_eq!(lang.name, "bash", "{name} keeps its grammar");
            assert!(!lang.lsp_allowed(path, shebang), "{name} should not run Bash LSP");
        }
        let bash = l.get("bash").unwrap();
        assert!(bash.lsp_allowed(Path::new(".bashrc"), ""));
        assert!(bash.lsp_allowed(Path::new("script.sh"), "#!/bin/bash"));
        let override_l = Languages::load(Some(
            r#"
            [[language]]
            name = "bash"
            server = { command = "bash-language-server", args = ["start"] }
        "#,
        ))
        .unwrap();
        assert!(!override_l.get("bash").unwrap().lsp_allowed(Path::new(".zshrc"), ""));
        let opted = Languages::load(Some(
            r#"
            [[language]]
            name = "bash"
            lsp_zsh = true
        "#,
        ))
        .unwrap();
        assert!(opted.get("bash").unwrap().lsp_allowed(Path::new(".zshrc"), ""));
    }

    #[test]
    fn a_name_with_any_extension_comes_last() {
        let docker = "[[language]]\nname = \"dockerfile\"\nfilenames = [\"Dockerfile\", \"Dockerfile.*\"]\n";
        let l = Languages::load(Some(docker)).unwrap();
        let name = |p: &str| l.detect(Some(Path::new(p)), "").map(|l| l.name.as_str());
        assert_eq!(name("Dockerfile"), Some("dockerfile"));
        assert_eq!(name("Dockerfile.dev"), Some("dockerfile"));
        assert_eq!(name("Dockerfile.md"), Some("markdown"));
        assert_eq!(name("Dockerfile.PY"), Some("python"));
        assert_eq!(name("Dockerfiles"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_slow_program_is_not_a_broken_one() {
        let sh = |script: &str| check_runs(Path::new("/bin/sh"), &["-c", script]);
        assert_eq!(sh("exit 0"), Ok(true));
        assert_eq!(sh("exec sleep 30"), Ok(false));
        assert_eq!(sh("echo no component >&2; exit 1"), Err("no component".into()));
    }

    #[test]
    fn user_overrides_and_additions() {
        let user = r#"
            [[language]]
            name = "rust"
            roots = ["Cargo.toml"]
            server = { command = "rust-analyzer" }
            formatter = { command = "rustfmt", args = ["--emit=stdout"] }

            [[language]]
            name = "nix"
            repo = "https://example.com/tree-sitter-nix"
            rev = "0123"
            extensions = ["nix"]
            tab_width = 2
            expand_tab = true
        "#;
        let l = Languages::load(Some(user)).unwrap();
        let rust = l.get("rust").unwrap();
        assert_eq!(rust.extensions, vec!["rs"]);
        assert_eq!(rust.server.as_ref().unwrap().command, "rust-analyzer");
        assert_eq!(rust.formatter.as_ref().unwrap().args, vec!["--emit=stdout"]);
        let nix = l.detect(Some(Path::new("a.nix")), "").unwrap();
        assert_eq!((nix.tab_width, nix.expand_tab), (Some(2), Some(true)));
        assert!(Languages::load(Some("[[language]]\nname = \"x\"\ncolour = 1\n")).is_err());
        assert!(Languages::load(Some("[language]\nname = \"x\"\n")).is_err());
    }
}
