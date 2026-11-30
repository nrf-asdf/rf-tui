//! The live VFO as the firmware keeps it: in the settings (`settings_t.vfo_*`), not as a record. The record the CPS
//! reads is rebuilt from them over the stored bytes (cps_openfw.c `vfo_from_settings` :110-129, `vfo_record`
//! :132-141, codeplug.c `codeplug_openfw_encode` :753-807), and a commit that changes it is decoded into them
//! (`codeplug_openfw_decode` codeplug.c :690-740, `cps_openfw_vfo_written` :165-189). So a record read back after the
//! side effect is the re-encoded one: name "VFO A", squelch, contact, listen list, TOT, talker alias and per-channel
//! flags zeroed, the DMR ID bytes `00 16 00`, the power through the board's level map.

/// codeplug.c :46-79, the record's offsets and bits.
const CH_NAME: usize = 0x00;
const CH_RX: usize = 0x10;
const CH_TX: usize = 0x14;
const CH_MODE: usize = 0x18;
const CH_POWER: usize = 0x19;
const CH_TOT: usize = 0x1B;
const CH_RX_TONE: usize = 0x20;
const CH_TX_TONE: usize = 0x22;
const CH_LFLAG1: usize = 0x26;
const CH_DMR_ID: usize = 0x27;
const CH_SFR_B: usize = 0x2A;
const CH_RX_GROUP: usize = 0x2B;
const CH_CC: usize = 0x2C;
const CH_CONTACT: usize = 0x2E;
const CH_FLAG1: usize = 0x30;
const CH_FLAG2: usize = 0x31;
const CH_FLAG4: usize = 0x33;
const CH_SQUELCH: usize = 0x37;
const SFRB_TONE_BURST: u8 = 0x40;
const SFRB_CRC_MASK: u8 = 0x30;
const SFRB_CRC_RECHECK: u8 = 0x20;
const FLAG2_TS2: u8 = 0x40;
const FLAG4_VOX: u8 = 0x40;
const FLAG4_ZONE_SKIP: u8 = 0x20;
const FLAG4_RX_ONLY: u8 = 0x04;
const FLAG4_25K: u8 = 0x02;
const LFLAG1_ID: u8 = 0x80;
const LFLAG1_NO_BEEP: u8 = 0x40;
const LFLAG1_NO_ECO: u8 = 0x20;
const LFLAG1_DMO: u8 = 0x04;
const NAME_LEN: usize = 16; // CODEPLUG_NAME_LEN
pub const CHANNEL_SIZE: usize = 56;

const FREQ_GHZ_MARK: u32 = 0xA;
const FREQ_GHZ_BASE: u32 = 1_000_000_000;
/// `CODEPLUG_POWER_DEFAULT` (codeplug.h :101) and `SETTINGS_UNSET8` (settings.h :23).
const POWER_DEFAULT: u8 = 0xFF;
const UNSET8: u8 = 0xFF;
/// The DM-32's power levels: `power_names` "L-", "L", "M", "M+", "H" (board.c :59, :111).
const POWER_COUNT: u8 = 5;
/// `CONFIG_VFO_FM` / `CONFIG_VFO_DMR` (config/features.mk :141-145: VFO, FM and DMR all default y).
const VFO_FM: bool = true;
const VFO_DMR: bool = true;

/// `radio_mode_t` (the view's mode_key order: fm, dmr, ...).
pub const MODE_FM: u8 = 0;
pub const MODE_DMR: u8 = 1;

/// `tone_type_t` (hal_radio.h :18).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToneType {
    #[default]
    None,
    Ctcss,
    Dcs,
    DcsInv,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tone {
    pub kind: ToneType,
    pub value: u16,
}

/// The settings' VFO fields (settings_t `vfo_*`) the CPS side effect reads and writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VfoSettings {
    /// 0: no VFO (vfo_from_settings fails, nothing is overlaid).
    pub rx_hz: u32,
    /// 0: the same as RX.
    pub tx_hz: u32,
    pub mode: u8,
    pub bw_25k: bool,
    pub rx_tone: Tone,
    pub tx_tone: Tone,
    /// A level, or `SETTINGS_UNSET8` for the default.
    pub power: u8,
    pub color_code: u8,
    pub timeslot: u8,
}

/// The fields of `channel_t` the VFO record carries; everything else is 0 (`vfo_from_settings` memsets it).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Channel {
    pub name: Vec<u8>,
    pub rx_hz: u32,
    pub tx_hz: u32,
    pub mode: u8,
    pub bw_25k: bool,
    pub rx_tone: Tone,
    pub tx_tone: Tone,
    pub power: u8,
    pub color_code: u8,
    pub timeslot: u8,
}

fn le16(p: &[u8]) -> u16 {
    u16::from_le_bytes([p[0], p[1]])
}

fn le32(p: &[u8]) -> u32 {
    u32::from_le_bytes([p[0], p[1], p[2], p[3]])
}

/// `bcd` (codeplug.c :195-207).
fn bcd(word: u32, digits: u32) -> Option<u32> {
    let mut v = 0u32;
    for i in (0..digits).rev() {
        let d = (word >> (4 * i)) & 0xF;
        if d > 9 {
            return None;
        }
        v = v * 10 + d;
    }
    Some(v)
}

/// `to_bcd` (codeplug.c :209-).
fn to_bcd(mut v: u32, digits: u32) -> u32 {
    let mut w = 0;
    for i in 0..digits {
        w |= (v % 10) << (4 * i);
        v /= 10;
    }
    w
}

/// `freq` (codeplug.c :226-241).
pub fn freq(p: &[u8]) -> Option<u32> {
    let w = le32(p);
    let top = w >> 28;
    if top >= FREQ_GHZ_MARK {
        if top > FREQ_GHZ_MARK + 1 {
            return None;
        }
        let v = bcd(w & 0x0FFF_FFFF, 7)?;
        return Some(FREQ_GHZ_BASE + ((top - FREQ_GHZ_MARK) * 10_000_000 + v) * 10);
    }
    let v = bcd(w, 8)?;
    (v != 0).then_some(v * 10)
}

/// `put_freq` (codeplug.c :243-256).
fn put_freq(p: &mut [u8], hz: u32) {
    let w = if hz >= FREQ_GHZ_BASE {
        let rem = hz / 10 - FREQ_GHZ_BASE / 10;
        to_bcd(rem % 10_000_000, 7) | ((FREQ_GHZ_MARK + rem / 10_000_000) << 28)
    } else {
        to_bcd(hz / 10, 8)
    };
    p[..4].copy_from_slice(&w.to_le_bytes());
}

/// `tone` (codeplug.c :260-285).
fn tone(v: u16) -> Tone {
    let none = Tone::default();
    if v == 0 || v == 0xFFFF {
        return none;
    }
    if v & 0x8000 != 0 {
        let mut code = 0u16;
        for i in (0..3).rev() {
            let d = (v >> (4 * i)) & 0xF;
            if d > 7 {
                return none;
            }
            code = code * 8 + d;
        }
        return Tone {
            kind: if v & 0x4000 != 0 {
                ToneType::DcsInv
            } else {
                ToneType::Dcs
            },
            value: code,
        };
    }
    if v & 0x4000 == 0
        && let Some(t) = bcd(u32::from(v), 4).filter(|t| (300..=3000).contains(t))
    {
        return Tone {
            kind: ToneType::Ctcss,
            value: t as u16,
        };
    }
    none
}

/// `tone_word` (codeplug.c :287-301).
fn tone_word(t: &Tone) -> u16 {
    match t.kind {
        ToneType::Ctcss => to_bcd(u32::from(t.value), 4) as u16,
        ToneType::Dcs | ToneType::DcsInv => {
            let v = ((t.value >> 6) & 7) << 8 | ((t.value >> 3) & 7) << 4 | (t.value & 7);
            v | 0x8000
                | if t.kind == ToneType::DcsInv {
                    0x4000
                } else {
                    0
                }
        }
        ToneType::None => 0xFFFF,
    }
}

/// `power_from_byte` (codeplug.c :668-679).
fn power_from_byte(n: u8) -> u8 {
    let count = POWER_COUNT;
    let mut step = n.wrapping_sub(1);
    if count == 0 || count >= 9 {
        return if count != 0 && step >= count {
            count - 1
        } else {
            step
        };
    }
    if step > 9 {
        step = 9;
    }
    ((u32::from(step) * u32::from(count - 1) + 4) / 9) as u8
}

/// `power_to_byte` (codeplug.c :681-688).
fn power_to_byte(level: u8) -> u8 {
    let count = POWER_COUNT;
    if !(2..9).contains(&count) {
        return level.wrapping_add(1);
    }
    ((u32::from(level) * 9 + u32::from(count - 1) / 2) / u32::from(count - 1) + 1) as u8
}

/// `codeplug_openfw_decode` (codeplug.c :690-740), the fields the VFO side effect uses. `None` on a malformed
/// frequency.
pub fn decode(r: &[u8]) -> Option<Channel> {
    let rx_hz = freq(&r[CH_RX..])?;
    let tx_hz = freq(&r[CH_TX..])?;
    let name: Vec<u8> = r[CH_NAME..CH_NAME + NAME_LEN]
        .iter()
        .copied()
        .take_while(|&b| b != 0 && b != 0xFF)
        .collect();
    Some(Channel {
        name,
        rx_hz,
        tx_hz,
        mode: if r[CH_MODE] == 1 { MODE_DMR } else { MODE_FM },
        bw_25k: r[CH_FLAG4] & FLAG4_25K != 0,
        rx_tone: tone(le16(&r[CH_RX_TONE..])),
        tx_tone: tone(le16(&r[CH_TX_TONE..])),
        power: if r[CH_POWER] == 0 {
            POWER_DEFAULT
        } else {
            power_from_byte(r[CH_POWER])
        },
        color_code: r[CH_CC] & 0x0F,
        timeslot: if r[CH_FLAG2] & FLAG2_TS2 != 0 { 2 } else { 1 },
    })
}

/// `blank_channel` (codeplug.c :744-751).
fn blank_channel(r: &mut [u8]) {
    r[..CHANNEL_SIZE].fill(0);
    r[CH_NAME..CH_NAME + NAME_LEN].fill(0xFF);
    r[CH_RX_TONE..CH_RX_TONE + 2].copy_from_slice(&0xFFFFu16.to_le_bytes());
    r[CH_TX_TONE..CH_TX_TONE + 2].copy_from_slice(&0xFFFFu16.to_le_bytes());
    r[CH_DMR_ID + 1] = 0x16;
}

/// `codeplug_openfw_encode` (codeplug.c :753-807) for a channel whose other fields are all 0 (the VFO's): squelch 0,
/// no tone burst or CRC recheck, TOT 0, no alias, no DMR ID (so `00 16 00`), no ANI, no per-channel flags.
pub fn encode(ch: &Channel, r: &mut [u8]) {
    if freq(&r[CH_RX..]).is_none() {
        blank_channel(r); // not a record yet (erased or junk)
    }
    r[CH_NAME..CH_NAME + NAME_LEN].fill(0xFF);
    for (d, &s) in r[CH_NAME..].iter_mut().zip(ch.name.iter().take(NAME_LEN)) {
        *d = s;
    }
    put_freq(&mut r[CH_RX..], ch.rx_hz);
    put_freq(&mut r[CH_TX..], ch.tx_hz);
    r[CH_MODE] = u8::from(ch.mode == MODE_DMR);
    r[CH_POWER] = if ch.power == POWER_DEFAULT {
        0
    } else {
        power_to_byte(ch.power)
    };
    r[CH_SQUELCH] = 0;
    r[CH_RX_TONE..CH_RX_TONE + 2].copy_from_slice(&tone_word(&ch.rx_tone).to_le_bytes());
    r[CH_TX_TONE..CH_TX_TONE + 2].copy_from_slice(&tone_word(&ch.tx_tone).to_le_bytes());
    r[CH_FLAG4] = (r[CH_FLAG4] & !(FLAG4_VOX | FLAG4_ZONE_SKIP | FLAG4_RX_ONLY | FLAG4_25K))
        | if ch.bw_25k { FLAG4_25K } else { 0 };
    r[CH_FLAG2] = (r[CH_FLAG2] & !FLAG2_TS2) | if ch.timeslot == 2 { FLAG2_TS2 } else { 0 };
    r[CH_CC] = ch.color_code & 0x0F;
    r[CH_CONTACT..CH_CONTACT + 2].copy_from_slice(&[0, 0]);
    r[CH_RX_GROUP] = 0;
    r[CH_LFLAG1] &= !(LFLAG1_ID | LFLAG1_NO_BEEP | LFLAG1_NO_ECO | LFLAG1_DMO);
    r[CH_SFR_B] &= !SFRB_TONE_BURST;
    if (r[CH_SFR_B] & SFRB_CRC_MASK) == SFRB_CRC_RECHECK || r[CH_SFR_B] == 0xFF {
        r[CH_SFR_B] &= !SFRB_CRC_MASK;
    }
    r[CH_TOT] = 0;
    r[CH_FLAG1] &= !0x0F;
    r[CH_DMR_ID..CH_DMR_ID + 3].copy_from_slice(&[0x00, 0x16, 0x00]);
}

/// `vfo_record` over `stored` (the 56 bytes at the VFO A address): `None` without a VFO.
pub fn record(settings: &VfoSettings, stored: &[u8]) -> Option<Vec<u8>> {
    let ch = settings.channel()?;
    let mut rec = stored[..CHANNEL_SIZE].to_vec();
    encode(&ch, &mut rec);
    Some(rec)
}

impl Default for VfoSettings {
    /// A fresh radio's settings: no VFO frequency, so `vfo_from_settings` fails and nothing is overlaid.
    fn default() -> Self {
        Self {
            rx_hz: 0,
            tx_hz: 0,
            mode: MODE_FM,
            bw_25k: false,
            rx_tone: Tone::default(),
            tx_tone: Tone::default(),
            power: UNSET8,
            color_code: 0,
            timeslot: 1,
        }
    }
}

impl VfoSettings {
    /// A set VFO for tests: 145.500 MHz FM, 12.5 kHz, no tones, default power.
    pub fn example() -> Self {
        Self {
            rx_hz: 145_500_000,
            ..Self::default()
        }
    }

    /// `vfo_from_settings` (cps_openfw.c :110-129). `None` when the VFO frequency is 0.
    pub fn channel(&self) -> Option<Channel> {
        if self.rx_hz == 0 {
            return None;
        }
        Some(Channel {
            name: b"VFO A".to_vec(),
            rx_hz: self.rx_hz,
            tx_hz: if self.tx_hz != 0 {
                self.tx_hz
            } else {
                self.rx_hz
            },
            mode: self.mode,
            bw_25k: self.bw_25k,
            rx_tone: self.rx_tone,
            tx_tone: self.tx_tone,
            power: if self.power == UNSET8 {
                POWER_DEFAULT
            } else {
                self.power
            },
            color_code: self.color_code,
            timeslot: self.timeslot,
        })
    }

    /// The settings `cps_openfw_vfo_written` stores from a decoded record (:177-188), the mode through
    /// `CONFIG_VFO_DMR` / `CONFIG_VFO_FM`.
    pub fn from_channel(ch: &Channel) -> Self {
        let mode = if ch.mode == MODE_DMR && VFO_DMR {
            MODE_DMR
        } else if VFO_FM {
            MODE_FM
        } else {
            MODE_DMR
        };
        Self {
            rx_hz: ch.rx_hz,
            tx_hz: ch.tx_hz,
            mode,
            bw_25k: ch.bw_25k,
            rx_tone: ch.rx_tone,
            tx_tone: ch.tx_tone,
            power: if ch.power == POWER_DEFAULT {
                UNSET8
            } else {
                ch.power
            },
            color_code: ch.color_code & 0x0F,
            timeslot: if ch.timeslot == 2 { 2 } else { 1 },
        }
    }
}
