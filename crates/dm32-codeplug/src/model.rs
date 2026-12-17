//! The codeplug model: `decode(&Image, Family) -> Codeplug` and `encode(&Codeplug) -> Image` (port of
//! model.js `decode` / `encode`, plus the channel-tag and settings-area parts of channelmodes.js:
//! tags, and systems with their entries, secrets and the kinds' settings in `systems`).
//!
//! `encode` clones the image the model came from and rewrites only what the model says changed:
//! a record whose decoded value differs from what is stored, the bank bitmaps, the packed zone
//! table, the VFOs, the DTMF contacts, the APRS configurations, and the settings area when an entry
//! changed. Everything the model does not carry (the general settings' keys, boot images) stays exactly as in
//! `base`.
//!
//! Where the web app is lossy by design, so is this: a set bitmap bit over a record that does not
//! decode is cleared, sparse zone slots are packed, a 16-channel zone table is rewritten in the
//! 80-channel layout, a tag that is no longer live is dropped from the settings area, and the
//! last-used-channel table (`LUCZ`) is clamped. As in JS, `LUCZ` holds numbers and indices, not
//! references: a zone's last-used index stays an index into the zone (whose members follow their
//! channels), and the All Channels last-used channel does not follow a renumbered channel — it is
//! reset when no channel is at its number (`fixLucz`; the `renumber_lucz` golden).
//!
//! Editing (the methods on [`Codeplug`] under "editing"): references are numbers here, where the web
//! app holds the referenced objects, so `renumber` and `assign_numbers` remap every reference a JS
//! object reference would follow, and `remove_*` clear them as `remove()` / `removeModes` do. A
//! reference to a number no record holds (a number as read) stays that number, as in JS. A channel's contact, RX
//! list and APRS references remember being such a number (`Channel::dangling`), so a record that later takes the
//! number does not take them: they are not remapped, cleared or resolved to it, as JS's numbers are not. Zone and
//! RX-list members carry the same mark per member (`Zone::dangling`, `RxList::dangling`), and a tag's system link
//! its own (`ChannelEntry::system_dangling`).

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::Serialize;

use crate::family::Family;
use crate::fields::{bcd_id_decode, bcd_id_encode, name_decode, name_encode};
use crate::image::Image;
use crate::keyring::{self, Key, KeyAlg, Keyring};
use crate::kv::{
    AreaFull, AreaState, KV_ADDR, KV_SIZE, KvArea, dedupe, encode_area, get_value, parse_area,
};
use crate::modes::{FieldsMismatch, Params, ParamsMismatch, kind_codec};
use crate::records::{
    APRS_BASE, APRS_SIZE, AprsConfig, CH_SIZE, CONTACT_SIZE, CONTACTS, Channel, Contact,
    DTMF_CONTACTS, DTMF_SIZE, Dangling, DtmfContact, LIST_COUNTS, LIST_SIZE, LISTS, MAX_APRS,
    MAX_CHANNELS, MAX_CONTACTS, MAX_DTMF, MAX_RX_LISTS, MAX_ZONES, RxList, VFO, ZONE_BITMAP,
    ZONE_DATA, ZONE_LAYOUT, ZONE_RECORD, Zone, channel_offset, decode_aprs, decode_channel,
    decode_contact, decode_dtmf, decode_rx_list, decode_vfo, decode_zone, encode_aprs,
    encode_channel, encode_contact, encode_dtmf, encode_rx_list, encode_vfo, encode_zone,
    member_dangling, same_aprs, zone_is_80,
};
use crate::systems::{
    self, Entries, FallbackRef, KindSettings, System, check_of, control_channel, fallback_out,
    fallback_ref,
};
use crate::tags::{Kind, TAG_BASE_OWN, TAG_FALLBACK, TAG_KEY_BASE, TAG_TX, parse_tag, tag_is_live};

pub(crate) const GENERAL: usize = 0xE0;
pub(crate) const BOOT_TEXT: usize = 0x7540;
const LUCZ: usize = 0x6000;
/// Tags are keys `0x0400 .. 0x0400 + 1024` (channelmodes.js `MODE_LIMITS.tags`).
const TAG_KEYS: u16 = 1024;
/// Tag flag bits a writer preserves as found: `0xF0 | reserved 0x08`.
const TAG_KEEP: u8 = 0xF8;

/// The general settings 3a models (records.js `decodeGeneral`'s record-backed fields).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct General {
    /// JS `radioName` (8 characters).
    pub callsign: String,
    /// `None` when unset or malformed (JS 0).
    pub dmr_id: Option<u32>,
    pub group_hang: u8,
    pub private_hang: u8,
    pub boot_line1: String,
    pub boot_line2: String,
}

/// A channel and, when the settings area holds a live tag for it, its kind (channelmodes.js's fields on a channel:
/// `kind`, `system`, `tagTx`, `baseOwn`, `fallback`, the kind's flags, `params`, `tagRaw`).
///
/// The kind and its tag are sealed: read them with the accessors, change them through [`Codeplug::set_kind`],
/// [`Codeplug::set_params`], [`Codeplug::set_system`] and [`Codeplug::set_fallback`], which keep the record the safe
/// stand-in the web app keeps (`setKind`, `standIn`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ChannelEntry {
    #[serde(flatten)]
    pub channel: Channel,
    /// `Some` only for a live tag of a known kind; otherwise `None` and the base mode shows.
    kind: Option<Kind>,
    /// The kind's state, for any live tag (an unknown kind too, which JS keeps as a kind). Not serialised.
    #[serde(skip)]
    tag: Option<TagState>,
}

/// channelmodes.js's per-channel mode fields (`decodeModes` :143-151, `setKind` :186-205).
#[derive(Clone, Debug, PartialEq)]
struct TagState {
    /// JS `c.kind`: the kind id, known or not.
    id: u8,
    /// JS `c.system`: a system by its number (1..=255), or a number no system holds (as read); `None` is JS null.
    system: Option<u8>,
    /// JS `typeof c.system === "number"`: `system` is a number as read, not a system (it never follows one).
    system_dangling: bool,
    /// JS `tagTx`.
    tx: bool,
    /// JS `baseOwn`: the record stands on its own (no stand-in).
    base_own: bool,
    /// The kind's named flag `noFallback` (JS `module.flags`; T3 and P25T).
    no_fallback: bool,
    /// JS `c.fallback`.
    fallback: Option<FallbackRef>,
    /// JS `c.params`: the kind's decoded parameters; `None` for a kind this crate does not know.
    params: Option<Params>,
    /// JS `tagRaw`: the tag as read (`None` for a kind set here).
    raw: Option<Vec<u8>>,
    /// The family whose kind registry `id` is read with (the model's).
    family: Family,
}

impl ChannelEntry {
    /// A plain channel: no tag.
    pub fn plain(channel: Channel) -> ChannelEntry {
        ChannelEntry {
            channel,
            kind: None,
            tag: None,
        }
    }

    /// The channel's kind: `Some` for a known kind only (an unknown kind shows its base mode).
    pub fn kind(&self) -> Option<Kind> {
        self.kind
    }

    /// JS `c.kind` truthy: the kind id of any live tag (an unknown one included).
    pub fn kind_id(&self) -> Option<u8> {
        self.tag.as_ref().map(|t| t.id)
    }

    /// The tag as stored when the model was decoded (JS `tagRaw`); `None` for a plain channel or a kind set since.
    pub fn tag(&self) -> Option<&[u8]> {
        self.tag.as_ref().and_then(|t| t.raw.as_deref())
    }

    /// The channel's kind for a read-only Kind column: the kind's short name (modes.js `short`: `T3`, `P25`, `P25T`,
    /// `NXDN`, `AES`, ...), `kind N` for a live tag of a kind the family does not know, empty for a plain channel.
    pub fn kind_label(&self) -> String {
        match (self.kind, self.kind_id()) {
            (Some(k), _) => k.short_name().to_string(),
            (None, Some(id)) => format!("kind {id}"),
            (None, None) => String::new(),
        }
    }

    /// The codec of the channel's kind in its model's family (`None` for a plain channel or a kind the family does not
    /// know).
    pub fn codec(&self) -> Option<&'static dyn crate::modes::KindCodec> {
        self.tag.as_ref().and_then(|t| kind_codec(t.id, t.family))
    }

    /// The kind's decoded parameters (`None` for a plain channel or an unknown kind).
    pub fn params(&self) -> Option<&Params> {
        self.tag.as_ref().and_then(|t| t.params.as_ref())
    }

    /// JS `tagTx`: a channel of a kind may transmit (false for a plain channel).
    pub fn tag_tx(&self) -> bool {
        self.tag.as_ref().is_some_and(|t| t.tx)
    }

    /// JS `baseOwn`: the base record stands on its own.
    pub fn base_own(&self) -> bool {
        self.tag.as_ref().is_some_and(|t| t.base_own)
    }

    /// JS `noFallback` (T3, P25T).
    pub fn no_fallback(&self) -> bool {
        self.tag.as_ref().is_some_and(|t| t.no_fallback)
    }

    /// JS `c.system`: the system's number (1..=255), which may name no system (a number as read).
    pub fn system(&self) -> Option<u8> {
        self.tag.as_ref().and_then(|t| t.system)
    }

    /// JS `typeof c.system === "number"`: the system link is a number as read, which no system answered when it was
    /// read (or set), and which never follows a system that later takes the number.
    pub fn system_dangling(&self) -> bool {
        self.tag.as_ref().is_some_and(|t| t.system_dangling)
    }

    /// JS `c.fallback`.
    pub fn fallback(&self) -> Option<FallbackRef> {
        self.tag.as_ref().and_then(|t| t.fallback)
    }

    /// channelmodes.js `setKind(m, c, 0, mode)`: the kind's fields dropped; transmit allowed carries over as the
    /// record's receive-only bit (never for a kind without frequencies of its own, whose record holds its system's).
    fn clear_kind(&mut self, dmr: bool) {
        if let Some(t) = self.tag.take() {
            let no_own = kind_codec(t.id, t.family).is_some_and(|c| !c.own_freqs());
            self.channel.flags.rx_only = !t.tx || (!t.base_own && no_own);
        }
        self.kind = None;
        self.channel.dmr = dmr;
    }

    /// channelmodes.js `setKind(m, c, 0, mode)` on a channel that need not be in a model (CSV import's working copy).
    pub(crate) fn js_set_plain(&mut self, dmr: bool) {
        self.clear_kind(dmr);
    }

    /// channelmodes.js `setKind(m, c, kind)` (`kind` known, not 0) on a channel that need not be in a model: a kind
    /// the channel already has changes nothing; else the old kind's fields go, the module's new parameters come, it
    /// transmits when the module does by default and the channel did, T3 and P25T link the first system of their
    /// type in `systems`, and the record becomes the safe stand-in.
    pub(crate) fn js_set_kind(
        &mut self,
        id: u8,
        systems: &[System],
        f: Family,
    ) -> Result<(), EditError> {
        let codec = kind_codec(id, f).ok_or(EditError::UnknownKind(id))?;
        if self.kind_id() == Some(id) {
            return Ok(());
        }
        let system = codec
            .system_type()
            .filter(|_| !codec.optional_system())
            .and_then(|ty| systems.iter().find(|s| s.type_id == ty).map(|s| s.number));
        let tx = match self.tag.as_ref() {
            Some(t) => t.tx,
            None => !self.channel.flags.rx_only,
        };
        self.clear_kind(true);
        self.kind = Some(Kind::from_id(id, f));
        let t = TagState {
            id,
            system,
            system_dangling: false,
            tx: codec.default_tx() && tx,
            base_own: false,
            no_fallback: false,
            fallback: None,
            params: Some(codec.new_params()),
            raw: None,
            family: f,
        };
        stand_in(&mut self.channel, &t, systems);
        self.tag = Some(t);
        Ok(())
    }

    /// JS `c.tagTx = tx` on a channel of a kind (nothing on a plain one).
    pub(crate) fn set_tag_tx(&mut self, tx: bool) {
        if let Some(t) = self.tag.as_mut() {
            t.tx = tx;
        }
    }

    /// JS `c.baseOwn = on` on a channel of a kind (nothing on a plain one).
    #[cfg_attr(not(feature = "test-util"), allow(dead_code))]
    pub(crate) fn set_base_own(&mut self, on: bool) {
        if let Some(t) = self.tag.as_mut() {
            t.base_own = on;
        }
    }

    /// The kind's parameters, to edit in place (`None` for a plain channel or an unknown kind).
    pub(crate) fn params_mut(&mut self) -> Option<&mut Params> {
        self.tag.as_mut().and_then(|t| t.params.as_mut())
    }
}

/// A decoded codeplug.
///
/// # Sealed
///
/// The records refer to each other by number, so the tables (`channels`, `zones`, `contacts`, `rx_lists`,
/// `dtmf_contacts`, `aprs`, `systems`, `keyring`), every record's number and every reference field are **private**:
/// read them through the accessors ([`Codeplug::channels`], [`crate::records::Channel::number`], ...) and change them
/// only through the safe API: `add_*`, `remove_*`, `edit_*` (which cannot move a number or a reference), `renumber`,
/// `unnumber`, `assign_numbers`, the reference setters and the keyring's (`add_key`, `set_key_slot`, `set_key_id`).
/// The reference setters (`set_contact`, `set_rx_list`, `set_aprs`, `set_members`, `set_zone_channels`,
/// `set_system`, `set_fallback`, `set_system_fallback`) take only a record the model holds: none of them can make a
/// dangling reference (a number as read, which only `decode` makes) or a fallback `Number` other than the one already
/// there. The settings area as stored (`kv`), the orphan entries and a system's raw records are read-only
/// ([`Codeplug::kv`], [`Codeplug::kv_state`], [`Codeplug::orphan_entries`]). The integrity pass
/// ([`crate::integrity`], run by `encode_checked`) stays as a backstop.
///
/// A direct write does not compile:
///
/// ```compile_fail,E0616
/// # use dm32_codeplug::{Family, image::Image, model::{ChannelEntry, decode}, records::Channel};
/// let mut cp = decode(&Image::blank(), Family::Fork);
/// cp.channels.push(ChannelEntry::plain(Channel::new_js()));
/// ```
///
/// ```compile_fail,E0616
/// # use dm32_codeplug::records::Channel;
/// let mut ch = Channel::new_js();
/// ch.number = 5;
/// ```
///
/// ```compile_fail,E0616
/// # use dm32_codeplug::keyring::{Key, KeyAlg};
/// let mut k = Key::new(KeyAlg::Dmr128, 1, 0, "");
/// k.slot = Some(0x400);
/// ```
///
/// ```compile_fail,E0616
/// # use dm32_codeplug::records::Zone;
/// let mut z = Zone::new("Z");
/// z.channels.push(1);
/// ```
///
/// ```compile_fail,E0616
/// # use dm32_codeplug::records::RxList;
/// let mut l = RxList::new("L");
/// l.members.push(999);
/// ```
///
/// ```compile_fail,E0616
/// # use dm32_codeplug::systems::{FallbackRef, System};
/// let mut s = System::new(1, "T3").unwrap();
/// s.fallback = Some(FallbackRef::Channel(999));
/// ```
///
/// ```compile_fail,E0616
/// # use dm32_codeplug::{Family, image::Image, model::decode};
/// let mut cp = decode(&Image::blank(), Family::Fork);
/// cp.kv.entries.push((0x1900, vec![0xFF; 37]));
/// ```
///
/// ```compile_fail,E0616
/// # use dm32_codeplug::{Family, image::Image, model::decode};
/// let mut cp = decode(&Image::blank(), Family::Fork);
/// cp.orphan_entries.clear();
/// ```
///
/// while the safe API does:
///
/// ```
/// # use dm32_codeplug::{Family, image::Image, model::decode, records::Channel};
/// let mut cp = decode(&Image::blank(), Family::Fork);
/// let n = cp.add_channel(Channel::new_js()).unwrap();
/// cp.edit_channel(n, |ch| ch.name = "Simplex".into()).unwrap();
/// assert_eq!(cp.channels()[0].channel.number(), n);
/// ```
#[derive(Clone, Serialize)]
pub struct Codeplug {
    pub general: General,
    pub(crate) channels: Vec<ChannelEntry>,
    pub(crate) zones: Vec<Zone>,
    pub(crate) contacts: Vec<Contact>,
    pub(crate) rx_lists: Vec<RxList>,
    /// The DTMF contacts (JS `m.dtmfContacts`).
    pub(crate) dtmf_contacts: Vec<DtmfContact>,
    /// The APRS configurations (JS `m.aprs`); a channel's `aprs` refers to one by number.
    pub(crate) aprs: Vec<AprsConfig>,
    /// Trunking systems by number, with their entries (channelmodes.js `m.systems`).
    pub(crate) systems: Vec<System>,
    /// Entry records no system owns, kept as stored (JS `m.orphanEntries`); one whose system
    /// byte names a system the model has is dropped on encode. Read-only: [`Codeplug::orphan_entries`].
    pub(crate) orphan_entries: Vec<Vec<u8>>,
    /// The kinds' radio-wide settings records (JS `m.modeSettings`).
    pub kind_settings: KindSettings,
    /// The radio's own keyring (JS `m.keyring`); the keys' bytes are private to `Key` and never serialised.
    pub(crate) keyring: Keyring,
    /// The two VFO records (JS `m.vfo`), `None` when one does not decode. Only their references
    /// are edited here (by `remove_*` and `renumber`); not serialised.
    #[serde(skip)]
    vfo: [Option<Channel>; 2],
    /// The settings area as stored, carried untouched unless an entry changes. Read-only ([`Codeplug::kv`]): its
    /// entries go to the radio and its state says whether it may be written at all.
    #[serde(skip)]
    pub(crate) kv: KvArea,
    #[serde(skip)]
    pub(crate) base: Image,
    /// The firmware family this model was decoded for; encode, validate, CSV and secrets interpret by it.
    #[serde(skip)]
    pub(crate) family: Family,
    /// Set only by [`crate::keyring::redacted`]: a model with its secrets taken out. It cannot be encoded.
    #[serde(skip)]
    pub(crate) redacted: bool,
}

impl Codeplug {
    /// The firmware family this model was decoded for.
    pub fn family(&self) -> Family {
        self.family
    }

    /// The image this model was decoded from.
    pub fn base(&self) -> &Image {
        &self.base
    }

    /// The VFO records (JS `m.vfo`).
    pub fn vfo(&self) -> &[Option<Channel>; 2] {
        &self.vfo
    }

    /// The settings area as stored (read-only).
    pub fn kv(&self) -> &KvArea {
        &self.kv
    }

    /// The settings area's condition as stored.
    pub fn kv_state(&self) -> AreaState {
        self.kv.state
    }

    /// The entry records no system owns, as stored (JS `m.orphanEntries`).
    pub fn orphan_entries(&self) -> &[Vec<u8>] {
        &self.orphan_entries
    }

    /// The channels, in model order.
    pub fn channels(&self) -> &[ChannelEntry] {
        &self.channels
    }

    /// The zones, in model order (the order they are written in).
    pub fn zones(&self) -> &[Zone] {
        &self.zones
    }

    /// The contacts, in model order.
    pub fn contacts(&self) -> &[Contact] {
        &self.contacts
    }

    /// The RX group lists, in model order.
    pub fn rx_lists(&self) -> &[RxList] {
        &self.rx_lists
    }

    /// The DTMF contacts (JS `m.dtmfContacts`).
    pub fn dtmf_contacts(&self) -> &[DtmfContact] {
        &self.dtmf_contacts
    }

    /// The APRS configurations (JS `m.aprs`).
    pub fn aprs(&self) -> &[AprsConfig] {
        &self.aprs
    }

    /// The trunking systems (JS `m.systems`).
    pub fn systems(&self) -> &[System] {
        &self.systems
    }

    /// The radio's own keyring (JS `m.keyring`).
    pub fn keyring(&self) -> &Keyring {
        &self.keyring
    }
}

/// No key bytes: the systems' secrets show as their variant only (`SecretSlot`'s `Debug`), and
/// the settings area and the base image (which hold them as stored) are summarised.
impl std::fmt::Debug for Codeplug {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Codeplug")
            .field("general", &self.general)
            .field("channels", &self.channels)
            .field("zones", &self.zones)
            .field("contacts", &self.contacts)
            .field("rx_lists", &self.rx_lists)
            .field("dtmf_contacts", &self.dtmf_contacts)
            .field("aprs", &self.aprs)
            .field("systems", &self.systems)
            .field("orphan_entries", &self.orphan_entries)
            .field("kind_settings", &self.kind_settings)
            .field("keyring", &self.keyring)
            .field("vfo", &self.vfo)
            .field(
                "kv",
                &format_args!(
                    "<settings area {:?}, {} entries>",
                    self.kv.state,
                    self.kv.entries.len()
                ),
            )
            .finish_non_exhaustive()
    }
}

/// `encode` could not write the model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncodeError {
    /// The settings area's entries no longer fit (JS throws).
    AreaFull,
    /// A system or entry holds fields of another type or class.
    Fields(FieldsMismatch),
    /// A channel holds parameters of another kind.
    Params(ParamsMismatch),
    /// The model is redacted (its secrets are taken out): its image would lack them, so it is never written.
    Redacted,
    /// An upstream traffic key cannot be written (JS throws with this message: a bad key, or no free slot).
    TrafficKey(&'static str),
    /// The model needs the settings area rewritten (a channel's mode, a system, a key or a kind setting stored there),
    /// but the source's area is not a valid one (`Bad`): writing a fresh area would replace it and any keys it holds,
    /// so the encoder refuses (ruling F-a; the edit layer refuses such an edit first).
    SettingsAreaUnreadable,
    /// The model needs a change in a settings area newer firmware wrote (`Newer`), which is never written. Only the
    /// edit layer's check ([`Codeplug::guard_area`]) raises it; `encode` itself carries such an area unchanged and
    /// drops the change, as the web app does (its validate warns `mode_area_newer`).
    SettingsAreaNewer,
}

impl std::fmt::Display for EncodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EncodeError::AreaFull => AreaFull.fmt(f),
            EncodeError::Fields(e) => e.fmt(f),
            EncodeError::Params(e) => e.fmt(f),
            EncodeError::Redacted => f.write_str(
                "this model is redacted (its secrets are taken out); encode the live model",
            ),
            EncodeError::TrafficKey(m) => f.write_str(m),
            EncodeError::SettingsAreaUnreadable => f.write_str(
                "the settings area can't be read, and this codeplug needs it rewritten (a channel mode, system, \
                 key or kind setting is stored there); writing it would replace that area and any keys it holds",
            ),
            EncodeError::SettingsAreaNewer => f.write_str(
                "the settings area was written by newer firmware than this app knows, and this codeplug needs a \
                 channel mode, system, key or kind setting stored in it, which this app can't do",
            ),
        }
    }
}

impl std::error::Error for EncodeError {}

impl From<AreaFull> for EncodeError {
    fn from(_: AreaFull) -> Self {
        EncodeError::AreaFull
    }
}

impl From<ParamsMismatch> for EncodeError {
    fn from(e: ParamsMismatch) -> Self {
        EncodeError::Params(e)
    }
}

impl From<FieldsMismatch> for EncodeError {
    fn from(e: FieldsMismatch) -> Self {
        EncodeError::Fields(e)
    }
}

fn arr<const N: usize>(b: &[u8], off: usize) -> [u8; N] {
    b[off..off + N].try_into().unwrap()
}

fn kv_sector(b: &[u8]) -> [u8; KV_SIZE] {
    arr(b, KV_ADDR)
}

fn channel_used(b: &[u8], n: u16) -> bool {
    let (bm, bit, _) = channel_offset(n);
    b[bm] & (1 << bit) != 0
}

fn decode_general(b: &[u8], f: Family) -> General {
    let g = GENERAL;
    General {
        callsign: name_decode(&b[g..g + 8], f),
        dmr_id: bcd_id_decode(arr(b, g + 8)).filter(|&v| v != 0),
        group_hang: if b[g + 0x18] == 0xFF { 0 } else { b[g + 0x18] },
        private_hang: if b[g + 0x19] == 0xFF { 0 } else { b[g + 0x19] },
        boot_line1: name_decode(&b[BOOT_TEXT..BOOT_TEXT + 16], f),
        boot_line2: name_decode(&b[BOOT_TEXT + 16..BOOT_TEXT + 32], f),
    }
}

/// Upstream model.js `followListen`, which its `decode` applies to every channel: RX in a listen band makes the
/// channel receive only with TX on RX; a TX frequency in one makes it receive only.
pub fn follow_listen(c: &mut Channel) {
    let band = |hz| crate::validate::listen_band(hz, Family::Upstream);
    if band(c.rx_hz).is_some() {
        c.flags.rx_only = true;
        c.tx_hz = c.rx_hz;
    } else if band(c.tx_hz).is_some() {
        c.flags.rx_only = true;
    }
}

/// model.js `decode`, for the firmware family `f` (required: there is no default).
pub fn decode(img: &Image, f: Family) -> Codeplug {
    let b = img.bytes();
    let mut contacts = Vec::new();
    for n in 1..=MAX_CONTACTS {
        let off = CONTACTS + (n as usize - 1) * CONTACT_SIZE;
        if let Some(c) = decode_contact(n, &arr(b, off), f) {
            contacts.push(c);
        }
    }
    let mut rx_lists = Vec::new();
    for n in 1..=MAX_RX_LISTS {
        let count = b[LIST_COUNTS + n as usize - 1];
        let off = LISTS + (n as usize - 1) * LIST_SIZE;
        if let Some(l) = decode_rx_list(n, count, &arr(b, off), f) {
            rx_lists.push(l);
        }
    }

    let aprs: Vec<AprsConfig> = (1..=MAX_APRS)
        .filter_map(|n| decode_aprs(n, &arr(b, APRS_BASE + (n as usize - 1) * APRS_SIZE), f))
        .collect();
    let dtmf_contacts: Vec<DtmfContact> = (1..=MAX_DTMF)
        .filter_map(|n| decode_dtmf(n, &arr(b, DTMF_CONTACTS + (n as usize - 1) * DTMF_SIZE), f))
        .collect();

    let kv = parse_area(&kv_sector(b));
    let mut channels = Vec::new();
    for n in 1..=MAX_CHANNELS {
        if !channel_used(b, n) {
            continue;
        }
        let off = channel_offset(n).2;
        let rec: [u8; CH_SIZE] = arr(b, off);
        let Some(mut ch) = decode_channel(n, &rec, f) else {
            continue;
        };
        if f == Family::Upstream {
            follow_listen(&mut ch);
        }
        let mut entry = ChannelEntry::plain(ch);
        if kv.state == AreaState::Valid
            && let Some(raw) = get_value(&kv.entries, TAG_KEY_BASE + n - 1)
            && let Some(tag) = parse_tag(raw, f)
            && tag_is_live(&tag, &entry.channel, &arr(&rec, 0))
        {
            let id = tag.kind.id(f);
            let codec = kind_codec(id, f);
            let nf = codec.map_or(0, |c| c.flags().no_fallback);
            entry.kind = match tag.kind {
                Kind::Unknown(_) => None,
                k => Some(k),
            };
            entry.tag = Some(TagState {
                id,
                system: tag.system.map(|s| s + 1),
                system_dangling: false,
                tx: tag.flags & TAG_TX != 0,
                base_own: tag.flags & TAG_BASE_OWN != 0,
                no_fallback: nf != 0 && tag.flags & nf != 0,
                fallback: None,
                params: codec.map(|c| c.decode(&tag.params)),
                raw: Some(raw.to_vec()),
                family: f,
            });
        }
        channels.push(entry);
    }
    // fallbacks name channels: resolved once every channel has its kind (JS decodeModes)
    let fallbacks: Vec<Option<FallbackRef>> = {
        let all: Vec<&Channel> = channels.iter().map(|e| &e.channel).collect();
        channels
            .iter()
            .map(|e| {
                let (chan, check) = e.tag().and_then(|t| parse_tag(t, f))?.fallback?;
                fallback_ref(chan, check, &all, f)
            })
            .collect()
    };
    for (e, fb) in channels.iter_mut().zip(fallbacks) {
        if let Some(t) = e.tag.as_mut() {
            t.fallback = fb;
        }
    }
    let mut vfo = VFO.map(|a| decode_vfo(&arr(b, a), f));
    // model.js `linkRefs`: a reference no record answers stays a number
    for c in channels
        .iter_mut()
        .map(|e| &mut e.channel)
        .chain(vfo.iter_mut().flatten())
    {
        c.dangling = Dangling {
            contact: c.tx_contact != 0 && !contacts.iter().any(|k| k.number == c.tx_contact),
            rx_list: c.rx_list != 0 && !rx_lists.iter().any(|l| l.number == c.rx_list),
            aprs: c.aprs != 0 && !aprs.iter().any(|a| a.number == c.aprs),
        };
    }

    let eighty = zone_is_80(b[ZONE_LAYOUT]);
    let stride = 16 + 2 * if eighty { 80 } else { 16 };
    let mut zones = Vec::new();
    for slot in 0..MAX_ZONES {
        if b[ZONE_BITMAP + (slot >> 3)] & (1 << (slot & 7)) == 0 {
            continue;
        }
        let off = ZONE_DATA + slot * stride;
        if let Some(z) = decode_zone(slot as u8, &b[off..off + stride], eighty, f) {
            zones.push(z);
        }
    }

    let area = if kv.state == AreaState::Valid {
        dedupe(&kv.entries)
    } else {
        Vec::new()
    };
    let modes = systems::decode_modes(
        &area,
        &channels.iter().map(|e| &e.channel).collect::<Vec<_>>(),
        f,
    );
    // channelmodes.js `decodeModes`: a system no record answers stays a number
    for t in channels.iter_mut().filter_map(|e| e.tag.as_mut()) {
        t.system_dangling = t
            .system
            .is_some_and(|n| !modes.systems.iter().any(|s| s.number == n));
    }
    // model.js `decode`: a zone or list member no record answers stays a number
    for z in &mut zones {
        z.dangling = z
            .channels
            .iter()
            .map(|&n| !channels.iter().any(|e| e.channel.number == n))
            .collect();
    }
    for l in &mut rx_lists {
        l.dangling = l
            .members
            .iter()
            .map(|&n| !contacts.iter().any(|c| c.number == n))
            .collect();
    }

    Codeplug {
        general: decode_general(b, f),
        channels,
        zones,
        contacts,
        rx_lists,
        dtmf_contacts,
        aprs,
        systems: modes.systems,
        orphan_entries: modes.orphan_entries,
        kind_settings: modes.kind_settings,
        // the fork's keyring (system 0xFF); upstream's keys are its systems' own
        keyring: match f {
            Family::Fork => keyring::decode_ring(&area),
            Family::Upstream => Keyring::default(),
        },
        vfo,
        kv,
        base: img.clone(),
        family: f,
        redacted: false,
    }
}

// --- encode ---

/// model.js `assignNumbers`: a record without a valid, unused number (0 here) gets the lowest free
/// one; past `max` it gets none (`None`, JS `null`).
fn js_assign_numbers(nums: &[u32], max: u32) -> Vec<Option<u32>> {
    let mut taken = HashSet::new();
    let mut out = vec![None; nums.len()];
    let mut todo = Vec::new();
    for (i, &n) in nums.iter().enumerate() {
        if (1..=max).contains(&n) && !taken.contains(&n) {
            taken.insert(n);
            out[i] = Some(n);
        } else {
            todo.push(i);
        }
    }
    let mut n = 1;
    for i in todo {
        while taken.contains(&n) {
            n += 1;
        }
        out[i] = (n <= max).then_some(n);
        taken.insert(n);
    }
    out
}

/// model.js `same(a, b, CHANNEL_KEYS)`: every decoded key equal, numbers within 0.00005.
fn same_channel(a: &Channel, b: &Channel) -> bool {
    let near = |x: f64, y: f64| x == y || (x - y).abs() < 0.00005;
    let id = |c: &Channel| c.dmr_id_override.filter(|&v| v != 0);
    a.name == b.name
        && a.rx_hz == b.rx_hz
        && a.tx_hz == b.tx_hz
        && a.dmr == b.dmr
        && a.power == b.power
        && a.tot_seconds() == b.tot_seconds()
        && a.rx_tone == b.rx_tone
        && a.tx_tone == b.tx_tone
        && a.flags == b.flags
        && a.squelch == b.squelch
        && a.color_code == b.color_code
        && a.ts2 == b.ts2
        && a.tx_contact == b.tx_contact
        && a.rx_list == b.rx_list
        && a.aprs == b.aprs
        && id(a) == id(b)
        && a.privacy == b.privacy
        && near(a.lat, b.lat)
        && near(a.lon, b.lon)
}

fn same_contact(have: &Contact, c: &Contact) -> bool {
    let ts = |c: &Contact| c.ts.filter(|&t| t != 0);
    have.name == c.name && have.id == c.id && have.call == c.call && ts(have) == ts(c)
}

/// channelmodes.js `encodeTag`.
fn tag_bytes(
    kind: u8,
    system: u8,
    check: u16,
    flags: u8,
    fb: (u16, u16),
    params: &[u8],
) -> Vec<u8> {
    let at = if flags & TAG_FALLBACK != 0 { 9 } else { 5 };
    let mut v = vec![0u8; at + params.len()];
    v[0] = kind;
    v[1] = system;
    v[2..4].copy_from_slice(&check.to_le_bytes());
    v[4] = flags;
    if at > 5 {
        v[5..7].copy_from_slice(&fb.0.to_le_bytes());
        v[7..9].copy_from_slice(&fb.1.to_le_bytes());
    }
    v[at..].copy_from_slice(params);
    v
}

/// JS `c.params?.aes || c.params?.des`: the parameters name a key.
fn keyed(p: Option<&Params>) -> bool {
    matches!(
        p,
        Some(
            Params::Nxdn { aes: true, .. }
                | Params::P25 { aes: true, .. }
                | Params::P25 { des: true, .. }
                | Params::P25t { aes: true, .. }
                | Params::P25t { des: true, .. }
        )
    )
}

/// channelmodes.js `modeEntries`, the tags part (:343-367): one tag for each channel of a kind, at
/// its number; another goes when no channel is at its number, or its check is the name there now or
/// the name the image had there; else it is stale and kept. `names`: the channels by the number they
/// are written at, with that number and their name (`fallbackOut` resolves a channel there).
fn apply_tags(
    out: &mut Entries,
    channels: &[(&ChannelEntry, u16)],
    base_names: &HashMap<u16, String>,
    names: &HashMap<u16, (u16, &str)>,
    f: Family,
) -> Result<(), ParamsMismatch> {
    let tagged: BTreeMap<u16, &ChannelEntry> = channels
        .iter()
        .filter(|(e, _)| e.tag.is_some())
        .map(|&(e, n)| (TAG_KEY_BASE + n - 1, e))
        .collect();
    let family: Vec<(u16, Vec<u8>)> = out
        .list
        .iter()
        .filter(|(k, _)| (TAG_KEY_BASE..TAG_KEY_BASE + TAG_KEYS).contains(k))
        .cloned()
        .collect();
    for (key, value) in family {
        if tagged.contains_key(&key) {
            continue;
        }
        let n = key - TAG_KEY_BASE + 1;
        let gone = match (names.get(&n), parse_tag(&value, f)) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(&(_, cur)), Some(t)) => {
                t.check == check_of(cur, f)
                    || base_names
                        .get(&n)
                        .is_some_and(|was| t.check == check_of(was, f))
            }
        };
        if gone {
            out.del(key);
        }
    }
    // JS Map order: by insertion (channel order); the keys are unique, so any order writes alike
    for &(e, n) in channels {
        let key = TAG_KEY_BASE + n - 1;
        let Some(t) = e.tag.as_ref() else { continue };
        if tagged.get(&key).is_none_or(|x| !std::ptr::eq(*x, e)) {
            continue;
        }
        let here = out.get(key).and_then(|v| parse_tag(v, f));
        let read = t.raw.as_deref().and_then(|v| parse_tag(v, f));
        // the tag the channel came with: the one at its number, else the one it had where it was read
        let src = match (&here, &read) {
            (Some(h), _) if h.kind.id(f) == t.id => Some(h),
            (_, Some(r)) if r.kind.id(f) == t.id => Some(r),
            _ => None,
        };
        let codec = kind_codec(t.id, f);
        let mut params = src.map(|x| x.params.clone()).unwrap_or_default();
        if let (Some(c), Some(p)) = (codec, t.params.as_ref())
            && !src.is_some_and(|x| c.decode(&x.params) == *p)
        {
            params = c.encode(p, src.map(|x| x.params.as_slice()))?;
        }
        let tx = t.tx && !(codec.is_some_and(|c| c.rx_key_only()) && keyed(t.params.as_ref()));
        let mut flags = src.map_or(0, |x| x.flags & TAG_KEEP)
            | if tx { TAG_TX } else { 0 }
            | if t.base_own { TAG_BASE_OWN } else { 0 };
        let nf = codec.map_or(0, |c| c.flags().no_fallback);
        if nf != 0 {
            flags = if t.no_fallback {
                flags | nf
            } else {
                flags & !nf
            };
        }
        let fb = fallback_out(t.fallback, src.and_then(|x| x.fallback), names, f);
        if fb.0 != 0 {
            flags |= TAG_FALLBACK;
        }
        let system = t.system.map_or(0xFF, |s| s.wrapping_sub(1));
        out.set(
            key,
            tag_bytes(
                t.id,
                system,
                check_of(&e.channel.name, f),
                flags,
                fb,
                &params,
            ),
        );
    }
    Ok(())
}

/// The decoded names of the channels an image stores, by number (model.js `channelNames`).
fn channel_names(b: &[u8], f: Family) -> HashMap<u16, String> {
    (1..=MAX_CHANNELS)
        .filter(|&n| channel_used(b, n))
        .filter_map(|n| decode_channel(n, &arr(b, channel_offset(n).2), f).map(|c| (n, c.name)))
        .collect()
}

/// model.js `encode`'s image, **without** its changes to the model. `AreaFull` when the settings
/// area's entries no longer fit (JS throws); `Fields` / `Params` when a system, entry or channel
/// holds fields of another type, class or kind.
///
/// Pure: the image is the one JS writes, but `cp` is left as it was, where JS's `encode` also
/// numbers the model, brings each channel of a kind to its stand-in record, and writes the zones'
/// and new keys' slots back. Use it for read-only paths (show, export, a check). **A save path, or
/// any session that edits on after encoding (`import-csv`, the stage 4 TUI), must use
/// [`Codeplug::encode_in_place`]**, or a later edit sees a model the web app would not have.
pub fn encode(cp: &Codeplug) -> Result<Image, EncodeError> {
    encode_with_slots(cp).map(|(img, _)| img)
}

impl Codeplug {
    /// What JS's `encode` does to the keyring besides returning an image: each key with no slot takes the slot
    /// `encode` writes it at (the first free one). A key `encode` skips (invalid hex, no free slot) keeps none. It
    /// runs the encoder, so it fails as `encode` does. [`Codeplug::encode_in_place`] does this and the rest.
    pub fn assign_key_slots(&mut self) -> Result<(), EncodeError> {
        let (_, slots) = encode_with_slots(self)?;
        for (k, s) in self.keyring.keys.iter_mut().zip(slots) {
            k.slot = s;
        }
        Ok(())
    }

    /// channelmodes.js `syncModes`: every channel of a kind brought to its record (the stand-in:
    /// DMR, receive only, and for a kind without frequencies of its own its system's first control
    /// channel), unless its base stands on its own.
    pub fn sync_modes(&mut self) {
        for i in 0..self.channels.len() {
            self.sync_stand_in(i);
        }
    }

    /// model.js `encode` as the web app runs it on its live model, in its order: `numberAll`
    /// ([`Codeplug::assign_numbers`], references following), `syncModes`
    /// ([`Codeplug::sync_modes`]), each zone written takes its slot (`z.slot`), and each key of
    /// the keyring with no slot takes the one it is written at. Then the image, as [`encode`].
    /// The save path's encoder: a session that encodes, edits on and encodes again sees what the
    /// web app's would.
    ///
    /// Accepted difference (ruled in the stage 3b ledger): when encoding fails (`AreaFull`), JS has
    /// already written the slot-less keys' slots back to its model (`modeEntries` runs before
    /// `putArea` throws); here the key slots are written back only on success. Numbers, stand-ins
    /// and zone slots are applied before encoding, as in JS, so they stay applied on failure.
    pub fn encode_in_place(&mut self) -> Result<Image, EncodeError> {
        if self.redacted {
            return Err(EncodeError::Redacted);
        }
        self.assign_numbers();
        self.sync_modes();
        for (slot, z) in self.zones.iter_mut().take(MAX_ZONES).enumerate() {
            z.slot = Some(slot as u8);
        }
        let (img, slots) = encode_numbered(self, NewerArea::Carry)?;
        for (k, s) in self.keyring.keys.iter_mut().zip(slots) {
            k.slot = s;
        }
        Ok(img)
    }

    /// Runs the edit `f` on this model and refuses it, leaving the model as it was, when it would need the settings
    /// area changed (a channel's mode, a system, a key or a kind setting is stored there) and that area cannot be read
    /// (ruling F-a: a fresh area would replace the radio's and any keys in it) or newer firmware wrote it (it is
    /// never written, so the edit would be silently lost). On a Valid or Empty area `f` just runs. `f` must leave the
    /// model as it was when it fails.
    pub fn guard_area<T, E: From<EditError>>(
        &mut self,
        f: impl FnOnce(&mut Codeplug) -> Result<T, E>,
    ) -> Result<T, E> {
        if !matches!(self.kv.state, AreaState::Bad | AreaState::Newer) {
            return f(self);
        }
        let before = self.clone();
        let out = f(self)?;
        let refused = match encode_with_slots_as(self, NewerArea::Refuse) {
            Err(EncodeError::SettingsAreaUnreadable) => EditError::SettingsAreaUnreadable,
            Err(EncodeError::SettingsAreaNewer) => EditError::SettingsAreaNewer,
            _ => return Ok(out),
        };
        *self = before;
        Err(refused.into())
    }
}

/// channelmodes.js `standIn` written onto a channel record: the safe stand-in (DMR, receive only)
/// unless the tag says the base stands on its own; a kind without frequencies of its own takes its
/// system's first control channel's.
fn stand_in(c: &mut Channel, t: &TagState, systems: &[System]) {
    if t.base_own {
        return;
    }
    c.dmr = true;
    c.flags.rx_only = true;
    // JS `typeof c.system === "object"`: a number as read has no control channel
    if kind_codec(t.id, t.family).is_some_and(|k| !k.own_freqs())
        && !t.system_dangling
        && let Some((rx, tx)) = t.system.and_then(|s| control_channel(systems, s))
    {
        c.rx_hz = rx;
        c.tx_hz = tx;
    }
}

/// `encode`, and the keyring's slots after it, one per key in order. A model with a record to number
/// is numbered first, its references following (JS `encode`'s `numberAll`, on a copy here).
// Encode follows `cp.family()`: the kind and system-type registries, the NXDN/P25 blocks, the key store (the fork's
// keyring, upstream's per-system traffic keys), the record extras and the name codec.
fn encode_with_slots(cp: &Codeplug) -> Result<(Image, Vec<Option<u16>>), EncodeError> {
    encode_with_slots_as(cp, NewerArea::Carry)
}

/// What the encoder does when the model needs a change in a settings area newer firmware wrote.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NewerArea {
    /// Carry the area unchanged and drop the change, as the web app does (its validate warns `mode_area_newer`:
    /// "Systems and channel modes are not saved"). The encoder's behaviour, pinned by the web app's goldens.
    Carry,
    /// Refuse with [`EncodeError::SettingsAreaNewer`]: the edit layer's check ([`Codeplug::guard_area`]).
    Refuse,
}

fn encode_with_slots_as(
    cp: &Codeplug,
    newer: NewerArea,
) -> Result<(Image, Vec<Option<u16>>), EncodeError> {
    if cp.redacted {
        return Err(EncodeError::Redacted);
    }
    if cp.needs_numbers() {
        let mut owned = cp.clone();
        owned.assign_numbers();
        return encode_numbered(&owned, newer);
    }
    encode_numbered(cp, newer)
}

fn encode_numbered(
    cp: &Codeplug,
    newer: NewerArea,
) -> Result<(Image, Vec<Option<u16>>), EncodeError> {
    let fam = cp.family;
    let mut slots: Vec<Option<u16>> = cp.keyring.keys.iter().map(|k| k.slot).collect();
    let mut img = cp.base.clone();
    let b = img.bytes_mut();

    // numberAll, for the tables modelled
    let ch_nums = js_assign_numbers(
        &cp.channels
            .iter()
            .map(|e| e.channel.number as u32)
            .collect::<Vec<_>>(),
        MAX_CHANNELS as u32,
    );
    let ct_nums = js_assign_numbers(
        &cp.contacts
            .iter()
            .map(|c| c.number as u32)
            .collect::<Vec<_>>(),
        MAX_CONTACTS as u32,
    );
    let ls_nums = js_assign_numbers(
        &cp.rx_lists
            .iter()
            .map(|l| l.number as u32)
            .collect::<Vec<_>>(),
        MAX_RX_LISTS as u32,
    );

    // Channels: records first, then the in-use bitmaps. A channel of a kind keeps its safe stand-in
    // record (syncModes; the stand-in frequencies of a kind with a system are not modelled).
    let mut bits = [0u8; MAX_CHANNELS as usize / 8];
    let mut numbered: Vec<(&ChannelEntry, u16)> = Vec::new();
    for (e, n) in cp.channels.iter().zip(&ch_nums) {
        let Some(n) = n.map(|n| n as u16) else {
            continue;
        };
        numbered.push((e, n));
        bits[(n as usize - 1) >> 3] |= 1 << ((n - 1) & 7);
        let tagged = e.tag.is_some();
        let mut flat = e.channel.clone();
        flat.number = n;
        if let Some(t) = e.tag.as_ref() {
            stand_in(&mut flat, t, &cp.systems);
        }
        if !flat.dmr || tagged {
            flat.privacy = None;
        }
        let off = channel_offset(n).2;
        let stored: [u8; CH_SIZE] = arr(b, off);
        // upstream: the stored record as decode read it (`followListen` applied), so a record nobody edited is never
        // rewritten (ruling R11: upstream's own encode rewrites such a record; rf-tui keeps its bytes)
        let read = decode_channel(n, &stored, fam).map(|mut d| {
            if fam == Family::Upstream {
                follow_listen(&mut d);
            }
            d
        });
        if !read.is_some_and(|d| same_channel(&d, &flat)) {
            b[off..off + CH_SIZE].copy_from_slice(&encode_channel(&flat, &stored, fam));
        }
    }
    for bank in 0..8 {
        let at = channel_offset((bank * 128 + 1) as u16).0;
        b[at..at + 16].copy_from_slice(&bits[bank * 16..bank * 16 + 16]);
    }
    for (v, &at) in cp.vfo.iter().zip(&VFO) {
        let Some(c) = v else { continue };
        let stored: [u8; CH_SIZE] = arr(b, at);
        if !decode_vfo(&stored, fam).is_some_and(|d| same_channel(&d, c)) {
            b[at..at + CH_SIZE].copy_from_slice(&encode_vfo(c, &stored, fam));
        }
    }

    // Zones: packed into slots 0..n-1 in model order, the 80-channel layout. A 16-channel table is
    // rewritten whole.
    let eighty = zone_is_80(b[ZONE_LAYOUT]);
    if !eighty && !cp.zones.is_empty() {
        b[ZONE_DATA..ZONE_DATA + MAX_ZONES * ZONE_RECORD].fill(0);
    }
    let zones = &cp.zones[..cp.zones.len().min(MAX_ZONES)];
    for (slot, z) in zones.iter().enumerate() {
        let channels: Vec<u16> = z.channels.iter().copied().filter(|&n| n != 0).collect();
        let off = ZONE_DATA + slot * ZONE_RECORD;
        let stored: [u8; ZONE_RECORD] = arr(b, off);
        let same = eighty && {
            let have: Vec<u16> = (0..80)
                .map(|i| u16::from_le_bytes([stored[16 + 2 * i], stored[17 + 2 * i]]))
                .take_while(|&n| n != 0)
                .collect();
            name_decode(&stored[..16], fam) == z.name && have == channels
        };
        if !same {
            let want = Zone {
                slot: Some(slot as u8),
                name: z.name.clone(),
                channels,
                dangling: Vec::new(),
            };
            b[off..off + ZONE_RECORD].copy_from_slice(&encode_zone(&want, &stored, fam));
        }
    }
    for slot in 0..MAX_ZONES {
        let a = ZONE_BITMAP + (slot >> 3);
        let bit = 1u8 << (slot & 7);
        b[a] = if slot < zones.len() {
            b[a] | bit
        } else {
            b[a] & !bit
        };
    }

    // Contacts: a number without a contact is erased, as the radio deletes one
    let contacts: HashMap<u32, &Contact> = cp
        .contacts
        .iter()
        .zip(&ct_nums)
        .filter_map(|(c, n)| n.map(|n| (n, c)))
        .collect();
    for n in 1..=MAX_CONTACTS {
        let off = CONTACTS + (n as usize - 1) * CONTACT_SIZE;
        let stored: [u8; CONTACT_SIZE] = arr(b, off);
        let have = decode_contact(n, &stored, fam);
        match contacts.get(&(n as u32)) {
            Some(c) => {
                if !have.as_ref().is_some_and(|h| same_contact(h, c)) {
                    let mut c = (*c).clone();
                    c.number = n;
                    b[off..off + CONTACT_SIZE].copy_from_slice(&encode_contact(&c, &stored, fam));
                }
            }
            None if have.is_some() => b[off..off + CONTACT_SIZE].fill(0xFF),
            None => {}
        }
    }

    // RX group lists: the record, then the count that makes it visible
    let lists: HashMap<u32, &RxList> = cp
        .rx_lists
        .iter()
        .zip(&ls_nums)
        .filter_map(|(l, n)| n.map(|n| (n, l)))
        .collect();
    for n in 1..=MAX_RX_LISTS {
        let off = LISTS + (n as usize - 1) * LIST_SIZE;
        let count = b[LIST_COUNTS + n as usize - 1];
        let Some(l) = lists.get(&(n as u32)) else {
            if count != 0 && count != 0xFF {
                b[LIST_COUNTS + n as usize - 1] = 0;
            }
            continue;
        };
        let members: Vec<u16> = l
            .members
            .iter()
            .copied()
            .filter(|&c| c != 0)
            .take(32)
            .collect();
        let stored: [u8; LIST_SIZE] = arr(b, off);
        let have = decode_rx_list(n, count, &stored, fam);
        if !have.is_some_and(|h| h.name == l.name && h.members == members) {
            let want = RxList {
                number: n,
                name: l.name.clone(),
                members,
                dangling: Vec::new(),
            };
            b[off..off + LIST_SIZE].copy_from_slice(&encode_rx_list(&want, &stored, fam));
            b[LIST_COUNTS + n as usize - 1] = want.members.len() as u8 + 1;
        }
    }

    // DTMF contacts and APRS configurations: a record rewritten when it differs from the stored one; a number the
    // model no longer has is erased, as the radio deletes one
    let dt_nums = js_assign_numbers(
        &cp.dtmf_contacts
            .iter()
            .map(|d| d.number as u32)
            .collect::<Vec<_>>(),
        MAX_DTMF as u32,
    );
    let dtmf: HashMap<u32, &DtmfContact> = cp
        .dtmf_contacts
        .iter()
        .zip(&dt_nums)
        .filter_map(|(d, n)| n.map(|n| (n, d)))
        .collect();
    for n in 1..=MAX_DTMF {
        let off = DTMF_CONTACTS + (n as usize - 1) * DTMF_SIZE;
        let stored: [u8; DTMF_SIZE] = arr(b, off);
        let have = decode_dtmf(n, &stored, fam);
        match dtmf.get(&(n as u32)) {
            Some(d) => {
                if !have
                    .as_ref()
                    .is_some_and(|h| h.name == d.name && h.code == d.code)
                {
                    b[off..off + DTMF_SIZE].copy_from_slice(&encode_dtmf(d, &stored, fam));
                }
            }
            None if have.is_some() => b[off] = 0xFF,
            None => {}
        }
    }
    let ap_nums = js_assign_numbers(
        &cp.aprs.iter().map(|a| a.number as u32).collect::<Vec<_>>(),
        MAX_APRS as u32,
    );
    let aprs: HashMap<u32, &AprsConfig> = cp
        .aprs
        .iter()
        .zip(&ap_nums)
        .filter_map(|(a, n)| n.map(|n| (n, a)))
        .collect();
    for n in 1..=MAX_APRS {
        let off = APRS_BASE + (n as usize - 1) * APRS_SIZE;
        let stored: [u8; APRS_SIZE] = arr(b, off);
        let have = decode_aprs(n, &stored, fam);
        match aprs.get(&(n as u32)) {
            Some(a) => {
                if !have.as_ref().is_some_and(|h| same_aprs(h, a)) {
                    let mut a = (*a).clone();
                    a.number = n;
                    b[off..off + APRS_SIZE].copy_from_slice(&encode_aprs(&a, &stored, fam));
                }
            }
            None if have.is_some() => b[off] = 0xFF,
            None => {}
        }
    }

    encode_general(&cp.general, b, fam);

    // The settings area: tags, and any entry the model's `kv` changed. Never over an area this build cannot read
    // (ruling F-a: a model that would change it is refused, not given a fresh area). Never over one newer firmware
    // wrote: carried unchanged, as the web app does (its validate warns that modes are not saved), or, for the edit
    // layer's check, refused (the operator's ruling, 2026-12-15).
    let sector = kv_sector(b);
    let area = parse_area(&sector);
    if area.state != AreaState::Newer || newer == NewerArea::Refuse {
        let numbered_systems = systems::numbered(&cp.systems);
        let (out, new_slots) = mode_entries(cp, &area, &numbered, &numbered_systems, false)?;
        match (out.changed, area.state) {
            (true, AreaState::Bad) => return Err(EncodeError::SettingsAreaUnreadable),
            (true, AreaState::Newer) => return Err(EncodeError::SettingsAreaNewer),
            (_, AreaState::Newer) => {}
            _ => slots = new_slots,
        }
        if out.changed {
            let next = KvArea {
                state: AreaState::Valid,
                header: Vec::new(),
                entries: out.list,
            };
            let s = encode_area(&next, &sector)?;
            if s != sector {
                b[KV_ADDR..KV_ADDR + KV_SIZE].copy_from_slice(&s);
            }
        }
    }

    fix_lucz(b, &cp.zones, &numbered);
    Ok((img, slots))
}

/// channelmodes.js `modeEntries`: the settings area's entries with the model's systems, keyring, entries, tags and
/// kind settings applied, and the keyring's slots. `numbered` and `numbered_systems` are the channels and systems with
/// the number each is written at; `area` is the sector as stored.
fn mode_entries(
    cp: &Codeplug,
    area: &KvArea,
    numbered: &[(&ChannelEntry, u16)],
    numbered_systems: &[(&System, u8)],
    sizing: bool,
) -> Result<(Entries, Vec<Option<u16>>), EncodeError> {
    let mut out = Entries {
        list: dedupe(&cp.kv.entries),
        changed: cp.kv != *area,
        overflow: 0,
    };
    let base_names = channel_names(cp.base.bytes(), cp.family);
    let names: HashMap<u16, (u16, &str)> = numbered
        .iter()
        .map(|&(e, n)| (n, (n, e.channel.name.as_str())))
        .collect();
    let f = cp.family;
    systems::apply_systems(&mut out, numbered_systems, &names, f)?;
    // the keys sit between the systems and the entries, as in `modeEntries`: the fork's keyring, upstream's systems'
    // traffic keys
    let mut slots: Vec<Option<u16>> = cp.keyring.keys.iter().map(|k| k.slot).collect();
    match f {
        Family::Fork => slots = keyring::apply_keyring(&mut out, &cp.keyring),
        Family::Upstream => {
            let stored = dedupe(&cp.kv.entries);
            // as upstream's editor, a key that takes a free slot does not keep it in the model
            out.overflow = systems::apply_traffic(&mut out, numbered_systems, &stored, sizing, f)
                .map_err(|e| EncodeError::TrafficKey(e.0))?;
        }
    }
    systems::apply_entries(&mut out, numbered_systems, &cp.orphan_entries)?;
    apply_tags(&mut out, numbered, &base_names, &names, f)?;
    systems::apply_kind_settings(&mut out, &cp.kind_settings);
    Ok((out, slots))
}

/// channelmodes.js `modeAreaUse`, for validate: the octets the settings area's entries would take with the model
/// written, and the most it holds. The model is NOT numbered first (validate does not number it): only records
/// that carry a number (JS truthy: not 0, and not the provisional number `unnumber` leaves, which is JS null) are
/// written. `general` applies the general settings' keys the caller holds (JS `m.general`)
/// onto the entries before they are counted. `None` when a system, entry or channel holds fields of another type
/// (the encoder refuses those; JS would throw).
pub(crate) fn mode_area_use(
    cp: &Codeplug,
    general: impl FnOnce(&mut Entries),
) -> Option<(usize, usize)> {
    let sector = kv_sector(cp.base.bytes());
    let area = parse_area(&sector);
    let numbered: Vec<(&ChannelEntry, u16)> = cp
        .channels
        .iter()
        .filter(|e| cp.is_numbered(Table::Channels, e.channel.number))
        .map(|e| (e, e.channel.number))
        .collect();
    let kept: Vec<System> = cp
        .systems
        .iter()
        .filter(|s| s.number >= 1)
        .cloned()
        .collect();
    let numbered_systems = systems::numbered(&kept);
    let (mut out, _) = mode_entries(cp, &area, &numbered, &numbered_systems, true).ok()?;
    general(&mut out);
    let hdr = if area.state == AreaState::Valid {
        sector[5] as usize
    } else {
        crate::kv::KV_HDR
    };
    let used = out.list.iter().map(|(_, v)| 4 + v.len()).sum::<usize>() + out.overflow;
    Some((used, KV_SIZE - hdr))
}

/// records.js `encodeGeneral`, the fields modelled: each written only when it differs.
fn encode_general(s: &General, b: &mut [u8], f: Family) {
    let was = decode_general(b, f);
    let g = GENERAL;
    if was.callsign != s.callsign {
        b[g..g + 8].copy_from_slice(&name_encode(&s.callsign, 8, f));
    }
    let id = s.dmr_id.filter(|&v| v != 0);
    if was.dmr_id != id {
        match id {
            Some(id) => b[g + 8..g + 12].copy_from_slice(&bcd_id_encode(id)),
            None => b[g + 8..g + 12].fill(0xFF),
        }
    }
    if was.group_hang != s.group_hang {
        b[g + 0x18] = s.group_hang;
    }
    if was.private_hang != s.private_hang {
        b[g + 0x19] = s.private_hang;
    }
    if was.boot_line1 != s.boot_line1 {
        b[BOOT_TEXT..BOOT_TEXT + 16].copy_from_slice(&name_encode(&s.boot_line1, 16, f));
    }
    if was.boot_line2 != s.boot_line2 {
        b[BOOT_TEXT + 16..BOOT_TEXT + 32].copy_from_slice(&name_encode(&s.boot_line2, 16, f));
    }
}

/// model.js `fixLucz`: the last used channel of each zone must stay inside the zone; All
/// Channels' must be a stored channel.
fn fix_lucz(b: &mut [u8], zones: &[Zone], channels: &[(&ChannelEntry, u16)]) {
    if &b[LUCZ..LUCZ + 4] != b"LUCZ" {
        return;
    }
    for (slot, z) in zones.iter().enumerate() {
        if b[LUCZ + 4 + slot] as usize >= z.channels.len() {
            b[LUCZ + 4 + slot] = 0;
        }
    }
    let all = b[LUCZ + 72] as u16 | (b[LUCZ + 73] as u16) << 8;
    if !channels.iter().any(|&(_, n)| n == all.wrapping_add(1)) {
        b[LUCZ + 72] = 0;
        b[LUCZ + 73] = 0;
    }
}

// --- editing (model.js `remove`, `assignNumbers`; channelmodes.js `setKind`, `removeModes`) ---

/// A numbered table of the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Table {
    Channels,
    Contacts,
    RxLists,
    /// DTMF contacts: numbered, never referred to.
    Dtmf,
    Aprs,
    Systems,
}

impl Table {
    /// The highest number a record of the table is written at (model.js `LIMITS`, `MODE_LIMITS`).
    pub fn max(self) -> u16 {
        match self {
            Table::Channels => MAX_CHANNELS,
            Table::Contacts => MAX_CONTACTS,
            Table::RxLists => MAX_RX_LISTS as u16,
            Table::Dtmf => MAX_DTMF as u16,
            Table::Aprs => MAX_APRS as u16,
            Table::Systems => systems::MAX_SYSTEMS as u16,
        }
    }

    /// The highest value a reference to the table can hold (its field's width).
    fn ref_max(self) -> u16 {
        match self {
            Table::Channels | Table::Contacts => u16::MAX,
            Table::RxLists | Table::Dtmf | Table::Aprs | Table::Systems => u8::MAX as u16,
        }
    }
}

/// An edit the model refused; the model is left as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditError {
    /// No record of the table has this number.
    NoRecord { table: Table, number: u16 },
    /// Not a number a record of the table can be written at.
    OutOfRange { table: Table, number: u16 },
    /// Another record has this number: a number is never shared.
    Occupied { table: Table, number: u16 },
    /// A reference that names no record (a number as read) names this number: a record moved
    /// onto it would silently take that reference.
    Dangling { table: Table, number: u16 },
    /// No provisional number is left for a record without one.
    NoFreeNumber { table: Table },
    /// A kind id this crate has no codec for (JS `kindRow` is null).
    UnknownKind(u8),
    /// A record made for the other firmware family (a `System::new` with the other `Family`).
    OtherFamily,
    /// The channel is plain: it has no kind, parameters, system or fallback.
    NotAKind { channel: u16 },
    /// Parameters of another kind.
    Params(ParamsMismatch),
    /// Not offered for this table (`unnumber` of a system: its number has no provisional range).
    Unsupported { table: Table },
    /// No zone or key at this index (`what`: "zones" or "keyring").
    NoIndex { what: &'static str, index: usize },
    /// The table holds as many records as the radio does (`what`: "zones" or "keyring").
    Full { what: &'static str, max: usize },
    /// A key slot past the keyring family (`>= KEY_MAX`).
    KeySlot { slot: u16 },
    /// Another key holds this slot.
    KeySlotTaken { slot: u16 },
    /// No key of this algorithm has this ID.
    NoKey { alg: KeyAlg, id: u16 },
    /// Not an ID a key of this algorithm can have (KEY_ALGS `idMin`..`idMax`; the editor's `editor.err.range`).
    KeyIdRange { alg: KeyAlg, id: u16 },
    /// Another key of this algorithm has this ID (the editor's `editor.problem.key_duplicate`).
    KeyIdTaken { alg: KeyAlg, id: u16 },
    /// A `Member::Kept` the list does not hold as a number as read (a dangling member cannot be invented).
    NotKept { number: u16 },
    /// More members than a zone (80) or an RX list (32) holds.
    TooMany { max: usize },
    /// The edit needs the settings area rewritten (a channel's mode, a system, a key or a kind setting is stored
    /// there), but the source's area cannot be read (`Bad`): storing it would replace that area and any keys it
    /// holds (ruling F-a). See [`Codeplug::guard_area`].
    SettingsAreaUnreadable,
    /// As [`EditError::SettingsAreaUnreadable`] for an area newer firmware wrote (`Newer`), which this build never
    /// writes: the edit would be silently lost, so it is refused (the operator's ruling, 2026-12-15).
    SettingsAreaNewer,
    /// A keyring edit on an upstream model: upstream firmware keeps no keyring (its traffic keys are its systems'
    /// own), so the key would be dropped on encode.
    NoKeyStorage,
}

/// A zone or RX-list member as the member setters take it: a record of the pool, or a member the list already holds
/// as a number as read (naming no record), kept as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Member {
    Record(u16),
    Kept(u16),
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EditError::NoRecord { table, number } => write!(f, "no {table:?} record {number}"),
            EditError::OutOfRange { table, number } => {
                write!(
                    f,
                    "{number} is not a {table:?} number (1..={})",
                    table.max()
                )
            }
            EditError::Occupied { table, number } => write!(f, "{table:?} {number} is taken"),
            EditError::Dangling { table, number } => write!(
                f,
                "a reference to a {table:?} record that is not stored names {number}"
            ),
            EditError::NoFreeNumber { table } => write!(f, "no free {table:?} number"),
            EditError::UnknownKind(id) => write!(f, "unknown kind {id}"),
            EditError::OtherFamily => f.write_str("made for the other firmware family"),
            EditError::NotAKind { channel } => write!(f, "channel {channel} has no kind"),
            EditError::Params(e) => e.fmt(f),
            EditError::Unsupported { table } => write!(f, "{table:?} cannot be unnumbered"),
            EditError::NoIndex { what, index } => write!(f, "no {what} entry at index {index}"),
            EditError::Full { what, max } => write!(f, "{what} holds {max} already"),
            EditError::KeySlot { slot } => {
                write!(
                    f,
                    "key slot {slot} is past the keyring (0..{})",
                    keyring::KEY_MAX
                )
            }
            EditError::KeySlotTaken { slot } => write!(f, "another key holds slot {slot}"),
            EditError::NoKey { alg, id } => write!(f, "no {} key with ID {id}", alg.token()),
            EditError::KeyIdRange { alg, id } => {
                let (lo, hi) = alg.id_bounds();
                write!(f, "{id} is not a {} key ID ({lo}..={hi})", alg.token())
            }
            EditError::KeyIdTaken { alg, id } => {
                write!(f, "another {} key has ID {id}", alg.token())
            }
            EditError::NotKept { number } => {
                write!(f, "the list does not hold {number} as a number as read")
            }
            EditError::TooMany { max } => write!(f, "more than {max} members"),
            EditError::SettingsAreaUnreadable => f.write_str(
                "the settings area can't be read, so this can't be stored without replacing that area \
                 (and any keys it holds)",
            ),
            EditError::SettingsAreaNewer => f.write_str(
                "the settings area was written by newer firmware than this app knows, so this can't be stored in it",
            ),
            EditError::NoKeyStorage => f.write_str("upstream firmware has no key storage"),
        }
    }
}

impl std::error::Error for EditError {}

/// `retain` over a member list and its parallel dangling marks: a member that is a number as read is always kept
/// (model.js `remove` filters by identity, which a number never matches).
fn retain_members(members: &mut Vec<u16>, marks: &mut Vec<bool>, keep: impl Fn(u16) -> bool) {
    let mut m = Vec::with_capacity(members.len());
    let mut d = Vec::with_capacity(members.len());
    for (i, &n) in members.iter().enumerate() {
        let loose = member_dangling(marks, i);
        if loose || keep(n) {
            m.push(n);
            d.push(loose);
        }
    }
    *members = m;
    *marks = d;
}

/// `v` in the order `order` gives (a permutation of its indices).
fn permute<T>(v: &mut Vec<T>, order: &[usize]) {
    let mut old: Vec<Option<T>> = std::mem::take(v).into_iter().map(Some).collect();
    *v = order
        .iter()
        .map(|&i| old[i].take().expect("a permutation"))
        .collect();
}

/// The tables model.js `numberAll` numbers, in its order.
const NUMBERED: [Table; 6] = [
    Table::Channels,
    Table::Contacts,
    Table::RxLists,
    Table::Dtmf,
    Table::Aprs,
    Table::Systems,
];

/// model.js `assignNumbers` over a table's numbers: each record's new number (0 = none, JS null),
/// and the references to remap, old number to new. A record that keeps its number, a duplicate of a
/// kept number (references to that number mean the record that kept it) and a record with number 0
/// (nothing can refer to it) add no remap.
fn number_table(nums: &[u16], max: u16) -> (Vec<u16>, HashMap<u16, u16>) {
    let new: Vec<u16> = js_assign_numbers(
        &nums.iter().map(|&n| n as u32).collect::<Vec<_>>(),
        max as u32,
    )
    .into_iter()
    .map(|n| n.map_or(0, |n| n as u16))
    .collect();
    let kept: HashSet<u16> = nums
        .iter()
        .zip(&new)
        .filter(|(o, n)| o == n)
        .map(|(o, _)| *o)
        .collect();
    let mut map = HashMap::new();
    for (&o, &n) in nums.iter().zip(&new) {
        if o != n && o != 0 && !kept.contains(&o) {
            map.entry(o).or_insert(n);
        }
    }
    (new, map)
}

impl Codeplug {
    /// The first channel with number `n` (a reference by number names it).
    pub fn channel(&self, n: u16) -> Option<&ChannelEntry> {
        (n != 0)
            .then(|| self.channels.iter().find(|e| e.channel.number == n))
            .flatten()
    }

    fn chan_index(&self, n: u16) -> Result<usize, EditError> {
        self.channels
            .iter()
            .position(|e| n != 0 && e.channel.number == n)
            .ok_or(EditError::NoRecord {
                table: Table::Channels,
                number: n,
            })
    }

    fn tag_mut(&mut self, n: u16) -> Result<&mut TagState, EditError> {
        let i = self.chan_index(n)?;
        self.channels[i]
            .tag
            .as_mut()
            .ok_or(EditError::NotAKind { channel: n })
    }

    /// channelmodes.js `standIn` onto channel `i`'s record, as `syncModes` does.
    fn sync_stand_in(&mut self, i: usize) {
        let e = &mut self.channels[i];
        if let Some(t) = e.tag.as_ref() {
            stand_in(&mut e.channel, t, &self.systems);
        }
    }

    /// channelmodes.js `setKind(m, c, kind)`. `None` is `setKind(m, c, 0)`: plain, mode DMR (the
    /// JS default; [`Codeplug::set_plain`] picks the mode). A kind the channel already has changes
    /// nothing. A new kind drops the old one's fields and takes the module's new parameters; it
    /// transmits when the module does by default and the channel did (`tagTx`, or for a plain
    /// channel not receive-only); T3 and P25T link the first system of their type; the record is
    /// then the safe stand-in (DMR, receive only; the system's control channel for a kind without
    /// frequencies of its own).
    pub fn set_kind(&mut self, n: u16, kind: Option<Kind>) -> Result<(), EditError> {
        let Some(kind) = kind else {
            return self.set_plain(n, true);
        };
        let id = kind.id(self.family);
        // the kind must be the family's (the fork's `Am` on an upstream model is no kind it knows)
        if Kind::from_id(id, self.family) != kind {
            return Err(EditError::UnknownKind(id));
        }
        kind_codec(id, self.family).ok_or(EditError::UnknownKind(id))?;
        let i = self.chan_index(n)?;
        let systems = std::mem::take(&mut self.systems);
        let r = self.channels[i].js_set_kind(id, &systems, self.family);
        self.systems = systems;
        r
    }

    /// channelmodes.js `setKind(m, c, 0, mode)`: plain, DMR or FM. A channel that had a kind keeps
    /// its transmit allowed as the record's receive-only bit (always receive-only for a kind without
    /// frequencies of its own, unless its base stood on its own).
    pub fn set_plain(&mut self, n: u16, dmr: bool) -> Result<(), EditError> {
        let i = self.chan_index(n)?;
        self.channels[i].clear_kind(dmr);
        Ok(())
    }

    /// The parameters of channel `n`'s kind (`None` for a plain channel, an unknown kind, or no such channel).
    pub fn params(&self, n: u16) -> Option<&Params> {
        self.channel(n).and_then(ChannelEntry::params)
    }

    /// Set channel `n`'s kind parameters; another kind's are refused.
    pub fn set_params(&mut self, n: u16, p: Params) -> Result<(), EditError> {
        let t = self.tag_mut(n)?;
        let codec = kind_codec(t.id, t.family).ok_or(EditError::UnknownKind(t.id))?;
        if codec.new_params().name() != p.name() {
            return Err(EditError::Params(ParamsMismatch::new(t.id, &p)));
        }
        t.params = Some(p);
        Ok(())
    }

    /// Link channel `n` (of a kind) to system `system` (JS `c.system`), which must be a system of the model, or
    /// unlink it (`None`). The record follows the system's control channel, as `syncModes` would. A number no system
    /// holds is refused (`NoRecord`): the editor links a system object, and only `decode` makes a number as read.
    ///
    /// Unlike `set_fallback`, which takes a `FallbackRef::Number` equal to the value the channel already has, this
    /// refuses even the channel's own dangling number: a fallback number is inert data carried as read, but setting a
    /// system re-syncs the record to that system's control channel, and a dangling number has no system to sync to.
    /// A dangling link survives by being left alone; `None` clears it.
    pub fn set_system(&mut self, n: u16, system: Option<u8>) -> Result<(), EditError> {
        if let Some(s) = system
            && !self.has(Table::Systems, s.into())
        {
            return Err(EditError::NoRecord {
                table: Table::Systems,
                number: s.into(),
            });
        }
        self.set_system_unchecked(n, system)
    }

    /// `set_system` without the check: a number no system holds becomes a dangling link (for `raw`, tests only).
    pub(crate) fn set_system_unchecked(
        &mut self,
        n: u16,
        system: Option<u8>,
    ) -> Result<(), EditError> {
        let held = system.is_some_and(|s| self.systems.iter().any(|x| x.number == s));
        let t = self.tag_mut(n)?;
        t.system = system;
        t.system_dangling = system.is_some() && !held;
        let i = self.chan_index(n)?;
        self.sync_stand_in(i);
        Ok(())
    }

    /// Set channel `n`'s (of a kind) fallback (JS `c.fallback`): a `Channel` must be a channel of the model; a
    /// `Number` (a number as read, which only `decode` makes) only as the value it already has.
    pub fn set_fallback(&mut self, n: u16, fb: Option<FallbackRef>) -> Result<(), EditError> {
        let now = self.tag_mut(n)?.fallback;
        self.check_fallback(fb, now)?;
        self.tag_mut(n)?.fallback = fb;
        Ok(())
    }

    /// `set_fallback` without the check (for `raw`, tests only).
    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn set_fallback_unchecked(
        &mut self,
        n: u16,
        fb: Option<FallbackRef>,
    ) -> Result<(), EditError> {
        self.tag_mut(n)?.fallback = fb;
        Ok(())
    }

    /// model.js `remove()`'s reference clearing, for the records of table `t` whose numbers are in `gone`: every
    /// reference to one of them is cleared (a list or zone member leaves its list) as JS clears the references to
    /// the removed objects. The records themselves are not touched.
    pub(crate) fn clear_refs(&mut self, t: Table, gone: &HashSet<u16>) {
        if gone.is_empty() {
            return;
        }
        let hit = |n: u16| n != 0 && gone.contains(&n);
        match t {
            Table::Channels => {
                for z in &mut self.zones {
                    retain_members(&mut z.channels, &mut z.dangling, |c| !hit(c));
                }
                let fb = |f: &mut Option<FallbackRef>| {
                    if let Some(FallbackRef::Channel(c)) = *f
                        && hit(c)
                    {
                        *f = None;
                    }
                };
                for e in &mut self.channels {
                    if let Some(t) = e.tag.as_mut() {
                        fb(&mut t.fallback);
                    }
                }
                for s in &mut self.systems {
                    fb(&mut s.fallback);
                }
            }
            Table::Contacts => {
                for c in self.records_mut() {
                    if !c.dangling.contact && hit(c.tx_contact) {
                        c.tx_contact = 0;
                    }
                }
                for l in &mut self.rx_lists {
                    retain_members(&mut l.members, &mut l.dangling, |c| !hit(c));
                }
            }
            Table::RxLists => {
                for c in self.records_mut() {
                    if !c.dangling.rx_list && hit(c.rx_list as u16) {
                        c.rx_list = 0;
                    }
                }
            }
            Table::Aprs => {
                for c in self.records_mut() {
                    if !c.dangling.aprs && hit(c.aprs as u16) {
                        c.aprs = 0;
                    }
                }
            }
            Table::Dtmf => {}
            Table::Systems => {
                for e in &mut self.channels {
                    if !e.system_dangling() && e.system().is_some_and(|s| hit(s as u16)) {
                        e.clear_kind(true);
                        e.channel.flags.rx_only = true;
                    }
                }
            }
        }
    }

    /// model.js `remove(m, "channels", [c])`: the channel leaves the zones, and every fallback to it
    /// (a channel's or a system's) goes (channelmodes.js `removeModes`).
    ///
    /// References are numbers: when another channel still holds `n` (numbers shared, which only a direct write to
    /// the sealed fields can make), the references to `n` are left alone, as they now name that channel; the same holds
    /// for every `remove_*`.
    pub fn remove_channel(&mut self, n: u16) -> Result<(), EditError> {
        let i = self.chan_index(n)?;
        self.channels.remove(i);
        if !self.channels.iter().any(|e| e.channel.number == n) {
            self.clear_refs(Table::Channels, &HashSet::from([n]));
        }
        Ok(())
    }

    /// model.js `remove(m, "contacts", [c])`: no channel or VFO keeps it as its contact, and it
    /// leaves every rx list.
    pub fn remove_contact(&mut self, n: u16) -> Result<(), EditError> {
        let i = self.contact_index(n)?;
        self.contacts.remove(i);
        if !self.contacts.iter().any(|c| c.number == n) {
            self.clear_refs(Table::Contacts, &HashSet::from([n]));
        }
        Ok(())
    }

    /// model.js `remove(m, "rxLists", [l])`: no channel or VFO keeps it.
    pub fn remove_rx_list(&mut self, n: u8) -> Result<(), EditError> {
        let i = self
            .rx_lists
            .iter()
            .position(|l| n != 0 && l.number == n)
            .ok_or(EditError::NoRecord {
                table: Table::RxLists,
                number: n as u16,
            })?;
        self.rx_lists.remove(i);
        if !self.rx_lists.iter().any(|l| l.number == n) {
            self.clear_refs(Table::RxLists, &HashSet::from([n as u16]));
        }
        Ok(())
    }

    /// model.js `remove(m, "aprs", [a])`: no channel or VFO keeps it; `encode` erases its record.
    pub fn remove_aprs(&mut self, n: u8) -> Result<(), EditError> {
        let i = self
            .aprs
            .iter()
            .position(|a| n != 0 && a.number == n)
            .ok_or(EditError::NoRecord {
                table: Table::Aprs,
                number: n as u16,
            })?;
        self.aprs.remove(i);
        if !self.aprs.iter().any(|a| a.number == n) {
            self.clear_refs(Table::Aprs, &HashSet::from([n as u16]));
        }
        Ok(())
    }

    /// model.js `remove(m, "dtmfContacts", [d])`: nothing refers to a DTMF contact; `encode` erases its record.
    pub fn remove_dtmf(&mut self, n: u8) -> Result<(), EditError> {
        let i = self
            .dtmf_contacts
            .iter()
            .position(|d| n != 0 && d.number == n)
            .ok_or(EditError::NoRecord {
                table: Table::Dtmf,
                number: n as u16,
            })?;
        self.dtmf_contacts.remove(i);
        Ok(())
    }

    /// model.js `remove(m, "systems", [s])` (channelmodes.js `removeModes`): each channel of a kind
    /// on it becomes plain DMR, receive only (its record holds the system's frequencies, where it
    /// must not transmit). Its secret and entries go with it.
    pub fn remove_system(&mut self, n: u8) -> Result<(), EditError> {
        let i = self
            .systems
            .iter()
            .position(|s| n != 0 && s.number == n)
            .ok_or(EditError::NoRecord {
                table: Table::Systems,
                number: n as u16,
            })?;
        self.systems.remove(i);
        for e in &mut self.channels {
            if e.system() == Some(n) && !e.system_dangling() {
                // a kind whose system is optional (upstream NXDN) keeps its kind, with no system
                let optional = e
                    .tag
                    .as_ref()
                    .and_then(|t| kind_codec(t.id, t.family))
                    .is_some_and(|c| c.optional_system());
                if optional {
                    if let Some(t) = e.tag.as_mut() {
                        t.system = None;
                    }
                    continue;
                }
                e.clear_kind(true);
                e.channel.flags.rx_only = true;
            }
        }
        Ok(())
    }

    fn contact_index(&self, n: u16) -> Result<usize, EditError> {
        self.contacts
            .iter()
            .position(|c| n != 0 && c.number == n)
            .ok_or(EditError::NoRecord {
                table: Table::Contacts,
                number: n,
            })
    }

    /// Every channel record and VFO (the holders of contact, rx list and APRS references).
    fn records_mut(&mut self) -> impl Iterator<Item = &mut Channel> {
        self.channels
            .iter_mut()
            .map(|e| &mut e.channel)
            .chain(self.vfo.iter_mut().flatten())
    }

    /// The numbers of a table's records, in model order.
    fn numbers(&self, t: Table) -> Vec<u16> {
        match t {
            Table::Channels => self.channels.iter().map(|e| e.channel.number).collect(),
            Table::Contacts => self.contacts.iter().map(|c| c.number).collect(),
            Table::RxLists => self.rx_lists.iter().map(|l| l.number as u16).collect(),
            Table::Dtmf => self.dtmf_contacts.iter().map(|d| d.number as u16).collect(),
            Table::Aprs => self.aprs.iter().map(|a| a.number as u16).collect(),
            Table::Systems => self.systems.iter().map(|s| s.number as u16).collect(),
        }
    }

    fn set_number(&mut self, t: Table, i: usize, n: u16) {
        match t {
            Table::Channels => self.channels[i].channel.number = n,
            Table::Contacts => self.contacts[i].number = n,
            Table::RxLists => self.rx_lists[i].number = n as u8,
            Table::Dtmf => self.dtmf_contacts[i].number = n as u8,
            Table::Aprs => self.aprs[i].number = n as u8,
            Table::Systems => self.systems[i].number = n as u8,
        }
    }

    /// Every reference to a record of table `t`, as the number it holds (0: none).
    fn refs(&self, t: Table) -> Vec<u16> {
        let recs = self
            .channels
            .iter()
            .map(|e| &e.channel)
            .chain(self.vfo.iter().flatten());
        match t {
            Table::Channels => {
                let fb = self
                    .channels
                    .iter()
                    .filter_map(ChannelEntry::fallback)
                    .chain(self.systems.iter().filter_map(|s| s.fallback))
                    .map(|f| match f {
                        FallbackRef::Channel(n) | FallbackRef::Number(n) => n,
                    });
                self.zones
                    .iter()
                    .flat_map(|z| z.channels.iter().copied())
                    .chain(fb)
                    .collect()
            }
            Table::Contacts => recs
                .map(|c| c.tx_contact)
                .chain(self.rx_lists.iter().flat_map(|l| l.members.iter().copied()))
                .collect(),
            Table::RxLists => recs.map(|c| c.rx_list as u16).collect(),
            Table::Dtmf => Vec::new(),
            Table::Aprs => recs.map(|c| c.aprs as u16).collect(),
            Table::Systems => self
                .channels
                .iter()
                .filter_map(|e| e.system().map(u16::from))
                .collect(),
        }
    }

    /// The numbers that references to table `t` hold but no record has (numbers as read), and a
    /// channel fallback's `Number`, which never follows a channel.
    fn dangling(&self, t: Table) -> HashSet<u16> {
        let held: HashSet<u16> = self.numbers(t).into_iter().collect();
        let mut out: HashSet<u16> = self
            .refs(t)
            .into_iter()
            .filter(|n| *n != 0 && !held.contains(n))
            .collect();
        if t == Table::Channels {
            for f in self
                .channels
                .iter()
                .filter_map(ChannelEntry::fallback)
                .chain(self.systems.iter().filter_map(|s| s.fallback))
            {
                if let FallbackRef::Number(n) = f {
                    out.insert(n);
                }
            }
        }
        // a channel's reference that is a number as read, even where a record now holds that number
        for c in self
            .channels
            .iter()
            .map(|e| &e.channel)
            .chain(self.vfo.iter().flatten())
        {
            let (on, n) = match t {
                Table::Contacts => (c.dangling.contact, c.tx_contact),
                Table::RxLists => (c.dangling.rx_list, c.rx_list as u16),
                Table::Aprs => (c.dangling.aprs, c.aprs as u16),
                _ => (false, 0),
            };
            if on && n != 0 {
                out.insert(n);
            }
        }
        // a zone or list member, or a channel's system, that is a number as read
        let marked = |v: &[u16], m: &[bool]| -> Vec<u16> {
            v.iter()
                .enumerate()
                .filter(|(i, _)| member_dangling(m, *i))
                .map(|(_, &n)| n)
                .collect()
        };
        match t {
            Table::Channels => {
                for z in &self.zones {
                    out.extend(marked(&z.channels, &z.dangling));
                }
            }
            Table::Contacts => {
                for l in &self.rx_lists {
                    out.extend(marked(&l.members, &l.dangling));
                }
            }
            Table::Systems => {
                for e in &self.channels {
                    if let Some(s) = e.system().filter(|_| e.system_dangling()) {
                        out.insert(s as u16);
                    }
                }
            }
            _ => {}
        }
        out.remove(&0);
        out
    }

    /// Every reference to a record of table `t` that holds an old number of `map` now holds the new
    /// one (0: the record has none, JS `refNumber` of an unnumbered record). These are exactly the
    /// references the web app holds as objects.
    pub(crate) fn remap(&mut self, t: Table, map: &HashMap<u16, u16>) {
        if map.is_empty() {
            return;
        }
        let to = |n: u16| map.get(&n).copied();
        match t {
            Table::Channels => {
                for z in &mut self.zones {
                    for (i, c) in z.channels.iter_mut().enumerate() {
                        if !member_dangling(&z.dangling, i)
                            && let Some(n) = to(*c)
                        {
                            *c = n;
                        }
                    }
                }
                let fb = |f: &mut Option<FallbackRef>| {
                    if let Some(FallbackRef::Channel(c)) = *f
                        && let Some(n) = to(c)
                    {
                        *f = (n != 0).then_some(FallbackRef::Channel(n));
                    }
                };
                for e in &mut self.channels {
                    if let Some(t) = e.tag.as_mut() {
                        fb(&mut t.fallback);
                    }
                }
                for s in &mut self.systems {
                    fb(&mut s.fallback);
                }
            }
            Table::Contacts => {
                for c in self.records_mut() {
                    if !c.dangling.contact
                        && let Some(n) = to(c.tx_contact)
                    {
                        c.tx_contact = n;
                    }
                }
                for l in &mut self.rx_lists {
                    for (i, c) in l.members.iter_mut().enumerate() {
                        if !member_dangling(&l.dangling, i)
                            && let Some(n) = to(*c)
                        {
                            *c = n;
                        }
                    }
                }
            }
            Table::RxLists => {
                for c in self.records_mut() {
                    if !c.dangling.rx_list
                        && let Some(n) = to(c.rx_list as u16)
                    {
                        c.rx_list = n as u8;
                    }
                }
            }
            Table::Dtmf => {}
            Table::Aprs => {
                for c in self.records_mut() {
                    if !c.dangling.aprs
                        && let Some(n) = to(c.aprs as u16)
                    {
                        c.aprs = n as u8;
                    }
                }
            }
            Table::Systems => {
                for e in &mut self.channels {
                    if let Some(t) = e.tag.as_mut()
                        && !t.system_dangling
                        && let Some(s) = t.system
                        && let Some(n) = to(s as u16)
                    {
                        t.system = (n != 0).then_some(n as u8);
                    }
                }
            }
        }
    }

    /// Move the record numbered `from` to `to`, every reference following it (as the web app's object
    /// references do when the editor sets `.number`): for a channel its zone slots, the fallbacks that
    /// name it and its tag (written at its number); for a contact the channels' and VFOs' contact and
    /// the rx lists' members; for an rx list the channels' and VFOs'; for a system the channels' system
    /// (their tags' system byte and stand-in). Refused, the model unchanged, when `to` is out of range,
    /// another record's, or named by a reference to no record (it would silently take that reference).
    pub fn renumber(&mut self, t: Table, from: u16, to: u16) -> Result<(), EditError> {
        let nums = self.numbers(t);
        let i = nums
            .iter()
            .position(|&n| from != 0 && n == from)
            .ok_or(EditError::NoRecord {
                table: t,
                number: from,
            })?;
        if !(1..=t.max()).contains(&to) {
            return Err(EditError::OutOfRange {
                table: t,
                number: to,
            });
        }
        if from == to {
            return Ok(());
        }
        if nums.contains(&to) {
            return Err(EditError::Occupied {
                table: t,
                number: to,
            });
        }
        if self.dangling(t).contains(&to) {
            return Err(EditError::Dangling {
                table: t,
                number: to,
            });
        }
        self.set_number(t, i, to);
        self.remap(t, &HashMap::from([(from, to)]));
        Ok(())
    }

    /// Take the number from the record numbered `n` (JS `x.number = null`, as CSV import does for a
    /// row matched by name with a blank Number), its references kept: until [`Codeplug::assign_numbers`]
    /// (or `encode`, which numbers a copy) it holds a provisional number above the table's maximum, which
    /// `is_numbered` reports false for and JS `assignNumbers` treats as none.
    pub fn unnumber(&mut self, t: Table, n: u16) -> Result<(), EditError> {
        if t == Table::Systems {
            return Err(EditError::Unsupported { table: t });
        }
        let nums = self.numbers(t);
        let i = nums
            .iter()
            .position(|&x| n != 0 && x == n)
            .ok_or(EditError::NoRecord {
                table: t,
                number: n,
            })?;
        if !self.is_numbered(t, n) {
            return Ok(());
        }
        let used: HashSet<u16> = nums.into_iter().chain(self.refs(t)).collect();
        let p = (t.max() + 1..=t.ref_max())
            .find(|p| !used.contains(p))
            .ok_or(EditError::NoFreeNumber { table: t })?;
        self.set_number(t, i, p);
        self.remap(t, &HashMap::from([(n, p)]));
        Ok(())
    }

    /// Whether `number` is one a record of table `t` is written at (1..=max); a record whose number is
    /// not has none yet (JS null).
    pub fn is_numbered(&self, t: Table, number: u16) -> bool {
        (1..=t.max()).contains(&number)
    }

    /// Whether `encode` must number the model first (JS `numberAll` would change a number).
    fn needs_numbers(&self) -> bool {
        NUMBERED.into_iter().any(|t| {
            let nums = self.numbers(t);
            let mut seen = HashSet::new();
            nums.iter()
                .any(|&n| !self.is_numbered(t, n) || !seen.insert(n))
        })
    }

    /// model.js `numberAll`: every record without a number, or with one an earlier record has, takes
    /// the lowest free one (none past the table's maximum), and every reference to it follows.
    pub fn assign_numbers(&mut self) {
        for t in NUMBERED {
            self.assign_numbers_of(t);
        }
    }

    /// editor/app.js `renumber(tab)` for table `t`: the records put in number order (those without a number first,
    /// as JS sorts null as 0; the model's order kept among equals) and numbered 1..n, every reference following its
    /// record (a number two records share means the first, as everywhere). Refused, the model unchanged, when the
    /// table holds more records than it has numbers, or when a record would take a number that a reference to no
    /// record holds (it would silently take that reference, as [`Codeplug::renumber`] refuses).
    pub(crate) fn compact_numbers(&mut self, t: Table) -> Result<(), EditError> {
        let nums = self.numbers(t);
        if nums.len() > t.max() as usize {
            return Err(EditError::NoFreeNumber { table: t });
        }
        let key = |n: u16| if self.is_numbered(t, n) { n } else { 0 };
        let mut order: Vec<usize> = (0..nums.len()).collect();
        order.sort_by_key(|&i| key(nums[i]));
        let mut new = vec![0u16; nums.len()];
        for (k, &i) in order.iter().enumerate() {
            new[i] = k as u16 + 1;
        }
        let dangling = self.dangling(t);
        let mut map = HashMap::new();
        let mut seen = HashSet::new();
        for (&o, &n) in nums.iter().zip(&new) {
            if o != n && dangling.contains(&n) {
                return Err(EditError::Dangling {
                    table: t,
                    number: n,
                });
            }
            if o != 0 && seen.insert(o) && o != n {
                map.insert(o, n);
            }
        }
        match t {
            Table::Channels => permute(&mut self.channels, &order),
            Table::Contacts => permute(&mut self.contacts, &order),
            Table::RxLists => permute(&mut self.rx_lists, &order),
            Table::Dtmf => permute(&mut self.dtmf_contacts, &order),
            Table::Aprs => permute(&mut self.aprs, &order),
            Table::Systems => permute(&mut self.systems, &order),
        }
        for k in 0..nums.len() {
            self.set_number(t, k, k as u16 + 1);
        }
        self.remap(t, &map);
        Ok(())
    }

    /// model.js `assignNumbers(m[table], LIMITS[table])` for one table, every reference following.
    pub fn assign_numbers_of(&mut self, t: Table) {
        let (new, map) = number_table(&self.numbers(t), t.max());
        for (i, n) in new.into_iter().enumerate() {
            self.set_number(t, i, n);
        }
        self.remap(t, &map);
    }
}

// --- the sealed API: adding records, editing them, setting references, the keyring ---

/// A record whose number and references are sealed: what an `edit_*` closure may not change, saved before it runs
/// and put back after (even when it panics), so replacing the whole record changes only its open fields.
pub(crate) trait Sealed {
    type Saved;
    fn save(&self) -> Self::Saved;
    fn restore(&mut self, saved: Self::Saved);
}

impl Sealed for Channel {
    type Saved = (u16, u16, u8, u8, Dangling);
    fn save(&self) -> Self::Saved {
        (
            self.number,
            self.tx_contact,
            self.rx_list,
            self.aprs,
            self.dangling,
        )
    }
    fn restore(&mut self, s: Self::Saved) {
        (
            self.number,
            self.tx_contact,
            self.rx_list,
            self.aprs,
            self.dangling,
        ) = s;
    }
}

impl Sealed for Contact {
    type Saved = u16;
    fn save(&self) -> u16 {
        self.number
    }
    fn restore(&mut self, s: u16) {
        self.number = s;
    }
}

impl Sealed for RxList {
    type Saved = (u8, Vec<u16>, Vec<bool>);
    fn save(&self) -> Self::Saved {
        (self.number, self.members.clone(), self.dangling.clone())
    }
    fn restore(&mut self, s: Self::Saved) {
        (self.number, self.members, self.dangling) = s;
    }
}

impl Sealed for Zone {
    type Saved = (Option<u8>, Vec<u16>, Vec<bool>);
    fn save(&self) -> Self::Saved {
        (self.slot, self.channels.clone(), self.dangling.clone())
    }
    fn restore(&mut self, s: Self::Saved) {
        (self.slot, self.channels, self.dangling) = s;
    }
}

impl Sealed for DtmfContact {
    type Saved = u8;
    fn save(&self) -> u8 {
        self.number
    }
    fn restore(&mut self, s: u8) {
        self.number = s;
    }
}

impl Sealed for AprsConfig {
    type Saved = u8;
    fn save(&self) -> u8 {
        self.number
    }
    fn restore(&mut self, s: u8) {
        self.number = s;
    }
}

impl Sealed for System {
    type Saved = (u8, Option<FallbackRef>, Vec<u8>, Vec<u8>);
    fn save(&self) -> Self::Saved {
        (
            self.number,
            self.fallback,
            self.raw_header.clone(),
            self.raw_block.clone(),
        )
    }
    fn restore(&mut self, s: Self::Saved) {
        (self.number, self.fallback, self.raw_header, self.raw_block) = s;
    }
}

impl Sealed for Key {
    type Saved = (Option<u16>, u16, KeyAlg);
    fn save(&self) -> Self::Saved {
        (self.slot, self.id, self.alg)
    }
    fn restore(&mut self, s: Self::Saved) {
        (self.slot, self.id, self.alg) = s;
    }
}

/// Runs `f` on `rec`; its sealed fields are as they were afterwards, however `f` returns.
fn edit_sealed<T: Sealed, R>(rec: &mut T, f: impl FnOnce(&mut T) -> R) -> R {
    struct Restore<'a, T: Sealed> {
        rec: &'a mut T,
        saved: Option<T::Saved>,
    }
    impl<T: Sealed> Drop for Restore<'_, T> {
        fn drop(&mut self) {
            if let Some(s) = self.saved.take() {
                self.rec.restore(s);
            }
        }
    }
    let saved = rec.save();
    let g = Restore {
        rec,
        saved: Some(saved),
    };
    f(&mut *g.rec)
}

impl Codeplug {
    fn has(&self, t: Table, n: u16) -> bool {
        n != 0 && self.numbers(t).contains(&n)
    }

    /// `Ok` when `n` is 0 (no reference) or a record of `t` has it.
    fn check_ref(&self, t: Table, n: u16) -> Result<(), EditError> {
        if n == 0 || self.has(t, n) {
            Ok(())
        } else {
            Err(EditError::NoRecord {
                table: t,
                number: n,
            })
        }
    }

    /// A fallback the model may take: a channel it holds, none, or the `Number` (as read) it holds `now`.
    fn check_fallback(
        &self,
        fb: Option<FallbackRef>,
        now: Option<FallbackRef>,
    ) -> Result<(), EditError> {
        match fb {
            Some(FallbackRef::Channel(c)) if c == 0 || !self.has(Table::Channels, c) => {
                Err(EditError::NoRecord {
                    table: Table::Channels,
                    number: c,
                })
            }
            Some(FallbackRef::Number(c)) if fb != now => Err(EditError::NoRecord {
                table: Table::Channels,
                number: c,
            }),
            _ => Ok(()),
        }
    }

    /// The number model.js `numberAll` gives a record appended to table `t` now (records without a number before
    /// it take theirs first, in model order); `NoFreeNumber` when none is left. On success the table's numbers are
    /// applied (the new record's included, as the last) and the references follow; on error nothing changed.
    fn number_new(&mut self, t: Table, push: impl FnOnce(&mut Self)) -> Result<u16, EditError> {
        let mut nums = self.numbers(t);
        nums.push(0);
        let (new, map) = number_table(&nums, t.max());
        let n = *new.last().expect("one pushed");
        if n == 0 {
            return Err(EditError::NoFreeNumber { table: t });
        }
        push(self);
        for (i, k) in new.into_iter().enumerate() {
            self.set_number(t, i, k);
        }
        self.remap(t, &map);
        Ok(n)
    }

    /// Add a channel (plain; give it a kind with [`Codeplug::set_kind`]) at the number `assign_numbers` would give
    /// it, which is returned. Its contact, RX list and APRS references must name records of the model (or none);
    /// `NoFreeNumber` when every number is taken.
    pub fn add_channel(&mut self, mut ch: Channel) -> Result<u16, EditError> {
        self.check_ref(Table::Contacts, ch.tx_contact)?;
        self.check_ref(Table::RxLists, ch.rx_list.into())?;
        self.check_ref(Table::Aprs, ch.aprs.into())?;
        ch.dangling = Dangling::default();
        ch.number = 0;
        self.number_new(Table::Channels, |cp| {
            cp.channels.push(ChannelEntry::plain(ch))
        })
    }

    /// Add a contact; returns its number.
    pub fn add_contact(&mut self, mut c: Contact) -> Result<u16, EditError> {
        c.number = 0;
        self.number_new(Table::Contacts, |cp| cp.contacts.push(c))
    }

    /// Add an RX group list; every member must be a contact of the model. Returns its number.
    pub fn add_rx_list(&mut self, mut l: RxList) -> Result<u16, EditError> {
        for &m in &l.members {
            self.check_ref(Table::Contacts, m)?;
        }
        l.members.retain(|&m| m != 0);
        l.dangling = Vec::new();
        l.number = 0;
        self.number_new(Table::RxLists, |cp| cp.rx_lists.push(l))
    }

    /// Add a DTMF contact; returns its number.
    pub fn add_dtmf(&mut self, mut d: DtmfContact) -> Result<u16, EditError> {
        d.number = 0;
        self.number_new(Table::Dtmf, |cp| cp.dtmf_contacts.push(d))
    }

    /// Add an APRS configuration; returns its number.
    pub fn add_aprs(&mut self, mut a: AprsConfig) -> Result<u16, EditError> {
        a.number = 0;
        self.number_new(Table::Aprs, |cp| cp.aprs.push(a))
    }

    /// Add a trunking system; its fallback, if a channel, must be one of the model. Returns its number.
    pub fn add_system(&mut self, mut s: System) -> Result<u16, EditError> {
        // a system made for the other family reads its type with the other registry
        if s.family != self.family {
            return Err(EditError::OtherFamily);
        }
        self.check_fallback(s.fallback, None)?;
        s.number = 0;
        self.number_new(Table::Systems, |cp| cp.systems.push(s))
    }

    /// Add a zone at the end (zones are not numbered: their order is the order written); every member must be a
    /// channel of the model. Returns its index. `Full` past the radio's zones.
    pub fn add_zone(&mut self, mut z: Zone) -> Result<usize, EditError> {
        if self.zones.len() >= MAX_ZONES {
            return Err(EditError::Full {
                what: "zones",
                max: MAX_ZONES,
            });
        }
        for &c in &z.channels {
            self.check_ref(Table::Channels, c)?;
        }
        z.channels.retain(|&c| c != 0);
        z.dangling = Vec::new();
        z.slot = None;
        self.zones.push(z);
        Ok(self.zones.len() - 1)
    }

    /// Remove the zone at `index` (nothing refers to a zone).
    pub fn remove_zone(&mut self, index: usize) -> Result<Zone, EditError> {
        if index >= self.zones.len() {
            return Err(EditError::NoIndex {
                what: "zones",
                index,
            });
        }
        Ok(self.zones.remove(index))
    }

    fn channel_entry_mut(&mut self, n: u16) -> Result<&mut ChannelEntry, EditError> {
        let i = self.chan_index(n)?;
        Ok(&mut self.channels[i])
    }

    fn index_of(&self, t: Table, n: u16) -> Result<usize, EditError> {
        self.numbers(t)
            .iter()
            .position(|&x| n != 0 && x == n)
            .ok_or(EditError::NoRecord {
                table: t,
                number: n,
            })
    }

    /// Edit channel `n`'s record: every field but its number and its references, which stay as they are even if
    /// `f` replaces the whole record (use the `set_*` setters for those). Its kind is changed by `set_kind`.
    pub fn edit_channel<R>(
        &mut self,
        n: u16,
        f: impl FnOnce(&mut Channel) -> R,
    ) -> Result<R, EditError> {
        Ok(edit_sealed(&mut self.channel_entry_mut(n)?.channel, f))
    }

    /// Edit contact `n` (everything but its number).
    pub fn edit_contact<R>(
        &mut self,
        n: u16,
        f: impl FnOnce(&mut Contact) -> R,
    ) -> Result<R, EditError> {
        let i = self.index_of(Table::Contacts, n)?;
        Ok(edit_sealed(&mut self.contacts[i], f))
    }

    /// Edit RX list `n` (its name: its number and members are sealed; see [`Codeplug::set_members`]).
    pub fn edit_rx_list<R>(
        &mut self,
        n: u8,
        f: impl FnOnce(&mut RxList) -> R,
    ) -> Result<R, EditError> {
        let i = self.index_of(Table::RxLists, n.into())?;
        Ok(edit_sealed(&mut self.rx_lists[i], f))
    }

    /// Edit DTMF contact `n` (everything but its number).
    pub fn edit_dtmf<R>(
        &mut self,
        n: u8,
        f: impl FnOnce(&mut DtmfContact) -> R,
    ) -> Result<R, EditError> {
        let i = self.index_of(Table::Dtmf, n.into())?;
        Ok(edit_sealed(&mut self.dtmf_contacts[i], f))
    }

    /// Edit APRS configuration `n` (everything but its number).
    pub fn edit_aprs<R>(
        &mut self,
        n: u8,
        f: impl FnOnce(&mut AprsConfig) -> R,
    ) -> Result<R, EditError> {
        let i = self.index_of(Table::Aprs, n.into())?;
        Ok(edit_sealed(&mut self.aprs[i], f))
    }

    /// Edit system `n` (everything but its number and fallback; see [`Codeplug::set_system_fallback`]). The
    /// channels of a kind linked to it take its control channel again, as `syncModes` would.
    pub fn edit_system<R>(
        &mut self,
        n: u8,
        f: impl FnOnce(&mut System) -> R,
    ) -> Result<R, EditError> {
        let i = self.index_of(Table::Systems, n.into())?;
        let r = edit_sealed(&mut self.systems[i], f);
        for c in 0..self.channels.len() {
            if self.channels[c].system() == Some(n) && !self.channels[c].system_dangling() {
                self.sync_stand_in(c);
            }
        }
        Ok(r)
    }

    /// Edit the zone at `index` (its name: its slot and channels are sealed; see
    /// [`Codeplug::set_zone_channels`]).
    pub fn edit_zone<R>(
        &mut self,
        index: usize,
        f: impl FnOnce(&mut Zone) -> R,
    ) -> Result<R, EditError> {
        let z = self.zones.get_mut(index).ok_or(EditError::NoIndex {
            what: "zones",
            index,
        })?;
        Ok(edit_sealed(z, f))
    }

    /// Channel `ch`'s transmit contact: `Some(n)` must be a contact of the model; `None` clears it.
    pub fn set_contact(&mut self, ch: u16, contact: Option<u16>) -> Result<(), EditError> {
        let n = contact.unwrap_or(0);
        if contact.is_some() && !self.has(Table::Contacts, n) {
            return Err(EditError::NoRecord {
                table: Table::Contacts,
                number: n,
            });
        }
        let c = &mut self.channel_entry_mut(ch)?.channel;
        c.tx_contact = n;
        c.dangling.contact = false;
        Ok(())
    }

    /// Channel `ch`'s RX group list: `Some(n)` must be a list of the model; `None` clears it.
    pub fn set_rx_list(&mut self, ch: u16, list: Option<u8>) -> Result<(), EditError> {
        let n = list.unwrap_or(0);
        if list.is_some() && !self.has(Table::RxLists, n.into()) {
            return Err(EditError::NoRecord {
                table: Table::RxLists,
                number: n.into(),
            });
        }
        let c = &mut self.channel_entry_mut(ch)?.channel;
        c.rx_list = n;
        c.dangling.rx_list = false;
        Ok(())
    }

    /// Channel `ch`'s APRS configuration: `Some(n)` must be one of the model; `None` clears it.
    pub fn set_aprs(&mut self, ch: u16, aprs: Option<u8>) -> Result<(), EditError> {
        let n = aprs.unwrap_or(0);
        if aprs.is_some() && !self.has(Table::Aprs, n.into()) {
            return Err(EditError::NoRecord {
                table: Table::Aprs,
                number: n.into(),
            });
        }
        let c = &mut self.channel_entry_mut(ch)?.channel;
        c.aprs = n;
        c.dangling.aprs = false;
        Ok(())
    }

    /// RX list `list`'s members, in order; each must be a contact of the model.
    pub fn set_members(&mut self, list: u8, members: Vec<u16>) -> Result<(), EditError> {
        let i = self.index_of(Table::RxLists, list.into())?;
        for &m in &members {
            if !self.has(Table::Contacts, m) {
                return Err(EditError::NoRecord {
                    table: Table::Contacts,
                    number: m,
                });
            }
        }
        let l = &mut self.rx_lists[i];
        l.members = members;
        l.dangling = Vec::new();
        Ok(())
    }

    /// The channels of the zone at `index`, in order; each must be a channel of the model.
    pub fn set_zone_channels(&mut self, index: usize, channels: Vec<u16>) -> Result<(), EditError> {
        if index >= self.zones.len() {
            return Err(EditError::NoIndex {
                what: "zones",
                index,
            });
        }
        for &c in &channels {
            if !self.has(Table::Channels, c) {
                return Err(EditError::NoRecord {
                    table: Table::Channels,
                    number: c,
                });
            }
        }
        let z = &mut self.zones[index];
        z.channels = channels;
        z.dangling = Vec::new();
        Ok(())
    }

    /// Zone `index`'s members as stored: a number as read (dangling mark set) is `Kept`, unless a channel now has
    /// its number, when it reads as `Record`.
    pub fn zone_members(&self, index: usize) -> Option<Vec<Member>> {
        let z = self.zones.get(index)?;
        Some(self.read_members(Table::Channels, &z.channels, &z.dangling))
    }

    /// RX list `list`'s members as stored (see [`Codeplug::zone_members`]; contacts).
    pub fn rx_members(&self, list: u8) -> Option<Vec<Member>> {
        let l = self.rx_lists.iter().find(|l| l.number == list)?;
        Some(self.read_members(Table::Contacts, &l.members, &l.dangling))
    }

    fn read_members(&self, t: Table, members: &[u16], marks: &[bool]) -> Vec<Member> {
        members
            .iter()
            .enumerate()
            .map(|(i, &n)| {
                if member_dangling(marks, i) && !self.has(t, n) {
                    Member::Kept(n)
                } else {
                    Member::Record(n)
                }
            })
            .collect()
    }

    /// Check `members` against pool `t` and the list's current `members`/`marks`; the new members and marks.
    fn build_members(
        &self,
        t: Table,
        max: usize,
        cur: &[u16],
        marks: &[bool],
        members: &[Member],
    ) -> Result<(Vec<u16>, Vec<bool>), EditError> {
        if members.len() > max {
            return Err(EditError::TooMany { max });
        }
        let mut out = Vec::with_capacity(members.len());
        let mut loose = Vec::with_capacity(members.len());
        // how many times each number is held with its mark set: a `Kept` uses one up
        let mut held: Vec<u16> = cur
            .iter()
            .enumerate()
            .filter(|&(i, _)| member_dangling(marks, i))
            .map(|(_, &c)| c)
            .collect();
        for &m in members {
            match m {
                Member::Record(n) => {
                    if !self.has(t, n) {
                        return Err(EditError::NoRecord {
                            table: t,
                            number: n,
                        });
                    }
                    out.push(n);
                    loose.push(false);
                }
                Member::Kept(n) => {
                    let Some(at) = held.iter().position(|&c| c == n) else {
                        return Err(EditError::NotKept { number: n });
                    };
                    held.swap_remove(at);
                    out.push(n);
                    loose.push(true);
                }
            }
        }
        Ok((out, loose))
    }

    /// Set zone `index`'s members (at most 80), keeping the dangling ones given as `Kept`. See [`Member`].
    pub fn set_zone_members(
        &mut self,
        index: usize,
        members: Vec<Member>,
    ) -> Result<(), EditError> {
        self.guard_area(|cp| cp.put_zone_members(index, members))
    }

    fn put_zone_members(&mut self, index: usize, members: Vec<Member>) -> Result<(), EditError> {
        let z = self.zones.get(index).ok_or(EditError::NoIndex {
            what: "zones",
            index,
        })?;
        let (ch, marks) =
            self.build_members(Table::Channels, 80, &z.channels, &z.dangling, &members)?;
        let z = &mut self.zones[index];
        z.channels = ch;
        z.dangling = marks;
        Ok(())
    }

    /// Set RX list `list`'s members (at most 32), keeping the dangling ones given as `Kept`. See [`Member`].
    pub fn set_rx_members(&mut self, list: u8, members: Vec<Member>) -> Result<(), EditError> {
        self.guard_area(|cp| cp.put_rx_members(list, members))
    }

    fn put_rx_members(&mut self, list: u8, members: Vec<Member>) -> Result<(), EditError> {
        let i = self.index_of(Table::RxLists, list.into())?;
        let l = &self.rx_lists[i];
        let (m, marks) =
            self.build_members(Table::Contacts, 32, &l.members, &l.dangling, &members)?;
        let l = &mut self.rx_lists[i];
        l.members = m;
        l.dangling = marks;
        Ok(())
    }

    /// System `n`'s fallback (JS `s.fallback`): a `Channel` must be a channel of the model; a `Number` (a number as
    /// read, which only `decode` makes) only as the value it already has.
    pub fn set_system_fallback(&mut self, n: u8, fb: Option<FallbackRef>) -> Result<(), EditError> {
        let i = self.index_of(Table::Systems, n.into())?;
        self.check_fallback(fb, self.systems[i].fallback)?;
        self.systems[i].fallback = fb;
        Ok(())
    }

    // --- the keyring ---

    fn check_free_slot(&self, slot: Option<u16>, except: Option<usize>) -> Result<(), EditError> {
        let Some(s) = slot else { return Ok(()) };
        keyring::check_slot(s)?;
        if self
            .keyring
            .keys
            .iter()
            .enumerate()
            .any(|(i, k)| Some(i) != except && k.slot == Some(s))
        {
            return Err(EditError::KeySlotTaken { slot: s });
        }
        Ok(())
    }

    /// Add a key to the keyring (the editor's Add: any ID, which validate checks); its slot, if any, must be free.
    /// Returns its index. `Full` at `KEY_MAX` keys; `NoKeyStorage` on an upstream model (it has no keyring).
    pub fn add_key(&mut self, k: Key) -> Result<usize, EditError> {
        if self.family == Family::Upstream {
            return Err(EditError::NoKeyStorage);
        }
        let max = keyring::KEY_MAX as usize;
        if self.keyring.keys.len() >= max {
            return Err(EditError::Full {
                what: "keyring",
                max,
            });
        }
        self.check_free_slot(k.slot, None)?;
        self.keyring.keys.push(k);
        Ok(self.keyring.keys.len() - 1)
    }

    /// Remove the key at `index` (the editor's Delete). A channel naming it keeps the ID, which validate reports.
    pub fn remove_key(&mut self, index: usize) -> Result<Key, EditError> {
        if index >= self.keyring.keys.len() {
            return Err(EditError::NoIndex {
                what: "keyring",
                index,
            });
        }
        Ok(self.keyring.keys.remove(index))
    }

    /// The slot of the key at `index`: a slot of the family no other key holds, or `None` (the first free one on
    /// encode).
    pub fn set_key_slot(&mut self, index: usize, slot: Option<u16>) -> Result<(), EditError> {
        if index >= self.keyring.keys.len() {
            return Err(EditError::NoIndex {
                what: "keyring",
                index,
            });
        }
        self.check_free_slot(slot, Some(index))?;
        self.keyring.keys[index].slot = slot;
        Ok(())
    }

    /// Edit the key at `index`: its flags and key. Its algorithm is fixed when it is added (the editor's keyring row
    /// has no algorithm field: modesview.js `keyringPart`), and its slot and ID are sealed (see
    /// [`Codeplug::set_key_slot`] and [`Codeplug::set_key_id`]).
    pub fn edit_key<R>(
        &mut self,
        index: usize,
        f: impl FnOnce(&mut Key) -> R,
    ) -> Result<R, EditError> {
        let k = self.keyring.keys.get_mut(index).ok_or(EditError::NoIndex {
            what: "keyring",
            index,
        })?;
        Ok(edit_sealed(k, f))
    }

    /// The editor's key-ID change (modesview.js `keyringPart`, the ID field's `change`, :300-332): the first key of
    /// `alg` with ID `old` takes ID `new`, and when `alg` is a DMR privacy algorithm (ARC4, AES-128, AES-256) and
    /// the key is valid, every plain DMR channel whose privacy is that algorithm's and names `old` names `new`.
    /// Refused, the model unchanged, when `new` is out of the algorithm's range (`KeyIdRange`, checked first, as the
    /// editor does) or another key of `alg` has it (`KeyIdTaken`); `new == old` changes nothing.
    pub fn set_key_id(&mut self, alg: KeyAlg, old: u16, new: u16) -> Result<(), EditError> {
        let i = self
            .keyring
            .keys
            .iter()
            .position(|k| k.alg == alg && k.id == old)
            .ok_or(EditError::NoKey { alg, id: old })?;
        let (lo, hi) = alg.id_bounds();
        if !(lo..=hi).contains(&new) {
            return Err(EditError::KeyIdRange { alg, id: new });
        }
        if new == old {
            return Ok(());
        }
        if self
            .keyring
            .keys
            .iter()
            .enumerate()
            .any(|(j, k)| j != i && k.alg == alg && k.id == new)
        {
            return Err(EditError::KeyIdTaken { alg, id: new });
        }
        self.keyring.keys[i].id = new;
        let Some(kind) = alg.dmr_privacy() else {
            return Ok(());
        };
        if !self.keyring.keys[i].is_valid() {
            return Ok(());
        }
        // JS `ch.mode === "dmr" && !ch.kind`: a channel with any live tag (an unknown kind too) is not plain
        for e in self.channels.iter_mut().filter(|e| e.kind_id().is_none()) {
            let c = &mut e.channel;
            if let Some(p) = c.privacy.as_mut()
                && c.dmr
                && p.kind == kind
                && u16::from(p.key) == old
            {
                // a DMR algorithm's IDs are 1..=255
                p.key = new as u8;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODES_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

    /// channelmodes.js `modeAreaUse` counts the channels `numberAll` gave a number (`c.kind && c.number`): a channel
    /// with no number yet, which `unnumber` leaves holding a provisional one above the table's maximum, adds no tag.
    #[test]
    fn area_use_ignores_a_channel_with_a_provisional_number() {
        let base = decode(&Image::from_bytes(MODES_CORPUS), Family::Fork);
        let n = base
            .channels
            .iter()
            .find(|e| e.kind_id().is_some())
            .map(|e| e.channel.number)
            .expect("a tagged channel");
        let used = |cp: &Codeplug| mode_area_use(cp, |_| {}).expect("fits").0;
        let with = used(&base);

        let mut blank = base.clone();
        blank
            .channels
            .iter_mut()
            .find(|e| e.channel.number == n)
            .unwrap()
            .channel
            .number = 0;
        let mut prov = base.clone();
        prov.unnumber(Table::Channels, n).unwrap();
        let p = prov.channels.iter().find(|e| {
            e.kind_id().is_some() && !prov.is_numbered(Table::Channels, e.channel.number)
        });
        assert!(p.is_some(), "the channel holds a provisional number");

        assert!(used(&blank) < with, "a numberless channel adds no tag");
        assert_eq!(
            used(&prov),
            used(&blank),
            "a provisional number is no number"
        );
    }
}
