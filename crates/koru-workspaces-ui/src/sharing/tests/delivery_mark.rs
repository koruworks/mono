// SPDX-License-Identifier: MPL-2.0

//! The always-visible delivery mark (Q62): what it says for one document,
//! from the Store's answer alone, and the one question per workspace that
//! fetches that answer while a document of it is shown.

use super::*;
use koru_api_client::{
    ConnectedMember, DocumentNotSyncing, ListNotSyncing, MemberRole, NotSyncingDirection,
    WorkspaceDelivery, WorkspaceMember,
};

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

fn mark(delivery: &WorkspaceDelivery, document: DocumentId) -> Option<DeliveryMark> {
    judge(delivery).mark_for(document)
}

/// **Only what needs attention, never "connected".** Waiting (no other
/// member, or for a Viewer no member who can edit), offline and working
/// offline each show; a document recorded as not syncing shows on that
/// document and not on another; the document list not syncing shows on
/// every document of the workspace.
#[test]
fn the_mark_shows_only_what_needs_attention_and_never_connected() {
    let (owner, viewer) = (ProfileId::new(), ProfileId::new());
    let (page, other) = (DocumentId::new(), DocumentId::new());
    let connected = answer(true, MemberRole::Editor, &[(owner, MemberRole::Owner)]);
    assert_eq!(mark(&connected, page), None, "connected shows nothing");
    let receiving = answer(true, MemberRole::Viewer, &[(owner, MemberRole::Owner)]);
    assert_eq!(mark(&receiving, page), None, "receiving shows nothing");

    let state = |delivery: &WorkspaceDelivery| mark(delivery, page).and_then(|mark| mark.state);
    assert_eq!(
        state(&answer(true, MemberRole::Editor, &[])),
        Some(DeliveryState::WaitingForMember)
    );
    assert_eq!(
        state(&answer(
            true,
            MemberRole::Viewer,
            &[(viewer, MemberRole::Viewer)]
        )),
        Some(DeliveryState::WaitingForWriter)
    );
    assert_eq!(
        state(&answer(
            false,
            MemberRole::Editor,
            &[(owner, MemberRole::Owner)]
        )),
        Some(DeliveryState::Offline)
    );
    let mut held = answer(false, MemberRole::Editor, &[]);
    held.working_offline = true;
    assert_eq!(state(&held), Some(DeliveryState::WorkingOffline));

    let mut big = connected.clone();
    big.not_syncing = vec![DocumentNotSyncing {
        document: page,
        title: "Big paste".into(),
        member: owner,
        direction: NotSyncingDirection::Sending,
    }];
    assert_eq!(
        mark(&big, page),
        Some(DeliveryMark {
            state: None,
            document: Some("Big paste".into()),
            list_not_syncing: false,
        })
    );
    assert_eq!(mark(&big, other), None, "another document's record");

    let mut list = connected.clone();
    list.list_not_syncing = vec![ListNotSyncing {
        member: owner,
        direction: NotSyncingDirection::Receiving,
    }];
    for document in [page, other] {
        assert_eq!(
            mark(&list, document),
            Some(DeliveryMark {
                state: None,
                document: None,
                list_not_syncing: true,
            })
        );
    }
    assert!(judge(&list).needs_attention());
    assert!(!judge(&connected).needs_attention());
}

/// **One question per workspace, and none once nothing is shown.** A
/// watched workspace is asked one question at a time, whatever number of
/// its documents are shown; one not watched is never asked; once no
/// document of it is shown it is forgotten, a late answer is dropped and
/// the mark says nothing. A refusal (a member no longer) clears the mark.
#[test]
fn one_question_per_watched_workspace_and_none_once_nothing_is_shown() {
    let mut model = Sharing::default();
    let (workspace, elsewhere) = (WorkspaceId::new(), WorkspaceId::new());
    let page = DocumentId::new();
    assert!(model.ask_watched(workspace).is_none(), "not watched");
    model.watch(&[workspace]);
    let first = model.ask_watched(workspace).expect("watched");
    assert_eq!(first.offline, None);
    assert!(model.ask_watched(workspace).is_none(), "one in flight");
    assert!(model.ask_watched(elsewhere).is_none());
    assert!(model.delivery_pending());
    assert!(model.receive_delivery(DeliveryReply {
        ticket: first.ticket,
        workspace,
        result: Ok(answer(true, MemberRole::Editor, &[])),
    }));
    assert!(!model.delivery_pending());
    assert_eq!(
        model
            .delivery_mark(workspace, page)
            .and_then(|mark| mark.state),
        Some(DeliveryState::WaitingForMember)
    );

    // A refusal says nothing, not the old answer.
    let refused = model.ask_watched(workspace).unwrap();
    assert!(model.receive_delivery(DeliveryReply {
        ticket: refused.ticket,
        workspace,
        result: Err(koru_store_core::Error::bare(Code::Forbidden)),
    }));
    assert_eq!(model.delivery_mark(workspace, page), None);

    // Nothing of it shown any more: forgotten, and asked nothing.
    let late = model.ask_watched(workspace).unwrap();
    assert!(model.watch(&[]));
    assert!(model.ask_watched(workspace).is_none());
    assert!(
        !model.delivery_pending(),
        "nothing waits on a forgotten one"
    );
    assert!(!model.receive_delivery(DeliveryReply {
        ticket: late.ticket,
        workspace,
        result: Ok(answer(false, MemberRole::Editor, &[])),
    }));
    assert_eq!(model.delivery_mark(workspace, page), None);
}

/// **The panel and the mark ask one question between them, and the newer
/// answer wins.** While the open Share panel's question for a workspace is
/// in flight the mark asks nothing; the panel's answer reaches the mark;
/// and the mark's own older answer, arriving after the panel's switch was
/// answered, does not undo what the switch said.
#[test]
fn the_panels_answer_reaches_the_mark_and_an_older_poll_never_undoes_it() {
    let (me, owner) = (ProfileId::new(), ProfileId::new());
    let mut model = Sharing::default();
    let workspace = WorkspaceId::new();
    let Some(Command::Read { ticket, .. }) = model.open(workspace, me) else {
        panic!("the panel asked nothing")
    };
    let mut seen = super::observation(me);
    seen.status.eligibility = koru_api_client::SharingEligibility::Shared;
    seen.status.shared = true;
    seen.status.complete = true;
    seen.status.local_role = Some(MemberRole::Editor);
    seen.status.members = vec![WorkspaceMember {
        profile: me,
        role: MemberRole::Editor,
        display_name: None,
        icon: None,
        color: None,
    }];
    assert!(model.receive(Reply {
        ticket,
        workspace,
        result: Ok(seen),
    }));
    model.watch(&[workspace]);
    let page = DocumentId::new();

    let panel = model.ask_delivery().expect("the panel asks");
    assert!(
        model.ask_watched(workspace).is_none(),
        "the panel's question is the workspace's question"
    );
    let mut connected = answer(true, MemberRole::Editor, &[(owner, MemberRole::Owner)]);
    assert!(model.receive_delivery(DeliveryReply {
        ticket: panel.ticket,
        workspace,
        result: Ok(connected.clone()),
    }));
    assert_eq!(model.delivery_mark(workspace, page), None);

    let poll = model.ask_watched(workspace).expect("the mark asks now");
    let switch = model.set_working_offline(true).expect("the switch");
    connected.working_offline = true;
    connected.online = false;
    connected.connected.clear();
    assert!(model.receive_delivery(DeliveryReply {
        ticket: switch.ticket,
        workspace,
        result: Ok(connected),
    }));
    let offline = Some(DeliveryState::WorkingOffline);
    assert_eq!(
        model
            .delivery_mark(workspace, page)
            .and_then(|mark| mark.state),
        offline
    );
    model.receive_delivery(DeliveryReply {
        ticket: poll.ticket,
        workspace,
        result: Ok(answer(
            true,
            MemberRole::Editor,
            &[(owner, MemberRole::Owner)],
        )),
    });
    assert_eq!(
        model
            .delivery_mark(workspace, page)
            .and_then(|mark| mark.state),
        offline,
        "an older poll undid the switch"
    );
    assert!(!model.delivery_pending());
}
