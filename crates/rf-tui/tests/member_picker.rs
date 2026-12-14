//! The member picker's state (stage 8a2 Task 3). Synthetic: the conformance corpus, a dangling member made through
//! `dm32_codeplug::raw` as Task 2's tests do.
use dm32_codeplug::Family;
use dm32_codeplug::csv::CsvTable;
use dm32_codeplug::image::Image;
use dm32_codeplug::model::{Codeplug, Member, decode};
use dm32_codeplug::raw;
use dm32_codeplug::records::{Channel, Contact};
use rf_tui::tui::editor_ui::{MemberPicker, Side};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");

fn corpus() -> Codeplug {
    decode(&Image::from_bytes(CORPUS), Family::Fork)
}

fn nums(m: &[Member]) -> Vec<u16> {
    m.iter()
        .map(|m| match *m {
            Member::Record(n) | Member::Kept(n) => n,
        })
        .collect()
}

/// A number no channel holds, kept dangling at the end of zone 0.
fn dangling_zone() -> (Codeplug, u16) {
    dangling_zone_in(corpus())
}

fn dangling_zone_in(mut cp: Codeplug) -> (Codeplug, u16) {
    let ch = cp.add_channel(Channel::new_js()).unwrap();
    cp.remove_channel(ch).unwrap();
    let t = raw::tables(&mut cp);
    let z = &mut t.zones[0];
    let at = z.channels().len();
    raw::zone_channels_mut(z).push(ch);
    let marks = raw::zone_dangling_mut(z);
    marks.resize(at, false);
    marks.push(true);
    (cp, ch)
}

#[test]
fn picker_lists_pool_minus_chosen() {
    let cp = corpus();
    let p = MemberPicker::open(&cp, CsvTable::Zones, 0);
    let chosen = nums(&p.result());
    assert!(!chosen.is_empty());
    let avail = p.available();
    assert!(!avail.is_empty());
    for (n, label) in &avail {
        assert!(!chosen.contains(n));
        assert!(label.starts_with(&format!("{n} ")));
    }
    assert_eq!(p.chosen().len(), chosen.len());
    let p = MemberPicker::open(&cp, CsvTable::RxLists, 0);
    let chosen = nums(&p.result());
    assert!(p.available().iter().all(|(n, _)| !chosen.contains(n)));
}

#[test]
fn picker_add_remove_order() {
    let cp = corpus();
    let mut p = MemberPicker::open(&cp, CsvTable::Zones, 0);
    let before = p.result();
    let a = p.available();
    assert!(a.len() >= 2);
    p.add().unwrap();
    // the first available went in; the next one is now first
    p.add().unwrap();
    let mut want = before.clone();
    want.push(Member::Record(a[0].0));
    want.push(Member::Record(a[1].0));
    assert_eq!(p.result(), want);
    p.move_up();
    let l = want.len();
    want.swap(l - 1, l - 2);
    assert_eq!(p.result(), want);
    p.remove();
    want.remove(l - 2);
    assert_eq!(p.result(), want);
    // what was removed is offered again
    assert!(p.available().iter().any(|(n, _)| *n == a[1].0));
}

#[test]
fn picker_filter_is_case_insensitive_substring() {
    let mut cp = corpus();
    let mut c = Channel::new_js();
    c.name = "My RPT Two".into();
    cp.add_channel(c).unwrap();
    let mut p = MemberPicker::open(&cp, CsvTable::Zones, 0);
    p.set_filter("RPT");
    let a = p.available();
    p.set_filter("rpt");
    assert_eq!(p.available(), a);
    assert!(!a.is_empty());
    assert!(a.iter().all(|(_, l)| l.to_lowercase().contains("rpt")));
}

#[test]
fn picker_empty_filter_space_is_noop() {
    let cp = corpus();
    let mut p = MemberPicker::open(&cp, CsvTable::Zones, 0);
    p.set_filter("zzz-no-such-channel");
    assert!(p.available().is_empty());
    let before = p.result();
    let _ = p.add();
    assert_eq!(p.result(), before);
    p.move_cursor(3);
    p.move_cursor(-9);
    p.toggle_side();
    assert_eq!(p.side(), Side::Chosen);
}

fn fill(p: &mut MemberPicker, to: usize) {
    while p.count().0 < to {
        p.add().unwrap();
    }
}

#[test]
fn picker_at_max_refuses_add_then_allows_after_remove() {
    // 80 channels: the corpus's plus new ones, then a zone of 79 + one kept
    let mut cp = corpus();
    for _ in 0..90 {
        cp.add_channel(Channel::new_js()).unwrap();
    }
    let (cp, ch) = dangling_zone_in(cp);
    let mut p = MemberPicker::open(&cp, CsvTable::Zones, 0);
    assert!(p.result().contains(&Member::Kept(ch)));
    // fill up to 80 including the kept one
    fill(&mut p, 80);
    assert_eq!(p.count(), (80, 80));
    let before = p.result();
    assert_eq!(p.add(), Err("the zone is full (80)".to_string()));
    assert_eq!(p.result(), before);
    // remove the kept member (the chosen cursor to it)
    p.toggle_side();
    let at = before.iter().position(|m| *m == Member::Kept(ch)).unwrap();
    p.move_cursor(-1000);
    p.move_cursor(at as isize);
    p.remove();
    assert!(!p.result().contains(&Member::Kept(ch)));
    p.toggle_side();
    p.add().unwrap();
    assert_eq!(p.count(), (80, 80));

    // an RX list at 32
    let mut cp = corpus();
    for _ in 0..40 {
        cp.add_contact(Contact::new_js()).unwrap();
    }
    let mut p = MemberPicker::open(&cp, CsvTable::RxLists, 0);
    fill(&mut p, 32);
    assert_eq!(p.add(), Err("the list is full (32)".to_string()));
    p.toggle_side();
    p.remove();
    p.toggle_side();
    p.add().unwrap();
    assert_eq!(p.count(), (32, 32));
}

#[test]
fn picker_shows_kept_and_keeps_it() {
    let (cp, ch) = dangling_zone();
    let mut p = MemberPicker::open(&cp, CsvTable::Zones, 0);
    assert!(p.chosen().contains(&format!("missing #{ch} (kept)")));
    assert!(p.available().iter().all(|(n, _)| *n != ch));
    p.add().unwrap();
    assert!(p.result().contains(&Member::Kept(ch)));
    // and the model accepts the result, the kept member still dangling
    let mut cp = cp;
    cp.set_zone_members(0, p.result()).unwrap();
    assert!(cp.zone_members(0).unwrap().contains(&Member::Kept(ch)));
}
