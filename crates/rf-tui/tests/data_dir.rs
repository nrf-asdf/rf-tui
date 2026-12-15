//! The data dir and its one-time migration (`rf_tui::data_dir`): every test works in its own temp dir as
//! `old` and `new`, never `$HOME`. The UIDs are synthetic.

#[path = "common/bin.rs"]
mod isolated;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use dm32_flash::bundle::{Bundle, BundleMeta, Part, Radio, What, write_bundle};
use rf_tui::data_dir::{
    MigrateOps, base, in_use, migrate, migrate_with, old_base, radio_backups, unsorted_backups,
};

const UID: &str = "00000000-11111111-22222222";
const UID2: &str = "33333333-44444444-55555555";

/// The older `dm32-tui` dir beside `old` and `new`, not created.
fn dm32_of(old: &Path) -> PathBuf {
    old.with_file_name("dm32-tui")
}

/// `(scratch, old, new)`: `old` and `new` are siblings, neither created.
fn dirs() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let share = t.path().join(".local/share");
    fs::create_dir_all(&share).unwrap();
    let (old, new) = (share.join("radiofoundry-tui"), share.join("rf-tui"));
    (t, old, new)
}

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, bytes).unwrap();
}

/// Every file under `root`, by relative path, with its bytes.
fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                out.insert(rel, fs::read(&p).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    if root.exists() {
        walk(root, root, &mut out);
    }
    out
}

/// A real `rfoundry-backup/1` bundle at `path` whose `backup.json` carries `uid` (or `null`).
fn bundle(path: &Path, uid: Option<&str>, data: u8) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let radio = Radio {
        board: "dm32uv".into(),
        chip: uid.map(str::to_owned),
        ..Radio::default()
    };
    let parts = vec![Part {
        file: "progmem.bin".into(),
        what: What::Progmem,
        addr: 0x0800_0000,
        complete: true,
        data: vec![data; 64],
    }];
    write_bundle(
        path,
        &Bundle::new(BundleMeta::new(radio, serde_json::json!({})), parts),
    )
    .unwrap();
}

/// The layout a user's old dir has: one of everything.
fn populate_old(old: &Path) {
    put(
        old,
        "codeplugs/radio-20261201T000000Z-from-radio.bin",
        b"from radio",
    );
    put(
        old,
        "codeplugs/radio-20261201T000000Z-to-radio.bin",
        b"to radio",
    );
    put(old, "firmware/v1.2.3/firmware.bin", b"firmware");
    put(old, "images/custom.bin", b"image");
    put(old, "drafts/current.bin", b"draft");
    put(
        old,
        "sim/backups/codeplug-before-write-20261201T000000Z.bin",
        b"sim backup",
    );
    put(old, "bench.jsonl", b"{}\n");
}

#[test]
fn paths_under_home() {
    let h = Path::new("/home/someone");
    if cfg!(windows) {
        assert_eq!(base(h), h.join("rf-tui"));
        assert_eq!(old_base(h), h.join("radiofoundry-tui"));
    } else {
        assert_eq!(base(h), h.join(".local/share/rf-tui"));
        assert_eq!(old_base(h), h.join(".local/share/radiofoundry-tui"));
    }
    let d = Path::new("/d");
    assert_eq!(
        radio_backups(d, UID),
        d.join("radios").join(UID).join("backups")
    );
    assert_eq!(unsorted_backups(d), d.join("unsorted").join("backups"));
}

/// The chain's start notices: `main`'s run of `identify` at `home` (a nonexistent port, so nothing is opened).
fn start_notices(home: &Path) -> String {
    let o = isolated::bin_at(home)
        .args(["identify", "--port", "/nonexistent"])
        .output()
        .unwrap();
    String::from_utf8(o.stderr).unwrap()
}

#[test]
fn chain_moves_radiofoundry_dir_and_rewrites_draft() {
    let (t, old, new) = dirs();
    put(&old, "radios/AAAA0000/backups/b.bin", b"backup");
    put(&old, "codeplugs/x.bin", b"codeplug");
    let src = old.join("codeplugs/x.bin");
    put(
        &old,
        "drafts/current.json",
        format!("{{\"source_path\":{:?}}}", src.to_string_lossy()).as_bytes(),
    );
    let mut before = tree(&old);
    let m = migrate(&old_base(t.path()), &new).unwrap();
    assert!(m.moved_dir && !old.exists());
    let draft = String::from_utf8(before.remove("drafts/current.json").unwrap()).unwrap();
    let after = tree(&new);
    let moved = String::from_utf8(after["drafts/current.json"].clone()).unwrap();
    assert!(draft.contains(&*old.to_string_lossy()));
    let v: serde_json::Value = serde_json::from_str(&moved).unwrap();
    assert_eq!(
        v["source_path"].as_str().unwrap(),
        new.join("codeplugs/x.bin").to_string_lossy()
    );
    let mut rest = after;
    rest.remove("drafts/current.json");
    assert_eq!(rest, before, "the rest of the tree is identical");
}

#[test]
fn chain_moves_dm32_dir_when_alone() {
    let (t, old, new) = dirs();
    let dm = dm32_of(&old);
    populate_old(&dm);
    let before = tree(&dm);
    let home = t.path();
    assert_eq!(old_base(home), dm, "the only old dir is chosen");
    let m = migrate(&old_base(home), &new).unwrap();
    assert!(m.moved_dir && !dm.exists());
    assert_eq!(tree(&new), before);
}

#[test]
fn chain_prefers_radiofoundry_when_both() {
    let (t, old, new) = dirs();
    let dm = dm32_of(&old);
    populate_old(&old);
    put(&dm, "bench.jsonl", b"dm32\n");
    let before_dm = tree(&dm);
    let before_old = tree(&old);
    let home = t.path();
    assert_eq!(old_base(home), old);
    assert_eq!(rf_tui::data_dir::other_old(home, &old), Some(dm.clone()));
    assert_eq!(rf_tui::data_dir::other_old(home, &dm), Some(old.clone()));
    let err = start_notices(home);
    assert!(!old.exists());
    assert_eq!(tree(&new), before_old);
    assert_eq!(tree(&dm), before_dm, "dm32-tui is untouched");
    assert!(
        err.contains(&format!(
            "{} (an older data folder) was left as it is",
            dm.display()
        )) && err.contains(&format!("{} is in use", new.display())),
        "{err}"
    );
}

#[test]
fn journal_in_dm32_dir_keeps_it_in_use_beside_radiofoundry() {
    let (t, old, new) = dirs();
    let dm = dm32_of(&old);
    populate_old(&old);
    populate_old(&dm);
    put(&dm, "flash-journal.json", b"{}");
    let (bo, bd) = (tree(&old), tree(&dm));
    let home = t.path();
    assert_eq!(old_base(home), dm);
    let m = migrate(&old_base(home), &new).unwrap();
    assert!(!m.moved_dir && !new.exists());
    assert_eq!(in_use(&old_base(home), &new), dm);
    assert_eq!((tree(&old), tree(&dm)), (bo, bd), "nothing is touched");
}

#[test]
fn new_exists_olds_untouched() {
    let (t, old, new) = dirs();
    let dm = dm32_of(&old);
    populate_old(&old);
    populate_old(&dm);
    put(&new, "bench.jsonl", b"new\n");
    let (bo, bd, bn) = (tree(&old), tree(&dm), tree(&new));
    let err = start_notices(t.path());
    assert_eq!((tree(&old), tree(&dm), tree(&new)), (bo, bd, bn));
    assert!(
        err.contains(&*old.to_string_lossy()) && err.contains(&*dm.to_string_lossy()),
        "{err}"
    );
}

#[test]
fn moves_old_dir() {
    let (_t, old, new) = dirs();
    populate_old(&old);
    let before = tree(&old);
    let m = migrate(&old, &new).unwrap();
    assert!(m.moved_dir);
    assert!(!old.exists(), "the old dir is gone");
    assert_eq!(
        tree(&new),
        before,
        "every file byte-identical at the same relative path"
    );
    assert!(
        m.notices
            .iter()
            .any(|n| n.contains(&*old.to_string_lossy()) && n.contains(&*new.to_string_lossy())),
        "{:?}",
        m.notices
    );
}

#[test]
fn sorts_bundles_by_uid() {
    let (_t, old, new) = dirs();
    let name = "DM32UV_Backup_20261201T000000Z.zip";
    bundle(&old.join("backups").join(name), Some(UID), 1);
    bundle(
        &old.join("backups/DM32UV_Backup_20261202T000000Z.zip"),
        Some(UID2),
        2,
    );
    let bytes = fs::read(old.join("backups").join(name)).unwrap();
    let m = migrate(&old, &new).unwrap();
    let to = radio_backups(&new, UID).join(name);
    assert_eq!(fs::read(&to).unwrap(), bytes);
    assert!(
        radio_backups(&new, UID2)
            .join("DM32UV_Backup_20261202T000000Z.zip")
            .is_file()
    );
    assert!(
        m.sorted.contains(&(old.join("backups").join(name), to)),
        "{:?}",
        m.sorted
    );
    assert!(
        !new.join("backups").exists(),
        "the emptied backups/ is removed"
    );
}

#[test]
fn other_backups_unsorted() {
    let (_t, old, new) = dirs();
    put(
        &old,
        "backups/codeplug-before-write-20261201T000000Z.bin",
        b"codeplug",
    );
    put(
        &old,
        "backups/iddb-before-write-20261201T000000Z.bin",
        b"iddb",
    );
    bundle(&old.join("backups/DM32UV_Backup_nochip.zip"), None, 3);
    let m = migrate(&old, &new).unwrap();
    let u = unsorted_backups(&new);
    assert_eq!(
        fs::read(u.join("codeplug-before-write-20261201T000000Z.bin")).unwrap(),
        b"codeplug"
    );
    assert_eq!(
        fs::read(u.join("iddb-before-write-20261201T000000Z.bin")).unwrap(),
        b"iddb"
    );
    assert!(
        u.join("DM32UV_Backup_nochip.zip").is_file(),
        "a bundle without a chip UID is unsorted"
    );
    assert!(!new.join("radios").exists());
    assert_eq!(m.sorted.len(), 3);
}

#[test]
fn codeplugs_firmware_stay() {
    let (_t, old, new) = dirs();
    populate_old(&old);
    put(
        &old,
        "backups/codeplug-before-write-20261201T000000Z.bin",
        b"codeplug",
    );
    let mut expect = tree(&old);
    let moved = expect
        .remove("backups/codeplug-before-write-20261201T000000Z.bin")
        .unwrap();
    expect.insert(
        "unsorted/backups/codeplug-before-write-20261201T000000Z.bin".into(),
        moved,
    );
    migrate(&old, &new).unwrap();
    assert_eq!(
        tree(&new),
        expect,
        "only backups/ is sorted; sim/ and the rest keep their paths"
    );
}

#[test]
fn new_only_untouched() {
    let (_t, old, new) = dirs();
    populate_old(&new);
    let before = tree(&new);
    let m = migrate(&old, &new).unwrap();
    assert!(
        !m.moved_dir && m.sorted.is_empty() && m.notices.is_empty(),
        "{m:?}"
    );
    assert_eq!(tree(&new), before);
    assert!(!old.exists());
}

/// Ruling R3: a `backups/` left in the new dir (an interrupted sort) is sorted on the next start, whether or not an
/// old dir is there too; everything else stays as it is, and a start after that has nothing to do.
#[test]
fn leftover_backups_sorted_on_every_start() {
    for with_old in [false, true] {
        let (_t, old, new) = dirs();
        populate_old(&new);
        if with_old {
            put(&old, "bench.jsonl", b"old\n");
        }
        let others = tree(&new);
        bundle(&new.join("backups/DM32UV_Backup_1.zip"), Some(UID), 1);
        put(
            &new,
            "backups/codeplug-before-write-20261201T000000Z.bin",
            b"codeplug",
        );
        let m = migrate(&old, &new).unwrap();
        assert!(!m.moved_dir, "{m:?}");
        assert_eq!(m.sorted.len(), 2, "{m:?}");
        assert!(
            radio_backups(&new, UID)
                .join("DM32UV_Backup_1.zip")
                .is_file(),
            "{m:?}"
        );
        assert_eq!(
            fs::read(unsorted_backups(&new).join("codeplug-before-write-20261201T000000Z.bin"))
                .unwrap(),
            b"codeplug"
        );
        assert!(!new.join("backups").exists());
        assert!(
            m.notices
                .iter()
                .any(|n| n.contains("1 filed by radio") && n.contains("1 in unsorted")),
            "{m:?}"
        );
        let mut after = tree(&new);
        after.retain(|k, _| !k.starts_with("radios") && !k.starts_with("unsorted"));
        assert_eq!(after, others, "nothing else moved");
        let again = migrate(&old, &new).unwrap();
        assert!(again.sorted.is_empty(), "{again:?}");
    }
}

/// A leftover `backups/` waits while the dir holds a flash journal (it may name a bundle there by its path).
#[test]
fn leftover_backups_wait_for_the_journal() {
    let (_t, old, new) = dirs();
    bundle(&new.join("backups/DM32UV_Backup_1.zip"), Some(UID), 1);
    put(&new, "flash-journal.json", b"{}");
    let before = tree(&new);
    let m = migrate(&old, &new).unwrap();
    assert!(m.sorted.is_empty(), "{m:?}");
    assert_eq!(tree(&new), before);
    assert!(m.notices.iter().any(|n| n.contains("later start")), "{m:?}");
    fs::remove_file(new.join("flash-journal.json")).unwrap();
    let m = migrate(&old, &new).unwrap();
    assert_eq!(m.sorted.len(), 1, "{m:?}");
}

#[test]
fn both_exist_new_used() {
    let (_t, old, new) = dirs();
    populate_old(&old);
    put(&new, "bench.jsonl", b"new\n");
    let (o, n) = (tree(&old), tree(&new));
    let m = migrate(&old, &new).unwrap();
    assert!(!m.moved_dir && m.sorted.is_empty());
    assert_eq!((tree(&old), tree(&new)), (o, n), "neither is touched");
    assert_eq!(in_use(&old, &new), new);
    assert!(
        m.notices
            .iter()
            .any(|s| s.contains(&*old.to_string_lossy())),
        "{:?}",
        m.notices
    );
}

#[test]
fn journal_blocks_migration() {
    let (_t, old, new) = dirs();
    populate_old(&old);
    put(
        &old,
        "flash-journal.json",
        b"{\"format\":\"dm32-tui-flash-journal/1\"}",
    );
    let before = tree(&old);
    let m = migrate(&old, &new).unwrap();
    assert!(!m.moved_dir && m.sorted.is_empty());
    assert!(!new.exists(), "nothing moved");
    assert_eq!(tree(&old), before);
    assert_eq!(
        in_use(&old, &new),
        old,
        "the old dir stays the data dir while it holds the journal"
    );
    assert!(
        m.notices.iter().any(|s| s.contains("finish")),
        "{:?}",
        m.notices
    );
    // the journal gone: a later start migrates
    fs::remove_file(old.join("flash-journal.json")).unwrap();
    assert_eq!(in_use(&old, &new), old, "still old until it is moved");
    assert!(migrate(&old, &new).unwrap().moved_dir);
    assert_eq!(in_use(&old, &new), new);
}

/// Ruling §8.2 beside a new dir: the old dir's journal wins, nothing is touched, and a notice says so.
#[test]
fn both_exist_journal_old_used() {
    let (_t, old, new) = dirs();
    populate_old(&old);
    put(&old, "flash-journal.json", b"{}");
    put(&new, "bench.jsonl", b"new\n");
    let (o, n) = (tree(&old), tree(&new));
    let m = migrate(&old, &new).unwrap();
    assert!(!m.moved_dir && m.sorted.is_empty());
    assert_eq!((tree(&old), tree(&new)), (o, n), "neither is touched");
    assert_eq!(in_use(&old, &new), old, "the journal wins");
    assert!(
        m.notices
            .iter()
            .any(|s| s.contains("finish") && s.contains(&*old.to_string_lossy())),
        "{:?}",
        m.notices
    );
}

/// The sim's journal blocks the move the same way.
#[test]
fn sim_journal_blocks_migration() {
    let (_t, old, new) = dirs();
    populate_old(&old);
    put(&old, "sim/flash-journal.json", b"{}");
    let before = tree(&old);
    let m = migrate(&old, &new).unwrap();
    assert!(!m.moved_dir && !new.exists());
    assert_eq!(tree(&old), before);
    assert_eq!(in_use(&old, &new), old);
    assert!(
        m.notices.iter().any(|s| s.contains("finish")),
        "{:?}",
        m.notices
    );
}

/// Another start holding the lock: this one moves nothing, uses the old dir, and leaves the lock alone.
#[test]
fn lock_held_skips_migration() {
    let (_t, old, new) = dirs();
    populate_old(&old);
    let before = tree(&old);
    let lock = old.with_file_name("rf-tui.migrating.lock");
    fs::write(&lock, b"").unwrap();
    let m = migrate(&old, &new).unwrap();
    assert!(!m.moved_dir && !new.exists());
    assert_eq!(tree(&old), before);
    assert_eq!(in_use(&old, &new), old);
    assert!(lock.exists(), "another's lock is not removed");
    assert!(
        m.notices.iter().any(|s| s.contains("lock")),
        "{:?}",
        m.notices
    );
}

/// A 0600 backup is still 0600 after the cross-filesystem copy.
#[cfg(unix)]
#[test]
fn cross_device_keeps_private_modes() {
    use std::os::unix::fs::PermissionsExt;
    let (_t, old, new) = dirs();
    put(
        &old,
        "backups/codeplug-before-write-20261201T000000Z.bin",
        b"private",
    );
    let p = old.join("backups/codeplug-before-write-20261201T000000Z.bin");
    fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
    let ops = MigrateOps {
        rename: cross_device,
        ..MigrateOps::real()
    };
    migrate_with(&old, &new, &ops).unwrap();
    let to = unsorted_backups(&new).join("codeplug-before-write-20261201T000000Z.bin");
    assert_eq!(
        fs::metadata(&to).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn draft_source_path_rewritten() {
    let (_t, old, new) = dirs();
    let inside = old.join("codeplugs/radio-20261201T000000Z-from-radio.bin");
    let meta = |p: &Path| {
        serde_json::to_vec_pretty(&serde_json::json!({
            "at": "20261201T000000Z",
            "source_kind": "radio",
            "source_path": p.to_string_lossy(),
            "source_sha256": "00",
            "source_at": "20261201T000000Z",
            "keys_restorable": true,
        }))
        .unwrap()
    };
    put(&old, "drafts/current.json", &meta(&inside));
    let outside = PathBuf::from("/elsewhere/my.bin");
    put(&old, "sim/drafts/current.json", &meta(&outside));
    migrate(&old, &new).unwrap();
    let read = |rel: &str| -> serde_json::Value {
        serde_json::from_slice(&fs::read(new.join(rel)).unwrap()).unwrap()
    };
    let d = read("drafts/current.json");
    assert_eq!(
        d["source_path"].as_str().unwrap(),
        new.join("codeplugs/radio-20261201T000000Z-from-radio.bin")
            .to_string_lossy()
    );
    assert_eq!(d["source_sha256"], "00", "the rest of the draft is kept");
    assert_eq!(d["keys_restorable"], true);
    assert_eq!(
        read("sim/drafts/current.json")["source_path"]
            .as_str()
            .unwrap(),
        "/elsewhere/my.bin"
    );
}

#[test]
fn idempotent() {
    let (_t, old, new) = dirs();
    populate_old(&old);
    bundle(&old.join("backups/DM32UV_Backup_1.zip"), Some(UID), 1);
    put(
        &old,
        "backups/codeplug-before-write-20261201T000000Z.bin",
        b"codeplug",
    );
    migrate(&old, &new).unwrap();
    let after = tree(&new);
    let m = migrate(&old, &new).unwrap();
    assert!(
        !m.moved_dir && m.sorted.is_empty() && m.notices.is_empty(),
        "{m:?}"
    );
    assert_eq!(tree(&new), after);
}

fn cross_device(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::CrossesDevices))
}

#[test]
fn cross_device_copies_verifies_and_removes() {
    let (_t, old, new) = dirs();
    populate_old(&old);
    bundle(&old.join("backups/DM32UV_Backup_1.zip"), Some(UID), 1);
    let ops = MigrateOps {
        rename: cross_device,
        ..MigrateOps::real()
    };
    let m = migrate_with(&old, &new, &ops).unwrap();
    assert!(m.moved_dir);
    assert!(!old.exists());
    assert!(
        radio_backups(&new, UID)
            .join("DM32UV_Backup_1.zip")
            .is_file()
    );
    assert_eq!(
        fs::read(new.join("firmware/v1.2.3/firmware.bin")).unwrap(),
        b"firmware"
    );
}

#[test]
fn interrupted_copy_leaves_old() {
    let (_t, old, new) = dirs();
    populate_old(&old);
    bundle(&old.join("backups/DM32UV_Backup_1.zip"), Some(UID), 1);
    let before = tree(&old);
    fn copy_fails_on_firmware(from: &Path, to: &Path) -> io::Result<u64> {
        if from.file_name().is_some_and(|n| n == "firmware.bin") {
            return Err(io::Error::other("disk full"));
        }
        fs::copy(from, to)
    }
    let ops = MigrateOps {
        rename: cross_device,
        copy_file: copy_fails_on_firmware,
    };
    let e = migrate_with(&old, &new, &ops).unwrap_err();
    assert!(e.contains("disk full"), "{e}");
    assert_eq!(tree(&old), before, "the old dir is complete");
    assert!(!new.exists(), "the new dir is not used");
    let share = old.parent().unwrap();
    let left: Vec<_> = fs::read_dir(share)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(
        left,
        vec![old.file_name().unwrap().to_owned()],
        "no partial copy is left behind"
    );
    assert_eq!(
        in_use(&old, &new),
        old,
        "the old dir stays the data dir: no fresh new dir beside it"
    );
    // a later run retries
    let m = migrate_with(
        &old,
        &new,
        &MigrateOps {
            rename: cross_device,
            ..MigrateOps::real()
        },
    )
    .unwrap();
    assert!(m.moved_dir && !old.exists());
}

#[test]
fn copy_that_reads_back_wrong_leaves_old() {
    let (_t, old, new) = dirs();
    populate_old(&old);
    let before = tree(&old);
    fn copy_corrupts(from: &Path, to: &Path) -> io::Result<u64> {
        let mut b = fs::read(from)?;
        if from.file_name().is_some_and(|n| n == "custom.bin") {
            b[0] ^= 0xFF;
        }
        fs::write(to, &b)?;
        Ok(b.len() as u64)
    }
    let ops = MigrateOps {
        rename: cross_device,
        copy_file: copy_corrupts,
    };
    let e = migrate_with(&old, &new, &ops).unwrap_err();
    assert!(e.contains("custom.bin"), "{e}");
    assert_eq!(tree(&old), before);
    assert!(!new.exists());
}

#[test]
fn unreadable_bundle_goes_unsorted() {
    let (_t, old, new) = dirs();
    put(
        &old,
        "backups/DM32UV_Backup_corrupt.zip",
        b"PK\x03\x04 not really a zip",
    );
    // a valid, empty zip (only the end-of-central-directory record): no backup.json
    let mut empty = b"PK\x05\x06".to_vec();
    empty.extend([0u8; 18]);
    put(&old, "backups/DM32UV_Backup_nojson.zip", &empty);
    bundle(&old.join("backups/DM32UV_Backup_good.zip"), Some(UID), 1);
    let m = migrate(&old, &new).unwrap();
    let u = unsorted_backups(&new);
    assert_eq!(
        fs::read(u.join("DM32UV_Backup_corrupt.zip")).unwrap(),
        b"PK\x03\x04 not really a zip"
    );
    assert!(u.join("DM32UV_Backup_nojson.zip").is_file());
    assert!(
        radio_backups(&new, UID)
            .join("DM32UV_Backup_good.zip")
            .is_file(),
        "migration did not stop"
    );
    assert_eq!(m.sorted.len(), 3);
}

/// A bundle whose UID is not a chip UID's shape is never used as a folder name.
#[test]
fn odd_uid_goes_unsorted() {
    let (_t, old, new) = dirs();
    bundle(
        &old.join("backups/DM32UV_Backup_odd.zip"),
        Some("../../escape"),
        1,
    );
    migrate(&old, &new).unwrap();
    assert!(
        unsorted_backups(&new)
            .join("DM32UV_Backup_odd.zip")
            .is_file()
    );
    assert!(!new.join("radios").exists());
}

#[test]
fn collision_never_overwrites() {
    let (_t, old, new) = dirs();
    // two names that land on the same target: a dir `backups/x.bin` cannot exist next to a file `backups/x.bin`, so
    // the collision is a file already in unsorted/backups of the old dir (an earlier partial layout)
    put(
        &old,
        "unsorted/backups/codeplug-before-write-20261201T000000Z.bin",
        b"already there",
    );
    put(
        &old,
        "unsorted/backups/codeplug-before-write-20261201T000000Z-2.bin",
        b"also there",
    );
    put(
        &old,
        "backups/codeplug-before-write-20261201T000000Z.bin",
        b"incoming",
    );
    let m = migrate(&old, &new).unwrap();
    let u = unsorted_backups(&new);
    assert_eq!(
        fs::read(u.join("codeplug-before-write-20261201T000000Z.bin")).unwrap(),
        b"already there"
    );
    assert_eq!(
        fs::read(u.join("codeplug-before-write-20261201T000000Z-2.bin")).unwrap(),
        b"also there"
    );
    let to = u.join("codeplug-before-write-20261201T000000Z-3.bin");
    assert_eq!(fs::read(&to).unwrap(), b"incoming");
    assert_eq!(
        m.sorted,
        vec![(
            old.join("backups/codeplug-before-write-20261201T000000Z.bin"),
            to
        )]
    );
}

/// `main` migrates before the command runs, and says so on stderr. The guard: with `HOME` (and `LOCALAPPDATA`) at a temp
/// dir holding an old-layout dir, only that temp dir changes: every path the notice names is inside it. The port does
/// not exist, so nothing is opened.
#[test]
fn binary_migrates_at_start() {
    let (t, old, new) = dirs();
    populate_old(&old);
    let before = tree(&old);
    let o = isolated::bin_at(t.path())
        .args(["identify", "--port", "/nonexistent"])
        .output()
        .unwrap();
    let err = String::from_utf8(o.stderr).unwrap();
    assert!(err.contains("moved the data dir"), "{err}");
    assert!(!old.exists());
    assert_eq!(tree(&new), before);
    let home = t.path().to_string_lossy();
    assert_eq!(
        err.matches(".local/share").count(),
        err.matches(&format!("{home}/.local/share")).count(),
        "a path outside the temp HOME: {err}"
    );
}

/// A migration that fails does not stop the tool: the command still runs, the old dir is whole, no new dir appears.
#[cfg(unix)]
#[test]
fn binary_failed_migration_goes_on() {
    use std::os::unix::fs::PermissionsExt;
    // Root ignores a read-only dir, so the migration would succeed: nothing to test.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!(
            "skipping binary_failed_migration_goes_on: running as root, 0o555 does not stop it"
        );
        return;
    }
    /// Restores the dir's permissions on drop, panic or not, so the temp dir can be cleaned up.
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
    }
    let (t, old, new) = dirs();
    populate_old(&old);
    let before = tree(&old);
    let share = old.parent().unwrap().to_path_buf();
    let _restore = Restore(share.clone());
    fs::set_permissions(&share, fs::Permissions::from_mode(0o555)).unwrap();
    let o = isolated::bin_at(t.path())
        .args(["identify", "--port", "/nonexistent"])
        .output()
        .unwrap();
    fs::set_permissions(&share, fs::Permissions::from_mode(0o755)).unwrap();
    let err = String::from_utf8(o.stderr).unwrap();
    assert!(err.contains("nothing was moved"), "{err}");
    assert_eq!(o.status.code(), Some(3), "the command ran: {err}");
    assert!(err.contains("no such port"), "{err}");
    assert_eq!(tree(&old), before);
    assert!(!new.exists());
}

/// Every test that runs the binary goes through tests/common/bin.rs, which points `HOME` and `LOCALAPPDATA` at a
/// temp dir: no test file names the binary itself.
#[test]
fn binary_spawns_go_through_the_isolated_helper() {
    let needles = [
        concat!("CARGO_BIN_", "EXE"),
        concat!("assert_", "cmd"),
        concat!("cargo_", "bin("),
    ];
    fn walk(d: &Path, out: &mut Vec<PathBuf>) {
        for e in fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut files = Vec::new();
    walk(&tests, &mut files);
    assert!(files.len() > 20, "{files:?}");
    let helper = tests.join("common").join("bin.rs");
    for f in files.iter().filter(|f| **f != helper) {
        let text = fs::read_to_string(f).unwrap();
        for n in needles {
            assert!(
                !text.contains(n),
                "{} runs the binary without tests/common/bin.rs ({n})",
                f.display()
            );
        }
    }
    let h = fs::read_to_string(&helper).unwrap();
    assert!(h.contains(".env(\"HOME\"") && h.contains(".env(\"LOCALAPPDATA\""));
}
