//! The English texts of the Problems tab (`editor.problem.*` and `editor.field.*` of the web app's English page,
//! `en/codeplug/index.html`), copied from the pinned web app: do not edit by hand. The conformance test compares
//! `message()` against the web app's own rendering for every problem of every golden.
//!
//! Upstream RadioFoundry's editor (site/i18n/en.json at 7cdaf075c) words the same problems with the differences in
//! [`UPSTREAM_PROBLEMS`], [`UPSTREAM_FIELDS`] and [`FORK_ONLY_PROBLEMS`]; its conformance test compares the composed
//! catalogue with upstream's.

use crate::family::Family;

/// Upstream's texts where they differ from the fork's, and its codes the fork lacks.
pub const UPSTREAM_PROBLEMS: &[(&str, &str)] = &[
    (
        "crypto_amateur",
        "This channel transmits encrypted or scrambled voice on an amateur frequency. Most countries, including the US, do not allow encrypted messages on amateur bands.",
    ),
    (
        "nxdn_missing_tx_key",
        "The selected NXDN transmit key is missing from this channel\u{2019}s system.",
    ),
    (
        "sig_range",
        "The {field} has a frequency over {hz} Hz or not in steps of 10 Hz, a length over {ms} ms or not in steps of 10 ms, or an output that event doesn't have.",
    ),
    // mode_ysf.js's radio-wide callsign check: the kind is read-only here and decodeRadio reads a bad callsign as
    // none, so a decoded model never raises it; kept so the catalogue is upstream's
    (
        "ysf_callsign",
        "A YSF callsign is up to 10 letters, digits, - and /.",
    ),
];

/// Upstream's field names the fork's catalogue lacks.
pub const UPSTREAM_FIELDS: &[(&str, &str)] = &[
    ("sigBegin", "start tone"),
    ("sigEnd", "end tone"),
    ("sigIdle", "idle tone"),
];

/// The fork's codes upstream's catalogue does not have.
pub const FORK_ONLY_PROBLEMS: &[&str] = &[
    "dstar_route_pair",
    "dstar_rpt_format",
    "dstar_ur_chars",
    "key_bad",
    "key_duplicate",
    "key_id_range",
    "listen_dmr_low_fm",
    "listen_tx_air",
    "listen_tx_bcast",
    "listen_tx_low_fm",
    "m17_call_chars",
    "nxdn_scrambler_key_missing",
    "ysf_dest_chars",
    "ysf_dev_mismatch",
];

/// The family's text for problem `code`.
pub fn problem_text(f: Family, code: &str) -> Option<&'static str> {
    let find = |t: &'static [(&'static str, &'static str)]| {
        t.iter().find(|(c, _)| *c == code).map(|(_, t)| *t)
    };
    match f {
        Family::Fork => find(PROBLEMS),
        Family::Upstream if FORK_ONLY_PROBLEMS.contains(&code) => None,
        Family::Upstream => find(UPSTREAM_PROBLEMS).or_else(|| find(PROBLEMS)),
    }
}

/// The family's name for field `f`.
pub fn field_text(fam: Family, f: &str) -> Option<&'static str> {
    let find = |t: &'static [(&'static str, &'static str)]| {
        t.iter().find(|(c, _)| *c == f).map(|(_, t)| *t)
    };
    match fam {
        Family::Fork => find(FIELDS),
        Family::Upstream => find(UPSTREAM_FIELDS).or_else(|| find(FIELDS)),
    }
}

/// `editor.problem.<code>`, by code.
pub const PROBLEMS: &[(&str, &str)] = &[
    (
        "sig_range",
        "Use 0–3400 Hz and 0–900 ms in increments of 10. The full sequence must fit within 900 ms.",
    ),
    (
        "dstar_ur_chars",
        "Use up to eight characters from A–Z, 0–9, slash and space.",
    ),
    (
        "dstar_route_pair",
        "Fill in both RPT1 and RPT2, or leave both blank.",
    ),
    (
        "dstar_rpt_format",
        "Enter a callsign followed by its module letter, for example N0CALL B.",
    ),
    ("ysf_dest_chars", "Use up to 10 printable ASCII characters."),
    (
        "ysf_dev_mismatch",
        "DN, V/D-1 and Data FR use narrow deviation; VW uses wide.",
    ),
    ("no_dmr_id", "The radio has no DMR ID. DMR calls need one."),
    ("id_range", "The {field} must be between 1 and 16777215."),
    ("too_long", "The {field} is longer than {max} characters."),
    ("too_many", "{count} entries; the radio holds {max}."),
    ("no_name", "The name is empty."),
    ("bad_freq", "The {field} is not a valid frequency."),
    (
        "listen_dmr_air",
        "The RX frequency is in the air band, which radios receive in AM. Set the mode to FM.",
    ),
    (
        "listen_dmr_bcast",
        "The RX frequency is in the broadcast FM band, which only an FM channel plays. Set the mode to FM.",
    ),
    (
        "listen_tx_air",
        "The TX frequency is in the air band, where radios only receive. Turn on RX Only.",
    ),
    (
        "listen_tx_bcast",
        "The TX frequency is in the broadcast FM band, where radios only receive. Turn on RX Only.",
    ),
    ("out_of_band", "The {field} is outside the radio's bands."),
    ("bad_tone", "The {field} is not a valid CTCSS or DCS tone."),
    ("range", "The {field} must be between {min} and {max}."),
    (
        "no_contact",
        "A DMR channel without a TX contact cannot transmit.",
    ),
    (
        "dangling",
        "The {field} refers to record {number}, which is not stored.",
    ),
    ("duplicate", "Another channel has the same name."),
    ("empty", "The zone has no channels."),
    (
        "bad_dtmf",
        "The DTMF code may hold only 0-9, A-D, * and #, up to 16 digits.",
    ),
    (
        "settings_area_newer",
        "The codeplug's settings area has a newer format than this editor knows. The ARS server and IP gateway are not saved.",
    ),
    (
        "settings_area_full",
        "The codeplug settings area is full: {used} of {max} bytes.",
    ),
    (
        "mode_entries_too_many",
        "{count} system channels, sites and plan rows; the codeplug holds {max}.",
    ),
    (
        "mode_type_unknown",
        "A system of a type this editor doesn't know ({type}). It is kept as it is.",
    ),
    (
        "mode_kind_unknown",
        "A channel of a mode this editor doesn't know ({kind}). It is kept as it is.",
    ),
    (
        "mode_not_in_radio",
        "The connected radio's firmware doesn't run {mode}: the radio shows this channel as a mode not in this build and stays silent on it.",
    ),
    ("mode_no_system", "The channel has no system."),
    (
        "mode_system_missing",
        "The channel's system {number} is not in the codeplug.",
    ),
    (
        "mode_system_type",
        "The channel's system is of another mode.",
    ),
    (
        "mode_no_control",
        "The system has no control channel: the radio can't use it.",
    ),
    (
        "mode_no_secret",
        "The system needs its key and has none: the radio can't use it.",
    ),
    ("mode_secret_bad", "The system's key is not valid."),
    ("key_bad", "The key length does not match its algorithm."),
    ("key_id_range", "A key ID goes up to {max}."),
    (
        "key_duplicate",
        "Two keys have the same algorithm and key ID.",
    ),
    (
        "mode_fallback_stale",
        "The fallback channel {number} was changed or deleted: the radio ignores it.",
    ),
    (
        "mode_fallback_kind",
        "The fallback channel must be a plain FM or DMR channel.",
    ),
    (
        "mode_same_identity",
        "The same system as {other}: a share or the radio may take either.",
    ),
    (
        "mode_area_newer",
        "The codeplug's settings area has a newer format than this editor knows. Systems and channel modes are not saved.",
    ),
    (
        "t3_net_range",
        "The NET must be between 0 and {max} for this network model.",
    ),
    (
        "t3_ctrl_extra",
        "More than {max} control channels: the radio hunts the first {max}.",
    ),
    (
        "p25_nac_repeat",
        "F7F is a repeater's NAC, never a radio's: the radio uses 293.",
    ),
    (
        "p25_nac_any_tx",
        "F7E and F7F can't be sent: the radio sends the RX NAC.",
    ),
    (
        "p25_unit_long",
        "The P25 unit ID is above {max}: check that the system takes an ID this long.",
    ),
    (
        "p25_tg_range",
        "A P25 talk group is 1 to 65535: this contact's ID calls talk group 1.",
    ),
    ("p25_site_twice", "Two sites have the same number."),
    (
        "p25_iden_twice",
        "Two channel plan rows have the same identifier.",
    ),
    (
        "p25_ctl_no_site",
        "A control channel names site {site}, which the system doesn't list.",
    ),
    (
        "nxdn_group_range",
        "An NXDN group is 1 to 65535: this contact's ID calls group 1.",
    ),
    (
        "nxdn_unit_range",
        "An NXDN unit ID is 1 to {max}: the radio doesn't use this one.",
    ),
    (
        "nxdn_scrambler_key_missing",
        "The NXDN scrambler key is missing. This channel cannot transmit.",
    ),
    (
        "m17_call_chars",
        "Use up to 9 characters: A-Z, 0-9, - / . and space.",
    ),
    (
        "listen_dmr_low_fm",
        "The 66–88 MHz band receives in FM. Set the mode to FM.",
    ),
    (
        "listen_tx_low_fm",
        "The 66–88 MHz band is receive-only. Turn on RX Only.",
    ),
];

/// `editor.field.<field>`, by field name.
pub const FIELDS: &[(&str, &str)] = &[
    ("name", "name"),
    ("dmrId", "DMR ID"),
    ("radioName", "radio name"),
    ("mode", "mode"),
    ("rxOnly", "RX Only setting"),
    ("rxHz", "RX frequency"),
    ("txHz", "TX frequency"),
    ("rxTone", "RX tone"),
    ("txTone", "TX tone"),
    ("colorCode", "color code"),
    ("contact", "TX contact"),
    ("rxList", "RX group list"),
    ("aprs", "APRS configuration"),
    ("id", "DMR ID"),
    ("channels", "channel list"),
    ("contacts", "contact list"),
    ("code", "DTMF code"),
    ("comment", "comment"),
    ("arsServer", "ARS server"),
    ("ipGateway", "IP gateway"),
    ("callEndTone", "call end tone"),
    ("totWarnTone", "TOT warning tone"),
    ("batteryTone", "battery tone"),
    ("txDenyTone", "TX denied tone"),
    ("system", "system"),
    ("fallback", "fallback channel"),
    ("rxNac", "RX NAC"),
    ("txNac", "TX NAC"),
    ("unitId", "P25 unit ID"),
    ("entries", "channels and sites"),
    ("secret", "key"),
    ("ownId", "radio ID on the system"),
    ("net", "NET"),
    ("sites", "site list"),
    ("type", "type"),
    ("fields", "identity"),
];
