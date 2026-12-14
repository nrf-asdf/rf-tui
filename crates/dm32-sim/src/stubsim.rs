//! The flash side of the simulated DM-32UV: the debug link's STUB command (0x1A) as the firmware runs it, the serial
//! boot ROM, the HR_C7000 RAM stub, and both flash chips. Stage 6's flasher is proven against this alone, so every
//! rule cites where it comes from; where the firmware and the web flasher's fake disagree, the firmware wins.
//!
//! **What runs the line** ([`Line`]): RadioFoundry (the existing debug link and CPS paths in `radio.rs`), the 100 ms
//! between an accepted ENTER and the jump, the boot ROM before and after the host's answer, a start (the bootloader
//! starting what the program flash holds), the stub, nothing (no firmware starts), or nothing until a power cycle (a
//! power cut). Off the firmware, the radio's clock follows real time at every read and write, never faster, plus the
//! time the sim models (below); nothing is slept but the host's own waits, as `radio.rs` does for the debug link.
//! Following real time is deliberate (controller's ruling, stage 6 Task 4 fix round 1): a host whose real timeouts
//! are too short for the radio fails here as it would on the radio.
//!
//! **The STUB command** (`core/stubentry/stub_entry.c` 90-156, `stub_load.c` 41-148, `platform/hrc7000/system.c`
//! 144-190): the first request parks the codec and fetches the span (`HRC_STUB_BASE`/`HRC_STUB_SIZE`, platform.h
//! 307-311, [`SimConfig::stub_span`]); ENTER while on air is busy before anything else; INFO, BEGIN (length, magic,
//! 0 < total <= span, entry inside the image, the region zeroed), DATA (armed, 1..=59 bytes inside the total) and
//! ENTER (length, magic, armed and every byte received, the CRC-32: a bad one is status 2, where `fakec7000.js` says
//! 4). An accepted ENTER jumps `STUB_ENTER_DELAY_MS` (100 ms) later unless the radio is on air by then (PTT went down:
//! the jump is dropped and RadioFoundry runs on); otherwise the settings are flushed and the stub starts with
//! `LCSFC_BAUDR = 4`. Bytes that arrive in those 100 ms go to the firmware's receive buffer, which nothing reads after
//! the jump: they are dropped (and, on a dropped jump, not replayed: the host waits 300 ms after ENTER anyway).
//!
//! **The boot ROM** (`docs/spec/hardware-dm32.md` 13.3, measured): after power-on or the stub's soft reset it sends
//! one `00` and the greeting `02 24 00 03` ([`RomTiming::greet_ms`] later: 0.6 to 2.7 s measured); bytes before the
//! greeting are dropped; the host's `02 14 00 03` must reach it within [`RomTiming::window_ms`] (about 48 ms) or it
//! sends `00 10 00 03` and starts the firmware. The sim opens that window when the read that returns the greeting's
//! last byte happens, not when it queued the greeting, so a host thread the scheduler ran late is not failed for it,
//! and the greeting and the sign-off never come in one read. After the answer it waits for ever: `0x18` blocks (address, `00 00 00
//! 40`, 256 bytes; ACK `02 05 00 03`, a bad checksum NAK `02 0a 00 03`), a second answer NAKed, `0x1B` starts what was
//! loaded at its address. Each block costs its wire time plus 10 ms of the ROM's own (measured 28 to 40 ms an ack for
//! 268 bytes, 23 ms of it wire: the 10 ms is an assumption inside that range). With [`SimConfig::cable_latency_ms`]
//! what the host writes while the boot ROM has the line is in flight that long (plus its wire time) and reaches the
//! ROM in order when it arrives, interleaved in time with the ROM's own steps: an answer that arrives before the
//! greeting is dropped, one that arrives after the window's end finds the ROM signed off. A cable that echoes
//! (`rom_echo`) sends the bytes back as they are written.
//!
//! **Starting from flash**: with no answer the ROM checks flash 0 for the Dahua flag (`thd\x0c`, hardware-dm32.md 1.2)
//! and runs the Baofeng bootloader, which starts the application at 0x0300C000 directly with code (1.2: no header, no
//! checksum). The tree records no check by the bootloader, so a half-written application is modelled as **nothing
//! answering** (the code runs into what the cut left), which leaves the boot ROM, at every power-on, as the only way
//! back: recovery goes through `Entry::BootRom`. "Half-written" is what the sim can know, and it is kept **per
//! sector**: an application-area sector (0x0300C000..0x030E8000) whose WRITE a power cut stopped, until a later WRITE
//! or SPI erase of that sector completes. A mix of whole old and new sectors is not detected (the sim does not run the
//! code), so the radio starting again proves nothing about the image: **judge convergence by
//! `SimHandle::program_flash() == want`**, the whole chip. A cut in the codec slot leaves the application whole:
//! RadioFoundry starts and its codec check fails (below). An application whose first 64 bytes are blank, or without the
//! `RadioFoundry` mark (`fakec7000.js` `firmware`: a stock one, which has no debug link), answers nothing here
//! either. RadioFoundry starts [`RomTiming::boot_ms`] after the sign-off (`fakec7000.js` `bootTime`; an assumption,
//! the tree has no measured figure), its VERSION `git=` read from the program flash where the build pastes
//! `RFOUNDRY_GIT` next to fixed text (`hostlink.c:198`, `aprsis.c:96`, `net_services.c:171`: the same places
//! `dm32_flash::image::git_of_image` reads, implemented here on its own), the first found from the application's
//! start. The running image's length is not knowable from the flash (no header; a write plan sends only the sectors
//! that differ), so the search covers the whole application area: a shorter new image over an older one leaves the
//! older one's tail, and any mark in it, behind. Tests that care compare the whole flash. Its `codec=` is the
//! firmware's own slot check at start (`codec_slot.h` 72-115 `codec_slot_check`, the signature `vocoder.c` 78-101
//! checks after the copy, `hal_vocoder.h` 62-75, `vocoder.c` 237-266 `profile`): `dm32-` and the stock tag (three
//! digits at least), or `absent`. A soft reset left `LCSFC_BAUDR` other than 4 leaves the radio dark until a power
//! cycle (hardware-dm32.md 1.1). With [`Faults::silent_after_reset`](crate::Faults) RadioFoundry runs after the stub's
//! soft reset but its host link is silent until [`SimHandle::power_cycle`](crate::SimHandle::power_cycle).
//!
//! **The stub** (no source in the tree: `stub/stubtool.py` `FakeRadio` 2088-2260 and `fakec7000.js` 607-752 are the
//! oracle, with the firmware's HELLO): frames `02 op lenHi lenLo sum8 03 payload`, a bad sum answered BADSUM. It runs
//! only a universal image (the `UCFG` parameter block at 0x80) started at its load address, and stops (silent) when
//! its loaded copy would overlap its run address (hardware-dm32.md 17.2). HELLO protocol 7: `C7STUB`, 7, 1032, the
//! load address, `0x0808`, the board and flags CONFIG set, run, image length, `.bss` end, stack low/top, and the
//! stack used (168 bytes, measured, 17.2). PEEK of timer 2 counts down at 84 MHz after the debug link's entry and 24
//! MHz after the boot ROM's (17.2), on the sim's clock; other addresses read the stub's image in its run range, else
//! zero. POKE (the restart sequence of `stub.js` 908-916; `SYS_SOFT_RSTN = 0` answers nothing and resets the chip
//! into the boot ROM). SPI (op 5) passes JEDEC (GD25Q80 `c8 40 14` and GD25Q128 `c8 40 18`, hardware-dm32.md 95,
//! 1251-1253), read, write enable / disable, status, the 4 KB, 32 KB (0x52) and 64 KB (0xD8) erases, the chip erase
//! (0x60 / 0xC7) and page program through. SUMS, READ (raw, LZ4 or
//! blank records), CONFIG (16 bytes, the uart field at most 3), the LED ops, WRITE (op 0x0E: whole sector, erased then
//! programmed, CRC-32 of the read-back). A request selects a chip by flags bit 0 and the program flash's SSI, or flags
//! bit 1 with chip select 18 for the data flash; nothing selected reads blank and WRITE answers 0x0F. With
//! `SimConfig::strict` (the default) the stub also answers TOOLONG to SUMS or READ of more than 16 sectors and refuses
//! WRITE before CONFIG (BADOP: hardware-dm32.md 17.2 says "an unconfigured monitor refuses writes", the status is the
//! sim's choice). That is **stricter than `fakec7000.js`**, which takes both: the real stub's limits are not
//! confirmed anywhere in the tree, and the host never needs more. Faults: `stub_protocol` (6: no WRITE, as
//! `fakec7000.js` `stubWrite: false`), `wrong_config_echo` (CONFIG answered but not taken). Not modelled: the baud ops
//! (0x0B/0x0C, answered BADOP), other payload limits, the NAND path (the DM-32 has none).
//!
//! **The chips**: the program flash is [`SimConfig::program_flash`] (READ_MEM reads it too), the data flash the sim's
//! one ([`SimConfig::spi`], the same bytes the CPS paths use). Erase sets a 4 KB sector to `FF`, a program only clears
//! bits (`old & new`) and wraps inside its 256-byte page. The stub writes the data flash too if asked (the
//! firmware's 0x700000 floor is its own driver's, not the stub's); the host never asks, and `data_flash_writes`
//! counts it. **Any erase (sector, block or chip) or program that touches the program flash below 0x0300C000 panics
//! the sim** (`fakec7000.js` 642, 692), counted first in `writes_below_app`.
//!
//! **Time** (moved on the clock and counted in `radio_ms`, never slept): every stub and boot ROM byte at 115200 baud,
//! 10 bits a byte (the rate the stub keeps, 17.2); a 4 KB erase 50 ms and a 256-byte page program 0.7 ms (GigaDevice
//! GD25Q80 / GD25Q128 typical figures: assumptions, not measured on a DM-32), 32 KB 150 ms, 64 KB 250 ms, a chip
//! erase 250 ms a 64 KB block (assumed); a sector read for SUMS or READ 2 ms (an assumption).
//!
//! **A power cut** ([`SimHandle::arm_power_cut_after_writes`](crate::SimHandle::arm_power_cut_after_writes): it
//! counts WRITE requests, retries included, from when it is armed, not sectors; it fires once): the sectors written
//! before stay written; the cut sector has been erased and the first half of its data programmed (the chip
//! erases, then programs; the cut is put halfway through the program), the rest of it `FF`; no reply; nothing
//! answers until a power cycle.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use dm32_proto::lz4::{crc32, lz4_encode_block};

use crate::image::synthetic_image;
use crate::radio::{Sim, SimConfig};

/// `HRC_STUB_BASE` / `HRC_STUB_SIZE` (platform/hrc7000/platform.h 307-311).
pub const STUB_SPAN: (u32, u32) = (0x0004_4000, 0x0001_4000);

const SECTOR: usize = 4096;
const PAGE: usize = 256;
/// The application's first byte and the codec slot's, as program flash offsets (hardware-dm32.md 13.2).
const APP: usize = 0xC000;
const SLOT: usize = 0xE8000;
/// The codec slot's magic (`codec_slot.h`, "DDRC").
const SLOT_MAGIC: u32 = 0x4352_4444;
/// The Dahua flag the boot ROM looks for at flash 0 (hardware-dm32.md 1.2).
const DAHUA_FLAG: [u8; 4] = [0x74, 0x68, 0x64, 0x0C];

// the debug link's STUB command (stub_load.h, dl_frame.h)
const STUB_MAGIC: u32 = 0x4253_3743;
const STUB_CHUNK_MAX: u32 = 59;
const STUB_ENTER_DELAY_US: u64 = 100_000;
const DL_OK: u8 = 0;
const DL_BAD_ARG: u8 = 2;
const DL_BUSY: u8 = 3;
const DL_REFUSED: u8 = 7;

// the boot ROM (hardware-dm32.md 13.3)
const ROM_HELLO: [u8; 4] = [0x02, 0x24, 0x00, 0x03];
const ROM_REPLY: [u8; 4] = [0x02, 0x14, 0x00, 0x03];
const ROM_ACK: [u8; 4] = [0x02, 0x05, 0x00, 0x03];
const ROM_NAK: [u8; 4] = [0x02, 0x0A, 0x00, 0x03];
const ROM_SIGN_OFF: [u8; 4] = [0x00, 0x10, 0x00, 0x03];
const ROM_BLOCK_US: u64 = 10_000;

// the stub (stub.js, stubtool.py)
const OK: u8 = 0x05;
const BADSUM: u8 = 0x0A;
const BADOP: u8 = 0x0B;
const TOOLONG: u8 = 0x0E;
const NOWEL: u8 = 0x0F;
/// The sectors one SUMS or READ may name under `SimConfig::strict` (`stub.js` `WINDOW` / `PACK`).
const WINDOW_MAX: usize = 16;
const SSI_PROG: u32 = 0x0400_0000;
const DATA_CS: u8 = 18;
const TIMER2_VALUE: u32 = 0x1400_0018;
const LCSFC_BAUDR: u32 = 0x1100_0030;
const SYS_SOFT_RSTN: u32 = 0x1100_0000;
const HELLO_MAX_PAYLOAD: u16 = 1032;
/// The deepest stack use measured on two HR_C7000 boards (hardware-dm32.md 17.2).
const STACK_USED: u32 = 168;
/// Timer 2's rate: 84 MHz under RadioFoundry's clocks, 24 MHz after a boot ROM load (hardware-dm32.md 17.2).
const HZ_FIRMWARE: u64 = 84_000_000;
const HZ_ROM: u64 = 24_000_000;

// time (see the module docs)
const BAUD: u64 = 115_200;
const ERASE_US: u64 = 50_000;
const ERASE_32K_US: u64 = 150_000;
const ERASE_64K_US: u64 = 250_000;
const PAGE_PROGRAM_US: u64 = 700;
const SECTOR_READ_US: u64 = 2_000;

/// What a byte count costs on the wire at 115200 baud, 10 bits a byte.
fn wire_us(n: usize) -> u64 {
    n as u64 * 10 * 1_000_000 / BAUD
}

fn sum8(b: &[u8]) -> u8 {
    b.iter().fold(0u8, |a, &x| a.wrapping_add(x))
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().expect("4 bytes"))
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes(b[..4].try_into().expect("4 bytes"))
}

fn be16(b: &[u8]) -> usize {
    usize::from(u16::from_be_bytes([b[0], b[1]]))
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The boot ROM's timing and the firmware's start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RomTiming {
    /// Power-on (or the stub's soft reset) to the greeting: 0.6 to 2.7 s measured (hardware-dm32.md 13.3); 600 ms.
    pub greet_ms: u32,
    /// The greeting to the last moment the host's answer is taken: about 48 ms measured (46 works, 100 fails).
    pub window_ms: u32,
    /// The sign-off to RadioFoundry answering: `fakec7000.js` `bootTime` (1500 ms; an assumption).
    pub boot_ms: u32,
}

impl Default for RomTiming {
    fn default() -> Self {
        Self {
            greet_ms: 600,
            window_ms: 48,
            boot_ms: 1500,
        }
    }
}

/// [`SimHandle::arm_bad_writes`](crate::SimHandle::arm_bad_writes): counting WRITE requests from when it is armed,
/// those from `after` for `count` leave a bit wrong in their sector (byte 100, `^ 0x10`, `fakec7000.js` 646-649),
/// which their read-back CRC shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadWrite {
    pub after: usize,
    pub count: usize,
}

/// What the radio is doing on the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line {
    /// RadioFoundry answers (the debug link, CPS).
    Firmware,
    /// RadioFoundry runs after the stub's soft reset, its host link silent until a power cycle (`silent_after_reset`).
    SilentFirmware,
    /// An ENTER was accepted: the jump comes 100 ms later (`STUB_ENTER_DELAY_MS`).
    EnterPending,
    /// The boot ROM, before the host's answer.
    Rom,
    /// The boot ROM, loading.
    RomLoad,
    /// The ROM signed off: the bootloader starts what the program flash holds.
    Booting,
    /// The stub runs.
    Stub,
    /// Nothing answers until a power cycle: no RadioFoundry started (a half-written, blank or stock application), or
    /// what was jumped to is no stub.
    Dark,
    /// The power died: nothing at all until a power cycle.
    Off,
}

/// One stub request as the stub took it, and its reply's status (`None`: no reply).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StubFrame {
    pub op: u8,
    pub payload: Vec<u8>,
    pub status: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Chip {
    Prog,
    Data,
}

/// The stub running: where it was loaded, its parameter block, and its state.
#[derive(Debug, Clone)]
struct Stub {
    image: Vec<u8>,
    load: u32,
    run: u32,
    end: u32,
    hz: u64,
    board: u8,
    flags: u8,
    /// The flash chips' write enable latches (program flash, data flash).
    wel: [bool; 2],
}

/// The flash side's state (see the module docs).
#[derive(Debug, Clone)]
pub(crate) struct FlashSide {
    pub(crate) line: Line,
    /// When the line's next timed step is due (`clock_us`): the jump, the greeting, the window's end, the start.
    at_us: u64,
    /// The boot ROM has greeted.
    greeted: bool,
    /// Bytes still to be read before the greeting's last one reaches the host: its window starts then.
    pub(crate) greet_left: Option<usize>,
    // stub_load_t (RAM: from zero at each firmware start)
    ready: bool,
    region: Vec<u8>,
    load_addr: u32,
    armed: bool,
    total: u32,
    crc: u32,
    entry: u32,
    received: u32,
    // the boot ROM
    rom_in: Vec<u8>,
    rom_blocks: BTreeMap<u32, Vec<u8>>,
    /// What the host wrote that the cable still carries (`cable_latency_ms`): (arrival on the clock, bytes), in order.
    in_flight: VecDeque<(u64, Vec<u8>)>,
    // the stub
    stub: Option<Stub>,
    stub_in: Vec<u8>,
    /// The XIP controller's divider as the last POKE left it (4: the reset value the ROM reads flash at).
    baudr: u32,
    /// The last reset was the stub's soft reset (not a power cycle).
    soft_reset: bool,
    /// Program flash sectors a power cut left half written.
    torn: BTreeSet<usize>,
    /// WRITE requests taken over the sim's life; the armed faults hold absolute indexes into this count.
    pub(crate) writes: usize,
    /// The WRITE (by index) a power cut stops ([`crate::SimHandle::arm_power_cut_after_writes`]).
    pub(crate) cut_at: Option<usize>,
    /// The WRITEs (by index, [from, to)) that leave a bit wrong ([`crate::SimHandle::arm_bad_writes`]).
    pub(crate) bad: Option<(usize, usize)>,
    /// Erases and programs on the data flash (a WRITE counts one).
    pub(crate) data_writes: u32,
    pub(crate) frames: Vec<StubFrame>,
    pub(crate) writes_below_app: u32,
    pub(crate) codec_parked: bool,
    pub(crate) on_air: bool,
    pub(crate) settings_flushes: u32,
    pub(crate) replies: u32,
}

impl FlashSide {
    pub(crate) fn new(cfg: &SimConfig) -> Self {
        let mut fs = Self {
            line: Line::Firmware,
            at_us: 0,
            greeted: false,
            greet_left: None,
            ready: false,
            region: Vec::new(),
            load_addr: 0,
            armed: false,
            total: 0,
            crc: 0,
            entry: 0,
            received: 0,
            rom_in: Vec::new(),
            rom_blocks: BTreeMap::new(),
            in_flight: VecDeque::new(),
            stub: None,
            stub_in: Vec::new(),
            baudr: 4,
            soft_reset: false,
            torn: BTreeSet::new(),
            writes: 0,
            cut_at: None,
            bad: None,
            data_writes: 0,
            frames: Vec::new(),
            writes_below_app: 0,
            codec_parked: false,
            on_air: false,
            settings_flushes: 0,
            replies: 0,
        };
        if cfg.boot_rom {
            fs.enter_rom(0, cfg.rom);
        }
        fs
    }

    /// RadioFoundry runs again (a restart the test asks for): the flash side's RAM state gone.
    pub(crate) fn reset_to_firmware(&mut self) {
        self.line = Line::Firmware;
        self.greeted = false;
        self.greet_left = None;
        self.ready = false;
        self.armed = false;
        self.received = 0;
        self.rom_in.clear();
        self.rom_blocks.clear();
        self.in_flight.clear();
        self.stub = None;
        self.stub_in.clear();
        self.soft_reset = false;
        self.codec_parked = false;
        self.baudr = 4;
    }

    /// Off the firmware: the clock follows real time and the bytes are the flash side's.
    pub(crate) fn clocked(&self) -> bool {
        self.line != Line::Firmware
    }

    /// Power-on or the stub's soft reset: the boot ROM, greeting `greet_ms` from `now_us`.
    fn enter_rom(&mut self, now_us: u64, rom: RomTiming) {
        self.line = Line::Rom;
        self.greeted = false;
        self.greet_left = None;
        self.at_us = now_us + u64::from(rom.greet_ms) * 1000;
        self.rom_in.clear();
        self.rom_blocks.clear();
        self.stub = None;
        self.stub_in.clear();
    }
}

/// The universal stub's [run, end) from its parameter block (`UCFG` at 0x80, layout 2 or later, block at least 0x40),
/// as the stub's own entry code reads it.
fn univ_layout(image: &[u8]) -> Option<(u32, u32)> {
    if image.len() < 0xC0 || &image[0x80..0x84] != b"UCFG" {
        return None;
    }
    let u16le = |o: usize| u16::from_le_bytes([image[o], image[o + 1]]);
    (u16le(0x84) >= 2 && u16le(0x86) >= 0x40).then(|| (le32(&image[0xB8..]), le32(&image[0xBC..])))
}

/// The `RFOUNDRY_GIT` a build carries, where it pastes the macro next to fixed text (`hostlink.c:198`,
/// `aprsis.c:96`, `net_services.c:171`): 7 to 40 lower-case hex digits, optionally `-dirty`. The first found.
fn image_git(b: &[u8]) -> Option<String> {
    const MARKS: [(&[u8], &[u8]); 3] = [
        (b"\nfirmware: ", b"\ndmr_id: "),
        (b"vers RadioFoundry ", b"\0"),
        (b"\0 ", b"\0"),
    ];
    for (pre, post) in MARKS {
        let mut from = 0;
        while let Some(i) = find(&b[from..], pre) {
            let s = from + i + pre.len();
            from += i + 1;
            let hex = b[s..]
                .iter()
                .take_while(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
                .count();
            if !(7..=40).contains(&hex) {
                continue;
            }
            let end = if b[s + hex..].starts_with(b"-dirty") {
                s + hex + 6
            } else {
                s + hex
            };
            if b[end..].starts_with(post) {
                return Some(String::from_utf8_lossy(&b[s..end]).into_owned());
            }
        }
    }
    None
}

/// `key=value` in a VERSION text: the line replaced, or added.
fn set_key(text: &str, key: &str, value: &str) -> String {
    let pre = format!("{key}=");
    let mut found = false;
    let mut out: String = text
        .lines()
        .map(|l| {
            if l.starts_with(&pre) {
                found = true;
                format!("{pre}{value}\n")
            } else {
                format!("{l}\n")
            }
        })
        .collect();
    if !found {
        out.push_str(&format!("{pre}{value}\n"));
    }
    out
}

impl Sim {
    /// The radio's clock brought up to real time (never past it), and what falls due on the way done.
    pub(crate) fn follow_real(&mut self) {
        let real = std::time::Instant::now();
        if let Some(t) = self.last_sync.replace(real) {
            self.pass(u64::try_from(real.duration_since(t).as_micros()).unwrap_or(u64::MAX));
        }
    }

    /// The radio busy for `us` (wire, flash): the clock runs on, counted in `radio_us`.
    fn spend(&mut self, us: u64) {
        self.radio_us += us;
        self.clock_us = self.clock_us.saturating_add(us);
    }

    /// `on_air()` (stub_entry.c 67-81): the radio core transmitting, or something else on air ([`FlashSide::on_air`]).
    fn on_air(&mut self) -> bool {
        if self.fs.on_air {
            return true;
        }
        self.live().transmitting()
    }

    /// The flash side's timed steps up to now, in order.
    pub(crate) fn flash_tick(&mut self) {
        let rom = self.cfg.rom;
        loop {
            let now = self.clock_us;
            let due = now >= self.fs.at_us;
            // bytes the cable carried here by now, unless a step of the line falls due before they arrive
            let timed = matches!(self.fs.line, Line::EnterPending | Line::Rom | Line::Booting);
            if let Some(&(arrives, _)) = self.fs.in_flight.front()
                && arrives <= now
                && !(timed && due && self.fs.at_us < arrives)
            {
                let (arrives, bytes) = self.fs.in_flight.pop_front().expect("a front");
                self.flash_take(&bytes, arrives);
                continue;
            }
            match self.fs.line {
                Line::EnterPending if due => {
                    // stub_entry.c 142-154: after the delay, on air drops the jump; else flush, tx off, jump
                    if self.on_air() {
                        self.fs.line = Line::Firmware;
                        continue;
                    }
                    self.fs.settings_flushes += 1;
                    let image = self.fs.region[..self.fs.total as usize].to_vec();
                    let (load, entry) = (self.fs.load_addr, self.fs.entry);
                    self.fs.baudr = 4; // system.c 175-176
                    self.start_stub(image, load, entry, HZ_FIRMWARE);
                }
                Line::Rom if due && !self.fs.greeted => {
                    self.out.push_back(0x00);
                    self.out.extend(ROM_HELLO);
                    self.fs.greeted = true;
                    // the window opens when the host reads the greeting (`greeting_read`)
                    self.fs.greet_left = Some(self.out.len());
                    self.fs.at_us = u64::MAX;
                }
                Line::Rom if due => {
                    // no answer in the window: the ROM says so and starts what the flash holds
                    self.out.extend(ROM_SIGN_OFF);
                    self.fs.line = Line::Booting;
                    self.fs.at_us += u64::from(rom.boot_ms) * 1000;
                }
                Line::Booting if due => self.start_from_flash(),
                _ => return,
            }
        }
    }

    /// `n` bytes have reached the host: if the greeting's last one was among them, the ROM's window opens now. Timed
    /// from the read, not from when the sim queued it, so a host the scheduler ran late still has its 48 ms (the
    /// window is about the cable and the host's answer, not the test thread).
    pub(crate) fn greeting_read(&mut self, n: usize) {
        if let Some(left) = self.fs.greet_left {
            if n >= left {
                self.fs.greet_left = None;
                self.fs.at_us = self.clock_us + u64::from(self.cfg.rom.window_ms) * 1000;
            } else {
                self.fs.greet_left = Some(left - n);
            }
        }
    }

    /// The bootloader starts the application (see the module docs): RadioFoundry with its VERSION from the image, or
    /// nothing.
    fn start_from_flash(&mut self) {
        let app = &self.prog[APP..SLOT];
        let runs = self.prog[..4] == DAHUA_FLAG
            && self.fs.baudr == 4
            && !self.fs.torn.iter().any(|a| (APP..SLOT).contains(a))
            && !app[..64].iter().all(|&b| b == 0xFF)
            && (find(app, b"RadioFoundry").is_some() || find(app, b"OpenDigitalRadio").is_some());
        if !runs {
            self.fs.line = Line::Dark;
            return;
        }
        // the clock starts again from zero below: what the cable still carries goes to the firmware's start, unread
        self.fs.in_flight.clear();
        let git = image_git(app).unwrap_or_else(|| "unknown".into());
        // a build of one of the two families the sim models (its own two radios' gits) reports that family's VERSION,
        // as the real firmware does: installing one over the other changes the radio's family, not only its git
        let base = match git.as_str() {
            "dd35ee19" => SimConfig::upstream().version_text,
            "144fc773" => SimConfig::firmware_dm32().version_text,
            _ => self.cfg.version_text.clone(),
        };
        let mut text = set_key(&base, "git", &git);
        let codec = codec_id(&self.prog[SLOT..]);
        text = set_key(&text, "codec", &codec);
        self.cfg.version_text = text;
        self.fs.line = if self.fs.soft_reset && self.cfg.faults.silent_after_reset {
            Line::SilentFirmware
        } else {
            Line::Firmware
        };
        // RAM from zero: the loader's state, the codec back, the firmware's own start (radio.rs `restart`, without
        // dropping what is already on the wire)
        self.fs.ready = false;
        self.fs.armed = false;
        self.fs.received = 0;
        self.fs.codec_parked = false;
        self.fs.on_air = false;
        let now = self.now_ms();
        self.live().restart(now);
        self.clock_us = 0;
        self.boot();
    }

    /// Switch off and on with the cable in.
    pub(crate) fn power_cycle(&mut self) {
        let now = self.clock_us;
        let rom = self.cfg.rom;
        self.fs.enter_rom(now, rom);
        self.fs.soft_reset = false;
        self.fs.baudr = 4; // the controller's reset value
        self.out.clear(); // what was queued for the host went with the power
        // the greeting is timed from now, not from the last byte the host sent
        self.last_sync = Some(std::time::Instant::now());
    }

    /// The jump: a universal stub started at its load address runs; anything else answers nothing.
    fn start_stub(&mut self, image: Vec<u8>, load: u32, entry: u32, hz: u64) {
        let n = image.len() as u64;
        let ok = univ_layout(&image).filter(|&(run, _)| {
            let (r, l) = (u64::from(run), u64::from(load));
            // the entry code is at the image's start; its copy must not overlap the loaded image (17.2)
            entry == load && (load == run || !(l < r + n && r < l + n))
        });
        let Some((run, end)) = ok else {
            self.fs.line = Line::Dark;
            return;
        };
        self.fs.stub = Some(Stub {
            image,
            load,
            run,
            end,
            hz,
            board: 0,
            flags: 0,
            wel: [false; 2],
        });
        self.fs.stub_in.clear();
        self.fs.line = Line::Stub;
    }

    // ---- the STUB command

    /// `stub_entry_request` (stub_entry.c 90-130) and `stub_load_request` (stub_load.c 127-148): the reply payload,
    /// status first.
    pub(crate) fn stub_entry_request(&mut self, req: &[u8]) -> Vec<u8> {
        let tx = self.on_air();
        if req.first() == Some(&3) && tx {
            return vec![DL_BUSY];
        }
        if !self.fs.ready {
            // system.c 148-155 stub_region: the codec parked, the span handed out
            self.fs.codec_parked = true;
            let (base, size) = self.cfg.stub_span;
            self.fs.region = vec![0; size as usize];
            self.fs.load_addr = base;
            self.fs.armed = false;
            self.fs.received = 0;
            self.fs.ready = true;
        }
        let Some(&op) = req.first() else {
            return vec![DL_BAD_ARG];
        };
        let fs = &mut self.fs;
        let size = fs.region.len() as u32;
        match op {
            0 => {
                let mut o = vec![DL_OK];
                o.extend_from_slice(&STUB_MAGIC.to_le_bytes());
                o.extend_from_slice(&fs.load_addr.to_le_bytes());
                o.extend_from_slice(&size.to_le_bytes());
                o.extend_from_slice(&(STUB_CHUNK_MAX as u16).to_le_bytes());
                o.push(u8::from(fs.armed));
                o.extend_from_slice(&fs.received.to_le_bytes());
                o
            }
            1 => {
                if req.len() != 17 {
                    return vec![DL_BAD_ARG];
                }
                if le32(&req[1..]) != STUB_MAGIC {
                    return vec![DL_REFUSED];
                }
                let (total, crc, entry) = (le32(&req[5..]), le32(&req[9..]), le32(&req[13..]));
                if total == 0 || total > size {
                    return vec![DL_BAD_ARG];
                }
                if entry < fs.load_addr
                    || u64::from(entry) >= u64::from(fs.load_addr) + u64::from(total)
                {
                    return vec![DL_BAD_ARG];
                }
                fs.region[..total as usize].fill(0);
                (fs.armed, fs.total, fs.crc, fs.entry, fs.received) = (true, total, crc, entry, 0);
                [&[DL_OK][..], &0u32.to_le_bytes()].concat()
            }
            2 => {
                if !fs.armed || req.len() < 5 {
                    return vec![DL_BAD_ARG];
                }
                let off = le32(&req[1..]);
                let n = (req.len() - 5) as u32;
                if n == 0 || n > STUB_CHUNK_MAX || off > fs.total || n > fs.total - off {
                    return vec![DL_BAD_ARG];
                }
                fs.region[off as usize..(off + n) as usize].copy_from_slice(&req[5..]);
                fs.received = fs.received.max(off + n);
                [&[DL_OK][..], &fs.received.to_le_bytes()].concat()
            }
            3 => {
                if req.len() != 5 {
                    return vec![DL_BAD_ARG];
                }
                if le32(&req[1..]) != STUB_MAGIC {
                    return vec![DL_REFUSED];
                }
                if !fs.armed || fs.received != fs.total {
                    return vec![DL_BAD_ARG];
                }
                if crc32(&fs.region[..fs.total as usize]) != fs.crc {
                    return vec![DL_BAD_ARG]; // the firmware's 2, not fakec7000.js's 4
                }
                // (image_ok: the DM-32's platform sets none)
                fs.line = Line::EnterPending;
                fs.at_us = self.clock_us + STUB_ENTER_DELAY_US;
                if self.cfg.faults.ptt_after_enter {
                    self.fs.on_air = true;
                }
                vec![DL_OK]
            }
            _ => vec![DL_BAD_ARG],
        }
    }

    // ---- the line, off the firmware

    /// Bytes from the host while the flash side has the line. A cable that echoes sends them back now; with a cable
    /// latency they reach the boot ROM when they arrive ([`Sim::flash_tick`]), and anything written while earlier
    /// bytes are still in flight waits behind them.
    pub(crate) fn flash_write(&mut self, bytes: &[u8]) {
        let rom = matches!(self.fs.line, Line::Rom | Line::RomLoad);
        if rom && self.cfg.faults.rom_echo {
            self.out.extend(bytes.iter().copied());
        }
        let latency = u64::from(self.cfg.cable_latency_ms) * 1000;
        if (rom && latency > 0) || !self.fs.in_flight.is_empty() {
            let arrives = self.clock_us + wire_us(bytes.len()) + latency;
            self.fs.in_flight.push_back((arrives, bytes.to_vec()));
            return;
        }
        let arrives =
            self.clock_us + wire_us(bytes.len()) + u64::from(self.cfg.faults.slow_cable) * 1000;
        self.flash_take(bytes, arrives);
    }

    /// Bytes reaching the radio at `arrives` (on the clock), as the line takes them.
    fn flash_take(&mut self, bytes: &[u8], arrives: u64) {
        match self.fs.line {
            Line::Rom => self.rom_answer(bytes, arrives),
            Line::RomLoad => {
                self.fs.rom_in.extend_from_slice(bytes);
                self.rom_feed();
            }
            Line::Stub => {
                self.fs.stub_in.extend_from_slice(bytes);
                self.stub_feed();
            }
            // the 100 ms before the jump, a start, nothing running, a silent link, no power: nothing takes them
            _ => {}
        }
    }

    /// The boot ROM before its answer: only the answer, arriving inside the window, counts.
    fn rom_answer(&mut self, bytes: &[u8], arrives: u64) {
        if !self.fs.greeted {
            return; // bytes before the greeting are dropped (13.3)
        }
        if arrives > self.fs.at_us {
            return; // too late: the window closes (the sign-off comes at its end)
        }
        self.fs.rom_in.extend_from_slice(bytes);
        if let Some(at) = find(&self.fs.rom_in, &ROM_REPLY) {
            self.fs.rom_in.drain(..at + ROM_REPLY.len());
            self.fs.line = Line::RomLoad;
            self.rom_feed();
        }
    }

    /// The boot ROM's load (13.3; `stubtool.py` `FakeRadio.step`, `fakec7000.js` `rom`).
    fn rom_feed(&mut self) {
        while self.fs.line == Line::RomLoad && self.fs.rom_in.len() >= 4 {
            let ib = &self.fs.rom_in;
            if ib[..4] == ROM_REPLY {
                self.fs.rom_in.drain(..4);
                self.out.extend(ROM_NAK); // a second answer: NAKed, harmless
                continue;
            }
            let n = match (ib[0], ib[1]) {
                (0x02, 0x18) => 4 + 8 + PAGE,
                (0x02, 0x1B) => 4 + 4,
                _ => {
                    self.fs.rom_in.clear(); // not a frame the ROM knows: dropped
                    return;
                }
            };
            if ib.len() < n {
                return;
            }
            let f: Vec<u8> = self.fs.rom_in.drain(..n).collect();
            self.spend(wire_us(n) + ROM_BLOCK_US + wire_us(4));
            let p = &f[4..];
            if sum8(p) != f[2] {
                self.out.extend(ROM_NAK);
                continue;
            }
            let addr = be32(p);
            let answer = if self.cfg.faults.rom_nak {
                ROM_NAK
            } else {
                ROM_ACK
            };
            if f[1] == 0x18 {
                self.fs.rom_blocks.insert(addr, p[8..].to_vec());
                self.out.extend(answer);
            } else {
                self.out.extend(answer);
                let mut image = Vec::new();
                let mut at = addr;
                while let Some(b) = self.fs.rom_blocks.get(&at) {
                    image.extend_from_slice(b);
                    at += b.len() as u32;
                }
                self.start_stub(image, addr, addr, HZ_ROM);
            }
        }
    }

    // ---- the stub

    fn stub_feed(&mut self) {
        while self.fs.line == Line::Stub && self.fs.stub_in.len() >= 6 {
            if self.fs.stub_in[0] != 0x02 {
                self.fs.stub_in.remove(0);
                continue;
            }
            let n = be16(&self.fs.stub_in[2..]);
            if self.fs.stub_in.len() < 6 + n {
                return;
            }
            let f: Vec<u8> = self.fs.stub_in.drain(..6 + n).collect();
            self.spend(wire_us(f.len()));
            let (op, p) = (f[1], f[6..].to_vec());
            let at = self.fs.frames.len();
            self.fs.frames.push(StubFrame {
                op,
                payload: p.clone(),
                status: None,
            });
            let status = if sum8(&p) != f[4] {
                self.reply(BADSUM, &[]);
                Some(BADSUM)
            } else {
                self.stub_op(op, &p)
            };
            self.fs.frames[at].status = status;
        }
    }

    /// One reply frame onto the wire (with `flip`), its time spent.
    fn reply(&mut self, status: u8, body: &[u8]) {
        let mut f = vec![
            0x02,
            status,
            (body.len() >> 8) as u8,
            body.len() as u8,
            sum8(body),
            0x03,
        ];
        f.extend_from_slice(body);
        if !body.is_empty() && self.cfg.faults.flip.contains(&self.fs.replies) {
            f[6 + body.len() / 2] ^= 0x10;
        }
        self.fs.replies += 1;
        self.spend(wire_us(f.len()));
        self.out.extend(f);
    }

    fn stub(&self) -> &Stub {
        self.fs.stub.as_ref().expect("the stub runs")
    }

    /// The chip a request names (`stubtool.py` `sel`, `fakec7000.js` `mem`): flags bit 0, and the program flash's SSI
    /// or bit 1 with chip select 18. No NAND on the DM-32 (bit 2 selects nothing).
    fn select(base: u32, flags: u8, cs: u8) -> Option<Chip> {
        if flags & 1 == 0 || flags & 4 != 0 {
            return None;
        }
        if base == SSI_PROG {
            Some(Chip::Prog)
        } else if flags & 2 != 0 && cs == DATA_CS {
            Some(Chip::Data)
        } else {
            None
        }
    }

    fn chip(&mut self, c: Chip) -> &mut Vec<u8> {
        match c {
            Chip::Prog => &mut self.prog,
            Chip::Data => &mut self.flash.data,
        }
    }

    /// `n` bytes of a chip from `at`; past its end, or no chip selected, `FF`.
    fn chip_read(&mut self, c: Option<Chip>, at: usize, n: usize) -> Vec<u8> {
        match c {
            None => vec![0xFF; n],
            Some(c) => {
                let m = self.chip(c);
                (at..at + n)
                    .map(|i| m.get(i).copied().unwrap_or(0xFF))
                    .collect()
            }
        }
    }

    /// An erase or program at `at` of `c`: below the application on the program flash, the trap.
    fn guard(&mut self, c: Chip, at: usize, what: &str) {
        if c == Chip::Prog && at < APP {
            self.fs.writes_below_app += 1;
            panic!(
                "simulated radio: {what} reached the bootloader at 0x{:08x}",
                0x0300_0000 + at
            );
        }
    }

    /// Erase `len` bytes from `at` (a 4 KB sector, a 32 or 64 KB block, the chip), the trap first if any of it is the
    /// bootloader's.
    fn erase_range(&mut self, c: Chip, at: usize, len: usize, us: u64) {
        self.guard(c, at, "an erase");
        let m = self.chip(c);
        let end = (at + len).min(m.len());
        if at < end {
            m[at..end].fill(0xFF);
        }
        if c == Chip::Prog {
            self.fs.torn.retain(|&s| !(at..at + len).contains(&s));
        }
        self.spend(us);
    }

    fn erase(&mut self, c: Chip, at: usize) {
        self.erase_range(c, at, SECTOR, ERASE_US);
    }

    /// A page program: bits only clear, the address wraps inside its 256-byte page.
    fn program_page(&mut self, c: Chip, at: usize, data: &[u8]) {
        self.guard(c, at, "a program");
        let m = self.chip(c);
        let page = at & !(PAGE - 1);
        for (i, &b) in data.iter().enumerate() {
            let a = page + ((at - page + i) % PAGE);
            if let Some(x) = m.get_mut(a) {
                *x &= b;
            }
        }
        self.spend(PAGE_PROGRAM_US);
    }

    /// The sector at `at` for SUMS and READ, `misplace` taken once.
    fn sector_of(&mut self, c: Option<Chip>, at: usize) -> Vec<u8> {
        let mut at = at;
        if let Some(k) = self
            .cfg
            .faults
            .misplace
            .iter()
            .position(|&x| x as usize == at)
        {
            self.cfg.faults.misplace.remove(k);
            at += SECTOR;
        }
        self.spend(SECTOR_READ_US);
        self.chip_read(c, at, SECTOR)
    }

    /// One request: its reply's status, `None` when nothing answers.
    fn stub_op(&mut self, op: u8, p: &[u8]) -> Option<u8> {
        let bad = |s: &mut Self| {
            s.reply(BADOP, &[]);
            Some(BADOP)
        };
        match op {
            0x01 => {
                let s = self.stub();
                let mut r = b"C7STUB".to_vec();
                r.push(self.cfg.faults.stub_protocol.unwrap_or(7));
                r.extend_from_slice(&HELLO_MAX_PAYLOAD.to_be_bytes());
                r.extend_from_slice(&s.load.to_be_bytes());
                r.extend_from_slice(&0x0808u32.to_be_bytes());
                r.extend_from_slice(&[s.board, s.flags]);
                for v in [
                    s.run,
                    s.image.len() as u32,
                    s.end.wrapping_sub(0x1004),
                    s.end.wrapping_sub(0x1000),
                    s.end,
                    STACK_USED,
                ] {
                    r.extend_from_slice(&v.to_be_bytes());
                }
                self.reply(OK, &r);
                Some(OK)
            }
            0x02 => {
                if p.len() != 6 {
                    return bad(self);
                }
                let (a, n) = (be32(p), be16(&p[4..]));
                let s = self.stub();
                let r = if a == TIMER2_VALUE {
                    let ticks = u128::from(self.clock_us) * u128::from(s.hz) / 1_000_000;
                    0u32.wrapping_sub(ticks as u32).to_le_bytes()[..n.min(4)].to_vec()
                } else if a >= s.run && ((a - s.run) as usize) < s.image.len() {
                    let o = (a - s.run) as usize;
                    let mut v = s.image[o..(o + n).min(s.image.len())].to_vec();
                    v.resize(n, 0);
                    v
                } else {
                    vec![0; n]
                };
                self.reply(OK, &r);
                Some(OK)
            }
            0x03 => {
                if p.len() < 8 || !(p.len() - 4).is_multiple_of(4) || self.cfg.faults.refuse_poke {
                    return bad(self);
                }
                let a = be32(p);
                for (i, w) in p[4..].chunks(4).enumerate() {
                    if a + 4 * i as u32 == LCSFC_BAUDR {
                        self.fs.baudr = le32(w);
                    }
                }
                if a == SYS_SOFT_RSTN {
                    // the chip resets: nothing answers, the boot ROM runs again
                    // (the soft reset keeps LCSFC_BAUDR: hardware-dm32.md 1.1)
                    let (now, rom) = (self.clock_us, self.cfg.rom);
                    self.fs.enter_rom(now, rom);
                    self.fs.soft_reset = true;
                    return None;
                }
                self.reply(OK, &[]);
                Some(OK)
            }
            0x05 => self.stub_spi(p),
            0x07 => {
                if p.len() != 12 {
                    return bad(self);
                }
                let c = Self::select(be32(p), p[4], p[5]);
                let (a, n) = (be32(&p[6..]) as usize, be16(&p[10..]));
                if self.cfg.strict && n > WINDOW_MAX {
                    self.reply(TOOLONG, &[]);
                    return Some(TOOLONG);
                }
                let mut r = Vec::with_capacity(n * 5);
                for i in 0..n {
                    let sec = self.sector_of(c, a + i * SECTOR);
                    r.extend_from_slice(&crc32(&sec).to_be_bytes());
                    r.push(u8::from(sec.iter().all(|&b| b == 0xFF)));
                }
                self.reply(OK, &r);
                Some(OK)
            }
            0x08 => {
                if p.len() != 15 {
                    return bad(self);
                }
                self.reply(OK, &[]);
                Some(OK)
            }
            0x09 => {
                if p.len() != 12 {
                    return bad(self);
                }
                let c = Self::select(be32(p), p[4], p[5]);
                let (a, n, packed) = (be32(&p[6..]) as usize, usize::from(p[10]), p[11] != 0);
                if self.cfg.strict && n > WINDOW_MAX {
                    self.reply(TOOLONG, &[]);
                    return Some(TOOLONG);
                }
                for i in 0..n {
                    let sec = self.sector_of(c, a + i * SECTOR);
                    let mut rec = crc32(&sec).to_be_bytes().to_vec();
                    if sec.iter().all(|&b| b == 0xFF) {
                        rec.extend_from_slice(&[2, 0, 0]);
                    } else {
                        let z = packed.then(|| {
                            lz4_encode_block(sec.as_slice().try_into().expect("a sector"))
                        });
                        let (m, body) = match z {
                            Some(z) if z.len() < SECTOR - 16 => (1, z),
                            _ => (0, sec),
                        };
                        rec.push(m);
                        rec.extend_from_slice(&(body.len() as u16).to_be_bytes());
                        rec.extend_from_slice(&body);
                    }
                    self.reply(OK, &rec);
                }
                Some(OK)
            }
            0x0A => {
                if p.len() < 2 || p.len() != 2 + 4 * usize::from(p[1]) {
                    return bad(self);
                }
                self.reply(OK, &[]);
                Some(OK)
            }
            0x0D => {
                if p.len() != 16 || p[14] > 3 {
                    return bad(self);
                }
                if !self.cfg.faults.wrong_config_echo {
                    let s = self.fs.stub.as_mut().expect("the stub runs");
                    (s.board, s.flags) = (p[12], p[13]);
                }
                self.reply(OK, &[]);
                Some(OK)
            }
            // protocol 6 has no WRITE (`fakec7000.js` 638, 744)
            0x0E if self.cfg.faults.stub_protocol.is_none_or(|v| v >= 7) => self.stub_write(p),
            _ => bad(self),
        }
    }

    /// SPI (op 0x05): base, flags, cs, tx length, rx length, tx (`fakec7000.js` 674-700).
    fn stub_spi(&mut self, p: &[u8]) -> Option<u8> {
        if p.len() < 10 || p.len() != 10 + be16(&p[6..]) {
            self.reply(BADOP, &[]);
            return Some(BADOP);
        }
        let c = Self::select(be32(p), p[4], p[5]);
        let rx = be16(&p[8..]);
        let tx = p[10..].to_vec();
        let mut body = vec![0u8; rx];
        let addr = |tx: &[u8]| -> usize {
            (usize::from(tx[1]) << 16) | (usize::from(tx[2]) << 8) | usize::from(tx[3])
        };
        match (c, tx.first()) {
            (None, _) => body.fill(0xFF),
            (Some(c), Some(0x9F)) => {
                let id = [0xC8, 0x40, if c == Chip::Prog { 0x14 } else { 0x18 }];
                for (b, v) in body.iter_mut().zip(id) {
                    *b = v;
                }
            }
            (Some(c), Some(0x03)) if tx.len() >= 4 => body = self.chip_read(Some(c), addr(&tx), rx),
            (Some(c), Some(0x06)) => self.stub_mut().wel[c as usize] = true,
            (Some(c), Some(0x04)) => self.stub_mut().wel[c as usize] = false,
            (Some(c), Some(0x05)) => {
                if let Some(b) = body.first_mut() {
                    *b = u8::from(self.stub().wel[c as usize]) << 1;
                }
            }
            // erases (4 KB, 32 KB, 64 KB, the chip) and the page program: with write enable, which each clears
            (Some(c), Some(&cmd @ (0x20 | 0x52 | 0xD8 | 0x02))) if tx.len() >= 4 => {
                if self.stub().wel[c as usize] {
                    let a = addr(&tx);
                    match cmd {
                        0x20 => self.erase(c, a & !(SECTOR - 1)),
                        0x52 => self.erase_range(c, a & !0x7FFF, 0x8000, ERASE_32K_US),
                        0xD8 => self.erase_range(c, a & !0xFFFF, 0x1_0000, ERASE_64K_US),
                        _ => self.program_page(c, a, &tx[4..]),
                    }
                    if c == Chip::Data {
                        self.fs.data_writes += 1;
                    }
                }
                self.stub_mut().wel[c as usize] = false;
            }
            (Some(c), Some(0x60 | 0xC7)) => {
                if self.stub().wel[c as usize] {
                    let n = self.chip(c).len();
                    self.erase_range(c, 0, n, ERASE_64K_US * (n as u64).div_ceil(0x1_0000));
                    if c == Chip::Data {
                        self.fs.data_writes += 1;
                    }
                }
                self.stub_mut().wel[c as usize] = false;
            }
            _ => {}
        }
        self.reply(OK, &body);
        Some(OK)
    }

    fn stub_mut(&mut self) -> &mut Stub {
        self.fs.stub.as_mut().expect("the stub runs")
    }

    /// WRITE (op 0x0E, protocol 7): base, flags, cs, address, then 4096 bytes or none (blank). Erase, program, read
    /// back; the reply is the read-back's CRC-32 (`stubtool.py` 2155-2172, `fakec7000.js` 638-651).
    fn stub_write(&mut self, p: &[u8]) -> Option<u8> {
        let a = if p.len() >= 10 {
            be32(&p[6..]) as usize
        } else {
            0
        };
        if !(p.len() == 10 || p.len() == 10 + SECTOR) || !a.is_multiple_of(SECTOR) || p[4] & !3 != 0
        {
            self.reply(BADOP, &[]);
            return Some(BADOP);
        }
        let Some(c) = Self::select(be32(p), p[4], p[5]) else {
            self.reply(NOWEL, &[]);
            return Some(NOWEL);
        };
        self.guard(c, a, "a WRITE");
        if self.cfg.strict && self.stub().board == 0 {
            // hardware-dm32.md 17.2: "an unconfigured monitor refuses writes" (the status is the sim's choice)
            self.reply(BADOP, &[]);
            return Some(BADOP);
        }
        if a + SECTOR > self.chip(c).len() {
            self.reply(BADOP, &[]);
            return Some(BADOP);
        }
        if let Some(st) = self.cfg.faults.write_status {
            self.reply(st, &[]);
            return Some(st);
        }
        let k = self.fs.writes;
        self.fs.writes += 1;
        if c == Chip::Data {
            self.fs.data_writes += 1;
        }
        let data = &p[10..];
        if self.fs.cut_at == Some(k) {
            self.fs.cut_at = None;
            // erased, then the power dies halfway through the program
            self.erase(c, a);
            for (i, page) in data.chunks(PAGE).take(SECTOR / PAGE / 2).enumerate() {
                self.program_page(c, a + i * PAGE, page);
            }
            if c == Chip::Prog {
                self.fs.torn.insert(a);
            }
            self.fs.stub = None;
            self.fs.line = Line::Off;
            return None;
        }
        self.erase(c, a);
        for (i, page) in data.chunks(PAGE).enumerate() {
            self.program_page(c, a + i * PAGE, page);
        }
        if let Some((from, to)) = self.fs.bad
            && (from..to).contains(&k)
        {
            self.chip(c)[a + 100] ^= 0x10;
        }
        let crc = crc32(&self.chip(c)[a..a + SECTOR]);
        self.reply(OK, &crc.to_be_bytes());
        Some(OK)
    }
}

// ---- synthetic chips

/// A synthetic RadioFoundry application for the DM-32 of `len` bytes (at least 0x400): xorshift bytes from `seed`
/// ([`synthetic_image`]) with the `RadioFoundry` mark, the board name `DM-32UV` as a C string, and `git` where
/// `net_services.c:171` pastes `RFOUNDRY_GIT` (`\nfirmware: <git>\ndmr_id: `). It passes `dm32_flash`'s image checks;
/// no real build is in it.
pub fn synthetic_app(git: &str, len: usize, seed: u32) -> Vec<u8> {
    assert!(len >= 0x400, "room for the marks");
    let mut b = synthetic_image(len, seed.max(1));
    let marks: [(usize, Vec<u8>); 3] = [
        (0x100, b"RadioFoundry\0".to_vec()),
        (0x200, b"DM-32UV\0".to_vec()),
        (0x300, format!("\nfirmware: {git}\ndmr_id: ").into_bytes()),
    ];
    for (at, m) in marks {
        b[at..at + m.len()].copy_from_slice(&m);
    }
    b
}

/// A synthetic codec slot (`codec_slot_t`, version 2) that passes the slot checks (`c7000.js` `parseSlot`,
/// `codec_slot.h`): 128-byte header, a code part starting with the codec signature and holding one address word
/// inside itself (relocated), tables in the DM-32's window, the chained CRC-32, stock tag 48. Random bytes, no codec.
pub fn synthetic_codec_slot() -> Vec<u8> {
    const RUN: u32 = 0x0004_3A00; // CODEC_RUN's start: the move keeps word alignment
    const TABLES: u32 = 0x1800_0E48;
    let (code_len, tab_len) = (0x400usize, 0x100usize);
    let mut code = synthetic_image(code_len, 0xC0DE);
    code[..4].copy_from_slice(&0x1525_14D8u32.to_le_bytes());
    code[4..8].copy_from_slice(&0x74C7_76CDu32.to_le_bytes());
    code[0x40..0x44].copy_from_slice(&(RUN + 0x100).to_le_bytes());
    let tables = synthetic_image(tab_len, 0x7AB1);
    let rel = 0x40u32.to_le_bytes();
    let (code_off, tab_off) = (128usize, 128 + code_len);
    let rel_off = tab_off + tab_len;
    let crc = {
        let mut all = code.clone();
        all.extend_from_slice(&tables);
        all.extend_from_slice(&rel);
        crc32(&all)
    };
    let mut w = [0u32; 32];
    w[..8].copy_from_slice(&[
        SLOT_MAGIC,
        2,
        code_off as u32,
        code_len as u32,
        RUN,
        tab_off as u32,
        tab_len as u32,
        TABLES,
    ]);
    for (i, e) in w[8..15].iter_mut().enumerate() {
        *e = 0x10 * (i as u32 + 1); // entry points: even, inside the code
    }
    w[15] = 48; // the stock build whose codec the real radio's VERSION names (dm32-048)
    w[16] = crc;
    w[17] = rel_off as u32;
    w[18] = 1;
    let mut slot: Vec<u8> = w.iter().flat_map(|v| v.to_le_bytes()).collect();
    slot.extend_from_slice(&code);
    slot.extend_from_slice(&tables);
    slot.extend_from_slice(&rel);
    slot
}

/// A synthetic 1 MB program flash: a bootloader-shaped first 40 KB (the Dahua flag at 0 naming an entry, the Baofeng
/// updater's ID `BFUV32-V2` at 0x5000 as `fakec7000.js` puts it), a 256 KB [`synthetic_app`] carrying `git` at
/// 0x0300C000, blank to the codec slot, and a [`synthetic_codec_slot`].
pub fn synthetic_program_flash(git: &str) -> Vec<u8> {
    let mut p = vec![0xFFu8; 0x10_0000];
    let boot = synthetic_image(0xA000, 0xB007);
    p[..0xA000].copy_from_slice(&boot);
    p[..4].copy_from_slice(&DAHUA_FLAG);
    p[4..8].copy_from_slice(&0x0300_0100u32.to_le_bytes());
    p[0x5000..0x5009].copy_from_slice(b"BFUV32-V2");
    let app = synthetic_app(git, 0x4_0000, 0xA0);
    p[APP..APP + app.len()].copy_from_slice(&app);
    let slot = synthetic_codec_slot();
    p[SLOT..SLOT + slot.len()].copy_from_slice(&slot);
    p
}

/// The data flash's stock pages as `fakec7000.js` shapes them (each page's logical id in its last byte): four codeplug
/// pages from 0x1000 and the calibration, id 2, at 0x5000 (`c7000.js` `findCalibration` looks for it in
/// 0x1000-0xC8FFF).
pub(crate) fn stock_pages(spi: &mut [u8]) {
    for k in 1..=5usize {
        let at = k * 0x1000;
        spi[at..at + 0x1000].copy_from_slice(&synthetic_image(0x1000, 0x5A00 + k as u32));
        spi[at + 0xFFF] = if k == 5 { 2 } else { 0x10 + k as u8 };
    }
}

/// The calibration page's id taken away and a decoded copy put at 0x710000 (see `SimConfig::calibration_fallback_only`).
pub(crate) fn calibration_fallback_only(spi: &mut [u8]) {
    for a in (0x1000..0xC9000).step_by(0x1000) {
        if spi[a + 0xFFF] == 2 {
            spi[a + 0xFFF] = 0xFF;
        }
    }
    const AT: usize = 0x71_0000;
    spi[AT..AT + 0x1000].fill(0xFF);
    spi[AT..AT + 8].copy_from_slice(&[0x00, 0x40, 0x00, 0x47, 0xFF, 0xFF, 0xFF, 0xFF]);
    spi[AT + 8..AT + 0x175].copy_from_slice(&synthetic_image(0x175 - 8, 0xCA1));
}

/// `RFOUNDRY_BOARD_ID` for the DM-32: the codec profile's prefix (`vocoder.c` 14, 28-31).
const BOARD_ID: &str = "dm32";

/// VERSION's `codec=` for the slot at 0x030E8000 (`slot`: to the end of the program flash), as the firmware works it
/// out at its start: `codec_slot_check` (`platform/hrc7000/codec_slot.h` 72-115, ported here on its own; the DM-32's
/// windows from `boards/dm32/memory.ld` 15-23), the signature after the copy (`vocoder.c` 78-101), then
/// `hal_vocoder_id` (`hal/hal_vocoder.h` 62-75) with `profile()` (`vocoder.c` 237-266): `dm32-` and the stock tag in
/// at least three digits, `dm32-unknown` for a tag of 0 or over 99999, `absent` when the check fails.
fn codec_id(slot: &[u8]) -> String {
    const RUN: (u32, u32) = (0x0004_3A00, 0x0005_8000);
    const TAB: (u32, u32) = (0x1800_0E48, 0x1800_3E38);
    let within = |a: u32, len: u32, lo: u32, hi: u32| a >= lo && a <= hi && len <= hi - a;
    let room = slot.len() as u32;
    let check = || -> Option<u32> {
        if room < 128 {
            return None;
        }
        let w = |i: usize| le32(&slot[4 * i..]);
        let (code_off, code_len, code_ram, tab_off, tab_len, tab_ram) =
            (w(2), w(3), w(4), w(5), w(6), w(7));
        if w(0) != SLOT_MAGIC || w(1) != 2 {
            return None;
        }
        if code_off < 128
            || code_off > room
            || code_len < 8
            || code_len > room - code_off
            || tab_off > room
            || tab_len > room - tab_off
            || !within(tab_ram, tab_len, TAB.0, TAB.1)
        {
            return None;
        }
        if (8..15).any(|i| w(i) >= code_len || w(i) & 1 != 0) {
            return None;
        }
        let (rel_off, rel_count) = (w(17), w(18));
        if rel_count > 64
            || rel_off & 3 != 0
            || rel_off > room
            || u64::from(rel_count) * 4 > u64::from(room - rel_off)
            || !within(RUN.0, code_len, RUN.0, RUN.1)
            || RUN.0.wrapping_sub(code_ram) & 3 != 0
        {
            return None;
        }
        let code = &slot[code_off as usize..(code_off + code_len) as usize];
        for i in 0..rel_count as usize {
            let off = le32(&slot[rel_off as usize + 4 * i..]);
            if off & 3 != 0 || off > code_len - 4 || off < 8 {
                return None;
            }
            let v = le32(&code[off as usize..]);
            if v < code_ram || v - code_ram >= code_len {
                return None;
            }
        }
        let mut all = code.to_vec();
        all.extend_from_slice(&slot[tab_off as usize..(tab_off + tab_len) as usize]);
        all.extend_from_slice(&slot[rel_off as usize..(rel_off + 4 * rel_count) as usize]);
        if crc32(&all) != w(16) {
            return None;
        }
        // vocoder.c load(): the code's first two words, which no relocation touches, are the codec's signature
        if le32(code) != 0x1525_14D8 || le32(&code[4..]) != 0x74C7_76CD {
            return None;
        }
        Some(w(15))
    };
    match check() {
        None => "absent".into(),
        Some(tag) if tag == 0 || tag > 99_999 => format!("{BOARD_ID}-unknown"),
        Some(tag) => format!("{BOARD_ID}-{tag:03}"),
    }
}
