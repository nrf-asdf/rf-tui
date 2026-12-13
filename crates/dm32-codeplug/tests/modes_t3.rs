//! Tier III: kind 1, system type 1 (the 39-byte block), entry class 0 (control channel colour code) and the secret
//! codec (K + PSN), replayed from conformance/codeplug/mode-vectors.json (the web app's own mode_t3.js), plus hand
//! tests. Every key here is FAKE: K is an A5 5A pattern, the PSN 0x123456.
use dm32_codeplug::Family;
use dm32_codeplug::modes::t3::{self, T3Category};
use dm32_codeplug::modes::{
    EntryFields, EntryRef, Level, Params, Problem, Secret, SysFields, kind_codec, system_type,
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

const FAKE_K: [u8; 16] = [
    0xA5, 0x5A, 0xA5, 0x5A, 0xA5, 0x5A, 0xA5, 0x5A, 0xA5, 0x5A, 0xA5, 0x5A, 0xA5, 0x5A, 0xA5, 0x5A,
];
const FAKE_PSN: u32 = 0x123456;

fn t3sys() -> &'static dyn dm32_codeplug::modes::SystemType {
    system_type(1, Family::Fork).unwrap()
}

fn class0() -> &'static dm32_codeplug::modes::EntryClass {
    &t3sys().classes()[0]
}

fn decode(kind: &str, b: &[u8]) -> Value {
    match kind {
        "t3" => serde_json::to_value(kind_codec(1, Family::Fork).unwrap().decode(b)).unwrap(),
        "t3_system" => serde_json::to_value(t3sys().decode(b)).unwrap(),
        "t3_channel" => serde_json::to_value(class0().decode(b)).unwrap(),
        k => panic!("unknown vector kind {k}"),
    }
}

fn encode(kind: &str, v: &Value, prev: Option<&[u8]>) -> Vec<u8> {
    match kind {
        "t3" => {
            let p: Params = serde_json::from_value(v.clone()).unwrap();
            kind_codec(1, Family::Fork)
                .unwrap()
                .encode(&p, prev)
                .unwrap()
        }
        "t3_system" => {
            let f: SysFields = serde_json::from_value(v.clone()).unwrap();
            t3sys().encode(&f, prev).unwrap()
        }
        "t3_channel" => {
            let e: EntryFields = serde_json::from_value(v.clone()).unwrap();
            class0().encode(&e, prev).unwrap()
        }
        k => panic!("unknown vector kind {k}"),
    }
}

fn tagged(kind: &str, decoded: &Value) -> Value {
    let mut v = decoded.clone();
    match kind {
        "t3" => v["kind"] = json!("t3"),
        "t3_system" => v["system"] = json!("t3"),
        "t3_channel" => v["entry"] = json!("t3_channel"),
        _ => {}
    }
    v
}

#[test]
fn replays_every_t3_vector() {
    let d = doc();
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for (i, v) in d["vectors"].as_array().unwrap().iter().enumerate() {
        let kind = v["kind"].as_str().unwrap();
        if !matches!(kind, "t3" | "t3_system" | "t3_channel") {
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
                let got = hex(&encode(kind, &want, prev.as_deref()));
                assert_eq!(Some(got.as_str()), v["encoded_hex"].as_str(), "{ctx}");
            }
            o => panic!("unknown op {o}"),
        }
    }
    eprintln!("{counts:?}");
    for k in ["t3", "t3_system", "t3_channel"] {
        for op in ["decode", "reencode", "encode"] {
            assert!(
                counts.get(&format!("{k}/{op}")).copied().unwrap_or(0) >= 6,
                "{k}/{op}"
            );
        }
    }
}

#[test]
fn replays_every_secret_vector() {
    let d = doc();
    let codec = t3sys().secret().expect("type 1 has a secret");
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for (i, v) in d["vectors"].as_array().unwrap().iter().enumerate() {
        if v["kind"] != "t3_secret" {
            continue;
        }
        let op = v["op"].as_str().unwrap();
        *counts.entry(op.to_string()).or_default() += 1;
        let ctx = format!("secret vector {i} {op}");
        match op {
            "decode" => {
                let got = codec.decode(&unhex(v["input_hex"].as_str().unwrap()));
                match (&v["decoded"], got) {
                    (Value::Null, None) => {}
                    (w, Some(s)) => {
                        // a bool, never the pair: a failure must not print the key
                        assert!(
                            hex(s.expose_key()) == w["key"].as_str().unwrap().to_lowercase(),
                            "{ctx}: the decoded key differs"
                        );
                        assert!(
                            u64::from(s.psn()) == w["psn"].as_u64().unwrap(),
                            "{ctx}: the decoded PSN differs"
                        );
                    }
                    (w, g) => panic!("{ctx}: want some={} got some={}", !w.is_null(), g.is_some()),
                }
            }
            "encode" => {
                let k = v["decoded"]["key"].as_str().unwrap();
                let psn = v["decoded"]["psn"].as_u64().unwrap() as u32;
                let s = codec.parse(k, psn).expect(&ctx);
                let prev = opt_bytes(&v["prev_hex"]);
                let got = hex(&codec.encode(&s, prev.as_deref()));
                assert!(
                    Some(got.as_str()) == v["encoded_hex"].as_str(),
                    "{ctx}: the encoded record differs"
                );
            }
            "valid" => {
                let k = v["decoded"]["key"].as_str().unwrap();
                let want = v["valid"].as_bool().unwrap();
                // a PSN that is not a whole number is never valid
                let psn = v["decoded"]["psn"].as_i64();
                assert_eq!(psn.is_some_and(|p| codec.valid(k, p)), want, "{ctx}");
                if let Some(p) = psn.filter(|p| (0..=0xFFFF_FFFF).contains(p)) {
                    assert_eq!(codec.parse(k, p as u32).is_some(), want, "{ctx}");
                }
            }
            o => panic!("unknown op {o}"),
        }
    }
    eprintln!("{counts:?}");
    assert!(counts["decode"] > 20 && counts["encode"] > 100 && counts["valid"] >= 10);
}

#[test]
fn identity_and_model_limits_match_the_web_app() {
    let d = doc();
    let mut n = 0;
    for v in d["vectors"].as_array().unwrap() {
        if v["kind"] != "t3_identity" {
            continue;
        }
        n += 1;
        let m = &v["decoded"];
        let model = m["model"].as_u64().unwrap() as u8;
        assert_eq!(
            u64::from(t3::net_max(model)),
            m["net_max"].as_u64().unwrap()
        );
        assert_eq!(
            u64::from(t3::site_max(model)),
            m["site_max"].as_u64().unwrap()
        );
        let mut f = t3sys().new_fields();
        if let SysFields::T3 { model: fm, net, .. } = &mut f {
            (*fm, *net) = (model, 3);
        }
        assert_eq!(t3::identity(&f), m["text_a"].as_str().unwrap());
        if let SysFields::T3 { category, .. } = &mut f {
            *category = T3Category::B;
        }
        assert_eq!(t3::identity(&f), m["text_b"].as_str().unwrap());
    }
    assert_eq!(n, 7);
}

#[test]
fn registry_matches_the_web_app() {
    let d = doc();
    let row = &d["registry"]["t3"];
    let c = kind_codec(1, Family::Fork).unwrap();
    assert_eq!(c.id(), 1);
    assert_eq!(c.own_freqs(), row["own_freqs"].as_bool().unwrap());
    assert_eq!(c.default_tx(), row["default_tx"].as_bool().unwrap());
    assert_eq!(c.rx_key_only(), row["rx_key_only"].as_bool().unwrap());
    assert_eq!(
        serde_json::to_value(c.new_params()).unwrap(),
        tagged("t3", &row["new_params"])
    );
    assert_eq!(
        hex(&c.encode(&c.new_params(), None).unwrap()),
        row["new_params_encoded_hex"].as_str().unwrap()
    );
    // the flag bit and record fields, for every ported kind, against the JS
    for (name, id) in [
        ("am", 5u8),
        ("m17", 7),
        ("dstar", 9),
        ("ysf", 6),
        ("nxdn", 4),
        ("nxdn_s", 8),
        ("p25", 2),
        ("p25t", 3),
        ("t3", 1),
    ] {
        let row = &d["registry"][name];
        let c = kind_codec(id, Family::Fork).unwrap();
        let want: Vec<&str> = row["record_fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap())
            .collect();
        assert_eq!(c.record_fields(), want.as_slice(), "{name}");
        assert_eq!(
            u64::from(c.flags().no_fallback),
            row["no_fallback"].as_u64().unwrap(),
            "{name}"
        );
    }
    assert_eq!(c.flags().no_fallback, 0x10);
    assert!(c.record_fields().contains(&"acceptBadCrc"));

    let row = &d["system_registry"]["t3"];
    let s = t3sys();
    assert_eq!(s.id(), row["id"].as_u64().unwrap() as u8);
    assert_eq!(s.id_len(), row["id_len"].as_u64().unwrap() as u8);
    assert_eq!(s.default_tx(), row["default_tx"].as_bool().unwrap());
    assert_eq!(
        serde_json::to_value(s.new_fields()).unwrap(),
        tagged("t3_system", &row["new_fields"])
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
    assert_eq!(s.owned_keys(7), [0x0807, 0x0907]);
    let want = &row["classes"][0];
    let c = class0();
    assert_eq!(row["classes"].as_array().unwrap().len(), s.classes().len());
    assert_eq!(
        (u64::from(c.cls), c.name, c.group, c.control),
        (
            want["cls"].as_u64().unwrap(),
            want["name"].as_str().unwrap(),
            want["group"].as_bool().unwrap(),
            want["control"].as_bool().unwrap()
        )
    );
}

fn fields(f: impl FnOnce(&mut Vec<(&'static str, Value)>)) -> SysFields {
    let mut base = serde_json::to_value(t3sys().new_fields()).unwrap();
    let mut over = Vec::new();
    f(&mut over);
    for (k, v) in over {
        base[k] = v;
    }
    serde_json::from_value(base).unwrap()
}

#[test]
fn block_layout_by_hand() {
    let s = t3sys();
    // category: written 1 for A and 2 for B; read 2 as B, anything else A
    let b = s
        .encode(&fields(|o| o.push(("category", json!("b")))), None)
        .unwrap();
    assert_eq!(b[3], 2);
    let a = s.encode(&fields(|_| {}), None).unwrap();
    assert_eq!(a[3], 1);
    for (byte, want) in [(0u8, "a"), (1, "a"), (2, "b"), (3, "a"), (0xFF, "a")] {
        let mut blk = vec![0u8; 39];
        blk[3] = byte;
        assert_eq!(
            serde_json::to_value(s.decode(&blk)).unwrap()["category"],
            want
        );
    }
    // bytes 23..39 are zeroed before the sites are written: a dirty prev does not leak through
    let dirty = vec![0xEEu8; 46];
    let b = s
        .encode(
            &fields(|o| o.push(("sites", json!([0x0102, 0x0304])))),
            Some(&dirty),
        )
        .unwrap();
    assert_eq!(&b[22..28], [2, 2, 1, 4, 3, 0]);
    assert!(b[27..39].iter().all(|x| *x == 0));
    assert_eq!(&b[39..], [0xEE; 7], "bytes past the block are kept");
    // at most 8 sites are stored; the count byte says 8
    let nine: Vec<u16> = (1..=9).collect();
    let b = s
        .encode(&fields(|o| o.push(("sites", json!(nine)))), None)
        .unwrap();
    assert_eq!(b[22], 8);
    assert_eq!(u16::from_le_bytes([b[37], b[38]]), 8);
    // a count byte above 8 reads 8 sites
    let mut blk = vec![0u8; 39];
    blk[22] = 200;
    for (i, c) in blk[23..39].iter_mut().enumerate() {
        *c = i as u8 + 1;
    }
    assert_eq!(
        serde_json::to_value(s.decode(&blk)).unwrap()["sites"]
            .as_array()
            .unwrap()
            .len(),
        8
    );
    // plan separation is 3 bits, power save 0..=7 on write and 0 on read above 7
    let b = s
        .encode(&fields(|o| o.push(("plan_sep", json!(0x0F)))), None)
        .unwrap();
    assert_eq!(b[14], 7);
    let b = s
        .encode(&fields(|o| o.push(("power_save", json!(9)))), None)
        .unwrap();
    assert_eq!(b[21], 1);
    let mut blk = vec![0u8; 39];
    blk[21] = 8;
    assert_eq!(
        serde_json::to_value(s.decode(&blk)).unwrap()["power_save"],
        0
    );
    blk[21] = 7;
    assert_eq!(
        serde_json::to_value(s.decode(&blk)).unwrap()["power_save"],
        7
    );
    // leave dBm is signed
    let b = s
        .encode(&fields(|o| o.push(("leave_dbm", json!(-100)))), None)
        .unwrap();
    assert_eq!(b[20], 156);
    assert_eq!(
        serde_json::to_value(s.decode(&b)).unwrap()["leave_dbm"],
        -100
    );
    // unknown option bits are kept; the known ones follow the fields
    let mut prev = vec![0u8; 39];
    prev[5] = 0xFD;
    prev[6] = 0xEF;
    let b = s.encode(&fields(|_| {}), Some(&prev)).unwrap();
    // only private_calls (0x0020) is on; the unknown bits 0x0001 and 0x0800 and 0x2000.. stay
    assert_eq!(
        u16::from_le_bytes([b[5], b[6]]),
        (0xEFFD & !0x17FE) | 0x0020
    );
    // the model and plan flags keep the bits around them
    prev[0] = 0xFC;
    prev[15] = 0xFC;
    let b = s
        .encode(
            &fields(|o| {
                o.push(("model", json!(2)));
                o.push(("plan_no_learn", json!(true)));
            }),
            Some(&prev),
        )
        .unwrap();
    assert_eq!((b[0], b[15]), (0xFE, 0xFE));
}

#[test]
fn control_channel_cc_is_ff_for_the_systems_own() {
    let c = class0();
    let cc = |b: &[u8]| serde_json::to_value(c.decode(b)).unwrap()["cc"].clone();
    assert_eq!(cc(&[0; 10]), Value::Null); // too short
    let mut body = vec![0u8; 11];
    assert_eq!(cc(&body), json!(0));
    body[10] = 0xFF;
    assert_eq!(cc(&body), Value::Null);
    body[10] = 0x1F;
    assert_eq!(cc(&body), json!(15));
    let enc = |cc: Option<u8>, prev: Option<&[u8]>| {
        c.encode(&EntryFields::T3Channel { cc }, prev).unwrap()
    };
    assert_eq!(enc(None, None)[10], 0xFF);
    assert_eq!(enc(Some(5), None)[10], 5);
    assert_eq!(
        enc(Some(0xFF), None)[10],
        15,
        "a cc is masked, not mistaken for 'own'"
    );
    assert_eq!(
        enc(Some(0), Some(&[7; 14]))[..],
        [7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 0, 7, 7, 7]
    );
    assert!(!c.group && c.control);
}

#[test]
fn kind_one_returns_prev_untouched() {
    let k = kind_codec(1, Family::Fork).unwrap();
    let p = k.new_params();
    assert_eq!(p, Params::T3 {});
    assert_eq!(k.encode(&p, None).unwrap(), Vec::<u8>::new());
    assert_eq!(k.encode(&p, Some(&[9, 8, 7])).unwrap(), [9, 8, 7]);
    assert_eq!(k.decode(&[1, 2, 3]), Params::T3 {});
    assert_eq!(
        k.encode(&kind_codec(5, Family::Fork).unwrap().new_params(), None)
            .unwrap_err()
            .kind,
        1
    );
    assert!(
        k.encode(
            &kind_codec(3, Family::Fork).unwrap().new_params(),
            Some(&[1])
        )
        .is_err()
    );
}

#[test]
fn secret_psn_zero_is_exactly_16_bytes() {
    let codec = t3sys().secret().unwrap();
    let long = [0x77u8; 30];
    let zero = Secret::new(FAKE_K, 0).unwrap();
    assert!(codec.encode(&zero, Some(&long)) == FAKE_K);
    assert_eq!(codec.encode(&zero, None).len(), 16);
    let with = Secret::new(FAKE_K, FAKE_PSN).unwrap();
    let b = codec.encode(&with, None);
    assert_eq!(b.len(), 19);
    assert_eq!(&b[16..], [0x12, 0x34, 0x56]);
    // over a long prev, bytes past the PSN are kept; a short prev is ignored
    let b = codec.encode(&with, Some(&long));
    assert_eq!((b.len(), b[19]), (30, 0x77));
    assert_eq!(codec.encode(&with, Some(&[0x77; 18])).len(), 19);
    // reading: under 16 is none, 16..19 has no PSN
    assert!(codec.decode(&FAKE_K[..15]).is_none());
    assert_eq!(codec.decode(&FAKE_K).unwrap().psn(), 0);
    assert_eq!(codec.decode(&b).unwrap().psn(), FAKE_PSN);
    assert!(codec.decode(&b).unwrap().expose_key() == &FAKE_K);
    // a PSN over 24 bits is not a secret
    assert!(Secret::new(FAKE_K, 0x100_0000).is_none());
    assert!(Secret::new(FAKE_K, 0xFF_FFFF).is_some());
}

#[test]
fn key_bytes_never_reach_debug() {
    let s = Secret::new(FAKE_K, FAKE_PSN).unwrap();
    let f = fields(|o| {
        o.push(("net", json!(7)));
        o.push(("sites", json!([2, 3])));
    });
    let e = EntryFields::T3Channel { cc: Some(3) };
    let texts = [
        format!("{s:?}"),
        format!("{s:#?}"),
        format!("{:?}", Some(s.clone())),
        format!("{:?}", t3sys().secret().map(|c| c.decode(&FAKE_K))),
        format!("{f:?}"),
        format!("{e:?}"),
    ];
    for t in &texts {
        for needle in [
            "165", "0xa5", "0xA5", "a5", "A5", "1193046", "123456", "0x5a", "[90",
        ] {
            assert!(!t.contains(needle), "debug text leaked {needle:?}");
        }
    }
    assert!(texts[0].contains("<redacted>"));
    // `Secret` has no `Display` either: `format!("{s}")` does not compile, which is the check (a test cannot assert it)
}

fn err_codes(out: &[Problem]) -> Vec<(Level, &'static str, &'static str)> {
    out.iter().map(|p| (p.level, p.field, p.code)).collect()
}

fn eref(control: bool) -> EntryRef {
    EntryRef {
        cls: 0,
        group: 0,
        control,
    }
}

#[test]
fn validate_checks() {
    let s = t3sys();
    let run = |f: &SysFields, e: &[EntryRef]| {
        let mut out = Vec::new();
        s.validate(f, 0, e, &mut out);
        out
    };
    assert!(run(&s.new_fields(), &[]).is_empty());
    // net: tiny holds 9 bits, huge 2
    let net = |model: u8, net: u16| {
        fields(|o| {
            o.push(("model", json!(model)));
            o.push(("net", json!(net)));
        })
    };
    assert!(run(&net(0, 511), &[]).is_empty());
    assert_eq!(
        run(&net(0, 512), &[]),
        vec![Problem::err("net", "t3_net_range").with("max", 511)]
    );
    assert!(run(&net(3, 3), &[]).is_empty());
    assert_eq!(
        run(&net(3, 4), &[]),
        vec![Problem::err("net", "t3_net_range").with("max", 3)]
    );
    assert_eq!(
        run(&net(1, 128), &[]),
        vec![Problem::err("net", "t3_net_range").with("max", 127)]
    );
    // sites: at most 8, and each within the model's site bits (tiny 3 bits.. huge 10 bits => 2^(12-bits)-1)
    let sites = |model: u8, v: Vec<u16>| {
        fields(|o| {
            o.push(("model", json!(model)));
            o.push(("sites", json!(v)));
        })
    };
    assert!(run(&sites(0, vec![0, 7, 1, 2, 3, 4, 5, 6]), &[]).is_empty());
    assert_eq!(
        run(&sites(0, vec![0; 9]), &[]),
        vec![
            Problem::err("sites", "too_many")
                .with("max", 8)
                .with("count", 9)
        ]
    );
    assert_eq!(
        run(&sites(0, vec![8]), &[]),
        vec![Problem::err("sites", "range").with("min", 0).with("max", 7)]
    );
    assert!(run(&sites(3, vec![1023]), &[]).is_empty());
    assert_eq!(
        run(&sites(3, vec![1024]), &[]),
        vec![
            Problem::err("sites", "range")
                .with("min", 0)
                .with("max", 1023)
        ]
    );
    // both site problems at once, in the JS's order
    assert_eq!(
        err_codes(&run(&sites(0, vec![9; 9]), &[])),
        [
            (Level::Error, "sites", "too_many"),
            (Level::Error, "sites", "range")
        ]
    );
    // more than 4 control channels warn
    let ctl = |n: usize| (0..n).map(|_| eref(true)).collect::<Vec<_>>();
    assert!(run(&s.new_fields(), &ctl(4)).is_empty());
    assert_eq!(
        run(&s.new_fields(), &ctl(5)),
        vec![Problem::warn("entries", "t3_ctrl_extra").with("max", 4)]
    );
    // non-control entries are not counted
    let mut many = ctl(4);
    many.extend((0..9).map(|_| eref(false)));
    assert!(run(&s.new_fields(), &many).is_empty());
    // another type's fields report nothing
    assert!(run(&system_type(3, Family::Fork).unwrap().new_fields(), &ctl(9)).is_empty());
    // the ID check is the header's ownId, passed to validate and run last
    let mut out = Vec::new();
    s.validate(&s.new_fields(), 16_776_415, &[], &mut out);
    assert!(out.is_empty());
    s.validate(&s.new_fields(), 16_776_416, &ctl(5), &mut out);
    assert_eq!(
        out.iter().map(|p| p.code).collect::<Vec<_>>(),
        ["t3_ctrl_extra", "range"],
        "ownId is checked after the control channels"
    );
    let mut out = Vec::new();
    t3::own_id_range(16_776_415, &mut out);
    assert!(out.is_empty());
    t3::own_id_range(16_776_416, &mut out);
    assert_eq!(
        out,
        vec![
            Problem::err("ownId", "range")
                .with("min", 0)
                .with("max", 16_776_415)
        ]
    );
}

#[test]
fn text_key_validity() {
    let c = t3sys().secret().unwrap();
    let k = "a55aa55aa55aa55aa55aa55aa55aa55a";
    assert!(c.valid(k, 0));
    assert!(c.valid(&k.to_uppercase(), 0xFF_FFFF));
    assert!(c.valid("A5:5A-a5 5a a55aa55aa55aa55aa55aa55a", 1));
    assert!(!c.valid(&k[1..], 0));
    assert!(!c.valid(&format!("{k}00"), 0));
    assert!(!c.valid(k, -1));
    assert!(!c.valid(k, 0x100_0000));
    assert!(!c.valid("", 0));
    let s = c.parse("A5:5A-a5 5a a55aa55aa55aa55aa55aa55a", 9).unwrap();
    assert!(s.expose_key() == &FAKE_K);
    assert!(c.parse("nope", 0).is_none());
}

#[test]
fn foreign_fields_are_an_error_never_bytes() {
    let one = t3sys();
    let three = system_type(3, Family::Fork).unwrap();
    let t3f = one.new_fields();
    let p25f = three.new_fields();
    let e = one
        .encode(&p25f, None)
        .expect_err("type 1 refuses P25 fields");
    assert_eq!(e.got, "p25");
    assert!(e.owner.contains('1'));
    let e = three
        .encode(&t3f, None)
        .expect_err("type 3 refuses T3 fields");
    assert_eq!(e.got, "t3");
    assert!(e.owner.contains('3'));
    assert!(one.encode(&p25f, Some(&[0; 39])).is_err());
    assert!(three.encode(&t3f, Some(&[0; 10])).is_err());
    assert!(one.encode(&t3f, None).is_ok() && three.encode(&p25f, None).is_ok());
    // entry classes refuse each other's bodies too
    let ctl = &one.classes()[0];
    for c in three.classes() {
        assert!(
            c.encode(&EntryFields::T3Channel { cc: None }, None)
                .is_err(),
            "{}",
            c.name
        );
        assert!(ctl.encode(&c.decode(&[]), None).is_err());
    }
}
