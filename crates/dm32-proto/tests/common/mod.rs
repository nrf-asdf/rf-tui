#![allow(dead_code)]
use dm32_proto::crc::crc16_ccitt_false;

/// Frame a reply of any length (`encode` only builds requests, capped at 64 payload bytes).
pub fn reply(cmd: u8, seq: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = vec![0xA5, 0x5A, cmd, seq];
    v.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    v.extend_from_slice(payload);
    let crc = crc16_ccitt_false(&v[2..]);
    v.extend_from_slice(&crc.to_le_bytes());
    v
}
