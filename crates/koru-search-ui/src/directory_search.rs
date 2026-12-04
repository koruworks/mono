// SPDX-License-Identifier: MPL-2.0

//! Explicit workspace-host opt-in. Native pages, navigation history and entity
//! pickers never contain these rows or issue these requests.
use super::*;
use directory_rows::{ResultRow, ResultRows};
use koru_api_client::directory_roots::{
    DirectoryEntryKind, DirectoryIndexPhase, DirectorySearchPage, DirectoryTarget,
};

mod accessibility;
mod draw;
mod reader;
pub use accessibility::{DirectoryAction, DirectorySemanticRow, DirectorySemantics};
use reader::{Read, Reader};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectorySelection {
    pub workspace: WorkspaceId,
    pub target: DirectoryTarget,
    pub kind: DirectoryEntryKind,
    /// What was searched for, so the file opens at it as a document's hit
    /// does. `None` when the query is blank.
    pub match_text: Option<String>,
}

#[derive(Default)]
pub(super) struct DirectoryResults {
    pub enabled: bool,
    pub root: Option<std::path::PathBuf>,
    reader: Option<Reader>,
    sequence: u64,
    request: Option<Read>,
    pub page: Option<DirectorySearchPage>,
    pub pending: bool,
    pub replacing: bool,
    pub filtered: bool,
    pub error: Option<String>,
    pub host_warning: Option<String>,
    unsupported: bool,
    poll: Option<Instant>,
    pub revision: u64,
    pub refresh_focused: bool,
    pub refresh_rect: Option<Rect>,
    selection: Option<DirectorySelection>,
    pub instance: u64,
    pub refresh_id: u64,
    pub ids: Vec<u64>,
}

impl DirectoryResults {
    pub(super) fn new(root: Option<std::path::PathBuf>) -> Self {
        Self {
            root,
            instance: accessibility::next_id(),
            refresh_id: accessibility::next_id(),
            ..Default::default()
        }
    }
}

impl SearchSurface {
    pub(super) fn renew_directory_semantics(&mut self) {
        self.directory.instance = accessibility::next_id();
        self.directory.refresh_id = accessibility::next_id();
        for id in &mut self.directory.ids {
            *id = accessibility::next_id();
        }
        self.directory.revision = self.directory.revision.wrapping_add(1);
    }
    pub fn set_directory_warning(&mut self, warning: Option<String>) {
        if self.directory.host_warning != warning {
            self.directory.revision = self.directory.revision.wrapping_add(1);
        }
        self.directory.host_warning = warning;
    }
    pub fn take_directory_target(&mut self) -> Option<DirectorySelection> {
        self.directory.selection.take()
    }
    /// Only the desktop workspace host enables local results. In global scope
    /// the worker is never queried and all previously local rows are hidden.
    pub fn enable_directory_results(&mut self) {
        if self.directory.enabled {
            return;
        }
        self.directory.enabled = true;
        if !cfg!(any(test, feature = "no-reader")) {
            match Reader::start(self.directory.root.clone()) {
                Ok(reader) => self.directory.reader = Some(reader),
                Err(error) => self.directory.error = Some(error.to_string()),
            }
        }
        self.refresh_directory_results();
    }

    pub(super) fn directory_shown(&self) -> bool {
        self.directory.enabled && !self.query.is_empty() && self.workspace_scope().is_some()
    }

    pub(super) fn result_rows(&self) -> ResultRows {
        ResultRows {
            native: self.page.hits.len(),
            directory: self.directory_shown().then(|| {
                if self.directory.filtered {
                    0
                } else {
                    self.directory
                        .page
                        .as_ref()
                        .map_or(0, |page| page.hits.len())
                }
            }),
        }
    }

    pub(super) fn selected_directory(&self) -> Option<DirectoryTarget> {
        let ResultRow::Directory(index) = self.result_rows().row(self.list.selected)? else {
            return None;
        };
        self.directory
            .page
            .as_ref()?
            .hits
            .get(index)
            .map(|hit| hit.target.clone())
    }

    pub(super) fn restore_directory_selection(&mut self, target: Option<DirectoryTarget>) {
        if let Some(target) = target
            && let Some(index) = self
                .directory
                .page
                .as_ref()
                .and_then(|page| page.hits.iter().position(|hit| hit.target == target))
            && self.directory_shown()
            && !self.directory.filtered
        {
            self.list.selected = self.page.hits.len() + 1 + index;
        }
    }

    pub(super) fn refresh_directory_results(&mut self) {
        self.directory.selection = None;
        self.directory.refresh_rect = None;
        self.directory.refresh_focused = false;
        self.directory.sequence = self.directory.sequence.wrapping_add(1);
        self.directory.request = None;
        self.directory.pending = false;
        self.directory.replacing = false;
        self.directory.poll = None;
        self.directory.revision = self.directory.revision.wrapping_add(1);
        if !self.directory_shown() {
            self.directory.page = None;
            return;
        }
        let query = self.search_query(0);
        // Native tag grammar starts a filter only at a word boundary.
        let tags = query
            .text
            .split_whitespace()
            .any(|word| word.starts_with('#'));
        self.directory.filtered = self.filters.active()
            || self.lifecycle != LifecycleFilter::Live
            || self.archived_only
            || !query.attributes.is_empty()
            || tags;
        if self.directory.filtered {
            self.directory.page = None;
            return;
        }
        self.request_directory_page(0, false);
    }

    fn request_directory_page(&mut self, offset: u32, refresh: bool) {
        let Some((_, workspace)) = self.workspace_scope() else {
            return;
        };
        if !self.directory_shown()
            || self.directory.filtered
            || self.directory.pending
            || (self.directory.unsupported && !refresh)
        {
            return;
        }
        self.directory.sequence = self.directory.sequence.wrapping_add(1);
        let request = Read {
            sequence: self.directory.sequence,
            workspace,
            query: self.query.value(),
            offset,
            refresh,
        };
        let sent = self
            .directory
            .reader
            .as_ref()
            .is_some_and(|reader| reader.request(request.clone()));
        self.directory.pending = sent;
        self.directory.replacing = sent && offset == 0;
        self.directory.request = Some(request);
        if sent {
            self.directory.error = None;
        } else if self.directory.reader.is_some() {
            self.directory.page = None;
            self.directory.poll = None;
            self.directory.error = Some(
                koru_i18n::t(koru_i18n::current(), koru_i18n::Key::DirectoryUnavailable).into(),
            );
        }
        self.directory.revision = self.directory.revision.wrapping_add(1);
    }

    pub(super) fn load_more_directories(&mut self) {
        if let Some(offset) = self
            .directory
            .page
            .as_ref()
            .and_then(|page| page.next_offset)
        {
            self.request_directory_page(offset, false);
        }
    }

    pub fn refresh_directory_index(&mut self) -> bool {
        if !self.directory_shown() || self.directory.filtered || self.directory.pending {
            return false;
        }
        self.directory.unsupported = false;
        self.request_directory_page(0, true);
        true
    }

    pub(super) fn maintain_directory_results(&mut self, now: Instant) -> bool {
        let (replies, disconnected) = self
            .directory
            .reader
            .as_ref()
            .map_or_else(|| (Vec::new(), false), Reader::drain);
        let mut changed = false;
        for answer in replies {
            if self.directory.request.as_ref() != Some(&answer.request) || !self.directory_shown() {
                continue;
            }
            let selected = self.selected_directory();
            self.directory.pending = false;
            self.directory.replacing = false;
            self.directory.poll = None;
            match answer.result {
                Ok(mut page) => {
                    let identities: HashMap<_, _> = self
                        .directory
                        .page
                        .as_ref()
                        .into_iter()
                        .flat_map(|page| page.hits.iter())
                        .zip(self.directory.ids.iter().copied())
                        .map(|(hit, id)| (hit.target.clone(), id))
                        .collect();
                    if answer.request.refresh {
                        self.directory.host_warning = None;
                    }
                    if answer.request.offset > 0 {
                        if let Some(previous) = self.directory.page.take() {
                            let mut hits = previous.hits;
                            for hit in page.hits {
                                if !hits.iter().any(|old| old.target == hit.target) {
                                    hits.push(hit);
                                }
                            }
                            page.hits = hits;
                        }
                    }
                    self.directory.poll = page
                        .roots
                        .iter()
                        .any(|root| root.phase == DirectoryIndexPhase::Indexing)
                        .then(|| now + Duration::from_millis(500));
                    self.directory.ids = page
                        .hits
                        .iter()
                        .map(|hit| {
                            identities
                                .get(&hit.target)
                                .copied()
                                .unwrap_or_else(accessibility::next_id)
                        })
                        .collect();
                    self.directory.page = Some(page);
                    self.directory.error = None;
                }
                Err(error) => {
                    self.directory.unsupported = error.unsupported;
                    self.directory.error = Some(error.message);
                    self.directory.page = None;
                }
            }
            self.restore_directory_selection(selected);
            if !self.result_rows().actionable(self.list.selected) {
                self.list.selected = self.result_rows().first().unwrap_or(0);
            }
            self.directory.revision = self.directory.revision.wrapping_add(1);
            changed = true;
        }
        if disconnected && self.directory.pending {
            self.directory.pending = false;
            self.directory.replacing = false;
            self.directory.page = None;
            self.directory.poll = None;
            self.directory.error = Some(
                koru_i18n::t(koru_i18n::current(), koru_i18n::Key::DirectoryUnavailable).into(),
            );
            self.directory.revision = self.directory.revision.wrapping_add(1);
            changed = true;
        }
        if self.directory.poll.is_some_and(|deadline| now >= deadline) && !self.directory.pending {
            self.directory.poll = None;
            self.request_directory_page(0, false);
        }
        changed
    }

    pub(super) fn directory_deadline(&self) -> Option<Instant> {
        if !self.directory_shown() {
            return None;
        }
        if self.directory.pending {
            Some(Instant::now() + READ_POLL)
        } else {
            self.directory.poll
        }
    }

    pub(super) fn open_directory_result(&mut self, index: usize, disposition: Disposition) {
        if disposition == Disposition::NewWindow
            || self.directory.replacing
            || self.directory.filtered
        {
            return;
        }
        let Some((_, workspace)) = self.workspace_scope() else {
            return;
        };
        let Some(hit) = self
            .directory
            .page
            .as_ref()
            .and_then(|page| page.hits.get(index))
        else {
            return;
        };
        if self.directory.page.as_ref().is_some_and(|page| {
            page.roots.iter().any(|root| {
                root.root == hit.target.root && root.phase == DirectoryIndexPhase::Unavailable
            })
        }) {
            return;
        }
        let query = self.query.value();
        let query = query.trim();
        self.directory.selection = Some(DirectorySelection {
            workspace,
            target: hit.target.clone(),
            kind: hit.kind,
            match_text: (!query.is_empty()).then(|| query.to_owned()),
        });
    }
}

#[cfg(test)]
mod tests;
