//! The flash journal (design 5.8): a small file in the data dir, written before the first sector of a write or restore
//! is sent and removed once the full verify has passed. While it is there the radio may hold a half-written
//! application; recovery (through the boot ROM, or a re-run) finds it, re-runs the same image, and takes the backup it
//! names as the backup gate's, because a fresh backup of a half-written radio is never a backup.
//!
//! `DATA_DIR/flash-journal.json`, mode 0600, replaced atomically (written beside it, then renamed): a reader sees the
//! old journal or the new one, never half of one. A journal that cannot be read is an error, never "no journal".

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The journal's file name in the data dir.
pub const FILE: &str = "flash-journal.json";
/// Its format id.
pub const FORMAT: &str = "dm32-tui-flash-journal/1";

/// An unfinished write or restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Journal {
    pub format: String,
    /// `write` (a firmware image) or `restore` (a backup's program memory).
    pub kind: String,
    /// SHA-256 of what was being put on the radio: the image file's bytes for a write, the bundle's whole
    /// `program-memory.bin` for a restore. A recovery re-runs only the same one.
    pub image_sha256: String,
    /// The plan's hash when the journal was written (a re-run plans again, from what the radio holds then).
    pub plan_hash: String,
    /// The backup bundle that satisfied the backup gate: on recovery it satisfies it again.
    pub bundle_path: PathBuf,
    /// The chip UID (`XXXXXXXX-XXXXXXXX-XXXXXXXX`) when the connection knew it.
    pub chip_uid: Option<String>,
    pub created: String,
    /// A failure a re-run must not erase (a changed bootloader): while set, every write and restore is refused until
    /// a person has looked and removed the journal by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
}

impl Journal {
    pub fn new_write(
        image_sha256: String,
        plan_hash: String,
        bundle_path: PathBuf,
        chip_uid: Option<String>,
    ) -> Journal {
        Journal::new("write", image_sha256, plan_hash, bundle_path, chip_uid)
    }

    pub fn new_restore(
        progmem_sha256: String,
        plan_hash: String,
        bundle_path: PathBuf,
        chip_uid: Option<String>,
    ) -> Journal {
        Journal::new("restore", progmem_sha256, plan_hash, bundle_path, chip_uid)
    }

    fn new(
        kind: &str,
        image_sha256: String,
        plan_hash: String,
        bundle_path: PathBuf,
        chip_uid: Option<String>,
    ) -> Journal {
        Journal {
            format: FORMAT.into(),
            kind: kind.into(),
            image_sha256,
            plan_hash,
            bundle_path,
            chip_uid,
            created: crate::bundle::now_iso(),
            failure: None,
        }
    }
}

/// Where the journal lives: the data dir (injectable, so tests never touch the real home).
#[derive(Debug, Clone)]
pub struct JournalStore {
    dir: PathBuf,
}

impl JournalStore {
    pub fn new(data_dir: impl Into<PathBuf>) -> JournalStore {
        JournalStore {
            dir: data_dir.into(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(FILE)
    }

    /// The journal, `None` when there is none. A file that is there but unreadable or not a journal is an error.
    pub fn load(&self) -> io::Result<Option<Journal>> {
        let bytes = match fs::read(self.path()) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let j: Journal = serde_json::from_slice(&bytes).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} is damaged ({e}): look at it before flashing again",
                    self.path().display()
                ),
            )
        })?;
        if j.format != FORMAT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: unknown format {:?}", self.path().display(), j.format),
            ));
        }
        Ok(Some(j))
    }

    /// Write (or replace) the journal: to `flash-journal.json.partial` (mode 0600), synced, then renamed over.
    pub fn save(&self, j: &Journal) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let partial = self.dir.join(format!("{FILE}.partial"));
        let _ = fs::remove_file(&partial);
        let mut o = OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let mut f = o.open(&partial)?;
        let body = serde_json::to_vec_pretty(j).map_err(io::Error::other)?;
        let r = f
            .write_all(&body)
            .and_then(|()| f.sync_all())
            .and_then(|()| fs::rename(&partial, self.path()));
        if r.is_err() {
            let _ = fs::remove_file(&partial);
        }
        r
    }

    /// Remove the journal; none there is fine.
    pub fn clear(&self) -> io::Result<()> {
        match fs::remove_file(self.path()) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}
