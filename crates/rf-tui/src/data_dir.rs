//! The data dir: where it is, and the one-time move of an old dir (`radiofoundry-tui`, or the older `dm32-tui`) into
//! it (spec §5.2, rulings §8.2 and §8.6).
//!
//! `$HOME/.local/share/rf-tui` (`%LOCALAPPDATA%\rf-tui` on Windows). Layout: `radios/<UID>/backups/`,
//! `unsorted/backups/`, and shared `codeplugs/`, `firmware/`, `images/`, `drafts/`, `sim/`, `sim-upstream/`, `bench.jsonl`,
//! `flash-journal.json`.
//!
//! The chain: of the old dirs ([`OLD_NAMES`], newest name first), [`old_base`] picks the one to migrate from: the
//! first holding a flash journal (R1's rule: a pending write or recovery keeps its dir), else the first that is a dir,
//! else the first name. Only that one is moved or kept in use; the other old dir, if there is one, is left as it is
//! with a notice ([`other_old`]).
//!
//! [`migrate_at_start`] runs once, from `main`, before anything reads the dir, and fixes the dir for the rest of the
//! process ([`data_dir`]). Old only: the dir is moved (one rename; across filesystems a copy into a staging dir, every
//! file's bytes checked, the staging dir renamed into place, then the old tree removed), then `backups/` is sorted:
//! flash bundles by their `backup.json` chip UID into `radios/<UID>/backups/`, everything else into
//! `unsorted/backups/`. Nothing is ever overwritten: a name already taken gets `-2`, `-3`, ... before its extension.
//! The same sort runs on every start over a `backups/` left in the new dir (an interrupted sort; ruling R3), except
//! while that dir holds a flash journal.
//! A failure before the new dir is in place removes the partial copy and leaves the old dir as it was, and the old dir
//! stays the data dir. The old dir is never moved while it holds a flash journal (§8.2, the top-level one or `sim/`'s):
//! it stays the data dir, even beside a new one, until the pending write or recovery is finished. Both dirs and no
//! journal: the new one is used, the old one left alone, with a notice naming it. One migration at a time: a start
//! that finds another's lock (`NEW.migrating.lock`) leaves both dirs alone.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The tool's data dir name.
pub const NAME: &str = "rf-tui";
/// The data dir's earlier names, newest first: the one to migrate from is picked among them ([`old_base`]).
pub const OLD_NAMES: [&str; 2] = ["radiofoundry-tui", "dm32-tui"];
/// The flash journal, at the top of the data dir (and of its `sim/`).
pub const JOURNAL: &str = "flash-journal.json";
/// Where a cross-filesystem copy is built before it is renamed into place (a sibling of the new dir).
const STAGING_SUFFIX: &str = ".migrating";
/// Held (created exclusively) for the whole of a migration: a sibling of the new dir.
const LOCK_SUFFIX: &str = ".migrating.lock";

/// The data dir [`migrate_at_start`] settled on, for the rest of the process.
static RESOLVED: OnceLock<PathBuf> = OnceLock::new();

/// `HOME` (`LOCALAPPDATA` on Windows): what [`base`] and [`old_base`] are under.
fn root() -> Option<PathBuf> {
    let var = if cfg!(windows) {
        "LOCALAPPDATA"
    } else {
        "HOME"
    };
    std::env::var_os(var).map(PathBuf::from)
}

fn under(home: &Path, name: &str) -> PathBuf {
    if cfg!(windows) {
        home.join(name)
    } else {
        home.join(".local").join("share").join(name)
    }
}

fn sibling(new: &Path, suffix: &str) -> PathBuf {
    let mut s = new.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// The data dir under `home`: `home/.local/share/rf-tui` (Windows: `home` is `LOCALAPPDATA`, and the dir is
/// `home\rf-tui`).
pub fn base(home: &Path) -> PathBuf {
    under(home, NAME)
}

/// The old data dir under `home` to migrate from, as [`base`] is placed: the first of [`OLD_NAMES`] holding a flash
/// journal, else the first that is a dir, else `OLD_NAMES[0]` (none there).
pub fn old_base(home: &Path) -> PathBuf {
    let all: Vec<PathBuf> = OLD_NAMES.iter().map(|n| under(home, n)).collect();
    all.iter()
        .find(|d| journal_in(d).is_some())
        .or_else(|| all.iter().find(|d| d.is_dir()))
        .unwrap_or(&all[0])
        .clone()
}

/// The old dir under `home` other than `chosen` (what [`old_base`] returned), if it exists: left as it is.
pub fn other_old(home: &Path, chosen: &Path) -> Option<PathBuf> {
    OLD_NAMES
        .iter()
        .map(|n| under(home, n))
        .find(|d| d != chosen && fs::symlink_metadata(d).is_ok())
}

/// The flash journal `dir` holds (`flash-journal.json` or `sim/flash-journal.json`), if any.
fn journal_in(dir: &Path) -> Option<PathBuf> {
    [
        dir.join(JOURNAL),
        dir.join("sim").join(JOURNAL),
        dir.join("sim-upstream").join(JOURNAL),
    ]
    .into_iter()
    .find(|p| fs::symlink_metadata(p).is_ok())
}

/// Which of the two is the data dir: `old` while it holds a flash journal (§8.2, even when `new` exists); else `new`
/// if it exists; else `old` if it exists (a migration that failed or was skipped: never a fresh `new` beside an intact
/// `old`); else `new`.
pub fn in_use(old: &Path, new: &Path) -> PathBuf {
    let old_there = old.is_dir();
    if old_there && journal_in(old).is_some() {
        old.to_path_buf()
    } else if fs::symlink_metadata(new).is_ok() || !old_there {
        new.to_path_buf()
    } else {
        old.to_path_buf()
    }
}

/// The data dir: the one [`migrate_at_start`] settled on for this process; before that (or without it: tests calling
/// the library), [`in_use`] of the dirs under `HOME` (`LOCALAPPDATA`). `None` without either.
pub fn data_dir() -> Option<PathBuf> {
    if let Some(d) = RESOLVED.get() {
        return Some(d.clone());
    }
    root().map(|r| in_use(&old_base(&r), &base(&r)))
}

/// A radio's backups: `DATA/radios/<UID>/backups`, the UID as `chip UID` prints it.
pub fn radio_backups(data: &Path, uid: &str) -> PathBuf {
    data.join("radios").join(uid).join("backups")
}

/// Backups whose radio cannot be told: `DATA/unsorted/backups`.
pub fn unsorted_backups(data: &Path) -> PathBuf {
    data.join("unsorted").join("backups")
}

/// What a [`migrate`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Migration {
    /// The old dir was moved to the new one.
    pub moved_dir: bool,
    /// Each file of the old `backups/` (its path in the old dir) and where it is now.
    pub sorted: Vec<(PathBuf, PathBuf)>,
    /// One line each, for stderr.
    pub notices: Vec<String>,
}

/// The filesystem steps a migration takes, injectable so the cross-filesystem path and its failures are testable on
/// one disk.
#[derive(Clone, Copy)]
pub struct MigrateOps {
    /// Moves the whole dir: [`fs::rename`]. A [`io::ErrorKind::CrossesDevices`] error takes the copy path.
    pub rename: fn(&Path, &Path) -> io::Result<()>,
    /// Copies one file on the copy path: [`fs::copy`].
    pub copy_file: fn(&Path, &Path) -> io::Result<u64>,
}

impl MigrateOps {
    pub fn real() -> Self {
        Self {
            rename: |a, b| fs::rename(a, b),
            copy_file: |a, b| fs::copy(a, b),
        }
    }
}

/// [`migrate`] of the dirs under `HOME` (`LOCALAPPDATA`), then the data dir fixed for the rest of the process
/// ([`in_use`] after it: the old dir after a failure). Never stops the tool: the caller prints the notices, or the
/// error (which moved nothing), and goes on. Called once from `main`.
pub fn migrate_at_start() -> Result<Migration, String> {
    let Some(r) = root() else {
        return Ok(Migration::default());
    };
    let (old, new) = (old_base(&r), base(&r));
    let other = other_old(&r, &old);
    let mut result = migrate(&old, &new);
    if let (Ok(m), Some(o)) = (&mut result, other) {
        m.notices.push(format!(
            "{} (an older data folder) was left as it is; {} is in use",
            o.display(),
            in_use(&old, &new).display()
        ));
    }
    let _ = RESOLVED.set(in_use(&old, &new));
    result
}

/// Moves `old` to `new` and sorts its backups (module docs), with the real filesystem steps.
pub fn migrate(old: &Path, new: &Path) -> Result<Migration, String> {
    migrate_with(old, new, &MigrateOps::real())
}

/// The migration lock: `NEW.migrating.lock`, created exclusively, removed on drop.
struct Lock(PathBuf);

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// [`migrate`] with the given filesystem steps. `Err` only when nothing was moved: the old dir is then as it was.
pub fn migrate_with(old: &Path, new: &Path, ops: &MigrateOps) -> Result<Migration, String> {
    let mut m = Migration::default();
    if !old.is_dir() {
        sort_leftover(new, &mut m);
        return Ok(m);
    }
    let (o, n) = (old.display(), new.display());
    if let Some(j) = journal_in(old) {
        let then = if fs::symlink_metadata(new).is_ok() {
            format!("{n}, which exists too, is used on a later start once the journal is gone")
        } else {
            format!("the data dir moves to {n} on a later start, once the journal is gone")
        };
        m.notices.push(format!(
            "the data dir stays {o} for now: it holds a flash journal ({}); finish the pending flash write or \
             recovery first; {then}.",
            j.display()
        ));
        return Ok(m);
    }
    if fs::symlink_metadata(new).is_ok() {
        m.notices.push(format!(
            "using the data dir {n}; the old data dir {o} is left as it is (move what you need, then remove it)."
        ));
        sort_leftover(new, &mut m);
        return Ok(m);
    }

    if let Some(parent) = new.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}; nothing was moved", parent.display()))?;
    }
    let lock_path = sibling(new, LOCK_SUFFIX);
    let _lock = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path)
    {
        Ok(_) => Lock(lock_path),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            m.notices.push(format!(
                "the data dir was not moved: another rf-tui is moving it ({} exists). If none is \
                 running, remove that file; it moves on a later start.",
                lock_path.display()
            ));
            return Ok(m);
        }
        Err(e) => {
            return Err(format!(
                "cannot create the migration lock {}: {e}; nothing was moved",
                lock_path.display()
            ));
        }
    };
    // under the lock, again: another start may have finished the move meanwhile
    if !old.is_dir() || fs::symlink_metadata(new).is_ok() {
        return Ok(m);
    }

    match (ops.rename)(old, new) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            if let Some(left) = copy_move(old, new, ops)? {
                m.notices.push(left);
            }
        }
        Err(e) => {
            return Err(format!(
                "cannot move the data dir {o} to {n}: {e}; nothing was moved"
            ));
        }
    }
    m.moved_dir = true;

    for rel in [
        "drafts/current.json",
        "sim/drafts/current.json",
        "sim-upstream/drafts/current.json",
    ] {
        if let Err(e) = rewrite_draft(&new.join(rel), old, new) {
            m.notices.push(format!(
                "{}: could not point its source at {n} ({e}); the draft's source may need to be opened again",
                new.join(rel).display()
            ));
        }
    }

    sort_backups(old, new, &mut m);
    let filed = m
        .sorted
        .iter()
        .filter(|(_, to)| to.starts_with(new.join("radios")))
        .count();
    let unsorted = m.sorted.len() - filed;
    m.notices.insert(
        0,
        format!(
            "moved the data dir {o} to {n}; backups: {filed} filed by radio (radios/<UID>/backups), {unsorted} in \
             unsorted/backups"
        ),
    );
    Ok(m)
}

/// The cross-filesystem move: copy into `NEW.migrating`, check every file's bytes, rename it to `new`, remove `old`.
/// Any failure before the rename removes the staging dir and leaves `old` untouched. `Ok(Some(..))` when `old` could
/// not be removed afterwards (the new dir is complete; the notice says so).
fn copy_move(old: &Path, new: &Path, ops: &MigrateOps) -> Result<Option<String>, String> {
    let staging = sibling(new, STAGING_SUFFIX);
    // ours (the lock is held), from a run that stopped before its rename (the old dir is still whole): built again
    // from scratch
    if fs::symlink_metadata(&staging).is_ok() {
        fs::remove_dir_all(&staging).map_err(|e| {
            format!(
                "cannot remove the earlier partial copy {}: {e}; nothing was moved",
                staging.display()
            )
        })?;
    }
    let result = copy_tree(old, &staging, ops)
        .and_then(|()| verify_tree(old, &staging))
        .and_then(|()| fs::rename(&staging, new).map_err(|e| format!("{}: {e}", new.display())));
    if let Err(e) = result {
        let _ = fs::remove_dir_all(&staging);
        return Err(format!(
            "cannot copy the data dir {} to {} ({e}); the partial copy was removed and {} is left as it was",
            old.display(),
            new.display(),
            old.display()
        ));
    }
    Ok(fs::remove_dir_all(old).err().map(|e| {
        format!(
            "{} was copied to {} and checked, but could not be removed ({e}): remove it yourself",
            old.display(),
            new.display()
        )
    }))
}

fn copy_tree(from: &Path, to: &Path, ops: &MigrateOps) -> Result<(), String> {
    let at = |p: &Path, e: io::Error| format!("{}: {e}", p.display());
    let meta = fs::symlink_metadata(from).map_err(|e| at(from, e))?;
    fs::create_dir(to).map_err(|e| at(to, e))?;
    for entry in fs::read_dir(from).map_err(|e| at(from, e))? {
        let entry = entry.map_err(|e| at(from, e))?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let ty = entry.file_type().map_err(|e| at(&src, e))?;
        if ty.is_dir() {
            copy_tree(&src, &dst, ops)?;
        } else if ty.is_file() {
            (ops.copy_file)(&src, &dst).map_err(|e| at(&src, e))?;
        } else if ty.is_symlink() {
            copy_symlink(&src, &dst).map_err(|e| at(&src, e))?;
        } else {
            return Err(format!("{}: not a file, a dir or a symlink", src.display()));
        }
    }
    // last, so a read-only dir is still written into first
    fs::set_permissions(to, meta.permissions()).map_err(|e| at(to, e))
}

#[cfg(unix)]
fn copy_symlink(src: &Path, dst: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(src)?, dst)
}

#[cfg(not(unix))]
fn copy_symlink(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::other("a symlink cannot be copied here"))
}

/// Every entry of `a` is in `b` with the same kind, files with the same bytes, symlinks with the same target, and
/// `b` holds nothing else.
fn verify_tree(a: &Path, b: &Path) -> Result<(), String> {
    let at = |p: &Path, e: io::Error| format!("{}: {e}", p.display());
    let names = |d: &Path| -> Result<Vec<_>, String> {
        let mut v = fs::read_dir(d)
            .map_err(|e| at(d, e))?
            .map(|e| e.map(|e| e.file_name()).map_err(|e| at(d, e)))
            .collect::<Result<Vec<_>, _>>()?;
        v.sort();
        Ok(v)
    };
    let (na, nb) = (names(a)?, names(b)?);
    if na != nb {
        return Err(format!(
            "{}: the copy does not hold the same entries",
            b.display()
        ));
    }
    for name in na {
        let (pa, pb) = (a.join(&name), b.join(&name));
        let (ta, tb) = (
            fs::symlink_metadata(&pa)
                .map_err(|e| at(&pa, e))?
                .file_type(),
            fs::symlink_metadata(&pb)
                .map_err(|e| at(&pb, e))?
                .file_type(),
        );
        let same = if ta.is_dir() && tb.is_dir() {
            verify_tree(&pa, &pb)?;
            true
        } else if ta.is_file() && tb.is_file() {
            fs::read(&pa).map_err(|e| at(&pa, e))? == fs::read(&pb).map_err(|e| at(&pb, e))?
        } else if ta.is_symlink() && tb.is_symlink() {
            fs::read_link(&pa).map_err(|e| at(&pa, e))?
                == fs::read_link(&pb).map_err(|e| at(&pb, e))?
        } else {
            false
        };
        if !same {
            return Err(format!("{}: the copy reads back different", pa.display()));
        }
    }
    Ok(())
}

/// A draft `current.json` whose `source_path` is inside `old` now names the same relative path inside `new`; any
/// other is left as it is. Rewritten through `.partial` + rename, mode 0600, as the editor writes it.
fn rewrite_draft(json: &Path, old: &Path, new: &Path) -> Result<(), String> {
    let bytes = match fs::read(json) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    let mut v: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let Some(rel) = v
        .get("source_path")
        .and_then(serde_json::Value::as_str)
        .and_then(|s| Path::new(s).strip_prefix(old).ok())
        .map(Path::to_path_buf)
    else {
        return Ok(());
    };
    v["source_path"] = serde_json::Value::String(new.join(rel).to_string_lossy().into_owned());
    let out = serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?;
    let partial = crate::safe_write::partial_path(json);
    let _ = fs::remove_file(&partial);
    let mut o = fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let write = || -> io::Result<()> {
        use io::Write;
        let mut f = o.open(&partial)?;
        f.write_all(&out)?;
        f.sync_all()?;
        fs::rename(&partial, json)
    };
    write().map_err(|e| {
        let _ = fs::remove_file(&partial);
        e.to_string()
    })
}

/// Ruling R3: on every start, a top-level `backups/` left in the data dir `new` in use (a sort that was interrupted;
/// a file put there by hand) is sorted as the move sorts it, with a notice saying how. Nothing to sort: nothing done.
/// Not while the dir holds a flash journal, which may name a bundle there by its path: then it waits for a later
/// start, with a notice.
fn sort_leftover(new: &Path, m: &mut Migration) {
    let dir = new.join("backups");
    if !dir.is_dir() {
        return;
    }
    if let Some(j) = journal_in(new) {
        m.notices.push(format!(
            "{} is sorted on a later start: a flash journal is recorded ({}), and may name a bundle there",
            dir.display(),
            j.display()
        ));
        return;
    }
    let before = m.sorted.len();
    sort_backups(new, new, m);
    let done = &m.sorted[before..];
    if done.is_empty() {
        return;
    }
    let filed = done
        .iter()
        .filter(|(_, to)| to.starts_with(new.join("radios")))
        .count();
    m.notices.push(format!(
        "sorted {} left in {}: {filed} filed by radio (radios/<UID>/backups), {} in unsorted/backups",
        done.len(),
        dir.display(),
        done.len() - filed
    ));
}

/// `new/backups/*` into `radios/<UID>/backups/` (a bundle with a chip UID) or `unsorted/backups/` (everything else);
/// the emptied `backups/` removed. A file that cannot be moved stays in `backups/`, with a notice.
fn sort_backups(old: &Path, new: &Path, m: &mut Migration) {
    let dir = new.join("backups");
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    let mut names: Vec<_> = entries.flatten().map(|e| e.file_name()).collect();
    names.sort();
    for name in names {
        let src = dir.join(&name);
        let to_dir = match bundle_uid(&src) {
            Some(uid) => radio_backups(new, &uid),
            None => unsorted_backups(new),
        };
        match fs::create_dir_all(&to_dir).and_then(|()| place(&src, &to_dir)) {
            Ok(to) => m.sorted.push((old.join("backups").join(&name), to)),
            Err(e) => m.notices.push(format!(
                "{}: could not be moved to {} ({e}); it is left where it is",
                src.display(),
                to_dir.display()
            )),
        }
    }
    let _ = fs::remove_dir(&dir); // only when empty
}

/// The chip UID of a flash bundle at `path` (a `.zip` that reads as a bundle and carries a UID of `chip UID`'s
/// shape, upper-cased), or `None`: any read error, no UID, or a UID that is not safe as a folder name.
fn bundle_uid(path: &Path) -> Option<String> {
    let zip = path
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("zip"));
    if !zip || !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let uid = dm32_flash::bundle::open_bundle(path)
        .ok()?
        .meta
        .radio
        .chip?;
    let shaped = uid.len() == 26
        && uid.split('-').count() == 3
        && uid
            .split('-')
            .all(|g| g.len() == 8 && g.bytes().all(|c| c.is_ascii_hexdigit()));
    shaped.then(|| uid.to_ascii_uppercase())
}

/// Moves `src` into `dir` under its own name, or `stem-2.ext`, `stem-3.ext`, ... when that is taken: never replaces
/// anything ([`crate::safe_write::commit_no_replace`]). The path it now has.
fn place(src: &Path, dir: &Path) -> io::Result<PathBuf> {
    let name = src
        .file_name()
        .ok_or_else(|| io::Error::other("no file name"))?;
    let p = Path::new(name);
    let (stem, ext) = match (p.file_stem(), p.extension()) {
        (Some(s), Some(e)) => (s.to_owned(), Some(e.to_owned())),
        _ => (name.to_owned(), None),
    };
    for n in 1u32.. {
        let candidate = if n == 1 {
            dir.join(name)
        } else {
            let mut s = stem.clone();
            s.push(format!("-{n}"));
            if let Some(e) = &ext {
                s.push(".");
                s.push(e);
            }
            dir.join(s)
        };
        match crate::safe_write::commit_no_replace(src, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!("u32 names run out")
}
