//! Channel-kind codecs (modes.js registry, mode_*.js): each kind's parameter block, bytes to fields and
//! back, ported line for line from the web CPS (the web app wins over RadioFoundry's older copies).

pub mod am;
pub mod bytes;
pub mod dstar;
pub mod m17;
pub mod nxdn;
pub mod p25;
pub mod ysf;

use serde::{Deserialize, Serialize};

pub use m17::M17Settings;
pub use nxdn::NxdnSettings;
pub use p25::P25Settings;
pub use ysf::YsfSettings;

use crate::records::Channel;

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
    /// Kind 3, trunked P25: the key block is 3 bytes when keyed, 1 otherwise.
    P25t {
        follow_all: bool,
        aes: bool,
        des: bool,
        key_id: u16,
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
        }
    }
}

/// One kind's module (JS `*Kind`). `encode` of a `Params` variant that is not this kind's is an `Err`, never bytes.
pub trait KindCodec: Sync {
    fn id(&self) -> u8;
    /// The kind has its own RX/TX frequencies (JS `ownFreqs`).
    fn own_freqs(&self) -> bool;
    /// A new channel of this kind transmits (JS `defaultTx`).
    fn default_tx(&self) -> bool;
    /// The tag's TX bit is cleared when the channel is keyed (JS `rxKeyOnly`; applied by `set_kind` and the
    /// tag writer, Task 6).
    fn rx_key_only(&self) -> bool {
        false
    }
    fn new_params(&self) -> Params;
    fn decode(&self, b: &[u8]) -> Params;
    /// The block bytes, written over `prev` (bytes no field covers are kept).
    fn encode(&self, p: &Params, prev: Option<&[u8]>) -> Result<Vec<u8>, ParamsMismatch>;
    fn validate(&self, ch: &Channel, p: &Params, out: &mut Vec<Problem>);
}

/// The codec for a kind id, for the kinds ported so far (2 P25, 3 P25T, 4 NXDN, 5 AM, 6 YSF, 7 M17, 8 NXDN scrambler,
/// 9 D-STAR).
pub fn kind_codec(id: u8) -> Option<&'static dyn KindCodec> {
    match id {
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
}

impl SysFields {
    pub fn name(&self) -> &'static str {
        match self {
            SysFields::P25 { .. } => "p25",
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
}

impl EntryFields {
    pub fn name(&self) -> &'static str {
        match self {
            EntryFields::P25Site { .. } => "p25_site",
            EntryFields::P25Control { .. } => "p25_control",
            EntryFields::P25Plan { .. } => "p25_plan",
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

/// A system type's secret record codec (T3's K and PSN, Task 3). P25 has none.
pub trait SecretCodec: Sync {}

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
    /// JS `validate(s, f, entries, problem)`; `f` of another type reports nothing.
    fn validate(&self, f: &SysFields, entries: &[EntryRef], out: &mut Vec<Problem>);
}

/// The system type for an id (3 P25 trunked; 1 T3 follows in Task 3).
pub fn system_type(id: u8) -> Option<&'static dyn SystemType> {
    match id {
        3 => Some(&p25::P25System),
        _ => None,
    }
}
