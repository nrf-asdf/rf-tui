//! The sim must reproduce every reply the web app's own `FakeCpsRadio` gave (conformance/traces).
use std::time::Duration;

use dm32_proto::transport::Transport;
use dm32_sim::{SimConfig, SimRadio, synthetic_image};
use sha2::{Digest, Sha256};

const TRACE: &str = include_str!("../../../conformance/traces/fakecps-dm32.json");

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn trace() -> serde_json::Value {
    serde_json::from_str(TRACE).unwrap()
}

#[test]
fn sim_reproduces_every_rx() {
    let t = trace();
    let exchanges = t["exchanges"].as_array().unwrap();
    assert_eq!(
        exchanges.len(),
        21,
        "regenerate the trace or update this count"
    );
    // Key exchanges are found by name, so a reordered trace cannot pass by position.
    for name in [
        "VERSION",
        "INFO_CHIP",
        "STORAGE INFO",
        "R 9 area info",
        "STORAGE READ",
    ] {
        assert!(
            exchanges.iter().any(|e| e["name"] == name),
            "no exchange named {name:?}"
        );
    }
    for e in exchanges {
        let mut r = SimRadio::new(SimConfig::jsfake_dm32());
        r.write_all(&unhex(e["tx"].as_str().unwrap())).unwrap();
        let mut got = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = r.read(&mut buf, Duration::from_millis(10)).unwrap();
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
        }
        assert_eq!(
            hex(&got),
            e["rx"].as_str().unwrap(),
            "exchange {}",
            e["name"]
        );
    }
}

#[test]
fn image_sha_matches() {
    let t = trace();
    let img = &t["image"];
    let bytes = synthetic_image(
        img["len"].as_u64().unwrap() as usize,
        img["seed"].as_u64().unwrap() as u32,
    );
    assert_eq!(
        hex(&Sha256::digest(&bytes)),
        img["sha256"].as_str().unwrap()
    );
    assert_eq!(img["len"], 0x20000);
    assert_eq!(img["seed"], 0x1234_5678);
}
