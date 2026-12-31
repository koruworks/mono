// SPDX-License-Identifier: MPL-2.0

//! Unified Cloud Pods Manager tab (`07` + `05`).

pub(crate) mod overlap;
pub(crate) mod state;
mod view;

use koru_ai_core::bots::BotId;
use koru_core::schema::WorkspaceDoc;
use koru_draw::{
    ImageCache,
    el::{Frame, FrameCx, Interaction, Key as Id, TextCache},
    geometry::Rect,
    text::TextEngine,
};
use koru_i18n::Key as Words;
use koru_ui::text_input::TextInput;
use koru_workspace::Workspace;
use koru_workspace_host::View;
use overlap::{WarningFingerprint, validate_pod_name};
use state::{CloudPodsAction, CloudPodsSnapshot, State};
use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::time::Instant;
use vello::{Scene, kurbo::Affine};
use winit::{
    event::MouseScrollDelta,
    keyboard::{Key as Input, ModifiersState, NamedKey},
    window::CursorIcon,
};

const SURFACE: &str = "cloud-pods";
const LIST: Id = Id::surface(SURFACE, "scroll");

pub(super) struct RenameDraft {
    pub pod_id: String,
    pub input: Rc<RefCell<TextInput>>,
    pub saving: bool,
    pub error: Option<Words>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Control {
    AddPod,
    ManageSubscriptions,
    UpgradePod(String),
    DismissWarning(WarningFingerprint),
    StartRename(String),
    RenameField,
    SubmitRename,
    CancelRename,
    SelectPod(String),
    OpenBot(BotId),
    MoveBotLocal(BotId),
    ToggleBotPause { bot: BotId, pause: bool },
    DisconnectSignIn(BotId),
    SharedSignIns(String),
}

impl Control {
    pub(super) fn key(&self) -> Id {
        fn hash_val<T: Hash>(tag: &str, value: &T) -> u128 {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            tag.hash(&mut h);
            value.hash(&mut h);
            h.finish() as u128
        }
        match self {
            Self::AddPod => Id::surface(SURFACE, "add-pod"),
            Self::ManageSubscriptions => Id::surface(SURFACE, "manage-subscriptions"),
            Self::UpgradePod(id) => Id::model(hash_val("upgrade", id), "cloud-pod-upgrade"),
            Self::DismissWarning(fp) => Id::model(hash_val("dismiss", fp), "cloud-pod-dismiss"),
            Self::StartRename(id) => Id::model(hash_val("rename", id), "cloud-pod-rename"),
            Self::RenameField => Id::surface(SURFACE, "rename-field"),
            Self::SubmitRename => Id::surface(SURFACE, "rename-submit"),
            Self::CancelRename => Id::surface(SURFACE, "rename-cancel"),
            Self::SelectPod(id) => Id::model(hash_val("select", id), "cloud-pod-card"),
            Self::OpenBot(bot) => Id::model(bot.as_uuid().as_u128(), "cloud-pod-bot"),
            Self::MoveBotLocal(bot) => Id::model(bot.as_uuid().as_u128(), "cloud-pod-move-local"),
            Self::ToggleBotPause { bot, .. } => {
                Id::model(bot.as_uuid().as_u128(), "cloud-pod-toggle-pause")
            }
            Self::DisconnectSignIn(bot) => {
                Id::model(bot.as_uuid().as_u128(), "cloud-pod-disconnect-sign-in")
            }
            Self::SharedSignIns(id) => {
                Id::model(hash_val("sign-ins", id), "cloud-pod-shared-sign-ins")
            }
        }
    }
}

pub(crate) struct CloudPodsView {
    state: State,
    rename: Option<RenameDraft>,
    caret_on: bool,
    engine: TextEngine,
    cache: TextCache,
    viewport: (f32, f32),
    frame: Option<Rc<Frame>>,
    controls: Vec<Control>,
    hot: Option<Id>,
    focus: Option<Id>,
    scroll: f32,
}

impl CloudPodsView {
    pub(crate) fn new() -> Self {
        Self {
            state: State::default(),
            rename: None,
            caret_on: true,
            engine: TextEngine::new(),
            cache: TextCache::default(),
            viewport: (0., 0.),
            frame: None,
            controls: Vec::new(),
            hot: None,
            focus: None,
            scroll: 0.,
        }
    }

    pub(crate) fn sync(&mut self, snapshot: CloudPodsSnapshot) -> bool {
        if self.state.apply(snapshot) {
            if let Some(draft) = &self.rename
                && !self
                    .state
                    .snapshot
                    .pods
                    .iter()
                    .any(|p| p.id == draft.pod_id)
            {
                self.rename = None;
            }
            self.frame = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn take_action(&mut self) -> Option<CloudPodsAction> {
        self.state.pending.take()
    }

    pub(crate) fn finish_rename_ok(&mut self, pod_id: &str) -> bool {
        if self.rename.as_ref().is_some_and(|d| d.pod_id == pod_id) {
            self.rename = None;
            self.frame = None;
            return true;
        }
        false
    }

    pub(crate) fn finish_rename_err(&mut self, pod_id: &str, error: Words) -> bool {
        if let Some(draft) = &mut self.rename
            && draft.pod_id == pod_id
        {
            draft.saving = false;
            draft.error = Some(error);
            self.focus = Some(Control::RenameField.key());
            self.frame = None;
            return true;
        }
        false
    }

    fn start_rename(&mut self, pod_id: String) -> bool {
        let Some(pod) = self.state.snapshot.pods.iter().find(|p| p.id == pod_id) else {
            return false;
        };
        let mut input =
            TextInput::with_text(&mut self.engine, koru_draw::theme::role::row(), &pod.name);
        input.select_all(&mut self.engine);
        self.rename = Some(RenameDraft {
            pod_id,
            input: Rc::new(RefCell::new(input)),
            saving: false,
            error: None,
        });
        self.focus = Some(Control::RenameField.key());
        self.frame = None;
        true
    }

    fn cancel_rename(&mut self) -> bool {
        let Some(draft) = &self.rename else {
            return false;
        };
        if draft.saving {
            return false;
        }
        self.rename = None;
        self.focus = None;
        self.frame = None;
        true
    }

    fn submit_rename(&mut self) -> bool {
        let Some(draft) = &mut self.rename else {
            return false;
        };
        if draft.saving {
            return false;
        }
        let raw = draft.input.borrow().raw_text().to_owned();
        let Some(trimmed) = validate_pod_name(&raw) else {
            draft.error = Some(Words::CloudPodsRenameInvalid);
            self.focus = Some(Control::RenameField.key());
            self.frame = None;
            return true;
        };
        let pod_id = draft.pod_id.clone();
        if self
            .state
            .snapshot
            .pods
            .iter()
            .any(|p| p.id == pod_id && p.name == trimmed)
        {
            self.rename = None;
            self.focus = None;
            self.frame = None;
            return true;
        }
        draft.saving = true;
        draft.error = None;
        self.state.pending = Some(CloudPodsAction::RenamePod {
            pod_id,
            name: trimmed,
        });
        self.frame = None;
        true
    }

    #[cfg(test)]
    pub(crate) fn selected_pod_id(&self) -> Option<&str> {
        self.state.selected_pod.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn is_renaming(&self) -> bool {
        self.rename.is_some()
    }

    #[cfg(test)]
    pub(crate) fn rename_error(&self) -> Option<Words> {
        self.rename.as_ref().and_then(|d| d.error)
    }

    fn interaction(&self) -> Interaction {
        Interaction {
            hot: self.hot,
            pressed: None,
            focused: self.focus,
        }
    }

    fn activate(&mut self, key: Id) -> bool {
        if self.frame.is_none() {
            let _ = self.layout_frame();
        }
        let Some(control) = self.controls.iter().find(|c| c.key() == key).cloned() else {
            return false;
        };
        match control {
            Control::SelectPod(id) => {
                if self
                    .rename
                    .as_ref()
                    .is_some_and(|d| !d.saving && d.pod_id != id)
                {
                    self.rename = None;
                }
                let changed = self.state.select_pod(id);
                if changed {
                    self.frame = None;
                }
                changed
            }
            Control::AddPod => {
                self.state.pending = Some(CloudPodsAction::AddPod);
                true
            }
            Control::ManageSubscriptions => {
                self.state.pending = Some(CloudPodsAction::ManageSubscriptions);
                true
            }
            Control::UpgradePod(id) => {
                self.state.pending = Some(CloudPodsAction::UpgradePod(id));
                true
            }
            Control::DismissWarning(fp) => {
                self.state.pending = Some(CloudPodsAction::DismissWarning(fp));
                true
            }
            Control::StartRename(id) => self.start_rename(id),
            Control::RenameField => {
                self.focus = Some(Control::RenameField.key());
                true
            }
            Control::SubmitRename => self.submit_rename(),
            Control::CancelRename => self.cancel_rename(),
            Control::OpenBot(bot) => {
                self.state.pending = Some(CloudPodsAction::OpenBot(bot));
                true
            }
            Control::MoveBotLocal(bot) => {
                self.state.pending = Some(CloudPodsAction::MoveBotLocal(bot));
                true
            }
            Control::ToggleBotPause { bot, pause } => {
                self.state.pending = Some(CloudPodsAction::ToggleBotPause { bot, pause });
                true
            }
            Control::DisconnectSignIn(bot) => {
                self.state.pending = Some(CloudPodsAction::DisconnectBotSignIn(bot));
                true
            }
            Control::SharedSignIns(pod) => {
                self.state.pending = Some(CloudPodsAction::SharedSignIns(pod));
                true
            }
        }
    }

    fn layout_frame(&mut self) -> (koru_draw::el::El, Rc<Frame>) {
        let lang = crate::format::lang();
        let interaction = self.interaction();
        let (tree, controls) = view::build(
            &self.state,
            self.rename.as_ref(),
            self.caret_on,
            &mut self.engine,
            lang,
            self.viewport.0,
            self.scroll,
            interaction,
        );
        let frame = Rc::new(tree.layout(
            &mut self.engine,
            &mut self.cache,
            Rect::new(0., 0., self.viewport.0.max(1.), self.viewport.1.max(1.)),
            FrameCx::root().with_interaction(interaction),
        ));
        if let Some((_, clamped)) = frame.node(LIST).and_then(|n| n.scroll) {
            self.scroll = clamped;
        }
        self.controls = controls;
        self.frame = Some(Rc::clone(&frame));
        (tree, frame)
    }
}

impl View for CloudPodsView {
    fn set_viewport(&mut self, width: f32, height: f32) {
        if (self.viewport.0 - width).abs() > 0.5 || (self.viewport.1 - height).abs() > 0.5 {
            self.viewport = (width, height);
            self.frame = None;
        }
    }

    fn invalidate(&mut self) {
        self.cache.clear();
        self.frame = None;
    }

    fn adopt(&mut self, _doc: &WorkspaceDoc) {}

    fn reseat(&mut self, _doc: &WorkspaceDoc) {
        self.frame = None;
    }

    fn draw(
        &mut self,
        scene: &mut Scene,
        _ws: &Workspace,
        _images: &ImageCache,
        root: Affine,
        caret_on: bool,
        _pointer: (f32, f32),
    ) {
        self.caret_on = caret_on;
        let (tree, frame) = self.layout_frame();
        frame.paint(&tree, scene, root, &mut self.engine);
    }

    fn cursor_icon(&self) -> CursorIcon {
        match self.hot {
            Some(k) if k == Control::RenameField.key() => CursorIcon::Text,
            Some(_) => CursorIcon::Pointer,
            None => CursorIcon::Default,
        }
    }

    fn mouse_move(&mut self, x: f32, y: f32) -> bool {
        if self.frame.is_none() {
            let _ = self.layout_frame();
        }
        if let Some(draft) = &self.rename
            && !draft.saving
            && draft.input.borrow().is_dragging()
            && let Some(rect) = self
                .frame
                .as_ref()
                .and_then(|f| f.node(Control::RenameField.key()))
                .map(|n| n.rect)
        {
            if draft.input.borrow_mut().drag(&mut self.engine, rect, x) {
                self.frame = None;
                return true;
            }
        }
        let next = self.frame.as_ref().and_then(|f| f.hit_at(x, y));
        if next != self.hot {
            self.hot = next;
            return true;
        }
        false
    }

    fn mouse_down(&mut self, _doc: &mut WorkspaceDoc, x: f32, y: f32, _ctrl: bool) -> bool {
        if self.frame.is_none() {
            let _ = self.layout_frame();
        }
        let Some(hit) = self.frame.as_ref().and_then(|f| f.hit_at(x, y)) else {
            return false;
        };
        if hit == Control::RenameField.key()
            && let Some(draft) = &self.rename
            && !draft.saving
            && let Some(rect) = self
                .frame
                .as_ref()
                .and_then(|f| f.node(hit))
                .map(|n| n.rect)
        {
            self.focus = Some(hit);
            draft.input.borrow_mut().click(&mut self.engine, rect, x, y);
            self.frame = None;
            return true;
        }
        self.focus = Some(hit);
        self.activate(hit)
    }

    fn mouse_up(&mut self, _doc: &mut WorkspaceDoc) -> bool {
        if let Some(draft) = &self.rename {
            draft.input.borrow_mut().release();
        }
        false
    }

    fn mouse_double_click(&mut self, _doc: &WorkspaceDoc, x: f32, y: f32) -> bool {
        if self.frame.is_none() {
            let _ = self.layout_frame();
        }
        if let Some(draft) = &self.rename
            && !draft.saving
            && let Some(rect) = self
                .frame
                .as_ref()
                .and_then(|f| f.node(Control::RenameField.key()))
                .map(|n| n.rect)
            && rect.contains(x, y)
        {
            self.focus = Some(Control::RenameField.key());
            let changed = draft
                .input
                .borrow_mut()
                .double_click(&mut self.engine, rect, x, y);
            if changed {
                self.frame = None;
            }
            return changed;
        }
        false
    }

    fn scroll_by(&mut self, delta: MouseScrollDelta) {
        let dy = match delta {
            MouseScrollDelta::LineDelta(_, y) => y * 48.0,
            MouseScrollDelta::PixelDelta(pos) => pos.y as f32,
        };
        if dy == 0.0 {
            return;
        }
        let prev = self.scroll;
        self.scroll = (self.scroll - dy).max(0.0);
        if (self.scroll - prev).abs() > 0.1 {
            self.frame = None;
        }
    }

    fn key(
        &mut self,
        _doc: &mut WorkspaceDoc,
        key: &Input,
        text: Option<&str>,
        mods: ModifiersState,
    ) -> bool {
        if self.controls.is_empty() {
            let _ = self.layout_frame();
        }
        if self.rename.is_some() && self.focus == Some(Control::RenameField.key()) {
            match key {
                Input::Named(NamedKey::Enter) => return self.submit_rename(),
                Input::Named(NamedKey::Escape) => return self.cancel_rename(),
                Input::Named(NamedKey::Tab) => {}
                _ => {
                    if let Some(draft) = &mut self.rename
                        && !draft.saving
                    {
                        let typed = draft
                            .input
                            .borrow_mut()
                            .key(&mut self.engine, key, text, mods);
                        if !matches!(typed, koru_ui::text_field::Typed::Passed) {
                            draft.error = None;
                            self.frame = None;
                            return true;
                        }
                    }
                    return false;
                }
            }
        }
        if self.controls.is_empty() {
            return false;
        }
        match key {
            Input::Named(NamedKey::Tab) => {
                let current = self
                    .focus
                    .and_then(|f| self.controls.iter().position(|c| c.key() == f));
                let next = match (current, mods.shift_key()) {
                    (None, false) => 0,
                    (None, true) => self.controls.len() - 1,
                    (Some(i), false) => (i + 1) % self.controls.len(),
                    (Some(i), true) => (i + self.controls.len() - 1) % self.controls.len(),
                };
                self.focus = Some(self.controls[next].key());
                self.frame = None;
                true
            }
            Input::Named(NamedKey::Enter | NamedKey::Space) => {
                self.focus.is_some_and(|key| self.activate(key))
            }
            Input::Named(NamedKey::Escape) => {
                if self.rename.is_some() {
                    return self.cancel_rename();
                }
                self.focus.take().is_some()
            }
            _ => false,
        }
    }

    fn maintain(&mut self, _doc: &mut WorkspaceDoc, _now: Instant) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use koru_agent_wire::BotPod;

    #[test]
    fn cloud_pods_view_renders_empty_state_and_three_column_layout_with_actions() {
        let mut view = CloudPodsView::new();
        view.set_viewport(1200., 700.);
        let _ = view.layout_frame();
        // Empty state still exposes Add Pod.
        assert!(view.activate(Control::AddPod.key()));
        assert_eq!(view.take_action(), Some(CloudPodsAction::AddPod));

        let bot_a = BotId::mint();
        let pod_a = BotPod {
            id: "11111111-1111-4111-8111-111111111111".into(),
            bots: vec![bot_a.as_uuid().to_string()],
            status: "online".into(),
            name: "Pod A".into(),
            region: "us".into(),
            desktop: true,
            hosted_count: Some(12),
            hosted_limit: Some(30),
            active_limit: Some(3),
            active_now: Some(3),
            queued_now: Some(2),
            desktop_count: Some(1),
            desktop_limit: Some(3),
            disk_gb: Some(6),
            disk_free_mb: Some(3174),
            ..Default::default()
        };
        let pod_b = BotPod {
            id: "22222222-2222-4222-8222-222222222222".into(),
            bots: vec![],
            status: "online".into(),
            name: "Pod B".into(),
            region: "us".into(),
            desktop: true,
            hosted_count: Some(0),
            hosted_limit: Some(30),
            active_limit: Some(3),
            active_now: Some(0),
            queued_now: Some(0),
            desktop_count: Some(0),
            desktop_limit: Some(3),
            disk_gb: Some(6),
            disk_free_mb: Some(5529),
            ..Default::default()
        };
        assert!(view.sync(CloudPodsSnapshot {
            pods: vec![pod_a.clone(), pod_b.clone()],
            bots: vec![state::HostedBotRow {
                id: bot_a,
                name: "Claudio".into(),
                avatar: 1,
                pod_id: pod_a.id.clone(),
                light: true,
                state: state::BotLiveState::Working,
                enabled_routines: 2,
            }],
            overlaps: Default::default(),
            dismissed_warnings: Default::default(),
            loading: false,
            can_subscribe: true,
            can_manage_subscriptions: true,
        }));
        assert_eq!(view.selected_pod_id(), Some(pod_a.id.as_str()));
        let _ = view.layout_frame();
        assert!(view.activate(Control::MoveBotLocal(bot_a).key()));
        assert_eq!(
            view.take_action(),
            Some(CloudPodsAction::MoveBotLocal(bot_a))
        );
        assert!(
            view.activate(
                Control::ToggleBotPause {
                    bot: bot_a,
                    pause: true
                }
                .key()
            )
        );
        assert_eq!(
            view.take_action(),
            Some(CloudPodsAction::ToggleBotPause {
                bot: bot_a,
                pause: true,
            })
        );
        assert!(view.activate(Control::SelectPod(pod_b.id.clone()).key()));
        assert_eq!(view.selected_pod_id(), Some(pod_b.id.as_str()));
    }

    /// The two sign-in actions of a Pod that keeps sign-ins: where they are
    /// painted, what assistive technology is told of them, and that an older
    /// Pod is offered neither.
    #[test]
    fn sign_in_actions_have_painted_bounds_and_accesskit_names_on_a_pod_that_keeps_sign_ins() {
        use koru_draw::el::{Action, Name, Role, SemNode};
        fn flat<'a>(nodes: &'a [SemNode], out: &mut Vec<&'a SemNode>) {
            for node in nodes {
                out.push(node);
                flat(&node.children, out);
            }
        }
        let bot = BotId::mint();
        let pod = |protocol| BotPod {
            id: "11111111-1111-4111-8111-111111111111".into(),
            bots: vec![bot.as_uuid().to_string()],
            status: "online".into(),
            name: "Studio".into(),
            region: "eu".into(),
            desktop: true,
            hosted_count: Some(1),
            hosted_limit: Some(30),
            active_limit: Some(3),
            protocol_version: protocol,
            ..Default::default()
        };
        let shown = |pod: BotPod| CloudPodsSnapshot {
            bots: vec![state::HostedBotRow {
                id: bot,
                // A long name: the three actions must still fit beside it.
                name: "Claudio the long-named research assistant".into(),
                avatar: 1,
                pod_id: pod.id.clone(),
                light: false,
                state: state::BotLiveState::Ready,
                enabled_routines: 12,
            }],
            pods: vec![pod],
            overlaps: Default::default(),
            dismissed_warnings: Default::default(),
            loading: false,
            can_subscribe: true,
            can_manage_subscriptions: true,
        };
        let disconnect = Control::DisconnectSignIn(bot);
        let shared = Control::SharedSignIns(pod(Some(4)).id);

        // The narrowest window the three columns are laid out in, and a
        // wide one.
        for width in [960., 1200., 1600.] {
            let without = {
                let mut view = CloudPodsView::new();
                view.set_viewport(width, 700.);
                assert!(view.sync(shown(pod(Some(3)))));
                format!("{:?}", view.layout_frame().1.diagnostics)
            };
            let mut view = CloudPodsView::new();
            view.set_viewport(width, 700.);
            assert!(view.sync(shown(pod(Some(4)))));
            let (_, frame) = view.layout_frame();
            // Nothing runs out of room on either axis, and the two actions
            // add no finding to the ones this view has without them.
            assert!(
                frame.diagnostics.iter().all(|found| found.axis.is_none()),
                "{:?}",
                frame.diagnostics
            );
            assert_eq!(format!("{:?}", frame.diagnostics), without);

            // Painted inside the window, with room to press, and on top of
            // no other control.
            let rects: Vec<_> = view
                .controls
                .iter()
                .map(|control| (control.clone(), frame.node(control.key()).unwrap().rect))
                .collect();
            for control in [&disconnect, &shared] {
                let (_, rect) = rects
                    .iter()
                    .find(|(listed, _)| listed == control)
                    .unwrap_or_else(|| panic!("{control:?} is not drawn at {width}"));
                assert!(rect.w >= 24. && rect.h >= 24., "{control:?} {rect:?}");
                assert!(
                    rect.x >= 0.
                        && rect.y >= 0.
                        && rect.x + rect.w <= width
                        && rect.y + rect.h <= 700.,
                    "{control:?} is painted outside the window at {width}: {rect:?}"
                );
                for (other, taken) in rects.iter().filter(|(other, _)| {
                    other != control
                        && !matches!(other, Control::OpenBot(_) | Control::SelectPod(_))
                }) {
                    let apart = rect.x + rect.w <= taken.x
                        || taken.x + taken.w <= rect.x
                        || rect.y + rect.h <= taken.y
                        || taken.y + taken.h <= rect.y;
                    assert!(apart, "{control:?} overlaps {other:?} at {width}");
                }
                assert_eq!(
                    frame.hit_at(rect.x + rect.w / 2., rect.y + rect.h / 2.),
                    Some(control.key()),
                    "{control:?} at {width}: {rect:?} clipped to {:?}",
                    frame.node(control.key()).unwrap().hit_region()
                );
            }

            // Each is a button with a name that says what it does, can be
            // focused and pressed, and reports where it is painted.
            let roots = frame.semantics();
            let mut nodes = Vec::new();
            flat(&roots, &mut nodes);
            for (control, name) in [
                (&disconnect, "Disconnect sign-in"),
                (&shared, "Shared sign-ins"),
            ] {
                let node = nodes
                    .iter()
                    .find(|node| node.key == Some(control.key()))
                    .unwrap_or_else(|| panic!("{control:?} is not in the accessibility tree"));
                assert_eq!(node.role, Role::Button);
                assert_eq!(node.name, Some(Name::Text(name.into())));
                assert!(node.focusable && !node.disabled);
                assert_eq!(node.actions, vec![Action::Click, Action::Focus]);
                assert_eq!(node.bounds, frame.node(control.key()).unwrap().rect);
            }

            // Pressing one asks the window for it and changes nothing here.
            assert!(view.activate(disconnect.key()));
            assert_eq!(
                view.take_action(),
                Some(CloudPodsAction::DisconnectBotSignIn(bot))
            );
            assert!(view.activate(shared.key()));
            assert_eq!(
                view.take_action(),
                Some(CloudPodsAction::SharedSignIns(pod(Some(4)).id))
            );
        }

        // A Pod that keeps no sign-ins, or does not say: neither is drawn.
        for older in [Some(3), None] {
            let mut view = CloudPodsView::new();
            view.set_viewport(1200., 700.);
            assert!(view.sync(shown(pod(older))));
            let _ = view.layout_frame();
            assert!(!view.controls.contains(&disconnect) && !view.controls.contains(&shared));
            assert!(!view.activate(disconnect.key()) && !view.activate(shared.key()));
        }
    }

    #[test]
    fn cloud_pods_view_handles_inline_rename_validation_submit_cancel_and_warning_dismiss() {
        let mut view = CloudPodsView::new();
        view.set_viewport(1200., 700.);
        let mut pod_a = BotPod {
            id: "11111111-1111-4111-8111-111111111111".into(),
            bots: vec![],
            status: "online".into(),
            name: "Pod A".into(),
            region: "us".into(),
            desktop: true,
            hosted_count: Some(30),
            hosted_limit: Some(30),
            active_limit: Some(3),
            ..Default::default()
        };
        let fp = overlap::pod_warning_fingerprint(&pod_a, None).unwrap();
        let snap = CloudPodsSnapshot {
            pods: vec![pod_a.clone()],
            bots: vec![],
            overlaps: Default::default(),
            dismissed_warnings: Default::default(),
            loading: false,
            can_subscribe: true,
            can_manage_subscriptions: true,
        };
        assert!(view.sync(snap.clone()));
        let (_, frame) = view.layout_frame();
        assert!(frame.rect_of("Pod full warning").is_some());

        // Dismissing the warning emits DismissWarning(fp); syncing dismissed hides the warning card.
        assert!(view.activate(Control::DismissWarning(fp.clone()).key()));
        assert_eq!(
            view.take_action(),
            Some(CloudPodsAction::DismissWarning(fp.clone()))
        );
        let mut dismissed_snap = snap;
        dismissed_snap.dismissed_warnings.insert(fp);
        assert!(view.sync(dismissed_snap));
        let (_, frame) = view.layout_frame();
        assert!(frame.rect_of("Pod full warning").is_none());

        // Start inline rename -> empty / >48 chars / control chars rejected locally.
        assert!(view.activate(Control::StartRename(pod_a.id.clone()).key()));
        assert!(view.is_renaming());
        let _ = view.layout_frame();
        for invalid in ["   ", &"x".repeat(49), "Bad\nName"] {
            view.rename
                .as_ref()
                .unwrap()
                .input
                .borrow_mut()
                .set_text(&mut view.engine, invalid);
            assert!(view.activate(Control::SubmitRename.key()));
            assert_eq!(view.rename_error(), Some(Words::CloudPodsRenameInvalid));
            assert_eq!(view.take_action(), None);
        }

        // Submitting valid trimmed name emits RenamePod and enters saving state.
        view.rename
            .as_ref()
            .unwrap()
            .input
            .borrow_mut()
            .set_text(&mut view.engine, "  Studio Pod  ");
        assert!(view.activate(Control::SubmitRename.key()));
        assert_eq!(
            view.take_action(),
            Some(CloudPodsAction::RenamePod {
                pod_id: pod_a.id.clone(),
                name: "Studio Pod".into(),
            })
        );
        assert!(view.rename.as_ref().unwrap().saving);
        // Cancel is ignored while saving.
        assert!(!view.cancel_rename());

        // Server error unlocks editor and shows inline error; cancel closes it.
        assert!(view.finish_rename_err(&pod_a.id, Words::CloudPodsRenameUnavailable));
        assert!(!view.rename.as_ref().unwrap().saving);
        assert_eq!(view.rename_error(), Some(Words::CloudPodsRenameUnavailable));
        assert!(view.cancel_rename());
        assert!(!view.is_renaming());

        // Re-open, submit, and finish_rename_ok closes the form cleanly.
        assert!(view.activate(Control::StartRename(pod_a.id.clone()).key()));
        let _ = view.layout_frame();
        view.rename
            .as_ref()
            .unwrap()
            .input
            .borrow_mut()
            .set_text(&mut view.engine, "Studio Pod");
        assert!(view.activate(Control::SubmitRename.key()));
        let _ = view.take_action();
        pod_a.name = "Studio Pod".into();
        assert!(view.finish_rename_ok(&pod_a.id));
        assert!(!view.is_renaming());
    }
}
