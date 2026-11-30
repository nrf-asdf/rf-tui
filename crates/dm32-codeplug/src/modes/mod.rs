//! Channel-kind codecs (modes.js registry, mode_*.js): each kind's parameter block, bytes to fields and
//! back, ported line for line from the web CPS (the web app wins over RadioFoundry's older copies).

pub mod am;
pub mod bytes;
pub mod dstar;
pub mod m17;
pub mod nxdn;
pub mod ysf;

use serde::{Deserialize, Serialize};

pub use m17::M17Settings;
pub use nxdn::NxdnSettings;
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
    fn new_params(&self) -> Params;
    fn decode(&self, b: &[u8]) -> Params;
    /// The block bytes, written over `prev` (bytes no field covers are kept).
    fn encode(&self, p: &Params, prev: Option<&[u8]>) -> Result<Vec<u8>, ParamsMismatch>;
    fn validate(&self, ch: &Channel, p: &Params, out: &mut Vec<Problem>);
}

/// The codec for a kind id, for the kinds ported so far (4 NXDN, 5 AM, 6 YSF, 7 M17, 8 NXDN scrambler,
/// 9 D-STAR).
pub fn kind_codec(id: u8) -> Option<&'static dyn KindCodec> {
    match id {
        4 => Some(&nxdn::Nxdn),
        5 => Some(&am::Am),
        6 => Some(&ysf::Ysf),
        7 => Some(&m17::M17),
        8 => Some(&nxdn::NxdnScrambler),
        9 => Some(&dstar::Dstar),
        _ => None,
    }
}
