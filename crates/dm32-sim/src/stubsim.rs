//! The flash side of the simulated DM-32UV: the debug link's STUB command (0x1A) as the firmware runs it, the serial
//! boot ROM, the HR_C7000 RAM stub, and both flash chips. Stage 6's flasher is proven against this alone, so every
//! rule cites where it comes from; where the firmware and the web flasher's fake disagree, the firmware wins.
//!
//! **What runs the line** ([`Line`]): RadioFoundry (the existing debug link and CPS paths in `radio.rs`), the 100 ms
//! between an accepted ENTER and the jump, the boot ROM before and after the host's answer, a start (the bootloader
//! starting what the program flash holds), the stub, nothing (no firmware starts), or nothing until a power cycle (a
//! power cut). Off the firmware, the radio's clock follows real time at every read and write, never faster, plus the
//! time the sim models (below); nothing is slept but the host's own waits, as `radio.rs` does for the debug link.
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
//! sends `00 10 00 03` and starts the firmware. After the answer it waits for ever: `0x18` blocks (address, `00 00 00
//! 40`, 256 bytes; ACK `02 05 00 03`, a bad checksum NAK `02 0a 00 03`), a second answer NAKed, `0x1B` starts what was
//! loaded at its address. Each block costs its wire time plus 10 ms of the ROM's own (measured 28 to 40 ms an ack for
//! 268 bytes, 23 ms of it wire: the 10 ms is an assumption inside that range).
//!
//! **Starting from flash**: with no answer the ROM checks flash 0 for the Dahua flag (`thd\x0c`, hardware-dm32.md 1.2)
//! and runs the Baofeng bootloader, which starts the application at 0x0300C000 directly with code (1.2: no header, no
//! checksum). The tree records no check by the bootloader, so a half-written application is modelled as **nothing
//! answering** (the code runs into what the cut left), which leaves the boot ROM, at every power-on, as the only way
//! back: recovery goes through `Entry::BootRom`. "Half-written" is what the sim can know: a sector whose WRITE a power
//! cut stopped, until a later WRITE (or SPI erase) of that sector completes; a mix of whole old and new sectors is
//! not detected (the sim does not run the code). An application whose first 64 bytes are blank, or without the
//! `RadioFoundry` mark (`fakec7000.js` `firmware`: a stock one, which has no debug link), answers nothing here
//! either. RadioFoundry starts [`RomTiming::boot_ms`] after the sign-off (`fakec7000.js` `bootTime`; an assumption,
//! the tree has no measured figure), its VERSION `git=` read from the program flash where the build pastes
//! `RFOUNDRY_GIT` next to fixed text (`hostlink.c:198`, `aprsis.c:96`, `net_services.c:171`: the same places
//! `dm32_flash::image::git_of_image` reads, implemented here on its own) and `codec=absent` without a slot magic
//! (`fakec7000.js` `codecReport`). A soft reset left `LCSFC_BAUDR` other than 4 leaves the radio dark until a power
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
//! 1251-1253), read, write enable / disable, status, 4 KB erase and page program through. SUMS, READ (raw, LZ4 or
//! blank records), CONFIG (16 bytes, the uart field at most 3), the LED ops, WRITE (op 0x0E: whole sector, erased then
//! programmed, CRC-32 of the read-back). A request selects a chip by flags bit 0 and the program flash's SSI, or flags
//! bit 1 with chip select 18 for the data flash; nothing selected reads blank and WRITE answers 0x0F. Not modelled:
//! the baud ops (0x0B/0x0C, answered BADOP), payload limits (TOOLONG), the NAND path (the DM-32 has none).
//!
//! **The chips**: the program flash is [`SimConfig::program_flash`] (READ_MEM reads it too), the data flash the sim's
//! one ([`SimConfig::spi`], the same bytes the CPS paths use). Erase sets a 4 KB sector to `FF`, a program only clears
//! bits (`old & new`) and wraps inside its 256-byte page. The stub writes the data flash too if asked (the
//! firmware's 0x700000 floor is its own driver's, not the stub's); the host never asks. **Any erase or program below
//! 0x0300C000 panics the sim**
//! (`fakec7000.js` 642, 692), counted first in `writes_below_app`.
//!
//! **Time** (moved on the clock and counted in `radio_ms`, never slept): every stub and boot ROM byte at 115200 baud,
//! 10 bits a byte (the rate the stub keeps, 17.2); a 4 KB erase 50 ms and a 256-byte page program 0.7 ms (GigaDevice
//! GD25Q80 / GD25Q128 typical figures: assumptions, not measured on a DM-32); a sector read for SUMS or READ 2 ms
//! (an assumption).
//!
//! **A power cut** ([`Faults::power_cut_at_sector`](crate::Faults), the nth WRITE over the sim's life): the sectors
//! written before stay written; the cut sector has been erased and the first half of its data programmed (the chip
//! erases, then programs; the cut is put halfway through the program), the rest of it `FF`; no reply; nothing
//! answers until a power cycle.

use std::collections::{BTreeMap, BTreeSet};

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
const NOWEL: u8 = 0x0F;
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

/// `Faults::bad_write`: counting every WRITE over the sim's life from 0, those from `after` for `count` leave a bit
/// wrong in their sector (byte 100, `^ 0x10`, `fakec7000.js` 646-649), which their read-back CRC shows.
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
    // the stub
    stub: Option<Stub>,
    stub_in: Vec<u8>,
    /// The XIP controller's divider as the last POKE left it (4: the reset value the ROM reads flash at).
    baudr: u32,
    /// The last reset was the stub's soft reset (not a power cycle).
    soft_reset: bool,
    /// Program flash sectors a power cut left half written.
    torn: BTreeSet<usize>,
    /// WRITEs taken over the sim's life (what `power_cut_at_sector` and `bad_write` count).
    writes: usize,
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
            stub: None,
            stub_in: Vec::new(),
            baudr: 4,
            soft_reset: false,
            torn: BTreeSet::new(),
            writes: 0,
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

    /// Off the firmware: the clock follows real time and the bytes are the flash side's.
    pub(crate) fn clocked(&self) -> bool {
        self.line != Line::Firmware
    }

    /// Power-on or the stub's soft reset: the boot ROM, greeting `greet_ms` from `now_us`.
    fn enter_rom(&mut self, now_us: u64, rom: RomTiming) {
        self.line = Line::Rom;
        self.greeted = false;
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
                    self.fs.at_us += u64::from(rom.window_ms) * 1000;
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

    /// The bootloader starts the application (see the module docs): RadioFoundry with its VERSION from the image, or
    /// nothing.
    fn start_from_flash(&mut self) {
        let app = &self.prog[APP..SLOT];
        let runs = self.prog[..4] == DAHUA_FLAG
            && self.fs.baudr == 4
            && self.fs.torn.is_empty()
            && !app[..64].iter().all(|&b| b == 0xFF)
            && (find(app, b"RadioFoundry").is_some() || find(app, b"OpenDigitalRadio").is_some());
        if !runs {
            self.fs.line = Line::Dark;
            return;
        }
        let git = image_git(app).unwrap_or_else(|| "unknown".into());
        let mut text = set_key(&self.cfg.version_text, "git", &git);
        if le32(&self.prog[SLOT..]) != SLOT_MAGIC {
            text = set_key(&text, "codec", "absent");
        }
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

    /// Bytes from the host while the flash side has the line.
    pub(crate) fn flash_write(&mut self, bytes: &[u8]) {
        match self.fs.line {
            Line::Rom => self.rom_answer(bytes),
            Line::RomLoad => {
                if self.cfg.faults.rom_echo {
                    self.out.extend(bytes.iter().copied());
                }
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

    /// The boot ROM before its answer: only the answer, inside the window, counts.
    fn rom_answer(&mut self, bytes: &[u8]) {
        if self.cfg.faults.rom_echo {
            self.out.extend(bytes.iter().copied());
        }
        if !self.fs.greeted {
            return; // bytes before the greeting are dropped (13.3)
        }
        let arrives =
            self.clock_us + wire_us(bytes.len()) + u64::from(self.cfg.faults.slow_cable) * 1000;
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

    fn erase(&mut self, c: Chip, at: usize) {
        self.guard(c, at, "an erase");
        let m = self.chip(c);
        let end = (at + SECTOR).min(m.len());
        if at < end {
            m[at..end].fill(0xFF);
        }
        if c == Chip::Prog {
            self.fs.torn.remove(&at);
        }
        self.spend(ERASE_US);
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
                r.push(7);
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
                if p.len() < 8 || !(p.len() - 4).is_multiple_of(4) {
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
                let s = self.fs.stub.as_mut().expect("the stub runs");
                (s.board, s.flags) = (p[12], p[13]);
                self.reply(OK, &[]);
                Some(OK)
            }
            0x0E => self.stub_write(p),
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
            (Some(c), Some(&cmd @ (0x20 | 0x02))) if tx.len() >= 4 => {
                if self.stub().wel[c as usize] {
                    let a = addr(&tx);
                    if cmd == 0x20 {
                        self.erase(c, a & !(SECTOR - 1));
                    } else {
                        self.program_page(c, a, &tx[4..]);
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
        let data = &p[10..];
        if self.cfg.faults.power_cut_at_sector == Some(k) {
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
        if let Some(b) = self.cfg.faults.bad_write
            && k >= b.after
            && k < b.after + b.count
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
/// inside itself (relocated), tables in the DM-32's window, the chained CRC-32, stock tag 49. Random bytes, no codec.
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
    w[15] = 49;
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
