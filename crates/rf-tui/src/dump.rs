//! `rf-tui dump`: reads a range of the radio's SPI flash to a file, never
//! overwriting, keeping `<out>.partial` on failure.

use std::fs::OpenOptions;
use std::io::Write;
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
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)
    {
        Ok(f) => f,
        Err(e) => {
            let _ = writeln!(err, "cannot create {}: {e}", partial.display());
            return EXIT_FAIL;
        }
    };

    let mut reader = CpsReader::new(&mut *t, timing);
    let mut hasher = Sha256::new();
    let mut done: u32 = 0;
    let mut last = Instant::now() - PROGRESS_EVERY;
    let mut shown = 0;
    while done < len {
        let ask = (len - done).min(u32::from(CHUNK));
        let block = match reader.read_range(1, addr + done, ask, CHUNK, &mut |_, _| {}) {
            Ok(b) => b,
            Err(e) => {
                let _ = writeln!(err, "dump failed: {e}");
                let _ = writeln!(err, "kept {} ({done} bytes read)", partial.display());
                return EXIT_FAIL;
            }
        };
        if let Err(e) = file.write_all(&block) {
            let _ = writeln!(err, "cannot write {}: {e}", partial.display());
            return EXIT_FAIL;
        }
        hasher.update(&block);
        done += block.len() as u32;
        if last.elapsed() >= PROGRESS_EVERY {
            last = Instant::now();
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
        let _ = writeln!(err, "cannot sync {}: {e}", partial.display());
        return EXIT_FAIL;
    }
    drop(file);
    // Rename does not replace silently on every platform; the exists check
    // above is the guard, this is the commit.
    if let Err(e) = std::fs::rename(&partial, out_path) {
        let _ = writeln!(
            err,
            "cannot rename {} to {}: {e}",
            partial.display(),
            out_path.display()
        );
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
