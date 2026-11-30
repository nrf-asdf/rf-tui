//! The simulated radio. One `write_all` is one complete request (as in the JS
//! fake's `stream().write`); the reply is queued for later reads.

use std::collections::VecDeque;
use std::io;
use std::time::Duration;

use dm32_proto::crc::crc16_ccitt_false;
use dm32_proto::transport::Transport;

use crate::image::synthetic_image;

const SPI_LEN: usize = 0x100_0000;
const PROGMEM_LEN: usize = 0x10_0000;
const PROGMEM_BASE: u32 = 0x0300_0000;
const CODEPLUG_BASE: u32 = 0x70_0000;
const EEPROM_LEN: u32 = 0x1_0000;
const VFO_ADDR: u32 = 0x7590;
const READ_MEM_MAX: usize = 1000;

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
}

#[derive(Debug, Clone)]
pub struct SimConfig {
    /// The VERSION text after the status byte.
    pub version_text: String,
    /// Answer debug-link frames. `false` is a radio reached only through the CPS shim: a debug frame is refused
    /// with `-` like any other unknown first byte, so identify finds no VERSION and falls back to `R 9`.
    pub debug_link: bool,
    pub uid: [u32; 3],
    /// `true`: the 30-byte INFO_CHIP with the family byte; `false`: the JS fake's 28-byte form.
    pub info_chip_family: bool,
    /// 16 MiB data flash.
    pub spi: Vec<u8>,
    /// 1 MiB program memory, served by READ_MEM at `0x03000000`.
    pub progmem: Vec<u8>,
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
    /// Bytes overlaid on EEPROM `0x7590` (the live VFO block).
    pub vfo_overlay: Option<Vec<u8>>,
    pub faults: Faults,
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
            progmem: vec![0xFF; PROGMEM_LEN],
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
            vfo_overlay: None,
            faults: Faults::default(),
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
        c.vfo_overlay = Some(synthetic_image(56, 0x00C0_FFEE));
        c
    }
}

impl Default for SimConfig {
    fn default() -> Self {
        Self::jsfake_dm32()
    }
}

pub struct SimRadio {
    cfg: SimConfig,
    written: Vec<Vec<u8>>,
    out: VecDeque<u8>,
    answered_reads: u32,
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

/// Parse the first frame of a request: (cmd, seq, payload). Mirrors `parseFrames(req)[0]`.
fn parse_request(b: &[u8]) -> Option<(u8, u8, Vec<u8>)> {
    let mut i = 0;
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
        return Some((b[i + 2], b[i + 3], b[i + 6..end - 2].to_vec()));
    }
    None
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

impl SimRadio {
    pub fn new(cfg: SimConfig) -> Self {
        Self {
            cfg,
            written: Vec::new(),
            out: VecDeque::new(),
            answered_reads: 0,
        }
    }

    /// Every request written so far, one entry per `write_all`.
    pub fn written(&self) -> &[Vec<u8>] {
        &self.written
    }

    fn io_dead(&self) -> bool {
        self.cfg
            .faults
            .io_error_after_reads
            .is_some_and(|n| self.answered_reads >= n)
    }

    fn answer(&mut self, req: &[u8]) -> Option<Vec<u8>> {
        match req.first() {
            Some(0xA5) if self.cfg.debug_link => Some(self.answer_debug(req)),
            Some(0x52) => Some(self.answer_read(req)),
            // fakecps.js line 102: any other first byte (X, C, P of PSEARCH, ...) is refused with '-'.
            // `X` writes are not modelled: the JS fake is stateful there, the sim just refuses.
            Some(_) | None => Some(vec![0x2D]),
        }
    }

    fn answer_debug(&self, req: &[u8]) -> Vec<u8> {
        let Some((cmd, seq, p)) = parse_request(req) else {
            // fakecps.js line 52: unparsable gives cmd 0 | 0x80, seq 0, status 1
            return frame(0x80, 0, &[1]);
        };
        let ok = |body: &[u8]| {
            let mut v = vec![0];
            v.extend_from_slice(body);
            frame(cmd | 0x80, seq, &v)
        };
        let status = |s: &[u8]| frame(cmd | 0x80, seq, s);
        match cmd {
            0x02 => ok(self.cfg.version_text.as_bytes()),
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
                        match a.checked_add(len).and_then(|e| self.cfg.spi.get(a..e)) {
                            Some(d) => ok(&[&addr.to_le_bytes()[..], d].concat()),
                            None => status(&[7]),
                        }
                    }
                    // fakecps.js lines 46-47: CLAIM on a radio that is not foreign
                    Some(2) => status(&[4, 1]),
                    _ => status(&[1]),
                }
            }
            // fakecps.js line 52: unknown command, status 1
            _ => status(&[1]),
        }
    }

    fn progmem_slice(&self, addr: u32, len: usize) -> Option<&[u8]> {
        let off = addr.checked_sub(PROGMEM_BASE)? as usize;
        self.cfg.progmem.get(off..off.checked_add(len)?)
    }

    fn answer_read(&mut self, req: &[u8]) -> Vec<u8> {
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
        if len == 0 || phys + len as u64 > self.cfg.spi.len() as u64 {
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
        let mut data = self.cfg.spi[p..p + len].to_vec();
        if let Some(ov) = &self.cfg.vfo_overlay {
            let ov_start = u64::from(CODEPLUG_BASE + VFO_ADDR);
            let ov_end = ov_start + ov.len() as u64;
            let (lo, hi) = (phys.max(ov_start), (phys + len as u64).min(ov_end));
            for a in lo..hi {
                data[(a - phys) as usize] = ov[(a - ov_start) as usize];
            }
        }
        self.answered_reads += 1;
        let mut r = vec![0x52, (len >> 8) as u8, len as u8];
        r.extend_from_slice(&data);
        r
    }

    fn area9(&self) -> Vec<u8> {
        if self.cfg.info_chip_family {
            // Firmware profile: the captured real reply.
            return FW_R9.to_vec();
        }
        // fakecps.js lines 56-64
        let mut d = [0u8; 46];
        d[0] = 3;
        d[4] = 6;
        d[8..16].copy_from_slice(b"0123abcd");
        d[24..38].copy_from_slice(b"20261101120000");
        d[40] = self.cfg.spi.len().checked_ilog2().unwrap_or(0) as u8;
        d[41] = 0x40;
        [&[0x52, 0, 46][..], &d].concat()
    }
}

/// The sim is not a serial port: a `WriteGuard` built for tests may drive it.
impl dm32_proto::guard::TestTransport for SimRadio {}

impl Transport for SimRadio {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.io_dead() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "simulated unplug",
            ));
        }
        self.written.push(bytes.to_vec());
        if self.cfg.faults.silent {
            return Ok(());
        }
        if let Some(reply) = self.answer(bytes) {
            self.out
                .extend(self.cfg.faults.noise_before_reply.iter().copied());
            self.out.extend(reply);
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8], _timeout: Duration) -> io::Result<usize> {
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
        Ok(n)
    }
}
