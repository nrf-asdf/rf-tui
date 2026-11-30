//! The identify cascade: debug link, then CPS `R 9`, then stock `PSEARCH`.

use std::io;
use std::time::{Duration, Instant};

use crate::cps::{R9_REQUEST, RadioInfo, parse_r9_reply};
use crate::debuglink::{CMD_VERSION, Decoder, REPLY_BIT, encode};
use crate::stock::{PSEARCH, parse_psearch};
use crate::transport::{Transport, drain_bounded};
use crate::version::{VersionInfo, version_from_frame};

const VERSION_SEQ: u8 = 1;
const NOISE: [u8; 2] = [0xFC, 0xFE];

#[derive(Debug, Clone)]
pub struct Timing {
    /// Total time to wait for each reply.
    pub reply: Duration,
    /// Quiet time before `PSEARCH`; longer than the stock firmware's word
    /// timeout, so leftovers from earlier probes have been discarded.
    pub stock_gap: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            reply: Duration::from_millis(600),
            stock_gap: Duration::from_millis(700),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    DebugLink,
    CpsShim,
}

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)] // shape fixed by the stage 1 plan; built once per identify
pub enum Firmware {
    OpenFw {
        version: VersionInfo,
        info: Option<RadioInfo>,
        via: Link,
    },
    Stock {
        model: String,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum IdentifyError {
    #[error("no answer: is the radio on, the cable seated, and the port right?")]
    NoAnswer,
    #[error("io error: {0}")]
    Io(#[from] io::Error),
}

/// Reads chunks until `done` accepts the accumulated bytes or the deadline
/// passes. The deadline covers the whole wait, however the bytes trickle in.
fn collect(
    t: &mut dyn Transport,
    wait: Duration,
    mut done: impl FnMut(&mut Vec<u8>) -> bool,
) -> io::Result<()> {
    let deadline = Instant::now() + wait;
    let mut acc = Vec::new();
    let mut buf = [0u8; 256];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        // `read` returns 0 only after waiting out `left`.
        let n = t.read(&mut buf, left)?;
        if n == 0 {
            return Ok(());
        }
        acc.extend_from_slice(&buf[..n]);
        if done(&mut acc) {
            return Ok(());
        }
    }
}

fn probe_version(t: &mut dyn Transport, wait: Duration) -> io::Result<Option<VersionInfo>> {
    t.write_all(&encode(CMD_VERSION, VERSION_SEQ, &[]).expect("empty payload fits"))?;
    // A fresh decoder per probe: no state inherited from earlier bytes.
    let mut dec = Decoder::new();
    let mut found = None;
    collect(t, wait, |acc| {
        dec.feed(acc);
        acc.clear();
        while let Some(res) = dec.next_frame() {
            if let Ok(f) = res
                && f.cmd == CMD_VERSION | REPLY_BIT
                && f.seq == VERSION_SEQ
            {
                found = version_from_frame(&f).ok();
                return true;
            }
        }
        false
    })?;
    Ok(found)
}

fn probe_r9(t: &mut dyn Transport, wait: Duration) -> io::Result<Option<RadioInfo>> {
    // A late trailing byte from the previous probe must not spoil the reply.
    drain_bounded(t, Duration::from_millis(20), Duration::from_millis(100))?;
    t.write_all(&R9_REQUEST)?;
    let mut result = None;
    collect(t, wait, |acc| {
        let skip = acc.iter().take_while(|b| NOISE.contains(b)).count();
        acc.drain(..skip);
        match acc.first() {
            None => false,
            Some(b'R') => {
                if acc.len() < 3 {
                    return false;
                }
                let need = 3 + usize::from(u16::from_be_bytes([acc[1], acc[2]]));
                if acc.len() < need {
                    return false;
                }
                result = parse_r9_reply(&acc[..need]).ok();
                true
            }
            Some(_) => true, // refusal or garbage: not an R 9 reply
        }
    })?;
    Ok(result)
}

/// Discards input for exactly `gap`, whatever the line is doing.
fn discard_for(t: &mut dyn Transport, gap: Duration) -> io::Result<()> {
    let deadline = Instant::now() + gap;
    let mut buf = [0u8; 256];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        t.read(&mut buf, left)?;
    }
}

fn probe_stock(t: &mut dyn Transport, wait: Duration) -> io::Result<Option<String>> {
    t.write_all(PSEARCH)?;
    let mut model = None;
    collect(t, wait, |acc| {
        model = parse_psearch(acc);
        model.is_some() || acc.len() >= 8
    })?;
    Ok(model)
}

pub fn identify(t: &mut dyn Transport, timing: &Timing) -> Result<Firmware, IdentifyError> {
    drain_bounded(t, Duration::from_millis(50), Duration::from_millis(300))?;

    if let Some(version) = probe_version(t, timing.reply)? {
        let info = probe_r9(t, timing.reply)?;
        return Ok(Firmware::OpenFw {
            version,
            info,
            via: Link::DebugLink,
        });
    }

    if let Some(info) = probe_r9(t, timing.reply)? {
        let version = VersionInfo {
            git: info.git.clone(),
            board: if info.radio_type == 6 {
                "DM-32UV".to_string()
            } else {
                String::new()
            },
            ..VersionInfo::default()
        };
        return Ok(Firmware::OpenFw {
            version,
            info: Some(info),
            via: Link::CpsShim,
        });
    }

    discard_for(t, timing.stock_gap)?;
    if let Some(model) = probe_stock(t, timing.reply)? {
        return Ok(Firmware::Stock { model });
    }
    Err(IdentifyError::NoAnswer)
}
