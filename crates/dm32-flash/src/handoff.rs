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
//! opened behind `ReadOnlyGuard` therefore refuses them (an I/O error here); stage 6 runs on the simulator only, and
//! the real port's flash path (stage 7) needs its own guard. This is the choice the plan asked to be documented.
//!
//! **The boot ROM** (`stub.js` `loadThroughRom`, `hardware-dm32.md` 13.3): the radio is switched on with the cable in;
//! the ROM greets with `02 24 00 03` and takes `02 14 00 03` within about 48 ms, then the stub in 256-byte blocks
//! (`02 18 sum 03` + address BE + `00 00 00 40` + block, each acknowledged `02 05 00 03`, a NAK `02 0a 00 03` sent
//! again, 3 tries) and the start (`02 1b sum 03` + address). A cable that echoes is allowed for. The web flasher's
//! slow-cable mode (answers sent ahead of the greeting) is not here: a simulator answers in time.

use crate::map;
use crate::stub::{BoardProfile, Hello, StubError, StubLink, Timing, clear, read_exact, sum8};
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
    /// The boot ROM path failed past its greeting.
    BootRom {
        what: String,
    },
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
            Self::BootRom { what } => write!(f, "{what}"),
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

/// Reach the stub `how`, with the firmware tree's timings.
pub fn enter(t: &mut dyn Transport, how: Entry) -> Result<StubLink<'_>, EnterError> {
    enter_with(t, how, Timing::default())
}

/// [`enter`] with the given timings (tests shorten the waits).
pub fn enter_with(
    t: &mut dyn Transport,
    how: Entry,
    timing: Timing,
) -> Result<StubLink<'_>, EnterError> {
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
        Entry::BootRom => from_boot_rom(t, &timing, stub_image()),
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
fn rom_ack(t: &mut dyn Transport, sent: &[u8], timeout: Duration) -> std::io::Result<Ack> {
    let until = Instant::now() + timeout;
    let mut b: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        let n = b.len().min(sent.len());
        let echo = n > 0 && b[..n] == sent[..n];
        if echo && b.len() >= sent.len() && !b.starts_with(&ROM_ACK) {
            b.drain(..sent.len());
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

fn from_boot_rom(t: &mut dyn Transport, timing: &Timing, image: Vec<u8>) -> Result<Hello, Refusal> {
    // nothing goes out before the image is known to fit where the ROM puts it
    stub_bin::check_univ_load(&image, stub_bin::BOOT_ROM_LOAD, None)
        .map_err(Refusal::DoesNotFit)?;
    let frames = rom_frames(&image, stub_bin::BOOT_ROM_LOAD);
    let io = Refusal::Io;

    // the greeting
    clear(t).map_err(io)?;
    let until = Instant::now() + timing.rom_wait;
    let mut b: Vec<u8> = Vec::new();
    let mut tail: Option<(usize, Instant)> = None;
    let mut chunk = [0u8; 256];
    loop {
        if let Some(at) = find(&b, &ROM_HELLO) {
            b.drain(..at + ROM_HELLO.len());
            break;
        }
        if b.len() >= 4 && sign_offs(&b[b.len() - 4..]) == 1 {
            match tail {
                Some((n, at)) if n == b.len() && at.elapsed() >= SIGN_OFF_QUIET => {
                    return Err(Refusal::BootRom {
                        what: "the radio started its firmware: its boot ROM's greeting did not come through".into(),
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
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Refusal::NoAnswer {
                what: "the radio's boot ROM did not answer: switch the radio off, then on again with the cable in"
                    .into(),
            });
        }
        let k = t
            .read(&mut chunk, left.min(Duration::from_millis(5)))
            .map_err(io)?;
        if k == 0 {
            std::thread::sleep(Duration::from_millis(1).min(left));
        }
        b.extend_from_slice(&chunk[..k]);
    }
    // answer at once: the ROM waits about 48 ms
    t.write_all(&ROM_REPLY).map_err(io)?;
    std::thread::sleep(Duration::from_millis(50));
    let mut reply = b;
    reply.extend(read_exact(t, 4096, Duration::ZERO).map_err(io)?);
    if sign_offs(&reply) > 0 {
        return Err(Refusal::BootRom {
            what: format!(
                "the radio's boot ROM stopped waiting before the answer reached it ({}): the cable or a USB hub \
                 carries it too slowly",
                hex16(&reply)
            ),
        });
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
            match rom_ack(t, f, timing.rom_ack).map_err(io)? {
                Ack::Ok => {
                    ok = true;
                    break;
                }
                Ack::Late(g) => {
                    return Err(Refusal::BootRom {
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
            return Err(Refusal::BootRom {
                what: format!(
                    "{what} was not acknowledged ({}): the radio's boot ROM did not take the loader over this cable",
                    hex16(&got)
                ),
            });
        }
    }
    hello_within(t, timing, timing.hello_within).map_err(|e| match e {
        StubError::Io(e) => Refusal::Io(e),
        _ => Refusal::BootRom {
            what: "the stub was started but does not answer: switch the radio off and try again"
                .into(),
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
