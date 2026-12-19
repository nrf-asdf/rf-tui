//! `validate` and `encode_checked` (stage 3b Task 7), held to the web app's own `validate()`.
//!
//! Every case of conformance/codeplug/validate-cases.json is a base image, a list of ops (the vocabulary of
//! conformance/validate-cases.mjs, interpreted again below on the Rust model), the options and the exact problem list
//! the web app returned, with the English line its Problems tab shows. The Rust list must equal it, order included.
//!
//! Every key here is FAKE. No test compares an image, an area or key bytes with `assert_eq!` (it would print them):
//! `assert!(a == b, ..)` with offsets only.
use dm32_codeplug::Family;
use std::collections::BTreeSet;

use dm32_codeplug::fields::Tone;
use dm32_codeplug::image::Image;
use dm32_codeplug::keyring::{Key, KeyAlg, redacted};
use dm32_codeplug::model::{Codeplug, decode};
use dm32_codeplug::modes::{EntryFields, Params, SysFields, system_type};
use dm32_codeplug::raw::{self, Number};
use dm32_codeplug::records::{
    AprsConfig, CallType, Contact, DtmfContact, RxList, Zone, blank_channel, decode_channel,
};
use dm32_codeplug::systems::{Entry, EntryFreq, FallbackRef, System};
use dm32_codeplug::tags::Kind;
use dm32_codeplug::validate::{
    AreaValue, EncodeRefused, Extras, Level, Problem, SigRecord, ValidateOpts, encode_checked,
    message, validate, validate_with,
};
use serde_json::{Value, json};

mod common;
use common::canon;

const CASES: &str = include_str!("../../../conformance/codeplug/validate-cases.json");
const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const MODES_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

fn cases() -> Vec<Value> {
    let all: Value = serde_json::from_str(CASES).unwrap();
    all["cases"].as_array().unwrap().clone()
}

fn case(name: &str) -> Value {
    cases()
        .into_iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no validate case {name}"))
}

fn h(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn base_image(base: &Value) -> Image {
    match base.as_str() {
        Some("blank") => Image::blank(),
        Some("corpus") => Image::from_bytes(CORPUS),
        Some("modes-corpus") => Image::from_bytes(MODES_CORPUS),
        _ => {
            let mut img = Image::blank();
            for r in base["patch"].as_array().expect("a patch") {
                let (off, v) = (r[0].as_u64().unwrap() as usize, h(r[1].as_str().unwrap()));
                img.bytes_mut()[off..off + v.len()].copy_from_slice(&v);
            }
            img
        }
    }
}

// --- the ops, on the Rust model ---

fn tone(v: &Value) -> Tone {
    if v.is_null() || v == "none" {
        return Tone::None;
    }
    if let Some(t) = v.get("ctcss") {
        return Tone::Ctcss(t.as_u64().unwrap() as u16);
    }
    Tone::Dcs {
        code: v["dcs"]["code"].as_u64().unwrap() as u16,
        inverted: v["dcs"]["inverted"].as_bool().unwrap(),
    }
}

/// JS `newChannel` with the fields the ops set.
fn new_channel(f: &Value) -> dm32_codeplug::records::Channel {
    let mut rec = blank_channel();
    let hz = dm32_codeplug::fields::freq_encode(446_006_250);
    rec[0x10..0x14].copy_from_slice(&hz);
    rec[0x14..0x18].copy_from_slice(&hz);
    let mut c = decode_channel(1, &rec, Family::Fork).expect("a blank channel decodes");
    let n = f["number"].as_u64().unwrap() as u16;
    c.set_number(n);
    c.name = format!("CH{n}");
    c.dmr = false;
    c.color_code = 1;
    c.rx_tone = Tone::None;
    c.tx_tone = Tone::None;
    raw::set_refs(&mut c, 0, 0, 0);
    c.dmr_id_override = None;
    c.flags.rx_only = false;
    if let Some(v) = f["name"].as_str() {
        c.name = v.to_string();
    }
    if let Some(v) = f["rxHz"].as_u64() {
        c.rx_hz = v as u32;
    }
    if let Some(v) = f["txHz"].as_u64() {
        c.tx_hz = v as u32;
    }
    if f.get("rxTone").is_some() {
        c.rx_tone = tone(&f["rxTone"]);
    }
    if f.get("txTone").is_some() {
        c.tx_tone = tone(&f["txTone"]);
    }
    if let Some(v) = f["colorCode"].as_u64() {
        c.color_code = v as u8;
    }
    c.dmr = f["mode"] == "dmr";
    c.flags.rx_only = f["rxOnly"].as_bool().unwrap_or(false);
    raw::set_refs(
        &mut c,
        f["contact"].as_u64().unwrap_or(0) as u16,
        f["rxList"].as_u64().unwrap_or(0) as u8,
        f["aprs"].as_u64().unwrap_or(0) as u8,
    );
    c.dmr_id_override = f["dmrId"].as_u64().filter(|&v| v != 0).map(|v| v as u32);
    c
}

fn call(t: &str) -> CallType {
    match t {
        "group" => CallType::Group,
        "private" => CallType::Private,
        _ => CallType::All,
    }
}

fn contact(f: &Value) -> Contact {
    let mut c = raw::numbered(Contact::new_js(), f["number"].as_u64().unwrap() as u16);
    c.name = f["name"].as_str().unwrap().to_string();
    c.id = f["id"].as_u64().unwrap() as u32;
    c.call = call(f["type"].as_str().unwrap());
    c
}

/// The JS case's records carry their own numbers and references, which the sealed API would check or assign: these
/// build them as given, through `raw` (tests only).
fn rx_list(number: u64, name: &str, members: Vec<u16>) -> RxList {
    let mut l = raw::numbered(RxList::new(name), number as u16);
    *raw::members_mut(&mut l) = members;
    l
}

fn zone(slot: Option<u8>, name: &str, channels: Vec<u16>) -> Zone {
    let mut z = Zone::new(name);
    raw::set_zone_slot(&mut z, slot);
    *raw::zone_channels_mut(&mut z) = channels;
    z
}

fn aprs(number: u64, name: &str, comment: &str) -> AprsConfig {
    let mut a = raw::numbered(AprsConfig::new_config(), number as u16);
    a.name = name.to_string();
    a.comment = comment.to_string();
    a
}

fn dtmf(number: u64, name: &str, code: &str) -> DtmfContact {
    raw::numbered(DtmfContact::new(name, code), number as u16)
}

fn entry(sys: &System, f: &Value) -> Entry {
    let cls = f["cls"].as_u64().unwrap() as u8;
    let t = system_type(sys.type_id, Family::Fork).unwrap();
    Entry {
        cls,
        group: f["group"].as_u64().unwrap() as u8,
        control: f["control"].as_bool().unwrap_or(false),
        flags: 0,
        freq: (cls == 0).then(EntryFreq::default),
        fields: t
            .classes()
            .iter()
            .find(|c| c.cls == cls)
            .map(|c| c.decode(&[0u8; 32])),
        raw: None,
    }
}

fn fallback(v: &Value) -> Option<FallbackRef> {
    if v.is_null() {
        None
    } else if let Some(n) = v.get("channel") {
        Some(FallbackRef::Channel(n.as_u64().unwrap() as u16))
    } else {
        Some(FallbackRef::Number(v["stale"].as_u64().unwrap() as u16))
    }
}

fn sig(v: &Value) -> SigRecord {
    let ints = |k: &str| {
        v[k].as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_i64().unwrap())
            .collect()
    };
    SigRecord {
        dmr: v["dmr"].as_i64().unwrap(),
        fm: v["fm"].as_i64().unwrap(),
        hz: ints("hz"),
        ms: ints("ms"),
    }
}

fn set_extra<T>(list: &mut Vec<(String, T)>, name: &str, v: T) {
    match list.iter_mut().find(|(n, _)| n == name) {
        Some(slot) => slot.1 = v,
        None => list.push((name.to_string(), v)),
    }
}

/// A model built from a case: its base, then its ops. `Extras` start as what the base image holds.
fn build(case: &Value) -> (Codeplug, Extras) {
    let mut cp = decode(&base_image(&case["base"]), Family::Fork);
    let mut x = Extras::of(&cp);
    for op in case["ops"].as_array().unwrap() {
        let a = &op.as_array().unwrap()[1..];
        match op[0].as_str().unwrap() {
            "general" => match a[0].as_str().unwrap() {
                "dmrId" => {
                    cp.general.dmr_id = Some(a[1].as_u64().unwrap() as u32).filter(|&v| v != 0)
                }
                "radioName" => cp.general.callsign = a[1].as_str().unwrap().to_string(),
                f => panic!("general {f}"),
            },
            "ch" => raw::tables(&mut cp)
                .channels
                .push(dm32_codeplug::model::ChannelEntry::plain(new_channel(
                    &a[0],
                ))),
            "contact" => raw::tables(&mut cp).contacts.push(contact(&a[0])),
            "rxlist" => raw::tables(&mut cp).rx_lists.push(rx_list(
                a[0]["number"].as_u64().unwrap(),
                a[0]["name"].as_str().unwrap(),
                a[0]["contacts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|n| n.as_u64().unwrap() as u16)
                    .collect(),
            )),
            "zone" => raw::tables(&mut cp).zones.push(zone(
                a[0]["slot"].as_u64().map(|s| s as u8),
                a[0]["name"].as_str().unwrap(),
                a[0]["channels"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|n| n.as_u64().unwrap() as u16)
                    .collect(),
            )),
            "dtmf" => raw::tables(&mut cp).dtmf_contacts.push(dtmf(
                a[0]["number"].as_u64().unwrap(),
                a[0]["name"].as_str().unwrap(),
                a[0]["code"].as_str().unwrap(),
            )),
            "aprs" => raw::tables(&mut cp).aprs.push(aprs(
                a[0]["number"].as_u64().unwrap(),
                a[0]["name"].as_str().unwrap(),
                a[0]["comment"].as_str().unwrap(),
            )),
            "pad" => {
                let count = a[1].as_u64().unwrap() as usize;
                let t = raw::tables(&mut cp);
                for i in 1..=count {
                    match a[0].as_str().unwrap() {
                        "channels" => t.channels.push(dm32_codeplug::model::ChannelEntry::plain(
                            new_channel(&json!({"number": i, "name": format!("P{i}")})),
                        )),
                        "contacts" => t.contacts.push(contact(
                            &json!({"number": i, "name": format!("P{i}"), "id": i, "type": "group"}),
                        )),
                        "rxLists" => t.rx_lists.push(rx_list(i as u64, &format!("P{i}"), vec![])),
                        "zones" => t.zones.push(zone(Some((i - 1) as u8), &format!("P{i}"), vec![1])),
                        "dtmfContacts" => t.dtmf_contacts.push(dtmf(i as u64, &format!("P{i}"), "1")),
                        "aprs" => t.aprs.push(aprs(i as u64, &format!("P{i}"), "")),
                        t => panic!("pad {t}"),
                    }
                }
            }
            "sys" => {
                let f = &a[0];
                let mut s = System::new(
                    f["type"].as_u64().unwrap() as u8,
                    f["name"].as_str().unwrap(),
                    Family::Fork,
                )
                .expect("a known type");
                s.set_number(f["number"].as_u64().unwrap_or(0) as u16);
                s.own_id = f["ownId"].as_u64().unwrap_or(0) as u32;
                s.set_needs_key(f["needsKey"].as_bool().unwrap_or(false));
                if let Some(fields) = f.get("fields") {
                    match s.fields.as_mut().unwrap() {
                        SysFields::T3 { net, sites, .. } => {
                            if let Some(v) = fields["net"].as_u64() {
                                *net = v as u16;
                            }
                            if let Some(v) = fields["sites"].as_array() {
                                *sites = v.iter().map(|x| x.as_u64().unwrap() as u16).collect();
                            }
                        }
                        SysFields::P25 { wacn, .. } => {
                            if let Some(v) = fields["wacn"].as_u64() {
                                *wacn = Some(v as u32);
                            }
                        }
                        other => panic!("no fork system has {other:?}"),
                    }
                }
                raw::tables(&mut cp).systems.push(s);
            }
            "entry" => {
                let n = a[0].as_u64().unwrap() as u8;
                let s = raw::tables(&mut cp)
                    .systems
                    .iter_mut()
                    .find(|s| s.number() == n)
                    .unwrap();
                let e = entry(s, &a[1]);
                s.entries.push(e);
            }
            "pad_entries" => {
                let n = a[0].as_u64().unwrap() as u8;
                let s = raw::tables(&mut cp)
                    .systems
                    .iter_mut()
                    .find(|s| s.number() == n)
                    .unwrap();
                for _ in 0..a[1].as_u64().unwrap() {
                    let e = entry(s, &json!({"cls": 0, "group": 255, "control": false}));
                    s.entries.push(e);
                }
            }
            "setk" => cp
                .set_kind(
                    a[0].as_u64().unwrap() as u16,
                    Some(Kind::from_id(a[1].as_u64().unwrap() as u8, Family::Fork)),
                )
                .unwrap(),
            "params" => {
                let n = a[0].as_u64().unwrap() as u16;
                let mut v = serde_json::to_value(cp.params(n).unwrap()).unwrap();
                for (k, val) in a[1].as_object().unwrap() {
                    v[k] = val.clone();
                }
                cp.set_params(n, serde_json::from_value::<Params>(v).unwrap())
                    .unwrap();
            }
            // the JS cases link numbers no system or channel holds too (validate's dangling cases): `raw`
            "chsys" => raw::set_system(
                &mut cp,
                a[0].as_u64().unwrap() as u16,
                a[1].as_u64().map(|n| n as u8),
            )
            .unwrap(),
            "chfb" => {
                raw::set_fallback(&mut cp, a[0].as_u64().unwrap() as u16, fallback(&a[1])).unwrap()
            }
            "sysfb" => {
                let n = a[0].as_u64().unwrap() as u8;
                let s = raw::tables(&mut cp)
                    .systems
                    .iter_mut()
                    .find(|s| s.number() == n)
                    .unwrap();
                raw::set_system_fallback(s, fallback(&a[1]));
            }
            "key" => raw::tables(&mut cp).keys.push(Key::new(
                KeyAlg::from_token(a[0].as_str().unwrap()).unwrap(),
                a[1].as_u64().unwrap() as u16,
                0,
                a[2].as_str().unwrap(),
            )),
            "keys" => {
                for i in 1..=a[1].as_u64().unwrap() {
                    raw::tables(&mut cp).keys.push(Key::new(
                        KeyAlg::from_token(a[0].as_str().unwrap()).unwrap(),
                        i as u16,
                        0,
                        a[2].as_str().unwrap(),
                    ));
                }
            }
            "setting" => {
                let f = &a[1];
                match a[0].as_u64().unwrap() {
                    2 => cp.kind_settings.p25.unit_id = f["unit_id"].as_u64().unwrap() as u32,
                    4 => cp.kind_settings.nxdn.unit_id = f["unit_id"].as_u64().unwrap() as u16,
                    6 => cp.kind_settings.ysf.src = f["src"].as_str().unwrap().to_string(),
                    7 => cp.kind_settings.m17.src = f["src"].as_str().unwrap().to_string(),
                    k => panic!("setting {k}"),
                }
            }
            "area_key" => {
                let v = match &a[1] {
                    Value::Bool(b) => AreaValue::Bool(*b),
                    n => AreaValue::Int(n.as_i64().unwrap()),
                };
                set_extra(&mut x.area_keys, a[0].as_str().unwrap(), v);
            }
            "sig" => set_extra(&mut x.record_keys, a[0].as_str().unwrap(), sig(&a[1])),
            "boot_image" => x.boot_image = Some(vec![0; 1024]),
            o => panic!("op {o}"),
        }
    }
    mark_dangling(&mut cp);
    (cp, x)
}

/// What JS's reference by object makes of a number no record holds: it stays a number (`decode`'s `linkRefs`).
/// The ops above write numbers; this marks the ones that name no record, as a decoded model carries them.
fn mark_dangling(cp: &mut Codeplug) {
    let contacts: BTreeSet<u16> = cp.contacts().iter().map(|c| c.number()).collect();
    let lists: BTreeSet<u16> = cp.rx_lists().iter().map(|l| l.number() as u16).collect();
    let aprs: BTreeSet<u16> = cp.aprs().iter().map(|a| a.number() as u16).collect();
    let chans: BTreeSet<u16> = cp.channels().iter().map(|e| e.channel.number()).collect();
    let t = raw::tables(cp);
    for e in t.channels.iter_mut() {
        let c = &mut e.channel;
        let mut d = c.dangling();
        d.contact |= c.tx_contact() != 0 && !contacts.contains(&c.tx_contact());
        d.rx_list |= c.rx_list() != 0 && !lists.contains(&(c.rx_list() as u16));
        d.aprs |= c.aprs() != 0 && !aprs.contains(&(c.aprs() as u16));
        raw::set_dangling(c, d);
    }
    for z in t.zones.iter_mut() {
        let d = z.channels().iter().map(|n| !chans.contains(n)).collect();
        *raw::zone_dangling_mut(z) = d;
    }
    for l in t.rx_lists.iter_mut() {
        let d = l.members().iter().map(|n| !contacts.contains(n)).collect();
        *raw::list_dangling_mut(l) = d;
    }
}

fn opts(c: &Value) -> ValidateOpts {
    ValidateOpts {
        bands: c["opts"]["bands"].as_array().map(|b| {
            b.iter()
                .map(|r| (r[0].as_u64().unwrap() as u32, r[1].as_u64().unwrap() as u32))
                .collect()
        }),
        features: c["opts"]["features"].as_str().map(str::to_string),
    }
}

/// A problem as the golden spells it, without the Rust-only `index` and the golden-only `item_index`/`message`.
fn js_shape(p: &Value) -> Value {
    let mut o = p.as_object().unwrap().clone();
    o.remove("item_index");
    o.remove("message");
    Value::Object(o)
}

/// The names of the cases whose problems differ from the web app's, with the first difference.
fn run_case(c: &Value) -> Result<(), String> {
    let (cp, x) = build(c);
    let got = validate_with(&cp, &opts(c), &x);
    let want = c["problems"].as_array().unwrap();
    let to_value = |p: &Problem| canon(serde_json::to_value(p).unwrap());
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        if to_value(g) != canon(js_shape(w)) {
            return Err(format!(
                "problem {i}: got {}, want {}",
                to_value(g),
                js_shape(w)
            ));
        }
        let want_index = w["item_index"].as_u64().map(|n| n as usize);
        if g.index != want_index {
            return Err(format!(
                "problem {i}: index {:?}, want {want_index:?}",
                g.index
            ));
        }
        let want_message = w["message"].as_str().unwrap();
        if message(g) != want_message {
            return Err(format!(
                "problem {i}: message {:?}, want {want_message:?}",
                message(g)
            ));
        }
    }
    if got.len() != want.len() {
        return Err(format!("{} problems, want {}", got.len(), want.len()));
    }
    Ok(())
}

/// Cases where rf-tui follows the fork firmware over the web app (c33a716): a channel at 1000-1199.99999 MHz is the
/// fork's GHz marker (its firmware's `codeplug.c` `freq`), which the web app refuses. Here they raise nothing; the
/// fork's top (1199.99999 MHz) and upstream's (below 1 GHz) are pinned in `tests/ghz.rs`.
const FORK_GHZ: &[&str] = &["ch_bad_freq_tx"];

#[test]
fn every_case_matches_the_web_app_in_order() {
    let all = cases();
    assert!(all.len() >= 60, "about 60 cases or more, got {}", all.len());
    let failures: Vec<String> = all
        .iter()
        .filter_map(|c| {
            if FORK_GHZ.contains(&c["name"].as_str().unwrap()) {
                let (cp, x) = build(c);
                let got = validate_with(&cp, &opts(c), &x);
                return (!got.is_empty())
                    .then(|| format!("{}: the fork's GHz channel raised {got:?}", c["name"]));
            }
            run_case(c).err().map(|e| format!("{}: {e}", c["name"]))
        })
        .collect();
    assert!(
        failures.is_empty(),
        "{} cases differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The codes the cases must cover: every code `validate` can raise that Rust can be put in a state to raise. (The
/// ones that cannot are listed below, each with its reason.)
#[test]
fn the_cases_cover_every_check() {
    // (table, level, code): dropping the case that raises a check in one table fails here even if another table
    // raises the same code
    let seen: BTreeSet<(String, String, String)> = cases()
        .iter()
        .flat_map(|c| c["problems"].as_array().unwrap().clone())
        .map(|p| {
            (
                p["table"].as_str().unwrap().to_string(),
                p["level"].as_str().unwrap().to_string(),
                p["code"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let want = [
        ("aprs", "error", "no_name"),
        ("aprs", "error", "too_long"),
        ("aprs", "error", "too_many"),
        ("channels", "error", "bad_freq"),
        ("channels", "error", "bad_tone"),
        ("channels", "error", "dstar_route_pair"),
        ("channels", "error", "dstar_rpt_format"),
        ("channels", "error", "dstar_ur_chars"),
        ("channels", "error", "id_range"),
        ("channels", "error", "mode_no_system"),
        ("channels", "error", "mode_system_type"),
        ("channels", "error", "no_name"),
        ("channels", "error", "p25_nac_any_tx"),
        ("channels", "error", "p25_nac_repeat"),
        ("channels", "error", "range"),
        ("channels", "error", "too_long"),
        ("channels", "error", "too_many"),
        ("channels", "warning", "dangling"),
        ("channels", "warning", "duplicate"),
        ("channels", "warning", "listen_dmr_air"),
        ("channels", "warning", "listen_dmr_bcast"),
        ("channels", "warning", "listen_dmr_low_fm"),
        ("channels", "warning", "listen_tx_air"),
        ("channels", "warning", "listen_tx_bcast"),
        ("channels", "warning", "listen_tx_low_fm"),
        ("channels", "warning", "m17_call_chars"),
        ("channels", "warning", "mode_fallback_kind"),
        ("channels", "warning", "mode_fallback_stale"),
        ("channels", "warning", "mode_kind_unknown"),
        ("channels", "warning", "mode_not_in_radio"),
        ("channels", "warning", "mode_system_missing"),
        ("channels", "warning", "no_contact"),
        ("channels", "warning", "nxdn_group_range"),
        ("channels", "warning", "nxdn_scrambler_key_missing"),
        ("channels", "warning", "nxdn_unit_range"),
        ("channels", "warning", "out_of_band"),
        ("channels", "warning", "p25_tg_range"),
        ("channels", "warning", "ysf_dest_chars"),
        ("contacts", "error", "id_range"),
        ("contacts", "error", "no_name"),
        ("contacts", "error", "too_long"),
        ("contacts", "error", "too_many"),
        ("dtmfContacts", "error", "bad_dtmf"),
        ("dtmfContacts", "error", "no_name"),
        ("dtmfContacts", "error", "too_many"),
        ("general", "error", "id_range"),
        ("general", "error", "key_bad"),
        ("general", "error", "key_duplicate"),
        ("general", "error", "key_id_range"),
        ("general", "error", "mode_area_newer"),
        ("general", "error", "range"),
        ("general", "error", "settings_area_newer"),
        ("general", "error", "sig_range"),
        ("general", "error", "too_long"),
        ("general", "warning", "m17_call_chars"),
        ("general", "warning", "no_dmr_id"),
        ("general", "warning", "p25_unit_long"),
        ("general", "warning", "settings_area_newer"),
        ("rxLists", "error", "no_name"),
        ("rxLists", "error", "too_many"),
        ("systems", "error", "mode_entries_too_many"),
        ("systems", "error", "no_name"),
        ("systems", "error", "p25_iden_twice"),
        ("systems", "error", "p25_site_twice"),
        ("systems", "error", "range"),
        ("systems", "error", "settings_area_full"),
        ("systems", "error", "t3_net_range"),
        ("systems", "error", "too_long"),
        ("systems", "error", "too_many"),
        ("systems", "warning", "mode_area_newer"),
        ("systems", "warning", "mode_fallback_kind"),
        ("systems", "warning", "mode_fallback_stale"),
        ("systems", "warning", "mode_no_control"),
        ("systems", "warning", "mode_no_secret"),
        ("systems", "warning", "mode_same_identity"),
        ("systems", "warning", "mode_type_unknown"),
        ("systems", "warning", "p25_ctl_no_site"),
        ("systems", "warning", "t3_ctrl_extra"),
        ("zones", "error", "no_name"),
        ("zones", "error", "too_long"),
        ("zones", "error", "too_many"),
        ("zones", "warning", "empty"),
    ];
    let missing: Vec<_> = want
        .iter()
        .filter(|(t, l, c)| !seen.contains(&(t.to_string(), l.to_string(), c.to_string())))
        .collect();
    assert!(missing.is_empty(), "no case raises {missing:?}");
    // Not reachable on the Rust model, so not in the cases: `mode_secret_bad` (a decoded `Secret` is valid by
    // construction) and the `range` check on a system's `ownId` against 0xFFFFFFFF (a u32 always passes).
}

// --- what the cases cannot say ---

#[test]
fn dm32_default_is_what_the_editor_passes_with_no_radio() {
    // app.js:123 `{ bands: S.conn?.radio?.bands_hz || null, features: features() }`; features() is null without a radio
    // (app.js:127-129) and `bands_hz` is in none of the web app's data files: both null.
    let o = ValidateOpts::dm32_default();
    assert_eq!((o.bands, o.features), (None, None));
    let c = ValidateOpts::connected("FM,DMR");
    assert_eq!((c.bands, c.features.as_deref()), (None, Some("FM,DMR")));
}

#[test]
fn a_problem_serialises_as_the_js_object() {
    let (cp, x) = build(&case("ch_dangling"));
    let ps = validate_with(&cp, &ValidateOpts::dm32_default(), &x);
    let v = serde_json::to_value(&ps[0]).unwrap();
    let keys: BTreeSet<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        BTreeSet::from(["level", "table", "item", "field", "code", "params"])
    );
    assert_eq!(
        v,
        json!({"level": "warning", "table": "channels", "item": 1, "field": "contact", "code": "dangling", "params": {"number": 9}})
    );
    let none = serde_json::to_value(
        &validate_with(
            &build(&case("no_dmr_id")).0,
            &ValidateOpts::default(),
            &Extras::default(),
        )[0],
    )
    .unwrap();
    assert_eq!(
        none,
        json!({"level": "warning", "table": "general", "item": null, "field": "dmrId", "code": "no_dmr_id", "params": {}})
    );
}

#[test]
fn messages_are_the_web_apps_english() {
    let (cp, x) = build(&case("too_many_channels"));
    let p = &validate_with(&cp, &ValidateOpts::dm32_default(), &x)[0];
    assert_eq!(message(p), "1025 entries; the radio holds 1024.");
    let (cp, x) = build(&case("ch_bad_tone_tx"));
    let p = &validate_with(&cp, &ValidateOpts::dm32_default(), &x)[0];
    assert_eq!(message(p), "The TX tone is not a valid CTCSS or DCS tone.");
    let (cp, x) = build(&case("nxdn_unit_range_contact"));
    let p = &validate_with(&cp, &ValidateOpts::dm32_default(), &x)[0];
    assert_eq!(
        message(p),
        "An NXDN unit ID is 1 to 65519: the radio doesn't use this one."
    );
    // a code with no text shows its key, as the web app's `t` does
    let mut q = p.clone();
    q.code = "no_such_code".into();
    assert_eq!(message(&q), "editor.problem.no_such_code");
}

/// The hazard the module docs name: a redacted model has no key bytes, so it raises the key errors by construction.
#[test]
fn redacted_model_raises_key_errors() {
    let (cp, x) = build(&case("nxdn_scrambler_key_ok"));
    let o = ValidateOpts::dm32_default();
    let live = validate_with(&cp, &o, &x);
    assert!(live.is_empty(), "the live model is clean: {live:?}");
    let red = redacted(&cp);
    let got: Vec<(Level, &str)> = validate_with(&red, &o, &x)
        .iter()
        .map(|p| (p.level, p.code.as_str()))
        .collect::<Vec<_>>()
        .into_iter()
        .map(|(l, c)| {
            (
                l,
                if c == "key_bad" {
                    "key_bad"
                } else {
                    "nxdn_scrambler_key_missing"
                },
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (Level::Warning, "nxdn_scrambler_key_missing"),
            (Level::Error, "key_bad")
        ],
        "validating a redacted model is wrong: it raises both"
    );
}

// --- encode_checked ---

fn codes(ps: &[Problem]) -> Vec<&str> {
    ps.iter().map(|p| p.code.as_str()).collect()
}

#[test]
fn encode_checked_refuses_on_errors_and_not_on_warnings() {
    let o = ValidateOpts::dm32_default();
    // a warning-only model encodes (a channel at 70 MHz that may transmit)
    let (mut cp, _) = build(&case("ch_listen_tx_low_fm"));
    assert!(validate(&cp, &o).iter().all(|p| p.level == Level::Warning));
    assert!(encode_checked(&mut cp, &o).is_ok(), "warnings never block");
    // an error refuses, with the errors only, in validate's order
    let (mut cp, _) = build(&case("ch_everything_dmr"));
    let numbers_before: Vec<u16> = cp.channels().iter().map(|e| e.channel.number()).collect();
    match encode_checked(&mut cp, &o) {
        Err(EncodeRefused::Problems(ps)) => {
            assert_eq!(codes(&ps), ["range", "id_range"]);
            assert!(ps.iter().all(|p| p.level == Level::Error));
        }
        Err(e) => panic!("wrong refusal: {e}"),
        Ok(_) => panic!("an image with errors was encoded"),
    }
    assert_eq!(
        numbers_before,
        cp.channels()
            .iter()
            .map(|e| e.channel.number())
            .collect::<Vec<_>>()
    );
}

/// Review focus 5: the images the web app refuses to save.
#[test]
fn encode_checked_refuses_what_the_web_app_refuses_to_save() {
    let o = ValidateOpts::dm32_default();
    for (name, code) in [
        ("too_many_zones", "too_many"),
        ("ch_bad_freq_rx", "bad_freq"),
        ("key_duplicate", "key_duplicate"),
        ("settings_area_full", "settings_area_full"),
        ("t3_net_range", "t3_net_range"),
    ] {
        let (mut cp, _) = build(&case(name));
        match encode_checked(&mut cp, &o) {
            Err(EncodeRefused::Problems(ps)) => {
                assert!(
                    ps.iter().any(|p| p.code == code),
                    "{name}: {:?}",
                    codes(&ps)
                );
            }
            other => panic!(
                "{name}: expected a refusal with {code}, got ok={}",
                other.is_ok()
            ),
        }
    }
}

/// A model with no errors encodes to what `encode_in_place` writes, and the model is then the numbered one.
#[test]
fn encode_checked_is_the_save_path() {
    let o = ValidateOpts::dm32_default();
    let (mut a, _) = build(&case("ch_listen_tx_low_fm"));
    let (mut b, _) = build(&case("ch_listen_tx_low_fm"));
    let want = b.encode_in_place().unwrap();
    let got = encode_checked(&mut a, &o).unwrap();
    assert!(
        got.bytes() == want.bytes(),
        "encode_checked differs from encode_in_place"
    );
}

/// Each case with no errors and no part of the model the Rust crate leaves unwritten: the image the web app's `encode`
/// writes, as a patch over the case's base.
#[test]
fn encode_checked_writes_the_web_apps_image() {
    let o = ValidateOpts::dm32_default();
    let mut n = 0;
    for c in cases() {
        let Some(patch) = c.get("encoded") else {
            continue;
        };
        let (mut cp, _) = build(&c);
        let img =
            encode_checked(&mut cp, &opts(&c)).unwrap_or_else(|e| panic!("{}: {e}", c["name"]));
        let mut want = base_image(&c["base"]);
        for r in patch.as_array().unwrap() {
            let (off, v) = (r[0].as_u64().unwrap() as usize, h(r[1].as_str().unwrap()));
            want.bytes_mut()[off..off + v.len()].copy_from_slice(&v);
        }
        let bad: Vec<usize> = (0..want.bytes().len())
            .filter(|&i| want.bytes()[i] != img.bytes()[i])
            .take(8)
            .collect();
        assert!(
            bad.is_empty(),
            "{}: image differs at offsets {bad:x?}",
            c["name"]
        );
        n += 1;
    }
    let _ = o;
    assert!(n >= 20, "only {n} cases carry an encoded image");
}

#[test]
fn extras_of_reads_what_decode_reads() {
    // the corpus holds no startup image or area keys of its own; its APRS configurations are the model's
    let cp = decode(&Image::from_bytes(CORPUS), Family::Fork);
    let x = Extras::of(&cp);
    assert_eq!(cp.aprs().len(), 3);
    assert!(x.boot_image.is_none());
    assert!(x.area_keys.is_empty() && x.record_keys.is_empty());
    let _ = (EntryFields::T3Channel { cc: None }, Level::Error);
}

/// The Rust English table is the pinned web app's catalogue (`editor.problem.*`, `editor.field.*`), no more, no less.
#[test]
fn messages_table_is_the_pinned_catalogue() {
    use dm32_codeplug::messages::{FIELDS, PROBLEMS};
    let all: Value = serde_json::from_str(CASES).unwrap();
    let cat = all["catalogue"].as_object().expect("a catalogue");
    let ours: std::collections::BTreeMap<String, &str> = PROBLEMS
        .iter()
        .map(|(k, v)| (format!("editor.problem.{k}"), *v))
        .chain(
            FIELDS
                .iter()
                .map(|(k, v)| (format!("editor.field.{k}"), *v)),
        )
        .collect();
    assert_eq!(ours.len(), PROBLEMS.len() + FIELDS.len(), "a key twice");
    let theirs: std::collections::BTreeMap<String, &str> = cat
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap()))
        .collect();
    let differ: Vec<&String> = ours
        .keys()
        .chain(theirs.keys())
        .filter(|k| ours.get(*k) != theirs.get(*k))
        .collect();
    assert!(
        differ.is_empty(),
        "messages.rs differs from the catalogue at {differ:?}"
    );
}

/// JS `modeEntries` leaves a general key that reads as stored: short stored values keep their length, so the area is
/// not over-counted (a false `settings_area_full`), and the image is the one JS writes.
#[test]
fn short_stored_general_keys_are_not_overcounted() {
    let c = case("settings_area_short_keys");
    let (cp, x) = build(&c);
    assert_eq!(x.area_keys.len(), 1, "the stored 2-byte arsServer reads");
    assert_eq!(x.record_keys.len(), 1, "the stored 17-byte sigBegin reads");
    let got = validate_with(&cp, &ValidateOpts::dm32_default(), &x);
    assert!(
        got.iter().all(|p| p.code != "settings_area_full"),
        "{:?}",
        codes(&got)
    );
    let mut cp = cp;
    let img = encode_checked(&mut cp, &ValidateOpts::dm32_default()).unwrap();
    let mut want = base_image(&c["base"]);
    for r in c["encoded"].as_array().unwrap() {
        let (off, v) = (r[0].as_u64().unwrap() as usize, h(r[1].as_str().unwrap()));
        want.bytes_mut()[off..off + v.len()].copy_from_slice(&v);
    }
    let bad: Vec<usize> = (0..want.bytes().len())
        .filter(|&i| want.bytes()[i] != img.bytes()[i])
        .take(8)
        .collect();
    assert!(bad.is_empty(), "image differs at offsets {bad:x?}");
}

/// The integrity pass is silent on every validate case's model (the web app produced each of them), errors and all.
#[test]
fn integrity_is_silent_on_every_validate_case() {
    let mut n = 0;
    for c in cases() {
        let (cp, _) = build(&c);
        common::assert_integrity_silent(&cp, c["name"].as_str().unwrap());
        n += 1;
    }
    assert!(n >= 50, "only {n} cases");
}
