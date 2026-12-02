//! Writes the deterministic synthetic bundle that `conformance/flash-bundle.sh` feeds to the web flasher's own
//! `openBundle` (the Rust -> web direction): `cargo run -p dm32-flash --example make_bundle -- OUT.zip`.
//! Synthetic bytes only; a fixed `created` stamp keeps the zip reproducible.

use dm32_flash::bundle::{Bundle, BundleMeta, Calibration, Part, Radio, What, write_bundle};

fn pattern(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| ((i >> 4) as u8).wrapping_mul(5).wrapping_add(seed))
        .collect()
}

fn main() -> std::io::Result<()> {
    let out = std::env::args_os()
        .nth(1)
        .expect("usage: make_bundle OUT.zip");
    let radio = Radio {
        board: "dm32uv".into(),
        name: "Baofeng DM-32UV".into(),
        model: "DM32UV".into(),
        chip: Some("0011223344556677".into()),
        jedec: Some("0xEF4018".into()),
        bootloader_sha256: Some("00".repeat(32)),
    };
    let mut meta = BundleMeta::new(
        radio,
        serde_json::json!({"kind": "rfoundry", "git": "synthetic1", "codec": "049"}),
    );
    meta.created = "2026-12-02T10:30:00.000Z".into();
    meta.tool.site = "rf-tui synthetic".into();
    meta.notes
        .push("Synthetic test bundle: patterned bytes, no radio was read.".into());
    let parts = vec![
        Part {
            file: "program-memory.bin".into(),
            what: What::Progmem,
            addr: 0x0300_0000,
            complete: true,
            data: pattern(0x6000, 1),
        },
        Part {
            file: "data-memory.bin".into(),
            what: What::Data,
            addr: 0,
            complete: true,
            data: pattern(0x3000, 2),
        },
    ];
    let bundle =
        Bundle::new(meta, parts).with_calibration(Calibration::Fallback(pattern(0x1000, 3)));
    write_bundle(std::path::Path::new(&out), &bundle)
}
