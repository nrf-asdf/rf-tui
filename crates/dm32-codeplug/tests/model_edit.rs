//! The editing API (stage 3b Task 6): kinds set and cleared as channelmodes.js `setKind` does, records removed with
//! model.js `remove()` / channelmodes.js `removeModes` semantics, and records renumbered so that every reference follows
//! its record, as the web app's object references do.
//!
//! Expected bytes come from the web app under Node (conformance/model-cases.mjs and modes-corpus.mjs, via regen.sh):
//! each case is decode, the named edit through the web app's own API, encode. Never edit a golden.
//!
//! The modes corpus holds FAKE secrets: nothing here prints one (its comparisons report offsets only).
use dm32_codeplug::Family;
use std::collections::BTreeMap;

use dm32_codeplug::image::Image;
use dm32_codeplug::model::*;
use dm32_codeplug::modes::Params;
use dm32_codeplug::raw;
use dm32_codeplug::records::{MAX_CHANNELS, member_dangling};
use dm32_codeplug::systems::FallbackRef;
use dm32_codeplug::tags::{Kind, parse_tag};
use serde_json::Value;

mod common;
use common::canon;

type Runs = Vec<(usize, String)>;

const CASES: &str = include_str!("../../../conformance/codeplug/model-cases.json");
const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const MODES_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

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

fn case(name: &str) -> Value {
    let all: Value = serde_json::from_str(CASES).unwrap();
    all["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no model case {name}"))
        .clone()
}

fn h(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn image_of(name: &str) -> Image {
    let mut img = Image::blank();
    for (off, hex) in runs_of(&case(name)["input"]) {
        let v = h(&hex);
        img.bytes_mut()[off..off + v.len()].copy_from_slice(&v);
    }
    img
}

fn runs(a: &Image, b: &Image) -> Runs {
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
        out.push((i, b[i..j].iter().map(|x| format!("{x:02x}")).collect()));
        i = j;
    }
    out
}

/// decode, edit, encode: the runs encode changed against the input must be the web app's. The images of these cases
/// hold no secret, so a diff may be shown.
fn run(name: &str, edit: impl FnOnce(&mut Codeplug)) {
    let img = image_of(name);
    let mut cp = decode(&img, Family::Fork);
    edit(&mut cp);
    common::assert_integrity_silent(&cp, name);
    let out = encode(&cp).unwrap();
    let want = runs_of(&case(name)["expect_patch"]);
    assert!(!want.is_empty(), "case {name} is a no-op in JS");
    assert_eq!(runs(&img, &out), want, "{name}");
}

fn ch(cp: &Codeplug, n: u16) -> &ChannelEntry {
    cp.channels()
        .iter()
        .find(|e| e.channel.number() == n)
        .unwrap()
}

// --- setKind ---

#[test]
fn set_kind_on_a_plain_channel_matches_js() {
    run("kind_set_plain", |cp| {
        cp.set_kind(5, Some(Kind::Nxdn)).unwrap()
    });
    let mut cp = decode(&image_of("kind_set_plain"), Family::Fork);
    cp.set_kind(5, Some(Kind::Nxdn)).unwrap();
    let e = ch(&cp, 5);
    assert_eq!(e.kind(), Some(Kind::Nxdn));
    // a plain FM channel that may transmit: NXDN transmits by default
    assert!(e.tag_tx());
    // the safe stand-in record: DMR, receive only
    assert!(e.channel.dmr && e.channel.flags.rx_only);
    assert!(matches!(e.params(), Some(Params::Nxdn { .. })));
    assert!(e.tag().is_none(), "a new kind has no tag as read");
}

#[test]
fn set_kind_then_clear_restores_rx_only_from_the_tag_tx_bit() {
    run("kind_set_then_clear", |cp| {
        cp.set_kind(5, Some(Kind::Nxdn)).unwrap();
        cp.set_kind(5, None).unwrap();
    });
    let mut cp = decode(&image_of("kind_set_then_clear"), Family::Fork);
    cp.set_kind(5, Some(Kind::Nxdn)).unwrap();
    cp.set_kind(5, None).unwrap();
    let e = ch(&cp, 5);
    assert_eq!(e.kind(), None);
    assert!(e.channel.dmr, "setKind 0 defaults to mode dmr");
    assert!(!e.channel.flags.rx_only, "it transmitted, so rxOnly is off");
}

#[test]
fn clearing_to_fm_switching_and_leaving_an_unknown_kind_match_js() {
    run("kind_clear_fm", |cp| cp.set_plain(3, false).unwrap());
    run("kind_switch", |cp| cp.set_kind(3, Some(Kind::Ysf)).unwrap());
    run("kind_from_unknown", |cp| {
        cp.set_kind(7, Some(Kind::Nxdn)).unwrap()
    });
}

#[test]
fn set_each_kind_matches_js() {
    let names = [
        "kind_each_1",
        "kind_each_2",
        "kind_each_3",
        "kind_each_4",
        "kind_each_5",
        "kind_each_6",
        "kind_each_7",
        "kind_each_8",
        "kind_each_9",
    ];
    for (id, name) in (1..=9u8).zip(names) {
        run(name, |cp| {
            cp.set_kind(5, Some(Kind::from_id(id, Family::Fork)))
                .unwrap()
        });
    }
    // T3 and P25T link the first system of their type and take its control channel
    let mut cp = decode(&image_of("kind_each_1"), Family::Fork);
    cp.set_kind(5, Some(Kind::T3)).unwrap();
    assert_eq!(ch(&cp, 5).system(), Some(1));
    assert_eq!(
        (ch(&cp, 5).channel.rx_hz, ch(&cp, 5).channel.tx_hz),
        (451_000_000, 456_000_000)
    );
    cp.set_kind(6, Some(Kind::P25T)).unwrap();
    assert_eq!(ch(&cp, 6).system(), Some(2));
    assert!(!ch(&cp, 6).tag_tx(), "P25T does not transmit by default");
}

#[test]
fn a_receive_only_channel_gets_a_kind_that_does_not_transmit() {
    run("kind_set_rxonly", |cp| {
        cp.set_kind(6, Some(Kind::Nxdn)).unwrap()
    });
}

#[test]
fn clearing_a_kind_without_frequencies_of_its_own_is_receive_only() {
    run("kind_clear_t3", |cp| cp.set_kind(1, None).unwrap());
    let mut cp = decode(&image_of("kind_clear_t3"), Family::Fork);
    assert!(ch(&cp, 1).tag_tx());
    cp.set_kind(1, None).unwrap();
    assert!(ch(&cp, 1).channel.flags.rx_only);
}

#[test]
fn a_keyed_p25t_channel_never_transmits() {
    run("params_p25t_keyed", |cp| {
        let Some(Params::P25t {
            follow_all,
            des,
            key_id,
            ..
        }) = cp.params(2).cloned()
        else {
            panic!("channel 2 is P25T");
        };
        cp.set_params(
            2,
            Params::P25t {
                follow_all,
                aes: true,
                des,
                key_id,
            },
        )
        .unwrap();
    });
}

#[test]
fn set_kind_and_set_params_refuse_what_js_cannot_do() {
    let mut cp = decode(&image_of("kind_each_1"), Family::Fork);
    assert_eq!(
        cp.set_kind(5, Some(Kind::Unknown(0x42))),
        Err(EditError::UnknownKind(0x42))
    );
    assert_eq!(
        cp.set_kind(999, Some(Kind::Nxdn)),
        Err(EditError::NoRecord {
            table: Table::Channels,
            number: 999
        })
    );
    // a plain channel has no parameters
    assert_eq!(cp.params(5), None);
    assert!(matches!(
        cp.set_params(5, Params::Am {}),
        Err(EditError::NotAKind { channel: 5 })
    ));
    // another kind's parameters are refused, never written
    cp.set_kind(5, Some(Kind::Nxdn)).unwrap();
    let before = cp.clone();
    assert!(matches!(
        cp.set_params(5, Params::Am {}),
        Err(EditError::Params(_))
    ));
    assert_eq!(ch(&cp, 5), ch(&before, 5));
    // setting the kind it already has changes nothing
    cp.set_kind(5, Some(Kind::Nxdn)).unwrap();
    assert_eq!(ch(&cp, 5), ch(&before, 5));
}

// --- remove ---

#[test]
fn removals_match_js() {
    run("remove_contact_used", |cp| cp.remove_contact(1).unwrap());
    run("remove_rxlist", |cp| cp.remove_rx_list(1).unwrap());
    run("remove_system", |cp| cp.remove_system(1).unwrap());
    run("sys_fallback_target_removed", |cp| {
        cp.remove_channel(1).unwrap()
    });
    run("fallback_target_removed", |cp| {
        cp.remove_channel(1).unwrap()
    });
    run("remove_aprs", |cp| cp.remove_aprs(1).unwrap());
}

#[test]
fn removal_clears_every_reference() {
    let mut cp = decode(&image_of("remove_contact_used"), Family::Fork);
    cp.remove_contact(1).unwrap();
    assert_eq!(ch(&cp, 2).channel.tx_contact(), 0);
    assert!(cp.rx_lists().iter().all(|l| !l.members().contains(&1)));

    let mut cp = decode(&image_of("remove_system"), Family::Fork);
    cp.remove_system(1).unwrap();
    for n in [1, 3] {
        let e = ch(&cp, n);
        assert_eq!(e.kind_id(), None, "channel {n} is plain");
        assert!(e.channel.dmr && e.channel.flags.rx_only, "channel {n}");
    }
    assert_eq!(ch(&cp, 4).kind(), Some(Kind::T3), "channel 4 had no system");

    let mut cp = decode(&image_of("fallback_target_removed"), Family::Fork);
    assert_eq!(ch(&cp, 4).fallback(), Some(FallbackRef::Channel(1)));
    cp.remove_channel(1).unwrap();
    assert_eq!(ch(&cp, 4).fallback(), None);
    assert!(cp.zones().iter().all(|z| !z.channels().contains(&1)));

    assert_eq!(
        cp.remove_contact(77),
        Err(EditError::NoRecord {
            table: Table::Contacts,
            number: 77
        })
    );
}

// --- renumber ---

#[test]
fn renumbers_match_js() {
    run("renumber_fallback_target", |cp| {
        cp.renumber(Table::Channels, 1, 12).unwrap()
    });
    run("renumber_tagged", |cp| {
        cp.renumber(Table::Channels, 4, 14).unwrap()
    });
    run("renumber_sys_fallback", |cp| {
        cp.renumber(Table::Channels, 1, 5).unwrap()
    });
    run("renumber_lucz", |cp| {
        cp.renumber(Table::Channels, 2, 9).unwrap()
    });
    run("renumber_contact", |cp| {
        cp.renumber(Table::Contacts, 1, 9).unwrap()
    });
    run("renumber_rxlist", |cp| {
        cp.renumber(Table::RxLists, 1, 5).unwrap()
    });
    run("renumber_system", |cp| {
        cp.renumber(Table::Systems, 1, 7).unwrap()
    });
    // one tagged channel that is a zone member and another tagged channel's fallback target
    run("renumber_tagged_fb_zone", |cp| {
        cp.renumber(Table::Channels, 1, 20).unwrap()
    });
    // the editor's move swaps two numbers: through a free one here, as a number is never shared
    run("swap_channels", |cp| {
        cp.renumber(Table::Channels, 1, 500).unwrap();
        cp.renumber(Table::Channels, 2, 1).unwrap();
        cp.renumber(Table::Channels, 500, 2).unwrap();
    });
}

#[test]
fn the_vfos_references_follow_and_are_cleared() {
    run("vfo_remove_contact", |cp| cp.remove_contact(1).unwrap());
    run("vfo_renumber_refs", |cp| {
        cp.renumber(Table::Contacts, 1, 9).unwrap();
        cp.renumber(Table::RxLists, 1, 5).unwrap();
        cp.renumber(Table::Contacts, 2, 3).unwrap();
    });
}

#[test]
fn renumbering_onto_a_taken_or_dangling_number_is_refused() {
    let img = image_of("renumber_fallback_target");
    let mut cp = decode(&img, Family::Fork);
    let before = format!("{cp:?}");
    let refused = [
        (Table::Channels, 1, 2, "occupied"),
        (Table::Contacts, 1, 2, "occupied"),
        (Table::RxLists, 1, 3, "occupied"),
        (Table::Channels, 1, 0, "range"),
        (Table::Channels, 1, MAX_CHANNELS + 1, "range"),
        (Table::RxLists, 1, 77, "range"),
        (Table::Channels, 8, 20, "missing"),
        (Table::Aprs, 1, 2, "missing"),
        (Table::Dtmf, 1, 2, "missing"),
    ];
    for (t, from, to, why) in refused {
        let r = cp.renumber(t, from, to);
        let ok = match why {
            "occupied" => {
                r == Err(EditError::Occupied {
                    table: t,
                    number: to,
                })
            }
            "range" => {
                r == Err(EditError::OutOfRange {
                    table: t,
                    number: to,
                })
            }
            "missing" => {
                r == Err(EditError::NoRecord {
                    table: t,
                    number: from,
                })
            }
            _ => r == Err(EditError::Unsupported { table: t }),
        };
        assert!(ok, "{t:?} {from} -> {to}: {r:?}");
    }
    // channel 4's tag names system 2, which the image does not hold: a system renumbered onto 2 would alias it
    let mut sys = decode(&image_of("renumber_system"), Family::Fork);
    sys.renumber(Table::Systems, 2, 9).unwrap();
    assert_eq!(ch(&sys, 2).system(), Some(9));
    let mut cp2 = decode(&image_of("renumber_fallback_target"), Family::Fork);
    assert_eq!(ch(&cp2, 4).system(), Some(2));
    assert_eq!(cp2.systems().len(), 0);
    // no system at all to renumber: refused as missing
    assert!(cp2.renumber(Table::Systems, 1, 2).is_err());
    assert_eq!(
        format!("{cp:?}"),
        before,
        "a refused renumber changes nothing"
    );
}

#[test]
fn a_dangling_reference_is_never_aliased_by_renumber() {
    // rich: channel 4's tag names system 2 (none stored); a stale contact reference would be the same
    let mut cp = decode(&image_of("standin_unedited"), Family::Fork);
    // channel 4 (NOSYS) has no system; give channel 1 a dangling system number instead
    // only `decode` makes a dangling link (set_system refuses one): `raw`, tests only
    assert!(cp.set_system(1, Some(9)).is_err());
    dm32_codeplug::raw::set_system(&mut cp, 1, Some(9)).unwrap();
    assert_eq!(
        cp.renumber(Table::Systems, 1, 9),
        Err(EditError::Dangling {
            table: Table::Systems,
            number: 9
        })
    );
    // a fallback to a number no channel holds is a dangling reference too
    assert!(cp.set_fallback(1, Some(FallbackRef::Number(40))).is_err());
    dm32_codeplug::raw::set_fallback(&mut cp, 1, Some(FallbackRef::Number(40))).unwrap();
    assert_eq!(
        cp.renumber(Table::Channels, 2, 40),
        Err(EditError::Dangling {
            table: Table::Channels,
            number: 40
        })
    );
}

// --- encode in place: the web app's encode changes its live model ---

type Step = Box<dyn Fn(&mut Codeplug)>;

/// decode, then for each step the edit and `encode_in_place`: the last image's patch and the model after it must be
/// the web app's (`model_after`, the corpus normaliser's serde shape).
fn run_in_place(name: &str, steps: Vec<Step>) {
    let img = image_of(name);
    let mut cp = decode(&img, Family::Fork);
    let mut out = None;
    for step in &steps {
        step(&mut cp);
        common::assert_integrity_silent(&cp, name);
        out = Some(cp.encode_in_place().unwrap());
    }
    let c = case(name);
    assert_eq!(
        runs(&img, &out.unwrap()),
        runs_of(&c["expect_patch"]),
        "{name}: bytes"
    );
    assert_eq!(
        canon(serde_json::to_value(&cp).unwrap()),
        canon(c["model_after"].clone()),
        "{name}: the model after encode"
    );
}

#[test]
fn encode_in_place_syncs_the_stand_in_into_the_model() {
    run_in_place(
        "encode_syncs_standin",
        vec![
            Box::new(|cp| {
                cp.edit_channel(1, |c| {
                    c.rx_hz = 145_500_000;
                    c.tx_hz = 145_500_000;
                })
                .unwrap();
            }),
            Box::new(|cp| cp.set_kind(1, None).unwrap()),
        ],
    );
    // the pure encode leaves the model as it was: the same two steps then write the perturbed frequency
    let img = image_of("encode_syncs_standin");
    let mut cp = decode(&img, Family::Fork);
    cp.edit_channel(1, |c| c.rx_hz = 145_500_000).unwrap();
    encode(&cp).unwrap();
    assert_eq!(ch(&cp, 1).channel.rx_hz, 145_500_000);
    cp.sync_modes();
    assert_eq!(ch(&cp, 1).channel.rx_hz, 451_000_000);
}

#[test]
fn encode_in_place_numbers_the_model() {
    run_in_place(
        "encode_numbers_model",
        vec![
            Box::new(|cp| cp.unnumber(Table::Channels, 130).unwrap()),
            Box::new(|cp| {
                cp.edit_channel(8, |c| c.name = "EIGHT".into()).unwrap();
            }),
        ],
    );
}

#[test]
fn encode_in_place_writes_the_zone_and_key_slots_back() {
    // rich: zone ZB is stored at slot 3 and packed to 1; the new key (FAKE) takes slot 0
    run_in_place(
        "encode_slots_model",
        vec![
            Box::new(|cp| {
                let alg = dm32_codeplug::keyring::KeyAlg::from_token("dmr").unwrap();
                cp.add_key(dm32_codeplug::keyring::Key::new(
                    alg,
                    20,
                    0,
                    &"3CC3".repeat(16),
                ))
                .unwrap();
            }),
            Box::new(|cp| cp.edit_zone(1, |z| z.name = "ZB2".into()).unwrap()),
        ],
    );
    // explicitly: after the first encode the new key holds the slot it was written at (channelmodes.js:314-319,
    // `if (k.slot == null) { ...; k.slot = n; }`), and the zones their written slots
    let mut cp = decode(&image_of("encode_slots_model"), Family::Fork);
    let alg = dm32_codeplug::keyring::KeyAlg::from_token("dmr").unwrap();
    cp.add_key(dm32_codeplug::keyring::Key::new(
        alg,
        20,
        0,
        &"3CC3".repeat(16),
    ))
    .unwrap();
    assert_eq!(cp.keyring().keys()[0].slot(), None);
    cp.encode_in_place().unwrap();
    assert_eq!(cp.keyring().keys()[0].slot(), Some(0));
    assert_eq!(
        cp.zones().iter().map(|z| z.slot()).collect::<Vec<_>>(),
        [Some(0), Some(1)]
    );
}

// --- assign_numbers ---

#[test]
fn a_record_with_a_blank_number_takes_the_lowest_free_one_and_its_references_follow() {
    run("assign_blank_number", |cp| {
        cp.unnumber(Table::Channels, 130).unwrap();
        cp.assign_numbers();
    });
    run("assign_blank_tagged", |cp| {
        cp.unnumber(Table::Channels, 10).unwrap();
        cp.assign_numbers();
    });
    // without assign_numbers, encode numbers it the same way (JS encode's numberAll)
    run("assign_blank_number", |cp| {
        cp.unnumber(Table::Channels, 130).unwrap()
    });
    let mut cp = decode(&image_of("assign_blank_number"), Family::Fork);
    cp.unnumber(Table::Channels, 130).unwrap();
    assert!(!cp.is_numbered(Table::Channels, ch_named(&cp, "BANK1")));
    let zb = cp.zones()[1].channels().to_vec();
    cp.assign_numbers();
    assert_eq!(ch_named(&cp, "BANK1"), 8);
    assert_eq!(cp.zones()[1].channels(), [zb[0], zb[1], 8]);
}

fn ch_named(cp: &Codeplug, name: &str) -> u16 {
    cp.channels()
        .iter()
        .find(|e| e.channel.name == name)
        .unwrap()
        .channel
        .number()
}

// --- the property: every reference resolves to the same record after any renumbering ---

/// What a reference resolves to: a record (by its stable name) or a number no record holds.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum To {
    Rec(String),
    Dangling(u16),
    None,
}

fn resolve(cp: &Codeplug) -> BTreeMap<String, To> {
    let chan = |n: u16| match n {
        0 => To::None,
        n => cp
            .channels()
            .iter()
            .find(|e| e.channel.number() == n)
            .map_or(To::Dangling(n), |e| To::Rec(e.channel.name.clone())),
    };
    let contact = |n: u16| match n {
        0 => To::None,
        n => cp
            .contacts()
            .iter()
            .find(|c| c.number() == n)
            .map_or(To::Dangling(n), |c| To::Rec(c.name.clone())),
    };
    let list = |n: u8| match n {
        0 => To::None,
        n => cp
            .rx_lists()
            .iter()
            .find(|l| l.number() == n)
            .map_or(To::Dangling(n as u16), |l| To::Rec(l.name.clone())),
    };
    let system = |n: Option<u8>| match n {
        None => To::None,
        Some(n) => cp
            .systems()
            .iter()
            .find(|s| s.number() == n)
            .map_or(To::Dangling(n as u16), |s| To::Rec(s.name.clone())),
    };
    let fb = |f: Option<FallbackRef>| match f {
        None => To::None,
        Some(FallbackRef::Channel(n)) => chan(n),
        Some(FallbackRef::Number(n)) => To::Dangling(n),
    };
    // a reference that is a number as read stays that number, whatever record later takes it (JS keeps a number)
    let loose = |on: bool, n: u16, to: To| if on && n != 0 { To::Dangling(n) } else { to };
    let aprs = |n: u8| match n {
        0 => To::None,
        n => cp
            .aprs()
            .iter()
            .find(|a| a.number() == n)
            .map_or(To::Dangling(n as u16), |a| To::Rec(a.name.clone())),
    };
    let mut out = BTreeMap::new();
    for (i, v) in cp.vfo().iter().enumerate() {
        if let Some(c) = v {
            let d = c.dangling();
            out.insert(
                format!("vfo{i}.contact"),
                loose(d.contact, c.tx_contact(), contact(c.tx_contact())),
            );
            out.insert(
                format!("vfo{i}.rx_list"),
                loose(d.rx_list, c.rx_list() as u16, list(c.rx_list())),
            );
            out.insert(
                format!("vfo{i}.aprs"),
                loose(d.aprs, c.aprs() as u16, aprs(c.aprs())),
            );
        }
    }
    for e in cp.channels() {
        let c = &e.channel;
        let d = c.dangling();
        out.insert(
            format!("{}.aprs", c.name),
            loose(d.aprs, c.aprs() as u16, aprs(c.aprs())),
        );
        out.insert(
            format!("{}.contact", c.name),
            loose(d.contact, c.tx_contact(), contact(c.tx_contact())),
        );
        out.insert(
            format!("{}.rx_list", c.name),
            loose(d.rx_list, c.rx_list() as u16, list(c.rx_list())),
        );
        out.insert(
            format!("{}.system", c.name),
            match e.system() {
                Some(n) if e.system_dangling() => To::Dangling(n as u16),
                s => system(s),
            },
        );
        out.insert(format!("{}.fallback", c.name), fb(e.fallback()));
        out.insert(
            format!("{}.tag", c.name),
            match e.kind_id() {
                Some(k) => To::Rec(format!("kind {k}")),
                None => To::None,
            },
        );
    }
    for (i, z) in cp.zones().iter().enumerate() {
        for (j, &n) in z.channels().iter().enumerate() {
            out.insert(
                format!("zone {i}.{j}"),
                loose(member_dangling(z.dangling(), j), n, chan(n)),
            );
        }
    }
    for l in cp.rx_lists() {
        for (j, &n) in l.members().iter().enumerate() {
            out.insert(
                format!("{}.{j}", l.name),
                loose(member_dangling(l.dangling(), j), n, contact(n)),
            );
        }
    }
    for s in cp.systems() {
        out.insert(format!("{}.fallback", s.name), fb(s.fallback()));
    }
    out
}

/// Every record renamed to a unique stable identity (the names are the test's, not the image's). Names are open
/// fields; `raw` (tests only) reaches every record whatever its number.
fn with_identities(mut cp: Codeplug) -> Codeplug {
    let t = raw::tables(&mut cp);
    for (i, e) in t.channels.iter_mut().enumerate() {
        e.channel.name = format!("C{i}");
    }
    for (i, c) in t.contacts.iter_mut().enumerate() {
        c.name = format!("K{i}");
    }
    for (i, l) in t.rx_lists.iter_mut().enumerate() {
        l.name = format!("L{i}");
    }
    // a system of a type this crate does not know is written back as found, its name too
    for (i, s) in t
        .systems
        .iter_mut()
        .enumerate()
        .filter(|(_, s)| s.fields.is_some())
    {
        s.name = format!("S{i}");
    }
    cp
}

/// A small deterministic generator (xorshift32).
struct Rng(u32);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
    fn pick<T: Copy>(&mut self, v: &[T]) -> Option<T> {
        (!v.is_empty()).then(|| v[self.next() as usize % v.len()])
    }
}

fn numbers(cp: &Codeplug, t: Table) -> Vec<u16> {
    match t {
        Table::Channels => cp.channels().iter().map(|e| e.channel.number()).collect(),
        Table::Contacts => cp.contacts().iter().map(|c| c.number()).collect(),
        Table::RxLists => cp.rx_lists().iter().map(|l| l.number() as u16).collect(),
        Table::Systems => cp.systems().iter().map(|s| s.number() as u16).collect(),
        Table::Dtmf => cp
            .dtmf_contacts()
            .iter()
            .map(|d| d.number() as u16)
            .collect(),
        Table::Aprs => cp.aprs().iter().map(|a| a.number() as u16).collect(),
    }
}

fn max_of(t: Table) -> u32 {
    match t {
        Table::Channels | Table::Contacts => 1024,
        Table::RxLists => 76,
        Table::Systems => 255,
        Table::Dtmf => 63,
        Table::Aprs => 8,
    }
}

#[test]
fn every_reference_follows_its_record_through_any_renumbering() {
    let corpora = [
        ("corpus", Image::from_bytes(CORPUS)),
        ("modes corpus", Image::from_bytes(MODES_CORPUS)),
        ("settled rich", image_of("settled_unedited")),
        ("vfos", image_of("vfo_renumber_refs")),
        ("stand-ins", image_of("kind_each_1")),
    ];
    let tables = [
        Table::Channels,
        Table::Contacts,
        Table::RxLists,
        Table::Aprs,
        Table::Systems,
    ];
    for (name, img) in corpora {
        for seed in [1u32, 7, 0x1234_5678] {
            let mut cp = with_identities(decode(&img, Family::Fork));
            let want = resolve(&cp);
            let mut rng = Rng(seed);
            let mut done = 0;
            for _ in 0..300 {
                let t = rng.pick(&tables).unwrap();
                let Some(from) = rng.pick(&numbers(&cp, t)) else {
                    continue;
                };
                match rng.next() % 8 {
                    // unnumber, then (sometimes later) assign_numbers. The corpus holds a dangling APRS reference (#2),
                    // and assign_numbers gives an unnumbered configuration 2: the reference stays a number, as in JS
                    0 if t != Table::Systems => {
                        cp.unnumber(t, from).unwrap();
                    }
                    1 => cp.assign_numbers(),
                    _ => {
                        let to = (rng.next() % max_of(t)) as u16 + 1;
                        let before = resolve(&cp);
                        match cp.renumber(t, from, to) {
                            Ok(()) => done += 1,
                            Err(_) => assert_eq!(
                                resolve(&cp),
                                before,
                                "{name}: a refusal changed nothing"
                            ),
                        }
                    }
                }
                assert_eq!(resolve(&cp), want, "{name} seed {seed}: in the model");
            }
            assert!(done > 50, "{name}: only {done} renumbers took");
            cp.assign_numbers();
            assert_eq!(
                resolve(&cp),
                want,
                "{name} seed {seed}: after assign_numbers"
            );
            // and the bytes: encode, decode, and every reference still names the same record
            let back = decode(&encode(&cp).unwrap(), Family::Fork);
            assert_eq!(
                resolve(&back),
                want,
                "{name} seed {seed}: after encode and decode"
            );
        }
    }
}

#[test]
fn a_tag_follows_its_channel_and_a_stale_tag_is_kept() {
    // the settled rich image: channel 4's tag moves with it; the tag at 20 (no channel) went at settle
    let img = image_of("renumber_tagged");
    let mut cp = decode(&img, Family::Fork);
    cp.renumber(Table::Channels, 4, 14).unwrap();
    let back = decode(&encode(&cp).unwrap(), Family::Fork);
    assert_eq!(ch(&back, 14).kind(), Some(Kind::P25T));
    assert!(back.kv().entries.iter().all(|(k, _)| *k != 0x0403));
    // a tag whose check is the image's name at its number goes; any other (stale) tag stays
    run("stale_tags", |cp| {
        let n = cp.channels()[1].channel.number();
        cp.edit_channel(n, |c| c.name = "NEWNAME".into()).unwrap();
    });
    let mut cp = decode(&image_of("stale_tags"), Family::Fork);
    let n = cp.channels()[1].channel.number();
    cp.edit_channel(n, |c| c.name = "NEWNAME".into()).unwrap();
    let out = decode(&encode(&cp).unwrap(), Family::Fork);
    let tag1 = out
        .kv()
        .entries
        .iter()
        .find(|(k, _)| *k == 0x0400)
        .map(|(_, v)| v.clone());
    assert!(
        tag1.as_deref()
            .and_then(|t| parse_tag(t, Family::Fork))
            .is_some(),
        "the stale tag at 1 is kept"
    );
    assert!(out.kv().entries.iter().all(|(k, _)| *k != 0x0401));
}
