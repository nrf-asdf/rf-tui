//! The integrity pass of [`crate::validate::encode_checked`]: Rust-only safety refusals.
//!
//! A **backstop**. Since stage 4 the model's tables, numbers and references are sealed (see
//! [`crate::model::Codeplug`]): only a direct write (`channel.number = 1000`, `Vec::remove` of a record something
//! refers to) could leave a state the safe API never makes, a reference that names no record, two records with one
//! number, a key slot past the family or shared, and outside this crate such a write no longer compiles (the
//! tests-only `raw` module, feature `test-util`, is the one way to make one). The web app cannot produce such a
//! state either, so `validate()` (which keeps exact parity with it) has no code for it, and the write path must not
//! write it. This pass refuses it, in case an in-crate path ever does. It is silent on every model the web app could have produced: references that are numbers as
//! read (marked dangling) are left alone, and a record with no number yet (0, or a provisional number from
//! `unnumber`) is numbered by the encode that follows.
use std::collections::HashSet;

use crate::keyring::KEY_MAX;
use crate::model::{Codeplug, Table};
use crate::records::member_dangling;
use crate::systems::FallbackRef;

/// One state the encoder must not write. `table` and `number` name the record holding the field (the keyring's
/// keys by position, from 1), `field` the field, `detail` what is wrong with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntegrityProblem {
    pub table: &'static str,
    pub number: u32,
    pub field: &'static str,
    pub detail: String,
}

impl std::fmt::Display for IntegrityProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} {}: {} {}",
            self.table, self.number, self.field, self.detail
        )
    }
}

fn table_name(t: Table) -> &'static str {
    match t {
        Table::Channels => "channels",
        Table::Contacts => "contacts",
        Table::RxLists => "rx_lists",
        Table::Dtmf => "dtmf_contacts",
        Table::Aprs => "aprs",
        Table::Systems => "systems",
    }
}

/// Every integrity problem of `cp`, in a fixed order (references, shared numbers, numbers out of range, keys).
pub fn check(cp: &Codeplug) -> Vec<IntegrityProblem> {
    let mut out = Vec::new();
    references(cp, &mut out);
    shared_numbers(cp, &mut out);
    numbers_out_of_range(cp, &mut out);
    keys(cp, &mut out);
    out
}

fn nums(cp: &Codeplug, t: Table) -> Vec<u16> {
    match t {
        Table::Channels => cp.channels.iter().map(|e| e.channel.number).collect(),
        Table::Contacts => cp.contacts.iter().map(|c| c.number).collect(),
        Table::RxLists => cp.rx_lists.iter().map(|l| l.number as u16).collect(),
        Table::Dtmf => cp.dtmf_contacts.iter().map(|d| d.number as u16).collect(),
        Table::Aprs => cp.aprs.iter().map(|a| a.number as u16).collect(),
        Table::Systems => cp.systems.iter().map(|s| s.number as u16).collect(),
    }
}

const ALL: [Table; 6] = [
    Table::Channels,
    Table::Contacts,
    Table::RxLists,
    Table::Dtmf,
    Table::Aprs,
    Table::Systems,
];

fn references(cp: &Codeplug, out: &mut Vec<IntegrityProblem>) {
    let set = |t| -> HashSet<u16> { nums(cp, t).into_iter().filter(|&n| n != 0).collect() };
    let (chans, contacts, lists, aprs, systems) = (
        set(Table::Channels),
        set(Table::Contacts),
        set(Table::RxLists),
        set(Table::Aprs),
        set(Table::Systems),
    );
    let mut bad = |table: &'static str, number: u32, field: &'static str, n: u16, to: &str| {
        out.push(IntegrityProblem {
            table,
            number,
            field,
            detail: format!("refers to {to} {n}, which no record has"),
        });
    };

    for e in &cp.channels {
        let c = &e.channel;
        let at = c.number as u32;
        if c.tx_contact != 0 && !c.dangling.contact && !contacts.contains(&c.tx_contact) {
            bad("channels", at, "contact", c.tx_contact, "contact");
        }
        if c.rx_list != 0 && !c.dangling.rx_list && !lists.contains(&(c.rx_list as u16)) {
            bad("channels", at, "rx_list", c.rx_list as u16, "rx list");
        }
        if c.aprs != 0 && !c.dangling.aprs && !aprs.contains(&(c.aprs as u16)) {
            bad("channels", at, "aprs", c.aprs as u16, "APRS configuration");
        }
        if let Some(s) = e.system().filter(|_| !e.system_dangling())
            && !systems.contains(&(s as u16))
        {
            bad("channels", at, "system", s as u16, "system");
        }
        if let Some(FallbackRef::Channel(n)) = e.fallback()
            && !chans.contains(&n)
        {
            bad("channels", at, "fallback", n, "channel");
        }
    }
    for (i, v) in cp.vfo().iter().enumerate() {
        let Some(c) = v else { continue };
        let at = i as u32 + 1;
        if c.tx_contact != 0 && !c.dangling.contact && !contacts.contains(&c.tx_contact) {
            bad("vfo", at, "contact", c.tx_contact, "contact");
        }
        if c.rx_list != 0 && !c.dangling.rx_list && !lists.contains(&(c.rx_list as u16)) {
            bad("vfo", at, "rx_list", c.rx_list as u16, "rx list");
        }
        if c.aprs != 0 && !c.dangling.aprs && !aprs.contains(&(c.aprs as u16)) {
            bad("vfo", at, "aprs", c.aprs as u16, "APRS configuration");
        }
    }
    for (i, z) in cp.zones.iter().enumerate() {
        let at = z.slot.map_or(i as u32 + 1, |s| s as u32 + 1);
        for (k, &n) in z.channels.iter().enumerate() {
            if n != 0 && !member_dangling(&z.dangling, k) && !chans.contains(&n) {
                bad("zones", at, "channels", n, "channel");
            }
        }
    }
    for l in &cp.rx_lists {
        for (k, &n) in l.members.iter().enumerate() {
            if n != 0 && !member_dangling(&l.dangling, k) && !contacts.contains(&n) {
                bad("rx_lists", l.number as u32, "members", n, "contact");
            }
        }
    }
    for s in &cp.systems {
        if let Some(FallbackRef::Channel(n)) = s.fallback
            && !chans.contains(&n)
        {
            bad("systems", s.number as u32, "fallback", n, "channel");
        }
    }
}

fn shared_numbers(cp: &Codeplug, out: &mut Vec<IntegrityProblem>) {
    for t in ALL {
        let mut seen = HashSet::new();
        for n in nums(cp, t) {
            if n != 0 && !seen.insert(n) {
                out.push(IntegrityProblem {
                    table: table_name(t),
                    number: n as u32,
                    field: "number",
                    detail: "is held by more than one record".into(),
                });
            }
        }
    }
}

/// What `encode` numbers (a record with no number, a provisional one, or a copy of another's) must end with one in
/// range, or it would not be written. A table over its capacity is `validate`'s `too_many` error (a state the web
/// app produces too), not this pass's: only a table that fits must number completely.
fn numbers_out_of_range(cp: &Codeplug, out: &mut Vec<IntegrityProblem>) {
    if !ALL
        .iter()
        .any(|&t| nums(cp, t).iter().any(|&n| n != 0 && !cp.is_numbered(t, n)))
        && !ALL.iter().any(|&t| nums(cp, t).contains(&0))
    {
        return;
    }
    let mut numbered = cp.clone();
    numbered.assign_numbers();
    for t in ALL {
        if nums(&numbered, t).len() > t.max() as usize {
            continue;
        }
        for n in nums(&numbered, t) {
            if !numbered.is_numbered(t, n) {
                out.push(IntegrityProblem {
                    table: table_name(t),
                    number: n as u32,
                    field: "number",
                    detail: format!("is not in 1..={}: no number is free", t.max()),
                });
            }
        }
    }
}

fn keys(cp: &Codeplug, out: &mut Vec<IntegrityProblem>) {
    let mut seen = HashSet::new();
    for (i, k) in cp.keyring.keys.iter().enumerate() {
        let Some(slot) = k.slot else { continue };
        if slot >= KEY_MAX {
            out.push(IntegrityProblem {
                table: "keyring",
                number: i as u32 + 1,
                field: "slot",
                detail: format!("{slot:#x} is not below {KEY_MAX:#x}"),
            });
        } else if !seen.insert(slot) {
            out.push(IntegrityProblem {
                table: "keyring",
                number: i as u32 + 1,
                field: "slot",
                detail: format!("{slot:#x} is held by more than one key"),
            });
        }
    }
}
