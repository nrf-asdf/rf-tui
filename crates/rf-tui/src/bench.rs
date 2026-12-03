//! The bench log (stage 7a Task 3): what each loader operation of a real-port flash command took, appended to
//! `<data_dir>/bench.jsonl` (one JSON object per line), and `flash bench`'s summary of it against the plan's
//! estimate. Nothing but the UID identifies a radio, and it stays on this machine. Used to set the real timing
//! estimates after the ladder. The simulator never writes it.
//!
//! The log is a convenience: when it can't be written the flash runs on, with one warning per command
//! ([`take_warnings`]).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use dm32_flash::stub::OpRecord;
use serde::{Deserialize, Serialize};

/// The plan's write estimate, seconds a sector.
pub const PLAN_WRITE_S_PER_SECTOR: f64 = 0.42;

/// One timed operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchLine {
    /// RFC 3339, UTC.
    pub at: String,
    pub command: String,
    pub entry: String,
    pub uid: Option<String>,
    pub git: Option<String>,
    pub op: String,
    pub sectors: u32,
    pub bytes: u64,
    pub ms: u64,
}

/// Append `line` to the log at `path` as one JSON line.
pub fn append(path: &Path, line: &BenchLine) -> io::Result<()> {
    let mut s = serde_json::to_string(line).map_err(io::Error::other)?;
    s.push('\n');
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(s.as_bytes())
}

/// The lines of the log at `path` (`None` when there is no file); a line that does not parse is skipped.
pub fn read(path: &Path) -> io::Result<Option<Vec<BenchLine>>> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(
            t.lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect(),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

thread_local! {
    static WARNINGS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// The warnings the observers raised on this thread since the last call (at most one per observer).
pub fn take_warnings() -> Vec<String> {
    WARNINGS.with(|w| std::mem::take(&mut *w.borrow_mut()))
}

/// What a command's lines share.
pub struct Context {
    pub path: std::path::PathBuf,
    pub command: String,
    pub entry: String,
    pub uid: Option<String>,
    pub git: Option<String>,
}

/// An observer for [`dm32_flash::stub::StubLink::set_observer`] that appends each operation to the log. A failed
/// append warns once (see [`take_warnings`]) and the rest are dropped.
pub fn observer(ctx: Context) -> Box<dyn FnMut(OpRecord)> {
    let mut warned = false;
    Box::new(move |r: OpRecord| {
        if warned {
            return;
        }
        let line = BenchLine {
            at: rfc3339_now(),
            command: ctx.command.clone(),
            entry: ctx.entry.clone(),
            uid: ctx.uid.clone(),
            git: ctx.git.clone(),
            op: r.op.to_string(),
            sectors: r.sectors,
            bytes: r.bytes,
            ms: r.ms,
        };
        if let Err(e) = append(&ctx.path, &line) {
            warned = true;
            let msg = format!(
                "warning: the bench log {} could not be written ({e}); the flash goes on without it",
                ctx.path.display()
            );
            WARNINGS.with(|w| w.borrow_mut().push(msg));
        }
    })
}

/// Now, as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn rfc3339_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    rfc3339(secs)
}

/// Unix seconds as `YYYY-MM-DDTHH:MM:SSZ` (days to civil date: Hinnant's algorithm).
pub fn rfc3339(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Per operation: how many times, sectors, time, and seconds a sector; writes against the plan's estimate.
pub fn summary(lines: &[BenchLine]) -> String {
    let mut by_op: BTreeMap<&str, (usize, u64, u64, u64)> = BTreeMap::new();
    for l in lines {
        let e = by_op.entry(&l.op).or_default();
        e.0 += 1;
        e.1 += u64::from(l.sectors);
        e.2 += l.bytes;
        e.3 += l.ms;
    }
    let mut s = format!("{} operations logged\n", lines.len());
    for op in ["HELLO", "INFO", "SUMS", "READ", "WRITE", "RESTART"] {
        let Some(&(n, sectors, bytes, ms)) = by_op.get(op) else {
            continue;
        };
        s.push_str(&format!(
            "{op:<8} {n} runs, {sectors} sectors, {bytes} bytes, {:.1} s",
            ms as f64 / 1000.0
        ));
        if sectors > 0 {
            let per = ms as f64 / 1000.0 / sectors as f64;
            s.push_str(&format!(", {per:.2} s/sector"));
            if op == "WRITE" {
                s.push_str(&format!(
                    " (the plan's estimate: {PLAN_WRITE_S_PER_SECTOR:.2} s/sector)"
                ));
            }
        }
        s.push('\n');
    }
    if let Some(&(n, _, _, ms)) = by_op.get("ROM-WAIT") {
        // the operator's power cycle is in this time: never a per-sector figure
        s.push_str(&format!(
            "waits (include the operator):\nROM-WAIT {n} runs, {:.1} s\n",
            ms as f64 / 1000.0
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::rfc3339;

    #[test]
    fn rfc3339_known_dates() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339(1_796_292_000), "2026-12-03T10:00:00Z");
    }
}
