use std::path::{Path, PathBuf};

use dm32_proto::cps::CpsTiming;
use dm32_proto::transport::Transport;
use dm32_sim::{SimConfig, SimRadio, VfoSettings};
use rf_tui::dump::{DumpRange, run_dump_ops, run_dump_with};
use rf_tui::safe_write::{CommitOps, commit_no_replace, commit_with, failure_message};
use sha2::{Digest, Sha256};

fn scratch(name: &str) -> PathBuf {
    // one directory per call: tests run in parallel and must never share (or delete) each other's
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("dm32-dump-{}-{n}-{name}", std::process::id()));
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
    // a radio with its VFO set: the dump carries the live "VFO A" record at 0x7590
    let cfg = SimConfig::firmware_dm32().with_vfo(VfoSettings::example());
    let mut want = cfg.spi[0x700000..0x710000].to_vec();
    let ov = cfg.vfo_record().unwrap();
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
    assert!(
        err.contains("exists from an earlier run")
            && err.contains("rename it to keep it")
            && err.contains("otherwise it is incomplete")
            && err.contains("Nothing was written"),
        "{err}"
    );
    assert!(!err.contains("Delete it and run again"), "{err}");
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
    assert!(err.contains("16384 bytes kept in"), "{err}");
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
    assert!(err.contains("0x703000"), "address missing: {err}");
    assert!(err.contains("12288 bytes kept in"), "{err}");
    assert!(err.contains("out.bin.partial"), "{err}");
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

#[test]
fn failure_message_names_address_and_kept_bytes() {
    let m = failure_message(
        "cannot write",
        &"disk full",
        0x700000 + 8192,
        8192,
        Path::new("/x/out.bin.partial"),
    );
    assert!(m.contains("0x702000"), "{m}");
    assert!(m.contains("disk full"), "{m}");
    assert!(m.contains("8192 bytes kept in /x/out.bin.partial"), "{m}");
}

#[cfg(unix)]
#[test]
fn partial_and_final_are_mode_0600() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("mode");
    let f = d.join("out.bin");
    let mut cfg = SimConfig::firmware_dm32();
    cfg.faults.io_error_after_reads = Some(2);
    let (code, _, _) = run(cfg, &f, DumpRange::parse("eeprom").unwrap());
    assert_eq!(code, 3);
    let m = std::fs::metadata(partial(&f)).unwrap().permissions().mode();
    assert_eq!(m & 0o777, 0o600, "partial mode {m:o}");
    let g = d.join("ok.bin");
    let (code, _, err) = run(
        SimConfig::firmware_dm32(),
        &g,
        DumpRange::parse("0x700000:0x1000").unwrap(),
    );
    assert_eq!(code, 0, "{err}");
    let m = std::fs::metadata(&g).unwrap().permissions().mode();
    assert_eq!(m & 0o777, 0o600, "final mode {m:o}");
}

/// A radio that makes `out` appear (as another process would) after some writes.
struct Racer {
    inner: SimRadio,
    out: PathBuf,
    after: usize,
    writes: usize,
}
impl Transport for Racer {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.writes += 1;
        if self.writes == self.after {
            std::fs::write(&self.out, b"someone else's").unwrap();
        }
        self.inner.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], t: std::time::Duration) -> std::io::Result<usize> {
        self.inner.read(buf, t)
    }
}

fn run_racing(f: &Path, ops: &CommitOps) -> (i32, String) {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let racer = Racer {
        inner: SimRadio::new(SimConfig::firmware_dm32()),
        out: f.to_path_buf(),
        after: 3,
        writes: 0,
    };
    let code = run_dump_ops(
        move |_| Ok(Box::new(racer) as Box<dyn Transport>),
        "fake",
        f,
        DumpRange::parse("eeprom").unwrap(),
        CpsTiming::fast(),
        ops,
        &mut o,
        &mut e,
    );
    (code, String::from_utf8(e).unwrap())
}

fn enotsup(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

#[test]
fn out_created_during_dump_is_untouched_real_primitives() {
    let d = scratch("race");
    let f = d.join("out.bin");
    let (code, err) = run_racing(&f, &CommitOps::real());
    assert_eq!(code, 3, "{err}");
    assert_eq!(std::fs::read(&f).unwrap(), b"someone else's");
    assert_eq!(std::fs::metadata(partial(&f)).unwrap().len(), 0x10000);
    assert!(err.contains("already exists"), "{err}");
    assert!(err.contains("out.bin.partial"), "{err}");
}

#[test]
fn out_created_during_dump_is_untouched_when_primitives_unsupported() {
    let d = scratch("race2");
    let f = d.join("out.bin");
    let ops = CommitOps {
        link: enotsup,
        excl_rename: enotsup,
    };
    let (code, err) = run_racing(&f, &ops);
    assert_eq!(code, 3, "{err}");
    assert_eq!(std::fs::read(&f).unwrap(), b"someone else's");
    assert_eq!(std::fs::metadata(partial(&f)).unwrap().len(), 0x10000);
    assert!(err.contains("already exists"), "{err}");
}

#[test]
fn smb_like_fallback_commits_with_plain_rename() {
    let d = scratch("smb");
    let f = d.join("out.bin");
    let ops = CommitOps {
        link: enotsup,
        excl_rename: enotsup,
    };
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_dump_ops(
        |_| Ok(Box::new(SimRadio::new(SimConfig::firmware_dm32())) as Box<dyn Transport>),
        "fake",
        &f,
        DumpRange::parse("0x700000:0x2000").unwrap(),
        CpsTiming::fast(),
        &ops,
        &mut o,
        &mut e,
    );
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&e));
    assert_eq!(std::fs::metadata(&f).unwrap().len(), 0x2000);
    assert!(!partial(&f).exists());
}

#[test]
fn commit_refuses_existing_destination_every_path() {
    let d = scratch("commit");
    let out = d.join("out.bin");
    let p = partial(&out);
    let all: [(&str, CommitOps); 3] = [
        ("real", CommitOps::real()),
        (
            "no link",
            CommitOps {
                link: enotsup,
                excl_rename: CommitOps::real().excl_rename,
            },
        ),
        (
            "nothing",
            CommitOps {
                link: enotsup,
                excl_rename: enotsup,
            },
        ),
    ];
    for (name, ops) in all {
        std::fs::write(&out, b"theirs").unwrap();
        std::fs::write(&p, b"mine").unwrap();
        let e = commit_with(&ops, &p, &out).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists, "{name}");
        assert_eq!(std::fs::read(&out).unwrap(), b"theirs", "{name}");
        assert_eq!(std::fs::read(&p).unwrap(), b"mine", "{name}");
        std::fs::remove_file(&out).unwrap();
        std::fs::remove_file(&p).unwrap();
    }
    // The public entry point too.
    std::fs::write(&out, b"theirs").unwrap();
    std::fs::write(&p, b"mine").unwrap();
    assert_eq!(
        commit_no_replace(&p, &out).unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
}

#[cfg(unix)]
#[test]
fn commit_counts_a_dangling_symlink_as_existing() {
    let d = scratch("dangling");
    let out = d.join("out.bin");
    let p = partial(&out);
    std::os::unix::fs::symlink(d.join("nowhere"), &out).unwrap();
    std::fs::write(&p, b"mine").unwrap();
    let ops = CommitOps {
        link: enotsup,
        excl_rename: enotsup,
    };
    let e = commit_with(&ops, &p, &out).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
    assert!(p.exists());
}

#[test]
fn commit_succeeds_each_path_when_free() {
    let d = scratch("commit_ok");
    let ops: [CommitOps; 3] = [
        CommitOps::real(),
        CommitOps {
            link: enotsup,
            excl_rename: CommitOps::real().excl_rename,
        },
        CommitOps {
            link: enotsup,
            excl_rename: enotsup,
        },
    ];
    for (i, o) in ops.iter().enumerate() {
        let out = d.join(format!("o{i}"));
        let p = partial(&out);
        std::fs::write(&p, b"mine").unwrap();
        commit_with(o, &p, &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"mine");
        assert!(!p.exists());
    }
}

#[cfg(unix)]
#[test]
fn dump_counts_a_dangling_symlink_as_existing() {
    let d = scratch("dumplink");
    let f = d.join("out.bin");
    std::os::unix::fs::symlink(d.join("nowhere"), &f).unwrap();
    let (code, _, err) = run(
        SimConfig::firmware_dm32(),
        &f,
        DumpRange::parse("eeprom").unwrap(),
    );
    assert_eq!(code, 3);
    assert!(err.contains("refusing to overwrite"), "{err}");
}
