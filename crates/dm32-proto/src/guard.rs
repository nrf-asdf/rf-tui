//! Read-only guard: only identification traffic may reach the radio.

use crate::crc::crc16_ccitt_false;
use crate::debuglink::CMD_VERSION;
use crate::transport::Transport;
use std::io;
use std::time::Duration;

const PROBE: [u8; 8] = [0x52, 0x09, 0x00, 0x00, 0x00, 0x00, 0x00, 0x20];
const PSEARCH: &[u8] = b"PSEARCH";

/// True only for the payload-less VERSION request: `A5 5A 02 seq 00 00 crc_lo crc_hi`.
fn is_version_frame(b: &[u8]) -> bool {
    if b.len() < 8 || b[0] != 0xA5 || b[1] != 0x5A || b[2] != CMD_VERSION {
        return false;
    }
    // A VERSION request carries no payload: exactly 8 bytes.
    if b.len() != 8 || b[4] != 0 || b[5] != 0 {
        return false;
    }
    let crc = u16::from_le_bytes([b[6], b[7]]);
    crc == crc16_ccitt_false(&b[2..6])
}

pub struct ReadOnlyGuard<T: Transport>(T);

impl<T: Transport> ReadOnlyGuard<T> {
    pub fn new(inner: T) -> Self {
        Self(inner)
    }
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T: Transport> Transport for ReadOnlyGuard<T> {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes == PROBE || bytes == PSEARCH || is_version_frame(bytes) {
            self.0.write_all(bytes)
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refused by read-only guard",
            ))
        }
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.0.read(buf, timeout)
    }
}
