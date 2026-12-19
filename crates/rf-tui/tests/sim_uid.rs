//! `sim:uid=N`: a simulated radio with its own chip UID, so several can be open at once and tell apart.

use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::session::DebugLink;
use dm32_sim::SimRadio;
use rf_tui::flash_cmd::sim_session;
use std::time::Duration;

/// The chip UID the radio answers, read through the read-only guard as the write gate reads it.
fn uid_via_guard(port: &str) -> [u32; 3] {
    let s = sim_session(port).unwrap();
    let mut cfg = None;
    s.handle().configure(|c| cfg = Some(c.clone()));
    let mut t = ReadOnlyGuard::new(SimRadio::new(cfg.unwrap()));
    DebugLink::new(&mut t, Duration::from_secs(2))
        .info_chip()
        .unwrap()
        .uid
}

#[test]
fn sim_uid_sets_the_chip_uid() {
    assert_eq!(uid_via_guard("sim:uid=7")[2] & 0xFFFF, 0x0007);
    assert_eq!(uid_via_guard("sim:upstream,uid=300")[2] & 0xFFFF, 300);
    assert_ne!(uid_via_guard("sim:uid=1"), uid_via_guard("sim:uid=2"));
}

#[test]
fn an_unknown_uid_is_refused() {
    for port in ["sim:uid=0", "sim:uid=70000", "sim:uid=x", "sim:uid="] {
        let e = sim_session(port)
            .err()
            .unwrap_or_else(|| panic!("{port} was accepted"));
        assert!(e.contains("uid=N"), "{port}: {e}");
    }
}
