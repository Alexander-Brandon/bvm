//! `mmte grammar list|sync|build` and `mmte health`.
//!
//! A grammar is installed from its pinned commit: fetched with git, which checks
//! every file against the commit hash, then its C sources are compiled with the system compiler into
//! `<config>/grammars/<lang>.so`, and its query files are copied to
//! `<config>/queries/<lang>/`. Nothing runs inside the editor but the compiled parser.
//! Each library is loaded and its queries compiled before it replaces an old one.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::Config;
use crate::languages::Language;
use crate::syntax::{self, Runtime};

const USAGE: &str = "usage: mmte grammar list | sync | build <language>...";

/// Runs a subcommand; returns the process exit code.
pub fn grammar_command(args: &[String], cfg: &Config) -> i32 {
    let result = match args.first().map(String::as_str) {
        Some("list") if args.len() == 1 => {
            list(cfg);
            Ok(())
        }
        Some("sync") if args.len() == 1 => sync(cfg),
        Some("build") if args.len() > 1 => build_named(cfg, &args[1..]),
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("mmte: {e}");
            1
        }
    }
}

fn installed_rev(cfg: &Config, name: &str) -> Option<String> {
    let rev = fs::read_to_string(cfg.dir.join("grammars").join(format!("{name}.rev"))).ok()?;
    cfg.dir
        .join("grammars")
        .join(format!("{name}.so"))
        .exists()
        .then(|| rev.trim().to_string())
}

fn list(cfg: &Config) {
    println!("{:<16} {:<10} {:<10} files", "language", "installed", "wanted");
    // One only a plugin has a server for has no grammar to list.
    for l in cfg
        .languages
        .list
        .iter()
        .filter(|l| l.repo.is_some() || l.offered.is_empty())
    {
        let wanted = wanted(cfg).contains(&l.name);
        let installed = match (installed_rev(cfg, &l.name), &l.rev) {
            (Some(have), Some(pin)) if &have == pin => "yes",
            (Some(_), _) => "outdated",
            (None, _) => "",
        };
        let files: Vec<String> = l
            .extensions
            .iter()
            .map(|e| format!(".{e}"))
            .chain(l.filenames.iter().cloned())
            .collect();
        println!(
            "{:<16} {:<10} {:<10} {}",
            l.name,
            installed,
            if wanted { "yes" } else { "" },
            files.join(" ")
        );
    }
    println!(
        "\nInstall a language by adding it to `languages` in {}",
        cfg.dir.join("config.toml").display()
    );
    println!("and running `mmte grammar sync`.");
}

/// The configured languages plus the grammars they inject and cannot do without.
fn wanted(cfg: &Config) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut todo = cfg.install.clone();
    while let Some(name) = todo.pop() {
        if out.contains(&name) {
            continue;
        }
        if let Some(l) = cfg.languages.get(&name) {
            todo.extend(l.requires.iter().cloned());
        }
        out.push(name);
    }
    out.sort();
    out
}

fn sync(cfg: &Config) -> Result<(), String> {
    if !cfg.errors.is_empty() {
        for e in &cfg.errors {
            eprintln!("mmte: {e}");
        }
    }
    // Grammars not listed are removed below, so the list has to be the one that was meant.
    let doubtful = |e: &String| e.starts_with("languages.toml:") || e.starts_with("config.toml: languages");
    if cfg.unreadable || cfg.errors.iter().any(doubtful) {
        return Err("grammars left as they were: fix the languages list first".into());
    }
    let want = wanted(cfg);
    let mut fetcher = Fetcher::new(cfg)?;
    let mut failed = 0;
    for name in &want {
        let lang = cfg
            .languages
            .get(name)
            .ok_or_else(|| format!("no language called {name:?}"))?;
        if lang.rev.is_some() && installed_rev(cfg, name) == lang.rev {
            println!("{name}: up to date");
            continue;
        }
        match install(cfg, lang, &mut fetcher) {
            Ok(()) => println!("{name}: installed {}", short(lang.rev.as_deref().unwrap_or(""))),
            Err(e) => {
                eprintln!("{name}: {e}");
                failed += 1;
            }
        }
    }
    // Remove what is no longer listed.
    let gdir = cfg.dir.join("grammars");
    if let Ok(entries) = fs::read_dir(&gdir) {
        for e in entries.flatten() {
            let file = e.file_name().to_string_lossy().to_string();
            let Some(name) = file.strip_suffix(".so") else { continue };
            if !want.iter().any(|w| w == name) {
                let _ = fs::remove_file(e.path());
                let _ = fs::remove_file(gdir.join(format!("{name}.rev")));
                let _ = fs::remove_dir_all(cfg.dir.join("queries").join(name));
                println!("{name}: removed (not in config.toml languages)");
            }
        }
    }
    if want.is_empty() {
        println!(
            "No languages configured. Add for example languages = [\"rust\", \"lua\"] to {}",
            cfg.dir.join("config.toml").display()
        );
    }
    if failed > 0 {
        return Err(format!("{failed} grammar(s) failed"));
    }
    Ok(())
}

fn build_named(cfg: &Config, names: &[String]) -> Result<(), String> {
    let mut fetcher = Fetcher::new(cfg)?;
    for name in names {
        let lang = cfg
            .languages
            .get(name)
            .ok_or_else(|| format!("no language called {name:?}"))?;
        install(cfg, lang, &mut fetcher).map_err(|e| format!("{name}: {e}"))?;
        println!("{name}: installed {}", short(lang.rev.as_deref().unwrap_or("")));
    }
    Ok(())
}

fn short(rev: &str) -> &str {
    &rev[..rev.len().min(12)]
}

/// Downloads and unpacks repos at pinned commits, once each per run.
struct Fetcher {
    dir: PathBuf,
    got: HashMap<(String, String), PathBuf>,
}

impl Fetcher {
    /// Works in a new folder inside the user's own config folder, never a shared
    /// temp folder: the sources fetched there get compiled and loaded into the
    /// editor, so no other user may be able to create or change them.
    fn new(cfg: &Config) -> Result<Fetcher, String> {
        let parent = cfg.dir.join("grammars");
        fs::create_dir_all(&parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let dir = parent.join(format!(".build-{}-{nanos}", std::process::id()));
        // `create`, not `create_all`: fails if the folder already exists.
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Fetcher {
            dir,
            got: HashMap::new(),
        })
    }

    /// Fetches `repo` at commit `rev` with git, which checks every file
    /// against the commit's hash: what is built is exactly what was pinned.
    fn fetch(&mut self, repo: &str, rev: &str) -> Result<PathBuf, String> {
        let key = (repo.to_string(), rev.to_string());
        if let Some(p) = self.got.get(&key) {
            return Ok(p.clone());
        }
        let dest = self.dir.join(format!("src-{}", self.got.len()));
        for args in git_steps(repo, rev, &dest)? {
            run(Command::new("git").args(&args).env("GIT_TERMINAL_PROMPT", "0"))
                .map_err(|e| format!("fetching {repo} at {}: {e}", short(rev)))?;
        }
        let head = Command::new("git")
            .arg("-C")
            .arg(&dest)
            .args(["rev-parse", "HEAD"])
            .output()
            .map_err(|e| e.to_string())?;
        if String::from_utf8_lossy(&head.stdout).trim() != rev {
            return Err(format!("{repo}: got another commit than {}", short(rev)));
        }
        self.got.insert(key, dest.clone());
        Ok(dest)
    }
}

impl Drop for Fetcher {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The git commands that fetch `repo` at `rev` into `dest`, a new folder.
/// HTTPS only; objects checked as they arrive; no hooks.
fn git_steps(repo: &str, rev: &str, dest: &Path) -> Result<Vec<Vec<String>>, String> {
    if !repo.starts_with("https://") {
        return Err(format!("repo must be an https URL: {repo}"));
    }
    // A full commit hash: anything shorter or a branch name could move.
    if rev.len() != 40 || !rev.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("rev must be a full 40-character commit hash: {rev}"));
    }
    let dest = dest.to_string_lossy().to_string();
    let safe = [
        "-c",
        "protocol.allow=never",
        "-c",
        "protocol.https.allow=always",
        "-c",
        "transfer.fsckObjects=true",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "advice.detachedHead=false",
    ];
    let step = |rest: &[&str]| -> Vec<String> {
        let mut v = vec!["-C".to_string(), dest.clone()];
        v.extend(safe.iter().map(|s| s.to_string()));
        v.extend(rest.iter().map(|s| s.to_string()));
        v
    };
    Ok(vec![
        vec!["init".into(), "-q".into(), dest.clone()],
        step(&["fetch", "-q", "--depth", "1", "--no-tags", repo, rev]),
        step(&["checkout", "-q", "FETCH_HEAD"]),
    ])
}

fn run(cmd: &mut Command) -> Result<(), String> {
    let program = cmd.get_program().to_string_lossy().to_string();
    let out = cmd.output().map_err(|e| format!("can't run {program}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let first: Vec<&str> = err.lines().take(6).collect();
    Err(format!("{program} failed: {}", first.join("\n  ")))
}

fn install(cfg: &Config, lang: &Language, fetcher: &mut Fetcher) -> Result<(), String> {
    let (Some(repo), Some(rev)) = (&lang.repo, &lang.rev) else {
        return Err("no repo and rev to install from".into());
    };
    let root = fetcher.fetch(repo, rev)?;
    let src = root.join(lang.path.as_deref().unwrap_or(".")).join("src");
    if !src.join("parser.c").exists() {
        return Err(format!("no src/parser.c in {repo} at {}", short(rev)));
    }

    let gdir = cfg.dir.join("grammars");
    fs::create_dir_all(&gdir).map_err(|e| format!("{}: {e}", gdir.display()))?;
    let tmp_lib = gdir.join(format!(".{}.so.tmp", lang.name));
    compile(&src, &tmp_lib)?;

    // Gather the queries, from this repo or another language's.
    let mut queries: Vec<(&str, String)> = Vec::new();
    for (file, parts) in [
        ("highlights.scm", &lang.highlights),
        ("injections.scm", &lang.injections),
    ] {
        let mut text = String::new();
        for part in parts {
            let (dir, path) = match part.split_once(':') {
                Some((other, path)) => {
                    let o = cfg
                        .languages
                        .get(other)
                        .ok_or_else(|| format!("{part}: no language {other:?}"))?;
                    let (Some(r), Some(v)) = (&o.repo, &o.rev) else {
                        return Err(format!("{part}: {other} has no repo"));
                    };
                    (fetcher.fetch(r, v)?, path)
                }
                None => (root.clone(), part.as_str()),
            };
            let q = fs::read_to_string(dir.join(path)).map_err(|e| format!("{part}: {e}"))?;
            text.push_str(&format!("; from {part}\n{q}\n"));
        }
        if !text.is_empty() {
            queries.push((file, text));
        }
    }

    // Check before installing: the library loads, its ABI fits, its queries compile.
    let language = syntax::load_library(&tmp_lib, &lang.symbol()).inspect_err(|_| {
        let _ = fs::remove_file(&tmp_lib);
    })?;
    for (file, text) in &queries {
        if let Err(e) = tree_sitter::Query::new(&language, text) {
            let _ = fs::remove_file(&tmp_lib);
            return Err(format!("{file} does not compile: {e}"));
        }
    }

    let lib = gdir.join(format!("{}.so", lang.name));
    // Rename, not overwrite: a running editor keeps the old file mapped.
    fs::rename(&tmp_lib, &lib).map_err(|e| e.to_string())?;
    let qdir = cfg.dir.join("queries").join(&lang.name);
    let _ = fs::remove_dir_all(&qdir);
    fs::create_dir_all(&qdir).map_err(|e| e.to_string())?;
    for (file, text) in &queries {
        fs::write(qdir.join(file), text).map_err(|e| e.to_string())?;
    }
    fs::write(gdir.join(format!("{}.rev", lang.name)), rev).map_err(|e| e.to_string())?;
    Ok(())
}

/// Compiles `src/parser.c` and the scanner, if any, into a shared library.
fn compile(src: &Path, out: &Path) -> Result<(), String> {
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let mut c_files = vec![src.join("parser.c")];
    if src.join("scanner.c").exists() {
        c_files.push(src.join("scanner.c"));
    }
    let common = ["-shared", "-fPIC", "-O2", "-w"];
    if src.join("scanner.cc").exists() {
        // An older C++ scanner: compile both, link with the C++ compiler.
        let cxx = std::env::var("CXX").unwrap_or_else(|_| "c++".into());
        let obj = out.with_extension("parser.o");
        run(Command::new(&cc)
            .args(["-c", "-fPIC", "-O2", "-w", "-std=c11", "-I"])
            .arg(src)
            .arg(src.join("parser.c"))
            .arg("-o")
            .arg(&obj))?;
        let r = run(Command::new(&cxx)
            .args(common)
            .arg("-I")
            .arg(src)
            .arg(src.join("scanner.cc"))
            .arg(&obj)
            .arg("-o")
            .arg(out));
        let _ = fs::remove_file(&obj);
        return r;
    }
    run(Command::new(&cc)
        .args(common)
        .arg("-std=c11")
        .arg("-I")
        .arg(src)
        .args(&c_files)
        .arg("-o")
        .arg(out))
}

/// Whether frames are sent as synchronized updates, for `mmte health`.
fn sync_output(cfg: &Config) -> String {
    use ratatui_crossterm::crossterm::terminal::{disable_raw_mode, enable_raw_mode};
    use std::io::{IsTerminal, stdin, stdout};
    match cfg.options.termsync.as_str() {
        "auto" => {}
        set => return format!("{set} (termsync={set})"),
    }
    if !stdin().is_terminal() || !stdout().is_terminal() || enable_raw_mode().is_err() {
        return "not checked (not a terminal)".into();
    }
    let caps = crate::termcaps::probe();
    let _ = disable_raw_mode();
    // Clears the line, in case the terminal printed a query it doesn't know.
    print!("\r\x1b[K");
    match caps {
        c if c.sync => "yes".into(),
        c if c.answered => "no".into(),
        _ => "no (the terminal didn't answer in time)".into(),
    }
}

/// `mmte health`: what the editor found: config, grammars, servers and formatters.
pub fn health(cfg: &Config) -> i32 {
    println!("config folder  {}", cfg.dir.display());
    for f in ["config.toml", "languages.toml"] {
        let p = cfg.dir.join(f);
        println!(
            "{f:<14} {}",
            if p.exists() {
                "found"
            } else {
                "not present (defaults apply)"
            }
        );
    }
    println!("theme          {}", cfg.theme.name);
    // Asked first: the probe clears the line it is on.
    let sync = sync_output(cfg);
    println!("sync output    {sync}");
    if cfg.errors.is_empty() {
        println!("problems       none");
    } else {
        println!("problems       {}", cfg.errors.len());
        for e in &cfg.errors {
            println!("  {e}");
        }
    }
    println!();
    let rt = Runtime::new(cfg.languages.clone(), cfg.dir.clone());
    let want = wanted(cfg);
    println!("{:<16} {:<34} {:<40} formatter", "language", "grammar", "server");
    let problems = std::cell::RefCell::new(Vec::new());
    for l in &cfg.languages.list {
        let installed = installed_rev(cfg, &l.name);
        if !want.contains(&l.name)
            && installed.is_none()
            && l.server_in(&cfg.tool_path).is_none()
            && l.formatter.is_none()
        {
            continue;
        }
        let grammar = match (&installed, rt.grammar(&l.name)) {
            (None, _) => "not installed".to_string(),
            (Some(rev), Ok(g)) => {
                let pin = if l.rev.as_ref() == Some(rev) { "" } else { ", outdated" };
                format!("ok ({}, ABI {}{pin})", short(rev), g.language.abi_version())
            }
            (Some(_), Err(e)) => format!("error: {e}"),
        };
        // Servers are started to check they run; formatters only looked for,
        // since not all of them take --version (`zig fmt`).
        let tool = |c: &Option<crate::languages::Command>, dirs: &[PathBuf], probe: Option<&[&str]>| match c {
            None => "-".to_string(),
            Some(c) => match crate::languages::find_program(&c.command, dirs) {
                Some(p) => {
                    let label = p.file_name().unwrap_or(p.as_os_str()).to_string_lossy();
                    match probe.map(|args| crate::languages::check_runs(&p, args)) {
                        None => format!("{label} (found, not probed)"),
                        Some(Ok(true)) => format!("{label} (probe passed)"),
                        Some(Ok(false)) => format!("{label} (starts, no answer yet)"),
                        Some(Err(e)) => {
                            problems
                                .borrow_mut()
                                .push(format!("{}: {} won't run: {e}", l.name, p.display()));
                            format!("{label} (broken, see below)")
                        }
                    }
                }
                None => format!("{} (missing)", c.command),
            },
        };
        let server = match l.server_in(&cfg.tool_path) {
            Some((c, _)) => {
                let probe = l.health_args_for(&c, &cfg.tool_path);
                tool(&Some(c), &cfg.tool_path, probe)
            }
            None if !l.offered.is_empty() => "not installed".to_string(),
            None => "-".to_string(),
        };
        println!(
            "{:<16} {:<34} {:<40} {}",
            l.name,
            grammar,
            server,
            tool(&l.formatter, &l.formatter_dirs(&cfg.tool_path), None)
        );
    }
    if want.is_empty() {
        println!("(no languages listed in config.toml; `mmte grammar list` shows what's available)");
    }
    for p in problems.borrow().iter() {
        println!("\n{p}");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_removes_nothing_when_the_list_is_in_doubt() {
        let dir = std::env::temp_dir().join(format!("mmte-install-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("grammars")).unwrap();
        fs::create_dir_all(dir.join("queries/json")).unwrap();
        let installed = ["grammars/json.so", "grammars/json.rev", "queries/json/highlights.scm"];
        for f in installed {
            fs::write(dir.join(f), "x").unwrap();
        }
        let sync = || grammar_command(&["sync".into()], &Config::load(&dir));
        let left = || installed.iter().filter(|f| dir.join(f).exists()).count();

        let configs: [&[u8]; 4] = [
            b"languages = [\"json\"",
            b"languages = \"json\"",
            b"languages = [\"jsonn\"]",
            b"languages = [\"json\"] # \xff",
        ];
        for text in configs {
            fs::write(dir.join("config.toml"), text).unwrap();
            assert_eq!((sync(), left()), (1, 3), "{}", String::from_utf8_lossy(text));
        }
        fs::write(dir.join("config.toml"), "languages = []").unwrap();
        fs::write(dir.join("languages.toml"), "[[language]").unwrap();
        assert_eq!((sync(), left()), (1, 3));

        // An empty list that can be read still removes it, whatever else is wrong.
        fs::remove_file(dir.join("languages.toml")).unwrap();
        fs::write(dir.join("config.toml"), "languages = []\ntheme = 1").unwrap();
        assert_eq!((sync(), left()), (0, 0));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn git_fetch_steps() {
        let rev = "77a3747266f4d621d0757825e6b11edcbf991ca5";
        let steps = git_steps(
            "https://github.com/tree-sitter/tree-sitter-json",
            rev,
            Path::new("/g/src-0"),
        )
        .unwrap();
        assert_eq!(steps[0], ["init", "-q", "/g/src-0"]);
        let fetch = steps[1].join(" ");
        assert!(fetch.starts_with("-C /g/src-0 -c protocol.allow=never -c protocol.https.allow=always"));
        assert!(fetch.ends_with(&format!(
            "fetch -q --depth 1 --no-tags https://github.com/tree-sitter/tree-sitter-json {rev}"
        )));
        assert!(steps[2].join(" ").ends_with("checkout -q FETCH_HEAD"));
        assert!(git_steps("http://example.com/x", rev, Path::new("/g")).is_err());
        assert!(git_steps("git@github.com:x/y", rev, Path::new("/g")).is_err());
        assert!(git_steps("https://example.com/x", "main", Path::new("/g")).is_err());
        assert!(git_steps("https://example.com/x", "77a3747", Path::new("/g")).is_err());
    }
}
