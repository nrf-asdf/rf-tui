//! Replays conformance/codeplug/mode-vectors.json (mode-vectors.mjs, the web app's own mode modules): every kind's
//! decode, re-encode over the same prev, and encode of hand-picked params over a null / short / dirty prev.
use dm32_codeplug::Family;
use dm32_codeplug::modes::{
    KindCodec, M17Settings, NxdnSettings, Params, YsfSettings, bytes, kind_codec,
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

/// One side of a kind: decode a block to the JSON the generator wrote, encode that JSON back over a prev.
trait Side {
    fn decode(&self, b: &[u8]) -> Value;
    fn encode(&self, v: &Value, prev: Option<&[u8]>) -> Option<Vec<u8>>;
}

struct Mode(&'static dyn KindCodec);

impl Side for Mode {
    fn decode(&self, b: &[u8]) -> Value {
        serde_json::to_value(self.0.decode(b)).unwrap()
    }
    fn encode(&self, v: &Value, prev: Option<&[u8]>) -> Option<Vec<u8>> {
        let p: Params = serde_json::from_value(v.clone()).unwrap();
        Some(self.0.encode(&p, prev).unwrap())
    }
}

macro_rules! settings_side {
    ($name:ident, $ty:ty) => {
        struct $name;
        impl Side for $name {
            fn decode(&self, b: &[u8]) -> Value {
                serde_json::to_value(<$ty>::decode(b)).unwrap()
            }
            fn encode(&self, v: &Value, prev: Option<&[u8]>) -> Option<Vec<u8>> {
                serde_json::from_value::<$ty>(v.clone())
                    .unwrap()
                    .encode(prev)
            }
        }
    };
}
settings_side!(NxdnS, NxdnSettings);
settings_side!(M17S, M17Settings);
settings_side!(YsfS, YsfSettings);

fn side(kind: &str) -> Box<dyn Side> {
    let mode =
        |id: u8| -> Box<dyn Side> { Box::new(Mode(kind_codec(id, Family::Fork).expect("kind"))) };
    match kind {
        "am" => mode(5),
        "m17" => mode(7),
        "dstar" => mode(9),
        "ysf" => mode(6),
        "nxdn" => mode(4),
        "nxdn_s" => mode(8),
        "nxdn_settings" => Box::new(NxdnS),
        "m17_settings" => Box::new(M17S),
        "ysf_settings" => Box::new(YsfS),
        k => panic!("unknown vector kind {k}"),
    }
}

/// The decoded JSON as the mode enum spells it: the kind rides in as the serde tag.
fn tagged(kind: &str, decoded: &Value) -> Value {
    if kind.ends_with("_settings") {
        return decoded.clone();
    }
    let mut v = decoded.clone();
    v["kind"] = json!(kind);
    v
}

#[test]
fn replays_every_vector() {
    let d = doc();
    let vectors = d["vectors"].as_array().unwrap();
    assert_eq!(vectors.len() as u64, d["count"].as_u64().unwrap());
    let (mut n_dec, mut n_re, mut n_enc) = (0, 0, 0);
    for (i, v) in vectors.iter().enumerate() {
        let kind = v["kind"].as_str().unwrap();
        if kind.starts_with("p25") || kind.starts_with("t3") {
            continue; // replayed by modes_p25.rs / modes_t3.rs
        }
        let op = v["op"].as_str().unwrap();
        let s = side(kind);
        let want = tagged(kind, &v["decoded"]);
        let ctx = format!(
            "vector {i} {kind} {op} input {} prev {}",
            v["input_hex"], v["prev_hex"]
        );
        match op {
            "decode" => {
                let input = opt_bytes(&v["input_hex"]).unwrap();
                assert_eq!(s.decode(&input), want, "{ctx}");
                n_dec += 1;
            }
            "reencode" | "encode" => {
                let prev = opt_bytes(&v["prev_hex"]);
                if op == "reencode" {
                    // the input block is the prev, and decoding it gives the params being encoded
                    let input = opt_bytes(&v["input_hex"]).unwrap();
                    assert_eq!(s.decode(&input), want, "{ctx}");
                    n_re += 1;
                } else {
                    n_enc += 1;
                }
                let got = s.encode(&want, prev.as_deref()).map(|b| hex(&b));
                assert_eq!(got.as_deref(), v["encoded_hex"].as_str(), "{ctx}");
            }
            o => panic!("unknown op {o}"),
        }
    }
    eprintln!("{n_dec} decode, {n_re} reencode, {n_enc} encode vectors");
    assert!(n_dec > 500 && n_re > 500 && n_enc > 500);
}

#[test]
fn registry_matches_the_web_app() {
    let d = doc();
    for (name, row) in d["registry"].as_object().unwrap() {
        if name.starts_with("p25") || name == "t3" {
            continue; // modes_p25.rs / modes_t3.rs
        }
        let id = row["id"].as_u64().unwrap() as u8;
        let c = kind_codec(id, Family::Fork).unwrap_or_else(|| panic!("no codec for {name}"));
        assert_eq!(c.id(), id, "{name}");
        assert_eq!(c.own_freqs(), row["own_freqs"].as_bool().unwrap(), "{name}");
        assert_eq!(
            c.default_tx(),
            row["default_tx"].as_bool().unwrap(),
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
    // kinds not ported here have no codec yet
    for id in [0u8, 10, 255] {
        assert!(kind_codec(id, Family::Fork).is_none(), "{id}");
    }
}

#[test]
fn byte_readers_read_zero_past_the_end() {
    let b = [0x80u8, 0x01, 0x02, 0x03];
    assert_eq!(bytes::u8(&b, 3), 3);
    assert_eq!(bytes::u8(&b, 4), 0);
    assert_eq!(bytes::u16(&b, 2), 0x0302);
    assert_eq!(bytes::u16(&b, 3), 0);
    assert_eq!(bytes::u24(&b, 1), 0x030201);
    assert_eq!(bytes::u24(&b, 2), 0);
    assert_eq!(bytes::u32(&b, 0), 0x0302_0180);
    assert_eq!(bytes::u32(&b, 1), 0);
    assert_eq!(bytes::s8(&b, 0), -128);
    assert_eq!(bytes::s8(&b, 9), 0);
    assert_eq!(bytes::grow(None, 3), vec![0, 0, 0]);
    assert_eq!(bytes::grow(Some(&[1, 2, 3, 4]), 2), vec![1, 2, 3, 4]);
    assert_eq!(bytes::grow(Some(&[1]), 3), vec![1, 0, 0]);
}

#[test]
fn validate_ports_the_kind_checks() {
    use dm32_codeplug::modes::{KindCtx, Level, Problem};
    let mut rec = dm32_codeplug::records::blank_channel();
    let f = dm32_codeplug::fields::freq_encode(146_520_000); // a valid frequency, so the record decodes
    rec[0x10..0x14].copy_from_slice(&f);
    rec[0x14..0x18].copy_from_slice(&f);
    let ch =
        dm32_codeplug::records::decode_channel(1, &rec, Family::Fork).expect("channel decodes");
    let run = |id: u8, v: Value| {
        let p: Params = serde_json::from_value(v).unwrap();
        let mut out: Vec<Problem> = Vec::new();
        kind_codec(id, Family::Fork)
            .unwrap()
            .validate(&ch, &p, &KindCtx::default(), &mut out);
        out.iter()
            .map(|p| (p.level, p.field, p.code))
            .collect::<Vec<_>>()
    };
    // NXDN: a DMR ID override above the unit range warns, at the range's edge it does not
    let nxdn = |id: u32, kind: u8, v: Value| {
        let mut rec = dm32_codeplug::records::blank_channel();
        let f = dm32_codeplug::fields::freq_encode(146_520_000);
        rec[0x10..0x14].copy_from_slice(&f);
        rec[0x14..0x18].copy_from_slice(&f);
        let mut c = dm32_codeplug::records::decode_channel(1, &rec, Family::Fork).unwrap();
        c.dmr_id_override = Some(id);
        let p: Params = serde_json::from_value(v).unwrap();
        let mut out = Vec::new();
        kind_codec(kind, Family::Fork)
            .unwrap()
            .validate(&c, &p, &KindCtx::default(), &mut out);
        out
    };
    let n4 = json!({"kind":"nxdn","rate9600":true,"squelch":0,"rx_ran":0,"tx_ran":1,"aes":false,"key_id":0});
    let n8 =
        json!({"kind":"nxdn_s","rate9600":true,"squelch":0,"rx_ran":0,"tx_ran":1,"key_id":null});
    for (k, v) in [(4u8, n4), (8, n8)] {
        let got = nxdn(65520, k, v.clone());
        assert_eq!(got.len(), 1);
        assert_eq!(
            (got[0].level, got[0].field, got[0].code),
            (Level::Warn, "dmrId", "nxdn_unit_range")
        );
        assert_eq!(got[0].extra, vec![("max", 65519)]);
        assert!(nxdn(65519, k, v).is_empty());
    }
    let w = Level::Warn;
    let e = Level::Error;
    assert_eq!(
        run(7, json!({"kind":"m17","can":0,"dest":"bad!"})),
        [(w, "dest", "m17_call_chars")]
    );
    assert!(run(7, json!({"kind":"m17","can":0,"dest":"ALL"})).is_empty());
    assert_eq!(
        run(
            6,
            json!({"kind":"ysf","dt":0,"narrow":true,"rx_dgid":0,"tx_dgid":0,"dest":"TOOLONGDEST1"})
        ),
        [(w, "dest", "ysf_dest_chars")]
    );
    assert_eq!(
        run(
            9,
            json!({"kind":"dstar","ur":"bad!","rpt1":"DB0ABC B","rpt2":""})
        ),
        [(e, "ur", "dstar_ur_chars"), (e, "rpt2", "dstar_route_pair")]
    );
    assert_eq!(
        run(
            9,
            json!({"kind":"dstar","ur":"CQCQCQ","rpt1":"W1AWXYZ G","rpt2":"DB0ABC B"})
        ),
        [(e, "rpt1", "dstar_rpt_format")]
    );
    assert!(
        run(
            9,
            json!({"kind":"dstar","ur":"CQCQCQ","rpt1":"DB0ABC B","rpt2":"DB0ABC G"})
        )
        .is_empty()
    );
}

#[test]
fn mismatched_params_are_an_error_never_bytes() {
    let all: Vec<Params> = [4u8, 5, 6, 7, 8, 9]
        .iter()
        .map(|&id| kind_codec(id, Family::Fork).unwrap().new_params())
        .collect();
    for id in [4u8, 5, 6, 7, 8, 9] {
        let c = kind_codec(id, Family::Fork).unwrap();
        for p in &all {
            // with and without a prev: a mismatch is an Err either way, never bytes
            assert_eq!(
                c.encode(p, None).is_ok(),
                *p == c.new_params(),
                "kind {id} prev None"
            );
            let r = c.encode(p, Some(&[1, 2, 3]));
            if *p == c.new_params() {
                assert!(r.is_ok(), "kind {id} refuses its own params");
            } else {
                let e = r.expect_err("a foreign variant must not encode");
                assert_eq!(e.kind, id);
                assert_eq!(e.got, p.name());
                assert_eq!(
                    e.to_string(),
                    format!("kind {id} cannot encode {} parameters", p.name())
                );
            }
        }
    }
}
