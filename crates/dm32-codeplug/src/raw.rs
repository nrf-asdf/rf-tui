//! **Tests only** (feature `test-util`, never in a normal build): direct access to the sealed tables and fields.
//!
//! The model is sealed (see [`crate::model::Codeplug`]): nothing outside this crate can make two records share a
//! number, a reference name a record that is not there, or a key sit at a slot past the keyring. The web app's model
//! is plain JS objects and can hold all of those, so the conformance tests that build the web app's states (its
//! validate cases, its encode of a directly edited array) and the tests of the integrity pass (the backstop for
//! exactly such states) need to make them. This module is how; the crate's own dev-dependency on itself turns it on
//! for its tests, and no other build has it.
use crate::keyring::{Key, KeyAlg};
use crate::kv::KvArea;
use crate::model::{ChannelEntry, Codeplug, EditError};
use crate::records::{AprsConfig, Channel, Contact, Dangling, DtmfContact, RxList, Zone};
use crate::systems::{FallbackRef, System};

/// Every sealed table of a model, mutably.
pub struct Tables<'a> {
    pub channels: &'a mut Vec<ChannelEntry>,
    pub zones: &'a mut Vec<Zone>,
    pub contacts: &'a mut Vec<Contact>,
    pub rx_lists: &'a mut Vec<RxList>,
    pub dtmf_contacts: &'a mut Vec<DtmfContact>,
    pub aprs: &'a mut Vec<AprsConfig>,
    pub systems: &'a mut Vec<System>,
    pub keys: &'a mut Vec<Key>,
}

/// The model's tables, unchecked.
pub fn tables(cp: &mut Codeplug) -> Tables<'_> {
    Tables {
        channels: &mut cp.channels,
        zones: &mut cp.zones,
        contacts: &mut cp.contacts,
        rx_lists: &mut cp.rx_lists,
        dtmf_contacts: &mut cp.dtmf_contacts,
        aprs: &mut cp.aprs,
        systems: &mut cp.systems,
        keys: &mut cp.keyring.keys,
    }
}

/// A record's number, set as is.
pub trait Number {
    fn set_number(&mut self, n: u16);
}

impl Number for Channel {
    fn set_number(&mut self, n: u16) {
        self.number = n;
    }
}

impl Number for ChannelEntry {
    fn set_number(&mut self, n: u16) {
        self.channel.number = n;
    }
}

impl Number for Contact {
    fn set_number(&mut self, n: u16) {
        self.number = n;
    }
}

impl Number for RxList {
    fn set_number(&mut self, n: u16) {
        self.number = n as u8;
    }
}

impl Number for DtmfContact {
    fn set_number(&mut self, n: u16) {
        self.number = n as u8;
    }
}

impl Number for AprsConfig {
    fn set_number(&mut self, n: u16) {
        self.number = n as u8;
    }
}

impl Number for System {
    fn set_number(&mut self, n: u16) {
        self.number = n as u8;
    }
}

/// `r` with number `n`.
pub fn numbered<R: Number>(mut r: R, n: u16) -> R {
    r.set_number(n);
    r
}

/// A channel's references, as is (no check that they name anything).
pub fn set_refs(c: &mut Channel, contact: u16, rx_list: u8, aprs: u8) {
    c.tx_contact = contact;
    c.rx_list = rx_list;
    c.aprs = aprs;
}

/// A channel's dangling marks.
pub fn set_dangling(c: &mut Channel, d: Dangling) {
    c.dangling = d;
}

/// An RX list's members, as is.
pub fn members_mut(l: &mut RxList) -> &mut Vec<u16> {
    &mut l.members
}

/// An RX list's dangling marks (parallel to its members).
pub fn list_dangling_mut(l: &mut RxList) -> &mut Vec<bool> {
    &mut l.dangling
}

/// A zone's dangling marks (parallel to its channels).
pub fn zone_dangling_mut(z: &mut Zone) -> &mut Vec<bool> {
    &mut z.dangling
}

/// A zone's channels, as is.
pub fn zone_channels_mut(z: &mut Zone) -> &mut Vec<u16> {
    &mut z.channels
}

/// A zone's slot.
pub fn set_zone_slot(z: &mut Zone, slot: Option<u8>) {
    z.slot = slot;
}

/// A system's fallback, as is.
pub fn set_system_fallback(s: &mut System, fb: Option<FallbackRef>) {
    s.fallback = fb;
}

/// A key's slot, as is (past the family too).
pub fn set_key_slot(k: &mut Key, slot: Option<u16>) {
    k.slot = slot;
}

/// A key's ID, as is.
pub fn set_key_id(k: &mut Key, id: u16) {
    k.id = id;
}

/// A key's algorithm, as is (the editor never changes it on a key; JS goldens set it on the object).
pub fn set_key_alg(k: &mut Key, alg: KeyAlg) {
    k.alg = alg;
}

/// Channel `n`'s system link without the check: a number no system holds becomes a dangling link.
pub fn set_system(cp: &mut Codeplug, n: u16, system: Option<u8>) -> Result<(), EditError> {
    cp.set_system_unchecked(n, system)
}

/// Channel `n`'s fallback without the check (a `Number` the channel did not have, a channel that is not there).
pub fn set_fallback(cp: &mut Codeplug, n: u16, fb: Option<FallbackRef>) -> Result<(), EditError> {
    cp.set_fallback_unchecked(n, fb)
}

/// The settings area as stored, writable.
pub fn kv_mut(cp: &mut Codeplug) -> &mut KvArea {
    &mut cp.kv
}

/// The orphan entries, writable.
pub fn orphan_entries_mut(cp: &mut Codeplug) -> &mut Vec<Vec<u8>> {
    &mut cp.orphan_entries
}

/// JS `c.tagTx = tx` on channel `n` of a kind (nothing on a plain one).
pub fn set_tag_tx(cp: &mut Codeplug, n: u16, tx: bool) {
    if let Some(e) = cp.channels.iter_mut().find(|e| e.channel.number == n) {
        e.set_tag_tx(tx);
    }
}

/// JS `c.baseOwn = on` on channel `n` of a kind (nothing on a plain one).
pub fn set_base_own(cp: &mut Codeplug, n: u16, on: bool) {
    if let Some(e) = cp.channels.iter_mut().find(|e| e.channel.number == n) {
        e.set_base_own(on);
    }
}
