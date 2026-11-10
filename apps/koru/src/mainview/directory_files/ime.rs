// SPDX-License-Identifier: MPL-2.0
//! Native IME is opt-in and tied to the focused file-tab instance. Provisional
//! text stays in TextArea's composition overlay, outside save/dirty baselines.
use super::*;
use koru_window::input::ImeEvent;

impl MainView {
    pub(in crate::mainview) fn directory_ime_target(&self) -> Option<u64> {
        if self.blockers() != koru_workspace_host::routing::Blockers::None
            || self.support.is_some()
            || self.fab.is_some()
            || self.chrome_focus.is_some()
            || self.explore.has_focus()
            || (self.ai_visible() && self.ai_focused)
        {
            return None;
        }
        let tab = self.tabs().active_tab();
        tab.notepad_view()
            .filter(|view| view.editor_input_active())
            .map(|_| tab.id)
    }
    pub(in crate::mainview) fn directory_ime(&mut self, event: ImeEvent<'_>) -> bool {
        if matches!(event, ImeEvent::Disabled) {
            self.directory_files.ime_owner = None;
            let mut changed = false;
            for (_, group) in self.panes.iter_groups_mut() {
                for tab in group.tabs_mut().iter_mut() {
                    if let Some(view) = tab.notepad_view_mut()
                        && view.is_composing()
                    {
                        view.cancel_composition();
                        changed = true;
                    }
                }
            }
            return changed;
        }
        let Some(target) = self.directory_ime_target() else {
            return false;
        };
        match event {
            ImeEvent::Enabled => {
                self.directory_files.ime_owner = Some(target);
                false
            }
            ImeEvent::Preedit { text, .. } => {
                if self
                    .directory_files
                    .ime_owner
                    .is_some_and(|owner| owner != target)
                {
                    return false;
                }
                self.directory_files.ime_owner = Some(target);
                self.file_view_mut(target).is_some_and(|view| {
                    if text.is_empty() {
                        let changed = view.is_composing();
                        view.cancel_composition();
                        changed
                    } else {
                        view.ime_preedit(text)
                    }
                })
            }
            ImeEvent::Commit { text } => {
                if self.directory_files.ime_owner != Some(target) {
                    return false;
                }
                self.file_view_mut(target)
                    .is_some_and(|view| view.ime_commit(text))
            }
            ImeEvent::Disabled => unreachable!(),
        }
    }
    pub(in crate::mainview) fn directory_ime_cursor(&self) -> Option<Rect> {
        self.directory_ime_target()?;
        let mut rect = self.tabs().active_tab().notepad_view()?.ime_cursor_rect()?;
        let pane = self.focused_view_rect();
        rect.x += pane.x;
        rect.y += pane.y;
        Some(rect)
    }
}
