//! An in-process simulated DM-32UV: a `Transport` that answers the debug link
//! and the CPS read commands. Two profiles: `jsfake_dm32` copies the web app's
//! `FakeCpsRadio` exactly; `firmware_dm32` follows the real firmware.

#![forbid(unsafe_code)]

pub mod image;
pub mod radio;

pub use image::synthetic_image;
pub use radio::{Faults, SimConfig, SimRadio, StorageModel};

// Writes (`X`) are not modelled: the sim answers `-` where the JS fake is stateful.
// That is safe because the read-only guard blocks writes before they reach a radio.
