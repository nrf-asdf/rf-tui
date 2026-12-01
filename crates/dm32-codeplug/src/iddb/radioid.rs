//! RadioID.net's `user.csv` (`RADIO_ID,CALLSIGN,FIRST_NAME,LAST_NAME,CITY,STATE,COUNTRY`, RFC 4180 through
//! [`crate::csv::parse`]) as records: the text is `CALLSIGN FIRST_NAME CITY` (qdmr's convention), parts that are empty
//! or only spaces dropped, the first row of each ID kept. Raw text: [`super::encode_c`] cleans it to the radio's
//! alphabet (`iddb.js` `clean`, cut as `iddb_write.prepare`), then splits it at its first two spaces into the record's three tokens.
//!
//! Errors name a row (the header is row 1, blank lines not counted) or a column, never a value: the file names real
//! people.

use super::Record;
use std::collections::HashSet;
use std::io::Read;

#[derive(Debug)]
pub enum CsvError {
    Io(std::io::Error),
    NotUtf8,
    /// No header row.
    Empty,
    /// The header lacks a column the text needs.
    MissingColumn(&'static str),
    /// RADIO_ID isn't a whole number from 0 to 2^32 - 1.
    BadId {
        row: usize,
    },
}

impl std::fmt::Display for CsvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CsvError::Io(e) => write!(f, "reading the user list: {e}"),
            CsvError::NotUtf8 => write!(f, "the user list isn't UTF-8"),
            CsvError::Empty => write!(f, "the user list is empty"),
            CsvError::MissingColumn(c) => write!(f, "the user list has no {c} column"),
            CsvError::BadId { row } => write!(f, "row {row}: RADIO_ID isn't a number"),
        }
    }
}

impl std::error::Error for CsvError {}

const COLUMNS: [&str; 4] = ["RADIO_ID", "CALLSIGN", "FIRST_NAME", "CITY"];

/// The records of a RadioID `user.csv`, in file order (the encoder sorts them).
pub fn records_from_radioid_csv(r: impl Read) -> Result<Vec<Record>, CsvError> {
    records_from_radioid_csv_in(r, None)
}

/// [`records_from_radioid_csv`], keeping only the IDs whose first row's COUNTRY is one of `countries` (compared
/// trimmed and without case). `None`: every row. The first row of each ID is the one that counts, filter or not.
pub fn records_from_radioid_csv_in(
    mut r: impl Read,
    countries: Option<&[String]>,
) -> Result<Vec<Record>, CsvError> {
    let mut bytes = Vec::new();
    r.read_to_end(&mut bytes).map_err(CsvError::Io)?;
    let text = String::from_utf8(bytes).map_err(|_| CsvError::NotUtf8)?;
    let rows = crate::csv::parse(&text);
    let (header, body) = rows.split_first().ok_or(CsvError::Empty)?;
    let mut col = [0usize; 4];
    for (k, name) in COLUMNS.iter().enumerate() {
        col[k] = header
            .iter()
            .position(|h| h.trim() == *name)
            .ok_or(CsvError::MissingColumn(name))?;
    }
    let country = match countries {
        Some(_) => Some(
            header
                .iter()
                .position(|h| h.trim() == "COUNTRY")
                .ok_or(CsvError::MissingColumn("COUNTRY"))?,
        ),
        None => None,
    };
    let wanted: Option<Vec<String>> =
        countries.map(|c| c.iter().map(|s| s.trim().to_lowercase()).collect());
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(body.len());
    for (k, row) in body.iter().enumerate() {
        let field = |c: usize| row.get(col[c]).map_or("", |s| s.trim());
        let id: u32 = field(0)
            .parse()
            .ok()
            .filter(|_| field(0).bytes().all(|b| b.is_ascii_digit()))
            .ok_or(CsvError::BadId { row: k + 2 })?;
        if !seen.insert(id) {
            continue;
        }
        if let (Some(c), Some(w)) = (country, &wanted) {
            let here = row.get(c).map_or("", |s| s.trim()).to_lowercase();
            if !w.contains(&here) {
                continue;
            }
        }
        let text = [field(1), field(2), field(3)]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        out.push(Record { id, text });
    }
    Ok(out)
}
