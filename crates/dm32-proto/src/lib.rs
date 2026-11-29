//! Pure protocol layer for the DM-32UV debug link: CRC and framing,
//! plus the IO boundary (transport, serial, port list, read-only guard).

pub mod crc;
pub mod debuglink;
pub mod guard;
pub mod ports;
pub mod serial;
#[cfg(feature = "test-util")]
pub mod testutil;
pub mod transport;
