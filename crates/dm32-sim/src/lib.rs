//! An in-process simulated DM-32UV: a `Transport` that answers the debug link
//! and the CPS read commands. Two profiles: `jsfake_dm32` copies the web app's
//! `FakeCpsRadio` exactly; `firmware_dm32` follows the real firmware.

#![forbid(unsafe_code)]

pub mod fast;
pub mod flash;
pub mod image;
pub mod journal;
pub mod live;
pub mod radio;
pub mod shim;
pub mod stubsim;
pub mod vfo;

pub use fast::FastStats;
pub use flash::FlashMap;
pub use image::synthetic_image;
pub use journal::{JournalStep, PowerCut, StorageStats};
pub use live::{Fence, LiveVfo, Parrot, Pending, TxEvent, TxTones};
pub use radio::{Faults, SimConfig, SimHandle, SimRadio, StorageModel};
pub use shim::CpsStats;
pub use stubsim::{
    BadWrite, Line, RomTiming, StubFrame, synthetic_app, synthetic_codec_slot,
    synthetic_program_flash,
};
pub use vfo::VfoSettings;

// Writes (`X`): the firmware profile ports the CPS shim's write path (shim.rs) onto a flash and journal model; the
// JS-fake profile refuses them.
