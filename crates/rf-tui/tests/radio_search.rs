use dm32_proto::cps::RadioInfo;
use dm32_proto::identify::{Firmware, Link};
use dm32_proto::ports::PortInfo;
use dm32_proto::version::VersionInfo;
use rf_tui::codeplug_cmd::codeplug_readable;
use rf_tui::radio_search::{Candidate, describe, search};

fn port(path: &str, vid: Option<u16>, pid: Option<u16>, likely: bool) -> PortInfo {
    PortInfo {
        path: path.into(),
        vid,
        pid,
        product: None,
        likely_cable: likely,
    }
}

fn ch340(path: &str) -> PortInfo {
    port(path, Some(0x1a86), Some(0x7523), true)
}

fn open() -> Firmware {
    Firmware::OpenFw {
        version: VersionInfo {
            git: "144fc773".into(),
            release: Some("v1.4".into()),
            features: vec!["FM".into(), "YSF".into()],
            ..VersionInfo::default()
        },
        info: None::<RadioInfo>,
        via: Link::DebugLink,
    }
}

fn stock() -> Firmware {
    Firmware::Stock {
        model: "DM-32UV".into(),
    }
}

fn run(
    ports: &[PortInfo],
    mut probe: impl FnMut(&str) -> Result<Firmware, String>,
) -> rf_tui::radio_search::Found {
    search(ports, &mut probe, &codeplug_readable, &mut |_| {})
}

#[test]
fn probes_only_dm32_cables() {
    let ports = [
        ch340("/dev/a"),
        port("/dev/b", Some(0x0403), Some(0x6001), true),
        port("/dev/c", None, None, false),
        port("sim:x", None, None, false),
    ];
    let mut seen = Vec::new();
    let found = run(&ports, |p| {
        seen.push(p.to_string());
        Ok(open())
    });
    assert_eq!(seen, ["/dev/a", "sim:x"]);
    assert_eq!(found.other_adapters, ["/dev/b"]);
}

#[test]
fn stock_is_refused_with_reason() {
    let found = run(&[ch340("/dev/a")], |_| Ok(stock()));
    assert!(found.radios.is_empty());
    assert!(found.refused[0].why.contains("stock firmware"));
}

#[test]
fn probe_error_is_refused() {
    let found = run(&[ch340("/dev/a")], |_| Err("no answer".into()));
    assert_eq!(found.refused[0].why, "no answer");
    assert_eq!(found.refused[0].port, "/dev/a");
}

#[test]
fn two_radios_both_found() {
    let found = run(&[ch340("/dev/a"), ch340("/dev/b")], |_| Ok(open()));
    let ports: Vec<_> = found.radios.iter().map(|c| c.port.as_str()).collect();
    assert_eq!(ports, ["/dev/a", "/dev/b"]);
}

#[test]
fn trying_reports_each_port() {
    let ports = [ch340("/dev/a"), ch340("/dev/b")];
    let log = std::cell::RefCell::new(Vec::new());
    let mut probe = |p: &str| {
        log.borrow_mut().push(format!("probe {p}"));
        Ok(open())
    };
    let mut trying = |p: &str| log.borrow_mut().push(format!("try {p}"));
    search(&ports, &mut probe, &codeplug_readable, &mut trying);
    assert_eq!(
        *log.borrow(),
        ["try /dev/a", "probe /dev/a", "try /dev/b", "probe /dev/b"]
    );
}

#[test]
fn describe_has_no_uid() {
    let c = Candidate {
        port: "/dev/cu.wchusbserial1".into(),
        firmware: open(),
    };
    let line = describe(&c);
    assert!(line.contains("/dev/cu.wchusbserial1"));
    assert!(line.contains("fork"), "{line}");
    assert!(line.contains("v1.4"), "{line}");
    let mut run = 0;
    for ch in line.chars() {
        run = if ch.is_ascii_hexdigit() { run + 1 } else { 0 };
        assert!(run < 8, "8 hex digits in {line}");
    }
}

#[test]
fn codeplug_readable_keeps_the_old_stock_message() {
    assert_eq!(codeplug_readable(&open()), Ok(()));
    assert_eq!(
        codeplug_readable(&stock()),
        Err("the radio runs the stock firmware: the codeplug cannot be read here".to_string())
    );
}
