//! Gate 0 of the flash commands, decided (stage 7a, spec 3.1): is this port one the flasher may speak its stub link
//! on? Pure: what the port is (the simulator, or a real port and its USB ID) and what a read-only identify heard on
//! it go in, the gate's answer comes out. The I/O around it (listing the ports, opening behind the read-only guard,
//! identify, taking the guard off) is `gates/flash.rs`'s [`super::flash::open_real_port`], which mints the stub
//! port's permit only after this returned `Ok`.
//!
//! The rules, in order:
//!
//! 1. `--port sim[:options]`: [`Gate0::Simulator`], as in stage 6.
//! 2. A real port must be the DM-32's cable by USB ID, CH340 `1a86:7523`, unless `--any-cable`. A port whose USB ID
//!    can't be read (not listed as a USB serial port) is refused the same way.
//! 3. What identify heard over the debug link:
//!    - the open firmware on a DM-32 board ([`DM32_BOARDS`]): [`Gate0::RealChecked`] `{ recovery_only: false }`.
//!      Which firmware version it runs is not checked: the flasher may install over a firmware this build does not
//!      know, and `flash verify` must work after a new image (coordinator's ruling 2, parent design 6.8);
//!    - the open firmware on another board: refused, not a DM-32;
//!    - stock firmware: refused (the stock paths are a later stage);
//!    - the open firmware answering only through the CPS shim, or an I/O error part way through identify: refused;
//!    - nothing: [`Gate0::RealChecked`] `{ recovery_only: true }` for every command (coordinator's ruling 3). On a
//!      real port that means the loader may be reached only by attaching to one left running (a write that failed
//!      with the radio still powered: the debug link is silent then), never through the debug link; `flash recover`
//!      and `flash backup --via-rom` ([`FlashKind::BackupViaRom`]) also through the boot ROM. When no loader answers
//!      either, the flash functions refuse with [`NOTHING_ANSWERED`].
//!
//! `flash recover` is the exception to rule 3: whatever identify heard except stock firmware (a port that would not
//! open is refused before this), it is [`Gate0::RealChecked`] `{ recovery_only: true }`. Stock firmware positively
//! heard is refused for recover too: that radio is not a half-written open-firmware one, and recovering it would be a
//! first install from stock, a later stage. It goes through the boot ROM whatever the radio
//! runs, and is gated by the journal or `--use-backup` (typed `use NAME`) and the UID check, so identify never blocks
//! it.
//!
//! `flash backup --via-rom` is allowed both ways: a radio that answers nothing (off, or half-written) and one running
//! the open firmware (the operator is told to switch it off, then on). Its bundle is marked as taken during a
//! recovery and never satisfies the backup gate (`gates/flash.rs`).

use super::DM32_BOARDS;

/// The DM-32's programming cable: a CH340 (`hardware-dm32.md`; the web flasher's filter).
pub const DM32_CABLE: (u16, u16) = (0x1a86, 0x7523);

/// Said when nothing answered identify and no loader was left running either.
pub const NOTHING_ANSWERED: &str = "nothing answered on the debug link: is the radio on, and is another program (the \
     Web Flasher) holding the port?";

/// The port, as gate 0 sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortCheck {
    /// `--port sim[:options]`.
    Sim,
    /// A real port: its USB ID (when the port listing has one) and `--any-cable`.
    Real {
        vid: Option<u16>,
        pid: Option<u16>,
        any_cable: bool,
    },
}

/// What a read-only identify heard on the port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Heard {
    /// The open firmware over the debug link: VERSION's board and git.
    OpenFw { board: String, git: String },
    /// Stock firmware (the CPS's `PSEARCH` answered).
    Stock { model: String },
    /// No answer to any probe.
    Nothing,
    /// The open firmware, answering only through the CPS shim (not the debug link the loader is sent over).
    CpsShimOnly,
    /// Identify failed part way with an I/O error (the port opened).
    IdentifyIo(String),
}

/// Which flash command is asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlashKind {
    Backup,
    /// `flash backup --via-rom`: the loader through the boot ROM, then the normal backup.
    BackupViaRom,
    Write,
    Restore,
    Recover,
    Verify,
}

/// Gate 0's answer, passed to every `run_flash_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate0 {
    /// The simulated radio (the transport must say so: `Simulated`).
    Simulator,
    /// A real port whose cable and identify passed. `recovery_only`: nothing answered identify, so the loader may be
    /// reached only by attaching to one left running (or, for `flash recover`, through the boot ROM).
    RealChecked { recovery_only: bool },
}

fn usb_id(vid: Option<u16>, pid: Option<u16>) -> String {
    match (vid, pid) {
        (Some(v), Some(p)) => format!("{v:04x}:{p:04x}"),
        _ => "unknown (the port is not listed as a USB serial port)".to_string(),
    }
}

/// The cable rule alone: checked before the port is opened (identify sends probes).
pub fn cable_check(port: &PortCheck) -> Result<(), String> {
    match *port {
        PortCheck::Sim => Ok(()),
        PortCheck::Real {
            any_cable: true, ..
        } => Ok(()),
        PortCheck::Real { vid, pid, .. }
            if (vid, pid) == (Some(DM32_CABLE.0), Some(DM32_CABLE.1)) =>
        {
            Ok(())
        }
        PortCheck::Real { vid, pid, .. } => Err(format!(
            "the port's USB ID is {}, not the DM-32's cable ({:04x}:{:04x}, a CH340). If this is the radio's cable \
             all the same, run again with --any-cable",
            usb_id(vid, pid),
            DM32_CABLE.0,
            DM32_CABLE.1
        )),
    }
}

/// Gate 0's decision (the module docs). `Err`: why the port is refused; nothing past identify has been sent.
pub fn real_port_decision(
    port: &PortCheck,
    heard: &Heard,
    cmd: FlashKind,
) -> Result<Gate0, String> {
    if *port == PortCheck::Sim {
        return Ok(Gate0::Simulator);
    }
    cable_check(port)?;
    // `flash recover` goes through the boot ROM whatever runs, and is gated by the journal or `--use-backup` (`use
    // NAME`) and the UID check: identify does not block it, and nothing it heard places the radio (final review).
    // Except stock firmware positively heard (coordinator's ruling): that radio is not a half-written open-firmware
    // one, and recovering it would be a first install from stock, a later stage; refused below
    if cmd == FlashKind::Recover && !matches!(heard, Heard::Stock { .. }) {
        return Ok(Gate0::RealChecked {
            recovery_only: true,
        });
    }
    // every other command treats silence alike (ruling 3): only a loader left running, or the boot ROM for `backup
    // --via-rom` (`gates/flash.rs` `connect`); a running radio is fine for `--via-rom` too, as the operator switches
    // it off first
    match heard {
        Heard::OpenFw { board, .. }
            if DM32_BOARDS.iter().any(|b| b.eq_ignore_ascii_case(board)) =>
        {
            Ok(Gate0::RealChecked {
                recovery_only: false,
            })
        }
        Heard::OpenFw { board, .. } => Err(format!(
            "the radio reports itself as {}, not a DM-32 ({})",
            if board.is_empty() { "?" } else { board },
            DM32_BOARDS.join(", ")
        )),
        Heard::Stock { model } => Err(format!(
            "the radio runs stock firmware ({model}): flashing from stock firmware comes in a later stage. Install \
             the open firmware with the Web Flasher first"
        )),
        Heard::Nothing => Ok(Gate0::RealChecked {
            recovery_only: true,
        }),
        Heard::CpsShimOnly => Err(
            "the radio answered only through the CPS shim, not the debug link the flasher's loader is sent over"
                .into(),
        ),
        Heard::IdentifyIo(e) => Err(format!("identify: {e}")),
    }
}
