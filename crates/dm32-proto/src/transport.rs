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
