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
    let (mut view, mut workspace) = crate::mainview::harness::on_document();
    let before = view.follow_chip_places();
    let document = crate::mainview::harness::a_document(&mut workspace.ws, "Another page");
    view.open_node(&workspace.ws, document);
    assert_eq!(view.follow_chip_places(), before);
    assert_eq!(before.0, view.content());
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
