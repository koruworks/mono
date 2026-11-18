// SPDX-License-Identifier: MPL-2.0

//! Which leaves of this window take part in presence, and where the avatar
//! strip goes in their tab lanes.
use super::*;
use crate::mainview::harness::*;
use crate::mainview::panes::SplitDir;
use koru_draw::{geometry::Rect, theme};
use koru_workspace_host::View;

/// Stamp a document id on every document leaf, the way a store-backed tab has
/// one, and answer them by tab label.
fn stamp_documents(v: &mut MainView) -> Vec<(String, DocumentId)> {
    let mut stamped = Vec::new();
    for tab in v.tabs_mut().iter_mut() {
        if matches!(tab.view, TabView::Leaf(_)) {
            let document = *tab.document.get_or_insert_with(DocumentId::new);
            stamped.push((tab.label.clone(), document));
        }
    }
    stamped
}

fn labelled(stamped: &[(String, DocumentId)], label: &str) -> DocumentId {
    stamped
        .iter()
        .find(|(name, _)| name == label)
        .map(|(_, document)| *document)
        .expect("a stamped tab")
}

#[test]
fn only_the_active_tab_of_each_shown_leaf_takes_part() {
    let (mut v, mut w) = on_document();
    let second = a_document(&mut w.ws, "Second");
    v.open_node(&w.ws, second);
    let stamped = stamp_documents(&mut v);
    let notes = labelled(&stamped, "Notes");
    let second = labelled(&stamped, "Second");
    // Notes is open but behind Second: a hidden tab never takes part, which
    // is why this is not `shown_documents()`.
    assert_eq!(v.presence_documents(), [second]);

    // Second split off to the right: both leaves are shown, each with its own
    // active tab.
    let id = v
        .panes
        .focused()
        .tabs()
        .iter()
        .find(|tab| tab.label == "Second")
        .map(|tab| tab.id)
        .unwrap();
    let tab = v.panes.take_tab_by_id(&PanePath::root(), id).unwrap();
    v.panes.split(&PanePath::root(), SplitDir::Right, tab);
    let mut shown = v.presence_documents();
    shown.sort_by_key(|document| document.as_uuid());
    let mut expected = vec![notes, second];
    expected.sort_by_key(|document| document.as_uuid());
    assert_eq!(shown, expected);
}

#[test]
fn a_private_draft_or_a_non_document_tab_never_takes_part() {
    let (mut v, _w) = on_document();
    let _ = stamp_documents(&mut v);
    assert_eq!(v.presence_documents().len(), 1);
    // The welcome tab is not a document leaf.
    let welcome = v
        .tabs()
        .position(|tab| matches!(tab.view, TabView::Welcome(_)))
        .expect("the welcome tab");
    v.tabs_mut().select(welcome);
    assert!(v.presence_documents().is_empty());
    assert_eq!(
        disposition(v.tabs().active_tab()),
        ViewDisposition::Unsupported
    );
}

#[test]
fn quick_switch_blocks_the_underlying_documents_presence_until_dismissed() {
    use winit::keyboard::{Key, ModifiersState, NamedKey};

    let (mut v, mut w) = on_document();
    let second = a_document(&mut w.ws, "Second");
    v.open_node(&w.ws, second);
    assert!(!v.presence_input_blocked());

    assert!(View::cycle_tab(&mut v, 1));
    assert!(v.presence_input_blocked());

    assert!(v.key(
        &mut w.ws,
        &Key::Named(NamedKey::Escape),
        None,
        ModifiersState::empty(),
    ));
    assert!(!v.presence_input_blocked());
}

#[test]
fn the_avatar_strip_takes_its_slot_from_the_tab_lane_not_the_document() {
    let (mut v, _w) = on_document();
    let root = PanePath::root();
    let full = v.lane_rect_for(&root).expect("a lane");
    let content = v.content();
    let view_rect = v.panes.view_rect_for(content, &root);
    assert_eq!(
        v.presence_header_rect(&root),
        None,
        "no strip unless shared"
    );

    v.presence_headers = vec![root.clone()];
    let slot = v.presence_header_rect(&root).expect("a slot");
    let lane = v.lane_rect_for(&root).expect("a lane");
    assert_eq!(lane.x, full.x);
    assert_eq!(lane.x + lane.w, slot.x, "tabs end where the strip begins");
    assert_eq!(slot.x + slot.w, full.x + full.w, "the strip ends the lane");
    assert_eq!((slot.y, slot.h), (full.y, full.h), "in the lane's own row");
    let widest =
        koru_document::presence::header_slot(Rect::new(0.0, 0.0, 10_000.0, full.h), true, 0.0)
            .unwrap();
    assert!(slot.w <= widest.w, "bounded width");
    assert_eq!(v.content(), content, "no document inset");
    assert_eq!(v.panes.view_rect_for(v.content(), &root), view_rect);

    // A narrow window keeps room for a tab and the new-tab button first.
    v.set_viewport(360.0, 500.0);
    if v.presence_header_rect(&root).is_some() {
        let lane = v.lane_rect_for(&root).unwrap();
        assert!(lane.w >= theme::TAB_MIN_W + theme::TAB_NEW_W);
    }
}

/// With a controller attached, a drawn frame steers it: the visible leaf's
/// document gets a context and the lane reserves the strip; once another tab
/// covers it, the hidden tab's context is withdrawn and the new one gets its
/// own. The rooms are host-test fixtures with no source, so nothing is sent.
#[test]
fn an_attached_controller_feeds_the_visible_leaf_and_withdraws_from_a_hidden_tab() {
    use koru_workspace::presence::WindowPresence;
    use koru_workspace::testing::{
        presence_member, presence_room, presence_snapshot, share_documents,
    };
    let paint = |view: &mut MainView, workspace: &koru_workspace::Workspace| {
        view.draw_frame(
            &mut vello::Scene::new(),
            workspace,
            &koru_draw::ImageCache::new(),
            vello::kurbo::Affine::IDENTITY,
            false,
            (-1.0, -1.0),
        );
    };
    let leaf_context = |view: &MainView, label: &str| {
        view.panes
            .iter_groups()
            .flat_map(|(_, group)| group.iter_tabs())
            .find(|tab| tab.label == label)
            .and_then(|tab| match &tab.view {
                TabView::Leaf(leaf) => Some(leaf.has_presence_context()),
                _ => None,
            })
            .expect("a document leaf")
    };

    let (mut v, mut w) = on_document();
    let stamped = stamp_documents(&mut v);
    let notes = labelled(&stamped, "Notes");
    let workspace_id = w.ws.id().expect("a workspace id");
    share_documents(&mut w, workspace_id, &[notes]);
    let notes_scope = w.presence_scope_for_document(notes).expect("shared");
    let mut owner = WindowPresence::new(uuid::Uuid::new_v4(), std::sync::Arc::new(|| {}));
    presence_room(
        &mut owner,
        notes_scope,
        presence_member(notes_scope, 1, 10, Some(("Me", None))),
        presence_snapshot(notes_scope, Vec::new()),
    );
    v.presence = Some(owner);
    paint(&mut v, &w);
    assert!(leaf_context(&v, "Notes"), "the visible leaf has a context");
    assert_eq!(
        v.presence_headers,
        [PanePath::root()],
        "and its lane has a strip"
    );

    // A second document covers Notes.
    let second = a_document(&mut w.ws, "Second");
    v.open_node(&w.ws, second);
    let stamped = stamp_documents(&mut v);
    let second = labelled(&stamped, "Second");
    share_documents(&mut w, workspace_id, &[second]);
    let second_scope = w.presence_scope_for_document(second).expect("shared");
    presence_room(
        v.presence.as_mut().unwrap(),
        second_scope,
        presence_member(second_scope, 1, 10, Some(("Me", None))),
        presence_snapshot(second_scope, Vec::new()),
    );
    paint(&mut v, &w);
    assert!(leaf_context(&v, "Second"), "the newly shown leaf has one");
    assert!(
        !leaf_context(&v, "Notes"),
        "the hidden tab's context was withdrawn"
    );
}

/// When the Store states that this member has no standing any more, removed
/// or left, whichever device made that change, the open document turns
/// read-only and the person reads that it is no longer shared with them.
#[test]
fn a_lost_membership_makes_the_copy_read_only_and_says_so() {
    use koru_workspace::testing::{lose_sharing, share_documents};
    let (mut v, mut w) = on_document();
    let stamped = stamp_documents(&mut v);
    let notes = labelled(&stamped, "Notes");
    let workspace_id = w.ws.id().expect("a workspace id");
    share_documents(&mut w, workspace_id, &[notes]);
    v.refresh_shared_read_only(&w);
    assert!(w.may_edit(notes), "a writer edits");
    assert!(v.toast.is_none());
    lose_sharing(&mut w, workspace_id);
    assert!(!w.may_edit(notes), "a removed member edits");
    v.refresh_shared_read_only(&w);
    let notice = v
        .toast
        .as_ref()
        .map(|(toast, _)| toast.message().to_owned());
    assert_eq!(
        notice.as_deref(),
        Some(koru_i18n::t(
            crate::format::lang(),
            koru_i18n::Key::SharingNoLongerShared
        ))
    );
}

/// **Drawing a refused workspace asks the Store nothing.** Every frame
/// refreshes which documents are read-only; that must not count as the
/// person trying to write, or a former member viewing their copy would keep
/// a probe scheduled and the window would wake every ten seconds for as long
/// as it is open.
#[test]
fn drawing_a_refused_workspace_schedules_no_probe() {
    use koru_workspace::testing::{lose_sharing, probe_asked, run_shared_pass, share_documents};
    let (mut v, mut w) = on_document();
    let stamped = stamp_documents(&mut v);
    let notes = labelled(&stamped, "Notes");
    let workspace_id = w.ws.id().expect("a workspace id");
    share_documents(&mut w, workspace_id, &[notes]);
    lose_sharing(&mut w, workspace_id);
    for _ in 0..5 {
        v.draw_frame(
            &mut vello::Scene::new(),
            &w,
            &koru_draw::ImageCache::new(),
            vello::kurbo::Affine::IDENTITY,
            false,
            (-1.0, -1.0),
        );
        run_shared_pass(&mut w);
    }
    assert!(
        !w.may_edit_quietly(notes),
        "the refused document is read-only"
    );
    assert!(
        !probe_asked(&w, workspace_id),
        "drawing a refused workspace asked the Store again"
    );
    assert_eq!(w.next_due(), None);
}
