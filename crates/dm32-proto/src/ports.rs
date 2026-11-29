//! Serial port enumeration.

use serialport::SerialPortType;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortInfo {
    pub path: String,
    pub vid: Option<u16>,
    pub pid: Option<u16>,
    pub product: Option<String>,
    pub likely_cable: bool,
}

const CABLES: [(u16, u16); 4] = [
    (0x1a86, 0x7523),
    (0x0403, 0x6001),
    (0x067b, 0x2303),
    (0x10c4, 0xea60),
];

pub fn is_likely_cable(vid: Option<u16>, pid: Option<u16>) -> bool {
    matches!((vid, pid), (Some(v), Some(p)) if CABLES.contains(&(v, p)))
}

pub fn list_ports() -> Vec<PortInfo> {
    let mut out: Vec<PortInfo> = serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| !(cfg!(target_os = "macos") && p.port_name.starts_with("/dev/tty.")))
        .map(|p| {
            let (vid, pid, product) = match p.port_type {
                SerialPortType::UsbPort(u) => (Some(u.vid), Some(u.pid), u.product),
                _ => (None, None, None),
            };
            PortInfo {
                path: p.port_name,
                vid,
                pid,
                product,
                likely_cable: is_likely_cable(vid, pid),
            }
        })
        .collect();
    out.sort_by_key(|p| !p.likely_cable);
    out
}
