// SPDX-License-Identifier: MPL-2.0

//! **A keystroke never withdraws the caret already said.** While the
//! person's own typing is not yet acknowledged, the caret it moved to is
//! refused (the accepted copy does not hold it). The caret said before it
//! is still a position the accepted copy holds, so it stands until the new
//! one may be said: the others see it stay, then move, never vanish.
use super::*;
use crate::testing::{presence_member, presence_store};
use koru_core::{Parent, WorkspaceId, node::Node};

/// The latest packet queued for a room, as it would leave now; `None`
/// once a Clear withdrew it.
fn queued(owner: &WindowPresence, room: PresenceScope) -> Option<Presence> {
    owner.deferred.get(&room)?.latest()?.outgoing()
}

/// A text caret's focus node, as the payload says it.
fn caret_node(said: Option<Presence>) -> Option<PresenceId> {
    match said?.selection {
        PresenceV1::Text { focus, .. } => Some(focus.node),
        _ => None,
    }
}

fn caret(node: NodeId, byte: usize) -> LocalSelection {
    LocalSelection::Text {
        anchor: (node, byte),
        focus: (node, byte),
    }
}

/// Undo the fix (withdraw on a refused capture again) and the first
/// keystroke queues a Clear: the privacy moves and nothing is said until
/// the acknowledgement, which is the caret, its name and the pointer
/// blinking out on the other members' screens at every keystroke.
#[test]
fn a_keystroke_not_yet_acknowledged_keeps_the_caret_already_said() {
    let workspace_id = WorkspaceId::new();
    let document = DocumentId::new();
    let mut doc = WorkspaceDoc::create(workspace_id, "t").unwrap();
    doc.stamp_document_id(document).unwrap();
    let title = doc
        .insert(Parent::Root, Node::document("Decisions").unwrap())
        .unwrap();
    let mut workspace = Workspace::holding_for_tests(doc, document);
    let store = presence_store(&mut workspace, document);
    let room = PresenceScope {
        workspace: workspace_id.as_uuid(),
        document: document.as_uuid(),
    };
    let mut owner = WindowPresence::new(PresenceId::from_u128(500), Arc::new(|| {}));
    owner.install_ready_fixture_room(room, presence_member(room, 1, 500, Some(("Ana", None))));
    owner.focus(
        0,
        Some(title),
        Some(room),
        Some(workspace.ws.peer_id()),
        ViewDisposition::AcceptedDocument,
    );
    let capture = |owner: &mut WindowPresence, workspace: &Workspace, byte| {
        owner.capture(
            0,
            workspace,
            &workspace.ws,
            ViewDisposition::AcceptedDocument,
            caret(title, byte),
            &workspace.ws.version().encode(),
            None,
        );
    };

    // The caret at the end of the title, as the accepted copy holds it.
    capture(&mut owner, &workspace, 9);
    let said = queued(&owner, room).expect("the caret is said");
    assert_eq!(caret_node(Some(said.clone())), Some(title.as_uuid()));
    let privacy = owner.privacy.load(Ordering::Acquire);

    // A keystroke: the caret moves into text the Store has not acknowledged.
    workspace.ws.insert_text(title, 9, " made").unwrap();
    capture(&mut owner, &workspace, 14);
    assert!(owner.refused.is_some(), "the new caret is not sayable yet");
    assert_eq!(
        owner.privacy.load(Ordering::Acquire),
        privacy,
        "no Clear: the keystroke is no boundary"
    );
    assert_eq!(
        queued(&owner, room),
        Some(said.clone()),
        "the caret already said stands"
    );
    // Every frame until the acknowledgement says nothing new either.
    capture(&mut owner, &workspace, 14);
    assert_eq!(queued(&owner, room), Some(said.clone()));

    // Acknowledged: the new caret is said in the same privacy, so the
    // others see it move rather than vanish and come back.
    store.acknowledges_all(&mut workspace);
    assert!(owner.capture_owed(&workspace));
    capture(&mut owner, &workspace, 14);
    assert!(!owner.capture_owed(&workspace), "said; owed no more");
    assert_eq!(owner.privacy.load(Ordering::Acquire), privacy);
    let moved = queued(&owner, room).expect("the moved caret is said");
    assert_eq!(caret_node(Some(moved.clone())), Some(title.as_uuid()));
    assert_ne!(moved, said, "the caret moved to where it is now");

    // What still withdraws it: its position no longer vouched for. Another
    // keystroke is refused and the caret stands; then the document's
    // session goes, which retires the lease it was said under, and the
    // next frame clears it.
    workspace.ws.insert_text(title, 14, "!").unwrap();
    capture(&mut owner, &workspace, 15);
    assert_eq!(queued(&owner, room), Some(moved), "refused; it stands");
    workspace.doc_sessions.remove(&document);
    capture(&mut owner, &workspace, 15);
    assert!(
        owner.privacy.load(Ordering::Acquire) > privacy,
        "a position nobody vouches for is withdrawn"
    );
    assert_eq!(queued(&owner, room), None);
}
