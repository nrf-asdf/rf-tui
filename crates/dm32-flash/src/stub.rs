//! The HR_C7000 RAM stub's own link: what the host says to the stub once it runs, after the hand-off
//! ([`crate::handoff`]).
//!
//! No spec of the stub's protocol is in the firmware tree; `site/static/js/flasher/stub.js` (the web flasher's port of
//! `stub/stubtool.py`), `fakec7000.js` and `tests/host/stubLinkTest.c` are the oracle, and every rule here is theirs:
//!
//! - **Frames**: request `02 op lenHi lenLo sum8 03 payload`, reply `02 status lenHi lenLo sum8 03 payload` ([`frame`]);
//!   `sum8` is the 8-bit sum of the payload; every address and length in a payload is big endian.
//! - **Status**: [`status::OK`]; [`status::BADSUM`] (the radio saw a damaged request) is asked again; every other
//!   status stops the request ([`StubError::Status`]).
//! - **Retries**: [`Timing::tries`] (7) tries with [`Timing::retry_pause`] (20 ms) between them when the reply is
//!   missing, short, malformed or fails its checksum. Header timeout 1000 ms, body 500 ms + 0.2 ms a byte.
//! - **Reads** (op 0x09): up to 16 sectors a request, each answered by its own frame (CRC-32 big endian, method 0 raw
//!   / 1 LZ4 / 2 blank, length, data). A damaged frame resumes the read at the sector it stopped at, after the line
//!   goes quiet, uncompressed from the second failure in a row; a record carries no address, so at the end every
//!   sector is checked against the radio's own CRCs (SUMS) and read again until it matches (`stub.js` `dump`,
//!   `readSectors`).
//! - **CONFIG** (op 0x0D) before any write, its echo (board id and flags) checked in the next HELLO, then the JEDEC ID
//!   of both flash chips (`c7000ui.js` `ready`); [`StubLink::sums`] and [`StubLink::read`] refuse to run before that,
//!   and [`StubWriter::new`] refuses a link without it.
//! - **WRITE** (op 0x0E, protocol 7 and later) goes out only through a [`StubWriter`], which takes a
//!   [`FlashPermit`] and refuses any sector outside the application area and codec slot (never the bootloader).
//!
//! Addresses given to a [`StubLink`] are offsets into the chip ([`Mem`]), as the stub takes them: the program flash's
//! 0x03000000 is offset 0 ([`map::PROG_BASE`]).

use crate::map;
use crate::permit::FlashPermit;
use dm32_proto::lz4::{crc32, lz4_decode_block};
use dm32_proto::transport::{Transport, drain_bounded};
use std::io;
use std::time::{Duration, Instant};

/// The unit the stub checksums, reads and writes.
pub const SECTOR: usize = 4096;
/// Sectors per SUMS request (`stub.js` `WINDOW`).
pub const WINDOW: usize = 16;
/// Sectors per READ request (`stub.js` `PACK`).
pub const PACK: usize = 16;
/// The first protocol with WRITE (op 0x0E): one sector erased, programmed and read back in one request.
pub const WRITE_VERSION: u8 = 7;

/// The stub's reply status bytes (`stub.js`, `stubtool.py`).
pub mod status {
    pub const OK: u8 = 0x05;
    pub const BADSUM: u8 = 0x0A;
    pub const BADOP: u8 = 0x0B;
    pub const SPITIMEOUT: u8 = 0x0C;
    /// A NAND sector whose ECC fails (no NAND on the DM-32).
    pub const ECC: u8 = 0x0D;
    pub const TOOLONG: u8 = 0x0E;
    pub const NOWEL: u8 = 0x0F;
}

/// The stub's operations this crate sends. WRITE (0x0E) is not here: it is private to [`StubWriter`].
pub mod op {
    pub const HELLO: u8 = 0x01;
    pub const PEEK: u8 = 0x02;
    pub const POKE: u8 = 0x03;
    pub const SPI: u8 = 0x05;
    pub const SUMS: u8 = 0x07;
    pub const READ: u8 = 0x09;
    pub const CONFIG: u8 = 0x0D;
}

/// The program flash's SSI (its chip select is the SSI's own).
pub const SSI_PROG: u32 = 0x0400_0000;
/// SPI0, the data flash; chip select GPIO PTA18.
pub const SSI_DATA: u32 = 0x140A_0000;
pub const DATA_CS: u8 = 18;
/// Timer 2's current value (counts down; the stub runs it free): the clock CONFIG sends is measured from it.
pub const TIMER2_VALUE: u32 = 0x1400_0018;
/// The restart sequence's registers (`stub.js` `resetChip`, `stubtool.py` `reset_chip`).
pub const CRASH_SOFT_MARK: u32 = 0x1800_7EF4;
pub const CRASH_BOOT_SOFT: u32 = 0x5446_4F53;
pub const WDT_LOCK: u32 = 0x1401_0000;
pub const WDT_EN: u32 = 0x1401_0010;
pub const WDT_KEY: u32 = 0x5ADA_7200;
pub const QUAD_ENABLE: u32 = 0x1100_005C;
pub const LCSFC_BAUDR: u32 = 0x1100_0030;
pub const SYS_SOFT_RSTN: u32 = 0x1100_0000;
/// CONFIG's uart field: answer only on the UART the CONFIG came in on (`stubtool.py` `CFG_UART_THIS`).
pub const CFG_UART_THIS: u8 = 3;

/// The private op the [`StubWriter`] sends, and nothing else.
const OP_WRITE: u8 = 0x0E;
/// Program flash offsets a WRITE may touch: the application area and the codec slot, [0xC000, 0x100000).
const WRITABLE: [u32; 2] = [map::BOOT_LEN, map::PROG_END - map::PROG_BASE];
/// The line rate the stub keeps from whoever started it (RadioFoundry and the boot ROM path both use 115200).
const BAUD: u64 = 115_200;
/// Extra wait after a request nothing answers, for the driver's queue (`stub.js` `NOREPLY_DRAIN_MS`).
const NOREPLY_DRAIN: Duration = Duration::from_millis(50);

/// The 8-bit sum of `b`.
pub fn sum8(b: &[u8]) -> u8 {
    b.iter().fold(0u8, |a, &x| a.wrapping_add(x))
}

/// A stub frame: `02 code lenHi lenLo sum8 03 payload` (a request's code is its op, a reply's its status).
pub fn frame(code: u8, payload: &[u8]) -> Vec<u8> {
    let n = u16::try_from(payload.len()).expect("a stub frame holds at most 65535 bytes");
    let mut f = vec![0x02, code, (n >> 8) as u8, n as u8, sum8(payload), 0x03];
    f.extend_from_slice(payload);
    f
}

/// Which flash chip a request names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mem {
    /// The 1 MB program flash (0x03000000 is offset 0).
    Prog,
    /// The 16 MB SPI NOR data flash (only ever read here).
    Data,
}

impl Mem {
    fn base(self) -> u32 {
        match self {
            Mem::Prog => SSI_PROG,
            Mem::Data => SSI_DATA,
        }
    }
    /// The flags and chip select of a request (`stub.js` `memArgs`): bit 0 always, bit 1 when a GPIO chip select is
    /// named. The DM-32's data flash is NOR, so the NAND flag never appears.
    fn args(self) -> [u8; 2] {
        match self {
            Mem::Prog => [1, 0],
            Mem::Data => [3, DATA_CS],
        }
    }
    /// The chip's size in bytes.
    pub fn size(self) -> u32 {
        match self {
            Mem::Prog => map::PROG_END - map::PROG_BASE,
            Mem::Data => 0x0100_0000,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Mem::Prog => "program flash",
            Mem::Data => "data flash",
        }
    }
}

/// The waits and retries of the stub link and the hand-off; [`Timing::default`] is the firmware tree's.
#[derive(Debug, Clone)]
pub struct Timing {
    /// A reply header's wait (`stub.js` `request` timeout).
    pub header: Duration,
    /// A reply body's wait, before its 0.2 ms a byte.
    pub body_base: Duration,
    /// Tries of one request (`retries` 6, so 7).
    pub tries: usize,
    pub retry_pause: Duration,
    /// READ's header wait for its first sector frame, then for each further one.
    pub read_first: Duration,
    pub read_next: Duration,
    /// The quiet a resumed READ waits for, and how long it waits at most (`stub.js` `drain`, `limits.drain`).
    pub drain_quiet: Duration,
    pub drain_limit: Duration,
    /// The span timer 2 is measured over before CONFIG.
    pub timer_span: Duration,
    /// SUMS's header wait: this plus [`Timing::sums_per`] a sector.
    pub sums_base: Duration,
    pub sums_per: Duration,
    /// WRITE's header wait, before the frame's time on the wire.
    pub write_base: Duration,
    /// A debug-link reply's wait, and the tries of a STUB request (`stub.js` `enterFromRFoundry`: 4).
    pub dl_reply: Duration,
    pub dl_tries: usize,
    /// After ENTER: the pause, the quiet waited for, and how long HELLO is tried.
    pub after_enter: Duration,
    pub enter_drain: Duration,
    pub hello_within: Duration,
    /// The quiet waited for before the one HELLO to a stub already running (`stub.js` `attach`).
    pub attach_drain: Duration,
    /// How long the boot ROM path waits for the greeting, and for each acknowledgement.
    pub rom_wait: Duration,
    pub rom_ack: Duration,
    /// Slow cable mode (`--slow-cable`, `stub.js` `waitForRom` `repeat`): the answer to the boot ROM's greeting goes
    /// out this often from when the radio is to be switched on, so one is already on its way when the ROM's ~48 ms
    /// window opens ([`ROM_REPEAT`]); `None` answers once, on the greeting.
    pub rom_repeat: Option<Duration>,
    /// In slow cable mode, how long the answers go on after the greeting is heard ([`ROM_REPEAT_AFTER`]): the ROM drops
    /// what reaches it before its greeting, so only those sent after count.
    pub rom_repeat_after: Duration,
}

/// Slow cable mode's period (`stub.js:79` `ROM_REPEAT`, 30 ms).
pub const ROM_REPEAT: Duration = Duration::from_millis(30);
/// Slow cable mode's answers after the greeting (`stub.js:79` `ROM_REPEAT_AFTER`, 150 ms).
pub const ROM_REPEAT_AFTER: Duration = Duration::from_millis(150);

impl Default for Timing {
    fn default() -> Self {
        Self {
            header: Duration::from_millis(1000),
            body_base: Duration::from_millis(500),
            tries: 7,
            retry_pause: Duration::from_millis(20),
            read_first: Duration::from_millis(3000),
            read_next: Duration::from_millis(1500),
            drain_quiet: Duration::from_millis(400),
            drain_limit: Duration::from_millis(8000),
            timer_span: Duration::from_millis(300),
            sums_base: Duration::from_millis(1000),
            sums_per: Duration::from_millis(150),
            write_base: Duration::from_millis(4000),
            dl_reply: Duration::from_millis(1000),
            dl_tries: 4,
            after_enter: Duration::from_millis(300),
            enter_drain: Duration::from_millis(300),
            hello_within: Duration::from_millis(3000),
            attach_drain: Duration::from_millis(300),
            // `stubtool.py` `--wait` (120 s): time to switch the radio off and on
            rom_wait: Duration::from_secs(120),
            rom_ack: Duration::from_millis(1000),
            rom_repeat: None,
            rom_repeat_after: ROM_REPEAT_AFTER,
        }
    }
}

impl Timing {
    /// A reply body's wait for `n` bytes: [`Timing::body_base`] + 0.2 ms a byte.
    pub fn body_wait(&self, n: usize) -> Duration {
        self.body_base + Duration::from_micros(200 * n as u64)
    }
}

/// The universal stub's HELLO fields (protocol 6 and later): its board configuration and RAM footprint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelloV6 {
    pub load: u32,
    /// The board id and flags CONFIG set (0 until then): the echo checked before any write.
    pub board: u8,
    pub flags: u8,
    pub run: u32,
    pub image: u32,
    pub bss_end: u32,
    pub stack_lo: u32,
    pub stack_top: u32,
    pub stack_used: u32,
}

/// A stub's HELLO answer (`C7STUB`, protocol version, largest payload, the v6 fields).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hello {
    pub version: u8,
    pub max_payload: u16,
    pub v6: Option<HelloV6>,
}

/// Parse a HELLO reply body (`stub.js` `hello`).
pub fn parse_hello(r: &[u8]) -> Result<Hello, StubError> {
    if r.len() < 9 || &r[..6] != b"C7STUB" {
        return Err(StubError::NotStub);
    }
    let g = |o: usize| u32::from_be_bytes(r[o..o + 4].try_into().expect("4 bytes"));
    let v6 = (r.len() >= 43 && r[6] >= 6).then(|| HelloV6 {
        load: g(9),
        board: r[17],
        flags: r[18],
        run: g(19),
        image: g(23),
        bss_end: g(27),
        stack_lo: g(31),
        stack_top: g(35),
        stack_used: g(39),
    });
    Ok(Hello {
        version: r[6],
        max_payload: u16::from_be_bytes([r[7], r[8]]),
        v6,
    })
}

/// A board's profile for the universal stub (CONFIG): `stubtool.py` `C7_BOARDS`, from the board's `[flash.stub]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoardProfile {
    /// The board id HELLO echoes after CONFIG.
    pub id: u8,
    /// Power latch and power key pins (255: none).
    pub latch: u8,
    pub key: u8,
    pub led_red: u8,
    pub led_green: u8,
    /// Whether the data memory is an SPI NAND.
    pub nand: bool,
}

impl BoardProfile {
    /// The DM-32UV (`tools/rfoundry/rfoundry/registry.json` "dm32" `stub`: id 1, no latch or key pin, NOR data
    /// flash, LEDs PTB1 red / PTB0 green).
    pub const DM32: Self = Self {
        id: 1,
        latch: 255,
        key: 255,
        led_red: 33,
        led_green: 32,
        nand: false,
    };

    fn flags(&self) -> u8 {
        u8::from(self.nand)
    }

    /// CONFIG's 16 bytes for a measured clock `hz` (`stub.js` `configure`).
    pub fn config_payload(&self, hz: u32) -> [u8; 16] {
        let mut p = [0u8; 16];
        p[..4].copy_from_slice(&hz.to_be_bytes());
        p[4..8].copy_from_slice(&hz.to_be_bytes());
        p[8..].copy_from_slice(&[
            self.latch,
            self.key,
            self.led_red,
            self.led_green,
            self.id,
            self.flags(),
            CFG_UART_THIS,
            0,
        ]);
        p
    }
}

/// One sector's checksum as the radio computes it (SUMS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectorSum {
    pub crc: u32,
    pub blank: bool,
}

/// The JEDEC IDs both chips answered after CONFIG, as hex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Jedec {
    pub prog: String,
    pub data: String,
}

#[derive(Debug, thiserror::Error)]
pub enum StubError {
    #[error("stub op 0x{op:02x}: no clean reply after {tries} tries ({why})")]
    NoCleanReply { op: u8, tries: usize, why: String },
    #[error("stub op 0x{op:02x} refused: status 0x{status:02x}")]
    Status { op: u8, status: u8 },
    #[error("stub op 0x{op:02x}: {why}")]
    BadReply { op: u8, why: String },
    #[error("unexpected HELLO: not the C7 stub")]
    NotStub,
    #[error(
        "the stub speaks protocol {version}; dm32-flash needs the universal stub (protocol {WRITE_VERSION} or later)"
    )]
    OldStub { version: u8 },
    #[error("the radio's timer rate ({hz:.0} Hz) can't be right: not configuring the loader")]
    ClockImplausible { hz: f64 },
    #[error(
        "the loader did not take the radio's configuration (HELLO says board {board}, flags {flags}; wanted board \
         {want_board}, flags {want_flags}): nothing was written"
    )]
    ConfigNotTaken {
        board: u8,
        flags: u8,
        want_board: u8,
        want_flags: u8,
    },
    #[error(
        "the loader's radio configuration is not confirmed (CONFIG, its HELLO echo and the flash chips' IDs come \
         first): nothing was read or written"
    )]
    NotConfigured,
    #[error("the {mem} chip does not answer (JEDEC ID {id}): check the cable")]
    ChipSilent { mem: &'static str, id: String },
    #[error("{mem} 0x{addr:x}: no clean read after {tries} tries ({why})")]
    Read {
        mem: &'static str,
        addr: u32,
        tries: usize,
        why: String,
    },
    #[error("{mem} 0x{addr:x}: the read does not match the radio's checksum after {passes} passes")]
    ReadVerify {
        mem: &'static str,
        addr: u32,
        passes: usize,
    },
    #[error("{mem}: 0x{addr:x} + {count} sectors is not whole sectors inside the chip")]
    Range {
        mem: &'static str,
        addr: u32,
        count: usize,
    },
    #[error(
        "refusing to write program flash 0x{addr:x}: writes go to whole sectors of the application area and codec \
         slot only (0x{:x}..0x{:x}), never the bootloader",
        WRITABLE[0],
        WRITABLE[1]
    )]
    WriteOutside { addr: u32 },
    #[error("write 0x{addr:x}: write enable did not stick: chip write-protected?")]
    WriteEnable { addr: u32 },
    #[error("write 0x{addr:x}: the flash stayed busy past its erase or program time")]
    WriteTimeout { addr: u32 },
    #[error("serial: {0}")]
    Io(#[from] io::Error),
}

/// Why a frame read failed in a way worth asking again for.
enum Damage {
    Frame(String),
}

/// One timed loader operation, handed to the observer ([`StubLink::set_observer`]). `op` is one of `HELLO`, `INFO`
/// (CONFIG and the chip IDs), `SUMS`, `READ`, `WRITE`, `RESTART` or `ROM` (the boot ROM wait, noted by the caller).
/// The clock is read around calls the link makes anyway: observing changes nothing on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpRecord {
    pub op: &'static str,
    pub sectors: u32,
    pub bytes: u64,
    pub ms: u64,
}

/// The link to a running stub. Made only by [`crate::handoff::enter`]; reads and checksums need
/// [`StubLink::config`] first, writes a [`StubWriter`].
pub struct StubLink<'t> {
    t: &'t mut dyn Transport,
    timing: Timing,
    hello: Hello,
    configured: Option<BoardProfile>,
    jedec: Option<Jedec>,
    retried: usize,
    observer: Option<Box<dyn FnMut(OpRecord)>>,
    /// How many observed operations are running: only the outermost is reported (READ's SUMS verify, CONFIG's HELLO
    /// are part of it, not separate lines).
    depth: u32,
    pub(crate) origin: crate::handoff::Origin,
}

impl<'t> StubLink<'t> {
    pub(crate) fn new(
        t: &'t mut dyn Transport,
        timing: Timing,
        hello: Hello,
        origin: crate::handoff::Origin,
    ) -> Self {
        Self {
            t,
            timing,
            hello,
            configured: None,
            jedec: None,
            retried: 0,
            observer: None,
            depth: 0,
            origin,
        }
    }

    /// Hand every finished (successful) operation's timing to `f`. Nothing else about the link changes.
    pub fn set_observer(&mut self, f: Box<dyn FnMut(OpRecord)>) {
        self.observer = Some(f);
    }

    /// Report an operation the caller timed itself (the boot ROM wait) to the observer, if any.
    pub fn note(&mut self, r: OpRecord) {
        if let Some(f) = self.observer.as_mut() {
            f(r);
        }
    }

    fn noted<T>(
        &mut self,
        op: &'static str,
        sectors: usize,
        t0: Instant,
        r: Result<T, StubError>,
    ) -> Result<T, StubError> {
        if r.is_ok() && self.depth == 0 {
            self.note(OpRecord {
                op,
                sectors: sectors as u32,
                bytes: (sectors * SECTOR) as u64,
                ms: t0.elapsed().as_millis() as u64,
            });
        }
        r
    }

    /// How the stub was reached, and what the radio said about itself on the way.
    pub fn origin(&self) -> &crate::handoff::Origin {
        &self.origin
    }

    /// The last HELLO.
    pub fn last_hello(&self) -> &Hello {
        &self.hello
    }

    /// The JEDEC IDs, once [`StubLink::config`] passed.
    pub fn jedec(&self) -> Option<&Jedec> {
        self.jedec.as_ref()
    }

    /// The board profile the stub confirmed, once [`StubLink::config`] passed.
    pub fn configured(&self) -> Option<&BoardProfile> {
        self.configured.as_ref().filter(|_| self.jedec.is_some())
    }

    /// Requests asked again (damaged replies, resumed reads) so far.
    pub fn retried(&self) -> usize {
        self.retried
    }

    /// HELLO, asked again on a damaged reply as any request is.
    pub fn hello(&mut self) -> Result<Hello, StubError> {
        let t0 = Instant::now();
        self.depth += 1;
        let r = self.hello_inner();
        self.depth -= 1;
        self.noted("HELLO", 0, t0, r)
    }

    fn hello_inner(&mut self) -> Result<Hello, StubError> {
        let tries = self.timing.tries;
        let header = self.timing.header;
        let r = self.exchange(op::HELLO, &[], header, tries)?;
        self.hello = parse_hello(&r)?;
        Ok(self.hello)
    }

    /// One HELLO, one try (the hand-off's polling).
    pub(crate) fn hello_once(t: &mut dyn Transport, timing: &Timing) -> Result<Hello, StubError> {
        let mut retried = 0;
        let r = exchange(t, timing, &mut retried, op::HELLO, &[], timing.header, 1)?;
        parse_hello(&r)
    }

    /// Send the board's profile (CONFIG, op 0x0D) and check its echo in the next HELLO, then the JEDEC ID of both
    /// flash chips (`c7000ui.js` `ready`). A stub already configured for this board (one left running) gets no
    /// second CONFIG, and still has its chips checked. Nothing is read or written before this has passed.
    pub fn config(&mut self, profile: &BoardProfile) -> Result<(), StubError> {
        let t0 = Instant::now();
        self.depth += 1;
        let r = self.config_inner(profile);
        self.depth -= 1;
        self.noted("INFO", 0, t0, r)
    }

    fn config_inner(&mut self, profile: &BoardProfile) -> Result<(), StubError> {
        self.configured = None;
        self.jedec = None;
        let Some(v6) = self.hello.v6 else {
            return Err(StubError::OldStub {
                version: self.hello.version,
            });
        };
        if self.hello.version < WRITE_VERSION {
            return Err(StubError::OldStub {
                version: self.hello.version,
            });
        }
        if !(v6.board != 0 && v6.board == profile.id && v6.flags == profile.flags()) {
            let hz = self.timer_hz()?;
            if !(hz > 1e6 && hz < 4e8) {
                return Err(StubError::ClockImplausible { hz });
            }
            // every APB clock here is whole MHz
            let hz = ((hz / 1e6).round() * 1e6) as u32;
            self.request(op::CONFIG, &profile.config_payload(hz), self.timing.header)?;
            let h = self.hello()?;
            let (board, flags) = h.v6.map_or((0, 0), |v| (v.board, v.flags));
            if h.v6.is_none() || board != profile.id || flags != profile.flags() {
                return Err(StubError::ConfigNotTaken {
                    board,
                    flags,
                    want_board: profile.id,
                    want_flags: profile.flags(),
                });
            }
        }
        self.configured = Some(*profile);
        let prog = self.check_id(Mem::Prog)?;
        let data = self.check_id(Mem::Data)?;
        self.jedec = Some(Jedec { prog, data });
        Ok(())
    }

    /// The JEDEC ID of `mem`; refuses a chip that answers all ones or all zeros (`stub.js` `checkId`).
    fn check_id(&mut self, mem: Mem) -> Result<String, StubError> {
        let id = self.spi(mem, &[0x9F], 3)?;
        let hex: String = id.iter().map(|b| format!("{b:02x}")).collect();
        if id.iter().all(|&b| b == 0xFF) || id.iter().all(|&b| b == 0) {
            return Err(StubError::ChipSilent {
                mem: mem.name(),
                id: hex,
            });
        }
        Ok(hex)
    }

    /// A plain SPI transfer (op 0x05). Private: the commands are the caller's, and only the JEDEC read uses it.
    fn spi(&mut self, mem: Mem, tx: &[u8], rx: u16) -> Result<Vec<u8>, StubError> {
        let mut p = Vec::with_capacity(10 + tx.len());
        p.extend_from_slice(&mem.base().to_be_bytes());
        p.extend_from_slice(&mem.args());
        p.extend_from_slice(&(tx.len() as u16).to_be_bytes());
        p.extend_from_slice(&rx.to_be_bytes());
        p.extend_from_slice(tx);
        let r = self.request(op::SPI, &p, self.timing.header)?;
        if r.len() != usize::from(rx) {
            return Err(StubError::BadReply {
                op: op::SPI,
                why: format!("SPI reply is {} bytes, wanted {rx}", r.len()),
            });
        }
        Ok(r)
    }

    /// Tick rate of timer 2 (it counts down), measured against this computer's clock; each sample's time is taken as
    /// its request goes out (`stub.js` `timerHz`).
    fn timer_hz(&mut self) -> Result<f64, StubError> {
        let t0 = Instant::now();
        let v0 = le32(&self.peek(TIMER2_VALUE, 4)?);
        std::thread::sleep(self.timing.timer_span);
        let t1 = Instant::now();
        let v1 = le32(&self.peek(TIMER2_VALUE, 4)?);
        Ok(f64::from(v0.wrapping_sub(v1)) / (t1 - t0).as_secs_f64())
    }

    /// `n` bytes of the radio's memory at `addr` (op 0x02): RAM and registers, not flash.
    pub fn peek(&mut self, addr: u32, n: u16) -> Result<Vec<u8>, StubError> {
        let mut p = addr.to_be_bytes().to_vec();
        p.extend_from_slice(&n.to_be_bytes());
        let r = self.request(op::PEEK, &p, self.timing.header)?;
        if r.len() != usize::from(n) {
            return Err(StubError::BadReply {
                op: op::PEEK,
                why: format!("{} bytes, wanted {n}", r.len()),
            });
        }
        Ok(r)
    }

    fn require_ready(&self) -> Result<(), StubError> {
        if self.configured().is_none() {
            return Err(StubError::NotConfigured);
        }
        Ok(())
    }

    fn check_range(mem: Mem, addr: u32, count: usize) -> Result<(), StubError> {
        let end = u64::from(addr) + (count as u64) * SECTOR as u64;
        if count == 0 || !(addr as usize).is_multiple_of(SECTOR) || end > u64::from(mem.size()) {
            return Err(StubError::Range {
                mem: mem.name(),
                addr,
                count,
            });
        }
        Ok(())
    }

    /// The radio's CRC-32 and blank flag for `count` (1..=16) sectors from `addr` (op 0x07): no flash data crosses
    /// the cable.
    pub fn sums(&mut self, mem: Mem, addr: u32, count: usize) -> Result<Vec<SectorSum>, StubError> {
        let t0 = Instant::now();
        self.depth += 1;
        let r = self.sums_inner(mem, addr, count);
        self.depth -= 1;
        self.noted("SUMS", if r.is_ok() { count } else { 0 }, t0, r)
    }

    fn sums_inner(
        &mut self,
        mem: Mem,
        addr: u32,
        count: usize,
    ) -> Result<Vec<SectorSum>, StubError> {
        self.require_ready()?;
        Self::check_range(mem, addr, count)?;
        if count > WINDOW {
            return Err(StubError::Range {
                mem: mem.name(),
                addr,
                count,
            });
        }
        let mut p = mem.base().to_be_bytes().to_vec();
        p.extend_from_slice(&mem.args());
        p.extend_from_slice(&addr.to_be_bytes());
        p.extend_from_slice(&(count as u16).to_be_bytes());
        let wait = self.timing.sums_base + self.timing.sums_per * count as u32;
        let r = self.request(op::SUMS, &p, wait)?;
        if r.len() != count * 5 {
            return Err(StubError::BadReply {
                op: op::SUMS,
                why: format!(
                    "sector sums reply is {} bytes, wanted {}",
                    r.len(),
                    count * 5
                ),
            });
        }
        Ok(r.chunks(5)
            .map(|c| SectorSum {
                crc: u32::from_be_bytes([c[0], c[1], c[2], c[3]]),
                blank: c[4] == 1,
            })
            .collect())
    }

    /// The indexes of the sectors in `data` (from `addr`) whose CRC differs from the radio's, by SUMS in windows of 16.
    fn differing(
        &mut self,
        mem: Mem,
        addr: u32,
        data: &[[u8; SECTOR]],
    ) -> Result<Vec<usize>, StubError> {
        let mut bad = Vec::new();
        for w in (0..data.len()).step_by(WINDOW) {
            let n = WINDOW.min(data.len() - w);
            let sums = self.sums(mem, addr + (w * SECTOR) as u32, n)?;
            for (i, s) in sums.iter().enumerate() {
                if crc32(&data[w + i]) != s.crc {
                    bad.push(w + i);
                }
            }
        }
        Ok(bad)
    }

    /// `count` sectors from `addr` (op 0x09), each checked against the CRC-32 its record carries, then the whole
    /// range against the radio's SUMS, sectors that differ read again (uncompressed) until they match, up to
    /// [`Timing::tries`] - 1 passes. A damaged frame resumes the read where it stopped (`stub.js` `readSectors`).
    pub fn read(
        &mut self,
        mem: Mem,
        addr: u32,
        count: usize,
    ) -> Result<Vec<[u8; SECTOR]>, StubError> {
        let t0 = Instant::now();
        self.depth += 1;
        let r = self.read_inner(mem, addr, count);
        self.depth -= 1;
        self.noted("READ", if r.is_ok() { count } else { 0 }, t0, r)
    }

    fn read_inner(
        &mut self,
        mem: Mem,
        addr: u32,
        count: usize,
    ) -> Result<Vec<[u8; SECTOR]>, StubError> {
        self.require_ready()?;
        Self::check_range(mem, addr, count)?;
        let mut out = vec![[0xFFu8; SECTOR]; count];
        self.read_sectors(mem, addr, &mut out, 0, count, true)?;
        let retries = self.timing.tries.saturating_sub(1);
        for pass in 0.. {
            let bad = self.differing(mem, addr, &out)?;
            let Some(&first) = bad.first() else { break };
            if pass >= retries {
                return Err(StubError::ReadVerify {
                    mem: mem.name(),
                    addr: addr + (first * SECTOR) as u32,
                    passes: pass + 1,
                });
            }
            self.retried += bad.len();
            for i in bad {
                self.read_sectors(mem, addr, &mut out, i, i + 1, false)?;
            }
        }
        Ok(out)
    }

    /// Sectors [from, to) of `out` (which starts at `base`), resuming where a damaged frame stopped.
    fn read_sectors(
        &mut self,
        mem: Mem,
        base: u32,
        out: &mut [[u8; SECTOR]],
        from: usize,
        to: usize,
        compress: bool,
    ) -> Result<(), StubError> {
        let retries = self.timing.tries.saturating_sub(1);
        let (mut i, mut fails, mut want) = (from, 0usize, compress);
        while i < to {
            let count = PACK.min(to - i);
            let sa = base + (i * SECTOR) as u32;
            let mut p = mem.base().to_be_bytes().to_vec();
            p.extend_from_slice(&mem.args());
            p.extend_from_slice(&sa.to_be_bytes());
            p.extend_from_slice(&[count as u8, u8::from(want)]);
            clear(self.t)?;
            self.t.write_all(&frame(op::READ, &p))?;
            let mut damage = None;
            for k in 0..count {
                let wait = if k == 0 {
                    self.timing.read_first
                } else {
                    self.timing.read_next
                };
                let (st, r) = match read_frame(self.t, &self.timing, wait)? {
                    Ok(x) => x,
                    Err(Damage::Frame(why)) => {
                        damage = Some(why);
                        break;
                    }
                };
                if st != status::OK {
                    if st == status::BADOP || st == status::TOOLONG {
                        return Err(StubError::Status {
                            op: op::READ,
                            status: st,
                        });
                    }
                    damage = Some(format!("status 0x{st:02x}"));
                    break;
                }
                if r.len() < 7 || r.len() != 7 + usize::from(u16::from_be_bytes([r[5], r[6]])) {
                    damage = Some("sector record malformed".into());
                    break;
                }
                let crc = u32::from_be_bytes([r[0], r[1], r[2], r[3]]);
                let Some(sec) = unpack(crc, r[4], &r[7..]) else {
                    damage = Some("sector does not match the radio's CRC".into());
                    break;
                };
                out[i] = sec;
                i += 1;
                fails = 0;
                want = compress;
            }
            if let Some(why) = damage {
                fails += 1;
                self.retried += 1;
                if fails > retries {
                    return Err(StubError::Read {
                        mem: mem.name(),
                        addr: base + (i * SECTOR) as u32,
                        tries: fails,
                        why,
                    });
                }
                drain_bounded(self.t, self.timing.drain_quiet, self.timing.drain_limit)?;
                want = compress && fails < 2;
            }
        }
        Ok(())
    }

    /// Soft-reset the SoC: the restart-cause mark, the watchdog off, XIP quad off and the reset divider, then
    /// SYS_SOFT_RSTN = 0, which nothing answers (`stub.js` `resetChip`). The boot ROM runs again and starts the
    /// firmware. The link is gone afterwards.
    pub fn restart(mut self) -> Result<(), StubError> {
        let t0 = Instant::now();
        self.depth += 1;
        let r = self.restart_inner();
        self.depth -= 1;
        self.noted("RESTART", 0, t0, r)
    }

    fn restart_inner(&mut self) -> Result<(), StubError> {
        for (addr, v) in [
            (CRASH_SOFT_MARK, CRASH_BOOT_SOFT),
            (WDT_LOCK, WDT_KEY),
            (WDT_EN, 0),
            (WDT_LOCK, 0),
            (QUAD_ENABLE, 0),
            (LCSFC_BAUDR, 4),
        ] {
            self.poke(addr, v)?;
        }
        let mut p = SYS_SOFT_RSTN.to_be_bytes().to_vec();
        p.extend_from_slice(&0u32.to_le_bytes());
        let f = frame(op::POKE, &p);
        clear(self.t)?;
        self.t.write_all(&f)?;
        // the frame's time on the wire and the driver's queue, or a port closed next drops it
        std::thread::sleep(NOREPLY_DRAIN + wire_time(f.len()));
        Ok(())
    }

    /// Write a register word (op 0x03; address big endian, the word little endian). Private: only the restart uses it.
    fn poke(&mut self, addr: u32, v: u32) -> Result<(), StubError> {
        let mut p = addr.to_be_bytes().to_vec();
        p.extend_from_slice(&v.to_le_bytes());
        self.request(op::POKE, &p, self.timing.header).map(drop)
    }

    /// One request, asked again per the retry rules. Never WRITE: that is the [`StubWriter`]'s alone.
    fn request(&mut self, op: u8, payload: &[u8], header: Duration) -> Result<Vec<u8>, StubError> {
        assert_ne!(op, OP_WRITE, "WRITE goes out only through a StubWriter");
        let tries = self.timing.tries;
        self.exchange(op, payload, header, tries)
    }

    fn exchange(
        &mut self,
        op: u8,
        payload: &[u8],
        header: Duration,
        tries: usize,
    ) -> Result<Vec<u8>, StubError> {
        exchange(
            self.t,
            &self.timing,
            &mut self.retried,
            op,
            payload,
            header,
            tries,
        )
    }
}

/// The request/reply rules (`stub.js` `request`): clear, send, a 6-byte header (`02 status len len sum 03`), the
/// body; OK returns it, BADSUM or a damaged reply is asked again after the pause, any other status stops.
fn exchange(
    t: &mut dyn Transport,
    timing: &Timing,
    retried: &mut usize,
    op: u8,
    payload: &[u8],
    header: Duration,
    tries: usize,
) -> Result<Vec<u8>, StubError> {
    let f = frame(op, payload);
    let mut why = String::new();
    for attempt in 0..tries {
        clear(t)?;
        t.write_all(&f)?;
        match read_frame(t, timing, header)? {
            Ok((status::OK, body)) => return Ok(body),
            Ok((status::BADSUM, _)) => why = "the radio saw a bad request checksum".into(),
            Ok((status, _)) => return Err(StubError::Status { op, status }),
            Err(Damage::Frame(w)) => why = w,
        }
        *retried += 1;
        if attempt + 1 < tries {
            std::thread::sleep(timing.retry_pause);
        }
    }
    Err(StubError::NoCleanReply { op, tries, why })
}

/// One reply frame: `Ok((status, body))`, or the damage worth asking again for.
fn read_frame(
    t: &mut dyn Transport,
    timing: &Timing,
    header: Duration,
) -> io::Result<Result<(u8, Vec<u8>), Damage>> {
    let hdr = read_exact(t, 6, header)?;
    if hdr.len() != 6 || hdr[0] != 0x02 || hdr[5] != 0x03 {
        return Ok(Err(Damage::Frame("no or malformed reply header".into())));
    }
    let n = usize::from(u16::from_be_bytes([hdr[2], hdr[3]]));
    let body = read_exact(t, n, timing.body_wait(n))?;
    if body.len() != n {
        return Ok(Err(Damage::Frame(format!(
            "reply short ({} of {n} bytes)",
            body.len()
        ))));
    }
    if sum8(&body) != hdr[4] {
        return Ok(Err(Damage::Frame("reply checksum".into())));
    }
    Ok(Ok((hdr[1], body)))
}

/// Up to `n` bytes, waiting at most `timeout` in all.
pub(crate) fn read_exact(
    t: &mut dyn Transport,
    n: usize,
    timeout: Duration,
) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let mut buf = vec![0u8; n];
    let mut got = 0;
    while got < n {
        let left = deadline.saturating_duration_since(Instant::now());
        let k = t.read(&mut buf[got..], left)?;
        got += k;
        if k == 0 {
            if left.is_zero() {
                break;
            }
            // a transport that answers an empty read at once (a test double) is not spun on
            std::thread::sleep(Duration::from_millis(1).min(left));
        }
    }
    buf.truncate(got);
    Ok(buf)
}

/// Drop what has already arrived, without waiting (`stub.js` `s.clear()`), at most 1 MB of it.
pub(crate) fn clear(t: &mut dyn Transport) -> io::Result<()> {
    let mut buf = [0u8; 4096];
    for _ in 0..256 {
        if t.read(&mut buf, Duration::ZERO)? == 0 {
            break;
        }
    }
    Ok(())
}

/// The time `n` bytes take on the wire at the stub's rate (10 bits a byte).
fn wire_time(n: usize) -> Duration {
    Duration::from_micros((n as u64 * 10 * 1_000_000).div_ceil(BAUD))
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().expect("4 bytes"))
}

/// The sector's 4096 bytes if they match the radio's CRC-32 (`stub.js` `unpack`): method 2 blank, 1 LZ4, 0 raw.
pub fn unpack(crc: u32, method: u8, data: &[u8]) -> Option<[u8; SECTOR]> {
    let sec: [u8; SECTOR] = match method {
        2 => [0xFF; SECTOR],
        1 => lz4_decode_block(data).ok()?,
        0 => data.try_into().ok()?,
        _ => return None,
    };
    (crc32(&sec) == crc).then_some(sec)
}

/// The only way to send WRITE (op 0x0E): built from a configured [`StubLink`] and a [`FlashPermit`], it writes whole
/// program-flash sectors of the application area and codec slot, never the bootloader.
pub struct StubWriter<'l, 't> {
    link: &'l mut StubLink<'t>,
}

impl<'l, 't> StubWriter<'l, 't> {
    /// Consumes the permit. Refuses a link whose CONFIG echo and chip check have not passed, or a stub without WRITE.
    pub fn new(link: &'l mut StubLink<'t>, permit: FlashPermit) -> Result<Self, StubError> {
        drop(permit);
        link.require_ready()?;
        if link.hello.version < WRITE_VERSION {
            return Err(StubError::OldStub {
                version: link.hello.version,
            });
        }
        Ok(Self { link })
    }

    /// The link, for checksums and reads between writes. A failed [`StubLink::config`] through it leaves the writer
    /// refusing to write until a later one passes.
    pub fn link(&mut self) -> &mut StubLink<'t> {
        self.link
    }

    /// Erase the program flash sector at offset `addr`, program `data` and read it back (op 0x0E): the radio's CRC-32
    /// of the read-back. A blank sector is sent without data. The caller compares the CRC.
    pub fn write_sector(&mut self, addr: u32, data: &[u8; SECTOR]) -> Result<u32, StubError> {
        let t0 = Instant::now();
        self.link.depth += 1;
        let r = self.write_sector_inner(addr, data);
        self.link.depth -= 1;
        self.link.noted("WRITE", 1, t0, r)
    }

    fn write_sector_inner(&mut self, addr: u32, data: &[u8; SECTOR]) -> Result<u32, StubError> {
        // the link is lent out ([`StubWriter::link`]): a CONFIG since may have left it unconfirmed
        self.link.require_ready()?;
        if !(addr as usize).is_multiple_of(SECTOR) || addr < WRITABLE[0] || addr >= WRITABLE[1] {
            return Err(StubError::WriteOutside { addr });
        }
        let mem = Mem::Prog;
        let mut p = mem.base().to_be_bytes().to_vec();
        p.extend_from_slice(&mem.args());
        p.extend_from_slice(&addr.to_be_bytes());
        if data.iter().any(|&b| b != 0xFF) {
            p.extend_from_slice(data);
        }
        // the frame's time on the wire, then erase and program (worst case about 2 s)
        let wait = self.link.timing.write_base + wire_time(p.len());
        let tries = self.link.timing.tries;
        let r = match self.link.exchange(OP_WRITE, &p, wait, tries) {
            Err(StubError::Status {
                status: status::NOWEL,
                ..
            }) => return Err(StubError::WriteEnable { addr }),
            Err(StubError::Status {
                status: status::SPITIMEOUT,
                ..
            }) => return Err(StubError::WriteTimeout { addr }),
            r => r?,
        };
        if r.len() != 4 {
            return Err(StubError::BadReply {
                op: OP_WRITE,
                why: format!("write 0x{addr:x}: reply is {} bytes, wanted 4", r.len()),
            });
        }
        Ok(u32::from_be_bytes([r[0], r[1], r[2], r[3]]))
    }
}
