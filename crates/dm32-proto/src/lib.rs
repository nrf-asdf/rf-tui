//! Pure protocol layer for the DM-32UV debug link: CRC and framing,
//! plus the IO boundary (transport, serial, port list, read-only guard).

// `guard::GatesPassed` is an `unsafe trait`: a crate that cannot write `unsafe` cannot mint a write permit.
#![deny(unsafe_code)]

pub mod chip;
pub mod cps;
pub mod crc;
pub mod debuglink;
pub mod fast;
pub mod guard;
pub mod iddb;
pub mod identify;
pub mod live;
pub mod lz4;
pub mod memory;
pub mod ports;
pub mod serial;
pub mod session;
pub mod stock;
pub mod storage;
pub mod subtone;
#[cfg(feature = "test-util")]
pub mod testutil;
pub mod transport;
pub mod version;
pub mod view;
