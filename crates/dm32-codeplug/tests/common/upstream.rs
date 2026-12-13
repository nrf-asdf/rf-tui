//! The upstream oracle's vocabulary on the Rust model (conformance/upstream/ops.mjs, read that first): base images,
//! the ops, byte patches and decode.json's normal form. Everything here builds an `Upstream` model.
//!
//! Every key the goldens hold is FAKE. Nothing here prints key bytes: a mismatch names offsets or paths.
#![allow(dead_code)]

use std::collections::BTreeSet;

use dm32_codeplug::Family;
use dm32_codeplug::fields::{Tone, freq_encode};
use dm32_codeplug::image::Image;
use dm32_codeplug::model::{ChannelEntry, Codeplug, Table, decode};
use dm32_codeplug::modes::{EntryFields, Params, Secret, SysFields, kind_codec, system_type};
use dm32_codeplug::raw;
use dm32_codeplug::records::{
    AprsConfig, CallType, Channel, Contact, DtmfContact, RxList, Zone, blank_channel,
    decode_channel,
};
use dm32_codeplug::systems::{
    Entry, EntryFreq, FallbackRef, SecretSlot, System, TrafficKey, TrafficSecret,
};
use dm32_codeplug::tags::Kind;
use dm32_codeplug::validate::{AreaValue, Extras, SigRecord};
use serde_json::{Value, json};

pub const UP: Family = Family::Upstream;
pub const CORPUS: &[u8] = include_bytes!("../../../../conformance/codeplug-upstream/corpus.bin");
pub const FORK_CORPUS: &[u8] = include_bytes!("../../../../conformance/codeplug/corpus.bin");
pub const FORK_MODES_CORPUS: &[u8] =
    include_bytes!("../../../../conformance/codeplug/modes-corpus.bin");

pub fn h(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// ops.mjs `loadBases`: a named image or `{patch}` over blank.
pub fn base_image(base: &Value) -> Image {
    match base.as_str() {
        Some("blank") => Image::blank(),
        Some("corpus") => Image::from_bytes(CORPUS),
        Some("fork-corpus") => Image::from_bytes(FORK_CORPUS),
        Some("fork-modes-corpus") => Image::from_bytes(FORK_MODES_CORPUS),
        Some(other) => panic!("unknown base {other}"),
        None => patched(Image::blank(), &base["patch"]),
    }
}

/// An image with `[offset, hex]` runs written over it.
pub fn patched(mut img: Image, runs: &Value) -> Image {
    for r in runs.as_array().expect("a patch") {
        let (off, v) = (r[0].as_u64().unwrap() as usize, h(r[1].as_str().unwrap()));
        img.bytes_mut()[off..off + v.len()].copy_from_slice(&v);
    }
    img
}

/// ops.mjs `runs`: the contiguous differing bytes of `b` against `a`.
pub fn runs(a: &[u8], b: &[u8]) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < a.len() {
        if a[i] == b[i] {
            i += 1;
            continue;
        }
        let j = (i..a.len()).find(|&j| a[j] == b[j]).unwrap_or(a.len());
        out.push((i as u64, hex(&b[i..j])));
        i = j;
    }
    out
}

pub fn want_runs(v: &Value) -> Vec<(u64, String)> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|r| (r[0].as_u64().unwrap(), r[1].as_str().unwrap().to_string()))
        .collect()
}

/// The first offsets where two images differ (never their bytes).
pub fn differ_at(a: &[u8], b: &[u8]) -> Vec<usize> {
    (0..a.len()).filter(|&i| a[i] != b[i]).take(8).collect()
}

// --- the ops ---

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

/// model.js `newChannel` (the same in both editors).
fn new_channel() -> Channel {
    let mut rec = blank_channel();
    let hz = freq_encode(446_006_250);
    rec[0x10..0x14].copy_from_slice(&hz);
    rec[0x14..0x18].copy_from_slice(&hz);
    let mut c = decode_channel(1, &rec, UP).expect("a blank channel decodes");
    c.name = String::new();
    c.dmr = false;
    c.color_code = 1;
    c.rx_tone = Tone::None;
    c.tx_tone = Tone::None;
    raw::set_refs(&mut c, 0, 0, 0);
    c.dmr_id_override = None;
    c.flags.rx_only = false;
    c.privacy = None;
    c
}

/// The channel fields an op spells (camelCase, as ops.mjs), onto `c`; references by number.
fn set_fields(c: &mut Channel, f: &Value) {
    let o = f.as_object().unwrap();
    let u = |k: &str| o[k].as_u64().unwrap();
    let b = |k: &str| o[k].as_bool().unwrap();
    let (mut ct, mut rl, mut ap) = (c.tx_contact(), c.rx_list(), c.aprs());
    for k in o.keys() {
        match k.as_str() {
            "number" => {}
            "name" => c.name = o[k].as_str().unwrap().to_string(),
            "rxHz" => c.rx_hz = u(k) as u32,
            "txHz" => c.tx_hz = u(k) as u32,
            "mode" => c.dmr = o[k] == "dmr",
            "power" => c.power = u(k) as u8,
            "tot" => {
                let s = u(k) as u16;
                c.tot_15s = s.div_ceil(15).min(255) as u8;
                c.tot_s = Some(s);
            }
            "rxTone" => c.rx_tone = tone(&o[k]),
            "txTone" => c.tx_tone = tone(&o[k]),
            "bw" => c.flags.wide_25k = o[k].as_f64().unwrap() == 25.0,
            "rxOnly" => c.flags.rx_only = b(k),
            "allSkip" => c.flags.all_skip = b(k),
            "zoneSkip" => c.flags.zone_skip = b(k),
            "vox" => c.flags.vox = b(k),
            "squelch" => c.squelch = u(k) as u8,
            "colorCode" => c.color_code = u(k) as u8,
            "timeslot" => c.ts2 = u(k) == 2,
            "contact" => ct = o[k].as_u64().unwrap_or(0) as u16,
            "rxList" => rl = o[k].as_u64().unwrap_or(0) as u8,
            "aprs" => ap = o[k].as_u64().unwrap_or(0) as u8,
            "dmrId" => c.dmr_id_override = Some(u(k) as u32).filter(|&v| v != 0),
            "noBeep" => c.flags.no_beep = b(k),
            "noEco" => c.flags.no_eco = b(k),
            "dmo" => c.flags.dmo = b(k),
            "roam" => c.flags.roam = b(k),
            "aliasTs1" => c.flags.talker_alias_ts1 = u(k) as u8,
            "aliasTs2" => c.flags.talker_alias_ts2 = u(k) as u8,
            "useLocation" => c.flags.use_location = b(k),
            "lat" => c.lat = o[k].as_f64().unwrap(),
            "lon" => c.lon = o[k].as_f64().unwrap(),
            "sfr" => c.flags.sfr = b(k),
            "sfrA" => c.flags.sfr_a = u(k) as u8,
            "sfrB" => c.flags.sfr_b = u(k) as u8,
            "toneBurst" => c.flags.tone_burst = b(k),
            "acceptBadCrc" => c.flags.accept_bad_crc = b(k),
            other => panic!("channel field {other}"),
        }
    }
    raw::set_refs(c, ct, rl, ap);
}

fn call(t: &str) -> CallType {
    match t {
        "group" => CallType::Group,
        "private" => CallType::Private,
        _ => CallType::All,
    }
}

fn snake_to_camel(k: &str) -> String {
    let mut out = String::new();
    let mut up = false;
    for c in k.chars() {
        if c == '_' {
            up = true;
        } else if up {
            out.extend(c.to_uppercase());
            up = false;
        } else {
            out.push(c);
        }
    }
    out
}

fn camel_to_snake(k: &str) -> String {
    let mut out = String::new();
    for c in k.chars() {
        if c.is_ascii_uppercase() {
            out.push('_');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Typed fields (a `SysFields` or `EntryFields` as serde spells it) with snake_case values merged in.
fn merge<T: serde::Serialize + serde::de::DeserializeOwned>(t: &T, f: &Value) -> T {
    let mut v = serde_json::to_value(t).unwrap();
    for (k, val) in f.as_object().unwrap() {
        let k = camel_to_snake(k);
        // the oracle's "any" WACN/SYSID/NAC is null
        v[k] = val.clone();
    }
    serde_json::from_value(v).unwrap()
}

fn sys_mut(cp: &mut Codeplug, n: u64) -> &mut System {
    raw::tables(cp)
        .systems
        .iter_mut()
        .find(|s| s.number() as u64 == n)
        .unwrap_or_else(|| panic!("no system {n}"))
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

fn set_extra<T>(list: &mut Vec<(String, T)>, name: &str, v: Option<T>) {
    list.retain(|(n, _)| n != name);
    if let Some(v) = v {
        list.push((name.to_string(), v));
    }
}

/// An entry of system `s` as ops.mjs `entry` makes one: the class's fields from 32 zero octets, a class 0 entry
/// starting chan 0, rxHz 0, txHz 0, then the fields given.
fn entry(s: &System, f: &Value) -> Entry {
    let cls = f["cls"].as_u64().unwrap() as u8;
    let t = system_type(s.type_id, UP).unwrap();
    let mut freq = (cls == 0).then(EntryFreq::default);
    let mut fields = t
        .classes()
        .iter()
        .find(|c| c.cls == cls)
        .map(|c| c.decode(&[0u8; 32]));
    let mut rest = serde_json::Map::new();
    for (k, v) in f.as_object().unwrap() {
        match k.as_str() {
            "cls" | "group" | "control" => {}
            "chan" => freq.as_mut().unwrap().chan = v.as_u64().unwrap() as u16,
            "rx_hz" => freq.as_mut().unwrap().rx_hz = v.as_u64().unwrap() as u32,
            "tx_hz" => freq.as_mut().unwrap().tx_hz = v.as_u64().unwrap() as u32,
            _ => {
                rest.insert(k.clone(), v.clone());
            }
        }
    }
    if !rest.is_empty() {
        fields = fields.map(|e: EntryFields| merge(&e, &Value::Object(rest)));
    }
    Entry {
        cls,
        group: f["group"].as_u64().unwrap() as u8,
        control: f["control"].as_bool().unwrap_or(false),
        flags: 0,
        freq,
        fields,
        raw: None,
    }
}

fn traffic_key(f: &Value, id: u32) -> TrafficKey {
    let flags = f["flags"].as_u64().unwrap_or(0) as u8;
    let secret = match (f.get("key"), f.get("seed")) {
        (Some(k), _) => TrafficSecret::Key(k.as_str().unwrap().to_string()),
        (_, Some(s)) => TrafficSecret::Seed(s.as_u64().unwrap() as u32),
        _ => panic!("a traffic key without key or seed"),
    };
    TrafficKey::new(id, flags, secret)
}

/// channelmodes.js `newHamSystem` for the oracle's `ham` op (mode_t3.js `HAM_T3`, mode_p25.js `HAM_P25`).
fn ham_system(f: &Value) -> System {
    let ty = f["type"].as_u64().unwrap() as u8;
    let rx = f["rx_hz"].as_u64().unwrap() as u32;
    let tx = match f["tx_hz"].as_u64().unwrap_or(0) as u32 {
        0 => rx,
        t => t,
    };
    let given = f["name"].as_str().unwrap_or("");
    let (dflt, fields, e) = match ty {
        1 => {
            let site = f["site"].as_u64().unwrap() as u16;
            let mut s = System::new(1, "", UP).unwrap();
            let fields = merge(
                s.fields.as_ref().unwrap(),
                &json!({"model": 3, "net": 1, "category": "a", "color_code": 1, "register_talkgroups": true}),
            );
            let e = Entry {
                cls: 0,
                group: 0xFF,
                control: true,
                flags: 0,
                freq: Some(EntryFreq {
                    chan: 4 * site + 1,
                    rx_hz: rx,
                    tx_hz: tx,
                }),
                fields: Some(EntryFields::T3Channel { cc: None }),
                raw: None,
            };
            s.fields = None;
            ("Ham Tier III", fields, e)
        }
        3 => (
            "Ham P25",
            SysFields::P25 {
                wacn: Some(0x32350),
                sysid: None,
                cc_nac: Some(0x293),
                skip_enc: true,
                plan_only: false,
                no_reg: false,
                hold_s: 0,
                roam_dbm: 0,
            },
            Entry {
                cls: 0,
                group: 0,
                control: true,
                flags: 0,
                freq: Some(EntryFreq {
                    chan: 0,
                    rx_hz: rx,
                    tx_hz: tx,
                }),
                fields: Some(EntryFields::P25Control {
                    iden: 0,
                    chan_no: 0,
                }),
                raw: None,
            },
        ),
        t => panic!("no ham setup for type {t}"),
    };
    let name = if given.is_empty() { dflt } else { given };
    let mut s = System::new(ty, name, UP).unwrap();
    s.fields = Some(fields);
    s.entries = vec![e];
    s.set_tx(true);
    s.set_needs_key(false);
    raw::numbered(s, f["number"].as_u64().unwrap() as u16)
}

/// The ops of one list, applied to the live model (and to the general keys the Rust model does not carry).
pub fn apply(cp: &mut Codeplug, x: &mut Extras, ops: &Value) {
    for op in ops.as_array().unwrap() {
        let a = &op.as_array().unwrap()[1..];
        let n0 = || a[0].as_u64().unwrap();
        match op[0].as_str().unwrap() {
            "general" => match a[0].as_str().unwrap() {
                "dmrId" => cp.general.dmr_id = a[1].as_u64().map(|v| v as u32).filter(|&v| v != 0),
                "radioName" => cp.general.callsign = a[1].as_str().unwrap().to_string(),
                "groupHang" => cp.general.group_hang = a[1].as_u64().unwrap() as u8,
                "privateHang" => cp.general.private_hang = a[1].as_u64().unwrap() as u8,
                "bootLine1" => cp.general.boot_line1 = a[1].as_str().unwrap().to_string(),
                "bootLine2" => cp.general.boot_line2 = a[1].as_str().unwrap().to_string(),
                f => panic!("general {f}"),
            },
            "area_key" => {
                let v = match &a[1] {
                    Value::Null => None,
                    Value::Bool(b) => Some(AreaValue::Bool(*b)),
                    n => Some(AreaValue::Int(n.as_i64().unwrap())),
                };
                set_extra(&mut x.area_keys, a[0].as_str().unwrap(), v);
            }
            "sig" => set_extra(
                &mut x.record_keys,
                a[0].as_str().unwrap(),
                (!a[1].is_null()).then(|| sig(&a[1])),
            ),
            "ch" => {
                let f = &a[0];
                let n = f["number"].as_u64().unwrap() as u16;
                let mut c = new_channel();
                c.name = format!("CH{n}");
                set_fields(&mut c, f);
                raw::tables(cp)
                    .channels
                    .push(ChannelEntry::plain(raw::numbered(c, n)));
            }
            "chset" => {
                let n = n0() as u16;
                if a[1].get("number").is_some_and(Value::is_null) {
                    cp.unnumber(Table::Channels, n).unwrap();
                    continue;
                }
                let t = raw::tables(cp);
                let e = t
                    .channels
                    .iter_mut()
                    .find(|e| e.channel.number() == n)
                    .unwrap();
                set_fields(&mut e.channel, &a[1]);
            }
            "contact" => {
                let f = &a[0];
                let mut c = raw::numbered(Contact::new_js(), f["number"].as_u64().unwrap() as u16);
                c.name = f["name"].as_str().unwrap().to_string();
                c.id = f["id"].as_u64().unwrap() as u32;
                c.call = call(f["type"].as_str().unwrap_or("group"));
                c.ts = f["timeslot"].as_u64().filter(|&t| t != 0).map(|t| t as u8);
                raw::tables(cp).contacts.push(c);
            }
            "rxlist" => {
                let f = &a[0];
                let mut l = raw::numbered(
                    RxList::new(f["name"].as_str().unwrap()),
                    f["number"].as_u64().unwrap() as u16,
                );
                *raw::members_mut(&mut l) = nums(&f["contacts"]);
                raw::tables(cp).rx_lists.push(l);
            }
            "zone" => {
                let f = &a[0];
                let mut z = Zone::new(f["name"].as_str().unwrap());
                raw::set_zone_slot(&mut z, f["slot"].as_u64().map(|s| s as u8));
                *raw::zone_channels_mut(&mut z) = nums(&f["channels"]);
                raw::tables(cp).zones.push(z);
            }
            "dtmf" => {
                let f = &a[0];
                let d = raw::numbered(
                    DtmfContact::new(f["name"].as_str().unwrap(), f["code"].as_str().unwrap()),
                    f["number"].as_u64().unwrap() as u16,
                );
                raw::tables(cp).dtmf_contacts.push(d);
            }
            "aprs" => {
                let f = &a[0];
                let mut ap = raw::numbered(
                    AprsConfig::new_config(),
                    f["number"].as_u64().unwrap() as u16,
                );
                let s = |k: &str| f[k].as_str().map(str::to_string);
                ap.name = s("name").unwrap();
                ap.comment = s("comment").unwrap_or_default();
                if let Some(v) = s("path1") {
                    ap.path1 = v;
                }
                if let Some(v) = s("path2") {
                    ap.path2 = v;
                }
                if let Some(v) = s("symTable") {
                    ap.sym_table = v;
                }
                if let Some(v) = s("symCode") {
                    ap.sym_code = v;
                }
                ap.ssid = f["ssid"].as_u64().unwrap_or(0) as u8;
                if let Some(v) = f["txHz"].as_u64() {
                    ap.tx_hz = v as u32;
                }
                for (k, slot) in [
                    ("baud300", &mut ap.baud300),
                    ("useFixed", &mut ap.use_fixed),
                    ("qsy", &mut ap.qsy),
                    ("silent", &mut ap.silent),
                ] {
                    if let Some(v) = f[k].as_bool() {
                        *slot = v;
                    }
                }
                if let Some(v) = f["ambiguity"].as_u64() {
                    ap.ambiguity = v as u8;
                }
                if let Some(v) = f["lat"].as_f64() {
                    ap.lat = v;
                }
                if let Some(v) = f["lon"].as_f64() {
                    ap.lon = v;
                }
                raw::tables(cp).aprs.push(ap);
            }
            "pad" => {
                let count = a[1].as_u64().unwrap() as usize;
                let t = raw::tables(cp);
                for i in 1..=count {
                    match a[0].as_str().unwrap() {
                        "channels" => {
                            let mut c = new_channel();
                            c.name = format!("P{i}");
                            t.channels
                                .push(ChannelEntry::plain(raw::numbered(c, i as u16)));
                        }
                        "contacts" => {
                            let mut c = raw::numbered(Contact::new_js(), i as u16);
                            c.name = format!("P{i}");
                            c.id = i as u32;
                            t.contacts.push(c);
                        }
                        "rxLists" => t
                            .rx_lists
                            .push(raw::numbered(RxList::new(&format!("P{i}")), i as u16)),
                        "zones" => {
                            let mut z = Zone::new(&format!("P{i}"));
                            raw::set_zone_slot(&mut z, Some((i - 1) as u8));
                            *raw::zone_channels_mut(&mut z) = vec![1];
                            t.zones.push(z);
                        }
                        "dtmfContacts" => t.dtmf_contacts.push(raw::numbered(
                            DtmfContact::new(&format!("P{i}"), "1"),
                            i as u16,
                        )),
                        "aprs" => {
                            let mut ap = raw::numbered(AprsConfig::new_config(), i as u16);
                            ap.name = format!("P{i}");
                            ap.comment = String::new();
                            t.aprs.push(ap);
                        }
                        t => panic!("pad {t}"),
                    }
                }
            }
            "sys" => {
                let f = &a[0];
                let mut s = System::new(
                    f["type"].as_u64().unwrap() as u8,
                    f["name"].as_str().unwrap(),
                    UP,
                )
                .expect("an upstream type");
                s.own_id = f["ownId"].as_u64().unwrap_or(0) as u32;
                s.set_needs_key(f["needsKey"].as_bool().unwrap_or(false));
                if let Some(tx) = f["tx"].as_bool() {
                    s.set_tx(tx);
                }
                if let Some(sh) = f["sharing"].as_u64() {
                    s.sharing = sh as u8;
                }
                if let Some(fields) = f.get("fields") {
                    s.fields = Some(merge(s.fields.as_ref().unwrap(), fields));
                }
                raw::tables(cp)
                    .systems
                    .push(raw::numbered(s, f["number"].as_u64().unwrap_or(0) as u16));
            }
            "ham" => {
                let s = ham_system(&a[0]);
                raw::tables(cp).systems.push(s);
            }
            "sysset" => {
                let s = sys_mut(cp, n0());
                for (k, v) in a[1].as_object().unwrap() {
                    match k.as_str() {
                        "name" => s.name = v.as_str().unwrap().to_string(),
                        "ownId" => s.own_id = v.as_u64().unwrap() as u32,
                        "tx" => s.set_tx(v.as_bool().unwrap()),
                        "needsKey" => s.set_needs_key(v.as_bool().unwrap()),
                        "sharing" => s.sharing = v.as_u64().unwrap() as u8,
                        o => panic!("sysset {o}"),
                    }
                }
            }
            "sysset_fields" => {
                let s = sys_mut(cp, n0());
                s.fields = Some(merge(s.fields.as_ref().unwrap(), &a[1]));
            }
            "sysentry" => {
                let s = sys_mut(cp, n0());
                let e = &mut s.entries[a[1].as_u64().unwrap() as usize];
                for (k, v) in a[2].as_object().unwrap() {
                    let f = e.freq.as_mut().expect("a class 0 entry");
                    match k.as_str() {
                        "rx_hz" => f.rx_hz = v.as_u64().unwrap() as u32,
                        "tx_hz" => f.tx_hz = v.as_u64().unwrap() as u32,
                        "chan" => f.chan = v.as_u64().unwrap() as u16,
                        o => panic!("sysentry {o}"),
                    }
                }
            }
            "entry" => {
                let s = sys_mut(cp, n0());
                let e = entry(s, &a[1]);
                s.entries.push(e);
            }
            "pad_entries" => {
                let s = sys_mut(cp, n0());
                for _ in 0..a[1].as_u64().unwrap() {
                    let e = entry(s, &json!({"cls": 0, "group": 255, "control": false}));
                    s.entries.push(e);
                }
            }
            "traffic" => {
                let k = traffic_key(&a[1], a[1]["id"].as_u64().unwrap() as u32);
                sys_mut(cp, n0()).add_traffic_key(k);
            }
            "traffic_pad" => {
                let s = sys_mut(cp, n0());
                for i in 0..a[1].as_u64().unwrap() {
                    s.add_traffic_key(traffic_key(&a[2], i as u32));
                }
            }
            "traffic_remove" => {
                sys_mut(cp, n0()).remove_traffic_keys(a[1].as_u64().unwrap() as u32);
            }
            "secret" => {
                let s = sys_mut(cp, n0());
                if a[1].is_null() {
                    s.clear_secret();
                } else {
                    // a decoded `Secret` is valid by construction: an invalid one cannot be put in the model
                    let k: [u8; 16] = h(a[1]["key"].as_str().unwrap())
                        .try_into()
                        .unwrap_or_else(|_| panic!("a secret key of the wrong length"));
                    let psn = a[1]["psn"].as_u64().unwrap() as u32;
                    let secret =
                        Secret::new(k, psn).unwrap_or_else(|| panic!("a PSN out of range"));
                    s.set_secret(SecretSlot::Decoded(secret));
                }
            }
            "setk" => {
                let n = n0() as u16;
                let id = a[1].as_u64().unwrap() as u8;
                if id == 0 {
                    cp.set_plain(
                        n,
                        a.get(2).and_then(Value::as_str).unwrap_or("dmr") == "dmr",
                    )
                    .unwrap();
                } else {
                    cp.set_kind(n, Some(Kind::from_id(id, UP))).unwrap();
                }
            }
            "params" => {
                let n = n0() as u16;
                let mut v = serde_json::to_value(cp.params(n).unwrap()).unwrap();
                for (k, val) in a[1].as_object().unwrap() {
                    v[k] = val.clone();
                }
                cp.set_params(n, serde_json::from_value::<Params>(v).unwrap())
                    .unwrap();
            }
            "chsys" => raw::set_system(cp, n0() as u16, a[1].as_u64().map(|n| n as u8)).unwrap(),
            "chfb" => raw::set_fallback(cp, n0() as u16, fallback(&a[1])).unwrap(),
            "sysfb" => {
                let fb = fallback(&a[1]);
                raw::set_system_fallback(sys_mut(cp, n0()), fb);
            }
            "tagtx" => raw::set_tag_tx(cp, n0() as u16, a[1].as_bool().unwrap()),
            "baseown" => raw::set_base_own(cp, n0() as u16, a[1].as_bool().unwrap()),
            "setting" => {
                let f = &a[1];
                match a[0].as_u64().unwrap() {
                    2 => cp.kind_settings.p25.unit_id = f["unit_id"].as_u64().unwrap() as u32,
                    4 => cp.kind_settings.nxdn.unit_id = f["unit_id"].as_u64().unwrap() as u16,
                    k => panic!("setting {k}"),
                }
            }
            "remove" => {
                let n = a[1].as_u64().unwrap() as u16;
                match a[0].as_str().unwrap() {
                    "channels" => cp.remove_channel(n).unwrap(),
                    "contacts" => cp.remove_contact(n).unwrap(),
                    "rxLists" => cp.remove_rx_list(n as u8).unwrap(),
                    "aprs" => cp.remove_aprs(n as u8).unwrap(),
                    "dtmfContacts" => cp.remove_dtmf(n as u8).unwrap(),
                    "systems" => cp.remove_system(n as u8).unwrap(),
                    "zones" => {
                        let i = cp
                            .zones()
                            .iter()
                            .position(|z| z.slot() == Some(n as u8))
                            .unwrap();
                        cp.remove_zone(i).map(|_| ()).unwrap()
                    }
                    t => panic!("remove {t}"),
                }
            }
            "renumber" => {
                let (from, to) = (a[1].as_u64().unwrap() as u16, a[2].as_u64().unwrap() as u16);
                let t = match a[0].as_str().unwrap() {
                    "channels" => Table::Channels,
                    "contacts" => Table::Contacts,
                    "systems" => Table::Systems,
                    t => panic!("renumber {t}"),
                };
                cp.renumber(t, from, to).unwrap();
            }
            "assign" => match a[0].as_str().unwrap() {
                "channels" => cp.assign_numbers_of(Table::Channels),
                t => panic!("assign {t}"),
            },
            o => panic!("op {o}"),
        }
    }
    mark_dangling(cp);
}

fn nums(v: &Value) -> Vec<u16> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_u64().unwrap() as u16)
        .collect()
}

/// A number no record holds stays a number (model.js `linkRefs`): the ops write numbers, this marks those.
pub fn mark_dangling(cp: &mut Codeplug) {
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

/// A case's model: its base decoded as upstream, then its ops. The general keys start as the base holds them.
pub fn build(case: &Value) -> (Codeplug, Extras) {
    let mut cp = decode(&base_image(&case["base"]), UP);
    let mut x = Extras::of(&cp);
    apply(&mut cp, &mut x, &case["ops"]);
    (cp, x)
}

// --- decode.json's normal form ---

fn chan_ref(r: Option<FallbackRef>) -> Value {
    match r {
        None => Value::Null,
        Some(FallbackRef::Channel(n)) => json!({"channel": n}),
        Some(FallbackRef::Number(n)) => json!({"number": n}),
    }
}

fn params_json(p: Option<&Params>) -> Value {
    let Some(p) = p else { return Value::Null };
    let mut v = serde_json::to_value(p).unwrap();
    let o = v.as_object_mut().unwrap();
    o.remove("kind");
    // optional params (JS `optionalParams`) are absent when unset
    o.retain(|k, val| !(k == "tx_key_id" && val.is_null()));
    v
}

/// corpus.mjs `loadNormalize` on the Rust model: the shape of decode.json and of a case's `read_back`.
pub fn normalize(cp: &Codeplug) -> Value {
    let x = Extras::of(cp);
    let mut general = serde_json::to_value(&cp.general).unwrap();
    for name in [
        "arsServer",
        "ipGateway",
        "callEndTone",
        "totWarnTone",
        "batteryTone",
        "txDenyTone",
    ] {
        let v = x
            .area_keys
            .iter()
            .find(|(n, _)| n == name)
            .map_or(Value::Null, |(_, v)| match v {
                AreaValue::Int(i) => json!(i),
                AreaValue::Bool(b) => json!(b),
            });
        general[camel_to_snake(name)] = v;
    }
    for name in ["sigBegin", "sigEnd", "sigIdle"] {
        let v = x.record_keys.iter().find(|(n, _)| n == name).map_or(
            Value::Null,
            |(_, r)| json!({"dmr": r.dmr, "fm": r.fm, "hz": r.hz, "ms": r.ms}),
        );
        general[camel_to_snake(name)] = v;
    }
    let channels: Vec<Value> = cp
        .channels()
        .iter()
        .map(|e| {
            let mut v = serde_json::to_value(e).unwrap();
            let o = v.as_object_mut().unwrap();
            o.remove("privacy");
            let tag = e.kind_id().map(|id| {
                let nf = kind_codec(id, UP).map(|c| c.flags().no_fallback != 0);
                json!({
                    "kind": id,
                    "system": match e.system() {
                        None => Value::Null,
                        Some(n) if e.system_dangling() => json!({"number": n}),
                        Some(n) => json!({"system": n}),
                    },
                    "tx": e.tag_tx(),
                    "base_own": e.base_own(),
                    "fallback": chan_ref(e.fallback()),
                    "no_fallback": match nf { Some(true) => json!(e.no_fallback()), _ => Value::Null },
                    "params": params_json(e.params()),
                })
            });
            o.insert("tag".into(), tag.unwrap_or(Value::Null));
            v
        })
        .collect();
    let zones: Vec<Value> = cp
        .zones()
        .iter()
        .map(|z| json!({"slot": z.slot(), "name": z.name, "channels": z.channels()}))
        .collect();
    let systems: Vec<Value> = cp
        .systems()
        .iter()
        .map(|s| {
            let entries: Vec<Value> = s
                .entries
                .iter()
                .map(|e| {
                    json!({
                        "cls": e.cls, "group": e.group, "control": e.control, "flags": e.flags,
                        "freq": e.freq, "fields": e.fields,
                    })
                })
                .collect();
            json!({
                "number": s.number(), "type_id": s.type_id, "flags": s.flags, "tx": s.tx(),
                "needs_key": s.needs_key(), "sharing": s.sharing, "own_id": s.own_id, "name": s.name,
                "fallback": chan_ref(s.fallback()), "has_secret": s.has_secret(), "fields": s.fields,
                "entries": entries,
                "traffic_keys": s.traffic_keys().iter()
                    .map(|k| json!({"slot": k.slot(), "id": k.id, "flags": k.flags})).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "general": general,
        "channels": channels,
        "zones": zones,
        "contacts": cp.contacts(),
        "rx_lists": cp.rx_lists(),
        "dtmf_contacts": cp.dtmf_contacts(),
        "aprs": cp.aprs(),
        "systems": systems,
        "orphan_entries": cp.orphan_entries(),
        "kind_settings": {"p25": cp.kind_settings.p25, "nxdn": cp.kind_settings.nxdn},
    })
}

/// The first path where two JSON values differ, and the two values there (never a key: the normal form holds none).
pub fn first_diff(a: &Value, b: &Value, path: &str) -> Option<String> {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let keys: BTreeSet<&String> = x.keys().chain(y.keys()).collect();
            keys.into_iter().find_map(|k| {
                first_diff(
                    x.get(k).unwrap_or(&Value::Null),
                    y.get(k).unwrap_or(&Value::Null),
                    &format!("{path}.{k}"),
                )
                .or_else(|| {
                    (x.contains_key(k) != y.contains_key(k))
                        .then(|| format!("{path}.{k}: key in one only"))
                })
            })
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                return Some(format!("{path}: length {} vs {}", x.len(), y.len()));
            }
            x.iter()
                .zip(y)
                .enumerate()
                .find_map(|(i, (p, q))| first_diff(p, q, &format!("{path}[{i}]")))
        }
        _ if a == b => None,
        _ => Some(format!("{path}: {a} vs {b}")),
    }
}

pub fn snake(k: &str) -> String {
    camel_to_snake(k)
}

pub fn camel(k: &str) -> String {
    snake_to_camel(k)
}
