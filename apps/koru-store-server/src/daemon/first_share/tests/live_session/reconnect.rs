// SPDX-License-Identifier: MPL-2.0

//! Reconnect and reconcile (W14): two real Stores apart, both editing, a
//! membership change made meanwhile, then a session again. What crosses is
//! decided by the membership each side holds at the moment it judges, so a
//! change made apart is applied before anything it forbids is accepted, and
//! work it forbids stays on the device that made it. And the hand test's
//! switch: one Store taken offline in one workspace and brought back, without
//! stopping it. Two real Stores, as the rest of this file.

use super::*;
use crate::daemon::invitations::live::protocol::TerminalMode;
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

/// **A member removed while apart is told when it comes back, cannot bring
/// their edits in, and receives nothing made after the removal.** The Owner
/// removes the Editor while they are apart; both type, and the member has
/// the document open. The member's dial is answered with its removal in
/// Ready's place and never admitted: the member's own copy then says it is
/// no longer a member, its open document is told to join again (the app's
/// access-loss path, as for a removal made while connected), and its Store
/// refuses its next typing. Asked by hand to dial the removed member, the
/// Owner refuses before sending a frame, its roster no longer naming them.
/// Neither copy takes the other's edit, and the member's own edit stays on
/// their device.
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
    let (a_admitted, b_admitted) = (a.admitted(), b.admitted());

    remove(&a, b.profile()).await;
    // The Owner's rosters take the removal in before the member dials: then
    // its answer starts from the in-memory removal at the Begin. (A Begin
    // racing the scan is refused, after the roster is read again.)
    a.settle(2).await;
    let from_a = type_on(&a, workspace, document, "the Owner, after the removal");
    let from_b = type_on(&b, workspace, document, "the removed member, apart");
    let mut room_b = subscribe(&b, workspace, document);
    assert_eq!(role_in(&b, workspace, b.profile()), Some(Role::Editor));

    let started = Instant::now();
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_dials(&b, b_ready, b_failed + 1).await;
    eventually_within(
        Duration::from_secs(15),
        || role_in(&b, workspace, b.profile()).is_none(),
        "the member removed apart was not told when it came back",
    )
    .await;
    eprintln!(
        "Live reconnect: the member removed apart took its removal {:?} after dialing",
        started.elapsed()
    );
    assert_eq!(notices(&a).accepted.load(Ordering::SeqCst), 1);
    assert_eq!(notices(&b).taken.load(Ordering::SeqCst), 1);
    let told = loop {
        match room_frame(&mut room_b, Duration::from_secs(15)).await {
            Some(loro_protocol::protocol::ProtocolMessage::RoomError { code, .. }) => {
                break Some(code);
            }
            Some(_) => continue,
            None => break None,
        }
    };
    assert!(
        matches!(
            told,
            Some(loro_protocol::protocol::RoomErrorCode::RejoinSuggested)
        ),
        "the removed member's open document was not told: {told:?}"
    );
    let (bytes, _) = honest_edit_in(&b, workspace, document, "after the removal arrived");
    assert!(
        local_edit(&b, workspace, document, bytes, true).is_err(),
        "the member's Store still took their typing after taking its removal"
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
    b.stop().await;
    a.stop().await;
}

/// `b` holds every membership fact `a` holds, through one session, then they
/// are apart: a removal `a` makes next is made over facts `b` holds.
async fn synced_then_apart(a: &LiveNode, b: &LiveNode) {
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(a, 1).await;
    wait_held(b, 1).await;
    eventually_within(
        Duration::from_secs(30),
        || ids_of(a, workspace).is_subset(&ids_of(b, workspace)),
        "the member did not take every fact the Owner holds",
    )
    .await;
    a.host.live().cancel_all();
    b.host.live().cancel_all();
    wait_held(a, 0).await;
    wait_held(b, 0).await;
}

/// The removal notices `node`'s Store answered and took.
fn notices(node: &LiveNode) -> &crate::daemon::invitations::live::session::notice::Notices {
    &node.host.live().notices
}

/// `b`'s handshake by hand with `a` up to the frame `a` sends in Ready's
/// place, through `b`'s own signer.
async fn removed_by_hand(
    a: &LiveNode,
    b: &LiveNode,
    nonce: u8,
) -> (CollaboratorSession, Option<Frame>) {
    review_honest_by_hand(a, a, b, nonce).await
}

/// **The remover answers a removed member's Begin with its removal, once a
/// while.** By hand as the removed member: after an honest Proof the Owner
/// sends the final notice where Ready would be (an earlier build of the
/// member refuses there, as it was refused before, and the Owner sends
/// nothing more). A second Begin inside the wait is refused before any Store
/// turn. Then it gets exactly the terminal of its own removal, right after
/// the final notice and without sending anything first. A Begin naming
/// another generation is refused at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live reconnect gate"]
async fn live_reconnect_a_removed_members_begin_is_answered_once_a_while_and_only_with_its_removal()
{
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let every = Duration::from_secs(2);
    *notices(&a).every.lock().unwrap() = Some(every);
    synced_then_apart(&a, &b).await;
    let held = ids_of(&b, workspace);
    let admitted = a.admitted();
    remove(&a, b.profile()).await;
    a.settle(2).await;
    let reference = b.persona.reference();

    // An earlier build of the member: it wanted Ready, and stops here.
    let (transport, reply) = removed_by_hand(&a, &b, 1).await;
    assert!(
        matches!(
            reply,
            Some(Frame::Unavailable {
                reason: UnavailableReason::AuthorityChanged,
                transfer: None
            })
        ),
        "the Owner did not answer the removed member with the final notice: {}",
        describe(&reply)
    );
    drop(transport);
    assert_eq!(notices(&a).answered_begins.load(Ordering::SeqCst), 1);

    // Inside the wait: refused before any Store turn.
    let early = a.hooks().refused_early.load(Ordering::SeqCst);
    refused_before_challenge(&b, &a, opening(&a, &b, 2)).await;
    assert!(a.hooks().refused_early.load(Ordering::SeqCst) > early);
    assert_eq!(notices(&a).answered_begins.load(Ordering::SeqCst), 1);

    // Exactly the terminal of its own removal.
    tokio::time::sleep(every).await;
    let (mut transport, reply) = removed_by_hand(&a, &b, 4).await;
    assert!(matches!(
        reply,
        Some(Frame::Unavailable { transfer: None, .. })
    ));
    // It follows the final notice at once: the member sends nothing first.
    let header = next(&mut transport, BOUND).await;
    let Some(Frame::GovernanceHeader {
        terminal: Some(terminal),
        ..
    }) = &header
    else {
        panic!("no terminal for the removed member: {}", describe(&header));
    };
    assert_eq!(terminal.mode, TerminalMode::RecipientRemoved);
    assert_eq!(terminal.profile, b.profile());
    assert_eq!(terminal.generation, b.generation(workspace));
    assert!(!held.contains(&terminal.loss));
    assert_eq!(notices(&a).sent.load(Ordering::SeqCst), 1);
    drop(transport);

    // Another generation of the same member: refused at once.
    tokio::time::sleep(every).await;
    let answered = notices(&a).answered_begins.load(Ordering::SeqCst);
    let Frame::Begin {
        workspace: at,
        genesis,
        nonce,
        ..
    } = opening(&a, &b, 5)
    else {
        unreachable!()
    };
    refused_before_challenge(
        &b,
        &a,
        Frame::Begin {
            workspace: at,
            genesis,
            generation: Generation::Granted(FactId([7; 32])),
            reference,
            nonce,
        },
    )
    .await;
    assert_eq!(notices(&a).answered_begins.load(Ordering::SeqCst), answered);
    assert_eq!(
        a.admitted(),
        admitted,
        "the Owner admitted the removed member"
    );
    b.stop().await;
    a.stop().await;
}

/// **A wrong removal notice changes nothing and costs its sender.** The
/// remover is made to send, in place of the removal, the terminal of a fact
/// that is not one (the member's own Grant): the member refuses it, still a
/// member, and the remover's judgement back-off grows. Then the removal
/// with its signature altered: malformed, still a member, and the member's
/// side refuses the remover's own Begin for a while.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live reconnect gate"]
async fn live_reconnect_a_wrong_removal_notice_changes_nothing_and_costs_the_sender() {
    use crate::daemon::invitations::live::session::notice::{
        FORGE_BAD_SIGNATURE, FORGE_OTHER_FACT,
    };
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    *notices(&a).every.lock().unwrap() = Some(Duration::from_millis(500));
    synced_then_apart(&a, &b).await;
    let dials = b.dials();
    remove(&a, b.profile()).await;
    a.settle(2).await;
    assert_eq!(b.host.live().strikes_held(), 0);

    notices(&a).forge.store(FORGE_OTHER_FACT, Ordering::SeqCst);
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_dials(&b, dials.0, dials.1 + 1).await;
    assert_eq!(notices(&a).sent.load(Ordering::SeqCst), 1);
    assert_eq!(notices(&b).refused.load(Ordering::SeqCst), 1);
    assert_eq!(notices(&b).taken.load(Ordering::SeqCst), 0);
    assert_eq!(role_in(&b, workspace, b.profile()), Some(Role::Editor));
    assert_eq!(
        b.host.live().strikes_held(),
        1,
        "the wrong notice cost its sender nothing"
    );
    // Before the malformed one, the member still challenges the remover.
    let (transport, reply) = review_honest_by_hand(&a, &b, &a, 6).await;
    assert!(matches!(reply, Some(Frame::Ready)), "{}", describe(&reply));
    drop(transport);
    wait_held(&b, 0).await;

    tokio::time::sleep(Duration::from_millis(600)).await;
    notices(&a)
        .forge
        .store(FORGE_BAD_SIGNATURE, Ordering::SeqCst);
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_dials(&b, dials.0, dials.1 + 2).await;
    assert_eq!(notices(&a).sent.load(Ordering::SeqCst), 2);
    assert_eq!(notices(&b).refused.load(Ordering::SeqCst), 2);
    assert_eq!(notices(&b).taken.load(Ordering::SeqCst), 0);
    assert_eq!(role_in(&b, workspace, b.profile()), Some(Role::Editor));
    refused_before_challenge(&a, &b, opening(&a, &a, 7)).await;
    b.stop().await;
    a.stop().await;
}

/// **A removal the remover chose not to tell is told neither while
/// connected nor on reconnect.** With a session up, the Owner removes the
/// Editor having chosen not to tell them (the choice stored on the Owner's
/// device first, as the member change does): the session ends on both sides
/// and nothing is sent, not even the bare notice; the Editor's copy still
/// says Editor. Its next dial is refused at the Begin before any Store turn,
/// as before this change, and it is still not told.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live reconnect gate"]
async fn live_reconnect_a_removal_chosen_not_to_be_told_is_told_neither_live_nor_on_reconnect() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    let sent = a.hooks().notices.load(Ordering::SeqCst);
    a.fixture
        .state
        .store
        .lock()
        .unwrap()
        .set_removal_told(workspace, b.profile(), b.generation(workspace), false)
        .unwrap();
    remove(&a, b.profile()).await;
    wait_held(&a, 0).await;
    wait_held(&b, 0).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        a.hooks().notices.load(Ordering::SeqCst),
        sent,
        "the Owner sent a notice"
    );
    assert_eq!(role_in(&b, workspace, b.profile()), Some(Role::Editor));

    a.settle(2).await;
    let dials = b.dials();
    let early = a.hooks().refused_early.load(Ordering::SeqCst);
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_dials(&b, dials.0, dials.1 + 1).await;
    assert!(a.hooks().refused_early.load(Ordering::SeqCst) > early);
    assert_eq!(notices(&a).answered_begins.load(Ordering::SeqCst), 0);
    assert_eq!(notices(&b).taken.load(Ordering::SeqCst), 0);
    assert_eq!(role_in(&b, workspace, b.profile()), Some(Role::Editor));
    b.stop().await;
    a.stop().await;
}

/// **Under Q49 only the remover tells.** An Admin removes the Editor while
/// the Editor is apart, and the Owner takes the removal from the Admin. The
/// Editor dials the Owner: refused at the Begin as before, not told, still a
/// member in its own copy. It dials the Admin: told.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable three-native-Store Live reconnect gate"]
async fn live_reconnect_only_the_remover_tells_a_member_removed_apart() {
    let (root_a, root_b, root_c) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (a, c) = pair(root_a.path(), root_c.path(), MemberRole::Admin).await;
    let b = LiveNode::create(root_b.path(), 83).await;
    join(&a, &b, MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    // The Admin learns of the Editor from the Owner, and the Owner takes
    // what the Admin holds; then the Editor takes all of it, and is apart.
    c.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    eventually_within(
        Duration::from_secs(30),
        || {
            role_in(&c, workspace, b.profile()) == Some(Role::Editor)
                && ids_of(&c, workspace).is_subset(&ids_of(&a, workspace))
        },
        "the Admin and the Owner did not exchange what they hold",
    )
    .await;
    a.host.live().cancel_all();
    c.host.live().cancel_all();
    wait_held(&a, 0).await;
    wait_held(&c, 0).await;
    synced_then_apart(&a, &b).await;
    let dials = b.dials();
    let body = body_by(
        &c,
        &c.persona,
        workspace,
        Action::Remove {
            target: b.profile(),
            expected: expected_of(&c, workspace, b.profile()),
        },
    );
    c.fixture.state.sign_and_commit_fact(body).await.unwrap();
    c.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    eventually_within(
        Duration::from_secs(30),
        || role_in(&a, workspace, b.profile()).is_none(),
        "the Owner did not take the Admin's removal",
    )
    .await;
    a.settle(2).await;
    c.settle(2).await;

    let early = a.hooks().refused_early.load(Ordering::SeqCst);
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_dials(&b, dials.0, dials.1 + 1).await;
    assert!(a.hooks().refused_early.load(Ordering::SeqCst) > early);
    assert_eq!(notices(&a).answered_begins.load(Ordering::SeqCst), 0);
    assert_eq!(role_in(&b, workspace, b.profile()), Some(Role::Editor));

    b.host
        .start_live(workspace, c.profile(), c.address().await)
        .unwrap();
    wait_dials(&b, dials.0, dials.1 + 2).await;
    eventually_within(
        Duration::from_secs(15),
        || role_in(&b, workspace, b.profile()).is_none(),
        "the Admin did not tell the member it removed",
    )
    .await;
    assert_eq!(notices(&c).accepted.load(Ordering::SeqCst), 1);
    c.stop().await;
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

// ---------------------------------------------------------------------------
// Review of the removal notice: attacks.
// ---------------------------------------------------------------------------

/// **The ordinary case the notice exists for: the Owner did one other
/// membership thing while the member was away.** Here the Owner only changes
/// its own name, then removes the member. The removal is made over every fact
/// the Owner holds, the rename included, which the member never received: the
/// remover withholds the notice (the member's Have lacks a fact of the
/// closure) and the person is never told.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review: removal notice"]
async fn review_rn_a_removal_after_the_owner_renamed_itself_is_told() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    synced_then_apart(&a, &b).await;
    let dials = b.dials();
    rename(
        &a,
        workspace,
        "The Owner, renamed while the member was away",
    )
    .await;
    remove(&a, b.profile()).await;
    a.settle(2).await;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_dials(&b, dials.0, dials.1 + 1).await;
    let told = tokio::time::timeout(Duration::from_secs(15), async {
        while role_in(&b, workspace, b.profile()).is_some() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .is_ok();
    eprintln!(
        "REVIEWRN rename then removal: told {told}; the Owner answered {} Begin(s), withheld {}, sent {}; the member's copy says {:?}",
        notices(&a).answered_begins.load(Ordering::SeqCst),
        notices(&a).withheld.load(Ordering::SeqCst),
        notices(&a).sent.load(Ordering::SeqCst),
        role_in(&b, workspace, b.profile())
    );
    b.stop().await;
    a.stop().await;
    assert!(
        told,
        "a member removed after the Owner renamed itself was never told (the notice was withheld)"
    );
}

/// **The same with a third person invited while the member was away**, the
/// case the coordinator named: the Owner invites someone, then removes the
/// member. The removal's closure holds the newcomer's admission and own
/// facts, which the member never received: withheld, never told.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review: removal notice"]
async fn review_rn_a_removal_after_an_invitation_made_while_apart_is_told() {
    let (root_a, root_b, root_c) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    synced_then_apart(&a, &b).await;
    let dials = b.dials();
    let c = LiveNode::create(root_c.path(), 84).await;
    join(&a, &c, MemberRole::Editor).await;
    remove(&a, b.profile()).await;
    a.settle(2).await;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_dials(&b, dials.0, dials.1 + 1).await;
    let told = tokio::time::timeout(Duration::from_secs(15), async {
        while role_in(&b, workspace, b.profile()).is_some() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .is_ok();
    eprintln!(
        "REVIEWRN invitation then removal: told {told}; the Owner withheld {}, sent {}; the member's copy says {:?}",
        notices(&a).withheld.load(Ordering::SeqCst),
        notices(&a).sent.load(Ordering::SeqCst),
        role_in(&b, workspace, b.profile())
    );
    c.stop().await;
    b.stop().await;
    a.stop().await;
    assert!(
        told,
        "a member removed after a third person was invited was never told (the notice was withheld)"
    );
}

/// **How long one removed member can keep one of the remover's four incoming
/// handshake places.** By hand as the removed member: an honest Begin and
/// Proof, its honest Have, the terminal received, and then no answer. The
/// remover waits for that answer until the handshake's deadline. Measured from
/// the Begin until the remover lets the connection go; then the same for one
/// that stalls right after the final notice, before its Have.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review: removal notice"]
async fn review_rn_a_removed_member_that_never_answers_holds_a_handshake_place() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    synced_then_apart(&a, &b).await;
    remove(&a, b.profile()).await;
    a.settle(2).await;
    let cut = koru_store_core::collaborator_live::GovernanceCut::from_bytes([6; 32]).unwrap();
    // 1. The whole exchange, then no answer to the terminal.
    let started = Instant::now();
    let (mut transport, reply) = removed_by_hand(&a, &b, 31).await;
    assert!(
        matches!(reply, Some(Frame::Unavailable { transfer: None, .. })),
        "{}",
        describe(&reply)
    );
    send(
        &transport,
        Frame::GovernanceHave {
            cut,
            facts: ids_of(&b, workspace).into_iter().collect(),
        },
    )
    .await;
    let mut frames = 0;
    while next(&mut transport, Duration::from_secs(40))
        .await
        .is_some()
    {
        frames += 1;
    }
    let held_silent_end = started.elapsed();
    drop(transport);
    // 2. Stalled before its Have (after the final notice).
    *notices(&a).every.lock().unwrap() = Some(Duration::from_millis(100));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = Instant::now();
    let (mut transport, _) = removed_by_hand(&a, &b, 32).await;
    while next(&mut transport, Duration::from_secs(40))
        .await
        .is_some()
    {}
    let held_before_have = started.elapsed();
    drop(transport);
    eprintln!(
        "REVIEWRN place: a removed member that never answers its terminal ({frames} frames) held the remover's incoming place {held_silent_end:?}; one that stalls before its Have held it {held_before_have:?}; terminals sent {}",
        notices(&a).sent.load(Ordering::SeqCst)
    );
    b.stop().await;
    a.stop().await;
    // Each of the removed side's answers is waited for a few seconds only.
    assert!(
        held_silent_end < Duration::from_secs(8),
        "a removed member that never answers its terminal held the place {held_silent_end:?}"
    );
    assert!(
        held_before_have < Duration::from_secs(8),
        "a removed member that stalls held the place {held_before_have:?}"
    );
}

/// **Answers take one of the remover's incoming handshake places at a
/// time.** Two members are removed. While the first stalls in its answer
/// (it never answers the removal), the second's honest Begin is refused
/// before any Store turn; once the first is let go, the second is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable three-native-Store Live reconnect gate"]
async fn live_reconnect_removal_answers_take_one_handshake_place_at_a_time() {
    let (root_a, root_b, root_c) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let c = LiveNode::create(root_c.path(), 85).await;
    join(&a, &c, MemberRole::Editor).await;
    remove(&a, b.profile()).await;
    remove(&a, c.profile()).await;
    a.settle(2).await;

    let (mut stalled, reply) = removed_by_hand(&a, &b, 41).await;
    assert!(
        matches!(reply, Some(Frame::Unavailable { transfer: None, .. })),
        "{}",
        describe(&reply)
    );
    let early = a.hooks().refused_early.load(Ordering::SeqCst);
    refused_before_challenge(&c, &a, opening(&a, &c, 42)).await;
    assert!(a.hooks().refused_early.load(Ordering::SeqCst) > early);
    assert_eq!(notices(&a).answered_begins.load(Ordering::SeqCst), 1);
    // The first is let go after its short wait.
    while next(&mut stalled, Duration::from_secs(10)).await.is_some() {}
    drop(stalled);
    let (transport, reply) = removed_by_hand(&a, &c, 43).await;
    assert!(
        matches!(reply, Some(Frame::Unavailable { transfer: None, .. })),
        "the second removed member was not answered once the first was let go: {}",
        describe(&reply)
    );
    drop(transport);
    assert_eq!(notices(&a).answered_begins.load(Ordering::SeqCst), 2);
    c.stop().await;
    b.stop().await;
    a.stop().await;
}

/// **The same refusal on a session, not only on reconnect.** The Owner and
/// the Editor are connected; a third person joins through the Owner (naming
/// themselves as every Join does); the Editor learns the admission from the
/// Owner but never the newcomer's own name fact (only its author sends it).
/// The Owner then removes the Editor while connected: the terminal carries the
/// removal's whole closure, the newcomer's name fact included.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review: removal notice"]
async fn review_rn_an_online_removal_after_a_newcomer_joined_reaches_the_member() {
    let (root_a, root_b, root_c) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    let c = LiveNode::create(root_c.path(), 86).await;
    join(&a, &c, MemberRole::Editor).await;
    eventually_within(
        Duration::from_secs(30),
        || role_in(&b, workspace, c.profile()) == Some(Role::Editor),
        "the Editor never learned of the newcomer from the Owner",
    )
    .await;
    let lacking = ids_of(&a, workspace)
        .difference(&ids_of(&b, workspace))
        .count();
    remove(&a, b.profile()).await;
    let told = tokio::time::timeout(Duration::from_secs(25), async {
        while role_in(&b, workspace, b.profile()).is_some() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .is_ok();
    eprintln!(
        "REVIEWRN online: the Editor lacked {lacking} of the Owner's facts at the removal; told {told}; terminals the Owner saw accepted {}; the Editor's copy says {:?}",
        a.hooks().terminals_accepted.load(Ordering::SeqCst),
        role_in(&b, workspace, b.profile())
    );
    c.stop().await;
    b.stop().await;
    a.stop().await;
    assert!(
        told,
        "an online removal after a newcomer joined never reached the member ({lacking} facts lacking)"
    );
}

/// **A Leave carries its history too, the other way round.** The Editor
/// learns a third member's own new name from that member directly; the Owner
/// never does. The Editor then leaves while connected to the Owner: its
/// Leave depends on that name fact, which only its author could have sent
/// the Owner before. The Owner takes the Leave with the name as history.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable three-native-Store Live governance gate"]
async fn live_a_leave_carries_a_third_members_name_as_history() {
    let (root_a, root_b, root_c) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    let c = LiveNode::create(root_c.path(), 87).await;
    join(&a, &c, MemberRole::Editor).await;
    eventually_within(
        Duration::from_secs(30),
        || role_in(&b, workspace, c.profile()) == Some(Role::Editor),
        "the Editor never learned of the newcomer",
    )
    .await;
    a.host.live().cancel_all();
    b.host.live().cancel_all();
    wait_held(&a, 0).await;
    wait_held(&b, 0).await;
    // The newcomer's new name reaches the Editor, never the Owner.
    b.host
        .start_live(workspace, c.profile(), c.address().await)
        .unwrap();
    wait_held(&c, 1).await;
    let renamed = rename(&c, workspace, "The newcomer, renamed").await;
    eventually_within(
        Duration::from_secs(30),
        || ids_of(&b, workspace).contains(&renamed),
        "the Editor never took the newcomer's name",
    )
    .await;
    b.host.live().cancel_all();
    c.host.live().cancel_all();
    wait_held(&b, 0).await;
    wait_held(&c, 0).await;
    assert!(!ids_of(&a, workspace).contains(&renamed));
    // The Editor leaves while connected to the Owner.
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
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
        Duration::from_secs(20),
        || ids_of(&a, workspace).contains(&leave),
        "the Leave over a third member's name never reached the Owner",
    )
    .await;
    assert_eq!(role_in(&a, workspace, b.profile()), None);
    assert!(ids_of(&a, workspace).contains(&renamed));
    c.stop().await;
    b.stop().await;
    a.stop().await;
}
