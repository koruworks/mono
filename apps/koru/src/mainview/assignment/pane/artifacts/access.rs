// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::mainview::accessibility::{Shell, instance_of};
use accesskit::{Action, Role};
use koru_workspace_host::{
    accessibility::{ControlPart, Occurrence, Revision, SemanticNode},
    routing::{Blockers, PromptKind},
};

const CHOICE: &str = "assignment-artifact";
const HALF: &str = "assignment-half";

impl List {
    fn id(&self, row: Option<Row>) -> u64 {
        let mut rev = Revision::new();
        rev.uuid(self.nonce);
        match row {
            None => {}
            Some(Row::Item(i)) => {
                rev.byte(1).uuid(self.items[i].id);
            }
            Some(Row::Thread) => {
                rev.byte(2);
            }
            Some(Row::More) => {
                rev.byte(3);
                if let Some(c) = self.next {
                    rev.uuid(c.id);
                }
            }
            Some(Row::Retry) => {
                rev.byte(4);
                if let Some(a) = &self.requested {
                    rev.uuid(a.id);
                }
            }
        }
        rev.finish()
    }
}

impl MainView {
    pub(crate) fn clear_artifact_half_focus(&mut self) {
        self.assignment_slot.gallery.split_focus = None;
    }

    pub(crate) fn artifact_half_key(
        &mut self,
        key: &winit::keyboard::Key,
        mods: winit::keyboard::ModifiersState,
    ) -> bool {
        use winit::keyboard::{Key as Input, NamedKey};
        let Some(id) = self.assignment_slot.gallery.split_focus.take() else {
            return false;
        };
        if !mods.is_empty() || self.ai_focused || self.blockers().is_blocking() {
            return false;
        }
        for s in self.assignment_halves() {
            let artifact = self.half_id(s, true) == id;
            if !artifact && self.half_id(s, false) != id {
                continue;
            }
            match key {
                Input::Named(NamedKey::Enter | NamedKey::Space) => {
                    return if artifact {
                        self.activate_artifact_half(s)
                    } else {
                        self.open_assignment_pane(ChatId::from_uuid(s.thread))
                    };
                }
                Input::Named(NamedKey::ArrowRight | NamedKey::ArrowLeft) => {
                    self.assignment_slot.gallery.split_focus =
                        Some(self.half_id(s, *key == Input::Named(NamedKey::ArrowRight)));
                    return true;
                }
                _ => return false,
            }
        }
        false
    }

    pub(crate) fn artifact_semantics(&self, cx: &Shell, popup: bool) -> Option<SemanticNode> {
        let list = self.assignment_slot.list(popup)?;
        let items = list
            .hits
            .iter()
            .map(|(row, rect, label)| {
                SemanticNode::new(
                    cx.instance(CHOICE, list.id(Some(*row)), ControlPart::ROOT),
                    Role::Button,
                )
                .with_label(label)
                .with_bounds(*rect)
                .with_actions([Action::Click, Action::Focus])
            })
            .collect::<Vec<_>>();
        let label = list.error.unwrap_or_else(|| {
            if list.pending() {
                Key::ArtifactsLoading
            } else if list.items.is_empty() {
                Key::AssignmentArtifactEmpty
            } else {
                Key::ArtifactsTitle
            }
        });
        let mut node = SemanticNode::new(
            cx.instance(CHOICE, list.id(None), ControlPart::ROOT),
            if popup { Role::Dialog } else { Role::Group },
        )
        .with_label(t(cx.lang, label))
        .with_children(items);
        if let Some(area) = list.area {
            node = node.with_bounds(area);
        }
        Some(node)
    }

    pub(crate) fn artifact_focus(&self, cx: &Shell, popup: bool) -> Option<Occurrence> {
        let l = self.assignment_slot.list(popup)?;
        let row = l.focus.filter(|r| l.hits.iter().any(|(a, _, _)| a == r));
        Some(cx.instance(CHOICE, l.id(row), ControlPart::ROOT))
    }

    fn artifact_target(&self, target: Occurrence) -> Option<(bool, Row)> {
        let id = instance_of(target, CHOICE)?;
        let popup = self.assignment_slot.artifact_popup();
        if target.part != ControlPart::ROOT
            || if popup {
                self.blockers() != Blockers::Prompt(PromptKind::Delegate)
                    || self.assignment_slot.gallery.popup.as_ref()?.owner != self.artifact_owner()
            } else {
                !self.ai_visible() || self.blockers().is_blocking()
            }
        {
            return None;
        }
        let l = self.assignment_slot.list(popup)?;
        l.hits
            .iter()
            .find_map(|(a, _, _)| (l.id(Some(*a)) == id).then_some((popup, *a)))
    }

    pub(crate) fn artifact_is_target(&self, target: Occurrence) -> bool {
        self.artifact_target(target).is_some()
    }

    pub(crate) fn artifact_action(&mut self, target: Occurrence, action: Action) -> bool {
        if !matches!(action, Action::Focus | Action::Click) {
            return false;
        }
        if let Some((popup, row)) = self.artifact_target(target) {
            if !popup {
                self.ai_focused = true;
                self.chrome_focus = None;
                self.explore.clear_focus();
                self.assignment_slot.current.as_mut().unwrap().header.focus = None;
            }
            self.assignment_slot.list_mut(popup).unwrap().focus = Some(row);
            return action == Action::Focus || self.activate_artifact_row(popup, row);
        }
        if self.blockers().is_blocking() || target.part != ControlPart::ROOT {
            return false;
        }
        let Some(id) = instance_of(target, HALF) else {
            return false;
        };
        let Some((split, artifact)) = self.assignment_halves().into_iter().find_map(|s| {
            [true, false]
                .into_iter()
                .find_map(|a| (self.half_id(s, a) == id).then_some((s, a)))
        }) else {
            return false;
        };
        if action == Action::Focus {
            self.ai_focused = false;
            self.chrome_focus = None;
            self.explore.clear_focus();
            self.assignment_slot.gallery.split_focus = Some(id);
            true
        } else if artifact {
            self.activate_artifact_half(split)
        } else {
            self.open_assignment_pane(ChatId::from_uuid(split.thread))
        }
    }

    fn assignment_halves(&self) -> Vec<Split> {
        let g = &self.assignment_slot.gallery;
        if g.owner != Some(self.artifact_owner())
            || !g.summaries.values().any(|s| s.primary_artifact.is_some())
        {
            return vec![];
        }
        let mut out = self
            .active_editing_leaf_ref()
            .map(Editing::assignment_splits)
            .unwrap_or_default();
        if let TabView::Tasks(tasks) = &self.tabs().active_tab().view {
            out.extend(tasks.assignment_splits());
        }
        out.retain(|s| {
            g.summaries
                .get(&s.thread)
                .is_some_and(|v| v.primary_artifact.is_some())
        });
        out
    }

    fn half_id(&self, s: Split, artifact: bool) -> u64 {
        let mut rev = Revision::new();
        rev.u64(self.tabs().active_tab().id)
            .uuid(s.thread)
            .bool(artifact)
            .f32(s.bot.x)
            .f32(s.bot.y);
        if artifact
            && let Some(a) = self
                .assignment_summary(s.thread)
                .and_then(|s| s.primary_artifact.as_ref())
        {
            rev.uuid(a.id);
        }
        rev.finish()
    }

    pub(crate) fn assignment_half_semantics(&self, cx: &Shell) -> Vec<SemanticNode> {
        let mut out = vec![];
        for s in self.assignment_halves() {
            let Some(summary) = self.assignment_summary(s.thread) else {
                continue;
            };
            let v = self.focused_view_rect();
            let name = summary
                .participants
                .first()
                .map_or(summary.title.as_str(), |b| b.name.as_str());
            for (artifact, mut r) in [(false, s.bot), (true, s.artifact)] {
                r.x += v.x;
                r.y += v.y;
                let label = if artifact {
                    if summary.artifact_count > 1 {
                        format!(
                            "{} ({})",
                            t(cx.lang, Key::ArtifactsTitle),
                            summary.artifact_count
                        )
                    } else {
                        format!(
                            "{} {}",
                            t(cx.lang, Key::ArtifactsOpen),
                            self.assignment_primary_title(s.thread).unwrap_or_default()
                        )
                    }
                } else {
                    fill(t(cx.lang, Key::AssignmentArtifactThread), &[name])
                };
                out.push(
                    SemanticNode::new(
                        cx.instance(HALF, self.half_id(s, artifact), ControlPart::ROOT),
                        Role::Button,
                    )
                    .with_bounds(r)
                    .with_label(label)
                    .with_actions([Action::Click, Action::Focus]),
                );
            }
        }
        out
    }

    pub(crate) fn assignment_half_focus(&self, cx: &Shell) -> Option<Occurrence> {
        let focus = self.assignment_slot.gallery.split_focus;
        for s in self.assignment_halves() {
            for a in [true, false] {
                let id = self.half_id(s, a);
                if focus == Some(id) || (focus.is_none() && s.focus == Some(a)) {
                    return Some(cx.instance(HALF, id, ControlPart::ROOT));
                }
            }
        }
        None
    }

    pub(crate) fn revise_artifacts(&self, rev: &mut Revision) {
        for l in [
            self.assignment_slot.list(true),
            self.assignment_slot.list(false),
        ]
        .into_iter()
        .flatten()
        {
            rev.uuid(l.nonce)
                .u64(l.id(l.focus))
                .bool(l.pending())
                .u64(l.offset as u64);
            for (a, r, label) in &l.hits {
                rev.u64(l.id(Some(*a)))
                    .str(label)
                    .f32(r.x)
                    .f32(r.y)
                    .f32(r.w);
            }
        }
        if let Some(id) = self.assignment_slot.gallery.split_focus {
            rev.u64(id);
        }
        for s in self.assignment_halves() {
            rev.u64(self.half_id(s, true))
                .f32(s.bot.w)
                .f32(s.artifact.w)
                .byte(match s.focus {
                    None => 0,
                    Some(false) => 1,
                    Some(true) => 2,
                });
        }
    }
}
