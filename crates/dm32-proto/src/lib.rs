//! Pure protocol layer for the DM-32UV debug link: CRC and framing,
//! plus the IO boundary (transport, serial, port list, read-only guard).

pub mod cps;
pub mod crc;
pub mod debuglink;
pub mod guard;
pub mod identify;
pub mod ports;
pub mod serial;
pub mod session;
pub mod stock;
#[cfg(feature = "test-util")]
pub mod testutil;
pub mod transport;
pub mod version;
