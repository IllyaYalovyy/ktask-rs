//! The Stats screen's state: which scope and page it shows and where each page's selection and
//! scroll are. The figures come from [`crate::application::stats`]; nothing here computes one.
use crate::application::stats::{Entry, Page, Stats};
use ratatui::{crossterm::event::KeyCode, widgets::ListState};

pub(crate) struct StatsScreen {
    /// Every project of the instance, not only the open one.
    pub all: bool,
    /// Index into [`Page::ALL`].
    pub page: usize,
    /// Selection and scroll of each page, kept while another page is shown.
    pub lists: Vec<ListState>,
    pub report: Option<Stats>,
    /// Why the last read failed; the report then shows what it had.
    pub error: Option<String>,
}

impl Default for StatsScreen {
    fn default() -> Self {
        Self {
            all: false,
            page: 0,
            lists: Page::ALL
                .iter()
                .map(|_| ListState::default().with_selected(Some(0)))
                .collect(),
            report: None,
            error: None,
        }
    }
}

impl StatsScreen {
    pub fn current_page(&self) -> Page {
        Page::ALL[self.page]
    }

    pub fn entries(&self) -> Vec<Entry> {
        self.report
            .as_ref()
            .map(|report| report.page(self.current_page()))
            .unwrap_or_default()
    }

    pub fn selected(&self) -> usize {
        self.lists[self.page].selected().unwrap_or(0)
    }

    pub fn select(&mut self, row: usize) {
        let last = self.entries().len().saturating_sub(1);
        self.lists[self.page].select(Some(row.min(last)));
    }

    pub fn show(&mut self, page: usize) {
        self.page = page.min(Page::ALL.len() - 1);
    }

    /// The page `step` places after the current one, wrapping.
    pub fn neighbour(&self, step: isize) -> usize {
        (self.page as isize + step).rem_euclid(Page::ALL.len() as isize) as usize
    }

    /// Moves the selection; `page` is how many rows a screenful holds.
    pub fn navigate(&mut self, code: KeyCode, page: usize) {
        let last = self.entries().len().saturating_sub(1);
        let at = self.selected();
        let next = match code {
            KeyCode::Up | KeyCode::Char('k') => at.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => (at + 1).min(last),
            KeyCode::PageUp => at.saturating_sub(page),
            KeyCode::PageDown => (at + page).min(last),
            KeyCode::Home | KeyCode::Char('g') => 0,
            KeyCode::End | KeyCode::Char('G') => last,
            _ => return,
        };
        self.select(next);
    }
}
