//! `iddb_scan::look` and `fit`: a read-only look at a simulated radio. Synthetic radios only.

use std::time::Duration;

use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::transport::Transport;
use dm32_sim::{SimConfig, SimRadio};
use rf_tui::compat::{self, List};
use rf_tui::iddb_cmd::{fit_of, max_pages};
use rf_tui::iddb_scan::{Fit, RadioLook, fit, look};

const T: Duration = Duration::from_millis(500);

fn look_at(cfg: SimConfig, list: &List) -> RadioLook {
    look(
        |_| Ok(ReadOnlyGuard::new(SimRadio::new(cfg))),
        "sim",
        list,
        T,
    )
}

#[test]
fn looks_at_a_fork_radio() {
    let l = look_at(SimConfig::firmware_dm32(), &compat::embedded_list());
    assert_eq!(l.family, "fork");
    assert_eq!(l.holds, Some((None, 0)), "{l:?}");
    assert_eq!(l.room_pages, Some(max_pages()), "{l:?}");
    assert!(l.uid.is_some());
    assert_eq!(l.refused, None);
}

#[test]
fn an_upstream_build_not_on_the_list_is_refused() {
    let mut empty = compat::embedded_list();
    empty.epochs.clear();
    empty.waivers.clear();
    let l = look_at(SimConfig::upstream(), &empty);
    assert_eq!(l.family, "upstream");
    let said = l.refused.clone().expect("refused");
    assert!(said.contains("known-good"), "{said}");
    assert!(l.uid.is_some() && l.room_pages.is_some(), "{l:?}");
}

/// Passes everything to the sim, and panics on a request that writes (an `X` frame, or `C 5`).
struct NoWrite(SimRadio);

impl Transport for NoWrite {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        assert!(
            b.first() != Some(&b'X') && !b.starts_with(&[0x43, 0x05]),
            "a write-class request was sent"
        );
        self.0.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.0.read(buf, timeout)
    }
}

#[test]
fn look_sends_no_write() {
    let radio = SimRadio::new(SimConfig::firmware_dm32());
    let h = radio.handle();
    let l = look(
        |_| Ok(ReadOnlyGuard::new(NoWrite(radio))),
        "sim",
        &compat::embedded_list(),
        T,
    );
    assert_eq!(l.refused, None);
    assert!(
        h.written()
            .iter()
            .all(|w| w.first() != Some(&b'X') && !w.starts_with(&[0x43, 0x05]))
    );
}

#[test]
fn fit_reports_users_that_fit() {
    use dm32_codeplug::iddb::{Record, encode_c};
    let recs: Vec<Record> = (0..150_000u32)
        .map(|i| Record {
            id: 10_000_000 + i * 7,
            text: format!("ZZ{}T{i} Alice Springfield", i % 10),
        })
        .collect();
    let db = encode_c(&recs).unwrap().pages.concat();
    let mut l = look_at(SimConfig::firmware_dm32(), &compat::embedded_list());
    // the radio's own room: it fits
    assert!(l.openfw_end.is_some());
    assert_eq!(fit(&l, &db), Fit::Fits);
    // a room of area 1 and one page: too small, with the count `fit_of` gives
    let end = 0x7D_9000;
    l.openfw_end = Some(end);
    let n = fit_of(&db, end).expect("readable");
    assert!(n > 0 && n < recs.len(), "{n}");
    assert_eq!(fit(&l, &db), Fit::TooSmall { users_that_fit: n });
    // unknown: no openfw_end, or a file that is not a database
    assert_eq!(fit(&l, &[0u8; 16]), Fit::Unknown);
    l.openfw_end = None;
    assert_eq!(fit(&l, &db), Fit::Unknown);
}
