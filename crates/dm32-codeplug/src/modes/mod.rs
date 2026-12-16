//! Channel-kind codecs (modes.js registry, mode_*.js): each kind's parameter block, bytes to fields and
//! back, ported line for line from the web CPS (the web app wins over RadioFoundry's older copies).

pub mod am;
pub mod bytes;
pub mod dstar;
pub mod m17;
pub mod nxdn;
pub mod p25;
pub mod t3;
pub mod upstream;
pub mod ysf;

use serde::{Deserialize, Serialize};

pub use m17::M17Settings;
pub use nxdn::NxdnSettings;
pub use p25::P25Settings;
pub use ysf::YsfSettings;

use crate::family::Family;
use crate::records::{Channel, Contact};
use crate::systems::System;
pub use upstream::TrafficCodec;

/// A kind's decoded parameter block. Field names are the JS's, camelCase to snake_case (`rxRan` is
/// `rx_ran`, `keyId` is `key_id`); the serde tag is the `Kind` name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Params {
    Am {},
    M17 {
        can: u8,
        dest: String,
    },
    Dstar {
        ur: String,
        rpt1: String,
        rpt2: String,
    },
    Ysf {
        dt: u8,
        narrow: bool,
        rx_dgid: u8,
        tx_dgid: u8,
        dest: String,
    },
    Nxdn {
        rate9600: bool,
        squelch: u8,
        rx_ran: u8,
        tx_ran: u8,
        aes: bool,
        key_id: u8,
    },
    /// Kind 8; `key_id` is `None` when the block carries no scrambler key.
    NxdnS {
        rate9600: bool,
        squelch: u8,
        rx_ran: u8,
        tx_ran: u8,
        key_id: Option<u8>,
    },
    /// Kind 2, conventional P25. `des` is the JS decode's optional `des` (absent = false).
    P25 {
        squelch: u8,
        rx_nac: u16,
        tx_nac: u16,
        aes: bool,
        key_id: u16,
        des: bool,
    },
    /// Kind 1, DMR Tier III: no parameter block (its settings live on the system).
    T3 {},
    /// Kind 3, trunked P25: the key block is 3 bytes when keyed, 1 otherwise.
    P25t {
        follow_all: bool,
        aes: bool,
        des: bool,
        key_id: u16,
    },
    /// Upstream kind 2: squelch and the NACs (no encryption fields).
    UpstreamP25 {
        squelch: u8,
        rx_nac: u16,
        tx_nac: u16,
    },
    /// Upstream kind 3: follow every grant.
    UpstreamP25t {
        follow_all: bool,
    },
    /// Upstream kind 4; `tx_key_id` is the scrambler key (of the channel's type-4 system) it transmits with, `None` clear.
    UpstreamNxdn {
        rate9600: bool,
        squelch: u8,
        rx_ran: u8,
        tx_ran: u8,
        tx_key_id: Option<u8>,
    },
    /// Upstream kind 5, DMR AES-256: the key ID (of the channel's type-5 system), `None` for no key.
    Aes {
        id: Option<u8>,
    },
    /// Upstream kind 103, YSF: the DG-IDs (0-99) and the TX voice, VW when `tx_vw`, else DN.
    UpstreamYsf {
        tx_dgid: u8,
        rx_dgid: u8,
        tx_vw: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Error,
    Warn,
}

/// What a kind's `validate` reports (JS `problem.err(field, code, extra)` / `problem.warn`). `field` is the
/// JS field name verbatim ("dmrId", "dest", ...); `extra` are the JS's numeric extras.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub level: Level,
    pub field: &'static str,
    pub code: &'static str,
    pub extra: Vec<(&'static str, i64)>,
}

impl Problem {
    pub fn err(field: &'static str, code: &'static str) -> Self {
        Self {
            level: Level::Error,
            field,
            code,
            extra: Vec::new(),
        }
    }

    pub fn warn(field: &'static str, code: &'static str) -> Self {
        Self {
            level: Level::Warn,
            ..Self::err(field, code)
        }
    }

    pub fn with(mut self, key: &'static str, v: i64) -> Self {
        self.extra.push((key, v));
        self
    }
}

/// `encode` was handed another kind's parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamsMismatch {
    /// The kind id of the codec that refused.
    pub kind: u8,
    /// The variant it was given (its serde tag).
    pub got: &'static str,
}

impl ParamsMismatch {
    pub fn new(kind: u8, got: &Params) -> Self {
        Self {
            kind,
            got: got.name(),
        }
    }
}

impl std::fmt::Display for ParamsMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "kind {} cannot encode {} parameters",
            self.kind, self.got
        )
    }
}

impl std::error::Error for ParamsMismatch {}

impl Params {
    /// The variant's serde tag.
    pub fn name(&self) -> &'static str {
        match self {
            Params::Am {} => "am",
            Params::M17 { .. } => "m17",
            Params::Dstar { .. } => "dstar",
            Params::Ysf { .. } => "ysf",
            Params::Nxdn { .. } => "nxdn",
            Params::NxdnS { .. } => "nxdn_s",
            Params::P25 { .. } => "p25",
            Params::P25t { .. } => "p25t",
            Params::T3 {} => "t3",
            Params::UpstreamP25 { .. } => "upstream_p25",
            Params::UpstreamP25t { .. } => "upstream_p25t",
            Params::UpstreamNxdn { .. } => "upstream_nxdn",
            Params::Aes { .. } => "aes",
            Params::UpstreamYsf { .. } => "upstream_ysf",
        }
    }
}

/// A kind's named tag flag bits (JS `module.flags`); 0 = the kind has no such flag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KindFlags {
    /// JS `flags.noFallback`: the tag bit that turns the channel's fallback off.
    pub no_fallback: u8,
}

/// One kind's module (JS `*Kind`). `encode` of a `Params` variant that is not this kind's is an `Err`, never bytes.
pub trait KindCodec: Sync {
    fn id(&self) -> u8;
    /// The kind has its own RX/TX frequencies (JS `ownFreqs`).
    fn own_freqs(&self) -> bool;
    /// A new channel of this kind transmits (JS `defaultTx`).
    fn default_tx(&self) -> bool;
    /// The system type a channel of this kind links on `set_kind` (JS `systemType`): the first system of it.
    fn system_type(&self) -> Option<u8> {
        None
    }
    /// The tag's TX bit is cleared when the channel is keyed (JS `rxKeyOnly`; applied by the tag writer).
    fn rx_key_only(&self) -> bool {
        false
    }
    /// The kind's named tag flag bits (JS `flags`; applied by the tag reader and writer).
    fn flags(&self) -> KindFlags {
        KindFlags::default()
    }
    /// The channel record fields the kind owns, JS names verbatim (JS `recordFields`; e.g. `acceptBadCrc`). The web
    /// app reads it in the editor's form only (views.js `recordField`), never in the model.
    fn record_fields(&self) -> &'static [&'static str] {
        &[]
    }
    /// A channel of the kind may have no system (JS `optionalSystem`: upstream NXDN): `set_kind` links none, and
    /// removing its system leaves the kind.
    fn optional_system(&self) -> bool {
        false
    }
    /// The channel transmits encrypted or scrambled with these parameters (JS `encryptsTx`; upstream).
    fn encrypts_tx(&self, _p: &Params) -> bool {
        false
    }
    fn new_params(&self) -> Params;
    fn decode(&self, b: &[u8]) -> Params;
    /// The block bytes, written over `prev` (bytes no field covers are kept).
    fn encode(&self, p: &Params, prev: Option<&[u8]>) -> Result<Vec<u8>, ParamsMismatch>;
    /// JS `validate(c, p, problem)`. `ctx` carries what the JS reads off the live model object: the channel's
    /// resolved contact (`c.contact` when it is a record, not a dangling number).
    fn validate(&self, ch: &Channel, p: &Params, ctx: &KindCtx, out: &mut Vec<Problem>);
}

/// What a kind's `validate` reads beyond the channel record and its parameters: the JS channel object holds its
/// contact as an object, the Rust record holds a number, so the validator resolves it. `Default` is no contact (none,
/// or a dangling number, as JS `typeof c.contact === "object"` is false for both).
#[derive(Clone, Copy, Debug, Default)]
pub struct KindCtx<'a> {
    pub contact: Option<&'a Contact>,
    /// The channel's system when it is one of the model's (JS `c.system` an object; a number as read is none).
    pub system: Option<&'a System>,
}

/// The codec for a kind id in the family's registry (modes.js `KINDS`). The fork: 1 T3, 2 P25, 3 P25T, 4 NXDN, 5 AM,
/// 6 YSF, 7 M17, 8 NXDN scrambler, 9 D-STAR. Upstream (7cdaf075c): 1 T3, 2 P25, 3 P25T, 4 NXDN, 5 DMR AES-256, 103 YSF;
/// no other id is a kind it knows.
pub fn kind_codec(id: u8, f: Family) -> Option<&'static dyn KindCodec> {
    if f == Family::Upstream {
        return match id {
            1 => Some(&t3::T3),
            2 => Some(&upstream::UpstreamP25),
            3 => Some(&upstream::UpstreamP25Trunk),
            4 => Some(&upstream::UpstreamNxdn),
            5 => Some(&upstream::Aes),
            upstream::YSF_KIND => Some(&upstream::UpstreamYsf),
            _ => None,
        };
    }
    match id {
        1 => Some(&t3::T3),
        2 => Some(&p25::P25),
        3 => Some(&p25::P25Trunk),
        4 => Some(&nxdn::Nxdn),
        5 => Some(&am::Am),
        6 => Some(&ysf::Ysf),
        7 => Some(&m17::M17),
        8 => Some(&nxdn::NxdnScrambler),
        9 => Some(&dstar::Dstar),
        _ => None,
    }
}

// --- system types (channelmodes.js / modes.js SYSTEM_TYPES) ---

/// A system type's decoded system block. Field names are the JS's, snake_case; the serde tag is the type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "system", rename_all = "snake_case")]
pub enum SysFields {
    /// Type 3. `None` for `wacn` / `sysid` / `cc_nac` is "any" (WACN 0xFFFFFF, SYSID 0xFFFF, NAC 0xF7E).
    P25 {
        wacn: Option<u32>,
        sysid: Option<u16>,
        cc_nac: Option<u16>,
        skip_enc: bool,
        plan_only: bool,
        no_reg: bool,
        hold_s: u8,
        roam_dbm: i8,
    },
    /// Type 1, DMR Tier III: the 39-byte block. Values wider than their field are masked on write as the JS does
    /// (`model` 2 bits, `color_code` 4, `plan_sep` 3, `power_save` 3).
    T3 {
        model: u8,
        net: u16,
        category: t3::T3Category,
        color_code: u8,
        all_calls: bool,
        emergency_any: bool,
        follow_all: bool,
        learn_system: bool,
        private_calls: bool,
        register_talkgroups: bool,
        accept_als: bool,
        accept_kill: bool,
        no_roaming: bool,
        accept_stun: bool,
        ip_gateway: bool,
        fallback_hold: u8,
        plan_base_hz: u32,
        plan_first_lcn: u16,
        plan_sep: u8,
        plan_tx_low: bool,
        plan_no_learn: bool,
        plan_split_hz: u32,
        leave_dbm: i8,
        power_save: u8,
        /// Up to 8 are stored; more are cut on write and reported by `validate`.
        sites: Vec<u16>,
    },
    /// Upstream type 4 (NXDN): no block.
    Nxdn {},
    /// Upstream type 5 (DMR AES): the network byte, the system's identity.
    Aes { network: u8 },
}

impl SysFields {
    pub fn name(&self) -> &'static str {
        match self {
            SysFields::P25 { .. } => "p25",
            SysFields::T3 { .. } => "t3",
            SysFields::Nxdn {} => "nxdn",
            SysFields::Aes { .. } => "aes",
        }
    }
}

/// A typed entry body. The tag is `<type>_<class name>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "entry", rename_all = "snake_case")]
pub enum EntryFields {
    /// P25 class 1: `None` is 0xFF, unknown.
    P25Site { rfss: Option<u8>, site: Option<u8> },
    /// P25 class 0, the control channel (`chan` is `iden << 12 | chan_no`).
    P25Control { iden: u8, chan_no: u16 },
    /// P25 class 2, one channel-identifier-plan row.
    P25Plan {
        base_hz: u32,
        spacing_hz: u32,
        tx_offset_hz: i32,
        bw_hz: u32,
        tdma: bool,
        slots: u8,
    },
    /// T3 class 0, a control channel: `None` is 0xFF, the system's own colour code.
    T3Channel { cc: Option<u8> },
}

impl EntryFields {
    pub fn name(&self) -> &'static str {
        match self {
            EntryFields::P25Site { .. } => "p25_site",
            EntryFields::P25Control { .. } => "p25_control",
            EntryFields::P25Plan { .. } => "p25_plan",
            EntryFields::T3Channel { .. } => "t3_channel",
        }
    }
}

/// `encode` of a system or entry was handed fields of another type or class.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldsMismatch {
    /// What refused: "system type 3" or "p25_site" and so on.
    pub owner: String,
    pub got: &'static str,
}

impl std::fmt::Display for FieldsMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} cannot encode {} fields", self.owner, self.got)
    }
}

impl std::error::Error for FieldsMismatch {}

/// One entry class's codec (JS `classes[].decode` / `.encode`).
pub trait EntryCodec: Sync {
    fn decode(&self, body: &[u8]) -> EntryFields;
    /// The body written over `body` (grow semantics: bytes no field covers are kept).
    fn encode(&self, e: &EntryFields, body: Option<&[u8]>) -> Result<Vec<u8>, FieldsMismatch>;
}

/// One entry class of a system type (JS `classes[]`; the field-form metadata is UI, not ported).
pub struct EntryClass {
    pub cls: u8,
    pub name: &'static str,
    /// Entries carry a group number (site no. / iden).
    pub group: bool,
    pub control: bool,
    pub codec: &'static dyn EntryCodec,
}

impl EntryClass {
    pub fn decode(&self, body: &[u8]) -> EntryFields {
        self.codec.decode(body)
    }
    pub fn encode(&self, e: &EntryFields, body: Option<&[u8]>) -> Result<Vec<u8>, FieldsMismatch> {
        self.codec.encode(e, body)
    }
}

/// What a system's `validate` reads of an entry (JS entry `{cls, group, control}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryRef {
    pub cls: u8,
    pub group: u8,
    pub control: bool,
}

/// A system's secret: the 16-byte key K and the 24-bit PSN (0 = none). The bytes are private and `Debug` never shows
/// them; reading the key takes the explicit `expose_key`. There is no `Display` and no serde impl, on purpose.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret {
    key: [u8; 16],
    psn: u32,
}

impl Secret {
    /// `None` when the PSN does not fit 24 bits (JS `valid`).
    pub fn new(key: [u8; 16], psn: u32) -> Option<Self> {
        (psn <= 0xFF_FFFF).then_some(Self { key, psn })
    }

    pub fn psn(&self) -> u32 {
        self.psn
    }

    /// The key bytes. Name the call site: they must not reach output, logs or error text.
    pub fn expose_key(&self) -> &[u8; 16] {
        &self.key
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// A system type's secret record codec (JS `secret`: T3's K and PSN). P25 has none.
pub trait SecretCodec: Sync {
    /// `None` when the record is shorter than the key (JS `decode` returns null).
    fn decode(&self, b: &[u8]) -> Option<Secret>;
    /// The record bytes over `prev` (JS `encode(k, prev)`).
    fn encode(&self, s: &Secret, prev: Option<&[u8]>) -> Vec<u8>;
    /// JS `valid` on the editor's text form: a key as hex text (separators `: - ` and whitespace allowed) and a PSN.
    fn valid(&self, key_text: &str, psn: i64) -> bool;
    /// The secret for valid text, else `None`.
    fn parse(&self, key_text: &str, psn: u32) -> Option<Secret>;
}

/// One system type's module (JS `p25System` and kin).
pub trait SystemType: Sync {
    fn id(&self) -> u8;
    /// Bytes of the system's identity in its header (JS `idLen`).
    fn id_len(&self) -> u8;
    /// A new system transmits (JS `defaultTx`).
    fn default_tx(&self) -> bool;
    fn new_fields(&self) -> SysFields;
    fn decode(&self, b: &[u8]) -> SysFields;
    fn encode(&self, f: &SysFields, prev: Option<&[u8]>) -> Result<Vec<u8>, FieldsMismatch>;
    fn classes(&self) -> &[EntryClass];
    fn secret(&self) -> Option<&dyn SecretCodec>;
    /// The tag/secret keys system `n` owns beyond the generic ones (JS `ownedKeys`).
    fn owned_keys(&self, n: u8) -> Vec<u16>;
    /// The highest own ID (JS `ownIdMax`; `None` is 0xFFFFFFFF).
    fn own_id_max(&self) -> Option<u32> {
        None
    }
    /// The type's traffic-key codec (JS `traffic`; upstream types 4 and 5).
    fn traffic(&self) -> Option<&dyn TrafficCodec> {
        None
    }
    /// JS `validate(s, f, entries, problem)`; `f` of another type reports nothing. `own_id` is the header's `s.ownId`
    /// (T3 checks it against `ID_MAX`, last, as the JS does).
    fn validate(&self, f: &SysFields, own_id: u32, entries: &[EntryRef], out: &mut Vec<Problem>);
}

/// The system type for an id in the family's registry (modes.js `SYSTEM_TYPES`): the fork 1 T3, 3 P25 trunked;
/// upstream also 4 NXDN and 5 DMR AES.
pub fn system_type(id: u8, f: Family) -> Option<&'static dyn SystemType> {
    match (id, f) {
        (1, _) => Some(&t3::T3System),
        (3, _) => Some(&p25::P25System),
        (4, Family::Upstream) => Some(&upstream::NxdnSystem),
        (5, Family::Upstream) => Some(&upstream::AesSystem),
        _ => None,
    }
}
