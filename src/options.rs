//! Editor options, set by `:set` and by `[options]` in config.toml.
//!
//! config.toml may spell names with underscores (`relative_number`); they are the
//! same options as the names without them.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub tabstop: usize,
    pub shiftwidth: usize,
    pub expandtab: bool,
    pub autoindent: bool,
    pub ignorecase: bool,
    pub smartcase: bool,
    pub hlsearch: bool,
    pub incsearch: bool,
    /// Show what `:s` will change while the command is typed.
    pub subpreview: bool,
    pub wrapscan: bool,
    pub scrolloff: usize,
    pub number: bool,
    pub relativenumber: bool,
    pub textwidth: usize,
    pub joinspaces: bool,
    pub cursorline: bool,
    /// Lines too long for the window go on on the next row.
    pub wrap: bool,
    /// Somebody said so; if not, it is on for prose.
    pub(crate) wrap_chosen: bool,
    /// Indent after `{`, `(` or `[` at the end of a line, and outdent a typed `}`.
    pub smartindent: bool,
    /// Typing a bracket or quote types its closing half too.
    pub autopairs: bool,
    /// How long a key binding that is also the start of a longer one waits, in ms.
    pub timeoutlen: usize,
    /// Keep undo history on disk.
    pub undofile: bool,
    /// Comma list: `unnamedplus` makes yanks and puts use the system clipboard;
    /// `osc52` copies through the terminal (works over ssh) instead of pbcopy and the like.
    pub clipboard: String,
    /// Keep a changed file open in the background when another is opened,
    /// instead of refusing with E37.
    pub hidden: bool,
    /// Read a file again when another program changes it, unless it has
    /// unsaved changes here.
    pub autoread: bool,
    /// Show completions while typing: from the language server, file paths and
    /// words in the file. Ctrl-Space asks for them when this is off.
    pub autocomplete: bool,
    /// Show the file tree in the control panel. Off at the start; the tree is read
    /// the first time it is shown.
    pub filetree: bool,
    /// Columns the control panel takes.
    pub filetreewidth: usize,
    /// Rows the terminal pane takes, its title included; 0 is a third.
    pub terminalheight: usize,
    /// Columns the agent takes; 0 is two fifths.
    pub agentwidth: usize,
    /// The command the agent's pane runs; none is a plain shell.
    pub agentcommand: String,
    /// The side the control panel is on: `left` or `right`.
    pub panelside: String,
    /// Show the dock, a strip with an icon for each view of the control panel.
    pub dock: bool,
    /// The edge the dock is on: `left`, `right`, `top` or `bottom`.
    pub dockside: String,
    /// `yes` keeps the sign column beside the line numbers, empty or not, so
    /// text never shifts sideways when a sign appears; `no` hides it.
    pub signcolumn: String,
    /// The row of open files at the top: 0 never, 1 with two or more, 2 always.
    pub showtabline: usize,
    /// Have the terminal show each frame at once (synchronized output): `auto`
    /// when it says it can, `yes` always, `no` never.
    pub termsync: String,
    /// `bvm` without a file opens what was open in the folder last time.
    pub session: bool,
    /// Clicks, dragging and the wheel work in bvm. The terminal then selects
    /// text itself only with a key held, in most of them Shift.
    pub mouse: bool,
    /// How editing works: `keyboard` for modes and motions, `mouse` for typing
    /// that always inserts, with GUI keys. `mouse` has the mouse on whatever the
    /// option of that name says.
    pub editorstyle: String,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            tabstop: 4,
            shiftwidth: 4,
            expandtab: false,
            autoindent: true,
            ignorecase: true,
            smartcase: true,
            hlsearch: true,
            incsearch: true,
            subpreview: true,
            wrapscan: true,
            scrolloff: 8,
            number: true,
            relativenumber: true,
            textwidth: 0,
            joinspaces: false,
            cursorline: false,
            wrap: false,
            wrap_chosen: false,
            smartindent: false,
            autopairs: true,
            timeoutlen: 1000,
            undofile: true,
            clipboard: String::new(),
            hidden: true,
            autoread: true,
            autocomplete: true,
            filetree: false,
            filetreewidth: 30,
            terminalheight: 0,
            agentwidth: 0,
            agentcommand: String::new(),
            panelside: "right".into(),
            dock: false,
            dockside: "right".into(),
            signcolumn: "yes".into(),
            showtabline: 1,
            termsync: "auto".into(),
            session: true,
            mouse: false,
            editorstyle: "keyboard".into(),
        }
    }
}

impl Options {
    /// Every option's full name, for completion.
    pub const NAMES: &[&str] = &[
        "tabstop",
        "shiftwidth",
        "expandtab",
        "autoindent",
        "ignorecase",
        "smartcase",
        "hlsearch",
        "incsearch",
        "subpreview",
        "wrapscan",
        "scrolloff",
        "number",
        "relativenumber",
        "textwidth",
        "joinspaces",
        "cursorline",
        "wrap",
        "smartindent",
        "autopairs",
        "timeoutlen",
        "undofile",
        "clipboard",
        "hidden",
        "autoread",
        "autocomplete",
        "filetree",
        "filetreewidth",
        "terminalheight",
        "agentwidth",
        "agentcommand",
        "panelside",
        "dock",
        "dockside",
        "signcolumn",
        "showtabline",
        "termsync",
        "session",
        "mouse",
        "editorstyle",
    ];

    /// Takes the options that are for the whole editor, not per file, from `from`.
    pub(crate) fn keep_editor_wide(&mut self, from: &Options) {
        self.filetree = from.filetree;
        self.filetreewidth = from.filetreewidth;
        self.terminalheight = from.terminalheight;
        self.agentwidth = from.agentwidth;
        self.agentcommand = from.agentcommand.clone();
        self.panelside = from.panelside.clone();
        self.dock = from.dock;
        self.dockside = from.dockside.clone();
        self.showtabline = from.showtabline;
        self.autoread = from.autoread;
        self.termsync = from.termsync.clone();
        self.session = from.session;
        self.mouse = from.mouse;
        self.editorstyle = from.editorstyle.clone();
    }

    /// Whether `name` is an on/off option (one `no` and `inv` work on).
    pub fn is_switch(&self, name: &str) -> bool {
        matches!(self.clone().lookup(name), Some((_, Opt::Bool(_))))
    }
}

enum Opt<'a> {
    Bool(&'a mut bool),
    Num(&'a mut usize),
    Str(&'a mut String),
}

impl Options {
    fn lookup(&mut self, name: &str) -> Option<(&'static str, Opt<'_>)> {
        Some(match name {
            "tabstop" | "ts" => ("tabstop", Opt::Num(&mut self.tabstop)),
            "shiftwidth" | "sw" => ("shiftwidth", Opt::Num(&mut self.shiftwidth)),
            "expandtab" | "et" => ("expandtab", Opt::Bool(&mut self.expandtab)),
            "autoindent" | "ai" => ("autoindent", Opt::Bool(&mut self.autoindent)),
            "ignorecase" | "ic" => ("ignorecase", Opt::Bool(&mut self.ignorecase)),
            "smartcase" | "scs" => ("smartcase", Opt::Bool(&mut self.smartcase)),
            "hlsearch" | "hls" => ("hlsearch", Opt::Bool(&mut self.hlsearch)),
            "incsearch" | "is" => ("incsearch", Opt::Bool(&mut self.incsearch)),
            "subpreview" => ("subpreview", Opt::Bool(&mut self.subpreview)),
            "wrapscan" | "ws" => ("wrapscan", Opt::Bool(&mut self.wrapscan)),
            "scrolloff" | "so" => ("scrolloff", Opt::Num(&mut self.scrolloff)),
            "number" | "nu" => ("number", Opt::Bool(&mut self.number)),
            "relativenumber" | "rnu" => ("relativenumber", Opt::Bool(&mut self.relativenumber)),
            "textwidth" | "tw" => ("textwidth", Opt::Num(&mut self.textwidth)),
            "joinspaces" | "js" => ("joinspaces", Opt::Bool(&mut self.joinspaces)),
            "cursorline" | "cul" => ("cursorline", Opt::Bool(&mut self.cursorline)),
            "wrap" => ("wrap", Opt::Bool(&mut self.wrap)),
            "smartindent" | "si" => ("smartindent", Opt::Bool(&mut self.smartindent)),
            "autopairs" => ("autopairs", Opt::Bool(&mut self.autopairs)),
            "timeoutlen" | "tm" => ("timeoutlen", Opt::Num(&mut self.timeoutlen)),
            "undofile" | "udf" => ("undofile", Opt::Bool(&mut self.undofile)),
            "clipboard" | "cb" => ("clipboard", Opt::Str(&mut self.clipboard)),
            "hidden" | "hid" => ("hidden", Opt::Bool(&mut self.hidden)),
            "autoread" | "ar" => ("autoread", Opt::Bool(&mut self.autoread)),
            "autocomplete" | "ac" => ("autocomplete", Opt::Bool(&mut self.autocomplete)),
            "filetree" | "ftr" => ("filetree", Opt::Bool(&mut self.filetree)),
            "filetreewidth" | "ftw" => ("filetreewidth", Opt::Num(&mut self.filetreewidth)),
            "terminalheight" => ("terminalheight", Opt::Num(&mut self.terminalheight)),
            "agentwidth" => ("agentwidth", Opt::Num(&mut self.agentwidth)),
            "agentcommand" => ("agentcommand", Opt::Str(&mut self.agentcommand)),
            "panelside" => ("panelside", Opt::Str(&mut self.panelside)),
            "dock" => ("dock", Opt::Bool(&mut self.dock)),
            "dockside" => ("dockside", Opt::Str(&mut self.dockside)),
            "signcolumn" | "scl" => ("signcolumn", Opt::Str(&mut self.signcolumn)),
            "showtabline" | "stal" => ("showtabline", Opt::Num(&mut self.showtabline)),
            "termsync" => ("termsync", Opt::Str(&mut self.termsync)),
            "session" => ("session", Opt::Bool(&mut self.session)),
            "mouse" => ("mouse", Opt::Bool(&mut self.mouse)),
            "editorstyle" | "editorStyle" => ("editorstyle", Opt::Str(&mut self.editorstyle)),
            _ => return None,
        })
    }

    /// Applies one `:set` argument. Returns text to show, if any.
    pub fn set(&mut self, arg: &str) -> Result<Option<String>, String> {
        let unknown = || format!("E518: Unknown option: {arg}");
        if let Some((name, value)) = arg.split_once('=') {
            let opt = self.lookup(name);
            if let Some((full, Opt::Str(s))) = opt {
                if full == "signcolumn" && !matches!(value, "yes" | "no") {
                    return Err(format!("E474: Invalid argument: signcolumn={value}"));
                }
                if full == "termsync" && !matches!(value, "auto" | "yes" | "no") {
                    return Err(format!("E474: Invalid argument: termsync={value}"));
                }
                if full == "editorstyle" && !matches!(value, "keyboard" | "mouse") {
                    return Err(format!("E474: Invalid argument: editorstyle={value}"));
                }
                if full == "panelside" && !matches!(value, "left" | "right") {
                    return Err(format!("E474: Invalid argument: panelside={value}"));
                }
                if full == "dockside" && !matches!(value, "left" | "right" | "top" | "bottom") {
                    return Err(format!("E474: Invalid argument: dockside={value}"));
                }
                if full == "clipboard" {
                    if let Some(bad) = value
                        .split(',')
                        .find(|v| !matches!(*v, "" | "unnamed" | "unnamedplus" | "osc52"))
                    {
                        return Err(format!("E474: Invalid argument: clipboard={bad}"));
                    }
                }
                *s = value.to_string();
                return Ok(None);
            }
            let Some((full, Opt::Num(n))) = opt else {
                return Err(unknown());
            };
            let new = value
                .parse()
                .map_err(|_| format!("E521: Number required after =: {arg}"))?;
            if full == "showtabline" && new > 2 {
                return Err(format!("E474: Invalid argument: {arg}"));
            }
            *n = new;
            if full == "tabstop" && *n == 0 {
                *n = 8;
                return Err("E487: Argument must be positive".into());
            }
            return Ok(None);
        }
        let (name, action) = if let Some(n) = arg.strip_suffix('?') {
            (n, '?')
        } else if let Some(n) = arg.strip_suffix('!') {
            (n, '!')
        } else if let Some(n) = arg.strip_prefix("inv") {
            (n, '!')
        } else if let Some(n) = arg.strip_prefix("no").filter(|n| self.is_bool(n)) {
            (n, '-')
        } else {
            (arg, '+')
        };
        let Some((full, opt)) = self.lookup(name) else {
            return Err(unknown());
        };
        let chosen = full == "wrap" && action != '?';
        let shown = match (opt, action) {
            (Opt::Bool(b), '?') => Ok(Some(format!("{}{full}", if *b { "  " } else { "no" }))),
            (Opt::Bool(b), '!') => {
                *b = !*b;
                Ok(None)
            }
            (Opt::Bool(b), c) => {
                *b = c == '+';
                Ok(None)
            }
            (Opt::Num(n), '?' | '+') => Ok(Some(format!("  {full}={n}"))),
            (Opt::Str(s), '?' | '+') => Ok(Some(format!("  {full}={s}"))),
            (Opt::Num(_) | Opt::Str(_), _) => Err(format!("E474: Invalid argument: {arg}")),
        };
        self.wrap_chosen |= chosen;
        shown
    }

    /// Applies one `[options]` entry from config.toml.
    pub fn set_from_config(&mut self, name: &str, value: &toml::Value) -> Result<(), String> {
        let name = name.replace('_', "");
        let arg = match value {
            toml::Value::Boolean(true) => name.clone(),
            toml::Value::Boolean(false) => format!("no{name}"),
            toml::Value::Integer(n) => format!("{name}={n}"),
            toml::Value::String(s) => format!("{name}={s}"),
            _ => return Err(format!("{name}: expected true/false, a number or a string")),
        };
        match self.lookup(&name) {
            None => Err(format!("unknown option {name:?}")),
            Some((_, Opt::Bool(_))) if !value.is_bool() => Err(format!("{name} must be true or false")),
            Some((_, Opt::Num(_))) if !value.is_integer() => Err(format!("{name} must be a number")),
            Some((_, Opt::Str(_))) if !value.is_str() => Err(format!("{name} must be a string")),
            _ => self.set(&arg).map(|_| ()),
        }
    }

    pub fn clipboard_has(&self, flag: &str) -> bool {
        self.clipboard.split(',').any(|f| f == flag)
    }

    fn is_bool(&mut self, name: &str) -> bool {
        matches!(self.lookup(name), Some((_, Opt::Bool(_))))
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn every_name_is_an_option() {
        let mut o = Options::default();
        for n in Options::NAMES {
            assert_eq!(o.lookup(n).map(|(full, _)| full), Some(*n));
        }
    }

    use super::*;

    #[test]
    fn set_forms() {
        let mut o = Options::default();
        o.set("ts=8").unwrap();
        assert_eq!(o.tabstop, 8);
        o.set("noic").unwrap();
        assert!(!o.ignorecase);
        o.set("ic!").unwrap();
        assert!(o.ignorecase);
        o.set("invic").unwrap();
        assert!(!o.ignorecase);
        assert_eq!(o.set("sw?").unwrap().unwrap(), "  shiftwidth=4");
        assert!(o.set("bogus").is_err());
        o.set("cb=unnamedplus,osc52").unwrap();
        assert!(o.clipboard_has("osc52"));
        assert!(o.set("clipboard=nope").is_err());
        assert!(o.set("showtabline=3").is_err());
        assert_eq!(o.showtabline, 1);
        o.set("termsync=no").unwrap();
        assert_eq!(o.set("termsync?").unwrap().unwrap(), "  termsync=no");
        assert_eq!(o.set("termsync=on").unwrap_err(), "E474: Invalid argument: termsync=on");
        assert!(o.set("panelside=top").is_err() && o.set("dockside=middle").is_err());
        o.set("dockside=top").unwrap();
        assert_eq!((o.panelside.as_str(), o.dockside.as_str()), ("right", "top"));
        let t: toml::Table = "relative_number = false\nscrolloff = 3\nclipboard = \"unnamedplus\"\n"
            .parse()
            .unwrap();
        for (k, v) in &t {
            o.set_from_config(k, v).unwrap();
        }
        assert_eq!(
            (o.relativenumber, o.scrolloff, o.clipboard.as_str()),
            (false, 3, "unnamedplus")
        );
        assert!(o.set_from_config("scroll_off", &toml::Value::Boolean(true)).is_err());
        assert!(o.set_from_config("nonsense", &toml::Value::Integer(1)).is_err());
    }
}
