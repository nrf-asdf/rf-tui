//! "Which radio?" (spec G1, §5.1-2): a short modal list of the radios a search found, one row each from
//! [`describe`] (port, firmware family, version; never the chip UID). It knows nothing of what the radio is for: the
//! caller gets the [`Candidate`] back in [`Chose::Picked`].

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Clear, List, ListItem, ListState, Paragraph};

use crate::radio_search::{Candidate, describe};

/// What a key did.
// one per key, consumed at once: the size difference does not matter
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum Chose {
    Pending,
    Picked(Candidate),
    Cancelled,
}

pub struct RadioChoice {
    title: String,
    radios: Vec<Candidate>,
    cursor: usize,
}

impl RadioChoice {
    pub fn open(title: String, radios: Vec<Candidate>) -> RadioChoice {
        RadioChoice {
            title,
            radios,
            cursor: 0,
        }
    }

    /// The display text of each row.
    pub fn rows(&self) -> Vec<String> {
        self.radios.iter().map(describe).collect()
    }

    /// Handles one key: ↑/↓ (or k/j), Home/End move, Enter picks, Esc cancels.
    pub fn key(&mut self, k: KeyEvent) -> Chose {
        if k.kind != KeyEventKind::Press {
            return Chose::Pending;
        }
        let last = self.radios.len().saturating_sub(1);
        match k.code {
            KeyCode::Esc => return Chose::Cancelled,
            KeyCode::Enter => {
                if let Some(c) = self.radios.get(self.cursor) {
                    return Chose::Picked(c.clone());
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.cursor = (self.cursor + 1).min(last),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = last,
            _ => {}
        }
        Chose::Pending
    }

    pub fn draw(&self, f: &mut Frame, area: Rect) {
        let block = Block::bordered().title(self.title.as_str());
        let inner = block.inner(area);
        f.render_widget(Clear, area);
        f.render_widget(block, area);
        if inner.height == 0 || inner.width == 0 {
            return;
        }
        let [mid, bottom] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);
        f.render_widget(
            Paragraph::new("↑/↓ move, Enter read this radio, Esc cancel"),
            bottom,
        );
        let mut state = ListState::default();
        if !self.radios.is_empty() {
            state.select(Some(self.cursor));
        }
        let list = List::new(self.rows().into_iter().map(ListItem::new))
            .highlight_symbol("> ")
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        f.render_stateful_widget(list, mid, &mut state);
    }
}
