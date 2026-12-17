use std::time::Duration;

use dm32_proto::cps::R9_REQUEST;
use dm32_proto::identify::Timing;
use dm32_proto::stock::PSEARCH;
use dm32_proto::testutil::ScriptedTransport;
use dm32_proto::transport::Transport;
use dm32_sim::{SimConfig, SimRadio};
use rf_tui::cli::run_info_with;

fn run(json: bool) -> (i32, String, String) {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let t = Timing {
        reply: Duration::from_millis(100),
        stock_gap: Duration::from_millis(50),
    };
    let code = run_info_with(
        |_| Ok(Box::new(SimRadio::new(SimConfig::firmware_dm32())) as Box<dyn Transport>),
        "fake",
        json,
        &t,
        Duration::from_millis(300),
        &mut o,
        &mut e,
    );
    (
        code,
        String::from_utf8(o).unwrap(),
        String::from_utf8(e).unwrap(),
    )
}

#[test]
fn info_prints_uid_and_storage() {
    let (code, out, err) = run(false);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("uid: 11111111-22222222-33333333"), "{out}");
    assert!(out.contains("storage: ours"), "{out}");
    assert!(out.contains("settings 0x711000+0x8000"), "{out}");
    assert!(out.contains("flash id: 0x4018"), "{out}");
}

#[test]
fn info_json() {
    let (code, out, err) = run(true);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["uid"], "11111111-22222222-33333333");
    assert_eq!(v["storage"]["region"], "ours");
    assert_eq!(v["storage"]["settings"]["addr"], "0x711000");
    assert_eq!(v["storage"]["settings"]["size"], "0x8000");
    assert_eq!(v["flash_id"], "0x4018");
    assert!(v["board"].is_string() && v["git"].is_string());
}

fn run_upstream(json: bool) -> (i32, String, String) {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let t = Timing {
        reply: Duration::from_millis(100),
        stock_gap: Duration::from_millis(50),
    };
    let code = run_info_with(
        |_| Ok(Box::new(SimRadio::new(SimConfig::upstream())) as Box<dyn Transport>),
        "fake",
        json,
        &t,
        Duration::from_millis(300),
        &mut o,
        &mut e,
    );
    (
        code,
        String::from_utf8(o).unwrap(),
        String::from_utf8(e).unwrap(),
    )
}

#[test]
fn info_prints_uid_and_storage_upstream() {
    let (code, out, err) = run_upstream(false);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("uid: "), "{out}");
    assert!(out.contains("storage: "), "{out}");
    assert!(out.contains("flash id: 0x4018"), "{out}");
}

#[test]
fn info_json_upstream() {
    let (code, out, err) = run_upstream(true);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["uid"].is_string(), "{v}");
    assert_eq!(v["flash_id"], "0x4018");
    assert_eq!(v["git"], "dd35ee19", "{v}");
}

fn run_with(t: Box<dyn Transport>, json: bool) -> (i32, String, String) {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let tm = Timing {
        reply: Duration::from_millis(40),
        stock_gap: Duration::from_millis(40),
    };
    let code = run_info_with(
        move |_| Ok(t),
        "fake",
        json,
        &tm,
        Duration::from_millis(100),
        &mut o,
        &mut e,
    );
    (
        code,
        String::from_utf8(o).unwrap(),
        String::from_utf8(e).unwrap(),
    )
}

fn stock() -> ScriptedTransport {
    let mut t = ScriptedTransport::new();
    t.on(PSEARCH, &[0x06, b'D', b'P', b'5', b'7', b'0', b'U', b'V']);
    t
}

#[test]
fn info_stock_text() {
    let (code, out, err) = run_with(Box::new(stock()), false);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("firmware: stock") && out.contains("DP570UV"),
        "{out}"
    );
    assert!(err.contains("info needs the open firmware"), "{err}");
}

#[test]
fn info_stock_json() {
    let (code, out, err) = run_with(Box::new(stock()), true);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        v,
        serde_json::json!({"firmware": "stock", "model": "DP570UV"})
    );
}

#[test]
fn info_no_answer_exits_2() {
    let mut t = ScriptedTransport::new();
    t.silent();
    let (code, out, err) = run_with(Box::new(t), false);
    assert_eq!(code, 2);
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("no answer"), "{err}");
}

#[test]
fn info_shim_only_exits_3() {
    let r9 = "52002e03000000060000003134346663373733000000000000000032303236313132393230353432390000184000000000";
    let bytes: Vec<u8> = (0..r9.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&r9[i..i + 2], 16).unwrap())
        .collect();
    let mut t = ScriptedTransport::new();
    t.on(&R9_REQUEST, &bytes);
    let (code, out, err) = run_with(Box::new(t), false);
    assert_eq!(code, 3, "{err}");
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("CPS shim"), "{err}");
}

#[test]
fn info_debug_link_error_exits_3() {
    use dm32_proto::crc::crc16_ccitt_false;
    use dm32_proto::debuglink::{CMD_VERSION, encode};
    // Identifies as open firmware (VERSION + R 9), then INFO_CHIP gets no reply.
    let mut v = include_bytes!("../../dm32-proto/tests/fixtures/version-144fc773.bin").to_vec();
    v[3] = 1;
    let n = v.len();
    let crc = crc16_ccitt_false(&v[2..n - 2]);
    v[n - 2..].copy_from_slice(&crc.to_le_bytes());
    let r9 = "52002e03000000060000003134346663373733000000000000000032303236313132393230353432390000184000000000";
    let r9: Vec<u8> = (0..r9.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&r9[i..i + 2], 16).unwrap())
        .collect();
    let mut t = ScriptedTransport::new();
    t.on(&encode(CMD_VERSION, 1, &[]).unwrap(), &v)
        .on(&R9_REQUEST, &r9);
    let (code, out, err) = run_with(Box::new(t), false);
    assert_eq!(code, 3, "{err}");
    assert!(out.is_empty(), "{out}");
    assert!(
        err.contains("debug link: no reply to command 0x0B"),
        "{err}"
    );
}

#[test]
fn info_shim_only_exits_3_upstream() {
    let mut cfg = SimConfig::upstream();
    cfg.debug_link = false;
    let (code, out, err) = run_with(Box::new(SimRadio::new(cfg)), false);
    assert_eq!(code, 3, "{err}");
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("CPS shim"), "{err}");
}
