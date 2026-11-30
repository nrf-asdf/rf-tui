//! The stage 1 simulated radio: a scripted transport answering VERSION and
//! `R 9` with the captured replies of a real radio running 144fc773.

use dm32_proto::cps::R9_REQUEST;
use dm32_proto::crc::crc16_ccitt_false;
use dm32_proto::debuglink::{CMD_VERSION, encode};
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::{Firmware, Timing, identify};
use dm32_proto::testutil::ScriptedTransport;

pub const SIM_PORT: &str = "sim:dm32-144fc773";

const VERSION_FIXTURE: &[u8] =
    include_bytes!("../../dm32-proto/tests/fixtures/version-144fc773.bin");
const R9_HEX: &str = "52002e03000000060000003134346663373733000000000000000032303236313132393230353432390000184000000000";

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

/// The fixture is a real reply with seq 0x07; `identify` sends seq 1, so
/// patch the seq byte and recompute the CRC. (`debuglink::encode` caps
/// payloads at the 64-byte request limit, so it cannot build a reply.)
fn version_reply() -> Vec<u8> {
    let mut f = VERSION_FIXTURE.to_vec();
    f[3] = 1;
    let n = f.len();
    let crc = crc16_ccitt_false(&f[2..n - 2]);
    f[n - 2..].copy_from_slice(&crc.to_le_bytes());
    f
}

pub fn transport() -> ScriptedTransport {
    let mut t = ScriptedTransport::new();
    t.on(
        &encode(CMD_VERSION, 1, &[]).expect("empty payload fits"),
        &version_reply(),
    )
    .on(&R9_REQUEST, &hex(R9_HEX))
    .realtime();
    t
}

/// Drop-in for the real connect: identifies the simulated radio.
pub fn connect(_port: &str) -> Result<Firmware, String> {
    let mut t = ReadOnlyGuard::new(transport());
    identify(&mut t, &Timing::default()).map_err(|e| e.to_string())
}
