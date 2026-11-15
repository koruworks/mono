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
