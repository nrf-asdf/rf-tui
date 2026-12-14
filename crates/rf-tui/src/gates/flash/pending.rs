//! The migration check's pending class (a) hits (R3 final review, rulings R9, R12, R14):
//! `<data_dir>/migration-pending.json`.
//!
//! A cross-family dry run (or restore dry run) that found class (a) hits in the radio's codeplug records them here,
//! keyed by what the hazard is about: the radio (its chip UID once the loader told it) and the family its codeplug
//! would be read as (the target family). Not by the image: any image of that family reads the codeplug the same way.
//! The dry run sends the loader; when the radio's restart after it fails, the loader stays running, and the next
//! install cannot read the codeplug (a real port's identify hears nothing, so the radio's family is unknown; the
//! simulator answers the loader-left-running probe). Such a write, restore or recover to that family refuses while a
//! record matches (the same target family and the same UID, or either UID unknown: fail closed) unless the hits are
//! accepted (`--accept-clear-transmit`, or the typed `clear N`). Completing an install never clears a record (ruling
//! R14). A run that showed records and had their hits accepted drops exactly those records, by id (ruling R15); a
//! write that read and checked this radio's codeplug itself drops the records with the connected UID, once the loader
//! told it (none when the connection has no UID).
//!
//! Written atomically (a partial of this writer's own, mode 0600, synced, renamed over, the directory synced), as the
//! flash journal is; every load-modify-save holds an exclusive advisory lock on `migration-pending.lock` beside it, so
//! two runs at once never lose a record (a lock not had within [`LOCK_WAIT`] is an error: the caller fails closed). A file that is there but can't be read refuses every install that can't run the check, naming
//! the file to delete after checking the radio's codeplug.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use dm32_codeplug::Family;
use serde::{Deserialize, Serialize};

const FILE: &str = "migration-pending.json";
const FORMAT: &str = "rftui-migration-pending/2";
const LOCK: &str = "migration-pending.lock";
/// How long a run waits for another's lock on the record file.
pub(crate) const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// One dry run's pending hits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Pending {
    /// This record's own id (which dry run made it), so adding the UID later replaces only it.
    pub(crate) id: String,
    /// The radio's chip UID, when the dry run's loader told it.
    pub(crate) radio_uid: Option<String>,
    /// The family the codeplug would be read as (`Family::name`: `fork`, `upstream`).
    pub(crate) to: String,
    /// The class (a) hits' row ids (`A1`, `U2`, ...), one per hit, for the message; their number is the `N` of
    /// `clear N`.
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

/// A unique name for this process and call (records' ids, partial files).
fn unique() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{}-{t}-{n}", std::process::id())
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
        let f: File = serde_json::from_slice(&bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("damaged: {e}")))?;
        if f.format != FORMAT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown format {:?}", f.format),
            ));
        }
        Ok(f)
    }

    fn save(&self, f: &File) -> io::Result<()> {
        if f.pending.is_empty() {
            return match fs::remove_file(self.path()) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => sync_dir(&self.dir),
            };
        }
        fs::create_dir_all(&self.dir)?;
        // this writer's own partial: two runs on one machine never write into each other's
        let partial = self.dir.join(format!("{FILE}.{}.partial", unique()));
        let mut o = OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let mut file = o.open(&partial)?;
        let body = serde_json::to_vec_pretty(f).map_err(io::Error::other)?;
        let r = file
            .write_all(&body)
            .and_then(|()| file.sync_all())
            .and_then(|()| fs::rename(&partial, self.path()))
            .and_then(|()| sync_dir(&self.dir));
        if r.is_err() {
            let _ = fs::remove_file(&partial);
        }
        r
    }

    /// `f` with the exclusive lock on [`LOCK`] held (created, 0600, if missing): waited for up to [`LOCK_WAIT`], then
    /// an error.
    fn locked<R>(&self, f: impl FnOnce() -> io::Result<R>) -> io::Result<R> {
        fs::create_dir_all(&self.dir)?;
        let path = self.dir.join(LOCK);
        let mut o = OpenOptions::new();
        o.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let lock = o.open(&path)?;
        let until = std::time::Instant::now() + LOCK_WAIT;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < until => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(fs::TryLockError::WouldBlock) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!(
                            "{} is held by another run for over {} s",
                            path.display(),
                            LOCK_WAIT.as_secs()
                        ),
                    ));
                }
                Err(fs::TryLockError::Error(e)) => return Err(e),
            }
        }
        // the lock goes with the file handle, also on an early return or a panic
        f()
    }

    /// Every record that may be about this install: target family `to`, and the same UID or either side not knowing
    /// it (`uid` `None`: not known yet). `Err`: the file is there but can't be read (the caller refuses).
    pub(crate) fn find(&self, to: Family, uid: Option<&str>) -> io::Result<Vec<Pending>> {
        Ok(self
            .load()?
            .pending
            .into_iter()
            .filter(|p| {
                p.to == to.name()
                    && match (p.radio_uid.as_deref(), uid) {
                        (Some(a), Some(b)) => a == b,
                        _ => true,
                    }
            })
            .collect())
    }

    /// Record a dry run's class (a) hits for target family `to` (UID not known yet); every other record stays. The
    /// new record's id, for [`Self::set_uid`].
    pub(crate) fn record(&self, to: Family, class_a: &[&str]) -> io::Result<String> {
        self.locked(|| self.record_locked(to, class_a))
    }

    fn record_locked(&self, to: Family, class_a: &[&str]) -> io::Result<String> {
        let mut f = self.load()?;
        f.format = FORMAT.to_string();
        let id = unique();
        f.pending.push(Pending {
            id: id.clone(),
            radio_uid: None,
            to: to.name().to_string(),
            class_a: class_a.iter().map(|s| s.to_string()).collect(),
            created: dm32_flash::bundle::now_iso(),
        });
        self.save(&f)?;
        Ok(id)
    }

    /// The loader told the radio's UID: record `id` (this run's) gets it, and an older record of the same radio and
    /// target family is replaced by it. Other radios' records, and UID-less ones, stay.
    pub(crate) fn set_uid(&self, id: &str, uid: &str) -> io::Result<()> {
        self.locked(|| self.set_uid_locked(id, uid))
    }

    fn set_uid_locked(&self, id: &str, uid: &str) -> io::Result<()> {
        let mut f = self.load()?;
        let Some(to) = f.pending.iter().find(|p| p.id == id).map(|p| p.to.clone()) else {
            return Ok(());
        };
        f.pending
            .retain(|p| p.id == id || !(p.to == to && p.radio_uid.as_deref() == Some(uid)));
        for p in f.pending.iter_mut().filter(|p| p.id == id) {
            p.radio_uid = Some(uid.to_string());
        }
        self.save(&f)
    }

    /// Drop the records of target family `to` whose UID is exactly `uid` (a write that read and checked that radio's
    /// codeplug itself, ruling R14; UID-less records never go this way). None there is fine.
    pub(crate) fn clear(&self, to: Family, uid: &str) -> io::Result<()> {
        self.drop_where(|p| p.to == to.name() && p.radio_uid.as_deref() == Some(uid))
    }

    /// Drop exactly the records with these ids (the ones a run showed and had accepted, ruling R15); others stay,
    /// those written since among them.
    pub(crate) fn clear_ids(&self, ids: &[String]) -> io::Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        self.drop_where(|p| ids.contains(&p.id))
    }

    fn drop_where(&self, gone: impl Fn(&Pending) -> bool) -> io::Result<()> {
        if !self.path().exists() {
            return Ok(());
        }
        self.locked(|| {
            let mut f = self.load()?;
            let before = f.pending.len();
            f.pending.retain(|p| !gone(p));
            if f.pending.len() == before {
                return Ok(());
            }
            self.save(&f)
        })
    }
}

/// The directory's entry for the renamed file made durable.
fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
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

    fn uids(s: &PendingStore) -> Vec<(Option<String>, String)> {
        s.load()
            .unwrap()
            .pending
            .into_iter()
            .map(|p| (p.radio_uid, p.to))
            .collect()
    }

    #[test]
    fn keyed_by_radio_and_target_family() {
        let d = scratch("keys");
        let s = PendingStore::new(&d);
        assert!(s.find(Family::Upstream, None).unwrap().is_empty());
        let x = s.record(Family::Upstream, &["A1", "A2"]).unwrap();
        s.set_uid(&x, "1-2-3").unwrap();
        let p = s.find(Family::Upstream, None).unwrap().remove(0);
        assert_eq!(p.radio_uid.as_deref(), Some("1-2-3"));
        assert_eq!(p.class_a, vec!["A1", "A2"]);
        assert_eq!(s.find(Family::Upstream, Some("1-2-3")).unwrap().len(), 1);
        assert!(
            s.find(Family::Upstream, Some("4-5-6")).unwrap().is_empty(),
            "another radio"
        );
        assert!(
            s.find(Family::Fork, None).unwrap().is_empty(),
            "another family"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(s.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// Ruling R12 (c): a record without a UID drops nothing; adding the UID replaces only this radio's older one.
    #[test]
    fn records_never_drop_other_radios() {
        let d = scratch("keep");
        let s = PendingStore::new(&d);
        let y = s.record(Family::Upstream, &["A1"]).unwrap();
        s.set_uid(&y, "Y").unwrap();
        let unknown = s.record(Family::Upstream, &["A2"]).unwrap();
        let x1 = s.record(Family::Upstream, &["A1"]).unwrap();
        s.set_uid(&x1, "X").unwrap();
        let x2 = s.record(Family::Upstream, &["A1", "A2"]).unwrap();
        s.set_uid(&x2, "X").unwrap();
        let mut got = uids(&s);
        got.sort();
        assert_eq!(
            got,
            vec![
                (None, "upstream".to_string()),
                (Some("X".to_string()), "upstream".to_string()),
                (Some("Y".to_string()), "upstream".to_string()),
            ]
        );
        let _ = unknown;
        let _ = fs::remove_dir_all(&d);
    }

    /// Ruling R14: clearing for X keeps Y's and the UID-less record; ruling R15: clearing by id drops exactly those.
    #[test]
    fn clear_only_this_radios_or_these_ids() {
        let d = scratch("clear");
        let s = PendingStore::new(&d);
        for who in ["X", "Y"] {
            let id = s.record(Family::Upstream, &["A1"]).unwrap();
            s.set_uid(&id, who).unwrap();
        }
        let a = s.record(Family::Upstream, &["A1"]).unwrap();
        let b = s.record(Family::Upstream, &["A2"]).unwrap();
        s.clear(Family::Upstream, "X").unwrap();
        s.clear(Family::Fork, "Y").unwrap();
        let mut got = uids(&s);
        got.sort();
        assert_eq!(
            got,
            vec![
                (None, "upstream".to_string()),
                (None, "upstream".to_string()),
                (Some("Y".to_string()), "upstream".to_string())
            ]
        );
        s.clear_ids(&[a]).unwrap();
        let left = s.find(Family::Upstream, None).unwrap();
        assert_eq!(left.len(), 2);
        assert!(left.iter().any(|p| p.id == b), "only the id given goes");
        s.clear_ids(&[b]).unwrap();
        s.clear(Family::Upstream, "Y").unwrap();
        assert!(!s.path().exists(), "the last record gone: the file gone");
        let leftovers: Vec<_> = fs::read_dir(&d)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != LOCK)
            .collect();
        assert!(leftovers.is_empty(), "no partial left: {leftovers:?}");
        let _ = fs::remove_dir_all(&d);
    }

    /// Ruling R14: two runs recording at once lose nothing (each load-modify-save holds the lock).
    #[test]
    fn concurrent_records_all_kept() {
        let d = scratch("concurrent");
        let per = 25;
        std::thread::scope(|sc| {
            for _ in 0..4 {
                sc.spawn(|| {
                    let s = PendingStore::new(&d);
                    for _ in 0..per {
                        s.record(Family::Upstream, &["A1"]).unwrap();
                    }
                });
            }
        });
        assert_eq!(uids(&PendingStore::new(&d)).len(), 4 * per);
        let _ = fs::remove_dir_all(&d);
    }

    /// A lock held by another run past [`LOCK_WAIT`]: an error, nothing changed (the caller fails closed).
    #[test]
    fn lock_held_elsewhere_is_an_error() {
        let d = scratch("held");
        fs::create_dir_all(&d).unwrap();
        let s = PendingStore::new(&d);
        let other = fs::File::create(d.join(LOCK)).unwrap();
        other.lock().unwrap();
        let t0 = std::time::Instant::now();
        let e = s.record(Family::Upstream, &["A1"]).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut, "{e}");
        assert!(t0.elapsed() >= LOCK_WAIT);
        assert!(!s.path().exists(), "nothing recorded");
        drop(other);
        s.record(Family::Upstream, &["A1"]).unwrap();
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn damaged_or_unknown_file_is_an_error() {
        let d = scratch("damaged");
        fs::create_dir_all(&d).unwrap();
        let s = PendingStore::new(&d);
        fs::write(s.path(), b"{not json").unwrap();
        assert!(s.find(Family::Upstream, None).is_err());
        fs::write(
            s.path(),
            br#"{"format":"rftui-migration-pending/1","pending":[]}"#,
        )
        .unwrap();
        assert!(s.find(Family::Upstream, None).is_err());
        let _ = fs::remove_dir_all(&d);
    }
}
