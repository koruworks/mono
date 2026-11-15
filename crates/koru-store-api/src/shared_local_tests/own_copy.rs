// SPDX-License-Identifier: MPL-2.0

//! A former member's own copy through the sync route and the manifest route:
//! the room serves its join's catch-up and nothing else, the permit carries no
//! actor and never crosses the ordinary cache, it goes stale when the person
//! is admitted again, and nobody else ever gets one.

use super::*;
use crate::routes::sync::handle_and_register;
use koru_store_core::shared_local::Standing;

/// An Editor, removed by the Owner. The acting member is that Editor from
/// here on; returns the Editor, the Grant and the Remove.
fn removed_editor(f: &Fixture) -> (ProfileId, FactId, FactId) {
    let (editor, grant) = f.member(Role::Editor);
    let remove = f.sign(
        &[grant],
        Action::Remove {
            target: editor,
            expected: Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            },
        },
    );
    f.store()
        .apply_governance_fact(&remove, f.keys.as_ref(), at())
        .unwrap();
    f.act_as(editor);
    (editor, grant, remove.id().unwrap())
}

/// The Owner admits `profile` again as an Editor after its removal.
fn admit_again(f: &Fixture, profile: ProfileId, grant: FactId, removal: FactId) {
    let actor = bound(profile, [2; 16]);
    let fact = f.sign(
        &[removal],
        Action::Grant {
            target: profile,
            expected: Some(Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(removal),
            }),
            role: Role::Editor,
            pin: Some(actor.binding),
        },
    );
    f.store()
        .apply_governance_grant(&fact, &reference(profile, [2; 16]), f.keys.as_ref(), at())
        .unwrap();
}

fn join(room: &Room) -> ProtocolMessage {
    ProtocolMessage::JoinRequest {
        crdt: CrdtType::Loro,
        room_id: room.to_id(),
        auth: vec![],
        version: vec![],
    }
}

fn decoded(frame: &[u8]) -> ProtocolMessage {
    loro_protocol::encoding::try_decode(frame).expect("a protocol frame")
}

fn own_copy(f: &Fixture, document: DocumentId) -> koru_store_core::Result<bool> {
    f.store()
        .local_client()
        .prepare_own_copy_read(f.workspace, document)
        .map(|permit| permit.is_own_copy())
}

/// **The copy opens through the rooms.** The ordinary permit refuses a
/// removed Editor as no longer a member; the JoinRequest then takes the
/// own-copy permit and the room answers read-only with the catch-up. Both
/// the manifest room and a document room open. An update into the room is
/// refused and relays nothing.
#[test]
fn a_former_member_joins_their_copy_read_only_with_its_catch_up() {
    let f = Fixture::new();
    removed_editor(&f);
    let refused = f
        .store()
        .local_client()
        .prepare_local_read_publication(f.workspace, f.page)
        .err()
        .expect("the ordinary permit refuses a former member");
    assert_eq!(refused.standing(), Some(Standing::NO_LONGER_A_MEMBER));
    let who = f.state.rooms.next_connection();
    let (outgoing, mut received) = tokio::sync::mpsc::unbounded_channel();
    let mut publications = HashMap::new();
    for room in [Room::Manifest(f.workspace), Room::Document(f.page)] {
        handle_and_register(
            &f.state,
            &caller(),
            join(&room),
            who,
            &outgoing,
            &mut publications,
        )
        .unwrap();
        let first = received.try_recv().expect("a join answer");
        assert!(
            matches!(
                decoded(&first),
                ProtocolMessage::JoinResponseOk {
                    permission: Permission::Read,
                    ..
                }
            ),
            "{room:?}: {:?}",
            decoded(&first)
        );
        let catch_up = received.try_recv().expect("the copy's catch-up");
        assert!(matches!(
            decoded(&catch_up),
            ProtocolMessage::DocUpdate { .. }
        ));
        while received.try_recv().is_ok() {}
    }
    let update = handle_and_register(
        &f.state,
        &caller(),
        ProtocolMessage::DocUpdate {
            crdt: CrdtType::Loro,
            room_id: Room::Document(f.page).to_id(),
            updates: vec![f.type_into_page("after removal ")],
            batch_id: BatchId([31; 8]),
        },
        who,
        &outgoing,
        &mut publications,
    )
    .unwrap();
    assert_eq!(acked(&update), UpdateStatusCode::PermissionDenied);
    assert!(update.broadcast.is_none() && !update.durable_change);
}

/// **An own-copy room never receives another connection's update.** The
/// Owner writes in the same room; an ordinary subscriber is relayed the
/// update, the former member's own-copy subscription is not, and nothing is
/// queued for it after its join.
#[test]
fn an_own_copy_room_is_never_relayed_an_update() {
    let f = Fixture::new();
    let (editor, _, _) = removed_editor(&f);
    let room = Room::Document(f.page);
    let former = f.state.rooms.next_connection();
    let (former_out, mut former_in) = tokio::sync::mpsc::unbounded_channel();
    handle_and_register(
        &f.state,
        &caller(),
        join(&room),
        former,
        &former_out,
        &mut HashMap::new(),
    )
    .unwrap();
    let joined = former_in
        .try_recv()
        .expect("the former member's join answer");
    assert!(
        matches!(decoded(&joined), ProtocolMessage::JoinResponseOk { .. }),
        "the own-copy room was never joined: {:?}",
        decoded(&joined)
    );
    while former_in.try_recv().is_ok() {}

    f.act_as(f.owner.profile);
    let reader = f.state.rooms.next_connection();
    let (reader_out, mut reader_in) = tokio::sync::mpsc::unbounded_channel();
    handle_and_register(
        &f.state,
        &caller(),
        join(&room),
        reader,
        &reader_out,
        &mut HashMap::new(),
    )
    .unwrap();
    while reader_in.try_recv().is_ok() {}
    let outcome = f.update(&room.to_id(), f.type_into_page("owner "));
    assert_eq!(acked(&outcome), UpdateStatusCode::Ok);
    let frames: Vec<Vec<u8>> = outcome
        .broadcast
        .iter()
        .map(|message| loro_protocol::encoding::encode(message).unwrap())
        .collect();
    let writer = f.state.rooms.next_connection();
    let reached = f.state.rooms.broadcast_many(&room, writer, &frames);
    assert_eq!(reached, 1, "only the ordinary subscriber is reached");
    assert!(
        reader_in.try_recv().is_ok(),
        "the ordinary subscriber is relayed"
    );
    assert!(
        former_in.try_recv().is_err(),
        "the own-copy subscription of {editor:?} was relayed an update"
    );
}

/// **Being admitted again ends the own-copy permit.** Its basis pins the
/// governance position, so the next frame through it is refused (the room
/// then asks the client to rejoin), the person can no longer take an
/// own-copy permit, and the ordinary permit opens again with an actor.
#[test]
fn an_own_copy_permit_does_not_survive_being_admitted_again() {
    let f = Fixture::new();
    let (editor, grant, removal) = removed_editor(&f);
    let permit = f
        .store()
        .local_client()
        .prepare_own_copy_read(f.workspace, f.page)
        .unwrap();
    assert!(permit.is_own_copy());
    let mut published = 0;
    f.store()
        .publish_local_read_frame(&permit, &mut || {
            published += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(published, 1, "the own copy is served before readmission");

    admit_again(&f, editor, grant, removal);
    let stale = f.store().publish_local_read_frame(&permit, &mut || {
        published += 1;
        Ok(())
    });
    assert!(stale.is_err(), "an own-copy permit outlived readmission");
    assert_eq!(published, 1);
    assert_eq!(
        own_copy(&f, f.page).err().map(|e| e.code()),
        Some(Code::Forbidden),
        "a current member took an own-copy permit"
    );
    let ordinary = f
        .store()
        .local_client()
        .prepare_local_read_publication(f.workspace, f.page)
        .unwrap();
    assert!(!ordinary.is_own_copy());
}

/// **Only a former member gets one.** A current Owner and a current Viewer
/// are refused, so is a Profile that was never admitted, a private
/// workspace, and a caller that is not the local client.
#[test]
fn nobody_but_a_former_member_gets_an_own_copy_permit() {
    let f = Fixture::new();
    for current in [f.owner.profile, f.member(Role::Viewer).0] {
        f.act_as(current);
        assert_eq!(
            own_copy(&f, f.page).err().map(|e| e.code()),
            Some(Code::Forbidden)
        );
    }
    let stranger = f
        .store()
        .create_profile("Stranger", None, None, Locale::parse("en").unwrap(), at())
        .unwrap()
        .id;
    let actor = bound(stranger, [2; 16]);
    f.keys.actors.lock().unwrap().push(actor.clone());
    f.members.0.lock().unwrap().insert(stranger, actor);
    f.act_as(stranger);
    let never = own_copy(&f, f.page)
        .err()
        .expect("a never-member is refused");
    assert_eq!(never.standing(), Some(Standing::NOT_A_MEMBER));
    removed_editor(&f);
    assert_eq!(own_copy(&f, f.page).ok(), Some(true));
    assert!(
        f.store()
            .local_client()
            .prepare_own_copy_read(f.private, f.private_page)
            .is_err(),
        "a private workspace is not anyone's former copy"
    );
    assert!(
        f.store()
            .prepare_own_copy_read(f.workspace, f.page)
            .is_err(),
        "a caller that is not the local client took an own-copy permit"
    );
}

/// **The permit cache never crosses the two.** While an ordinary permit is
/// held for the page, a former member's request gets an own-copy permit,
/// not that one; while an own-copy permit is held, an ordinary request
/// (after readmission) gets an ordinary permit with an actor, not that one.
/// And while an own-copy permit is live, the collaborator identity the live
/// session starts from still refuses.
#[test]
fn the_permit_cache_never_hands_one_kind_for_the_other() {
    let f = Fixture::new();
    let ordinary = f
        .store()
        .local_client()
        .prepare_local_read_publication(f.workspace, f.page)
        .unwrap();
    assert!(!ordinary.is_own_copy());
    let (editor, grant, removal) = removed_editor(&f);
    let held = f
        .store()
        .local_client()
        .prepare_own_copy_read(f.workspace, f.page)
        .unwrap();
    assert!(
        held.is_own_copy(),
        "an ordinary permit was handed to an own-copy read"
    );
    assert_eq!(
        f.store()
            .prepare_collaborator_identity(f.workspace)
            .err()
            .and_then(|e| e.standing().map(str::to_owned))
            .as_deref(),
        Some(Standing::NO_LONGER_A_MEMBER)
    );
    admit_again(&f, editor, grant, removal);
    let fresh = f
        .store()
        .local_client()
        .prepare_local_read_publication(f.workspace, f.page)
        .unwrap();
    assert!(
        !fresh.is_own_copy(),
        "an own-copy permit was handed to an ordinary read"
    );
    drop((ordinary, held, fresh));
}

/// **The manifest route states the ending.** A removed Editor's manifest
/// answer carries the sharing identity, `ended: removed`, the role held when
/// it ended, no write permission and no publication basis. A never-member is
/// refused as before.
#[tokio::test]
async fn the_manifest_states_a_removed_members_ending() {
    let f = Fixture::new();
    removed_editor(&f);
    let (status, body) = status_and_body(
        &f.state,
        "GET",
        format!("/v1/workspaces/{}/manifest", f.workspace.to_storage()),
        None,
    )
    .await;
    assert!(status.is_success(), "{status}: {body}");
    let reference: koru_store_wire::ManifestRef = serde_json::from_value(body).unwrap();
    let stated = reference.sharing.expect("a shared workspace states itself");
    assert_eq!(
        stated.ended,
        Some(koru_store_wire::MembershipEnded::Removed)
    );
    assert_eq!(stated.role, koru_store_wire::MemberRole::Editor);
    assert!(!stated.may_write && stated.publication_basis.is_none());
    assert_eq!(stated.genesis_id(), Some(f.genesis.id().unwrap()));

    let stranger = f
        .store()
        .create_profile("Stranger", None, None, Locale::parse("en").unwrap(), at())
        .unwrap()
        .id;
    let actor = bound(stranger, [2; 16]);
    f.keys.actors.lock().unwrap().push(actor.clone());
    f.members.0.lock().unwrap().insert(stranger, actor);
    f.act_as(stranger);
    let (status, body) = status_and_body(
        &f.state,
        "GET",
        format!("/v1/workspaces/{}/manifest", f.workspace.to_storage()),
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["standing"], Standing::NOT_A_MEMBER);
}

/// **An own-copy room is nobody's live interest.** Relays skip it, and so
/// do the Store's other readers of "who is watching this document": the
/// Cloud driver's live interests and `watching` (`rooms.documents()`,
/// `rooms.subscribers(..) > 0`) and blob hydration. A former member's open
/// copy never makes the Store keep a document live.
#[test]
fn an_own_copy_room_is_nobodys_live_interest() {
    let f = Fixture::new();
    removed_editor(&f);
    let room = Room::Document(f.page);
    let who = f.state.rooms.next_connection();
    let (outgoing, mut received) = tokio::sync::mpsc::unbounded_channel();
    handle_and_register(
        &f.state,
        &caller(),
        join(&room),
        who,
        &outgoing,
        &mut HashMap::new(),
    )
    .unwrap();
    assert!(matches!(
        decoded(&received.try_recv().expect("a join answer")),
        ProtocolMessage::JoinResponseOk { .. }
    ));
    assert!(
        !f.state.rooms.documents().contains(&f.page),
        "the own-copy room is listed as a live document interest"
    );
    assert_eq!(
        f.state.rooms.subscribers(&room),
        0,
        "the own-copy room counts as someone watching the document"
    );
}

/// **An ordinary subscriber beside an own-copy one still counts.** The
/// exclusion is per subscription: a room the Owner also watches stays a live
/// interest, counted once.
#[test]
fn an_ordinary_subscriber_beside_an_own_copy_one_still_counts() {
    let f = Fixture::new();
    removed_editor(&f);
    let room = Room::Document(f.page);
    let former = f.state.rooms.next_connection();
    let (former_out, _former_in) = tokio::sync::mpsc::unbounded_channel();
    handle_and_register(
        &f.state,
        &caller(),
        join(&room),
        former,
        &former_out,
        &mut HashMap::new(),
    )
    .unwrap();
    f.act_as(f.owner.profile);
    let owner = f.state.rooms.next_connection();
    let (owner_out, _owner_in) = tokio::sync::mpsc::unbounded_channel();
    handle_and_register(
        &f.state,
        &caller(),
        join(&room),
        owner,
        &owner_out,
        &mut HashMap::new(),
    )
    .unwrap();
    assert!(f.state.rooms.documents().contains(&f.page));
    assert_eq!(f.state.rooms.subscribers(&room), 1);
}

/// **A join carrying a branch from before the loss still opens the copy,
/// and the branch's work stays preserved.** The Editor's window registered a
/// branch while a member; after the removal it rejoins with that branch's
/// auth. The join is served read-only as the person's own copy instead of
/// failing, and the branch is held: its work is kept, never published.
#[test]
fn a_join_carrying_an_old_branch_opens_the_copy_and_holds_the_branch() {
    use koru_store_core::local_pending::*;
    let f = Fixture::new();
    let (editor, grant) = f.member(Role::Editor);
    f.act_as(editor);
    let basis = f
        .store()
        .local_client()
        .local_sharing(f.workspace)
        .unwrap()
        .unwrap()
        .publication_basis
        .expect("an Editor writes");
    let publication = LocalPublicationV1 {
        branch_id: LocalPendingBranchId::new(),
        basis,
    };
    f.store()
        .local_client()
        .admit_local_pending_room(&publication, Some(f.page), true, true)
        .expect("registered while a member");
    let remove = f.sign(
        &[grant],
        Action::Remove {
            target: editor,
            expected: Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            },
        },
    );
    f.store()
        .apply_governance_fact(&remove, f.keys.as_ref(), at())
        .unwrap();
    let auth = serde_json::to_vec(&LocalPendingAuthV1 {
        version: AUTH_VERSION,
        publication: publication.clone(),
    })
    .unwrap();
    let room = Room::Document(f.page);
    let who = f.state.rooms.next_connection();
    let (outgoing, mut received) = tokio::sync::mpsc::unbounded_channel();
    let mut publications = HashMap::new();
    handle_and_register(
        &f.state,
        &caller(),
        ProtocolMessage::JoinRequest {
            crdt: CrdtType::Loro,
            room_id: room.to_id(),
            auth,
            version: vec![],
        },
        who,
        &outgoing,
        &mut publications,
    )
    .unwrap();
    assert!(
        matches!(
            decoded(&received.try_recv().expect("a join answer")),
            ProtocolMessage::JoinResponseOk {
                permission: Permission::Read,
                ..
            }
        ),
        "the copy did not open"
    );
    assert!(
        publications.is_empty(),
        "the old branch was kept as a write context"
    );
    let (_, states, _) = f
        .store()
        .local_client()
        .probe_local_pending(
            f.workspace,
            &[LocalPendingRegistration {
                branch_id: publication.branch_id,
                document: f.page,
                kind: LocalPendingResourceKind::Content,
                basis: Some(publication.basis.clone()),
                observed_held: false,
            }],
            true,
            true,
        )
        .unwrap();
    assert!(
        matches!(states[0].status, LocalPendingStatus::Held(_)),
        "the old branch is not held: {:?}",
        states[0].status
    );
}
