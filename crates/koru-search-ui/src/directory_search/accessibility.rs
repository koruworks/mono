// SPDX-License-Identifier: MPL-2.0

use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
pub(super) fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

pub struct DirectorySemanticRow {
    pub id: u64,
    pub label: String,
    pub bounds: Rect,
    pub enabled: bool,
    pub selected: bool,
}
pub struct DirectorySemantics {
    pub id: u64,
    pub revision: u64,
    pub title: String,
    pub status: String,
    pub rows: Vec<DirectorySemanticRow>,
    pub refresh: DirectorySemanticRow,
    pub focus: Option<u64>,
}
#[derive(Clone, Copy)]
pub enum DirectoryAction {
    Focus,
    Open,
    ScrollIntoView,
}

impl SearchSurface {
    /// Geometry comes from the same row/card and button recipes as paint.
    /// Hosts translate only the overlay origin and native semantic vocabulary.
    pub fn directory_semantics(&self) -> Option<DirectorySemantics> {
        if !self.directory_shown() || self.menu != SearchMenu::None {
            return None;
        }
        let enabled =
            !self.directory.replacing && !self.replacing_results() && !self.directory.filtered;
        let viewport = self.results_rect();
        let first_y = self.directory_row_bounds(self.page.hits.len() + 1).y;
        let start = ((viewport.y - first_y) / self.list.row_height)
            .floor()
            .max(0.) as usize;
        let end = ((viewport.y + viewport.h - first_y) / self.list.row_height)
            .ceil()
            .max(0.) as usize;
        let rows = self
            .directory
            .page
            .as_ref()
            .into_iter()
            .flat_map(|page| page.hits.iter())
            .zip(self.directory.ids.iter().copied())
            .enumerate()
            .skip(start)
            .take(end.saturating_sub(start))
            .map(|(index, (hit, id))| DirectorySemanticRow {
                id,
                label: format!(
                    "{} · {} · {} · {}",
                    hit.name, hit.root_label, hit.path_label, hit.snippet
                ),
                bounds: self.directory_row_bounds(self.page.hits.len() + 1 + index),
                enabled: enabled
                    && !self.directory.page.as_ref().is_some_and(|page| {
                        page.roots.iter().any(|root| {
                            root.root == hit.target.root
                                && root.phase == DirectoryIndexPhase::Unavailable
                        })
                    }),
                selected: self.list.selected == self.page.hits.len() + 1 + index,
            })
            .collect::<Vec<_>>();
        let focus = if self.directory.refresh_focused {
            Some(self.directory.refresh_id)
        } else {
            rows.iter().find(|row| row.selected).map(|row| row.id)
        };
        Some(DirectorySemantics {
            id: self.directory.instance,
            revision: self.directory.revision,
            title: koru_i18n::t(koru_i18n::current(), koru_i18n::Key::DirectorySearchTitle).into(),
            status: self.directory_status(),
            rows,
            refresh: DirectorySemanticRow {
                id: self.directory.refresh_id,
                label: koru_i18n::t(koru_i18n::current(), koru_i18n::Key::DirectorySearchRefresh)
                    .into(),
                bounds: self
                    .directory_refresh_bounds()
                    .unwrap_or_else(|| self.directory_row_bounds(self.page.hits.len())),
                enabled: !self.directory.filtered && !self.directory.pending,
                selected: self.directory.refresh_focused,
            },
            focus,
        })
    }

    pub fn directory_accessibility_action(&mut self, id: u64, action: DirectoryAction) -> bool {
        if !self.directory_shown() || self.menu != SearchMenu::None {
            return false;
        }
        if id == self.directory.refresh_id {
            if self.directory.filtered || self.directory.pending {
                return false;
            }
            if matches!(action, DirectoryAction::Open) {
                return self.refresh_directory_index();
            }
            self.directory.refresh_focused = true;
            self.list.selected = self.page.hits.len();
            self.list
                .ensure_visible(self.result_rows().len(), self.results_height());
            return true;
        }
        let Some(index) = self
            .directory
            .ids
            .iter()
            .position(|candidate| *candidate == id)
        else {
            return false;
        };
        if self.directory.replacing || self.replacing_results() || self.directory.filtered {
            return false;
        }
        let Some(page) = self.directory.page.as_ref() else {
            return false;
        };
        let Some(hit) = page.hits.get(index) else {
            return false;
        };
        if page.roots.iter().any(|root| {
            root.root == hit.target.root && root.phase == DirectoryIndexPhase::Unavailable
        }) {
            return false;
        }
        self.directory.refresh_focused = false;
        self.selected_create = None;
        self.list.selected = self.page.hits.len() + 1 + index;
        self.list
            .ensure_visible(self.result_rows().len(), self.results_height());
        if matches!(action, DirectoryAction::Open) {
            self.open_directory_result(index, Disposition::CurrentWindow);
        }
        true
    }
}
