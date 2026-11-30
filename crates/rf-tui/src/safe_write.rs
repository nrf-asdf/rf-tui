//! The safe writer shared by `dump` and `codeplug read`: never overwrite, write to
//! `<out>.partial` (created exclusively, 0600 on Unix), fsync, then commit without
//! replacing anything that appeared meanwhile.

// The no-replace rename primitives are OS calls (each `unsafe` block carries its SAFETY note).
#![allow(unsafe_code)]

use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};

pub fn partial_path(out: &Path) -> PathBuf {
    let mut s = out.as_os_str().to_owned();
    s.push(".partial");
    PathBuf::from(s)
}

/// The two atomic no-replace primitives `commit_with` tries, injectable so the
/// fallback order is testable on a local disk.
#[derive(Clone, Copy)]
pub struct CommitOps {
    /// Creates `dst` as a link to `src`; must fail if `dst` exists.
    pub link: fn(&Path, &Path) -> io::Result<()>,
    /// Renames `src` to `dst`; must fail if `dst` exists.
    pub excl_rename: fn(&Path, &Path) -> io::Result<()>,
}

impl CommitOps {
    pub fn real() -> Self {
        Self {
            link: |a, b| std::fs::hard_link(a, b),
            excl_rename: rename_excl,
        }
    }
}

#[cfg(target_os = "macos")]
fn rename_excl(src: &Path, dst: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(io::Error::other);
    let (s, d) = (c(src)?, c(dst)?);
    // SAFETY: both pointers are valid NUL-terminated strings for the call.
    let r = unsafe { libc::renamex_np(s.as_ptr(), d.as_ptr(), libc::RENAME_EXCL) };
    if r == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
fn rename_excl(src: &Path, dst: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    const RENAME_NOREPLACE: libc::c_uint = 1;
    let c = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(io::Error::other);
    let (s, d) = (c(src)?, c(dst)?);
    // SAFETY: renameat2 with valid NUL-terminated paths; called through
    // syscall() so older libcs without the wrapper still work.
    let r = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            s.as_ptr(),
            libc::AT_FDCWD,
            d.as_ptr(),
            RENAME_NOREPLACE,
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn rename_excl(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let w = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
    let (s, d) = (w(src), w(dst));
    // Flags 0: no MOVEFILE_REPLACE_EXISTING, so an existing target fails.
    // SAFETY: both buffers are NUL-terminated UTF-16 for the call.
    if unsafe { MoveFileExW(s.as_ptr(), d.as_ptr(), 0) } != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn rename_excl(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// Whether `e` means "this filesystem or platform cannot do that primitive"
/// (as opposed to "the destination exists" or a real failure).
fn is_unsupported(e: &io::Error) -> bool {
    if e.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(unix)]
    {
        // ENOTSUP and EOPNOTSUPP are the same number on Linux, so compare, not match.
        [
            libc::EPERM,
            libc::EXDEV,
            libc::ENOTSUP,
            libc::EOPNOTSUPP,
            libc::ENOSYS,
            libc::EINVAL,
        ]
        .iter()
        .any(|c| e.raw_os_error() == Some(*c))
    }
    #[cfg(not(unix))]
    {
        e.kind() != io::ErrorKind::AlreadyExists
    }
}

fn exists_err(out: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("{} already exists", out.display()),
    )
}

/// Moves `partial` to `out` without ever replacing an existing `out`.
///
/// 1. `link(partial, out)` then remove `partial`: atomic, fails if `out` exists.
/// 2. If the filesystem cannot link (ENOTSUP, EPERM, EXDEV...), a no-replace
///    rename (`renamex_np` RENAME_EXCL, `renameat2` NOREPLACE, `MoveFileExW`
///    without the replace flag).
/// 3. If that is unsupported too, check that `out` does not exist (a dangling
///    symlink counts) immediately before a plain `rename`. This is NOT atomic:
///    the race shrinks from the whole dump to microseconds. The UNAS SMB
///    shares land here: both `link()` and `renamex_np(RENAME_EXCL)` fail with
///    ENOTSUP there, and NAS backups are the main use of `dump`.
///
/// If `out` exists at commit time the error kind is `AlreadyExists` and
/// `partial` is untouched.
pub fn commit_with(ops: &CommitOps, partial: &Path, out: &Path) -> io::Result<()> {
    match (ops.link)(partial, out) {
        Ok(()) => {
            let _ = std::fs::remove_file(partial);
            return Ok(());
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
        Err(e) if is_unsupported(&e) => {}
        Err(e) => return Err(e),
    }
    match (ops.excl_rename)(partial, out) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
        Err(e) if is_unsupported(&e) => {}
        Err(e) => return Err(e),
    }
    match std::fs::symlink_metadata(out) {
        Ok(_) => Err(exists_err(out)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => std::fs::rename(partial, out),
        Err(e) => Err(e),
    }
}

/// [`commit_with`] using the real primitives.
pub fn commit_no_replace(partial: &Path, out: &Path) -> io::Result<()> {
    commit_with(&CommitOps::real(), partial, out)
}

/// One line for any dump failure: the address that failed and what was kept.
pub fn failure_message(
    what: &str,
    e: &dyn std::fmt::Display,
    at: u32,
    done: u32,
    partial: &Path,
) -> String {
    failure_message_for("dump", what, e, at, done, partial)
}

/// [`failure_message`] naming the command (`noun`) that failed.
pub fn failure_message_for(
    noun: &str,
    what: &str,
    e: &dyn std::fmt::Display,
    at: u32,
    done: u32,
    partial: &Path,
) -> String {
    format!(
        "{noun} failed at 0x{at:06X}: {what}: {e}; {done} bytes kept in {}",
        partial.display()
    )
}

/// The refusal line for an existing `out` or `out.partial`. What a leftover `.partial` means depends on the
/// command: `import-csv` and `export-csv` never keep a complete one (`may_be_complete` false: it is incomplete,
/// delete it), but `read` and `dump` keep a complete one after a sync or commit failure (`may_be_complete` true: the
/// earlier run's message says which, and deleting it could destroy the only full copy).
pub fn exists_message(p: &Path, may_be_complete: bool) -> String {
    if !p.extension().is_some_and(|e| e == "partial") {
        return format!("refusing to overwrite {}", p.display());
    }
    if may_be_complete {
        format!(
            "refusing to overwrite {0}: {0} exists from an earlier run. If that run said the complete image was \
             kept there, rename it to keep it; otherwise it is incomplete \u{2014} delete it. Nothing was written.",
            p.display()
        )
    } else {
        format!(
            "refusing to overwrite {0}: {0} exists \u{2014} an earlier run may have been interrupted; it is \
             incomplete. Delete it and run again.",
            p.display()
        )
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Creates `partial` exclusively (mode 0600 on Unix).
pub fn create_partial(partial: &Path) -> io::Result<std::fs::File> {
    let mut oo = OpenOptions::new();
    oo.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut oo, 0o600);
    oo.open(partial)
}

/// Syncs `file`, commits `partial` to `out` without replacing, and syncs the directory.
/// Writes the reason to `err` and returns false on any failure; `at` is the address named
/// in a sync failure and `done` the bytes kept.
#[allow(clippy::too_many_arguments)]
pub fn finalize(
    noun: &str,
    file: std::fs::File,
    partial: &Path,
    out: &Path,
    ops: &CommitOps,
    at: u32,
    done: u32,
    err: &mut dyn std::io::Write,
) -> bool {
    // `dump` keeps its original wording byte for byte; every other command says the image is
    // complete, because by now it is.
    let is_dump = noun == "dump";
    if let Err(e) = file.sync_all() {
        if is_dump {
            let m = failure_message_for(noun, "sync failed", &e, at, done, partial);
            let _ = writeln!(err, "{m}");
        } else {
            let _ = writeln!(
                err,
                "{noun} complete but could not sync {}: {e}; the complete image is in {} \u{2014} check the disk, then rename it yourself",
                partial.display(),
                partial.display()
            );
        }
        return false;
    }
    drop(file);
    if let Err(e) = commit_with(ops, partial, out) {
        if e.kind() == io::ErrorKind::AlreadyExists && !is_dump {
            let _ = writeln!(
                err,
                "{noun} complete, but {} now exists and was not overwritten; the complete image is in {}; rename it yourself or delete it",
                out.display(),
                partial.display()
            );
        } else if e.kind() == io::ErrorKind::AlreadyExists {
            let _ = writeln!(
                err,
                "{} already exists (created while the {noun} ran); not overwritten. {done} bytes kept in {}",
                out.display(),
                partial.display()
            );
        } else {
            let _ = writeln!(err, "cannot commit {}: {e}", out.display());
            let _ = writeln!(
                err,
                "{noun} complete but could not commit atomically; rename {} to {} yourself",
                partial.display(),
                out.display()
            );
        }
        return false;
    }
    if std::fs::symlink_metadata(partial).is_ok() {
        let _ = writeln!(
            err,
            "warning: {} was committed but the leftover {} could not be removed; delete it",
            out.display(),
            partial.display()
        );
    }
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty())
        && let Ok(d) = std::fs::File::open(dir)
    {
        let _ = d.sync_all();
    }
    true
}
