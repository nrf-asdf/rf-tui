//! `--sim`: identify against the in-process simulated radio (firmware profile),
//! still behind the read-only guard.

use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::{Firmware, Timing, identify};
use dm32_sim::{SimConfig, SimRadio};

pub const SIM_PORT: &str = "sim:dm32-144fc773";

/// Drop-in for the real connect: identifies the simulated radio.
pub fn connect(_port: &str) -> Result<Firmware, String> {
    let mut t = ReadOnlyGuard::new(SimRadio::new(SimConfig::firmware_dm32()));
    identify(&mut t, &Timing::default()).map_err(|e| e.to_string())
}

/// The simulated radio: `--yes` may drive it without `DM32_ALLOW_SCRIPTED_WRITE=1` (gates.rs).
impl crate::gates::Simulated for SimRadio {
    const SIMULATED: bool = true;
}
