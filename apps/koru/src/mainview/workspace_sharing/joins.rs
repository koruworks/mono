// SPDX-License-Identifier: MPL-2.0

//! Join uses the sharing modal's existing input, focus routing and panel scope.
//! The input is cleared after SDK handoff; display state contains no code.
use super::*;
use koru_api_client::{
    WorkspaceJoinPreview as Preview, WorkspaceJoinProblem as Problem, WorkspaceJoinState as State,
};
use koru_workspaces_ui::joins::Attempt;

#[cfg(test)]
mod tests;

const BODY: &str = "Join details";
pub(super) struct JoinPanel {
    profile: Option<koru_store_core::ProfileId>,
    name_input: bool,
    code_input: bool,
    input_error: bool,
    selected_match: usize,
    confirm_supersede: Option<koru_store_core::ids::WorkspaceAdoptionId>,
    observe_due: Option<Instant>,
    /// A completed rejoin asked this window's copy for its standing again
    /// (Q66), once: an open read-only copy turns editable for a writer.
    rejoin_rechecked: bool,
    pub(super) focus: &'static str,
}
impl JoinPanel {
    fn new(profile: Option<koru_store_core::ProfileId>) -> Self {
        Self {
            profile,
            name_input: false,
            code_input: true,
            input_error: false,
            selected_match: 0,
            confirm_supersede: None,
            observe_due: None,
            rejoin_rechecked: false,
            focus: "join-input",
        }
    }
}
/// `scope_refused`: this window's sharing probe answered no, so a
/// `forbidden` is a missing scope rather than an unconfirmed result.
/// `copy_present`: the invitation names a workspace already in this device's
/// catalog (any Profile's, in the Trash or not). Such a copy is either
/// rejoined (Q66: the preview says `rejoin`, and the message says what a
/// rejoin does) or refuses this Join for a reason the preview names (another
/// Profile's copy, a workspace shared again, a purged copy). The Store also
/// refuses an Accept that did not acknowledge a rejoin; with such a row
/// present, that refusal reads as the copy being in the way.
fn status(attempt: Option<&Attempt>, scope_refused: bool, copy_present: bool) -> Words {
    let Some(a) = attempt else {
        return Words::JoinCode;
    };
    if a.busy {
        return if a.sent() {
            Words::JoinLocalPending
        } else {
            Words::JoinPreview
        };
    }
    if let Some(error) = a.error {
        if scope_refused && error == koru_store_core::Code::Forbidden {
            return Words::SharingNotAllowedHere;
        }
        if copy_present && error == koru_store_core::Code::WorkspaceExists {
            return Words::JoinCopyPresent;
        }
        return if matches!(
            error,
            koru_store_core::Code::SchemaTooNew | koru_store_core::Code::SharedWorkspaceUnsupported
        ) {
            Words::JoinUnsupported
        } else {
            Words::JoinUnknown
        };
    }
    if a.sent() && a.status.is_none() {
        return Words::JoinUnknown;
    }
    match a.status.as_ref().map(|s| &s.state) {
        Some(State::Complete { .. }) => Words::JoinComplete,
        Some(State::NeedsCode { .. }) => Words::JoinResume,
        Some(State::NeedsSupersession { .. }) => Words::JoinSupersedeDisclosure,
        Some(State::Pending { .. } | State::RetryLocal { .. }) => Words::JoinLocalPending,
        Some(State::Cancelled | State::Superseded) => Words::JoinStopped,
        // The sharer closed the Join because this person is a member
        // already (the only closure that is not an expiry or a cancel): a
        // plain outcome, nothing to retry.
        Some(State::Refused {
            reason: Problem::MembershipChanged,
        }) => Words::JoinAlreadyMemberOutcome,
        Some(State::Refused { reason }) => refusal(*reason),
        None => match a.preview.as_ref() {
            Some(Preview::Refused { reason }) => refusal(*reason),
            Some(Preview::Ready {
                blocker: Some(Problem::NameRequired),
                ..
            }) => Words::SharingPublicName,
            Some(Preview::Ready {
                blocker: Some(reason),
                ..
            }) => refusal(*reason),
            // This device still counts the person a member: a current
            // member, or one removed without being told, whose Accept is a
            // rejoin. Both are said, truthfully.
            Some(Preview::Ready {
                rejoin: Some(rejoin),
                consent,
                ..
            }) if rejoin.member => match rejoin_words(consent.role) {
                Words::JoinRejoin => Words::JoinAlreadyMember,
                _ => Words::JoinAlreadyMemberViewer,
            },
            Some(Preview::Ready {
                rejoin: Some(_),
                consent,
                ..
            }) => rejoin_words(consent.role),
            Some(Preview::Ready { .. }) => Words::JoinAccept,
            None => Words::JoinCode,
        },
    }
}
fn refusal(reason: Problem) -> Words {
    match reason {
        Problem::Expired => Words::InvitationExpired,
        Problem::Cancelled => Words::InvitationCancelled,
        Problem::InvalidCode => Words::JoinInvalidCode,
        Problem::NameRequired => Words::SharingNameNeeded,
        Problem::UnsupportedBuild | Problem::UnsupportedPolicy => Words::JoinUnsupported,
        Problem::CopyPresent => Words::JoinCopyPresent,
        Problem::CopyInOtherProfile => Words::JoinCopyOtherProfile,
        Problem::CopySharedAgain => Words::JoinCopySharedAgain,
        Problem::CopyRemoved => Words::JoinCopyRemoved,
        _ => Words::JoinUnavailable,
    }
}
/// What a rejoin says before Accept (Q66): changes made away sync with a
/// role that may write, and wait while the person can only view.
fn rejoin_words(role: koru_api_client::MemberRole) -> Words {
    match role {
        koru_api_client::MemberRole::Owner
        | koru_api_client::MemberRole::Admin
        | koru_api_client::MemberRole::Editor => Words::JoinRejoin,
        _ => Words::JoinRejoinViewer,
    }
}
/// A status line as shown: the copy's Profile named where the words name it.
fn said(word: Words, copy_owner: Option<&str>) -> String {
    let text = words(word);
    if word == Words::JoinCopyOtherProfile {
        text.replace("{}", &public_text(copy_owner.unwrap_or("")))
    } else {
        text.to_string()
    }
}
fn button(part: &'static str, label: Words, disabled: bool) -> El {
    boxed(part)
        .fill()
        .h(metrics::BUTTON_MIN)
        .id(el::Key::surface(SURFACE, part))
        .name(label)
        .semantics(Role::Button)
        .hit()
        .focusable()
        .action(el::Action::Click)
        .disabled(disabled)
}
fn actions(
    panel: &JoinPanel,
    a: Option<&Attempt>,
    matching: bool,
) -> Vec<(&'static str, Words, bool)> {
    let busy = a.is_some_and(|a| a.busy);
    let mut actions = vec![("join-close", Words::ViewerClose, false)];
    if !panel.code_input {
        actions.push(("join-new", Words::JoinAnotherCode, false));
    }
    if panel.code_input {
        actions.push((
            "join-check",
            Words::JoinPreview,
            busy || panel.profile.is_none(),
        ));
    } else if panel.name_input {
        actions.push(("join-name", Words::JoinConfirmName, busy || !matching));
    } else if a.is_some_and(|a| a.may_accept()) {
        actions.push((
            "join-accept",
            if a.is_some_and(|a| a.sent()) {
                Words::CreationRetry
            } else {
                Words::JoinAccept
            },
            busy || !matching,
        ));
    }
    if a.is_some_and(|a| a.resumable().next().is_some()) {
        actions.push(("join-resume", Words::JoinResume, busy || !matching));
    }
    if !panel.code_input
        && a.is_some_and(|a| {
            !a.sent() && (a.error.is_some() || matches!(a.preview, Some(Preview::Refused { .. })))
        })
    {
        actions.push(("join-recheck", Words::CreationRetry, busy || !matching));
    }
    if a.is_some_and(|a| {
        matches!(
            a.status.as_ref().map(|s| &s.state),
            Some(State::Complete { .. })
        )
    }) {
        actions.push(("join-open", Words::ChipOpen, busy || !matching));
    }
    if a.is_some_and(|a| {
        matches!(
            a.status.as_ref().map(|s| &s.state),
            Some(State::NeedsSupersession { .. })
        )
    }) {
        let retained = match a.and_then(|a| a.status.as_ref()).map(|s| &s.state) {
            Some(State::NeedsSupersession {
                retained_operation, ..
            }) => Some(*retained_operation),
            _ => None,
        };
        actions.push((
            "join-supersede",
            if retained.is_some() && panel.confirm_supersede == retained {
                Words::JoinConfirmReplace
            } else {
                Words::JoinSupersede
            },
            busy || !matching,
        ));
    }
    if a.is_some_and(|a| a.completed_workspace().is_some()) {
        actions.push(("join-open-existing", Words::ChipOpen, busy || !matching));
    }
    actions
}

impl MainView {
    pub(in crate::mainview) fn start_workspace_join(&mut self) {
        let controller = self.workspace_controller.borrow();
        let current = self
            .current_profile_id()
            .map(crate::manage::workspaces::catalog_profile);
        let profile = current
            .filter(|id| controller.profiles().iter().any(|p| p.id == *id))
            .or_else(|| match controller.profiles() {
                [only] => Some(only.id),
                _ => None,
            });
        drop(controller);
        let mut panel = SharePanel::new(&mut self.engine, String::new());
        panel.input = TextInput::with_text(&mut self.engine, theme::role::row(), "").secret();
        panel.joining = Some(JoinPanel::new(profile));
        self.workspace_share = Some(panel);
    }
    pub(in crate::mainview) fn maintain_join(&mut self, now: Instant) -> bool {
        if !self.sharing_is_top() {
            return false;
        }
        let (attempt, _, matching) = self.join_snapshot();
        let Some(panel) = self.workspace_share.as_mut() else {
            return false;
        };
        let Some(join) = panel.joining.as_mut() else {
            return false;
        };
        // A completed rejoin: this window's copy of the workspace, open
        // read-only, asks the Store for its standing again (Q66), once.
        let rejoined = attempt
            .as_ref()
            .and_then(|a| match (&a.preview, &a.status) {
                (
                    Some(Preview::Ready {
                        rejoin: Some(_), ..
                    }),
                    Some(status),
                ) => match status.state {
                    State::Complete { workspace } => Some(workspace),
                    _ => None,
                },
                _ => None,
            });
        if let Some(workspace) = rejoined
            && !join.rejoin_rechecked
        {
            join.rejoin_rechecked = true;
            self.ask_pane(koru_workspace_host::PaneRequest::RecheckSharing(
                WorkspaceId::from_uuid(workspace.as_uuid()),
            ));
            return true;
        }
        let pending = matching
            && attempt.as_ref().is_some_and(|a| {
                !a.busy
                    && matches!(
                        a.status.as_ref().map(|s| &s.state),
                        Some(State::Pending { .. })
                    )
            });
        if !pending {
            join.observe_due = None;
            return false;
        }
        let due = *join
            .observe_due
            .get_or_insert(now + std::time::Duration::from_secs(2));
        if now < due {
            self.workspaces_poll_due = Some(self.workspaces_poll_due.map_or(due, |d| d.min(due)));
            return false;
        }
        join.observe_due = Some(now + std::time::Duration::from_secs(2));
        self.workspace_controller.borrow_mut().observe_join();
        true
    }
    fn join_snapshot(&self) -> (Option<Attempt>, String, bool) {
        let controller = self.workspace_controller.borrow();
        let profile = self
            .workspace_share
            .as_ref()
            .and_then(|p| p.joining.as_ref())
            .and_then(|j| j.profile);
        let name = controller
            .profiles()
            .iter()
            .find(|p| Some(p.id) == profile)
            .map_or(String::new(), |p| p.name.clone());
        (
            controller.joins.active().cloned(),
            name,
            controller.joins.profile_matches()
                && profile.is_some_and(|id| controller.profiles().iter().any(|p| p.id == id)),
        )
    }
    fn join_retained_count(&self) -> usize {
        let controller = self.workspace_controller.borrow();
        let active = controller.joins.active().map(|a| a.operation);
        controller
            .joins
            .retained()
            .filter(|a| Some(a.operation) != active)
            .count()
    }
    /// Whether the workspace this Join names is already in this device's
    /// catalog, under any Profile and whether or not it is in the Trash: the
    /// Join's catalog step refuses any such row.
    pub(super) fn join_copy_present(&self, a: Option<&Attempt>) -> bool {
        let Some(a) = a else {
            return false;
        };
        let named = match (&a.preview, &a.status) {
            (Some(Preview::Ready { consent, .. }), _) => Some(consent.workspace),
            (_, Some(status)) => Some(status.target_workspace),
            _ => None,
        };
        named.is_some_and(|workspace| self.workspace_controller.borrow().row(workspace).is_some())
    }
    /// The name of the Profile holding this device's copy of the workspace the
    /// Join names, for a refusal that names it.
    pub(super) fn join_copy_owner(&self, a: Option<&Attempt>) -> Option<String> {
        let a = a?;
        let named = match (&a.preview, &a.status) {
            (Some(Preview::Ready { consent, .. }), _) => consent.workspace,
            (_, Some(status)) => status.target_workspace,
            _ => return None,
        };
        let controller = self.workspace_controller.borrow();
        let owner = controller.row(named)?.owner;
        controller
            .profiles()
            .iter()
            .find(|p| p.id == owner)
            .map(|p| p.name.clone())
    }
    fn join_pinned_label(&self, a: Option<&Attempt>) -> Option<String> {
        let profile = a?.profile;
        let controller = self.workspace_controller.borrow();
        let name = &controller.profiles().iter().find(|p| p.id == profile)?.name;
        Some(words(Words::JoinPinnedProfile).replace("{}", &public_text(name)))
    }
    pub(super) fn draw_join(&mut self, canvas: &mut Scene, root: Affine) {
        let (attempt, name, matching) = self.join_snapshot();
        let pinned = self.join_pinned_label(attempt.as_ref());
        let retained = self.join_retained_count();
        let scope_refused = self.sharing_scope_refused();
        let copy_present = self.join_copy_present(attempt.as_ref());
        let copy_owner = self.join_copy_owner(attempt.as_ref());
        let panel = self.workspace_share.as_mut().unwrap();
        panel.scope_refused = scope_refused;
        panel.join_copy_present = copy_present;
        panel.join_copy_owner = copy_owner;
        let join = panel.joining.as_mut().unwrap();
        let needs_name = attempt.as_ref().is_some_and(|a| {
            !a.sent()
                && matches!(
                    a.preview,
                    Some(Preview::Ready {
                        blocker: Some(Problem::NameRequired),
                        ..
                    })
                )
        });
        if needs_name && !join.name_input && !join.code_input {
            join.name_input = true;
            join.focus = "join-input";
            panel.input = TextInput::with_text(&mut self.engine, theme::role::row(), "");
        } else if join.name_input && !needs_name && attempt.as_ref().is_some_and(|a| !a.busy) {
            join.name_input = false;
            panel.input.set_text(&mut self.engine, "");
            join.focus = "join-accept";
        }
        let pad = Space::S4.px(theme::Profile::Desktop);
        let gap = Space::S3.px(theme::Profile::Desktop);
        let count = actions(join, attempt.as_ref(), matching).len() as f32;
        let body_height =
            (self.viewport.1 - pad * 4. - count * (metrics::BUTTON_MIN.value + gap)).max(1.);
        let tree = panel.join_tree(
            attempt.as_ref(),
            &name,
            pinned.as_deref(),
            retained,
            matching,
            body_height,
        );
        let w = koru_ui::prompt::KoruPrompt::<()>::WIDTH.min((self.viewport.0 - pad * 2.).max(1.));
        let provisional = tree.layout(
            &mut self.engine,
            &mut panel.cache,
            Rect::new(0., 0., w, self.viewport.1),
            FrameCx::root(),
        );
        let h = (provisional
            .nodes
            .iter()
            .filter(|n| n.parent == Some(0))
            .map(|n| n.rect.y + n.rect.h)
            .fold(0f32, f32::max)
            + pad)
            .min((self.viewport.1 - pad).max(1.));
        let rect = Rect::new(
            (self.viewport.0 - w) * 0.5,
            ((self.viewport.1 - h) * 0.5).max(0.),
            w,
            h,
        );
        let frame = tree.layout(&mut self.engine, &mut panel.cache, rect, FrameCx::root());
        panel.share_scroll = panel.share_scroll.clamp(
            0.,
            frame
                .scrollbar(el::Key::surface(SURFACE, "join-scroll"))
                .map_or(0., |b| b.max_scroll),
        );
        let _scope = scene::floating_panel_scope(
            canvas,
            root,
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            &scene::Panel::popover(koru_ui::prompt::KoruPrompt::<()>::RADIUS),
        );
        frame.paint(&tree, canvas, root, &mut self.engine);
        let join = panel.joining.as_ref().unwrap();
        let controls = actions(join, attempt.as_ref(), matching);
        frame.paint_host(&tree, canvas, root, |node, canvas, root| {
            if node.name == INPUT {
                panel.input.draw(
                    canvas,
                    root,
                    &mut self.engine,
                    node.rect,
                    InputStyle::form(join.focus == "join-input"),
                    None,
                    join.focus == "join-input",
                );
            } else if node.name == "Public avatar" {
                if let Some(Preview::Ready {
                    member: Some(member),
                    ..
                }) = attempt.as_ref().and_then(|a| a.preview.as_ref())
                {
                    draw_person(
                        canvas,
                        root,
                        &mut self.engine,
                        node.rect,
                        &member.name,
                        member.icon.as_deref(),
                        member.color.as_deref(),
                        words(Words::SharingPublicName),
                    );
                }
            } else if let Some((_, label, disabled)) =
                controls.iter().find(|(part, _, _)| *part == node.name)
            {
                let button = ActionButton::new(words(*label), ActionStyle::Secondary, None);
                if *disabled {
                    button.draw_disabled(canvas, root, &mut self.engine, node.rect);
                } else {
                    button.draw_focused(
                        canvas,
                        root,
                        &mut self.engine,
                        node.rect,
                        false,
                        join.focus == node.name,
                    );
                }
            } else if node.name == "join-profile"
                || node.name == "join-previous"
                || node.name == "join-more"
                || node.name == "join-retained"
            {
                let label = if node.name == "join-profile" {
                    Words::JoinChooseProfile
                } else if node.name == "join-retained" {
                    Words::JoinReview
                } else if node.name == "join-more" {
                    Words::JoinMore
                } else {
                    Words::InvitationReview
                };
                let button = ActionButton::new(words(label), ActionStyle::Secondary, None);
                if node.disabled {
                    button.draw_disabled(canvas, root, &mut self.engine, node.rect);
                } else {
                    button.draw_focused(
                        canvas,
                        root,
                        &mut self.engine,
                        node.rect,
                        false,
                        join.focus == node.name,
                    );
                }
            }
        });
        panel.frame = Some(frame);
    }
    pub(super) fn join_accepts_text(&self) -> bool {
        self.sharing_is_top()
            && self
                .workspace_share
                .as_ref()
                .and_then(|p| p.joining.as_ref())
                .is_some_and(|j| j.focus == "join-input" && (j.code_input || j.name_input))
            && !self
                .workspace_controller
                .borrow()
                .joins
                .active()
                .is_some_and(|a| a.busy)
    }
    pub(super) fn join_paste(&mut self, text: &str) -> bool {
        if self.join_accepts_text() {
            let panel = self.workspace_share.as_mut().unwrap();
            let limit = if panel.input.has_selection() {
                4096
            } else {
                2048
            };
            if text.len() <= 2048
                && panel.input.raw_text().len().saturating_add(text.len()) <= limit
            {
                panel.input.begin_composition(&mut self.engine);
                panel.input.commit_composition(&mut self.engine, text);
                panel.joining.as_mut().unwrap().input_error = panel.input.raw_text().len() > 2048;
            } else {
                panel.input.set_text(&mut self.engine, "");
                panel.joining.as_mut().unwrap().input_error = true;
            }
        }
        true
    }
    pub(super) fn join_action(&mut self, part: &'static str) {
        let (attempt, _, matching) = self.join_snapshot();
        let join = self
            .workspace_share
            .as_ref()
            .unwrap()
            .joining
            .as_ref()
            .unwrap();
        if let Some((_, _, true)) = actions(join, attempt.as_ref(), matching)
            .into_iter()
            .find(|(p, _, _)| *p == part)
        {
            return;
        }
        match part {
            "join-close" => self.close_workspace_sharing(),
            "join-new" => {
                self.workspace_controller.borrow_mut().joins.close();
                let panel = self.workspace_share.as_mut().unwrap();
                let profile = panel.joining.as_ref().unwrap().profile;
                panel.joining = Some(JoinPanel::new(profile));
                panel.input =
                    TextInput::with_text(&mut self.engine, theme::role::row(), "").secret();
                panel.share_scroll = 0.;
            }
            "join-profile" => {
                if attempt.as_ref().is_some_and(|a| a.busy) {
                    return;
                }
                let controller = self.workspace_controller.borrow();
                let profiles = controller.profiles();
                let next = profiles
                    .iter()
                    .position(|p| Some(p.id) == join.profile)
                    .map_or(0, |i| (i + 1) % profiles.len().max(1));
                let profile = profiles.get(next).map(|p| p.id);
                drop(controller);
                self.workspace_share
                    .as_mut()
                    .unwrap()
                    .joining
                    .as_mut()
                    .unwrap()
                    .profile = profile;
                if let Some(profile) = profile {
                    self.workspace_controller
                        .borrow_mut()
                        .joins
                        .select_profile(profile);
                }
            }
            "join-check" => {
                if self
                    .workspace_share
                    .as_ref()
                    .unwrap()
                    .input
                    .raw_text()
                    .len()
                    > 2048
                {
                    self.workspace_share
                        .as_mut()
                        .unwrap()
                        .joining
                        .as_mut()
                        .unwrap()
                        .input_error = true;
                    return;
                }
                let Some(profile) = join.profile else {
                    return;
                };
                let text = self.workspace_share.as_ref().unwrap().input.value();
                let result = self
                    .workspace_controller
                    .borrow_mut()
                    .joins
                    .paste(profile, text);
                if result.is_ok() {
                    let panel = self.workspace_share.as_mut().unwrap();
                    panel.input.set_text(&mut self.engine, "");
                    panel.input.conceal();
                    panel.joining.as_mut().unwrap().code_input = false;
                    panel.joining.as_mut().unwrap().input_error = false;
                    panel.joining.as_mut().unwrap().focus = "join-close";
                    self.workspace_controller.borrow_mut().preview_join();
                } else {
                    self.workspace_share
                        .as_mut()
                        .unwrap()
                        .joining
                        .as_mut()
                        .unwrap()
                        .input_error = true;
                }
            }
            "join-name" => {
                let name = self.workspace_share.as_ref().unwrap().input.value();
                self.workspace_controller
                    .borrow_mut()
                    .confirm_join_name(name);
            }
            "join-accept" => self.workspace_controller.borrow_mut().accept_join(),
            "join-recheck" => self.workspace_controller.borrow_mut().preview_join(),
            "join-open" => {
                if let Some(State::Complete { workspace }) = attempt
                    .as_ref()
                    .and_then(|a| a.status.as_ref())
                    .map(|s| &s.state)
                {
                    let workspace = crate::manage::workspaces::app_workspace(*workspace);
                    if self.open_workspace(workspace) {
                        self.close_workspace_sharing();
                    }
                }
            }
            "join-supersede" => {
                let Some(State::NeedsSupersession {
                    retained_operation, ..
                }) = attempt
                    .as_ref()
                    .and_then(|a| a.status.as_ref())
                    .map(|s| &s.state)
                else {
                    return;
                };
                if join.confirm_supersede == Some(*retained_operation) {
                    self.workspace_controller.borrow_mut().supersede_join();
                } else {
                    self.workspace_share
                        .as_mut()
                        .unwrap()
                        .joining
                        .as_mut()
                        .unwrap()
                        .confirm_supersede = Some(*retained_operation);
                }
            }
            "join-open-existing" => {
                if let Some(workspace) = attempt.as_ref().and_then(|a| a.completed_workspace()) {
                    if self.open_workspace(crate::manage::workspaces::app_workspace(workspace)) {
                        self.close_workspace_sharing();
                    }
                }
            }
            "join-retained" => {
                let controller = self.workspace_controller.borrow();
                let current = controller.joins.active().map(|a| a.operation);
                let earlier = controller.joins.retained().collect::<Vec<_>>();
                let index = earlier
                    .iter()
                    .position(|a| Some(a.operation) == current)
                    .map_or(0, |i| (i + 1) % earlier.len().max(1));
                let Some(choice) = earlier.get(index) else {
                    return;
                };
                let (operation, profile) = (choice.operation, choice.profile);
                drop(controller);
                self.workspace_controller
                    .borrow_mut()
                    .joins
                    .select_attempt(operation);
                let panel = self.workspace_share.as_mut().unwrap();
                let mut next = JoinPanel::new(Some(profile));
                next.code_input = false;
                next.focus = "join-close";
                panel.joining = Some(next);
                panel.input.set_text(&mut self.engine, "");
                panel.share_scroll = 0.;
            }
            "join-previous" => {
                let panel = self.workspace_share.as_mut().unwrap();
                let join = panel.joining.as_mut().unwrap();
                join.selected_match = join.selected_match.saturating_add(1);
                join.focus = "join-resume";
            }
            "join-resume" => {
                let Some(a) = attempt else {
                    return;
                };
                let Some(status) = a
                    .resumable()
                    .nth(join.selected_match % a.resumable().count().max(1))
                else {
                    return;
                };
                if self
                    .workspace_controller
                    .borrow_mut()
                    .joins
                    .resume_saved(status)
                    .is_ok()
                {
                    let panel = self.workspace_share.as_mut().unwrap();
                    panel.input.set_text(&mut self.engine, "");
                    panel.joining.as_mut().unwrap().code_input = false;
                    panel.joining.as_mut().unwrap().focus = "join-close";
                    self.workspace_controller.borrow_mut().accept_join();
                }
            }
            "join-more" => self.workspace_controller.borrow_mut().discover_more_joins(),
            _ => {}
        }
        self.arm_workspaces_poll();
    }
    pub(super) fn join_mouse_down(&mut self, x: f32, y: f32) {
        let panel = self.workspace_share.as_mut().unwrap();
        panel.share_scroll_grab = None;
        let hit = panel.frame.as_ref().and_then(|f| f.hit_at(x, y));
        if let Some(hit) = hit {
            if hit.part == "join-scroll" {
                if let Some(bar) = panel
                    .frame
                    .as_ref()
                    .and_then(|f| f.scrollbar(el::Key::surface(SURFACE, "join-scroll")))
                {
                    let grab = bar.grab_at(x, y);
                    panel.share_scroll_grab = Some(grab);
                    panel.share_scroll = bar.scroll_for_pointer(y, grab);
                }
                return;
            }
            panel.joining.as_mut().unwrap().focus = hit.part;
            if hit.part == "join-input" {
                if let Some(rect) = panel.frame.as_ref().and_then(|f| f.rect_of(INPUT)) {
                    panel.input.click(&mut self.engine, rect, x, y);
                }
            } else {
                self.join_action(hit.part);
            }
        }
    }
    pub(super) fn join_key(&mut self, key: &Key, text: Option<&str>, mods: ModifiersState) {
        let retained = self.join_retained_count();
        if *key == Key::Named(NamedKey::Escape) {
            self.close_workspace_sharing();
            return;
        }
        if matches!(key, Key::Named(NamedKey::PageUp | NamedKey::PageDown)) {
            let direction = if *key == Key::Named(NamedKey::PageDown) {
                -1.
            } else {
                1.
            };
            self.join_scroll(MouseScrollDelta::PixelDelta(
                winit::dpi::PhysicalPosition::new(0., direction * 120.),
            ));
            return;
        }
        let (attempt, _, matching) = self.join_snapshot();
        let panel = self.workspace_share.as_mut().unwrap();
        let join = panel.joining.as_mut().unwrap();
        if *key == Key::Named(NamedKey::Tab) {
            let mut parts = Vec::new();
            if !attempt.as_ref().is_some_and(|a| a.busy) {
                parts.push("join-profile");
            }
            if (join.code_input || join.name_input) && !attempt.as_ref().is_some_and(|a| a.busy) {
                parts.push("join-input");
            }
            if attempt
                .as_ref()
                .is_some_and(|a| a.resumable().next().is_some() && !a.busy)
            {
                parts.push("join-previous");
            }
            if attempt
                .as_ref()
                .is_some_and(|a| a.discovery_next.is_some() && !a.busy)
            {
                parts.push("join-more");
            }
            if retained > 0 {
                parts.push("join-retained");
            }
            parts.extend(
                actions(join, attempt.as_ref(), matching)
                    .into_iter()
                    .filter(|(_, _, d)| !*d)
                    .map(|(p, _, _)| p),
            );
            let index = parts.iter().position(|p| *p == join.focus).unwrap_or(0);
            join.focus = parts[if mods.shift_key() {
                (index + parts.len() - 1) % parts.len()
            } else {
                (index + 1) % parts.len()
            }];
            if let Some((_, offset)) = panel
                .frame
                .as_ref()
                .and_then(|f| f.reveal(el::Key::surface(SURFACE, join.focus)))
            {
                panel.share_scroll = offset;
            }
        } else if *key == Key::Named(NamedKey::Enter) && join.focus != "join-input" {
            let part = join.focus;
            self.join_action(part);
        } else if self.join_accepts_text() {
            self.workspace_share
                .as_mut()
                .unwrap()
                .input
                .key(&mut self.engine, key, text, mods);
        }
    }
    pub(super) fn join_scroll(&mut self, delta: MouseScrollDelta) {
        let amount = match delta {
            MouseScrollDelta::LineDelta(_, y) => y * metrics::BUTTON_MIN.value,
            MouseScrollDelta::PixelDelta(p) => p.y as f32,
        };
        if let Some(panel) = self.workspace_share.as_mut() {
            panel.share_scroll = (panel.share_scroll - amount).max(0.);
        }
    }
    pub(super) fn join_semantics(
        &self,
        cx: &super::super::accessibility::Shell,
    ) -> Option<koru_workspace_host::accessibility::SemanticNode> {
        use koru_workspace_host::accessibility::{ControlPart, SemanticNode};
        let panel = self.workspace_share.as_ref()?;
        let join = panel.joining.as_ref()?;
        let (attempt, name, matching) = self.join_snapshot();
        let occurrence = |part| cx.instance(SURFACE, panel.instance, ControlPart::new(part));
        let mut children = Vec::new();
        if let Some(frame) = &panel.frame {
            let mut controls = actions(join, attempt.as_ref(), matching);
            controls.push((
                "join-profile",
                Words::JoinChooseProfile,
                attempt.as_ref().is_some_and(|a| a.busy),
            ));
            if attempt
                .as_ref()
                .is_some_and(|a| a.resumable().next().is_some())
            {
                controls.push((
                    "join-previous",
                    Words::InvitationReview,
                    attempt.as_ref().is_some_and(|a| a.busy),
                ));
            }
            if attempt.as_ref().is_some_and(|a| a.discovery_next.is_some()) {
                controls.push((
                    "join-more",
                    Words::JoinMore,
                    attempt.as_ref().is_some_and(|a| a.busy),
                ));
            }
            if self.join_retained_count() > 0 {
                controls.push(("join-retained", Words::JoinReview, false));
            }
            for (part, label, disabled) in controls {
                if let Some(bounds) = frame.rect_of(part) {
                    children.push(
                        SemanticNode::new(occurrence(part), accesskit::Role::Button)
                            .with_label(words(label))
                            .with_bounds(bounds)
                            .with_actions([accesskit::Action::Click, accesskit::Action::Focus])
                            .disabled(disabled),
                    );
                }
            }
            if (join.code_input || join.name_input)
                && let Some(bounds) = frame.rect_of(INPUT)
            {
                let node = SemanticNode::new(occurrence("join-input"), accesskit::Role::TextInput)
                    .with_label(words(if join.name_input {
                        Words::SharingPublicName
                    } else {
                        Words::JoinCode
                    }))
                    .with_bounds(bounds)
                    .with_actions([accesskit::Action::Focus, accesskit::Action::SetValue])
                    .disabled(attempt.as_ref().is_some_and(|a| a.busy));
                // Bearer text is never an AT status/value or inspector property.
                children.push(if join.name_input {
                    node.with_value(panel.input.value())
                } else {
                    node
                });
            }
        }
        let mut label = format!(
            "{}. {}. {}",
            words(Words::JoinWorkspace),
            public_text(&name),
            words(if join.input_error {
                if join.name_input {
                    Words::SharingNameNeeded
                } else {
                    Words::JoinInvalidCode
                }
            } else if matching || attempt.is_none() {
                status(
                    attempt.as_ref(),
                    self.sharing_scope_refused(),
                    self.join_copy_present(attempt.as_ref()),
                )
            } else {
                Words::SharingProfileChanged
            })
        );
        if let Some(owner) = self.join_copy_owner(attempt.as_ref()) {
            label = label.replace("{}", &public_text(&owner));
        }
        if !matching && let Some(pinned) = self.join_pinned_label(attempt.as_ref()) {
            label.push_str(&format!(". {pinned}"));
        }
        if let Some(Preview::Ready {
            workspace_name,
            inviter_name,
            consent,
            member,
            ..
        }) = attempt.as_ref().and_then(|a| a.preview.as_ref())
        {
            label.push_str(&format!(
                ". {}. {}. {}",
                public_text(workspace_name),
                public_text(inviter_name.as_deref().unwrap_or("")),
                words(Words::JoinDisclosure)
            ));
            if let Some(role) = role(consent.role) {
                label.push_str(&format!(". {}", words(role)));
            }
            if let Some(member) = member {
                label.push_str(&format!(
                    ". {}: {}",
                    words(Words::SharingPublicName),
                    public_text(&member.name)
                ));
            }
            if let Some(date) = chrono::DateTime::from_timestamp_millis(consent.expires_at_ms) {
                label.push_str(&format!(
                    ". {}: {}",
                    words(Words::InvitationExpiry),
                    date.with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M %Z")
                ));
            }
            label.push_str(&format!(". {}", words(Words::InvitationForwarding)));
        }
        Some(
            SemanticNode::new(occurrence("dialog"), accesskit::Role::Dialog)
                .with_label(label)
                .with_bounds(panel.frame.as_ref()?.rect_of(SURFACE)?)
                .with_children(children),
        )
    }
    pub(super) fn revise_join(&self, rev: &mut koru_workspace_host::accessibility::Revision) {
        if let Some(panel) = &self.workspace_share
            && let Some(join) = &panel.joining
        {
            rev.u64(panel.instance)
                .f32(panel.share_scroll)
                .str(join.focus)
                .bool(join.code_input)
                .bool(join.input_error)
                .str(&format!("{:?}", join.confirm_supersede))
                .u64(self.join_retained_count() as u64)
                .bool(join.name_input)
                .u64(panel.input.raw_text().len() as u64);
            if join.name_input {
                rev.str(panel.input.raw_text());
            }
            let (attempt, name, matching) = self.join_snapshot();
            if let Some(pinned) = self.join_pinned_label(attempt.as_ref()) {
                rev.str(&pinned);
            }
            rev.str(&name).bool(matching).str(words(status(
                attempt.as_ref(),
                self.sharing_scope_refused(),
                self.join_copy_present(attempt.as_ref()),
            )));
            if let Some(a) = attempt {
                rev.bool(a.busy)
                    .u64(a.matches.len() as u64)
                    .u64(join.selected_match as u64)
                    .bool(a.discovery_next.is_some());
                if let Some(Preview::Ready {
                    workspace_name,
                    inviter_name,
                    consent,
                    member,
                    ..
                }) = &a.preview
                {
                    rev.str(workspace_name)
                        .str(inviter_name.as_deref().unwrap_or(""))
                        .str(&format!("{:?}", consent));
                    if let Some(member) = member {
                        rev.str(&member.name)
                            .str(member.color.as_deref().unwrap_or(""));
                    }
                }
                rev.str(&format!("{:?}", a.status));
            }
        }
    }
    pub(super) fn join_accessibility_action(
        &mut self,
        target: koru_workspace_host::accessibility::Occurrence,
        action: accesskit::Action,
        data: Option<&accesskit::ActionData>,
    ) -> bool {
        use koru_workspace_host::accessibility::ControlPart;
        let (attempt, _, matching) = self.join_snapshot();
        let panel = self.workspace_share.as_mut().unwrap();
        let join = panel.joining.as_mut().unwrap();
        let mut parts = actions(join, attempt.as_ref(), matching)
            .into_iter()
            .map(|(p, _, _)| p)
            .collect::<Vec<_>>();
        parts.extend([
            "join-profile",
            "join-previous",
            "join-more",
            "join-retained",
        ]);
        if join.code_input || join.name_input {
            parts.push("join-input");
        }
        let Some(part) = parts
            .into_iter()
            .find(|part| target.part == ControlPart::new(part))
        else {
            return false;
        };
        if action == accesskit::Action::Focus {
            join.focus = part;
            if let Some((_, offset)) = panel
                .frame
                .as_ref()
                .and_then(|f| f.reveal(el::Key::surface(SURFACE, part)))
            {
                panel.share_scroll = offset;
            }
            return true;
        }
        if part == "join-input" && action == accesskit::Action::SetValue {
            if attempt.as_ref().is_some_and(|a| a.busy) {
                return false;
            }
            if let Some(accesskit::ActionData::Value(value)) = data
                && value.len() <= 2048
            {
                panel.input.set_text(&mut self.engine, value);
                panel.joining.as_mut().unwrap().input_error = false;
            } else if matches!(data, Some(accesskit::ActionData::Value(_))) {
                panel.input.set_text(&mut self.engine, "");
                panel.joining.as_mut().unwrap().input_error = true;
            }
            return true;
        }
        if action == accesskit::Action::Click {
            self.join_action(part);
            return true;
        }
        false
    }
}
impl SharePanel {
    fn join_tree(
        &self,
        a: Option<&Attempt>,
        profile_name: &str,
        pinned: Option<&str>,
        retained: usize,
        matching: bool,
        height: f32,
    ) -> El {
        let panel = self.joining.as_ref().unwrap();
        let mut body = col("Join content")
            .gap(Space::S3)
            .child(text(words(Words::JoinWorkspace)).role(roles::UI).wrap())
            .child(
                text(words(Words::JoinChooseProfile))
                    .role(roles::HINT)
                    .wrap(),
            )
            .child(text(public_text(profile_name)).role(roles::UI).wrap())
            .child(button(
                "join-profile",
                Words::JoinChooseProfile,
                a.is_some_and(|a| a.busy),
            ));
        if !matching && let Some(pinned) = pinned {
            body = body.child(text(pinned).role(roles::HINT).wrap());
        }
        if panel.code_input || panel.name_input {
            let label = if panel.name_input {
                Words::SharingPublicName
            } else {
                Words::JoinCode
            };
            body = body
                .child(text(words(label)).role(roles::HINT).wrap())
                .child(
                    boxed(INPUT)
                        .h(metrics::BUTTON_MIN)
                        .id(el::Key::surface(SURFACE, "join-input"))
                        .semantics(Role::Group)
                        .name(label)
                        .hit()
                        .focusable()
                        .action(el::Action::Focus)
                        .disabled(a.is_some_and(|a| a.busy)),
                );
        }
        if let Some(a) = a {
            if let Some(Preview::Ready {
                workspace_name,
                inviter_name,
                consent,
                member,
                ..
            }) = &a.preview
            {
                body = body.child(text(public_text(workspace_name)).role(roles::UI).wrap());
                body = body.child(
                    text(words(match consent.mode {
                        koru_api_client::InvitationMode::OneOff => Words::InvitationOneOff,
                        koru_api_client::InvitationMode::Open => Words::InvitationOpen,
                    }))
                    .role(roles::HINT),
                );
                if let Some(date) = chrono::DateTime::from_timestamp_millis(consent.expires_at_ms) {
                    body = body.child(
                        text(format!(
                            "{}: {}",
                            words(Words::InvitationExpiry),
                            date.with_timezone(&chrono::Local)
                                .format("%Y-%m-%d %H:%M %Z")
                        ))
                        .role(roles::HINT)
                        .wrap(),
                    );
                }
                if let Some(name) = inviter_name {
                    body = body.child(text(public_text(name)).role(roles::HINT).wrap());
                }
                if let Some(role) = role(consent.role) {
                    body = body.child(text(words(role)).role(roles::HINT));
                }
                if let Some(member) = member {
                    body = body.child(person(
                        &member.name,
                        Some(Words::SharingPublicName),
                        el::Key::surface(SURFACE, "join-person"),
                        el::Key::surface(SURFACE, "join-avatar"),
                    ));
                }
                body = body
                    .child(text(words(Words::JoinDisclosure)).role(roles::HINT).wrap())
                    .child(
                        text(words(Words::InvitationForwarding))
                            .role(roles::HINT)
                            .wrap(),
                    );
            }
            if a.resumable().next().is_some() {
                let count = a.resumable().count();
                body = body.child(
                    text(format!(
                        "{} ({}/{})",
                        words(Words::InvitationReview),
                        panel.selected_match % count + 1,
                        count
                    ))
                    .role(roles::HINT)
                    .wrap(),
                );
                body = body
                    .child(text(words(Words::JoinResume)).role(roles::HINT).wrap())
                    .child(button("join-previous", Words::InvitationReview, a.busy));
            }
            if a.discovery_next.is_some() {
                body = body.child(button("join-more", Words::JoinMore, a.busy));
            }
        }
        body = body.child(
            text(said(
                if panel.input_error {
                    if panel.name_input {
                        Words::SharingNameNeeded
                    } else {
                        Words::JoinInvalidCode
                    }
                } else if matching || a.is_none() {
                    status(a, self.scope_refused, self.join_copy_present)
                } else {
                    Words::SharingProfileChanged
                },
                self.join_copy_owner.as_deref(),
            ))
            .role(roles::HINT)
            .wrap(),
        );
        if a.is_some_and(|a| {
            !a.sent()
                && matches!(
                    a.preview,
                    Some(Preview::Ready {
                        rejoin: Some(koru_api_client::WorkspaceRejoin { trashed: true, .. }),
                        blocker: None,
                        ..
                    })
                )
        }) {
            body = body.child(
                text(words(Words::JoinRejoinTrashed))
                    .role(roles::HINT)
                    .wrap(),
            );
        }
        // The Store knows this copy holds typing set aside when access was
        // lost: a rejoin does not send it, and the panel says so.
        if a.is_some_and(|a| {
            !a.sent()
                && matches!(
                    a.preview,
                    Some(Preview::Ready {
                        rejoin: Some(koru_api_client::WorkspaceRejoin {
                            set_aside: true,
                            member: false,
                            ..
                        }),
                        blocker: None,
                        ..
                    })
                )
        }) {
            body = body.child(
                text(words(Words::JoinRejoinSetAside))
                    .role(roles::HINT)
                    .wrap(),
            );
        }
        if retained > 0 {
            body = body.child(button("join-retained", Words::JoinReview, false));
        }
        if panel.confirm_supersede.is_some() {
            body = body.child(
                text(words(Words::JoinSupersedeDisclosure))
                    .role(roles::HINT)
                    .wrap(),
            );
        }
        let mut tree = col(SURFACE)
            .id(el::Key::surface(SURFACE, "dialog"))
            .name(Words::JoinWorkspace)
            .semantics(Role::Group)
            .pad(Space::S4)
            .gap(Space::S3)
            .child(
                el::scroll_y(BODY)
                    .id(el::Key::surface(SURFACE, "join-scroll"))
                    .max_h(el::Length::Runtime(height, "available join body height"))
                    .offset(self.share_scroll)
                    .scrollbar()
                    .child(body),
            );
        for (part, label, disabled) in actions(panel, a, matching) {
            tree = tree.child(button(part, label, disabled));
        }
        tree
    }
}
