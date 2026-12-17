//! Sub-audio tones (CTCSS and DCS) for RADIO op 10: the standard lists, and which side a tone is set on.
//!
//! The lists are the firmware's own, quoted from `core/radio/tones.c` (`tones_ctcss`, `tones_dcs`: the same at every
//! upstream build the known-good list admits for live control). The firmware takes any CTCSS tone from 60.0 to
//! 260.0 Hz and any DCS code up to 0777 (`tones_valid`); rf-tui sends only the standard ones (`tones_standard`), the
//! ones the radio's own tone picker offers.

use dm32_codeplug::fields::Tone;

/// `tones_ctcss`: Hz x 10, ascending.
pub const CTCSS: [u16; 50] = [
    670, 693, 719, 744, 770, 797, 825, 854, 885, 915, 948, 974, 1000, 1035, 1072, 1109, 1148, 1188,
    1230, 1273, 1318, 1365, 1413, 1462, 1514, 1567, 1598, 1622, 1655, 1679, 1713, 1738, 1773, 1799,
    1835, 1862, 1899, 1928, 1966, 1995, 2035, 2065, 2107, 2181, 2257, 2291, 2336, 2418, 2503, 2541,
];

/// `tones_dcs`: the 9-bit codes, written in octal, ascending.
pub const DCS: [u16; 104] = [
    0o023, 0o025, 0o026, 0o031, 0o032, 0o036, 0o043, 0o047, 0o051, 0o053, 0o054, 0o065, 0o071,
    0o072, 0o073, 0o074, 0o114, 0o115, 0o116, 0o122, 0o125, 0o131, 0o132, 0o134, 0o143, 0o145,
    0o152, 0o155, 0o156, 0o162, 0o165, 0o172, 0o174, 0o205, 0o212, 0o223, 0o225, 0o226, 0o243,
    0o244, 0o245, 0o246, 0o251, 0o252, 0o255, 0o261, 0o263, 0o265, 0o266, 0o271, 0o274, 0o306,
    0o311, 0o315, 0o325, 0o331, 0o332, 0o343, 0o346, 0o351, 0o356, 0o364, 0o365, 0o371, 0o411,
    0o412, 0o413, 0o423, 0o431, 0o432, 0o445, 0o446, 0o452, 0o454, 0o455, 0o462, 0o464, 0o465,
    0o466, 0o503, 0o506, 0o516, 0o523, 0o526, 0o532, 0o546, 0o565, 0o606, 0o612, 0o624, 0o627,
    0o631, 0o632, 0o654, 0o662, 0o664, 0o703, 0o712, 0o723, 0o731, 0o732, 0o734, 0o743, 0o754,
];

/// `tones_standard`: no tone, or a tone on one of the standard lists (a DCS code normal or inverted).
pub fn is_standard(t: &Tone) -> bool {
    match *t {
        Tone::None => true,
        Tone::Ctcss(v) => CTCSS.contains(&v),
        Tone::Dcs { code, .. } => DCS.contains(&code),
    }
}

/// Which tone op 10 sets (radio.h `RADIO_TONE_TX` 1, `RADIO_TONE_RX` 2, `RADIO_TONE_BOTH` 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    Tx = 1,
    Rx = 2,
    Both = 3,
}

impl Which {
    pub fn tx(self) -> bool {
        self != Which::Rx
    }

    pub fn rx(self) -> bool {
        self != Which::Tx
    }
}

/// Op 10's type and value (hal_radio.h `tone_type_t` and `subtone_t`): 0 none, 1 CTCSS (Hz x 10), 2 DCS, 3 DCS
/// inverted (the code's value, 023 octal = 19).
pub fn kind_value(t: &Tone) -> (u8, u16) {
    match *t {
        Tone::None => (0, 0),
        Tone::Ctcss(v) => (1, v),
        Tone::Dcs {
            code,
            inverted: false,
        } => (2, code),
        Tone::Dcs {
            code,
            inverted: true,
        } => (3, code),
    }
}
