//! Channel tags (channelmodes.js `decodeTag`, `tagLive`; modes.js kinds): which kind of channel
//! (NXDN, P25, YSF ...) a channel is. The model decodes a live tag's parameters with its kind's codec (`modes`).

use serde::Serialize;

use crate::family::Family;
use crate::modes::Params;
use crate::records::Channel;

/// The channel n tag key is `0x0400 + (n - 1)`.
pub const TAG_KEY_BASE: u16 = 0x0400;
const TAG_HDR: usize = 5;
const TAG_FB: usize = 4;
pub const TAG_TX: u8 = 0x01;
pub const TAG_BASE_OWN: u8 = 0x02;
pub const TAG_FALLBACK: u8 = 0x04;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    T3,
    P25,
    P25T,
    Nxdn,
    Am,
    /// YSF: the fork's kind 6, upstream's kind 103 (mode_ysf.js at 7cdaf075c).
    Ysf,
    M17,
    NxdnS,
    Dstar,
    /// Upstream's kind 5, DMR AES-256 (the fork's 5 is `Am`).
    Aes,
    Unknown(u8),
}

impl Kind {
    /// The kind an id names in the family's registry (modes.js `KINDS`): ids the family does not know are `Unknown`.
    pub fn from_id(id: u8, f: Family) -> Kind {
        if f == Family::Upstream {
            return match id {
                1 => Kind::T3,
                2 => Kind::P25,
                3 => Kind::P25T,
                4 => Kind::Nxdn,
                5 => Kind::Aes,
                103 => Kind::Ysf,
                n => Kind::Unknown(n),
            };
        }
        match id {
            1 => Kind::T3,
            2 => Kind::P25,
            3 => Kind::P25T,
            4 => Kind::Nxdn,
            5 => Kind::Am,
            6 => Kind::Ysf,
            7 => Kind::M17,
            8 => Kind::NxdnS,
            9 => Kind::Dstar,
            n => Kind::Unknown(n),
        }
    }

    /// The kind's id in the family's registry: YSF is 6 on the fork, 103 upstream; every other kind has one id.
    pub fn id(self, f: Family) -> u8 {
        match self {
            Kind::Ysf if f == Family::Upstream => 103,
            Kind::T3 => 1,
            Kind::P25 => 2,
            Kind::P25T => 3,
            Kind::Nxdn => 4,
            Kind::Am => 5,
            Kind::Ysf => 6,
            Kind::M17 => 7,
            Kind::NxdnS => 8,
            Kind::Dstar => 9,
            Kind::Aes => 5,
            Kind::Unknown(n) => n,
        }
    }

    /// modes.js `kindName` (the short name; "?" for an unknown id).
    pub fn short_name(self) -> &'static str {
        match self {
            Kind::T3 => "T3",
            Kind::P25 => "P25",
            Kind::P25T => "P25T",
            Kind::Nxdn => "NXDN",
            Kind::Am => "AM",
            Kind::Ysf => "YSF",
            Kind::M17 => "M17",
            Kind::NxdnS => "NXDN-S",
            Kind::Dstar => "D-STAR",
            Kind::Aes => "AES",
            Kind::Unknown(_) => "?",
        }
    }

    /// csv.js's Mode column for a channel of this kind: NXDN carries its rate (`params.rate9600 === false` is 4800,
    /// anything else 9600), as does NXDN Scrambler.
    pub fn display_name(self, params: Option<&Params>) -> String {
        let r4800 = matches!(
            params,
            Some(
                Params::Nxdn {
                    rate9600: false,
                    ..
                } | Params::NxdnS {
                    rate9600: false,
                    ..
                } | Params::UpstreamNxdn {
                    rate9600: false,
                    ..
                }
            )
        );
        let rate = if r4800 { "4800" } else { "9600" };
        match self {
            Kind::NxdnS => format!("NXDN {rate} Scrambler"),
            Kind::Nxdn => format!("NXDN {rate}"),
            k => k.short_name().to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelTag {
    pub kind: Kind,
    /// `None` when the system byte is 0xFF.
    pub system: Option<u8>,
    pub check: u16,
    pub flags: u8,
    /// (channel, name check) when the fallback flag is set.
    pub fallback: Option<(u16, u16)>,
    /// Raw parameter bytes, kept.
    pub params: Vec<u8>,
}

/// `decodeTag`: `None` when the value is no tag.
pub fn parse_tag(v: &[u8], f: Family) -> Option<ChannelTag> {
    if v.len() < TAG_HDR || v[0] == 0 || v[0] == 0xFF {
        return None;
    }
    let fb = v[4] & TAG_FALLBACK != 0;
    if fb && v.len() < TAG_HDR + TAG_FB {
        return None;
    }
    let u16at = |o: usize| u16::from_le_bytes([v[o], v[o + 1]]);
    Some(ChannelTag {
        kind: Kind::from_id(v[0], f),
        system: if v[1] == 0xFF { None } else { Some(v[1]) },
        check: u16at(2),
        flags: v[4],
        fallback: fb.then(|| (u16at(5), u16at(7))),
        params: v[if fb { TAG_HDR + TAG_FB } else { TAG_HDR }..].to_vec(),
    })
}

/// modebytes.js `nameCheck`: FNV-1a 32 over the 16 stored name bytes (from the first 0x00 or 0xFF
/// on, 0x00), the halves XORed.
pub fn name_check(name16: &[u8; 16]) -> u16 {
    let mut h: u32 = 0x811C_9DC5;
    let mut end = false;
    for &b in name16 {
        end = end || b == 0x00 || b == 0xFF;
        h = (h ^ if end { 0 } else { b as u32 }).wrapping_mul(0x0100_0193);
    }
    ((h ^ (h >> 16)) & 0xFFFF) as u16
}

/// `tagLive`: the check matches the channel's current name, and the base record stands on its own
/// (flag b1) or is the DMR + RX-only stand-in. A stale tag leaves the channel its base mode.
pub fn tag_is_live(tag: &ChannelTag, ch: &Channel, stored_name: &[u8; 16]) -> bool {
    tag.check == name_check(stored_name)
        && (tag.flags & TAG_BASE_OWN != 0 || (ch.dmr && ch.flags.rx_only))
}
