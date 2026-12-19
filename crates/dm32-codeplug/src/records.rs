//! Channel, zone, contact and RX group list records (port of records.js, spec §7.2-7.3).
//!
//! A decoder turns a stored record into plain values; an encoder writes only the fields it owns
//! onto the record as stored, so vendor and unknown bits survive an edit.

use serde::Serialize;

use crate::family::Family;
use crate::fields::{
    Tone, bcd_id_decode, bcd_id_encode, coord_decode, coord_encode, freq_decode, freq_decode_in,
    freq_encode, name_decode, name_encode, tone_decode, tone_encode,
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

fn put_name(r: &mut [u8], len: usize, text: &str, f: Family) {
    r[..len].copy_from_slice(&name_encode(text, len, f));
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
    /// The record's number. /// Sealed: read it with the getter; it changes only through the model's safe API (`add_*`, `renumber`, `unnumber`,
    /// `assign_numbers`, `remove_*`), so a record never shares or loses a number behind the references' back.
    pub(crate) number: u16,
    pub name: String,
    pub rx_hz: u32,
    pub tx_hz: u32,
    pub dmr: bool,
    /// Raw power byte: 0 = the radio's master power, n = level n - 1.
    pub power: u8,
    /// Time-out timer in 15 s steps (JS `tot` is this x 15).
    pub tot_15s: u8,
    /// JS `tot` when it was set (by CSV import) to seconds that are not `tot_15s * 15`; the record stores
    /// `ceil(tot / 15)`, which `tot_15s` holds. `None` for a decoded channel. Not serialised; see
    /// [`Channel::tot_seconds`].
    #[serde(skip)]
    pub tot_s: Option<u16>,
    pub rx_tone: Tone,
    pub tx_tone: Tone,
    pub color_code: u8,
    pub ts2: bool,
    /// The references (sealed: read them with the getters, set them with `Codeplug::set_rx_list`, `set_contact` and
    /// `set_aprs`, which check that the record they name is there).
    pub(crate) rx_list: u8,
    pub(crate) tx_contact: u16,
    pub(crate) aprs: u8,
    /// 0..=22; a stored value above 22 decodes as 10, as in JS.
    pub squelch: u8,
    pub flags: ChannelFlags,
    pub lat: f64,
    pub lon: f64,
    /// `Some` only when the ID-override flag is set and the 24-bit ID is non-zero (JS `dmrId`).
    pub dmr_id_override: Option<u32>,
    /// DMR channels only.
    pub privacy: Option<Privacy>,
    /// Which references hold a number as read that named no record (JS keeps those as numbers, not objects). Not
    /// serialised; see [`Dangling`].
    #[serde(skip)]
    pub(crate) dangling: Dangling,
}

/// A channel's references that are numbers as read, not records (model.js `linkRefs` leaves a number no record holds
/// as that number). Such a reference is written as its number, reads `#n` in a CSV export and is reported `dangling`
/// by validate even after a record takes that number; it never follows a record (renumber, `assign_numbers`) and a
/// removal never clears it. Setting the reference (CSV import) makes it a record's again. Zone and RX-list members
/// carry the same mark per member (`Zone::dangling`, `RxList::dangling`; model.js `find` in `decode`, `remove`'s
/// identity filter), and a channel's system link carries it on its tag (channelmodes.js `decodeModes` `find`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dangling {
    pub contact: bool,
    pub rx_list: bool,
    pub aprs: bool,
}

impl Channel {
    /// The record's number (0: none yet).
    pub fn number(&self) -> u16 {
        self.number
    }

    /// The transmit contact's number (0: none).
    pub fn tx_contact(&self) -> u16 {
        self.tx_contact
    }

    /// The RX group list's number (0: none).
    pub fn rx_list(&self) -> u8 {
        self.rx_list
    }

    /// The APRS configuration's number (0: none).
    pub fn aprs(&self) -> u8 {
        self.aprs
    }

    /// Which references are numbers as read (see [`Dangling`]).
    pub fn dangling(&self) -> Dangling {
        self.dangling
    }

    /// JS `c.tot`, in seconds: `tot_s` while it still rounds up to `tot_15s`, else `tot_15s * 15`.
    pub fn tot_seconds(&self) -> u32 {
        match self.tot_s {
            Some(s) if (s as u32).div_ceil(15) == self.tot_15s as u32 => s as u32,
            _ => self.tot_15s as u32 * 15,
        }
    }

    /// model.js `newChannel()`: FM on 446.00625 MHz, colour code 1, time slot 1, everything else off, no number.
    pub fn new_js() -> Channel {
        let mut r = blank_channel();
        let hz = freq_encode(446_006_250);
        r[0x10..0x14].copy_from_slice(&hz);
        r[0x14..0x18].copy_from_slice(&hz);
        let mut c = decode_record(0, &r, true, Family::Fork).expect("a blank channel decodes");
        c.name = String::new();
        c.dmr = false;
        c.power = 0;
        c.tot_15s = 0;
        c.rx_tone = Tone::None;
        c.tx_tone = Tone::None;
        c.color_code = 1;
        c.ts2 = false;
        c.rx_list = 0;
        c.tx_contact = 0;
        c.aprs = 0;
        c.squelch = 0;
        c.flags = ChannelFlags {
            no_beep: false,
            no_eco: false,
            use_location: false,
            dmo: false,
            sfr: false,
            roam: false,
            vox: false,
            zone_skip: false,
            all_skip: false,
            rx_only: false,
            wide_25k: false,
            tone_burst: false,
            accept_bad_crc: false,
            talker_alias_ts1: 0,
            talker_alias_ts2: 0,
            sfr_a: 0,
            sfr_b: 0,
        };
        c.lat = 0.0;
        c.lon = 0.0;
        c.dmr_id_override = None;
        c.privacy = None;
        c
    }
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

/// A channel record's frequency as family `f` reads it (the fork's GHz marker included).
fn chan_freq_at(r: &[u8], off: usize, f: Family) -> Option<u32> {
    freq_decode_in([r[off], r[off + 1], r[off + 2], r[off + 3]], f)
}

/// The marker's privacy kind, `None` for default / unknown markers.
/// The record's FM squelch maximum: the fork reads 0-22 (22 open), upstream's editor 0-21 (its firmware does not read
/// the byte); a stored value above reads as 10.
pub fn squelch_max(f: Family) -> u8 {
    match f {
        Family::Fork => FM_SQUELCH_OPEN,
        Family::Upstream => 21,
    }
}

/// The fork's DMR privacy marker at record 0x34 (upstream has none: its decoder never calls this).
pub(crate) fn privacy_kind(r: &[u8]) -> Option<PrivacyKind> {
    let marker = u16le(r, 0x34);
    if marker == DMR_AES128_TX {
        return Some(PrivacyKind::Aes128);
    }
    PrivacyKind::from_u16(marker.wrapping_sub(DMR_PRIV_BASE))
}

/// `None` when either frequency fails to decode (an erased or broken record).
pub fn decode_channel(number: u16, r: &[u8; CH_SIZE], f: Family) -> Option<Channel> {
    decode_record(number, r, true, f)
}

/// A VFO record (records.js `decodeChannel(r)`, `memory` false): no DMR privacy, and the receive-only bit as
/// stored (bytes 0x34..0x37 hold the VFO's offset and step). Its number is 0.
pub fn decode_vfo(r: &[u8; CH_SIZE], f: Family) -> Option<Channel> {
    decode_record(0, r, false, f)
}

fn decode_record(number: u16, r: &[u8; CH_SIZE], memory: bool, f: Family) -> Option<Channel> {
    // upstream reads no DMR privacy marker (record 0x34 is the fork's), squelch 0-21 and SFR B without bits 6-4
    let fork = f == Family::Fork;
    let rx_hz = chan_freq_at(r, 0x10, f)?;
    let tx_hz = chan_freq_at(r, 0x14, f)?;
    let (l1, f1, f4) = (r[0x26], r[0x30], r[0x33]);
    let dmr = r[0x18] == 1;
    let kind = if fork { privacy_kind(r) } else { None };
    let id = ((r[0x27] as u32) << 16) | ((r[0x28] as u32) << 8) | r[0x29] as u32;
    let b2a = r[0x2A];
    Some(Channel {
        number,
        name: name_decode(&r[0..16], f),
        rx_hz,
        tx_hz,
        dmr,
        power: r[0x19],
        tot_15s: r[0x1B],
        tot_s: None,
        rx_tone: tone_decode(u16le(r, 0x20)),
        tx_tone: tone_decode(u16le(r, 0x22)),
        color_code: r[0x2C] & 0x0F,
        ts2: r[0x31] & 0x40 != 0,
        rx_list: r[0x2B],
        tx_contact: u16le(r, 0x2E),
        aprs: r[0x2D],
        squelch: if r[0x37] <= squelch_max(f) {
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
            rx_only: f4 & 0x04 != 0 && !(fork && memory && dmr && u16le(r, 0x34) == DMR_AES128_TX),
            wide_25k: f4 & 0x02 != 0,
            tone_burst: b2a != 0xFF && b2a & 0x40 != 0,
            accept_bad_crc: b2a & 0x30 == 0x20,
            talker_alias_ts1: f1 & 0x03,
            talker_alias_ts2: (f1 >> 2) & 0x03,
            sfr_a: r[0x25],
            sfr_b: b2a & if fork { 0xBF } else { 0x8F },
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
        dangling: Dangling::default(),
    })
}

/// Write a channel's fields onto its stored record (a blank one if the stored record does not
/// decode). Bits no field owns survive. records.js encodeChannel(c, r, memory = true).
pub fn encode_channel(c: &Channel, stored: &[u8; CH_SIZE], f: Family) -> [u8; CH_SIZE] {
    encode_record(c, stored, true, f)
}

/// A VFO record written over `stored` (records.js `encodeChannel(c, r)`, `memory` false): bytes 0x34..0x37 (the
/// VFO's offset and step) are never touched, and `privacy` is ignored.
pub fn encode_vfo(c: &Channel, stored: &[u8; CH_SIZE], f: Family) -> [u8; CH_SIZE] {
    encode_record(c, stored, false, f)
}

fn encode_record(c: &Channel, stored: &[u8; CH_SIZE], memory: bool, fam: Family) -> [u8; CH_SIZE] {
    // upstream has no DMR memory extension: privacy is never written (the bytes stay as stored)
    let memory = memory && fam == Family::Fork;
    let mut r = *stored;
    if chan_freq_at(&r, 0x10, fam).is_none() {
        r = blank_channel();
    }
    let f = &c.flags;
    r[0..16].copy_from_slice(&name_encode(&c.name, 16, fam));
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
    r[0x37] = c.squelch.min(squelch_max(fam));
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
    if fam == Family::Upstream {
        // bits 5-4 always written: never 0xFF (records.js encodeChannel at dd35ee19e)
        r[0x2A] = (f.sfr_b & 0x8F)
            | if f.tone_burst { 0x40 } else { 0 }
            | if f.accept_bad_crc { 0x20 } else { 0 };
        return r;
    }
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
    /// The slot the zone was read from or last written at (JS `z.slot`); `None` for a zone not yet written.
    /// Sealed: `encode_in_place` sets it.
    pub(crate) slot: Option<u8>,
    pub name: String,
    /// Sealed: set with `Codeplug::set_zone_channels` (every member a channel) or `Codeplug::set_zone_members`
    /// (which can keep a dangling member).
    pub(crate) channels: Vec<u16>,
    /// Parallel to `channels`: the members that are numbers as read, naming no channel (see [`Dangling`]). A
    /// missing entry is false. Not serialised.
    #[serde(skip)]
    pub(crate) dangling: Vec<bool>,
}

impl Zone {
    /// model.js `newZone`: a zone with a name, no channels and no slot yet.
    pub fn new(name: &str) -> Zone {
        Zone {
            slot: None,
            name: name.to_string(),
            channels: Vec::new(),
            dangling: Vec::new(),
        }
    }

    /// The slot it was read from or last written at.
    pub fn slot(&self) -> Option<u8> {
        self.slot
    }

    /// Its channels, by number.
    pub fn channels(&self) -> &[u16] {
        &self.channels
    }

    /// Parallel to [`Zone::channels`]: which members are numbers as read (a missing entry is false).
    pub fn dangling(&self) -> &[bool] {
        &self.dangling
    }
}

/// Channels per zone record: 80 when the layout byte at `ZONE_LAYOUT` is <= 0x04, else 16.
pub fn zone_is_80(layout_byte: u8) -> bool {
    layout_byte <= 0x04
}

/// A zone record: 0xB0 bytes (80 channels) or 0x30 (16). Returns `None` for an unused slot
/// (first byte 0x00 or 0xFF, model.js:77) or a buffer shorter than the layout; the channel list ends at the first 0.
pub fn decode_zone(slot: u8, rec: &[u8], eighty: bool, f: Family) -> Option<Zone> {
    let per = if eighty { 80 } else { 16 };
    if rec.len() < 16 + 2 * per || rec[0] == 0x00 || rec[0] == 0xFF {
        return None;
    }
    let channels = (0..per)
        .map(|i| u16le(rec, 16 + 2 * i))
        .take_while(|&n| n != 0)
        .collect();
    Some(Zone {
        slot: Some(slot),
        name: name_decode(&rec[0..16], f),
        channels,
        dangling: Vec::new(),
    })
}

/// The 80-channel layout: name, channel numbers, zeros after the last (encodeZone). The stored
/// record is not consulted: the whole 0xB0 bytes are rewritten.
pub fn encode_zone(z: &Zone, _stored: &[u8; ZONE_RECORD], f: Family) -> [u8; ZONE_RECORD] {
    let mut r = [0u8; ZONE_RECORD];
    put_name(&mut r, 16, &z.name, f);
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
    /// Sealed: read it with the getter; it changes only through the model's safe API (`add_*`, `renumber`, `unnumber`,
    /// `assign_numbers`, `remove_*`), so a record never shares or loses a number behind the references' back.
    pub(crate) number: u16,
    pub name: String,
    /// 24-bit DMR ID; 0xFFFFFF for an All Call.
    pub id: u32,
    pub call: CallType,
    /// `None` = no time slot (JS `timeslot` 0).
    pub ts: Option<u8>,
    /// Bytes 0x15-0x16, kept as read (not a model field).
    pub raw_ring: [u8; 2],
}

impl Contact {
    /// model.js `newContact()`: a group call with no name, ID or number.
    pub fn new_js() -> Contact {
        Contact {
            number: 0,
            name: String::new(),
            id: 0,
            call: CallType::Group,
            ts: None,
            raw_ring: [0, 0],
        }
    }

    /// The record's number (0: none yet).
    pub fn number(&self) -> u16 {
        self.number
    }
}

/// `None` for an empty slot: first byte 0xFF, type above 2, or a malformed / zero ID.
pub fn decode_contact(number: u16, r: &[u8; CONTACT_SIZE], f: Family) -> Option<Contact> {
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
        name: name_decode(&r[0..16], f),
        id,
        call,
        ts,
        raw_ring: [r[0x15], r[0x16]],
    })
}

pub fn encode_contact(c: &Contact, stored: &[u8; CONTACT_SIZE], f: Family) -> [u8; CONTACT_SIZE] {
    let mut r = *stored;
    let was = decode_contact(c.number, stored, f);
    put_name(&mut r, 16, &c.name, f);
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
    /// Sealed: read it with the getter; it changes only through the model's safe API (`add_*`, `renumber`, `unnumber`,
    /// `assign_numbers`, `remove_*`), so a record never shares or loses a number behind the references' back.
    pub(crate) number: u8,
    pub name: String,
    /// Sealed: set with `Codeplug::set_members` (every member a contact) or `Codeplug::set_rx_members`
    /// (which can keep a dangling member).
    pub(crate) members: Vec<u16>,
    /// Parallel to `members`: the members that are numbers as read, naming no contact (see [`Dangling`]). A
    /// missing entry is false. Not serialised.
    #[serde(skip)]
    pub(crate) dangling: Vec<bool>,
}

impl RxList {
    /// A list with a name, no members and no number.
    pub fn new(name: &str) -> RxList {
        RxList {
            number: 0,
            name: name.to_string(),
            members: Vec::new(),
            dangling: Vec::new(),
        }
    }

    /// The record's number (0: none yet).
    pub fn number(&self) -> u8 {
        self.number
    }

    /// Its contacts, by number.
    pub fn members(&self) -> &[u16] {
        &self.members
    }

    /// Parallel to [`RxList::members`]: which members are numbers as read (a missing entry is false).
    pub fn dangling(&self) -> &[bool] {
        &self.dangling
    }
}

/// Whether member `i` of a list whose dangling marks are `marks` is a number as read.
pub fn member_dangling(marks: &[bool], i: usize) -> bool {
    marks.get(i).copied().unwrap_or(false)
}

/// `count_byte` is the byte at `LIST_COUNTS + number - 1`: 0 and 0xFF mean unused; otherwise
/// the record holds `count - 1` members (max 32), ending early at a 0 or a number above 1024.
pub fn decode_rx_list(
    number: u8,
    count_byte: u8,
    rec: &[u8; LIST_SIZE],
    f: Family,
) -> Option<RxList> {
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
        name: name_decode(&rec[0..16], f),
        members,
        dangling: Vec::new(),
    })
}

/// The whole 80 bytes are rewritten (encodeList). The count byte is `members.len() + 1`.
pub fn encode_rx_list(l: &RxList, _stored: &[u8; LIST_SIZE], f: Family) -> [u8; LIST_SIZE] {
    let mut r = [0u8; LIST_SIZE];
    put_name(&mut r, 16, &l.name, f);
    for (i, &n) in l.members.iter().take(32).enumerate() {
        put16(&mut r, 16 + 2 * i, n);
    }
    r
}

// --- DTMF contacts (7.3.7) ---

pub const DTMF_CONTACTS: usize = 0x2F88;
pub const DTMF_SIZE: usize = 32;
pub const MAX_DTMF: u8 = 63;
const DTMF: &[u8; 16] = b"0123456789ABCD*#";

/// A DTMF contact (records.js `decodeDtmf`; JS `m.dtmfContacts[]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DtmfContact {
    /// 1..=63; 0 (JS null) or above 63 is no number yet. /// Sealed: read it with the getter; it changes only through the model's safe API (`add_*`, `renumber`, `unnumber`,
    /// `assign_numbers`, `remove_*`), so a record never shares or loses a number behind the references' back.
    pub(crate) number: u8,
    pub name: String,
    pub code: String,
}

impl DtmfContact {
    /// A DTMF contact with a name and code and no number.
    pub fn new(name: &str, code: &str) -> DtmfContact {
        DtmfContact {
            number: 0,
            name: name.to_string(),
            code: code.to_string(),
        }
    }

    /// The record's number (0: none yet).
    pub fn number(&self) -> u8 {
        self.number
    }
}

/// records.js `decodeDtmf`: `None` for an empty slot (first byte 0xFF or 0x00). The code ends at the first byte
/// above 15.
pub fn decode_dtmf(number: u8, r: &[u8; DTMF_SIZE], f: Family) -> Option<DtmfContact> {
    if r[0] == 0xFF || r[0] == 0x00 {
        return None;
    }
    let code = r[16..32]
        .iter()
        .take_while(|&&c| c < 16)
        .map(|&c| DTMF[c as usize] as char)
        .collect();
    Some(DtmfContact {
        number,
        name: name_decode(&r[0..16], f),
        code,
    })
}

/// records.js `encodeDtmf`: the name, then the code's digits (characters outside `0-9A-D*#` dropped, at most 16),
/// 0xFF after them.
pub fn encode_dtmf(d: &DtmfContact, stored: &[u8; DTMF_SIZE], f: Family) -> [u8; DTMF_SIZE] {
    let mut r = *stored;
    put_name(&mut r, 16, &d.name, f);
    r[16..32].fill(0xFF);
    let mut n = 0;
    for ch in d.code.to_uppercase().chars() {
        if let Some(v) = DTMF.iter().position(|&x| x as char == ch)
            && n < 16
        {
            r[16 + n] = v as u8;
            n += 1;
        }
    }
    r
}

/// records.js `validDtmf`: 1..16 of `0-9A-D*#`, either case.
pub fn valid_dtmf(code: &str) -> bool {
    (1..=16).contains(&code.chars().count())
        && code
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c.to_ascii_uppercase(), 'A'..='D' | '*' | '#'))
}

// --- APRS configurations (7.3.8) ---

pub const APRS_BASE: usize = 0x1588;
pub const APRS_SIZE: usize = 0x40;
pub const MAX_APRS: u8 = 8;
const APRS_MAGIC: u16 = 0x4153;

/// An APRS configuration (records.js `decodeAprs`; JS `m.aprs[]`). Field names are the JS's in snake case.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AprsConfig {
    /// 1..=8; 0 (JS null) or above 8 is no number yet. /// Sealed: read it with the getter; it changes only through the model's safe API (`add_*`, `renumber`, `unnumber`,
    /// `assign_numbers`, `remove_*`), so a record never shares or loses a number behind the references' back.
    pub(crate) number: u8,
    pub name: String,
    pub ssid: u8,
    pub lat: f64,
    pub lon: f64,
    pub path1: String,
    pub path2: String,
    /// One character as read (JS `String.fromCharCode(byte)`); written as its low byte, `/` when empty.
    pub sym_table: String,
    /// As `sym_table`; `>` when empty.
    pub sym_code: String,
    pub comment: String,
    /// 0 = none.
    pub tx_hz: u32,
    pub baud300: bool,
    pub use_fixed: bool,
    pub qsy: bool,
    pub silent: bool,
    pub ambiguity: u8,
}

impl AprsConfig {
    /// The record's number (0: none yet).
    pub fn number(&self) -> u8 {
        self.number
    }

    /// csv.js `TABLES.aprs.create()`: a new configuration with no number.
    pub fn new_config() -> AprsConfig {
        AprsConfig {
            number: 0,
            name: String::new(),
            ssid: 0,
            lat: 0.0,
            lon: 0.0,
            path1: String::new(),
            path2: String::new(),
            sym_table: "/".to_string(),
            sym_code: ">".to_string(),
            comment: String::new(),
            tx_hz: 0,
            baud300: false,
            use_fixed: false,
            qsy: false,
            silent: false,
            ambiguity: 0,
        }
    }
}

fn get_path(r: &[u8], off: usize, f: Family) -> String {
    let call = name_decode(&r[off..off + 6], f);
    let call = call.trim_end_matches(' ');
    if call.is_empty() {
        return String::new();
    }
    let ssid = r[off + 6];
    if (1..=15).contains(&ssid) {
        format!("{call}-{ssid}")
    } else {
        call.to_string()
    }
}

fn put_path(r: &mut [u8], off: usize, text: &str) {
    let up = text.to_uppercase();
    let mut parts = up.split('-');
    let call: Vec<u16> = parts.next().unwrap_or("").encode_utf16().collect();
    let ssid = parts.next();
    r[off..off + 6].fill(0x20);
    for (i, &c) in call.iter().take(6).enumerate() {
        r[off + i] = (c & 0x7F) as u8;
    }
    // JS Number(ssid): undefined is NaN
    let s = ssid.and_then(crate::csv::js_number);
    r[off + 6] = match s {
        Some(s) if (1.0..=15.0).contains(&s) && s.fract() == 0.0 => s as u8,
        _ => 0,
    };
}

fn latin1(b: u8) -> String {
    char::from(b).to_string()
}

/// The low byte of a one-character field's first UTF-16 unit (JS `(s || dflt).charCodeAt(0) & 0xFF`).
fn char_byte(s: &str, dflt: u8) -> u8 {
    s.encode_utf16().next().map_or(dflt, |c| c as u8)
}

/// records.js `decodeAprs`: `None` for an empty slot (first byte 0xFF or 0x00, or neither magic, the current
/// 0x4153 or the old 0x4152 whose ambiguity sits in bits 4..6).
pub fn decode_aprs(number: u8, r: &[u8; APRS_SIZE], f: Family) -> Option<AprsConfig> {
    let magic = u16le(r, 0x3E);
    if r[0] == 0xFF || r[0] == 0x00 || (magic != APRS_MAGIC && magic != APRS_MAGIC - 1) {
        return None;
    }
    let flags = r[0x3D];
    let amb = if magic == APRS_MAGIC {
        flags >> 5
    } else {
        (flags >> 4) & 7
    };
    Some(AprsConfig {
        number,
        name: name_decode(&r[0..8], f),
        ssid: if r[0x08] <= 15 { r[0x08] } else { 0 },
        lat: coord_decode(r[0x09], r[0x0A], r[0x0B]),
        lon: coord_decode(r[0x0C], r[0x0D], r[0x0E]),
        path1: get_path(r, 0x0F, f),
        path2: get_path(r, 0x16, f),
        sym_table: latin1(r[0x1D]),
        sym_code: latin1(r[0x1E]),
        comment: name_decode(&r[0x1F..0x1F + 23], f),
        tx_hz: freq_at(r, 0x37).unwrap_or(0),
        baud300: flags & 0x01 != 0,
        use_fixed: flags & 0x02 != 0,
        qsy: flags & 0x04 != 0,
        silent: flags & 0x08 != 0,
        ambiguity: amb.min(4),
    })
}

/// records.js `encodeAprs`: always the current layout (an old 0x4152 record is upgraded). The location, the
/// paths and the comment are rewritten only when they differ from the record as stored (a record that does not
/// decode starts from zeros).
pub fn encode_aprs(a: &AprsConfig, stored: &[u8; APRS_SIZE], f: Family) -> [u8; APRS_SIZE] {
    let mut r = *stored;
    let was = decode_aprs(a.number, stored, f);
    if was.is_none() {
        r.fill(0);
    }
    put_name(&mut r, 8, &a.name, f);
    r[0x08] = a.ssid & 0x0F;
    if was
        .as_ref()
        .is_none_or(|w| w.lat != a.lat || w.lon != a.lon)
    {
        r[0x09..0x0C].copy_from_slice(&coord_encode(a.lat));
        r[0x0C..0x0F].copy_from_slice(&coord_encode(a.lon));
    }
    if was.as_ref().is_none_or(|w| w.path1 != a.path1) {
        put_path(&mut r, 0x0F, &a.path1);
    }
    if was.as_ref().is_none_or(|w| w.path2 != a.path2) {
        put_path(&mut r, 0x16, &a.path2);
    }
    r[0x1D] = char_byte(&a.sym_table, b'/');
    r[0x1E] = char_byte(&a.sym_code, b'>');
    if was.as_ref().is_none_or(|w| w.comment != a.comment) {
        r[0x1F..0x1F + 24].copy_from_slice(&name_encode(&a.comment, 24, f));
    }
    if a.tx_hz != 0 {
        r[0x37..0x3B].copy_from_slice(&freq_encode(a.tx_hz));
    } else {
        r[0x37..0x3B].fill(0);
    }
    r[0x3D] = (a.baud300 as u8)
        | if a.use_fixed { 2 } else { 0 }
        | if a.qsy { 4 } else { 0 }
        | if a.silent { 8 } else { 0 }
        | ((a.ambiguity & 7) << 5);
    put16(&mut r, 0x3E, APRS_MAGIC);
    r
}

/// model.js `same(have, a, keys)` for an APRS configuration: every key equal, numbers within 0.00005.
pub fn same_aprs(have: &AprsConfig, a: &AprsConfig) -> bool {
    let near = |x: f64, y: f64| x == y || (x - y).abs() < 0.00005;
    have.name == a.name
        && have.ssid == a.ssid
        && near(have.lat, a.lat)
        && near(have.lon, a.lon)
        && have.path1 == a.path1
        && have.path2 == a.path2
        && have.sym_table == a.sym_table
        && have.sym_code == a.sym_code
        && have.comment == a.comment
        && have.tx_hz == a.tx_hz
        && have.baud300 == a.baud300
        && have.use_fixed == a.use_fixed
        && have.qsy == a.qsy
        && have.silent == a.silent
        && have.ambiguity == a.ambiguity
}
