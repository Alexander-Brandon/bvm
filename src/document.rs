//! A file's text and history: a rope, its undo tree, and how it maps to disk.
//!
//! The rope never holds the file's final newline, nor the `\r`s of a file that
//! ends every line with CRLF: both are remembered as flags and restored on save.
//! That keeps line math simple everywhere else. A file that mixes line endings
//! keeps each `\r` as text, so saving changes no line that wasn't edited.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, BufWriter, Read, Seek, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use ropey::Rope;

use crate::decorations::Decorations;
use crate::undo::{Change, UndoTree, hash_bytes};

/// One change to the text in bytes and (row, byte column) points, the form
/// tree-sitter needs to update a syntax tree without reparsing everything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextEdit {
    pub start_byte: usize,
    pub old_end_byte: usize,
    pub new_end_byte: usize,
    pub start: (usize, usize),
    pub old_end: (usize, usize),
    pub new_end: (usize, usize),
}

/// How a language server counts columns: UTF-8 bytes or UTF-16 code units (LSP 3.17).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PosEncoding {
    Utf8,
    Utf16,
}

/// One change in the form `textDocument/didChange` sends: a range of the text
/// as it was just before the change, in (line, column) of the server's encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspChange {
    pub start: (usize, usize),
    pub end: (usize, usize),
    pub text: String,
}

/// A problem a language server reported, as char positions that move with edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub start: usize,
    pub end: usize,
    /// 1 error, 2 warning, 3 information, 4 hint (the LSP's numbers).
    pub severity: u8,
    pub message: String,
    pub source: Option<String>,
    pub code: Option<String>,
}

impl Diagnostic {
    /// The text to underline. An error that is a point ("something is missing
    /// here") takes the word it follows, or else the one char after it.
    pub fn shown(&self, doc: &Document) -> (usize, usize) {
        if self.end > self.start {
            return (self.start, self.end);
        }
        let word = |p: usize| doc.char_at(p).is_some_and(|c| c.is_alphanumeric() || c == '_');
        let mut from = self.start;
        while from > 0 && word(from - 1) {
            from -= 1;
        }
        if from < self.start {
            (from, self.start)
        } else {
            (self.start, self.start + 1)
        }
    }
}

/// The positions that are one cursor's own (see [`crate::cursors`]): the cursor, the
/// other end of its selection, where its typing started, the ends of its last Visual
/// selection, and the start of a line that has only auto-indent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Places {
    pub at: [usize; 6],
    /// Text put in right here goes before it.
    pub after: bool,
}

impl Places {
    pub fn all(at: usize) -> Places {
        Places {
            at: [at; 6],
            after: true,
        }
    }
}

/// While a key runs for each cursor, all of its changes are one undo step.
#[derive(Debug)]
pub struct Together {
    /// Changes there were before the key, and before the cursor it runs for now.
    start: usize,
    own: usize,
    /// The main cursor, which an undo step goes back to.
    cursor: usize,
    /// The cursor it runs for ended the step after changing something.
    pub ended: bool,
}

impl Together {
    pub fn new(start: usize, cursor: usize) -> Together {
        Together {
            start,
            own: start,
            cursor,
            ended: false,
        }
    }

    /// The key runs for the next cursor.
    pub fn next(&mut self, changes: usize) {
        self.own = changes;
        self.ended = false;
    }
}

/// What [`Document::rollback`] returns to.
#[derive(Debug, Clone)]
pub struct Checkpoint {
    pending: usize,
    pending_cursor: Option<usize>,
    lsp_changes: usize,
    marks: HashMap<char, usize>,
    places: HashMap<u32, (usize, usize)>,
    diagnostics: Vec<Diagnostic>,
    decorations: BTreeMap<usize, Decorations>,
}

/// What [`Document::save`] wrote.
#[derive(Debug)]
pub struct Saved {
    pub lines: usize,
    pub bytes: usize,
    /// Why the undo history couldn't be kept. The file itself is written.
    pub undo_error: Option<io::Error>,
}

/// Marks the undo file of a text that has a `\r` at the end of every line: opened with
/// line ends that were not all the same, and then without the ones that differed.
const KEEPS_CR: u64 = 0x5bd1_e995_9d1b_54a5;

/// Whether every line break in `text` is CRLF, and there is one. Not when there are
/// more `\r`s before one: taking off a single one couldn't be told from none.
pub(crate) fn is_crlf(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut found = false;
    for i in memchr::memchr_iter(b'\n', bytes) {
        if i == 0 || bytes[i - 1] != b'\r' || (i >= 2 && bytes[i - 2] == b'\r') {
            return false;
        }
        found = true;
    }
    found
}

/// Files up to this size are hashed when read and written, so that one whose permissions
/// were changed needn't count as changed.
const HASHED: usize = 8 * 1024 * 1024;

fn content_hash(bytes: &[u8]) -> Option<u64> {
    (bytes.len() <= HASHED).then(|| hash_bytes(bytes))
}

/// What [`stream_text`] wrote.
struct Streamed {
    bytes: usize,
    /// What the undo history is kept for.
    history: u64,
    /// The hash of the bytes, as [`content_hash`] has it.
    hash: Option<u64>,
}

/// Preserve CRs already present before a newline, including across rope chunks.
/// The undo fingerprint covers exactly the bytes sent to disk.
fn stream_text<'a>(
    out: &mut impl Write,
    chunks: impl Iterator<Item = &'a str>,
    crlf: bool,
    history: bool,
) -> io::Result<Streamed> {
    let (mut bytes, mut hash) = (0, hash_bytes(&[]));
    let mut emit = |data: &[u8]| -> io::Result<()> {
        out.write_all(data)?;
        bytes += data.len();
        if history {
            hash = crate::undo::extend_hash(hash, data);
        }
        Ok(())
    };
    let mut all_crlf = true;
    let mut found = false;
    let mut kept_cr = false;
    let mut tail = [0u8; 2];
    for chunk in chunks {
        let data = chunk.as_bytes();
        let mut start = 0;
        if crlf || (history && all_crlf) {
            for i in memchr::memchr_iter(b'\n', data) {
                let prev = if i == 0 { tail[1] } else { data[i - 1] };
                let before = if i < 2 { tail[i] } else { data[i - 2] };
                found = true;
                all_crlf &= prev == b'\r' && before != b'\r';
                kept_cr |= prev == b'\r';
                if crlf && prev != b'\r' {
                    emit(&data[start..i])?;
                    emit(b"\r\n")?;
                    start = i + 1;
                } else if !crlf && !all_crlf {
                    break;
                }
            }
            match data {
                [] => (),
                [last] => tail = [tail[1], *last],
                [.., a, b] => tail = [*a, *b],
            }
        }
        emit(&data[start..])?;
    }
    let disk = (history && bytes <= HASHED).then_some(hash);
    if !crlf && found && all_crlf {
        hash ^= KEEPS_CR;
    } else if crlf && kept_cr {
        // The history includes CRs that won't be present on reload.
        hash = !hash;
    }
    Ok(Streamed {
        bytes,
        history: hash,
        hash: disk,
    })
}

/// The filename is only an index. Verify the original path, including
/// non-UTF-8 bytes, before using or replacing any history. Older names
/// flattened both a slash and a literal percent to the same byte.
fn undo_name(abs: &Path) -> String {
    format!("v2-{:016x}", hash_bytes(abs.as_os_str().as_bytes()))
}

fn read_identity(reader: &mut impl Read) -> io::Result<(PathBuf, bool)> {
    let mut header = [0; 3];
    reader.read_exact(&mut header)?;
    let len = u16::from_le_bytes([header[0], header[1]]);
    if header[2] > 1 || len == 0 {
        return Err(io::Error::other("invalid undo header"));
    }
    let mut bytes = vec![0; usize::from(len)];
    reader.read_exact(&mut bytes)?;
    Ok((std::ffi::OsString::from_vec(bytes).into(), header[2] == 1))
}

fn store_history(
    dir: &Path,
    abs: &Path,
    newline: bool,
    write: impl FnOnce(&mut BufWriter<&mut fs::File>) -> io::Result<()>,
) -> io::Result<()> {
    let file = dir.join(undo_name(abs));
    let exclusive = match fs::File::open(&file) {
        Ok(mut old) => {
            if read_identity(&mut old)?.0 != abs {
                return Err(io::Error::other("undo history belongs to a different path"));
            }
            false
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
        Err(e) => return Err(e),
    };
    let name = abs.as_os_str().as_bytes();
    let len = u16::try_from(name.len()).map_err(|_| io::Error::other("undo path too long"))?;
    crate::fsutil::write_private(&file, exclusive, |file| {
        let mut w = BufWriter::new(file);
        w.write_all(&len.to_le_bytes())?;
        w.write_all(&[u8::from(newline)])?;
        w.write_all(name)?;
        write(&mut w)?;
        w.flush()
    })
}

/// A rename changes the path in the undo header as well as its index.
/// Leave the source intact if the new history cannot be published.
pub(crate) fn move_undo(dir: &Path, old: &Path, new: &Path) {
    if old == new {
        return;
    }
    let move_one = |file: PathBuf| -> io::Result<()> {
        let mut reader = io::BufReader::new(fs::File::open(&file)?);
        let (from, newline) = read_identity(&mut reader)?;
        let Ok(rest) = from.strip_prefix(old) else {
            return Ok(());
        };
        if file != dir.join(undo_name(&from)) {
            return Ok(());
        }
        let to = if rest.as_os_str().is_empty() {
            new.to_owned()
        } else {
            new.join(rest)
        };
        store_history(dir, &to, newline, |writer| io::copy(&mut reader, writer).map(drop))?;
        if reader.get_ref().metadata().ok().as_ref().is_some_and(|m| {
            use std::os::unix::fs::MetadataExt;
            fs::symlink_metadata(&file).is_ok_and(|current| (m.dev(), m.ino()) == (current.dev(), current.ino()))
        }) {
            fs::remove_file(file)?;
        }
        Ok(())
    };
    if new.is_dir() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.file_name().as_bytes().starts_with(b"v2-") && entry.file_type().is_ok_and(|t| t.is_file()) {
                let _ = move_one(entry.path());
            }
        }
    } else {
        let _ = move_one(dir.join(undo_name(old)));
    }
}

static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub struct Document {
    pub text: Rope,
    pub path: Option<PathBuf>,
    pub undo: UndoTree,
    /// Undo node whose text matches the file on disk.
    saved_node: Option<usize>,
    /// Changes of the step being built, not yet in the tree.
    pending: Vec<Change>,
    pending_cursor: Option<usize>,
    crlf: bool,
    final_newline: bool,
    undo_dir: Option<PathBuf>,
    /// The file on disk when last read or written, to notice another
    /// program changing it.
    disk: Option<crate::fsutil::Stamp>,
    /// The hash of its bytes then, if they weren't too many.
    disk_hash: Option<u64>,
    /// A change on disk last seen by [`Document::disk_change`], and whether it
    /// was reported.
    disk_seen: Option<(crate::fsutil::Stamp, bool)>,
    /// Marks `a`-`z` and the special ones (`[ ] < > . ^`), as char positions that
    /// move with edits.
    pub marks: HashMap<char, usize>,
    /// Different for every document opened, so caches can tell a reload from an edit.
    pub id: u64,
    /// Goes up with every change to the text.
    pub version: u64,
    /// Edits since the last [`Document::take_edits`], kept only while `track_edits` is on.
    edits: Vec<TextEdit>,
    pub track_edits: bool,
    /// Set while a language server has the file open: changes are logged for it.
    pub lsp_encoding: Option<PosEncoding>,
    lsp_changes: Vec<LspChange>,
    /// The cursor and first line of each window showing this without having the
    /// cursor (see [`crate::windows`]), by window, kept in step with edits.
    pub places: HashMap<u32, (usize, usize)>,
    /// From the language server, kept in step with edits like marks.
    pub diagnostics: Vec<Diagnostic>,
    /// What each plugin draws over the text, by plugin index, kept in step
    /// with edits like diagnostics.
    pub decorations: BTreeMap<usize, Decorations>,
    /// While above zero, [`Document::commit`] waits: a command made of other
    /// commands (`:g`, `:norm`) is one undo step.
    pub hold: usize,
    /// Positions that move with edits like marks, but become `None` when the
    /// text around them is deleted: the lines `:g` still has to visit.
    pub tracked: Vec<Option<usize>>,
    /// The other cursors' places, kept in step with edits.
    pub carets: Vec<Places>,
    pub together: Option<Together>,
}

impl Document {
    pub fn empty() -> Self {
        Document {
            text: Rope::new(),
            path: None,
            undo: UndoTree::default(),
            saved_node: Some(0),
            pending: Vec::new(),
            pending_cursor: None,
            crlf: false,
            final_newline: true,
            undo_dir: None,
            disk: None,
            disk_hash: None,
            disk_seen: None,
            marks: HashMap::new(),
            carets: Vec::new(),
            together: None,
            places: HashMap::new(),
            id: NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            version: 0,
            edits: Vec::new(),
            track_edits: false,
            lsp_encoding: None,
            lsp_changes: Vec::new(),
            diagnostics: Vec::new(),
            decorations: BTreeMap::new(),
            hold: 0,
            tracked: Vec::new(),
        }
    }

    /// Opens `path`, or starts an empty buffer for it if the file does not exist yet.
    /// `undo_dir` is where undo history is kept; `None` turns persistence off.
    pub fn open(path: &Path, undo_dir: Option<PathBuf>) -> io::Result<Self> {
        let mut doc = Document {
            path: Some(path.to_path_buf()),
            undo_dir,
            ..Document::empty()
        };
        // Before reading: a change made while reading then still counts.
        doc.disk = crate::fsutil::stamp(path);
        let bytes = match fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                doc.saved_node = None;
                return Ok(doc);
            }
            Err(e) => return Err(e),
        };
        doc.disk_hash = content_hash(&bytes);
        let raw = doc.decode(bytes)?;
        if doc.load_undo(&raw) {
            doc.drop_crs(raw);
        } else {
            let mut text = doc.normalize(raw);
            if doc.final_newline {
                text.pop();
            }
            doc.text = Rope::from_str(&text);
        }
        Ok(doc)
    }

    /// The text as it was saved, which the undo history goes with, and then without the
    /// `\r`s, as one more step.
    fn drop_crs(&mut self, mut text: String) {
        if self.final_newline {
            text.pop();
        }
        self.text = Rope::from_str(&text);
        self.begin(0);
        let ends = self.len_lines() - usize::from(!self.final_newline);
        for line in (0..ends).rev() {
            let end = self.line_start(line) + self.line_len(line);
            if end > 0 && self.char_at(end - 1) == Some('\r') {
                self.remove(end - 1, end);
            }
        }
        self.commit();
        self.saved_node = Some(self.undo.current);
    }

    /// Keep the original bytes until the undo history has been checked.
    fn decode(&mut self, bytes: Vec<u8>) -> io::Result<String> {
        let s = String::from_utf8(bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "file is not valid UTF-8"))?;
        self.crlf = is_crlf(&s);
        self.final_newline = s.ends_with('\n');
        Ok(s)
    }

    fn normalize(&self, text: String) -> String {
        if self.crlf { text.replace("\r\n", "\n") } else { text }
    }

    /// Whether another program changed the file and is done writing it: true
    /// once for each change, on the second look that finds it the same.
    pub fn disk_change(&mut self) -> bool {
        let now = self.path.as_deref().and_then(crate::fsutil::stamp);
        let Some(now) = now.filter(|n| self.disk.is_none_or(|then| !n.same(then))) else {
            self.disk_seen = None;
            return false;
        };
        if self.same_content(now) {
            // Only its permissions, say. Known from now on without reading it.
            self.disk = Some(now);
            self.disk_seen = None;
            return false;
        }
        let settled = self.disk_seen.is_some_and(|(s, told)| s == now && !told);
        if settled || self.disk_seen.is_none_or(|(s, _)| s != now) {
            self.disk_seen = Some((now, settled));
        }
        settled
    }

    /// A new timestamp still needs its second observation.
    pub(crate) fn disk_unsettled(&self) -> bool {
        matches!(self.disk_seen, Some((_, false)))
    }

    /// Reads the file again as a change that can be undone, touching only the
    /// lines that differ. Returns whether the text changed.
    pub fn reload(&mut self, cursor: &mut usize) -> io::Result<bool> {
        let path = self.path.clone().ok_or_else(|| io::Error::other("no file name"))?;
        let disk = crate::fsutil::stamp(&path);
        let bytes = fs::read(&path)?;
        let hash = content_hash(&bytes);
        let raw = self.decode(bytes)?;
        let text = self.normalize(raw);
        self.commit();
        self.begin(*cursor);
        let changed = crate::ide::replace_minimal(self, &text, cursor) > 0;
        self.commit();
        self.disk = disk;
        self.disk_hash = hash;
        self.saved_node = Some(self.undo.current);
        Ok(changed)
    }

    /// Load history if present. True means its positions include the CRs.
    fn load_undo(&mut self, raw: &str) -> bool {
        let Some((dir, abs)) = self.undo_location() else {
            return false;
        };
        let Ok(f) = fs::File::open(dir.join(undo_name(&abs))) else {
            return false;
        };
        // Only hash the file when there is history to check.
        let hash = hash_bytes(raw.as_bytes());
        let mut reader = io::BufReader::new(f);
        let Ok((path, newline)) = read_identity(&mut reader) else {
            return false;
        };
        if path != abs || (newline && !self.final_newline) {
            return false;
        }
        let Ok(start) = reader.stream_position() else {
            return false;
        };
        let mut keeps_cr = false;
        let mut tree = UndoTree::read_from(hash, &mut reader);
        if self.crlf && matches!(tree, Ok(None)) && reader.seek(io::SeekFrom::Start(start)).is_ok() {
            tree = UndoTree::read_from(hash ^ KEEPS_CR, &mut reader);
            keeps_cr = true;
        }
        // A missing, stale or damaged undo file just means starting with no history.
        if let Ok(Some(tree)) = tree {
            // An explicitly typed LF can be part of the rope itself.
            self.final_newline = newline;
            self.saved_node = Some(tree.current);
            self.undo = tree;
            return keeps_cr;
        }
        false
    }

    fn undo_location(&self) -> Option<(&Path, PathBuf)> {
        let dir = self.undo_dir.as_ref()?;
        let abs = fs::canonicalize(self.path.as_ref()?).ok()?;
        Some((dir, abs))
    }

    pub(crate) fn disk_stamp(&self) -> Option<crate::fsutil::Stamp> {
        self.disk
    }

    pub(crate) fn disk_hash(&self) -> Option<u64> {
        self.disk_hash
    }

    /// Puts back text that was never saved, as one change to the file just read:
    /// undoing it shows the file. `disk` and `hash` are what the file was when that text
    /// was typed, so that saving won't quietly undo what another program did since.
    pub(crate) fn recover(&mut self, text: &str, disk: Option<crate::fsutil::Stamp>, hash: Option<u64>) {
        let same = self.text.chars().zip(text.chars()).take_while(|(a, b)| a == b).count();
        let (old, new) = (self.text.len_chars(), text.chars().count());
        if same == old && same == new {
            // An empty recovery copy can still belong to a deleted file.
            if self.disk.is_none() && disk.is_some() {
                self.disk = disk;
                self.disk_hash = hash;
                self.saved_node = None;
            }
            return;
        }
        let most = old.min(new) - same;
        let after = self.text.chars_at(old).reversed().zip(text.chars().rev());
        let after = after.take(most).take_while(|(a, b)| a == b).count();
        self.begin(same);
        self.remove(same, old - after);
        let added: String = text.chars().skip(same).take(new - after - same).collect();
        self.insert(same, &added);
        self.commit();
        self.disk = disk;
        self.disk_hash = hash;
    }

    /// The file is to be written under a new name: nothing is known of it.
    pub fn forget_disk(&mut self) {
        self.disk = None;
    }

    /// The file was deleted while this has changes: whatever is undone, it is unsaved.
    pub(crate) fn file_gone(&mut self) {
        self.disk = None;
        self.saved_node = None;
    }

    /// Takes back a new name the file could not be written under. `disk` is
    /// what was known of the file under the old one.
    pub(crate) fn restore_name(&mut self, path: Option<PathBuf>, disk: Option<crate::fsutil::Stamp>) {
        self.path = path;
        self.disk = disk;
    }

    pub(crate) fn deleted_on_disk(&self) -> bool {
        self.disk.is_some() && self.path.as_ref().is_some_and(|p| matches!(p.try_exists(), Ok(false)))
    }

    /// Whether another program changed, deleted, replaced or created the file since
    /// mmte read or wrote it.
    pub fn changed_on_disk(&self) -> bool {
        self.path.as_deref().is_some_and(|p| {
            crate::fsutil::changed_since(p, self.disk)
                && !crate::fsutil::stamp(p).is_some_and(|now| self.same_content(now))
        })
    }

    /// For a file with a new inode, or a change to it, but the same time and size: whether
    /// it still says what it did. Not when that isn't known, as it is too long to have
    /// been hashed.
    fn same_content(&self, now: crate::fsutil::Stamp) -> bool {
        let (Some(path), Some(then), Some(hash)) = (&self.path, self.disk, self.disk_hash) else {
            return false;
        };
        now.looks_like(then) && fs::read(path).is_ok_and(|bytes| content_hash(&bytes) == Some(hash))
    }

    pub fn is_modified(&self) -> bool {
        !self.pending.is_empty() || self.saved_node != Some(self.undo.current)
    }

    pub fn display_name(&self) -> String {
        self.path
            .as_ref()
            .map_or("[No Name]".into(), |p| p.display().to_string())
    }

    /// Writes the file, then its undo history. Once the file is written this
    /// has worked, whatever becomes of the history. Refuses to write over what another
    /// program did to the file, up to the moment it is replaced.
    pub fn save(&mut self) -> io::Result<Saved> {
        self.save_over(false)
    }

    /// The same; with `force`, whatever is there.
    pub(crate) fn save_over(&mut self, force: bool) -> io::Result<Saved> {
        self.commit();
        let path = self.path.clone().ok_or_else(|| io::Error::other("no file name"))?;
        let newline = self.final_newline;
        let changed = || self.changed_on_disk();
        let changed: crate::fsutil::IfChanged = if force { None } else { Some(&changed) };
        let (written, disk) = self.write_text(&path, self.text.slice(..), newline, changed)?;
        let Streamed { bytes, history, hash } = written;
        self.disk = disk;
        self.disk_hash = hash;
        self.saved_node = Some(self.undo.current);
        Ok(Saved {
            lines: self.len_lines(),
            bytes,
            undo_error: self.write_undo(history).err(),
        })
    }

    fn write_text(
        &self,
        path: &Path,
        text: ropey::RopeSlice<'_>,
        newline: bool,
        changed: crate::fsutil::IfChanged,
    ) -> io::Result<(Streamed, Option<crate::fsutil::Stamp>)> {
        let hashed = self.undo_dir.is_some() || text.len_bytes() <= HASHED;
        crate::fsutil::write_with(path, changed, |file| {
            let mut out = BufWriter::with_capacity((text.len_bytes() + 2).min(64 * 1024), file);
            let chunks = text.chunks().chain(newline.then_some("\n"));
            let result = stream_text(&mut out, chunks, self.crlf, hashed)?;
            out.flush()?;
            Ok(result)
        })
    }

    /// Writes lines `l1..=l2` to `path`, leaving this document as it is.
    /// Returns lines and bytes written. Without `force`, only to a new file.
    pub(crate) fn save_lines(
        &self,
        path: &Path,
        l1: usize,
        l2: usize,
        force: bool,
    ) -> io::Result<(usize, usize, Option<crate::fsutil::Stamp>)> {
        let end = self.line_start(l2) + self.line_len(l2);
        let text = self.text.slice(self.line_start(l1)..end);
        let exists = || path.exists();
        let newline = l2 + 1 < self.len_lines() || self.final_newline;
        let (written, disk) = self.write_text(path, text, newline, if force { None } else { Some(&exists) })?;
        Ok((l2 - l1 + 1, written.bytes, disk))
    }

    /// Only some of the lines were written to the document's own file: the
    /// text here counts as unsaved, and that file as known.
    pub(crate) fn partly_saved(&mut self, disk: Option<crate::fsutil::Stamp>) {
        self.disk = disk;
        self.disk_hash = None;
        self.saved_node = None;
    }

    fn write_undo(&self, hash: u64) -> io::Result<()> {
        let Some((dir, abs)) = self.undo_location() else {
            return Ok(());
        };
        crate::fsutil::private_dir(dir)?;
        store_history(dir, &abs, self.final_newline, |w| self.undo.write_to(hash, w))
    }

    // ---- editing -------------------------------------------------------------

    /// Starts an undo step if one isn't open, remembering where the cursor was.
    pub fn begin(&mut self, cursor: usize) {
        let cursor = self.together.as_ref().map_or(cursor, |t| t.cursor);
        self.pending_cursor.get_or_insert(cursor);
    }

    /// How many changes the open step has.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// The open step's changes from number `n` on.
    pub fn pending_from(&self, n: usize) -> &[Change] {
        self.pending.get(n..).unwrap_or_default()
    }

    /// Whether an undo step is open: [`Document::commit`] hasn't closed it yet.
    pub fn step_open(&self) -> bool {
        self.pending_cursor.is_some()
    }

    /// Moves the cursor the open undo step goes back to, while it has no
    /// changes yet: an insert's step starts where typing starts.
    pub fn restart_step_at(&mut self, cursor: usize) {
        if self.pending.is_empty() && self.pending_cursor.is_some() {
            self.pending_cursor = Some(cursor);
        }
    }

    /// Closes the open undo step, if it changed anything.
    pub fn commit(&mut self) {
        if self.hold > 0 {
            return;
        }
        let len = self.pending.len();
        if let Some(t) = &mut self.together {
            t.ended |= len != t.own;
            if len != t.start {
                return;
            }
            // Only what was there before the key.
            (t.start, t.own) = (0, 0);
        }
        let cursor = self.pending_cursor.take().unwrap_or(0);
        let changes = std::mem::take(&mut self.pending);
        self.undo.push(changes, cursor);
    }

    pub fn insert(&mut self, pos: usize, s: &str) {
        if s.is_empty() {
            return;
        }
        self.raw_insert(pos, s);
        self.marks.insert('.', pos);
        self.pending.push(Change::Insert {
            pos,
            text: s.to_string(),
        });
    }

    pub fn remove(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        let text = self.text.slice(start..end).to_string();
        self.raw_remove(start, end);
        self.marks.insert('.', start);
        self.pending.push(Change::Delete { pos: start, text });
    }

    /// Marks a point that [`Document::rollback`] can return to: for changes that
    /// are only shown, such as a substitute previewed while it is typed.
    pub fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            pending: self.pending.len(),
            pending_cursor: self.pending_cursor,
            lsp_changes: self.lsp_changes.len(),
            marks: self.marks.clone(),
            places: self.places.clone(),
            diagnostics: self.diagnostics.clone(),
            decorations: self.decorations.clone(),
        }
    }

    /// Takes back every change since `cp`, leaving no trace in the undo history
    /// or for a language server. Marks and diagnostics come back exactly; a
    /// syntax tree is kept up to date through the edits as usual.
    pub fn rollback(&mut self, cp: Checkpoint) {
        let changes = self.pending.split_off(cp.pending.min(self.pending.len()));
        for c in changes.iter().rev() {
            match c {
                Change::Insert { pos, text } => self.raw_remove(*pos, *pos + text.chars().count()),
                Change::Delete { pos, text } => self.raw_insert(*pos, text),
            }
        }
        self.pending_cursor = cp.pending_cursor;
        self.lsp_changes.truncate(cp.lsp_changes);
        self.marks = cp.marks;
        self.places = cp.places;
        self.diagnostics = cp.diagnostics;
        self.decorations = cp.decorations;
    }

    /// Undoes one step. Returns the cursor from before that step and the first
    /// position it changed.
    pub fn undo(&mut self) -> Option<(usize, usize)> {
        self.commit();
        let (changes, cursor) = self.undo.undo()?;
        self.apply(&changes);
        Some((cursor, Self::top(&changes)))
    }

    /// Redoes one step, with the same return value as [`Document::undo`].
    pub fn redo(&mut self) -> Option<(usize, usize)> {
        self.commit();
        let (changes, cursor) = self.undo.redo()?;
        self.apply(&changes);
        Some((cursor, Self::top(&changes)))
    }

    fn top(changes: &[Change]) -> usize {
        changes.iter().map(Change::pos).min().unwrap_or(0)
    }

    fn apply(&mut self, changes: &[Change]) {
        for c in changes {
            match c {
                Change::Insert { pos, text } => self.raw_insert(*pos, text),
                Change::Delete { pos, text } => self.raw_remove(*pos, *pos + text.chars().count()),
            }
        }
    }

    /// (row, byte column) of a byte offset.
    fn point(&self, byte: usize) -> (usize, usize) {
        let row = self.text.byte_to_line(byte);
        (row, byte - self.text.line_to_byte(row))
    }

    pub(crate) fn line_endings(&self) -> (bool, bool) {
        (self.crlf, self.final_newline)
    }

    pub(crate) fn restore_line_endings(&mut self, (crlf, newline): (bool, bool)) {
        self.crlf = crlf;
        self.final_newline = newline;
    }

    pub fn has_final_newline(&self) -> bool {
        self.final_newline
    }

    /// The text as a language server sees it: with the final newline, LF line endings.
    pub fn full_text(&self) -> String {
        let mut out = String::with_capacity(self.text.len_bytes() + 1);
        for chunk in self.text.chunks() {
            out.push_str(chunk);
        }
        if self.final_newline {
            out.push('\n');
        }
        out
    }

    /// (line, column) of char position `pos` in a server's encoding.
    pub fn lsp_position(&self, pos: usize, enc: PosEncoding) -> (usize, usize) {
        let pos = pos.min(self.text.len_chars());
        let line = self.text.char_to_line(pos);
        let start = self.text.line_to_char(line);
        let col = match enc {
            PosEncoding::Utf8 => self.text.char_to_byte(pos) - self.text.char_to_byte(start),
            PosEncoding::Utf16 => self.text.char_to_utf16_cu(pos) - self.text.char_to_utf16_cu(start),
        };
        (line, col)
    }

    /// Char position of a server's (line, column), kept inside the text. A column
    /// in the middle of a char lands on that char; past the end of the line, at its end.
    pub fn from_lsp_position(&self, line: usize, col: usize, enc: PosEncoding) -> usize {
        if line >= self.text.len_lines() {
            return self.text.len_chars();
        }
        let start = self.text.line_to_char(line);
        let len = self.line_len(line);
        let pos = match enc {
            PosEncoding::Utf8 => {
                let b = self.text.char_to_byte(start) + col;
                self.text.byte_to_char(b.min(self.text.len_bytes()))
            }
            PosEncoding::Utf16 => {
                let u = self.text.char_to_utf16_cu(start) + col;
                self.text.utf16_cu_to_char(u.min(self.text.len_utf16_cu()))
            }
        };
        pos.min(start + len)
    }

    /// The changes since the last call, oldest first, for `didChange`.
    pub fn take_lsp_changes(&mut self) -> Vec<LspChange> {
        std::mem::take(&mut self.lsp_changes)
    }

    /// Every insert goes through here: rope, marks, version and edit logs.
    fn raw_insert(&mut self, pos: usize, s: &str) {
        if let Some(enc) = self.lsp_encoding {
            let at = self.lsp_position(pos, enc);
            self.lsp_changes.push(LspChange {
                start: at,
                end: at,
                text: s.to_string(),
            });
        }
        let edit = self.track_edits.then(|| {
            let start_byte = self.text.char_to_byte(pos);
            let start = self.point(start_byte);
            let new_end = match s.rfind('\n') {
                Some(i) => (start.0 + s.matches('\n').count(), s.len() - i - 1),
                None => (start.0, start.1 + s.len()),
            };
            TextEdit {
                start_byte,
                old_end_byte: start_byte,
                new_end_byte: start_byte + s.len(),
                start,
                old_end: start,
                new_end,
            }
        });
        self.text.insert(pos, s);
        self.shift_marks_insert(pos, s);
        self.version += 1;
        self.edits.extend(edit);
    }

    /// Every removal goes through here, like [`Document::raw_insert`].
    fn raw_remove(&mut self, start: usize, end: usize) {
        if let Some(enc) = self.lsp_encoding {
            let change = LspChange {
                start: self.lsp_position(start, enc),
                end: self.lsp_position(end, enc),
                text: String::new(),
            };
            self.lsp_changes.push(change);
        }
        let edit = self.track_edits.then(|| {
            let (sb, eb) = (self.text.char_to_byte(start), self.text.char_to_byte(end));
            let start = self.point(sb);
            TextEdit {
                start_byte: sb,
                old_end_byte: eb,
                new_end_byte: sb,
                start,
                old_end: self.point(eb),
                new_end: start,
            }
        });
        if !self.decorations.is_empty() {
            // Before the text goes: whether a position's line goes with it.
            let text = &self.text;
            let whole_line = |p: usize| {
                if p < start || p >= end {
                    return false;
                }
                let line = text.char_to_line(p);
                text.line_to_char(line) >= start && text.line_to_char(line + 1) <= end
            };
            for d in self.decorations.values_mut() {
                d.drop_lines(whole_line);
            }
        }
        self.text.remove(start..end);
        self.shift_marks_remove(start, end);
        self.version += 1;
        self.edits.extend(edit);
    }

    /// The edits since the last call, oldest first.
    pub fn take_edits(&mut self) -> Vec<TextEdit> {
        std::mem::take(&mut self.edits)
    }

    fn shift_marks_insert(&mut self, pos: usize, s: &str) {
        let n = s.chars().count();
        // A tracked line start where text goes in stays its line's start, unless
        // the text holds a line break: then its line starts after the last one.
        let to_line = s.rfind('\n').map_or(0, |i| s[..=i].chars().count());
        for t in self.tracked.iter_mut().flatten() {
            match (*t).cmp(&pos) {
                std::cmp::Ordering::Greater => *t += n,
                std::cmp::Ordering::Equal => *t += to_line,
                std::cmp::Ordering::Less => {}
            }
        }
        for p in &mut self.carets {
            for m in &mut p.at {
                if *m > pos || *m == pos && p.after {
                    *m += n;
                }
            }
        }
        let places = self.places.values_mut().flat_map(|(c, t)| [c, t]);
        for m in self.marks.values_mut().chain(places) {
            if *m >= pos {
                *m += n;
            }
        }
        for d in self.decorations.values_mut() {
            d.shift_insert(pos, n, to_line);
        }
        for d in &mut self.diagnostics {
            if d.start >= pos {
                d.start += n;
            }
            if d.end > pos {
                d.end += n;
            }
            d.end = d.end.max(d.start);
        }
    }

    fn shift_marks_remove(&mut self, start: usize, end: usize) {
        // A tracked line start inside the removed text is gone; one right after
        // it survives only if it still starts a line (its line was joined
        // into the one before otherwise).
        let starts_line = start == 0 || self.text.get_char(start - 1) == Some('\n');
        for t in &mut self.tracked {
            match *t {
                Some(m) if m > end || (m == end && (starts_line || start == end)) => *t = Some(m - (end - start)),
                Some(m) if m > start => *t = None,
                _ => {}
            }
        }
        let shift = |m: &mut usize| {
            if *m >= end {
                *m -= end - start;
            } else if *m > start {
                *m = start;
            }
        };
        self.marks.values_mut().for_each(shift);
        self.carets.iter_mut().flat_map(|p| &mut p.at).for_each(shift);
        self.places.values_mut().flat_map(|(c, t)| [c, t]).for_each(shift);
        for d in &mut self.diagnostics {
            shift(&mut d.start);
            shift(&mut d.end);
        }
        for d in self.decorations.values_mut() {
            d.shift_remove(start, end);
        }
    }

    /// Replaces `start..end` with `s`, as one delete and one insert.
    /// Replaces `start..end` with `s`, changing only the part that differs, so
    /// marks and tracked lines in the text that stays keep their place.
    pub fn replace(&mut self, start: usize, end: usize, s: &str) {
        let old: Vec<char> = self.text.slice(start..end).chars().collect();
        let new: Vec<char> = s.chars().collect();
        let pre = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let room = old.len().min(new.len()) - pre;
        let post = old
            .iter()
            .rev()
            .zip(new.iter().rev())
            .take(room)
            .take_while(|(a, b)| a == b)
            .count();
        if pre == old.len() && pre == new.len() {
            return;
        }
        self.remove(start + pre, end - post);
        let middle: String = new[pre..new.len() - post].iter().collect();
        self.insert(start + pre, &middle);
    }

    /// A mark's position, kept inside the text.
    pub fn mark(&self, name: char) -> Option<usize> {
        self.marks.get(&name).map(|p| (*p).min(self.text.len_chars()))
    }

    // ---- line helpers (positions are char indices) ----------------------------

    pub fn len_lines(&self) -> usize {
        self.text.len_lines()
    }

    pub fn line_start(&self, line: usize) -> usize {
        self.text.line_to_char(line)
    }

    /// Length of a line in chars, without its newline.
    pub fn line_len(&self, line: usize) -> usize {
        let l = self.text.line(line);
        let n = l.len_chars();
        if n > 0 && l.char(n - 1) == '\n' { n - 1 } else { n }
    }

    pub fn line_of(&self, pos: usize) -> usize {
        self.text.char_to_line(pos)
    }

    pub fn char_at(&self, pos: usize) -> Option<char> {
        (pos < self.text.len_chars()).then(|| self.text.char(pos))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mmte-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn streaming_preserves_line_endings_and_undo_across_every_split() {
        for input in ["", "\n", "a\r\nb\r\n", "é\r\n日\n", "a\r\r\n", "\r\n\n", "x\ny\n"] {
            let chars: Vec<_> = input.char_indices().map(|(i, _)| i).chain([input.len()]).collect();
            for &i in &chars {
                for &j in chars.iter().filter(|j| **j >= i) {
                    for crlf in [true, false] {
                        let expected = if crlf {
                            input.replace("\r\n", "\n").replace('\n', "\r\n")
                        } else {
                            input.to_owned()
                        };
                        let chunks = [&input[..i], &input[i..j], &input[j..]];
                        let mut output = Vec::new();
                        let written = stream_text(&mut output, chunks.into_iter(), crlf, true).unwrap();
                        assert_eq!(written.bytes, expected.len());
                        assert_eq!(written.hash, content_hash(&output));
                        let hash = written.history;
                        assert_eq!(output, expected.as_bytes());
                        let original = hash_bytes(&output);
                        let want = if !crlf && is_crlf(input) {
                            original ^ KEEPS_CR
                        } else if crlf && input.contains("\r\n") {
                            !original
                        } else {
                            original
                        };
                        assert_eq!(hash, want);
                    }
                }
            }
        }
    }

    #[test]
    fn edit_log_in_bytes_and_points() {
        let mut d = Document::empty();
        d.text = Rope::from_str("aé\nb");
        d.track_edits = true;
        d.insert(4, "x\nyz");
        d.remove(0, 2);
        let e = d.take_edits();
        assert_eq!(
            e[0],
            TextEdit {
                start_byte: 5,
                old_end_byte: 5,
                new_end_byte: 9,
                start: (1, 1),
                old_end: (1, 1),
                new_end: (2, 2),
            }
        );
        assert_eq!((e[1].start_byte, e[1].old_end_byte, e[1].old_end), (0, 3, (0, 3)));
        assert_eq!(d.text.to_string(), "\nbx\nyz");
        d.undo();
        assert_eq!(d.take_edits().len(), 2);
    }

    #[test]
    fn lsp_positions_and_changes() {
        let mut d = Document::empty();
        d.insert(0, "aé😀b\nxy");
        let enc8 = PosEncoding::Utf8;
        let enc16 = PosEncoding::Utf16;
        // 'b' is char 3: 1 + 2 + 4 bytes in, 1 + 1 + 2 UTF-16 units in.
        assert_eq!(d.lsp_position(3, enc8), (0, 7));
        assert_eq!(d.lsp_position(3, enc16), (0, 4));
        assert_eq!(d.from_lsp_position(0, 7, enc8), 3);
        assert_eq!(d.from_lsp_position(0, 4, enc16), 3);
        assert_eq!(d.from_lsp_position(0, 99, enc16), 4, "past the end of a line");
        assert_eq!(
            d.from_lsp_position(9, 0, enc16),
            d.text.len_chars(),
            "past the last line"
        );
        assert_eq!(d.full_text(), "aé😀b\nxy\n");

        d.lsp_encoding = Some(enc16);
        d.insert(6, "Z");
        d.remove(0, 3);
        assert_eq!(
            d.take_lsp_changes(),
            vec![
                LspChange {
                    start: (1, 1),
                    end: (1, 1),
                    text: "Z".into()
                },
                LspChange {
                    start: (0, 0),
                    end: (0, 4),
                    text: String::new()
                },
            ]
        );
        assert!(d.take_lsp_changes().is_empty());
    }

    #[test]
    fn decorations_move_with_edits() {
        use crate::decorations::Decorations;
        let mut d = Document::empty();
        d.insert(0, "one\ntwo\nthree\n");
        let sign = |p: usize| (p, "+".to_string(), "sign.added".to_string(), 0);
        d.decorations.insert(
            0,
            Decorations {
                signs: vec![sign(0), sign(4), sign(8)],
                highlights: vec![(4, 7, "search".into())],
                virtual_text: vec![(8, "blame".into(), "comment".into())],
            },
        );
        let lines = |d: &Document| -> Vec<usize> { d.decorations[&0].signs.iter().map(|s| d.line_of(s.0)).collect() };
        // A line opened above line 2 ("two") moves its sign and everything after down.
        d.insert(4, "new\n");
        assert_eq!(lines(&d), [0, 2, 3]);
        assert_eq!(d.decorations[&0].highlights[0].0, 8);
        // Typing at a line's start keeps its sign on it.
        d.insert(8, "x");
        assert_eq!(lines(&d), [0, 2, 3]);
        // Deleting a whole line ("xtwo\n") drops its sign and its highlight.
        let (s, e) = (d.line_start(2), d.line_start(3));
        d.remove(s, e);
        assert_eq!(lines(&d), [0, 2]);
        assert!(d.decorations[&0].highlights.is_empty());
        // Joining a line into the one above keeps its sign, now on the joined line.
        let cp = d.checkpoint();
        let nl = d.line_start(2) - 1;
        d.remove(nl, nl + 1);
        assert_eq!(lines(&d), [0, 1]);
        // Rollback brings the decorations back as they were.
        d.rollback(cp);
        assert_eq!(lines(&d), [0, 2]);
        assert_eq!(d.decorations[&0].virtual_text[0].0, d.line_start(2));
        // Deleting the last line, which has no newline after it, drops its marks too.
        d.remove(d.text.len_chars() - 1, d.text.len_chars());
        let (s, e) = (d.line_start(2) - 1, d.text.len_chars());
        d.remove(s, e);
        assert_eq!(lines(&d), [0]);
        assert!(d.decorations[&0].virtual_text.is_empty());
    }

    #[test]
    fn diagnostics_move_with_edits() {
        let mut d = Document::empty();
        d.insert(0, "let x = y;");
        d.diagnostics.push(Diagnostic {
            start: 8,
            end: 9,
            severity: 1,
            message: "no y".into(),
            source: None,
            code: None,
        });
        d.insert(0, "  ");
        assert_eq!((d.diagnostics[0].start, d.diagnostics[0].end), (10, 11));
        d.insert(11, "yy");
        assert_eq!(
            (d.diagnostics[0].start, d.diagnostics[0].end),
            (10, 11),
            "typing after the end"
        );
        d.remove(9, 12);
        assert_eq!((d.diagnostics[0].start, d.diagnostics[0].end), (9, 9));
        assert!(d.version >= 4);
    }

    #[test]
    fn point_diagnostics_show_on_the_word_before() {
        let mut doc = Document::empty();
        doc.insert(0, "pufb enum X;\n");
        let shown = |start, end| {
            let d = Diagnostic {
                start,
                end,
                severity: 1,
                message: String::new(),
                source: None,
                code: None,
            };
            d.shown(&doc)
        };
        assert_eq!(shown(4, 4), (0, 4));
        assert_eq!(shown(5, 5), (5, 6), "after a space");
        assert_eq!(shown(0, 0), (0, 1));
        assert_eq!(shown(2, 7), (2, 7));
    }

    #[test]
    fn keeps_line_endings() {
        let dir = scratch("eol");
        let p = dir.join("crlf.txt");
        fs::write(&p, "a\r\nb\r\n").unwrap();
        let mut d = Document::open(&p, None).unwrap();
        assert_eq!(d.text.to_string(), "a\nb");
        assert_eq!(d.len_lines(), 2);
        d.begin(0);
        d.insert(0, "x");
        d.save().unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "xa\r\nb\r\n");

        let q = dir.join("noeol.txt");
        fs::write(&q, "a").unwrap();
        let mut d = Document::open(&q, None).unwrap();
        d.save().unwrap();
        assert_eq!(fs::read_to_string(&q).unwrap(), "a");
        for text in ["", "a\nb", "a\r\nb", "a\r\nb\r", "a\nb\n"] {
            fs::write(&q, text).unwrap();
            let mut d = Document::open(&q, None).unwrap();
            d.save().unwrap();
            assert_eq!(fs::read_to_string(&q).unwrap(), text);
            d.begin(0);
            d.insert(0, "x");
            d.save().unwrap();
            assert_eq!(fs::read_to_string(&q).unwrap(), format!("x{text}"));
        }
    }

    #[test]
    fn mixed_line_endings_are_kept() {
        let p = scratch("mixed").join("f.txt");
        for text in ["a\nb\r\nc\n", "a\r\nb\n", "a\nb\r\n", "a\rb\r\nc\r\n", "a\r\r\n"] {
            fs::write(&p, text).unwrap();
            let mut d = Document::open(&p, None).unwrap();
            d.save().unwrap();
            assert_eq!(fs::read_to_string(&p).unwrap(), text);
        }
        // Editing one line leaves the others as they were.
        fs::write(&p, "a\nb\r\nc\n").unwrap();
        let mut d = Document::open(&p, None).unwrap();
        assert_eq!(d.text.to_string(), "a\nb\r\nc");
        d.begin(0);
        d.insert(0, "x");
        d.save().unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "xa\nb\r\nc\n");
    }

    #[test]
    fn crlf_undo_uses_the_positions_that_were_saved() {
        let dir = scratch("crlf-undo");
        let undo = Some(dir.join("undo"));
        let p = dir.join("normal.txt");
        fs::write(&p, "a\r\nb\r\n").unwrap();
        let mut d = Document::open(&p, undo.clone()).unwrap();
        d.begin(0);
        d.insert(2, "é");
        d.save().unwrap();
        let mut d = Document::open(&p, undo.clone()).unwrap();
        assert_eq!(d.text.to_string(), "a\néb");
        d.undo().unwrap();
        assert_eq!(d.text.to_string(), "a\nb");

        // A mixed file can become all CRLF while its history still counts CRs.
        let p = dir.join("mixed.txt");
        fs::write(&p, "a\r\nb\n").unwrap();
        let mut d = Document::open(&p, undo.clone()).unwrap();
        d.begin(0);
        d.insert(4, "\r");
        d.save().unwrap();
        let mut d = Document::open(&p, undo).unwrap();
        assert_eq!(d.text.to_string(), "a\nb");
        assert!(!d.is_modified());
        d.undo().unwrap();
        assert_eq!(d.text.to_string(), "a\r\nb\r");
        d.undo().unwrap();
        assert_eq!(d.text.to_string(), "a\r\nb");
    }

    #[test]
    fn recovered_text_knows_the_file_it_was_for() {
        let p = scratch("recover").join("f.txt");
        fs::write(&p, "ours\n").unwrap();
        let time = fs::metadata(&p).unwrap().modified().unwrap();
        let d = Document::open(&p, None).unwrap();
        let (disk, hash) = (d.disk_stamp(), d.disk_hash());
        // As long, and with the same time.
        fs::remove_file(&p).unwrap();
        fs::write(&p, "them\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(time)
            .unwrap();
        let mut d = Document::open(&p, None).unwrap();
        d.recover("ours, edited", disk, hash);
        assert!(d.changed_on_disk());
        assert!(crate::fsutil::was_changed(&d.save().map(|_| ()).unwrap_err()));
        assert_eq!(fs::read_to_string(&p).unwrap(), "them\n");
        d.save_over(true).unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "ours, edited\n");
        assert!(!d.changed_on_disk());
    }

    #[test]
    fn some_lines_are_written_only_to_a_new_file() {
        let p = scratch("lines").join("f.txt");
        let mut d = Document::empty();
        d.text = Rope::from_str("a\nb\nc");
        fs::write(&p, "theirs\n").unwrap();
        assert!(d.save_lines(&p, 0, 1, false).is_err());
        assert_eq!(fs::read_to_string(&p).unwrap(), "theirs\n");
        d.path = Some(p.clone());
        let (_, _, stamp) = d.save_lines(&p, 0, 1, true).unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "a\nb\n");
        fs::write(&p, "someone else\n").unwrap();
        d.partly_saved(stamp);
        assert!(d.is_modified());
        assert!(d.save().is_err());
        assert_eq!(fs::read_to_string(&p).unwrap(), "someone else\n");
    }

    #[test]
    fn renamed_or_legacy_history_cannot_be_mistaken_for_ours() {
        let dir = scratch("undo-identity");
        let undo = dir.join("undo");
        let (a, b) = (dir.join("a"), dir.join("b"));
        fs::write(&a, "original").unwrap();
        fs::write(&b, "original!").unwrap();
        let open = |p: &Path| Document::open(p, Some(undo.clone())).unwrap();
        let mut doc = open(&a);
        doc.begin(0);
        doc.insert(8, "!");
        assert!(doc.save().unwrap().undo_error.is_none());
        let (a, b) = (fs::canonicalize(a).unwrap(), fs::canonicalize(b).unwrap());
        let source = undo.join(undo_name(&a));
        let foreign = undo.join(undo_name(&b));
        fs::copy(&source, &foreign).unwrap();
        let before = fs::read(&foreign).unwrap();
        let mut other = open(&b);
        assert!(other.undo().is_none());
        assert!(other.save().unwrap().undo_error.is_some());
        assert_eq!(fs::read(&foreign).unwrap(), before);
        let legacy = undo.join(b.to_string_lossy().replace('/', "%"));
        let mut bytes = &before[..];
        read_identity(&mut bytes).unwrap();
        fs::write(&legacy, bytes).unwrap();
        fs::remove_file(&foreign).unwrap();
        let mut other = open(&b);
        assert!(other.undo().is_none());
        assert!(other.save().unwrap().undo_error.is_none());
        assert_eq!(fs::read(&legacy).unwrap(), bytes);
    }

    #[test]
    fn a_typed_final_newline_can_be_undone_after_reopening() {
        let dir = scratch("typed-eol");
        let path = dir.join("file");
        let open = || Document::open(&path, Some(dir.join("undo"))).unwrap();
        fs::write(&path, "a\r\nb").unwrap();
        let mut d = open();
        d.begin(3);
        d.insert(3, "\n");
        d.save().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"a\r\nb\r\n");
        let mut d = open();
        d.undo().unwrap();
        d.save().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"a\r\nb");
    }

    #[test]
    fn undo_survives_reopen() {
        let dir = scratch("undo");
        let undo_dir = dir.join("undo");
        let p = dir.join("f.txt");
        fs::write(&p, "hello\n").unwrap();

        let mut d = Document::open(&p, Some(undo_dir.clone())).unwrap();
        d.begin(0);
        d.insert(5, " world");
        d.commit();
        assert!(d.is_modified());
        d.save().unwrap();
        assert!(!d.is_modified());
        drop(d);

        let mut d = Document::open(&p, Some(undo_dir.clone())).unwrap();
        assert!(!d.is_modified());
        assert_eq!(d.undo().map(|u| u.0), Some(0));
        assert_eq!(d.text.to_string(), "hello");
        assert!(d.is_modified());
        d.redo();
        assert_eq!(d.text.to_string(), "hello world");

        // Changed outside the editor: the stale history is ignored.
        fs::write(&p, "other\n").unwrap();
        let mut d = Document::open(&p, Some(undo_dir)).unwrap();
        assert_eq!(d.undo(), None);
    }
}
