//! Finding a plugged-in DM-32 without opening anything itself: which ports are worth a look, and what to make of
//! the answers. The probe is the caller's (in the app, `connect_port`: read-only guard plus identify), so this
//! module is UI-free and testable with fake probes.

use dm32_proto::identify::Firmware;
use dm32_proto::ports::PortInfo;

use crate::compat::radio_family;

/// A radio that answered and whose codeplug can be read.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub port: String,
    pub firmware: Firmware,
}

/// A DM-32 cable port that gave no readable radio, and why (for a person).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub port: String,
    pub why: String,
}

#[derive(Debug, Clone, Default)]
pub struct Found {
    pub radios: Vec<Candidate>,
    pub refused: Vec<Refused>,
    /// Likely serial cables that are not the DM-32's CH340 (never probed).
    pub other_adapters: Vec<String>,
}

/// The DM-32's cable: a CH340 (`1a86:7523`), or a simulator port.
pub fn is_dm32_cable(p: &PortInfo) -> bool {
    (p.vid == Some(0x1a86) && p.pid == Some(0x7523)) || p.path.starts_with("sim:")
}

/// Probes each DM-32 cable port in list order. `trying` is told the path just before its probe.
pub fn search(
    ports: &[PortInfo],
    probe: &mut dyn FnMut(&str) -> Result<Firmware, String>,
    readable: &dyn Fn(&Firmware) -> Result<(), String>,
    trying: &mut dyn FnMut(&str),
) -> Found {
    let mut found = Found::default();
    for p in ports {
        if !is_dm32_cable(p) {
            if p.likely_cable {
                found.other_adapters.push(p.path.clone());
            }
            continue;
        }
        trying(&p.path);
        match probe(&p.path).and_then(|fw| readable(&fw).map(|()| fw)) {
            Ok(firmware) => found.radios.push(Candidate {
                port: p.path.clone(),
                firmware,
            }),
            Err(why) => found.refused.push(Refused {
                port: p.path.clone(),
                why,
            }),
        }
    }
    found
}

/// One line for a list: `<port>  <family> <version or git>`. Never the chip UID.
pub fn describe(c: &Candidate) -> String {
    let family = radio_family(&c.firmware).map_or("unknown", |f| f.title());
    let version = match &c.firmware {
        Firmware::OpenFw { version, .. } => version
            .release
            .clone()
            .unwrap_or_else(|| version.git.clone()),
        Firmware::Stock { .. } => String::new(),
    };
    format!("{}  {family} {version}", c.port)
        .trim_end()
        .to_string()
}
