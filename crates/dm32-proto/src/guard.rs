//! Read-only guard: only read requests may reach the radio.

use crate::crc::crc16_ccitt_false;
use crate::transport::Transport;
use std::io;
use std::time::Duration;

const PSEARCH: &[u8] = b"PSEARCH";
const CMD_VERSION: u8 = 0x02;
const CMD_INFO_CHIP: u8 = 0x0B;
const CMD_READ_MEM: u8 = 0x0C;
const CMD_STORAGE: u8 = 0x0F;
const READ_MAX: u16 = 1000;
const CPS_LEN_MAX: u16 = 32768;

/// A debug-link frame is admitted only for a read command with exactly the
/// payload shape that command takes, and a valid CRC.
fn debug_frame_allowed(b: &[u8]) -> bool {
    if b.len() < 8 || b[0] != 0xA5 || b[1] != 0x5A {
        return false;
    }
    let plen = usize::from(u16::from_le_bytes([b[4], b[5]]));
    if b.len() != 8 + plen {
        return false;
    }
    let crc = u16::from_le_bytes([b[6 + plen], b[7 + plen]]);
    if crc != crc16_ccitt_false(&b[2..6 + plen]) {
        return false;
    }
    let p = &b[6..6 + plen];
    let len_ok = |l: &[u8]| (1..=READ_MAX).contains(&u16::from_le_bytes([l[0], l[1]]));
    match b[2] {
        CMD_VERSION | CMD_INFO_CHIP => p.is_empty(),
        CMD_READ_MEM => p.len() == 6 && len_ok(&p[4..6]),
        CMD_STORAGE => match p.first() {
            Some(0) => p.len() == 1,
            Some(1) => p.len() == 7 && len_ok(&p[5..7]),
            _ => false, // CLAIM and anything else
        },
        _ => false,
    }
}

/// A CPS read: `R area addr_be32 len_be16`, areas 1, 2, 9 only.
fn cps_read_allowed(b: &[u8]) -> bool {
    if b.len() != 8 || b[0] != b'R' || !matches!(b[1], 1 | 2 | 9) {
        return false;
    }
    (1..=CPS_LEN_MAX).contains(&u16::from_be_bytes([b[6], b[7]]))
}

/// The whole allowlist: read-only requests and nothing else.
pub fn allowed(bytes: &[u8]) -> bool {
    bytes == PSEARCH || cps_read_allowed(bytes) || debug_frame_allowed(bytes)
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
        if allowed(bytes) {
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
