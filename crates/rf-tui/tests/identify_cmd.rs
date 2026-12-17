use dm32_proto::cps::R9_REQUEST;
use dm32_proto::crc::crc16_ccitt_false;
use dm32_proto::debuglink::{CMD_VERSION, encode};
use dm32_proto::identify::Timing;
use dm32_proto::serial::OpenError;
use dm32_proto::stock::PSEARCH;
use dm32_proto::testutil::ScriptedTransport;
use dm32_proto::transport::Transport;
use dm32_sim::{SimConfig, SimRadio};
use rf_tui::cli::run_identify_with;
use std::time::Duration;

const R9_HEX: &str = "52002e03000000060000003134346663373733000000000000000032303236313132393230353432390000184000000000";

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn version_reply() -> Vec<u8> {
    let mut f = include_bytes!("../../dm32-proto/tests/fixtures/version-144fc773.bin").to_vec();
    f[3] = 1;
    let n = f.len();
    let crc = crc16_ccitt_false(&f[2..n - 2]);
    f[n - 2..].copy_from_slice(&crc.to_le_bytes());
    f
}

fn fast() -> dm32_proto::identify::Timing {
    dm32_proto::identify::Timing {
        reply: Duration::from_millis(40),
        stock_gap: Duration::from_millis(40),
    }
}

fn run(t: ScriptedTransport, json: bool) -> (i32, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_identify_with(
        move |_| Ok(Box::new(t) as Box<dyn Transport>),
        "fake",
        json,
        &fast(),
        &rf_tui::compat::embedded_list(),
        &mut out,
        &mut err,
    );
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn openfw_known_exit0() {
    let mut t = ScriptedTransport::new();
    t.on(&encode(CMD_VERSION, 1, &[]).unwrap(), &version_reply())
        .on(&R9_REQUEST, &hex(R9_HEX));
    let (code, out, _) = run(t, false);
    assert_eq!(code, 0);
    assert!(out.contains("144fc773"), "{out}");
    assert!(out.contains("DM-32UV"), "{out}");
    assert!(out.contains("access: read & write"), "{out}");
}

fn run_sim(cfg: SimConfig, list: &known_good::List, json: bool) -> (i32, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_identify_with(
        move |_| Ok(Box::new(SimRadio::new(cfg)) as Box<dyn Transport>),
        "fake",
        json,
        &Timing {
            reply: Duration::from_millis(300),
            stock_gap: Duration::from_millis(50),
        },
        list,
        &mut out,
        &mut err,
    );
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

/// A list that admits no build at all.
fn empty_list() -> known_good::List {
    known_good::List {
        epochs: Vec::new(),
        waivers: Vec::new(),
        ..rf_tui::compat::embedded_list()
    }
}

#[test]
fn openfw_known_exit0_upstream() {
    let (code, out, err) = run_sim(
        SimConfig::upstream(),
        &rf_tui::compat::embedded_list(),
        false,
    );
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("dd35ee19"), "{out}");
    assert!(out.contains("family:   upstream RadioFoundry\n"), "{out}");
    assert!(out.contains("access: read & write"), "{out}");
}

#[test]
fn openfw_json_upstream() {
    let (code, out, err) = run_sim(
        SimConfig::upstream(),
        &rf_tui::compat::embedded_list(),
        true,
    );
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["firmware"], "openfw");
    assert_eq!(v["family"], "upstream");
    assert_eq!(v["git"], "dd35ee19");
    assert_eq!(v["access"], "read-write");
    assert!(v.get("reason").is_none());
}

/// The refusal twin: a list that does not admit the upstream build leaves it read-only, and says why.
#[test]
fn unlisted_build_read_only_upstream() {
    let (code, out, err) = run_sim(SimConfig::upstream(), &empty_list(), true);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["family"], "upstream");
    assert_eq!(v["access"], "read-only", "{v}");
    assert!(v["reason"].is_string(), "{v}");
}

#[test]
fn openfw_json() {
    let mut t = ScriptedTransport::new();
    t.on(&encode(CMD_VERSION, 1, &[]).unwrap(), &version_reply())
        .on(&R9_REQUEST, &hex(R9_HEX));
    let (code, out, _) = run(t, true);
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["firmware"], "openfw");
    assert_eq!(v["git"], "144fc773");
    assert_eq!(v["access"], "read-write");
    assert!(v.get("reason").is_none());
    assert!(v.get("model").is_none());
}

#[test]
fn stock_exit0() {
    let mut t = ScriptedTransport::new();
    t.on(PSEARCH, &[0x06, b'D', b'P', b'5', b'7', b'0', b'U', b'V']);
    let (code, out, _) = run(t, false);
    assert_eq!(code, 0);
    assert!(out.contains("DP570UV"), "{out}");
    assert!(
        out.contains("access: read-only: stock Baofeng firmware"),
        "{out}"
    );
}

#[test]
fn no_answer_exit2() {
    let mut t = ScriptedTransport::new();
    t.silent();
    let (code, _, err) = run(t, false);
    assert_eq!(code, 2);
    assert!(err.contains("no answer"), "{err}");
}

#[test]
fn open_error_exit3() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_identify_with(
        |_| Err(OpenError::NotFound("x".into())),
        "x",
        false,
        &fast(),
        &rf_tui::compat::embedded_list(),
        &mut out,
        &mut err,
    );
    assert_eq!(code, 3);
    assert!(String::from_utf8(err).unwrap().contains("no such port"));
}

#[test]
fn shim_json_is_read_only_lock_unknown() {
    let mut t = ScriptedTransport::new();
    t.on(&R9_REQUEST, &hex(R9_HEX));
    let (code, out, _) = run(t, true);
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["access"], "read-only");
    assert_eq!(
        v["reason"],
        "read-only: the radio answered only through the CPS shim, so this build cannot tell whether programming is locked"
    );
}

#[test]
fn identify_shows_family() {
    let mut t = ScriptedTransport::new();
    t.on(&encode(CMD_VERSION, 1, &[]).unwrap(), &version_reply())
        .on(&R9_REQUEST, &hex(R9_HEX));
    let (_, out, _) = run(t, false);
    assert!(out.contains("family:   DM32-nxdn-p25 fork\n"), "{out}");
    let mut t = ScriptedTransport::new();
    t.on(&encode(CMD_VERSION, 1, &[]).unwrap(), &version_reply())
        .on(&R9_REQUEST, &hex(R9_HEX));
    let (_, out, _) = run(t, true);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["family"], "fork");
}
