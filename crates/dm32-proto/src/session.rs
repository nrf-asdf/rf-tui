//! Debug link session: sequence numbers, reply matching and typed errors.
//! Replies are matched by seq and by `cmd | 0x80` (or the error frame `0xFF`).

use crate::debuglink::{CMD_ERROR, Decoder, FrameError, REPLY_BIT, Status, encode};
use crate::transport::{Transport, drain_bounded};
use std::io;
use std::time::{Duration, Instant};

const FIRST_SEQ: u8 = 0x41;
const DRAIN_QUIET: Duration = Duration::from_millis(20);
const DRAIN_MAX: Duration = Duration::from_millis(100);

#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    #[error("debug link: no reply to command 0x{cmd:02X}")]
    Timeout { cmd: u8 },
    #[error("debug link: command 0x{cmd:02X} answered {status:?}")]
    Status { cmd: u8, status: Status },
    #[error("debug link: radio rejected command 0x{cmd:02X} ({status:?})")]
    ErrorFrame { status: Status, cmd: u8 },
    #[error("debug link: empty reply to command 0x{cmd:02X}")]
    EmptyReply { cmd: u8 },
    #[error("debug link: {0}")]
    Encode(FrameError),
    #[error("debug link: {0}")]
    Io(#[from] io::Error),
}

pub struct DebugLink<'t> {
    t: &'t mut dyn Transport,
    timeout: Duration,
    seq: u8,
}

impl<'t> DebugLink<'t> {
    pub fn new(t: &'t mut dyn Transport, timeout: Duration) -> Self {
        Self {
            t,
            timeout,
            seq: FIRST_SEQ,
        }
    }

    /// Send the next request with sequence number `seq` (a guard that chose a hazard-free one).
    pub fn with_seq(mut self, seq: u8) -> Self {
        self.seq = seq;
        self
    }

    /// The seq the next request goes out with.
    pub(crate) fn next_seq(&self) -> u8 {
        self.seq
    }

    /// Send the next request with `seq` (a caller that chose a hazard-free one).
    pub(crate) fn set_next_seq(&mut self, seq: u8) {
        self.seq = seq;
    }

    /// The underlying port, so a CPS reader can share it.
    pub fn transport(&mut self) -> &mut dyn Transport {
        &mut *self.t
    }

    /// Sends one command and returns the reply payload after the status byte.
    pub fn request(&mut self, cmd: u8, payload: &[u8]) -> Result<Vec<u8>, LinkError> {
        let seq = self.seq;
        let bytes = encode(cmd, seq, payload).map_err(LinkError::Encode)?;
        self.seq = self.seq.wrapping_add(1);
        drain_bounded(self.t, DRAIN_QUIET, DRAIN_MAX)?;
        self.t.write_all(&bytes)?;

        let deadline = Instant::now() + self.timeout;
        let mut dec = Decoder::new();
        let mut buf = [0u8; 512];
        loop {
            while let Some(res) = dec.next_frame() {
                // Framing errors (noise, bad CRC) are skipped; the deadline bounds us.
                let Ok(f) = res else { continue };
                if f.seq != seq {
                    continue;
                }
                if f.cmd == CMD_ERROR {
                    let Some(&status) = f.payload.first() else {
                        return Err(LinkError::EmptyReply { cmd });
                    };
                    let status = Status::from_byte(status);
                    let echoed = f.payload.get(1).copied().unwrap_or(cmd);
                    return Err(LinkError::ErrorFrame {
                        status,
                        cmd: echoed,
                    });
                }
                if f.cmd == cmd | REPLY_BIT {
                    return match f.payload.split_first() {
                        Some((&0, rest)) => Ok(rest.to_vec()),
                        Some((&s, _)) => Err(LinkError::Status {
                            cmd,
                            status: Status::from_byte(s),
                        }),
                        None => Err(LinkError::EmptyReply { cmd }),
                    };
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(LinkError::Timeout { cmd });
            }
            let n = self.t.read(&mut buf, left)?;
            dec.feed(&buf[..n]);
        }
    }
}
