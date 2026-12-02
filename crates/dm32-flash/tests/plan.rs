//! The write and restore plans, the journal and the identity rules (`plan.rs`, `journal.rs`, `ops.rs`): the parts that
//! need no radio. The radio-facing half (backup, write, verify, restore, recovery through the gates) is driven against
//! the simulator in `rf-tui/tests/flash_e2e.rs`.

use dm32_flash::bundle::{Bundle, BundleMeta, Part, Radio, What};
use dm32_flash::image::{CheckedImage, check_image};
use dm32_flash::journal::{Journal, JournalStore};
use dm32_flash::map;
use dm32_flash::ops::{After, Identity, WriteError, check_bootloader, codec_present, identity};
use dm32_flash::plan::{
    APP_OFF, PlanError, PlanKind, SLOT_OFF, bootloader_model, plan_restore, plan_write,
    target_of_image,
};
use dm32_flash::stub::{SECTOR, SectorSum};
use dm32_proto::lz4::crc32;

/// A synthetic DM-32 application of `len` bytes: patterned bytes, the board name and a git string where
/// `net_services.c:171` pastes it (as `dm32_sim::synthetic_app`; no real build).
fn app(len: usize, git: &str, seed: u8) -> Vec<u8> {
    let mut b: Vec<u8> = (0..len)
        .map(|i| ((i * 31 + (i >> 7)) as u8) ^ seed)
        .collect();
    b[..4].copy_from_slice(&[0x10, 0x20, 0x30, 0x40]);
    b[0x200..0x208].copy_from_slice(b"DM-32UV\0");
    let g = format!("\nfirmware: {git}\ndmr_id: ");
    b[0x300..0x300 + g.len()].copy_from_slice(g.as_bytes());
    b
}

const UID_A: Option<[u32; 3]> = Some([0x1111_1111, 0x2222_2222, 0x3333_3333]);

fn checked(len: usize, git: &str, seed: u8) -> CheckedImage {
    check_image(&app(len, git, seed), None).expect("a synthetic image passes the checks")
}

/// A slot that passes `parse_slot` (the sim's synthetic one is not a dependency here: built the same way).
fn slot() -> Vec<u8> {
    let (code_len, tab_len) = (0x400usize, 0x100usize);
    let mut code: Vec<u8> = (0..code_len).map(|i| (i * 13) as u8).collect();
    code[..4].copy_from_slice(&0x1525_14D8u32.to_le_bytes());
    code[4..8].copy_from_slice(&0x74C7_76CDu32.to_le_bytes());
    code[0x40..0x44].copy_from_slice(&(map::CODEC_RUN[0] + 0x100).to_le_bytes());
    let tables: Vec<u8> = (0..tab_len).map(|i| (i * 7) as u8).collect();
    let rel = 0x40u32.to_le_bytes();
    let (code_off, tab_off) = (128usize, 128 + code_len);
    let rel_off = tab_off + tab_len;
    let mut all = code.clone();
    all.extend_from_slice(&tables);
    all.extend_from_slice(&rel);
    let crc = dm32_flash::slot::crc32(&all, 0);
    let mut w = [0u32; 32];
    w[..8].copy_from_slice(&[
        0x4352_4444,
        2,
        code_off as u32,
        code_len as u32,
        map::CODEC_RUN[0],
        tab_off as u32,
        tab_len as u32,
        map::CODEC_TABLES[0],
    ]);
    for (i, e) in w[8..15].iter_mut().enumerate() {
        *e = 0x10 * (i as u32 + 1);
    }
    w[15] = 49;
    w[16] = crc;
    w[17] = rel_off as u32;
    w[18] = 1;
    let mut s: Vec<u8> = w.iter().flat_map(|v| v.to_le_bytes()).collect();
    s.extend_from_slice(&code);
    s.extend_from_slice(&tables);
    s.extend_from_slice(&rel);
    s.resize((map::SLOT_END - map::SLOT_BASE) as usize, 0xFF);
    s
}

/// The radio's sums for `target` from `base`, with the sectors at the offsets in `differ` changed.
fn sums_with(target: &[u8], base: u32, differ: &[u32]) -> Vec<SectorSum> {
    target
        .chunks(SECTOR)
        .enumerate()
        .map(|(i, s)| {
            let a = base + (i * SECTOR) as u32;
            let crc = crc32(s);
            SectorSum {
                crc: if differ.contains(&a) { crc ^ 1 } else { crc },
                blank: false,
            }
        })
        .collect()
}

#[test]
fn differing_sectors_only_first_app_sector_last() {
    let img = checked(0x5800, "0a1b2c3d", 1);
    let target = target_of_image(&img);
    // the image padded with 0xFF to whole sectors: 6 sectors
    assert_eq!(target.len(), 6 * SECTOR);
    assert_eq!(&target[..img.bytes.len()], &img.bytes[..]);
    assert!(target[img.bytes.len()..].iter().all(|&b| b == 0xFF));
    // the radio differs at the second, the first and the fifth sector: written ascending, 0xC000 last
    let differ = [APP_OFF + 0x1000, APP_OFF, APP_OFF + 0x4000];
    let p = plan_write(UID_A, &sums_with(&target, APP_OFF, &differ), &img, &slot()).unwrap();
    assert_eq!(p.kind, PlanKind::Write);
    assert_eq!(p.base, APP_OFF);
    assert_eq!(
        p.sectors,
        vec![APP_OFF + 0x1000, APP_OFF + 0x4000, APP_OFF],
        "only the differing sectors, ascending, the first application sector last"
    );
    assert_eq!(p.bytes, 3 * SECTOR);
    assert!(p.est_secs > 0.0);
    assert_eq!(p.hash.len(), 64);
    assert_eq!(p.git.as_deref(), Some("0a1b2c3d"));
    // the same radio and image plan the same hash; another set of differing sectors, another hash
    let again = plan_write(UID_A, &sums_with(&target, APP_OFF, &differ), &img, &slot()).unwrap();
    assert_eq!(again.hash, p.hash);
    let other = plan_write(
        UID_A,
        &sums_with(&target, APP_OFF, &differ[..2]),
        &img,
        &slot(),
    )
    .unwrap();
    assert_ne!(other.hash, p.hash);
    // the chip UID is in the hash (as stage 4's plan_hash): the same sectors on another radio, or on a connection that
    // knows no UID (the boot ROM), hash differently, so a dry run's --expect-plan approves one radio only
    let sums = sums_with(&target, APP_OFF, &differ);
    let b = plan_write(Some([9, 9, 9]), &sums, &img, &slot()).unwrap();
    let none = plan_write(None, &sums, &img, &slot()).unwrap();
    assert_eq!(b.sectors, p.sectors);
    assert_ne!(b.hash, p.hash);
    assert_ne!(none.hash, p.hash);
    assert_ne!(none.hash, b.hash);
    // a radio that already holds the image: an empty plan
    let none = plan_write(UID_A, &sums_with(&target, APP_OFF, &[]), &img, &slot()).unwrap();
    assert!(none.sectors.is_empty() && none.bytes == 0);
    // without 0xC000 among them, plain ascending order
    let p = plan_write(
        UID_A,
        &sums_with(&target, APP_OFF, &[APP_OFF + 0x5000, APP_OFF + 0x2000]),
        &img,
        &slot(),
    )
    .unwrap();
    assert_eq!(p.sectors, vec![APP_OFF + 0x2000, APP_OFF + 0x5000]);
    // every planned sector lies in the application area, never the bootloader or the slot
    for a in &p.sectors {
        assert!(*a >= APP_OFF && *a < SLOT_OFF);
    }
    // sums that do not cover the target are refused, not padded
    assert!(matches!(
        plan_write(
            UID_A,
            &sums_with(&target[..SECTOR], APP_OFF, &[]),
            &img,
            &slot()
        ),
        Err(PlanError::Sums { .. })
    ));
}

#[test]
fn invalid_slot_refuses_write() {
    let img = checked(0x2000, "0a1b2c3d", 2);
    let target = target_of_image(&img);
    let have = sums_with(&target, APP_OFF, &[APP_OFF]);
    let mut bad = slot();
    bad[0x200] ^= 0xFF; // inside the code: the chained CRC fails
    for s in [bad, vec![0xFF; 0x18000]] {
        let e = plan_write(UID_A, &have, &img, &s).unwrap_err();
        assert!(matches!(e, PlanError::Slot(_)), "{e}");
        let msg = e.to_string();
        assert!(msg.contains("DMR voice"), "{msg}");
        assert!(msg.contains("nothing was written"), "{msg}");
    }
}

fn progmem(git: &str) -> Vec<u8> {
    let mut p = vec![0xFFu8; 0x10_0000];
    for (i, b) in p.iter_mut().enumerate().take(0xA000) {
        *b = (i * 3) as u8;
    }
    p[0x5000..0x5009].copy_from_slice(b"BFUV32-V2");
    let a = app(0x3000, git, 9);
    p[APP_OFF as usize..APP_OFF as usize + a.len()].copy_from_slice(&a);
    let s = slot();
    p[SLOT_OFF as usize..].copy_from_slice(&s);
    p
}

fn bundle_of(pm: Vec<u8>, chip: Option<&str>) -> Bundle {
    let meta = BundleMeta::new(
        Radio {
            board: "dm32".into(),
            name: map::BOARD_NAME.into(),
            model: map::MODEL.into(),
            chip: chip.map(str::to_owned),
            ..Radio::default()
        },
        serde_json::json!({"kind": "rfoundry", "git": "deadbee1"}),
    );
    Bundle::new(
        meta,
        vec![Part {
            file: "program-memory.bin".into(),
            what: What::Progmem,
            addr: map::PROG_BASE,
            complete: true,
            data: pm,
        }],
    )
}

#[test]
fn restore_plans_application_and_slot_only() {
    let pm = progmem("deadbee1");
    let b = bundle_of(pm.clone(), None);
    let target = &pm[APP_OFF as usize..];
    assert_eq!(target.len(), 244 * SECTOR);
    let differ = [APP_OFF, APP_OFF + 0x2000, SLOT_OFF, SLOT_OFF + 0x17000];
    let p = plan_restore(UID_A, &b, &sums_with(target, APP_OFF, &differ)).unwrap();
    assert_eq!(p.kind, PlanKind::Restore);
    assert_eq!(
        p.sectors,
        vec![APP_OFF + 0x2000, SLOT_OFF, SLOT_OFF + 0x17000, APP_OFF],
        "the bootloader never, the slot as any other sector, 0xC000 last"
    );
    assert_eq!(p.target.as_slice(), target);
    assert_eq!(p.git.as_deref(), Some("deadbee1"));
    // only a whole program memory restores
    let short = bundle_of(pm[..0x8000].to_vec(), None);
    assert!(matches!(
        plan_restore(UID_A, &short, &[]),
        Err(PlanError::NotWholeProgmem { .. })
    ));
    let mut none = b.clone();
    none.parts.clear();
    assert!(matches!(
        plan_restore(UID_A, &none, &[]),
        Err(PlanError::NoProgmem)
    ));
    // the bootloader's ID string names the radio the program memory came from
    assert_eq!(bootloader_model(&pm), Some(map::BOARD_ID));
    let mut other = pm.clone();
    other[0x5000..0x5009].copy_from_slice(b"XXXXXXXXX");
    assert_eq!(bootloader_model(&other), None);
}

#[test]
fn identity_matched_mismatch_not_checked() {
    assert_eq!(identity(Some("0a1b2c3d"), "0a1b2c3d"), Identity::Matched);
    assert_eq!(
        identity(Some("0a1b2c3d"), "0a1b2c3e"),
        Identity::Mismatch("0a1b2c3e".into())
    );
    assert_eq!(
        identity(Some("0a1b2c3d-dirty"), "0a1b2c3d"),
        Identity::Mismatch("0a1b2c3d".into()),
        "a dirty build is not its clean commit"
    );
    // no git string in the image: never a match, whatever the radio says
    assert_eq!(identity(None, "0a1b2c3d"), Identity::NotChecked);
    assert_eq!(identity(None, ""), Identity::NotChecked);
    assert!(Identity::NotChecked.to_string().contains("not checked"));
    // the codec: present unless absent, none or not reported (c7000ui.js doneView)
    assert!(codec_present(Some("dm32-048")));
    for c in [None, Some(""), Some("absent"), Some("none")] {
        assert!(!codec_present(c), "{c:?}");
    }
    let answered = |identity, codec: Option<&str>| After::Answered {
        identity,
        git: "0a1b2c3d".into(),
        codec: codec.map(str::to_owned),
    };
    assert!(answered(Identity::Matched, Some("dm32-049")).is_success());
    assert!(!answered(Identity::Matched, Some("absent")).is_success());
    assert!(!answered(Identity::NotChecked, Some("dm32-049")).is_success());
    assert!(!answered(Identity::Mismatch("x".into()), Some("dm32-049")).is_success());
    assert!(!After::Silent.is_success());
    // the image's git is read from its bytes, not the manifest
    let img = checked(0x2000, "1234abcd", 3);
    assert_eq!(img.git.as_deref(), Some("1234abcd"));
    let mut bare = app(0x2000, "1234abcd", 3);
    bare[0x300..0x320].fill(0x41);
    assert_eq!(check_image(&bare, None).unwrap().git, None);
}

#[test]
fn bootloader_hash_before_after() {
    let a = "11".repeat(32);
    let b = "22".repeat(32);
    assert!(check_bootloader(&a, &a).is_ok());
    let e = check_bootloader(&a, &b).unwrap_err();
    assert!(matches!(e, WriteError::BootloaderChanged { .. }));
    let msg = e.to_string();
    assert!(msg.contains("BOOTLOADER CHANGED"), "{msg}");
    assert!(msg.contains(&a) && msg.contains(&b), "{msg}");
}

#[test]
fn journal_round_trip_and_removal() {
    let d = tempfile::tempdir().unwrap();
    let store = JournalStore::new(d.path().join("data"));
    assert_eq!(store.load().unwrap(), None);
    let j = Journal::new_write(
        "ab".repeat(32),
        "cd".repeat(32),
        d.path().join("b.zip"),
        Some("11111111-22222222-33333333".into()),
    );
    store.save(&j).unwrap();
    assert_eq!(store.path(), d.path().join("data/flash-journal.json"));
    assert_eq!(store.load().unwrap(), Some(j.clone()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(store.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    // saved again (a recovery re-run): replaced, not appended
    store.save(&j).unwrap();
    assert_eq!(store.load().unwrap(), Some(j.clone()));
    // a recorded failure survives a reload (a re-run must not lose it)
    let mut failed = j.clone();
    failed.failure = Some("BOOTLOADER CHANGED".into());
    store.save(&failed).unwrap();
    assert_eq!(
        store.load().unwrap().unwrap().failure.as_deref(),
        Some("BOOTLOADER CHANGED")
    );
    store.clear().unwrap();
    assert_eq!(store.load().unwrap(), None);
    store.clear().unwrap();
    // a damaged journal is an error, never "no journal"
    std::fs::write(store.path(), b"{not json").unwrap();
    assert!(store.load().is_err());
}

#[test]
fn a_bundle_taken_during_recovery_says_so_on_disk() {
    let d = tempfile::tempdir().unwrap();
    let mut b = bundle_of(progmem("deadbee1"), None);
    assert!(!b.meta.taken_during_recovery);
    b.meta.taken_during_recovery = true;
    let p = d.path().join("b.zip");
    dm32_flash::bundle::write_bundle(&p, &b).unwrap();
    assert!(
        dm32_flash::bundle::open_bundle(&p)
            .unwrap()
            .meta
            .taken_during_recovery
    );
    // and an ordinary bundle carries no such key (the web flasher's layout unchanged)
    let q = d.path().join("c.zip");
    dm32_flash::bundle::write_bundle(&q, &bundle_of(progmem("deadbee1"), None)).unwrap();
    let mut z = zip::ZipArchive::new(std::fs::File::open(&q).unwrap()).unwrap();
    let mut json = String::new();
    std::io::Read::read_to_string(&mut z.by_name("backup.json").unwrap(), &mut json).unwrap();
    assert!(!json.contains("taken_during_recovery"), "{json}");
}

/// The VERSION probe after a restart goes out with a seq whose frame holds no stream hazard (as every debug frame).
#[test]
fn the_probe_seq_is_hazard_free() {
    let seq = dm32_flash::ops::probe_seq();
    assert!(seq > 0x0E, "above every stub op");
    let f = dm32_proto::debuglink::encode(dm32_proto::debuglink::CMD_VERSION, seq, &[]).unwrap();
    assert!(dm32_proto::cps::stream_hazard(&f).is_none());
}
