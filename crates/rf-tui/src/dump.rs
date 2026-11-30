//! `rf-tui dump`: reads a range of the radio's SPI flash to a file, never
//! overwriting, keeping `<out>.partial` on failure.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use dm32_proto::cps::{CpsReader, CpsTiming};
use dm32_proto::serial::OpenError;
use dm32_proto::transport::Transport;
use sha2::{Digest, Sha256};

/// Exit code for every dump failure.
const EXIT_FAIL: i32 = 3;
const CHUNK: u16 = 4096;
const FLASH_LEN: u64 = 0x100_0000;
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DumpRange {
    /// Area-1 physical addresses.
    Span { addr: u32, len: u32 },
}

fn num(s: &str) -> Result<u32, String> {
    let s = s.trim();
    let r = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16),
        None => s.parse(),
    };
    r.map_err(|_| format!("not a number: {s:?}"))
}

impl DumpRange {
    pub fn parse(s: &str) -> Result<DumpRange, String> {
        let (addr, len) = match s {
            "eeprom" => (0x700000, 0x10000),
            "openfw" => (0x700000, 0x800000),
            "all" => (0, FLASH_LEN as u32),
            _ => {
                let (a, l) = s.split_once(':').ok_or_else(|| {
                    format!("bad range {s:?}: use eeprom, openfw, all or ADDR:LEN")
                })?;
                (num(a)?, num(l)?)
            }
        };
        if len == 0 {
            return Err("range length must be at least 1".into());
        }
        if u64::from(addr) + u64::from(len) > FLASH_LEN {
            return Err(format!(
                "range 0x{addr:X}+0x{len:X} runs past the end of the 16 MiB flash"
            ));
        }
        Ok(DumpRange::Span { addr, len })
    }
}

fn partial_path(out: &Path) -> PathBuf {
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
    format!(
        "dump failed at 0x{at:06X}: {what}: {e}; {done} bytes kept in {}",
        partial.display()
    )
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Dumps `range` to `out_path`. Exit code 0 on success, 3 on any failure.
/// Progress goes to `err`; the final result line goes to `out`.
pub fn run_dump_with(
    open: impl FnOnce(&str) -> Result<Box<dyn Transport>, OpenError>,
    port: &str,
    out_path: &Path,
    range: DumpRange,
    timing: CpsTiming,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    run_dump_ops(
        open,
        port,
        out_path,
        range,
        timing,
        &CommitOps::real(),
        out,
        err,
    )
}

/// [`run_dump_with`] with injectable commit primitives (for tests).
#[allow(clippy::too_many_arguments)]
pub fn run_dump_ops(
    open: impl FnOnce(&str) -> Result<Box<dyn Transport>, OpenError>,
    port: &str,
    out_path: &Path,
    range: DumpRange,
    timing: CpsTiming,
    ops: &CommitOps,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let DumpRange::Span { addr, len } = range;
    let partial = partial_path(out_path);
    for p in [out_path, partial.as_path()] {
        if p.exists() {
            let _ = writeln!(err, "refusing to overwrite {}", p.display());
            return EXIT_FAIL;
        }
    }
    let mut t = match open(port) {
        Ok(t) => t,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return EXIT_FAIL;
        }
    };
    let mut oo = OpenOptions::new();
    oo.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut oo, 0o600);
    let mut file = match oo.open(&partial) {
        Ok(f) => f,
        Err(e) => {
            let _ = writeln!(err, "cannot create {}: {e}", partial.display());
            return EXIT_FAIL;
        }
    };

    let mut reader = CpsReader::new(&mut *t, timing);
    let mut hasher = Sha256::new();
    let mut done: u32 = 0;
    let mut last: Option<Instant> = None;
    let mut shown = 0;
    while done < len {
        let ask = (len - done).min(u32::from(CHUNK));
        let block = match reader.read_range(1, addr + done, ask, CHUNK, &mut |_, _| {}) {
            Ok(b) => b,
            Err(e) => {
                let m = failure_message("read failed", &e, addr + done, done, &partial);
                let _ = writeln!(err, "{m}");
                return EXIT_FAIL;
            }
        };
        if let Err(e) = file.write_all(&block) {
            let m = failure_message("write failed", &e, addr + done, done, &partial);
            let _ = writeln!(err, "{m}");
            return EXIT_FAIL;
        }
        hasher.update(&block);
        done += block.len() as u32;
        if last.is_none_or(|l| l.elapsed() >= PROGRESS_EVERY) {
            last = Some(Instant::now());
            shown = done;
            let _ = writeln!(
                err,
                "dump: 0x{addr:X} +{done}/{len} ({}%)",
                u64::from(done) * 100 / u64::from(len)
            );
        }
    }
    if shown != done {
        let _ = writeln!(err, "dump: 0x{addr:X} +{done}/{len} (100%)");
    }

    if let Err(e) = file.sync_all() {
        let m = failure_message("sync failed", &e, addr + done, done, &partial);
        let _ = writeln!(err, "{m}");
        return EXIT_FAIL;
    }
    drop(file);
    if let Err(e) = commit_with(ops, &partial, out_path) {
        if e.kind() == io::ErrorKind::AlreadyExists {
            let _ = writeln!(
                err,
                "{} already exists (created while the dump ran); not overwritten. {done} bytes kept in {}",
                out_path.display(),
                partial.display()
            );
        } else {
            let _ = writeln!(err, "cannot commit {}: {e}", out_path.display());
            let _ = writeln!(
                err,
                "dump complete but could not commit atomically; rename {} to {} yourself",
                partial.display(),
                out_path.display()
            );
        }
        return EXIT_FAIL;
    }
    if let Some(dir) = out_path.parent().filter(|d| !d.as_os_str().is_empty())
        && let Ok(d) = std::fs::File::open(dir)
    {
        let _ = d.sync_all();
    }
    let _ = writeln!(
        out,
        "wrote {} ({done} bytes) sha256 {}",
        out_path.display(),
        hex(&hasher.finalize())
    );
    0
}
