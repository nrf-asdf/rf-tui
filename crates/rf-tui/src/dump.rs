//! `rf-tui dump`: reads a range of the radio's SPI flash to a file, never
//! overwriting, keeping `<out>.partial` on failure.

use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use dm32_proto::cps::{CpsReader, CpsTiming};
use dm32_proto::serial::OpenError;
use dm32_proto::transport::Transport;
use sha2::{Digest, Sha256};

use crate::safe_write::{CommitOps, create_partial, failure_message, finalize, hex, partial_path};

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
        if p.symlink_metadata().is_ok() {
            let _ = writeln!(err, "{}", crate::safe_write::exists_message(p, true));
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
    let mut file = match create_partial(&partial) {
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

    if !finalize(
        "dump",
        file,
        &partial,
        out_path,
        ops,
        addr + done,
        done,
        err,
    ) {
        return EXIT_FAIL;
    }
    let _ = writeln!(
        out,
        "wrote {} ({done} bytes) sha256 {}",
        out_path.display(),
        hex(&hasher.finalize())
    );
    0
}
