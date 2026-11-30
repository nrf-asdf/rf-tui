use std::time::Duration;

use dm32_proto::identify::Timing;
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
