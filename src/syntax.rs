//! Tree-sitter: loading grammars, keeping each buffer's syntax tree current, and
//! highlighting the visible lines.
//!
//! Grammars are shared libraries in `<config>/grammars/<lang>.so`, with queries in
//! `<config>/queries/<lang>/`; `mmte grammar sync` puts them there. A buffer keeps
//! one tree, updated with each edit and reparsed incrementally; of a big one only the
//! part around the screen is parsed (see [`Windows`]). Highlighting runs
//! the highlight query over the visible byte range only, then does the same for
//! languages injected into that range (code blocks in Markdown, Markdown's inline
//! grammar, macro bodies in Rust).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use ratatui_core::style::Style;
use ropey::Rope;
use tree_sitter::{
    InputEdit, Language, Node, ParseOptions, ParseState, Parser, Point, Query, QueryCursor, QueryPredicateArg,
    StreamingIterator, Tree, TreeCursor,
};

use crate::document::{Document, TextEdit};
use crate::languages::{Language as LangConfig, Languages};
use crate::theme::Theme;

/// Injections inside injections stop here.
const MAX_DEPTH: usize = 3;
/// A first parse that takes longer than this is given up, and the file shows plain.
const PARSE_LIMIT: Duration = Duration::from_secs(2);

/// Text longer than this, in bytes, is parsed in windows.
const WINDOWS_OVER: usize = 256 * 1024;
/// What a window has before and after the lines asked for.
const BEFORE: usize = 16 * 1024;
const AFTER: usize = 48 * 1024;
/// The least from one place to start a window to the next.
const STEP: usize = 8 * 1024;
/// The most text a window takes along of what encloses its start, for each piece.
const MOST_HEADER: usize = 1024;
/// After this much new text the places to start are looked for again.
const MOST_NEW: usize = 256 * 1024;

/// A grammar loaded and ready, with its compiled queries.
pub struct Grammar {
    pub name: String,
    pub language: Language,
    highlights: Option<Query>,
    injections: Option<Query>,
    /// `#lua-match?` and `#not-lua-match?` per pattern: capture, regex, negated.
    lua_match: Vec<Vec<(u32, ::regex::Regex, bool)>>,
    inj_content: Option<u32>,
    inj_language: Option<u32>,
}

/// Where grammars live, and those loaded so far.
pub struct Runtime {
    pub languages: Languages,
    pub grammar_dir: PathBuf,
    pub query_dir: PathBuf,
    loaded: RefCell<HashMap<String, Result<Rc<Grammar>, String>>>,
}

impl Runtime {
    pub fn new(languages: Languages, config_dir: PathBuf) -> Runtime {
        Runtime {
            languages,
            grammar_dir: config_dir.join("grammars"),
            query_dir: config_dir.join("queries"),
            loaded: RefCell::new(HashMap::new()),
        }
    }

    pub fn library_path(&self, name: &str) -> PathBuf {
        self.grammar_dir.join(format!("{name}.so"))
    }

    /// The grammar for a language name or alias. Loads it on first use; an error
    /// (not installed, wrong ABI, bad query) is remembered and returned again.
    pub fn grammar(&self, name: &str) -> Result<Rc<Grammar>, String> {
        let lang = self
            .languages
            .find(name)
            .ok_or_else(|| format!("unknown language {name:?}"))?;
        if let Some(g) = self.loaded.borrow().get(&lang.name) {
            return g.clone();
        }
        let g = self.load(lang).map(Rc::new);
        self.loaded.borrow_mut().insert(lang.name.clone(), g.clone());
        g
    }

    fn load(&self, lang: &LangConfig) -> Result<Grammar, String> {
        let path = self.library_path(&lang.name);
        if !path.exists() {
            return Err(format!("{} grammar not installed (run: mmte grammar sync)", lang.name));
        }
        let language = load_library(&path, &lang.symbol())?;
        let read = |file: &str| std::fs::read_to_string(self.query_dir.join(&lang.name).join(file)).ok();
        Grammar::new(
            &lang.name,
            language,
            read("highlights.scm").as_deref(),
            read("injections.scm").as_deref(),
        )
    }

    /// Adds a grammar already in memory: grammars built into the binary, and tests.
    pub fn add_grammar(
        &self,
        name: &str,
        language: Language,
        highlights: Option<&str>,
        injections: Option<&str>,
    ) -> Result<(), String> {
        let g = Grammar::new(name, language, highlights, injections)?;
        self.loaded.borrow_mut().insert(name.to_string(), Ok(Rc::new(g)));
        Ok(())
    }
}

impl Grammar {
    pub fn new(
        name: &str,
        language: Language,
        highlights: Option<&str>,
        injections: Option<&str>,
    ) -> Result<Grammar, String> {
        let compile = |src: Option<&str>, file: &str| -> Result<Option<Query>, String> {
            src.map(|src| Query::new(&language, src).map_err(|e| format!("{name}/{file}: {e}")))
                .transpose()
        };
        let highlights = compile(highlights, "highlights.scm")?;
        let injections = compile(injections, "injections.scm")?;
        let lua_match = highlights.as_ref().map(lua_predicates).unwrap_or_default();
        let index = |n: &str| injections.as_ref().and_then(|q| q.capture_index_for_name(n));
        Ok(Grammar {
            name: name.to_string(),
            inj_content: index("injection.content"),
            inj_language: index("injection.language"),
            language,
            highlights,
            injections,
            lua_match,
        })
    }
}

/// Loads a grammar library and checks its ABI before tree-sitter touches it.
pub fn load_library(path: &std::path::Path, symbol: &str) -> Result<Language, String> {
    // SAFETY: the library is a tree-sitter grammar built by `mmte grammar sync`, and the
    // symbol is its entry point, a C function taking nothing and returning a pointer.
    // Grammars are never unloaded: trees and queries point into the library's data.
    let language = unsafe {
        let lib = libloading::Library::new(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let lib: &'static libloading::Library = Box::leak(Box::new(lib));
        let f: libloading::Symbol<unsafe extern "C" fn() -> *const ()> = lib
            .get(symbol.as_bytes())
            .map_err(|e| format!("{}: no {symbol}: {e}", path.display()))?;
        Language::new(tree_sitter_language::LanguageFn::from_raw(*f))
    };
    let abi = language.abi_version();
    let ok = tree_sitter::MIN_COMPATIBLE_LANGUAGE_VERSION..=tree_sitter::LANGUAGE_VERSION;
    if !ok.contains(&abi) {
        return Err(format!(
            "{}: grammar ABI {abi}, but this build reads {} to {} (reinstall it with mmte grammar sync)",
            path.display(),
            ok.start(),
            ok.end()
        ));
    }
    Ok(language)
}

/// Collects `#lua-match?` predicates, which tree-sitter leaves to the caller.
fn lua_predicates(q: &Query) -> Vec<Vec<(u32, ::regex::Regex, bool)>> {
    (0..q.pattern_count())
        .map(|i| {
            q.general_predicates(i)
                .iter()
                .filter_map(|p| {
                    let negated = match &*p.operator {
                        "lua-match?" => false,
                        "not-lua-match?" => true,
                        _ => return None,
                    };
                    match (&p.args[..], &p.args.get(1)) {
                        ([QueryPredicateArg::Capture(c), QueryPredicateArg::String(pat)], _) => {
                            ::regex::Regex::new(&lua_to_regex(pat)).ok().map(|r| (*c, r, negated))
                        }
                        _ => None,
                    }
                })
                .collect()
        })
        .collect()
}

/// Translates a Lua pattern to a regex: `%a`-style classes, `%x` escapes, `-` as a
/// lazy `*`, and regex metacharacters that Lua reads as literals.
pub fn lua_to_regex(pat: &str) -> String {
    let class = |c: char| -> Option<&'static str> {
        Some(match c {
            'a' => "A-Za-z",
            'd' => "0-9",
            'l' => "a-z",
            'u' => "A-Z",
            'w' => "A-Za-z0-9",
            'x' => "0-9A-Fa-f",
            's' => r"\s",
            'p' => r"!-/:-@\[-`{-~",
            'c' => r"\x00-\x1f\x7f",
            _ => return None,
        })
    };
    let lit = |c: char| ::regex::escape(c.encode_utf8(&mut [0; 4]));
    let mut out = String::new();
    let mut chars = pat.chars().peekable();
    let mut in_set = false;
    // Whether the last thing written can take a quantifier.
    let mut item = false;
    while let Some(c) = chars.next() {
        if in_set {
            match c {
                ']' => {
                    out.push(']');
                    in_set = false;
                    item = true;
                }
                '%' => match chars.next() {
                    Some(n) => match class(n) {
                        Some(cls) => out.push_str(cls),
                        None => out.push_str(&lit(n)),
                    },
                    None => break,
                },
                '\\' | '[' | '&' | '~' => out.push_str(&lit(c)),
                _ => out.push(c),
            }
            continue;
        }
        match c {
            '%' => {
                let Some(n) = chars.next() else { break };
                match class(n.to_ascii_lowercase()) {
                    Some(cls) if n.is_ascii_uppercase() => out.push_str(&format!("[^{cls}]")),
                    Some(cls) => out.push_str(&format!("[{cls}]")),
                    None => out.push_str(&lit(n)),
                }
                item = true;
            }
            '[' => {
                in_set = true;
                out.push('[');
                if chars.peek() == Some(&'^') {
                    out.push(chars.next().unwrap());
                }
                if chars.peek() == Some(&']') {
                    chars.next();
                    out.push_str(r"\]");
                }
            }
            '-' if item => {
                out.push_str("*?");
                item = false;
            }
            '*' | '+' | '?' if item => {
                out.push(c);
                item = false;
            }
            '^' if out.is_empty() => out.push(c),
            '$' if chars.peek().is_none() => out.push(c),
            '(' => {
                out.push(c);
                item = false;
            }
            ')' => {
                out.push(c);
                item = true;
            }
            '.' => {
                out.push(c);
                item = true;
            }
            _ => {
                out.push_str(&lit(c));
                item = true;
            }
        }
    }
    out
}

/// Text of the rope, as tree-sitter reads it.
fn chunk_at(rope: &Rope, byte: usize) -> &[u8] {
    if byte >= rope.len_bytes() {
        return &[];
    }
    let (chunk, start, _, _) = rope.chunk_at_byte(byte);
    &chunk.as_bytes()[byte - start..]
}

fn node_text(rope: &Rope, node: Node) -> String {
    let r = node.byte_range();
    let end = r.end.min(rope.len_bytes());
    rope.byte_slice(r.start.min(end)..end).to_string()
}

/// Styles for the visible lines: one per char.
pub struct Highlights {
    pub first_line: usize,
    pub lines: Vec<Vec<Style>>,
}

impl Highlights {
    pub fn get(&self, line: usize, col: usize) -> Style {
        line.checked_sub(self.first_line)
            .and_then(|l| self.lines.get(l))
            .and_then(|l| l.get(col))
            .copied()
            .unwrap_or_default()
    }
}

/// The start of a piece of code that a window is inside of, such as `impl X {` or `[`,
/// in bytes. `outer` is the one around it.
#[derive(Debug)]
struct Header {
    range: Range<usize>,
    outer: Option<usize>,
}

/// A place where a window can start: not inside a string, a comment or the like.
#[derive(Debug)]
struct Start {
    at: usize,
    header: Option<usize>,
}

/// The syntax of a big text, parsed around the lines asked for only.
///
/// One parse of the whole text finds places to start from, which then move with the
/// edits. A window is parsed together with the headers around its start, so that what is
/// in it means the same as in the whole text.
struct Windows {
    starts: Vec<Start>,
    headers: Vec<Header>,
    /// Those parsed of this version, and what they cover.
    trees: Vec<(Range<usize>, Tree)>,
    /// The whole text's, when something asked for it.
    whole: Option<Tree>,
    /// Bytes put in since the places to start were found.
    new_text: usize,
}

impl Windows {
    fn new(tree: &Tree) -> Windows {
        let mut w = Windows {
            starts: Vec::new(),
            headers: Vec::new(),
            trees: Vec::new(),
            whole: None,
            new_text: 0,
        };
        w.find_starts(&mut tree.walk(), None, 0);
        w
    }

    /// Adds the places to start among the children of the node at `cursor`, and inside
    /// those that are big themselves.
    fn find_starts(&mut self, cursor: &mut TreeCursor, outer: Option<usize>, depth: usize) {
        let from = cursor.node().start_byte();
        if depth > 100 || !cursor.goto_first_child() {
            return;
        }
        // Where the first of each kind is: what comes before it is the header. When that is
        // long, only the signs at the very start are.
        let mut first_of: HashMap<u16, usize> = HashMap::new();
        let mut signs_end = Some(from);
        let mut signs = from;
        loop {
            let node = cursor.node();
            let at = node.start_byte();
            if node.is_named() {
                signs_end = None;
            } else if signs_end.is_some() {
                signs = node.end_byte();
            }
            let first = *first_of.entry(node.kind_id()).or_insert(at);
            let far = at >= self.starts.last().map_or(0, |s| s.at) + STEP;
            let big = node.end_byte() - at >= STEP;
            if node.is_named() && (far || big) {
                let end = if first - from <= MOST_HEADER { first } else { signs };
                let header = self.header(from..end, outer);
                if far {
                    self.starts.push(Start { at, header });
                }
                if big {
                    self.find_starts(cursor, header, depth + 1);
                }
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
        cursor.goto_parent();
    }

    fn header(&mut self, range: Range<usize>, outer: Option<usize>) -> Option<usize> {
        if range.is_empty() {
            return outer;
        }
        let same = |h: &Header| h.range == range && h.outer == outer;
        if !self.headers.last().is_some_and(same) {
            self.headers.push(Header { range, outer });
        }
        Some(self.headers.len() - 1)
    }

    /// Moves everything with an edit.
    fn edit(&mut self, e: &TextEdit) {
        let (from, old, new) = (e.start_byte, e.old_end_byte, e.new_end_byte);
        self.new_text += new - from;
        // What was put in right before a start is parsed with it. One that text was taken
        // out before may be in the middle of something now.
        let i = self.starts.partition_point(|s| s.at <= from);
        let gone = self.starts[i..].partition_point(|s| s.at <= old && old > from);
        self.starts.drain(i..i + gone);
        for s in &mut self.starts[i..] {
            s.at = s.at - old + new;
        }
        for h in &mut self.headers {
            let start = match h.range.start {
                s if s >= old => s - old + new,
                s if s > from => new,
                s => s,
            };
            let end = match h.range.end {
                n if n > old || (n == old && old > from) => n - old + new,
                n if n > from => from,
                n => n,
            };
            h.range = start..end.max(start);
        }
    }

    /// The tree of a window that has all of `range`, and what the window covers.
    fn around(&mut self, range: Range<usize>, rope: &Rope, parser: &mut Parser) -> Option<(Range<usize>, Tree)> {
        let has = |w: &Range<usize>| w.start <= range.start && w.end >= range.end;
        if let Some(found) = self.trees.iter().find(|(w, _)| has(w)) {
            return Some(found.clone());
        }
        let before = |at: usize| self.starts[..self.starts.partition_point(|s| s.at <= at)].last();
        let at = |s: Option<&Start>| s.map_or(0, |s| s.at);
        let mut start = before(range.start.saturating_sub(BEFORE));
        if range.start - at(start) > 4 * BEFORE {
            start = before(range.start);
        }
        // Up to where another could start, so that as little as can be is cut in two.
        let end = (range.end + AFTER).min(rope.len_bytes());
        let next = self.starts.get(self.starts.partition_point(|s| s.at < end));
        let end = match next.filter(|s| s.at < end + AFTER) {
            Some(s) => s.at,
            None => rope.char_to_byte(rope.byte_to_char(end)),
        };
        let covers = at(start)..end;
        let mut parts = vec![covers.clone()];
        let mut header = start.and_then(|s| s.header);
        while let Some(h) = header.map(|h| &self.headers[h]) {
            let end = h.range.end.min(parts.last()?.start);
            if h.range.start < end {
                parts.push(h.range.start..end);
            }
            header = h.outer;
        }
        let point = |byte: usize| {
            let line = rope.byte_to_line(byte);
            Point::new(line, byte - rope.line_to_byte(line))
        };
        let parts: Vec<tree_sitter::Range> = parts
            .into_iter()
            .rev()
            .map(|r| tree_sitter::Range {
                start_byte: r.start,
                end_byte: r.end,
                start_point: point(r.start),
                end_point: point(r.end),
            })
            .collect();
        parser.set_included_ranges(&parts).ok()?;
        let tree = parse(parser, rope, None);
        _ = parser.set_included_ranges(&[]);
        if self.trees.len() >= 8 {
            self.trees.remove(0);
        }
        self.trees.push((covers, tree?));
        self.trees.last().cloned()
    }
}

/// Parses all of `rope`, or the parts the parser is set to; `None` when it takes too long.
fn parse(parser: &mut Parser, rope: &Rope, old: Option<&Tree>) -> Option<Tree> {
    let started = Instant::now();
    let mut give_up = |_: &ParseState| {
        if started.elapsed() > PARSE_LIMIT {
            std::ops::ControlFlow::Break(())
        } else {
            std::ops::ControlFlow::Continue(())
        }
    };
    let options = ParseOptions::new().progress_callback(&mut give_up);
    let tree = parser.parse_with_options(&mut |byte, _| chunk_at(rope, byte), old, Some(options));
    if tree.is_none() {
        parser.reset();
    }
    tree
}

/// A buffer's syntax tree and what was last drawn from it.
pub struct Syntax {
    pub grammar: Rc<Grammar>,
    parser: Parser,
    /// The whole text's, unless there are `windows`.
    tree: Option<Tree>,
    windows: Option<Windows>,
    windows_over: usize,
    doc_id: u64,
    version: u64,
    /// Trees of injected ranges, valid for one document version.
    injected: HashMap<(String, usize, usize), Tree>,
    /// The latest, oldest first: each window on the document draws its own lines.
    cache: Vec<(u64, usize, usize, u64, Rc<Highlights>)>,
    /// Set when the first parse ran too long: the buffer stays plain.
    pub gave_up: bool,
}

impl Syntax {
    pub fn new(grammar: Rc<Grammar>, doc: &mut Document) -> Result<Syntax, String> {
        Syntax::with_windows_over(WINDOWS_OVER, grammar, doc)
    }

    /// Parsed in windows when the text is longer than `bytes`.
    pub fn with_windows_over(bytes: usize, grammar: Rc<Grammar>, doc: &mut Document) -> Result<Syntax, String> {
        let mut parser = Parser::new();
        parser.set_language(&grammar.language).map_err(|e| e.to_string())?;
        doc.track_edits = true;
        doc.take_edits();
        let mut s = Syntax {
            grammar,
            parser,
            tree: None,
            windows: None,
            windows_over: bytes,
            doc_id: doc.id,
            version: u64::MAX,
            injected: HashMap::new(),
            cache: Vec::new(),
            gave_up: false,
        };
        s.update(doc);
        Ok(s)
    }

    pub fn is_for(&self, doc: &Document) -> bool {
        self.doc_id == doc.id
    }

    /// Brings the tree up to date with the document's edits.
    pub fn update(&mut self, doc: &mut Document) {
        if self.version == doc.version || self.gave_up {
            doc.take_edits();
            return;
        }
        let edits = doc.take_edits();
        if let Some(tree) = &mut self.tree {
            for e in &edits {
                tree.edit(&InputEdit {
                    start_byte: e.start_byte,
                    old_end_byte: e.old_end_byte,
                    new_end_byte: e.new_end_byte,
                    start_position: Point::new(e.start.0, e.start.1),
                    old_end_position: Point::new(e.old_end.0, e.old_end.1),
                    new_end_position: Point::new(e.new_end.0, e.new_end.1),
                });
            }
        }
        if let Some(w) = &mut self.windows {
            edits.iter().for_each(|e| w.edit(e));
            w.trees.clear();
            w.whole = None;
            if w.new_text > MOST_NEW {
                w.new_text = 0;
                if let Some(tree) = parse(&mut self.parser, &doc.text, None) {
                    *w = Windows::new(&tree);
                }
            }
        } else {
            self.tree = parse(&mut self.parser, &doc.text, self.tree.as_ref());
            self.gave_up = self.tree.is_none();
            if doc.text.len_bytes() > self.windows_over {
                self.windows = self.tree.take().map(|t| Windows::new(&t));
            }
        }
        self.version = doc.version;
        self.injected.clear();
        self.cache.clear();
    }

    /// The whole text's tree, as of the last [`Syntax::update`]. In a big text that means
    /// parsing all of it, once for each version.
    pub fn whole_tree(&mut self, doc: &Document) -> Option<Tree> {
        match &mut self.windows {
            Some(w) => {
                if w.whole.is_none() {
                    w.whole = parse(&mut self.parser, &doc.text, None);
                }
                w.whole.clone()
            }
            None => self.tree.clone(),
        }
    }

    /// A tree with all of `range` in it, and the part of the text that it covers. Nodes at
    /// the edges of that part may not be whole.
    pub fn tree_around(&mut self, doc: &Document, range: Range<usize>) -> Option<(Range<usize>, Tree)> {
        match &mut self.windows {
            _ if self.gave_up => None,
            Some(w) => {
                let found = w.around(range, &doc.text, &mut self.parser);
                self.gave_up = found.is_none();
                found
            }
            None => Some((0..doc.text.len_bytes(), self.tree.clone()?)),
        }
    }

    /// Styles for lines `first..first + count`. Cached until the text, view or theme changes.
    pub fn highlights(
        &mut self,
        doc: &mut Document,
        first: usize,
        count: usize,
        rt: &Runtime,
        theme: &Theme,
        theme_gen: u64,
    ) -> Option<Rc<Highlights>> {
        self.update(doc);
        self.cache
            .retain(|(v, _, _, g, _)| (*v, *g) == (doc.version, theme_gen));
        if let Some((.., h)) = self.cache.iter().find(|(_, f, c, _, _)| (*f, *c) == (first, count)) {
            return Some(h.clone());
        }
        let rope = &doc.text;
        let last = (first + count).min(rope.len_lines());
        if first >= last {
            return None;
        }
        let range = rope.line_to_byte(first)..rope.line_to_byte(last);
        let (_, tree) = self.tree_around(doc, range.clone())?;
        let mut spans = Vec::new();
        let mut parser = Parser::new();
        let mut layer = Layer {
            rope,
            rt,
            theme,
            spans: &mut spans,
            parser: &mut parser,
            injected: &mut self.injected,
            styles: HashMap::new(),
        };
        layer.run(&self.grammar, &tree, range.clone(), 0);

        // Paint outer nodes first, inner over them, injected layers last. For one
        // node, the last matching pattern wins outright, as in tree-sitter's own
        // highlighter (tree-sitter-highlight 0.26, highlight.rs).
        spans.sort_by_key(|s| (s.depth, s.start, std::cmp::Reverse(s.end), s.pattern));
        let mut kept: Vec<Span> = Vec::with_capacity(spans.len());
        for s in spans {
            match kept.last_mut() {
                Some(k) if (k.depth, k.start, k.end) == (s.depth, s.start, s.end) => *k = s,
                _ => kept.push(s),
            }
        }
        let spans = kept;
        let line_start: Vec<usize> = (first..=last).map(|l| rope.line_to_char(l)).collect();
        let mut lines: Vec<Vec<Style>> = (first..last)
            .map(|l| vec![Style::default(); rope.line(l).len_chars()])
            .collect();
        for s in &spans {
            let (a, b) = (s.start.max(range.start), s.end.min(range.end));
            if a >= b {
                continue;
            }
            let (ca, cb) = (rope.byte_to_char(a), rope.byte_to_char(b));
            let mut l = rope.char_to_line(ca).max(first);
            while l < last && line_start[l - first] < cb {
                let row = &mut lines[l - first];
                let from = ca.saturating_sub(line_start[l - first]);
                let to = (cb - line_start[l - first]).min(row.len());
                for st in &mut row[from.min(to)..to] {
                    *st = match s.style {
                        Paint::Style(p) => st.patch(p),
                        Paint::Reset => Style::default(),
                    };
                }
                l += 1;
            }
        }
        let h = Rc::new(Highlights {
            first_line: first,
            lines,
        });
        if self.cache.len() >= 16 {
            self.cache.remove(0);
        }
        self.cache.push((doc.version, first, count, theme_gen, h.clone()));
        Some(h)
    }
}

struct Span {
    start: usize,
    end: usize,
    depth: usize,
    pattern: usize,
    style: Paint,
}

/// What a capture does to the text it covers.
#[derive(Clone, Copy)]
enum Paint {
    Style(Style),
    /// `@none`: clear what outer captures set (code block contents in Markdown).
    Reset,
}

/// Highlighting state shared by a layer and the layers injected into it.
struct Layer<'a> {
    rope: &'a Rope,
    rt: &'a Runtime,
    theme: &'a Theme,
    spans: &'a mut Vec<Span>,
    parser: &'a mut Parser,
    injected: &'a mut HashMap<(String, usize, usize), Tree>,
    /// Paint per capture, per grammar; `None` for captures the theme leaves alone.
    styles: HashMap<String, Vec<Option<Paint>>>,
}

impl Layer<'_> {
    fn run(&mut self, g: &Grammar, tree: &Tree, range: std::ops::Range<usize>, depth: usize) {
        let rope = self.rope;
        let text = |node: Node| {
            let r = node.byte_range();
            let end = r.end.min(rope.len_bytes());
            rope.byte_slice(r.start.min(end)..end).chunks().map(str::as_bytes)
        };
        if let Some(q) = &g.highlights {
            let styles = self
                .styles
                .entry(g.name.clone())
                .or_insert_with(|| {
                    q.capture_names()
                        .iter()
                        .map(|n| match *n {
                            "none" => Some(Paint::Reset),
                            n if n.starts_with('_') => None,
                            n => self.theme.syntax(n).map(Paint::Style),
                        })
                        .collect()
                })
                .clone();
            let mut cursor = QueryCursor::new();
            cursor.set_byte_range(range.clone());
            let mut matches = cursor.matches(q, tree.root_node(), text);
            while let Some(m) = matches.next() {
                let checks = &g.lua_match[m.pattern_index];
                let passes = checks.iter().all(|(cap, re, negated)| {
                    m.captures
                        .iter()
                        .filter(|c| c.index == *cap)
                        .all(|c| re.is_match(&node_text(rope, c.node)) != *negated)
                });
                if !passes {
                    continue;
                }
                for c in m.captures {
                    if let Some(style) = styles[c.index as usize] {
                        self.spans.push(Span {
                            start: c.node.start_byte(),
                            end: c.node.end_byte(),
                            depth,
                            pattern: m.pattern_index,
                            style,
                        });
                    }
                }
            }
        }
        if depth >= MAX_DEPTH {
            return;
        }
        let (Some(q), Some(content)) = (&g.injections, g.inj_content) else {
            return;
        };
        // Collect first: parsing an injection needs the parser this loop would hold.
        let mut found: Vec<(String, tree_sitter::Range)> = Vec::new();
        let mut cursor = QueryCursor::new();
        cursor.set_byte_range(range.clone());
        let mut matches = cursor.matches(q, tree.root_node(), text);
        while let Some(m) = matches.next() {
            let from_capture = g
                .inj_language
                .and_then(|i| m.captures.iter().find(|c| c.index == i))
                .map(|c| node_text(rope, c.node));
            let from_property = q
                .property_settings(m.pattern_index)
                .iter()
                .find(|p| &*p.key == "injection.language")
                .and_then(|p| p.value.as_deref().map(str::to_string));
            let Some(lang) = from_capture.or(from_property) else {
                continue;
            };
            for c in m.captures.iter().filter(|c| c.index == content) {
                found.push((lang.clone(), c.node.range()));
            }
        }
        for (lang, r) in found {
            let Ok(sub) = self.rt.grammar(&lang) else { continue };
            let key = (sub.name.clone(), r.start_byte, r.end_byte);
            let sub_tree = match self.injected.get(&key) {
                Some(t) => t.clone(),
                None => {
                    if self.parser.set_language(&sub.language).is_err()
                        || self.parser.set_included_ranges(&[r]).is_err()
                    {
                        continue;
                    }
                    let parsed = self
                        .parser
                        .parse_with_options(&mut |b, _| chunk_at(rope, b), None, None);
                    self.parser.reset();
                    let Some(t) = parsed else { continue };
                    self.injected.insert(key, t.clone());
                    t
                }
            };
            let inner = range.start.max(r.start_byte)..range.end.min(r.end_byte);
            if inner.start < inner.end {
                self.run(&sub, &sub_tree, inner, depth + 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lua_patterns() {
        let re = |p: &str| ::regex::Regex::new(&lua_to_regex(p)).unwrap();
        assert!(re("^[A-Z_][a-zA-Z0-9_]*").is_match("Foo_1"));
        assert!(!re("^[A-Z_][a-zA-Z0-9_]*").is_match("foo"));
        assert!(re("^[A-Z][A-Z_0-9]+$").is_match("MAX_LEN"));
        assert!(!re("^[A-Z][A-Z_0-9]+$").is_match("Max"));
        assert!(re("^//!").is_match("//! doc"));
        assert!(re("^%u%w+$").is_match("Abc1"));
        assert!(re("^[%w_]+$").is_match("a_b"));
        assert!(re("^a.-b$").is_match("axxb"));
        assert!(re("^%.%%$").is_match(".%"));
        assert!(re("^{x}$").is_match("{x}"));
    }
}
