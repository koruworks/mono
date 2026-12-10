// SPDX-License-Identifier: MPL-2.0

//! What the Share panel says about delivery, from the Store's answer alone,
//! and the question that fetches it: asked apart from the status, never
//! making the panel busy, an older answer never replacing a newer one.

use super::*;
use koru_api_client::{
    ConnectedMember, DocumentNotSyncing, MemberRole, NotSyncingDirection, WorkspaceDelivery,
    WorkspaceMember,
};

fn member(profile: ProfileId, role: MemberRole) -> WorkspaceMember {
    WorkspaceMember {
        profile,
        role,
        display_name: None,
        icon: None,
        color: None,
    }
}

/// A Share panel's draft for a shared workspace whose local member is `me`
/// with `role`, among `others`.
fn shared_draft(me: ProfileId, role: MemberRole, others: &[(ProfileId, MemberRole)]) -> ShareDraft {
    shared_model(me, role, others).0.active().unwrap().clone()
}

/// The Share panel's model with that draft open, and its workspace.
fn shared_model(
    me: ProfileId,
    role: MemberRole,
    others: &[(ProfileId, MemberRole)],
) -> (Sharing, WorkspaceId) {
    let mut model = Sharing::default();
    let workspace = WorkspaceId::new();
    let Some(Command::Read { ticket, .. }) = model.open(workspace, me) else {
        panic!("the panel asked nothing")
    };
    let mut seen = observation(me);
    seen.status.eligibility = SharingEligibility::Shared;
    seen.status.shared = true;
    seen.status.complete = true;
    seen.status.local_role = Some(role);
    seen.status.members = std::iter::once(member(me, role))
        .chain(others.iter().map(|(profile, role)| member(*profile, *role)))
        .collect();
    assert!(model.receive(Reply {
        ticket,
        workspace,
        result: Ok(seen),
    }));
    (model, workspace)
}

/// The Store's answer: online or not, the local member's role now, and the
/// members connected now with theirs.
fn answer(
    online: bool,
    local: MemberRole,
    connected: &[(ProfileId, MemberRole)],
) -> WorkspaceDelivery {
    WorkspaceDelivery {
        online,
        local_role: local,
        connected: connected
            .iter()
            .map(|(profile, role)| ConnectedMember {
                profile: *profile,
                role: *role,
            })
            .collect(),
        not_syncing: Vec::new(),
        working_offline: false,
        list_not_syncing: Vec::new(),
    }
}

/// **Working offline is asked of the Store and said apart from offline.**
/// The panel's switch sends the Store the choice, as the delivery question's
/// own command, superseding a question in flight; the answer that says the
/// device works offline reads as working offline, not as unreachable.
#[test]
fn working_offline_is_asked_of_the_store_and_said_apart_from_offline() {
    let (me, owner) = (ProfileId::new(), ProfileId::new());
    let (mut model, workspace) =
        shared_model(me, MemberRole::Editor, &[(owner, MemberRole::Owner)]);
    let asked = model.ask_delivery().expect("a member's panel asks");
    assert_eq!(asked.offline, None);
    let set = model
        .set_working_offline(true)
        .expect("a member's panel takes the switch");
    assert_eq!(set.offline, Some(true));
    assert!(set.ticket > asked.ticket);
    // The older question's answer is dropped; the switch's is taken.
    assert!(!model.receive_delivery(DeliveryReply {
        ticket: asked.ticket,
        workspace,
        result: Ok(answer(
            true,
            MemberRole::Editor,
            &[(owner, MemberRole::Owner)]
        )),
    }));
    let mut held = answer(false, MemberRole::Editor, &[]);
    held.working_offline = true;
    assert!(model.receive_delivery(DeliveryReply {
        ticket: set.ticket,
        workspace,
        result: Ok(held),
    }));
    assert_eq!(
        state(model.active().unwrap()),
        Some(DeliveryState::WorkingOffline)
    );
    // Outside a shared workspace there is nothing to switch.
    let mut private = Sharing::default();
    let _ = private.open(WorkspaceId::new(), me);
    assert!(private.set_working_offline(true).is_none());
}

fn state(draft: &ShareDraft) -> Option<DeliveryState> {
    draft.delivery_view().map(|view| view.state)
}

#[test]
fn the_panel_says_connected_waiting_or_offline_from_the_stores_answer() {
    let (me, owner, viewer) = (ProfileId::new(), ProfileId::new(), ProfileId::new());
    let others = [(owner, MemberRole::Owner), (viewer, MemberRole::Viewer)];

    // A writer: anyone connected takes the changes.
    let mut editor = shared_draft(me, MemberRole::Editor, &others);
    assert_eq!(
        state(&editor),
        None,
        "nothing said before the Store answers"
    );
    editor.delivery = Some(answer(
        true,
        MemberRole::Editor,
        &[(viewer, MemberRole::Viewer)],
    ));
    assert_eq!(state(&editor), Some(DeliveryState::Connected));
    editor.delivery = Some(answer(true, MemberRole::Editor, &[]));
    assert_eq!(state(&editor), Some(DeliveryState::WaitingForMember));
    editor.delivery = Some(answer(
        false,
        MemberRole::Editor,
        &[(owner, MemberRole::Owner)],
    ));
    assert_eq!(
        state(&editor),
        Some(DeliveryState::Offline),
        "offline whatever the sessions say"
    );

    // A reader: only a member who may write can send anything new.
    let mut reader = shared_draft(me, MemberRole::Viewer, &others);
    reader.delivery = Some(answer(
        true,
        MemberRole::Viewer,
        &[(viewer, MemberRole::Viewer)],
    ));
    assert_eq!(state(&reader), Some(DeliveryState::WaitingForWriter));
    reader.delivery = Some(answer(
        true,
        MemberRole::Viewer,
        &[(owner, MemberRole::Owner)],
    ));
    assert_eq!(state(&reader), Some(DeliveryState::Receiving));
    reader.delivery = Some(answer(false, MemberRole::Viewer, &[]));
    assert_eq!(state(&reader), Some(DeliveryState::Offline));

    // Not shared: nothing about delivery. (A member no longer is refused
    // by the Store, and the answer is then none.)
    let mut private = editor.clone();
    private.status.as_mut().unwrap().shared = false;
    assert_eq!(state(&private), None);
}

#[test]
fn a_document_that_does_not_cross_is_named_once_by_title() {
    let (me, owner, viewer) = (ProfileId::new(), ProfileId::new(), ProfileId::new());
    let mut draft = shared_draft(
        me,
        MemberRole::Editor,
        &[(owner, MemberRole::Owner), (viewer, MemberRole::Viewer)],
    );
    let (big, other) = (
        koru_store_core::DocumentId::new(),
        koru_store_core::DocumentId::new(),
    );
    let mut delivery = answer(
        true,
        MemberRole::Editor,
        &[(owner, MemberRole::Owner), (viewer, MemberRole::Viewer)],
    );
    delivery.not_syncing = vec![
        DocumentNotSyncing {
            document: big,
            title: "Big paste".into(),
            member: owner,
            direction: NotSyncingDirection::Sending,
        },
        DocumentNotSyncing {
            document: big,
            title: "Big paste".into(),
            member: viewer,
            direction: NotSyncingDirection::Sending,
        },
        DocumentNotSyncing {
            document: other,
            title: "Their huge edit".into(),
            member: owner,
            direction: NotSyncingDirection::Receiving,
        },
    ];
    draft.delivery = Some(delivery);
    assert_eq!(
        draft.delivery_view(),
        Some(DeliveryView {
            state: DeliveryState::Connected,
            not_syncing: vec![(big, "Big paste".into()), (other, "Their huge edit".into())],
            list_not_syncing: false,
        })
    );
}

#[test]
fn the_delivery_question_never_makes_the_panel_busy_and_an_old_answer_is_dropped() {
    let mut model = Sharing::default();
    let (workspace, me) = (WorkspaceId::new(), ProfileId::new());
    let Some(Command::Read { ticket, .. }) = model.open(workspace, me) else {
        panic!()
    };
    assert!(
        model.ask_delivery().is_none(),
        "asked before the workspace is known to be shared"
    );
    let mut seen = observation(me);
    seen.status.shared = true;
    seen.status.local_role = Some(MemberRole::Editor);
    model.receive(Reply {
        ticket,
        workspace,
        result: Ok(seen),
    });

    let first = model.ask_delivery().expect("asked once shared");
    assert!(model.ask_delivery().is_none(), "one question at a time");
    assert!(model.delivery_pending());
    assert!(!model.active().unwrap().busy, "the panel stays as it was");
    assert!(!model.busy());
    assert!(!model.receive_delivery(DeliveryReply {
        ticket: first.ticket + 1,
        workspace,
        result: Ok(answer(true, MemberRole::Editor, &[])),
    }));
    assert!(model.receive_delivery(DeliveryReply {
        ticket: first.ticket,
        workspace,
        result: Ok(answer(true, MemberRole::Editor, &[])),
    }));
    assert!(!model.delivery_pending());
    assert_eq!(
        model.active().unwrap().delivery,
        Some(answer(true, MemberRole::Editor, &[]))
    );

    // A refusal (an older Store, a member no longer) shows nothing, not the
    // old answer.
    let second = model.ask_delivery().unwrap();
    assert!(model.receive_delivery(DeliveryReply {
        ticket: second.ticket,
        workspace,
        result: Err(koru_store_core::Error::bare(Code::Forbidden)),
    }));
    assert_eq!(model.active().unwrap().delivery, None);

    // Losing the link forgets what was said; so does closing the panel.
    let third = model.ask_delivery().unwrap();
    model.receive_delivery(DeliveryReply {
        ticket: third.ticket,
        workspace,
        result: Ok(answer(true, MemberRole::Editor, &[])),
    });
    let unanswered = model.ask_delivery().unwrap();
    assert!(model.disconnected());
    assert_eq!(model.active().unwrap().delivery, None);
    assert!(!model.delivery_pending(), "nothing will answer it now");
    assert!(!model.receive_delivery(DeliveryReply {
        ticket: unanswered.ticket,
        workspace,
        result: Ok(answer(true, MemberRole::Editor, &[])),
    }));
    let fourth = model.ask_delivery().unwrap();
    model.close();
    assert!(!model.delivery_pending());
    assert!(!model.receive_delivery(DeliveryReply {
        ticket: fourth.ticket,
        workspace,
        result: Ok(answer(true, MemberRole::Editor, &[])),
    }));
}

/// Review: the roles the delivery line is judged by are the status read when
/// the panel opened; the delivery answer carries none. A member who joined
/// (or was promoted) since, and is connected now, is unknown to that status,
/// so a reader is told "No member who can edit is online now, so no new
/// changes can reach you" while that member's edits are arriving. The same
/// staleness tells a person demoted to Viewer with the panel open
/// "Connected. Your changes reach the members who are online now."
#[test]
fn review_a_connected_member_the_panel_has_not_read_is_not_said_to_be_absent() {
    let (me, owner, joined) = (ProfileId::new(), ProfileId::new(), ProfileId::new());
    let mut reader = shared_draft(me, MemberRole::Viewer, &[(owner, MemberRole::Owner)]);
    // `joined` became an Editor after the panel read the status, and has a
    // live session with this device now.
    reader.delivery = Some(answer(
        true,
        MemberRole::Viewer,
        &[(joined, MemberRole::Editor)],
    ));
    assert_ne!(
        state(&reader),
        Some(DeliveryState::WaitingForWriter),
        "the panel states no writer is online while a connected member it cannot judge may be one"
    );
}

/// The Store's answer judges the local member too: a person demoted to
/// Viewer while the panel is open is not told their changes reach anyone,
/// and a person promoted to Editor is not told to wait for a writer.
#[test]
fn a_role_changed_with_the_panel_open_is_judged_by_the_stores_answer() {
    let (me, viewer) = (ProfileId::new(), ProfileId::new());
    let mut demoted = shared_draft(me, MemberRole::Editor, &[(viewer, MemberRole::Viewer)]);
    demoted.delivery = Some(answer(
        true,
        MemberRole::Viewer,
        &[(viewer, MemberRole::Viewer)],
    ));
    assert_eq!(state(&demoted), Some(DeliveryState::WaitingForWriter));
    let mut promoted = shared_draft(me, MemberRole::Viewer, &[(viewer, MemberRole::Viewer)]);
    promoted.delivery = Some(answer(
        true,
        MemberRole::Editor,
        &[(viewer, MemberRole::Viewer)],
    ));
    assert_eq!(state(&promoted), Some(DeliveryState::Connected));
}

fn refused(standing: &str) -> koru_store_core::Error {
    koru_store_core::Error::new(Code::Forbidden, "refused").with_standing(Some(standing.to_owned()))
}

/// Smoke run 2, defect 3: a member removed with the Share panel open was
/// asked about delivery every two seconds for ever, each answer a 403 "no
/// longer a member", and the panel kept its member view. The typed refusal
/// stops the asking, has the status read again, and says the membership
/// ended; the read that follows asks nothing more.
#[test]
fn a_member_removed_with_the_panel_open_stops_asking_and_reads_the_status_again() {
    use koru_store_core::shared_local::Standing;
    let (me, owner) = (ProfileId::new(), ProfileId::new());
    let (mut model, workspace) =
        shared_model(me, MemberRole::Editor, &[(owner, MemberRole::Owner)]);
    let asked = model.ask_delivery().expect("a member's panel asks");
    assert!(model.receive_delivery(DeliveryReply {
        ticket: asked.ticket,
        workspace,
        result: Err(refused(Standing::NO_LONGER_A_MEMBER)),
    }));
    let draft = model.active().unwrap();
    assert!(draft.membership_ended());
    assert!(!draft.wants_delivery());
    assert!(model.needs_reread());
    assert!(model.ask_delivery().is_none(), "no second question");
    // The read the controller asks for now says they are no member.
    let Some(Command::Read { ticket, .. }) = model.open(workspace, me) else {
        panic!("the status is read again")
    };
    assert!(!model.needs_reread());
    let mut former = observation(me);
    former.status.shared = true;
    former.status.eligibility = SharingEligibility::NotMember;
    model.receive(Reply {
        ticket,
        workspace,
        result: Ok(former),
    });
    let draft = model.active().unwrap();
    assert!(
        draft.membership_ended(),
        "the Store said so; the read does not undo it"
    );
    assert!(!draft.wants_delivery());
    assert!(model.ask_delivery().is_none());
}

/// A panel opened after the removal reads only "not a member", which does
/// not say whether a membership ended. It asks the delivery question once,
/// and the typed refusal answers it; then nothing more is asked.
#[test]
fn a_former_member_asks_the_standing_question_once() {
    use koru_store_core::shared_local::Standing;
    for (standing, ended) in [
        (Standing::NO_LONGER_A_MEMBER, true),
        (Standing::NOT_A_MEMBER, false),
    ] {
        let mut model = Sharing::default();
        let (workspace, me) = (WorkspaceId::new(), ProfileId::new());
        let Some(Command::Read { ticket, .. }) = model.open(workspace, me) else {
            panic!()
        };
        let mut former = observation(me);
        former.status.shared = true;
        former.status.eligibility = SharingEligibility::NotMember;
        model.receive(Reply {
            ticket,
            workspace,
            result: Ok(former),
        });
        assert!(model.active().unwrap().wants_delivery());
        let asked = model.ask_delivery().expect("the standing question");
        assert!(!model.active().unwrap().wants_delivery());
        model.receive_delivery(DeliveryReply {
            ticket: asked.ticket,
            workspace,
            result: Err(refused(standing)),
        });
        assert_eq!(model.active().unwrap().membership_ended(), ended);
        assert!(!model.needs_reread(), "the status already says no member");
        assert!(model.ask_delivery().is_none());
    }
}

/// Smoke run 2, defect 5: a promotion reached the Store while the panel was
/// open, and the panel kept the old role until reopened. The delivery
/// answer carries the role it was read under; one that differs from the
/// status has the status read again, as does a connected member it holds
/// under another role.
#[test]
fn a_role_the_delivery_answer_contradicts_has_the_status_read_again() {
    let (me, owner, other) = (ProfileId::new(), ProfileId::new(), ProfileId::new());
    for (local, connected) in [
        (MemberRole::Admin, MemberRole::Owner),
        (MemberRole::Editor, MemberRole::Viewer),
    ] {
        let (mut model, workspace) = shared_model(
            me,
            MemberRole::Editor,
            &[(owner, MemberRole::Owner), (other, MemberRole::Editor)],
        );
        let asked = model.ask_delivery().unwrap();
        let peer = if connected == MemberRole::Owner {
            owner
        } else {
            other
        };
        model.receive_delivery(DeliveryReply {
            ticket: asked.ticket,
            workspace,
            result: Ok(answer(true, local, &[(peer, connected)])),
        });
        assert!(model.needs_reread(), "{local:?} {connected:?}");
        assert!(model.ask_delivery().is_none(), "read first, then ask");
    }
    // An answer that agrees reads nothing again.
    let (mut model, workspace) =
        shared_model(me, MemberRole::Editor, &[(owner, MemberRole::Owner)]);
    let asked = model.ask_delivery().unwrap();
    model.receive_delivery(DeliveryReply {
        ticket: asked.ticket,
        workspace,
        result: Ok(answer(
            true,
            MemberRole::Editor,
            &[(owner, MemberRole::Owner)],
        )),
    });
    assert!(!model.needs_reread());
    assert!(model.ask_delivery().is_some());
}

/// Smoke run 3, step i: a member removed while connected, the Share panel
/// closed and a shared page shown, was told nothing; only opening the panel
/// said so. The mark's question is refused with "no longer a member", and
/// that is handed to the window once, so its copy reads its standing again
/// and says "No longer shared with you". "Not a member" (never one) and a
/// plain refusal hand over nothing; the panel's own refusal is handed over
/// too, once.
#[test]
fn a_member_removed_while_connected_is_handed_to_the_window_once() {
    use koru_store_core::shared_local::Standing;
    let (me, owner) = (ProfileId::new(), ProfileId::new());
    let (mut model, workspace) =
        shared_model(me, MemberRole::Editor, &[(owner, MemberRole::Owner)]);
    model.close();
    model.watch(&[workspace]);
    assert!(model.take_ended().is_empty());
    let asked = model.ask_watched(workspace).expect("the mark asks");
    model.receive_delivery(DeliveryReply {
        ticket: asked.ticket,
        workspace,
        result: Err(refused(Standing::NO_LONGER_A_MEMBER)),
    });
    assert_eq!(model.take_ended(), vec![workspace], "the window is told");
    assert!(model.take_ended().is_empty(), "once");

    for error in [
        refused(Standing::NOT_A_MEMBER),
        koru_store_core::Error::bare(Code::Forbidden),
    ] {
        let (mut model, workspace) =
            shared_model(me, MemberRole::Editor, &[(owner, MemberRole::Owner)]);
        model.close();
        model.watch(&[workspace]);
        let asked = model.ask_watched(workspace).unwrap();
        model.receive_delivery(DeliveryReply {
            ticket: asked.ticket,
            workspace,
            result: Err(error),
        });
        assert!(model.take_ended().is_empty());
    }

    let (mut model, workspace) =
        shared_model(me, MemberRole::Editor, &[(owner, MemberRole::Owner)]);
    let asked = model.ask_delivery().expect("the panel asks");
    model.receive_delivery(DeliveryReply {
        ticket: asked.ticket,
        workspace,
        result: Err(refused(Standing::NO_LONGER_A_MEMBER)),
    });
    assert_eq!(model.take_ended(), vec![workspace]);
}

/// The always-visible mark's question stops too once the Store refuses this
/// person standing, until a read says they are a member again.
#[test]
fn the_mark_stops_asking_a_workspace_that_refused_standing() {
    use koru_store_core::shared_local::Standing;
    let (me, owner) = (ProfileId::new(), ProfileId::new());
    let (mut model, workspace) =
        shared_model(me, MemberRole::Editor, &[(owner, MemberRole::Owner)]);
    model.close();
    model.watch(&[workspace]);
    let asked = model.ask_watched(workspace).expect("the mark asks");
    model.receive_delivery(DeliveryReply {
        ticket: asked.ticket,
        workspace,
        result: Err(refused(Standing::NO_LONGER_A_MEMBER)),
    });
    assert!(model.ask_watched(workspace).is_none());
    // A rejoin: the panel's read says they are a member again.
    let Some(Command::Read { ticket, .. }) = model.open(workspace, me) else {
        panic!()
    };
    let mut member = observation(me);
    member.status.shared = true;
    member.status.eligibility = SharingEligibility::Shared;
    member.status.local_role = Some(MemberRole::Editor);
    model.receive(Reply {
        ticket,
        workspace,
        result: Ok(member),
    });
    model.close();
    assert!(model.ask_watched(workspace).is_some());
}
