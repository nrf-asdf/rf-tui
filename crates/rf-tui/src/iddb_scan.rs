//! A read-only look at one radio's DMR ID database and room: who it is, what database it holds, how many pages of
//! room it has. The TUI's DMR IDs tab shows one row per radio from these; nothing here sends a write-class request
//! (the radio is opened behind a [`ReadOnlyGuard`], which refuses them).

use std::time::Duration;

use dm32_codeplug::iddb::{PAGE, room};
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::iddb::iddb_lookup;
use dm32_proto::identify::Timing;
use dm32_proto::serial::OpenError;
use dm32_proto::session::DebugLink;
use dm32_proto::transport::Transport;

use crate::compat::{Area, List as KnownGood, describe};
use crate::gates::gate_identify;
use crate::gates::iddb::gate_room;

/// What one look at a radio found. A field the look could not read is `None` (or empty).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadioLook {
    pub port: String,
    /// The chip UID as read. Only ever shown masked.
    pub uid: Option<[u32; 3]>,
    /// `fork` or `upstream`; empty when the radio was not identified.
    pub family: String,
    pub git: String,
    /// The database the radio holds: its format (`None`: no database) and record count. `None`: the lookup failed.
    pub holds: Option<(Option<char>, u32)>,
    /// How many database pages the radio has room for.
    pub room_pages: Option<usize>,
    /// Why `iddb write` would not take this radio, in the CLI's words.
    pub refused: Option<String>,
}

/// Whether a database of some size fits a radio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    Fits,
    /// Too big: about this many users (the lowest IDs) would fit.
    TooSmall {
        users_that_fit: usize,
    },
    Unknown,
}

/// Look at the radio on `port`, once, without writing: identify (for `iddb`, an upstream build must be on
/// `known_good`), the chip UID, the database it holds (the lookup of ID 0) and its room (CODEPLUG INFO's `openfw_end`,
/// checked as `iddb write` checks it). A radio `iddb write` would refuse comes back with `refused` set to the text
/// the CLI prints, and whatever could still be read. Never panics and never fails: an unopenable or unidentifiable
/// radio is a look with `refused` set.
pub fn look<T: Transport>(
    open: impl FnOnce(&str) -> Result<ReadOnlyGuard<T>, OpenError>,
    port: &str,
    known_good: &KnownGood,
    timeout: Duration,
) -> RadioLook {
    let mut l = RadioLook {
        port: port.to_string(),
        uid: None,
        family: String::new(),
        git: String::new(),
        holds: None,
        room_pages: None,
        refused: None,
    };
    let mut t = match open(port) {
        Ok(t) => t,
        Err(e) => {
            l.refused = Some(e.to_string());
            return l;
        }
    };
    let t: &mut dyn Transport = &mut t;
    let timing = Timing {
        reply: timeout,
        ..Timing::default()
    };
    let mut said = Vec::new();
    match gate_identify(t, &timing, Area::Iddb, known_good, &mut said) {
        Ok(id) => {
            l.family = id.family.name().to_string();
            l.git = id.git;
            if !id.known_good {
                l.refused = Some(describe(&id.access));
            }
        }
        Err(_) => {
            l.refused = Some(String::from_utf8_lossy(&said).trim().to_string());
            return l;
        }
    }
    l.uid = DebugLink::new(t, timeout).info_chip().ok().map(|c| c.uid);
    l.holds = iddb_lookup(&mut DebugLink::new(t, timeout), 0)
        .ok()
        .map(|d| {
            (
                Some(d.format)
                    .filter(|&f| f != 0 && f.is_ascii_graphic())
                    .map(char::from),
                d.records,
            )
        });
    let (mut out, mut err) = (Vec::new(), Vec::new());
    match gate_room(t, timeout, &[], &mut out, &mut err) {
        Ok(r) => l.room_pages = Some(room(r.openfw_end_phys) / PAGE),
        Err(_) => {
            // a room the write would refuse: said once, and the first reason wins
            if l.refused.is_none() {
                l.refused = Some(String::from_utf8_lossy(&err).trim().to_string());
            }
        }
    }
    l
}

/// Whether a database of `pages` pages holding `users` users fits the radio looked at. When it does not, the users
/// that fit are the same share of `users` as the room is of `pages` (rounded down): an estimate, since records differ
/// in size; `iddb_cmd::fit_of` counts exactly from the file itself.
pub fn fit(look: &RadioLook, pages: usize, users: usize) -> Fit {
    match look.room_pages {
        None => Fit::Unknown,
        Some(room) if pages <= room => Fit::Fits,
        Some(room) => Fit::TooSmall {
            users_that_fit: users * room / pages.max(1),
        },
    }
}
