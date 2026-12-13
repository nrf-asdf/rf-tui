//! Pure codeplug model for the Baofeng DM-32UV, ported byte-exact from the web CPS.

#![forbid(unsafe_code)]

pub mod csv;
pub mod family;
pub mod fields;
pub mod iddb;
pub mod image;
pub mod integrity;
pub mod keyring;
pub mod kv;
pub mod kvmerge;
pub mod messages;
pub mod model;
pub mod modes;
pub mod plan;
#[cfg(feature = "test-util")]
pub mod raw;
pub mod records;
pub mod systems;
pub mod tags;
pub mod validate;

pub use family::Family;
