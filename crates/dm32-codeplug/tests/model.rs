use dm32_codeplug::Family;
use dm32_codeplug::image::Image;
use dm32_codeplug::kv::{AreaState, KV_ADDR};
use dm32_codeplug::model::*;
use dm32_codeplug::records::{CallType, Contact, RxList, channel_offset};
use dm32_codeplug::tags::Kind;

// Expected bytes come from model.js under Node (conformance/model-cases.mjs, via regen.sh): each case's input is a
// patch of runs onto CodeplugImage.blank(), then decode, the named edit, encode; `expect_patch` is what encode
// changed. The edit is spelled in each case's `edit` text and performed here, by case name.
use serde_json::Value;

type Runs = Vec<(usize, String)>;

struct Case {
    input: Runs,
    expect: Runs,
}

fn runs_of(v: &Value) -> Runs {
    v.as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r[0].as_u64().unwrap() as usize,
                r[1].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn case(name: &str) -> Case {
    let all: Value = serde_json::from_str(include_str!(
        "../../../conformance/codeplug/model-cases.json"
    ))
    .unwrap();
    let c = all["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no model case {name}"));
    Case {
        input: runs_of(&c["input"]),
        expect: runs_of(&c["expect_patch"]),
    }
}

fn enc(cp: &Codeplug) -> Image {
    encode(cp).unwrap()
}

fn h(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn image_of(name: &str) -> Image {
    let mut img = Image::blank();
    for (off, hex) in case(name).input {
        let v = h(&hex);
        img.bytes_mut()[off..off + v.len()].copy_from_slice(&v);
    }
    img
}

/// Contiguous differing bytes of `b` against `a`, as (offset, hex) runs.
fn runs(a: &Image, b: &Image) -> Vec<(usize, String)> {
    let (a, b) = (a.bytes(), b.bytes());
    assert_eq!(a.len(), b.len());
    let mut out = Vec::new();
    let mut i = 0;
    while i < a.len() {
        if a[i] == b[i] {
            i += 1;
            continue;
        }
        let j = (i..a.len()).find(|&j| a[j] == b[j]).unwrap_or(a.len());
        let hex: String = b[i..j].iter().map(|x| format!("{x:02x}")).collect();
        out.push((i, hex));
        i = j;
    }
    out
}

/// decode, edit, encode: the runs encode changed against the input image.
fn run(name: &str, edit: impl FnOnce(&mut Codeplug)) {
    let img = image_of(name);
    let mut cp = decode(&img, Family::Fork);
    edit(&mut cp);
    let out = enc(&cp);
    assert_eq!(runs(&img, &out), case(name).expect, "{name}");
}

#[test]
fn blank_roundtrip() {
    let img = Image::blank();
    assert_eq!(enc(&decode(&img, Family::Fork)), img);
    run("blank", |_| {});
}

#[test]
fn decode_reads_the_records() {
    let cp = decode(&image_of("settled_unedited"), Family::Fork);
    let nums: Vec<u16> = cp.channels().iter().map(|e| e.channel.number()).collect();
    assert_eq!(nums, [1, 2, 3, 4, 5, 6, 7, 9, 10, 11, 130]);
    let kinds: Vec<Option<Kind>> = cp.channels().iter().map(|e| e.kind()).collect();
    // live tags: NXDN (3), P25T (4), NXDN (9, 10); the unknown kind (7) shows as the base mode;
    // the stale tag on 6 is not live
    assert_eq!(kinds[2], Some(Kind::Nxdn));
    assert_eq!(kinds[3], Some(Kind::P25T));
    assert_eq!(kinds[4], None);
    assert_eq!(kinds[5], None);
    assert_eq!(kinds[6], None);
    assert!(
        cp.channels()[6].tag().is_some(),
        "the unknown kind's tag is kept"
    );
    assert_eq!(kinds[7], Some(Kind::Nxdn));
    let zones: Vec<(u8, &str, &[u16])> = cp
        .zones()
        .iter()
        .map(|z| (z.slot().unwrap(), z.name.as_str(), z.channels()))
        .collect();
    assert_eq!(zones, [(0, "ZA", &[1, 2][..]), (1, "ZB", &[4, 5, 130][..])]);
    let contacts: Vec<(u16, &str, u32)> = cp
        .contacts()
        .iter()
        .map(|c| (c.number(), c.name.as_str(), c.id))
        .collect();
    assert_eq!(
        contacts,
        [
            (1, "TG91", 91),
            (2, "Private", 3_100_001),
            (4, "AllCall", 0xFF_FFFF)
        ]
    );
    let lists: Vec<(u8, &str)> = cp
        .rx_lists()
        .iter()
        .map(|l| (l.number(), l.name.as_str()))
        .collect();
    assert_eq!(lists, [(1, "LIST1"), (3, "LIST3")]);
    assert_eq!(cp.general.callsign, "N0CALL");
    assert_eq!(cp.general.dmr_id, Some(1_234_567));
    assert_eq!((cp.general.group_hang, cp.general.private_hang), (5, 6));
    assert_eq!(
        (
            cp.general.boot_line1.as_str(),
            cp.general.boot_line2.as_str()
        ),
        ("HELLO", "WORLD")
    );
}

#[test]
fn undecodable_bit_dropped() {
    // channel 8's bit is set over an erased record; the web app drops it and encode clears the bit
    let img = image_of("rich_unedited");
    let (bm, bit, _) = channel_offset(8);
    assert_ne!(img.bytes()[bm] & (1 << bit), 0);
    let cp = decode(&img, Family::Fork);
    assert!(cp.channels().iter().all(|e| e.channel.number() != 8));
    let out = enc(&cp);
    assert_eq!(out.bytes()[bm] & (1 << bit), 0);
}

#[test]
fn rich_unedited_matches_the_web_app() {
    // lossy by design: bit cleared, zones packed, LUCZ clamped, stale/orphan tags dropped, a keyed
    // P25T loses its TX bit, a tagged channel loses its privacy marker, a zero fallback is dropped
    run("rich_unedited", |_| {});
}

#[test]
fn settled_is_stable() {
    let img = image_of("settled_unedited");
    assert_eq!(enc(&decode(&img, Family::Fork)), img);
    run("settled_unedited", |_| {});
}

#[test]
fn edit_one_channel_changes_record_only() {
    run("rename5", |cp| {
        cp.edit_channel(5, |c| c.name = "RENAMED5".into()).unwrap()
    });
    // and by hand: exactly channel 5's 16 name bytes, nothing else
    let img = image_of("rename5");
    let mut cp = decode(&img, Family::Fork);
    cp.edit_channel(5, |c| c.name = "RENAMED5".into()).unwrap();
    let at = channel_offset(5).2;
    let changed: Vec<usize> = img
        .bytes()
        .iter()
        .zip(enc(&cp).bytes())
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, _)| i)
        .collect();
    assert!(!changed.is_empty() && changed.iter().all(|i| (at..at + 16).contains(i)));
}

#[test]
fn renaming_a_fallback_target_or_tagged_channel_updates_the_tags() {
    run("rename1_fallback_target", |cp| {
        cp.edit_channel(1, |c| c.name = "SIMPLEX2".into()).unwrap();
    });
    run("rename3_tagged", |cp| {
        cp.edit_channel(3, |c| c.name = "NXDN3".into()).unwrap();
    });
}

#[test]
fn edits_to_every_modelled_table() {
    run("edit_many", |cp| {
        cp.edit_contact(2, |c| c.name = "Priv2".into()).unwrap();
        cp.edit_contact(1, |c| c.id = 92).unwrap();
        cp.remove_contact(4).unwrap();
        cp.edit_zone(0, |z| z.name = "ZAA".into()).unwrap();
        let mut zb = cp.zones()[1].channels().to_vec();
        zb.push(6);
        cp.set_zone_channels(1, zb).unwrap();
        let l = &cp.rx_lists()[0];
        let (n, mut members) = (l.number(), l.members().to_vec());
        members.pop();
        cp.set_members(n, members).unwrap();
        cp.general.callsign = "AB1CDE".into();
        cp.general.dmr_id = Some(7_654_321);
        cp.general.group_hang = 9;
        cp.general.boot_line2 = "BYE".into();
        cp.edit_channel(1, |c| {
            c.rx_hz = 146_580_000;
            c.tx_tone = dm32_codeplug::fields::Tone::Dcs {
                code: 0o23,
                inverted: false,
            };
        })
        .unwrap();
        cp.edit_channel(10, |c| c.name = "OWNB".into()).unwrap();
    });
    run("dmrid_cleared", |cp| cp.general.dmr_id = None);
}

#[test]
fn deleting_a_channel_clears_its_bit_and_zone_slot_entry() {
    run("drop_zone_and_channel", |cp| {
        cp.remove_channel(5).unwrap();
    });
}

#[test]
fn sparse_zones_packed() {
    // zones in slots 0 and 3 land in slots 0 and 1; slot 3's old bytes stay, its bit goes
    let img = image_of("rich_unedited");
    let out = enc(&decode(&img, Family::Fork));
    let bm = out.bytes()[0x8010];
    assert_eq!(img.bytes()[0x8010], 0x89);
    assert_eq!(bm, 0x03);
    let again = decode(&out, Family::Fork);
    let slots: Vec<(u8, &str)> = again
        .zones()
        .iter()
        .map(|z| (z.slot().unwrap(), z.name.as_str()))
        .collect();
    assert_eq!(slots, [(0, "ZA"), (1, "ZB")]);
    // and the table the web app writes
    run("rich_unedited", |_| {});
}

#[test]
fn zone_table_16_upgrades_to_80() {
    run("zone16_upgrade", |_| {});
    // an empty zone model leaves the 16-channel data alone and clears the bitmap
    run("zone16_empty_model", |cp| {
        while !cp.zones().is_empty() {
            cp.remove_zone(0).unwrap();
        }
    });
}

#[test]
fn kv_untouched_byte_identical() {
    // an unknown key and a duplicate key survive an unedited round trip byte for byte
    let img = image_of("kv_dup_unedited");
    let cp = decode(&img, Family::Fork);
    assert_eq!(cp.kv_state(), AreaState::Valid);
    assert_eq!(cp.kv().entries.len(), 4);
    assert_eq!(enc(&cp), img);
    run("kv_dup_unedited", |_| {});
}

#[test]
fn kv_written_only_when_an_entry_changed() {
    // JS sets arsServer (key 1) to 5: the area is rewritten deduplicated, header kept
    run("kv_dup_edit", |cp| {
        // the settings area is read-only to the API: the JS case edits `m.general` keys directly (`raw`)
        let e = dm32_codeplug::raw::kv_mut(cp)
            .entries
            .iter_mut()
            .find(|(k, _)| *k == 1)
            .unwrap();
        e.1 = vec![5, 0, 0, 0];
    });
}

#[test]
fn newer_area_is_never_written() {
    let img = image_of("kv_newer_unedited");
    let cp = decode(&img, Family::Fork);
    assert_eq!(cp.kv_state(), AreaState::Newer);
    assert_eq!(enc(&cp), img);
    run("kv_newer_unedited", |_| {});
    run("kv_newer_edit", |cp| {
        dm32_codeplug::raw::kv_mut(cp)
            .entries
            .push((1, vec![5, 0, 0, 0]));
        cp.edit_channel(1, |c| c.name = "TWO".into()).unwrap();
    });
    let out = enc(&decode(&image_of("kv_newer_edit"), Family::Fork));
    assert_eq!(
        &out.bytes()[KV_ADDR..KV_ADDR + 5],
        &[0x52, 0x46, 0x4B, 0x56, 9]
    );
}

#[test]
fn model_serialises_with_snake_case_names() {
    let cp = decode(&image_of("settled_unedited"), Family::Fork);
    let v = serde_json::to_value(&cp).unwrap();
    for key in ["general", "channels", "zones", "contacts", "rx_lists"] {
        assert!(v.get(key).is_some(), "{key}");
    }
    assert!(v.get("kv").is_none() && v.get("base").is_none());
    let g = &v["general"];
    for key in [
        "callsign",
        "dmr_id",
        "group_hang",
        "private_hang",
        "boot_line1",
        "boot_line2",
    ] {
        assert!(g.get(key).is_some(), "general.{key}");
    }
    let c = &v["channels"][2];
    for key in [
        "number",
        "name",
        "rx_hz",
        "tx_hz",
        "dmr",
        "color_code",
        "tot_15s",
        "flags",
        "kind",
        "privacy",
    ] {
        assert!(c.get(key).is_some(), "channel.{key}");
    }
    assert_eq!(c["kind"], "nxdn");
    assert_eq!(c["name"], "NXDNLIVE");
}

// --- fix wave: systems, stand-ins, normalisation, extras (goldens from model.js) ---

#[test]
fn t3_and_p25t_records_follow_their_systems_control_channel() {
    // unedited: both records are rewritten with the system's first control channel (JS syncModes)
    run("standin_unedited", |_| {});
    // an edit of such a channel's rx_hz is forced back
    run("standin_edit", |cp| {
        cp.edit_channel(1, |c| c.rx_hz = 100_000_000).unwrap();
        cp.edit_channel(1, |c| c.tx_hz = 100_000_000).unwrap();
        cp.edit_channel(2, |c| c.rx_hz = 99_000_000).unwrap();
    });
    // and the result: ch 1 = entry 0x0201 (0x0200 has no control bit), ch 2 = tx falls back to rx
    let out = enc(&decode(&image_of("standin_unedited"), Family::Fork));
    let cp = decode(&out, Family::Fork);
    let c = |n| {
        cp.channels()
            .iter()
            .find(|e| e.channel.number() == n)
            .unwrap()
            .channel
            .clone()
    };
    assert_eq!((c(1).rx_hz, c(1).tx_hz), (451_000_000, 456_000_000));
    assert_eq!((c(2).rx_hz, c(2).tx_hz), (462_000_000, 462_000_000));
    // base-own and no-system channels keep their own
    assert_eq!(c(3).rx_hz, 442_000_000);
    assert_eq!(c(4).rx_hz, 444_000_000);
}

#[test]
fn entries_family_is_made_contiguous_in_system_order_orphans_last() {
    run("sys_entry_gap", |_| {});
    // a canonical family, stored before its system, is left alone
    run("sys_entry_canon", |_| {});
}

#[test]
fn system_header_idlen_and_stale_fallback_check_are_normalised() {
    run("sys_idlen", |_| {});
    run("sys_fbcheck", |_| {});
    // a fallback naming a channel follows its name; a stale number is kept as read
    run("sys_fallback_unedited", |_| {});
    run("sys_fallback_renamed", |cp| {
        cp.edit_channel(1, |c| c.name = "FBCH2".into()).unwrap();
    });
}

#[test]
fn deleting_an_rx_list_zeroes_its_count() {
    // the JS case filters the array directly (its channels keep the reference): only `raw` (tests only) can
    run("rxlist_deleted", |cp| {
        dm32_codeplug::raw::tables(cp)
            .rx_lists
            .retain(|l| l.number() != 1)
    });
}

#[test]
fn records_without_a_number_take_the_lowest_free_one() {
    run("number_zero_lowest_free", |cp| {
        let mut c = Contact::new_js();
        c.name = "NEWC".into();
        c.id = 5;
        c.call = CallType::Group;
        cp.add_contact(c).unwrap();
        let mut clone = cp.channel(1).unwrap().channel.clone();
        clone.name = "CLONE".into();
        cp.add_channel(clone).unwrap();
        let l = cp.add_rx_list(RxList::new("NEWL")).unwrap();
        cp.set_members(l as u8, vec![1]).unwrap();
    });
}

#[test]
fn a_fallback_whose_target_was_removed_is_dropped() {
    run("fallback_target_removed", |cp| {
        cp.remove_channel(1).unwrap()
    });
}

#[test]
fn a_live_base_own_tag_of_an_unknown_kind_is_kept() {
    let img = image_of("unknown_kind_baseown");
    let cp = decode(&img, Family::Fork);
    assert_eq!(cp.channels()[0].kind(), None);
    assert_eq!(cp.channels()[0].kind_id(), Some(0x42));
    let tag =
        dm32_codeplug::tags::parse_tag(cp.channels()[0].tag().unwrap(), Family::Fork).unwrap();
    assert_eq!(tag.params, [7, 8]);
    assert_eq!(
        cp.channels()[0].params(),
        None,
        "an unknown kind has no decoded parameters"
    );
    run("unknown_kind_baseown", |_| {});
}

#[test]
fn channels_in_every_bank_and_1024() {
    let cp = decode(&image_of("banks_unedited"), Family::Fork);
    let nums: Vec<u16> = cp.channels().iter().map(|e| e.channel.number()).collect();
    assert_eq!(nums, [129, 257, 385, 513, 641, 769, 897, 1024]);
    run("banks_unedited", |_| {});
    run("banks_edit", |cp| {
        cp.edit_channel(1024, |c| c.name = "LAST".into()).unwrap();
        cp.edit_channel(385, |c| c.rx_hz = 146_000_000).unwrap();
        cp.remove_channel(641).unwrap();
    });
}

#[test]
fn enum_json_shape_is_snake_case() {
    let cp = decode(&image_of("settled_unedited"), Family::Fork);
    let v = serde_json::to_value(&cp).unwrap();
    assert_eq!(v["channels"][3]["kind"], "p25_t");
    assert_eq!(v["contacts"][0]["call"], "group");
    assert_eq!(v["channels"][1]["privacy"]["kind"], "aes128");
    assert_eq!(
        v["channels"][0]["rx_tone"],
        serde_json::json!({"ctcss": 885})
    );
    assert_eq!(serde_json::to_value(AreaState::Valid).unwrap(), "valid");
    assert_eq!(
        serde_json::to_value(Kind::Unknown(66)).unwrap(),
        serde_json::json!({"unknown": 66})
    );
    assert_eq!(serde_json::to_value(Kind::NxdnS).unwrap(), "nxdn_s");
}

#[test]
fn every_generated_case_is_exercised_here() {
    // a case added to conformance/model-cases.mjs but never run would be a golden nobody checks
    let all: Value = serde_json::from_str(include_str!(
        "../../../conformance/codeplug/model-cases.json"
    ))
    .unwrap();
    let src = [include_str!("model.rs"), include_str!("model_edit.rs")].concat();
    let cases = all["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 68);
    for c in cases {
        let name = c["name"].as_str().unwrap();
        assert!(
            src.contains(&format!("\"{name}\"")),
            "case {name} is not used"
        );
    }
}
