//! Env-gated comparison of real-radio dumps against a reference backup of the same radio.
//! Every test returns early, reading nothing, unless its env vars are set.

use std::path::{Path, PathBuf};

const BLOCK: usize = 4096;
/// Live VFO overlay, as EEPROM offsets (physical 0x707590..0x7075C8).
const OVERLAY: std::ops::Range<usize> = 0x7590..0x75C8;

#[derive(Debug, PartialEq)]
struct Diff {
    first: Option<usize>,
    /// Indices of 4 KiB blocks containing any difference.
    blocks: Vec<usize>,
    /// Same, counting only bytes outside the ignored span.
    blocks_outside: Vec<usize>,
    outside: usize,
    len_mismatch: bool,
}

fn compare(expected: &[u8], actual: &[u8], ignore: &std::ops::Range<usize>) -> Diff {
    let n = expected.len().min(actual.len());
    let mut d = Diff {
        first: None,
        blocks: vec![],
        blocks_outside: vec![],
        outside: 0,
        len_mismatch: expected.len() != actual.len(),
    };
    for i in 0..n {
        if expected[i] != actual[i] {
            d.first.get_or_insert(i);
            let b = i / BLOCK;
            if d.blocks.last() != Some(&b) {
                d.blocks.push(b);
            }
            if !ignore.contains(&i) {
                d.outside += 1;
                if d.blocks_outside.last() != Some(&b) {
                    d.blocks_outside.push(b);
                }
            }
        }
    }
    d
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn check_stock(backup: &Path, dump: &Path) -> Result<(), String> {
    let exp = std::fs::read(backup).map_err(|e| format!("{}: {e}", backup.display()))?;
    let act = std::fs::read(dump).map_err(|e| format!("{}: {e}", dump.display()))?;
    let d = compare(&exp, &act, &(0..0));
    if d.first.is_none() && !d.len_mismatch {
        return Ok(());
    }
    Err(format!(
        "stock area differs: first differing address 0x{:X}, {} differing 4 KiB block(s), lengths {} vs {}",
        0x1000 + d.first.unwrap_or(exp.len().min(act.len())),
        d.blocks.len(),
        exp.len(),
        act.len()
    ))
}

fn check_eeprom(backup: &Path, dump: &Path, allow: bool) -> Result<String, String> {
    let exp = std::fs::read(backup).map_err(|e| format!("{}: {e}", backup.display()))?;
    let act = std::fs::read(dump).map_err(|e| format!("{}: {e}", dump.display()))?;
    let d = compare(&exp, &act, &OVERLAY);
    let mut report = String::new();
    for b in &d.blocks {
        let tag = if d.blocks_outside.contains(b) {
            ""
        } else {
            " (VFO overlay only)"
        };
        report.push_str(&format!(
            "differing block eeprom 0x{:X}..0x{:X} (physical 0x{:X}){tag}\n",
            b * BLOCK,
            (b + 1) * BLOCK,
            0x700000 + b * BLOCK
        ));
    }
    if (d.outside > 0 || d.len_mismatch) && !allow {
        return Err(format!(
            "{report}{} byte(s) differ outside the VFO overlay (lengths equal: {}); set DM32_EEPROM_ALLOW_DIFF=1 once explained",
            d.outside, !d.len_mismatch
        ));
    }
    Ok(report)
}

#[test]
fn stock_area_matches_backup() {
    let (Some(dir), Some(dump)) = (env_path("DM32_BACKUP_DIR"), env_path("DM32_DUMP_FILE")) else {
        eprintln!("skip: DM32_BACKUP_DIR and DM32_DUMP_FILE not both set");
        return;
    };
    let backup = dir.join("stock-codeplug-cal-0x001000-0x0C8FFF.bin");
    if let Err(e) = check_stock(&backup, &dump) {
        panic!("{e}");
    }
}

#[test]
fn eeprom_diff_report() {
    let (Some(dir), Some(dump)) = (env_path("DM32_BACKUP_DIR"), env_path("DM32_EEPROM_DUMP"))
    else {
        eprintln!("skip: DM32_BACKUP_DIR and DM32_EEPROM_DUMP not both set");
        return;
    };
    let allow = std::env::var("DM32_EEPROM_ALLOW_DIFF").is_ok_and(|v| v == "1");
    let backup = dir.join("openfw-eeprom-0x700000.bin");
    match check_eeprom(&backup, &dump, allow) {
        Ok(report) => eprintln!("{report}"),
        Err(e) => panic!("{e}"),
    }
}

// ---- comparison logic, no hardware ----

fn temp_pair(tag: &str, a: &[u8], b: &[u8]) -> (PathBuf, PathBuf) {
    let dir =
        std::env::temp_dir().join(format!("dm32-backup-compare-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (pa, pb) = (dir.join("a.bin"), dir.join("b.bin"));
    std::fs::write(&pa, a).unwrap();
    std::fs::write(&pb, b).unwrap();
    (pa, pb)
}

#[test]
fn logic_identical_passes() {
    let a = vec![7u8; 0x8000];
    let (pa, pb) = temp_pair("same", &a, &a);
    assert!(check_stock(&pa, &pb).is_ok());
    assert_eq!(check_eeprom(&pa, &pb, false).unwrap(), "");
}

#[test]
fn logic_overlay_only_passes() {
    let a = vec![0u8; 0x8000];
    let mut b = a.clone();
    b[0x7590] = 1;
    b[0x75C7] = 1;
    let (pa, pb) = temp_pair("overlay", &a, &b);
    let report = check_eeprom(&pa, &pb, false).unwrap();
    assert!(report.contains("VFO overlay only"), "{report}");
    assert!(check_stock(&pa, &pb).is_err());
}

#[test]
fn logic_outside_overlay_fails_unless_allowed() {
    let a = vec![0u8; 0x8000];
    let mut b = a.clone();
    b[0x75C8] = 1; // first byte past the overlay
    b[0x100] = 1;
    let (pa, pb) = temp_pair("outside", &a, &b);
    assert!(check_eeprom(&pa, &pb, false).is_err());
    assert!(check_eeprom(&pa, &pb, true).is_ok());
    let e = check_stock(&pa, &pb).unwrap_err();
    assert!(e.contains("0x1100"), "{e}");
    assert!(e.contains("2 differing"), "{e}");
}

#[test]
fn logic_length_mismatch_fails() {
    let (pa, pb) = temp_pair("len", &[0; 8192], &[0; 4096]);
    assert!(check_stock(&pa, &pb).is_err());
    assert!(check_eeprom(&pa, &pb, false).is_err());
}
