// SPDX-License-Identifier: MPL-2.0

//! What a member's app reads to say how their work is reaching the others
//! (`GET /v1/workspaces/{id}/sharing/delivery`): whether this device is
//! online, the members it has a live session with now, and the documents
//! recorded as not syncing with a member and which way. Two real Stores, as
//! the rest of this file.

use super::*;
use koru_store_api::routes::workspaces::invitations::InvitationService;
use koru_store_wire::{ConnectedMember, DocumentNotSyncing, NotSyncingDirection};

/// Before a session: online, nobody connected, nothing recorded. With one:
/// the other member is named. After a paste past the per-edit bounds, which
/// the receiver refuses and the sender then stops sending: each side names
/// the document, its title, the member, and its own direction; the session
/// is still there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_delivery_names_the_connected_member_and_a_document_that_does_not_cross() {
    use crate::daemon::invitations::live::session::{NOT_RECEIVING, NOT_SENDING};
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;

    let alone = a.host.delivery(workspace).await.unwrap();
    assert!(alone.online, "the listener holds its registration");
    assert_eq!(alone.local_role, MemberRole::Owner);
    assert!(alone.connected.is_empty(), "{alone:?}");
    assert!(alone.not_syncing.is_empty(), "{alone:?}");

    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    let on_a = a.host.delivery(workspace).await.unwrap();
    let on_b = b.host.delivery(workspace).await.unwrap();
    let (b_editor, a_owner) = (
        ConnectedMember {
            profile: b.profile(),
            role: MemberRole::Editor,
        },
        ConnectedMember {
            profile: a.profile(),
            role: MemberRole::Owner,
        },
    );
    assert_eq!(on_a.connected, [b_editor]);
    assert_eq!(on_b.connected, [a_owner]);
    assert_eq!(on_b.local_role, MemberRole::Editor);
    assert!(on_a.not_syncing.is_empty() && on_b.not_syncing.is_empty());

    tokio::time::sleep(Duration::from_millis(500)).await;
    paste_on(&a, workspace, document, 2_100, 1_024);
    let (to_b, to_a) = ((workspace, b.profile()), (workspace, a.profile()));
    eventually_within(
        Duration::from_secs(90),
        || {
            a.host.live().not_syncing(&to_b, document) == Some(NOT_SENDING)
                && b.host.live().not_syncing(&to_a, document) == Some(NOT_RECEIVING)
        },
        "the document past the bounds was not recorded as not syncing on both sides",
    )
    .await;
    let on_a = a.host.delivery(workspace).await.unwrap();
    let on_b = b.host.delivery(workspace).await.unwrap();
    assert_eq!(
        on_a.not_syncing,
        [DocumentNotSyncing {
            document,
            title: "Shared page".into(),
            member: b.profile(),
            direction: NotSyncingDirection::Sending,
        }]
    );
    assert_eq!(
        on_b.not_syncing,
        [DocumentNotSyncing {
            document,
            title: "Shared page".into(),
            member: a.profile(),
            direction: NotSyncingDirection::Receiving,
        }]
    );
    assert_eq!(on_a.connected, [b_editor], "the session stayed");
    assert!(on_a.online && on_b.online);
    b.stop().await;
    a.stop().await;
}

/// **A build that carries nothing between members is refused the delivery
/// read** (the build gate forced closed; process-wide, so run alone), with
/// the same refusal its sessions get, instead of being answered "offline"
/// for ever: the app reads a refusal as nothing to say, so no shared
/// document there carries the delivery mark for good. An internal build is
/// answered as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable Live gate: run alone"]
async fn live_a_build_that_carries_nothing_between_members_is_refused_the_delivery_read() {
    use crate::daemon::foreign_governance::ANSWER_AS_PUBLISHED;
    let root = tempfile::tempdir().unwrap();
    let a = LiveNode::create(root.path(), 83).await;
    a.fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    let workspace = a.fixture.workspace;
    let open = a.host.delivery(workspace).await;
    ANSWER_AS_PUBLISHED.store(true, Ordering::SeqCst);
    let closed = a.host.delivery(workspace).await;
    ANSWER_AS_PUBLISHED.store(false, Ordering::SeqCst);
    let open = open.expect("an internal build is answered");
    assert_eq!(open.local_role, MemberRole::Owner);
    let refused = closed.expect_err("a build that carries nothing was answered");
    assert_eq!(
        refused.code(),
        koru_store_core::Code::BundleFormatUnsupported
    );
    a.stop().await;
}
