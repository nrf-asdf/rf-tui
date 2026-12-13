//! `validate` on an upstream model, held to upstream RadioFoundry's own `validate()` (codeplug-upstream/
//! validate-cases.json): the problems in order, each with its record's position and the English line upstream's
//! Problems tab shows; and the image upstream's `encode` writes for each case that carries one.
//!
//! Every key here is FAKE: images are compared by offsets only.
use std::collections::BTreeMap;

use dm32_codeplug::messages::{
    FIELDS, FORK_ONLY_PROBLEMS, PROBLEMS, UPSTREAM_FIELDS, UPSTREAM_PROBLEMS,
};
use dm32_codeplug::validate::{Problem, ValidateOpts, message, validate_with};
use serde_json::Value;

mod common;
use common::canon;
use common::upstream::{base_image, build, differ_at, patched};

const CASES: &str = include_str!("../../../conformance/codeplug-upstream/validate-cases.json");

fn all() -> Value {
    serde_json::from_str(CASES).unwrap()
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

fn js_shape(p: &Value) -> Value {
    let mut o = p.as_object().unwrap().clone();
    o.remove("item_index");
    o.remove("message");
    Value::Object(o)
}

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
        let extra = match got.get(want.len()) {
            Some(p) => format!("first extra: {}", p.code),
            None => format!("first missing: {}", want[got.len()]["code"]),
        };
        return Err(format!(
            "{} problems, want {}; {extra}",
            got.len(),
            want.len()
        ));
    }
    Ok(())
}

/// Not replayable on the Rust model (as for the fork, tests/validate.rs): a decoded `Secret` is valid by construction,
/// so `mode_secret_bad` cannot be raised; a system's own ID is a `u32`, so 2^32 cannot be held.
const NOT_REPLAYED: &[&str] = &["t3_secret_bad", "aes_own_id"];

#[test]
fn upstream_validate_matches() {
    let cases = all()["cases"].as_array().unwrap().clone();
    assert!(cases.len() >= 100, "{} cases", cases.len());
    let failures: Vec<String> = cases
        .iter()
        .filter(|c| !NOT_REPLAYED.contains(&c["name"].as_str().unwrap()))
        .filter_map(|c| run_case(c).err().map(|e| format!("{}: {e}", c["name"])))
        .collect();
    assert!(
        failures.is_empty(),
        "{} cases differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Cases whose encoded image needs the general settings' keys, which the Rust model does not carry (the settings
/// area's scalar and signaling records upstream's `encodeGeneral` writes).
fn writes_general_keys(c: &Value) -> bool {
    c["ops"]
        .as_array()
        .unwrap()
        .iter()
        .any(|op| op[0] == "area_key" || op[0] == "sig")
}

/// Each case with no errors and an `encoded` image: upstream's `encode` of the same model, byte for byte.
#[test]
fn upstream_validate_cases_encode_as_upstream() {
    let mut n = 0;
    let mut bad = Vec::new();
    for c in all()["cases"].as_array().unwrap() {
        let Some(patch) = c.get("encoded") else {
            continue;
        };
        if NOT_REPLAYED.contains(&c["name"].as_str().unwrap()) {
            continue;
        }
        if writes_general_keys(c) {
            continue;
        }
        let (mut cp, _) = build(c);
        let img = match cp.encode_in_place() {
            Ok(i) => i,
            Err(e) => {
                bad.push(format!("{}: {e}", c["name"]));
                continue;
            }
        };
        let want = patched(base_image(&c["base"]), patch);
        let at = differ_at(want.bytes(), img.bytes());
        if !at.is_empty() {
            bad.push(format!("{}: differs at {at:x?}", c["name"]));
        }
        n += 1;
    }
    assert!(n >= 30, "only {n} cases carry an image");
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The upstream English table is upstream's pinned catalogue: the fork's, less its own codes, with upstream's texts.
#[test]
fn upstream_messages_are_the_pinned_catalogue() {
    let cat = all()["catalogue"].as_object().unwrap().clone();
    let mut ours: BTreeMap<String, &str> = BTreeMap::new();
    for (k, v) in PROBLEMS
        .iter()
        .filter(|(k, _)| !FORK_ONLY_PROBLEMS.contains(k))
    {
        ours.insert(format!("editor.problem.{k}"), v);
    }
    for (k, v) in UPSTREAM_PROBLEMS {
        ours.insert(format!("editor.problem.{k}"), v);
    }
    for (k, v) in FIELDS.iter().chain(UPSTREAM_FIELDS) {
        ours.insert(format!("editor.field.{k}"), v);
    }
    let theirs: BTreeMap<String, &str> = cat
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
        "the upstream catalogue differs at {differ:?}"
    );
}
