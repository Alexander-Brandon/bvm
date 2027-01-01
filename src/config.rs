//! Configuration: everything in `~/.config/mmte/` (or `$XDG_CONFIG_HOME/mmte/`).
//!
//! - `config.toml`: theme, options, key bindings, the languages to install
//! - `languages.toml`: per-language settings and extra grammars (see [`crate::languages`])
//! - `themes/<name>.toml`: themes (see [`crate::theme`])
//! - `grammars/`, `queries/`: what `mmte grammar sync` installs
//! - `plugins/<name>/`: plugin crates, built in by `mmte plugin sync` (see [`crate::sync`])
//!
//! Loading never fails outright: each problem is reported and the rest still applies,
//! so a typo in one key doesn't stop the editor from starting.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::api::PluginSpec;

use crate::keymap::Keymap;
use crate::languages::Languages;
use crate::options::Options;
use crate::theme::Theme;

/// The config.toml mmte ships with: written on first start, and used when
/// there is no file and none could be written.
pub const DEFAULT_CONFIG: &str = include_str!("../runtime/config.toml");

/// Writes [`DEFAULT_CONFIG`] to `dir/config.toml` unless something is there
/// already: a file, a folder, or a symlink (even a broken one). `Ok(true)`
/// when it wrote it.
pub fn install_default(dir: &Path) -> Result<bool, String> {
    let path = dir.join("config.toml");
    if std::fs::symlink_metadata(&path).is_ok() {
        return Ok(false);
    }
    let fail = |e: std::io::Error| format!("can't write {}: {e}", path.display());
    std::fs::create_dir_all(dir).map_err(fail)?;
    // create_new: a file made since the check above is left alone.
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(mut f) => {
            use std::io::Write;
            f.write_all(DEFAULT_CONFIG.as_bytes()).map_err(fail)?;
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(fail(e)),
    }
}

pub fn config_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(crate::fsutil::own_folder(&base))
}

/// `[build] lto`: the link-time optimization `mmte plugin sync` builds with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Lto {
    /// Fastest to rebuild; the default.
    #[default]
    Off,
    Thin,
    /// Like mmte's own release build: smallest and slowest to build.
    Fat,
}

impl Lto {
    /// The Cargo profile sync builds with.
    pub fn profile(self) -> &'static str {
        match self {
            Lto::Off => "sync-off",
            Lto::Thin => "sync-thin",
            Lto::Fat => "sync-fat",
        }
    }
}

/// `[build]`: how `mmte plugin sync` builds mmte.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Build {
    pub lto: Lto,
    /// mmte's source folder, when not where this binary was built from.
    pub source: Option<PathBuf>,
}

fn parse_build(v: &toml::Value) -> Result<Build, String> {
    let t = v.as_table().ok_or("must be a table")?;
    let mut b = Build::default();
    for (k, v) in t {
        match k.as_str() {
            "lto" => {
                b.lto = match v.as_str() {
                    Some("off") => Lto::Off,
                    Some("thin") => Lto::Thin,
                    Some("fat") => Lto::Fat,
                    _ => return Err("lto must be \"off\", \"thin\" or \"fat\"".into()),
                }
            }
            "source" => {
                let s = v.as_str().ok_or("source must be a folder")?;
                b.source = Some(PathBuf::from(crate::languages::expand_home(s)));
            }
            other => return Err(format!("unknown key {other:?}")),
        }
    }
    Ok(b)
}

#[derive(Debug, Clone)]
pub struct Config {
    pub dir: PathBuf,
    pub theme: Theme,
    pub languages: Languages,
    /// Languages `mmte grammar sync` installs.
    pub install: Vec<String>,
    pub options: Options,
    pub keymap: Keymap,
    /// Folders searched before PATH for language servers and formatters.
    pub tool_path: Vec<PathBuf>,
    /// Plugins to build in and enable, from `plugins = [...]`.
    pub plugins: Vec<String>,
    /// Each `[plugin.<name>]` table.
    pub plugin_config: BTreeMap<String, toml::Table>,
    pub build: Build,
    /// `[predict]`: the model asked for predictions, when there is one.
    pub predict: Option<crate::predict::Settings>,
    pub errors: Vec<String>,
    /// config.toml or languages.toml can't be read, or isn't valid TOML at all. A running editor
    /// keeps its last good config rather than fall back to defaults mid-edit.
    pub unreadable: bool,
}

impl Config {
    pub fn themes_dir(dir: &Path) -> PathBuf {
        dir.join("themes")
    }

    /// Reads the config folder. Missing files are fine; bad entries land in `errors`.
    pub fn load(dir: &Path) -> Config {
        Config::load_with(dir, &[])
    }

    /// [`Config::load`] for a binary with `specs` built in: their actions are
    /// accepted in key bindings, and a listed plugin missing from them is reported.
    pub fn load_with(dir: &Path, specs: &[&'static PluginSpec]) -> Config {
        Config::load_inner(dir, specs, None)
    }

    /// [`Config::load_with`], but with no config.toml the built-in default
    /// config applies, as if it had been written: what the editor runs with.
    pub fn load_or_default(dir: &Path, specs: &[&'static PluginSpec]) -> Config {
        Config::load_inner(dir, specs, Some(DEFAULT_CONFIG))
    }

    fn load_inner(dir: &Path, specs: &[&'static PluginSpec], fallback: Option<&str>) -> Config {
        let mut errors = Vec::new();
        let mut cfg = Config {
            dir: dir.to_path_buf(),
            theme: Theme::load("default", None).expect("built-in theme"),
            languages: Languages::load(None).expect("built-in registry"),
            install: Vec::new(),
            options: Options::default(),
            keymap: Keymap::default(),
            tool_path: Vec::new(),
            plugins: Vec::new(),
            plugin_config: BTreeMap::new(),
            build: Build::default(),
            predict: None,
            errors: Vec::new(),
            unreadable: false,
        };

        let path = dir.join("languages.toml");
        match std::fs::read_to_string(&path) {
            Ok(text) => match Languages::load(Some(&text)) {
                Ok(l) => cfg.languages = l,
                Err(e) => {
                    cfg.unreadable |= text.parse::<toml::Table>().is_err();
                    errors.push(format!("languages.toml: {}", one_line(&e)));
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                cfg.unreadable = true;
                errors.push(format!("languages.toml: {e}"));
            }
        }

        for name in ["config.toml", "languages.toml"] {
            let path = dir.join(name);
            // Not the same as having none: these are the user's settings, gone missing.
            if path.is_symlink() && !path.exists() {
                cfg.unreadable = true;
                errors.push(format!("{name} is a link to a file that isn't there"));
            }
        }

        let mut theme_name = "default".to_string();
        let path = dir.join("config.toml");
        let text = match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => fallback.map(str::to_string).ok_or(e),
            other => other,
        };
        let table = match text {
            Ok(text) => match text.parse::<toml::Table>() {
                Ok(t) => t,
                Err(e) => {
                    cfg.unreadable = true;
                    errors.push(format!("config.toml: {}", one_line(&e.to_string())));
                    toml::Table::new()
                }
            },
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    cfg.unreadable = true;
                    errors.push(format!("config.toml: {e}"));
                }
                toml::Table::new()
            }
        };
        // Read first: key bindings may use the listed plugins' actions.
        errors.extend(crate::plugins::check_specs(specs));
        if let Some(v) = table.get("plugins") {
            match v
                .as_array()
                .and_then(|a| a.iter().map(|x| x.as_str()).collect::<Option<Vec<_>>>())
            {
                Some(list) => {
                    for name in list {
                        if cfg.plugins.iter().any(|n| n == name) {
                            errors.push(format!("config.toml: plugins: {name:?} is listed twice"));
                        } else if !specs.iter().any(|s| s.name == name) {
                            cfg.plugins.push(name.to_string());
                            errors.push(format!(
                                "config.toml: plugins: {name:?} isn't built into this mmte (run mmte plugin sync)"
                            ));
                        } else {
                            cfg.plugins.push(name.to_string());
                        }
                    }
                }
                None => errors.push("config.toml: plugins must be a list of names".into()),
            }
        }
        let plugin_actions: Vec<&'static str> = specs
            .iter()
            .filter(|s| cfg.plugins.iter().any(|n| n == s.name))
            .flat_map(|s| s.actions.iter().copied())
            .collect();
        for (key, v) in &table {
            match key.as_str() {
                "plugins" => {}
                "plugin" => match v.as_table() {
                    Some(t) => {
                        for (name, v) in t {
                            if !cfg.plugins.iter().any(|n| n == name) {
                                errors.push(format!("config.toml: [plugin.{name}]: {name:?} isn't in plugins"));
                            }
                            match v.as_table() {
                                Some(t) => drop(cfg.plugin_config.insert(name.clone(), t.clone())),
                                None => errors.push(format!("config.toml: plugin.{name} must be a table")),
                            }
                        }
                    }
                    None => errors.push("config.toml: plugin must be a table of [plugin.<name>] tables".into()),
                },
                "build" => match parse_build(v) {
                    Ok(b) => cfg.build = b,
                    Err(e) => errors.push(format!("config.toml: build: {e}")),
                },
                "predict" => {
                    let on = specs.iter().filter(|s| cfg.plugins.iter().any(|n| n == s.name));
                    let formats: Vec<_> = on.flat_map(|s| s.formats.iter().copied()).collect();
                    match crate::predict::parse(v, &formats, &cfg.plugins) {
                        Ok(p) => cfg.predict = Some(p),
                        Err(e) => errors.push(format!("config.toml: predict: {e}")),
                    }
                }
                "theme" => match v.as_str() {
                    Some(s) => theme_name = s.to_string(),
                    None => errors.push("config.toml: theme must be a string".into()),
                },
                "languages" => match v
                    .as_array()
                    .and_then(|a| a.iter().map(|x| x.as_str()).collect::<Option<Vec<_>>>())
                {
                    Some(list) => {
                        for name in list {
                            if cfg.languages.get(name).is_some() {
                                cfg.install.push(name.to_string());
                            } else {
                                errors.push(format!("config.toml: languages: no language called {name:?}"));
                            }
                        }
                    }
                    None => errors.push("config.toml: languages must be a list of names".into()),
                },
                "options" => match v.as_table() {
                    Some(t) => {
                        for (name, value) in t {
                            if let Err(e) = cfg.options.set_from_config(name, value) {
                                errors.push(format!("config.toml: options.{name}: {e}"));
                            }
                        }
                    }
                    None => errors.push("config.toml: [options] must be a table".into()),
                },
                "keys" => match v.as_table() {
                    Some(t) => {
                        let mut key_errors = Vec::new();
                        cfg.keymap = Keymap::parse_with(t, &plugin_actions, &mut key_errors);
                        errors.extend(key_errors.into_iter().map(|e| format!("config.toml: {e}")));
                    }
                    None => errors.push("config.toml: [keys] must be a table".into()),
                },
                "terminal" => {
                    errors.push("config.toml: [terminal] is gone: use \":terminal make\" in a key binding".into())
                }
                "tool_path" => match v
                    .as_array()
                    .and_then(|a| a.iter().map(|x| x.as_str()).collect::<Option<Vec<_>>>())
                {
                    Some(dirs) => {
                        cfg.tool_path = dirs
                            .into_iter()
                            .map(|d| PathBuf::from(crate::languages::expand_home(d)))
                            .collect()
                    }
                    None => errors.push("config.toml: tool_path must be a list of folders".into()),
                },
                other => errors.push(format!("config.toml: unknown key {other:?}")),
            }
        }

        for name in &cfg.plugins {
            let Some(spec) = specs.iter().find(|s| s.name == name) else {
                continue;
            };
            let settings = cfg.plugin_config.get(name).cloned().unwrap_or_default();
            if let Some(servers) = spec.servers {
                match servers(&settings) {
                    Ok(s) => {
                        cfg.tool_path.extend(s.folders);
                        cfg.languages.offer(s.list);
                    }
                    Err(e) => errors.push(format!("config.toml: plugin.{name}: {e}")),
                }
            }
            if let Some(servers) = spec.managed_servers {
                match servers(&settings) {
                    Ok(s) => cfg.languages.offer_managed(s),
                    Err(e) => errors.push(format!("config.toml: plugin.{name}: {e}")),
                }
            }
        }

        let on = specs.iter().filter(|s| cfg.plugins.iter().any(|n| n == s.name));
        let themes: Vec<_> = on.flat_map(|s| crate::plugins::themes_of(s)).collect();
        match Theme::find(&theme_name, Some(&Config::themes_dir(dir)), &themes) {
            Ok(t) => cfg.theme = t,
            Err(e) => errors.push(format!("theme: {e}")),
        }
        cfg.errors = errors;
        cfg
    }

    /// Files whose change should reload the config, with their modification times.
    pub fn watched(&self) -> Vec<(PathBuf, Option<SystemTime>)> {
        let mut files = vec![self.dir.join("config.toml"), self.dir.join("languages.toml")];
        files.push(Config::themes_dir(&self.dir).join(format!("{}.toml", self.theme.name)));
        files
            .into_iter()
            .map(|p| {
                let t = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
                (p, t)
            })
            .collect()
    }
}

/// toml's errors span several lines with a source excerpt; the message line suffices.
fn one_line(e: &str) -> String {
    let lines: Vec<&str> = e.lines().filter(|l| !l.trim().is_empty()).collect();
    let first = lines.first().copied().unwrap_or("").trim().to_string();
    match lines.get(1..).and_then(<[&str]>::last) {
        Some(last) if !last.trim_start().starts_with('|') && last.trim() != first => {
            format!("{first}: {}", last.trim())
        }
        _ => first,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_with(files: &[(&str, &str)]) -> PathBuf {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("mmte-config-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("themes")).unwrap();
        for (name, text) in files {
            std::fs::write(dir.join(name), text).unwrap();
        }
        dir
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_missing_config_is_reported() {
        let dir = std::env::temp_dir().join(format!("mmte-config-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!Config::load_or_default(&dir, &[]).unreadable, "having none is fine");
        std::os::unix::fs::symlink(dir.join("gone.toml"), dir.join("config.toml")).unwrap();
        let cfg = Config::load_or_default(&dir, &[]);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(cfg.unreadable);
        assert_eq!(cfg.errors, ["config.toml is a link to a file that isn't there"]);
    }

    #[test]
    fn the_plans_example_loads() {
        let dir = dir_with(&[(
            "config.toml",
            r#"
theme = "terminal"
languages = ["rust", "lua", "zig"]

[options]
relative_number = true
scrolloff = 8
cursorline = true
smartcase = true
undo_file = true
clipboard = "osc52"

[keys.normal]
leader = "space"
"<leader>ed" = "lsp.definition"
"<leader>eh" = "lsp.hover"
"<leader>ej" = "diagnostic.next"
"<C-h>" = "window.left"
"#,
        )]);
        let c = Config::load(&dir);
        assert!(c.errors.is_empty(), "{:?}", c.errors);
        assert_eq!(c.theme.name, "terminal");
        assert_eq!(c.install, vec!["rust", "lua", "zig"]);
        assert!(c.options.cursorline && c.options.clipboard_has("osc52"));
        assert_eq!(c.keymap.normal.len(), 4);
    }

    #[test]
    fn problems_are_reported_not_fatal() {
        let dir = dir_with(&[
            (
                "config.toml",
                "theme = \"nope\"\nlanguages = [\"rust\", \"klingon\"]\n[options]\nscrolloff = 3\nbogus = 1\n",
            ),
            ("languages.toml", "[[language]]\nname = \"rust\"\ncolour = 1\n"),
        ]);
        let c = Config::load(&dir);
        assert_eq!(c.errors.len(), 4, "{:?}", c.errors);
        assert_eq!(c.options.scrolloff, 3);
        assert_eq!(c.theme.name, "default");
        assert_eq!(c.install, vec!["rust"]);

        let dir = dir_with(&[("config.toml", "theme = \n")]);
        let c = Config::load(&dir);
        assert_eq!(c.errors.len(), 1);
        assert!(!c.errors[0].contains('\n'), "{:?}", c.errors);
    }

    #[test]
    fn user_theme_wins() {
        let dir = dir_with(&[("config.toml", "theme = \"mine\"\n")]);
        std::fs::write(dir.join("themes/mine.toml"), "[syntax]\nkeyword = \"red\"\n").unwrap();
        let c = Config::load(&dir);
        assert!(c.errors.is_empty(), "{:?}", c.errors);
        assert!(c.theme.syntax("keyword").is_some());
    }
}
