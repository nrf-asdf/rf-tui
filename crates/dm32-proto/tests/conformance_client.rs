#![cfg(feature = "test-util")]
//! Our clients must send exactly the requests the web app's recorded conversation has.
use dm32_proto::cps::{CpsError, CpsReader, CpsTiming, R9_REQUEST, parse_r9_reply};
use dm32_proto::debuglink::Status;
use dm32_proto::memory::ReadError;
use dm32_proto::session::{DebugLink, LinkError};
use dm32_proto::testutil::ReplayTransport;
use std::time::Duration;

const TRACE: &str = include_str!("../../../conformance/traces/fakecps-dm32.json");

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn exchanges() -> Vec<(String, Vec<u8>, Vec<u8>)> {
    let t: serde_json::Value = serde_json::from_str(TRACE).unwrap();
    t["exchanges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["name"].as_str().unwrap().to_string(),
                unhex(e["tx"].as_str().unwrap()),
                unhex(e["rx"].as_str().unwrap()),
            )
        })
        .collect()
}

fn by_name<'a>(
    all: &'a [(String, Vec<u8>, Vec<u8>)],
    name: &str,
) -> &'a (String, Vec<u8>, Vec<u8>) {
    let hits: Vec<_> = all.iter().filter(|e| e.0 == name).collect();
    assert_eq!(hits.len(), 1, "exchange {name:?} must appear exactly once");
    hits[0]
}

#[test]
fn client_matches_trace() {
    let all = exchanges();
    assert_eq!(all.len(), 21, "regenerate the trace or update this count");

    // The debug exchanges go through one link in the order the web app sent them
    // (seq 0x41..0x46), each looked up by name. ReplayTransport asserts every request
    // byte for byte. The JS fake answers READ_MEM and STORAGE READ with a status error.
    let names = [
        "VERSION",
        "INFO_CHIP",
        "STORAGE INFO",
        "READ_MEM 0x03000000 unknown, status 1",
        "READ_MEM 0x03000000 len 4",
        "STORAGE READ",
    ];
    let debug: Vec<_> = names
        .iter()
        .map(|n| {
            let e = by_name(&all, n);
            (e.1.clone(), e.2.clone())
        })
        .collect();
    let mut t = ReplayTransport::new(debug);
    {
        let mut link = DebugLink::new(&mut t, Duration::from_millis(100));
        link.request(0x02, &[]).unwrap();
        link.info_chip().unwrap();
        link.storage_info().unwrap();
        // READ_MEM 0x03000000 len 16 and len 4: status 1 (UnknownCommand) in the trace.
        for len in [16u16, 4] {
            match link.read_mem(0x0300_0000, len) {
                Err(ReadError::Link(LinkError::Status {
                    cmd: 0x0C,
                    status: Status::UnknownCommand,
                })) => {}
                other => panic!("READ_MEM len {len}: {other:?}"),
            }
        }
        match link.storage_read(0x70000, 4) {
            Err(ReadError::Link(LinkError::Status {
                cmd: 0x0F,
                status: Status::UnknownCommand,
            })) => {}
            other => panic!("STORAGE READ: {other:?}"),
        }
    }
    assert_eq!(t.remaining(), 0);

    // Every `R` request in the trace: sent byte for byte, payload or refusal as recorded.
    let mut n = 0;
    for (name, tx, rx) in all.iter().filter(|(_, tx, _)| tx[0] == 0x52) {
        let area = tx[1];
        if area == 9 {
            // identify() owns area 9 (its reply is 46 bytes whatever was asked, so CpsReader's
            // length bound does not apply): its request constant and parser must fit the trace.
            assert_eq!(tx[..], R9_REQUEST, "{name}");
            parse_r9_reply(rx).unwrap();
            continue;
        }
        let addr = u32::from_be_bytes(tx[2..6].try_into().unwrap());
        let len = u16::from_be_bytes(tx[6..8].try_into().unwrap());
        let mut t = ReplayTransport::new(vec![(tx.clone(), rx.clone())]);
        let got = CpsReader::new(&mut t, CpsTiming::fast()).read(area, addr, len);
        if rx == &[0x2D] {
            assert!(
                matches!(got, Err(CpsError::Refused { .. })),
                "{name}: {got:?}"
            );
        } else {
            assert_eq!(got.unwrap(), rx[3..], "{name}");
        }
        assert_eq!(t.remaining(), 0, "{name}");
        n += 1;
    }
    assert_eq!(n, 10, "R exchanges other than area 9");
}
