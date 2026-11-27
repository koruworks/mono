// SPDX-License-Identifier: MPL-2.0

//! What the Share panel offers for each member, and the words for it.
//!
//! The offer comes from the same rule functions the Store's membership model
//! uses (`koru_store_core::collaboration`), applied to the roles the Store
//! stated in this panel's sharing status, so the panel never offers what the
//! Store would refuse for these roles. The Store still decides: a role that
//! changed since the status was read is refused there, with its rule.
use koru_api_client::{
    MemberAction, MemberChangeOutcome, MemberRefusal, MemberRole, WorkspaceMember, WorkspaceSharing,
};
use koru_i18n::Key as Words;
use koru_store_core::collaboration::{Role, can_leave, can_manage_member, can_offer_role};

#[cfg(test)]
mod tests;

fn core(role: MemberRole) -> Option<Role> {
    match role {
        MemberRole::Owner => Some(Role::Owner),
        MemberRole::Admin => Some(Role::Admin),
        MemberRole::Editor => Some(Role::Editor),
        MemberRole::Viewer => Some(Role::Viewer),
        MemberRole::Unknown => None,
    }
}

/// The actions this panel offers on `member`, in display order: for the
/// local member, Leave unless they are the Owner; for anyone else, each role
/// the local member may give that `member` does not hold, then Remove. Only
/// while the local member's own standing opens them
/// ([`member_actions_open`](koru_workspaces_ui::sharing::member_actions_open)):
/// a current member, on any device, the sharer's unfinished activation
/// aside — never whether the activation completed on this device.
pub(super) fn offered(status: &WorkspaceSharing, member: &WorkspaceMember) -> Vec<MemberAction> {
    let mut offered = Vec::new();
    if !koru_workspaces_ui::sharing::member_actions_open(status) {
        return offered;
    }
    let (Some(local), Some(acting)) = (status.local_profile, status.local_role.and_then(core))
    else {
        return offered;
    };
    if member.profile == local {
        if can_leave(acting) {
            offered.push(MemberAction::Leave);
        }
        return offered;
    }
    let Some(held) = core(member.role) else {
        return offered;
    };
    if !can_manage_member(acting, held) {
        return offered;
    }
    for (role, wire) in [
        (Role::Admin, MemberRole::Admin),
        (Role::Editor, MemberRole::Editor),
        (Role::Viewer, MemberRole::Viewer),
    ] {
        if role != held && can_offer_role(acting, role) {
            offered.push(MemberAction::ChangeRole {
                target: member.profile,
                role: wire,
            });
        }
    }
    // Told by default; the confirmation lets the person choose otherwise.
    offered.push(MemberAction::Remove {
        target: member.profile,
        tell: true,
    });
    offered
}

/// What the avatar menu offers on `target` for a member acting as
/// `acting`, before the panel has the target's role: each role `acting` may
/// give, then Remove, told. Nothing for a role that manages nobody.
pub(super) fn collaborator_offers(
    acting: Option<MemberRole>,
    target: koru_store_core::ProfileId,
) -> Vec<MemberAction> {
    let Some(acting) = acting.and_then(core) else {
        return Vec::new();
    };
    let manages = [Role::Admin, Role::Editor, Role::Viewer]
        .into_iter()
        .any(|held| can_manage_member(acting, held));
    if !manages {
        return Vec::new();
    }
    let mut offered: Vec<MemberAction> = [
        (Role::Admin, MemberRole::Admin),
        (Role::Editor, MemberRole::Editor),
        (Role::Viewer, MemberRole::Viewer),
    ]
    .into_iter()
    .filter(|(role, _)| can_offer_role(acting, *role))
    .map(|(_, role)| MemberAction::ChangeRole { target, role })
    .collect();
    offered.push(MemberAction::Remove { target, tell: true });
    offered
}

/// The button for an action.
pub(super) fn label(action: MemberAction) -> Words {
    match action {
        MemberAction::ChangeRole { role, .. } => match role {
            MemberRole::Admin => Words::MembersMakeAdmin,
            MemberRole::Editor => Words::MembersMakeEditor,
            _ => Words::MembersMakeViewer,
        },
        MemberAction::Remove { .. } => Words::MembersRemove,
        MemberAction::Leave => Words::MembersLeave,
    }
}

/// The row for an action under the avatar menu's *Role* flyout, where the
/// parent already says what is being changed: the role's own name.
pub(super) fn menu_label(action: MemberAction) -> Words {
    match action {
        MemberAction::ChangeRole { role, .. } => match role {
            MemberRole::Admin => Words::SharingAdmin,
            MemberRole::Editor => Words::SharingEditor,
            _ => Words::SharingViewer,
        },
        other => label(other),
    }
}

/// The confirmation the person reads before the action is sent. A removal
/// not told leaves the removed person's copy editable on their device, so it
/// does not say they keep a read-only copy.
pub(super) fn confirmation(action: MemberAction) -> Words {
    match action {
        MemberAction::ChangeRole { .. } => Words::MembersConfirmRole,
        MemberAction::Remove { tell: true, .. } => Words::MembersConfirmRemove,
        MemberAction::Remove { tell: false, .. } => Words::MembersConfirmRemoveUntold,
        MemberAction::Leave => Words::MembersConfirmLeave,
    }
}

/// What the person is told about the Store's answer; nothing for a change
/// that applied or was already in effect, whose result the list shows.
pub(super) fn answer(outcome: MemberChangeOutcome) -> Option<Words> {
    let MemberChangeOutcome::Refused { reason } = outcome else {
        return None;
    };
    Some(match reason {
        MemberRefusal::NotMember => Words::MembersRefusedNotMember,
        MemberRefusal::NotPermitted => Words::MembersRefusedNotPermitted,
        MemberRefusal::OwnerProtected => Words::MembersRefusedOwnerProtected,
        MemberRefusal::OwnerCannotLeave => Words::MembersRefusedOwnerCannotLeave,
        MemberRefusal::TargetNotMember => Words::MembersRefusedTargetNotMember,
        MemberRefusal::MembershipFull => Words::MembersRefusedFull,
    })
}

/// Whether the Store's answer says the local member's own standing may have
/// ended, so the copy should be rechecked now rather than at the next refused
/// write: their Leave applied (or the retry found it applied), or any change
/// was refused because they are not a member any more.
pub(super) fn standing_may_have_ended(action: MemberAction, outcome: MemberChangeOutcome) -> bool {
    match outcome {
        MemberChangeOutcome::Applied | MemberChangeOutcome::AlreadyInEffect => {
            action == MemberAction::Leave
        }
        MemberChangeOutcome::Refused { reason } => reason == MemberRefusal::NotMember,
    }
}

/// The stable control part of a removal's choice to tell the removed person.
pub(super) const TELL_PART: &str = "member-tell";

/// Whether `action` is a removal, and if so whether it is told.
pub(super) fn tells(action: MemberAction) -> Option<bool> {
    match action {
        MemberAction::Remove { tell, .. } => Some(tell),
        _ => None,
    }
}

/// Flip a pending removal's choice to tell; anything else is not changed and
/// answers `false`.
pub(super) fn toggle_tell(action: &mut MemberAction) -> bool {
    match action {
        MemberAction::Remove { tell, .. } => {
            *tell = !*tell;
            true
        }
        _ => false,
    }
}

/// A removal's choice to tell, drawn as the shared switch
/// (`koru_ui::toggle::Toggle`) at the end of its row.
pub(super) struct TellSwitch(pub(super) bool);

impl koru_draw::el::Leaf for TellSwitch {
    fn measure(&self, _width: Option<f32>) -> (f32, f32) {
        let toggle = koru_ui::toggle::Toggle::new(self.0);
        (toggle.width(), koru_ui::toggle::Toggle::H)
    }

    fn paint(
        &self,
        canvas: &mut vello::Scene,
        root: vello::kurbo::Affine,
        engine: &mut koru_draw::text::TextEngine,
        at: koru_draw::geometry::Rect,
        _cx: &koru_draw::el::FrameCx,
        state: koru_draw::el::ElState,
    ) {
        koru_ui::toggle::Toggle::new(self.0).draw(
            canvas,
            root,
            engine,
            at,
            false,
            state.hovered,
            state.focused,
        );
    }
}

/// The stable control part for an action's button. Static, so the panel's
/// accessibility occurrences stay stable; the member it acts on is the
/// panel's selected member.
pub(super) fn part(action: MemberAction) -> &'static str {
    match action {
        MemberAction::ChangeRole { role, .. } => match role {
            MemberRole::Admin => "member-make-admin",
            MemberRole::Editor => "member-make-editor",
            _ => "member-make-viewer",
        },
        MemberAction::Remove { .. } => "member-remove",
        MemberAction::Leave => "member-leave",
    }
}
