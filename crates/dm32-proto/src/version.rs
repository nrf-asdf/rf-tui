//! Parser for the debug-link `VERSION` reply (`key=value` ASCII lines).

use std::collections::BTreeMap;

use crate::debuglink::{CMD_VERSION, Frame, REPLY_BIT};

/// Why an identification reply could not be parsed. Shared by the VERSION and
/// `R 9` parsers.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("required key `{0}` is missing")]
    Missing(&'static str),
    #[error("radio refused the request")]
    Refused,
    #[error("unexpected reply command {0:#04x}")]
    WrongCommand(u8),
    #[error("reply status {0:#04x} is not OK")]
    Status(u8),
    #[error("reply is too short or malformed")]
    Short,
    #[error("reply carries more bytes than requested")]
    Long,
    #[error("reply flag byte is {0:#04x}, not 0 or 1")]
    BadFlag(u8),
    #[error("reply text is not ASCII")]
    NotAscii,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VersionInfo {
    pub proto: u32,
    pub git: String,
    pub git_time: Option<u64>,
    pub release: Option<String>,
    /// `source=`: where an upstream build says it came from (`official`, `service`, `pr`, `local`, `fork`,
    /// `unknown`); the fork never sends it.
    pub source: Option<String>,
    /// `repo=`: the repository an upstream build names (`owner/name`); absent when unknown, never sent by the fork.
    pub repo: Option<String>,
    /// `view=`: the GET_VIEW record version (fork 144fc773: 5, upstream dd35ee19: 7).
    pub view: Option<u32>,
    pub board: String,
    pub features: Vec<String>,
    /// `off=`: the switches of the tree's `FEATURES` the build left off; empty when absent (dropped from a reply
    /// too long for it, or a build before it) or present and empty.
    pub off: Vec<String>,
    pub codec: Option<String>,
    pub preset: Option<String>,
    pub programming_locked: bool,
    pub cps_read_pin: bool,
    /// Every key seen, including the ones lifted into fields above.
    pub raw: BTreeMap<String, String>,
}

/// Parse VERSION text. Unknown keys are kept in `raw` and otherwise ignored.
pub fn parse(text: &str) -> Result<VersionInfo, ParseError> {
    let mut raw = BTreeMap::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            raw.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    let get = |k: &str| raw.get(k).cloned();
    let flag = |k: &str| raw.get(k).is_some_and(|v| v == "1");
    let list = |k: &str| -> Vec<String> {
        get(k)
            .map(|v| {
                v.split(',')
                    .filter(|f| !f.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default()
    };
    Ok(VersionInfo {
        proto: get("proto").and_then(|v| v.parse().ok()).unwrap_or(0),
        git: get("git").ok_or(ParseError::Missing("git"))?,
        git_time: get("git_time").and_then(|v| v.parse().ok()),
        release: get("release"),
        source: get("source"),
        repo: get("repo"),
        view: get("view").and_then(|v| v.parse().ok()),
        board: get("board").ok_or(ParseError::Missing("board"))?,
        features: list("features"),
        off: list("off"),
        codec: get("codec"),
        preset: get("preset"),
        programming_locked: flag("programming_locked"),
        cps_read_pin: flag("cps_read_pin"),
        raw,
    })
}

/// Which RadioFoundry firmware family a radio runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RadioFamily {
    /// The DM32-nxdn-p25 fork (`donttellmeimcute/DM32-nxdn-p25`).
    Fork,
    /// Upstream RadioFoundry (`RadioFoundry/RadioFoundry`).
    Upstream,
    /// Neither can be told: nothing that interprets the codeplug may write to it.
    Unknown,
}

impl RadioFamily {
    /// One word: `fork`, `upstream`, `unknown`.
    pub fn name(self) -> &'static str {
        match self {
            RadioFamily::Fork => "fork",
            RadioFamily::Upstream => "upstream",
            RadioFamily::Unknown => "unknown",
        }
    }

    /// For a person: `DM32-nxdn-p25 fork`, `upstream RadioFoundry`, `unknown`.
    pub fn title(self) -> &'static str {
        match self {
            RadioFamily::Fork => "DM32-nxdn-p25 fork",
            RadioFamily::Upstream => "upstream RadioFoundry",
            RadioFamily::Unknown => "unknown",
        }
    }
}

/// The fork's repository, as a fork build rebased on a newer upstream would name it in `repo=`.
pub const FORK_REPO: &str = "donttellmeimcute/DM32-nxdn-p25";
/// Upstream's repository (`repo=` of its official and local builds).
pub const UPSTREAM_REPO: &str = "RadioFoundry/RadioFoundry";

/// `config/features.mk` `FEATURES` switches only the fork's tree has (fork 144fc773 minus upstream dd35ee19e, every
/// `FEATURES` line; spec §8.1), less `YSF`: upstream has had `CONFIG_YSF` since 7cdaf075 and its VERSION `features=`
/// names YSF where the board runs it (build_info.c `build_modes_now`), so YSF is in both trees and decides nothing.
pub const FORK_ONLY_TOKENS: [&str; 16] = [
    "AIR_AES",
    "CW",
    "DIGITAL_RX_TRIM",
    "DMR_REPLAY",
    "DSTAR",
    "GPS_UTM",
    "M17",
    "MDC1200",
    "MONITOR_SCAN",
    "P25_DES",
    "RSSI_GRAPH",
    "RX_EXT_ON",
    "SPLASH_IMAGE",
    "STARTUP_PIN",
    "TONE_SCAN",
    "UI_KAWAII",
];

/// `FEATURES` switches only upstream's tree has (upstream dd35ee19e minus fork 144fc773; spec §8.1).
/// `SATELLITE_TLE` and `SIG_TONES` are in both trees, so they are not here.
pub const UPSTREAM_ONLY_TOKENS: [&str; 8] = [
    "BT_PTT",
    "CJK_GLYPHS",
    "DEBUG_MEM",
    "DEBUGLINK_DMRIP",
    "DMR_AES",
    "P25_PHASE2",
    "SPEAKER_SELECT",
    "SUPPORT_INFO",
];

/// The family a VERSION reply names (reference §1.2, the token sets of spec §8.1). The first rule that decides wins:
///
/// Empty `source=` and `repo=` values count as absent; both are compared ignoring ASCII case.
///
/// 1. A non-empty `repo=`: upstream's repository and `source` not `fork` → upstream; `source=fork` and the fork's
///    repository → fork; anything else → unknown.
/// 2. `source=` without a repository: `fork` → unknown (a fork of unknown origin never gets upstream meanings);
///    any other value → upstream (upstream lineage, unconfirmed: only upstream sends `source=`).
/// 3. `programming_locked=` or `cps_read_pin=` present (any value), or either flag set → fork: upstream has no
///    STARTUP_PIN.
/// 4. `features= ∪ off=`: fork-only tokens only → fork; upstream-only tokens only → upstream; both or neither →
///    unknown.
///
/// `view=` and `release=` are corroboration only and never decide.
pub fn family(v: &VersionInfo) -> RadioFamily {
    let source = v.source.as_deref().filter(|s| !s.is_empty());
    let source_fork = source.is_some_and(|s| s.eq_ignore_ascii_case("fork"));
    if let Some(repo) = v.repo.as_deref().filter(|r| !r.is_empty()) {
        return if repo.eq_ignore_ascii_case(UPSTREAM_REPO) && !source_fork {
            RadioFamily::Upstream
        } else if repo.eq_ignore_ascii_case(FORK_REPO) && source_fork {
            RadioFamily::Fork
        } else {
            RadioFamily::Unknown
        };
    }
    if source.is_some() {
        // a fork of unknown origin never gets upstream meanings
        return if source_fork {
            RadioFamily::Unknown
        } else {
            RadioFamily::Upstream
        };
    }
    if v.raw.contains_key("programming_locked")
        || v.raw.contains_key("cps_read_pin")
        || v.programming_locked
        || v.cps_read_pin
    {
        return RadioFamily::Fork;
    }
    let any_of = |set: &[&str]| {
        v.features
            .iter()
            .chain(&v.off)
            .any(|t| set.contains(&t.as_str()))
    };
    match (any_of(&FORK_ONLY_TOKENS), any_of(&UPSTREAM_ONLY_TOKENS)) {
        (true, false) => RadioFamily::Fork,
        (false, true) => RadioFamily::Upstream,
        _ => RadioFamily::Unknown,
    }
}

/// Parse a VERSION reply frame: cmd `0x82`, status byte 0, then ASCII text.
pub fn version_from_frame(f: &Frame) -> Result<VersionInfo, ParseError> {
    if f.cmd != CMD_VERSION | REPLY_BIT {
        return Err(ParseError::WrongCommand(f.cmd));
    }
    let (&status, text) = f.payload.split_first().ok_or(ParseError::Short)?;
    if status != 0 {
        return Err(ParseError::Status(status));
    }
    if !text.is_ascii() {
        return Err(ParseError::NotAscii);
    }
    parse(std::str::from_utf8(text).map_err(|_| ParseError::NotAscii)?)
}
