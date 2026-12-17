//! The daily job's epoch walk ([`known_good::update`]) against a fake upstream history: no git, no network, no data
//! dir. Commit shapes follow real upstream commits where a test says so.

use std::cell::Cell;

use known_good::{Area, Commit, FlashMap, Held, List, parse, update_at, waiver_author_ok};

/// The DM-32's flash map at 7cdaf075 (`boards/dm32/board.c`).
const MAP: FlashMap = FlashMap {
    settings_addr: 0x711000,
    settings_size: 0x008000,
    journal_addr: 0x719000,
    openfw_flash: 0x720000,
    openfw_end: 0xF00000,
    native_addr: 0xF00000,
};

const NOW: &str = "2026-12-18T06:00:00Z";

/// Commit `n`'s 40-hex sha; its first 8 are `c0de00nn`.
fn sha(n: u32) -> String {
    format!("c0de{n:04x}") + &"0123456789abcdef0123456789abcdef"[..32]
}

fn git8(n: u32) -> String {
    sha(n)[..8].to_string()
}

fn commit(n: u32, changed: &[&str]) -> Commit {
    Commit {
        sha: sha(n),
        changed: changed.iter().map(|s| s.to_string()).collect(),
        debuglink_sections: vec![],
        functions: vec![],
        flash_map: MAP,
    }
}

/// `n + 1` commits 0..=n that touch only README.md (commit 0 is the baseline the walk starts after).
fn clean(n: u32) -> Vec<Commit> {
    (0..=n).map(|i| commit(i, &["README.md"])).collect()
}

fn epoch(
    area: &str,
    id: &str,
    from: u32,
    gits: &[u32],
    held_at: Option<u32>,
    closed_by: Option<u32>,
) -> String {
    let gits: Vec<String> = gits.iter().map(|g| format!("\"{}\"", git8(*g))).collect();
    format!(
        "[[epoch]]\narea = \"{area}\"\nid = \"{id}\"\nfrom = \"{}\"\ngits = [{}]\nheld_at = \"{}\"\nclosed_by = \"{}\"\n",
        sha(from),
        gits.join(", "),
        held_at.map(sha).unwrap_or_default(),
        closed_by.map(sha).unwrap_or_default(),
    )
}

fn waiver(area: &str, n: u32) -> String {
    format!(
        "[[waiver]]\narea = \"{area}\"\ncommit = \"{}\"\nby = \"nrf-asdf\"\nnote = \"no format change\"\n",
        sha(n)
    )
}

fn list(parts: &[String]) -> List {
    let text = format!(
        "format = 1\nupdated = \"2026-12-17T00:00:00Z\"\nupstream_head = \"{}\"\n{}",
        sha(0),
        parts.concat()
    );
    parse(&text).unwrap()
}

/// The three areas' open epochs, all from commit 0.
fn three() -> Vec<String> {
    vec![
        epoch("codeplug", "codeplug-1", 0, &[0], None, None),
        epoch("iddb", "iddb-1", 0, &[0], None, None),
        epoch("live", "live-1", 0, &[0], None, None),
    ]
}

fn ok(_: &str) -> bool {
    true
}

fn any_waiver(_: &known_good::Waiver) -> bool {
    true
}

fn get<'a>(l: &'a List, id: &str) -> &'a known_good::Epoch {
    l.epochs.iter().find(|e| e.id == id).unwrap()
}

fn gits(ns: &[u32]) -> Vec<String> {
    ns.iter().map(|n| git8(*n)).collect()
}

fn held_for(held: &[Held], area: Area) -> Option<&Held> {
    held.iter().find(|h| h.area == area)
}

#[test]
fn path_hit_holds() {
    let l = list(&three());
    let mut h = clean(3);
    // 3059a85df's shape: one file under core/codeplug/
    h[2] = commit(2, &["core/codeplug/codeplug_tag.c"]);
    let (out, held) = update_at(&l, &h, &ok, &any_waiver, NOW);
    let e = get(&out, "codeplug-1");
    assert_eq!(
        e.gits,
        gits(&[0, 1]),
        "admitted up to the hit, and nothing after it"
    );
    assert_eq!(e.held_at, sha(2));
    let hc = held_for(&held, Area::Codeplug).expect("a Held for codeplug");
    assert_eq!(hc.sha, sha(2));
    assert!(
        hc.reasons
            .iter()
            .any(|r| r.contains("core/codeplug/codeplug_tag.c")),
        "{:?}",
        hc.reasons
    );
    // the other areas don't watch it
    assert_eq!(get(&out, "iddb-1").gits, gits(&[0, 1, 2, 3]));
    assert_eq!(get(&out, "live-1").gits, gits(&[0, 1, 2, 3]));
    assert_eq!(held.len(), 1, "{held:?}");
    // the walk's bookkeeping
    assert_eq!(out.upstream_head, sha(3));
    assert_eq!(out.updated, NOW);
    assert!(known_good::parse(&known_good::to_toml(&out)).is_ok());
    // each watched path of the codeplug area holds it
    for p in [
        "site/static/js/codeplug/model.js",
        "docs/spec/codeplug-settings.md",
        "docs/spec/cps-protocol.md",
        "docs/spec/cps-fast.md",
        "core/cps/cps_port.c",
    ] {
        let mut h = clean(2);
        h[1] = commit(1, &[p]);
        let (out, _) = update_at(&l, &h, &ok, &any_waiver, NOW);
        assert_eq!(get(&out, "codeplug-1").held_at, sha(1), "{p}");
    }
}

#[test]
fn flash_map_value_change_holds_but_other_board_c_edit_does_not() {
    let l = list(&three());
    let mut h = clean(2);
    // 2241d78d4's shape (the DM-36 bring-up): board.c and its neighbours edited, the DM-32's flash map values kept
    h[1] = commit(
        1,
        &[
            "README.md",
            "boards/dm32/audio_route.h",
            "boards/dm32/board.c",
            "boards/dm32/board_keys.h",
            "boards/dm32/radio_dm32.c",
            "boards/dm36/board.c",
            "core/radio/radio_sm.c",
            "docs/spec/hardware-dm32.md",
            "docs/spec/radio-features.md",
            "drivers/rf/fd6818/fd6818.c",
        ],
    );
    // a board.c edit that moves openfw_end
    h[2] = commit(2, &["boards/dm32/board.c"]);
    h[2].flash_map.openfw_end = 0xE00000;
    let (out, held) = update_at(&l, &h, &ok, &any_waiver, NOW);
    for id in ["codeplug-1", "iddb-1"] {
        let e = get(&out, id);
        assert_eq!(
            e.gits,
            gits(&[0, 1]),
            "{id}: the 2241d78d4 shape is admitted"
        );
        assert_eq!(e.held_at, sha(2), "{id}: the value change holds");
    }
    let r = &held_for(&held, Area::Iddb).unwrap().reasons;
    assert!(r.iter().any(|r| r.contains("openfw_end")), "{r:?}");
    // live doesn't watch the flash map
    assert_eq!(get(&out, "live-1").gits, gits(&[0, 1, 2]));
    // every field is watched
    for f in 0..6 {
        let mut h = clean(1);
        let m = &mut h[1].flash_map;
        *[
            &mut m.settings_addr,
            &mut m.settings_size,
            &mut m.journal_addr,
            &mut m.openfw_flash,
            &mut m.openfw_end,
            &mut m.native_addr,
        ][f] += 0x1000;
        let (out, _) = update_at(&l, &h, &ok, &any_waiver, NOW);
        assert_eq!(get(&out, "codeplug-1").held_at, sha(1), "field {f}");
    }
}

/// `board.c` unreadable or unparseable at a commit (its flash map all zero): that commit holds codeplug and iddb. Once
/// a waiver releases it, the next commit, whose map reads again, holds too: against the zero map every field changed.
#[test]
fn unreadable_flash_map_holds_and_so_does_the_next_readable_one() {
    let l = list(&three());
    let mut h = clean(2);
    h[1].flash_map = FlashMap::default();
    let no_waiver = |_: &known_good::Waiver| false;
    let (out, held) = update_at(&l, &h, &ok, &no_waiver, NOW);
    for (id, area) in [("codeplug-1", Area::Codeplug), ("iddb-1", Area::Iddb)] {
        assert_eq!(get(&out, id).held_at, sha(1), "{id}");
        assert_eq!(get(&out, id).gits, gits(&[0]), "{id}");
        let r = &held_for(&held, area).unwrap().reasons;
        assert!(r.iter().any(|r| r.contains("not readable")), "{id}: {r:?}");
    }
    assert_eq!(get(&out, "live-1").gits, gits(&[0, 1, 2]));
    // a waiver for commit 1 only: 1 is admitted, 2 (readable again) reads as every field changed and holds
    let l = list(&[three(), vec![waiver("codeplug", 1), waiver("iddb", 1)]].concat());
    let (out, held) = update_at(&l, &h, &ok, &any_waiver, NOW);
    for (id, area) in [("codeplug-1", Area::Codeplug), ("iddb-1", Area::Iddb)] {
        assert_eq!(get(&out, id).gits, gits(&[0, 1]), "{id}");
        assert_eq!(get(&out, id).held_at, sha(2), "{id}");
        let r = &held_for(&held, area).unwrap().reasons;
        assert_eq!(
            r.iter().filter(|r| r.starts_with("flash map ")).count(),
            6,
            "{id}: {r:?}"
        );
    }
}

#[test]
fn debuglink_other_section_no_hit() {
    let l = list(&three());
    let mut h = clean(2);
    // b765ee032's shape: a RADIO op added (debuglink.md 3.8 and its handler), nothing in STORAGE or IDDB
    h[1] = commit(
        1,
        &[
            "core/debuglink/debuglink.h",
            "core/debuglink/debuglink_view_radio.c",
            "core/debuglink/dl_dmrip.c",
            "core/dmr/call/dmr_call.c",
            "core/dmr/call/dmr_call.h",
            "core/radio/radio_sm.c",
            "docs/spec/debuglink.md",
            "docs/spec/dmr-voice.md",
            "docs/user/09-dmr.md",
            "tests/hil/test_dmr_call_features.py",
            "tests/host/dlDmripTest.c",
            "tests/host/radioCoreTest.c",
            "tools/rfoundry_debug.py",
        ],
    );
    h[1].debuglink_sections = vec!["3.8 RADIO".into()];
    h[1].functions =
        vec!["core/debuglink/debuglink_view_radio.c:debuglink_radio_feature_op".into()];
    // a STORAGE edit, renumbered: the section is matched by name
    h[2] = commit(2, &["docs/spec/debuglink.md"]);
    h[2].debuglink_sections = vec!["3.14 STORAGE".into()];
    let (out, held) = update_at(&l, &h, &ok, &any_waiver, NOW);
    // not iddb's (nor codeplug's) section
    assert_eq!(get(&out, "codeplug-1").gits, gits(&[0, 1, 2]));
    let e = get(&out, "iddb-1");
    assert_eq!(e.gits, gits(&[0, 1]));
    assert_eq!(e.held_at, sha(2));
    assert!(
        held_for(&held, Area::Iddb)
            .unwrap()
            .reasons
            .iter()
            .any(|r| r.contains("STORAGE"))
    );
    // live sends RADIO: the same commit holds it
    let e = get(&out, "live-1");
    assert_eq!(e.gits, gits(&[0]));
    assert_eq!(e.held_at, sha(1));
    let r = &held_for(&held, Area::Live).unwrap().reasons;
    assert!(r.iter().any(|r| r.contains("RADIO")), "{r:?}");
    assert!(
        r.iter().any(|r| r.contains("debuglink_radio_feature_op")),
        "{r:?}"
    );
}

#[test]
fn waiver_admits_and_walk_continues() {
    // held at 1 on an earlier run; the maintainer's waiver for 1 has landed since
    let l = list(&[
        epoch("codeplug", "codeplug-1", 0, &[0], Some(1), None),
        waiver("codeplug", 1),
    ]);
    let mut h = clean(4);
    h[1] = commit(1, &["core/codeplug/codeplug_tag.c"]);
    h[3] = commit(3, &["core/codeplug/codeplug.c"]);
    let (out, held) = update_at(&l, &h, &ok, &any_waiver, NOW);
    let e = get(&out, "codeplug-1");
    assert_eq!(
        e.gits,
        gits(&[0, 1, 2]),
        "the waived commit and the ones after it, up to the next hit"
    );
    assert_eq!(e.held_at, sha(3));
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].sha, sha(3));
    // a waiver names one area: a codeplug waiver doesn't clear an iddb hit on the same commit
    let l = list(&[
        epoch("iddb", "iddb-1", 0, &[0], None, None),
        waiver("codeplug", 1),
    ]);
    let mut h = clean(1);
    h[1] = commit(1, &["core/iddb/iddb.c"]);
    let (out, _) = update_at(&l, &h, &ok, &any_waiver, NOW);
    assert_eq!(get(&out, "iddb-1").held_at, sha(1));
}

#[test]
fn waiver_wrong_author_ignored() {
    let maintainer = "364610958+nrf-asdf@users.noreply.github.com";
    let job = "41898282+github-actions[bot]@users.noreply.github.com";
    let other = "someone@example.com";
    // `git log --format=%ae -G...` output, newest first: the oldest line is the commit that added the waiver
    for (log, admitted) in [
        (format!("{maintainer}\n"), true),
        (format!("{job}\n{maintainer}\n"), true), // the job rewrote the file later: the maintainer still added it
        (format!("{job}\n"), false),
        (format!("{other}\n"), false),
        (format!("{maintainer}\n{other}\n"), false), // someone else added it, the maintainer touched it after
        (String::new(), false),
    ] {
        let l = list(&[
            epoch("codeplug", "codeplug-1", 0, &[0], Some(1), None),
            waiver("codeplug", 1),
        ]);
        let mut h = clean(2);
        h[1] = commit(1, &["core/codeplug/codeplug_tag.c"]);
        let by_log = |_: &known_good::Waiver| waiver_author_ok(&log);
        let (out, held) = update_at(&l, &h, &ok, &by_log, NOW);
        let e = get(&out, "codeplug-1");
        if admitted {
            assert_eq!(e.gits, gits(&[0, 1, 2]), "{log:?}");
            assert_eq!(e.held_at, "");
            assert!(held.is_empty());
        } else {
            assert_eq!(e.gits, gits(&[0]), "{log:?}: the epoch stays held");
            assert_eq!(e.held_at, sha(1));
            assert_eq!(held.len(), 1, "{log:?}");
        }
    }
}

#[test]
fn behaviour_failure_bisects_to_first_bad() {
    let l = list(&three());
    let h = clean(8);
    let calls = Cell::new(0);
    // upstream's editor gives different goldens from commit 5 on
    let first_bad = sha(5);
    let behaviour = |s: &str| {
        calls.set(calls.get() + 1);
        s < first_bad.as_str()
    };
    let (out, held) = update_at(&l, &h, &behaviour, &any_waiver, NOW);
    let e = get(&out, "codeplug-1");
    assert_eq!(e.gits, gits(&[0, 1, 2, 3, 4]));
    assert_eq!(e.held_at, sha(5));
    let hc = held_for(&held, Area::Codeplug).unwrap();
    assert_eq!(hc.sha, sha(5));
    assert_eq!(hc.reasons, ["behaviour"]);
    // once at the run's end, then a bisect of 8: at most 1 + 3
    assert!(calls.get() <= 4, "{} checks", calls.get());
    // codeplug only
    assert_eq!(get(&out, "iddb-1").gits, gits(&[0, 1, 2, 3, 4, 5, 6, 7, 8]));
    assert_eq!(get(&out, "live-1").gits, gits(&[0, 1, 2, 3, 4, 5, 6, 7, 8]));
    // a passing run is checked once, at its last commit
    let seen = std::cell::RefCell::new(vec![]);
    let record = |s: &str| {
        seen.borrow_mut().push(s.to_string());
        true
    };
    let (out, held) = update_at(&l, &h, &record, &any_waiver, NOW);
    assert_eq!(*seen.borrow(), [sha(8)]);
    assert!(held.is_empty());
    assert_eq!(get(&out, "codeplug-1").gits.len(), 9);
    // the committed goldens are the newest codeplug epoch's: an older epoch's commits are never checked against them
    let two = list(&[
        epoch("codeplug", "codeplug-0", 0, &[0], None, None),
        epoch("codeplug", "codeplug-1", 4, &[4], None, None),
    ]);
    let seen = std::cell::RefCell::new(vec![]);
    let record = |s: &str| {
        seen.borrow_mut().push(s.to_string());
        true
    };
    let (out, _) = update_at(&two, &h, &record, &any_waiver, NOW);
    assert_eq!(*seen.borrow(), [sha(8)], "only codeplug-1's run");
    assert_eq!(get(&out, "codeplug-0").gits, gits(&[0, 1, 2, 3]));
    // the next run: a behaviour hold with no waiver stays held, and isn't re-checked
    let mut l2 = l.clone();
    l2.epochs[0].gits = gits(&[0, 1, 2, 3, 4]);
    l2.epochs[0].held_at = sha(5);
    let calls = Cell::new(0);
    let count = |_: &str| {
        calls.set(calls.get() + 1);
        true
    };
    let (out, held) = update_at(&l2, &h, &count, &any_waiver, NOW);
    assert_eq!(get(&out, "codeplug-1").held_at, sha(5));
    assert_eq!(get(&out, "codeplug-1").gits.len(), 5);
    assert_eq!(
        held_for(&held, Area::Codeplug).unwrap().reasons,
        ["behaviour"]
    );
    assert_eq!(calls.get(), 0);
}

#[test]
fn areas_independent() {
    let l = list(&three());
    let mut h = clean(2);
    // an ID database change: iddb.js is the iddb area's, not codeplug's
    h[1] = commit(
        1,
        &[
            "site/static/js/codeplug/iddb.js",
            "docs/spec/iddb-compact.md",
        ],
    );
    let (out, held) = update_at(&l, &h, &ok, &any_waiver, NOW);
    assert_eq!(get(&out, "iddb-1").held_at, sha(1));
    assert_eq!(get(&out, "iddb-1").gits, gits(&[0]));
    assert_eq!(get(&out, "codeplug-1").held_at, "");
    assert_eq!(get(&out, "codeplug-1").gits, gits(&[0, 1, 2]));
    assert_eq!(get(&out, "live-1").gits, gits(&[0, 1, 2]));
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].area, Area::Iddb);
    // and a TX fence change holds live alone
    let mut h = clean(1);
    h[1] = commit(1, &["core/radio/tx_limit.c"]);
    let (out, _) = update_at(&l, &h, &ok, &any_waiver, NOW);
    assert_eq!(get(&out, "live-1").held_at, sha(1));
    assert_eq!(get(&out, "codeplug-1").held_at, "");
    assert_eq!(get(&out, "iddb-1").held_at, "");
}

#[test]
fn epoch_range_ends_at_next_from() {
    let l = list(&[
        epoch("codeplug", "codeplug-0", 0, &[0], None, None),
        epoch("codeplug", "codeplug-1", 3, &[3], None, None),
    ]);
    let h = clean(5);
    let (out, _) = update_at(&l, &h, &ok, &any_waiver, NOW);
    assert_eq!(
        get(&out, "codeplug-0").gits,
        gits(&[0, 1, 2]),
        "up to codeplug-1's from, not past it"
    );
    assert_eq!(get(&out, "codeplug-1").gits, gits(&[3, 4, 5]));
    // a hit after the next from holds only the later epoch
    let mut h = clean(5);
    h[4] = commit(4, &["core/codeplug/codeplug.c"]);
    let (out, held) = update_at(&l, &h, &ok, &any_waiver, NOW);
    assert_eq!(get(&out, "codeplug-0").held_at, "");
    assert_eq!(get(&out, "codeplug-1").held_at, sha(4));
    assert_eq!(held.len(), 1);
    // an epoch whose next from is older than the history gets nothing
    let l = list(&[
        epoch("codeplug", "codeplug-0", 90, &[90], None, None),
        epoch("codeplug", "codeplug-1", 91, &[91], None, None),
    ]);
    let (out, _) = update_at(&l, &clean(2), &ok, &any_waiver, NOW);
    assert_eq!(get(&out, "codeplug-0").gits, gits(&[90]));
    assert_eq!(get(&out, "codeplug-1").gits, gits(&[91, 1, 2]));
}

#[test]
fn epochs_ordered_by_id_not_file_order() {
    // codeplug-2 above codeplug-1 in the file, both froms older than the history (the usual case after a first run):
    // codeplug-2 is still the newest, takes the new commits and is the one behaviour-checked
    let l = list(&[
        epoch("codeplug", "codeplug-2", 91, &[91], None, None),
        epoch("codeplug", "codeplug-1", 90, &[90], None, None),
    ]);
    let seen = std::cell::RefCell::new(vec![]);
    let record = |s: &str| {
        seen.borrow_mut().push(s.to_string());
        true
    };
    let (out, _) = update_at(&l, &clean(2), &record, &any_waiver, NOW);
    assert_eq!(get(&out, "codeplug-1").gits, gits(&[90]));
    assert_eq!(get(&out, "codeplug-2").gits, gits(&[91, 1, 2]));
    assert_eq!(*seen.borrow(), [sha(2)]);
    // froms inside the history, listed backwards
    let l = list(&[
        epoch("codeplug", "codeplug-10", 3, &[3], None, None),
        epoch("codeplug", "codeplug-9", 0, &[0], None, None),
    ]);
    let (out, _) = update_at(&l, &clean(5), &ok, &any_waiver, NOW);
    assert_eq!(
        get(&out, "codeplug-9").gits,
        gits(&[0, 1, 2]),
        "9 < 10 numerically"
    );
    assert_eq!(get(&out, "codeplug-10").gits, gits(&[3, 4, 5]));
}

#[test]
fn closed_epoch_untouched() {
    let l = list(&[
        epoch("codeplug", "codeplug-0", 0, &[0], Some(1), Some(1)),
        epoch("iddb", "iddb-1", 0, &[0], None, None),
        waiver("codeplug", 1),
    ]);
    let mut h = clean(3);
    h[1] = commit(1, &["core/codeplug/codeplug.c"]);
    let behaviour = |_: &str| -> bool { panic!("a closed epoch is never checked") };
    let (out, held) = update_at(&l, &h, &behaviour, &any_waiver, NOW);
    assert_eq!(get(&out, "codeplug-0"), get(&l, "codeplug-0"));
    assert!(held_for(&held, Area::Codeplug).is_none());
    assert_eq!(get(&out, "iddb-1").gits, gits(&[0, 1, 2, 3]));
    assert_eq!(out.waivers, l.waivers, "the job never writes a waiver");
}

#[test]
fn waiver_releases_behaviour_hold() {
    // held at 5 by the behaviour check on an earlier run; the maintainer's waiver for 5 has landed since
    let mut parts = three();
    parts[0] = epoch("codeplug", "codeplug-1", 0, &[0, 1, 2, 3, 4], Some(5), None);
    parts.push(waiver("codeplug", 5));
    let l = list(&parts);
    let h = clean(8);
    let seen = std::cell::RefCell::new(vec![]);
    let record = |s: &str| {
        seen.borrow_mut().push(s.to_string());
        true
    };
    let (out, held) = update_at(&l, &h, &record, &any_waiver, NOW);
    let e = get(&out, "codeplug-1");
    assert_eq!(
        e.gits,
        gits(&[0, 1, 2, 3, 4, 5, 6, 7, 8]),
        "released, and the walk continues"
    );
    assert_eq!(e.held_at, "");
    assert!(held.is_empty());
    assert_eq!(
        *seen.borrow(),
        [sha(8)],
        "the run is checked again at its end"
    );
    // the waiver covers its own commit only: a later commit that fails the check holds again (here everything from 5
    // on differs from the committed goldens, so the first after the waived one)
    let first_bad = sha(5);
    let fails_from_5 = |s: &str| s < first_bad.as_str();
    let (out, held) = update_at(&l, &h, &fails_from_5, &any_waiver, NOW);
    let e = get(&out, "codeplug-1");
    assert_eq!(e.gits, gits(&[0, 1, 2, 3, 4, 5]));
    assert_eq!(e.held_at, sha(6));
    assert_eq!(
        held_for(&held, Area::Codeplug).unwrap().reasons,
        ["behaviour"]
    );
    // a waiver that fails waivers_ok releases nothing
    let none = |_: &known_good::Waiver| false;
    let (out, _) = update_at(&l, &h, &ok, &none, NOW);
    assert_eq!(get(&out, "codeplug-1").held_at, sha(5));
}
