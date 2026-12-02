//! The DM-32UV program flash: its map, the image and release-manifest checks, the codec slot.
#![deny(unsafe_code)]

pub mod bundle;
pub mod handoff;
pub mod image;
pub mod journal;
pub mod map;
pub mod ops;
pub mod permit;
pub mod plan;
pub mod slot;
pub mod stub;
pub mod stub_bin;
