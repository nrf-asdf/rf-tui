use std::time::Duration;

use dm32_proto::cps::{R9_REQUEST, read_request};
use dm32_proto::debuglink::{CMD_VERSION, Decoder, encode};
use dm32_proto::transport::Transport;
use dm32_sim::{SimConfig, SimRadio, VfoSettings, synthetic_image};

const T: Duration = Duration::from_millis(10);

fn ask(r: &mut SimRadio, req: &[u8]) -> Vec<u8> {
    r.write_all(req).unwrap();
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = r.read(&mut buf, T).unwrap();
        if n == 0 {
            return out;
        }
        out.extend_from_slice(&buf[..n]);
    }
}

fn fw() -> SimRadio {
    SimRadio::new(SimConfig::firmware_dm32())
}

fn js() -> SimRadio {
    SimRadio::new(SimConfig::jsfake_dm32())
}

fn debug(r: &mut SimRadio, cmd: u8, payload: &[u8]) -> (u8, Vec<u8>) {
    let reply = ask(r, &encode(cmd, 9, payload).unwrap());
    let mut d = Decoder::new();
    d.feed(&reply);
    let f = d.next_frame().expect("a frame").expect("valid");
    assert_eq!(f.seq, 9);
    (f.cmd, f.payload)
}

#[test]
fn synthetic_image_known_prefix() {
    assert_eq!(
        synthetic_image(8, 0x1234_5678),
        [0xA5, 0xA3, 0xC4, 0x98, 0x88, 0x4D, 0x1D, 0x29]
    );
}

#[test]
fn r9_area9_always_46() {
    let r = ask(&mut fw(), &R9_REQUEST);
    assert_eq!(&r[..3], &[0x52, 0x00, 0x2E]);
    assert_eq!(r.len(), 3 + 46);
    assert_eq!(&r[11..19], b"144fc773");
    // area 9 ignores the requested length
    assert_eq!(ask(&mut fw(), &read_request(9, 0, 4)), r);
}

#[test]
fn r1_reads_image() {
    let r = ask(&mut fw(), &read_request(1, 0x700000, 16));
    assert_eq!(&r[..3], &[0x52, 0, 16]);
    assert_eq!(&r[3..], &synthetic_image(16, 0x1234_5678)[..]);
}

#[test]
fn r1_clipped_at_32768() {
    let r = ask(&mut fw(), &read_request(1, 0x700000, 40000));
    assert_eq!(&r[..3], &[0x52, 0x80, 0x00]);
    assert_eq!(r.len(), 3 + 32768);
}

#[test]
fn r2_adds_offset() {
    let a = ask(&mut fw(), &read_request(2, 0, 16));
    let b = ask(&mut fw(), &read_request(1, 0x700000, 16));
    assert_eq!(a, b);
}

#[test]
fn vfo_overlay() {
    // a VFO set in the settings: R shows its "VFO A" record over the stored bytes (was: a fixed random record)
    let c = SimConfig::firmware_dm32().with_vfo(VfoSettings::example());
    let ov = c.vfo_record().unwrap();
    assert_eq!(ov.len(), 56);
    assert_eq!(&ov[..5], b"VFO A");
    let r = ask(&mut SimRadio::new(c), &read_request(2, 0x7590 - 4, 64));
    assert_eq!(&r[3 + 4..3 + 4 + 56], &ov[..]);
    assert_ne!(&r[3..3 + 4], &ov[..4]);
}

#[test]
fn no_vfo_no_overlay() {
    // a fresh radio's settings hold no VFO: vfo_record() fails, R shows the stored bytes (cps_openfw.c :110-115)
    let c = SimConfig::firmware_dm32();
    assert_eq!(c.vfo_record(), None);
    let stored = c.spi[0x707590..0x7075C8].to_vec();
    let r = ask(&mut SimRadio::new(c), &read_request(2, 0x7590, 56));
    assert_eq!(&r[3..], &stored[..]);
}

#[test]
fn jsfake_area2_refused() {
    assert_eq!(ask(&mut js(), &read_request(2, 0, 16)), [0x2D]);
}

#[test]
fn refuse_fault() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.refuse_area1_from = Some(0x700100);
    let mut r = SimRadio::new(c);
    assert_eq!(
        ask(&mut r, &read_request(1, 0x700000, 0x100)).len(),
        3 + 0x100
    );
    assert_eq!(ask(&mut r, &read_request(1, 0x700000, 0x101)), [0x2D]);
    assert_eq!(ask(&mut r, &read_request(1, 0x700100, 16)), [0x2D]);
}

#[test]
fn noise_fault() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.noise_before_reply = vec![0xFC, 0xFE, 0xFC];
    let r = ask(&mut SimRadio::new(c), &read_request(1, 0x700000, 4));
    assert_eq!(&r[..3], &[0xFC, 0xFE, 0xFC]);
    assert_eq!(&r[3..6], &[0x52, 0, 4]);
}

#[test]
fn read_mem_window() {
    let mut c = SimConfig::firmware_dm32();
    c.program_flash[0] = 0xAB;
    let mut r = SimRadio::new(c);
    let req = |a: u32| [&a.to_le_bytes()[..], &4u16.to_le_bytes()[..]].concat();
    let (cmd, p) = debug(&mut r, 0x0C, &req(0x0300_0000));
    assert_eq!((cmd, p[0]), (0x8C, 0));
    assert_eq!(&p[1..5], &0x0300_0000u32.to_le_bytes());
    assert_eq!(p[5], 0xAB);
    let (_, p) = debug(&mut r, 0x0C, &req(0x0200_0000));
    assert_eq!(p, [7]);
    // the window ends at +0x100000
    let (_, p) = debug(&mut r, 0x0C, &req(0x0310_0000 - 2));
    assert_eq!(p, [7]);
}

#[test]
fn jsfake_read_mem_unknown() {
    let (cmd, p) = debug(&mut js(), 0x0C, &[0, 0, 0, 3, 4, 0]);
    assert_eq!((cmd, p), (0x8C, vec![1]));
}

#[test]
fn version_firmware_and_jsfake() {
    let (cmd, p) = debug(&mut fw(), CMD_VERSION, &[]);
    assert_eq!(cmd, 0x82);
    assert_eq!(p[0], 0);
    let t = String::from_utf8(p[1..].to_vec()).unwrap();
    assert!(t.contains("git=144fc773") && t.contains("codec=dm32-048"));
    let (_, p) = debug(&mut js(), CMD_VERSION, &[]);
    assert_eq!(
        &p[1..],
        b"proto=1\ngit=0123abcd\nboard=DM-32UV\nfeatures=FM,DMR\ncodec=present\n"
    );
}

#[test]
fn info_chip_forms() {
    let (_, p) = debug(&mut js(), 0x0B, &[]);
    assert_eq!(p, [&[0u8][..], &[0x11; 28]].concat());
    let (_, p) = debug(&mut fw(), 0x0B, &[]);
    assert_eq!(p.len(), 30);
    assert_eq!(p[29], 1);
    assert_eq!(&p[7..11], &0x1111_1111u32.to_le_bytes());
}

#[test]
fn storage_info_firmware() {
    let (_, p) = debug(&mut fw(), 0x0F, &[0]);
    assert_eq!(p.len(), 27);
    assert_eq!((p[1], p[2]), (1, 0));
    assert_eq!(&p[3..7], &0x711000u32.to_le_bytes());
    assert_eq!(&p[7..11], &0x8000u32.to_le_bytes());
    assert_eq!(&p[11..15], &0x719000u32.to_le_bytes());
    assert_eq!(&p[19..], &[0u8; 8]);
}

#[test]
fn jsfake_unknown_debug_cmd_status_1() {
    let (cmd, p) = debug(&mut js(), 0x20, &[]);
    assert_eq!((cmd, p), (0xA0, vec![1]));
}

#[test]
fn io_error_after_reads() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.io_error_after_reads = Some(1);
    let mut r = SimRadio::new(c);
    r.write_all(&read_request(1, 0x700000, 4)).unwrap();
    let mut buf = [0u8; 64];
    assert_eq!(r.read(&mut buf, T).unwrap(), 7);
    assert!(r.read(&mut buf, T).is_err());
    assert!(r.write_all(&read_request(1, 0x700000, 4)).is_err());
}

#[test]
fn silent_fault_and_written_log() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.silent = true;
    let mut r = SimRadio::new(c);
    assert!(ask(&mut r, &R9_REQUEST).is_empty());
    assert_eq!(r.written(), &[R9_REQUEST.to_vec()]);
}

#[test]
fn jsfake_area9_and_beyond_flash() {
    let r = ask(&mut js(), &R9_REQUEST);
    assert_eq!(&r[3 + 8..3 + 16], b"0123abcd");
    assert_eq!(r[3 + 40], 24);
    assert_eq!(ask(&mut js(), &read_request(1, 0xFF_FFF0, 32)), [0x2D]);
    assert_eq!(ask(&mut js(), &read_request(1, 0, 0)), [0x2D]);
}

#[test]
fn psearch_refused_in_both_profiles() {
    assert_eq!(ask(&mut fw(), b"PSEARCH"), [0x2D]);
    assert_eq!(ask(&mut js(), b"PSEARCH"), [0x2D]);
}

#[test]
fn huge_address_does_not_panic() {
    let mut r = fw();
    assert_eq!(ask(&mut r, &read_request(1, 0xFFFF_FFFF, 0x8000)), [0x2D]);
    assert_eq!(ask(&mut r, &read_request(2, 0xFFFF_FFFF, 0x8000)), [0x2D]);
    let a = 0xFFFF_FFFFu32.to_le_bytes();
    let (_, p) = debug(&mut r, 0x0F, &[&[1u8][..], &a, &[0xE8, 3]].concat());
    assert_eq!(p, [7]);
}

/// Ruling R3: `R 9` names the git VERSION names, so an upstream sim reached over the CPS shim reads as upstream; the
/// fork's reply stays the captured bytes.
#[test]
fn r9_git_follows_version() {
    let mut up = SimRadio::new(SimConfig::upstream());
    let r = ask(&mut up, &R9_REQUEST);
    assert_eq!(&r[11..19], b"dd35ee19");
    let fork = ask(&mut fw(), &R9_REQUEST);
    assert_eq!(&fork[..11], &r[..11]);
    assert_eq!(&fork[19..], &r[19..]);
}
