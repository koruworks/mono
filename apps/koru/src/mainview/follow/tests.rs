// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::mainview::harness::container;
use koru_core::WorkspaceId;
use koru_core::explore::{ExploreEntry, KIND_DOCUMENT};

#[test]
fn follow_cannot_open_a_marked_resource_in_its_workspace() {
    let (mut view, _) = container();
    let workspace = WorkspaceId::new();
    let document = DocumentId::new();
    let room = PresenceScope {
        workspace: workspace.as_uuid(),
        document: document.as_uuid(),
    };
    view.entries = Some(vec![ExploreEntry {
        id: document,
        parent: None,
        ordinal: 0,
        title: "Shared page".into(),
        kind: KIND_DOCUMENT.into(),
        mime: None,
        note: None,
        trashed_at: None,
        trashed_by: None,
    }]);

    assert!(view.follow_may_open(Some(workspace), room, document));
    assert!(!view.follow_may_open(Some(WorkspaceId::new()), room, document));
    view.explore
        .set_unavailable_resources([document].into_iter().collect());
    assert!(!view.follow_may_open(Some(workspace), room, document));
}

#[test]
fn following_uses_the_actual_sidebar_even_with_the_same_document_open() {
    let (mut view, _) = crate::mainview::harness::on_document();
    let tab = view.tabs().active_tab().id;
    view.apply_follow_navigator(Navigator::Tasks, None);
    assert_eq!(view.explore.navigator_mode(), NavigatorMode::Tasks);
    assert_eq!(view.tabs().active_tab().id, tab);
    view.apply_follow_navigator(Navigator::Documents, None);
    assert_eq!(view.explore.navigator_mode(), NavigatorMode::Documents);
    assert_eq!(view.tabs().active_tab().id, tab);
    assert_eq!(wire_navigator(NavigatorMode::Tasks), Navigator::Tasks);
}

#[test]
fn follow_status_does_not_blink_during_a_document_room_handoff() {
    let now = Instant::now();
    let opening = Some((DocumentId::new(), now));
    assert_eq!(
        follow_status(FollowStep::Lost, opening, Some(now), now),
        Status::Following
    );
    assert_eq!(
        follow_status(FollowStep::Lost, opening, Some(now), now + REOPEN_AFTER),
        Status::Lost
    );
    assert_eq!(
        follow_status(FollowStep::Lost, None, None, now),
        Status::Lost
    );
    assert_eq!(
        follow_status(FollowStep::Unreachable, opening, Some(now), now),
        Status::Unreachable
    );
}

#[test]
fn follow_overlay_placement_is_owned_by_the_window_not_the_active_tab() {
    // The chips are notices in the window's stack, placed against the
    // window's content and floor, which opening another page leaves alone.
    let (mut view, mut workspace) = crate::mainview::harness::on_document();
    let before = (view.content(), view.toast_floor());
    let document = crate::mainview::harness::a_document(&mut workspace.ws, "Another page");
    view.open_node(&workspace.ws, document);
    assert_eq!((view.content(), view.toast_floor()), before);
}

#[test]
fn peer_clear_before_the_navigation_announcement_does_not_flash_lost() {
    let now = Instant::now();
    assert_eq!(
        follow_status(FollowStep::Lost, None, Some(now), now),
        Status::Following
    );
    assert_eq!(
        follow_status(FollowStep::Lost, None, Some(now), now + ROOM_HANDOFF_GRACE),
        Status::Lost
    );
}

#[test]
fn following_reveals_a_pointer_below_a_shorter_viewport_without_scroll_churn() {
    use crate::mainview::tab::TabView;
    use crate::mainview::view_adapter::ViewAdapter;
    use koru_editor::Editing;
    use koru_workspace::presence::Pointer;
    let (mut view, mut workspace) = crate::mainview::harness::on_document();
    crate::mainview::harness::fill(&view, &mut workspace.ws, 100);
    koru_workspace_host::View::adopt(&mut view, &workspace.ws);
    view.draw_frame(
        &mut vello::Scene::new(),
        &workspace,
        &koru_draw::ImageCache::new(),
        vello::kurbo::Affine::IDENTITY,
        false,
        (-1., -1.),
    );
    let TabView::Leaf(leaf) = &mut view.tabs_mut().active_mut().view else {
        panic!("document");
    };
    let last = leaf.body().rows.last().unwrap().id.as_uuid();
    let pointer = Pointer::Whitespace {
        before: Some(last),
        after: Some(last),
        x: 32767,
        y: 32767,
    };
    let before = leaf.pointer_position(pointer).unwrap().1;
    assert!(before > leaf.view().viewport.1);
    leaf.reveal_pointer(pointer);
    let y = leaf.pointer_position(pointer).unwrap().1;
    let clip = leaf.view().content_clip();
    assert!(y >= clip.y && y < clip.y + clip.h);
    let scroll = leaf.view().scroll;
    assert!(scroll > 0.);
    leaf.reveal_pointer(pointer);
    assert_eq!(
        leaf.view().scroll,
        scroll,
        "visible stationary cursor must not move the viewport"
    );
    let first = leaf.body().rows.first().unwrap().id.as_uuid();
    let above = Pointer::Whitespace {
        before: Some(first),
        after: Some(first),
        x: 32767,
        y: 32767,
    };
    leaf.reveal_pointer(above);
    let y = leaf.pointer_position(above).unwrap().1;
    assert!(y >= clip.y && y < clip.y + clip.h);
    assert!(leaf.view().scroll < scroll);
}

/// **The bug that asked for one notice stack** (identity-access acceptance
/// F3): the follow status and a toast up together were drawn one over the
/// other. They now stack, the newest at the bottom, and *Stop* is still
/// pressable where the status is drawn.
#[test]
fn the_follow_status_and_a_toast_stack_rather_than_overlap() {
    use koru_draw::geometry::Rect;
    use koru_workspace::presence::WindowPresence;
    let (mut view, workspace) = crate::mainview::harness::on_document();
    let room = PresenceScope {
        workspace: uuid::Uuid::new_v4(),
        document: uuid::Uuid::new_v4(),
    };
    let peer = koru_workspace::testing::presence_member(room, 2, 20, Some(("Ana", None)));
    let owner = WindowPresence::new(uuid::Uuid::new_v4(), std::sync::Arc::new(|| {}));
    view.follow = Some(Follow::new(
        FollowTarget {
            profile: peer.actor.profile.as_uuid(),
            window: peer.window,
        },
        "Ana".into(),
        owner.witness(),
    ));
    view.follow_chip_refresh();
    assert!(koru_workspace_host::View::show_notice(
        &mut view,
        "Saved".into()
    ));

    let (content, floor) = (view.content(), view.toast_floor());
    let places = view.notices.places(&mut view.engine, content, floor);
    assert_eq!(places.len(), 2, "both are up");
    let rects: Vec<Rect> = places
        .iter()
        .map(|(id, at)| {
            view.notices
                .get(*id)
                .unwrap()
                .toast
                .rect(&mut view.engine, content, *at)
        })
        .collect();
    assert!(
        rects[1].y + rects[1].h <= rects[0].y,
        "the status is drawn over the toast: {rects:?}"
    );
    assert_eq!(
        view.notices.get(places[0].0).unwrap().toast.message(),
        "Saved",
        "the newest is at the bottom"
    );

    let (status, at) = places[1];
    let stop = view
        .notices
        .get(status)
        .unwrap()
        .toast
        .action_rect(&mut view.engine, content, at)
        .expect("Stop on the status");
    let (x, y) = stop.centre();
    assert!(view.toast_mouse_down(&workspace.ws, x, y));
    assert!(view.follow.is_none(), "Stop stopped following");
    assert!(
        !view
            .notices
            .any(|p| matches!(p, ToastPayload::FollowStatus)),
        "and its chip went"
    );
    assert_eq!(
        view.toast().map(|(toast, _)| toast.message()),
        Some("Saved")
    );
}
