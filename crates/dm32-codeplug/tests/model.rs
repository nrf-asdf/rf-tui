use dm32_codeplug::image::Image;
use dm32_codeplug::kv::{AreaState, KV_ADDR};
use dm32_codeplug::model::*;
use dm32_codeplug::records::{CallType, Contact, RxList, channel_offset};
use dm32_codeplug::tags::Kind;

// Expected bytes come from model.js under Node: input runs onto CodeplugImage.blank(), then
// decode, the named edit, encode; DIFF is what encode changed (see model_golden/cases.rs).
#[path = "model_golden/cases.rs"]
mod golden;
use golden::*;

fn enc(cp: &Codeplug) -> Image {
    encode(cp).unwrap()
}

fn h(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn image(runs: Runs) -> Image {
    let mut img = Image::blank();
    for (off, hex) in runs {
        let v = h(hex);
        img.bytes_mut()[*off..*off + v.len()].copy_from_slice(&v);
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

fn expect(diff: Runs) -> Vec<(usize, String)> {
    diff.iter().map(|&(o, s)| (o, s.to_string())).collect()
}

/// decode, edit, encode: the runs encode changed against the input image.
fn run(input: Runs, diff: Runs, edit: impl FnOnce(&mut Codeplug)) {
    let img = image(input);
    let mut cp = decode(&img);
    edit(&mut cp);
    let out = enc(&cp);
    assert_eq!(runs(&img, &out), expect(diff));
}

fn chan(cp: &mut Codeplug, n: u16) -> &mut ChannelEntry {
    cp.channels
        .iter_mut()
        .find(|e| e.channel.number == n)
        .unwrap()
}

#[test]
fn blank_roundtrip() {
    let img = Image::blank();
    assert_eq!(enc(&decode(&img)), img);
    run(BLANK_INPUT, BLANK_DIFF, |_| {});
}

#[test]
fn decode_reads_the_records() {
    let cp = decode(&image(SETTLED_UNEDITED_INPUT));
    let nums: Vec<u16> = cp.channels.iter().map(|e| e.channel.number).collect();
    assert_eq!(nums, [1, 2, 3, 4, 5, 6, 7, 9, 10, 11, 130]);
    let kinds: Vec<Option<Kind>> = cp.channels.iter().map(|e| e.kind).collect();
    // live tags: NXDN (3), P25T (4), NXDN (9, 10); the unknown kind (7) shows as the base mode;
    // the stale tag on 6 is not live
    assert_eq!(kinds[2], Some(Kind::Nxdn));
    assert_eq!(kinds[3], Some(Kind::P25T));
    assert_eq!(kinds[4], None);
    assert_eq!(kinds[5], None);
    assert_eq!(kinds[6], None);
    assert!(
        cp.channels[6].tag.is_some(),
        "the unknown kind's tag is kept"
    );
    assert_eq!(kinds[7], Some(Kind::Nxdn));
    let zones: Vec<(u8, &str, &[u16])> = cp
        .zones
        .iter()
        .map(|z| (z.slot, z.name.as_str(), z.channels.as_slice()))
        .collect();
    assert_eq!(zones, [(0, "ZA", &[1, 2][..]), (1, "ZB", &[4, 5, 130][..])]);
    let contacts: Vec<(u16, &str, u32)> = cp
        .contacts
        .iter()
        .map(|c| (c.number, c.name.as_str(), c.id))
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
        .rx_lists
        .iter()
        .map(|l| (l.number, l.name.as_str()))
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
    let img = image(RICH_UNEDITED_INPUT);
    let (bm, bit, _) = channel_offset(8);
    assert_ne!(img.bytes()[bm] & (1 << bit), 0);
    let cp = decode(&img);
    assert!(cp.channels.iter().all(|e| e.channel.number != 8));
    let out = enc(&cp);
    assert_eq!(out.bytes()[bm] & (1 << bit), 0);
}

#[test]
fn rich_unedited_matches_the_web_app() {
    // lossy by design: bit cleared, zones packed, LUCZ clamped, stale/orphan tags dropped, a keyed
    // P25T loses its TX bit, a tagged channel loses its privacy marker, a zero fallback is dropped
    run(RICH_UNEDITED_INPUT, RICH_UNEDITED_DIFF, |_| {});
}

#[test]
fn settled_is_stable() {
    let img = image(SETTLED_UNEDITED_INPUT);
    assert_eq!(enc(&decode(&img)), img);
    run(SETTLED_UNEDITED_INPUT, SETTLED_UNEDITED_DIFF, |_| {});
}

#[test]
fn edit_one_channel_changes_record_only() {
    run(RENAME5_INPUT, RENAME5_DIFF, |cp| {
        chan(cp, 5).channel.name = "RENAMED5".into()
    });
    // and by hand: exactly channel 5's 16 name bytes, nothing else
    let img = image(RENAME5_INPUT);
    let mut cp = decode(&img);
    chan(&mut cp, 5).channel.name = "RENAMED5".into();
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
    run(
        RENAME1_FALLBACK_TARGET_INPUT,
        RENAME1_FALLBACK_TARGET_DIFF,
        |cp| {
            chan(cp, 1).channel.name = "SIMPLEX2".into();
        },
    );
    run(RENAME3_TAGGED_INPUT, RENAME3_TAGGED_DIFF, |cp| {
        chan(cp, 3).channel.name = "NXDN3".into();
    });
}

#[test]
fn edits_to_every_modelled_table() {
    run(EDIT_MANY_INPUT, EDIT_MANY_DIFF, |cp| {
        cp.contacts.iter_mut().find(|c| c.number == 2).unwrap().name = "Priv2".into();
        cp.contacts.iter_mut().find(|c| c.number == 1).unwrap().id = 92;
        cp.contacts.retain(|c| c.number != 4);
        cp.zones[0].name = "ZAA".into();
        cp.zones[1].channels.push(6);
        cp.rx_lists[0].members.pop();
        cp.general.callsign = "AB1CDE".into();
        cp.general.dmr_id = Some(7_654_321);
        cp.general.group_hang = 9;
        cp.general.boot_line2 = "BYE".into();
        let c1 = chan(cp, 1);
        c1.channel.rx_hz = 146_580_000;
        c1.channel.tx_tone = dm32_codeplug::fields::Tone::Dcs {
            code: 0o23,
            inverted: false,
        };
        chan(cp, 10).channel.name = "OWNB".into();
    });
    run(DMRID_CLEARED_INPUT, DMRID_CLEARED_DIFF, |cp| {
        cp.general.dmr_id = None
    });
}

#[test]
fn deleting_a_channel_clears_its_bit_and_zone_slot_entry() {
    run(
        DROP_ZONE_AND_CHANNEL_INPUT,
        DROP_ZONE_AND_CHANNEL_DIFF,
        |cp| {
            cp.channels.retain(|e| e.channel.number != 5);
            for z in &mut cp.zones {
                z.channels.retain(|&n| n != 5);
            }
        },
    );
}

#[test]
fn sparse_zones_packed() {
    // zones in slots 0 and 3 land in slots 0 and 1; slot 3's old bytes stay, its bit goes
    let img = image(RICH_UNEDITED_INPUT);
    let out = enc(&decode(&img));
    let bm = out.bytes()[0x8010];
    assert_eq!(img.bytes()[0x8010], 0x89);
    assert_eq!(bm, 0x03);
    let again = decode(&out);
    let slots: Vec<(u8, &str)> = again
        .zones
        .iter()
        .map(|z| (z.slot, z.name.as_str()))
        .collect();
    assert_eq!(slots, [(0, "ZA"), (1, "ZB")]);
    // and the table the web app writes
    run(RICH_UNEDITED_INPUT, RICH_UNEDITED_DIFF, |_| {});
}

#[test]
fn zone_table_16_upgrades_to_80() {
    run(ZONE16_UPGRADE_INPUT, ZONE16_UPGRADE_DIFF, |_| {});
    // an empty zone model leaves the 16-channel data alone and clears the bitmap
    run(ZONE16_EMPTY_MODEL_INPUT, ZONE16_EMPTY_MODEL_DIFF, |cp| {
        cp.zones.clear()
    });
}

#[test]
fn kv_untouched_byte_identical() {
    // an unknown key and a duplicate key survive an unedited round trip byte for byte
    let img = image(KV_DUP_UNEDITED_INPUT);
    let cp = decode(&img);
    assert_eq!(cp.kv.state, AreaState::Valid);
    assert_eq!(cp.kv.entries.len(), 4);
    assert_eq!(enc(&cp), img);
    run(KV_DUP_UNEDITED_INPUT, KV_DUP_UNEDITED_DIFF, |_| {});
}

#[test]
fn kv_written_only_when_an_entry_changed() {
    // JS sets arsServer (key 1) to 5: the area is rewritten deduplicated, header kept
    run(KV_DUP_EDIT_INPUT, KV_DUP_EDIT_DIFF, |cp| {
        let e = cp.kv.entries.iter_mut().find(|(k, _)| *k == 1).unwrap();
        e.1 = vec![5, 0, 0, 0];
    });
}

#[test]
fn newer_area_is_never_written() {
    let img = image(KV_NEWER_UNEDITED_INPUT);
    let cp = decode(&img);
    assert_eq!(cp.kv.state, AreaState::Newer);
    assert_eq!(enc(&cp), img);
    run(KV_NEWER_UNEDITED_INPUT, KV_NEWER_UNEDITED_DIFF, |_| {});
    run(KV_NEWER_EDIT_INPUT, KV_NEWER_EDIT_DIFF, |cp| {
        cp.kv.entries.push((1, vec![5, 0, 0, 0]));
        chan(cp, 1).channel.name = "TWO".into();
    });
    let out = enc(&decode(&image(KV_NEWER_EDIT_INPUT)));
    assert_eq!(
        &out.bytes()[KV_ADDR..KV_ADDR + 5],
        &[0x52, 0x46, 0x4B, 0x56, 9]
    );
}

#[test]
fn model_serialises_with_snake_case_names() {
    let cp = decode(&image(SETTLED_UNEDITED_INPUT));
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
    run(STANDIN_UNEDITED_INPUT, STANDIN_UNEDITED_DIFF, |_| {});
    // an edit of such a channel's rx_hz is forced back
    run(STANDIN_EDIT_INPUT, STANDIN_EDIT_DIFF, |cp| {
        chan(cp, 1).channel.rx_hz = 100_000_000;
        chan(cp, 1).channel.tx_hz = 100_000_000;
        chan(cp, 2).channel.rx_hz = 99_000_000;
    });
    // and the result: ch 1 = entry 0x0201 (0x0200 has no control bit), ch 2 = tx falls back to rx
    let out = enc(&decode(&image(STANDIN_UNEDITED_INPUT)));
    let cp = decode(&out);
    let c = |n| {
        cp.channels
            .iter()
            .find(|e| e.channel.number == n)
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
    run(SYS_ENTRY_GAP_INPUT, SYS_ENTRY_GAP_DIFF, |_| {});
    // a canonical family, stored before its system, is left alone
    run(SYS_ENTRY_CANON_INPUT, SYS_ENTRY_CANON_DIFF, |_| {});
}

#[test]
fn system_header_idlen_and_stale_fallback_check_are_normalised() {
    run(SYS_IDLEN_INPUT, SYS_IDLEN_DIFF, |_| {});
    run(SYS_FBCHECK_INPUT, SYS_FBCHECK_DIFF, |_| {});
    // a fallback naming a channel follows its name; a stale number is kept as read
    run(
        SYS_FALLBACK_UNEDITED_INPUT,
        SYS_FALLBACK_UNEDITED_DIFF,
        |_| {},
    );
    run(
        SYS_FALLBACK_RENAMED_INPUT,
        SYS_FALLBACK_RENAMED_DIFF,
        |cp| {
            chan(cp, 1).channel.name = "FBCH2".into();
        },
    );
}

#[test]
fn deleting_an_rx_list_zeroes_its_count() {
    run(RXLIST_DELETED_INPUT, RXLIST_DELETED_DIFF, |cp| {
        cp.rx_lists.retain(|l| l.number != 1)
    });
}

#[test]
fn records_without_a_number_take_the_lowest_free_one() {
    run(
        NUMBER_ZERO_LOWEST_FREE_INPUT,
        NUMBER_ZERO_LOWEST_FREE_DIFF,
        |cp| {
            cp.contacts.push(Contact {
                number: 0,
                name: "NEWC".into(),
                id: 5,
                call: CallType::Group,
                ts: None,
                raw_ring: [0, 0],
            });
            let mut clone = chan(cp, 1).clone();
            clone.channel.number = 0;
            clone.channel.name = "CLONE".into();
            cp.channels.push(clone);
            cp.rx_lists.push(RxList {
                number: 0,
                name: "NEWL".into(),
                members: vec![1],
            });
        },
    );
}

#[test]
fn a_fallback_whose_target_was_removed_is_dropped() {
    run(
        FALLBACK_TARGET_REMOVED_INPUT,
        FALLBACK_TARGET_REMOVED_DIFF,
        |cp| {
            cp.channels.retain(|e| e.channel.number != 1);
            for z in &mut cp.zones {
                z.channels.retain(|&n| n != 1);
            }
        },
    );
}

#[test]
fn a_live_base_own_tag_of_an_unknown_kind_is_kept() {
    let img = image(UNKNOWN_KIND_BASEOWN_INPUT);
    let cp = decode(&img);
    assert_eq!(cp.channels[0].kind, None);
    assert!(cp.channels[0].tag.is_some());
    assert_eq!(cp.channels[0].params(), [7, 8]);
    run(
        UNKNOWN_KIND_BASEOWN_INPUT,
        UNKNOWN_KIND_BASEOWN_DIFF,
        |_| {},
    );
}

#[test]
fn channels_in_every_bank_and_1024() {
    let cp = decode(&image(BANKS_UNEDITED_INPUT));
    let nums: Vec<u16> = cp.channels.iter().map(|e| e.channel.number).collect();
    assert_eq!(nums, [129, 257, 385, 513, 641, 769, 897, 1024]);
    run(BANKS_UNEDITED_INPUT, BANKS_UNEDITED_DIFF, |_| {});
    run(BANKS_EDIT_INPUT, BANKS_EDIT_DIFF, |cp| {
        chan(cp, 1024).channel.name = "LAST".into();
        chan(cp, 385).channel.rx_hz = 146_000_000;
        cp.channels.retain(|e| e.channel.number != 641);
    });
}

#[test]
fn enum_json_shape_is_snake_case() {
    let cp = decode(&image(SETTLED_UNEDITED_INPUT));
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
