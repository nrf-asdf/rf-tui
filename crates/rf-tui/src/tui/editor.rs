//! The codeplug editor's state (stage 8a1, spec §5.4): the model, edited only through the cell-level CSV API
//! (`dm32_codeplug::csv`), with whole-model undo/redo, a dirty flag, the live `validate` problems, and the
//! autosaved draft.
//!
//! **The secrets rule.** The draft never holds key bytes: it is the encoded model through
//! [`without_secrets`]. On restore the secrets are put back ([`restore_secrets`]) only from the source image
//! `current.json` names, and only when that image still has the SHA-256 it had when the editor opened it:
//! `restore_secrets` cannot tell a draft of another source from its own, so the hash is the guard. Otherwise the
//! restored editor is [`Editor::keys_missing`], and [`Editor::encode_for_write`] refuses it, so a model without its
//! keys can be saved to a file ([`Editor::encode`]) but never handed to a write.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use dm32_codeplug::csv::{self, CellError, Changed, CsvTable};
use dm32_codeplug::image::{CODEPLUG_SPAN, Image};
use dm32_codeplug::keyring::{restore_secrets, without_secrets};
use dm32_codeplug::model::{Codeplug, EditError, EncodeError, decode};
use dm32_codeplug::validate::{Level, Problem, ProblemTable, ValidateOpts, validate};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::codeplug_cmd::classify_file;
use crate::safe_write::{create_partial, hex, partial_path};

/// How many undo steps are kept; the oldest is dropped past it.
pub const UNDO_CAP: usize = 100;

/// Where the editor's model came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorSource {
    /// Read from the radio at `at`, saved to `image` (`codeplug read --out`).
    Radio { at: String, image: PathBuf },
    /// A file (anything `codeplug --file` accepts).
    File(PathBuf),
    /// A draft restored after a crash or quit, of a model that came `from` there.
    Draft { from: Box<EditorSource> },
}

impl EditorSource {
    /// The source a draft names: a restored draft's own origin, never another draft.
    fn origin(&self) -> &EditorSource {
        match self {
            EditorSource::Draft { from } => from.origin(),
            s => s,
        }
    }

    /// One line for the user: the file's path, or "radio at <time>".
    pub fn describe(&self) -> String {
        match self {
            EditorSource::Radio { at, .. } => format!("radio at {at}"),
            EditorSource::File(p) => p.display().to_string(),
            EditorSource::Draft { from } => format!("draft of {}", from.describe()),
        }
    }
}

/// [`Editor::encode_for_write`] refused: no image for the radio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteImageError {
    /// The model's secrets could not be put back after a draft restore (spec §5.4).
    KeysMissing,
    Encode(EncodeError),
}

impl std::fmt::Display for WriteImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WriteImageError::KeysMissing => f.write_str(
                "the draft has no key bytes: open from the radio, then redo or re-apply your edits",
            ),
            WriteImageError::Encode(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for WriteImageError {}

/// One state of the model: `rev` names it, so "differs from the saved one" is a comparison of names (the model has
/// no `PartialEq`; a state reached again by undo or redo keeps its name).
#[derive(Clone)]
struct State {
    rev: u64,
    cp: Codeplug,
}

/// The editor's model and its history.
pub struct Editor {
    now: State,
    source: EditorSource,
    /// SHA-256 (hex) of the source image as loaded (`classify_file`'s image), carried into the draft.
    source_sha256: String,
    undo: std::collections::VecDeque<State>,
    redo: Vec<State>,
    next_rev: u64,
    /// The state last saved to a file or written to the radio; `None` when none is (a restored draft).
    saved: Option<u64>,
    keys_missing: bool,
    problems: Vec<Problem>,
}

/// The six tables 8a1 edits, as `validate` names them.
fn editable(t: ProblemTable) -> bool {
    !matches!(t, ProblemTable::General | ProblemTable::Systems)
}

impl Editor {
    /// An editor on `image` (the source's image as loaded), clean.
    pub fn open(image: Image, source: EditorSource) -> Editor {
        let sha = sha256_hex(image.bytes());
        Editor::with(decode(&image), source, sha, Some(0), false)
    }

    fn with(
        cp: Codeplug,
        source: EditorSource,
        source_sha256: String,
        saved: Option<u64>,
        keys_missing: bool,
    ) -> Editor {
        let mut ed = Editor {
            now: State { rev: 0, cp },
            source,
            source_sha256,
            undo: Default::default(),
            redo: Vec::new(),
            next_rev: 1,
            saved,
            keys_missing,
            problems: Vec::new(),
        };
        ed.revalidate();
        ed
    }

    pub fn cp(&self) -> &Codeplug {
        &self.now.cp
    }

    pub fn source(&self) -> &EditorSource {
        &self.source
    }

    /// One cell, through the importer's setter (`csv::set_cell`): an undo step when it changed the model.
    pub fn set_cell(
        &mut self,
        t: CsvTable,
        row: usize,
        col: usize,
        text: &str,
    ) -> Result<Changed, CellError> {
        self.step(|cp| {
            let c = csv::set_cell(cp, t, row, col, text)?;
            Ok((c, c == Changed::Yes))
        })
    }

    /// `csv::add_row`: the new record's row. One undo step.
    pub fn add_row(&mut self, t: CsvTable) -> Result<usize, EditError> {
        self.step(|cp| csv::add_row(cp, t).map(|r| (r, true)))
    }

    /// `csv::duplicate_row`: the copy's row. One undo step.
    pub fn duplicate_row(&mut self, t: CsvTable, row: usize) -> Result<usize, EditError> {
        self.step(|cp| csv::duplicate_row(cp, t, row).map(|r| (r, true)))
    }

    /// `csv::remove_row` (references cascade). One undo step.
    pub fn remove_row(&mut self, t: CsvTable, row: usize) -> Result<(), EditError> {
        self.step(|cp| csv::remove_row(cp, t, row).map(|()| ((), true)))
    }

    /// `csv::renumber_table`. One undo step.
    pub fn renumber_table(&mut self, t: CsvTable) -> Result<(), EditError> {
        self.step(|cp| csv::renumber_table(cp, t).map(|()| ((), true)))
    }

    /// Runs `f` on a copy of the model; when it succeeds and says it changed the model, the copy becomes the model
    /// and the old one an undo step (redo cleared). A refused edit leaves the model and history as they were.
    fn step<T, E>(
        &mut self,
        f: impl FnOnce(&mut Codeplug) -> Result<(T, bool), E>,
    ) -> Result<T, E> {
        let mut cp = self.now.cp.clone();
        let (out, changed) = f(&mut cp)?;
        if changed {
            let rev = self.next_rev;
            self.next_rev += 1;
            let old = std::mem::replace(&mut self.now, State { rev, cp });
            self.undo.push_back(old);
            if self.undo.len() > UNDO_CAP {
                self.undo.pop_front();
            }
            self.redo.clear();
            self.revalidate();
        }
        Ok(out)
    }

    /// Back one step; false when there is none.
    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo.pop_back() else {
            return false;
        };
        self.redo.push(std::mem::replace(&mut self.now, prev));
        self.revalidate();
        true
    }

    /// Forward one undone step; false when there is none.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push_back(std::mem::replace(&mut self.now, next));
        self.revalidate();
        true
    }

    /// The model differs from the one last saved or written (an undo back to it is clean).
    pub fn dirty(&self) -> bool {
        self.saved != Some(self.now.rev)
    }

    /// The model was saved to a file or written to the radio.
    pub fn mark_saved(&mut self) {
        self.saved = Some(self.now.rev);
    }

    /// A restored draft whose secrets could not be put back: it may be saved, never written.
    pub fn keys_missing(&self) -> bool {
        self.keys_missing
    }

    /// `validate`'s problems for the model as it is now.
    pub fn problems(&self) -> &[Problem] {
        &self.problems
    }

    /// Errors in the six tables 8a1 edits (they refuse Save and Write).
    pub fn editable_errors(&self) -> usize {
        self.count_errors(true)
    }

    /// Errors elsewhere (General, Systems), which 8a1 cannot fix.
    pub fn other_errors(&self) -> usize {
        self.count_errors(false)
    }

    fn count_errors(&self, in_editable: bool) -> usize {
        self.problems
            .iter()
            .filter(|p| p.level == Level::Error && editable(p.table) == in_editable)
            .count()
    }

    fn revalidate(&mut self) {
        self.problems = validate(&self.now.cp, &ValidateOpts::dm32_default());
    }

    /// The image to save to a file: the save path's encoder (`encode_in_place`) on a copy of the model. A
    /// keys-missing model encodes too, without its keys (the caller asks before saving it).
    pub fn encode(&self) -> Result<Image, EncodeError> {
        self.now.cp.clone().encode_in_place()
    }

    /// The image to hand to a write: [`Editor::encode`], refused for a keys-missing model.
    pub fn encode_for_write(&self) -> Result<Image, WriteImageError> {
        if self.keys_missing {
            return Err(WriteImageError::KeysMissing);
        }
        self.encode().map_err(WriteImageError::Encode)
    }
}

fn sha256_hex(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

/// `YYYY-MM-DD HH:MM:SS UTC`.
fn utc_stamp(now: SystemTime) -> String {
    let secs = now
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (y, m, d) = crate::gates::civil_from_days(days as i64);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

/// What a draft offers on start: "Restore the draft from <at>?" of <source>.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftInfo {
    pub at: String,
    pub source: String,
}

/// `current.json`.
#[derive(Serialize, Deserialize)]
struct Meta {
    at: String,
    /// `radio` or `file`.
    source_kind: String,
    source_path: String,
    source_sha256: String,
    /// A radio source's read time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_at: Option<String>,
}

impl Meta {
    fn source(&self) -> Result<EditorSource, String> {
        let path = PathBuf::from(&self.source_path);
        match (self.source_kind.as_str(), &self.source_at) {
            ("file", _) => Ok(EditorSource::File(path)),
            ("radio", Some(at)) => Ok(EditorSource::Radio {
                at: at.clone(),
                image: path,
            }),
            (k, _) => Err(format!("unknown source {k:?}")),
        }
    }
}

/// The autosaved draft: `<dir>/current.bin` (the encoded model, secrets stripped) and `<dir>/current.json`
/// ([`Meta`]). The caller picks `dir`: `<data_dir>/drafts`, or `<data_dir>/sim/drafts` in sim mode.
pub struct Draft {
    pub dir: PathBuf,
}

impl Draft {
    fn bin(&self) -> PathBuf {
        self.dir.join("current.bin")
    }

    fn json(&self) -> PathBuf {
        self.dir.join("current.json")
    }

    /// Writes the draft of `ed`: each file through `.partial` + rename, mode 0600. `current.json` is removed before
    /// `current.bin` is replaced, so a crash between the two renames leaves no draft rather than a model paired with
    /// another source's hash.
    pub fn save(&self, ed: &Editor) -> io::Result<()> {
        let image = ed.encode().map_err(io::Error::other)?;
        let stripped = without_secrets(&image);
        let (kind, path, source_at) = match ed.source.origin() {
            EditorSource::Radio { at, image } => ("radio", image, Some(at.clone())),
            EditorSource::File(p) => ("file", p, None),
            EditorSource::Draft { .. } => unreachable!("origin is never a draft"),
        };
        let meta = Meta {
            at: utc_stamp(SystemTime::now()),
            source_kind: kind.into(),
            source_path: path.to_string_lossy().into_owned(),
            source_sha256: ed.source_sha256.clone(),
            source_at,
        };
        let json = serde_json::to_vec_pretty(&meta).map_err(io::Error::other)?;

        create_private_dir(&self.dir)?;
        let (bin, js) = (self.bin(), self.json());
        let bin_p = write_partial(&bin, stripped.bytes())?;
        let js_p = match write_partial(&js, &json) {
            Ok(p) => p,
            Err(e) => {
                let _ = std::fs::remove_file(&bin_p);
                return Err(e);
            }
        };
        let commit = || -> io::Result<()> {
            remove_if_there(&js)?;
            std::fs::rename(&bin_p, &bin)?;
            std::fs::rename(&js_p, &js)
        };
        commit().inspect_err(|_| {
            let _ = std::fs::remove_file(&bin_p);
            let _ = std::fs::remove_file(&js_p);
        })
    }

    /// The draft on disk, if it reads as one; a broken one is ignored (and left where it is).
    pub fn offer(&self) -> Option<DraftInfo> {
        let (meta, _) = self.load().ok()?;
        let source = meta.source().ok()?;
        Some(DraftInfo {
            at: meta.at,
            source: source.describe(),
        })
    }

    fn load(&self) -> Result<(Meta, Image), String> {
        let json = std::fs::read(self.json()).map_err(|e| format!("current.json: {e}"))?;
        let meta: Meta = serde_json::from_slice(&json).map_err(|e| format!("current.json: {e}"))?;
        let bin = std::fs::read(self.bin()).map_err(|e| format!("current.bin: {e}"))?;
        if bin.len() < CODEPLUG_SPAN {
            return Err(format!(
                "current.bin: {} bytes, not a codeplug image",
                bin.len()
            ));
        }
        Ok((meta, Image::from_bytes(&bin)))
    }

    /// The editor the draft holds, dirty, its source `Draft { from }`. Its secrets come back from the source image
    /// when that still exists with the same SHA-256; otherwise it is [`Editor::keys_missing`].
    pub fn restore(&self) -> Result<Editor, String> {
        let (meta, image) = self.load()?;
        let from = meta.source()?;
        let mut cp = decode(&image);
        let keys_missing = match source_image(&meta) {
            Some(src) => restore_secrets(&mut cp, &src).is_err(),
            None => true,
        };
        Ok(Editor::with(
            cp,
            EditorSource::Draft {
                from: Box::new(from),
            },
            meta.source_sha256,
            None,
            keys_missing,
        ))
    }

    /// Removes the draft (after a save or a written write). Nothing there is not an error.
    pub fn clear(&self) {
        for p in [self.json(), self.bin()] {
            let _ = std::fs::remove_file(partial_path(&p));
            let _ = std::fs::remove_file(&p);
        }
    }
}

/// The source image `meta` names, loaded as the editor loads a file, when its SHA-256 is the one recorded.
fn source_image(meta: &Meta) -> Option<Image> {
    let bytes = std::fs::read(&meta.source_path).ok()?;
    let (img, _) = classify_file(&bytes).ok()?;
    (sha256_hex(img.bytes()) == meta.source_sha256).then_some(img)
}

fn remove_if_there(p: &Path) -> io::Result<()> {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Writes `bytes` to `<out>.partial` (a stale one from a crashed save is replaced: it is only ever ours), 0600,
/// synced.
fn write_partial(out: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let p = partial_path(out);
    remove_if_there(&p)?;
    let mut f = create_partial(&p)?;
    let done = f.write_all(bytes).and_then(|()| f.sync_all());
    if let Err(e) = done {
        let _ = std::fs::remove_file(&p);
        return Err(e);
    }
    Ok(p)
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)
}
