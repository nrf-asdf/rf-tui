//! Channel, zone, contact and RX group list records (port of records.js, spec §7.2-7.3).
//!
//! A decoder turns a stored record into plain values; an encoder writes only the fields it owns
//! onto the record as stored, so vendor and unknown bits survive an edit.

use serde::Serialize;

use crate::fields::{
    Tone, bcd_id_decode, bcd_id_encode, coord_decode, coord_encode, freq_decode, freq_encode,
    name_decode, name_encode, tone_decode, tone_encode,
};
use crate::image::FLASH_IMAGE_BASE;

pub const CH_SIZE: usize = 56;
pub const CH_PER_BANK: usize = 128;
pub const MAX_CHANNELS: u16 = 1024;
/// The firmware's "squelch fully open" level; anything above reads as 10.
pub const FM_SQUELCH_OPEN: u8 = 22;
const BANK0: usize = 0x3780;
const BANK1: usize = FLASH_IMAGE_BASE + 0x7B1B0;
const BANK_STRIDE: usize = 16 + CH_PER_BANK * CH_SIZE;
/// The two VFO records (records.js `VFO`): channel records without the DMR memory extension.
pub const VFO: [usize; 2] = [0x7590, 0x75C8];
const DMR_PRIV_BASE: u16 = 0x5AA4;
const DMR_AES128_TX: u16 = 0x5AAA;

pub const ZONE_BITMAP: usize = 0x8010;
pub const ZONE_DATA: usize = 0x8030;
pub const ZONE_LAYOUT: usize = 0x806F;
pub const ZONE_RECORD: usize = 0xB0;
pub const MAX_ZONES: usize = 68;
pub const CONTACTS: usize = FLASH_IMAGE_BASE + 0x87620;
pub const CONTACT_SIZE: usize = 24;
pub const MAX_CONTACTS: u16 = 1024;
pub const LIST_COUNTS: usize = FLASH_IMAGE_BASE + 0x8D620;
pub const LISTS: usize = FLASH_IMAGE_BASE + 0x8D6A0;
pub const LIST_SIZE: usize = 80;
pub const MAX_RX_LISTS: u8 = 76;

fn u16le(r: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([r[off], r[off + 1]])
}

fn put16(r: &mut [u8], off: usize, v: u16) {
    r[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

fn put_name(r: &mut [u8], len: usize, text: &str) {
    r[..len].copy_from_slice(&name_encode(text, len));
}

// --- Channels (7.3.3) ---

/// `(bitmap byte, bit, record)` file offsets of channel `number` (1..=1024): the in-use bit is
/// `image[bitmap byte] & (1 << bit)`. Bank 0 sits in the EEPROM image, banks 1-7 in flash.
pub fn channel_offset(number: u16) -> (usize, u8, usize) {
    debug_assert!((1..=MAX_CHANNELS).contains(&number));
    let n = number as usize - 1;
    let (bank, k) = (n / CH_PER_BANK, n % CH_PER_BANK);
    let bitmap = if bank == 0 {
        BANK0
    } else {
        BANK1 + (bank - 1) * BANK_STRIDE
    };
    (bitmap + (k >> 3), (k & 7) as u8, bitmap + 16 + k * CH_SIZE)
}

/// DMR privacy kinds (records.js DMR_PRIV minus `default`, which is `privacy: None`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyKind {
    Aes = 1,
    Basic = 2,
    Enhanced = 3,
    Off = 4,
    Aes128 = 5,
}

impl PrivacyKind {
    fn from_u16(v: u16) -> Option<PrivacyKind> {
        Some(match v {
            1 => PrivacyKind::Aes,
            2 => PrivacyKind::Basic,
            3 => PrivacyKind::Enhanced,
            4 => PrivacyKind::Off,
            5 => PrivacyKind::Aes128,
            _ => return None,
        })
    }
}

/// `dmrPrivacy` / `dmrPrivacyKey`: the marker at 0x34-0x35 and the key byte at 0x36.
///
/// A Basic Privacy key is a secret (an AES kind's `key` is a keyring id, which is not): its `Debug` shows
/// `<redacted>` and it serialises as 0, so no output of the model carries one. `key` itself stays readable for
/// the encoder.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Privacy {
    pub kind: PrivacyKind,
    pub key: u8,
}

impl std::fmt::Debug for Privacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut d = f.debug_struct("Privacy");
        d.field("kind", &self.kind);
        if self.kind == PrivacyKind::Basic {
            d.field("key", &format_args!("<redacted>"));
        } else {
            d.field("key", &self.key);
        }
        d.finish()
    }
}

impl Serialize for Privacy {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut st = s.serialize_struct("Privacy", 2)?;
        st.serialize_field("kind", &self.kind)?;
        st.serialize_field(
            "key",
            &if self.kind == PrivacyKind::Basic {
                0
            } else {
                self.key
            },
        )?;
        st.end()
    }
}

/// Flag bits and small fields of a channel. `bw` is `wide_25k`; `rx_only` already accounts for
/// the AES-128 TX marker (records.js decodeChannel, `memory` = true).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChannelFlags {
    pub no_beep: bool,
    pub no_eco: bool,
    pub use_location: bool,
    pub dmo: bool,
    pub sfr: bool,
    pub roam: bool,
    pub vox: bool,
    pub zone_skip: bool,
    pub all_skip: bool,
    pub rx_only: bool,
    pub wide_25k: bool,
    pub tone_burst: bool,
    pub accept_bad_crc: bool,
    pub talker_alias_ts1: u8,
    pub talker_alias_ts2: u8,
    pub sfr_a: u8,
    pub sfr_b: u8,
}

/// records.js `decodeChannel(r, true)`, key for key:
/// name, rxHz, txHz, mode (`dmr`), power, tot (`tot_15s`, x15 seconds), rxTone, txTone, bw/rxOnly/
/// allSkip/zoneSkip/vox/... (`flags`), squelch, colorCode, timeslot (`ts2`), contact (`tx_contact`),
/// rxList, aprs, dmrPrivacy+Key (`privacy`), dmrId (`dmr_id_override`), lat, lon.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Channel {
    pub number: u16,
    pub name: String,
    pub rx_hz: u32,
    pub tx_hz: u32,
    pub dmr: bool,
    /// Raw power byte: 0 = the radio's master power, n = level n - 1.
    pub power: u8,
    /// Time-out timer in 15 s steps (JS `tot` is this x 15).
    pub tot_15s: u8,
    pub rx_tone: Tone,
    pub tx_tone: Tone,
    pub color_code: u8,
    pub ts2: bool,
    pub rx_list: u8,
    pub tx_contact: u16,
    pub aprs: u8,
    /// 0..=22; a stored value above 22 decodes as 10, as in JS.
    pub squelch: u8,
    pub flags: ChannelFlags,
    pub lat: f64,
    pub lon: f64,
    /// `Some` only when the ID-override flag is set and the 24-bit ID is non-zero (JS `dmrId`).
    pub dmr_id_override: Option<u32>,
    /// DMR channels only.
    pub privacy: Option<Privacy>,
}

/// A fresh record for an erased or broken slot (records.js blankChannel).
pub fn blank_channel() -> [u8; CH_SIZE] {
    let mut r = [0u8; CH_SIZE];
    r[..16].fill(0xFF);
    put16(&mut r, 0x20, 0xFFFF);
    put16(&mut r, 0x22, 0xFFFF);
    r[0x28] = 0x16; // the vendor defaults the per-channel DMR ID bytes replaced
    r
}

fn freq_at(r: &[u8], off: usize) -> Option<u32> {
    freq_decode([r[off], r[off + 1], r[off + 2], r[off + 3]])
}

/// The marker's privacy kind, `None` for default / unknown markers.
pub(crate) fn privacy_kind(r: &[u8]) -> Option<PrivacyKind> {
    let marker = u16le(r, 0x34);
    if marker == DMR_AES128_TX {
        return Some(PrivacyKind::Aes128);
    }
    PrivacyKind::from_u16(marker.wrapping_sub(DMR_PRIV_BASE))
}

/// `None` when either frequency fails to decode (an erased or broken record).
pub fn decode_channel(number: u16, r: &[u8; CH_SIZE]) -> Option<Channel> {
    decode_record(number, r, true)
}

/// A VFO record (records.js `decodeChannel(r)`, `memory` false): no DMR privacy, and the receive-only bit as
/// stored (bytes 0x34..0x37 hold the VFO's offset and step). Its number is 0.
pub fn decode_vfo(r: &[u8; CH_SIZE]) -> Option<Channel> {
    decode_record(0, r, false)
}

fn decode_record(number: u16, r: &[u8; CH_SIZE], memory: bool) -> Option<Channel> {
    let rx_hz = freq_at(r, 0x10)?;
    let tx_hz = freq_at(r, 0x14)?;
    let (l1, f1, f4) = (r[0x26], r[0x30], r[0x33]);
    let dmr = r[0x18] == 1;
    let kind = privacy_kind(r);
    let id = ((r[0x27] as u32) << 16) | ((r[0x28] as u32) << 8) | r[0x29] as u32;
    let b2a = r[0x2A];
    Some(Channel {
        number,
        name: name_decode(&r[0..16]),
        rx_hz,
        tx_hz,
        dmr,
        power: r[0x19],
        tot_15s: r[0x1B],
        rx_tone: tone_decode(u16le(r, 0x20)),
        tx_tone: tone_decode(u16le(r, 0x22)),
        color_code: r[0x2C] & 0x0F,
        ts2: r[0x31] & 0x40 != 0,
        rx_list: r[0x2B],
        tx_contact: u16le(r, 0x2E),
        aprs: r[0x2D],
        squelch: if r[0x37] <= FM_SQUELCH_OPEN {
            r[0x37]
        } else {
            10
        },
        flags: ChannelFlags {
            no_beep: l1 & 0x40 != 0,
            no_eco: l1 & 0x20 != 0,
            use_location: l1 & 0x08 != 0,
            dmo: l1 & 0x04 != 0,
            sfr: l1 & 0x02 != 0,
            roam: l1 & 0x01 != 0,
            vox: f4 & 0x40 != 0,
            zone_skip: f4 & 0x20 != 0,
            all_skip: f4 & 0x10 != 0,
            rx_only: f4 & 0x04 != 0 && !(memory && dmr && u16le(r, 0x34) == DMR_AES128_TX),
            wide_25k: f4 & 0x02 != 0,
            tone_burst: b2a != 0xFF && b2a & 0x40 != 0,
            accept_bad_crc: b2a & 0x30 == 0x20,
            talker_alias_ts1: f1 & 0x03,
            talker_alias_ts2: (f1 >> 2) & 0x03,
            sfr_a: r[0x25],
            sfr_b: b2a & 0xBF,
        },
        lat: coord_decode(r[0x1D], r[0x1C], r[0x1A]),
        lon: coord_decode(r[0x24], r[0x1F], r[0x1E]),
        dmr_id_override: if l1 & 0x80 != 0 && id != 0 {
            Some(id)
        } else {
            None
        },
        privacy: match kind {
            Some(kind) if memory && dmr => Some(Privacy { kind, key: r[0x36] }),
            _ => None,
        },
    })
}

/// Write a channel's fields onto its stored record (a blank one if the stored record does not
/// decode). Bits no field owns survive. records.js encodeChannel(c, r, memory = true).
pub fn encode_channel(c: &Channel, stored: &[u8; CH_SIZE]) -> [u8; CH_SIZE] {
    encode_record(c, stored, true)
}

/// A VFO record written over `stored` (records.js `encodeChannel(c, r)`, `memory` false): bytes 0x34..0x37 (the
/// VFO's offset and step) are never touched, and `privacy` is ignored.
pub fn encode_vfo(c: &Channel, stored: &[u8; CH_SIZE]) -> [u8; CH_SIZE] {
    encode_record(c, stored, false)
}

fn encode_record(c: &Channel, stored: &[u8; CH_SIZE], memory: bool) -> [u8; CH_SIZE] {
    let mut r = *stored;
    if freq_at(&r, 0x10).is_none() {
        r = blank_channel();
    }
    let f = &c.flags;
    r[0..16].copy_from_slice(&name_encode(&c.name, 16));
    r[0x10..0x14].copy_from_slice(&freq_encode(c.rx_hz));
    r[0x14..0x18].copy_from_slice(&freq_encode(c.tx_hz));
    r[0x18] = c.dmr as u8;
    // DMR memory extension: the privacy marker and key (the VFO uses these bytes for offset/step)
    let aes128 = memory
        && c.dmr
        && matches!(
            c.privacy,
            Some(Privacy {
                kind: PrivacyKind::Aes128,
                ..
            })
        );
    match c.privacy {
        _ if !memory => {}
        Some(p) if c.dmr => {
            let marker = if aes128 && !f.rx_only {
                DMR_AES128_TX
            } else {
                DMR_PRIV_BASE + p.kind as u16
            };
            put16(&mut r, 0x34, marker);
            r[0x36] = if p.kind == PrivacyKind::Off { 0 } else { p.key };
        }
        _ => {
            if privacy_kind(&r).is_some() {
                r[0x34..0x37].fill(0);
            }
        }
    }
    r[0x19] = c.power;
    r[0x1B] = c.tot_15s;
    put16(&mut r, 0x20, tone_encode(&c.rx_tone));
    put16(&mut r, 0x22, tone_encode(&c.tx_tone));
    r[0x33] = (r[0x33] & 0x89)
        | if f.wide_25k { 0x02 } else { 0 }
        | if f.rx_only || aes128 { 0x04 } else { 0 }
        | if f.all_skip { 0x10 } else { 0 }
        | if f.zone_skip { 0x20 } else { 0 }
        | if f.vox { 0x40 } else { 0 };
    r[0x37] = c.squelch.min(FM_SQUELCH_OPEN);
    r[0x2C] = (r[0x2C] & 0xF0) | (c.color_code & 0x0F);
    r[0x31] = (r[0x31] & !0x40) | if c.ts2 { 0x40 } else { 0 };
    put16(&mut r, 0x2E, c.tx_contact);
    r[0x2B] = c.rx_list;
    r[0x2D] = c.aprs;
    let id = c.dmr_id_override.filter(|&v| v != 0);
    r[0x26] = (r[0x26] & 0x10)
        | if id.is_some() { 0x80 } else { 0 }
        | if f.no_beep { 0x40 } else { 0 }
        | if f.no_eco { 0x20 } else { 0 }
        | if f.use_location { 0x08 } else { 0 }
        | if f.dmo { 0x04 } else { 0 }
        | if f.sfr { 0x02 } else { 0 }
        | if f.roam { 0x01 } else { 0 };
    if let Some(id) = id {
        r[0x27] = (id >> 16) as u8;
        r[0x28] = (id >> 8) as u8;
        r[0x29] = id as u8;
    } else if r[0x27..0x2A] != [0x00, 0x16, 0x00] {
        r[0x27..0x2A].copy_from_slice(&[0x00, 0x16, 0x00]);
    }
    r[0x30] = (r[0x30] & !0x0F) | (f.talker_alias_ts1 & 3) | ((f.talker_alias_ts2 & 3) << 2);
    // Location bytes only when they change, so a record whose location bytes hold something
    // else keeps them
    let old_lat = coord_decode(r[0x1D], r[0x1C], r[0x1A]);
    let old_lon = coord_decode(r[0x24], r[0x1F], r[0x1E]);
    if (old_lat - c.lat).abs() > 0.00005 || (old_lon - c.lon).abs() > 0.00005 {
        let [ah, am, al] = coord_encode(c.lat);
        let [oh, om, ol] = coord_encode(c.lon);
        (r[0x1D], r[0x1C], r[0x1A]) = (ah, am, al);
        (r[0x24], r[0x1F], r[0x1E]) = (oh, om, ol);
    }
    r[0x25] = f.sfr_a;
    r[0x2A] = (f.sfr_b & 0xBF) | if f.tone_burst { 0x40 } else { 0 };
    // Retain the off pattern from an older writer unless the checkbox changed
    if f.accept_bad_crc {
        r[0x2A] = (r[0x2A] & !0x30) | 0x20;
    } else if r[0x2A] & 0x30 == 0x20 {
        r[0x2A] &= !0x30;
    }
    if r[0x2A] == 0xFF {
        r[0x2A] = 0xCF; // 0xFF reads as not set: the unused bits 5-4 cleared (as the firmware)
    }
    r
}

// --- Zones (7.2, 7.3.4) ---

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Zone {
    pub slot: u8,
    pub name: String,
    pub channels: Vec<u16>,
}

/// Channels per zone record: 80 when the layout byte at `ZONE_LAYOUT` is <= 0x04, else 16.
pub fn zone_is_80(layout_byte: u8) -> bool {
    layout_byte <= 0x04
}

/// A zone record: 0xB0 bytes (80 channels) or 0x30 (16). Returns `None` for an unused slot
/// (first byte 0x00 or 0xFF, model.js:77) or a buffer shorter than the layout; the channel list ends at the first 0.
pub fn decode_zone(slot: u8, rec: &[u8], eighty: bool) -> Option<Zone> {
    let per = if eighty { 80 } else { 16 };
    if rec.len() < 16 + 2 * per || rec[0] == 0x00 || rec[0] == 0xFF {
        return None;
    }
    let channels = (0..per)
        .map(|i| u16le(rec, 16 + 2 * i))
        .take_while(|&n| n != 0)
        .collect();
    Some(Zone {
        slot,
        name: name_decode(&rec[0..16]),
        channels,
    })
}

/// The 80-channel layout: name, channel numbers, zeros after the last (encodeZone). The stored
/// record is not consulted: the whole 0xB0 bytes are rewritten.
pub fn encode_zone(z: &Zone, _stored: &[u8; ZONE_RECORD]) -> [u8; ZONE_RECORD] {
    let mut r = [0u8; ZONE_RECORD];
    put_name(&mut r, 16, &z.name);
    for (i, &n) in z.channels.iter().take(80).enumerate() {
        put16(&mut r, 16 + 2 * i, n);
    }
    r
}

// --- Contacts (7.3.5) ---

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CallType {
    Group = 0,
    Private = 1,
    All = 2,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Contact {
    pub number: u16,
    pub name: String,
    /// 24-bit DMR ID; 0xFFFFFF for an All Call.
    pub id: u32,
    pub call: CallType,
    /// `None` = no time slot (JS `timeslot` 0).
    pub ts: Option<u8>,
    /// Bytes 0x15-0x16, kept as read (not a model field).
    pub raw_ring: [u8; 2],
}

/// `None` for an empty slot: first byte 0xFF, type above 2, or a malformed / zero ID.
pub fn decode_contact(number: u16, r: &[u8; CONTACT_SIZE]) -> Option<Contact> {
    if r[0] == 0xFF || r[0x14] > 2 {
        return None;
    }
    let call = match r[0x14] {
        0 => CallType::Group,
        1 => CallType::Private,
        _ => CallType::All,
    };
    let id = if call == CallType::All {
        0xFF_FFFF
    } else {
        bcd_id_decode([r[0x10], r[0x11], r[0x12], r[0x13]]).filter(|&v| v != 0)?
    };
    let ts = if r[0x17] != 0xFF && r[0x17] & 1 == 0 {
        Some(if r[0x17] & 2 != 0 { 2 } else { 1 })
    } else {
        None
    };
    Some(Contact {
        number,
        name: name_decode(&r[0..16]),
        id,
        call,
        ts,
        raw_ring: [r[0x15], r[0x16]],
    })
}

pub fn encode_contact(c: &Contact, stored: &[u8; CONTACT_SIZE]) -> [u8; CONTACT_SIZE] {
    let mut r = *stored;
    let was = decode_contact(c.number, stored);
    put_name(&mut r, 16, &c.name);
    let id = if c.call == CallType::All {
        0xFF_FFFF
    } else {
        c.id
    };
    r[0x10..0x14].copy_from_slice(&bcd_id_encode(id));
    r[0x14] = c.call as u8;
    if was.is_none() {
        r[0x15] = 0;
        r[0x16] = 0;
    }
    // ts Some(0) is no override, as JS timeslot 0
    let want = c.ts.filter(|&t| t != 0);
    if was.as_ref().map(|w| w.ts) != Some(want) {
        r[0x17] = match want {
            Some(ts) => (ts - 1) << 1,
            None => 0x01,
        };
    }
    r
}

// --- RX group lists (7.3.6) ---

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RxList {
    pub number: u8,
    pub name: String,
    pub members: Vec<u16>,
}

/// `count_byte` is the byte at `LIST_COUNTS + number - 1`: 0 and 0xFF mean unused; otherwise
/// the record holds `count - 1` members (max 32), ending early at a 0 or a number above 1024.
pub fn decode_rx_list(number: u8, count_byte: u8, rec: &[u8; LIST_SIZE]) -> Option<RxList> {
    if count_byte == 0 || count_byte == 0xFF {
        return None;
    }
    let n = (count_byte as usize - 1).min(32);
    let members = (0..n)
        .map(|i| u16le(rec, 16 + 2 * i))
        .take_while(|&c| c != 0 && c <= 1024)
        .collect();
    Some(RxList {
        number,
        name: name_decode(&rec[0..16]),
        members,
    })
}

/// The whole 80 bytes are rewritten (encodeList). The count byte is `members.len() + 1`.
pub fn encode_rx_list(l: &RxList, _stored: &[u8; LIST_SIZE]) -> [u8; LIST_SIZE] {
    let mut r = [0u8; LIST_SIZE];
    put_name(&mut r, 16, &l.name);
    for (i, &n) in l.members.iter().take(32).enumerate() {
        put16(&mut r, 16 + 2 * i, n);
    }
    r
}

pub const APRS_BASE: usize = 0x1588;
pub const APRS_SIZE: usize = 0x40;
pub const MAX_APRS: u8 = 8;
const APRS_MAGIC: u16 = 0x4153;

/// The name of an APRS configuration (records.js `decodeAprs`, name only; the rest is stage 3b).
/// `None` for an empty slot: first byte 0xFF or 0x00, or neither magic (current or the old one).
pub fn decode_aprs_name(r: &[u8; APRS_SIZE]) -> Option<String> {
    let magic = u16le(r, 0x3E);
    if r[0] == 0xFF || r[0] == 0x00 || (magic != APRS_MAGIC && magic != APRS_MAGIC - 1) {
        return None;
    }
    Some(name_decode(&r[0..8]))
}

/// records.js `decodeDtmf` on DTMF contact `n` of an image (1..=63): number, name and code. `None` for an empty slot.
pub fn dtmf_slot(img: &[u8], n: u16) -> Option<(u16, String, String)> {
    const DTMF_CONTACTS: usize = 0x2F88;
    const DTMF: &[u8; 16] = b"0123456789ABCD*#";
    let at = DTMF_CONTACTS + (n as usize - 1) * 32;
    let r = img.get(at..at + 32)?;
    if r[0] == 0xFF || r[0] == 0x00 {
        return None;
    }
    let code = r[16..32]
        .iter()
        .take_while(|&&c| c < 16)
        .map(|&c| DTMF[c as usize] as char)
        .collect();
    Some((n, name_decode(&r[0..16]), code))
}

/// records.js `decodeAprs` on APRS configuration `n` of an image (1..=8): number, name and comment. `None` for an
/// empty slot (see [`decode_aprs_name`]).
pub fn aprs_slot(img: &[u8], n: u8) -> Option<(u8, String, String)> {
    let at = APRS_BASE + (n as usize - 1) * APRS_SIZE;
    let r: &[u8; APRS_SIZE] = img.get(at..at + APRS_SIZE)?.try_into().ok()?;
    let name = decode_aprs_name(r)?;
    Some((n, name, name_decode(&r[0x1F..0x1F + 23])))
}
