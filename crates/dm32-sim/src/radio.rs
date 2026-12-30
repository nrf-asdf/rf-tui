//! The simulated radio.
//!
//! Two CPS paths. The JS-fake profile answers each `write_all` as one complete request, as the web app's
//! `FakeCpsRadio.stream().write` does. The firmware profile (`firmware_cps`) feeds the bytes into a port of the
//! firmware's CPS shim (`shim.rs`), which assembles requests from the byte stream. That port runs on a virtual
//! clock, and writes go through the flash and journal models (`flash.rs`, `journal.rs`). Replies are queued for later
//! reads.
//!
//! The state sits behind an `Arc<Mutex<..>>`, so a test keeps a [`SimHandle`] to it after a `WriteGuard` takes the
//! radio.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The longest real wait of one empty `read`.
const READ_WAIT_MAX: Duration = Duration::from_millis(5);

use dm32_proto::crc::crc16_ccitt_false;
use dm32_proto::transport::Transport;

use crate::fast::{FastEngine, FastStats};
use crate::flash::{Flash, FlashMap};
use crate::image::synthetic_image;
use crate::journal::{PowerCut, Storage, StorageStats};
use crate::live::{Fence, Live, Parrot, Pending, TxEvent, TxTones};
use crate::shim::{CPS_GAP_MS, CPS_STALL_MS, CpsStats, Engine};
use crate::stubsim::{Line, StubFrame};
use crate::vfo::VfoSettings;

const SPI_LEN: usize = 0x100_0000;
const PROGMEM_LEN: usize = 0x10_0000;
const PROGMEM_BASE: u32 = 0x0300_0000;
const CODEPLUG_BASE: u32 = 0x70_0000;
const EEPROM_LEN: u32 = 0x1_0000;
const VFO_ADDR: u32 = 0x7590;
const READ_MEM_MAX: usize = 1000;
/// hostlink.h:47.
const HOSTLINK_CPS_IDLE_MS: u32 = 10_000;

/// The real radio's VERSION reply (a full frame, seq 7): the payload is re-framed per request.
const FW_VERSION_FRAME: &[u8] =
    include_bytes!("../../dm32-proto/tests/fixtures/version-144fc773.bin");
/// The real radio's `R 9` reply (git 144fc773, build 20261129205429, flash id 0x4018).
const FW_R9: [u8; 49] = [
    0x52, 0x00, 0x2e, 0x03, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x31, 0x34, 0x34, 0x66, 0x63,
    0x37, 0x37, 0x33, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x32, 0x30, 0x32, 0x36, 0x31,
    0x31, 0x32, 0x39, 0x32, 0x30, 0x35, 0x34, 0x32, 0x39, 0x00, 0x00, 0x18, 0x40, 0x00, 0x00, 0x00,
    0x00,
];

#[derive(Debug, Clone)]
pub struct StorageModel {
    pub region: u8,
    pub settings: (u32, u32),
    pub journal: (u32, u32),
    pub calibration: (u32, u32),
}

#[derive(Debug, Clone, Default)]
pub struct Faults {
    /// Bytes queued before every reply.
    pub noise_before_reply: Vec<u8>,
    /// Never answer.
    pub silent: bool,
    /// Refuse (`-`) an area 1 read whose range reaches this physical address or beyond.
    pub refuse_area1_from: Option<u32>,
    /// After this many answered `R` reads, every later write or read fails with an I/O error.
    pub io_error_after_reads: Option<u32>,

    // The write faults (firmware profile). "The nth X" counts the `write_all` calls whose first byte is `X`
    // (1-based).
    /// The power dies during a step of a journaled sector rewrite; [`SimHandle::boot`] powers on again.
    pub power_cut: Option<PowerCut>,
    /// The nth X is executed, but its reply is lost.
    pub lose_reply_on_x: Option<u32>,
    /// Every listed nth X is executed, but its reply is lost (with `lose_reply_on_x`: a retry's own reply can be lost
    /// too).
    pub lose_replies_on_x: Vec<u32>,
    /// The nth X is refused (`2D`) and its pending sector dropped, as the firmware's failure paths do.
    pub refuse_x: Option<u32>,
    /// Every listed nth X is refused (`2D`) and its pending sector dropped (with `refuse_x`: a retry can be refused
    /// too).
    pub refuse_xs: Vec<u32>,
    /// The next this many `X 1` requests are each refused (`2D`) with any pending sector dropped, as the firmware's
    /// failure paths do (the storage buffer held by another user, say); the count runs down as they are refused.
    pub refuse_next_x1: u32,
    /// Bytes queued before the nth X's reply (`2D` noise, say).
    pub noise_before_x: Option<(u32, Vec<u8>)>,
    /// A late byte queued right after the nth X's reply.
    pub late_byte_after_x: Option<(u32, u8)>,
    /// The line stalls for `CPS_STALL_MS` after this many bytes of the nth X frame.
    pub stall_in_x: Option<(u32, usize)>,
    /// The nth journaled rewrite programs its target short (the last byte left erased), so `same()` fails at the
    /// compare (storage.c :507): the done byte stays `FF`, `X 3` answers `2D`, and the next boot replays the sector.
    pub fail_compare: Option<u32>,

    // The fast protocol's faults (CODEPLUG 0x1C, fast.rs). "(op, n)": the nth CODEPLUG request with that op byte
    // (1-based, counted over the sim's life, every frame that reached the line counted).
    /// Executed, but the answer is lost.
    pub lose_fast_answer: Vec<(u8, u32)>,
    /// The frame is lost on the line before the radio takes it (an overrun): no effect, no answer.
    pub drop_fast_frame: Vec<(u8, u32)>,
    /// Image block offsets refused RANGE as if the map protected them (cps_fast.c :153-165 `block_ok`).
    pub fast_refuse_blocks: Vec<u32>,
    /// `(n, i)`: the nth write that carries CODEPLUG DATA frames (a pipelined window, or a lone DATA; 1-based over the
    /// sim's life) loses its byte at index `i` on the line, an overrun inside the window. The radio's parser then
    /// meets a frame one byte short. Tests only.
    pub drop_fast_window_byte: Option<(u32, usize)>,
    /// `(n, addr)`: the nth BLOCK request is taken for image offset `addr` instead of its own, its frame otherwise
    /// intact: a corruption of the address that the debug link's CRC-16 did not catch. Tests only.
    pub misaddress_fast_block: Option<(u32, u32)>,
    /// The listed nth END requests (1-based over the sim's life) fail their rewrite as a flash failure would: refused
    /// FLASH (cps_fast.c :551-553). The sim writes nothing for them (a real flash failure can leave the sector partly
    /// erased until the journal's replay at the next boot; the sim does not model that). Tests only.
    pub fail_fast_end_flash: Vec<u32>,

    // The flash side's faults (stubsim.rs): `fakec7000.js` 318-328's, plus a power cut during a WRITE.
    /// Stub reply frames (counted from 0 over the sim's life) with a byte of their body damaged on the wire
    /// (`fakec7000.js` `reply`: the middle byte, `^ 0x10`).
    pub flip: Vec<u32>,
    /// Sector offsets whose SUMS entry or READ record, once each, carries the next sector instead (`fakec7000.js`
    /// `misplace`).
    pub misplace: Vec<u32>,
    /// After the stub's soft reset RadioFoundry runs, but its host link stays silent until a power cycle
    /// ([`SimHandle::power_cycle`]), as on the real radios (`fakec7000.js` `silentAfterReset`).
    pub silent_after_reset: bool,
    /// Milliseconds the cable takes to carry what the host writes (`fakec7000.js` `slowCable`): longer than the boot
    /// ROM's answer window and the answer to the greeting comes too late. Modelled only there: elsewhere a delay that
    /// keeps the order changes nothing the radio checks, so the sim takes the bytes at once.
    pub slow_cable: u32,
    /// Nothing the host writes reaches the radio, while the radio is heard (`fakec7000.js` `deafCable`).
    pub deaf_cable: bool,
    /// The status every WRITE answers instead (0x0F write-protected, 0x0C busy too long; `fakec7000.js` `writeStatus`).
    pub write_status: Option<u8>,
    /// The cable sends every byte the host writes to the boot ROM back to it (`fakec7000.js` `romEcho`).
    pub rom_echo: bool,
    /// The boot ROM answers the load's frames with a NAK instead of its acknowledgement (`fakec7000.js` `romNak`).
    pub rom_nak: bool,
    /// The radio goes on air in the 100 ms after an ENTER is accepted (PTT pressed): the jump is dropped
    /// (`stub_entry.c` 143-146).
    pub ptt_after_enter: bool,
    /// The stub answers HELLO with this protocol; 6 has no WRITE (op 0x0E answers BADOP), as `fakec7000.js`
    /// `stubWrite: false`.
    pub stub_protocol: Option<u8>,
    /// The stub answers CONFIG OK but does not take it: HELLO keeps echoing what it had (`stubtool.py` `honor`).
    pub wrong_config_echo: bool,
    /// The stub answers every POKE with BADOP, so the restart (a POKE sequence) fails and the loader keeps running, as
    /// a restart lost on the line leaves it. Tests only.
    pub refuse_poke: bool,
}

#[derive(Debug, Clone)]
pub struct SimConfig {
    /// The VERSION text after the status byte.
    pub version_text: String,
    /// Answer debug-link frames. `false` is a radio reached only through the CPS shim, so identify finds no VERSION
    /// and falls back to `R 9`. In the JS-fake profile a debug frame is then refused with `-` like any other unknown
    /// first byte. In the firmware profile it is fed to the shim like any bytes: `A5 5A` and every byte no request
    /// starts with are junk (dropped unanswered), and a request-starting byte inside the frame is parsed as one.
    pub debug_link: bool,
    pub uid: [u32; 3],
    /// `true`: the 30-byte INFO_CHIP with the family byte; `false`: the JS fake's 28-byte form.
    pub info_chip_family: bool,
    /// 16 MiB data flash.
    pub spi: Vec<u8>,
    /// The 1 MiB program flash (bootloader, application, codec slot): served by READ_MEM at `0x03000000`, and the chip
    /// the stub reads and writes (stubsim.rs). Taken into the radio at construction, as `spi` is.
    pub program_flash: Vec<u8>,
    /// Answer `R 9`.
    pub radio_info: bool,
    /// `None`: STORAGE answers status 4 (no map).
    pub storage: Option<StorageModel>,
    /// Longest CPS reply; `0` means no clip.
    pub cps_clip: u16,
    /// Answer `R 2` (EEPROM image, offset added by the radio).
    pub area2: bool,
    /// Answer READ_MEM and STORAGE READ.
    pub read_mem: bool,
    /// The settings' VFO (settings_t `vfo_*`). The live VFO A record, overlaid on reads of EEPROM `0x7590`, is
    /// encoded from it over the stored bytes, as the firmware's `vfo_record()` does; the default (no VFO frequency)
    /// overlays nothing. A commit's VFO side effect changes it.
    pub vfo_settings: VfoSettings,
    pub faults: Faults,
    /// Run the firmware's CPS shim (`shim.rs`) instead of the JS fake's one-reply-per-write answers.
    pub firmware_cps: bool,
    /// The board's flash map. `None` means no map, so nothing is writable (`writable()` needs `storage_map()`).
    pub flash_map: Option<FlashMap>,
    /// `CONFIG_STARTUP_PIN` with the programming lock closed: the shim refuses every request (cps_openfw.c :581-586).
    pub programming_locked: bool,
    /// `codeplug_foreign()`: `area_addr` fails, so the settings-area keep rule never applies (codeplug_kv.c :22-24).
    pub codeplug_foreign: bool,
    /// The virtual clock (`hal_millis`). With `true`, each `write_all` is one request followed by the host waiting
    /// for its reply: the clock advances by `CPS_STALL_MS` after the write and the shim ticks, so a short request is
    /// taken at the stall as the firmware takes it. With `false`, writes do not move it. Either way it moves
    /// through [`SimHandle::advance`], and through an empty `read`, which really sleeps `min(timeout, 5 ms)` and
    /// advances the clock by exactly the time slept: quiet counts as on the radio, never faster than real time.
    pub auto_clock: bool,
    /// The storage's shared sector buffer is held by someone else (an on-radio codeplug edit, the fast CPS):
    /// `storage_buffer_acquire()` gives NULL, so `X 1` is refused (cps_openfw.c :418-423).
    pub buffer_held: bool,
    /// `CONFIG_CPS_FAST`: the debug link's CODEPLUG command (0x1C) answers; without it, status 4 (debuglink.c:893-898).
    /// The engine is cps_fast.c's, direct mode (fast.rs).
    pub cps_fast: bool,
    /// `CONFIG_STUB_ENTRY`: the debug link's STUB command (0x1A) loads and enters the RAM stub (stubsim.rs); without
    /// it, status 4 (stub_entry.h 42-48).
    pub stub_entry: bool,
    /// The radio is switched on with the cable in: it starts in its serial boot ROM's window, greets, and loads a stub
    /// if the host answers in time; otherwise it starts the firmware from the program flash (stubsim.rs).
    pub boot_rom: bool,
    /// The RAM span STUB INFO offers, (base, size): `HRC_STUB_BASE` / `HRC_STUB_SIZE` (platform.h 307-311).
    pub stub_span: (u32, u32),
    /// The boot ROM's and the restart's timing.
    pub rom: crate::stubsim::RomTiming,
    /// The stub refuses SUMS and READ of more than 16 sectors (TOOLONG) and WRITE before CONFIG (BADOP). Stricter
    /// than `fakec7000.js`, which takes both; the real stub's limits are not confirmed in the tree (stubsim.rs).
    pub strict: bool,
    /// Milliseconds the cable takes to carry what the host writes to the boot ROM (`--port sim:latency=MS`): the bytes
    /// are in flight that long, in order, and reach the ROM when they arrive, so an answer sent before the greeting
    /// can still land inside its window (slow cable mode) and one sent on the greeting arrives late once this passes
    /// the window (stubsim.rs). Modelled while the boot ROM has the line, as [`Faults::slow_cable`] is; 0: none.
    pub cable_latency_ms: u32,
}

impl SimConfig {
    /// Replicates `FakeCpsRadio({ board: "DM-32UV", base: 0x700000, end: 0xF00000, radioInfo: true,
    /// image: synthetic_image(0x20000, 0x12345678) })` of the web app (`fakecps.js`).
    pub fn jsfake_dm32() -> Self {
        let mut spi = vec![0xFF; SPI_LEN];
        let img = synthetic_image(0x20000, 0x1234_5678);
        spi[CODEPLUG_BASE as usize..CODEPLUG_BASE as usize + img.len()].copy_from_slice(&img);
        Self {
            // fakecps.js line 39 (git, no git_time/release, features "FM,DMR", codec=present)
            version_text: "proto=1\ngit=0123abcd\nboard=DM-32UV\nfeatures=FM,DMR\ncodec=present\n"
                .into(),
            debug_link: true,
            uid: [0x1111_1111; 3],
            info_chip_family: false,
            spi,
            program_flash: vec![0xFF; PROGMEM_LEN],
            radio_info: true,
            // fakecps.js line 45: region 1 (ours), claim 0, 24 zero bytes of spans
            storage: Some(StorageModel {
                region: 1,
                settings: (0, 0),
                journal: (0, 0),
                calibration: (0, 0),
            }),
            cps_clip: 0,
            area2: false,
            read_mem: false,
            vfo_settings: VfoSettings::default(),
            faults: Faults::default(),
            firmware_cps: false,
            flash_map: None,
            programming_locked: false,
            codeplug_foreign: false,
            auto_clock: true,
            buffer_held: false,
            // fakecps.js has no CODEPLUG command: the JS-fake profile answers it status 1 like any unknown command
            cps_fast: false,
            // nor STUB
            stub_entry: false,
            boot_rom: false,
            stub_span: crate::stubsim::STUB_SPAN,
            rom: crate::stubsim::RomTiming::default(),
            strict: true,
            cable_latency_ms: 0,
        }
    }

    /// Places a codeplug image at physical 0x700000 of the data flash. The firmware profile's
    /// VFO overlay still applies on top when read.
    pub fn with_codeplug(mut self, image: &[u8]) -> Self {
        let base = CODEPLUG_BASE as usize;
        self.spi[base..base + image.len()].copy_from_slice(image);
        self
    }

    /// The real firmware's answers (VERSION and `R 9` are the captured bytes of a real radio).
    pub fn firmware_dm32() -> Self {
        let mut c = Self::jsfake_dm32();
        let payload = &FW_VERSION_FRAME[6..FW_VERSION_FRAME.len() - 2];
        c.version_text = String::from_utf8(payload[1..].to_vec()).expect("fixture is text");
        // Synthetic; the real radio's UID is not committed.
        c.uid = [0x1111_1111, 0x2222_2222, 0x3333_3333];
        c.info_chip_family = true;
        c.storage = Some(StorageModel {
            region: 1,
            settings: (0x711000, 0x8000),
            journal: (0x719000, 0x2000),
            calibration: (0, 0),
        });
        c.cps_clip = 32768;
        c.area2 = true;
        c.read_mem = true;
        c.firmware_cps = true;
        c.flash_map = Some(FlashMap::dm32());
        // config/features.mk:157: CPS_OPENFW with DEBUGLINK builds CPS_FAST
        c.cps_fast = true;
        // hardware-dm32.md 17.2: CONFIG_STUB_ENTRY is on by default
        c.stub_entry = true;
        // both chips as the flash side sees them: a program flash running the firmware VERSION names, and the data
        // flash's stock pages with the calibration (stubsim.rs)
        c.program_flash = crate::stubsim::synthetic_program_flash("144fc773");
        crate::stubsim::stock_pages(&mut c.spi);
        c
    }

    /// An upstream RadioFoundry radio: [`firmware_dm32`](Self::firmware_dm32) with an upstream dd35ee19 build's
    /// VERSION (`source=local repo=RadioFoundry/RadioFoundry view=7`, as a local build of the GitHub-origin clone
    /// says it: `U:core/debuglink/debuglink.c` cmd_version). Synthetic: no upstream radio's reply was captured. Its
    /// `features=` is the fork capture's list without the fork-only switches (P25_DES, YSF, M17, DSTAR) and with
    /// upstream's DMR_AES and SUPPORT_INFO; `off=` names two upstream-only switches a DM-32 build leaves off. The
    /// program flash runs the upstream git; `R 9` names the same git (the CPS shim reads it).
    pub fn upstream() -> Self {
        let mut c = Self::firmware_dm32();
        c.version_text = "proto=1\nview=7\ngit=dd35ee19\ngit_time=1797000000\nsource=local\n\
            repo=RadioFoundry/RadioFoundry\nboard=DM-32UV\n\
            features=P25,P25_TRUNK,NXDN,NXDN_SCRAMBLER,FM,SUBTONE,DMR,DMR_PRIVACY,DMR_AES,DMR_TALKER_ALIAS,DMR_GPS,\
            GPS,APRS,APRS_AFSK,APRS_DMR,APRS_RX,APRS_IGATE,DMR_DATA_CORE,DMR_SMS,DMR_ARS,DMR_LRRP,DMR_SIGNALING,\
            DMR_ROAMING,DMR_TRUNK,DMR_TRUNK_TX,HOTSPOT,HOTSPOT_SPLIT,DMR_IP_GATEWAY,DMR_UDP_COMPRESS,NET_TCP,NET_PPP,\
            NET_KISS,MDNS,TFTP,TFTP_IDDB,IDDB_COMPACT,VFO,VFO_FM,VFO_DMR,AM_RX,BCAST_FM,DIAG,UI_SETTINGS,\
            CHANNEL_LIST,CRASH_LOG,SCAN,BEEP,FM_TX_TONES,DTMF,BATTERY_SAVE,KEY_ASSIGN,SUPPORT_INFO,CPS_FAST,\
            DEBUGLINK,HOSTLINK\n\
            codec=dm32-048\ndisplay=240x320x4\ninset=5,5,10,10\nuptime_ms=6603870\nreq_max=64\nreply_max=1024\n\
            inject_max_ms=10000\ntone_burst_max_ms=10000\nstart=en\npreset=full\noff=BT_PTT,DEBUG_MEM\n"
            .into();
        c.program_flash = crate::stubsim::synthetic_program_flash("dd35ee19");
        c
    }

    /// The VFO set in the settings.
    pub fn with_vfo(mut self, v: VfoSettings) -> Self {
        self.vfo_settings = v;
        self
    }

    /// The VFO A record R shows on this config's flash before any write (`vfo_record()`), `None` with no VFO.
    pub fn vfo_record(&self) -> Option<Vec<u8>> {
        let a = (CODEPLUG_BASE + VFO_ADDR) as usize;
        self.flash_map.as_ref()?;
        crate::vfo::record(&self.vfo_settings, &self.spi[a..a + 56])
    }

    /// The data flash without its factory calibration page, holding only the decoded copy an earlier firmware left at
    /// 0x710000 (hardware-dm32.md 1278: 0x175 bytes, header `00 40 00 47 FF FF FF FF`; the rest of its sector blank).
    pub fn calibration_fallback_only(mut self) -> Self {
        crate::stubsim::calibration_fallback_only(&mut self.spi);
        self
    }

    /// No flash map: STORAGE answers status 4, area 2 is refused, nothing is writable.
    pub fn no_flash_map(mut self) -> Self {
        self.storage = None;
        self.flash_map = None;
        self.area2 = false;
        self
    }

    /// The storage region holds another firmware's data: `storage_ready()` is false, so every X 1 is refused.
    pub fn foreign_region(mut self) -> Self {
        if let Some(s) = &mut self.storage {
            s.region = 2;
        }
        self
    }
}

impl Default for SimConfig {
    fn default() -> Self {
        Self::jsfake_dm32()
    }
}

/// The radio's whole state.
pub(crate) struct Sim {
    pub(crate) cfg: SimConfig,
    pub(crate) flash: Flash,
    /// The program flash (`SimConfig::program_flash`).
    pub(crate) prog: Vec<u8>,
    /// The flash side: the STUB command's loader, the boot ROM, the stub (stubsim.rs).
    pub(crate) fs: crate::stubsim::FlashSide,
    written: Vec<Vec<u8>>,
    pub(crate) out: VecDeque<u8>,
    answered_reads: u32,
    // the firmware model
    /// The virtual clock in microseconds (u64: never wraps; the firmware sees its low 32 bits of milliseconds).
    pub(crate) clock_us: u64,
    /// The radio's own working time the sim models (fast.rs: SUMS, a fast block's flash write), over the sim's life.
    /// Already in `clock_us`; counted apart so a test can see it without the real time the clock also follows.
    pub(crate) radio_us: u64,
    pub(crate) powered: bool,
    pub(crate) eng: Engine,
    pub(crate) storage: StorageStats,
    pub(crate) vfo: VfoSettings,
    pub(crate) journaled: u32,
    pub(crate) reboots: Vec<bool>,
    pub(crate) reloads: u32,
    pub(crate) vfo_settings_writes: u32,
    pub(crate) kv_kept: u32,
    pub(crate) x2_overread: u32,
    pub(crate) log: Vec<Vec<u8>>,
    pub(crate) reply: Vec<u8>,
    pub(crate) refuse_armed: bool,
    x_writes: u32,
    /// The live side (KEY, PTT, RADIO and the views they change), built from the codeplug on first use.
    live: Option<Live>,
    /// When the virtual clock was last brought up to real time (see [`Sim::write_all`]).
    pub(crate) last_sync: Option<Instant>,
    /// The last write was a debug frame on the real-time clock: an empty read then brings the clock up to real
    /// time first ([`Sim::catch_up`]), so the host's idle time before a request's drain is not lost.
    debug_clock: bool,
    /// The DMR ID database reader's RAM cache (dmr_iddb.c:40-59 `db`): the header as read when last checked, and the
    /// `codeplug_serial()` it was read at (the sim's `reloads`). `None`: not checked since the start.
    iddb_header: Option<(u32, Vec<u8>)>,
    /// The fast protocol's engine (cps_fast.c): RAM.
    pub(crate) fast: FastEngine,
    /// CODEPLUG requests by op byte over the sim's life (the fast faults count them).
    pub(crate) fast_ops: [u32; 256],
    /// Writes that carried CODEPLUG DATA frames (`drop_fast_window_byte` counts them).
    fast_data_writes: u32,
    /// The host link's dispatch state (hostlink.c:69-80, :326-352): `mode == HOSTLINK_CPS`, `last_byte_ms`,
    /// `last_main_ms`, `side_ended`. RAM.
    hl_cps: bool,
    hl_last_byte_ms: u32,
    hl_last_main_ms: u32,
    hl_side_ended: bool,
}

/// The modes a VERSION text's `features=` says the build runs, by `radio_mode_t` (FM, DMR, P25, NXDN, YSF, M17;
/// build_info.c:239-268 `build_modes_now`, :49-58).
fn built_modes(version_text: &str) -> [bool; 6] {
    let f: Vec<&str> = version_text
        .lines()
        .find_map(|l| l.strip_prefix("features="))
        .map_or(Vec::new(), |f| f.split(',').collect());
    ["FM", "DMR", "P25", "NXDN", "YSF", "M17"].map(|m| f.contains(&m))
}

/// The simulated radio: a [`Transport`].
pub struct SimRadio {
    sim: Arc<Mutex<Sim>>,
}

/// The test API: a second reference to a [`SimRadio`]'s state, for use after the radio has been moved into a guard.
#[derive(Clone)]
pub struct SimHandle {
    sim: Arc<Mutex<Sim>>,
}

fn lock(m: &Mutex<Sim>) -> MutexGuard<'_, Sim> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `A5 5A cmd seq len_le16 payload crc16_le`, with no payload cap (`fakecps.js` `frame`).
fn frame(cmd: u8, seq: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = vec![0xA5, 0x5A, cmd, seq];
    f.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    f.extend_from_slice(payload);
    let crc = crc16_ccitt_false(&f[2..]);
    f.extend_from_slice(&crc.to_le_bytes());
    f
}

/// A request frame: (cmd, seq, payload).
type Request = (u8, u8, Vec<u8>);

/// Parse the first frame of a request: (cmd, seq, payload). Mirrors `parseFrames(req)[0]`.
fn parse_request(b: &[u8]) -> Option<Request> {
    parse_from(b, 0).map(|(f, _)| f)
}

/// Every valid frame of a request in order (a frame whose CRC fails is skipped, as the firmware's parser drops it).
fn parse_requests(b: &[u8]) -> Vec<Request> {
    let mut v = Vec::new();
    let mut at = 0;
    while let Some((f, end)) = parse_from(b, at) {
        v.push(f);
        at = end;
    }
    v
}

/// The first valid frame at or after `i`, and where it ends.
fn parse_from(b: &[u8], mut i: usize) -> Option<(Request, usize)> {
    while i + 8 <= b.len() {
        if b[i] != 0xA5 || b[i + 1] != 0x5A {
            i += 1;
            continue;
        }
        let n = usize::from(u16::from_le_bytes([b[i + 4], b[i + 5]]));
        let end = i + 6 + n + 2;
        if end > b.len() {
            return None;
        }
        let crc = u16::from_le_bytes([b[end - 2], b[end - 1]]);
        if crc != crc16_ccitt_false(&b[i + 2..end - 2]) {
            i += 1;
            continue;
        }
        return Some(((b[i + 2], b[i + 3], b[i + 6..end - 2].to_vec()), end));
    }
    None
}

/// The DMR ID database reader's `rd` (dmr_iddb.c:61-64) at an image address: `flash_base()` (:35-38) is the map's
/// `openfw_flash`, else board.mk's `CODEPLUG_OPENFW_FLASH_BASE` (:18-22), 0x720000 on the DM-32 either way, so the
/// physical address is image + 0x700000. A read the flash refuses gives nothing (it fails whole).
fn iddb_read(flash: &Flash, img: u32, n: usize) -> Vec<u8> {
    img.checked_add(CODEPLUG_BASE)
        .and_then(|a| flash.read(a, n))
        .map_or(Vec::new(), <[u8]>::to_vec)
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

impl SimRadio {
    pub fn new(cfg: SimConfig) -> Self {
        Self {
            sim: Arc::new(Mutex::new(Sim::new(cfg))),
        }
    }

    /// Every request written so far, one entry per `write_all`.
    pub fn written(&self) -> Vec<Vec<u8>> {
        lock(&self.sim).written.clone()
    }

    pub fn handle(&self) -> SimHandle {
        SimHandle {
            sim: Arc::clone(&self.sim),
        }
    }
}

impl Sim {
    fn new(mut cfg: SimConfig) -> Self {
        let write_floor = cfg.flash_map.as_ref().map_or(0, |m| m.write_floor);
        let flash = Flash {
            data: std::mem::take(&mut cfg.spi),
            write_floor,
        };
        let prog = std::mem::take(&mut cfg.program_flash);
        let fs = crate::stubsim::FlashSide::new(&cfg);
        let vfo = cfg.vfo_settings;
        Self {
            cfg,
            flash,
            prog,
            fs,
            written: Vec::new(),
            out: VecDeque::new(),
            answered_reads: 0,
            clock_us: 0,
            radio_us: 0,
            powered: true,
            eng: Engine::new(),
            storage: StorageStats::default(),
            vfo,
            journaled: 0,
            reboots: Vec::new(),
            reloads: 0,
            vfo_settings_writes: 0,
            kv_kept: 0,
            x2_overread: 0,
            log: Vec::new(),
            reply: Vec::new(),
            refuse_armed: false,
            x_writes: 0,
            live: None,
            last_sync: None,
            debug_clock: false,
            iddb_header: None,
            fast: FastEngine::default(),
            fast_ops: [0; 256],
            fast_data_writes: 0,
            hl_cps: false,
            hl_last_byte_ms: 0,
            hl_last_main_ms: 0,
            hl_side_ended: false,
        }
    }

    /// The live state, built from the codeplug in the flash (rebuilt after a codeplug reload), with every timed
    /// event up to now run.
    pub(crate) fn live(&mut self) -> &mut Live {
        let base = CODEPLUG_BASE as usize;
        let span = base..base + 0x12_0000;
        match &mut self.live {
            Some(l) if l.reloads == self.reloads => {}
            Some(l) => l.reload(&self.flash.data[span], self.reloads),
            None => {
                let mut l = Live::new(&self.flash.data[span], self.reloads);
                l.modes = built_modes(&self.cfg.version_text);
                self.live = Some(l);
            }
        }
        let now = self.now_ms();
        let l = self.live.as_mut().expect("built above");
        l.tick(now);
        l
    }

    /// A restart: `hal_millis` from 0, the storage replayed and the shim started afresh ([`Sim::boot`]), the live
    /// side's RAM state cleared (the TX fence back to off).
    fn restart(&mut self) {
        self.fs.reset_to_firmware();
        let now = self.now_ms();
        self.live().restart(now);
        self.clock_us = 0;
        self.out.clear();
        self.boot();
    }

    fn io_dead(&self) -> bool {
        self.cfg
            .faults
            .io_error_after_reads
            .is_some_and(|n| self.answered_reads >= n)
    }

    /// The power goes (a cut mid-journal): no more replies until [`Sim::boot`].
    pub(crate) fn power_off(&mut self) {
        self.powered = false;
    }

    /// A start: `storage_init` (storage.c :375-394, the region taken from the config, then `replay`) and `cps_init`.
    /// The RAM counters start from zero, as on the radio.
    pub(crate) fn boot(&mut self) {
        self.powered = true;
        self.eng.init();
        self.iddb_header = None; // RAM: the reader checks the header again at its first use
        self.fast = FastEngine::default(); // RAM (cps_fast.c :706 `cps_fast_resume`'s memset; `stats` zeroed too)
        self.hl_cps = false; // the host link starts idle (hostlink.c:69)
        self.hl_side_ended = false;
        self.storage = StorageStats::default();
        if self.storage_ready() {
            let map = self.cfg.flash_map.clone().expect("ready means a map");
            Storage {
                flash: &mut self.flash,
                map: &map,
                stats: &mut self.storage,
            }
            .replay();
        }
    }

    /// One `write_all` on the firmware path: the bytes into the shim (with the X faults), the replies out.
    fn write_firmware(&mut self, bytes: &[u8]) {
        let nth = (bytes.first() == Some(&b'X')).then(|| {
            self.x_writes += 1;
            self.x_writes
        });
        let f = self.cfg.faults.clone();
        let hit = |o: Option<u32>| nth.is_some() && o == nth;
        let on_nth = |n: u32| Some(n) == nth;
        self.refuse_armed = hit(f.refuse_x) || nth.is_some_and(|n| f.refuse_xs.contains(&n));
        self.reply.clear();
        match f.stall_in_x.filter(|&(n, k)| on_nth(n) && k < bytes.len()) {
            Some((_, k)) => {
                self.cps_feed(&bytes[..k]);
                self.clock_us += u64::from(CPS_STALL_MS) * 1000;
                self.cps_feed(&[]);
                self.cps_feed(&bytes[k..]);
            }
            None => self.cps_feed(bytes),
        }
        if self.cfg.auto_clock {
            self.clock_us += u64::from(CPS_STALL_MS) * 1000;
            self.cps_feed(&[]);
        }
        self.refuse_armed = false;
        let reply = std::mem::take(&mut self.reply);
        if reply.is_empty()
            || hit(f.lose_reply_on_x)
            || nth.is_some_and(|n| f.lose_replies_on_x.contains(&n))
        {
            return;
        }
        self.out
            .extend(self.cfg.faults.noise_before_reply.iter().copied());
        if let Some((_, b)) = f.noise_before_x.filter(|(n, _)| on_nth(*n)) {
            self.out.extend(b);
        }
        self.out.extend(reply);
        if let Some((_, b)) = f.late_byte_after_x.filter(|(n, _)| on_nth(*n)) {
            self.out.push_back(b);
        }
    }

    fn answer(&mut self, req: &[u8]) -> Option<Vec<u8>> {
        match req.first() {
            // the firmware's debug link takes the frames of a write one after another and answers each in order
            // (dl_frame.c:68-155, one frame per call): a host's pipelined DATA (cps-fast.md 3.6)
            Some(0xA5) if self.cfg.debug_link && self.cfg.firmware_cps => {
                Some(self.answer_debug_frames(req))
            }
            Some(0xA5) if self.cfg.debug_link => Some(self.answer_debug(req)),
            Some(0x52) => Some(self.answer_read(req)),
            // fakecps.js line 102: any other first byte (X, C, P of PSEARCH, ...) is refused with '-'.
            // The JS-fake profile models reads only: its `X` is refused (the firmware profile writes).
            Some(_) | None => Some(vec![0x2D]),
        }
    }

    /// Every frame of a write, answered in order (the firmware profile); nothing parsable: as [`Sim::answer_debug`].
    fn answer_debug_frames(&mut self, req: &[u8]) -> Vec<u8> {
        let all = parse_requests(req);
        if all.is_empty() {
            return self.answer_debug(req);
        }
        let mut out = Vec::new();
        for (cmd, seq, p) in all {
            // a power cut in one frame's work (an END in the journal) ends the write: nothing after it is taken
            if !self.powered {
                break;
            }
            out.extend(self.answer_frame(cmd, seq, &p));
        }
        out
    }

    fn answer_debug(&mut self, req: &[u8]) -> Vec<u8> {
        let Some((cmd, seq, p)) = parse_request(req) else {
            // fakecps.js line 52: unparsable gives cmd 0 | 0x80, seq 0, status 1
            return frame(0x80, 0, &[1]);
        };
        self.answer_frame(cmd, seq, &p)
    }

    /// CODEPLUG through the fast faults: a frame lost on the line is never taken; a lost answer is taken, not sent.
    fn answer_codeplug(&mut self, cmd: u8, seq: u8, p: &[u8]) -> Vec<u8> {
        let op = p.first().copied();
        let nth = op.map(|o| {
            self.fast_ops[usize::from(o)] += 1;
            (o, self.fast_ops[usize::from(o)])
        });
        let f = &self.cfg.faults;
        if nth.is_some_and(|n| f.drop_fast_frame.contains(&n)) {
            return Vec::new();
        }
        let lose = nth.is_some_and(|n| f.lose_fast_answer.contains(&n));
        let mut p = p.to_vec();
        if let (Some((4, k)), Some((n, addr))) = (nth, f.misaddress_fast_block)
            && k == n
            && p.len() >= 5
        {
            p[1..5].copy_from_slice(&addr.to_le_bytes());
        }
        let r = self.codeplug_cmd(&p);
        if lose || r.is_empty() {
            return Vec::new(); // lost, or the power went
        }
        frame(cmd | 0x80, seq, &r)
    }

    fn answer_frame(&mut self, cmd: u8, seq: u8, p: &[u8]) -> Vec<u8> {
        let p = p.to_vec();
        let ok = |body: &[u8]| {
            let mut v = vec![0];
            v.extend_from_slice(body);
            frame(cmd | 0x80, seq, &v)
        };
        let status = |s: &[u8]| frame(cmd | 0x80, seq, s);
        match cmd {
            0x02 => ok(self.version_text().as_bytes()),
            0x0B => {
                // fakecps.js line 43: 28 bytes of the uid fill; the firmware form is 29 with family at 28
                let mut b = vec![if self.cfg.info_chip_family { 0 } else { 0x11 }; 28];
                for (i, w) in self.cfg.uid.iter().enumerate() {
                    b[6 + 4 * i..10 + 4 * i].copy_from_slice(&w.to_le_bytes());
                }
                if self.cfg.info_chip_family {
                    b.push(1);
                }
                ok(&b)
            }
            0x0C if self.cfg.read_mem => {
                if p.len() != 6 {
                    return status(&[2]);
                }
                let (addr, len) = (le32(&p), usize::from(u16::from_le_bytes([p[4], p[5]])));
                if len == 0 || len > READ_MEM_MAX {
                    return status(&[2]);
                }
                match self.progmem_slice(addr, len) {
                    Some(d) => ok(&[&addr.to_le_bytes()[..], d].concat()),
                    None => status(&[7]),
                }
            }
            0x0F => {
                let Some(st) = &self.cfg.storage else {
                    return status(&[4]); // fakecps.js line 52 (noMap)
                };
                match p.first() {
                    Some(0) => {
                        let mut b = vec![st.region, 0];
                        for (a, s) in [st.settings, st.journal, st.calibration] {
                            b.extend_from_slice(&a.to_le_bytes());
                            b.extend_from_slice(&s.to_le_bytes());
                        }
                        ok(&b)
                    }
                    Some(1) if self.cfg.read_mem && p.len() == 7 => {
                        let (addr, len) =
                            (le32(&p[1..]), usize::from(u16::from_le_bytes([p[5], p[6]])));
                        if len == 0 || len > READ_MEM_MAX {
                            return status(&[2]);
                        }
                        let a = addr as usize;
                        match a.checked_add(len).and_then(|e| self.flash.data.get(a..e)) {
                            Some(d) => ok(&[&addr.to_le_bytes()[..], d].concat()),
                            None => status(&[7]),
                        }
                    }
                    // fakecps.js lines 46-47: CLAIM on a radio that is not foreign
                    Some(2) => status(&[4, 1]),
                    _ => status(&[1]),
                }
            }
            // STUB (debuglink.c:869-870, core/stubentry; stubsim.rs)
            0x1A if self.cfg.stub_entry => {
                let r = self.stub_entry_request(&p);
                frame(cmd | 0x80, seq, &r)
            }
            // stub_entry.h 42-48: built without CONFIG_STUB_ENTRY
            0x1A if self.cfg.firmware_cps => status(&[4]),
            0x09 if self.cfg.firmware_cps => self.get_view(cmd, seq, &p),
            0x1C if self.cfg.firmware_cps => self.answer_codeplug(cmd, seq, &p),
            0x1F if self.cfg.firmware_cps => frame(cmd | 0x80, seq, &self.iddb_cmd(&p)),
            // the live commands (build/current debuglink.c:379-414, :464-612; live.rs)
            0x06 if self.cfg.firmware_cps => {
                let now = self.now_ms();
                let st = self.live().key(now, &p);
                status(&[st])
            }
            0x07 if self.cfg.firmware_cps => {
                let now = self.now_ms();
                let r = self.live().ptt(now, &p);
                status(&r)
            }
            0x0A if self.cfg.firmware_cps => {
                let now = self.now_ms();
                let st = self.live().radio(now, &p);
                status(&[st])
            }
            // fakecps.js line 52: unknown command, status 1
            _ => status(&[1]),
        }
    }

    /// VERSION's text: without the DMR test tone (`set_features`), `features=` without `DMR`.
    fn version_text(&self) -> String {
        let text = self.cfg.version_text.clone();
        let (test_tone, burst) = self
            .live
            .as_ref()
            .map_or((true, true), |l| (l.test_tone, l.tone_burst_built));
        if test_tone && burst {
            return text;
        }
        text.lines()
            .filter(|l| burst || !l.starts_with("tone_burst_max_ms="))
            .map(|l| match l.strip_prefix("features=") {
                Some(f) if !test_tone => {
                    let kept: Vec<&str> = f.split(',').filter(|x| *x != "DMR").collect();
                    format!("features={}\n", kept.join(","))
                }
                _ => format!("{l}\n"),
            })
            .collect()
    }

    /// IDDB (debuglink.c:819-821, :877-878; debuglink_iddb.c `debuglink_cmd_iddb` :14-35): the reply payload, status
    /// first. The reader is dmr_iddb.c, through `dm32_codeplug::iddb` (`decode_in`, `lookup`), which mirrors it.
    ///
    /// Its cache, as the firmware keeps it: `dmr_iddb_count()` (:398-404) reads the header again only when it has not
    /// been checked since the start or `codeplug_serial()` has moved (a CPS session that committed a sector, at its
    /// end: cps_openfw.c:98-106 `codeplug_written`, codeplug.c:576-583). Until then the header's fields are the ones
    /// read then, while the records, index and dictionary are read from the flash at each lookup (:294-352,
    /// :462-493).
    fn iddb_cmd(&mut self, p: &[u8]) -> Vec<u8> {
        const OK: u8 = 0;
        const BAD_ARG: u8 = 2;
        const REFUSED: u8 = 7;
        if self.cfg.programming_locked {
            return vec![REFUSED]; // debuglink.c:818-821 CONFIG_STARTUP_PIN, the lock closed
        }
        if p.len() != 4 {
            return vec![BAD_ARG]; // debuglink_iddb.c:17-20
        }
        let (format, count, text) = self.iddb_reader(le32(p));
        let mut b = vec![OK, format];
        b.extend_from_slice(&count.to_le_bytes());
        b.push(u8::from(text.is_some()));
        b.extend_from_slice(text.unwrap_or_default().as_bytes());
        b
    }

    /// The firmware's reader (`dmr_iddb_format`, `dmr_iddb_count`, `dmr_iddb_lookup`) for `id`, through its header
    /// cache: what the IDDB command answers, and what a received DMR call shows (radio_sm.c `find_name_text`
    /// :1950-1966, which asks `dmr_iddb_lookup` for an ID no contact names). Format 0 and count 0: no database.
    fn iddb_reader(&mut self, id: u32) -> (u8, u32, Option<String>) {
        use dm32_codeplug::iddb::{AREA1, decode_in};
        /// format C's header (dmr_iddb.c:111 `C_HEADER`), which covers format N's 12 (:27).
        const HEADER: usize = 32;
        let serial = self.reloads;
        if self.iddb_header.as_ref().is_none_or(|(s, _)| *s != serial) {
            let h = iddb_read(&self.flash, AREA1, HEADER);
            self.iddb_header = Some((serial, h));
        }
        let header = &self.iddb_header.as_ref().expect("set above").1;
        // `room_end()` (:68-75): the map's openfw_end, cut to the chip
        let end = self
            .cfg
            .flash_map
            .as_ref()
            .map_or(self.flash.size(), |m| m.openfw_end.min(self.flash.size()));
        let flash = &self.flash;
        let read = |img: u32, n: usize| -> Vec<u8> {
            if img == AREA1 && n == HEADER {
                header.clone() // the header as cached; no lookup reads these 32 bytes as one read
            } else {
                iddb_read(flash, img, n)
            }
        };
        let (format, count, text) = match decode_in(read, end) {
            // a header read that failed: no database (:363-366)
            Err(_) => (0, 0, None),
            Ok(d) => (
                d.format().map_or(0, |c| c as u8), // `dmr_iddb_format` (:406-409)
                d.count(),
                d.lookup(id),
            ),
        };
        (format, count, text)
    }

    fn progmem_slice(&self, addr: u32, len: usize) -> Option<&[u8]> {
        let off = addr.checked_sub(PROGMEM_BASE)? as usize;
        self.prog.get(off..off.checked_add(len)?)
    }

    pub(crate) fn answer_read(&mut self, req: &[u8]) -> Vec<u8> {
        const REFUSE: [u8; 1] = [0x2D];
        if req.len() < 8 {
            return REFUSE.to_vec();
        }
        let area = req[1];
        let addr = u32::from_be_bytes([req[2], req[3], req[4], req[5]]);
        let mut len = usize::from(u16::from_be_bytes([req[6], req[7]]));
        if area == 9 && self.cfg.radio_info {
            self.answered_reads += 1;
            return self.area9();
        }
        let phys = match area {
            1 => u64::from(addr),
            2 if self.cfg.area2 => {
                if u64::from(addr) + len as u64 > u64::from(EEPROM_LEN) {
                    return REFUSE.to_vec();
                }
                u64::from(addr) + u64::from(CODEPLUG_BASE)
            }
            _ => return REFUSE.to_vec(),
        };
        if len == 0 || phys + len as u64 > self.flash.data.len() as u64 {
            return REFUSE.to_vec();
        }
        if area == 1
            && self
                .cfg
                .faults
                .refuse_area1_from
                .is_some_and(|from| phys + len as u64 > u64::from(from))
        {
            return REFUSE.to_vec();
        }
        if self.cfg.cps_clip != 0 {
            len = len.min(usize::from(self.cfg.cps_clip));
        }
        let p = phys as usize;
        let mut data = self.flash.data[p..p + len].to_vec();
        if self.cfg.firmware_cps {
            // cps_openfw.c `read_flash` (:246-272): the live VFO over the VFO A record, area 1 and 2 alike
            self.overlay_vfo(phys, &mut data);
        }
        self.answered_reads += 1;
        let mut r = vec![0x52, (len >> 8) as u8, len as u8];
        r.extend_from_slice(&data);
        r
    }

    fn area9(&self) -> Vec<u8> {
        if self.cfg.info_chip_family {
            // Firmware profile: the captured real reply, with the git the radio's VERSION names (so an upstream
            // sim reached over the CPS shim reads as upstream; the fork's is the captured bytes unchanged).
            let mut r = FW_R9.to_vec();
            let git = self
                .cfg
                .version_text
                .lines()
                .find_map(|l| l.strip_prefix("git="))
                .filter(|g| g.len() == 8 && g.is_ascii());
            if let Some(g) = git {
                r[11..19].copy_from_slice(g.as_bytes());
            }
            return r;
        }
        // fakecps.js lines 56-64
        let mut d = [0u8; 46];
        d[0] = 3;
        d[4] = 6;
        d[8..16].copy_from_slice(b"0123abcd");
        d[24..38].copy_from_slice(b"20261101120000");
        d[40] = self.flash.data.len().checked_ilog2().unwrap_or(0) as u8;
        d[41] = 0x40;
        [&[0x52, 0, 46][..], &d].concat()
    }
}

/// GET_VIEW's section names (debuglink_view.c :601-606), `DL_VIEW_COUNT` of them.
const VIEW_NAMES: [&str; 41] = [
    "core",
    "channel",
    "dmr",
    "dmr_call",
    "dmr_stats",
    "hotspot",
    "link",
    "features",
    "dmr_data",
    "storage",
    "dmr_ext",
    "dmr_data_stats",
    "roam",
    "aprs",
    "aprs_set",
    "dmr_ip",
    "net",
    "snmp",
    "usrp",
    "sfr",
    "tasks",
    "crash",
    "watchdog",
    "reset",
    "air",
    "net_svc",
    "net_link",
    "cps",
    "board",
    "audio",
    "t3",
    "t3_svc",
    "t3_roam",
    "voice_cap",
    "t3_msg",
    "t3_ra",
    "p25",
    "p25_trunk",
    "nxdn",
    "ysf",
    "nxdn_trunk",
];

/// The sim is not a serial port: a `WriteGuard` built for tests may drive it.
impl dm32_proto::guard::TestTransport for SimRadio {}

impl Sim {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.io_dead() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "simulated unplug",
            ));
        }
        self.written.push(bytes.to_vec());
        // The flash side (stubsim.rs): once the firmware has handed the line over (to the ENTER delay, the boot ROM,
        // the stub, a start, a power cut), its clock follows real time and it takes the bytes. Catching up first can
        // end in the firmware running again, which then takes them as below.
        if self.fs.clocked() {
            self.follow_real();
        }
        if self.cfg.faults.deaf_cable {
            return Ok(()); // the cable carries nothing to the radio
        }
        if self.fs.clocked() {
            self.flash_write(bytes);
            return Ok(());
        }
        let short;
        let bytes = match self.line_drops_a_byte(bytes) {
            Some(b) => {
                short = b;
                &short[..]
            }
            None => bytes,
        };
        // Real time since the clock was last brought up to it passes on the radio before a debug frame is taken: a
        // host that waited (the guards' 120 ms write gap, a poll interval) waited on the radio too, so the
        // firmware's own timers (the RADIO rate limit, a PTT time-out, a parrot's delay) run as on hardware. Never
        // faster than real time; other writes keep their own clock model.
        let real = Instant::now();
        let since = self.last_sync.replace(real).map(|t| real.duration_since(t));
        if self.cfg.faults.silent || !self.powered {
            return Ok(());
        }
        self.debug_clock =
            self.cfg.firmware_cps && self.cfg.debug_link && bytes.first() == Some(&0xA5);
        if let Some(d) = since.filter(|_| self.debug_clock) {
            self.pass(u64::try_from(d.as_micros()).unwrap_or(u64::MAX));
        }
        if self.cfg.firmware_cps && !self.side_takes(bytes) {
            self.write_firmware(bytes);
            return Ok(());
        }
        if let Some(reply) = self.answer(bytes).filter(|r| !r.is_empty()) {
            self.out
                .extend(self.cfg.faults.noise_before_reply.iter().copied());
            self.out.extend(reply);
        }
        Ok(())
    }

    /// The fault `drop_fast_window_byte`: this write's bytes as they reach the radio, one short, if it is the write
    /// the fault names.
    fn line_drops_a_byte(&mut self, bytes: &[u8]) -> Option<Vec<u8>> {
        let data = bytes.len() > 6 && bytes[..3] == [0xA5, 0x5A, 0x1C] && bytes[6] == 5;
        if !data {
            return None;
        }
        self.fast_data_writes += 1;
        let (n, i) = self.cfg.faults.drop_fast_window_byte?;
        (n == self.fast_data_writes && i < bytes.len()).then(|| {
            let mut b = bytes.to_vec();
            b.remove(i);
            b
        })
    }

    /// The host link's `dispatch` (hostlink.c:326-352) and `side_take` (:259-290) for one write on the firmware
    /// profile: whether the debug link takes it (`true`) or the bytes go to the CPS shim (`dispatch_main` :294-322,
    /// which puts the link in CPS mode). In idle mode a frame start always goes to the debug link. In CPS mode only at
    /// a new request: right after a side frame, or 3 ms (`CPS_GAP_MS`) after the last byte with no CPS request half
    /// taken (`cps_mid_request`, cps_openfw.c :726-729); otherwise an `A5` is data of the shim's request (a UART
    /// delivers a request in pieces). A write is taken whole by one side (the sim's writes are whole frames).
    fn side_takes(&mut self, bytes: &[u8]) -> bool {
        let now = self.now_ms();
        let mid = self.hl_cps && self.eng.mid_request();
        let new_request =
            self.hl_side_ended || (now.wrapping_sub(self.hl_last_byte_ms) >= CPS_GAP_MS && !mid);
        self.hl_last_byte_ms = now;
        let side =
            self.cfg.debug_link && bytes.first() == Some(&0xA5) && (!self.hl_cps || new_request);
        if side {
            self.hl_side_ended = true;
        } else {
            self.hl_side_ended = false;
            self.hl_last_main_ms = now;
            self.hl_cps = true;
        }
        side
    }

    /// The firmware's `hal_millis`.
    pub(crate) fn now_ms(&self) -> u32 {
        (self.clock_us / 1000) as u32
    }

    /// Let `us` of virtual time pass and tick the shim; what the tick answers goes out.
    pub(crate) fn pass(&mut self, us: u64) {
        self.clock_us = self.clock_us.saturating_add(us);
        if self.fs.clocked() {
            // no firmware loop runs (the ENTER delay, the boot ROM, the stub, a start): only the flash side's steps
            self.flash_tick();
            return;
        }
        self.fast_tick(); // the host link loop ticks both (hostlink.c:563)
        // hostlink.c:598-604: CPS mode ends 10 s after the last CPS byte (debug link traffic doesn't hold it)
        if self.hl_cps && self.now_ms().wrapping_sub(self.hl_last_main_ms) > HOSTLINK_CPS_IDLE_MS {
            self.hl_cps = false;
        }
        self.reply.clear();
        self.cps_feed(&[]);
        let reply = std::mem::take(&mut self.reply);
        self.out.extend(reply);
    }

    /// On the debug link's real-time clock, the real time since the last sync passes on the radio now: the host may
    /// have idled (a poll interval, a PTT hold) before this read, the drain each request starts with. Never ahead of
    /// real time: only time that really passed since the clock was last brought up to it.
    fn catch_up(&mut self) {
        if !self.debug_clock && !self.fs.clocked() {
            return;
        }
        let real = Instant::now();
        if let Some(t) = self.last_sync.replace(real) {
            self.pass(u64::try_from(real.duration_since(t).as_micros()).unwrap_or(u64::MAX));
        }
    }

    /// Whether an empty read waits (and so lets time pass on the radio).
    fn read_waits(&self) -> bool {
        self.out.is_empty() && ((self.cfg.firmware_cps && self.powered) || self.fs.clocked())
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.out.is_empty() && self.io_dead() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "simulated unplug",
            ));
        }
        let n = buf.len().min(self.out.len());
        for slot in buf.iter_mut().take(n) {
            *slot = self.out.pop_front().expect("n <= len");
        }
        self.greeting_read(n);
        Ok(n)
    }

    /// GET_VIEW (debuglink.c `cmd_get_view` :432-452): status, `hal_millis` (the virtual clock), the next section,
    /// then the section's text. Only the sections the sim models: `storage` (9) and `cps` (27); others are an empty
    /// section with their name.
    fn get_view(&mut self, cmd: u8, seq: u8, p: &[u8]) -> Vec<u8> {
        const COUNT: u8 = VIEW_NAMES.len() as u8; // DL_VIEW_COUNT (debuglink.h :20-63)
        const STORAGE: u8 = 9;
        const CPS: u8 = 27;
        let section = p.first().copied().unwrap_or(0);
        if section >= COUNT {
            return frame(cmd | 0x80, seq, &[2]); // DL_ST_BAD_ARG
        }
        // debuglink_view.c :601-606 the names, :618 the first line of every section
        let mut t = format!("section={}\n", VIEW_NAMES[usize::from(section)]);
        let now = self.now_ms();
        if let Some(body) = self.live().render(section, now) {
            t.push_str(&body);
        }
        match section {
            STORAGE => {
                // debuglink_view.c :462-529, in its order. The settings keys the sim does not model carry a fresh
                // radio's plausible values (marked below); the storage and cps counters are the model's.
                let st = &self.storage;
                t.push_str(
                    "settings.load=loaded\nsettings.dirty=0\nsettings.seq=1\n\
                     settings.saves=0\nsettings.erases=0\nsettings.failures=0\n\
                     settings.sector=0\nsettings.slot=0\nsettings.skipped=0\n\
                     settings.auto_lock_s=0\nsettings.long_press_ms=800\nsettings.repeat_ms=150\nsettings.mic_gain=0\n\
                     settings.theme=0\nsettings.ui_flags=0\nsettings.updown_home=0\nsettings.low_batt_pct=10\n\
                     settings.auto_off_min=0\nsettings.privacy_type=0\nsettings.privacy_active=0\n\
                     settings.audio_flags=0\nsettings.lang=en\n\
                     settings.ref_trim=0\nsettings.zone_scan_dwell_25ms=0\nref_trim=-\n\
                     storage.job_busy=0\n",
                );
                let rg = self.region();
                t.push_str(&format!(
                    "storage.sector_writes={}\nstorage.sector_skips={}\n",
                    st.sector_writes, st.sector_skips
                ));
                t.push_str(&format!(
                    "storage.replays={}\nstorage.errors={}\n",
                    st.replays, st.errors
                ));
                let journal = match rg {
                    crate::journal::Region::Foreign => "foreign",
                    crate::journal::Region::Ours => "ok",
                    crate::journal::Region::None => "none",
                };
                t.push_str(&format!(
                    "storage.region={}\nstorage.journal={}\n",
                    rg.key(),
                    journal
                ));
                t.push_str(&format!(
                    "storage.foreign_slots=0\nstorage.foreign_refusals={}\nstorage.claim_pending=0\n",
                    st.foreign_refusals
                ));
                t.push_str(&format!(
                    "codeplug.source=open-firmware\ncodeplug.serial={}\n",
                    self.reloads
                ));
                t.push_str(&format!(
                    "codeplug.foreign={}\ncodeplug.accepted=0\ncodeplug.evidence=0,0\n",
                    u8::from(self.cfg.codeplug_foreign)
                ));
                t.push_str("zone.edits=0\nzone.edit_last=0\n");
            }
            CPS => {
                // debuglink_view.c :535-550
                let c = &self.eng.stats;
                let ee = self.cfg.flash_map.as_ref().map_or(0, |m| m.openfw_eeprom);
                t.push_str(&format!("cps.built=1\ncps.openfw_eeprom=0x{ee:x}\n"));
                t.push_str(&format!(
                    "cps.requests={}\ncps.reads={}\ncps.commits={}\n",
                    c.requests, c.reads, c.commits
                ));
                t.push_str(&format!(
                    "cps.refused={}\ncps.overflows={}\ncps.last=0x{:02x}\n",
                    c.refused, c.overflows, c.last
                ));
                t.push_str(&format!(
                    "cps.session={}\ncps.pending={}\ncps.junk={}\n",
                    u8::from(c.session),
                    u8::from(c.pending),
                    c.junk
                ));
                t.push_str(&format!("cps.reboots_ignored={}\n", c.reboots_ignored));
                if self.cfg.cps_fast {
                    // debuglink_view.c :551-557 (CONFIG_CPS_FAST)
                    let f = self.fast_stats();
                    t.push_str(&format!(
                        "cpsf.state={}\ncpsf.read={}\ncpsf.written={}\ncpsf.commits={}\ncpsf.refused={}\n",
                        f.state, f.blocks_read, f.blocks_written, f.commits, f.refused
                    ));
                }
            }
            _ => {} // sections the sim does not model: the name line only
        }
        // debuglink.c:432-450 cmd_get_view: a section that outgrows the reply (VERSION `reply_max=1024`, less the 6-byte head
        // and 16 kept for the mark) loses its last lines and ends with `truncated=1`
        const TEXT_MAX: usize = 1024 - 6 - 16;
        if t.len() > TEXT_MAX {
            let cut = t[..TEXT_MAX].rfind('\n').map_or(0, |i| i + 1);
            t.truncate(cut);
            t.push_str("truncated=1\n");
        }
        let mut b = vec![0];
        b.extend_from_slice(&self.now_ms().to_le_bytes());
        b.push(if section + 1 < COUNT {
            section + 1
        } else {
            0xFF
        });
        b.extend_from_slice(t.as_bytes());
        frame(cmd | 0x80, seq, &b)
    }
}

impl Transport for SimRadio {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        lock(&self.sim).write_all(bytes)
    }

    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        // On the flash side the radio's clock follows real time at every call, a read that does not wait included
        // (what the boot ROM's window and the ENTER delay are measured against)
        {
            let mut s = lock(&self.sim);
            if s.fs.clocked() {
                s.follow_real();
            }
        }
        // Nothing to read: the host waits, and that quiet passes on the radio too (toward the 3 ms gap, the 50 ms
        // stall and the 10 s session). Really slept, at most 5 ms a call, and counted as exactly the time slept, so
        // a caller looping against a real deadline never runs the radio's clock ahead of real time.
        if !timeout.is_zero() && lock(&self.sim).read_waits() {
            lock(&self.sim).catch_up();
            let t0 = Instant::now();
            std::thread::sleep(timeout.min(READ_WAIT_MAX));
            let us = u64::try_from(t0.elapsed().as_micros()).unwrap_or(u64::MAX);
            let mut s = lock(&self.sim);
            s.pass(us);
            s.last_sync = Some(Instant::now());
        }
        lock(&self.sim).read(buf)
    }
}

/// What a test can see and do to the radio.
impl SimHandle {
    fn sim(&self) -> MutexGuard<'_, Sim> {
        lock(&self.sim)
    }

    /// Another port onto the same radio: a cable plugged in again. The radio (its flash, its line) is the one this
    /// handle sees, so a radio kept for a program's life can be opened by one command after another, each owning its
    /// port. Only one should talk to the radio at a time, as only one program can hold a real cable.
    pub fn radio(&self) -> SimRadio {
        SimRadio {
            sim: Arc::clone(&self.sim),
        }
    }

    /// The whole 16 MiB data flash.
    pub fn flash(&self) -> Vec<u8> {
        self.sim().flash.data.clone()
    }

    /// The codeplug image as stored (physical 0x700000, `CODEPLUG_SPAN` 0x120000 bytes), no VFO overlay.
    pub fn image(&self) -> Vec<u8> {
        let base = CODEPLUG_BASE as usize;
        self.sim().flash.data[base..base + 0x12_0000].to_vec()
    }

    /// `cps.commits` (RAM: from zero at each boot).
    pub fn commits(&self) -> u32 {
        self.sim().eng.stats.commits
    }

    /// The fast protocol's counters and state (`cps_fast_get_stats`; RAM: from zero at each boot).
    pub fn fast_stats(&self) -> FastStats {
        self.sim().fast_stats()
    }

    /// CODEPLUG requests with op byte `op` that reached the line, over the sim's life (dropped frames included).
    pub fn fast_requests(&self, op: u8) -> u32 {
        self.sim().fast_ops[usize::from(op)]
    }

    /// `storage.sector_skips` (RAM: from zero at each boot).
    pub fn sector_skips(&self) -> u32 {
        self.sim().storage.sector_skips
    }

    pub fn cps_stats(&self) -> CpsStats {
        self.sim().eng.stats.clone()
    }

    pub fn storage_stats(&self) -> StorageStats {
        self.sim().storage.clone()
    }

    /// Every reboot `C 6` asked for after a `C 0` (`true`: save first), over the sim's life.
    pub fn reboots(&self) -> Vec<bool> {
        self.sim().reboots.clone()
    }

    /// A DMR call from `id` heard now: the database's format letter (0: no database), its record count and the text
    /// the radio shows for `id`, read through the reader's header cache exactly as the IDDB command's answer is
    /// (radio_sm.c :1966 `dmr_iddb_lookup`). Sends nothing and changes nothing but that cache, as on the radio.
    pub fn heard(&self, id: u32) -> (u8, u32, Option<String>) {
        self.sim().iddb_reader(id)
    }

    /// Codeplug reloads: a session end (`C 5` or the timeout) after a commit, over the sim's life.
    pub fn reloads(&self) -> u32 {
        self.sim().reloads
    }

    /// VFO A records that gave the VFO its settings (`cps_openfw_vfo_written`).
    pub fn vfo_settings_writes(&self) -> u32 {
        self.sim().vfo_settings_writes
    }

    /// Settings-area commits acknowledged and left as stored (the keep rule).
    pub fn kv_kept(&self) -> u32 {
        self.sim().kv_kept
    }

    /// Bytes an `X 2` merged from past the 2048-byte request buffer (the X 2 underflow bug; read as 0 here).
    pub fn x2_overread(&self) -> u32 {
        self.sim().x2_overread
    }

    /// The live VFO record.
    pub fn live_vfo(&self) -> Option<Vec<u8>> {
        self.sim().vfo_record()
    }

    /// Every request the shim handled, as it assembled it from the stream, over the sim's life.
    pub fn log(&self) -> Vec<Vec<u8>> {
        self.sim().log.clone()
    }

    /// Every `write_all`, as written.
    pub fn written(&self) -> Vec<Vec<u8>> {
        self.sim().written.clone()
    }

    /// How many handled requests start with `X`.
    pub fn x_requests(&self) -> usize {
        self.sim()
            .log
            .iter()
            .filter(|r| r.first() == Some(&b'X'))
            .count()
    }

    /// The pending sector's physical address.
    pub fn pending(&self) -> Option<u32> {
        self.sim().eng.pending()
    }

    pub fn powered(&self) -> bool {
        self.sim().powered
    }

    /// The virtual clock (`hal_millis`).
    pub fn now_ms(&self) -> u32 {
        self.sim().now_ms()
    }

    /// The radio's working time the sim models, in milliseconds over the sim's life: what the fast protocol's SUMS
    /// and block writes cost on the radio (fast.rs, calibrated from the stage5c real-radio run). The virtual clock
    /// moves by it too; nothing is slept.
    pub fn radio_ms(&self) -> u32 {
        (self.sim().radio_us / 1000) as u32
    }

    /// Let `ms` of virtual time pass, then tick the shim (`cps_feed(NULL, 0, now)`).
    pub fn advance(&self, ms: u32) {
        // what a tick answers (a request taken at the gap or the stall, an overflow's '-') goes out as it is
        self.sim().pass(u64::from(ms) * 1000);
    }

    /// Bytes arriving from the line, as a `write_all` would deliver them.
    pub fn feed(&self, bytes: &[u8]) -> io::Result<()> {
        self.sim().write_all(bytes)
    }

    /// Power on after a cut, or reset: replay the journal, start the shim afresh.
    pub fn boot(&self) {
        let mut s = self.sim();
        s.fs.reset_to_firmware();
        s.boot();
    }

    /// Arm (or with `None`, disarm) a power cut.
    pub fn power_cut_at(&self, cut: Option<PowerCut>) {
        self.sim().cfg.faults.power_cut = cut;
    }

    /// Replace the faults.
    pub fn set_faults(&self, f: Faults) {
        self.sim().cfg.faults = f;
    }

    /// Change the config's knobs after construction (the flash itself is not taken from it).
    pub fn configure(&self, f: impl FnOnce(&mut SimConfig)) {
        f(&mut self.sim().cfg);
    }

    /// The user tunes the live VFO on the keypad: the settings the VFO A overlay is built from change, the flash does
    /// not.
    pub fn tune_vfo(&self, v: VfoSettings) {
        self.sim().vfo = v;
    }

    // ---- the live side (live.rs) ----

    /// The TX fence as the radio holds it, its frequency list included (the view shows only the count).
    pub fn fence(&self) -> Fence {
        self.sim().live().fence()
    }

    /// The PTT held: the PTT slot, or an injected hold of the PTT key.
    pub fn ptt_down(&self) -> bool {
        let mut s = self.sim();
        let now = s.now_ms();
        s.live().ptt_down(now)
    }

    /// Every keying of the transmitter over the sim's life, restarts included: frequency and time on air.
    pub fn tx_log(&self) -> Vec<TxEvent> {
        let mut s = self.sim();
        let now = s.now_ms();
        s.live().tx_log(now)
    }

    /// The radio's transmit tone settings (talk permits, end tones, the roger beep): what delays key-up or keeps the
    /// transmitter on after PTT is let go. Defaults: the firmware's.
    pub fn set_tx_tones(&self, t: TxTones) {
        self.sim().live().tones = t;
    }

    /// `txlim.refused`: keyings the fence refused since the last start.
    pub fn refused_tx(&self) -> u32 {
        self.sim().live().refused()
    }

    /// The current channel's number (0: none).
    pub fn channel(&self) -> u16 {
        self.sim().live().channel()
    }

    /// The current zone's index.
    pub fn zone(&self) -> u16 {
        self.sim().live().zone()
    }

    /// `ui.screen`.
    pub fn screen(&self) -> String {
        self.sim().live().screen()
    }

    /// Put the UI on another screen (a menu the user opened).
    pub fn set_screen(&self, s: &str) {
        self.sim().live().set_screen(s);
    }

    /// The radio restarts: uptime from 0, the fence off, RAM state cleared.
    pub fn restart(&self) {
        self.sim().restart();
    }

    pub fn set_parrot(&self, p: Parrot) {
        self.sim().live().set_parrot(p);
    }

    /// Another station calls on the current channel from now for `ms`: private when `dst` is the radio's own ID,
    /// a group call otherwise.
    pub fn inject_call(&self, src: u32, dst: u32, ms: u32) {
        let mut s = self.sim();
        let now = s.now_ms();
        s.live().inject_call(now, src, dst, ms);
    }

    /// Another station's PRIVATE call to `dst` (any ID, ours or not) on the current channel from now for `ms`.
    pub fn inject_private_call(&self, src: u32, dst: u32, ms: u32) {
        let mut s = self.sim();
        let now = s.now_ms();
        s.live().inject(now, src, dst, false, ms);
    }

    /// The fence set from outside this host's requests (another program on the debug link, a firmware bug): test
    /// setup for a fence that refuses a keying the host thinks is let through.
    pub fn set_fence(&self, f: Fence) {
        self.sim().live().fence = f;
    }

    /// The power level (0 the lowest) changed from outside this host's requests (by hand at the radio): test setup.
    pub fn set_power(&self, level: u8) {
        self.sim().live().power = level;
    }

    /// The user puts the radio on its VFO at the radio (`Some`), or back on the channel (`None`): test setup. The
    /// views show the VFO in place of the channel, and PTT keys on its TX frequency, through the fence.
    pub fn set_live_vfo(&self, v: Option<crate::live::LiveVfo>) {
        self.sim().live().set_vfo(v);
    }

    /// The current channel's colour code and time slot changed (by hand at the radio): test setup.
    pub fn set_cc_ts(&self, cc: u8, ts: u8) {
        self.sim().live().set_cc_ts(cc, ts);
    }

    /// `cfg.listen.hear_all` (dmr_call.c:597): private calls to other IDs are played, and go to `last.*`.
    pub fn set_hear_all(&self, on: bool) {
        self.sim().live().hear_all = on;
    }

    /// The radio's own pending traffic and TX timers.
    pub fn set_pending(&self, p: Pending) {
        let mut s = self.sim();
        let now = s.now_ms();
        s.live().set_pending(now, p);
    }

    /// The build: the DMR test tone (VERSION `features=` with `DMR`, RADIO op 33) and voice capture (`vcap.built`,
    /// RADIO op 41).
    pub fn set_features(&self, test_tone: bool, voice_capture: bool) {
        let mut s = self.sim();
        let l = s.live();
        l.test_tone = test_tone;
        l.modes[1] = test_tone;
        l.voice_capture = voice_capture;
    }

    /// Test hook: the build has the 1750 Hz tone burst (default). Off: VERSION drops `tone_burst_max_ms=` and RADIO op
    /// 23 answers UNAVAILABLE.
    pub fn set_tone_burst_built(&self, on: bool) {
        self.sim().live().tone_burst_built = on;
    }

    /// Test hook: RADIO op 23 on (`on`) and / or off (`off`) answers UNAVAILABLE while VERSION still carries
    /// `tone_burst_max_ms`; both default false. Lets a host see a burst fail mid-key, or its off fail.
    pub fn set_tone_burst_refuse(&self, on: bool, off: bool) {
        let mut s = self.sim();
        let l = s.live();
        l.burst_refuse_on = on;
        l.burst_refuse_off = off;
    }

    /// Test hook: RADIO op 7 steps up (a positive step) answer UNAVAILABLE and change nothing; steps down still go.
    /// Default false. Lets a host see a power level it cannot step back up.
    pub fn set_power_step_refused(&self, on: bool) {
        self.sim().live().power_up_refuse = on;
    }

    /// Test hook: the features view says `scan.built=0` (dual watch is reported regardless, as the firmware does).
    pub fn set_scan_unbuilt(&self, on: bool) {
        self.sim().live().scan_unbuilt = on;
    }

    /// Deny beeps the radio gave (a refused keying, a refused tone burst).
    pub fn deny_beeps(&self) -> u32 {
        self.sim().live().deny_beeps
    }

    // ---- the flash side (stubsim.rs) ----

    /// The whole 1 MiB program flash as it is now.
    pub fn program_flash(&self) -> Vec<u8> {
        self.sim().prog.clone()
    }

    /// Erases or programs that reached the bootloader (below 0x0300C000). Each one panics the sim as it happens (as
    /// `fakec7000.js` throws), so a run that gets to look at this sees 0.
    pub fn writes_below_app(&self) -> u32 {
        self.sim().fs.writes_below_app
    }

    /// Every stub request the stub took, over the sim's life.
    pub fn stub_frames(&self) -> Vec<StubFrame> {
        self.sim().fs.frames.clone()
    }

    /// Stub reply frames sent so far (what `Faults::flip` counts).
    pub fn stub_replies(&self) -> u32 {
        self.sim().fs.replies
    }

    /// Cut the power during a WRITE request: `k` more WRITEs go through from now, the one after is cut (see
    /// stubsim.rs for what its sector is left holding). Counts WRITE requests (op 0x0E), retries included, not
    /// sectors. Fires once.
    pub fn arm_power_cut_after_writes(&self, k: usize) {
        let mut s = self.sim();
        s.fs.cut_at = Some(s.fs.writes + k);
    }

    /// A power cut is armed and has not fired.
    pub fn power_cut_armed(&self) -> bool {
        self.sim().fs.cut_at.is_some()
    }

    /// Counting WRITE requests from now: those from `after` for `count` leave a bit wrong (`fakec7000.js`
    /// `badWrite`).
    pub fn arm_bad_writes(&self, b: crate::stubsim::BadWrite) {
        let mut s = self.sim();
        let from = s.fs.writes + b.after;
        s.fs.bad = Some((from, from + b.count));
    }

    /// Erases and programs the stub made on the data flash (WRITE counts one), over the sim's life. The flasher only
    /// reads it: this stays 0.
    pub fn data_flash_writes(&self) -> u32 {
        self.sim().fs.data_writes
    }

    /// The faults as set now.
    pub fn faults(&self) -> Faults {
        self.sim().cfg.faults.clone()
    }

    /// What the radio is doing on the line.
    pub fn line(&self) -> Line {
        self.sim().fs.line
    }

    /// The codec parked by a STUB request since the firmware started (`hrc_vocoder_park`): DMR voice needs a restart.
    pub fn codec_parked(&self) -> bool {
        self.sim().fs.codec_parked
    }

    /// The radio transmitting as `stub_entry.c` `on_air` sees it besides the radio core (a hotspot burst, say).
    pub fn set_on_air(&self, on: bool) {
        self.sim().fs.on_air = on;
    }

    /// `settings_flush` calls made before a jump to the stub.
    pub fn settings_flushes(&self) -> u32 {
        self.sim().fs.settings_flushes
    }

    /// Switch the radio off and on again with the cable in: the boot ROM's window, then what the program flash starts
    /// (stubsim.rs). Ends a power cut, a stub, a silent link after a reset.
    pub fn power_cycle(&self) {
        self.sim().power_cycle();
    }

    /// Write bytes straight into the flash (test setup).
    pub fn poke(&self, addr: u32, bytes: &[u8]) {
        let a = addr as usize;
        self.sim().flash.data[a..a + bytes.len()].copy_from_slice(bytes);
    }
}
