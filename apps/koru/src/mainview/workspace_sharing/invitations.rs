// SPDX-License-Identifier: MPL-2.0

//! Invitation controls inside the existing sharing surface and modal routing.
use super::*;
use koru_api_client::{InvitationMode, MemberRole};
use koru_workspaces_ui::invitations::{InviteDraft, Lifetime, Phase};
#[cfg(test)]
mod tests;

const BODY: &str = "Invitation details";

#[derive(Clone, Copy)]
struct Control {
    part: &'static str,
    label: Words,
    disabled: bool,
    selected: bool,
}
fn control(part: &'static str, label: Words, disabled: bool, selected: bool) -> Control {
    Control {
        part,
        label,
        disabled,
        selected,
    }
}
fn actor(share: &ShareDraft) -> Option<MemberRole> {
    share
        .status
        .as_ref()?
        .members
        .iter()
        .find(|member| member.profile == share.profile)
        .map(|member| member.role)
}
fn attempt_label(draft: &InviteDraft) -> String {
    words(Words::InvitationAttempt).replace("{}", &draft.id.to_string())
}
fn expiry_label(draft: &InviteDraft) -> Option<String> {
    let date = chrono::DateTime::from_timestamp_millis(draft.expires_at_ms()?)?;
    Some(format!(
        "{}: {}",
        words(Words::InvitationExpiry),
        date.with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M %Z")
    ))
}
fn sole_owner(share: &ShareDraft) -> bool {
    actor(share) == Some(MemberRole::Owner)
        && share.status.as_ref().is_some_and(|status| {
            status
                .members
                .iter()
                .filter(|member| member.role == MemberRole::Owner)
                .count()
                == 1
        })
}
pub(super) fn may_invite(share: &ShareDraft) -> bool {
    share.error.is_none()
        && share.capable
        && !share.busy
        && share.status.as_ref().is_some_and(|status| {
            status.shared && status.complete && status.local_profile == Some(share.profile)
        })
        && matches!(actor(share), Some(MemberRole::Owner | MemberRole::Admin))
}
fn status(draft: &InviteDraft, copied: bool, scope_refused: bool) -> Words {
    if draft.context_mismatch {
        return Words::SharingProfileChanged;
    }
    if draft.busy {
        return Words::SharingWorking;
    }
    if draft.cancelling() {
        return Words::InvitationCancelUnknown;
    }
    if let Some(error) = draft.error {
        return match error {
            koru_store_core::Code::ProfileIdentityConflict => Words::SharingProfileChanged,
            koru_store_core::Code::Forbidden if scope_refused => Words::SharingNotAllowedHere,
            koru_store_core::Code::Forbidden
            | koru_store_core::Code::ReadOnly
            | koru_store_core::Code::CreationUnavailable => Words::SharingAuthorityPending,
            koru_store_core::Code::SharedWorkspaceUnsupported
            | koru_store_core::Code::SchemaTooNew => Words::SharingUpdateNeeded,
            _ => Words::InvitationUnknown,
        };
    }
    match draft.phase {
        Phase::Form => Words::InvitationCreate,
        Phase::Pending => Words::InvitationUnknown,
        Phase::Cancelled => Words::InvitationCancelled,
        Phase::Consumed => Words::InvitationUsed,
        Phase::Ready
            if draft
                .expires_at_ms()
                .is_some_and(|expiry| expiry <= koru_store_core::Timestamp::now().millis()) =>
        {
            Words::InvitationExpired
        }
        Phase::Ready if copied => Words::InvitationCopied,
        Phase::Ready => Words::InvitationReady,
    }
}
fn choices(draft: &InviteDraft, share: &ShareDraft) -> Vec<Control> {
    let disabled = draft.busy || draft.context_mismatch || draft.phase != Phase::Form;
    let mut controls = vec![
        control(
            "invite-editor",
            Words::SharingEditor,
            disabled,
            draft.options.role == MemberRole::Editor,
        ),
        control(
            "invite-viewer",
            Words::SharingViewer,
            disabled,
            draft.options.role == MemberRole::Viewer,
        ),
    ];
    if actor(share) == Some(MemberRole::Owner) {
        controls.push(control(
            "invite-admin",
            Words::SharingAdmin,
            disabled,
            draft.options.role == MemberRole::Admin,
        ));
    }
    controls.extend([
        control(
            "invite-one",
            Words::InvitationOneOff,
            disabled,
            draft.options.mode == InvitationMode::OneOff,
        ),
        control(
            "invite-open",
            Words::InvitationOpen,
            disabled,
            draft.options.mode == InvitationMode::Open,
        ),
    ]);
    if draft.options.mode == InvitationMode::Open {
        controls.extend([
            control(
                "invite-day",
                Words::InvitationDay,
                disabled,
                draft.options.lifetime == Lifetime::Day,
            ),
            control(
                "invite-week",
                Words::InvitationWeek,
                disabled,
                draft.options.lifetime == Lifetime::Week,
            ),
            control(
                "invite-month",
                Words::InvitationMonth,
                disabled,
                draft.options.lifetime == Lifetime::Month,
            ),
        ]);
    }
    controls
}
fn actions(draft: &InviteDraft, retained: usize) -> Vec<Control> {
    let disabled = draft.busy || draft.context_mismatch;
    let mut controls = vec![control("invite-back", Words::ViewerClose, false, false)];
    match draft.phase {
        Phase::Form => controls.push(control(
            "invite-create",
            Words::InvitationCreate,
            disabled,
            false,
        )),
        Phase::Pending => controls.push(control(
            "invite-retry",
            Words::CreationRetry,
            disabled,
            false,
        )),
        Phase::Ready => {
            controls.push(control(
                "invite-copy",
                Words::InvitationCopy,
                disabled || draft.with_code(|_| ()).is_none(),
                false,
            ));
            controls.push(control(
                "invite-cancel",
                Words::InvitationCancel,
                disabled,
                false,
            ));
            controls.push(control("invite-new", Words::InvitationNew, disabled, false));
        }
        Phase::Cancelled | Phase::Consumed => {
            controls.push(control("invite-new", Words::InvitationNew, disabled, false))
        }
    }
    if draft.phase == Phase::Pending {
        controls.push(control(
            "invite-new",
            Words::InvitationNewPending,
            draft.context_mismatch,
            false,
        ));
    }
    if retained > 0 {
        controls.push(control(
            "invite-previous",
            Words::InvitationReview,
            false,
            false,
        ));
    }
    controls
}
fn button(control: Control) -> El {
    boxed(control.part)
        .fill()
        .h(metrics::BUTTON_MIN)
        .id(el::Key::surface(SURFACE, control.part))
        .name(control.label)
        .semantics(Role::Button)
        .hit()
        .focusable()
        .action(el::Action::Click)
        .selected(control.selected)
        .disabled(control.disabled)
}

impl SharePanel {
    fn invitation_tree(&self, draft: &InviteDraft, share: &ShareDraft, body_height: f32) -> El {
        let label = |key| text(words(key)).role(roles::HINT).wrap();
        let controls = choices(draft, share);
        let group = |name, parts: &[&str]| {
            row(name).gap(Space::S2).children(
                controls
                    .iter()
                    .filter(|control| parts.contains(&control.part))
                    .copied()
                    .map(button),
            )
        };
        let mut body = col("Invitation content")
            .gap(Space::S3)
            .child(text(attempt_label(draft)).role(roles::HINT))
            .child(
                text(format!(
                    "{} — {}",
                    words(Words::InvitePeople),
                    public_text(&self.workspace_name)
                ))
                .role(roles::UI)
                .wrap(),
            )
            .child(label(Words::InvitationRole))
            .child(group(
                "Invited roles",
                &["invite-editor", "invite-viewer", "invite-admin"],
            ))
            .child(group("Invitation uses", &["invite-one", "invite-open"]));
        if let Some(member) = share.status.as_ref().and_then(|status| {
            status
                .members
                .iter()
                .find(|member| member.profile == share.profile)
        }) {
            body = body.child(person(
                member.display_name.as_deref().unwrap_or(""),
                role(member.role),
                el::Key::surface(SURFACE, "invite-identity"),
                el::Key::surface(SURFACE, "invite-avatar"),
            ));
        }
        if draft.options.mode == InvitationMode::Open {
            body = body.child(label(Words::InvitationLifetime)).child(group(
                "Invitation lifetime",
                &["invite-day", "invite-week", "invite-month"],
            ));
        }
        body = body
            .child(label(Words::SharingDisclosure))
            .child(label(Words::InvitationForwarding))
            .child(label(match draft.cloud_enabled {
                Some(true) => Words::InvitationCloudOn,
                Some(false) => Words::InvitationCloudOff,
                None => Words::InvitationCloudUnknown,
            }))
            .child(label(Words::InvitationSyncUnchanged));
        if sole_owner(share) {
            body = body.child(label(Words::InvitationRecovery));
        }
        if let Some(expiry) = expiry_label(draft) {
            body = body.child(text(expiry).role(roles::HINT).wrap());
        }
        body = body
            .child(label(status(draft, self.invite_copied, self.scope_refused)))
            .child(label(Words::InvitationKeepCode));
        if self.invite_retained > 0 {
            body = body.child(label(Words::InvitationRetained));
        }
        let mut tree = col(SURFACE)
            .id(el::Key::surface(SURFACE, "dialog"))
            .semantics(Role::Group)
            .name(Words::InvitePeople)
            .pad(Space::S4)
            .gap(Space::S3)
            .child(
                el::scroll_y(BODY)
                    .id(el::Key::surface(SURFACE, "invite-scroll"))
                    .max_h(el::Length::Runtime(
                        body_height,
                        "available invitation body height",
                    ))
                    .offset(self.invite_scroll)
                    .scrollbar()
                    .child(body),
            );
        // Actions stay outside the scrolled body; disclosure/choices remain
        // reachable at enlarged text without pushing Copy/Retry offscreen.
        for action in actions(draft, self.invite_retained) {
            tree = tree.child(button(action));
        }
        tree
    }

    pub(super) fn draw_invitation(
        &mut self,
        canvas: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        viewport: (f32, f32),
        draft: &InviteDraft,
        share: &ShareDraft,
    ) {
        let pad = Space::S4.px(theme::Profile::Desktop);
        let action_count = actions(draft, self.invite_retained).len() as f32;
        let gap = Space::S3.px(theme::Profile::Desktop);
        let footer = action_count * (metrics::BUTTON_MIN.value + gap) + pad * 2.;
        let body_height = (viewport.1 - pad * 2. - footer).max(1.);
        let tree = self.invitation_tree(draft, share, body_height);
        let w = koru_ui::prompt::KoruPrompt::<()>::WIDTH.min((viewport.0 - pad * 2.).max(1.));
        let provisional = tree.layout(
            engine,
            &mut self.cache,
            Rect::new(0., 0., w, viewport.1),
            FrameCx::root(),
        );
        let h = (provisional
            .nodes
            .iter()
            .filter(|node| node.parent == Some(0))
            .map(|node| node.rect.y + node.rect.h)
            .fold(0.0_f32, f32::max)
            + pad)
            .min((viewport.1 - pad).max(1.));
        let rect = Rect::new(
            (viewport.0 - w) * 0.5,
            ((viewport.1 - h) * 0.5).max(0.),
            w,
            h,
        );
        let frame = tree.layout(engine, &mut self.cache, rect, FrameCx::root());
        let max_scroll = frame
            .scrollbar(el::Key::surface(SURFACE, "invite-scroll"))
            .map_or(0., |bar| bar.max_scroll);
        self.invite_scroll = self.invite_scroll.clamp(0., max_scroll);
        let _panel = scene::floating_panel_scope(
            canvas,
            root,
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            &scene::Panel::popover(koru_ui::prompt::KoruPrompt::<()>::RADIUS),
        );
        frame.paint(&tree, canvas, root, engine);
        let controls: Vec<_> = choices(draft, share)
            .into_iter()
            .chain(actions(draft, self.invite_retained))
            .collect();
        frame.paint_host(&tree, canvas, root, |node, canvas, root| {
            if node.key == Some(el::Key::surface(SURFACE, "invite-avatar")) {
                if let Some(member) = share.status.as_ref().and_then(|status| {
                    status
                        .members
                        .iter()
                        .find(|member| member.profile == share.profile)
                }) {
                    draw_person(
                        canvas,
                        root,
                        engine,
                        node.rect,
                        member.display_name.as_deref().unwrap_or(""),
                        member.icon.as_deref(),
                        member.color.as_deref(),
                        role(member.role).map(words).unwrap_or(""),
                    );
                }
            }
            if let Some(control) = controls.iter().find(|control| control.part == node.name) {
                let button = ActionButton::new(
                    words(control.label),
                    if control.selected
                        || control.part == "invite-create"
                        || control.part == "invite-copy"
                    {
                        ActionStyle::Primary
                    } else {
                        ActionStyle::Secondary
                    },
                    None,
                );
                if node.disabled {
                    button.draw_disabled(canvas, root, engine, node.rect);
                } else {
                    button.draw_focused(
                        canvas,
                        root,
                        engine,
                        node.rect,
                        false,
                        self.invite_focus == control.part,
                    );
                }
            }
        });
        self.frame = Some(frame);
    }
}

impl MainView {
    pub(super) fn refresh_invitation_context(&mut self) {
        let workspace = self
            .workspace_controller
            .borrow()
            .invitations
            .active()
            .map(|draft| draft.workspace);
        let Some(workspace) = workspace else {
            return;
        };
        let profile = self
            .workspace_facts(koru_core::WorkspaceId::from_uuid(workspace.as_uuid()))
            .and_then(|facts| facts.owner)
            .map(crate::manage::workspaces::catalog_profile);
        self.workspace_controller
            .borrow_mut()
            .invitations
            .context(profile);
    }
    pub(super) fn invitation_semantics(
        &self,
        cx: &super::super::accessibility::Shell,
    ) -> Option<koru_workspace_host::accessibility::SemanticNode> {
        use koru_workspace_host::accessibility::{ControlPart, SemanticNode};
        let panel = self.workspace_share.as_ref()?;
        let controller = self.workspace_controller.borrow();
        let draft = controller.invitations.active()?;
        let share = controller.sharing.active()?;
        let occurrence = |part| cx.instance(SURFACE, panel.instance, ControlPart::new(part));
        let children: Vec<_> = choices(draft, share)
            .into_iter()
            .chain(actions(draft, controller.invitations.retained_count()))
            .filter_map(|control| {
                let bounds = panel.frame.as_ref()?.rect_of(control.part)?;
                Some(
                    SemanticNode::new(occurrence(control.part), accesskit::Role::Button)
                        .with_label(words(control.label))
                        .with_bounds(bounds)
                        .disabled(control.disabled)
                        .with_selected(control.selected)
                        .with_actions([accesskit::Action::Click, accesskit::Action::Focus]),
                )
            })
            .collect();
        let cloud = match draft.cloud_enabled {
            Some(true) => Words::InvitationCloudOn,
            Some(false) => Words::InvitationCloudOff,
            None => Words::InvitationCloudUnknown,
        };
        let mut label = format!(
            "{}. {} {} {} {} {} {}",
            words(Words::InvitePeople),
            public_text(&panel.workspace_name),
            words(Words::SharingDisclosure),
            words(Words::InvitationForwarding),
            words(cloud),
            words(Words::InvitationSyncUnchanged),
            words(status(
                draft,
                panel.invite_copied,
                self.sharing_scope_refused()
            ))
        );
        label.push_str(words(Words::InvitationKeepCode));
        label.push_str(&format!(" {}.", attempt_label(draft)));
        if let Some(expiry) = expiry_label(draft) {
            label.push_str(&format!(" {expiry}."));
        }
        if sole_owner(share) {
            label.push_str(words(Words::InvitationRecovery));
        }
        if controller.invitations.retained_count() > 0 {
            label.push_str(words(Words::InvitationRetained));
        }
        if let Some(member) = share.status.as_ref().and_then(|status| {
            status
                .members
                .iter()
                .find(|member| member.profile == share.profile)
        }) {
            label.push_str(&format!(
                " {} — {}.",
                public_text(member.display_name.as_deref().unwrap_or("")),
                role(member.role).map(words).unwrap_or("")
            ));
        }
        Some(
            SemanticNode::new(occurrence("dialog"), accesskit::Role::Dialog)
                .with_label(label)
                .with_children(children)
                .modal(),
        )
    }

    pub(super) fn invitation_focus(
        &self,
        cx: &super::super::accessibility::Shell,
    ) -> Option<koru_workspace_host::accessibility::Occurrence> {
        let panel = self.workspace_share.as_ref()?;
        Some(cx.instance(
            SURFACE,
            panel.instance,
            koru_workspace_host::accessibility::ControlPart::new(panel.invite_focus),
        ))
    }

    pub(super) fn revise_invitation(&self, rev: &mut koru_workspace_host::accessibility::Revision) {
        if let Some(panel) = &self.workspace_share {
            rev.u64(panel.instance)
                .f32(panel.invite_scroll)
                .str(panel.invite_focus)
                .bool(panel.invite_copied);
            if let Some(draft) = self.workspace_controller.borrow().invitations.active() {
                rev.bool(draft.busy)
                    .bool(draft.context_mismatch)
                    .u64(draft.phase as u64)
                    .u64(draft.id)
                    .u64(draft.options.role as u64)
                    .u64(draft.options.mode as u64)
                    .u64(draft.options.lifetime as u64)
                    .str(words(status(
                        draft,
                        panel.invite_copied,
                        self.sharing_scope_refused(),
                    )));
            }
        }
    }

    pub(super) fn invitation_accessibility_action(
        &mut self,
        target: koru_workspace_host::accessibility::Occurrence,
        action: accesskit::Action,
    ) -> bool {
        let Some(draft) = self
            .workspace_controller
            .borrow()
            .invitations
            .active()
            .cloned()
        else {
            return false;
        };
        let Some(share) = self.workspace_controller.borrow().sharing.active().cloned() else {
            return false;
        };
        let Some(control) = choices(&draft, &share)
            .into_iter()
            .chain(actions(
                &draft,
                self.workspace_controller
                    .borrow()
                    .invitations
                    .retained_count(),
            ))
            .find(|control| {
                target.part == koru_workspace_host::accessibility::ControlPart::new(control.part)
            })
        else {
            return false;
        };
        if control.disabled {
            return false;
        }
        if action == accesskit::Action::Focus {
            let panel = self.workspace_share.as_mut().unwrap();
            panel.invite_focus = control.part;
            if let Some((_, offset)) = panel
                .frame
                .as_ref()
                .and_then(|frame| frame.reveal(el::Key::surface(SURFACE, control.part)))
            {
                panel.invite_scroll = offset;
            }
            return true;
        }
        if action == accesskit::Action::Click {
            self.invitation_action(control.part);
            return true;
        }
        false
    }

    pub(super) fn invitation_action(&mut self, part: &str) {
        self.refresh_invitation_context();
        if part == "invite-back" {
            self.workspace_share.as_mut().unwrap().inviting = false;
            self.workspace_controller.borrow_mut().invitations.close();
            return;
        }
        let Some(draft) = self
            .workspace_controller
            .borrow()
            .invitations
            .active()
            .cloned()
        else {
            return;
        };
        let Some(share) = self.workspace_controller.borrow().sharing.active().cloned() else {
            return;
        };
        let Some(control) = choices(&draft, &share)
            .into_iter()
            .chain(actions(
                &draft,
                self.workspace_controller
                    .borrow()
                    .invitations
                    .retained_count(),
            ))
            .find(|control| control.part == part)
        else {
            return;
        };
        if control.disabled {
            return;
        }
        let mut options = draft.options;
        if part != "invite-copy" {
            self.workspace_share.as_mut().unwrap().invite_copied = false;
        }
        match part {
            "invite-editor" => options.role = MemberRole::Editor,
            "invite-viewer" => options.role = MemberRole::Viewer,
            "invite-admin" => options.role = MemberRole::Admin,
            "invite-one" => {
                options.mode = InvitationMode::OneOff;
                options.lifetime = Lifetime::Day;
            }
            "invite-open" => {
                options.mode = InvitationMode::Open;
                options.lifetime = Lifetime::Week;
            }
            "invite-day" => options.lifetime = Lifetime::Day,
            "invite-week" => options.lifetime = Lifetime::Week,
            "invite-month" => options.lifetime = Lifetime::Month,
            "invite-create" => self.workspace_controller.borrow_mut().issue_invitation(),
            "invite-retry" => self.workspace_controller.borrow_mut().retry_invitation(),
            "invite-cancel" => self.workspace_controller.borrow_mut().cancel_invitation(),
            "invite-new" => self
                .workspace_controller
                .borrow_mut()
                .invitations
                .new_invitation(),
            "invite-previous" => self
                .workspace_controller
                .borrow_mut()
                .invitations
                .next_retained(),
            "invite-copy" => {
                let copied = draft
                    .with_code(koru_editor::clipboard::put_system_text)
                    .unwrap_or(false);
                self.workspace_share.as_mut().unwrap().invite_copied = copied;
            }
            _ => return,
        }
        if matches!(
            part,
            "invite-editor"
                | "invite-viewer"
                | "invite-admin"
                | "invite-one"
                | "invite-open"
                | "invite-day"
                | "invite-week"
                | "invite-month"
        ) {
            self.workspace_controller
                .borrow_mut()
                .invitations
                .options(options);
        }
        if matches!(part, "invite-new" | "invite-previous") {
            self.workspace_controller.borrow_mut().open_invitation();
            self.workspace_share.as_mut().unwrap().invite_scroll = 0.;
        }
        self.workspace_share.as_mut().unwrap().invite_focus = if matches!(
            part,
            "invite-create" | "invite-retry" | "invite-cancel" | "invite-new" | "invite-previous"
        ) {
            "invite-back"
        } else {
            control.part
        };
        self.arm_workspaces_poll();
    }

    pub(super) fn invitation_key(&mut self, key: &Key, mods: ModifiersState) {
        if *key == Key::Named(NamedKey::Escape) {
            self.invitation_action("invite-back");
            return;
        }
        let Some(draft) = self
            .workspace_controller
            .borrow()
            .invitations
            .active()
            .cloned()
        else {
            return;
        };
        let Some(share) = self.workspace_controller.borrow().sharing.active().cloned() else {
            return;
        };
        let controls: Vec<_> = choices(&draft, &share)
            .into_iter()
            .chain(actions(
                &draft,
                self.workspace_controller
                    .borrow()
                    .invitations
                    .retained_count(),
            ))
            .filter(|control| !control.disabled)
            .collect();
        let focus = self.workspace_share.as_ref().unwrap().invite_focus;
        if *key == Key::Named(NamedKey::Tab) && !controls.is_empty() {
            let current = controls
                .iter()
                .position(|control| control.part == focus)
                .unwrap_or(0);
            let next = if mods.shift_key() {
                (current + controls.len() - 1) % controls.len()
            } else {
                (current + 1) % controls.len()
            };
            let panel = self.workspace_share.as_mut().unwrap();
            panel.invite_focus = controls[next].part;
            if let Some((_, offset)) = panel
                .frame
                .as_ref()
                .and_then(|frame| frame.reveal(el::Key::surface(SURFACE, panel.invite_focus)))
            {
                panel.invite_scroll = offset;
            }
        } else if *key == Key::Named(NamedKey::Enter) || *key == Key::Named(NamedKey::Space) {
            self.invitation_action(focus);
        }
    }

    pub(in crate::mainview) fn invitation_scroll(&mut self, delta: MouseScrollDelta) {
        let pixels = match delta {
            MouseScrollDelta::LineDelta(_, y) => y * metrics::BUTTON_MIN.value,
            MouseScrollDelta::PixelDelta(position) => position.y as f32,
        };
        if let Some(panel) = self.workspace_share.as_mut() {
            let max = panel
                .frame
                .as_ref()
                .and_then(|frame| frame.scrollbar(el::Key::surface(SURFACE, "invite-scroll")))
                .map_or(0., |bar| bar.max_scroll);
            panel.invite_scroll = (panel.invite_scroll - pixels).clamp(0., max);
        }
    }
}
