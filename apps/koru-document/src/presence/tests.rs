// SPDX-License-Identifier: MPL-2.0

//! A document fed received peers directly, drawn through its real frame.
//!
//! The snapshots come from `koru_workspace::testing`, which builds them from
//! named values; no controller worker, Store or transport is involved, so
//! these tests prove the host's drawing and caching, not admission.
use super::*;
use koru_core::{Parent, WorkspaceId, node::Node};
use koru_draw::ImageCache;
use koru_workspace::testing::{presence_member, presence_snapshot, presence_text};
use koru_workspace_host::View;
use vello::{Scene, kurbo::Affine};

/// A window controller that never starts a worker: nothing calls `reconcile`
/// on it. Its witness is current until it is retired or dropped.
pub(super) fn window() -> WindowPresence {
    WindowPresence::new(WorkspaceId::new().as_uuid(), Arc::new(|| {}))
}

pub(super) fn context(
    owner: &WindowPresence,
    scope: PresenceScope,
    own: Arc<SourceMeta>,
    snapshot: Arc<DocumentSnapshot>,
) -> Context {
    Context {
        witness: owner.witness(),
        scope,
        snapshot,
        own,
        window_pointers: false,
        styles: None,
    }
}

pub(super) fn scope() -> PresenceScope {
    PresenceScope {
        workspace: WorkspaceId::new().as_uuid(),
        document: DocumentId::new().as_uuid(),
    }
}

/// A shared document tab: its workspace and document ids are the scope's, and
/// the workspace resolves it through `Workspace::document`.
fn shared() -> (Workspace, BuiltInDocument, PresenceScope, [NodeId; 2]) {
    let scope = scope();
    let document = DocumentId::from_uuid(scope.document);
    let mut ws = WorkspaceDoc::create(WorkspaceId::from_uuid(scope.workspace), "t").unwrap();
    ws.stamp_document_id(document).unwrap();
    let root = ws
        .insert(Parent::Root, Node::document("spec.md").unwrap())
        .unwrap();
    let rows = ["first shared row of words", "second row"].map(|text| {
        ws.insert(Parent::Node(root), Node::paragraph(text).unwrap())
            .unwrap()
    });
    let mut view = BuiltInDocument::open(&ws, root);
    Editing::set_viewport(&mut view, 900.0, 560.0);
    view.reflow();
    (
        Workspace::holding_for_tests(ws, document),
        view,
        scope,
        rows,
    )
}

fn draw(view: &mut BuiltInDocument, workspace: &Workspace, caret_on: bool) {
    View::draw(
        view,
        &mut Scene::new(),
        workspace,
        &ImageCache::new(),
        Affine::IDENTITY,
        caret_on,
        (0.0, 0.0),
    );
}

fn key(snapshot: &DocumentSnapshot, index: usize) -> [u8; 32] {
    snapshot.peers()[index].key().bytes()
}

fn geometry(view: &BuiltInDocument, key: [u8; 32]) -> Option<koru_editor::presence::Geometry> {
    view.presence.layer.geometry(key).cloned()
}

#[test]
fn a_received_caret_draws_in_the_real_document_frame_without_reflowing() {
    let (workspace, mut view, scope, [a, _]) = shared();
    let owner = window();
    let me = presence_member(scope, 1, 10, Some(("Me", Some("green"))));
    let ada = presence_member(scope, 2, 20, Some(("Ada Lovelace", Some("blue"))));
    let ada_at = presence_text(&workspace.ws, (a, 5), (a, 5));
    let snapshot = presence_snapshot(scope, vec![(1, 1, ada, ada_at)]);
    let ada_key = key(&snapshot, 0);

    view.set_presence_context(
        Some(context(&owner, scope, me.clone(), snapshot.clone())),
        true,
    );
    draw(&mut view, &workspace, true);
    let settled = view.editor.view.reflows;
    for caret_on in [false, true, false, true] {
        // The container hands every shown leaf its context on every frame.
        view.set_presence_context(
            Some(context(&owner, scope, me.clone(), snapshot.clone())),
            true,
        );
        draw(&mut view, &workspace, caret_on);
    }
    assert_eq!(
        view.editor.view.reflows, settled,
        "a caret blink with a remote caret on screen must not reflow"
    );
    let caret = geometry(&view, ada_key).and_then(|geometry| geometry.caret);
    assert!(
        caret.is_some(),
        "the remote caret was projected and painted"
    );
    assert_eq!(view.presence.decoded, 1, "one payload, decoded once");
}

#[test]
fn only_a_changed_peer_payload_is_decoded_again() {
    let (workspace, mut view, scope, [a, b]) = shared();
    let owner = window();
    let me = presence_member(scope, 1, 10, Some(("Me", None)));
    let ada = presence_member(scope, 2, 20, Some(("Ada Lovelace", Some("blue"))));
    let ada_at = presence_text(&workspace.ws, (a, 5), (a, 5));
    let first = presence_snapshot(scope, vec![(1, 1, ada.clone(), ada_at.clone())]);
    view.set_presence_context(Some(context(&owner, scope, me.clone(), first)), true);
    draw(&mut view, &workspace, true);
    let settled = view.editor.view.reflows;
    assert_eq!(view.presence.decoded, 1);

    // A new snapshot that shares Ada's payload allocation and adds Grace.
    let grace = presence_member(scope, 3, 30, Some(("Grace Hopper", None)));
    let grace_at = presence_text(&workspace.ws, (b, 0), (b, 6));
    let second = presence_snapshot(
        scope,
        vec![
            (1, 1, ada.clone(), ada_at.clone()),
            (2, 2, grace.clone(), grace_at.clone()),
        ],
    );
    let ada_key = key(&second, 0);
    let grace_key = key(&second, 1);
    view.set_presence_context(Some(context(&owner, scope, me.clone(), second)), true);
    draw(&mut view, &workspace, true);
    assert_eq!(view.presence.decoded, 2, "only Grace's payload is new");
    assert!(
        geometry(&view, grace_key).is_some_and(|geometry| !geometry.selection.is_empty()),
        "Grace's selection is drawn"
    );

    // Ada moves: her payload is a new allocation, Grace's is not.
    let moved = presence_text(&workspace.ws, (a, 12), (a, 12));
    let before = geometry(&view, ada_key)
        .and_then(|geometry| geometry.caret)
        .unwrap();
    let third = presence_snapshot(scope, vec![(1, 1, ada, moved), (2, 2, grace, grace_at)]);
    view.set_presence_context(Some(context(&owner, scope, me, third)), true);
    draw(&mut view, &workspace, true);
    assert_eq!(view.presence.decoded, 3, "only Ada's payload changed");
    let after = geometry(&view, ada_key)
        .and_then(|geometry| geometry.caret)
        .unwrap();
    assert!(after.x > before.x, "Ada's caret moved right");
    assert_eq!(
        view.editor.view.reflows, settled,
        "remote motion never reflows"
    );
}

#[test]
fn a_retired_window_or_a_foreign_scope_leaves_no_caret_behind() {
    let (workspace, mut view, scope, [a, _]) = shared();
    let owner = window();
    let me = presence_member(scope, 1, 10, None);
    let ada = presence_member(scope, 2, 20, Some(("Ada Lovelace", None)));
    let ada_at = presence_text(&workspace.ws, (a, 2), (a, 2));
    let snapshot = presence_snapshot(scope, vec![(1, 1, ada.clone(), ada_at.clone())]);
    let ada_key = key(&snapshot, 0);
    view.set_presence_context(Some(context(&owner, scope, me.clone(), snapshot)), true);
    draw(&mut view, &workspace, true);
    assert!(geometry(&view, ada_key).is_some());

    // The controller is retired (a socket replacement or the window closing):
    // the tab's context is stale and the next frame keeps nothing.
    let mut owner = owner;
    owner.retire();
    draw(&mut view, &workspace, true);
    assert_eq!(geometry(&view, ada_key), None);
    assert_eq!(view.presence.document(), None);

    // A context for a document this workspace does not hold never paints.
    let fresh = window();
    let other = self::scope();
    let foreign = presence_snapshot(
        other,
        vec![(1, 1, presence_member(other, 2, 20, None), ada_at)],
    );
    view.set_presence_context(
        Some(context(
            &fresh,
            other,
            presence_member(other, 1, 10, None),
            foreign,
        )),
        true,
    );
    draw(&mut view, &workspace, true);
    assert_eq!(geometry(&view, ada_key), None);
}

#[test]
fn the_standalone_caption_reserves_a_bounded_slot_before_its_controls() {
    let viewport_w = 900.0;
    assert_eq!(caption::presence_slot(viewport_w, false, false), None);
    let slot = caption::presence_slot(viewport_w, false, true).expect("a slot");
    let controls = caption::window_menu_button(viewport_w).expect("controls");
    assert!(
        slot.x + slot.w <= controls.x,
        "the strip ends before the window controls"
    );
    let widest = header_slot(Rect::new(0.0, 0.0, 10_000.0, slot.h), true, 0.0).unwrap();
    assert!(slot.w <= widest.w, "the strip's width is bounded");
    // Offline, the strip yields to the offline chip as well.
    let offline = caption::presence_slot(viewport_w, true, true).expect("a slot");
    assert!(offline.x + offline.w <= slot.x + slot.w);
    // A window too narrow for one tile beside its title has no strip at all.
    assert_eq!(caption::presence_slot(120.0, false, true), None);
}

#[test]
fn the_window_chrome_carries_the_slot_only_while_the_document_is_shared() {
    let (workspace, view, scope, _) = shared();
    let mut view = view.owns_the_window(&workspace.ws);
    assert_eq!(
        view.presence.standalone,
        Some(DocumentId::from_uuid(scope.document)),
        "a standalone window remembers its own document"
    );
    assert_eq!(view.window_chrome().and_then(|c| c.presence_slot), None);
    view.presence.header = true;
    let slot = view.window_chrome().and_then(|c| c.presence_slot);
    assert_eq!(
        slot,
        caption::presence_slot(view.editor.view.viewport.0, false, true)
    );
    assert!(slot.is_some());
}

// ------------------------------------------- moving rows, caps and departures

fn row_y(view: &BuiltInDocument, node: NodeId) -> f32 {
    view.editor
        .body
        .rows
        .iter()
        .find(|row| row.id == node)
        .expect("the row")
        .y
}

fn caret_of(view: &BuiltInDocument, key: [u8; 32]) -> Option<Rect> {
    geometry(view, key).and_then(|geometry| geometry.caret)
}

/// Rows can move while the body's preparation stamp comes back identical: an
/// image still loading opens room above them. The layer keys its geometry on
/// the rows' positions, so a remote caret below the room moves with its row.
#[test]
fn a_remote_caret_moves_with_its_row_when_an_image_placeholder_opens_above_it() {
    let (workspace, mut view, scope, [a, b]) = shared();
    let owner = window();
    let me = presence_member(scope, 1, 10, Some(("Me", None)));
    let ada = presence_member(scope, 2, 20, Some(("Ada Lovelace", Some("blue"))));
    let snapshot = presence_snapshot(
        scope,
        vec![(1, 1, ada, presence_text(&workspace.ws, (b, 3), (b, 3)))],
    );
    let ada_key = key(&snapshot, 0);
    let feed = |view: &mut BuiltInDocument| {
        view.set_presence_context(
            Some(context(&owner, scope, me.clone(), snapshot.clone())),
            true,
        )
    };
    feed(&mut view);
    draw(&mut view, &workspace, true);
    let row_before = row_y(&view, b);
    let caret_before = caret_of(&view, ada_key).expect("projected");

    Editing::begin_image_placeholder(
        &mut view,
        &workspace.ws,
        7,
        koru_editor::pending_image::Place::After(a),
        std::time::Instant::now(),
    );
    feed(&mut view);
    draw(&mut view, &workspace, true);
    let moved = row_y(&view, b) - row_before;
    assert!(moved > 40.0, "the placeholder opened room above b: {moved}");
    let caret_after = caret_of(&view, ada_key).expect("still projected");
    assert!(
        ((caret_after.y - caret_before.y) - moved).abs() < 0.001,
        "the remote caret stayed {} px above its row",
        moved - (caret_after.y - caret_before.y)
    );
}

/// Above the session cap the renderer clears itself, and the host's decode
/// cache goes with it: when the count falls back, a peer whose payload
/// allocation never changed is decoded and drawn again.
#[test]
fn a_peers_caret_comes_back_once_a_snapshot_is_under_the_cap_again() {
    let (workspace, mut view, scope, [a, _]) = shared();
    let owner = window();
    let me = presence_member(scope, 1, 10, None);
    let ada = presence_member(scope, 2, 20, Some(("Ada Lovelace", None)));
    let ada_at = presence_text(&workspace.ws, (a, 2), (a, 2));
    let small = presence_snapshot(scope, vec![(1, 1, ada.clone(), ada_at.clone())]);
    let ada_key = key(&small, 0);
    view.set_presence_context(Some(context(&owner, scope, me.clone(), small)), true);
    draw(&mut view, &workspace, true);
    assert!(caret_of(&view, ada_key).is_some());

    let cap = koru_workspace::presence::MAX_SESSIONS_PER_DOCUMENT as u128;
    let crowd = std::iter::once((1, 1, ada.clone(), ada_at.clone()))
        .chain((2..=cap + 1).map(|i| {
            (
                i,
                i,
                presence_member(scope, 100 + i, 1000 + i, None),
                Arc::new(PresenceV1::OnlineOnly.into()),
            )
        }))
        .collect();
    view.set_presence_context(
        Some(context(
            &owner,
            scope,
            me.clone(),
            presence_snapshot(scope, crowd),
        )),
        true,
    );
    draw(&mut view, &workspace, true);
    assert_eq!(geometry(&view, ada_key), None, "cleared above the cap");

    // Back under the cap, with Ada's payload the same allocation, the way the
    // worker shares an unchanged peer between snapshots.
    let back = presence_snapshot(scope, vec![(1, 1, ada, ada_at)]);
    view.set_presence_context(Some(context(&owner, scope, me, back)), true);
    draw(&mut view, &workspace, true);
    assert!(
        caret_of(&view, ada_key).is_some(),
        "Ada is online, under the cap, and has no caret"
    );
}

/// A peer's edit merged into this replica moves a stationary remote caret.
#[test]
fn a_merged_edit_before_a_remote_caret_moves_it_in_the_document_frame() {
    let (mut workspace, mut view, scope, [a, _]) = shared();
    let owner = window();
    let me = presence_member(scope, 1, 10, None);
    let ada = presence_member(scope, 2, 20, Some(("Ada Lovelace", None)));
    let snapshot = presence_snapshot(
        scope,
        vec![(1, 1, ada, presence_text(&workspace.ws, (a, 10), (a, 10)))],
    );
    let ada_key = key(&snapshot, 0);
    view.set_presence_context(
        Some(context(&owner, scope, me.clone(), snapshot.clone())),
        true,
    );
    draw(&mut view, &workspace, true);
    let before = caret_of(&view, ada_key).expect("projected");
    workspace.ws.insert_text(a, 0, "MERGED ").unwrap();
    View::adopt(&mut view, &workspace.ws);
    view.set_presence_context(Some(context(&owner, scope, me, snapshot)), true);
    draw(&mut view, &workspace, true);
    let after = caret_of(&view, ada_key).expect("still projected");
    assert!(
        after.x > before.x,
        "{after:?} should be right of {before:?}"
    );
}

/// Hostile and awkward positions from another device: none may panic, and a
/// position that no longer exists draws nothing.
#[test]
fn awkward_and_hostile_peer_positions_never_panic_and_deleted_rows_draw_nothing() {
    let (mut workspace, mut view, scope, [a, b]) = shared();
    let owner = window();
    let me = presence_member(scope, 1, 10, None);
    let end_of_a = "first shared row of words".len();
    let long_bidi = format!(
        "\u{202e}{}\u{2066}\u{0007}",
        "W".repeat(790) // the signed-name cap is 800 bytes
    );
    let peers = vec![
        // At the very end of a line.
        (
            1,
            1,
            presence_member(
                scope,
                2,
                20,
                Some((long_bidi.as_str(), Some("no-such-colour"))),
            ),
            presence_text(&workspace.ws, (a, end_of_a), (a, end_of_a)),
        ),
        // Reversed, across two rows.
        (
            2,
            2,
            presence_member(scope, 3, 30, Some(("Grace", Some("blue")))),
            presence_text(&workspace.ws, (b, 4), (a, 3)),
        ),
        // The same position as the first, from the same Profile's other window.
        (
            3,
            3,
            presence_member(scope, 2, 21, Some(("Ada", None))),
            presence_text(&workspace.ws, (a, end_of_a), (a, end_of_a)),
        ),
        // Blocks naming a node this document does not have, and duplicates.
        (
            4,
            4,
            presence_member(scope, 4, 40, None),
            Arc::new(
                PresenceV1::Blocks {
                    nodes: vec![a.as_uuid(), a.as_uuid(), NodeId::new().as_uuid()],
                    focus: Some(NodeId::new().as_uuid()),
                }
                .into(),
            ),
        ),
    ];
    let snapshot = presence_snapshot(scope, peers);
    let keys: Vec<_> = (0..4).map(|i| key(&snapshot, i)).collect();
    view.set_presence_context(
        Some(context(&owner, scope, me.clone(), snapshot.clone())),
        true,
    );
    draw(&mut view, &workspace, true);
    let grace = snapshot
        .peers()
        .iter()
        .position(|peer| peer.metadata().actor.profile.as_uuid().as_u128() == 3)
        .unwrap();
    let grace = geometry(&view, keys[grace]).expect("Grace");
    assert!(grace.selection.len() >= 2, "a reversed range over two rows");
    assert!(grace.caret.is_some());

    // The rows the peers point into are deleted by a merged edit.
    workspace.ws.delete(a).unwrap();
    View::adopt(&mut view, &workspace.ws);
    view.set_presence_context(Some(context(&owner, scope, me, snapshot)), true);
    draw(&mut view, &workspace, true);
    for key in keys {
        let geometry = geometry(&view, key).unwrap_or_default();
        assert!(
            geometry.caret.is_none() && geometry.selection.is_empty(),
            "a position in a deleted row draws as if it existed: {geometry:?}"
        );
    }
}

/// A peer missing from the next snapshot loses its caret on that frame.
#[test]
fn a_departed_peer_loses_its_caret_on_the_next_frame() {
    let (workspace, mut view, scope, [a, b]) = shared();
    let owner = window();
    let me = presence_member(scope, 1, 10, None);
    let ada = presence_member(scope, 2, 20, Some(("Ada", None)));
    let grace = presence_member(scope, 3, 30, Some(("Grace", None)));
    let ada_at = presence_text(&workspace.ws, (a, 1), (a, 1));
    let grace_at = presence_text(&workspace.ws, (b, 1), (b, 1));
    let both = presence_snapshot(
        scope,
        vec![(1, 1, ada.clone(), ada_at.clone()), (2, 2, grace, grace_at)],
    );
    let grace_key = key(&both, 1);
    view.set_presence_context(Some(context(&owner, scope, me.clone(), both)), true);
    draw(&mut view, &workspace, true);
    assert!(caret_of(&view, grace_key).is_some());
    let alone = presence_snapshot(scope, vec![(1, 1, ada, ada_at)]);
    view.set_presence_context(Some(context(&owner, scope, me, alone)), true);
    draw(&mut view, &workspace, true);
    assert_eq!(geometry(&view, grace_key), None);
}

/// An image above a remote caret is being resized: each pointer move lays the
/// rows out again to the same preparation inputs, and the caret must follow
/// its row all the same.
#[test]
fn a_remote_caret_moves_with_its_row_while_an_image_above_is_resized() {
    use koru_editor::view_state::{Handle, ImageResize};
    let scope = self::scope();
    let document = DocumentId::from_uuid(scope.document);
    let mut ws = WorkspaceDoc::create(WorkspaceId::from_uuid(scope.workspace), "t").unwrap();
    ws.stamp_document_id(document).unwrap();
    let root = ws
        .insert(Parent::Root, Node::document("spec.md").unwrap())
        .unwrap();
    let above = ws
        .insert(Parent::Node(root), Node::paragraph("above").unwrap())
        .unwrap();
    let image = ws
        .insert(
            Parent::Node(root),
            Node::image(
                koru_core::node::BlobHash("b3-picture".into()),
                "image/png",
                Some(200),
                Some(100),
            )
            .unwrap(),
        )
        .unwrap();
    let below = ws
        .insert(
            Parent::Node(root),
            Node::paragraph("below the picture").unwrap(),
        )
        .unwrap();
    let _ = above;
    let mut view = BuiltInDocument::open(&ws, root);
    Editing::set_viewport(&mut view, 900.0, 560.0);
    view.reflow();
    let workspace = Workspace::holding_for_tests(ws, document);

    let owner = window();
    let me = presence_member(scope, 1, 10, None);
    let ada = presence_member(scope, 2, 20, Some(("Ada", None)));
    let snapshot = presence_snapshot(
        scope,
        vec![(
            1,
            1,
            ada,
            presence_text(&workspace.ws, (below, 3), (below, 3)),
        )],
    );
    let ada_key = key(&snapshot, 0);
    let feed = |view: &mut BuiltInDocument| {
        view.set_presence_context(
            Some(context(&owner, scope, me.clone(), snapshot.clone())),
            true,
        )
    };
    feed(&mut view);
    draw(&mut view, &workspace, true);
    let row_before = row_y(&view, below);
    let caret_before = caret_of(&view, ada_key).expect("projected");

    // The picture is selected and its bottom handle is being dragged down.
    let index = view
        .editor
        .body
        .rows
        .iter()
        .position(|row| row.id == image)
        .expect("the image row");
    view.editor.body.focus = index;
    view.editor.view.image_resize = Some(ImageResize {
        node: image,
        handle: Handle::Bottom,
        start: (200.0, 100.0),
        anchor: (300.0, 300.0),
        aspect: 2.0,
        column_w: 800.0,
    });
    assert!(Editing::mouse_move(&mut view, 300.0, 420.0));
    feed(&mut view);
    draw(&mut view, &workspace, true);
    let moved = row_y(&view, below) - row_before;
    assert!(moved > 40.0, "the picture grew above the row: {moved}");
    let caret_after = caret_of(&view, ada_key).expect("still projected");
    assert!(((caret_after.y - caret_before.y) - moved).abs() < 0.001);
}

/// A workspace or Profile switch replaces the document under a standalone
/// window. The window keeps its presence controller (with any worker it is
/// still stopping, so no second one starts), its chrome, its size, and the
/// pinned, maximized and store-trouble state the host sends only on change.
#[test]
fn a_reseated_window_keeps_its_controller_chrome_and_window_state() {
    let (workspace, view, _, _) = shared();
    let mut view = view.owns_the_window(&workspace.ws);
    let owner = window();
    let witness = owner.witness();
    view.presence.owner = Some(owner);
    view.maximized = true;
    view.pinned = true;
    assert!(View::set_store_trouble(
        &mut view,
        Some(koru_workspace::StoreTrouble {
            message: "the store went away".to_owned(),
            owed: 0,
            since: Some(std::time::Instant::now()),
            fatal: false,
            recovery_only: false,
            unconfirmed: koru_workspace::Unconfirmed {
                documents: 1,
                document_list: false,
                not_buffered: None,
            },
        })
    ));
    let viewport = view.editor.view.viewport;

    let mut other = WorkspaceDoc::create(WorkspaceId::new(), "other").unwrap();
    koru_workspace::document(&mut other, "another.md").unwrap();
    View::reseat(&mut view, &other);
    let moved = view.presence.owner.as_ref().expect("the controller moved");
    assert!(moved.witness().same_owner(&witness) && witness.is_current());
    assert!(view.maximized && view.pinned);
    assert!(view.store_trouble.is_some(), "the offline chip stays");
    assert_eq!(view.editor.view.viewport, viewport);
    let chrome = view.window_chrome().expect("still the window's title bar");
    assert!(chrome.maximized && chrome.pinned && chrome.offline.is_some());
    assert_eq!(view.presence.standalone, other.own_document_id());
}

/// W16: a peer's mouse pointer moving (or its view scrolling) replaces its
/// state but not its selection: it is drawn from rows already laid out, with
/// no reflow and no second decode of the caret. Undo the selection check in
/// `PresenceView::paint` and every pointer move decodes the cursor again.
#[test]
fn a_moving_pointer_neither_reflows_nor_decodes_the_caret_again() {
    let (workspace, mut view, scope, [a, b]) = shared();
    let owner = window();
    let me = presence_member(scope, 1, 10, Some(("Me", None)));
    let ada = presence_member(scope, 2, 20, Some(("Ada Lovelace", Some("blue"))));
    let caret = presence_text(&workspace.ws, (a, 5), (a, 5));
    let at = |x: i16| {
        Arc::new(Presence {
            view: koru_workspace::presence::View::Here {
                top: a.as_uuid(),
                offset: 0,
            },
            pointer: Some(koru_workspace::presence::Pointer::Row {
                node: b.as_uuid(),
                x,
                y: 4,
            }),
            ..(*caret).clone()
        })
    };
    let first = presence_snapshot(scope, vec![(1, 1, ada.clone(), at(10))]);
    view.set_presence_context(Some(context(&owner, scope, me.clone(), first)), true);
    draw(&mut view, &workspace, true);
    let reflows = view.editor.view.reflows;
    assert_eq!(view.presence.decoded, 1);
    assert_eq!(view.presence.layer.pointers(), 1);
    for x in [20, 30, 40] {
        let moved = presence_snapshot(scope, vec![(1, 1, ada.clone(), at(x))]);
        view.set_presence_context(Some(context(&owner, scope, me.clone(), moved)), true);
        draw(&mut view, &workspace, true);
    }
    assert_eq!(
        view.editor.view.reflows, reflows,
        "a pointer move never reflows"
    );
    assert_eq!(view.presence.decoded, 1, "nor decodes the caret again");
    // The pointer goes when the state says none (the setting turned off).
    let off = presence_snapshot(
        scope,
        vec![(
            1,
            1,
            ada,
            Arc::new(Presence {
                pointer: None,
                ..(*at(40)).clone()
            }),
        )],
    );
    view.set_presence_context(Some(context(&owner, scope, me, off)), true);
    draw(&mut view, &workspace, true);
    assert_eq!(view.presence.layer.pointers(), 0);
    assert_eq!(view.presence.decoded, 1);
}
