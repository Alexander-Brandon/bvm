//! Undo tree with a small binary on-disk format.
//!
//! Every node is one undoable step: a list of changes applied in order, plus the
//! cursor before the step. Node 0 is the root (the text as loaded, no changes).
//! Undo walks to the parent; redo walks to the child most recently undone or made,
//! so no branch is ever lost.

use std::io::{self, Read, Write};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Insert { pos: usize, text: String },
    Delete { pos: usize, text: String },
}

impl Change {
    pub fn inverse(&self) -> Change {
        match self {
            Change::Insert { pos, text } => Change::Delete {
                pos: *pos,
                text: text.clone(),
            },
            Change::Delete { pos, text } => Change::Insert {
                pos: *pos,
                text: text.clone(),
            },
        }
    }

    pub fn pos(&self) -> usize {
        match self {
            Change::Insert { pos, .. } | Change::Delete { pos, .. } => *pos,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub parent: Option<usize>,
    /// Child to follow on redo: the newest one, or the one last undone from.
    pub redo_child: Option<usize>,
    pub changes: Vec<Change>,
    pub cursor_before: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoTree {
    pub nodes: Vec<Node>,
    pub current: usize,
}

impl Default for UndoTree {
    fn default() -> Self {
        UndoTree {
            nodes: vec![Node {
                parent: None,
                redo_child: None,
                changes: Vec::new(),
                cursor_before: 0,
            }],
            current: 0,
        }
    }
}

const MAGIC: &[u8; 8] = b"BVMUNDO1";

impl UndoTree {
    /// Records a finished step as a new child of the current node.
    pub fn push(&mut self, changes: Vec<Change>, cursor_before: usize) {
        if changes.is_empty() {
            return;
        }
        let id = self.nodes.len();
        self.nodes.push(Node {
            parent: Some(self.current),
            redo_child: None,
            changes,
            cursor_before,
        });
        self.nodes[self.current].redo_child = Some(id);
        self.current = id;
    }

    /// Steps back one node. Returns the changes to apply (already inverted, in
    /// application order) and where the cursor goes.
    pub fn undo(&mut self) -> Option<(Vec<Change>, usize)> {
        let id = self.current;
        let parent = self.nodes[id].parent?;
        let node = &self.nodes[id];
        let changes = node.changes.iter().rev().map(Change::inverse).collect();
        let cursor = node.cursor_before;
        self.nodes[parent].redo_child = Some(id);
        self.current = parent;
        Some((changes, cursor))
    }

    /// Steps forward along the redo child. Returns the changes and the cursor position.
    pub fn redo(&mut self) -> Option<(Vec<Change>, usize)> {
        let child = self.nodes[self.current].redo_child?;
        self.current = child;
        let node = &self.nodes[child];
        Some((node.changes.clone(), node.cursor_before))
    }

    /// Writes the tree, tagged with a hash of the file contents it belongs to.
    pub fn write_to(&self, content_hash: u64, w: &mut impl Write) -> io::Result<()> {
        w.write_all(MAGIC)?;
        write_u64(w, content_hash)?;
        write_u64(w, self.nodes.len() as u64)?;
        write_u64(w, self.current as u64)?;
        for node in &self.nodes {
            write_opt(w, node.parent)?;
            write_opt(w, node.redo_child)?;
            write_u64(w, node.cursor_before as u64)?;
            write_u64(w, node.changes.len() as u64)?;
            for change in &node.changes {
                let (kind, pos, text) = match change {
                    Change::Insert { pos, text } => (0u8, pos, text),
                    Change::Delete { pos, text } => (1u8, pos, text),
                };
                w.write_all(&[kind])?;
                write_u64(w, *pos as u64)?;
                write_u64(w, text.len() as u64)?;
                w.write_all(text.as_bytes())?;
            }
        }
        Ok(())
    }

    /// Reads a tree. Returns `Ok(None)` when the file belongs to other contents
    /// (the file was changed outside the editor), so the caller starts fresh.
    pub fn read_from(content_hash: u64, r: &mut impl Read) -> io::Result<Option<UndoTree>> {
        let mut magic = [0u8; 8];
        r.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(invalid("not an undo file"));
        }
        if read_u64(r)? != content_hash {
            return Ok(None);
        }
        let count = read_len(r)?;
        let current = read_len(r)?;
        let mut nodes = Vec::with_capacity(count.min(1 << 16));
        for _ in 0..count {
            let parent = read_opt(r)?;
            let redo_child = read_opt(r)?;
            let cursor_before = read_len(r)?;
            let n = read_len(r)?;
            let mut changes = Vec::with_capacity(n.min(1 << 16));
            for _ in 0..n {
                let mut kind = [0u8; 1];
                r.read_exact(&mut kind)?;
                let pos = read_len(r)?;
                let len = read_len(r)?;
                let mut bytes = Vec::new();
                r.by_ref().take(len as u64).read_to_end(&mut bytes)?;
                if bytes.len() != len {
                    return Err(invalid("truncated undo file"));
                }
                let text = String::from_utf8(bytes).map_err(|_| invalid("bad text in undo file"))?;
                changes.push(match kind[0] {
                    0 => Change::Insert { pos, text },
                    1 => Change::Delete { pos, text },
                    _ => return Err(invalid("bad change kind")),
                });
            }
            nodes.push(Node {
                parent,
                redo_child,
                changes,
                cursor_before,
            });
        }
        let in_range = |i: Option<usize>| i.is_none_or(|i| i < count);
        if count == 0 || current >= count || nodes.iter().any(|n| !in_range(n.parent) || !in_range(n.redo_child)) {
            return Err(invalid("corrupt undo tree"));
        }
        Ok(Some(UndoTree { nodes, current }))
    }
}

/// FNV-1a: stable across Rust releases, unlike `DefaultHasher`.
pub fn hash_bytes(bytes: &[u8]) -> u64 {
    extend_hash(0xcbf2_9ce4_8422_2325, bytes)
}

pub(crate) fn extend_hash(mut h: u64, bytes: &[u8]) -> u64 {
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn write_u64(w: &mut impl Write, v: u64) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_opt(w: &mut impl Write, v: Option<usize>) -> io::Result<()> {
    write_u64(w, v.map_or(u64::MAX, |v| v as u64))
}

fn read_u64(r: &mut impl Read) -> io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn read_len(r: &mut impl Read) -> io::Result<usize> {
    usize::try_from(read_u64(r)?).map_err(|_| invalid("value out of range"))
}

fn read_opt(r: &mut impl Read) -> io::Result<Option<usize>> {
    match read_u64(r)? {
        u64::MAX => Ok(None),
        v => usize::try_from(v).map(Some).map_err(|_| invalid("value out of range")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ins(pos: usize, s: &str) -> Change {
        Change::Insert { pos, text: s.into() }
    }

    #[test]
    fn redo_follows_last_undone_branch() {
        let mut t = UndoTree::default();
        t.push(vec![ins(0, "a")], 0); // node 1
        t.undo();
        t.push(vec![ins(0, "b")], 0); // node 2, sibling of 1
        t.undo();
        assert_eq!(t.current, 0);
        let (changes, _) = t.redo().unwrap();
        assert_eq!(changes, vec![ins(0, "b")]);
        assert_eq!(t.current, 2);
    }

    #[test]
    fn undo_inverts_in_reverse_order() {
        let mut t = UndoTree::default();
        t.push(vec![ins(0, "a"), ins(1, "b")], 0);
        let (changes, cursor) = t.undo().unwrap();
        assert_eq!(cursor, 0);
        assert_eq!(
            changes,
            vec![
                Change::Delete {
                    pos: 1,
                    text: "b".into()
                },
                Change::Delete {
                    pos: 0,
                    text: "a".into()
                }
            ]
        );
        assert!(t.undo().is_none());
    }

    #[test]
    fn round_trip_and_hash_mismatch() {
        let mut t = UndoTree::default();
        t.push(
            vec![
                ins(0, "héllo"),
                Change::Delete {
                    pos: 2,
                    text: "l".into(),
                },
            ],
            3,
        );
        t.push(vec![ins(4, "\n")], 4);
        t.undo();
        let mut bytes = Vec::new();
        t.write_to(42, &mut bytes).unwrap();
        let back = UndoTree::read_from(42, &mut bytes.as_slice()).unwrap().unwrap();
        assert_eq!(back, t);
        assert!(UndoTree::read_from(7, &mut bytes.as_slice()).unwrap().is_none());
        assert!(UndoTree::read_from(42, &mut &bytes[..bytes.len() - 1]).is_err());
    }
}
