// SPDX-License-Identifier: MPL-2.0

//! Which result is selected, how that survives a reopen, and opening it.

use crate::*;

impl SearchSurface {
    pub(crate) fn selection_context(&self) -> state::SearchSelectionContext {
        let scope = match &self.scope {
            SearchScope::Global => "global".to_owned(),
            SearchScope::Workspace {
                profile, workspace, ..
            } => format!(
                "workspace/{}/{}",
                profile.to_storage(),
                workspace.to_storage()
            ),
        };
        // **The resolved set, not the two things it was asked for.** A profile
        // exclusion and the workspace exclusions it expands to are the same
        // filter, so comparing on the expansion is what makes "is this the same
        // search I had a selection in" answer correctly either way.
        let mut excluded_workspaces: Vec<String> = self
            .excluded_workspace_ids()
            .iter()
            .map(|id| id.to_storage())
            .collect();
        excluded_workspaces.sort();
        state::SearchSelectionContext {
            scope,
            profile: self.selected_profile.map(|profile| profile.to_storage()),
            query: self.query.value(),
            sort: self.sort,
            lifecycle: self.lifecycle,
            archived_only: self.archived_only,
            include_ai: self.include_ai,
            excluded_workspaces,
        }
    }

    pub(crate) fn selection_snapshot(&self) -> Option<state::SearchSessionSelection> {
        if self.selected_recent_query.is_some() {
            return None;
        }
        let hit = self.page.hits.get(self.list.selected)?;
        Some(state::SearchSessionSelection {
            context: self.selection_context(),
            hit_key: hit_key(hit),
            index: self.list.selected,
        })
    }

    pub(crate) fn remember_current_selection(&self) {
        remember_session_selection(self.selection_snapshot());
    }

    pub(crate) fn clear_selection_memory(&mut self) {
        self.selection_restore = None;
        remember_session_selection(None);
    }

    pub(crate) fn ensure_current_selection_visible(&mut self) {
        if self.query.is_empty() {
            let opened = self.landing_opened_count();
            if let Some(_recent) = self.selected_recent_query {
                self.ensure_landing_selection_visible();
            } else if opened > 0 {
                self.list.selected = self.list.selected.min(opened - 1);
                self.ensure_landing_selection_visible();
            } else {
                self.list.selected = 0;
                self.clamp_scroll();
            }
        } else {
            self.list.selected = self
                .list
                .selected
                .min(self.page.hits.len().saturating_sub(1));
            self.list
                .ensure_visible(self.page.hits.len(), self.results_height());
        }
    }

    pub(crate) fn prepare_selection_restore(&mut self) {
        self.selection_restore = self.selection_snapshot();
    }

    /// Restore against the newly returned page, never against retained stale
    /// rows. Returns true when the saved position lies on a later page.
    pub(crate) fn apply_selection_restore(&mut self) -> bool {
        let Some(selection) = self.selection_restore.take() else {
            return false;
        };
        if selection.context != self.selection_context() {
            return false;
        }
        if let Some(index) = self
            .page
            .hits
            .iter()
            .position(|hit| hit_key(hit) == selection.hit_key)
        {
            self.list.selected = index;
        } else if selection.index >= self.page.hits.len()
            && (self.next_cursor.is_some() || self.page.next_offset.is_some())
        {
            self.selection_restore = Some(selection);
            return true;
        } else {
            self.list.selected = selection.index.min(self.page.hits.len().saturating_sub(1));
        }
        self.ensure_current_selection_visible();
        self.remember_current_selection();
        false
    }

    pub(crate) fn move_selection(&mut self, delta: isize) -> bool {
        if self.query.is_empty() {
            return self.move_landing_selection(delta);
        }
        // The CREATE rows are above the hits and the arrows walk both as one
        // column: Up from the first hit lands on the last CREATE row, Down
        // from the last CREATE row on the first hit.
        if self.create_shown() {
            let last = self.create_rows.len() - 1;
            match self.selected_create {
                Some(row) if delta > 0 => {
                    if row < last {
                        self.selected_create = Some(row + 1);
                    } else if !self.page.hits.is_empty() {
                        self.selected_create = None;
                        self.list.selected = 0;
                    }
                    return true;
                }
                Some(row) => {
                    self.selected_create = Some(row.saturating_sub(1));
                    return true;
                }
                None if delta < 0 && self.list.selected == 0 => {
                    self.selected_create = Some(last);
                    return true;
                }
                None if delta > 0 && self.page.hits.is_empty() => {
                    self.selected_create = Some(0);
                    return true;
                }
                None => {}
            }
        }
        let changed = self
            .list
            .step(delta, self.page.hits.len(), self.results_height());
        if delta > 0 && self.list.selected.saturating_add(5) >= self.page.hits.len() {
            self.load_more();
        }
        if changed {
            self.remember_current_selection();
        }
        changed
    }

    pub(crate) fn request_open(&mut self, disposition: Disposition) {
        self.open_selected(disposition, false);
    }

    /// Open the selected result. `in_document` asks for a task's **source
    /// document at its line** rather than its page in Tasks — the result
    /// menu's *Open in document*. It changes nothing for any other result.
    pub(crate) fn open_selected(&mut self, disposition: Disposition, in_document: bool) {
        // Rows retained during a replacement read belong to the last complete
        // query. They remain visible to avoid a blank-frame flicker but cannot
        // be activated as though they matched the new input.
        if self.replacing_results() {
            return;
        }
        if self.create_shown() {
            // The row the keyboard is on; with nothing found, `↵` on the typed
            // text means the first thing it could become.
            let row = match self.selected_create {
                Some(row) => Some(row),
                None if self.page.hits.is_empty() => Some(0),
                None => None,
            };
            if let Some(row) = row {
                self.create = Some(Create {
                    row,
                    query: self.query.raw_text().trim().to_owned(),
                    disposition,
                });
                return;
            }
        }
        if self.query.is_empty()
            && let Some(index) = self.selected_pin
        {
            self.activate_pin(index, disposition);
            return;
        }
        if self.query.is_empty()
            && let Some(index) = self.selected_recent_query
        {
            self.activate_recent_query(index);
            return;
        }
        let Some(hit) = self.page.hits.get(self.list.selected) else {
            return;
        };
        if let Some(&(chat, message, block, profile)) = self.ai_targets.get(&hit_key(hit)) {
            self.target = Some(Target::Chat {
                chat,
                message,
                block,
                profile,
                disposition,
            });
            return;
        }
        let match_text = hit
            .spans
            .first()
            .and_then(|span| hit.snippet.get(span.start..span.end))
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        let Some(workspace) = WorkspaceId::parse(&hit.workspace) else {
            crate::search_debug!(
                "[Koru][search-open][pid={}] selection rejected: invalid workspace id",
                std::process::id()
            );
            return;
        };
        // **The profile comes from the workspace, not from the hit.** The
        // store's search carries no profile, and a host still opens a workspace
        // *within* one — so the catalog answers what the index will not. A
        // workspace the catalog has not heard of refuses the navigation rather
        // than guessing, which is the same shape the invalid-id rejection has.
        let Some(profile) = self.catalog.owner_of(workspace) else {
            crate::search_debug!(
                "[Koru][search-open][pid={}] selection rejected: no profile owns workspace={}",
                std::process::id(),
                hit.workspace,
            );
            return;
        };
        let allowed_profile = match &self.scope {
            SearchScope::Global => self.selected_profile,
            SearchScope::Workspace { profile, .. } => Some(*profile),
        };
        if allowed_profile != Some(profile) {
            crate::search_debug!(
                "[Koru][search-open][pid={}] selection rejected: profile access mismatch selected={} owner={} workspace={}",
                std::process::id(),
                allowed_profile
                    .map(|id| id.to_storage())
                    .as_deref()
                    .unwrap_or("-"),
                profile.to_storage(),
                workspace.to_storage(),
            );
            return;
        }
        let document = hit.document.as_deref().and_then(DocumentId::parse);
        // **Whether it is binned, not where its bin is.** The store's model has
        // no trash *root node*: trash is a flag on the manifest entry, so it is
        // a property of the document, and what a host keys its bin rows by is
        // the host's business. Carrying the flag rather than a derived id is
        // what let the last `NodeId` leave this crate — but the *decision* it
        // drives is unchanged and still load-bearing: without it a binned hit
        // takes the live branch and opens a document that is in the bin as
        // though it were not, because a binned node still resolves.
        let trashed = hit.lifecycle == Lifecycle::Trashed;
        crate::search_debug!(
            "[Koru][search-open][pid={}] selection accepted: profile={} workspace={} document={} node={} trashed={trashed} disposition={disposition:?}",
            std::process::id(),
            profile.to_storage(),
            workspace.to_storage(),
            document.map(|id| id.to_storage()).as_deref().unwrap_or("-"),
            hit.node.as_deref().unwrap_or("-"),
        );
        // **A list opens as its page in Tasks.** It is in no document, so
        // there is nothing to record as a document navigation.
        if let Some(list) = &hit.list {
            self.target = Some(Target::List {
                profile,
                workspace,
                list: list.id.clone(),
                disposition,
            });
            return;
        }
        if let Some(reader) = &self.reader {
            reader.record_navigation(
                self.request_seq,
                workspace,
                hit.document.clone(),
                hit.node.clone(),
                self.query.value(),
            );
        }
        // **A task opens in Tasks**, unless its document is in the bin — a
        // binned task is found under the trash filter and opens the bin, as
        // every binned result does — or the person asked for the document.
        if let (Some(task), Some(document), false, false) =
            (&hit.task, document, trashed, in_document)
        {
            self.target = Some(Target::Task {
                profile,
                workspace,
                document,
                node: task.node.clone(),
                match_text,
                disposition,
            });
            return;
        }
        self.target = Some(Target::Store {
            profile,
            workspace,
            // **Which document the node is in.** Under one `LoroDoc` per
            // document a host holds the *active* one, so a hit anywhere else
            // has to say where it lives or the node resolves to nothing and the
            // result opens nothing at all.
            document,
            // *Open in document* on a page that is itself a task lands on
            // that page's own line: the task's node, which a title hit does
            // not otherwise name.
            node: hit.node.clone().or_else(|| {
                hit.task
                    .as_ref()
                    .filter(|_| in_document)
                    .map(|t| t.node.clone())
            }),
            trashed,
            match_text,
            disposition,
        });
    }
}
