// SPDX-License-Identifier: MPL-2.0

//! **Two people typing lines into one page, caret by caret** — the second
//! real run's fault, without a window: carets placed in the title showed,
//! and once each person pressed Enter and typed a line neither window drew
//! the other's caret again.
//!
//! Each side is the real path of one window: its own replica and Store
//! session (`koru_workspace::testing::presence_store`, which also plays the
//! Store's relay and acknowledgement), the real editor typing through
//! `BuiltInDocument::key`, the real frame (`View::draw`, where received
//! carets are decoded and painted), and the window controller's real
//! capture, called as the container calls it after the frame. Only the
//! wire between the two controllers is stood in for: what one queued is
//! handed to the other as a received snapshot.
use super::tests::{context, scope};
use super::*;
use koru_core::{Parent, WorkspaceId, node::Node};
use koru_draw::ImageCache;
use koru_workspace::testing::{
    PresenceStore, presence_member, presence_queued, presence_ready_room, presence_snapshot,
    presence_store,
};
use koru_workspace_host::View;
use vello::{Scene, kurbo::Affine};

/// One person's window on the shared page.
struct Member {
    workspace: Workspace,
    store: PresenceStore,
    view: BuiltInDocument,
    window: WindowPresence,
    scope: PresenceScope,
    own: Arc<SourceMeta>,
    /// The other member's key in this window's room, and what this window
    /// last received from them: replaced only when they said something new,
    /// as the worker's snapshots keep an unchanged peer's allocation.
    peer: (u128, u128, Arc<SourceMeta>),
    received: Arc<Presence>,
}

fn member(
    doc: WorkspaceDoc,
    root: NodeId,
    scope: PresenceScope,
    (profile, window): (u128, u128),
    name: &str,
    peer: (u128, u128, Arc<SourceMeta>),
) -> Member {
    let mut workspace = Workspace::holding_for_tests(doc, DocumentId::from_uuid(scope.document));
    let store = presence_store(&mut workspace, DocumentId::from_uuid(scope.document));
    let mut view = BuiltInDocument::open(&workspace.ws, root);
    Editing::set_viewport(&mut view, 900.0, 560.0);
    view.reflow();
    let own = presence_member(scope, profile, window, Some((name, None)));
    let mut owner = WindowPresence::new(WorkspaceId::new().as_uuid(), Arc::new(|| {}));
    presence_ready_room(&mut owner, scope, own.clone());
    owner.focus(
        0,
        Some(root),
        Some(scope),
        Some(workspace.ws.peer_id()),
        ViewDisposition::AcceptedDocument,
    );
    Member {
        workspace,
        store,
        view,
        window: owner,
        scope,
        own,
        peer,
        received: Arc::new(Presence::online()),
    }
}

/// Ana's page, titled and nothing else, and Ben's copy of it.
fn pair() -> (Member, Member) {
    let scope = scope();
    let mut doc = WorkspaceDoc::create(WorkspaceId::from_uuid(scope.workspace), "t").unwrap();
    doc.stamp_document_id(DocumentId::from_uuid(scope.document))
        .unwrap();
    let root = doc
        .insert(Parent::Root, Node::document("Decisions").unwrap())
        .unwrap();
    let copy = WorkspaceDoc::from_snapshot(&doc.export_snapshot().unwrap()).unwrap();
    assert_ne!(copy.peer_id(), doc.peer_id(), "two replicas");
    let ana_meta = presence_member(scope, 1, 100, Some(("Ana", None)));
    let ben_meta = presence_member(scope, 2, 200, Some(("Ben", None)));
    let ana = member(doc, root, scope, (1, 100), "Ana", (20, 21, ben_meta));
    let ben = member(copy, root, scope, (2, 200), "Ben", (10, 11, ana_meta));
    (ana, ben)
}

/// One frame of `m`'s window, as the container runs it: the leaf is handed
/// its received context and drawn, then the focused view's location is
/// captured from what the frame left.
fn frame(m: &mut Member) {
    let (owner, subscription, meta) = m.peer.clone();
    let snapshot = presence_snapshot(
        m.scope,
        vec![(owner, subscription, meta, m.received.clone())],
    );
    m.view.set_presence_context(
        Some(context(&m.window, m.scope, m.own.clone(), snapshot)),
        true,
    );
    View::draw(
        &mut m.view,
        &mut Scene::new(),
        &m.workspace,
        &ImageCache::new(),
        Affine::IDENTITY,
        true,
        (0.0, 0.0),
    );
    let body = &m.view.editor.body;
    let version = body.synced_version.clone().expect("a prepared body");
    m.window.capture(
        0,
        &m.workspace,
        &m.workspace.ws,
        ViewDisposition::AcceptedDocument,
        local_selection(body),
        &version,
        view_anchor(body, &m.view.editor.view).map(ViewPlace::Page),
    );
}

/// What `from` has queued for the room reaches `to`, when it is new; a
/// withdrawn location reads as online with no selection.
fn relay_presence(from: &Member, to: &mut Member) {
    let said = presence_queued(&from.window, from.scope).unwrap_or_else(Presence::online);
    if *to.received != said {
        to.received = Arc::new(said);
    }
}

/// Everything `from` wrote that `to` lacks is relayed by the Store, and
/// `to`'s window adopts it as the shell does after a remote change.
fn relay_text(from: &Member, to: &mut Member) {
    let updates = from
        .workspace
        .ws
        .export_updates_since(&to.workspace.ws.version())
        .unwrap();
    if to.store.delivers(&mut to.workspace, vec![updates]) {
        View::adopt(&mut to.view, &to.workspace.ws);
    }
}

/// Both windows draw, say where they are, and draw what the other said.
fn settle(a: &mut Member, b: &mut Member) {
    frame(a);
    frame(b);
    relay_presence(a, b);
    relay_presence(b, a);
    frame(a);
    frame(b);
}

fn press(m: &mut Member, key: NamedKey) {
    m.view.key(
        &mut m.workspace.ws,
        &Key::Named(key),
        None,
        ModifiersState::empty(),
    );
}

fn type_line(m: &mut Member, text: &str) {
    for c in text.chars() {
        let s = c.to_string();
        m.view.key(
            &mut m.workspace.ws,
            &Key::Character(s.as_str().into()),
            Some(&s),
            ModifiersState::empty(),
        );
    }
}

/// The caret to the end of the page's last line, as a click there puts it.
fn caret_to_end(m: &mut Member) {
    m.view.editor.view.active = true;
    let last = m.view.editor.body.rows.len() - 1;
    m.view.body_mut().focus = last;
    let end = m.view.editor.body.rows[last].text.len();
    m.view.place_selection_pair((end, end));
    m.view.reflow();
}

/// Where `m`'s own caret is: the row and byte its editor holds.
fn own_caret(m: &Member) -> (NodeId, usize) {
    match local_selection(&m.view.editor.body) {
        LocalSelection::Text { focus, .. } => focus,
        other => panic!("a text caret expected, not {other:?}"),
    }
}

/// Where `m`'s window places the other member's caret: the row its frame
/// painted the caret in, and the byte the received position resolves to in
/// `m`'s own body. `None` when it painted no caret.
fn sees_peer(m: &Member) -> Option<(NodeId, usize)> {
    let key = presence_snapshot(
        m.scope,
        vec![(m.peer.0, m.peer.1, m.peer.2.clone(), m.received.clone())],
    )
    .peers()[0]
        .key()
        .bytes();
    let caret = m.view.presence.layer.geometry(key)?.caret?;
    let body = &m.view.editor.body;
    let scroll = m.view.editor.view.scroll;
    let row = body
        .rows
        .iter()
        // The caret's middle: its rect is the line box, a little taller
        // than the row on either side.
        .find(|row| {
            let middle = caret.y + caret.h / 2.0;
            middle >= row.y - scroll && middle < row.y - scroll + row.height
        })
        .unwrap_or_else(|| {
            let rows: Vec<_> = body.rows.iter().map(|row| (row.y, row.height)).collect();
            panic!("the caret {caret:?} is in no row of {rows:?}")
        });
    let PresenceV1::Text { focus, .. } = &m.received.selection else {
        panic!("a caret was painted from a payload with no text position");
    };
    let doc = &m.workspace.ws;
    let position = doc
        .resolve_decoded_text_position(NodeId::from_uuid(focus.node), focus.decode_cursor())
        .expect("the painted position resolves");
    let scope = koru_editor::presence::DocumentScope {
        workspace: WorkspaceId::from_uuid(m.scope.workspace),
        document: DocumentId::from_uuid(m.scope.document),
    };
    let projection = koru_editor::presence::BodyIndex::new(scope, body)
        .resolve(
            scope,
            doc,
            body,
            &RemoteSelection::Text(StableTextRange {
                anchor: position.clone(),
                focus: position,
            }),
        )
        .expect("the painted position is placed in this body");
    let koru_editor::presence::ResolvedSelection::Text { focus, .. } = projection.selection()
    else {
        unreachable!()
    };
    assert_eq!(
        focus.node, row.id,
        "the caret is painted in the row it names"
    );
    Some((focus.node, focus.byte))
}

#[track_caller]
fn assert_sees(viewer: &Member, typist: &Member, when: &str) {
    assert_eq!(
        sees_peer(viewer),
        Some(own_caret(typist)),
        "{when}: the caret is drawn where its owner's caret is"
    );
}

#[test]
fn each_caret_stays_where_its_owner_is_while_both_type_lines_into_the_body() {
    let (mut ana, mut ben) = pair();

    // Both carets at the end of the title, right after a first opening.
    caret_to_end(&mut ana);
    caret_to_end(&mut ben);
    settle(&mut ana, &mut ben);
    assert_sees(&ana, &ben, "both in the title");
    assert_sees(&ben, &ana, "both in the title");

    // Ana presses Enter and types a line. The Store has neither relayed nor
    // acknowledged it yet: her window still draws Ben in the title, and
    // never says a position her accepted copy lacks. Nor does it withdraw
    // the caret it said: Ben still draws hers where she last said it was,
    // at the end of the title, rather than losing it at every keystroke.
    let said = own_caret(&ana);
    press(&mut ana, NamedKey::Enter);
    type_line(&mut ana, "Ana body line 40146");
    frame(&mut ana);
    assert_sees(&ana, &ben, "Ana's line not yet acknowledged");
    relay_presence(&ana, &mut ben);
    frame(&mut ben);
    assert_eq!(
        sees_peer(&ben),
        Some(said),
        "a caret in text Ben does not have yet is not said; the one before it stays"
    );

    // The Store relays her line to Ben and acknowledges it to her. The
    // acknowledgement moves no row: her window is told it owes a frame, and
    // that frame says where her caret is.
    relay_text(&ana, &mut ben);
    assert!(!ana.window.capture_owed(&ana.workspace), "nothing new yet");
    ana.store.acknowledges_all(&mut ana.workspace);
    assert!(
        ana.window.capture_owed(&ana.workspace),
        "the acknowledgement makes her refused caret sayable"
    );
    frame(&mut ana);
    assert!(
        !ana.window.capture_owed(&ana.workspace),
        "said; owed no more"
    );
    assert!(
        matches!(
            presence_queued(&ana.window, ana.scope).map(|said| said.selection),
            Some(PresenceV1::Text { .. })
        ),
        "her caret is queued for the room"
    );
    settle(&mut ana, &mut ben);
    assert_sees(&ben, &ana, "Ana's line acknowledged");
    assert_sees(&ana, &ben, "Ana's line acknowledged");

    // Ben puts his caret at the end of the page, presses Enter and types.
    caret_to_end(&mut ben);
    press(&mut ben, NamedKey::Enter);
    type_line(&mut ben, "Ben body line 50840");
    frame(&mut ben);
    assert_sees(&ben, &ana, "Ben's line not yet acknowledged");
    relay_text(&ben, &mut ana);
    ben.store.acknowledges_all(&mut ben.workspace);
    assert!(ben.window.capture_owed(&ben.workspace));
    settle(&mut ana, &mut ben);
    assert!(!ben.window.capture_owed(&ben.workspace));
    assert_sees(&ana, &ben, "Ben's line acknowledged");
    assert_sees(&ben, &ana, "Ben's line acknowledged");

    // Seconds later, nothing typed: still there.
    settle(&mut ana, &mut ben);
    assert_sees(&ana, &ben, "idle");
    assert_sees(&ben, &ana, "idle");

    // Ben moves three characters left; Ana clicks into the title.
    for _ in 0..3 {
        press(&mut ben, NamedKey::ArrowLeft);
    }
    ana.view.body_mut().focus = 0;
    ana.view.place_selection_pair((3, 3));
    ana.view.reflow();
    settle(&mut ana, &mut ben);
    assert_sees(&ana, &ben, "Ben moved left");
    assert_sees(&ben, &ana, "Ana in the title");
}
