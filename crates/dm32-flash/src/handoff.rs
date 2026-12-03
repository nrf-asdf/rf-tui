//! Getting the stub running: from a stub already running, from RadioFoundry's debug link (`DL_STUB` 0x1A), or from
//! the chip's serial boot ROM ([`enter`]).
//!
//! **The debug link** (`docs/spec/debuglink.md` 3.18, `core/stubentry/stub_load.c`, `stub.js` `enterFromRFoundry`):
//! VERSION (the board must be a DM-32 name) and INFO_CHIP (its UID, kept for the backup), then `DL_STUB` INFO (op 0:
//! magic `C7SB`, load address, span size, largest chunk), BEGIN (op 1: magic, length, CRC-32, entry), DATA (op 2:
//! offset + at most `min(INFO's chunk, 59)` bytes, each frame naming its own offset so a resend is safe) and ENTER
//! (op 3: magic). Each STUB request is tried 4 times on no answer or a damaged frame; a status stops it. All u32 are
//! little endian. The span is the radio's INFO answer and nothing else: the firmware tree names two (0x44000 in
//! `hardware-dm32.md` 17.2, 0x17000 in `stubtool.py`), so the stub is checked against what this radio reports and
//! refused, with nothing sent, when it does not fit ([`crate::stub_bin::check_univ_load`]). After ENTER: 300 ms, a
//! quiet line, then HELLO for up to 3 s.
//!
//! Every debug-link frame goes out hazard-checked (`dm32_proto::cps::stream_hazard`, as every other debug frame this
//! tool sends): its seq is the first from the link's next one on whose frame holds no `58 01/02/03` or `43 06` past
//! its first byte, and DATA chunks are cut so no frame has to carry such a pair (a pair inside the image is split
//! between two frames). The stub's own frames after ENTER are not on the debug link and are not checked.
//!
//! **Not through the read-only guard.** The STUB frames are not on `dm32_proto::guard`'s read allowlist and are not
//! added to it: BEGIN, DATA and ENTER load code into the radio's RAM and hand the SoC to it, and even INFO parks the
//! radio's codec until it restarts (the first STUB request does, hardware-dm32.md 17.2). They are not reads. A port
//! opened behind `ReadOnlyGuard` therefore refuses them (an I/O error here). A real port reaches this module only as
//! a `dm32_proto::guard::StubPort`: the guard taken off by a `StubPortPermit`, minted only by the flash gate
//! (`rf-tui`'s `gates/flash.rs`, stage 7a) after the cable's USB ID and a read-only identify passed. This is the
//! choice the plan asked to be documented.
//!
//! **The boot ROM** (`stub.js` `loadThroughRom`, `hardware-dm32.md` 13.3): the radio is switched on with the cable in;
//! the ROM greets with `02 24 00 03` and takes `02 14 00 03` within about 48 ms, then the stub in 256-byte blocks
//! (`02 18 sum 03` + address BE + `00 00 00 40` + block, each acknowledged `02 05 00 03`, a NAK `02 0a 00 03` sent
//! again, 3 tries) and the start (`02 1b sum 03` + address). A cable that echoes is allowed for.
//!
//! **The boot ROM on a real port** (stage 7a; `stub.js` `waitForRom` 203-335, `c7000ui.js` `powerCycle`): the operator
//! is told [`SWITCH_OFF`] and, on a real port, presses Enter once the radio is off ([`RomPrompt::radio_off`]; no
//! terminal refuses with nothing sent); the line is cleared, [`SWITCH_ON`] said, and the greeting waited for until
//! `Timing::rom_wait` (120 s) from then. Without the Enter (the simulator) the line is waited on until it is quiet
//! (`Timing::drain_quiet`, at most `Timing::drain_limit`) before [`SWITCH_ON`], and the wait counts from the first
//! prompt. The [`RomPrompt`] is given the time left every 10 s. A greeting that comes before the second prompt is answered
//! all the same. **Slow cable mode** (`Timing::rom_repeat`, `--slow-cable`): from the second prompt on, the answer goes
//! out every [`ROM_REPEAT`] (30 ms), and on for [`ROM_REPEAT_AFTER`] (150 ms) once the greeting is heard (the ROM drops
//! what reaches it before its greeting), so one is on its way when the ROM's ~48 ms window opens however late the
//! cable carries it. The ROM took one when it NAKs a later one, or when the greeting is followed by those 150 ms
//! without its sign-off. A radio running RadioFoundry ignores the answer (hardware-dm32.md 13.3), which is why the
//! answers may start before the radio is seen to be off. The failures are the web flasher's, as a [`RomFailure`] in
//! [`Refusal::BootRom`] with its advice: rom-booted, rom-late and rom-deaf are [`RomFailure::Late`] (try
//! `--slow-cable`; with it on, "even with the answer sent ahead"), rom-garbled [`RomFailure::Garbled`] (the ROM's two
//! frames as other bytes: two bursts 25 to 300 ms apart, then quiet), no greeting by the deadline
//! [`RomFailure::Silent`], a load not acknowledged or a stub that does not answer [`RomFailure::NoAnswer`], and either
//! of those two on a cable seen sending back what the host sends (an exact copy: `stub.js:285-290`, the CH340 case)
//! [`RomFailure::Echo`].

use crate::map;
use crate::stub::{BoardProfile, Hello, StubError, StubLink, Timing, clear, read_exact, sum8};
pub use crate::stub::{ROM_REPEAT, ROM_REPEAT_AFTER};
use crate::stub_bin::{self, FitError};
use dm32_proto::chip::{ChipFamily, parse_info_chip};
use dm32_proto::cps::stream_hazard;
use dm32_proto::debuglink::{CMD_VERSION, Status, encode};
use dm32_proto::session::{DebugLink, LinkError};
use dm32_proto::transport::{Transport, drain_bounded};
use dm32_proto::version::{VersionInfo, parse as parse_version};
use std::fmt;
use std::time::{Duration, Instant};

/// The debug link's STUB command.
pub const DL_STUB: u8 = 0x1A;
/// `'C7SB'`, the key BEGIN and ENTER carry.
pub const STUB_MAGIC: u32 = 0x4253_3743;
/// The largest DATA chunk ever sent, whatever INFO offers (`STUB_CHUNK_MAX`: a 64-byte request less op and offset).
pub const CHUNK_MAX: usize = 59;
const CMD_INFO_CHIP: u8 = 0x0B;
/// The debug link's first seq (as `dm32_proto::session`).
const FIRST_SEQ: u8 = 0x41;

/// The boot ROM's frames (`stub.js`).
pub const ROM_HELLO: [u8; 4] = [0x02, 0x24, 0x00, 0x03];
pub const ROM_REPLY: [u8; 4] = [0x02, 0x14, 0x00, 0x03];
pub const ROM_ACK: [u8; 4] = [0x02, 0x05, 0x00, 0x03];
pub const ROM_NAK: [u8; 4] = [0x02, 0x0A, 0x00, 0x03];
const ROM_BLOCK: usize = 256;
const ROM_OP_BLOCK: u8 = 0x18;
const ROM_OP_GO: u8 = 0x1B;
/// The tries of each boot ROM block (a write to a fixed address: sending it again is safe).
const ROM_TRIES: usize = 3;
/// A sign-off counts before the greeting only with the line this quiet after it (`stub.js` `SIGN_OFF_QUIET`).
const SIGN_OFF_QUIET: Duration = Duration::from_millis(30);
/// The ROM's frames read at the wrong rate (`stub.js` `BURST_GAP`, `GROUP_QUIET`, `GARBLED_MIN`, `GARBLED_APART`):
/// bytes less than 15 ms apart are a burst, a group ends after 300 ms of quiet, and two bursts of 2 bytes or more,
/// the second 25 to 300 ms after the first, are the greeting and the sign-off.
const BURST_GAP: Duration = Duration::from_millis(15);
const GROUP_QUIET: Duration = Duration::from_millis(300);
const GARBLED_MIN: usize = 2;
const GARBLED_APART: (Duration, Duration) = (Duration::from_millis(25), Duration::from_millis(300));
/// How often the time left is given to the [`RomPrompt`] while the greeting is waited for.
pub const COUNTDOWN_EVERY: Duration = Duration::from_secs(10);
/// What the operator is told first on the boot ROM path (stage 7a spec 3.2).
pub const SWITCH_OFF: &str = "Switch the radio off now. Keep the cable in.";
/// What the operator is told once the line is quiet.
pub const SWITCH_ON: &str = "Switch it on.";
/// The cables the web flasher names as loading through the boot ROM (`stub.js` `GOOD_CHIPS`).
const GOOD_CHIPS: &str =
    "FTDI, CP210x or PL2303 (a cable that is not the DM-32's CH340 needs --any-cable)";

/// The operator on the boot ROM path: told to switch the radio off and on, and how long is left.
pub trait RomPrompt {
    /// One line to the operator ([`SWITCH_OFF`], [`SWITCH_ON`]).
    fn say(&mut self, line: &str);
    /// The time left for the greeting: when the radio is to be switched on, then every [`COUNTDOWN_EVERY`].
    fn countdown(&mut self, left: Duration);
    /// Asked once, right after [`SWITCH_OFF`]: is the radio off? A real port's prompt waits for the operator's Enter
    /// ([`RadioOff::Confirmed`]), as a running radio's line is already quiet and can't show it switched off. The
    /// default, [`RadioOff::NotAsked`], keeps the simulator's behaviour: the line going quiet stands for it.
    fn radio_off(&mut self) -> RadioOff {
        RadioOff::NotAsked
    }
}

/// The operator's answer to [`RomPrompt::radio_off`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadioOff {
    /// Not asked (the simulator, tests): [`SWITCH_ON`] follows once the line has been quiet `Timing::drain_quiet`.
    NotAsked,
    /// The operator pressed Enter: the radio is off. The line is cleared, [`SWITCH_ON`] said, and only then do the
    /// wait for the greeting and slow cable mode's answers start.
    Confirmed,
    /// No terminal to press Enter on (stdin piped or closed): refused ([`Refusal::NoTerminal`]), nothing sent.
    NoTerminal,
}

/// A [`RomPrompt`] that says nothing (tests; the debug link, which never prompts).
pub struct QuietPrompt;

impl RomPrompt for QuietPrompt {
    fn say(&mut self, _: &str) {}
    fn countdown(&mut self, _: Duration) {}
}

/// How the boot ROM path failed (`stub.js` `waitForRom`, `romError`, `romLate`; the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RomFailure {
    /// No greeting by the deadline.
    Silent,
    /// The ROM stopped waiting before an answer reached it (greeting seen or not): rom-late, rom-booted, rom-deaf.
    Late,
    /// The ROM's two frames came through as other bytes: the cable reads the line at the wrong rate.
    Garbled,
    /// A failure on a cable seen sending back what the host sends.
    Echo,
    /// The ROM greeted and took the answer, but the load was not acknowledged or the stub does not answer.
    NoAnswer,
}

/// How the stub is to be reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    /// A stub left running by an earlier session: a quiet line, then one HELLO.
    AlreadyRunning,
    /// A running RadioFoundry built with stub entry, over its debug link (`DL_STUB`).
    DebugLink,
    /// The chip's serial boot ROM: the radio switched on with the cable in (recovery).
    BootRom,
}

/// How the stub was reached, and what the radio said on the way (the debug link only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub how: Entry,
    /// VERSION, on the debug link.
    pub version: Option<VersionInfo>,
    /// INFO_CHIP's UID, on the debug link when the firmware answered it.
    pub chip_uid: Option<[u32; 3]>,
    /// The span INFO offered, on the debug link.
    pub offer: Option<Offer>,
}

/// `DL_STUB` INFO's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Offer {
    pub load: u32,
    pub size: u32,
    /// The largest chunk the firmware takes, as it says (see [`Offer::chunk`]).
    pub max_chunk: u16,
    pub armed: bool,
    pub received: u32,
}

impl Offer {
    /// The DATA chunk sent: INFO's, never more than [`CHUNK_MAX`].
    pub fn chunk(&self) -> usize {
        usize::from(self.max_chunk).min(CHUNK_MAX)
    }
}

/// The `DL_STUB` request payloads (`stub_load.c`).
pub mod dl {
    use super::STUB_MAGIC;

    pub fn info() -> Vec<u8> {
        vec![0]
    }
    pub fn begin(total: u32, crc32: u32, entry: u32) -> Vec<u8> {
        let mut p = vec![1];
        for v in [STUB_MAGIC, total, crc32, entry] {
            p.extend_from_slice(&v.to_le_bytes());
        }
        p
    }
    pub fn data(offset: u32, bytes: &[u8]) -> Vec<u8> {
        let mut p = vec![2];
        p.extend_from_slice(&offset.to_le_bytes());
        p.extend_from_slice(bytes);
        p
    }
    pub fn enter() -> Vec<u8> {
        let mut p = vec![3];
        p.extend_from_slice(&STUB_MAGIC.to_le_bytes());
        p
    }
}

/// INFO's answer after the status byte: magic, load, size, chunk, armed, received (19 bytes); `None` when it is short
/// or the magic is not `C7SB`.
pub fn parse_info(r: &[u8]) -> Option<Offer> {
    if r.len() < 19 {
        return None;
    }
    let u32le = |o: usize| u32::from_le_bytes(r[o..o + 4].try_into().expect("4 bytes"));
    (u32le(0) == STUB_MAGIC).then(|| Offer {
        load: u32le(4),
        size: u32le(8),
        max_chunk: u16::from_le_bytes([r[12], r[13]]),
        armed: r[14] != 0,
        received: u32le(15),
    })
}

/// BEGIN's and DATA's answer after the status byte: the bytes received so far.
pub fn parse_received(r: &[u8]) -> Option<u32> {
    (r.len() == 4).then(|| u32::from_le_bytes(r.try_into().expect("4 bytes")))
}

/// Why the stub was not reached.
#[derive(Debug)]
pub enum Refusal {
    /// Nothing answered (the debug link's VERSION, the stub's HELLO, or the boot ROM's greeting).
    NoAnswer {
        what: String,
    },
    /// The radio is not a DM-32 (VERSION `board=`, or INFO_CHIP's chip family).
    WrongBoard {
        board: String,
    },
    /// The firmware has no stub entry (built without `CONFIG_STUB_ENTRY`): INFO refused or malformed.
    StubLess {
        detail: String,
    },
    /// INFO answered REFUSED: a build with a startup PIN refuses every request but PING and VERSION until programming
    /// is allowed (`stub_entry.c:181-184`).
    ProgrammingLocked,
    /// ENTER answered REFUSED: the loader would not feed a watchdog the radio can't stop (`stub_load.c:117-120`).
    Watchdog,
    /// ENTER answered busy: the radio is transmitting.
    Transmitting,
    /// ENTER was accepted but the jump was dropped (PTT went down): RadioFoundry still answers.
    PttDown,
    /// No ENTER was answered, and RadioFoundry still answers: the radio did not hand over.
    EnterUnanswered,
    /// The radio stopped answering RadioFoundry and the stub does not answer either.
    StubSilent,
    /// The stub does not fit the span the radio offers, or SRAM.
    DoesNotFit(FitError),
    /// A STUB request was refused with a status.
    Rejected {
        what: String,
        status: String,
    },
    /// A frame could not be sent free of a stream hazard.
    Hazard {
        what: String,
    },
    /// The boot ROM path failed: how, and the message with its advice.
    BootRom {
        failure: RomFailure,
        what: String,
    },
    /// The boot ROM path needs the operator's Enter to know the radio is off, and there is no terminal to press it on.
    NoTerminal,
    Io(std::io::Error),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAnswer { what } => write!(f, "{what}"),
            Self::WrongBoard { board } => write!(
                f,
                "the radio on this port is not a {} (it says {board:?}): wrong port?",
                map::BOARD_NAME
            ),
            Self::StubLess { detail } => write!(
                f,
                "this RadioFoundry build cannot hand over to the loader (built without CONFIG_STUB_ENTRY: {detail}): \
                 load it through the boot ROM instead (radio off, cable in, then switch it on)"
            ),
            Self::ProgrammingLocked => f.write_str(
                "the radio refuses the loader: programming is locked until the startup PIN is entered. Enter the PIN \
                 on the radio (or unlock programming in its settings), then try again",
            ),
            Self::Watchdog => f.write_str(
                "the radio refused to start this loader: it does not feed the radio's watchdog (an older loader), \
                 so it would be reset part way through its work; nothing was started",
            ),
            Self::Transmitting => f.write_str(
                "the radio is transmitting, and refuses to hand over while it does: release PTT and try again",
            ),
            Self::EnterUnanswered => f.write_str(
                "the radio did not answer the request to start the loader (ENTER) and is still running RadioFoundry: \
                 it did not hand over. Check that PTT is released and try again",
            ),
            Self::PttDown => f.write_str(
                "the radio accepted the hand-over but dropped it because PTT went down, and is still running \
                 RadioFoundry: release PTT and try again",
            ),
            Self::StubSilent => f.write_str(
                "RadioFoundry jumped to the loader but it does not answer: switch the radio off and on, then connect \
                 again",
            ),
            Self::DoesNotFit(e) => write!(f, "{e}"),
            Self::Rejected { what, status } => write!(f, "RadioFoundry refused {what} ({status})"),
            Self::Hazard { what } => write!(
                f,
                "{what} can't be sent without bytes the radio's CPS shim could read as a write or reboot command"
            ),
            Self::BootRom { what, .. } => write!(f, "{what}"),
            Self::NoTerminal => f.write_str(
                "a terminal is needed to confirm the radio is off (press Enter when it is) before the boot ROM is \
                 waited for, and stdin is not one: run the command from a terminal. No loader was sent",
            ),
            Self::Io(e) => write!(f, "serial: {e}"),
        }
    }
}

/// [`enter`]'s failure: the reason, and whether a STUB request went out (which parks the radio's codec until it
/// restarts, so DMR voice needs a restart).
#[derive(Debug)]
pub struct EnterError {
    pub refusal: Refusal,
    pub codec_parked: bool,
}

impl fmt::Display for EnterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}. Nothing was written to the radio's flash.",
            self.refusal
        )?;
        if self.codec_parked {
            f.write_str(
                " A STUB request was sent, which parks the radio's DMR codec until it restarts: DMR voice needs a \
                 restart (switch the radio off and on).",
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for EnterError {}

/// Reach the stub `how`, with the firmware tree's timings and no prompts.
pub fn enter(t: &mut dyn Transport, how: Entry) -> Result<StubLink<'_>, EnterError> {
    enter_with(t, how, Timing::default(), &mut QuietPrompt)
}

/// [`enter`] with the given timings (tests shorten the waits) and the operator's prompts (the boot ROM path only).
pub fn enter_with<'t>(
    t: &'t mut dyn Transport,
    how: Entry,
    timing: Timing,
    prompt: &mut dyn RomPrompt,
) -> Result<StubLink<'t>, EnterError> {
    let mut origin = Origin {
        how,
        version: None,
        chip_uid: None,
        offer: None,
    };
    let mut parked = false;
    let hello = match how {
        Entry::AlreadyRunning => attach(t, &timing),
        Entry::DebugLink => from_debug_link(t, &timing, &mut origin, &mut parked),
        Entry::BootRom => from_boot_rom(t, &timing, stub_image(), prompt),
    };
    match hello {
        Ok(h) => Ok(StubLink::new(t, timing, h, origin)),
        Err(refusal) => Err(EnterError {
            refusal,
            codec_parked: parked,
        }),
    }
}

/// The image sent: the embedded stub with the DM-32's LED pins in its parameter block (`stubtool.py`
/// `univ_for_board`; the same bytes, as its own pins are the DM-32's).
pub fn stub_image() -> Vec<u8> {
    let p = BoardProfile::DM32;
    stub_bin::univ_for_board(stub_bin::STUB, p.led_red, p.led_green)
}

fn attach(t: &mut dyn Transport, timing: &Timing) -> Result<Hello, Refusal> {
    drain_bounded(t, timing.attach_drain, timing.drain_limit).map_err(Refusal::Io)?;
    StubLink::hello_once(t, timing).map_err(|e| match e {
        StubError::Io(e) => Refusal::Io(e),
        _ => Refusal::NoAnswer {
            what: "no loader is running on this port".into(),
        },
    })
}

/// HELLO until one answers or `within` passes.
fn hello_within(
    t: &mut dyn Transport,
    timing: &Timing,
    within: Duration,
) -> Result<Hello, StubError> {
    let until = Instant::now() + within;
    loop {
        match StubLink::hello_once(t, timing) {
            Ok(h) => return Ok(h),
            Err(e @ StubError::Io(_)) => return Err(e),
            Err(e) if Instant::now() >= until => return Err(e),
            Err(_) => {}
        }
    }
}

/// The debug link's seq bookkeeping: each request goes out with the first hazard-free seq from the next one on, a
/// fresh one per try.
struct Dl<'a> {
    t: &'a mut dyn Transport,
    timing: &'a Timing,
    seq: u8,
}

/// The first seq from `hint` on whose frame for `cmd` + `payload` holds no stream hazard.
pub(crate) fn clean_seq(hint: u8, cmd: u8, payload: &[u8]) -> Option<u8> {
    (0..=255u8).map(|i| hint.wrapping_add(i)).find(|&s| {
        stream_hazard(&encode(cmd, s, payload).expect("a short payload encodes")).is_none()
    })
}

impl Dl<'_> {
    /// One request, one try.
    fn once(&mut self, cmd: u8, payload: &[u8], what: &str) -> Result<Vec<u8>, DlError> {
        let seq = clean_seq(self.seq, cmd, payload).ok_or_else(|| DlError::Hazard(what.into()))?;
        self.seq = seq.wrapping_add(1);
        DebugLink::new(&mut *self.t, self.timing.dl_reply)
            .with_seq(seq)
            .request(cmd, payload)
            .map_err(DlError::Link)
    }

    /// A STUB request: up to `dl_tries` tries on no answer; a status (or the error frame) stops it.
    fn stub(&mut self, payload: &[u8], what: &str) -> Result<Vec<u8>, DlError> {
        let mut last = None;
        for _ in 0..self.timing.dl_tries {
            match self.once(DL_STUB, payload, what) {
                Err(DlError::Link(LinkError::Timeout { .. })) => {
                    last = Some(DlError::Link(LinkError::Timeout { cmd: DL_STUB }));
                }
                r => return r,
            }
        }
        Err(last.expect("at least one try"))
    }
}

#[derive(Debug)]
enum DlError {
    Link(LinkError),
    Hazard(String),
}

fn status_of(e: &LinkError) -> Option<Status> {
    match e {
        LinkError::Status { status, .. } | LinkError::ErrorFrame { status, .. } => Some(*status),
        _ => None,
    }
}

/// Plan the DATA frames for `image`: (offset, length) pairs covering it in order, each at most `chunk` bytes, each
/// sendable with some seq free of a stream hazard, cut so the next one can start clean too. `Err(offset)` where no
/// clean frame can start.
pub fn plan_data(image: &[u8], chunk: usize) -> Result<Vec<(usize, usize)>, usize> {
    let ok = |off: usize, len: usize| {
        clean_seq(0, DL_STUB, &dl::data(off as u32, &image[off..off + len])).is_some()
    };
    let n = image.len();
    let mut out = Vec::new();
    let mut off = 0;
    while off < n {
        let max = chunk.min(n - off);
        let len = (1..=max)
            .rev()
            .find(|&len| ok(off, len) && (off + len == n || ok(off + len, 1)))
            .ok_or(off)?;
        out.push((off, len));
        off += len;
    }
    Ok(out)
}

fn from_debug_link(
    t: &mut dyn Transport,
    timing: &Timing,
    origin: &mut Origin,
    parked: &mut bool,
) -> Result<Hello, Refusal> {
    let image = stub_image();
    let mut dl = Dl {
        t,
        timing,
        seq: FIRST_SEQ,
    };
    let no_answer = || {
        Refusal::NoAnswer {
        what: "nothing answers on this port: check that the radio is on and running RadioFoundry, and that the \
               cable is in"
            .into(),
    }
    };
    let link_err = |e: DlError, what: &str| match e {
        DlError::Hazard(w) => Refusal::Hazard { what: w },
        DlError::Link(LinkError::Io(e)) => Refusal::Io(e),
        DlError::Link(LinkError::Timeout { .. }) => Refusal::NoAnswer {
            what: format!("RadioFoundry stopped answering ({what})"),
        },
        DlError::Link(e) => Refusal::Rejected {
            what: what.into(),
            status: status_of(&e).map_or_else(|| e.to_string(), |s| format!("{s:?}")),
        },
    };

    // VERSION: RadioFoundry, on a DM-32
    let v = match dl.once(CMD_VERSION, &[], "VERSION") {
        Ok(r) => r,
        Err(DlError::Link(LinkError::Io(e))) => return Err(Refusal::Io(e)),
        Err(DlError::Hazard(w)) => return Err(Refusal::Hazard { what: w }),
        Err(_) => return Err(no_answer()),
    };
    let version = std::str::from_utf8(&v)
        .ok()
        .and_then(|s| parse_version(s).ok())
        .ok_or_else(no_answer)?;
    if !map::DEBUGLINK_NAMES.contains(&version.board.as_str()) {
        return Err(Refusal::WrongBoard {
            board: version.board,
        });
    }
    origin.version = Some(version);
    // INFO_CHIP: the UID for the backup; an HR_C7000 if it says
    if let Ok(r) = dl.once(CMD_INFO_CHIP, &[], "INFO_CHIP")
        && let Ok(chip) = parse_info_chip(&r)
    {
        if let Some(fam) = chip.family
            && fam != ChipFamily::HrC7000
        {
            return Err(Refusal::WrongBoard {
                board: format!("chip family {fam:?}"),
            });
        }
        origin.chip_uid = Some(chip.uid);
    }

    // From here a STUB request has gone out: the codec is parked until the radio restarts.
    *parked = true;
    let offer = match dl.stub(&dl::info(), "the stub offer (INFO)") {
        Ok(r) => parse_info(&r).ok_or_else(|| Refusal::StubLess {
            detail: format!("INFO answered {} bytes without the C7SB magic", r.len()),
        })?,
        Err(DlError::Link(e)) if status_of(&e) == Some(Status::Refused) => {
            return Err(Refusal::ProgrammingLocked);
        }
        Err(DlError::Link(e)) if status_of(&e).is_some() => {
            return Err(Refusal::StubLess {
                detail: format!("INFO answered {:?}", status_of(&e).expect("a status")),
            });
        }
        Err(e) => return Err(link_err(e, "the stub offer (INFO)")),
    };
    origin.offer = Some(offer);
    // the span is INFO's: the stub must fit it, and SRAM, or nothing more is sent
    stub_bin::check_univ_load(&image, offer.load, Some((offer.load, offer.size)))
        .map_err(Refusal::DoesNotFit)?;
    let frames = plan_data(&image, offer.chunk()).map_err(|off| Refusal::Hazard {
        what: format!("the stub's chunk at offset {off}"),
    })?;
    let crc = dm32_proto::lz4::crc32(&image);
    dl.stub(
        &dl::begin(image.len() as u32, crc, offer.load),
        "the stub transfer (BEGIN)",
    )
    .map_err(|e| link_err(e, "the stub transfer (BEGIN)"))?;
    for (off, len) in frames {
        let what = format!("the chunk at offset {off}");
        dl.stub(&dl::data(off as u32, &image[off..off + len]), &what)
            .map_err(|e| link_err(e, &what))?;
    }
    let accepted = match dl.stub(&dl::enter(), "to start the loader (ENTER)") {
        Ok(_) => true,
        Err(DlError::Link(e)) if status_of(&e) == Some(Status::Busy) => {
            return Err(Refusal::Transmitting);
        }
        // the only REFUSED this sends can earn: its magic is always right, so the reason is the watchdog (reason 1)
        Err(DlError::Link(e)) if status_of(&e) == Some(Status::Refused) => {
            return Err(Refusal::Watchdog);
        }
        // every ENTER unanswered: the first may have been taken and the radio jumped; the HELLO below tells
        Err(DlError::Link(LinkError::Timeout { .. })) => false,
        Err(e) => return Err(link_err(e, "to start the loader (ENTER)")),
    };
    let t = dl.t;
    std::thread::sleep(timing.after_enter);
    drain_bounded(t, timing.enter_drain, timing.drain_limit).map_err(Refusal::Io)?;
    match hello_within(t, timing, timing.hello_within) {
        Ok(h) => Ok(h),
        Err(StubError::Io(e)) => Err(Refusal::Io(e)),
        Err(_) => {
            // RadioFoundry still answering means the jump was dropped: PTT went down after ENTER was accepted. The
            // probe's seq starts at FIRST_SEQ, not where the transfer left it: a stub that is running after all reads
            // `02 seq 00 00` inside the frame as a request with op = seq and no payload, so the seq is kept above
            // every stub op (0x01..=0x0E)
            let mut dl = Dl {
                t,
                timing,
                seq: FIRST_SEQ,
            };
            match dl.once(CMD_VERSION, &[], "VERSION") {
                // accepted: the jump was dropped (PTT went down); never answered: it never handed over
                Ok(_) if accepted => Err(Refusal::PttDown),
                Ok(_) => Err(Refusal::EnterUnanswered),
                Err(_) => Err(Refusal::StubSilent),
            }
        }
    }
}

/// The ROM's sign-off: an address in the program flash on a 256-byte boundary past the first, little endian
/// (`00 10 00 03`, `00 c0 00 03`), counted at every offset of `b` (`stub.js` `romSignOffs`).
fn sign_offs(b: &[u8]) -> usize {
    b.windows(4)
        .filter(|w| w[0] == 0 && w[3] == 0x03 && (w[1] | w[2]) != 0)
        .count()
}

fn find(buf: &[u8], pat: &[u8]) -> Option<usize> {
    buf.windows(pat.len()).position(|w| w == pat)
}

/// A boot ROM frame: `02 op sum8 03 payload` (no length).
pub fn rom_frame(op: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = vec![0x02, op, sum8(payload), 0x03];
    f.extend_from_slice(payload);
    f
}

/// The boot ROM's frames that load `image` at `load`: one `0x18` per 256-byte block (padded with 0xFF), then `0x1B`.
pub fn rom_frames(image: &[u8], load: u32) -> Vec<Vec<u8>> {
    let mut padded = image.to_vec();
    padded.resize(image.len().div_ceil(ROM_BLOCK) * ROM_BLOCK, 0xFF);
    let mut out: Vec<Vec<u8>> = padded
        .chunks(ROM_BLOCK)
        .enumerate()
        .map(|(i, block)| {
            let mut p = (load + (i * ROM_BLOCK) as u32).to_be_bytes().to_vec();
            p.extend_from_slice(&[0, 0, 0, 0x40]);
            p.extend_from_slice(block);
            rom_frame(ROM_OP_BLOCK, &p)
        })
        .collect();
    out.push(rom_frame(ROM_OP_GO, &load.to_be_bytes()));
    out
}

enum Ack {
    Ok,
    Nak(Vec<u8>),
    Late(Vec<u8>),
}

/// The ROM's acknowledgement of `sent` (`stub.js` `romAck`): an exact echo of the frame first is dropped; other bytes
/// ahead of the ack are passed over (the ack is the last thing the ROM sends); a NAK, the ROM's sign-off or the
/// timeout fails it.
fn rom_ack(
    t: &mut dyn Transport,
    sent: &[u8],
    timeout: Duration,
    echo_seen: &mut bool,
) -> std::io::Result<Ack> {
    let until = Instant::now() + timeout;
    let mut b: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        let n = b.len().min(sent.len());
        let echo = n > 0 && b[..n] == sent[..n];
        if echo && b.len() >= sent.len() && !b.starts_with(&ROM_ACK) {
            b.drain(..sent.len());
            *echo_seen = true;
            continue;
        }
        if b.ends_with(&ROM_ACK) && !(echo && b.len() < sent.len()) {
            return Ok(Ack::Ok);
        }
        if !echo && sign_offs(&b) > sign_offs(sent) {
            return Ok(Ack::Late(b));
        }
        if !echo && b.ends_with(&ROM_NAK) {
            return Ok(Ack::Nak(b));
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(Ack::Nak(b));
        }
        let k = t.read(&mut chunk, left.min(Duration::from_millis(5)))?;
        if k == 0 {
            std::thread::sleep(Duration::from_millis(1).min(left));
        }
        b.extend_from_slice(&chunk[..k]);
    }
}

fn hex16(b: &[u8]) -> String {
    if b.is_empty() {
        return "nothing received".into();
    }
    let h: Vec<String> = b.iter().take(16).map(|x| format!("{x:02x}")).collect();
    format!("received {}", h.join(" "))
}

/// What the boot ROM path learnt on the way, for the failure's advice (`stub.js` `this.echo`, `this.repeated`).
#[derive(Default)]
struct RomSeen {
    /// The cable sent back an exact copy of something the host sent.
    echo: bool,
    /// Slow cable mode was on.
    repeated: bool,
}

impl RomSeen {
    /// `romLate`: the ROM stopped waiting before the answer reached it.
    fn late(&self, got: &[u8]) -> Refusal {
        Refusal::BootRom {
            failure: RomFailure::Late,
            what: format!(
                "the radio's boot ROM stopped waiting before the answer reached it ({}). {}",
                hex16(got),
                if self.repeated {
                    "It did so even with the answer sent ahead"
                } else {
                    "The cable or a USB hub carries it too slowly: try again with --slow-cable"
                }
            ),
        }
    }

    /// `romError`: the load failed (`what`), with what came instead, the cable's echo and the ways out.
    fn error(&self, what: &str, got: &[u8]) -> Refusal {
        Refusal::BootRom {
            failure: if self.echo {
                RomFailure::Echo
            } else {
                RomFailure::NoAnswer
            },
            what: format!(
                "{what} ({}{}). The radio's boot ROM did not take the loader over this cable. Check that the plug is \
                 all the way in, try a cable with one of these chips: {GOOD_CHIPS}{}",
                hex16(got),
                if self.echo { "; the cable echoes" } else { "" },
                if self.repeated {
                    ""
                } else {
                    ", or try again with --slow-cable"
                }
            ),
        }
    }
}

/// A burst of bytes on the line while the greeting is waited for (`stub.js` `bursts`).
struct Burst {
    at: Instant,
    end: Instant,
    n: usize,
}

/// `stub.js` `waitForRom`: the prompts, then the greeting. `Ok(answered)`: slow cable mode's answers were taken
/// already (`false`: answer now). What came after the greeting is left in `b`.
fn wait_for_rom(
    t: &mut dyn Transport,
    timing: &Timing,
    prompt: &mut dyn RomPrompt,
    seen: &mut RomSeen,
    b: &mut Vec<u8>,
) -> Result<bool, Refusal> {
    let io = Refusal::Io;
    let repeat = timing.rom_repeat.filter(|r| !r.is_zero());
    seen.repeated = repeat.is_some();
    clear(t).map_err(io)?;
    prompt.say(SWITCH_OFF);
    // a real port: the operator's Enter says the radio is off; then the line is cleared, the second prompt said, and
    // the wait (and slow cable mode's answers) start. Nothing is sent before it
    let confirmed = match prompt.radio_off() {
        RadioOff::NotAsked => false,
        RadioOff::Confirmed => {
            clear(t).map_err(io)?;
            prompt.say(SWITCH_ON);
            true
        }
        RadioOff::NoTerminal => return Err(Refusal::NoTerminal),
    };
    let start = Instant::now();
    let until = start + timing.rom_wait;
    // otherwise the second prompt once the line has been quiet that long (the radio off), or at the latest
    // `drain_limit` in
    let mut quiet_from = start;
    let mut on_said = confirmed;
    let mut next_send = start;
    let mut next_tick = start;
    let mut heard: Option<Instant> = None;
    let mut tail: Option<(usize, Instant)> = None;
    let mut bursts: Vec<Burst> = Vec::new();
    let mut seen_bytes: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 256];
    b.clear();
    loop {
        let now = Instant::now();
        if !on_said
            && heard.is_none()
            && (now.duration_since(quiet_from) >= timing.drain_quiet
                || now.duration_since(start) >= timing.drain_limit)
        {
            on_said = true;
            prompt.say(SWITCH_ON);
            next_send = now;
            next_tick = now;
        }
        if on_said && now >= next_tick {
            prompt.countdown(until.saturating_duration_since(now));
            next_tick = now + COUNTDOWN_EVERY;
        }
        if let Some(r) = repeat
            && (on_said || heard.is_some())
            && now >= next_send
        {
            t.write_all(&ROM_REPLY).map_err(io)?;
            next_send = now + r;
        }
        let left = until.saturating_duration_since(now);
        if left.is_zero() {
            return Err(Refusal::BootRom {
                failure: if seen.echo {
                    RomFailure::Echo
                } else {
                    RomFailure::Silent
                },
                what: if seen.echo {
                    "the radio's boot ROM did not answer, and the cable sends back what is sent to it (it echoes): \
                     check that the cable is plugged into the radio all the way, or try another cable"
                        .into()
                } else {
                    "the radio's boot ROM did not answer: switch the radio off, then on again with the cable in"
                        .into()
                },
            });
        }
        let had = b.len();
        let k = t
            .read(&mut chunk, left.min(Duration::from_millis(2)))
            .map_err(io)?;
        let now = Instant::now();
        if k > 0 {
            quiet_from = now;
            b.extend_from_slice(&chunk[..k]);
        }
        // the cable's echo of slow cable mode's answers: the ROM never sends `02 14 00 03`
        if repeat.is_some() {
            while let Some(at) = find(b, &ROM_REPLY) {
                b.drain(at..at + ROM_REPLY.len());
                seen.echo = true;
            }
        }
        let new = b.len().saturating_sub(had);
        if new > 0 {
            match bursts.last_mut() {
                Some(last) if now.duration_since(last.end) < BURST_GAP => {
                    last.n += new;
                    last.end = now;
                }
                _ => bursts.push(Burst {
                    at: now,
                    end: now,
                    n: new,
                }),
            }
            seen_bytes.extend_from_slice(&b[had..]);
        }
        if heard.is_none()
            && let Some(last) = bursts.last()
            && now.duration_since(last.end) >= GROUP_QUIET
        {
            if let [one, two] = &bursts[..] {
                let apart = two.at.duration_since(one.at);
                if one.n >= GARBLED_MIN
                    && two.n >= GARBLED_MIN
                    && (GARBLED_APART.0..=GARBLED_APART.1).contains(&apart)
                {
                    return Err(Refusal::BootRom {
                        failure: RomFailure::Garbled,
                        what: format!(
                            "the radio's boot ROM greeted, but the bytes came through the cable wrong ({}): the \
                             cable reads the radio's line at the wrong rate or badly. Try another cable",
                            hex16(&seen_bytes)
                        ),
                    });
                }
            }
            bursts.clear();
            seen_bytes.clear();
        }
        if let Some(at) = find(b, &ROM_HELLO) {
            b.drain(..at + ROM_HELLO.len());
            if repeat.is_none() {
                return Ok(false);
            }
            heard = Some(now);
            tail = None;
            continue;
        }
        if repeat.is_some()
            && (find(b, &ROM_NAK).is_some()
                || heard.is_some_and(|h| {
                    sign_offs(b) == 0 && now.duration_since(h) >= timing.rom_repeat_after
                }))
        {
            b.clear();
            return Ok(true);
        }
        if heard.is_some() && sign_offs(b) > 0 {
            return Err(Refusal::BootRom {
                failure: RomFailure::Late,
                what: format!(
                    "the radio's boot ROM greeted, but none of the answers sent ahead reached it and it started the \
                     firmware ({}): the radio does not receive what the cable sends. Check that the plug is all the \
                     way in, or try a cable with one of these chips: {GOOD_CHIPS}",
                    hex16(b)
                ),
            });
        }
        if b.len() >= 4 && sign_offs(&b[b.len() - 4..]) == 1 {
            match tail {
                Some((n, at)) if n == b.len() && at.elapsed() >= SIGN_OFF_QUIET => {
                    return Err(Refusal::BootRom {
                        failure: RomFailure::Late,
                        what: if seen.repeated {
                            format!(
                                "the radio started its firmware without taking the loader, even with the answer \
                                 sent ahead ({})",
                                hex16(b)
                            )
                        } else {
                            format!(
                                "the radio started its firmware: its boot ROM's greeting did not come through ({}). \
                                 The cable or a USB hub may carry it too slowly: try again with --slow-cable",
                                hex16(b)
                            )
                        },
                    });
                }
                Some((n, _)) if n == b.len() => {}
                _ => tail = Some((b.len(), Instant::now())),
            }
        } else {
            tail = None;
        }
        if b.len() > 64 && tail.is_none() {
            b.drain(..b.len() - 3);
        }
        if k == 0 {
            std::thread::sleep(Duration::from_millis(1).min(left));
        }
    }
}

fn from_boot_rom(
    t: &mut dyn Transport,
    timing: &Timing,
    image: Vec<u8>,
    prompt: &mut dyn RomPrompt,
) -> Result<Hello, Refusal> {
    // nothing goes out before the image is known to fit where the ROM puts it
    stub_bin::check_univ_load(&image, stub_bin::BOOT_ROM_LOAD, None)
        .map_err(Refusal::DoesNotFit)?;
    let frames = rom_frames(&image, stub_bin::BOOT_ROM_LOAD);
    let io = Refusal::Io;

    // the prompts and the greeting
    let mut seen = RomSeen::default();
    let mut b = Vec::new();
    let answered = wait_for_rom(t, timing, prompt, &mut seen, &mut b)?;
    if !answered {
        // answer at once: the ROM waits about 48 ms
        t.write_all(&ROM_REPLY).map_err(io)?;
    }
    std::thread::sleep(Duration::from_millis(50));
    let mut reply = b;
    reply.extend(read_exact(t, 4096, Duration::ZERO).map_err(io)?);
    if answered {
        // the NAKs of the answers still on their way: gone before block 0 (the ROM has no timeout once it took one)
        let until = Instant::now() + Duration::from_millis(1500);
        let mut quiet = Instant::now();
        while quiet.elapsed() < Duration::from_millis(100) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
            let more = read_exact(t, 4096, Duration::ZERO).map_err(io)?;
            if !more.is_empty() {
                reply.extend(more);
                quiet = Instant::now();
            }
        }
    }
    if sign_offs(&reply) > 0 {
        return Err(seen.late(&reply));
    }
    if find(&reply, &ROM_REPLY).is_some() {
        seen.echo = true;
    }

    let blocks = frames.len() - 1;
    for (i, f) in frames.iter().enumerate() {
        let what = if i < blocks {
            format!("stub block {i}")
        } else {
            "the start command".into()
        };
        let mut got = Vec::new();
        let mut ok = false;
        for _ in 0..if i < blocks { ROM_TRIES } else { 1 } {
            clear(t).map_err(io)?;
            t.write_all(f).map_err(io)?;
            match rom_ack(t, f, timing.rom_ack, &mut seen.echo).map_err(io)? {
                Ack::Ok => {
                    ok = true;
                    break;
                }
                Ack::Late(g) => {
                    return Err(Refusal::BootRom {
                        failure: RomFailure::Late,
                        what: format!(
                            "the radio's boot ROM stopped waiting during the load ({}): switch it off and try again",
                            hex16(&g)
                        ),
                    });
                }
                Ack::Nak(g) => got = g,
            }
        }
        if !ok {
            return Err(seen.error(&format!("{what} was not acknowledged"), &got));
        }
    }
    hello_within(t, timing, timing.hello_within).map_err(|e| match e {
        StubError::Io(e) => Refusal::Io(e),
        _ => Refusal::BootRom {
            failure: if seen.echo {
                RomFailure::Echo
            } else {
                RomFailure::NoAnswer
            },
            what: format!(
                "the stub was started but does not answer{}: switch the radio off and try again",
                if seen.echo { " (the cable echoes)" } else { "" }
            ),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A seq of 0x58 followed by a length byte of 01 is `58 01` (X 1 to the CPS shim) inside the frame, whatever the
    /// payload: clean_seq skips it.
    #[test]
    fn clean_seq_skips_a_seq_that_forms_a_hazard_with_the_length() {
        let p = [0u8];
        let f = encode(DL_STUB, 0x58, &p).unwrap();
        assert_eq!(&f[3..5], &[0x58, 0x01]);
        assert!(stream_hazard(&f).is_some());
        let s = clean_seq(0x58, DL_STUB, &p).unwrap();
        assert_ne!(s, 0x58);
        assert_eq!(s, 0x59);
        assert!(stream_hazard(&encode(DL_STUB, s, &p).unwrap()).is_none());
        // a clean hint is kept
        assert_eq!(clean_seq(0x41, DL_STUB, &p), Some(0x41));
    }
}
