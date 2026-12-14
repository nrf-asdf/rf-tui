//! The migration check's pending class (a) hits (R3 final review, ruling R9): `<data_dir>/migration-pending.json`.
//!
//! A cross-family dry run (or restore dry run) that found class (a) hits in the radio's codeplug records them here,
//! keyed by the SHA-256 of what would be put on the radio (the image; for a restore, the bundle's program memory) and
//! the radio's chip UID once the loader told it. The dry run sends the loader; when the radio's restart after it fails,
//! the loader stays running, and the next write of that image cannot read the codeplug (a real port's identify hears
//! nothing, so the radio's family is unknown; the simulator answers the loader-left-running probe). Such a write,
//! restore or recover of a recorded image refuses unless the hits are accepted (`--accept-clear-transmit`, or the typed
//! `clear N`). An entry goes when a write of its image accepts the hits or completes.
//!
//! Written atomically (`.partial`, mode 0600, synced, renamed over), as the flash journal is. A file that is there but
//! can't be read counts as recording every image (fail closed).

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const FILE: &str = "migration-pending.json";
const FORMAT: &str = "rftui-migration-pending/1";

/// One image's pending hits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Pending {
    pub(crate) image_sha256: String,
    /// The radio's chip UID, when the dry run's loader told it.
    pub(crate) radio_uid: Option<String>,
    /// The class (a) hits' row ids (`A1`, `U2`, ...), one per hit: their number is the `N` of `clear N`.
    pub(crate) class_a: Vec<String>,
    pub(crate) created: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    format: String,
    pending: Vec<Pending>,
}

/// `<data_dir>/migration-pending.json`.
pub(crate) struct PendingStore {
    dir: PathBuf,
}

/// An entry for `sha` that may be this radio's: the same image, and the same UID or one side not knowing it.
fn matches(p: &Pending, sha: &str, uid: Option<&str>) -> bool {
    p.image_sha256 == sha
        && match (p.radio_uid.as_deref(), uid) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
}

impl PendingStore {
    pub(crate) fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.to_path_buf(),
        }
    }

    pub(crate) fn path(&self) -> PathBuf {
        self.dir.join(FILE)
    }

    fn load(&self) -> io::Result<File> {
        let bytes = match fs::read(self.path()) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(File::default()),
            Err(e) => return Err(e),
        };
        let f: File = serde_json::from_slice(&bytes).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is damaged ({e})", self.path().display()),
            )
        })?;
        if f.format != FORMAT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: unknown format {:?}", self.path().display(), f.format),
            ));
        }
        Ok(f)
    }

    fn save(&self, f: &File) -> io::Result<()> {
        if f.pending.is_empty() {
            return match fs::remove_file(self.path()) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        fs::create_dir_all(&self.dir)?;
        let partial = self.dir.join(format!("{FILE}.partial"));
        let _ = fs::remove_file(&partial);
        let mut o = OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let mut file = o.open(&partial)?;
        let body = serde_json::to_vec_pretty(f).map_err(io::Error::other)?;
        let r = file
            .write_all(&body)
            .and_then(|()| file.sync_all())
            .and_then(|()| fs::rename(&partial, self.path()));
        if r.is_err() {
            let _ = fs::remove_file(&partial);
        }
        r
    }

    /// The entry recorded for `sha` that may be this radio's (`uid` `None`: not known yet). `Err`: the file is there
    /// but can't be read, which the caller treats as a record (fail closed).
    pub(crate) fn find(&self, sha: &str, uid: Option<&str>) -> io::Result<Option<Pending>> {
        Ok(self
            .load()?
            .pending
            .into_iter()
            .find(|p| matches(p, sha, uid)))
    }

    /// Record `class_a` for `sha` (and `uid`): replaces what was recorded for that image and radio, and an entry for
    /// the image whose UID was not known.
    pub(crate) fn record(&self, sha: &str, uid: Option<&str>, class_a: &[&str]) -> io::Result<()> {
        let mut f = self.load()?;
        f.format = FORMAT.to_string();
        f.pending.retain(|p| {
            !(p.image_sha256 == sha && (p.radio_uid.is_none() || p.radio_uid.as_deref() == uid))
        });
        f.pending.push(Pending {
            image_sha256: sha.to_string(),
            radio_uid: uid.map(str::to_string),
            class_a: class_a.iter().map(|s| s.to_string()).collect(),
            created: dm32_flash::bundle::now_iso(),
        });
        self.save(&f)
    }

    /// Drop every entry for `sha` that may be this radio's (accepted, or the write completed). None there is fine.
    pub(crate) fn clear(&self, sha: &str, uid: Option<&str>) -> io::Result<()> {
        if !self.path().exists() {
            return Ok(());
        }
        let mut f = self.load()?;
        let before = f.pending.len();
        f.pending.retain(|p| !matches(p, sha, uid));
        if f.pending.len() == before {
            return Ok(());
        }
        self.save(&f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rftui-pending-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn record_find_clear() {
        let d = scratch("rfc");
        let s = PendingStore::new(&d);
        assert_eq!(s.find("aa", None).unwrap(), None);
        s.record("aa", None, &["A1", "A2"]).unwrap();
        // the UID once the loader told it replaces the UID-less entry
        s.record("aa", Some("1-2-3"), &["A1", "A2"]).unwrap();
        s.record("bb", Some("9-9-9"), &["U2"]).unwrap();
        let p = s.find("aa", None).unwrap().unwrap();
        assert_eq!(p.radio_uid.as_deref(), Some("1-2-3"));
        assert_eq!(p.class_a, vec!["A1", "A2"]);
        assert_eq!(s.find("aa", Some("4-5-6")).unwrap(), None, "another radio");
        assert!(s.find("bb", None).unwrap().is_some());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(s.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        s.clear("aa", Some("1-2-3")).unwrap();
        assert_eq!(s.find("aa", None).unwrap(), None);
        s.clear("bb", None).unwrap();
        assert!(!s.path().exists(), "the last entry gone: the file gone");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn damaged_file_is_an_error() {
        let d = scratch("damaged");
        fs::create_dir_all(&d).unwrap();
        let s = PendingStore::new(&d);
        fs::write(s.path(), b"{not json").unwrap();
        assert!(s.find("aa", None).is_err());
        let _ = fs::remove_dir_all(&d);
    }
}
