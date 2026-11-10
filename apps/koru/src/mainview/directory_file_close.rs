// SPDX-License-Identifier: MPL-2.0

//! One Save/Discard/Cancel flow, shared by tab, bulk, window and replacement
//! paths. Consent never rewrites a buffer's baseline or drops content early.

mod state;
use super::*;
use koru_api_client::directory_roots::DirectoryRootId;
use koru_workspace_host::RuntimeTransition;
use state::{Guard, Next, Snapshot};

#[derive(Clone, PartialEq, Eq)]
enum Intent {
    Tabs { ids: Vec<u64>, requested: bool },
    Window,
    Reload { tab: u64, revision: u64 },
    Replacement(RuntimeTransition),
    RemoveRoot(DirectoryRootId),
}

struct Flow {
    instance: u64,
    intent: Intent,
    guard: Guard,
    choice: Option<koru_ui::Choice>,
    shown: Option<(Next, String, u64)>,
    geometry: Option<(Rect, Vec<Rect>)>,
}

#[derive(Default)]
pub(super) struct DirectoryFileClose {
    flow: Option<Flow>,
    next_instance: u64,
    replaying: bool,
    window_approval: Option<Guard>,
    replacement_approval: Option<(RuntimeTransition, Guard)>,
    root_approval: Option<(DirectoryRootId, Guard)>,
}

fn label(key: koru_i18n::Key) -> &'static str {
    koru_i18n::t(crate::format::lang(), key)
}

impl MainView {
    fn file_snapshots(&self) -> Vec<Snapshot> {
        self.panes
            .iter_groups()
            .flat_map(|(_, group)| group.tabs().iter())
            .filter_map(|tab| {
                let file = tab.notepad_view()?;
                Some(Snapshot {
                    tab: tab.id,
                    revision: file.revision().unwrap_or(0),
                    dirty: file.is_dirty(),
                    saving: file.is_saving(),
                })
            })
            .collect()
    }

    fn focus_file_tab(&mut self, id: u64) {
        let found = self.panes.iter_groups().find_map(|(path, group)| {
            group
                .tabs()
                .iter()
                .position(|tab| tab.id == id)
                .map(|index| (path.clone(), index))
        });
        if let Some((path, index)) = found {
            self.panes.set_focus(path);
            self.select(index);
        }
    }

    pub(super) fn directory_modal_open(&self) -> bool {
        self.directory_file_close.flow.is_some() || self.directory_ui.modal()
    }

    pub(super) fn file_close_tabs_veto(
        &mut self,
        targets: impl Fn(usize) -> bool,
        requested: bool,
    ) -> bool {
        if self.directory_file_close.replaying {
            return false;
        }
        let ids: Vec<_> = self
            .tabs()
            .iter()
            .enumerate()
            .filter(|(i, tab)| targets(*i) && !tab.is_pinned())
            .map(|(_, tab)| tab.id)
            .collect();
        self.start_file_close(
            Intent::Tabs {
                ids: ids.clone(),
                requested,
            },
            ids,
        )
    }

    pub(super) fn file_window_close_veto(&mut self) -> bool {
        let snapshots = self.file_snapshots();
        if self
            .directory_file_close
            .window_approval
            .as_ref()
            .is_some_and(|guard| guard.covers(&snapshots))
        {
            return false;
        }
        self.start_file_close(Intent::Window, snapshots.iter().map(|s| s.tab).collect())
    }

    pub(super) fn file_runtime_transition_veto(&mut self, target: RuntimeTransition) -> bool {
        let snapshots = self.file_snapshots();
        if self
            .directory_file_close
            .replacement_approval
            .as_ref()
            .is_some_and(|(approved, guard)| *approved == target && guard.covers(&snapshots))
        {
            return false;
        }
        self.directory_file_close.replacement_approval = None;
        self.start_file_close(
            Intent::Replacement(target),
            snapshots.iter().map(|s| s.tab).collect(),
        )
    }

    pub(super) fn cancel_file_runtime_transition(&mut self) {
        self.directory_file_close.replacement_approval = None;
        if self
            .directory_file_close
            .flow
            .as_ref()
            .is_some_and(|flow| matches!(flow.intent, Intent::Replacement(_)))
        {
            self.directory_file_close.flow = None;
        }
    }

    /// Root-removal callers must get a false veto before removing the binding.
    /// A completed prompt records revision-scoped consent; it never removes it.
    pub(super) fn file_root_removal_veto(&mut self, root: DirectoryRootId) -> bool {
        let ids: Vec<_> = self
            .panes
            .iter_groups()
            .flat_map(|(_, group)| group.tabs().iter())
            .filter(|tab| {
                tab.notepad_view()
                    .is_some_and(|view| view.target().root == root)
            })
            .map(|tab| tab.id)
            .collect();
        let snapshots: Vec<_> = self
            .file_snapshots()
            .into_iter()
            .filter(|s| ids.contains(&s.tab))
            .collect();
        if self
            .directory_file_close
            .root_approval
            .as_ref()
            .is_some_and(|(approved, guard)| *approved == root && guard.covers(&snapshots))
        {
            return false;
        }
        self.start_file_close(Intent::RemoveRoot(root), ids)
    }

    fn start_file_close(&mut self, intent: Intent, ids: Vec<u64>) -> bool {
        if self
            .directory_file_close
            .flow
            .as_ref()
            .is_some_and(|flow| flow.intent == intent)
        {
            return true;
        }
        let guard = Guard::new(ids);
        if guard.next(&self.file_snapshots()) == Next::Ready {
            return false;
        }
        self.directory_file_close.next_instance += 1;
        self.directory_file_close.flow = Some(Flow {
            instance: self.directory_file_close.next_instance,
            intent,
            guard,
            choice: None,
            shown: None,
            geometry: None,
        });
        self.maintain_directory_file_close();
        true
    }

    pub(super) fn confirm_directory_reload(&mut self, tab: u64) {
        let Some(file) = self.file_view_mut(tab) else {
            return;
        };
        let revision = file.revision().unwrap_or(0);
        let body = label(koru_i18n::Key::DirectoryReloadBody).replace("{file}", file.name());
        let choice = koru_ui::Choice::new(label(koru_i18n::Key::DirectoryReload), body)
            .answer(label(koru_i18n::Key::DirectoryReload))
            .answer(label(koru_i18n::Key::DirectoryCancel))
            .defaulting_to(1);
        self.directory_file_close.next_instance += 1;
        self.directory_file_close.flow = Some(Flow {
            instance: self.directory_file_close.next_instance,
            intent: Intent::Reload { tab, revision },
            guard: Guard::new(vec![tab]),
            choice: Some(choice),
            shown: None,
            geometry: None,
        });
        self.focus_file_tab(tab);
    }

    pub(super) fn maintain_directory_file_close(&mut self) -> bool {
        let Some(mut flow) = self.directory_file_close.flow.take() else {
            return false;
        };
        if matches!(flow.intent, Intent::Reload { .. }) {
            self.directory_file_close.flow = Some(flow);
            return false;
        }
        let next = flow.guard.next(&self.file_snapshots());
        if next == Next::Ready {
            self.finish_file_close(flow);
            return true;
        }
        let tab = match next {
            Next::Prompt(id) | Next::Wait(id) => id,
            Next::Ready => unreachable!(),
        };
        let Some(file) = self.file_view_mut(tab) else {
            self.directory_file_close.flow = Some(flow);
            return false;
        };
        let body = if matches!(next, Next::Wait(_)) {
            label(koru_i18n::Key::DirectorySavingBody).to_owned()
        } else {
            let mut body =
                label(koru_i18n::Key::DirectoryUnsavedBody).replace("{file}", file.name());
            if let Some(notice) = file.notice() {
                body.push_str("\n\n");
                body.push_str(notice);
            }
            body
        };
        let revision = file.revision().unwrap_or(0);
        let changed = flow.shown.as_ref() != Some(&(next, body.clone(), revision));
        if changed {
            let choice = if matches!(next, Next::Wait(_)) {
                koru_ui::Choice::new(label(koru_i18n::Key::DirectorySaving), &body)
                    .answer(label(koru_i18n::Key::DirectoryCancel))
                    .defaulting_to(0)
            } else {
                koru_ui::Choice::new(label(koru_i18n::Key::DirectoryUnsavedTitle), &body)
                    .answer(label(koru_i18n::Key::DirectorySave))
                    .answer(label(koru_i18n::Key::DirectoryDiscard))
                    .answer(label(koru_i18n::Key::DirectoryCancel))
                    .defaulting_to(0)
            };
            flow.choice = Some(choice);
            flow.shown = Some((next, body, revision));
            flow.geometry = None;
            self.focus_file_tab(tab);
        }
        self.directory_file_close.flow = Some(flow);
        changed
    }

    fn finish_file_close(&mut self, flow: Flow) {
        match flow.intent {
            Intent::Window => {
                self.directory_file_close.window_approval = Some(flow.guard);
                self.ask_window(WindowRequest::Close);
            }
            Intent::Replacement(target) => {
                self.directory_file_close.replacement_approval = Some((target, flow.guard));
                self.ask_pane(PaneRequest::ResumeRuntimeTransition(target));
            }
            Intent::RemoveRoot(root) => {
                self.directory_file_close.root_approval = Some((root, flow.guard))
            }
            Intent::Tabs { ids, requested } => {
                self.directory_file_close.replaying = true;
                // If this is the window's final tab, close_requested asks the
                // host to close later. That later veto sees this exact consent.
                self.directory_file_close.window_approval = Some(flow.guard);
                for id in ids {
                    let found = self.panes.iter_groups().find_map(|(path, group)| {
                        group
                            .tabs()
                            .iter()
                            .position(|tab| tab.id == id)
                            .map(|index| (path.clone(), index))
                    });
                    if let Some((path, index)) = found {
                        self.panes.set_focus(path);
                        if requested {
                            self.close_requested(index);
                        } else {
                            self.close(index);
                        }
                    }
                }
                self.directory_file_close.replaying = false;
            }
            Intent::Reload { .. } => {}
        }
    }

    fn file_close_answer(&mut self, outcome: koru_ui::ChoiceOutcome) {
        use koru_ui::ChoiceOutcome;
        let Some(mut flow) = self.directory_file_close.flow.take() else {
            return;
        };
        if outcome == ChoiceOutcome::Keep {
            self.directory_file_close.flow = Some(flow);
            return;
        }
        if let Intent::Reload { tab, revision } = flow.intent {
            if outcome == ChoiceOutcome::Chosen(0)
                && let Some(file) = self.file_view_mut(tab)
            {
                if file.revision().unwrap_or(0) == revision {
                    file.request_reload(true);
                } else {
                    self.confirm_directory_reload(tab);
                }
            }
            return;
        }
        if let Some((Next::Prompt(tab), _, shown_revision)) = &flow.shown {
            let tab = *tab;
            if matches!(outcome, ChoiceOutcome::Chosen(0 | 1))
                && self
                    .file_view_mut(tab)
                    .is_some_and(|file| file.revision().unwrap_or(0) != *shown_revision)
            {
                flow.shown = None;
                self.directory_file_close.flow = Some(flow);
                self.maintain_directory_file_close();
                return;
            }
            if outcome == ChoiceOutcome::Chosen(0) {
                if let Some(file) = self.file_view_mut(tab) {
                    file.request_save();
                    // A conflict/unavailable file offers Reload/Save a copy in
                    // its pane. Leave it there; a refused Save never closes it.
                    if !file.is_saving() {
                        if let Intent::Replacement(target) = flow.intent {
                            self.ask_pane(PaneRequest::CancelRuntimeTransition(target));
                        }
                        return;
                    }
                }
                flow.shown = None;
                self.directory_file_close.flow = Some(flow);
                self.maintain_directory_file_close();
                return;
            }
            if outcome == ChoiceOutcome::Chosen(1) {
                flow.guard.discard(tab, *shown_revision);
                flow.shown = None;
                self.directory_file_close.flow = Some(flow);
                self.maintain_directory_file_close();
                return;
            }
        }
        if let Intent::Replacement(target) = flow.intent {
            self.ask_pane(PaneRequest::CancelRuntimeTransition(target));
        }
    }

    pub(super) fn file_close_key(&mut self, key: &Key) -> bool {
        let outcome = self
            .directory_file_close
            .flow
            .as_mut()
            .and_then(|flow| flow.choice.as_mut())
            .map(|choice| choice.key(key));
        if let Some(outcome) = outcome {
            self.file_close_answer(outcome);
        }
        true
    }
    pub(super) fn file_close_press(&mut self, x: f32, y: f32) -> bool {
        let outcome = self
            .directory_file_close
            .flow
            .as_mut()
            .and_then(|flow| flow.choice.as_mut())
            .map(|choice| choice.mouse_down(&mut self.engine, self.viewport, x, y));
        if let Some(outcome) = outcome {
            self.file_close_answer(outcome);
        }
        true
    }
    pub(super) fn file_close_move(&mut self, x: f32, y: f32) -> bool {
        self.directory_file_close
            .flow
            .as_mut()
            .and_then(|flow| flow.choice.as_mut())
            .is_some_and(|choice| choice.mouse_move(&mut self.engine, self.viewport, x, y))
    }
    pub(super) fn draw_file_close(&mut self, scene: &mut Scene, root: Affine) {
        if let Some(flow) = &mut self.directory_file_close.flow
            && let Some(choice) = &flow.choice
        {
            flow.geometry = Some((
                choice.panel(&mut self.engine, self.viewport),
                choice.answer_bounds(&mut self.engine, self.viewport),
            ));
            choice.draw(scene, root, &mut self.engine, self.viewport);
        }
    }
}

mod accessibility;

#[cfg(test)]
mod tests;
