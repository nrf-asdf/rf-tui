//! Helpers shared by the corpus tests and the real-codeplug test.
#![allow(dead_code)]
use serde_json::Value;

pub mod upstream;

/// serde_json tells 0 from 0.0; JS does not. Integral floats become integers on both sides.
pub fn canon(v: Value) -> Value {
    match v {
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 1e15 => Value::from(f as i64),
            _ => Value::Number(n),
        },
        Value::Array(a) => Value::Array(a.into_iter().map(canon).collect()),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, canon(v))).collect()),
        v => v,
    }
}

/// Rows of a golden: CRLF-separated, every row's cells split on `,` outside quotes.
pub fn rows(bytes: &[u8]) -> Vec<Vec<String>> {
    let text = std::str::from_utf8(bytes).unwrap();
    let text = text.strip_prefix('\u{FEFF}').unwrap();
    let (mut out, mut row, mut cell, mut q) = (vec![], vec![], String::new(), false);
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        match (c, q) {
            ('"', true) if it.peek() == Some(&'"') => {
                cell.push('"');
                it.next();
            }
            ('"', _) => q = !q,
            (',', false) => row.push(std::mem::take(&mut cell)),
            ('\r', false) => {
                assert_eq!(it.next(), Some('\n'));
                row.push(std::mem::take(&mut cell));
                out.push(std::mem::take(&mut row));
            }
            (c, _) => cell.push(c),
        }
    }
    assert!(cell.is_empty() && row.is_empty(), "file ends with CRLF");
    out
}

/// The integrity pass of `encode_checked` is silent on every model the web app could have produced: every golden
/// model passes through this.
pub fn assert_integrity_silent(cp: &dm32_codeplug::model::Codeplug, what: &str) {
    let p = dm32_codeplug::integrity::check(cp);
    assert!(p.is_empty(), "{what}: integrity problems: {p:?}");
}
