//! The member setters that keep dangling members (stage 8a2 Task 2). Synthetic: the conformance corpus, with a
//! dangling member made through `raw` (only `decode` makes one otherwise).
use dm32_codeplug::Family;
use dm32_codeplug::image::Image;
use dm32_codeplug::model::*;
use dm32_codeplug::raw;
use dm32_codeplug::records::{Channel, Contact};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");

struct Fx {
    cp: Codeplug,
    /// A channel number no channel holds, kept dangling at the end of zone 0.
    ch: u16,
    /// A contact number no contact holds, kept dangling at the end of RX list 1.
    ct: u16,
    list: u8,
}

fn fixture() -> Fx {
    let mut cp = decode(&Image::from_bytes(CORPUS), Family::Fork);
    // the number the model would give a new record, freed again: no record holds it
    let ch = cp.add_channel(Channel::new_js()).unwrap();
    cp.remove_channel(ch).unwrap();
    let ct = cp.add_contact(Contact::new_js()).unwrap();
    cp.remove_contact(ct).unwrap();
    let list = cp.rx_lists()[0].number();
    let t = raw::tables(&mut cp);
    let z = &mut t.zones[0];
    let at = z.channels().len();
    raw::zone_channels_mut(z).push(ch);
    let marks = raw::zone_dangling_mut(z);
    marks.resize(at, false);
    marks.push(true);
    let l = &mut t.rx_lists[0];
    let at = l.members().len();
    raw::members_mut(l).push(ct);
    let marks = raw::list_dangling_mut(l);
    marks.resize(at, false);
    marks.push(true);
    Fx { cp, ch, ct, list }
}

fn stored(cp: &Codeplug) -> (Vec<u16>, Vec<bool>, Vec<u16>, Vec<bool>) {
    let z = &cp.zones()[0];
    let l = &cp.rx_lists()[0];
    let pad = |m: &[u16], d: &[bool]| {
        (0..m.len())
            .map(|i| d.get(i).copied().unwrap_or(false))
            .collect()
    };
    (
        z.channels().to_vec(),
        pad(z.channels(), z.dangling()),
        l.members().to_vec(),
        pad(l.members(), l.dangling()),
    )
}

#[test]
fn zone_members_round_trip() {
    let mut f = fixture();
    let before = stored(&f.cp);
    let m = f.cp.zone_members(0).unwrap();
    assert_eq!(*m.last().unwrap(), Member::Kept(f.ch));
    f.cp.set_zone_members(0, m).unwrap();
    assert_eq!(stored(&f.cp), before);
}

#[test]
fn kept_member_survives_reorder() {
    let mut f = fixture();
    let mut m = f.cp.zone_members(0).unwrap();
    m.reverse();
    assert_eq!(m[0], Member::Kept(f.ch));
    f.cp.set_zone_members(0, m).unwrap();
    let z = &f.cp.zones()[0];
    assert_eq!(z.channels()[0], f.ch);
    assert!(z.dangling()[0]);
    assert!(z.dangling()[1..].iter().all(|d| !d));
    assert_eq!(f.cp.zone_members(0).unwrap()[0], Member::Kept(f.ch));
}

#[test]
fn invented_kept_refused() {
    let mut f = fixture();
    let before = stored(&f.cp);
    // a number the zone does not hold at all, and a member it holds that is a record (not dangling)
    let held = f.cp.zones()[0].channels()[0];
    for n in [f.ch + 1, held] {
        assert_eq!(
            f.cp.set_zone_members(0, vec![Member::Kept(n)]),
            Err(EditError::NotKept { number: n })
        );
    }
    assert_eq!(stored(&f.cp), before);
}

#[test]
fn unknown_record_refused() {
    let mut f = fixture();
    let before = stored(&f.cp);
    assert_eq!(
        f.cp.set_zone_members(0, vec![Member::Record(9999)]),
        Err(EditError::NoRecord {
            table: Table::Channels,
            number: 9999
        })
    );
    // a dangling number is not a record either
    assert!(matches!(
        f.cp.set_zone_members(0, vec![Member::Record(f.ch)]),
        Err(EditError::NoRecord { .. })
    ));
    assert_eq!(stored(&f.cp), before);
}

#[test]
fn too_many_refused() {
    let mut f = fixture();
    let one = f.cp.channels()[0].channel.number();
    let before = stored(&f.cp);
    assert_eq!(
        f.cp.set_zone_members(0, vec![Member::Record(one); 81]),
        Err(EditError::TooMany { max: 80 })
    );
    let c = f.cp.contacts()[0].number();
    assert_eq!(
        f.cp.set_rx_members(f.list, vec![Member::Record(c); 33]),
        Err(EditError::TooMany { max: 32 })
    );
    assert_eq!(stored(&f.cp), before);
    // the limit itself is allowed
    f.cp.set_zone_members(0, vec![Member::Record(one); 80])
        .unwrap();
    f.cp.set_rx_members(f.list, vec![Member::Record(c); 32])
        .unwrap();
}

#[test]
fn dangling_that_now_names_a_record_reads_as_record() {
    let mut f = fixture();
    assert_eq!(
        f.cp.zone_members(0).unwrap().last(),
        Some(&Member::Kept(f.ch))
    );
    let n = f.cp.add_channel(Channel::new_js()).unwrap();
    assert_eq!(n, f.ch, "the model gives the freed number again");
    assert_eq!(
        f.cp.zone_members(0).unwrap().last(),
        Some(&Member::Record(f.ch))
    );
    // re-setting it as Record clears the stale mark
    let mut m = f.cp.zone_members(0).unwrap();
    f.cp.set_zone_members(0, m.clone()).unwrap();
    assert!(f.cp.zones()[0].dangling().iter().all(|d| !d));
    m.truncate(1);
    f.cp.set_zone_members(0, m).unwrap();
}

#[test]
fn kept_twice_refused_when_held_once() {
    let mut f = fixture();
    let before = stored(&f.cp);
    assert_eq!(
        f.cp.set_zone_members(0, vec![Member::Kept(f.ch), Member::Kept(f.ch)]),
        Err(EditError::NotKept { number: f.ch })
    );
    assert_eq!(
        f.cp.set_rx_members(f.list, vec![Member::Kept(f.ct), Member::Kept(f.ct)]),
        Err(EditError::NotKept { number: f.ct })
    );
    assert_eq!(stored(&f.cp), before);
    // a number held dangling twice may be kept twice
    let t = raw::tables(&mut f.cp);
    raw::zone_channels_mut(&mut t.zones[0]).push(f.ch);
    raw::zone_dangling_mut(&mut t.zones[0]).push(true);
    f.cp.set_zone_members(0, vec![Member::Kept(f.ch), Member::Kept(f.ch)])
        .unwrap();
}

#[test]
fn unknown_index_or_list() {
    let mut f = fixture();
    let n = f.cp.zones().len();
    assert_eq!(
        f.cp.set_zone_members(n, vec![]),
        Err(EditError::NoIndex {
            what: "zones",
            index: n
        })
    );
    assert_eq!(f.cp.zone_members(n), None);
    assert_eq!(f.cp.rx_members(200), None);
}

#[test]
fn rx_members_same_rules() {
    let mut f = fixture();
    let before = stored(&f.cp);
    let m = f.cp.rx_members(f.list).unwrap();
    assert_eq!(*m.last().unwrap(), Member::Kept(f.ct));
    f.cp.set_rx_members(f.list, m.clone()).unwrap();
    assert_eq!(stored(&f.cp), before);

    let mut r = m;
    r.reverse();
    f.cp.set_rx_members(f.list, r).unwrap();
    let l = &f.cp.rx_lists()[0];
    assert_eq!(l.members()[0], f.ct);
    assert!(l.dangling()[0]);

    assert_eq!(
        f.cp.set_rx_members(f.list, vec![Member::Kept(f.ct + 1)]),
        Err(EditError::NotKept { number: f.ct + 1 })
    );
    assert!(matches!(
        f.cp.set_rx_members(f.list, vec![Member::Record(9999)]),
        Err(EditError::NoRecord {
            table: Table::Contacts,
            ..
        })
    ));
    assert!(matches!(
        f.cp.set_rx_members(200, vec![]),
        Err(EditError::NoRecord {
            table: Table::RxLists,
            ..
        })
    ));

    let n = f.cp.add_contact(Contact::new_js()).unwrap();
    assert_eq!(n, f.ct);
    assert_eq!(
        f.cp.rx_members(f.list).unwrap().first(),
        Some(&Member::Record(f.ct))
    );
}
