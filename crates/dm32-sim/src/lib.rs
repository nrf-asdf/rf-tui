//! An in-process simulated DM-32UV: a `Transport` that answers the debug link
//! and the CPS read commands. Two profiles: `jsfake_dm32` copies the web app's
//! `FakeCpsRadio` exactly; `firmware_dm32` follows the real firmware.

pub mod image;
pub mod radio;

pub use image::synthetic_image;
pub use radio::{Faults, SimConfig, SimRadio, StorageModel};
