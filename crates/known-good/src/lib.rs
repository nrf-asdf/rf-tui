//! The known-good list: which upstream RadioFoundry builds rf-tui may write to, per area (codeplug writes, ID
//! database writes, live control). rf-tui reads it to decide access; the daily job (Task 5) writes it.
//!
//! A build is known-good for an area when its 8-hex git (as VERSION's `git=` reports it) is in an epoch of that area
//! whose id the rf-tui build supports. The waivers are the job's input (it admits the commits they cover into an
//! epoch's `gits`); access never reads them.
//!
//! [`parse`] takes a file whole or not at all: a malformed file is never partly applied.

use serde::Deserialize;

/// What an epoch gates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Area {
    /// Codeplug writes (CLI, TUI, CSV import into a write).
    Codeplug,
    /// `iddb write`.
    Iddb,
    /// Live control and `test` (not `live status` or `watch`, which are reads).
    Live,
}

impl Area {
    /// The area as the list names it: `codeplug`, `iddb` or `live`.
    pub fn name(self) -> &'static str {
        match self {
            Area::Codeplug => "codeplug",
            Area::Iddb => "iddb",
            Area::Live => "live",
        }
    }
}

/// The list, as [`parse`] accepts it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct List {
    /// Always 1: [`parse`] refuses any other.
    pub format: u32,
    /// When the list was written, RFC 3339 UTC as `YYYY-MM-DDTHH:MM:SSZ` (so that comparing the text compares the
    /// times: [`newest`]).
    pub updated: String,
    /// The newest upstream commit the job examined.
    pub upstream_head: String,
    #[serde(rename = "epoch", default)]
    pub epochs: Vec<Epoch>,
    #[serde(rename = "waiver", default)]
    pub waivers: Vec<Waiver>,
}

/// A run of upstream commits that keep one area's format.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Epoch {
    pub area: Area,
    /// `<area>-<n>`: an rf-tui build supports a fixed set of ids.
    pub id: String,
    /// The upstream commit the epoch starts at (40 hex).
    pub from: String,
    /// Every commit admitted, 8 lowercase hex as VERSION's `git=` reports it.
    pub gits: Vec<String>,
    /// A commit waiting for review, or empty.
    pub held_at: String,
    /// A commit marked as a format change (`port`), or empty.
    pub closed_by: String,
}

/// A reviewed rule (a) hit that is not a format change.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Waiver {
    pub area: Area,
    pub commit: String,
    pub by: String,
    pub note: String,
}

/// The list in `text`, or why it is refused: not TOML of this shape, `format` other than 1, an area this crate does
/// not know, `updated` not `YYYY-MM-DDTHH:MM:SSZ`, or an epoch git that is not 8 lowercase hex.
pub fn parse(text: &str) -> Result<List, String> {
    let list: List =
        toml::from_str(text).map_err(|e| format!("the known-good list is malformed: {e}"))?;
    if list.format != 1 {
        return Err(format!(
            "the known-good list is format {}; this build reads format 1",
            list.format
        ));
    }
    if !is_utc_stamp(&list.updated) {
        return Err(format!(
            "the known-good list's updated {:?} is not an RFC 3339 UTC time (YYYY-MM-DDTHH:MM:SSZ)",
            list.updated
        ));
    }
    for e in &list.epochs {
        if let Some(g) = e.gits.iter().find(|g| !is_git8(g)) {
            return Err(format!(
                "the known-good list's epoch {} holds {g:?}, not 8 lowercase hex",
                e.id
            ));
        }
    }
    Ok(list)
}

fn is_git8(g: &str) -> bool {
    g.len() == 8 && g.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `YYYY-MM-DDTHH:MM:SSZ`, digits where the pattern has them.
fn is_utc_stamp(s: &str) -> bool {
    const PATTERN: &[u8] = b"dddd-dd-ddTdd:dd:ddZ";
    s.len() == PATTERN.len()
        && s.bytes().zip(PATTERN).all(|(c, &p)| match p {
            b'd' => c.is_ascii_digit(),
            _ => c == p,
        })
}

/// The list with the later `updated` (never a file's mtime); `a` on a tie; the one there is when only one is.
pub fn newest<'a>(a: Option<&'a List>, b: Option<&'a List>) -> Option<&'a List> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if y.updated > x.updated { y } else { x }),
        (x, y) => x.or(y),
    }
}

/// Whether `git8` is in an epoch of `area` whose id is in `supported`.
pub fn is_known_good(list: &List, area: Area, git8: &str, supported: &[&str]) -> bool {
    list.epochs.iter().any(|e| {
        e.area == area && supported.contains(&e.id.as_str()) && e.gits.iter().any(|g| g == git8)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(updated: &str, epochs: &str) -> String {
        format!(
            "format = 1\nupdated = \"{updated}\"\nupstream_head = \"{}\"\n{epochs}",
            "a".repeat(40)
        )
    }

    fn epoch(area: &str, id: &str, gits: &str) -> String {
        format!(
            "[[epoch]]\narea = \"{area}\"\nid = \"{id}\"\nfrom = \"{}\"\ngits = [{gits}]\nheld_at = \"\"\nclosed_by = \"\"\n",
            "b".repeat(40)
        )
    }

    #[test]
    fn parse_reads_epochs_and_waivers() {
        let text = list(
            "2026-12-17T00:00:00Z",
            &epoch("iddb", "iddb-1", "\"dd35ee19\""),
        ) + "[[waiver]]\narea = \"live\"\ncommit = \"3059a85d\"\nby = \"nrf-asdf\"\nnote = \"no change\"\n";
        let l = parse(&text).unwrap();
        assert_eq!(l.format, 1);
        assert_eq!(l.updated, "2026-12-17T00:00:00Z");
        assert_eq!(l.epochs.len(), 1);
        assert_eq!(l.epochs[0].area, Area::Iddb);
        assert_eq!(l.epochs[0].gits, ["dd35ee19"]);
        assert_eq!(l.waivers.len(), 1);
        assert_eq!(l.waivers[0].area, Area::Live);
        // no waivers at all is the usual case
        let l = parse(&list("2026-12-17T00:00:00Z", "")).unwrap();
        assert!(l.epochs.is_empty() && l.waivers.is_empty());
    }

    #[test]
    fn parse_rejects_bad_format() {
        let ok = list(
            "2026-12-17T00:00:00Z",
            &epoch("codeplug", "codeplug-0", "\"dd35ee19\""),
        );
        assert!(parse(&ok).is_ok());
        for bad in ["format = 2", "format = 0"] {
            let e = parse(&ok.replacen("format = 1", bad, 1)).unwrap_err();
            assert!(e.contains("format"), "{e}");
        }
        // an area this build does not know
        let e = parse(&ok.replacen("\"codeplug\"", "\"settings\"", 1)).unwrap_err();
        assert!(e.contains("settings"), "{e}");
        // not TOML at all, a missing key, an updated that is not RFC 3339 UTC
        assert!(parse("format = ").is_err());
        assert!(parse(&ok.replacen("upstream_head", "head", 1)).is_err());
        assert!(parse(&ok.replacen("2026-12-17T00:00:00Z", "2026-12-17", 1)).is_err());
        assert!(
            parse(&ok.replacen("2026-12-17T00:00:00Z", "2026-12-17T00:00:00+13:00", 1)).is_err()
        );
    }

    #[test]
    fn parse_rejects_bad_git() {
        for bad in [
            "\"DD35EE19\"",
            "\"dd35ee1\"",
            "\"dd35ee190\"",
            "\"dd35ee1g\"",
            "\"\"",
        ] {
            let text = list(
                "2026-12-17T00:00:00Z",
                &epoch("codeplug", "codeplug-0", &format!("\"7cdaf075\", {bad}")),
            );
            assert!(parse(&text).is_err(), "{bad}");
        }
    }

    #[test]
    fn newest_updated_wins() {
        let older = parse(&list("2026-12-17T00:00:00Z", "")).unwrap();
        let newer = parse(&list("2026-12-18T00:00:00Z", "")).unwrap();
        assert_eq!(newest(Some(&older), Some(&newer)), Some(&newer));
        assert_eq!(newest(Some(&newer), Some(&older)), Some(&newer));
        assert_eq!(newest(Some(&older), None), Some(&older));
        assert_eq!(newest(None, Some(&older)), Some(&older));
        assert_eq!(newest(None, None), None);
    }

    #[test]
    fn known_good_needs_supported_id() {
        let l = parse(&list(
            "2026-12-17T00:00:00Z",
            &(epoch("codeplug", "codeplug-9", "\"0badc0de\"")
                + &epoch("codeplug", "codeplug-1", "\"7cdaf075\"")
                + &epoch("iddb", "iddb-1", "\"0badc0de\"")),
        ))
        .unwrap();
        assert!(!is_known_good(
            &l,
            Area::Codeplug,
            "0badc0de",
            &["codeplug-1"]
        ));
        assert!(is_known_good(
            &l,
            Area::Codeplug,
            "0badc0de",
            &["codeplug-1", "codeplug-9"]
        ));
        assert!(is_known_good(
            &l,
            Area::Codeplug,
            "7cdaf075",
            &["codeplug-1"]
        ));
        // the area is checked on its own: an iddb epoch says nothing about live
        assert!(is_known_good(&l, Area::Iddb, "0badc0de", &["iddb-1"]));
        assert!(!is_known_good(
            &l,
            Area::Live,
            "0badc0de",
            &["iddb-1", "live-1"]
        ));
        assert!(!is_known_good(
            &l,
            Area::Codeplug,
            "deadbeef",
            &["codeplug-1", "codeplug-9"]
        ));
    }

    #[test]
    fn area_names() {
        assert_eq!(Area::Codeplug.name(), "codeplug");
        assert_eq!(Area::Iddb.name(), "iddb");
        assert_eq!(Area::Live.name(), "live");
    }
}
