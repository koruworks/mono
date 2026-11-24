// SPDX-License-Identifier: MPL-2.0

//! Rejoining into the copy a person already has (Q66), between two real
//! Stores as the rest of this file. A Join recognised as a rejoin merges only
//! the membership record into the copy, rebuilt from the incoming one; the
//! document list, edits made apart and new documents then reconcile through
//! the live sessions. Explicit like its neighbours: disposable roots on disk
//! and loopback sockets.

use super::*;

/// `node`'s copy of `workspace` as stored, byte for byte where it matters:
/// the membership record's journal and position, read straight from the
/// copy's database (a copy in the Trash is not read through the Store), and
/// whether the copy is in the Trash.
fn copy_state(
    node: &LiveNode,
    root: &std::path::Path,
    workspace: WorkspaceId,
) -> ((Vec<Vec<u8>>, Vec<u8>), bool) {
    let connection = rusqlite::Connection::open_with_flags(
        SqliteBackend::new(root).workspace_db(workspace),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let position: Vec<u8> = connection
        .query_row(
            "SELECT version_vector FROM loro_documents WHERE kind = 'governance'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let journal = connection
        .prepare(
            "SELECT update_bytes FROM loro_updates WHERE document_id = (SELECT id FROM loro_documents WHERE kind = 'governance') ORDER BY seq",
        )
        .unwrap()
        .query_map([], |row| row.get::<_, Vec<u8>>(0))
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    let deleted = node
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .workspace_including_deleted(workspace)
        .unwrap()
        .deleted_at
        .is_some();
    ((journal, position), deleted)
}

/// `b` previews an invitation of `a`'s with `role`, and answers the preview.
async fn preview(
    a: &LiveNode,
    b: &LiveNode,
    role: MemberRole,
) -> (
    admission::code::InvitationCodeText,
    koru_store_wire::WorkspaceJoinPreview,
) {
    let code = issue(a, role).await;
    let bf = &b.fixture;
    let preview = tokio::time::timeout(
        BOUND,
        bf.state.join_service().unwrap().preview(
            bf.profile,
            koru_store_wire::PreviewWorkspaceJoin {
                expected_profile: bf.profile,
                code: code.clone(),
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();
    (code, preview)
}

/// Accept `preview` for `code`, acknowledging the rejoin or not. Answers the
/// operation, or the Store's refusal.
async fn accept(
    b: &LiveNode,
    code: admission::code::InvitationCodeText,
    preview: koru_store_wire::WorkspaceJoinPreview,
    acknowledged: bool,
) -> std::result::Result<koru_store_core::ids::WorkspaceAdoptionId, Error> {
    let koru_store_wire::WorkspaceJoinPreview::Ready {
        consent,
        member: Some(member),
        blocker: None,
        ..
    } = preview
    else {
        panic!("the preview did not offer the workspace");
    };
    let bf = &b.fixture;
    let operation = koru_store_core::ids::WorkspaceAdoptionId::new();
    bf.state
        .join_service()
        .unwrap()
        .accept(
            bf.profile,
            operation,
            koru_store_wire::AcceptWorkspaceJoin::Start {
                expected_profile: bf.profile,
                code,
                consent,
                confirmed_member: member,
                rejoin: acknowledged,
            },
        )
        .await
        .map(|_| operation)
}

/// Wait for `operation` on `b` to leave Pending, and answer its state.
async fn settled(
    b: &LiveNode,
    operation: koru_store_core::ids::WorkspaceAdoptionId,
) -> koru_store_wire::WorkspaceJoinState {
    let joins = b.fixture.state.join_service().unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match joins
                .status(b.fixture.profile, operation)
                .await
                .unwrap()
                .state
            {
                koru_store_wire::WorkspaceJoinState::Pending { .. } => {
                    tokio::time::sleep(Duration::from_millis(10)).await
                }
                other => return other,
            }
        }
    })
    .await
    .expect("the Join never settled")
}

/// `b` rejoins `a`'s shared workspace with `role`, through the real Join,
/// having seen (acknowledged) the rejoin the preview announced.
pub(super) async fn rejoin(a: &LiveNode, b: &LiveNode, role: MemberRole) {
    let (code, preview) = preview(a, b, role).await;
    assert!(
        matches!(
            preview,
            koru_store_wire::WorkspaceJoinPreview::Ready {
                rejoin: Some(_),
                blocker: None,
                ..
            }
        ),
        "the preview did not announce a rejoin"
    );
    let operation = accept(b, code, preview, true).await.unwrap();
    match settled(b, operation).await {
        koru_store_wire::WorkspaceJoinState::Complete { workspace } => {
            assert_eq!(workspace, a.fixture.workspace)
        }
        other => panic!("the rejoin stopped before it completed: {other:?}"),
    }
    let workspace = a.fixture.workspace;
    tokio::time::timeout(Duration::from_secs(30), async {
        while !(a.host.live().has_roster(workspace, b.profile())
            && b.host.live().has_roster(workspace, a.profile()))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the live rosters did not take in the rejoin");
}

/// `a` and `b` exchange everything through one session, then are apart.
async fn synced_then_apart(a: &LiveNode, b: &LiveNode, document: DocumentId) {
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(a, 1).await;
    wait_held(b, 1).await;
    eventually_within(
        Duration::from_secs(30),
        || document_of(a, workspace, document) == document_of(b, workspace, document),
        "the copies did not converge before the removal",
    )
    .await;
    a.host.live().cancel_all();
    b.host.live().cancel_all();
    wait_held(a, 0).await;
    wait_held(b, 0).await;
}

/// `a` removes `b` without telling them: `b`'s copy still counts itself a
/// member, and its Store takes what `b` types, which nobody accepts.
pub(super) async fn removed_untold(a: &LiveNode, b: &LiveNode) {
    let workspace = a.fixture.workspace;
    a.fixture
        .state
        .store
        .lock()
        .unwrap()
        .set_removal_told(workspace, b.profile(), b.generation(workspace), false)
        .unwrap();
    remove(a, b.profile()).await;
    a.settle(2).await;
}

/// **A person removed without being told, who went on working, rejoins as
/// an Editor and everything reconciles.** B's own copy still counted B a
/// member, so B's Store took what B typed after the removal, and B stated a
/// new name nobody else ever accepted. A typed and created a document
/// meanwhile. A invites B again; the preview announces a rejoin; B rejoins:
/// the copy keeps its id and place, its membership record is rebuilt from
/// A's (B's unaccepted name fact is gone from it), and B is an Editor at a
/// new generation. Over the ordinary live session B's edits made while away
/// reach A, A's edits and the new document reach B, and B's later Leave,
/// signed over the rebuilt record, is accepted by A.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live rejoin gate"]
async fn live_rejoin_as_an_editor_after_an_untold_removal_reconciles_everything() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    type_on(&a, workspace, document, "the Owner, together");
    type_on(&b, workspace, document, "the member, together");
    synced_then_apart(&a, &b, document).await;
    let before = b.generation(workspace);

    removed_untold(&a, &b).await;
    let from_a = type_on(&a, workspace, document, "the Owner, while B was away");
    let created = create_on(&a, workspace, "made while B was away");
    let from_b = type_on(&b, workspace, document, "B, removed and not told");
    let unaccepted = rename(&b, workspace, "B, renamed while away").await;
    assert_eq!(role_in(&b, workspace, b.profile()), Some(Role::Editor));
    assert!(ids_of(&b, workspace).contains(&unaccepted));

    rejoin(&a, &b, MemberRole::Editor).await;
    // The window lists and opens the rejoined copy only when this read
    // verifies it and its listing agrees.
    crate::daemon::first_share::tests::invitation_network::assert_openable(
        &b.fixture.state,
        b.profile(),
        workspace,
        "the rejoined copy",
    );
    assert_eq!(role_in(&b, workspace, b.profile()), Some(Role::Editor));
    assert_ne!(
        b.generation(workspace),
        before,
        "the rejoin is a new generation"
    );
    assert!(
        !ids_of(&b, workspace).contains(&unaccepted),
        "a fact nobody accepted stayed in the rebuilt record"
    );
    assert!(
        ids_of(&b, workspace).is_subset(&ids_of(&a, workspace)),
        "the rebuilt record holds a fact the Owner lacks"
    );
    let (_, deleted) = copy_state(&b, root_b.path(), workspace);
    assert!(!deleted);
    assert!(
        holds_document(&b, workspace, document, &from_b),
        "B's own edit made while away was lost by the rejoin"
    );

    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    eventually_within(
        Duration::from_secs(30),
        || {
            holds_document(&a, workspace, document, &from_b)
                && holds_document(&b, workspace, document, &from_a)
                && listed_on(&b, workspace)
                    .iter()
                    .any(|entry| entry.id == created)
        },
        "the copies did not reconcile after the rejoin",
    )
    .await;
    let (_, text) = document_of(&a, workspace, document);
    assert!(text.contains("B, removed and not told"));

    let body = body_by(
        &b,
        &b.persona,
        workspace,
        Action::Leave {
            expected: expected_of(&b, workspace, b.profile()),
        },
    );
    let leave = b
        .fixture
        .state
        .sign_and_commit_fact(body)
        .await
        .unwrap()
        .id()
        .unwrap();
    eventually_within(
        Duration::from_secs(15),
        || ids_of(&a, workspace).contains(&leave),
        "the Owner did not accept B's Leave after the rejoin",
    )
    .await;
    assert_eq!(role_in(&a, workspace, b.profile()), None);
    b.stop().await;
    a.stop().await;
}

/// **Rejoining as a Viewer sends nothing of B's until B may edit.** The same
/// untold removal and work made while away; B rejoins as a Viewer: B receives
/// A's edits, A receives nothing of B's; once A promotes B to Editor, what B
/// made while away reaches A, as any promoted member's work does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live rejoin gate"]
async fn live_rejoin_as_a_viewer_sends_nothing_until_promoted() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    synced_then_apart(&a, &b, document).await;
    removed_untold(&a, &b).await;
    let from_a = type_on(&a, workspace, document, "the Owner, while B was away");
    let from_b = type_on(&b, workspace, document, "B, removed and not told");

    rejoin(&a, &b, MemberRole::Viewer).await;
    assert_eq!(role_in(&b, workspace, b.profile()), Some(Role::Viewer));
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    eventually_within(
        Duration::from_secs(30),
        || holds_document(&b, workspace, document, &from_a),
        "the Viewer did not receive the Owner's edit",
    )
    .await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(
        !holds_document(&a, workspace, document, &from_b),
        "a Viewer's work made while away was sent"
    );
    assert!(holds_document(&b, workspace, document, &from_b));

    set_role(&a, b.profile(), Role::Editor).await;
    eventually_within(
        Duration::from_secs(30),
        || holds_document(&a, workspace, document, &from_b),
        "the promoted member's work made while away did not reach the Owner",
    )
    .await;
    b.stop().await;
    a.stop().await;
}

/// **A Join the person was not shown as a rejoin, or with a tampered code,
/// leaves the copy exactly as it was**, read-only and in the Trash; the
/// rejoin the person was shown restores it, in its finish and not before.
/// B is removed and told, so B holds a former member's copy, and presses
/// Remove copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live rejoin gate"]
async fn live_rejoin_refusals_leave_a_trashed_copy_trashed_and_the_rejoin_restores_it() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    remove(&a, b.profile()).await;
    a.settle(2).await;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    eventually_within(
        Duration::from_secs(15),
        || role_in(&b, workspace, b.profile()).is_none(),
        "B was not told of its removal",
    )
    .await;
    b.fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .delete_workspace(workspace, at())
        .expect("a former member removes their copy");
    // What the Remove copy route does beside the deletion: the copy's rooms
    // refuse every live session until the copy is live again.
    let rooms = [
        koru_store_api::rooms::Room::Manifest(workspace),
        koru_store_api::rooms::Room::Document(document),
    ];
    b.fixture.state.rooms.block_and_disconnect(&rooms);
    let joins = |room: &koru_store_api::rooms::Room| {
        let live = &b.fixture.state.rooms;
        let who = live.next_connection();
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let joined = live.join(room.clone(), who, sender);
        live.leave_all(who);
        joined
    };
    assert!(
        !rooms.iter().any(joins),
        "a removed copy's room took a session"
    );
    let copy = copy_state(&b, root_b.path(), workspace);
    assert!(copy.1, "the copy is in the Trash");

    // An Accept that did not acknowledge the rejoin: refused, nothing changed.
    let (code, ready) = preview(&a, &b, MemberRole::Editor).await;
    assert!(matches!(
        ready,
        koru_store_wire::WorkspaceJoinPreview::Ready {
            rejoin: Some(koru_store_wire::WorkspaceRejoin {
                trashed: true,
                member: false,
                ..
            }),
            ..
        }
    ));
    let refused = accept(&b, code, ready, false).await.unwrap_err();
    assert_eq!(refused.code(), Code::WorkspaceExists);
    assert_eq!(copy_state(&b, root_b.path(), workspace), copy);

    // A tampered code: refused before anything reaches the copy.
    let code = issue(&a, MemberRole::Editor).await;
    let mut tampered = code.as_str().to_owned();
    let last = tampered.pop().unwrap();
    tampered.push(if last == 'A' { 'B' } else { 'A' });
    let refused_early = match admission::code::InvitationCodeText::parse(tampered.into()) {
        Err(_) => true,
        Ok(text) => {
            let bf = &b.fixture;
            !matches!(
                bf.state
                    .join_service()
                    .unwrap()
                    .preview(
                        bf.profile,
                        koru_store_wire::PreviewWorkspaceJoin {
                            expected_profile: bf.profile,
                            code: text,
                        },
                    )
                    .await,
                Ok(koru_store_wire::WorkspaceJoinPreview::Ready { .. })
            )
        }
    };
    assert!(refused_early, "a tampered code was offered as a Join");
    assert_eq!(copy_state(&b, root_b.path(), workspace), copy);

    // The rejoin the person was shown: restored, a member again.
    rejoin(&a, &b, MemberRole::Editor).await;
    let (_, deleted) = copy_state(&b, root_b.path(), workspace);
    assert!(!deleted, "the rejoin did not restore the copy");
    assert!(
        rooms.iter().all(joins),
        "the rejoined copy still refuses its live sessions"
    );
    assert_eq!(role_in(&b, workspace, b.profile()), Some(Role::Editor));
    let (bytes, _) = honest_edit_in(&b, workspace, document, "after the rejoin");
    assert!(local_edit(&b, workspace, document, bytes, true).is_ok());
    b.stop().await;
    a.stop().await;
}

/// **A crash between the copy's commit and the catalog step is finished on
/// retry, and what an older build would do with the job is harmless.** The
/// rejoin stops right after the merge: the copy's record already admits B,
/// the job is still Ready. An older build, which knows no rejoin, would try
/// to move the stage into place: refused without replacing anything, and
/// the copy still opens through its own Join. A local retry finishes; a
/// second one changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live rejoin gate"]
async fn live_rejoin_stopped_after_the_merge_is_finished_on_retry() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, _document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    removed_untold(&a, &b).await;

    let (code, ready) = preview(&a, &b, MemberRole::Editor).await;
    crate::daemon::invitations::join::REJOIN_STOP_AFTER_MERGE
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let operation = accept(&b, code, ready, true).await.unwrap();
    let state = settled(&b, operation).await;
    assert!(
        matches!(
            state,
            koru_store_wire::WorkspaceJoinState::RetryLocal { .. }
        ),
        "{state:?}"
    );
    let job = b
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .adoption_job(b.profile(), operation)
        .unwrap()
        .unwrap();
    assert!(matches!(
        job.phase,
        koru_store_core::adoption::Phase::Ready { .. }
    ));
    // Merged: the copy itself admits B again.
    assert_eq!(role_in(&b, workspace, b.profile()), Some(Role::Editor));

    // What an older build would do: move the stage into place. Refused, and
    // the copy's directory and its own Join are untouched.
    {
        let store = b.fixture.state.store.lock().unwrap();
        let mut promotion = store.recover_adoption_promotion(&job).unwrap();
        assert_eq!(
            promotion.promote(&job).unwrap_err().code(),
            Code::WorkspaceExists
        );
    }
    assert!(
        !listed_on(&b, workspace).is_empty(),
        "the copy no longer opens"
    );

    let joins = b.fixture.state.join_service().unwrap();
    joins
        .accept(
            b.profile(),
            operation,
            koru_store_wire::AcceptWorkspaceJoin::ResumeLocal {
                expected_profile: b.profile(),
            },
        )
        .await
        .unwrap();
    match settled(&b, operation).await {
        koru_store_wire::WorkspaceJoinState::Complete { workspace: done } => {
            assert_eq!(done, workspace)
        }
        other => panic!("the retry did not finish the rejoin: {other:?}"),
    }
    let after = ids_of(&b, workspace);
    let complete = b
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .adoption_job(b.profile(), operation)
        .unwrap()
        .unwrap();
    let again = b
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .finish_rejoin(&complete, None)
        .unwrap();
    assert_eq!(again, complete, "a second finish changed the job");
    assert_eq!(
        ids_of(&b, workspace),
        after,
        "a second finish changed the record"
    );
    b.stop().await;
    a.stop().await;
}

/// `b` is removed by `a` and told on reconnect (the remover's notice).
async fn removed_and_told(a: &LiveNode, b: &LiveNode, what: &str) {
    let workspace = a.fixture.workspace;
    remove(a, b.profile()).await;
    a.settle(2).await;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    eventually_within(
        Duration::from_secs(15),
        || role_in(b, workspace, b.profile()).is_none(),
        what,
    )
    .await;
    b.host.live().cancel_all();
}

/// B rejoins with a one-off code, through the real Join; answers the code.
async fn rejoined_with(a: &LiveNode, b: &LiveNode) -> admission::code::InvitationCodeText {
    let workspace = a.fixture.workspace;
    let (code, ready) = preview(a, b, MemberRole::Editor).await;
    let operation = accept(b, code.clone(), ready, true).await.unwrap();
    assert!(matches!(
        settled(b, operation).await,
        koru_store_wire::WorkspaceJoinState::Complete { .. }
    ));
    assert_eq!(role_in(b, workspace, b.profile()), Some(Role::Editor));
    code
}

/// **Review (2026-11-16), a finding: a member removed again after a rejoin
/// is never told on reconnect.** The remover remembers, per workspace and
/// Profile and for as long as its Store runs, that it told this Profile of a
/// removal; the new membership's removal is never answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live rejoin gate"]
async fn live_rejoin_review_a_member_removed_again_after_a_rejoin_is_told() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, _document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    removed_and_told(&a, &b, "B was not told of its first removal").await;
    rejoined_with(&a, &b).await;
    removed_and_told(&a, &b, "REVIEW: B was not told of its second removal").await;
    b.stop().await;
    a.stop().await;
}

/// **Review (2026-11-16): a replayed invitation cannot make a copy writable
/// again or change it.** B rejoins with a one-off code and is removed again
/// (told or not: the copy is compared before and after); the same code,
/// presented again, changes nothing in the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live rejoin gate"]
async fn live_rejoin_review_a_replayed_code_leaves_the_copy_untouched() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, _document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    removed_and_told(&a, &b, "B was not told of its first removal").await;
    let code = rejoined_with(&a, &b).await;
    remove(&a, b.profile()).await;
    a.settle(2).await;
    let role_before = role_in(&b, workspace, b.profile());
    let copy = copy_state(&b, root_b.path(), workspace);

    let bf = &b.fixture;
    let replayed = bf
        .state
        .join_service()
        .unwrap()
        .preview(
            bf.profile,
            koru_store_wire::PreviewWorkspaceJoin {
                expected_profile: bf.profile,
                code: code.clone(),
            },
        )
        .await;
    eprintln!("the replayed code's preview: {replayed:?}");
    if let Ok(ready @ koru_store_wire::WorkspaceJoinPreview::Ready { .. }) = replayed {
        if let Ok(operation) = accept(&b, code, ready, true).await {
            let state = settled(&b, operation).await;
            eprintln!("the replayed code's Join: {state:?}");
            assert!(
                !matches!(state, koru_store_wire::WorkspaceJoinState::Complete { .. }),
                "a replayed one-off code rejoined"
            );
        }
    }
    assert_eq!(
        copy_state(&b, root_b.path(), workspace),
        copy,
        "a replayed code changed the copy"
    );
    assert_eq!(role_in(&b, workspace, b.profile()), role_before);
    b.stop().await;
    a.stop().await;
}

/// **A Leave this device held and the sharer had not heard of survives the
/// rejoin** (Q66 review). Owner A, Admin C, Editor B. B is removed without
/// being told; C then leaves, and C's Leave reaches B (through a session
/// between them) but not A. B rejoins from A, whose record lacks C's Leave:
/// B's copy still counts C as gone, where rebuilding from A's record alone
/// would have made C an Admin again on B's device.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable three-native-Store Live rejoin gate"]
async fn live_rejoin_keeps_a_leave_the_sharer_had_not_heard_of() {
    let (root_a, root_b, root_c) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (a, c) = pair(root_a.path(), root_c.path(), MemberRole::Admin).await;
    let b = LiveNode::create(root_b.path(), 83).await;
    join(&a, &b, MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    // C learns of B from A.
    c.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    eventually_within(
        Duration::from_secs(30),
        || role_in(&c, workspace, b.profile()) == Some(Role::Editor),
        "the Admin did not learn of the Editor",
    )
    .await;
    a.host.live().cancel_all();
    c.host.live().cancel_all();
    wait_held(&a, 0).await;
    wait_held(&c, 0).await;

    removed_untold(&a, &b).await;
    // C's Leave reaches B, and not A.
    b.host
        .start_live(workspace, c.profile(), c.address().await)
        .unwrap();
    wait_held(&b, 1).await;
    let body = body_by(
        &c,
        &c.persona,
        workspace,
        Action::Leave {
            expected: expected_of(&c, workspace, c.profile()),
        },
    );
    let leave = c
        .fixture
        .state
        .sign_and_commit_fact(body)
        .await
        .unwrap()
        .id()
        .unwrap();
    eventually_within(
        Duration::from_secs(15),
        || ids_of(&b, workspace).contains(&leave),
        "the Admin's Leave did not reach B",
    )
    .await;
    assert_eq!(role_in(&b, workspace, c.profile()), None);
    b.host.live().cancel_all();
    assert!(!ids_of(&a, workspace).contains(&leave));

    rejoin(&a, &b, MemberRole::Editor).await;
    assert_eq!(role_in(&b, workspace, b.profile()), Some(Role::Editor));
    assert!(
        ids_of(&b, workspace).contains(&leave),
        "the rejoin dropped a Leave this device held"
    );
    assert_eq!(
        role_in(&b, workspace, c.profile()),
        None,
        "the rejoin made the Admin who left a member again on B's device"
    );
    c.stop().await;
    b.stop().await;
    a.stop().await;
}

/// **Only gaining the right to write looks again at what the peer lacks**
/// (review of `0783c504`): a Store turn per document, per session, is spent
/// only when this side becomes able to send what it holds, never on a name
/// change or a role change that leaves its right to write as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live rejoin gate"]
async fn live_only_gaining_the_right_to_write_looks_again_at_what_the_peer_lacks() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Viewer).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    let relooks = |node: &LiveNode| node.hooks().relooks.load(Ordering::SeqCst);
    let names = ids_of(&b, workspace).len();
    rename(&a, workspace, "the Owner, renamed").await;
    eventually_within(
        Duration::from_secs(15),
        || ids_of(&b, workspace).len() > names,
        "the name change did not reach B",
    )
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        (relooks(&a), relooks(&b)),
        (0, 0),
        "a name change looked again"
    );

    set_role(&a, b.profile(), Role::Editor).await;
    eventually_within(
        Duration::from_secs(15),
        || relooks(&b) > 0,
        "gaining the right to write did not look again",
    )
    .await;
    let after = relooks(&b);
    assert_eq!(relooks(&a), 0);

    set_role(&a, b.profile(), Role::Admin).await;
    eventually_within(
        Duration::from_secs(15),
        || role_in(&b, workspace, b.profile()) == Some(Role::Admin),
        "the second role change did not reach B",
    )
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        relooks(&b),
        after,
        "a role change that kept the right to write looked again"
    );
    let _ = document;
    b.stop().await;
    a.stop().await;
}

/// Whether `node`'s copy of `document` holds everything up to `version`.
fn holds_document(
    node: &LiveNode,
    workspace: WorkspaceId,
    document: DocumentId,
    version: &loro::VersionVector,
) -> bool {
    document_of(node, workspace, document)
        .0
        .includes_vv(version)
}
