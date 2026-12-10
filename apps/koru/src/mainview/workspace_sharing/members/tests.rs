// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_api_client::SharingEligibility;
use koru_store_core::ProfileId;

fn status(local: MemberRole, members: &[(ProfileId, MemberRole)]) -> WorkspaceSharing {
    WorkspaceSharing {
        eligibility: SharingEligibility::Shared,
        shared: true,
        local_profile: Some(members[0].0),
        local_role: Some(local),
        may_manage: matches!(local, MemberRole::Owner | MemberRole::Admin),
        complete: true,
        pending_attempt: None,
        members: members
            .iter()
            .map(|(profile, role)| WorkspaceMember {
                profile: *profile,
                role: *role,
                display_name: None,
                icon: None,
                color: None,
            })
            .collect(),
    }
}

/// The panel offers exactly what the person's role allows, row by row:
/// written out here from the amendment's rules, not from the functions the
/// panel calls.
#[test]
fn the_panel_offers_only_the_actions_the_acting_person_may_take() {
    use MemberAction::*;
    use MemberRole::*;
    let [me, owner, admin, editor, viewer] = std::array::from_fn(|_| ProfileId::new());
    let others = [
        (owner, Owner),
        (admin, Admin),
        (editor, Editor),
        (viewer, Viewer),
    ];
    let change = |target, role| ChangeRole { target, role };
    for (acting, expected) in [
        (
            Owner,
            vec![
                (owner, vec![]),
                (
                    admin,
                    vec![
                        change(admin, Editor),
                        change(admin, Viewer),
                        Remove {
                            target: admin,
                            tell: true,
                        },
                    ],
                ),
                (
                    editor,
                    vec![
                        change(editor, Admin),
                        change(editor, Viewer),
                        Remove {
                            target: editor,
                            tell: true,
                        },
                    ],
                ),
                (
                    viewer,
                    vec![
                        change(viewer, Admin),
                        change(viewer, Editor),
                        Remove {
                            target: viewer,
                            tell: true,
                        },
                    ],
                ),
            ],
        ),
        (
            Admin,
            vec![
                (owner, vec![]),
                (admin, vec![]),
                (
                    editor,
                    vec![
                        change(editor, Viewer),
                        Remove {
                            target: editor,
                            tell: true,
                        },
                    ],
                ),
                (
                    viewer,
                    vec![
                        change(viewer, Editor),
                        Remove {
                            target: viewer,
                            tell: true,
                        },
                    ],
                ),
            ],
        ),
        (Editor, others.iter().map(|(p, _)| (*p, vec![])).collect()),
        (Viewer, others.iter().map(|(p, _)| (*p, vec![])).collect()),
    ] {
        let mut members = vec![(me, acting)];
        members.extend(others.iter().copied());
        let status = status(acting, &members);
        let own = offered(&status, &status.members[0]);
        if acting == Owner {
            assert!(own.is_empty(), "the Owner is offered Leave");
        } else {
            assert_eq!(own, vec![Leave], "{acting:?} cannot leave");
        }
        for (target, want) in expected {
            let member = status.members.iter().find(|m| m.profile == target).unwrap();
            assert_eq!(
                offered(&status, member),
                want,
                "{acting:?} on {:?}",
                member.role
            );
        }
    }
}

#[test]
fn nothing_is_offered_outside_a_complete_shared_membership() {
    let [me, other] = std::array::from_fn(|_| ProfileId::new());
    let full = status(
        MemberRole::Owner,
        &[(me, MemberRole::Owner), (other, MemberRole::Editor)],
    );
    assert!(!offered(&full, &full.members[1]).is_empty());
    // A member who joined: the activation's admission steps are the sharer's,
    // so this device never reads it complete. Their own standing opens the
    // actions all the same: Leave, and an Admin's changes to an Editor.
    let joined = WorkspaceSharing {
        complete: false,
        may_manage: false,
        ..status(
            MemberRole::Admin,
            &[(me, MemberRole::Admin), (other, MemberRole::Editor)],
        )
    };
    assert_eq!(
        offered(&joined, &joined.members[0]),
        vec![MemberAction::Leave]
    );
    assert!(
        offered(&joined, &joined.members[1]).contains(&MemberAction::Remove {
            target: other,
            tell: true,
        })
    );
    for broken in [
        // The sharer's own activation still finishing on this device.
        WorkspaceSharing {
            complete: false,
            pending_attempt: Some(koru_api_client::ShareWorkspace::fresh(me)),
            ..full.clone()
        },
        WorkspaceSharing {
            eligibility: SharingEligibility::NotMember,
            ..full.clone()
        },
        WorkspaceSharing {
            local_role: Some(MemberRole::Unknown),
            ..full.clone()
        },
    ] {
        assert!(offered(&broken, &broken.members[1]).is_empty());
        assert!(offered(&broken, &broken.members[0]).is_empty());
    }
}

#[test]
fn every_refusal_has_its_own_words_and_a_change_that_applied_says_nothing() {
    use koru_i18n::Lang;
    let reasons = [
        MemberRefusal::NotMember,
        MemberRefusal::NotPermitted,
        MemberRefusal::OwnerProtected,
        MemberRefusal::OwnerCannotLeave,
        MemberRefusal::TargetNotMember,
        MemberRefusal::MembershipFull,
    ];
    let words: std::collections::BTreeSet<_> = reasons
        .iter()
        .map(|reason| {
            koru_i18n::t(
                Lang::En,
                answer(MemberChangeOutcome::Refused { reason: *reason }).unwrap(),
            )
        })
        .collect();
    assert_eq!(words.len(), reasons.len());
    assert_eq!(answer(MemberChangeOutcome::Applied), None);
    assert_eq!(answer(MemberChangeOutcome::AlreadyInEffect), None);
}

/// A removal not told does not say the removed person keeps a read-only
/// copy: theirs stays editable on their device. Turning the choice back on
/// says it again.
#[test]
fn a_removal_not_told_does_not_promise_a_read_only_copy() {
    let mut remove = MemberAction::Remove {
        target: ProfileId::new(),
        tell: true,
    };
    assert_eq!(confirmation(remove), Words::MembersConfirmRemove);
    assert!(toggle_tell(&mut remove));
    assert_eq!(tells(remove), Some(false));
    assert_eq!(confirmation(remove), Words::MembersConfirmRemoveUntold);
    assert!(!koru_i18n::t(koru_i18n::Lang::En, confirmation(remove)).contains("read-only"));
    assert!(toggle_tell(&mut remove));
    assert_eq!(confirmation(remove), Words::MembersConfirmRemove);
    assert!(!toggle_tell(&mut MemberAction::Leave));
}

/// The copy is rechecked when the answer says the local member's standing
/// may have ended: their own Leave applied or was already in effect, or any
/// change was refused as not a member (a retried Leave from an older Store,
/// a removal that arrived meanwhile). A role change or removal of somebody
/// else that applied, and every other refusal, leave the standing alone.
#[test]
fn the_copy_is_rechecked_when_the_answer_says_the_membership_ended() {
    let target = ProfileId::new();
    let leave = MemberAction::Leave;
    let remove = MemberAction::Remove { target, tell: true };
    let promote = MemberAction::ChangeRole {
        target,
        role: MemberRole::Editor,
    };
    let refused = |reason| MemberChangeOutcome::Refused { reason };
    for outcome in [
        MemberChangeOutcome::Applied,
        MemberChangeOutcome::AlreadyInEffect,
        refused(MemberRefusal::NotMember),
    ] {
        assert!(standing_may_have_ended(leave, outcome), "{outcome:?}");
    }
    for action in [remove, promote] {
        assert!(standing_may_have_ended(
            action,
            refused(MemberRefusal::NotMember)
        ));
        assert!(!standing_may_have_ended(
            action,
            MemberChangeOutcome::Applied
        ));
        assert!(!standing_may_have_ended(
            action,
            MemberChangeOutcome::AlreadyInEffect
        ));
    }
    for reason in [
        MemberRefusal::NotPermitted,
        MemberRefusal::OwnerProtected,
        MemberRefusal::OwnerCannotLeave,
        MemberRefusal::TargetNotMember,
        MemberRefusal::MembershipFull,
    ] {
        for action in [leave, remove, promote] {
            assert!(
                !standing_may_have_ended(action, refused(reason)),
                "{reason:?}"
            );
        }
    }
}

/// The avatar menu, which does not know the collaborator's role, offers
/// every role the acting person may give and Remove, told; nothing for a
/// role that manages nobody, or for someone who is not a member any more.
#[test]
fn the_avatar_menu_offers_what_the_acting_role_may_ever_do() {
    use MemberAction::*;
    use MemberRole::*;
    let target = ProfileId::new();
    let change = |role| ChangeRole { target, role };
    let remove = Remove { target, tell: true };
    assert_eq!(
        collaborator_offers(Some(Owner), target),
        vec![change(Admin), change(Editor), change(Viewer), remove]
    );
    assert_eq!(
        collaborator_offers(Some(Admin), target),
        vec![change(Editor), change(Viewer), remove]
    );
    for acting in [Some(Editor), Some(Viewer), Some(Unknown), None] {
        assert!(collaborator_offers(acting, target).is_empty(), "{acting:?}");
    }
}
