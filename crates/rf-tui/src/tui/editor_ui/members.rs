//! The member picker's state (stage 8a2, spec §5.2): two columns, the pool still available on the left and the
//! chosen members in order on the right. UI-free: [`crate::tui::editor_ui`] draws and drives it.
//!
//! The picker works on a copy of the list's members; [`MemberPicker::result`] is what the caller hands to
//! `Editor::set_members`. A member the list holds that names no record shows as `missing #n (kept)` and stays in
//! the result until the user removes it.

use dm32_codeplug::csv::CsvTable;
use dm32_codeplug::model::{Codeplug, Member};

const ZONE_MAX: usize = 80;
const LIST_MAX: usize = 32;
const ZONE_FULL: &str = "the zone is full (80)";
const LIST_FULL: &str = "the list is full (32)";

/// Which column the cursor is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Available,
    Chosen,
}

#[derive(Debug)]
pub struct MemberPicker {
    /// Every record of the pool (channels for a zone, contacts for an RX list), number order, labelled.
    pool: Vec<(u16, String)>,
    chosen: Vec<Member>,
    filter: String,
    side: Side,
    /// The cursor in each column (an index into [`MemberPicker::available`] / the chosen list).
    cur_available: usize,
    cur_chosen: usize,
    max: usize,
    zone: bool,
}

fn label(n: u16, name: &str) -> String {
    format!("{n} {name}")
}

fn number(m: Member) -> u16 {
    match m {
        Member::Record(n) | Member::Kept(n) => n,
    }
}

impl MemberPicker {
    /// The picker for zone `row` (`CsvTable::Zones`) or RX list `row` (`CsvTable::RxLists`) of `cp`: `row` is the
    /// table row. Any other table, or a row past the end, opens empty.
    pub fn open(cp: &Codeplug, t: CsvTable, row: usize) -> MemberPicker {
        let zone = t != CsvTable::RxLists;
        let (pool, chosen) = match t {
            CsvTable::Zones => {
                let mut pool: Vec<(u16, String)> = cp
                    .channels()
                    .iter()
                    .map(|e| {
                        (
                            e.channel.number(),
                            label(e.channel.number(), &e.channel.name),
                        )
                    })
                    .collect();
                pool.sort_by_key(|p| p.0);
                (pool, cp.zone_members(row).unwrap_or_default())
            }
            CsvTable::RxLists => {
                let mut pool: Vec<(u16, String)> = cp
                    .contacts()
                    .iter()
                    .map(|c| (c.number(), label(c.number(), &c.name)))
                    .collect();
                pool.sort_by_key(|p| p.0);
                let members = cp
                    .rx_lists()
                    .get(row)
                    .and_then(|l| cp.rx_members(l.number()))
                    .unwrap_or_default();
                (pool, members)
            }
            _ => (Vec::new(), Vec::new()),
        };
        MemberPicker {
            pool,
            chosen,
            filter: String::new(),
            side: Side::Available,
            cur_available: 0,
            cur_chosen: 0,
            max: if zone { ZONE_MAX } else { LIST_MAX },
            zone,
        }
    }

    /// The pool minus every number already chosen (whatever its mark), narrowed by the filter, in number order.
    pub fn available(&self) -> Vec<(u16, String)> {
        let f = self.filter.to_lowercase();
        self.pool
            .iter()
            .filter(|(n, _)| !self.chosen.iter().any(|m| number(*m) == *n))
            .filter(|(_, l)| f.is_empty() || l.to_lowercase().contains(&f))
            .cloned()
            .collect()
    }

    /// The chosen members' labels, in order.
    pub fn chosen(&self) -> Vec<String> {
        self.chosen
            .iter()
            .map(|m| match *m {
                Member::Kept(n) => format!("missing #{n} (kept)"),
                Member::Record(n) => self
                    .pool
                    .iter()
                    .find(|(p, _)| *p == n)
                    .map_or_else(|| format!("{n}"), |(_, l)| l.clone()),
            })
            .collect()
    }

    /// How many are chosen, and the most the list holds.
    pub fn count(&self) -> (usize, usize) {
        (self.chosen.len(), self.max)
    }

    pub fn side(&self) -> Side {
        self.side
    }

    /// The cursor's row in the column `side` names.
    pub fn cursor(&self, side: Side) -> usize {
        match side {
            Side::Available => self.cur_available,
            Side::Chosen => self.cur_chosen,
        }
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn toggle_side(&mut self) {
        self.side = match self.side {
            Side::Available => Side::Chosen,
            Side::Chosen => Side::Available,
        };
    }

    /// Moves the cursor of the side in focus, clamped to its column (an empty column keeps 0).
    pub fn move_cursor(&mut self, delta: isize) {
        let len = match self.side {
            Side::Available => self.available().len(),
            Side::Chosen => self.chosen.len(),
        };
        let cur = match self.side {
            Side::Available => &mut self.cur_available,
            Side::Chosen => &mut self.cur_chosen,
        };
        *cur = cur.saturating_add_signed(delta).min(len.saturating_sub(1));
    }

    pub fn set_filter(&mut self, text: &str) {
        self.filter = text.to_string();
        self.clamp();
    }

    fn clamp(&mut self) {
        self.cur_available = self
            .cur_available
            .min(self.available().len().saturating_sub(1));
        self.cur_chosen = self.cur_chosen.min(self.chosen.len().saturating_sub(1));
    }

    /// Appends the available entry under the cursor to the chosen members and selects it there. Nothing under the
    /// cursor (an empty column): nothing happens. At the maximum: `Err` with the full-list text, nothing changes.
    pub fn add(&mut self) -> Result<(), String> {
        let Some((n, _)) = self.available().get(self.cur_available).cloned() else {
            return Ok(());
        };
        if self.chosen.len() >= self.max {
            return Err(if self.zone { ZONE_FULL } else { LIST_FULL }.to_string());
        }
        self.chosen.push(Member::Record(n));
        self.cur_chosen = self.chosen.len() - 1;
        self.clamp();
        Ok(())
    }

    /// Takes the chosen member under the chosen column's cursor out of the list (a `Kept` one is dropped for good).
    pub fn remove(&mut self) {
        if self.cur_chosen < self.chosen.len() {
            self.chosen.remove(self.cur_chosen);
            self.clamp();
        }
    }

    /// Moves the chosen member under the cursor one place up; the cursor goes with it.
    pub fn move_up(&mut self) {
        if self.cur_chosen > 0 && self.cur_chosen < self.chosen.len() {
            self.chosen.swap(self.cur_chosen, self.cur_chosen - 1);
            self.cur_chosen -= 1;
        }
    }

    /// Moves the chosen member under the cursor one place down; the cursor goes with it.
    pub fn move_down(&mut self) {
        if self.cur_chosen + 1 < self.chosen.len() {
            self.chosen.swap(self.cur_chosen, self.cur_chosen + 1);
            self.cur_chosen += 1;
        }
    }

    /// The members as they now stand, for `Editor::set_members`.
    pub fn result(&self) -> Vec<Member> {
        self.chosen.clone()
    }
}
