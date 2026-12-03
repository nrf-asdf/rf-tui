//! A scripted radio for the stub-link and hand-off tests: RadioFoundry's debug link with `DL_STUB` (the rules of
//! `core/stubentry/stub_load.c` and `stub_entry.c`), the boot ROM's load (`stub.js`, `hardware-dm32.md` 13.3) and the
//! universal stub's ops (`fakec7000.js`), with the faults these tests need. It answers synchronously, as each
//! request is written. The full simulator is `dm32-sim`'s (stage 6 Task 4); this is only enough to drive the link.
#![allow(dead_code)]

use dm32_flash::handoff::{ROM_ACK, ROM_HELLO, ROM_NAK, ROM_REPLY, STUB_MAGIC};
use dm32_flash::stub::{self, SECTOR, Timing, frame, sum8};
use dm32_proto::crc::crc16_ccitt_false;
use dm32_proto::debuglink::Decoder;
use dm32_proto::lz4::{crc32, lz4_encode_block};
use dm32_proto::transport::Transport;
use std::collections::VecDeque;
use std::io;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// RadioFoundry running: the debug link.
    Firmware,
    /// The boot ROM, before and during the load.
    Rom,
    /// The stub running.
    Stub,
    /// Nothing answers.
    Off,
}

#[derive(Debug, Default)]
pub struct Faults {
    /// Indexes (over every stub reply frame sent, from 0) of frames whose body is damaged on the wire.
    pub flip: Vec<usize>,
    /// (op, n): the next n requests with that op are answered BADSUM.
    pub badsum: (u8, usize),
    /// (op, n): the next n requests with that op are not answered.
    pub drop: (u8, usize),
    /// (op, status): that op is answered with that status.
    pub status: Option<(u8, u8)>,
    /// Sector offsets a READ record or SUMS entry is taken from the next sector instead (once each).
    pub misplace: Vec<u32>,
    /// The flash chips answer JEDEC with all ones.
    pub jedec_silent: bool,
    /// The stub ignores CONFIG (its HELLO keeps board 0).
    pub ignore_config: bool,
    /// CONFIGs taken before the stub starts ignoring them (None: all).
    pub configs_taken: Option<usize>,
    /// (STUB op, n): the next n STUB requests with that op are carried out but their reply is lost.
    pub dl_lost: (u8, usize),
    /// (STUB op, n): the next n STUB requests with that op are carried out and their reply damaged on the wire
    /// (a payload byte flipped, so its CRC-16 fails).
    pub dl_damaged: (u8, usize),
    /// The boot ROM NAKs this many block frames first.
    pub rom_nak: usize,
    /// (STUB op, reply payload): that STUB request is answered with this payload (status first), e.g. INFO refused
    /// for a startup PIN not entered, or ENTER refused for the watchdog reason.
    pub dl_reply: Option<(u8, Vec<u8>)>,
    /// The cable echoes what is written while the boot ROM loads (the case `romAck` allows for; the stub link, like
    /// `stub.js` `request`, has no echo handling).
    pub echo: bool,
}

pub struct Fake {
    pub mode: Mode,
    inb: Vec<u8>,
    out: VecDeque<u8>,
    dec: Decoder,
    t0: Instant,
    // the firmware
    pub board: String,
    pub stub_entry: bool,
    pub transmitting: bool,
    /// ENTER is accepted but the jump is dropped (PTT went down in the 100 ms after the reply).
    pub ptt_down: bool,
    pub info_chunk: u16,
    pub span: (u32, u32),
    region: Vec<u8>,
    armed: bool,
    total: u32,
    crc: u32,
    entry: u32,
    received: u32,
    /// Every debug-link frame written, whole.
    pub dl_frames: Vec<Vec<u8>>,
    /// The (op, payload) of every STUB request taken.
    pub stub_ops: Vec<(u8, Vec<u8>)>,
    // the boot ROM
    rom_answered: bool,
    pub rom_frames: Vec<Vec<u8>>,
    pub rom_loaded: Vec<(u32, Vec<u8>)>,
    greet: bool,
    // the stub
    pub version: u8,
    pub cfg: (u8, u8),
    pub configs: Vec<Vec<u8>>,
    pub prog: Vec<u8>,
    pub data: Vec<u8>,
    /// Every stub request taken: (op, payload).
    pub requests: Vec<(u8, Vec<u8>)>,
    pub faults: Faults,
    replies: usize,
    pub flash_writes: usize,
    pub pokes: Vec<(u32, Vec<u8>)>,
    pub reset: bool,
}

/// A synthetic program flash: a bootloader-like start, an application pattern, blank tail.
pub fn synthetic_prog() -> Vec<u8> {
    let mut p = vec![0xFFu8; 0x10_0000];
    for (i, b) in p.iter_mut().enumerate().take(0x40000) {
        *b = ((i * 7) ^ (i >> 9)) as u8;
    }
    // a run that compresses well
    p[0x20000..0x21000].fill(0x55);
    p
}

impl Fake {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            inb: Vec::new(),
            out: VecDeque::new(),
            dec: Decoder::new(),
            t0: Instant::now(),
            board: "DM-32UV".into(),
            stub_entry: true,
            transmitting: false,
            ptt_down: false,
            info_chunk: 59,
            span: (0x44000, 0x14000),
            region: Vec::new(),
            armed: false,
            total: 0,
            crc: 0,
            entry: 0,
            received: 0,
            dl_frames: Vec::new(),
            stub_ops: Vec::new(),
            rom_answered: false,
            rom_frames: Vec::new(),
            rom_loaded: Vec::new(),
            greet: false,
            version: 7,
            cfg: (0, 0),
            configs: Vec::new(),
            prog: synthetic_prog(),
            data: {
                let mut d = vec![0xFFu8; 0x100_0000];
                d[0x1000..0x2000].fill(0x22);
                d
            },
            requests: Vec::new(),
            faults: Faults::default(),
            replies: 0,
            flash_writes: 0,
            pokes: Vec::new(),
            reset: false,
        }
    }

    /// RadioFoundry running on a DM-32 with stub entry.
    pub fn firmware() -> Self {
        Self::new(Mode::Firmware)
    }

    /// A stub already running, not yet configured.
    pub fn stub() -> Self {
        Self::new(Mode::Stub)
    }

    /// A stub already running and configured for the DM-32 (board 1).
    pub fn configured_stub() -> Self {
        let mut f = Self::new(Mode::Stub);
        f.cfg = (1, 0);
        f
    }

    /// The boot ROM: the radio is switched on once the host waits (the first read that waits at all), and greets.
    pub fn rom() -> Self {
        let mut f = Self::new(Mode::Rom);
        f.greet = true;
        f
    }

    pub fn off() -> Self {
        Self::new(Mode::Off)
    }

    /// The stub requests taken with this op.
    pub fn ops(&self, op: u8) -> Vec<&Vec<u8>> {
        self.requests
            .iter()
            .filter(|(o, _)| *o == op)
            .map(|(_, p)| p)
            .collect()
    }

    // ---- the debug link

    fn dl_reply(&mut self, cmd: u8, seq: u8, payload: &[u8]) {
        let mut body = vec![cmd | 0x80, seq];
        body.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        body.extend_from_slice(payload);
        let crc = crc16_ccitt_false(&body);
        self.out.extend([0xA5, 0x5A]);
        self.out.extend(body);
        self.out.extend(crc.to_le_bytes());
    }

    fn firmware_feed(&mut self, bytes: &[u8]) {
        self.dec.feed(bytes);
        while let Some(f) = self.dec.next_frame() {
            let Ok(f) = f else { continue };
            let mut whole = vec![0xA5, 0x5A, f.cmd, f.seq];
            whole.extend_from_slice(&(f.payload.len() as u16).to_le_bytes());
            whole.extend_from_slice(&f.payload);
            whole.extend_from_slice(&crc16_ccitt_false(&whole[2..]).to_le_bytes());
            self.dl_frames.push(whole);
            match f.cmd {
                0x02 => {
                    let mut p = vec![0];
                    p.extend_from_slice(
                        format!("proto=1\ngit=0a1b2c3d\nboard={}\n", self.board).as_bytes(),
                    );
                    self.dl_reply(f.cmd, f.seq, &p);
                }
                0x0B => {
                    let mut p = vec![0u8; 30];
                    p[7..11].copy_from_slice(&0x1122_3344u32.to_le_bytes());
                    p[29] = 1; // HR_C7000
                    self.dl_reply(f.cmd, f.seq, &p);
                }
                0x1A => {
                    let r = self.stub_load(&f.payload);
                    let sop = f.payload.first().copied().unwrap_or(0xFF);
                    if self.faults.dl_lost.0 == sop && self.faults.dl_lost.1 > 0 {
                        self.faults.dl_lost.1 -= 1;
                    } else if self.faults.dl_damaged.0 == sop && self.faults.dl_damaged.1 > 0 {
                        self.faults.dl_damaged.1 -= 1;
                        let at = self.out.len();
                        self.dl_reply(f.cmd, f.seq, &r);
                        self.out[at + 6] ^= 0x10;
                    } else {
                        self.dl_reply(f.cmd, f.seq, &r);
                    }
                    if r == [0] && f.payload.first() == Some(&3) && !self.ptt_down {
                        self.mode = Mode::Stub;
                        self.dec.reset();
                        return;
                    }
                }
                _ => self.dl_reply(f.cmd, f.seq, &[1]),
            }
        }
    }

    /// `stub_entry.c` + `stub_load.c`: the reply payload, status first.
    fn stub_load(&mut self, req: &[u8]) -> Vec<u8> {
        self.stub_ops
            .push((req.first().copied().unwrap_or(0xFF), req.to_vec()));
        if !self.stub_entry {
            return vec![4]; // DL_ST_UNAVAILABLE
        }
        if let Some((op, r)) = &self.faults.dl_reply
            && req.first() == Some(op)
        {
            return r.clone();
        }
        if req.first() == Some(&3) && self.transmitting {
            return vec![3]; // busy
        }
        let g = |o: usize| u32::from_le_bytes(req[o..o + 4].try_into().unwrap());
        match req.first() {
            Some(0) => {
                let mut o = vec![0];
                o.extend_from_slice(&STUB_MAGIC.to_le_bytes());
                o.extend_from_slice(&self.span.0.to_le_bytes());
                o.extend_from_slice(&self.span.1.to_le_bytes());
                o.extend_from_slice(&self.info_chunk.to_le_bytes());
                o.push(u8::from(self.armed));
                o.extend_from_slice(&self.received.to_le_bytes());
                o
            }
            Some(1) => {
                if req.len() != 17 {
                    return vec![2];
                }
                if g(1) != STUB_MAGIC {
                    return vec![7];
                }
                let (total, crc, entry) = (g(5), g(9), g(13));
                if total == 0 || total > self.span.1 {
                    return vec![2];
                }
                if entry < self.span.0 || entry >= self.span.0 + total {
                    return vec![2];
                }
                self.region = vec![0; total as usize];
                self.armed = true;
                (self.total, self.crc, self.entry, self.received) = (total, crc, entry, 0);
                let mut o = vec![0];
                o.extend_from_slice(&0u32.to_le_bytes());
                o
            }
            Some(2) => {
                if !self.armed || req.len() < 5 {
                    return vec![2];
                }
                let off = g(1);
                let n = (req.len() - 5) as u32;
                if n == 0 || n > 59 || off > self.total || n > self.total - off {
                    return vec![2];
                }
                self.region[off as usize..(off + n) as usize].copy_from_slice(&req[5..]);
                self.received = self.received.max(off + n);
                let mut o = vec![0];
                o.extend_from_slice(&self.received.to_le_bytes());
                o
            }
            Some(3) => {
                if req.len() != 5 {
                    return vec![2];
                }
                if g(1) != STUB_MAGIC {
                    return vec![7];
                }
                if !self.armed || self.received != self.total || crc32(&self.region) != self.crc {
                    return vec![2];
                }
                vec![0]
            }
            _ => vec![2],
        }
    }

    // ---- the boot ROM

    fn rom_feed(&mut self) {
        loop {
            if !self.rom_answered {
                let Some(at) = self.inb.windows(4).position(|w| w == ROM_REPLY) else {
                    return;
                };
                self.inb.drain(..at + 4);
                self.rom_answered = true;
                continue;
            }
            if self.inb.len() < 4 {
                return;
            }
            if self.inb[0] != 0x02 {
                self.inb.remove(0);
                continue;
            }
            let n = match self.inb[1] {
                0x18 => 8 + 256,
                0x1B => 4,
                0x14 => {
                    // a second answer: NAK, harmless
                    self.inb.drain(..4);
                    self.out.extend(ROM_NAK);
                    continue;
                }
                _ => {
                    self.inb.remove(0);
                    continue;
                }
            };
            if self.inb.len() < 4 + n {
                return;
            }
            let f: Vec<u8> = self.inb.drain(..4 + n).collect();
            self.rom_frames.push(f.clone());
            let p = &f[4..];
            if sum8(p) != f[2] {
                self.out.extend(ROM_NAK);
                continue;
            }
            if f[1] == 0x18 && self.faults.rom_nak > 0 {
                self.faults.rom_nak -= 1;
                self.out.extend(ROM_NAK);
                continue;
            }
            self.out.extend(ROM_ACK);
            let addr = u32::from_be_bytes(p[..4].try_into().unwrap());
            if f[1] == 0x18 {
                self.rom_loaded.push((addr, p[8..].to_vec()));
            } else {
                self.mode = Mode::Stub;
                return;
            }
        }
    }

    // ---- the stub

    fn reply(&mut self, status: u8, body: &[u8]) {
        let mut f = frame(status, body);
        if self.faults.flip.contains(&self.replies) && !body.is_empty() {
            f[6 + body.len() / 2] ^= 0x10;
        }
        self.replies += 1;
        self.out.extend(f);
    }

    fn mem(&mut self, base: u32) -> &mut Vec<u8> {
        if base == stub::SSI_PROG {
            &mut self.prog
        } else {
            &mut self.data
        }
    }

    fn take_sector(&mut self, base: u32, at: u32) -> Vec<u8> {
        let mut at = at;
        if let Some(k) = self.faults.misplace.iter().position(|&x| x == at) {
            self.faults.misplace.remove(k);
            at += SECTOR as u32;
        }
        self.mem(base)[at as usize..at as usize + SECTOR].to_vec()
    }

    fn stub_feed(&mut self) {
        loop {
            if self.mode != Mode::Stub {
                return;
            }
            if self.inb.len() < 6 {
                return;
            }
            if self.inb[0] != 0x02 {
                self.inb.remove(0);
                continue;
            }
            let n = usize::from(u16::from_be_bytes([self.inb[2], self.inb[3]]));
            if self.inb.len() < 6 + n {
                return;
            }
            let f: Vec<u8> = self.inb.drain(..6 + n).collect();
            let (op, p) = (f[1], f[6..].to_vec());
            self.requests.push((op, p.clone()));
            if sum8(&p) != f[4] {
                self.reply(stub::status::BADSUM, &[]);
                continue;
            }
            if self.faults.drop.0 == op && self.faults.drop.1 > 0 {
                self.faults.drop.1 -= 1;
                continue;
            }
            if self.faults.badsum.0 == op && self.faults.badsum.1 > 0 {
                self.faults.badsum.1 -= 1;
                self.reply(stub::status::BADSUM, &[]);
                continue;
            }
            if let Some((o, s)) = self.faults.status
                && o == op
            {
                self.reply(s, &[]);
                continue;
            }
            self.stub_op(op, &p);
        }
    }

    fn stub_op(&mut self, op: u8, p: &[u8]) {
        let be = |o: usize| u32::from_be_bytes(p[o..o + 4].try_into().unwrap());
        match op {
            0x01 => {
                let mut r = b"C7STUB".to_vec();
                r.extend_from_slice(&[self.version, 0x10, 0x10]);
                r.extend_from_slice(&0x44000u32.to_be_bytes());
                r.extend_from_slice(&0x0808u32.to_be_bytes());
                r.extend_from_slice(&[self.cfg.0, self.cfg.1]);
                for v in [0x30000u32, 7784, 0x36C8C, 0x36C90, 0x37C90, 200] {
                    r.extend_from_slice(&v.to_be_bytes());
                }
                self.reply(stub::status::OK, &r);
            }
            0x02 => {
                let (a, n) = (be(0), usize::from(u16::from_be_bytes([p[4], p[5]])));
                let r = if a == stub::TIMER2_VALUE {
                    // 24 MHz, counting down
                    let ticks = (self.t0.elapsed().as_nanos() * 24 / 1000) as u64;
                    (0u32.wrapping_sub(ticks as u32)).to_le_bytes().to_vec()
                } else {
                    vec![0; n]
                };
                self.reply(stub::status::OK, &r);
            }
            0x03 => {
                let a = be(0);
                self.pokes.push((a, p[4..].to_vec()));
                if a == stub::SYS_SOFT_RSTN {
                    self.reset = true;
                    self.mode = Mode::Off;
                    return;
                }
                self.reply(stub::status::OK, &[]);
            }
            0x05 => {
                let rx = usize::from(u16::from_be_bytes([p[8], p[9]]));
                let tx = &p[10..];
                let r = if tx == [0x9F] && rx == 3 {
                    if self.faults.jedec_silent {
                        vec![0xFF; 3]
                    } else if be(0) == stub::SSI_PROG {
                        vec![0xC8, 0x40, 0x14]
                    } else {
                        vec![0xC8, 0x40, 0x18]
                    }
                } else {
                    vec![0; rx]
                };
                self.reply(stub::status::OK, &r);
            }
            0x07 => {
                let (base, a) = (be(0), be(6));
                let n = usize::from(u16::from_be_bytes([p[10], p[11]]));
                let mut r = Vec::new();
                for i in 0..n {
                    let sec = self.take_sector(base, a + (i * SECTOR) as u32);
                    r.extend_from_slice(&crc32(&sec).to_be_bytes());
                    r.push(u8::from(sec.iter().all(|&b| b == 0xFF)));
                }
                self.reply(stub::status::OK, &r);
            }
            0x09 => {
                let (base, a, n, packed) = (be(0), be(6), p[10], p[11]);
                for i in 0..usize::from(n) {
                    let sec = self.take_sector(base, a + (i * SECTOR) as u32);
                    let mut rec = crc32(&sec).to_be_bytes().to_vec();
                    if sec.iter().all(|&b| b == 0xFF) {
                        rec.extend_from_slice(&[2, 0, 0]);
                    } else {
                        let z = lz4_encode_block(sec.as_slice().try_into().unwrap());
                        let (m, body) = if packed == 1 && z.len() < SECTOR - 16 {
                            (1, z)
                        } else {
                            (0, sec)
                        };
                        rec.push(m);
                        rec.extend_from_slice(&(body.len() as u16).to_be_bytes());
                        rec.extend_from_slice(&body);
                    }
                    self.reply(stub::status::OK, &rec);
                }
            }
            0x0D => {
                if p.len() != 16 {
                    return self.reply(stub::status::BADOP, &[]);
                }
                self.configs.push(p.to_vec());
                let taken = self.configs.len() <= self.faults.configs_taken.unwrap_or(usize::MAX);
                if !self.faults.ignore_config && taken {
                    self.cfg = (p[12], p[13]);
                }
                self.reply(stub::status::OK, &[]);
            }
            0x0E => {
                let a = be(6);
                assert!(
                    a >= 0xC000,
                    "the fake radio: a write reached the bootloader at 0x{a:x}"
                );
                let sec = if p.len() > 10 {
                    p[10..].to_vec()
                } else {
                    vec![0xFF; SECTOR]
                };
                self.prog[a as usize..a as usize + SECTOR].copy_from_slice(&sec);
                self.flash_writes += 1;
                let crc = crc32(&self.prog[a as usize..a as usize + SECTOR]);
                self.reply(stub::status::OK, &crc.to_be_bytes());
            }
            _ => self.reply(stub::status::BADOP, &[]),
        }
    }
}

impl Transport for Fake {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.faults.echo && self.mode == Mode::Rom {
            self.out.extend(bytes);
        }
        match self.mode {
            Mode::Off => {}
            Mode::Firmware => self.firmware_feed(bytes),
            Mode::Rom => {
                self.inb.extend_from_slice(bytes);
                self.rom_feed();
            }
            Mode::Stub => {
                self.inb.extend_from_slice(bytes);
                self.stub_feed();
            }
        }
        Ok(())
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        if self.greet && !timeout.is_zero() {
            self.greet = false;
            self.out.push_back(0x00);
            self.out.extend(ROM_HELLO);
        }
        let n = buf.len().min(self.out.len());
        for slot in buf.iter_mut().take(n) {
            *slot = self.out.pop_front().unwrap();
        }
        Ok(n)
    }
}

/// Short waits: the fake answers at once, so only the no-answer paths wait.
pub fn fast() -> Timing {
    Timing {
        header: Duration::from_millis(30),
        body_base: Duration::from_millis(30),
        tries: 7,
        retry_pause: Duration::from_millis(1),
        read_first: Duration::from_millis(30),
        read_next: Duration::from_millis(30),
        drain_quiet: Duration::from_millis(2),
        drain_limit: Duration::from_millis(50),
        timer_span: Duration::from_millis(30),
        sums_base: Duration::from_millis(30),
        sums_per: Duration::from_millis(1),
        write_base: Duration::from_millis(30),
        dl_reply: Duration::from_millis(30),
        dl_tries: 4,
        after_enter: Duration::from_millis(1),
        enter_drain: Duration::from_millis(2),
        hello_within: Duration::from_millis(100),
        attach_drain: Duration::from_millis(2),
        rom_wait: Duration::from_millis(200),
        rom_ack: Duration::from_millis(50),
        rom_repeat: None,
        rom_repeat_after: Duration::from_millis(150),
    }
}
