// SPDX-License-Identifier: MPL-2.0

//! Reconnect and reconcile (W14): two real Stores apart, both editing, a
//! membership change made meanwhile, then a session again. What crosses is
//! decided by the membership each side holds at the moment it judges, so a
//! change made apart is applied before anything it forbids is accepted, and
//! work it forbids stays on the device that made it. And the hand test's
//! switch: one Store taken offline in one workspace and brought back, without
//! stopping it. Two real Stores, as the rest of this file.

use super::*;
use koru_store_api::routes::workspaces::invitations::InvitationService;

/// `a` and `b` held one session, then lost it: apart from here.
async fn connected_then_apart(a: &LiveNode, b: &LiveNode) {
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(a, 1).await;
    wait_held(b, 1).await;
    // The Haves after Ready settle first.
    tokio::time::sleep(Duration::from_millis(500)).await;
    a.host.live().cancel_all();
    b.host.live().cancel_all();
    wait_held(a, 0).await;
    wait_held(b, 0).await;
}

/// Whether `node`'s copy of `document` in the shared `workspace` holds
/// everything up to `version`.
fn holds(
    node: &LiveNode,
    workspace: WorkspaceId,
    document: DocumentId,
    version: &loro::VersionVector,
) -> bool {
    document_of(node, workspace, document)
        .0
        .includes_vv(version)
}

/// **Edits made on both sides while apart converge, and a role change made
/// meanwhile is applied on reconnect.** The Owner promotes the Editor to
/// Admin while they are apart; both type. When a session returns, each copy
/// holds both edits and the same document, and the member's own copy of the
/// membership says Admin.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live reconnect gate"]
async fn live_reconnect_edits_apart_converge_and_a_role_change_made_apart_applies() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    connected_then_apart(&a, &b).await;

    set_role(&a, b.profile(), Role::Admin).await;
    let from_a = type_on(&a, workspace, document, "the Owner, apart");
    let from_b = type_on(&b, workspace, document, "the member, apart");
    assert_eq!(role_in(&b, workspace, b.profile()), Some(Role::Editor));
    assert!(!holds(&a, workspace, document, &from_b) && !holds(&b, workspace, document, &from_a));

    let started = Instant::now();
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    eventually_within(
        Duration::from_secs(30),
        || {
            let (held_a, text_a) = document_of(&a, workspace, document);
            let (held_b, text_b) = document_of(&b, workspace, document);
            held_a.includes_vv(&from_b)
                && held_b.includes_vv(&from_a)
                && held_a == held_b
                && text_a == text_b
        },
        "the copies did not converge",
    )
    .await;
    eventually_within(
        Duration::from_secs(15),
        || role_in(&b, workspace, b.profile()) == Some(Role::Admin),
        "the promotion made apart did not reach the member",
    )
    .await;
    eprintln!(
        "Live reconnect: both edits and the promotion converged in {:?}",
        started.elapsed()
    );
    let (_, text) = document_of(&a, workspace, document);
    assert!(text.contains("the Owner, apart") && text.contains("the member, apart"));
    b.stop().await;
    a.stop().await;
}

/// **What a member typed while apart, after being demoted meanwhile, is
/// refused and stays on their device.** The Owner demotes the Editor to
/// Viewer while they are apart; both type. After the reconnect the member's
/// Store holds the demotion and the Owner's edit, the Owner's copy never
/// takes the member's edit, the member's own copy still holds it, and the
/// member's Store refuses their next typing. It does not show the order in
/// which the two sides exchange membership and content: the Owner refuses by
/// the membership it already holds, whichever arrives first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live reconnect gate"]
async fn live_reconnect_an_edit_made_apart_by_a_member_demoted_meanwhile_is_refused_and_stays_home()
{
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    connected_then_apart(&a, &b).await;
    let accepted_before = a.hooks().content_accepted.load(Ordering::SeqCst);

    set_role(&a, b.profile(), Role::Viewer).await;
    let from_a = type_on(&a, workspace, document, "the Owner, apart");
    // The member's own Store has not heard of the demotion: it takes this.
    let from_b = type_on(&b, workspace, document, "the demoted member, apart");
    assert_eq!(role_in(&b, workspace, b.profile()), Some(Role::Editor));

    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    eventually_within(
        Duration::from_secs(30),
        || {
            role_in(&b, workspace, b.profile()) == Some(Role::Viewer)
                && holds(&b, workspace, document, &from_a)
        },
        "the member did not take in the demotion and the Owner's edit",
    )
    .await;
    // Long enough for the member's edit to have crossed, had it been taken.
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(
        !holds(&a, workspace, document, &from_b),
        "the Owner accepted an edit made by a member it had demoted"
    );
    assert_eq!(
        a.hooks().content_accepted.load(Ordering::SeqCst),
        accepted_before,
        "the Owner accepted content from the demoted member"
    );
    let (_, text_b) = document_of(&b, workspace, document);
    assert!(
        holds(&b, workspace, document, &from_b) && text_b.contains("the demoted member, apart"),
        "the demoted member's own edit did not stay on their device"
    );
    let (bytes, _) = honest_edit_in(&b, workspace, document, "after the demotion arrived");
    assert!(
        local_edit(&b, workspace, document, bytes, true).is_err(),
        "the member's Store still took their typing after the demotion"
    );
    b.stop().await;
    a.stop().await;
}

/// **A member removed while apart cannot bring their edits in, and receives
/// nothing made after the removal.** The Owner removes the Editor while they
/// are apart; both type. The member's dial is refused by the Owner at the
/// Begin, before any Store turn (the Owner's early refusal is counted, and
/// it admits nothing). Asked by hand to dial the removed member, the Owner
/// refuses before sending a frame, its roster no longer naming them (that
/// failure is not told apart from others by the fixture: only that the dial
/// failed and the member admitted nothing). Neither copy takes the other's
/// edit, and the member's own edit stays on their device.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live reconnect gate"]
async fn live_reconnect_a_removal_made_apart_keeps_each_sides_edits_home() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    connected_then_apart(&a, &b).await;
    let (a_ready, a_failed) = a.dials();
    let (b_ready, b_failed) = b.dials();
    let (a_early, a_admitted, b_admitted) = (
        a.hooks().refused_early.load(Ordering::SeqCst),
        a.admitted(),
        b.admitted(),
    );

    remove(&a, b.profile()).await;
    // The Owner's rosters take the removal in before the member dials: then
    // its refusal is the in-memory one at the Begin. (A Begin racing the
    // scan is refused a step later, after the roster is read again.)
    a.settle(2).await;
    let from_a = type_on(&a, workspace, document, "the Owner, after the removal");
    let from_b = type_on(&b, workspace, document, "the removed member, apart");

    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_dials(&b, b_ready, b_failed + 1).await;
    assert!(
        a.hooks().refused_early.load(Ordering::SeqCst) > a_early,
        "the Owner did not refuse the removed member's Begin before any Store turn"
    );
    assert_eq!(
        a.admitted(),
        a_admitted,
        "the Owner admitted the removed member"
    );
    a.host
        .start_live(workspace, b.profile(), b.address().await)
        .unwrap();
    wait_dials(&a, a_ready, a_failed + 1).await;
    assert_eq!(
        b.admitted(),
        b_admitted,
        "the removed member admitted the Owner"
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(a.held().is_empty() && b.held().is_empty());
    assert!(
        !holds(&a, workspace, document, &from_b),
        "the Owner took an edit from a member it had removed"
    );
    assert!(
        !holds(&b, workspace, document, &from_a),
        "the removed member received an edit made after the removal"
    );
    assert!(
        holds(&b, workspace, document, &from_b),
        "the removed member's own edit did not stay on their device"
    );
    // Not told through the session: a removal made apart reaches the
    // removed member only through a member it can still open a session
    // with, and the Owner refuses it at the Begin.
    eprintln!(
        "Live reconnect: the removed member's own copy says {:?}",
        role_in(&b, workspace, b.profile())
    );
    b.stop().await;
    a.stop().await;
}

/// Two nodes that keep sessions on their own, `b` an Editor of a workspace
/// `a` shared holding one document with content.
async fn auto_pair_with_document(
    root_a: &std::path::Path,
    root_b: &std::path::Path,
) -> (LiveNode, LiveNode, DocumentId) {
    let a = LiveNode::create_auto(root_a, 81).await;
    let b = LiveNode::create_auto(root_b, 82).await;
    a.fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    let document = a
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .create_document(
            a.fixture.workspace,
            "Shared page",
            koru_core::explore::KIND_DOCUMENT,
            None,
            None,
            at(),
        )
        .unwrap()
        .0;
    type_on(&a, a.fixture.workspace, document, "first words");
    join(&a, &b, MemberRole::Editor).await;
    (a, b, document)
}

/// **Working offline in one workspace, without stopping anything.** With a
/// session up, the Owner's Store is told to work offline: the session ends
/// on both sides within seconds, the Owner's delivery reads offline, and
/// nothing crosses while it lasts, however often the member dials. Told to
/// come back, a session returns on its own and the edits made apart
/// converge. The Store, its listener and the member's Store run throughout.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live reconnect gate"]
async fn live_working_offline_ends_the_sessions_and_going_back_online_converges() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) = auto_pair_with_document(root_a.path(), root_b.path()).await;
    let workspace = a.fixture.workspace;
    one_session(&a, &b).await;
    assert!(!a.host.delivery(workspace).await.unwrap().working_offline);

    let went = Instant::now();
    let answer = a.host.set_working_offline(workspace, true).await.unwrap();
    assert!(answer.working_offline && !answer.online, "{answer:?}");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !(a.held().is_empty() && b.held().is_empty()) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("working offline did not end the session on both sides within 5 s");
    eprintln!(
        "Live offline: the session ended on both sides in {:?}",
        went.elapsed()
    );
    let reading = a.host.delivery(workspace).await.unwrap();
    assert!(
        reading.working_offline && !reading.online && reading.connected.is_empty(),
        "{reading:?}"
    );
    assert!(b.host.delivery(workspace).await.unwrap().online);

    let from_a = type_on(&a, workspace, document, "the Owner, offline");
    let from_b = type_on(
        &b,
        workspace,
        document,
        "the member, while the Owner is offline",
    );
    // The member keeps dialing on its own back-off; the Owner keeps no
    // session and dials nobody.
    let dials = a.dials();
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert!(
        a.held().is_empty() && b.held().is_empty(),
        "a session came back"
    );
    assert_eq!(a.dials(), dials, "the Store held offline dialed a member");
    assert!(!holds(&a, workspace, document, &from_b) && !holds(&b, workspace, document, &from_a));

    let back = Instant::now();
    let answer = a.host.set_working_offline(workspace, false).await.unwrap();
    assert!(!answer.working_offline && answer.online, "{answer:?}");
    one_session(&a, &b).await;
    eventually_within(
        Duration::from_secs(30),
        || {
            let (held_a, _) = document_of(&a, workspace, document);
            let (held_b, _) = document_of(&b, workspace, document);
            held_a.includes_vv(&from_b) && held_b.includes_vv(&from_a) && held_a == held_b
        },
        "the edits made apart did not converge once back online",
    )
    .await;
    eprintln!(
        "Live offline: back online and converged in {:?}",
        back.elapsed()
    );
    b.stop().await;
    a.stop().await;
}
