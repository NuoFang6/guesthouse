//! Which page the window shows: a machine's, All Machines, Settings, or a sheet over any of them, and
//! the machine bar at the foot of a machine's page.

use guesthouse_ui::machine_bar_words;

use super::*;

impl Main {
    /// Whether a sheet, New Machine or a report, is over the page.
    fn sheet_open(&self) -> bool {
        matches!(self.page, Page::New | Page::Report)
    }

    /// Whether Settings shows: a sheet that was opened over it leaves it open.
    pub(super) fn settings_open(&self) -> bool {
        self.page == Page::AppSettings || (self.sheet_open() && self.back_to == Page::AppSettings)
    }

    /// Goes to a page, or opens a sheet over the one that shows.
    pub(super) fn go(&mut self, page: Page) {
        let under = if self.sheet_open() { self.back_to } else { self.page };
        match page {
            Page::New | Page::Report => self.back_to = under,
            Page::AppSettings if under != Page::AppSettings => self.settings_back = under,
            _ => {}
        }
        self.page = page;
    }

    /// Closes the open sheet, or Settings. A machine's page has nothing behind it.
    pub(super) fn back(&mut self) {
        self.page = match self.page {
            Page::Welcome | Page::Machine => self.page,
            Page::New | Page::Report => self.back_to,
            Page::AppSettings => self.settings_back,
        };
    }

    /// The page to be on with nothing else asked for. A machine stays selected while the service
    /// can't be asked, and its page shows again when it can.
    pub(super) fn resting_page(&self) -> Page {
        if self.selected.is_some() { Page::Machine } else { Page::Welcome }
    }

    /// Shows the selected machine's page, or with `all` All Machines: Settings closes either way, and
    /// an open sheet stays, over that page.
    pub(super) fn leave_for(&mut self, all: bool) {
        self.all_machines = all;
        let page = self.resting_page();
        if self.sheet_open() {
            self.back_to = page;
        } else {
            self.page = page;
        }
    }

    /// Hides the machine bar, or shows it, and says so where that can't be seen.
    pub(super) fn toggle_machine_bar(&mut self) {
        let on = !self.preferences.machine_bar;
        // Said before it's kept, so that a choice that couldn't be kept says that instead.
        if let Some(words) = machine_bar_words(on, !self.all_machines) {
            self.tell(words, false);
        } else if let Some(news) = &self.news
            && [true, false].iter().any(|seen| machine_bar_words(false, *seen) == Some(news.text.as_str()))
        {
            // The bar is there to be seen, and the message that it's off isn't true any more.
            self.put_news_away();
        }
        self.prefer(|preferences| preferences.machine_bar = on);
    }

    /// Goes into a machine's page, on `section`, from whatever shows, also when it's the selected one
    /// already. Nothing for a machine there isn't any more.
    pub(super) fn enter(&mut self, name: String, section: Section) {
        let exists = self.status().is_some_and(|status| status.machines.iter().any(|m| m.name == name));
        if !exists {
            return;
        }
        self.section = section;
        self.page = Page::Machine;
        self.all_machines = false;
        if self.selected.as_ref() != Some(&name) {
            self.select(Some(name));
        }
    }

    /// Puts `to` where `from` shows, or is what a sheet or Settings closes to.
    pub(super) fn turn_pages(&mut self, from: Page, to: Page) {
        for page in [&mut self.page, &mut self.back_to, &mut self.settings_back] {
            if *page == from {
                *page = to;
            }
        }
    }
}
