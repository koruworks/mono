// SPDX-License-Identifier: MPL-2.0

//! **Where the keyboard can be.** One ordered list of lines, the order they
//! are drawn in: the up and down arrows walk the lines, left and right walk a
//! line that holds more than one thing.

use crate::*;

/// Something the keyboard can be on and `↵` can act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    /// A pinned chip.
    Pin(usize),
    /// A result, or a document opened lately.
    Hit(usize),
    /// Something the typed words can become.
    Create(usize),
    /// A search made before.
    RecentQuery(usize),
}

impl SearchSurface {
    /// The stops, line by line from the top.
    pub(crate) fn lines(&self) -> Vec<Vec<Stop>> {
        let each = |count: usize, stop: fn(usize) -> Stop| (0..count).map(move |at| vec![stop(at)]);
        if !self.query.is_empty() {
            let create = if self.create_shown() {
                self.create_rows.len()
            } else {
                0
            };
            return each(self.page.hits.len(), Stop::Hit)
                .chain(each(create, Stop::Create))
                .collect();
        }
        let mut lines = Vec::new();
        if !self.pinned.is_empty() {
            lines.push((0..self.pinned.len()).map(Stop::Pin).collect());
        }
        lines.extend(each(self.landing_opened_count(), Stop::Hit));
        lines.extend(each(self.recent_query_count(), Stop::RecentQuery));
        lines
    }

    /// Where the keyboard is: where it was put, while that is still there, and
    /// otherwise on the first result, or on the first thing the words can
    /// become when nothing was found.
    pub(crate) fn current_stop(&self) -> Option<Stop> {
        let hits = self.visible_hit_count();
        let first = || {
            if hits > 0 {
                Some(Stop::Hit(0))
            } else {
                self.create_shown().then_some(Stop::Create(0))
            }
        };
        match self.selected {
            Some(Stop::Hit(_)) if hits == 0 => first(),
            Some(Stop::Hit(at)) => Some(Stop::Hit(at.min(hits - 1))),
            Some(Stop::Pin(at)) if self.query.is_empty() && at < self.pinned.len() => {
                Some(Stop::Pin(at))
            }
            Some(Stop::Create(at)) if self.create_shown() && at < self.create_rows.len() => {
                Some(Stop::Create(at))
            }
            Some(Stop::RecentQuery(at)) if at < self.recent_query_count() => {
                Some(Stop::RecentQuery(at))
            }
            _ => first(),
        }
    }

    /// The result the keyboard is on, if it is on one.
    pub(crate) fn selected_hit(&self) -> Option<usize> {
        match self.current_stop() {
            Some(Stop::Hit(at)) => Some(at),
            _ => None,
        }
    }

    /// Put the keyboard back at the top, over a list starting again.
    pub(crate) fn reset_selection(&mut self) {
        self.selected = None;
        self.scroll = 0.0;
    }

    /// Put the keyboard on `stop` and remember it for a reopen.
    pub(crate) fn select(&mut self, stop: Stop) {
        self.selected = Some(stop);
        if let Some(column) = self
            .lines()
            .iter()
            .filter(|line| line.len() > 1)
            .find_map(|line| line.iter().position(|candidate| *candidate == stop))
        {
            self.column = column;
        }
        self.remember_current_selection();
    }

    /// `delta` lines down, or up for a negative one; the ends hold.
    pub(crate) fn move_selection(&mut self, delta: isize) -> bool {
        let lines = self.lines();
        if lines.is_empty() || (self.query.is_empty() && self.replacing_results()) {
            return false;
        }
        let current = self.current_stop();
        let at = current.and_then(|stop| lines.iter().position(|line| line.contains(&stop)));
        let next = match at {
            Some(at) => at.saturating_add_signed(delta).min(lines.len() - 1),
            None if delta < 0 => lines.len() - 1,
            None => 0,
        };
        let line = &lines[next];
        if at == Some(next) {
            return false;
        }
        self.select(line[self.column.min(line.len() - 1)]);
        self.reveal_selected();
        if delta > 0
            && self
                .selected_hit()
                .is_some_and(|hit| hit.saturating_add(5) >= self.page.hits.len())
        {
            self.load_more();
        }
        true
    }

    /// `delta` along the line the keyboard is on; from a line of one thing, to
    /// the first line that holds several.
    pub(crate) fn move_along_line(&mut self, delta: isize) -> bool {
        if !self.query.is_empty() {
            return false;
        }
        let lines = self.lines();
        let current = self.current_stop();
        let along = |line: &&Vec<Stop>| matches!(line[0], Stop::Pin(_));
        let here = lines
            .iter()
            .filter(along)
            .find(|line| current.is_some_and(|stop| line.contains(&stop)));
        let Some(line) = here.or_else(|| lines.iter().find(along)) else {
            return false;
        };
        let at = current.and_then(|stop| line.iter().position(|candidate| *candidate == stop));
        let next = match at {
            Some(at) => at.saturating_add_signed(delta).min(line.len() - 1),
            None if delta < 0 => line.len() - 1,
            None => 0,
        };
        self.select(line[next]);
        self.column = next;
        self.reveal_selected();
        true
    }
}
