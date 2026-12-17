//! The codeplug editor's state (stage 8a1, spec §5.4): the model, edited only through the cell-level CSV API
//! (`dm32_codeplug::csv`), with whole-model undo/redo, a dirty flag, the live `validate` problems, and the
//! autosaved draft.
//!
//! **The secrets rule.** The draft never holds key bytes: it is the encoded model through
//! [`without_secrets`]. On restore the secrets are put back ([`restore_secrets`]) only from the source image
//! `current.json` names, and only when that image still has the SHA-256 it had when the editor opened it:
//! `restore_secrets` cannot tell a draft of another source from its own, so the hash is the guard. Otherwise the
//! restored editor is [`Editor::keys_missing`], and [`Editor::encode_for_write`] refuses it, so a model without its
//! keys is never handed to a write. The Codeplug tab refuses to save it to a file too (ruling R17): a saved file has no
//! mark that it lacks keys, so opening it again would make a normal editor of a stripped model.
//!
//! `restore_secrets` matches a channel's Basic Privacy key by channel number, so after an edit that moves one (a
//! renumber, a duplicate, a delete then a new record at that number) it would put back another channel's key, or
//! none, and still succeed: [`Draft::save`] checks, while the editor still holds the real keys, that a restore from
//! the source would give exactly the model's secrets, and records `keys_restorable: false` when it would not; such a
//! draft restores keys-missing (ruling R28).
//!
//! `without_secrets` leaves a settings area (the KV sector) alone when it is not Valid (unparseable, or of a newer
//! version), secrets and all, so the draft erases such an area to `0xFF` instead and records
//! `settings_area_blanked` (stage 8a2, spec §5.1); an Empty area is already erased and is not marked. On restore
//! the source's sector is spliced back into the draft image before the secrets are put back, from the same source
//! with the same SHA-256 check, and the R28 check at save tests that same splice; without the source the draft
//! restores keys-missing, its model holding an erased area.
//!
//! **The draft file is marked** ([`DRAFT_MAGIC`] first): `classify_file` refuses it, so a copy of it elsewhere is
//! never opened, shown or written as a codeplug (ruling R27).
//!
//! **The draft records its family** (`current.json` `family`, spec 8.3): restored, the model is read as the family it
//! was edited as, whatever the radio connected then runs, so a Write of it to a radio of the other family runs the
//! migration check. A draft from before R2 records none and is the fork's.
//!
//! **Every source is opened from its file** ([`Editor::open_path`]): the SHA-256 the draft records is of exactly the
//! image `classify_file` makes of that file's bytes, which is what the restore checks it against.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use dm32_codeplug::Family;
use dm32_codeplug::csv::{self, CellError, Changed, CsvTable};
use dm32_codeplug::image::{CODEPLUG_SPAN, Image};
use dm32_codeplug::keyring::{restore_secrets, same_secrets, without_secrets};
use dm32_codeplug::kv::{AreaState, KV_ADDR, KV_SIZE, parse_area};
use dm32_codeplug::model::{Codeplug, EditError, EncodeError, Member, decode};
use dm32_codeplug::validate::{Level, Problem, ProblemTable, ValidateOpts, validate};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::codeplug_cmd::{DRAFT_MAGIC, classify_file};
use crate::safe_write::{commit_no_replace, create_partial, exists_message, hex, partial_path};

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

    /// The image file the model came from (a radio read's `-from-radio.bin`, or the file); a restored draft's origin's.
    pub fn image_path(&self) -> &Path {
        match self.origin() {
            EditorSource::Radio { image, .. } => image,
            EditorSource::File(p) => p,
            EditorSource::Draft { .. } => unreachable!("origin is never a draft"),
        }
    }

    /// One line for the user: the file's path, or "radio at <time>".
    pub fn describe(&self) -> String {
        match self {
            EditorSource::Radio { at, .. } => {
                format!("radio at {}", super::local_time::from_utc_stamp(at))
            }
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
    /// That image, when the editor has it (a restored draft has it only when its SHA-256 still matches): what a draft
    /// restore would take the secrets from, so [`Draft::save`] can check the restore would be exact.
    source_image: Option<Image>,
    undo: std::collections::VecDeque<State>,
    redo: Vec<State>,
    next_rev: u64,
    /// The state last saved to a file or written to the radio; `None` when none is (a restored draft).
    saved: Option<u64>,
    keys_missing: bool,
    problems: Vec<Problem>,
}

/// The six tables 8a1 edits, as `validate` names them (an allow-list: a table `validate` adds later is not editable
/// until it is listed here).
fn editable(t: ProblemTable) -> bool {
    matches!(
        t,
        ProblemTable::Channels
            | ProblemTable::Zones
            | ProblemTable::Contacts
            | ProblemTable::RxLists
            | ProblemTable::DtmfContacts
            | ProblemTable::Aprs
    )
}

/// The image `path` holds, loaded as `codeplug --file` loads it, and the loader's warning.
fn load_image(path: &Path) -> Result<(Image, Option<String>), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    classify_file(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

impl Editor {
    /// An editor on `image` (the source's image as loaded), clean, reading it as firmware family `family`.
    pub fn open(image: Image, source: EditorSource, family: Family) -> Editor {
        let sha = sha256_hex(image.bytes());
        Editor::with(
            decode(&image, family),
            source,
            sha,
            Some(image),
            Some(0),
            false,
        )
    }

    /// An editor on the image file `source` names ([`EditorSource::image_path`]), loaded as `codeplug --file` loads
    /// it: the one way the Codeplug tab opens a codeplug (ruling R19), so the source's SHA-256 is of exactly the image
    /// a draft restore checks. With the loader's warning, if any. `Err`: the loader's message (a draft is not a
    /// source to open).
    pub fn open_path(
        source: EditorSource,
        family: Family,
    ) -> Result<(Editor, Option<String>), String> {
        if matches!(source, EditorSource::Draft { .. }) {
            return Err("a draft is restored, not opened".into());
        }
        let (image, warning) = load_image(source.image_path())?;
        Ok((Editor::open(image, source, family), warning))
    }

    fn with(
        cp: Codeplug,
        source: EditorSource,
        source_sha256: String,
        source_image: Option<Image>,
        saved: Option<u64>,
        keys_missing: bool,
    ) -> Editor {
        let mut ed = Editor {
            now: State { rev: 0, cp },
            source,
            source_sha256,
            source_image,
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

    /// Replaces the members of zone `row` (`CsvTable::Zones`) or RX list `row` (`CsvTable::RxLists`; `row` is the
    /// table row, mapped to the list's number): dangling members given as `Kept` stay. One undo step; no step and
    /// no dirty change when the members equal the current ones.
    pub fn set_members(
        &mut self,
        t: CsvTable,
        row: usize,
        members: Vec<Member>,
    ) -> Result<(), EditError> {
        self.step(|cp| match t {
            CsvTable::Zones => {
                let same = cp.zone_members(row).as_ref() == Some(&members);
                cp.set_zone_members(row, members)?;
                Ok(((), !same))
            }
            CsvTable::RxLists => {
                let number = cp
                    .rx_lists()
                    .get(row)
                    .ok_or(EditError::NoIndex {
                        what: "rx lists",
                        index: row,
                    })?
                    .number();
                let same = cp.rx_members(number).as_ref() == Some(&members);
                cp.set_rx_members(number, members)?;
                Ok(((), !same))
            }
            _ => Err(EditError::NoIndex {
                what: "member lists",
                index: row,
            }),
        })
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

    /// Names the model as it is now: [`Editor::mark_saved_at`] takes it back after an operation during which the
    /// model may have been edited further.
    pub fn revision(&self) -> u64 {
        self.now.rev
    }

    /// The model as it was at `rev` ([`Editor::revision`]) was written: dirty unless the model is that one now.
    pub fn mark_saved_at(&mut self, rev: u64) {
        self.saved = Some(rev);
    }

    /// The model's source is now `source` (after a write: the image written to the radio), its SHA-256 taken from that
    /// file as [`Editor::open_path`] takes it: the source and its hash change together (ruling R20), so a draft
    /// names the file its secrets come back from. `Err` (nothing changed): the file cannot be loaded.
    pub fn set_source(&mut self, source: EditorSource) -> Result<(), String> {
        if matches!(source, EditorSource::Draft { .. }) {
            return Err("a draft is not a source".into());
        }
        let (image, _) = load_image(source.image_path())?;
        self.source_sha256 = sha256_hex(image.bytes());
        self.source_image = Some(image);
        self.source = source;
        Ok(())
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

    /// The image of the model: the save path's encoder (`encode_in_place`) on a copy of the model. A keys-missing
    /// model encodes too, without its keys: the draft is made from it, and the Codeplug tab never saves it (R17).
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

/// `(y, m, d, H, M, S)` in UTC.
fn utc_parts(now: SystemTime) -> (i64, u32, u32, u64, u64, u64) {
    let secs = now
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (y, m, d) = crate::gates::civil_from_days(days as i64);
    (y, m, d, rem / 3600, rem / 60 % 60, rem % 60)
}

/// `YYYY-MM-DD HH:MM:SS UTC`.
pub fn utc_stamp(now: SystemTime) -> String {
    let (y, m, d, hh, mm, ss) = utc_parts(now);
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02} UTC")
}

/// `YYYYMMDDTHHMMSSZ`, for file names.
pub fn file_stamp(now: SystemTime) -> String {
    let (y, m, d, hh, mm, ss) = utc_parts(now);
    format!("{y:04}{m:02}{d:02}T{hh:02}{mm:02}{ss:02}Z")
}

/// What a draft offers on start: "Restore the draft from <at>?" of <source>.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftInfo {
    pub at: String,
    pub source: String,
    /// A restore gets its key bytes back (the source image is there, with its SHA-256); otherwise it is
    /// [`Editor::keys_missing`].
    pub keys_ok: bool,
    /// Why it cannot be restored, when `current.json` says something this build cannot read (a family it does not
    /// know): the offer says so and the files are left on disk.
    pub problem: Option<String>,
    /// `current.json` records no family (a draft from before R2): the restore asks which, f or u, and
    /// [`Draft::restore_as`] reads the answer.
    pub needs_family: bool,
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
    /// A restore from the source gives exactly the model's secrets (checked at save, ruling R28). Absent (no draft
    /// this build writes): false, so the draft restores keys-missing.
    #[serde(default)]
    keys_restorable: bool,
    /// The firmware family the model was read as: `fork` or `upstream` (spec 8.3: drafts record their family). Absent
    /// (a draft from before R2): not known, so a restore asks (never the fork's by default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    family: Option<String>,
    /// This save blanked bytes of a Bad or Newer settings area (stage 8a2): `current.bin`'s area is erased and a
    /// restore splices the source's back in. False for a Valid or Empty area, which is not blanked. Absent (a draft
    /// from before 8a2): false.
    #[serde(default)]
    settings_area_blanked: bool,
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

    /// The family the draft's model was read as; `None`: it records none.
    fn family(&self) -> Result<Option<Family>, String> {
        match self.family.as_deref() {
            None => Ok(None),
            Some("fork") => Ok(Some(Family::Fork)),
            Some("upstream") => Ok(Some(Family::Upstream)),
            Some(f) => Err(format!("current.json: unknown family {f:?}")),
        }
    }
}

/// The autosaved draft: `<dir>/current.bin` ([`DRAFT_MAGIC`], then the encoded model, secrets stripped) and
/// `<dir>/current.json` ([`Meta`]). The caller picks `dir`: `<data_dir>/drafts`, or `<data_dir>/sim/drafts` in sim
/// mode.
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
    /// another source's hash. `keys_restorable` is whether a restore from the editor's source image would give the
    /// model's secrets exactly; a keys-missing editor's never would.
    pub fn save(&self, ed: &Editor) -> io::Result<()> {
        let image = ed.encode().map_err(io::Error::other)?;
        let family = ed.cp().family();
        let (stripped, blanked) = draft_image(&image, family);
        let keys_restorable = !ed.keys_missing
            && ed
                .source_image
                .as_ref()
                .is_some_and(|src| restores_exactly(&stripped, src, &image, family, blanked));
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
            keys_restorable,
            family: Some(family.name().into()),
            settings_area_blanked: blanked,
        };
        let json = serde_json::to_vec_pretty(&meta).map_err(io::Error::other)?;

        create_private_dir(&self.dir)?;
        let (bin, js) = (self.bin(), self.json());
        let mut bytes = Vec::with_capacity(DRAFT_MAGIC.len() + stripped.bytes().len());
        bytes.extend_from_slice(DRAFT_MAGIC);
        bytes.extend_from_slice(stripped.bytes());
        let bin_p = write_partial(&bin, &bytes)?;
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

    /// The draft on disk, if it reads as one; a broken one is ignored (and left where it is). One whose family this
    /// build does not know is offered with that [`DraftInfo::problem`], so the user hears of it.
    pub fn offer(&self) -> Option<DraftInfo> {
        let (meta, image) = self.load().ok()?;
        let source = meta.source().ok()?;
        let (keys_ok, problem, needs_family) = match meta.family() {
            Ok(Some(family)) => (secrets_back(&meta, &image, family).is_some(), None, false),
            // the keys are checked as the family is answered; the offer's words go by the fork's reading
            Ok(None) => (
                secrets_back(&meta, &image, Family::Fork).is_some(),
                None,
                true,
            ),
            Err(e) => (false, Some(e), false),
        };
        Some(DraftInfo {
            at: super::local_time::from_utc_stamp(&meta.at),
            source: source.describe(),
            keys_ok,
            problem,
            needs_family,
        })
    }

    /// Where the draft's model came from, when `current.json` reads.
    pub fn source(&self) -> Option<EditorSource> {
        self.load().ok()?.0.source().ok()
    }

    fn load(&self) -> Result<(Meta, Image), String> {
        let json = std::fs::read(self.json()).map_err(|e| format!("current.json: {e}"))?;
        let meta: Meta = serde_json::from_slice(&json).map_err(|e| format!("current.json: {e}"))?;
        let file = std::fs::read(self.bin()).map_err(|e| format!("current.bin: {e}"))?;
        let bin = file
            .strip_prefix(DRAFT_MAGIC)
            .ok_or("current.bin: not a rf-tui draft (no draft header)")?;
        if bin.len() < CODEPLUG_SPAN {
            return Err(format!(
                "current.bin: {} bytes, not a codeplug image",
                bin.len()
            ));
        }
        Ok((meta, Image::from_bytes(bin)))
    }

    /// The editor the draft holds, dirty, its source `Draft { from }`. Its secrets come back from the source image
    /// when that still exists with the same SHA-256; otherwise it is [`Editor::keys_missing`].
    pub fn restore(&self) -> Result<Editor, String> {
        self.restore_with(None)
    }

    /// [`restore`](Self::restore) of a draft that records no family, read as `family` (the answer to f / u).
    pub fn restore_as(&self, family: Family) -> Result<Editor, String> {
        self.restore_with(Some(family))
    }

    fn restore_with(&self, asked: Option<Family>) -> Result<Editor, String> {
        let (meta, image) = self.load()?;
        let from = meta.source()?;
        let family = match (meta.family()?, asked) {
            (Some(f), _) => f,
            (None, Some(f)) => f,
            (None, None) => {
                return Err(
                    "current.json: the draft records no family; say which, fork or upstream".into(),
                );
            }
        };
        let (cp, keys_missing) = match secrets_back(&meta, &image, family) {
            Some(cp) => (cp, false),
            None => (decode(&image, family), true),
        };
        let source_image = source_image(&meta);
        let answered = meta.family.is_none();
        let mut meta = meta;
        if answered {
            // the answer is the draft's family from now on: a quit before any edit does not ask again
            meta.family = Some(family.name().into());
            let _ = self.put_meta(&meta);
        }
        Ok(Editor::with(
            cp,
            EditorSource::Draft {
                from: Box::new(from),
            },
            meta.source_sha256,
            source_image,
            None,
            keys_missing,
        ))
    }

    /// Rewrites `current.json` alone (`.partial` + rename, mode 0600), `current.bin` untouched. Best effort: a draft
    /// left without its family only asks again.
    fn put_meta(&self, meta: &Meta) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(meta).map_err(io::Error::other)?;
        let js = self.json();
        let p = write_partial(&js, &json)?;
        std::fs::rename(&p, &js).inspect_err(|_| {
            let _ = std::fs::remove_file(&p);
        })
    }

    /// Removes the draft (after a save or a written write). Nothing there is not an error.
    pub fn clear(&self) {
        for p in [self.json(), self.bin()] {
            let _ = std::fs::remove_file(partial_path(&p));
            let _ = std::fs::remove_file(&p);
        }
    }
}

/// The draft's model, read as `family`, with its secrets put back from its source image, when they can be: the draft
/// was saved as restorable (`keys_restorable`), and the source image is there with its SHA-256.
fn secrets_back(meta: &Meta, draft: &Image, family: Family) -> Option<Codeplug> {
    if !meta.keys_restorable {
        return None;
    }
    let src = source_image(meta)?;
    // an erased area where the source's is Bad or Newer, with no mark that it was blanked (a `current.json` from
    // before 8a2, or edited): never taken as the model's area
    if !meta.settings_area_blanked
        && area(draft).iter().all(|&b| b == 0xFF)
        && matches!(area_state(&src), AreaState::Bad | AreaState::Newer)
    {
        return None;
    }
    let mut cp = decode(&unblanked(draft, &src, meta.settings_area_blanked), family);
    restore_secrets(&mut cp, &src).ok()?;
    Some(cp)
}

/// The draft's image of `image`: [`without_secrets`], and then a settings area that is still not Valid (Bad or
/// Newer, which `without_secrets` leaves as it is, secrets and all) erased to `0xFF`. The bool: the erasing changed
/// bytes (an Empty area is already erased).
fn draft_image(image: &Image, family: Family) -> (Image, bool) {
    let mut out = without_secrets(image, family);
    let blanked = matches!(area_state(&out), AreaState::Bad | AreaState::Newer);
    if blanked {
        out.bytes_mut()[KV_ADDR..KV_ADDR + KV_SIZE].fill(0xFF);
    }
    (out, blanked)
}

/// The settings area (KV sector) of `img`.
fn area(img: &Image) -> &[u8] {
    &img.bytes()[KV_ADDR..KV_ADDR + KV_SIZE]
}

fn area_state(img: &Image) -> AreaState {
    parse_area(area(img).try_into().expect("a sector")).state
}

/// `draft` with the settings area of `src` copied in.
fn splice_area(draft: &Image, src: &Image) -> Image {
    let mut out = draft.clone();
    out.bytes_mut()[KV_ADDR..KV_ADDR + KV_SIZE].copy_from_slice(area(src));
    out
}

/// The draft image a restore decodes: with the source's settings area back when the draft's was blanked.
fn unblanked(draft: &Image, src: &Image, blanked: bool) -> Image {
    if blanked {
        splice_area(draft, src)
    } else {
        draft.clone()
    }
}

/// `stripped` (the draft's image, its settings area spliced back from `src` when `blanked`) with its secrets restored
/// from `src` encodes to an image with exactly the secrets of `model` (the model's own image), all read as `family`: a
/// restore would not put a key where the model has another, or none.
fn restores_exactly(
    stripped: &Image,
    src: &Image,
    model: &Image,
    family: Family,
    blanked: bool,
) -> bool {
    let mut cp = decode(&unblanked(stripped, src, blanked), family);
    restore_secrets(&mut cp, src).is_ok()
        && cp
            .encode_in_place()
            .is_ok_and(|img| same_secrets(&img, model))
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

/// Writes `image` to `out` as `codeplug read` writes its file: `<out>.partial` (created new, 0600), synced, then moved
/// to `out`, never over an existing `out` unless `replace` (the user said yes to overwriting it). A `.partial` already
/// there is refused, not removed (it may be someone's). `Err`: the reason, and nothing left behind.
pub fn save_image(out: &Path, image: &Image, replace: bool) -> Result<(), String> {
    let partial = partial_path(out);
    if !replace && std::fs::symlink_metadata(out).is_ok() {
        return Err(exists_message(out, false));
    }
    let mut f = match create_partial(&partial) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return Err(exists_message(&partial, false));
        }
        Err(e) => return Err(format!("{}: {e}", partial.display())),
    };
    let wrote = f.write_all(image.bytes()).and_then(|()| f.sync_all());
    drop(f);
    let done = wrote.and_then(|()| {
        if replace {
            std::fs::rename(&partial, out)
        } else {
            commit_no_replace(&partial, out)
        }
    });
    done.map_err(|e| {
        let _ = std::fs::remove_file(&partial);
        if e.kind() == io::ErrorKind::AlreadyExists {
            exists_message(out, false)
        } else {
            format!("{}: {e}", out.display())
        }
    })
}

/// Makes `dir` (and its parents) if missing, the last one mode 0700.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)
}
