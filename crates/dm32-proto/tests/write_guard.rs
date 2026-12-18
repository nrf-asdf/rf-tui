#![cfg(feature = "test-util")]
//! The write commands and the permit-gated `WriteGuard`, against a recording transport.

use dm32_proto::cps::{self, ProtoError, close_c5, expect_echo, x_commit, x_merge, x_prepare};
use dm32_proto::debuglink::encode;
use dm32_proto::guard::{
    GuardError, MIN_WRITE_GAP, ReadOnlyGuard, TestTransport, WriteGuard, allowed, stream_hazard,
};
use dm32_proto::testutil::{ScriptedTransport, TestGates};
use dm32_proto::transport::Transport;
use std::io::ErrorKind;
use std::time::{Duration, Instant};

/// Bytes due to arrive at an instant.
type Late = Vec<(Instant, Vec<u8>)>;

/// A recording transport the test keeps a handle to.
///
/// The second field holds bytes that become readable only at a given time (a late byte arriving mid-gap).
#[derive(Clone)]
struct Shared(
    std::rc::Rc<std::cell::RefCell<ScriptedTransport>>,
    std::rc::Rc<std::cell::RefCell<Late>>,
);

impl Shared {
    fn new() -> Self {
        Self(Default::default(), Default::default())
    }
    /// Late bytes now due join the input, in arrival order.
    fn deliver_late(&self) {
        let now = Instant::now();
        let mut late = self.1.borrow_mut();
        for (_, b) in late.iter().filter(|(due, _)| *due <= now) {
            self.0.borrow_mut().noise(b);
        }
        late.retain(|(due, _)| *due > now);
    }
    /// `bytes` become readable once `after` has passed from now.
    fn late(&self, after: Duration, bytes: &[u8]) {
        self.1
            .borrow_mut()
            .push((Instant::now() + after, bytes.to_vec()));
    }
    fn on(&self, req: &[u8], reply: &[u8]) -> &Self {
        self.0.borrow_mut().on(req, reply);
        self
    }
    fn written(&self) -> Vec<Vec<u8>> {
        self.0.borrow().written().to_vec()
    }
    fn write_times(&self) -> Vec<Instant> {
        self.0.borrow().write_times().to_vec()
    }
}

impl TestTransport for Shared {}

impl Transport for Shared {
    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        // a late byte that arrived before this write is ahead of its reply on the line
        self.deliver_late();
        self.0.borrow_mut().write_all(bytes)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.deliver_late();
        self.0.borrow_mut().read(buf, timeout)
    }
}

const PHYS: u32 = 0x700000;

fn guard(t: &Shared, ranges: &[(u32, u32)]) -> WriteGuard<Shared> {
    WriteGuard::new_for_test(ReadOnlyGuard::new(t.clone()), TestGates, ranges)
        .expect("ranges accepted")
        .with_reply_timeout(Duration::from_millis(30))
}

/// The radio answering the whole of one sector's write with the exact echoes.
fn script_sector(t: &Shared, sector: u32, merges: &[(u32, &[u8])]) {
    t.on(&x_prepare((sector + PHYS) >> 12), &[0x58, 0x01]);
    for (a, d) in merges {
        t.on(&x_merge(a + PHYS, d).unwrap(), &[0x58, 0x02]);
    }
    t.on(&x_commit(), &[0x58, 0x03]);
    t.on(&close_c5(), &[0x2D]);
}

// --- Encoders (link.js :486-515) ---

#[test]
fn encoders_match_link_js() {
    // link.js: [0x58, 1, sector >> 16, (sector >> 8) & 0xFF, sector & 0xFF], sector = addr >>> 12
    assert_eq!(x_prepare(0x707), [0x58, 0x01, 0x00, 0x07, 0x07]);
    assert_eq!(x_prepare(0xABCDEF), [0x58, 0x01, 0xAB, 0xCD, 0xEF]);
    // link.js: concat([0x58, 2], be32(a + o), [len >> 8, len & 0xFF], part)
    assert_eq!(
        x_merge(0x0070_7010, &[0xAA, 0xBB, 0xCC]).unwrap(),
        vec![
            0x58, 0x02, 0x00, 0x70, 0x70, 0x10, 0x00, 0x03, 0xAA, 0xBB, 0xCC
        ]
    );
    let full = x_merge(0x0070_7000, &[0x11; 1024]).unwrap();
    assert_eq!(
        &full[..8],
        &[0x58, 0x02, 0x00, 0x70, 0x70, 0x00, 0x04, 0x00]
    );
    assert_eq!(full.len(), 8 + 1024);
    assert_eq!(
        x_merge(0x0070_7000, &[0x11; 1025]).unwrap_err(),
        ProtoError::MergeTooLong { len: 1025 }
    );
    assert_eq!(x_commit(), [0x58, 0x03]);
    assert_eq!(close_c5(), [0x43, 0x05]);
}

#[test]
#[should_panic(expected = "24-bit")]
fn x_prepare_refuses_a_sector_past_24_bits() {
    let _ = x_prepare(0x0100_0000);
}

#[test]
fn exact_echo_table() {
    let x1 = x_prepare(0x707);
    let x2 = x_merge(0x0070_7000, &[1, 2]).unwrap();
    let x3 = x_commit();
    let c5 = close_c5();
    let ok: [(&[u8], &[u8]); 4] = [
        (&x1, &[0x58, 0x01]),
        (&x2, &[0x58, 0x02]),
        (&x3, &[0x58, 0x03]),
        (&c5, &[0x2D]),
    ];
    for (req, reply) in ok {
        expect_echo(req, reply).unwrap_or_else(|e| panic!("{req:02X?}: {e}"));
    }
    let mismatch: [(&[u8], &[u8]); 9] = [
        (&x1, &[0x58, 0x02]),
        (&x1, &[0x58]),
        (&x1, &[0x58, 0x01, 0x00]),
        (&x1, &[0xFC, 0x58]),
        (&x1, &[]),
        (&x3, &[0x58, 0x01]),
        (&c5, &[0x43, 0x05]),
        (&c5, &[0x2D, 0x2D]),
        (&c5, &[]),
    ];
    for (req, reply) in mismatch {
        assert!(
            matches!(
                expect_echo(req, reply),
                Err(ProtoError::EchoMismatch { .. })
            ),
            "{req:02X?} / {reply:02X?}"
        );
    }
    for req in [&x1[..], &x2, &x3] {
        assert!(matches!(
            expect_echo(req, &[0x2D]),
            Err(ProtoError::Refused { .. })
        ));
    }
    for req in [
        &cps::read_request(1, 0x700000, 16)[..],
        &[0x43, 0x06, 0x00],
        &[0x43, 0x00],
        &[0x58, 0x04],
        &[0x58],
        &[],
    ] {
        assert!(
            matches!(expect_echo(req, &[0x2D]), Err(ProtoError::NotEchoed { .. })),
            "{req:02X?}"
        );
    }
}

/// A refused or unechoed request names its command and length, never its data (an X 2 into the settings area carries
/// traffic keys, and the error is printed).
#[test]
fn echo_errors_never_carry_request_data() {
    let data = [0xABu8, 0xCD, 0xEF, 0x12, 0x34, 0x56, 0x78, 0x9A];
    let x2 = x_merge(0x0070_E000, &data).unwrap();
    let e = expect_echo(&x2, &[0x2D]).unwrap_err();
    assert_eq!(
        e,
        ProtoError::Refused {
            head: vec![0x58, 0x02],
            len: x2.len()
        }
    );
    let mut odd = vec![0x58, 0x04];
    odd.extend_from_slice(&data);
    let n = expect_echo(&odd, &[0x2D]).unwrap_err();
    assert_eq!(
        n,
        ProtoError::NotEchoed {
            head: vec![0x58, 0x04],
            len: odd.len()
        }
    );
    for text in [e.to_string(), n.to_string(), format!("{e:?}{n:?}")] {
        // two-byte spellings only: a single byte's hex is also part of ordinary words ("refused")
        for needle in [
            "AB, CD", "AB CD", "ABCD", "ab, cd", "abcd", "0xAB", "0xab", "171, 205", "EF, 12",
            "ef, 12",
        ] {
            assert!(!text.contains(needle), "{needle} in {text}");
        }
    }
}

// --- Construction: the approved ranges ---

#[test]
fn new_refuses_ranges_outside_policy() {
    let refused: &[(&str, (u32, u32))] = &[
        ("empty", (0x8000, 0)),
        ("below the first region", (0x0, 0x10)),
        ("straddles a region start", (0x7F, 2)),
        ("just past a region end", (0x6060, 1)),
        ("between regions", (0xC000, 0x10)),
        ("calibration / radio settings", (0x10000, 0x10)),
        ("KEEP_OUT first byte", (0x604B, 1)),
        ("KEEP_OUT last byte", (0x605F, 1)),
        ("runs into KEEP_OUT", (0x6040, 0x0C)),
        ("crosses a sector", (0x8FF0, 0x20)),
        ("crosses a sector in the flash image", (0x20FFF, 2)),
        ("address overflow", (0xFFFF_FFFF, 2)),
    ];
    for (name, r) in refused {
        let t = Shared::new();
        let e = WriteGuard::new_for_test(ReadOnlyGuard::new(t.clone()), TestGates, &[*r]);
        assert!(e.is_err(), "{name} accepted");
        assert!(t.written().is_empty());
    }
    // one bad range spoils the lot
    let t = Shared::new();
    assert!(
        WriteGuard::new_for_test(
            ReadOnlyGuard::new(t),
            TestGates,
            &[(0x8000, 0x10), (0x604B, 1)]
        )
        .is_err()
    );
    let ok = [
        (0x80, 0x10),
        (0x6040, 0x0B), // ends at KEEP_OUT, not in it
        (0x8000, 0x1000),
        (0xE000, 0x1000),
        (0x20000, 0x10),
        (0x9B000, 0x10),
        (0xAEE50, 0x10), // the last bytes of the last region
    ];
    for r in ok {
        WriteGuard::new_for_test(ReadOnlyGuard::new(Shared::new()), TestGates, &[r])
            .unwrap_or_else(|e| panic!("{r:X?}: {e}"));
    }
}

#[test]
fn keep_out_and_editor_regions_come_from_dm32_codeplug() {
    // One definition: the guard checks against the codeplug crate's constants.
    use dm32_codeplug::image::{EDITOR_REGIONS, KEEP_OUT};
    assert_eq!(KEEP_OUT, [(0x604B, 0x6060)]);
    for &(a, b) in &EDITOR_REGIONS {
        let (a, b) = (a as u32, b as u32);
        let t = Shared::new();
        // a byte just inside each end that is not KEEP_OUT is accepted
        let r = if KEEP_OUT
            .iter()
            .any(|&(k, l)| b as usize > k && (b as usize) <= l)
        {
            (KEEP_OUT[0].0 as u32 - 1, 1)
        } else {
            (b - 1, 1)
        };
        WriteGuard::new_for_test(ReadOnlyGuard::new(t.clone()), TestGates, &[(a, 1), r]).unwrap();
        assert!(WriteGuard::new_for_test(ReadOnlyGuard::new(t), TestGates, &[(b, 1)]).is_err());
    }
}

// --- The typed API ---

#[test]
fn typed_write_of_one_sector_sends_exactly_the_js_bytes() {
    let t = Shared::new();
    let data = [0x5Au8; 32];
    script_sector(&t, 0x8000, &[(0x8010, &data)]);
    let mut g = guard(&t, &[(0x8010, 32)]);
    g.prepare(0x8000).unwrap();
    assert_eq!(g.pending(), Some(0x8000));
    g.merge(0x8010, &data).unwrap();
    assert_eq!(g.commit().unwrap(), 0x8000);
    assert_eq!(g.pending(), None);
    g.close().unwrap();
    assert_eq!(
        t.written(),
        vec![
            vec![0x58, 0x01, 0x00, 0x07, 0x08],
            x_merge(0x0070_8010, &data).unwrap(),
            vec![0x58, 0x03],
            vec![0x43, 0x05],
        ]
    );
}

#[test]
fn prepare_refuses_unapproved_and_misaligned_sectors() {
    let t = Shared::new();
    let mut g = guard(&t, &[(0x8010, 32)]);
    for (s, why) in [
        (0x9000, "unapproved"),
        (0x8010, "misaligned"),
        (0x6000, "unapproved"),
    ] {
        assert!(g.prepare(s).is_err(), "{why} 0x{s:X}");
    }
    assert!(t.written().is_empty());
}

#[test]
fn merge_is_checked_against_ranges_sector_and_size() {
    let t = Shared::new();
    t.on(&x_prepare((0x8000 + PHYS) >> 12), &[0x58, 0x01]);
    let mut g = guard(&t, &[(0x8000, 0x1000), (0x9000, 0x10)]);
    // nothing pending yet
    assert!(matches!(
        g.merge(0x8000, &[1]),
        Err(GuardError::NoPendingSector)
    ));
    g.prepare(0x8000).unwrap();
    let before = t.written().len();
    let cases: &[(&str, u32, usize)] = &[
        ("over 255 bytes", 0x8000, 256),
        ("over 1024 bytes", 0x8000, 1025),
        ("empty", 0x8000, 0),
        ("another approved sector", 0x9000, 0x10),
        ("crosses the sector", 0x8FF0, 0x20),
        ("outside every range", 0x6040, 1),
    ];
    for (name, a, n) in cases {
        assert!(g.merge(*a, &vec![0x11; *n]).is_err(), "{name}");
    }
    // `merge` takes at most 255 data bytes, as `merge_frame` does: 255 passes the length check, 256 does not
    assert!(matches!(
        g.merge(0x8000, &[0x11; 256]),
        Err(GuardError::MergeTooLong {
            len: 256,
            cap: 255,
            ..
        })
    ));
    assert!(matches!(
        g.merge(0x8000, &[0x11; 1025]),
        Err(GuardError::MergeTooLong { cap: 255, .. })
    ));
    // the test-only raw merge keeps the web app's 1024 cap
    assert!(matches!(
        g.merge_raw(0x8000, &[0x11; 1025]),
        Err(GuardError::MergeTooLong { cap: 1024, .. })
    ));
    assert!(matches!(
        g.merge(0x9000, &[0x11; 0x10]),
        Err(GuardError::MergeOutsidePendingSector { .. })
    ));
    assert_eq!(
        t.written().len(),
        before,
        "a refused merge reached the port"
    );
    // a refusal leaves the pending sector as it was
    assert_eq!(g.pending(), Some(0x8000));
}

#[test]
fn merge_partly_outside_its_range_is_refused() {
    let t = Shared::new();
    t.on(&x_prepare((0x8000 + PHYS) >> 12), &[0x58, 0x01]);
    let mut g = guard(&t, &[(0x8010, 0x20)]);
    g.prepare(0x8000).unwrap();
    for (a, n) in [(0x8000, 0x11), (0x8020, 0x20), (0x800F, 2), (0x802F, 2)] {
        assert!(matches!(
            g.merge(a, &vec![0; n]),
            Err(GuardError::MergeOutsideRanges { .. })
        ));
    }
    assert_eq!(t.written().len(), 1);
}

#[test]
fn commit_needs_a_pending_sector() {
    let t = Shared::new();
    script_sector(&t, 0x8000, &[]);
    let mut g = guard(&t, &[(0x8000, 0x10)]);
    assert!(matches!(g.commit(), Err(GuardError::NoPendingSector)));
    g.prepare(0x8000).unwrap();
    g.commit().unwrap();
    assert!(matches!(g.commit(), Err(GuardError::NoPendingSector)));
    assert_eq!(t.written().len(), 2);
}

#[test]
fn a_refused_prepare_leaves_nothing_pending() {
    let t = Shared::new();
    t.on(&x_prepare((0x8000 + PHYS) >> 12), &[0x2D]);
    let mut g = guard(&t, &[(0x8000, 0x10)]);
    assert!(matches!(
        g.prepare(0x8000),
        Err(GuardError::Proto {
            source: ProtoError::Refused { .. },
            ..
        })
    ));
    assert_eq!(g.pending(), None);
    assert!(matches!(
        g.merge(0x8000, &[1]),
        Err(GuardError::NoPendingSector)
    ));
    assert!(matches!(g.commit(), Err(GuardError::NoPendingSector)));
    assert_eq!(t.written().len(), 1);
}

#[test]
fn a_wrong_or_late_byte_fails_the_step() {
    // the wrong echo
    let t = Shared::new();
    t.on(&x_prepare((0x8000 + PHYS) >> 12), &[0x58, 0x02]);
    let mut g = guard(&t, &[(0x8000, 0x10)]);
    assert!(matches!(
        g.prepare(0x8000),
        Err(GuardError::Proto {
            source: ProtoError::EchoMismatch { .. },
            ..
        })
    ));
    assert_eq!(g.pending(), None);
    // a stray noise byte arriving with the reply, ahead of a right echo: not skipped, a failure
    let t = Shared::new();
    t.on(&x_prepare((0x8000 + PHYS) >> 12), &[0xFC, 0x58, 0x01]);
    let mut g = guard(&t, &[(0x8000, 0x10)]);
    assert!(g.prepare(0x8000).is_err());
    assert_eq!(g.pending(), None);
    // C 5 answered with anything but exactly 2D
    let t = Shared::new();
    t.on(&close_c5(), &[0x43, 0x05]);
    let mut g = guard(&t, &[(0x8000, 0x10)]);
    assert!(g.close().is_err());
}

#[test]
fn no_answer_is_its_own_error_and_drops_the_pending_sector() {
    let t = Shared::new();
    let mut g = guard(&t, &[(0x8000, 0x10)]);
    assert!(matches!(
        g.prepare(0x8000),
        Err(GuardError::NoAnswer { .. })
    ));
    assert_eq!(g.pending(), None);
    // a merge that goes unanswered: the guard no longer trusts the sector to be pending
    let t = Shared::new();
    t.on(&x_prepare((0x8000 + PHYS) >> 12), &[0x58, 0x01]);
    let mut g = guard(&t, &[(0x8000, 0x10)]);
    g.prepare(0x8000).unwrap();
    assert!(matches!(
        g.merge(0x8000, &[1]),
        Err(GuardError::NoAnswer { .. })
    ));
    assert_eq!(g.pending(), None);
    assert!(matches!(g.commit(), Err(GuardError::NoPendingSector)));
}

#[test]
fn a_commit_drops_the_pending_sector_even_when_it_fails() {
    // The firmware drops the sector on every X 3, refused or not.
    let t = Shared::new();
    t.on(&x_prepare((0x8000 + PHYS) >> 12), &[0x58, 0x01]);
    t.on(&x_commit(), &[0x2D]);
    let mut g = guard(&t, &[(0x8000, 0x10)]);
    g.prepare(0x8000).unwrap();
    assert!(g.commit().is_err());
    assert_eq!(g.pending(), None);
}

#[test]
fn prepare_while_pending_is_sent_and_the_old_sector_forgotten() {
    // The firmware refuses X 1 while a sector is pending, and drops it: the writer's retry depends on that.
    let t = Shared::new();
    t.0.borrow_mut()
        .on_nth(&x_prepare((0x8000 + PHYS) >> 12), 1, &[0x58, 0x01])
        .on_nth(&x_prepare((0x8000 + PHYS) >> 12), 2, &[0x2D])
        .on_nth(&x_prepare((0x8000 + PHYS) >> 12), 3, &[0x58, 0x01]);
    let mut g = guard(&t, &[(0x8000, 0x10)]);
    g.prepare(0x8000).unwrap();
    assert!(g.prepare(0x8000).is_err());
    assert_eq!(g.pending(), None);
    g.prepare(0x8000).unwrap();
    assert_eq!(g.pending(), Some(0x8000));
}

#[test]
fn close_drops_the_pending_sector() {
    let t = Shared::new();
    script_sector(&t, 0x8000, &[]);
    let mut g = guard(&t, &[(0x8000, 0x10)]);
    g.prepare(0x8000).unwrap();
    g.close().unwrap();
    assert_eq!(g.pending(), None);
    assert!(matches!(g.commit(), Err(GuardError::NoPendingSector)));
}

#[test]
fn the_session_timeout_drops_the_pending_sector() {
    let t = Shared::new();
    script_sector(&t, 0x8000, &[]);
    let mut g = guard(&t, &[(0x8000, 0x10)]).with_session_timeout(Duration::from_millis(150));
    g.prepare(0x8000).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(g.pending(), None);
    assert!(matches!(g.commit(), Err(GuardError::NoPendingSector)));
}

#[test]
fn the_session_timeout_can_only_be_shortened() {
    let t = Shared::new();
    let g = guard(&t, &[(0x8000, 0x10)]).with_session_timeout(Duration::from_secs(3600));
    assert_eq!(g.session_timeout(), dm32_proto::guard::CPS_SESSION);
}

// --- The raw path: reads only ---

#[test]
fn raw_path_refuses_every_write_and_control_command() {
    let refused: Vec<(&str, Vec<u8>)> = vec![
        ("C 0", vec![0x43, 0x00]),
        ("C 6 0", vec![0x43, 0x06, 0x00]),
        ("C 6 1", vec![0x43, 0x06, 0x01]),
        ("C 6 2", vec![0x43, 0x06, 0x02]),
        ("C 5 raw", close_c5().to_vec()),
        ("X 1 raw", x_prepare(0x707).to_vec()),
        ("X 2 raw", x_merge(0x0070_7000, &[1]).unwrap()),
        ("X 3 raw", x_commit().to_vec()),
        ("X 0", vec![0x58, 0x00]),
        ("X 4", vec![0x58, 0x04, 0, 0, 0, 0, 0, 0]),
        ("W 1", vec![0x57, 0x01, 0, 0, 0]),
        ("D", vec![0x44]),
        ("empty", vec![]),
    ];
    for (name, bytes) in refused {
        let t = Shared::new();
        let mut g = guard(&t, &[(0x8000, 0x10)]);
        let e = g.write_all(&bytes).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{name}");
        assert!(t.written().is_empty(), "{name} reached the port");
    }
    let t = Shared::new();
    let mut g = guard(&t, &[(0x8000, 0x10)]);
    for ok in [
        cps::read_request(1, 0x0070_7000, 4096).to_vec(),
        cps::R9_REQUEST.to_vec(),
        b"PSEARCH".to_vec(),
        encode(0x02, 1, &[]).unwrap(),
    ] {
        g.write_all(&ok).unwrap();
    }
    assert_eq!(t.written().len(), 4);
}

#[test]
fn debug_link_frames_wait_until_no_sector_is_pending() {
    let t = Shared::new();
    script_sector(&t, 0x8000, &[]);
    let mut g = guard(&t, &[(0x8000, 0x10)]);
    let version = encode(0x02, 1, &[]).unwrap();
    g.prepare(0x8000).unwrap();
    assert_eq!(
        g.write_all(&version).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    // a CPS read is fine mid-sector: R leaves the pending sector alone
    g.write_all(&cps::read_request(1, 0x0070_7000, 16)).unwrap();
    g.commit().unwrap();
    g.write_all(&version).unwrap();
}

// --- The byte-stream hazard ---

#[test]
fn stream_hazard_table() {
    let rows: &[(&[u8], Option<usize>)] = &[
        (
            &[0x58, 0x02, 0x00, 0x70, 0x70, 0x00, 0x00, 0x01, 0xAA],
            None,
        ),
        (&[0x58, 0x03], None), // the frame's own command is offset 0
        (&[0x43, 0x05], None),
        (&[0x52, 0x01, 0x00, 0x70, 0x43, 0x06, 0x00, 0x10], Some(4)),
        (&[0x00, 0x58, 0x01], Some(1)),
        (&[0x00, 0x58, 0x02], Some(1)),
        (&[0x00, 0x58, 0x03], Some(1)),
        (&[0x00, 0x43, 0x06], Some(1)),
        (&[0x00, 0x58, 0x04], None),
        (&[0x00, 0x58, 0x00], None),
        (&[0x00, 0x43, 0x00], None), // C 0 alone arms nothing we ever send (see the module docs)
        (&[0x00, 0x43, 0x05], None),
        (&[0x00, 0x00, 0x43], None),
        (&[0x00, 0x00, 0x58], None),
    ];
    for (f, want) in rows {
        assert_eq!(stream_hazard(f).map(|h| h.0), *want, "{f:02X?}");
    }
}

#[test]
fn merge_data_that_could_parse_as_a_command_is_refused() {
    for bad in [
        &[0x00, 0x43, 0x06, 0x00][..],
        &[0x43, 0x06, 0x01],
        &[0xFF, 0x58, 0x03],
        &[0x58, 0x02, 0x00, 0x70, 0x60, 0x4B, 0x00, 0x01, 0x00],
        &[0x58, 0x01, 0x00, 0x07, 0x06],
    ] {
        let t = Shared::new();
        t.on(&x_prepare((0x8000 + PHYS) >> 12), &[0x58, 0x01]);
        let mut g = guard(&t, &[(0x8000, 0x100)]);
        g.prepare(0x8000).unwrap();
        assert!(
            matches!(g.merge(0x8000, bad), Err(GuardError::StreamHazard { .. })),
            "{bad:02X?}"
        );
        assert_eq!(t.written().len(), 1, "{bad:02X?} reached the port");
        assert_eq!(g.pending(), Some(0x8000));
    }
}

#[test]
fn a_merge_whose_header_could_parse_as_a_command_is_refused() {
    // image 0x5803 + 0x700000 = 00 70 58 03: a lost first byte leaves `58 03` (commit) at the front
    let t = Shared::new();
    t.on(&x_prepare((0x5000 + PHYS) >> 12), &[0x58, 0x01]);
    let mut g = guard(&t, &[(0x5800, 0x10)]);
    g.prepare(0x5000).unwrap();
    assert!(matches!(
        g.merge(0x5803, &[0]),
        Err(GuardError::StreamHazard { offset: 4, .. })
    ));
    assert_eq!(t.written().len(), 1);
}

#[test]
fn reads_that_could_parse_as_a_command_are_refused_by_the_write_guard() {
    // R 1 0x704306: its address holds `43 06`
    let r = cps::read_request(1, 0x0070_4306, 16);
    // READ_MEM with seq 0x43: the stage 2 hazard, `43 06 00` inside the frame
    let mut p = 0x0300_0000u32.to_le_bytes().to_vec();
    p.extend_from_slice(&16u16.to_le_bytes());
    let mem = encode(0x0C, 0x43, &p).unwrap();
    for f in [&r[..], &mem] {
        assert!(allowed(f), "the read allowlist itself still takes it");
        let t = Shared::new();
        let mut g = guard(&t, &[(0x8000, 0x10)]);
        assert_eq!(
            g.write_all(f).unwrap_err().kind(),
            ErrorKind::PermissionDenied
        );
        assert!(t.written().is_empty());
    }
}

// --- The gap ---

#[test]
fn every_frame_keeps_the_minimum_gap_including_the_first_after_read_only() {
    let t = Shared::new();
    let data = [0x22u8; 4];
    script_sector(&t, 0x8000, &[(0x8000, &data)]);
    let mut ro = ReadOnlyGuard::new(t.clone());
    ro.write_all(b"PSEARCH").unwrap();
    let mut g = WriteGuard::new_for_test(ro, TestGates, &[(0x8000, 0x10)])
        .unwrap()
        .with_reply_timeout(Duration::from_millis(30));
    g.prepare(0x8000).unwrap();
    g.merge(0x8000, &data).unwrap();
    g.write_all(&cps::read_request(1, 0x0070_7000, 16)).unwrap();
    g.commit().unwrap();
    g.close().unwrap();
    let times = t.write_times();
    assert_eq!(times.len(), 6);
    for w in times.windows(2) {
        let gap = w[1].duration_since(w[0]);
        assert!(gap >= MIN_WRITE_GAP, "gap {gap:?}");
    }
}

#[test]
fn a_refused_frame_does_not_restart_the_gap() {
    // Only frames that reach the port restamp the gap. Were a refused one to restamp it, the second PSEARCH would
    // wait MIN_WRITE_GAP after the refusals; else it goes at once (the 500 ms is past the gap). Measured from the
    // refusals, not the first write: a loaded host oversleeps the 500 ms (macOS CI: by 100 ms), which moves both.
    let t = Shared::new();
    let mut g = guard(&t, &[(0x8000, 0x10)]);
    g.write_all(b"PSEARCH").unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(g.prepare(0x9000).is_err());
    assert!(g.write_all(&[0x43, 0x06, 0x00]).is_err());
    let refused = Instant::now();
    g.write_all(b"PSEARCH").unwrap();
    let w = t.write_times();
    assert_eq!(w.len(), 2);
    assert!(w[1].duration_since(w[0]) >= MIN_WRITE_GAP);
    let after = w[1].duration_since(refused);
    assert!(
        after < MIN_WRITE_GAP / 2,
        "written {after:?} after the refusals: a refused frame restarted the gap"
    );
}

#[test]
fn a_late_echo_is_cleared_before_the_next_step() {
    // link.js clears the input before every X; so does the guard, after the gap and right before the write, so a
    // late byte of the step before is not read as this step's reply, even one that arrives during the gap
    let t = Shared::new();
    let data = [0x11u8; 4];
    script_sector(&t, 0x8000, &[(0x8000, &data)]);
    let mut g = guard(&t, &[(0x8000, 0x10)]);
    g.prepare(0x8000).unwrap();
    // a duplicate X 1 echo arriving 60 ms into the 120 ms gap before the merge: a clear before the gap would miss it
    t.late(Duration::from_millis(60), &[0x58, 0x01]);
    g.merge(0x8000, &data).unwrap();
    t.late(Duration::from_millis(60), &[0x2D]); // a late refusal byte, mid-gap
    assert_eq!(g.commit().unwrap(), 0x8000);
    assert!(MIN_WRITE_GAP > Duration::from_millis(60));
}

#[test]
fn merge_frame_takes_a_chunker_frame_with_every_merge_check() {
    let t = Shared::new();
    let data = [0x33u8; 8];
    script_sector(&t, 0x8000, &[(0x8010, &data)]);
    let mut g = guard(&t, &[(0x8010, 8)]);
    g.prepare(0x8000).unwrap();
    let frames = cps::merge_frames(0x8010, &data).unwrap();
    assert_eq!(frames.len(), 1);
    g.merge_frame(&frames[0]).unwrap();
    // the same checks as merge: outside the range
    let outside = cps::merge_frames(0x8000, &[0; 4]).unwrap();
    assert!(matches!(
        g.merge_frame(&outside[0]),
        Err(GuardError::MergeOutsideRanges { .. })
    ));
    // not an X 2
    for bad in [&x_commit()[..], &[0x58, 0x02, 0, 0x70, 0x80, 0x10, 0, 9, 0]] {
        assert!(matches!(
            g.merge_frame(bad),
            Err(GuardError::NotAMergeFrame)
        ));
    }
    assert_eq!(t.written().len(), 2);
}

/// merge_frame takes at most 255 data bytes (the chunker's cap), and so does merge; only the test-only raw merge
/// takes 1024.
#[test]
fn merge_frame_refuses_a_frame_over_255_bytes() {
    let t = Shared::new();
    t.on(&x_prepare((0x8000 + PHYS) >> 12), &[0x58, 0x01]);
    let mut g = guard(&t, &[(0x8000, 1024)]);
    g.prepare(0x8000).unwrap();
    let f = x_merge(0x8000 + PHYS, &[0x11; 256]).unwrap();
    assert!(matches!(
        g.merge_frame(&f),
        Err(GuardError::FrameTooLong {
            addr: 0x8000,
            len: 256
        })
    ));
    assert_eq!(t.written().len(), 1, "nothing sent for it");
    assert_eq!(
        g.pending(),
        Some(0x8000),
        "a local refusal leaves the sector pending"
    );
}

#[test]
fn chunked_runs_pass_the_guard_frame_by_frame() {
    // pre-flight accepts => every frame passes the guard's send-time checks, through a real WriteGuard
    use dm32_codeplug::fields::freq_encode;
    let mut freq = Vec::new();
    for _ in 0..3 {
        freq.extend_from_slice(&freq_encode(430_643_750)); // 75 43 06 43
        freq.extend_from_slice(&[0x58, 0x03, 0x58, 0x01, 0x43]);
    }
    let cases: Vec<(u32, Vec<u8>)> = vec![
        (
            0x8058,
            (0..300u32)
                .map(|i| if i == 0 { 0x03 } else { i as u8 })
                .collect(),
        ),
        (0x8100, freq),
    ];
    for (addr, data) in cases {
        cps::preflight(&[(addr, &data)]).unwrap();
        let frames = cps::merge_frames(addr, &data).unwrap();
        assert!(
            frames.len() > 1,
            "0x{addr:X}: a hazard should have split the run"
        );
        let t = Shared::new();
        t.on(&x_prepare((0x8000 + PHYS) >> 12), &[0x58, 0x01]);
        for f in &frames {
            t.on(f, &[0x58, 0x02]);
        }
        let mut g = guard(&t, &[(addr, data.len() as u32)]);
        g.prepare(0x8000).unwrap();
        for f in &frames {
            g.merge_frame(f)
                .unwrap_or_else(|e| panic!("0x{addr:X}: {e}"));
        }
        let sent: Vec<u8> = t.written()[1..]
            .iter()
            .flat_map(|f| f[8..].to_vec())
            .collect();
        assert_eq!(sent, data);
    }
}

// --- ReadOnlyGuard is untouched and still refuses every X ---

#[test]
fn read_only_guard_refuses_every_x() {
    let mut frames: Vec<Vec<u8>> = vec![
        x_prepare(0x707).to_vec(),
        x_merge(0x0070_7000, &[1, 2, 3]).unwrap(),
        x_merge(0x0070_7000, &[0; 1024]).unwrap(),
        x_commit().to_vec(),
        close_c5().to_vec(),
        vec![0x43, 0x00],
        vec![0x43, 0x06, 0x00],
        vec![0x43, 0x06, 0x01],
    ];
    for sub in 0..=255u8 {
        for extra in 0..=10usize {
            let mut f = vec![0x58, sub];
            f.extend(std::iter::repeat_n(0u8, extra));
            frames.push(f);
        }
    }
    for f in frames {
        assert!(!allowed(&f), "{f:02X?}");
        let t = Shared::new();
        let mut ro = ReadOnlyGuard::new(t.clone());
        assert_eq!(
            ro.write_all(&f).unwrap_err().kind(),
            ErrorKind::PermissionDenied
        );
        assert!(t.written().is_empty());
    }
}

// --- The DMR ID database session (stage 5b): whole pages of the two database areas, nothing else ---

use dm32_proto::guard::{IDDB_AREA1_PHYS, IDDB_AREA2_PHYS_START, IDDB_OPENFW_END_MAX, IddbArea};

const OPENFW_END: u32 = 0xF00000;

fn iddb_guard(t: &Shared, openfw_end_phys: u32) -> WriteGuard<Shared> {
    WriteGuard::new_iddb_for_test(
        ReadOnlyGuard::new(t.clone()),
        TestGates,
        IddbArea { openfw_end_phys },
    )
    .expect("database area accepted")
    .with_reply_timeout(Duration::from_millis(30))
}

/// The bounds, as literal physical addresses (dmr_iddb.c:23-24 with board.c's openfw_flash 0x720000 and openfw_end
/// 0xF00000), independent of the constants they are derived from.
#[test]
fn iddb_area_bounds_are_the_radio_readers() {
    assert_eq!(IDDB_AREA1_PHYS, 0x750000..0x790000);
    assert_eq!(IDDB_AREA2_PHYS_START, 0x7D8000);
    assert_eq!(IDDB_OPENFW_END_MAX, 0xF00000);
}

#[test]
fn guard_admits_database_pages_only() {
    // image addresses (physical - 0x700000): both ends of area 1, and of area 2 up to openfw_end
    for page in [0x50000u32, 0x8F000, 0xD8000, 0x7FF000] {
        let t = Shared::new();
        let data = [0x5Au8; 16];
        script_sector(&t, page, &[(page, &data), (page + 0xFF0, &data)]);
        let mut g = iddb_guard(&t, OPENFW_END);
        g.prepare(page)
            .unwrap_or_else(|e| panic!("0x{page:X}: {e}"));
        g.merge(page, &data).unwrap();
        g.merge(page + 0xFF0, &data).unwrap();
        assert_eq!(g.commit().unwrap(), page);
        g.close().unwrap();
        let w = t.written();
        assert_eq!(w.len(), 5, "0x{page:X}");
        assert_eq!(w[0], x_prepare((page + PHYS) >> 12));
        assert_eq!(w[1], x_merge(page + PHYS, &data).unwrap());
    }
    // a lower openfw_end (a radio reporting less room) moves the top down with it
    let t = Shared::new();
    script_sector(&t, 0x6FF000, &[]);
    let mut g = iddb_guard(&t, 0xE00000);
    g.prepare(0x6FF000).unwrap();
    g.commit().unwrap();
}

#[test]
fn guard_refuses_outside_database_pages() {
    // image addresses; physical = image + 0x700000
    let outside: &[(&str, u32)] = &[
        ("0x700000 codeplug EEPROM image", 0x0),
        ("0x706000 settings block (KEEP_OUT)", 0x6000),
        ("0x710000 calibration copy", 0x10000),
        ("0x711000 settings ring", 0x11000),
        ("0x718000 settings ring, last sector", 0x18000),
        ("0x719000 journal", 0x19000),
        ("0x71A000 journal, second sector", 0x1A000),
        ("0x71B000 satellite", 0x1B000),
        ("0x71E000 stub write test", 0x1E000),
        ("0x720000 flash image, editor region", 0x20000),
        ("0x74F000 just below area 1", 0x4F000),
        ("0x790000 just past area 1", 0x90000),
        ("0x79B000 flash image, editor region", 0x9B000),
        ("0x7AF000 voice prompt area", 0xAF000),
        ("0x7D7000 just below area 2", 0xD7000),
        ("0xF00000 native codeplug", 0x800000),
        ("0xFFF000 native codeplug, last", 0x8FF000),
        ("0x1000000 past the chip", 0x900000),
    ];
    for &(what, sector) in outside {
        let t = Shared::new();
        let mut g = iddb_guard(&t, OPENFW_END);
        assert!(
            matches!(g.prepare(sector), Err(GuardError::SectorNotApproved { .. })),
            "{what}"
        );
        assert!(t.written().is_empty(), "{what} reached the port");
        assert_eq!(g.pending(), None, "{what}");
    }
    // openfw_end is where the database stops: with 0xE00000, the page at 0xE00000 is outside
    let t = Shared::new();
    let mut g = iddb_guard(&t, 0xE00000);
    assert!(matches!(
        g.prepare(0x700000),
        Err(GuardError::SectorNotApproved { .. })
    ));
    assert!(t.written().is_empty());
}

#[test]
fn a_merge_straddling_an_area_edge_or_openfw_end_is_refused() {
    // area 1's last page, a merge that runs on into 0x790000
    let t = Shared::new();
    t.on(&x_prepare((0x8F000 + PHYS) >> 12), &[0x58, 0x01]);
    let mut g = iddb_guard(&t, OPENFW_END);
    g.prepare(0x8F000).unwrap();
    assert!(matches!(
        g.merge(0x8FFF0, &[0x11; 32]),
        Err(GuardError::MergeOutsideRanges { .. })
    ));
    // a merge outside the pending page, though inside the area
    assert!(matches!(
        g.merge(0x8E000, &[0x11; 16]),
        Err(GuardError::MergeOutsidePendingSector { .. })
    ));
    assert_eq!(t.written().len(), 1);
    // the last page below openfw_end, a merge running past it
    let t = Shared::new();
    t.on(&x_prepare((0x6FF000 + PHYS) >> 12), &[0x58, 0x01]);
    let mut g = iddb_guard(&t, 0xE00000);
    g.prepare(0x6FF000).unwrap();
    assert!(matches!(
        g.merge(0x6FFFF0, &[0x11; 32]),
        Err(GuardError::MergeOutsideRanges { .. })
    ));
    assert_eq!(t.written().len(), 1);
}

#[test]
fn an_implausible_openfw_end_is_refused() {
    for end in [
        0u32,
        0x7D8000,  // area 2 empty
        0x7D7000,  // below area 2's start
        0x7D8800,  // not page aligned
        0xEFF800,  // a page straddling openfw_end
        0xF01000,  // past this board's openfw_end, into the native codeplug
        0x1000000, // past the chip
        u32::MAX,
    ] {
        let t = Shared::new();
        let r = WriteGuard::new_iddb_for_test(
            ReadOnlyGuard::new(t.clone()),
            TestGates,
            IddbArea {
                openfw_end_phys: end,
            },
        );
        assert!(
            matches!(r, Err(GuardError::BadOpenfwEnd { openfw_end_phys }) if openfw_end_phys == end),
            "0x{end:X}"
        );
        assert!(t.written().is_empty());
    }
    // the smallest that is accepted: one page of area 2
    let t = Shared::new();
    script_sector(&t, 0xD8000, &[]);
    let mut g = iddb_guard(&t, 0x7D9000);
    g.prepare(0xD8000).unwrap();
    g.commit().unwrap();
    assert!(matches!(
        g.prepare(0xD9000),
        Err(GuardError::SectorNotApproved { .. })
    ));
}

#[test]
fn iddb_guard_raw_path_still_takes_reads_only() {
    let t = Shared::new();
    let mut g = iddb_guard(&t, OPENFW_END);
    for bytes in [
        x_prepare(0x750).to_vec(),
        x_merge(0x750000, &[1]).unwrap(),
        x_commit().to_vec(),
        close_c5().to_vec(),
        vec![0x43, 0x06, 0x00],
    ] {
        assert_eq!(
            g.write_all(&bytes).unwrap_err().kind(),
            ErrorKind::PermissionDenied,
            "{bytes:02X?}"
        );
    }
    assert!(t.written().is_empty());
    // a debug frame waits until no page is pending, as in a codeplug session
    script_sector(&t, 0x50000, &[]);
    g.prepare(0x50000).unwrap();
    assert_eq!(
        g.write_all(&encode(0x02, 1, &[]).unwrap())
            .unwrap_err()
            .kind(),
        ErrorKind::PermissionDenied
    );
}

/// No `X 1` the database session can send holds a stream hazard: sector numbers 0x750..0x790 and 0x7D8..0xF00 are
/// `00 0s ss`, never `58 0n` or `43 06` past byte 0.
#[test]
fn every_database_x1_is_hazard_free() {
    for s in (0x750u32..0x790).chain(0x7D8..0xF00) {
        let f = x_prepare(s);
        assert_eq!(stream_hazard(&f), None, "sector 0x{s:X}");
    }
}

/// Database pages whose physical addresses hold a hazard pair in their low 16 bits (0x765801, 0x7E4306), with data
/// full of hazard pairs: the chunker's frames pass the database guard frame by frame and carry the page exactly, and
/// a frame starting on the hazard address itself is refused unsent.
#[test]
fn database_pages_with_hazard_addresses_frame_and_pass_the_guard() {
    // hazard pairs at the page's start and end and around the hazard addresses (sparse: every split is a frame, and
    // every frame waits out MIN_WRITE_GAP)
    let mut data = vec![0x11u8; 4096];
    let pairs = [0x58u8, 0x01, 0x43, 0x06, 0x58, 0x02, 0x58, 0x03];
    for at in [0usize, 0x2F0, 0x7F0, 0x800, 0x810, 0xFF8] {
        data[at..at + 8].copy_from_slice(&pairs);
    }
    for (page, hazard_at) in [(0x65000u32, 0x65801u32), (0xE4000, 0xE4306)] {
        // no data pair may end on a hazard address (the frame would have to start there): see the test below
        let mut data = data.clone();
        for low in [0x5801u32, 0x5802, 0x5803, 0x4306] {
            let o = (low & 0xFFF) as usize;
            if page & 0xF000 == low & 0xF000 {
                data[o - 1] = 0x11;
            }
        }
        cps::preflight(&[(page, &data)]).unwrap_or_else(|e| panic!("0x{page:X}: {e}"));
        let frames = cps::merge_frames(page, &data).unwrap();
        let t = Shared::new();
        t.on(&x_prepare((page + PHYS) >> 12), &[0x58, 0x01]);
        for f in &frames {
            assert_eq!(stream_hazard(f), None);
            t.on(f, &[0x58, 0x02]);
        }
        let mut g = iddb_guard(&t, OPENFW_END);
        g.prepare(page).unwrap();
        for f in &frames {
            g.merge_frame(f)
                .unwrap_or_else(|e| panic!("0x{page:X}: {e}"));
        }
        let sent: Vec<u8> = t.written()[1..]
            .iter()
            .flat_map(|f| f[8..].to_vec())
            .collect();
        assert_eq!(sent, data, "0x{page:X}");
        let n = t.written().len();
        assert!(matches!(
            g.merge(hazard_at, &[0]),
            Err(GuardError::StreamHazard { .. })
        ));
        assert_eq!(t.written().len(), n, "0x{hazard_at:X} reached the port");
    }
}

/// What the framing cannot do, recorded for the database planner: a hazard pair in the data whose second byte falls on
/// a hazard address (physical low 16 bits 5801, 5802, 5803, 4306) has to be split there, and no frame can start there.
/// Such a page is refused by preflight with nothing sent.
#[test]
fn a_data_hazard_ending_on_a_hazard_address_cannot_be_framed() {
    let mut data = vec![0x11u8; 4096];
    data[0x800] = 0x58;
    data[0x801] = 0x01; // physical 0x765800, 0x765801
    let e = cps::preflight(&[(0x65000, &data)]).unwrap_err();
    assert!(e.to_string().contains("0x65801"), "{e}");
}

/// The codeplug guard is unchanged: the database pages are not editor regions, so `new` still refuses them.
#[test]
fn the_codeplug_guard_still_refuses_database_pages() {
    for (addr, len) in [(0x50000u32, 16u32), (0xD8000, 16), (0x7FF000, 16)] {
        let t = Shared::new();
        let r = WriteGuard::new_for_test(ReadOnlyGuard::new(t), TestGates, &[(addr, len)]);
        assert!(
            matches!(r, Err(GuardError::OutsideEditorRegions { .. })),
            "0x{addr:X}"
        );
    }
}
