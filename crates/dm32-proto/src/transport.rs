//! The byte-level IO boundary.

use std::io;
use std::time::Duration;

pub trait Transport {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// Reads up to `buf.len()` bytes, waiting at most `timeout`. Returns 0 on timeout.
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize>;
}

/// Reads and discards until `quiet` passes with no byte; returns the count discarded.
pub fn drain(t: &mut dyn Transport, quiet: Duration) -> io::Result<usize> {
    let mut total = 0;
    let mut buf = [0u8; 256];
    loop {
        let n = t.read(&mut buf, quiet)?;
        if n == 0 {
            return Ok(total);
        }
        total += n;
    }
}

/// Like [`drain`], but also gives up once `max_total` has elapsed, so a line
/// that never goes quiet cannot hold the caller forever.
pub fn drain_bounded(
    t: &mut dyn Transport,
    quiet: Duration,
    max_total: Duration,
) -> io::Result<usize> {
    let deadline = std::time::Instant::now() + max_total;
    let mut total = 0;
    let mut buf = [0u8; 256];
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Ok(total);
        }
        let n = t.read(&mut buf, quiet.min(left))?;
        if n == 0 {
            return Ok(total);
        }
        total += n;
    }
}
