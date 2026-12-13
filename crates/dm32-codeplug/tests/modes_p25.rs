//! P25 kinds 2 and 3, the radio-wide unit record, the P25 trunked system block and its entry classes, replayed
//! from conformance/codeplug/mode-vectors.json (the web app's own mode_p25.js), plus hand tests.
use dm32_codeplug::Family;
use dm32_codeplug::modes::p25::{self, P25Settings};
use dm32_codeplug::modes::{
    EntryFields, EntryRef, KindCtx, Level, Params, Problem, SysFields, kind_codec, system_type,
};
use serde_json::{Value, json};

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn doc() -> Value {
    serde_json::from_str(include_str!(
        "../../../conformance/codeplug/mode-vectors.json"
    ))
    .unwrap()
}

fn opt_bytes(v: &Value) -> Option<Vec<u8>> {
    v.as_str().map(unhex)
}

/// decode a block to the JSON the generator wrote; encode that JSON back over a prev
fn decode(kind: &str, b: &[u8]) -> Value {
    let sys = system_type(3, Family::Fork).unwrap();
    let class = |c: u8| sys.classes().iter().find(|x| x.cls == c).unwrap();
    match kind {
        "p25" => serde_json::to_value(kind_codec(2, Family::Fork).unwrap().decode(b)).unwrap(),
        "p25t" => serde_json::to_value(kind_codec(3, Family::Fork).unwrap().decode(b)).unwrap(),
        "p25_settings" => serde_json::to_value(P25Settings::decode(b)).unwrap(),
        "p25_system" => serde_json::to_value(sys.decode(b)).unwrap(),
        "p25_site" => serde_json::to_value(class(1).decode(b)).unwrap(),
        "p25_control" => serde_json::to_value(class(0).decode(b)).unwrap(),
        "p25_plan" => serde_json::to_value(class(2).decode(b)).unwrap(),
        k => panic!("unknown vector kind {k}"),
    }
}

fn encode(kind: &str, v: &Value, prev: Option<&[u8]>) -> Option<Vec<u8>> {
    let sys = system_type(3, Family::Fork).unwrap();
    let class = |c: u8| sys.classes().iter().find(|x| x.cls == c).unwrap();
    let ent = |c: u8| {
        let e: EntryFields = serde_json::from_value(v.clone()).unwrap();
        Some(class(c).encode(&e, prev).unwrap())
    };
    match kind {
        "p25" | "p25t" => {
            let id = if kind == "p25" { 2 } else { 3 };
            let p: Params = serde_json::from_value(v.clone()).unwrap();
            Some(
                kind_codec(id, Family::Fork)
                    .unwrap()
                    .encode(&p, prev)
                    .unwrap(),
            )
        }
        "p25_settings" => serde_json::from_value::<P25Settings>(v.clone())
            .unwrap()
            .encode(prev),
        "p25_system" => {
            let f: SysFields = serde_json::from_value(v.clone()).unwrap();
            Some(sys.encode(&f, prev).unwrap())
        }
        "p25_site" => ent(1),
        "p25_control" => ent(0),
        "p25_plan" => ent(2),
        k => panic!("unknown vector kind {k}"),
    }
}

/// The decoded JSON as the Rust enum spells it: the kind or type rides in as the serde tag.
fn tagged(kind: &str, decoded: &Value) -> Value {
    let mut v = decoded.clone();
    match kind {
        "p25" | "p25t" => v["kind"] = json!(kind),
        "p25_system" => v["system"] = json!("p25"),
        "p25_site" | "p25_control" | "p25_plan" => v["entry"] = json!(kind),
        _ => {}
    }
    v
}

#[test]
fn replays_every_p25_vector() {
    let d = doc();
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for (i, v) in d["vectors"].as_array().unwrap().iter().enumerate() {
        let kind = v["kind"].as_str().unwrap();
        if !kind.starts_with("p25") {
            continue;
        }
        let op = v["op"].as_str().unwrap();
        let want = tagged(kind, &v["decoded"]);
        let ctx = format!(
            "vector {i} {kind} {op} input {} prev {}",
            v["input_hex"], v["prev_hex"]
        );
        *counts.entry(format!("{kind}/{op}")).or_default() += 1;
        match op {
            "decode" => {
                let input = opt_bytes(&v["input_hex"]).unwrap();
                assert_eq!(decode(kind, &input), want, "{ctx}");
            }
            "reencode" | "encode" => {
                let prev = opt_bytes(&v["prev_hex"]);
                if op == "reencode" {
                    let input = opt_bytes(&v["input_hex"]).unwrap();
                    assert_eq!(decode(kind, &input), want, "{ctx}");
                }
                let got = encode(kind, &want, prev.as_deref()).map(|b| hex(&b));
                assert_eq!(got.as_deref(), v["encoded_hex"].as_str(), "{ctx}");
            }
            o => panic!("unknown op {o}"),
        }
    }
    eprintln!("{counts:?}");
    for k in [
        "p25",
        "p25t",
        "p25_settings",
        "p25_system",
        "p25_site",
        "p25_control",
        "p25_plan",
    ] {
        for op in ["decode", "reencode", "encode"] {
            assert!(
                counts.get(&format!("{k}/{op}")).copied().unwrap_or(0) > 20,
                "{k}/{op}"
            );
        }
    }
}

#[test]
fn registry_matches_the_web_app() {
    let d = doc();
    for (name, id) in [("p25", 2u8), ("p25t", 3)] {
        let row = &d["registry"][name];
        assert_eq!(row["id"].as_u64().unwrap() as u8, id);
        let c = kind_codec(id, Family::Fork).unwrap();
        assert_eq!(c.id(), id);
        assert_eq!(c.own_freqs(), row["own_freqs"].as_bool().unwrap(), "{name}");
        assert_eq!(
            c.default_tx(),
            row["default_tx"].as_bool().unwrap(),
            "{name}"
        );
        assert_eq!(
            c.rx_key_only(),
            row["rx_key_only"].as_bool().unwrap(),
            "{name}"
        );
        assert_eq!(
            serde_json::to_value(c.new_params()).unwrap(),
            tagged(name, &row["new_params"]),
            "{name}"
        );
        assert_eq!(
            hex(&c.encode(&c.new_params(), None).unwrap()),
            row["new_params_encoded_hex"].as_str().unwrap(),
            "{name}"
        );
    }
    // only kind 3 is rx-key-only, among every ported kind
    for id in 2..=9u8 {
        assert_eq!(
            kind_codec(id, Family::Fork).unwrap().rx_key_only(),
            id == 3,
            "kind {id}"
        );
    }
    let row = &d["system_registry"]["p25"];
    let s = system_type(3, Family::Fork).unwrap();
    assert_eq!(s.id(), row["id"].as_u64().unwrap() as u8);
    assert_eq!(s.id_len(), row["id_len"].as_u64().unwrap() as u8);
    assert_eq!(s.default_tx(), row["default_tx"].as_bool().unwrap());
    assert_eq!(
        serde_json::to_value(s.new_fields()).unwrap(),
        tagged("p25_system", &row["new_fields"])
    );
    assert_eq!(
        hex(&s.encode(&s.new_fields(), None).unwrap()),
        row["new_fields_encoded_hex"].as_str().unwrap()
    );
    assert_eq!(s.secret().is_some(), row["secret"].as_bool().unwrap());
    assert_eq!(
        serde_json::to_value(s.owned_keys(1)).unwrap(),
        row["owned_keys"]
    );
    let want: Vec<(u64, String, bool, bool)> = row["classes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["cls"].as_u64().unwrap(),
                c["name"].as_str().unwrap().to_string(),
                c["group"].as_bool().unwrap(),
                c["control"].as_bool().unwrap(),
            )
        })
        .collect();
    let got: Vec<_> = s
        .classes()
        .iter()
        .map(|c| (u64::from(c.cls), c.name.to_string(), c.group, c.control))
        .collect();
    assert_eq!(got, want);
    assert!(
        system_type(2, Family::Fork).is_none()
            && system_type(0, Family::Fork).is_none()
            && system_type(4, Family::Fork).is_none()
    );
}

#[test]
fn settings_key_and_unit_range() {
    assert_eq!(P25Settings::KEY, 0x0A00 + 2);
    assert_eq!(
        P25Settings::decode(&[0xFE, 0xFF, 0xFF, 0]).unit_id,
        0xFF_FFFE
    );
    assert_eq!(P25Settings::decode(&[0xFF, 0xFF, 0xFF, 0]).unit_id, 0);
    let mut out = Vec::new();
    P25Settings {
        unit_id: 10_000_000,
    }
    .validate(&mut out);
    assert_eq!(
        out,
        vec![Problem::warn("unitId", "p25_unit_long").with("max", 9_999_999)]
    );
    out.clear();
    P25Settings { unit_id: 9_999_999 }.validate(&mut out);
    assert!(out.is_empty());
}

fn channel() -> dm32_codeplug::records::Channel {
    let mut rec = dm32_codeplug::records::blank_channel();
    let f = dm32_codeplug::fields::freq_encode(146_520_000);
    rec[0x10..0x14].copy_from_slice(&f);
    rec[0x14..0x18].copy_from_slice(&f);
    dm32_codeplug::records::decode_channel(1, &rec, Family::Fork).unwrap()
}

#[test]
fn kind_validate_nac_errors() {
    let ch = channel();
    let run = |id: u8, v: Value| {
        let p: Params = serde_json::from_value(v).unwrap();
        let mut out = Vec::new();
        kind_codec(id, Family::Fork)
            .unwrap()
            .validate(&ch, &p, &KindCtx::default(), &mut out);
        out
    };
    let conv = |rx: u16, tx: u16| json!({"kind":"p25","squelch":0,"rx_nac":rx,"tx_nac":tx,"aes":false,"key_id":0,"des":false});
    assert!(run(2, conv(0x293, 0x293)).is_empty());
    assert!(run(2, conv(0xF7E, 0x293)).is_empty()); // RX any is fine
    assert_eq!(
        run(2, conv(0xF7F, 0x293)),
        vec![Problem::err("rxNac", "p25_nac_repeat")]
    );
    assert_eq!(
        run(2, conv(0x293, 0xF7E)),
        vec![Problem::err("txNac", "p25_nac_any_tx")]
    );
    let both = run(2, conv(0xF7F, 0xF7F));
    assert_eq!(
        both.iter()
            .map(|p| (p.level, p.field, p.code))
            .collect::<Vec<_>>(),
        [
            (Level::Error, "rxNac", "p25_nac_repeat"),
            (Level::Error, "txNac", "p25_nac_any_tx")
        ]
    );
    // kind 3 has no NAC checks of its own; its only check is p25_tg_range, on the contact
    let t = json!({"kind":"p25t","follow_all":false,"aes":false,"des":false,"key_id":0});
    assert!(run(3, t).is_empty());
}

#[test]
fn tg_range_is_a_warning_above_16_bits() {
    use dm32_codeplug::records::{CallType, Contact};
    let contact = |call, id| {
        let mut c = dm32_codeplug::raw::numbered(Contact::new_js(), 1);
        c.name = "T".into();
        c.id = id;
        c.call = call;
        c
    };
    let mut out = Vec::new();
    p25::tg_range(Some(&contact(CallType::Group, 0xFFFF)), &mut out);
    p25::tg_range(None, &mut out);
    p25::tg_range(Some(&contact(CallType::Private, 0x1_0000)), &mut out);
    assert!(out.is_empty());
    p25::tg_range(Some(&contact(CallType::Group, 0x1_0000)), &mut out);
    assert_eq!(out, vec![Problem::warn("contact", "p25_tg_range")]);
}

fn eref(cls: u8, group: u8, control: bool) -> EntryRef {
    EntryRef {
        cls,
        group,
        control,
    }
}

#[test]
fn system_validate_entry_checks() {
    let s = system_type(3, Family::Fork).unwrap();
    let f = s.new_fields();
    let run = |e: &[EntryRef]| {
        let mut out = Vec::new();
        s.validate(&f, 0, e, &mut out);
        out
    };
    assert!(run(&[]).is_empty());
    assert!(
        run(&[
            eref(1, 0, false),
            eref(1, 1, false),
            eref(2, 0, false),
            eref(2, 1, false)
        ])
        .is_empty()
    );
    assert_eq!(
        run(&[eref(1, 3, false), eref(1, 3, false)]),
        vec![Problem::err("entries", "p25_site_twice")]
    );
    assert_eq!(
        run(&[eref(2, 5, false), eref(2, 5, false)]),
        vec![Problem::err("entries", "p25_iden_twice")]
    );
    // a site and a plan row may share a number: they are different classes
    assert!(run(&[eref(1, 5, false), eref(2, 5, false)]).is_empty());
    // a control channel for a site the system does not list warns, only when it lists sites at all
    assert!(run(&[eref(0, 9, true)]).is_empty());
    assert_eq!(
        run(&[eref(1, 1, false), eref(0, 9, true), eref(0, 1, true)]),
        vec![Problem::warn("entries", "p25_ctl_no_site").with("site", 9)]
    );
    // a class-0 entry that is not a control channel is not checked
    assert!(run(&[eref(1, 1, false), eref(0, 9, false)]).is_empty());
    // all three at once, in the JS's order
    let all = run(&[
        eref(1, 1, false),
        eref(1, 1, false),
        eref(2, 2, false),
        eref(2, 2, false),
        eref(0, 7, true),
    ]);
    assert_eq!(
        all.iter().map(|p| p.code).collect::<Vec<_>>(),
        ["p25_site_twice", "p25_iden_twice", "p25_ctl_no_site"]
    );
}

#[test]
fn foreign_fields_are_an_error_never_bytes() {
    let s = system_type(3, Family::Fork).unwrap();
    let site = EntryFields::P25Site {
        rfss: None,
        site: None,
    };
    let plan = s.classes().iter().find(|c| c.cls == 2).unwrap();
    let e = plan
        .encode(&site, None)
        .expect_err("a site is not a plan row");
    assert_eq!(e.got, "p25_site");
    for c in s.classes() {
        for p in [
            &site,
            &EntryFields::P25Control {
                iden: 0,
                chan_no: 0,
            },
        ] {
            let own = c.decode(&[]);
            assert!(c.encode(&own, None).is_ok());
            assert_eq!(
                c.encode(p, Some(&[1, 2, 3])).is_ok(),
                *p == own || p.name() == own.name()
            );
        }
    }
    // kinds 2 and 3 refuse each other's and another kind's parameters
    let k2 = kind_codec(2, Family::Fork).unwrap();
    let k3 = kind_codec(3, Family::Fork).unwrap();
    assert_eq!(k2.encode(&k3.new_params(), None).unwrap_err().kind, 2);
    assert_eq!(k3.encode(&k2.new_params(), None).unwrap_err().kind, 3);
    assert!(
        k2.encode(&kind_codec(4, Family::Fork).unwrap().new_params(), None)
            .is_err()
    );
}

#[test]
fn nac_and_key_branches_by_hand() {
    let k2 = kind_codec(2, Family::Fork).unwrap();
    // NAC: bit 15 set with bits 12-14 clear is a value; any of 12-14 set reads as the default
    let blk = |rx: u16, tx: u16| {
        let mut b = vec![0u8; 8];
        b[1..3].copy_from_slice(&rx.to_le_bytes());
        b[3..5].copy_from_slice(&tx.to_le_bytes());
        b
    };
    let nacs = |b: &[u8]| match k2.decode(b) {
        Params::P25 { rx_nac, tx_nac, .. } => (rx_nac, tx_nac),
        _ => unreachable!(),
    };
    assert_eq!(nacs(&blk(0x8123, 0x8456)), (0x123, 0x456));
    assert_eq!(nacs(&blk(0x9123, 0x8456)), (0x293, 0x456)); // bit 12 set: not a value
    assert_eq!(nacs(&blk(0x0123, 0)), (0x293, 0x293)); // bit 15 clear
    assert_eq!(nacs(&blk(0x8F7F, 0x8F7E)), (0x293, 0x293)); // repeat-any / any collapse to the default
    assert_eq!(nacs(&blk(0x8F7E, 0)), (0xF7E, 0x293)); // RX any keeps; TX falls to the default
    assert_eq!(nacs(&blk(0x8123, 0)), (0x123, 0x123)); // TX follows RX
    // encode: the default is written as 0
    let enc = |rx: u16, tx: u16| {
        k2.encode(
            &Params::P25 {
                squelch: 0,
                rx_nac: rx,
                tx_nac: tx,
                aes: false,
                key_id: 0,
                des: false,
            },
            None,
        )
        .unwrap()
    };
    assert_eq!(&enc(0x293, 0x293)[1..5], [0, 0, 0, 0]);
    assert_eq!(&enc(0x123, 0x123)[1..5], [0x23, 0x81, 0, 0]);
    assert_eq!(&enc(0xF7E, 0x293)[1..5], [0x7E, 0x8F, 0, 0]);
    assert_eq!(&enc(0xF7E, 0x123)[1..5], [0x7E, 0x8F, 0x23, 0x81]);
    // encryption: bit 0 = keyed, bit 1 = DES; AES only when not DES; key read only when keyed
    for (flag, aes, des, key) in [
        (0u8, false, false, 0u16),
        (1, true, false, 0xBEEF),
        (3, false, true, 0xBEEF),
        (2, false, false, 0),
    ] {
        let mut b = blk(0, 0);
        b[5] = flag;
        b[6..8].copy_from_slice(&0xBEEFu16.to_le_bytes());
        match k2.decode(&b) {
            Params::P25 {
                aes: a,
                des: d,
                key_id,
                ..
            } => assert_eq!((a, d, key_id), (aes, des, key), "flag {flag}"),
            _ => unreachable!(),
        }
    }
    // kind 3: 3 bytes keyed, 1 otherwise, and a stale key is cleared when it was keyed and no longer is
    let k3 = kind_codec(3, Family::Fork).unwrap();
    let t = |f: bool, a: bool, d: bool, k: u16| Params::P25t {
        follow_all: f,
        aes: a,
        des: d,
        key_id: k,
    };
    assert_eq!(k3.encode(&t(false, false, false, 0), None).unwrap(), [0]);
    assert_eq!(
        k3.encode(&t(true, true, false, 0x1234), None).unwrap(),
        [3, 0x34, 0x12]
    );
    assert_eq!(
        k3.encode(&t(false, false, true, 0x1234), None).unwrap(),
        [6, 0x34, 0x12]
    );
    assert_eq!(
        k3.encode(&t(true, false, false, 9), Some(&[2, 0x34, 0x12]))
            .unwrap(),
        [1, 0, 0]
    );
    assert_eq!(
        k3.encode(&t(true, false, false, 9), Some(&[0, 0x34, 0x12]))
            .unwrap(),
        [1, 0x34, 0x12]
    );
}

#[test]
fn system_wildcards_and_entry_edges_by_hand() {
    let s = system_type(3, Family::Fork).unwrap();
    let sys = |b: &[u8]| match s.decode(b) {
        SysFields::P25 {
            wacn,
            sysid,
            cc_nac,
            roam_dbm,
            ..
        } => (wacn, sysid, cc_nac, roam_dbm),
        _ => unreachable!(),
    };
    let mut b = vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7E, 0x8F, 0, 0, 0x80];
    assert_eq!(sys(&b), (None, None, None, -128));
    b[0..5].copy_from_slice(&[0xDE, 0xBC, 0x0A, 0x23, 0x01]);
    assert_eq!(sys(&b), (Some(0xABCDE), Some(0x123), None, -128));
    assert_eq!(sys(&[0xFF, 0xFF, 0xFF]).0, None);
    assert_eq!(sys(&[0xFF, 0xFF]).0, Some(0)); // too short for a WACN: 0, not any
    let site = s.classes().iter().find(|c| c.cls == 1).unwrap();
    assert_eq!(
        site.decode(&[]),
        EntryFields::P25Site {
            rfss: None,
            site: None
        }
    );
    assert_eq!(
        site.decode(&[4]),
        EntryFields::P25Site {
            rfss: Some(4),
            site: None
        }
    );
    assert_eq!(
        site.decode(&[0xFF, 0]),
        EntryFields::P25Site {
            rfss: None,
            site: Some(0)
        }
    );
    let ctl = s.classes().iter().find(|c| c.cls == 0).unwrap();
    assert_eq!(
        ctl.decode(&[0x34, 0xF2]),
        EntryFields::P25Control {
            iden: 15,
            chan_no: 0x234
        }
    );
    let plan = s.classes().iter().find(|c| c.cls == 2).unwrap();
    let mut body = vec![0u8; 18];
    body[8..12].copy_from_slice(&(-5_000_000i32).to_le_bytes());
    body[16] = 1;
    match plan.decode(&body) {
        EntryFields::P25Plan {
            tx_offset_hz,
            tdma,
            slots,
            ..
        } => assert_eq!((tx_offset_hz, tdma, slots), (-5_000_000, true, 2)),
        _ => unreachable!(),
    }
    body[16] = 2; // only exactly 1 is TDMA
    body[17] = 4;
    match plan.decode(&body) {
        EntryFields::P25Plan { tdma, slots, .. } => assert_eq!((tdma, slots), (false, 2)),
        _ => unreachable!(),
    }
}
