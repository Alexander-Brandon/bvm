//! Ex commands: ranges, `:s`, `:d`, `:y`, `:j`, `:>`, `:<`, `:m`, `:t`, `:pu`,
//! `:w`, `:q`, `:x`, `:e`, `:set`, `:noh`, `:colorscheme`, `:restart`, the
//! buffer list (`:ls`, `:b`, `:bn`, `:bp`, `:bd`), and
//! plugin commands (see [`crate::plugins`]).

use crate::buffers::same_file;
use crate::document::Document;
use crate::editor::{Editor, Mode};
use crate::regex::Match;
use crate::scan::Scan;
use crate::shell::Pane;

/// When `:s` scans ahead for a line to try. Starting a scan takes about as long as trying
/// a line, so it waits for some lines without a match, and longer after a scan that
/// passed over nothing.
pub(crate) struct Misses {
    in_a_row: usize,
    wait: usize,
}

impl Misses {
    const SHORT: usize = 8;
    const LONG: usize = 64;
}

impl Default for Misses {
    fn default() -> Misses {
        Misses {
            in_a_row: 0,
            wait: Misses::SHORT,
        }
    }
}

/// Command names with the shortest abbreviation accepted for each.
const COMMANDS: &[(&str, usize)] = &[
    ("substitute", 1),
    ("delete", 1),
    ("yank", 1),
    ("join", 1),
    ("move", 1),
    ("copy", 2),
    ("t", 1),
    ("put", 2),
    ("write", 1),
    ("wq", 2),
    ("wall", 2),
    ("wqall", 3),
    ("xit", 1),
    ("xall", 2),
    ("quit", 1),
    ("qall", 2),
    ("edit", 1),
    ("set", 2),
    ("nohlsearch", 3),
    ("global", 1),
    ("vglobal", 1),
    ("normal", 4),
    ("print", 1),
    ("colorscheme", 4),
    ("rename", 4),
    ("format", 4),
    ("lsp", 3),
    ("Explore", 1),
    ("Plugins", 7),
    ("Theme", 5),
    ("Themes", 6),
    ("Theme_Copy", 10),
    ("Theme_Save", 10),
    ("Git", 3),
    ("Diff", 4),
    ("Commit", 6),
    ("Amend", 5),
    ("Stash", 5),
    ("Rewrite", 7),
    ("New", 3),
    ("Rename", 6),
    ("Replace", 7),
    ("Replace_Undo", 12),
    ("Session", 7),
    ("Session_Delete", 14),
    ("terminal", 3),
    ("agent", 5),
    ("restart", 7),
    ("session", 3),
    ("buffer", 1),
    ("buffers", 7),
    ("ls", 2),
    ("bnext", 2),
    ("bprevious", 2),
    ("bdelete", 2),
    ("split", 2),
    ("vsplit", 2),
    ("close", 3),
    ("only", 2),
];

/// Every command's full name, for completion.
pub(crate) fn command_names() -> impl Iterator<Item = &'static str> {
    COMMANDS.iter().map(|(n, _)| *n)
}

/// The command `name` stands for, as typed (`w` is `write`).
pub(crate) fn full_command_name(name: &str) -> Option<&'static str> {
    full_name(name)
}

fn full_name(name: &str) -> Option<&'static str> {
    COMMANDS
        .iter()
        .find(|(full, min)| name.len() >= *min && full.starts_with(name))
        .map(|(f, _)| *f)
}

/// Commands whose text may have a `|` in it: shell commands, keys, messages and names,
/// and the commands that `:g` runs. Plugins get theirs as typed too.
fn takes_bars(full: &str) -> bool {
    full.starts_with(|c: char| c.is_ascii_uppercase())
        || matches!(full, "global" | "vglobal" | "normal" | "terminal" | "agent")
}

/// Whether `letters`, typed straight after `:s`, are its flags (`:sg`, `:sgi`), and not
/// the rest of some other command's name (`:sort`, `:sign`).
fn are_sub_flags(letters: &str) -> bool {
    letters.starts_with(['c', 'g', 'i', 'I', 'r'])
        && letters.chars().all(|c| SUB_FLAGS.contains(c))
        && !["cr", "ig", "il", "re"].iter().any(|other| letters.starts_with(other))
}

const SUB_FLAGS: &str = "&cegiInp#lr";

struct Cursor<'a> {
    s: &'a [char],
    i: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<char> {
        self.s.get(self.i).copied()
    }
    fn skip_white(&mut self) {
        while self.peek().is_some_and(|c| c == ' ' || c == '\t') {
            self.i += 1;
        }
    }
    fn number(&mut self) -> Option<usize> {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        (self.i > start).then(|| {
            self.s[start..self.i]
                .iter()
                .collect::<String>()
                .parse()
                .unwrap_or(usize::MAX / 4)
        })
    }
    /// Text up to an unescaped `delim`, with `\delim` turned into `delim`.
    fn until(&mut self, delim: char, keep_escapes: bool) -> String {
        let mut out = String::new();
        while let Some(c) = self.peek() {
            self.i += 1;
            if c == delim {
                return out;
            }
            if c == '\\' {
                if let Some(n) = self.peek() {
                    self.i += 1;
                    if n == delim && delim != '\\' {
                        out.push(n);
                    } else {
                        out.push('\\');
                        out.push(n);
                    }
                    continue;
                }
            }
            out.push(c);
        }
        let _ = keep_escapes;
        out
    }
    fn rest(&self) -> String {
        self.s[self.i.min(self.s.len())..].iter().collect()
    }
    /// A command's name. Empty for the ones that are signs, such as `:>`.
    fn name(&mut self) -> String {
        let start = self.i;
        while self.peek().is_some_and(|ch| ch.is_ascii_alphabetic()) {
            self.i += 1;
        }
        // An underscore can only be in a name with a capital: `:g_a_d` has it as the delimiter.
        if self.s.get(start).is_some_and(char::is_ascii_uppercase) {
            while self.peek().is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_') {
                self.i += 1;
            }
        }
        let name: String = self.s[start..self.i].iter().collect();
        if full_name(&name).is_none() && name.strip_prefix('s').is_some_and(are_sub_flags) {
            self.i = start + 1;
            return "s".into();
        }
        name
    }
    /// The delimiter of a pattern that starts here.
    fn delimiter(&self) -> Option<char> {
        self.peek().filter(|d| !d.is_alphanumeric() && !" \"|\\".contains(*d))
    }
    /// What is left of the command `full`, up to the `|` that ends it, with `\|` turned
    /// into `|`; and the commands after that.
    fn args(&self, full: &str) -> (Vec<char>, Option<String>) {
        let mut rest = Cursor { s: self.s, i: self.i };
        if takes_bars(full) {
            return (self.s[self.i..].to_vec(), None);
        }
        // Those in a pattern and its replacement are part of them.
        if full == "substitute" {
            if let Some(d) = self.delimiter() {
                rest.i += 1;
                rest.until(d, true);
                rest.until(d, true);
            }
        }
        let mut args = self.s[self.i..rest.i].to_vec();
        while let Some(c) = rest.peek() {
            rest.i += 1;
            match c {
                '|' => return (args, Some(rest.rest())),
                '\\' if rest.peek() == Some('|') => {
                    args.push('|');
                    rest.i += 1;
                }
                c => args.push(c),
            }
        }
        (args, None)
    }
}

/// What [`Editor::write_with_hooks`] wrote, and what went wrong beside it.
pub(crate) struct Written {
    pub(crate) reattach: bool,
    lines: usize,
    bytes: usize,
    pub(crate) notes: Vec<String>,
}

/// The editor as it was before a previewed `:s`, to put back.
pub(crate) struct SubPreview {
    cp: crate::document::Checkpoint,
    cursor: usize,
    want_col: usize,
    search: Option<(String, bool)>,
    last_sub: Option<(String, String, String)>,
    last_search: Option<String>,
    hl_search: bool,
    message: Option<crate::editor::Message>,
    view: crate::editor::View,
    /// Whether the document had unsaved changes before the preview.
    pub(crate) modified: bool,
}

impl Editor {
    /// Runs a command line (without the `:`): one command, or several with `|` between
    /// them. One that fails is the last.
    pub fn run_ex(&mut self, line: &str) {
        self.run_ex_at(line, None);
    }

    pub(crate) fn run_ex_at(&mut self, line: &str, target: Option<&crate::git_view::GitTarget>) {
        let failed = std::mem::take(&mut self.failed);
        let mut next = Some(line.to_string());
        while let Some(line) = next.take() {
            next = self.run_command(&line, target);
            if self.failed || self.quit {
                break;
            }
            // A `:s///c` still asks; what follows waits for the last answer.
            if let Some(confirm) = self.confirm.as_mut() {
                confirm.then = next.map(|line| (line, target.cloned()));
                break;
            }
        }
        self.failed |= failed;
    }

    /// Runs the first command in `line`. Returns the ones after its `|`.
    fn run_command(&mut self, line: &str, target: Option<&crate::git_view::GitTarget>) -> Option<String> {
        let chars: Vec<char> = line.chars().collect();
        let mut c = Cursor { s: &chars, i: 0 };
        // Leading colons and white space are allowed.
        while c.peek().is_some_and(|ch| ch == ':' || ch == ' ' || ch == '\t') {
            c.i += 1;
        }
        let range = match self.parse_range(&mut c) {
            Ok(r) => r,
            Err(e) => {
                self.error(e);
                return None;
            }
        };
        c.skip_white();
        let mut name = c.name();
        if name.is_empty() {
            if let Some(ch @ ('&' | '~' | '<' | '>')) = c.peek() {
                c.i += 1;
                name = ch.to_string();
            }
        }
        let bang = c.peek() == Some('!');
        if bang {
            c.i += 1;
        }
        // Plugin commands start with a capital, and so aren't looked for here.
        let full = full_name(&name).unwrap_or(&name);
        if matches!(full, "Commit" | "Amend" | "Rewrite" | "Stash") && target.is_some_and(|t| !self.check_git_target(t))
        {
            return None;
        }
        let (args, next) = c.args(full);
        self.run_named(line, range, &name, bang, &args);
        next
    }

    /// Runs the command `name`, with `args` as typed after it. `line` is for errors.
    fn run_named(&mut self, line: &str, range: Option<(usize, usize)>, name: &str, bang: bool, args: &[char]) {
        let mut c = Cursor { s: args, i: 0 };
        let cur = self.line();
        let (l1, l2) = range.unwrap_or((cur, cur));
        if name.is_empty() {
            if range.is_some() {
                // `:N` goes to a line.
                self.doc.marks.insert('\'', self.cursor);
                self.goto_line(l2);
            } else if c.peek().is_some() {
                self.error(format!("E492: Not an editor command: {line}"));
            }
            return;
        }
        // Plugin commands start with a capital, so they never shadow a built-in.
        if name.starts_with(|ch: char| ch.is_ascii_uppercase()) {
            let rest = c.rest();
            let cmd = crate::api::Command {
                name,
                args: rest.trim_start(),
                bang,
                lines: (l1, l2),
            };
            if self.plugin_command(&cmd) {
                return;
            }
        }
        let full = match name {
            "&" | "~" | "<" | ">" => name.to_string(),
            n => match full_name(n) {
                Some(f) => f.to_string(),
                None => return self.error(format!("E492: Not an editor command: {}", line.trim())),
            },
        };
        match full.as_str() {
            "substitute" | "&" | "~" => {
                let rest = c.rest();
                let first = if full == "&" && rest.starts_with('&') { "&&" } else { "" };
                let rest = if first.is_empty() { rest } else { rest[1..].to_string() };
                self.substitute(l1, l2, &rest, full != "substitute", !first.is_empty());
            }
            "delete" | "yank" => {
                c.skip_white();
                let mut reg = None;
                if let Some(r) = c.peek().filter(|r| !r.is_ascii_digit() && *r != ' ') {
                    reg = Some(r);
                    c.i += 1;
                    c.skip_white();
                }
                let (l1, l2) = match c.number() {
                    Some(n) => (l2, (l2 + n.max(1) - 1).min(self.last_line())),
                    None => (l1, l2),
                };
                let region = crate::ops::Region::Lines(l1, l2);
                if full == "delete" {
                    self.doc.begin(self.cursor);
                    let r = self.region_register(region);
                    self.regs.delete(reg, r, true);
                    let lines = self.doc.len_lines();
                    let s = self.doc.line_start(l1);
                    let e = self.line_end(l2);
                    if l2 + 1 < lines {
                        self.doc.remove(s, e + 1);
                    } else if l1 > 0 {
                        self.doc.remove(s - 1, e);
                    } else {
                        self.doc.remove(s, e);
                    }
                    self.doc.commit();
                    self.goto_first_non_blank(l1.min(self.last_line()));
                } else {
                    let r = self.region_register(region);
                    self.regs.yank(reg, r);
                }
            }
            "join" => {
                c.skip_white();
                let (a, b) = match c.number() {
                    Some(n) => (l2, (l2 + n.max(1) - 1).min(self.last_line())),
                    None if range.is_none() || l1 == l2 => (l1, (l1 + 1).min(self.last_line())),
                    None => (l1, l2),
                };
                if a == b {
                    return;
                }
                self.doc.begin(self.cursor);
                self.join_lines(a, b, !bang);
                self.doc.commit();
                self.goto_first_non_blank(a);
            }
            ">" | "<" => {
                let mut amount = 1;
                while c.peek() == Some(name.chars().next().unwrap()) {
                    amount += 1;
                    c.i += 1;
                }
                c.skip_white();
                let (a, b) = match c.number() {
                    Some(n) => (l2, (l2 + n.max(1) - 1).min(self.last_line())),
                    None => (l1, l2),
                };
                self.doc.begin(self.cursor);
                self.shift_lines(a, b, name == ">", amount, false);
                self.doc.commit();
                self.goto_first_non_blank(b);
            }
            "move" | "copy" | "t" => {
                c.skip_white();
                // Line 0 means "above the first line".
                let dest = match self.parse_address_raw(&mut c) {
                    Ok(Some(-1)) => None,
                    Ok(Some(d)) if d as usize <= self.last_line() => Some(d as usize),
                    Ok(_) => return self.error("E14: Invalid address"),
                    Err(e) => return self.error(e),
                };
                self.move_copy(l1, l2, dest, full == "move");
            }
            "put" => {
                c.skip_white();
                let reg = c.peek();
                let reg_obj = self.regs.get(reg.unwrap_or('"'));
                let Some(r) = reg_obj else {
                    return self.error(format!("E353: Nothing in register {}", reg.unwrap_or('"')));
                };
                self.doc.begin(self.cursor);
                let text = r.text.clone();
                let at_line = l2;
                if bang {
                    let s = self.doc.line_start(at_line);
                    self.doc.insert(s, &format!("{text}\n"));
                    self.goto_first_non_blank(at_line + text.matches('\n').count());
                } else {
                    let e = self.line_end(at_line);
                    self.doc.insert(e, &format!("\n{text}"));
                    self.goto_first_non_blank(at_line + 1 + text.matches('\n').count());
                }
                self.doc.commit();
            }
            "wall" => {
                self.write_all(bang);
            }
            "write" => {
                let arg = match self.typed_name(&c.rest()) {
                    Ok(arg) => arg,
                    Err(e) => return self.error(e),
                };
                let arg = arg.as_deref();
                match range {
                    // Every line, to the file itself, is a plain write.
                    Some((0, last)) if arg.is_none() && last == self.last_line() => {
                        self.write_as(None, bang);
                    }
                    Some((l1, l2)) => self.write_lines(l1, l2, arg, bang),
                    None => {
                        self.write_as(arg, bang);
                    }
                }
            }
            "rename" => {
                let arg = c.rest();
                self.rename(arg.trim());
            }
            "format" => self.format(),
            "lsp" => {
                let arg = c.rest();
                self.lsp_command(&arg);
            }
            "split" | "vsplit" => {
                let arg = match self.typed_name(&c.rest()) {
                    Ok(arg) => arg,
                    Err(e) => return self.error(e),
                };
                if self.split_window(full == "split") {
                    if let Some(name) = arg {
                        self.switch_file(&name, false);
                    }
                }
            }
            "close" => {
                self.close_window();
            }
            "only" => self.only_window(),
            // Quitting after writing some of the lines would lose the others.
            "wq" | "wqall" | "xit" | "xall" if range.is_some() => self.error("E481: No range allowed"),
            "wq" | "wqall" | "xit" | "xall" => {
                let arg = match self.typed_name(&c.rest()) {
                    Ok(arg) => arg,
                    Err(e) => return self.error(e),
                };
                let arg = arg.as_deref();
                let all = full.ends_with("all");
                if all {
                    if !self.write_all(bang) {
                        return;
                    }
                    if (self.doc.path.is_some() && self.doc.is_modified())
                        || self.parked.iter().any(|p| p.doc.path.is_some() && p.doc.is_modified())
                    {
                        return self.error("E37: Buffer changed during write; not quitting");
                    }
                    // All that is left is text without a file name.
                    if self.doc.is_modified() || !self.modified_parked().is_empty() {
                        let kept = self.save_session();
                        if !bang {
                            let then = if kept { "keeps it in the session" } else { "loses it" };
                            return self.error(format!(
                                "E32: Some text has no file name (:w NAME saves it, :{full}! {then})"
                            ));
                        }
                        self.quit_keeps = true;
                    }
                } else {
                    let must = full.starts_with('w') || self.doc.is_modified() || arg.is_some();
                    if must && !self.write_as(arg, bang) {
                        return;
                    }
                }
                // A Write hook can edit the buffer again after the disk write.
                if !all && self.doc.is_modified() {
                    return self.error("E37: Buffer changed during write; not quitting");
                }
                if !all && self.windows.count() > 1 {
                    self.close_window();
                    return;
                }
                if let Some(name) = self.modified_parked().first().filter(|_| !bang) {
                    return self.error(format!("E162: No write since last change for buffer \"{name}\""));
                }
                if bang {
                    self.quit_editor(false);
                } else {
                    self.quit_or_ask(false);
                }
            }
            // With other windows open, only this one closes; its file stays open.
            "quit" if self.windows.count() > 1 => {
                self.close_window();
            }
            "quit" | "qall" => {
                if self.doc.is_modified() && !bang {
                    self.error("E37: No write since last change (add ! to override)");
                } else if let Some(name) = self.modified_parked().first().filter(|_| !bang) {
                    self.error(format!("E162: No write since last change for buffer \"{name}\""));
                } else if bang {
                    self.quit_editor(false);
                } else {
                    self.quit_or_ask(false);
                }
            }
            "Explore" => self.explore(c.rest().trim()),
            "Plugins" => self.toggle_plugins(),
            "Theme" => self.toggle_theme(),
            "Themes" => self.pick_theme(),
            "Theme_Copy" => self.copy_theme(c.rest().trim()),
            "Theme_Save" => self.save_theme(c.rest().trim(), bang),
            "Git" => match self.typed_name(c.rest().trim()) {
                Ok(Some(path)) => self.add_repository(&path),
                Ok(None) => self.toggle_git(),
                Err(why) => self.error(why),
            },
            "Diff" => self.diff_action("diff.toggle"),
            "Commit" => self.commit(c.rest().trim()),
            "Amend" => self.amend(c.rest().trim()),
            "Rewrite" => self.rewrite(c.rest().trim()),
            "Stash" => self.stash(c.rest().trim()),
            "New" => self.new_file(c.rest().trim()),
            "Rename" => self.rename_file(&c.rest()),
            // As typed, spaces and all, after the one that ends the name.
            "Replace" => {
                let new = c.rest();
                self.ask_replace(new.strip_prefix(' ').unwrap_or(&new));
            }
            "Replace_Undo" => self.undo_replace(),
            "Session" => self.go_to_session(c.rest().trim()),
            "Session_Delete" => self.delete_named_session(c.rest().trim(), bang),
            "terminal" => match c.rest().trim() {
                "" => self.focus_pane(Pane::Terminal),
                command => self.run_in_terminal(command),
            },
            "agent" => self.agent_command(c.rest().trim()),
            "session" => self.session_command(c.rest().trim()),
            "buffer" => {
                let arg = c.rest();
                if !arg.trim().is_empty() {
                    self.goto_buffer(arg.trim(), bang);
                }
            }
            "buffers" | "ls" => self.buffer_picker(),
            "bnext" | "bprevious" => match c.rest().trim() {
                "" => self.cycle_buffer(full == "bnext", 1, bang),
                n => match n.parse::<usize>() {
                    Ok(n) if n > 0 => self.cycle_buffer(full == "bnext", n, bang),
                    _ => self.error(format!("E488: Trailing characters: {n}")),
                },
            },
            "bdelete" => self.delete_buffer(c.rest().trim(), bang),
            // Unsaved changes come along, and only `!` goes on without those that can't.
            "restart" => {
                if self.keep_unsaved() || bang {
                    self.quit_or_ask(true);
                } else {
                    self.error("E37: No copy could be kept of what isn't saved (:wa saves it, :restart! drops it)");
                }
            }
            "edit" => match self.typed_name(&c.rest()) {
                Err(e) => self.error(e),
                Ok(Some(name)) => {
                    self.edit_file(&name, bang);
                }
                Ok(None) => match self.doc.path.clone() {
                    Some(p) => {
                        if !self.doc.is_modified() || bang {
                            let p = p.display().to_string();
                            self.edit_file_force(&p);
                        } else {
                            self.error("E37: No write since last change (add ! to override)");
                        }
                    }
                    None => self.error("E32: No file name"),
                },
            },
            "set" => {
                let rest = c.rest();
                let mut shown = Vec::new();
                for arg in rest.split_whitespace() {
                    match self.opts.set(arg) {
                        Ok(Some(text)) => shown.push(text),
                        Ok(None) => {}
                        Err(e) => return self.error(e),
                    }
                }
                // These are for the whole editor, not per file: keep them as set.
                self.config_opts.keep_editor_wide(&self.opts);
                if !shown.is_empty() {
                    self.info(shown.join("  "));
                }
            }
            "nohlsearch" => self.hl_search = false,
            "global" | "vglobal" => {
                let rest = c.rest();
                let (l1, l2) = range.unwrap_or((0, self.last_line()));
                self.global(l1, l2, &rest, bang != (full == "vglobal"));
            }
            "normal" => {
                let keys = c.rest();
                let keys = keys.trim_start_matches([' ', '\t']);
                if keys.is_empty() {
                    return self.error("E471: Argument required");
                }
                self.normal_command(range, keys, bang);
            }
            "print" => {
                let text: String = self.line_chars(l2).into_iter().filter(|&ch| ch != '\n').collect();
                self.goto_first_non_blank(l2);
                self.info(text);
            }
            "colorscheme" => {
                let name = c.rest();
                let name = name.trim();
                if name.is_empty() {
                    return self.info(self.theme.name.clone());
                }
                let name = name.to_string();
                self.use_theme(&name);
            }
            _ => self.error(format!("E492: Not an editor command: {line}")),
        }
    }

    /// The file that is meant by what was typed after a command, if anything was: `~/` is
    /// the home folder, `%` this file's name, and a backslash takes a sign as it is. What
    /// can't be done with a file is an error, or it would become the name of a new one.
    fn typed_name(&self, typed: &str) -> Result<Option<String>, String> {
        let typed = typed.trim();
        let (first, more) = typed.split_once([' ', '\t']).unwrap_or((typed, ""));
        if typed.starts_with('!') {
            return Err("mmte can't use a shell command here (:terminal CMD runs one)".into());
        }
        if typed.starts_with(">>") {
            return Err("mmte can't add to the end of another file".into());
        }
        // One word that starts with a plus is a name, as some tools have.
        if first.starts_with('+') && !more.is_empty() {
            return Err(format!("mmte doesn't know {first} here"));
        }
        let mut name = String::new();
        let mut rest = typed;
        if let Some(inside) = typed.strip_prefix("~/") {
            name = crate::languages::expand_home("~/");
            rest = inside;
        }
        let mut chars = rest.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' => match chars.next_if(|n| " \t\\%!>+~".contains(*n)) {
                    Some(sign) => name.push(sign),
                    None => name.push(c),
                },
                '%' if chars.peek() == Some(&':') => {
                    return Err("mmte knows % for this file's name, but not %: with something after it".into());
                }
                '%' => match &self.doc.path {
                    Some(path) => name += &path.to_string_lossy(),
                    None => return Err("E499: % stands for this file's name, and it has none".into()),
                },
                c => name.push(c),
            }
        }
        Ok(Some(name).filter(|n| !n.is_empty()))
    }

    pub(crate) fn quit_editor(&mut self, restart: bool) {
        self.restart_requested = restart;
        self.save_global_marks();
        self.quit = true;
    }

    /// `:w [path]`, or with `force` `:w!`: also over a file that another
    /// program changed since mmte read it, or another file already there.
    /// Reports the result; returns whether it worked. If not, the buffer keeps
    /// the name it had.
    pub(crate) fn write_as(&mut self, path: Option<&str>, force: bool) -> bool {
        let Some(p) = path else {
            return self.write_current(force);
        };
        let p = std::path::Path::new(p);
        let other = self
            .doc
            .path
            .as_deref()
            .is_none_or(|cur| !same_file(cur, p) && crate::file_ops::place(cur) != crate::file_ops::place(p));
        if other && !force && p.exists() {
            self.error("E13: File exists (add ! to override)");
            return false;
        }
        // Also with `force`: that is for the file on disk, not for text only mmte has.
        if other && self.also_open(p).iter().any(|(_, modified)| *modified) {
            let name = p.display();
            self.error(format!(
                "E139: \"{name}\" is open with unsaved changes; save or close it first"
            ));
            return false;
        }
        let (id, old, disk) = (self.doc.id, self.doc.path.clone(), self.doc.disk_stamp());
        let old_name = self.regs.file_name.clone();
        if other {
            // Another file: what was on disk for the old name says nothing about it.
            self.doc.forget_disk();
            // The new path can be in a different, untrusted workspace. Never
            // send it through the provider that owned the old path.
            self.lsp_close(id);
            self.ide.server = None;
        }
        self.doc.path = Some(p.into());
        self.regs.file_name = Some(p.display().to_string());
        let ok = self.write_current(force);
        // Unless a plugin asked about the write switched files.
        if self.doc.id == id {
            if !ok {
                self.doc.restore_name(old, disk);
                self.regs.file_name = old_name;
                if other {
                    let message = self.message.take();
                    self.lsp_attach();
                    self.message = message;
                }
            } else if other {
                // What was open of the file is what it said before.
                for (other, modified) in self.also_open(p) {
                    if !modified {
                        self.close_buffer(other);
                    }
                }
                self.named();
            }
        }
        ok
    }

    /// The documents in the background that are the file at `path`, and whether they have
    /// unsaved changes.
    fn also_open(&self, path: &std::path::Path) -> Vec<(u64, bool)> {
        let at = crate::file_ops::place(path);
        let is = |p: &std::path::Path| same_file(p, path) || crate::file_ops::place(p) == at;
        let docs = self.parked.iter().map(|p| &p.doc);
        docs.filter(|d| d.path.as_deref().is_some_and(is))
            .map(|d| (d.id, d.is_modified()))
            .collect()
    }

    /// The current document was written under a new name: the language, options and
    /// server that go with it.
    fn named(&mut self) {
        let new = self.attach_options().0;
        let (wrap, chosen) = (self.opts.wrap, self.opts.wrap_chosen);
        let written = self.message.take();
        if new.language != self.language {
            self.attach_language();
        } else {
            self.lsp_attach();
        }
        // That it was written matters more than how highlighting went.
        if !self.message.as_ref().is_some_and(|m| m.error) {
            self.message = written;
        }
        if chosen {
            // `:set wrap` was for this text.
            (self.opts.wrap, self.opts.wrap_chosen) = (wrap, chosen);
        } else {
            self.opts.wrap = new.opts.wrap;
        }
    }

    /// Refuses a read-only file, unless `force`; `how` is the command that writes it.
    pub(crate) fn may_write(&self, force: bool, how: &str) -> Result<(), String> {
        match &self.doc.path {
            Some(p) if !force && crate::fsutil::read_only(p) => Err(format!(
                "E45: \"{}\" is read-only (:{how} overwrites it)",
                self.doc.display_name()
            )),
            _ => Ok(()),
        }
    }

    /// Writes the current file under its own name.
    fn write_current(&mut self, force: bool) -> bool {
        if self.doc.path.is_none() {
            self.error("E32: No file name");
            return false;
        }
        if !force && self.doc.changed_on_disk() {
            if self.doc.deleted_on_disk() {
                self.error(format!(
                    "W12: \"{}\" was deleted or moved (:w! recreates it, :w NAME saves elsewhere)",
                    self.doc.display_name()
                ));
                return false;
            }
            self.error(format!(
                "W12: \"{}\" changed on disk since it was read (:w! overwrites it, :e! loads it)",
                self.doc.display_name()
            ));
            return false;
        }
        if let Err(e) = self.may_write(force, "w!") {
            self.error(e);
            return false;
        }
        match self.write_with_hooks(force) {
            Ok(w) => {
                let notes: String = w.notes.iter().map(|n| format!(" ({n})")).collect();
                let name = self.doc.display_name();
                // Its folder is there now.
                if self.lsp.no_folder || w.reattach {
                    self.lsp_attach();
                }
                self.info(format!("\"{name}\" {}L, {}B written{notes}", w.lines, w.bytes));
                self.plugin_write_event(false);
                true
            }
            Err(e) => {
                self.error(e);
                false
            }
        }
    }

    /// Every step of saving the current document: plugins, the formatter, the
    /// file itself and the language server. [`Editor::plugin_write_event`] for
    /// after the write is left to the caller, as it may show a message. All of that takes
    /// time, so without `force` the file must still be the one that was read at its end.
    pub(crate) fn write_with_hooks(&mut self, force: bool) -> Result<Written, String> {
        let id = self.doc.id;
        self.message = None;
        self.plugin_write_event(true);
        if self.doc.id != id {
            return Err("a plugin switched files before the write; nothing was written".into());
        }
        let mut notes: Vec<String> = self
            .message
            .take()
            .filter(|m| m.error)
            .map(|m| m.text)
            .into_iter()
            .collect();
        if let Err(e) = self.format_before_save() {
            notes.push(format!("not formatted: {e}"));
        }
        let first_save = self.doc.disk_stamp().is_none();
        let saved = self.doc.save_over(force).map_err(|e| {
            let name = self.doc.display_name();
            let notes: String = notes.iter().map(|n| format!(" ({n})")).collect();
            if !force && self.doc.deleted_on_disk() {
                return format!("W12: \"{name}\" was deleted or moved during save (:w! recreates it, :w NAME saves elsewhere){notes}");
            }
            if crate::fsutil::was_changed(&e) {
                return format!("W12: \"{name}\" changed on disk while it was being saved; nothing was written (add ! to overwrite it, :e! loads it){notes}");
            }
            format!("E212: Can't write \"{name}\": {e}{notes}")
        })?;
        if let Some(e) = saved.undo_error {
            notes.push(format!("undo history not saved: {e}"));
        }
        self.save_global_marks();
        let reattach = first_save && self.lsp_check_first_save();
        self.lsp_sync();
        self.lsp_did_save();
        Ok(Written {
            reattach,
            lines: saved.lines,
            bytes: saved.bytes,
            notes,
        })
    }

    /// `:{range}w[!] [path]`: a copy of those lines, as they are. The buffer
    /// keeps its name and its unsaved changes, so no plugin or formatter runs.
    fn write_lines(&mut self, l1: usize, l2: usize, path: Option<&str>, force: bool) {
        let Some(path) = path.map(std::path::PathBuf::from).or_else(|| self.doc.path.clone()) else {
            return self.error("E32: No file name");
        };
        if !force && path.exists() {
            return self.error("E13: File exists (add ! to write only these lines to it)");
        }
        let own =
            self.doc.path.as_deref().is_some_and(|cur| {
                same_file(cur, &path) || crate::file_ops::place(cur) == crate::file_ops::place(&path)
            });
        if own && !force && self.doc.deleted_on_disk() {
            return self.error("W12: File was deleted or moved (add ! to recreate it with these lines)");
        }
        match self.doc.save_lines(&path, l1, l2, force) {
            Ok((lines, bytes, disk)) => {
                if own {
                    self.doc.partly_saved(disk);
                }
                self.info(format!("\"{}\" {lines}L, {bytes}B written", path.display()));
            }
            Err(e) => self.error(format!("E212: Can't write \"{}\": {e}", path.display())),
        }
    }

    /// Opens another file in place of this one. Returns whether it did.
    pub(crate) fn edit_file(&mut self, path: &str, force: bool) -> bool {
        self.switch_file(path, force)
    }

    fn edit_file_force(&mut self, path: &str) -> bool {
        self.save_global_marks();
        match Document::open(std::path::Path::new(path), self.undo_dir.clone()) {
            Ok(doc) => {
                let old = self.doc.id;
                self.replace_doc(doc);
                // Read again, a dependency's source stays with the server that led to it.
                if let Some(origin) = self.lsp.origins.remove(&old) {
                    self.lsp.origins.insert(self.doc.id, origin);
                }
                self.close_popups();
                self.regs.file_name = Some(path.to_string());
                self.mode = self.rest_mode();
                self.cursor = 0;
                self.want_col = self.cursor_display_col();
                self.view = Default::default();
                self.sync_doc_global_marks();
                let lines = self.doc.len_lines();
                self.info(format!("\"{path}\" {lines}L"));
                self.attach_language();
                true
            }
            Err(e) => {
                self.error(format!("\"{path}\": {e}"));
                false
            }
        }
    }

    /// `:m` and `:t`: move or copy lines `l1..=l2` below line `dest` (`None`: above the first line).
    fn move_copy(&mut self, l1: usize, l2: usize, dest: Option<usize>, is_move: bool) {
        if is_move && dest.is_some_and(|d| d >= l1 && d < l2) {
            return self.error("E134: Cannot move a range of lines into itself");
        }
        self.doc.begin(self.cursor);
        let s = self.doc.line_start(l1);
        let e = self.line_end(l2);
        let text = self.doc.text.slice(s..e).to_string();
        let count = l2 - l1 + 1;
        // Insert first, then delete the original, adjusting for the shift.
        let insert_after = |ed: &mut Editor, line: Option<usize>| -> usize {
            match line {
                None => {
                    ed.doc.insert(0, &format!("{text}\n"));
                    0
                }
                Some(l) => {
                    let end = ed.line_end(l);
                    ed.doc.insert(end, &format!("\n{text}"));
                    l + 1
                }
            }
        };
        let first_new = insert_after(self, dest);
        if is_move {
            let (a, b) = if first_new <= l1 {
                (l1 + count, l2 + count)
            } else {
                (l1, l2)
            };
            let lines = self.doc.len_lines();
            let s = self.doc.line_start(a);
            let e = self.line_end(b);
            if b + 1 < lines {
                self.doc.remove(s, e + 1);
            } else {
                self.doc.remove(s - 1, e);
            }
            let last_moved = if first_new <= l1 {
                first_new + count - 1
            } else {
                first_new - 1
            };
            self.goto_line(last_moved);
        } else {
            self.goto_line(first_new + count - 1);
        }
        self.doc.commit();
    }

    // ---- ranges ------------------------------------------------------------------

    fn parse_range(&mut self, c: &mut Cursor) -> Result<Option<(usize, usize)>, String> {
        let last = self.last_line();
        if c.peek() == Some('%') {
            c.i += 1;
            return Ok(Some((0, last)));
        }
        let Some(a) = self.parse_address(c)? else {
            if c.peek() == Some(',') || c.peek() == Some(';') {
                c.i += 1;
                let cur = self.line();
                let b = self.parse_address(c)?.unwrap_or(cur);
                return self.check_range(cur, b);
            }
            return Ok(None);
        };
        let mut b = a;
        let mut a = a;
        while let Some(sep @ (',' | ';')) = c.peek() {
            c.i += 1;
            // `;` makes the first address the current line for the second.
            if sep == ';' {
                self.cursor = self.doc.line_start(b.min(last));
            }
            a = b;
            b = self.parse_address(c)?.unwrap_or(self.line());
        }
        self.check_range(a, b)
    }

    fn check_range(&self, a: usize, b: usize) -> Result<Option<(usize, usize)>, String> {
        let last = self.last_line();
        if a > last || b > last {
            return Err("E16: Invalid range".into());
        }
        Ok(Some((a.min(b), a.max(b))))
    }

    /// One address, as a 0-based line, where -1 is line 0. `Ok(None)` when there is none.
    fn parse_address_raw(&mut self, c: &mut Cursor) -> Result<Option<i64>, String> {
        let cur = self.line() as i64;
        let last = self.last_line() as i64;
        c.skip_white();
        let base: Option<i64> = match c.peek() {
            Some('.') => {
                c.i += 1;
                Some(cur)
            }
            Some('$') => {
                c.i += 1;
                Some(last)
            }
            Some(d) if d.is_ascii_digit() => Some(c.number().unwrap_or(0) as i64 - 1),
            Some('\'') => {
                c.i += 1;
                let name = c.peek().ok_or("E20: Mark not set")?;
                c.i += 1;
                let name = if name == '`' { '\'' } else { name };
                let pos = self.doc.mark(name).ok_or("E20: Mark not set")?;
                Some(self.doc.line_of(pos) as i64)
            }
            Some(d @ ('/' | '?')) => {
                c.i += 1;
                let pat = c.until(d, true);
                if !pat.is_empty() && self.sub_preview.is_none() {
                    self.remember('/', &pat);
                }
                let pat = if pat.is_empty() {
                    self.search
                        .as_ref()
                        .map(|s| s.0.clone())
                        .ok_or("E35: No previous regular expression")?
                } else {
                    pat
                };
                let re = self.compile_exact(&pat)?;
                let lines = self.doc.len_lines() as i64;
                let found = (1..=lines).find_map(|k| {
                    let l = if d == '/' {
                        (cur + k).rem_euclid(lines)
                    } else {
                        (cur - k).rem_euclid(lines)
                    };
                    let chars = self.line_chars(l as usize);
                    re.find_at(&chars, 0).filter(|m| m.start < chars.len()).map(|_| l)
                });
                re.finished()?;
                self.search = Some((pat.clone(), d == '/'));
                Some(found.ok_or(format!("E486: Pattern not found: {pat}"))?)
            }
            _ => None,
        };
        let mut value = base;
        loop {
            c.skip_white();
            match c.peek() {
                Some(sign @ ('+' | '-')) => {
                    c.i += 1;
                    let n = c.number().unwrap_or(1) as i64;
                    let v = value.unwrap_or(cur);
                    value = Some(if sign == '+' { v + n } else { v - n });
                }
                Some(d) if d.is_ascii_digit() && value.is_some() => {
                    let n = c.number().unwrap_or(0) as i64;
                    value = Some(value.unwrap() + n);
                }
                _ => break,
            }
        }
        match value {
            Some(v) if v < -1 => Err("E16: Invalid range".into()),
            Some(v) => Ok(Some(v)),
            None => Ok(None),
        }
    }

    /// One address, as a 0-based line; line 0 (`:0`) counts as the first line.
    fn parse_address(&mut self, c: &mut Cursor) -> Result<Option<usize>, String> {
        Ok(self.parse_address_raw(c)?.map(|v| v.max(0) as usize))
    }

    // ---- :global and :normal ------------------------------------------------------

    /// `:g/pat/cmd` (`invert`: `:g!` and `:v`, the lines without a match). Every
    /// line is marked first; then `cmd` runs on each marked line still there.
    fn global(&mut self, l1: usize, l2: usize, args: &str, invert: bool) {
        if self.global.is_some() {
            return self.error("E147: Cannot do :global recursive");
        }
        let chars: Vec<char> = args.chars().collect();
        let mut c = Cursor { s: &chars, i: 0 };
        let Some(d) = c.delimiter() else {
            return self.error("E146: Regular expressions can't be delimited by letters");
        };
        c.i += 1;
        let pat = c.until(d, true);
        let pat = if pat.is_empty() {
            match &self.search {
                Some((p, _)) => p.clone(),
                None => return self.error("E35: No previous regular expression"),
            }
        } else {
            self.remember('/', &pat);
            pat
        };
        let cmd = c.rest();
        let cmd = cmd.trim_start();
        let cmd = if cmd.is_empty() { "p" } else { cmd }.to_string();
        let re = match self.compile_exact(&pat) {
            Ok(r) => r,
            Err(e) => return self.error(e),
        };
        self.search = Some((pat.clone(), true));
        self.regs.last_search = Some(pat.clone());
        self.hl_search = true;
        let lines: Vec<usize> = (l1..=l2.min(self.last_line()))
            .filter(|&l| {
                let text = self.sub_line_text(l);
                let hit = re.find_at(&text, 0).is_some_and(|m| m.start < text.len());
                hit != invert
            })
            .collect();
        if let Err(e) = re.finished() {
            return self.error(e);
        }
        if lines.is_empty() {
            let msg = if invert {
                "Pattern found in every line"
            } else {
                "Pattern not found"
            };
            return self.info(format!("{msg}: {pat}"));
        }
        self.doc.begin(self.cursor);
        self.doc.hold += 1;
        let id = self.doc.id;
        self.doc.tracked = lines.iter().map(|&l| Some(self.doc.line_start(l))).collect();
        self.global = Some((0, 0));
        self.message = None;
        for i in 0..lines.len() {
            let Some(pos) = self.doc.tracked.get(i).copied().flatten() else {
                continue;
            };
            self.cursor = pos.min(self.doc.text.len_chars());
            self.want_col = 0;
            self.run_ex(&cmd);
            // An error stops it, and so does going to another file: these are lines of this one.
            if self.quit || self.doc.id != id || self.message.as_ref().is_some_and(|m| m.error) {
                break;
            }
        }
        let (subs, sub_lines) = self.global.take().unwrap_or_default();
        self.end_hold(id, Some(Vec::new()));
        if subs > 2 {
            let ln = if sub_lines == 1 { "line" } else { "lines" };
            self.info(format!("{subs} substitutions on {sub_lines} {ln}"));
        }
    }

    /// `:norm[al][!] keys`: the keys as if typed, on each line of `range` from its
    /// start, or once where the cursor is. `!` ignores key bindings.
    fn normal_command(&mut self, range: Option<(usize, usize)>, keys: &str, bang: bool) {
        // The undo step starts with the first change, and keeps the cursor from then.
        self.doc.hold += 1;
        let id = self.doc.id;
        // Of a `:g` that this runs under.
        let mut outer = None;
        match range {
            None => self.normal_keys(keys, bang),
            Some((a, b)) => {
                outer = Some(std::mem::take(&mut self.doc.tracked));
                self.doc.tracked = (a..=b).map(|l| Some(self.doc.line_start(l))).collect();
                for i in 0..=b - a {
                    let Some(pos) = self.doc.tracked.get(i).copied().flatten() else {
                        continue;
                    };
                    self.cursor = pos.min(self.doc.text.len_chars());
                    self.want_col = 0;
                    self.normal_keys(keys, bang);
                    if self.doc.id != id {
                        // The other lines are of the file it left.
                        break;
                    }
                }
            }
        }
        self.end_hold(id, outer);
    }

    fn doc_mut(&mut self, id: u64) -> Option<&mut crate::document::Document> {
        let docs = std::iter::once(&mut self.doc).chain(self.parked.iter_mut().map(|p| &mut p.doc));
        docs.into_iter().find(|d| d.id == id)
    }

    /// Ends an undo step held open for a whole command, in the document it was held in:
    /// the command may have gone to another file, or closed that one. `tracked` are the
    /// lines to follow from here on, when they are others.
    fn end_hold(&mut self, id: u64, tracked: Option<Vec<Option<usize>>>) {
        if let Some(doc) = self.doc_mut(id) {
            if let Some(tracked) = tracked {
                doc.tracked = tracked;
            }
            doc.hold -= 1;
            doc.commit();
        }
    }

    // ---- :substitute preview ------------------------------------------------------

    /// Shows the `:s` being typed: runs it on the document and records what it
    /// replaced. [`Editor::end_sub_preview`] takes it all back before the next key,
    /// and Enter then runs the command for real, so the preview is exactly what
    /// Enter does. With only the pattern typed so far, its matches are shown.
    pub(crate) fn update_sub_preview(&mut self) {
        self.end_sub_preview();
        let Mode::CmdLine { kind: ':', text } = &self.mode else {
            return;
        };
        if !self.opts.subpreview {
            return;
        }
        let line = text.clone();
        self.sub_preview = Some(SubPreview {
            cp: self.doc.checkpoint(),
            cursor: self.cursor,
            want_col: self.want_col,
            search: self.search.clone(),
            last_sub: self.last_sub.clone(),
            last_search: self.regs.last_search.clone(),
            hl_search: self.hl_search,
            message: self.message.clone(),
            view: self.view,
            modified: self.doc.is_modified(),
        });
        self.sub_record = Some(Vec::new());
        self.preview_substitute(&line);
        let spans = self.sub_record.take().unwrap_or_default();
        // Keep only the text changes: searches, messages and the like stay as
        // they were, and the cursor shows the first change.
        let Some(&(first, _)) = spans.first() else {
            return self.end_sub_preview();
        };
        let p = self.sub_preview.as_ref().expect("set above");
        self.search = p.search.clone();
        self.last_sub = p.last_sub.clone();
        self.regs.last_search = p.last_search.clone();
        self.hl_search = p.hl_search;
        self.message = p.message.clone();
        self.want_col = p.want_col;
        self.cursor = first.min(self.doc.text.len_chars());
        self.sub_spans = spans;
    }

    /// Takes back a previewed `:s`, if one is shown.
    pub(crate) fn end_sub_preview(&mut self) {
        let Some(p) = self.sub_preview.take() else {
            return;
        };
        self.sub_spans.clear();
        self.doc.rollback(p.cp);
        self.cursor = p.cursor;
        self.want_col = p.want_col;
        self.search = p.search;
        self.last_sub = p.last_sub;
        self.regs.last_search = p.last_search;
        self.hl_search = p.hl_search;
        self.message = p.message;
        self.view = p.view;
    }

    /// Runs the typed line if it is a `:s` with a pattern.
    fn preview_substitute(&mut self, line: &str) {
        let chars: Vec<char> = line.chars().collect();
        let mut c = Cursor { s: &chars, i: 0 };
        while c.peek().is_some_and(|ch| ch == ':' || ch == ' ' || ch == '\t') {
            c.i += 1;
        }
        let Ok(range) = self.parse_range(&mut c) else { return };
        c.skip_white();
        if full_name(&c.name()) != Some("substitute") {
            return;
        }
        let Some(d) = c.delimiter() else { return };
        // Not what follows a `|`: that waits for Enter.
        let (args, _) = c.args("substitute");
        // Where the pattern ends, past escaped delimiters.
        let mut i = 1;
        let mut closed = false;
        while i < args.len() {
            if args[i] == '\\' {
                i += 2;
                continue;
            }
            if args[i] == d {
                closed = true;
                break;
            }
            i += 1;
        }
        let args: String = if closed {
            args.iter().collect()
        } else {
            // Only the pattern so far: count its matches, which marks them.
            let mut pat: String = args[1..].iter().collect();
            let slashes = pat.chars().rev().take_while(|&ch| ch == '\\').count();
            if slashes % 2 == 1 {
                pat.pop();
            }
            if pat.is_empty() {
                return;
            }
            format!("{d}{pat}{d}{d}gn")
        };
        let cur = self.line();
        let (l1, l2) = range.unwrap_or((cur, cur));
        self.substitute(l1, l2, &args, false, false);
    }

    // ---- :substitute -------------------------------------------------------------

    /// Line `l` as `:s` matches it: with a line break at the end, the last line
    /// too, so `\n` matches there.
    pub(crate) fn sub_line_text(&self, l: usize) -> Vec<char> {
        let mut text = self.line_chars(l);
        if l == self.last_line() {
            text.push('\n');
        }
        text
    }

    /// The next line from `l` to `end` to try `re` on, after one without a match. After
    /// some of those in a row, the lines without the text that all matches have are passed
    /// over: see [`Misses`].
    pub(crate) fn next_to_try(
        &self,
        re: &crate::regex::Regex,
        l: usize,
        end: usize,
        misses: &mut Misses,
    ) -> Option<usize> {
        let end = end.min(self.last_line());
        if l > end {
            return None;
        }
        misses.in_a_row += 1;
        let Some(literal) = re.literal().filter(|_| misses.in_a_row >= misses.wait) else {
            return Some(l);
        };
        let text = &self.doc.text;
        let from = text.line_to_byte(l);
        let Scan::At(at) = literal.find(text.byte_slice(from..text.line_to_byte(end + 1)), |_, _| false) else {
            return None;
        };
        let next = text.byte_to_line(from + at);
        if next == l {
            misses.in_a_row = 0;
            misses.wait = (misses.wait * 2).min(Misses::LONG);
        } else {
            misses.wait = Misses::SHORT;
        }
        Some(next)
    }

    /// `:s/pat/rep/flags [count]`; `repeat` is `:&` / `:s` with no pattern.
    fn substitute(&mut self, l1: usize, l2: usize, args: &str, from_amp: bool, keep_flags: bool) {
        let chars: Vec<char> = args.chars().collect();
        let mut c = Cursor { s: &chars, i: 0 };
        let delim = c.delimiter();
        let (pattern, replacement, mut flags) = match delim {
            Some(d) if !from_amp => {
                c.i += 1;
                let pat = c.until(d, true);
                let rep = c.until(d, true);
                let rep = self.expand_tilde(&rep);
                // A pattern typed in `:s` goes into the search history.
                if !pat.is_empty() && self.sub_record.is_none() {
                    self.remember('/', &pat);
                }
                let pat = if pat.is_empty() {
                    match &self.search {
                        Some((p, _)) => p.clone(),
                        None => return self.error("E35: No previous regular expression"),
                    }
                } else {
                    pat
                };
                (pat, rep, String::new())
            }
            _ => match &self.last_sub {
                Some((p, r, f)) => (p.clone(), r.clone(), if keep_flags { f.clone() } else { String::new() }),
                None => return self.error("E35: No previous regular expression"),
            },
        };
        while let Some(f) = c.peek().filter(|f| SUB_FLAGS.contains(*f)) {
            c.i += 1;
            if f == '&' {
                if let Some((_, _, old)) = &self.last_sub {
                    flags.push_str(&old.clone());
                }
            } else {
                flags.push(f);
            }
        }
        c.skip_white();
        let (l1, l2) = match c.number() {
            Some(n) => (l2, (l2 + n.max(1) - 1).min(self.last_line())),
            None => (l1, l2),
        };
        c.skip_white();
        if c.peek().is_some() {
            return self.error(format!("E488: Trailing characters: {}", c.rest()));
        }
        self.last_sub = Some((pattern.clone(), replacement.clone(), flags.clone()));
        self.search = Some((pattern.clone(), self.search.as_ref().is_none_or(|s| s.1)));
        self.regs.last_search = Some(pattern.clone());
        self.hl_search = true;

        let mut ic = self.opts.ignorecase;
        let mut smart = self.opts.smartcase;
        if flags.contains('i') {
            ic = true;
            smart = false;
        }
        if flags.contains('I') {
            ic = false;
        }
        let re = match crate::regex::Regex::new(&pattern, ic, smart) {
            // A preview is made again for every key.
            Ok(r) if self.sub_record.is_some() => r.quick(),
            Ok(r) => r,
            Err(e) => return self.error(e),
        };
        let global = flags.contains('g');
        let count_only = flags.contains('n');
        // `e`: no match is no error.
        let not_found = (!flags.contains('e')).then(|| format!("E486: Pattern not found: {pattern}"));
        // `c`: ask about each match (not while previewing, which shows them all,
        // nor under `:g`, which runs to the end before any key is read).
        if flags.contains('c') && !count_only && self.sub_record.is_none() && self.global.is_none() {
            let (l1, l2) = (l1.min(self.last_line()), l2.min(self.last_line()));
            return self.start_confirm(re, replacement, global, l1, l2, not_found);
        }

        let before = self.doc.checkpoint();
        self.doc.begin(self.cursor);
        let mut subs = 0;
        let mut changed_lines = 0;
        let mut last_changed = None;
        // The cursor goes to the original line where the last match started:
        // (changed line, offset of that original line's text in it), when that
        // match joined a line in with an empty replacement.
        let mut last_start: Option<(usize, usize)> = None;
        // A join took in the line after the range: nothing past it is matched.
        let mut past_range = false;
        let mut misses = Misses::default();
        let mut l = l1;
        let mut end = l2;
        while l <= end && l <= self.last_line() {
            let ls = self.doc.line_start(l);
            let mut text = self.sub_line_text(l);
            let mut merged = 0;
            let mut out = String::new();
            let mut pos = 0;
            let mut prev_end: Option<usize> = None;
            let mut any = false;
            // Where the most recently joined line begins, in `text` and in `out`.
            let mut seg = (0usize, 0usize);
            loop {
                let Some(m) = re.find_at(&text, pos) else { break };
                // A match can't start at the next line's first char.
                if text.last() == Some(&'\n') && m.start >= text.len() {
                    break;
                }
                // After another match, an empty one at the end of the line doesn't count.
                let eol = text.len() - usize::from(text.last() == Some(&'\n'));
                if m.start == m.end && m.start == eol && any {
                    break;
                }
                if m.start == m.end && prev_end == Some(m.start) {
                    if pos >= text.len() {
                        break;
                    }
                    out.push(text[pos]);
                    pos += 1;
                    continue;
                }
                let match_seg = if m.start >= seg.0 { seg.1 } else { 0 };
                let takes_break = m.end == text.len() && text.last() == Some(&'\n') && m.end > m.start;
                let empty_rep = !count_only && expand_replacement(&replacement, &m, &text).is_empty();
                last_start = Some((l, if takes_break && empty_rep { match_seg } else { 0 }));
                out.extend(&text[pos..m.start]);
                let rec_from = self.sub_record.is_some().then(|| out.chars().count());
                if !count_only {
                    out.push_str(&expand_replacement(&replacement, &m, &text));
                } else {
                    out.extend(&text[m.start..m.end]);
                }
                if let (Some(rec), Some(from)) = (self.sub_record.as_mut(), rec_from) {
                    rec.push((ls + from, ls + out.chars().count()));
                }
                subs += 1;
                any = true;
                // A match that took the line break joins the next line in, and
                // matching goes on in the joined text.
                let mut joined = false;
                if m.end == text.len() && text.last() == Some(&'\n') && m.end > m.start && !count_only {
                    joined = true;
                    let next = l + merged + 1;
                    if next <= self.last_line() && next <= end {
                        seg = (text.len(), out.chars().count());
                        text.extend(self.sub_line_text(next));
                        merged += 1;
                    } else {
                        // The line after is outside the range (or there is none):
                        // the break goes, the line joins, and matching stops.
                        past_range = true;
                        joined = false;
                    }
                }
                pos = m.end;
                prev_end = Some(m.end);
                if m.start == m.end {
                    if pos < text.len() {
                        // The last line's end is no char of the text.
                        if pos + 1 < text.len() || l + merged < self.last_line() {
                            out.push(text[pos]);
                        }
                        pos += 1;
                    } else {
                        break;
                    }
                }
                if !global && !joined {
                    break;
                }
            }
            if !any {
                let Some(next) = self.next_to_try(&re, l + 1, end, &mut misses) else {
                    break;
                };
                l = next;
                continue;
            }
            misses.in_a_row = 0;
            changed_lines += 1;
            if count_only {
                l += 1;
                continue;
            }
            // The last line's end is no char of the text: what matched it goes, nothing more.
            let virtual_nl = usize::from(l + merged == self.last_line());
            let real_len = text.len() - virtual_nl;
            out.extend(&text[pos.min(real_len)..real_len]);
            let old_len = real_len;
            let ends_nl = text.last() == Some(&'\n') && virtual_nl == 0;
            self.doc.replace(ls, ls + old_len, &out);
            // Lines the new text takes, against the lines it replaced.
            let new_lines = out.matches('\n').count() + usize::from(!out.ends_with('\n'));
            let old_lines = merged + 1;
            last_changed = Some(l + new_lines - 1);
            end = if end >= l + merged {
                end + new_lines - old_lines
            } else {
                l + new_lines - 1
            };
            if past_range || (!ends_nl && !out.ends_with('\n')) {
                break;
            }
            l += new_lines;
        }
        if let Err(e) = re.finished() {
            // Not only some of what it matches.
            if self.sub_record.is_none() {
                self.doc.rollback(before);
            }
            return self.error(e);
        }
        // A preview stays an open step, which [`Document::rollback`] takes back.
        if self.sub_record.is_none() {
            self.doc.commit();
        }
        if subs == 0 {
            // Under `:g` a line without a match is no error.
            if let Some(e) = not_found.filter(|_| self.global.is_none()) {
                self.error(e);
            }
            return;
        }
        if count_only {
            let m = if subs == 1 { "match" } else { "matches" };
            let ln = if changed_lines == 1 { "line" } else { "lines" };
            return self.info(format!("{subs} {m} on {changed_lines} {ln}"));
        }
        if let Some(lc) = last_changed {
            self.doc.marks.insert('\'', self.cursor);
            match last_start {
                // A joining match: the first non-blank of the original line it started in.
                Some((sl, off)) if off > 0 => {
                    let mut pos = self.doc.line_start(sl) + off;
                    while matches!(self.doc.char_at(pos), Some(' ' | '\t')) {
                        pos += 1;
                    }
                    self.set_cursor(pos);
                }
                _ => self.goto_first_non_blank(lc.min(self.last_line())),
            }
        }
        // Under `:g` the counts add up, reported once at the end.
        if let Some(g) = self.global.as_mut() {
            g.0 += subs;
            g.1 += changed_lines;
            return;
        }
        if subs > 2 {
            let s = if subs == 1 { "substitution" } else { "substitutions" };
            let ln = if changed_lines == 1 { "line" } else { "lines" };
            self.info(format!("{subs} {s} on {changed_lines} {ln}"));
        }
    }

    /// `~` in a replacement stands for the previous replacement.
    fn expand_tilde(&self, rep: &str) -> String {
        let prev = self.last_sub.as_ref().map(|s| s.1.clone()).unwrap_or_default();
        let mut out = String::new();
        let mut chars = rep.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    out.push('\\');
                    if let Some(n) = chars.next() {
                        out.push(n);
                    }
                }
                '~' => out.push_str(&prev),
                c => out.push(c),
            }
        }
        out
    }
}

/// Expands `&`, `\0`-`\9`, `\r`, `\n`, `\t`, `\u`, `\U`, `\l`, `\L`, `\e`, `\E`.
pub(crate) fn expand_replacement(rep: &str, m: &Match, text: &[char]) -> String {
    #[derive(Clone, Copy, PartialEq)]
    enum Case {
        None,
        Upper,
        Lower,
    }
    let mut out = String::new();
    let mut one: Option<Case> = None;
    let mut all = Case::None;
    let push = |out: &mut String, s: &str, one: &mut Option<Case>, all: Case| {
        for ch in s.chars() {
            match one.take().unwrap_or(all) {
                Case::Upper => out.extend(ch.to_uppercase()),
                Case::Lower => out.extend(ch.to_lowercase()),
                Case::None => out.push(ch),
            }
        }
    };
    let group = |g: usize| -> String {
        let range = if g == 0 {
            Some((m.start, m.end))
        } else {
            m.groups.get(g).copied().flatten()
        };
        range
            .map(|(s, e)| text[s..e.min(text.len())].iter().collect())
            .unwrap_or_default()
    };
    let mut chars = rep.chars();
    while let Some(c) = chars.next() {
        match c {
            '&' => push(&mut out, &group(0), &mut one, all),
            '\r' => out.push('\n'),
            '\\' => match chars.next() {
                Some(d @ '0'..='9') => push(&mut out, &group(d as usize - '0' as usize), &mut one, all),
                Some('n') => out.push('\0'),
                Some('r') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('u') => one = Some(Case::Upper),
                Some('l') => one = Some(Case::Lower),
                Some('U') => all = Case::Upper,
                Some('L') => all = Case::Lower,
                Some('e' | 'E') => all = Case::None,
                Some(o) => push(&mut out, &o.to_string(), &mut one, all),
                None => out.push('\\'),
            },
            c => push(&mut out, &c.to_string(), &mut one, all),
        }
    }
    out
}
