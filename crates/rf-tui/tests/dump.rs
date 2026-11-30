use std::path::{Path, PathBuf};

use dm32_proto::cps::CpsTiming;
use dm32_proto::transport::Transport;
use dm32_sim::{SimConfig, SimRadio};
use rf_tui::dump::{DumpRange, run_dump_with};
use sha2::{Digest, Sha256};

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dm32-dump-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run(cfg: SimConfig, out: &Path, range: DumpRange) -> (i32, String, String) {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_dump_with(
        move |_| Ok(Box::new(SimRadio::new(cfg)) as Box<dyn Transport>),
        "fake",
        out,
        range,
        CpsTiming::fast(),
        &mut o,
        &mut e,
    );
    (
        code,
        String::from_utf8(o).unwrap(),
        String::from_utf8(e).unwrap(),
    )
}

fn partial(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".partial");
    PathBuf::from(s)
}

#[test]
fn dump_eeprom_matches_sim() {
    let d = scratch("ok");
    let f = d.join("out.bin");
    let cfg = SimConfig::firmware_dm32();
    let mut want = cfg.spi[0x700000..0x710000].to_vec();
    let ov = cfg.vfo_overlay.clone().unwrap();
    want[0x7590..0x7590 + ov.len()].copy_from_slice(&ov);
    let (code, out, err) = run(cfg, &f, DumpRange::parse("eeprom").unwrap());
    assert_eq!(code, 0, "{err}");
    let got = std::fs::read(&f).unwrap();
    assert_eq!(got.len(), 65536);
    assert_eq!(got, want);
    assert!(!partial(&f).exists());
    let hex: String = Sha256::digest(&got)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert!(out.contains(&format!("sha256 {hex}")), "{out}");
    assert!(out.contains("65536 bytes"), "{out}");
}

#[test]
fn dump_refuses_overwrite() {
    let d = scratch("ow");
    let f = d.join("out.bin");
    std::fs::write(&f, b"keep").unwrap();
    let (code, _, err) = run(
        SimConfig::firmware_dm32(),
        &f,
        DumpRange::parse("eeprom").unwrap(),
    );
    assert_eq!(code, 3);
    assert!(err.contains("refusing to overwrite"), "{err}");
    assert_eq!(std::fs::read(&f).unwrap(), b"keep");
    assert!(!partial(&f).exists());
}

#[test]
fn dump_refuses_existing_partial() {
    let d = scratch("owp");
    let f = d.join("out.bin");
    std::fs::write(partial(&f), b"old").unwrap();
    let (code, _, err) = run(
        SimConfig::firmware_dm32(),
        &f,
        DumpRange::parse("eeprom").unwrap(),
    );
    assert_eq!(code, 3);
    assert!(err.contains("refusing to overwrite"), "{err}");
    assert_eq!(std::fs::read(partial(&f)).unwrap(), b"old");
    assert!(!f.exists());
}

#[test]
fn dump_refusal_keeps_partial() {
    let d = scratch("ref");
    let f = d.join("out.bin");
    let mut cfg = SimConfig::firmware_dm32();
    cfg.faults.refuse_area1_from = Some(0x704000);
    let (code, _, err) = run(cfg, &f, DumpRange::parse("eeprom").unwrap());
    assert_eq!(code, 3);
    assert!(err.contains("radio refused R 1 0x704000"), "{err}");
    assert_eq!(std::fs::metadata(partial(&f)).unwrap().len(), 0x4000);
    assert!(!f.exists());
}

#[test]
fn dump_io_error_keeps_partial() {
    let d = scratch("io");
    let f = d.join("out.bin");
    let mut cfg = SimConfig::firmware_dm32();
    cfg.faults.io_error_after_reads = Some(3);
    let (code, _, err) = run(cfg, &f, DumpRange::parse("eeprom").unwrap());
    assert_eq!(code, 3, "{err}");
    assert_eq!(std::fs::metadata(partial(&f)).unwrap().len(), 3 * 4096);
    assert!(!f.exists());
}

#[test]
fn range_parse() {
    assert_eq!(
        DumpRange::parse("eeprom").unwrap(),
        DumpRange::Span {
            addr: 0x700000,
            len: 0x10000
        }
    );
    assert_eq!(
        DumpRange::parse("openfw").unwrap(),
        DumpRange::Span {
            addr: 0x700000,
            len: 0x800000
        }
    );
    assert_eq!(
        DumpRange::parse("all").unwrap(),
        DumpRange::Span {
            addr: 0,
            len: 0x1000000
        }
    );
    assert_eq!(
        DumpRange::parse("0x1000:0xC8000").unwrap(),
        DumpRange::Span {
            addr: 0x1000,
            len: 0xC8000
        }
    );
    let e = DumpRange::parse("0xFFFFF0:0x20").unwrap_err();
    assert!(e.contains("past the end of the 16 MiB flash"), "{e}");
    assert!(DumpRange::parse("0x10:0").is_err());
    assert!(DumpRange::parse("junk").is_err());
}
