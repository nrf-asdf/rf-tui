#![cfg(feature = "test-util")]
//! The fast protocol's seq counter across links (stage 5d). Its own test binary: the counter is process-wide, so a
//! test running beside it on another thread would move it between the two links this test compares.
//!
//! The firmware keeps no seq state at all: the debug link's parser stores a frame's seq and echoes it in the reply
//! (dl_frame.c:96, 144), hostlink.c never looks at it, and every byte is a valid seq. What a repeated seq costs is
//! on the host: answers are matched by seq, so a late answer to the previous link's last request would be taken as
//! the answer to a new link's first request if that one reused its seq. Each new link (and guard) continues the
//! counter instead of restarting at 0x41.

use dm32_proto::cps::stream_hazard;
use dm32_proto::debuglink::Decoder;
use dm32_proto::fast::{FastLink, FastWriteGuard, Purpose, fast_status};
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::testutil::{ScriptedTransport, TestGates};
use dm32_proto::transport::Transport;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

const T: Duration = Duration::from_millis(40);

/// A radio that answers every CODEPLUG request with an idle STATUS, and keeps every request frame.
#[derive(Clone, Default)]
struct Echo(Rc<RefCell<EchoState>>);

/// The request decoder, every request frame, and the answers not yet read.
type EchoState = (Decoder, Vec<Vec<u8>>, Vec<u8>);

impl Transport for Echo {
    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let mut e = self.0.borrow_mut();
        e.0.feed(bytes);
        while let Some(f) = e.0.next_frame() {
            let f = f.expect("whole frames");
            let mut whole = dm32_proto::debuglink::encode(f.cmd, f.seq, &f.payload).unwrap();
            assert!(stream_hazard(&whole).is_none(), "{whole:02X?}");
            e.1.push(std::mem::take(&mut whole));
            e.2.extend(idle_status(f.seq));
        }
        Ok(())
    }
    fn read(&mut self, buf: &mut [u8], _: Duration) -> std::io::Result<usize> {
        let mut e = self.0.borrow_mut();
        let n = buf.len().min(e.2.len());
        buf[..n].copy_from_slice(&e.2[..n]);
        e.2.drain(..n);
        Ok(n)
    }
}

impl Echo {
    fn seqs(&self) -> Vec<u8> {
        self.0.borrow().1.iter().map(|f| f[3]).collect()
    }
}

/// An idle STATUS answer with `seq`.
fn idle_status(seq: u8) -> Vec<u8> {
    let payload = [0u8, 0, 0, 0, 0, 0, 0, 0];
    let mut r = vec![0xA5, 0x5A, 0x9C, seq];
    r.extend((payload.len() as u16).to_le_bytes());
    r.extend(payload);
    let crc = dm32_proto::crc::crc16_ccitt_false(&r[2..]);
    r.extend(crc.to_le_bytes());
    r
}

/// The first seq from `s` on that frames STATUS cleanly (the guard's and the link's own choice).
fn next_clean(s: u8) -> u8 {
    (0..=255u8)
        .map(|i| s.wrapping_add(i))
        .find(|&q| stream_hazard(&dm32_proto::debuglink::encode(0x1C, q, &[8]).unwrap()).is_none())
        .unwrap()
}

#[test]
fn seq_continues_across_links() {
    let mut t = Echo::default();
    // many links one after another, a few requests each, through more than one wrap of the counter: each link's
    // first seq is the clean seq after the previous link's last, never a repeat of it
    let mut links = Vec::new();
    for k in 0..120 {
        let before = t.seqs().len();
        let mut link = FastLink::new(&mut t, T);
        for _ in 0..(1 + k % 4) {
            fast_status(&mut link).unwrap();
        }
        drop(link);
        links.push((before, t.seqs().len()));
    }
    let seqs = t.seqs();
    assert!(seqs.len() > 256, "the counter wrapped");
    for w in links.windows(2) {
        let (last, first) = (seqs[w[0].1 - 1], seqs[w[1].0]);
        assert_ne!(
            first, last,
            "a new link reused the previous link's last seq"
        );
        assert_eq!(
            first,
            next_clean(last.wrapping_add(1)),
            "the counter carried over"
        );
    }
    // within and across links: every seq the clean successor of the one before
    for w in seqs.windows(2) {
        assert_eq!(w[1], next_clean(w[0].wrapping_add(1)), "{seqs:02X?}");
    }
    // the write guard and its reads continue it too, and a link after the guard continues from them. The guard needs
    // a test transport: a scripted one, answering STATUS only at the two seqs the carried-over counter gives (any
    // other seq goes unanswered, and the unwrap fails)
    let last = *seqs.last().unwrap();
    let g1 = next_clean(last.wrapping_add(1));
    let g2 = next_clean(g1.wrapping_add(1));
    let mut st = ScriptedTransport::new();
    for q in [g1, g2] {
        st.on(
            &dm32_proto::debuglink::encode(0x1C, q, &[8]).unwrap(),
            &idle_status(q),
        );
    }
    let mut g = FastWriteGuard::new_for_test(
        ReadOnlyGuard::new(st),
        TestGates,
        Purpose::Codeplug {
            ranges: vec![(0x3000, 0x10)],
        },
    )
    .unwrap()
    .with_reply_timeout(T);
    g.status().unwrap();
    g.reads(fast_status).unwrap();
    drop(g);
    let mut link = FastLink::new(&mut t, T);
    fast_status(&mut link).unwrap();
    drop(link);
    let s = t.seqs();
    assert_eq!(
        *s.last().unwrap(),
        next_clean(g2.wrapping_add(1)),
        "a link after the guard continued"
    );
}
