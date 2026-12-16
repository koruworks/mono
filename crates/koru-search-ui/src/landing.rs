// SPDX-License-Identifier: MPL-2.0

//! The page before anything is typed: pins, recent documents, recent searches.

use crate::*;

/// Same split tabs and Welcome use: a leading emoji is the icon, not extra text.
pub(crate) fn pin_parts(title: &str) -> (Option<&str>, &str) {
    match split_leading_emoji(title) {
        (Some(emoji), rest) => (Some(emoji), rest),
        (None, _) => (None, title),
    }
}

impl SearchSurface {
    pub(crate) fn shows_recent_queries(&self) -> bool {
        matches!(self.scope, SearchScope::Global)
    }

    pub(crate) fn landing_opened_count(&self) -> usize {
        self.page.hits.len().min(LANDING_OPENED_LIMIT)
    }

    pub fn set_pinned(&mut self, rows: &[(String, DocumentId, WorkspaceId, bool)]) {
        self.pinned = rows.to_vec();
        if let Some(Stop::Pin(at)) = self.selected
            && at >= rows.len()
        {
            self.selected = rows.len().checked_sub(1).map(Stop::Pin);
        }
    }

    pub(crate) fn recent_query_count(&self) -> usize {
        if self.query.is_empty() && self.shows_recent_queries() {
            self.recent_queries.len().min(RECENT_QUERY_LIMIT)
        } else {
            0
        }
    }

    pub(crate) fn activate_recent_query(&mut self, index: usize) -> bool {
        let Some(text) = self
            .recent_queries
            .get(index)
            .map(|recent| recent.text.clone())
        else {
            return false;
        };
        self.set_query_text(&text);
        self.reset_selection();
        self.refresh();
        true
    }

    pub(crate) fn activate_pin(&mut self, index: usize, disposition: Disposition) {
        let Some((_, document, workspace, _)) = self.pinned.get(index) else {
            return;
        };
        let document = *document;
        let workspace = *workspace;
        let profile = self.catalog.owner_of(workspace).or(match &self.scope {
            SearchScope::Global => self.selected_profile,
            SearchScope::Workspace { profile, .. } => Some(*profile),
        });
        let Some(profile) = profile else {
            return;
        };
        self.target = Some(Target::Store {
            profile,
            workspace,
            document: Some(document),
            node: None,
            trashed: false,
            match_text: None,
            disposition,
        });
    }
}
