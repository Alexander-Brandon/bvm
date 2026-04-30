//! `select.grow` and `select.shrink`: selecting the piece of code around the cursor or
//! the selection, a step of the syntax tree at a time, and back.

use std::ops::Range;

use tree_sitter::{Node, Tree};

use crate::editor::{Editor, Mode};
use crate::grammar::VisualKind;
use crate::ops::Region;

/// The selections grown so far. They count only while the last one is still selected.
pub(crate) struct Grown {
    doc: u64,
    version: u64,
    now: (usize, usize),
    before: Vec<(usize, usize)>,
}

impl Editor {
    /// What is selected, from and to; just the cursor's place twice without a selection.
    fn grown_from(&self) -> (usize, usize) {
        let region = match self.mode {
            Mode::Visual(VisualKind::Block) => self.visual_region(VisualKind::Char),
            Mode::Visual(kind) => self.visual_region(kind),
            _ => return self.selection().unwrap_or((self.cursor, self.cursor)),
        };
        match region {
            Region::Lines(a, b) => (self.doc.line_start(a), self.line_end(b)),
            Region::Chars(s, e) => (s, e),
            Region::Block { .. } => (self.cursor, self.cursor),
        }
    }

    pub(crate) fn grow_action(&mut self, name: &str) {
        let from = self.grown_from();
        let mine = |g: &Grown| (g.doc, g.version, g.now) == (self.doc.id, self.doc.version, from);
        let mut grown = self.grown.take().filter(mine).unwrap_or(Grown {
            doc: self.doc.id,
            version: self.doc.version,
            now: from,
            before: Vec::new(),
        });
        let to = if name == "select.grow" {
            match self.syntax_around(from) {
                Ok(Some(to)) => {
                    grown.before.push(from);
                    Some(to)
                }
                Ok(None) => None,
                Err(why) => return self.info(why),
            }
        } else {
            grown.before.pop()
        };
        if let Some(to) = to {
            grown.now = to;
            self.select_piece(to);
        }
        self.grown = Some(grown);
    }

    /// The smallest piece of the syntax tree that has all of `from` and more, without
    /// the white space around it.
    fn syntax_around(&mut self, (from, to): (usize, usize)) -> Result<Option<(usize, usize)>, &'static str> {
        const NONE: &str = "no syntax to go by here: the language needs a grammar (mmte grammar sync)";
        let syntax = self.syntax.as_mut().filter(|s| s.is_for(&self.doc)).ok_or(NONE)?;
        syntax.update(&mut self.doc);
        let bytes = self.doc.text.char_to_byte(from)..self.doc.text.char_to_byte(to);
        let (covers, tree) = syntax.tree_around(&self.doc, bytes.clone()).ok_or(NONE)?;
        let all = 0..self.doc.text.len_bytes();
        // Of a big text only a part is parsed. A piece that may go on past it takes the rest.
        if covers != all {
            let inside = |n: &Node| n.start_byte() > covers.start && n.end_byte() < covers.end && !n.has_error();
            if let Some((n, piece)) = self.piece_around(&tree, bytes.clone(), (from, to)) {
                if inside(&n) {
                    return Ok(Some(piece));
                }
            }
        }
        let syntax = self.syntax.as_mut().ok_or(NONE)?;
        let tree = syntax.whole_tree(&self.doc).ok_or(NONE)?;
        Ok(self.piece_around(&tree, bytes, (from, to)).map(|(_, piece)| piece))
    }

    /// The smallest node of `tree` with all of `from` to `to` (as `bytes`) and more, and
    /// what it covers without the white space around it.
    fn piece_around<'t>(
        &self,
        tree: &'t Tree,
        bytes: Range<usize>,
        (from, to): (usize, usize),
    ) -> Option<(Node<'t>, (usize, usize))> {
        let text = &self.doc.text;
        let mut node = tree.root_node().named_descendant_for_byte_range(bytes.start, bytes.end);
        while let Some(n) = node {
            let len = text.len_bytes();
            let mut s = text.byte_to_char(n.start_byte().min(len));
            let mut e = text.byte_to_char(n.end_byte().min(len));
            while s < e && text.char(s).is_whitespace() {
                s += 1;
            }
            while e > s && text.char(e - 1).is_whitespace() {
                e -= 1;
            }
            if s < e && s <= from && e >= to && (s, e) != (from, to) {
                return Some((n, (s, e)));
            }
            node = n.parent();
        }
        None
    }

    /// Selects from `s` up to `e`, or just goes to `s` when that is nothing.
    fn select_piece(&mut self, (s, e): (usize, usize)) {
        if self.gui() {
            return self.select_range(s, e);
        }
        if s == e {
            self.leave_mode();
            return self.set_cursor(s);
        }
        self.mode = Mode::Visual(VisualKind::Char);
        self.anchor = s;
        self.set_cursor(e - 1);
    }
}
