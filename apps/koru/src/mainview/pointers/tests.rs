// SPDX-License-Identifier: MPL-2.0
use super::*;

#[test]
fn sidebar_pointer_requires_the_same_visible_section() {
    use koru_workspace::presence::Navigator;
    let (mut view, _) = crate::mainview::harness::on_document();
    view.regions = koru_shell_chrome::regions::solve(1200., 700., 280., 300.).with_ground(6.);
    view.explore.show_documents();
    let bounds = view.pointer_sidebar().unwrap();
    let at = (bounds.x + bounds.w * 0.4, bounds.y + bounds.h * 0.7);
    let PointerAt::Sidebar {
        navigator, node, ..
    } = view.sidebar_pointer_at(at.0, at.1).unwrap()
    else {
        panic!("sidebar region");
    };
    assert_eq!(navigator, Navigator::Documents);
    let pointer = Pointer::Sidebar {
        navigator,
        node: node.map(|node| node.as_uuid()),
        x: 26214,
        y: 45875,
    };
    assert!(view.sidebar_pointer_position(pointer).is_some());
    view.explore.show_tasks();
    assert!(
        view.sidebar_pointer_position(pointer).is_none(),
        "different section"
    );
    view.explore.show_documents();
    view.regions = koru_shell_chrome::regions::solve(1200., 700., 0., 0.).with_ground(6.);
    assert!(
        view.sidebar_pointer_position(pointer).is_none(),
        "closed pane"
    );
    assert!(
        view.sidebar_pointer_at(at.0, at.1).is_none(),
        "no invisible pane hit target"
    );
}

#[test]
fn a_missing_sidebar_row_is_hidden_instead_of_mapped_to_another_item() {
    use koru_workspace::presence::Navigator;
    let (mut view, _) = crate::mainview::harness::on_document();
    view.regions = koru_shell_chrome::regions::solve(1200., 700., 280., 0.).with_ground(6.);
    view.explore.show_documents();
    assert!(
        view.sidebar_pointer_position(Pointer::Sidebar {
            navigator: Navigator::Documents,
            node: Some(uuid::Uuid::new_v4()),
            x: 0,
            y: 0,
        })
        .is_none()
    );
}

#[test]
fn surface_coordinates_scale_between_different_window_sizes() {
    let from = Rect::new(40., 40., 1000., 600.);
    let to = Rect::new(50., 30., 500., 300.);
    let PointerAt::Surface { x, y } = fraction(from, (290., 490.)) else {
        panic!()
    };
    assert_eq!((x, y), (0.25, 0.75));
    let at = surface_point(
        to,
        (x * f32::from(u16::MAX)).round() as u16,
        (y * f32::from(u16::MAX)).round() as u16,
    );
    assert!((at.0 - 175.).abs() < 0.01 && (at.1 - 255.).abs() < 0.01);
}

#[test]
fn pointer_fraction_survives_different_aspect_ratios_and_resize() {
    let sender = Rect::new(48., 36., 1200., 800.);
    for receiver in [
        Rect::new(48., 36., 640., 360.),
        Rect::new(48., 36., 400., 900.),
    ] {
        for (fx, fy) in [(0.1, 0.2), (0.5, 0.5), (0.9, 0.8)] {
            let PointerAt::Surface { x, y } =
                fraction(sender, (sender.x + fx * sender.w, sender.y + fy * sender.h))
            else {
                panic!("expected normalized surface coordinates");
            };
            let (rx, ry) = surface_point(
                receiver,
                (x * u16::MAX as f32).round() as u16,
                (y * u16::MAX as f32).round() as u16,
            );
            assert!(((rx - receiver.x) / receiver.w - fx).abs() < 0.00002);
            assert!(((ry - receiver.y) / receiver.h - fy).abs() < 0.00002);
        }
    }
}

#[test]
fn unfollowed_pointers_require_the_same_active_document() {
    let room = PresenceScope {
        workspace: uuid::Uuid::new_v4(),
        document: uuid::Uuid::new_v4(),
    };
    let document = PresenceScope {
        document: uuid::Uuid::new_v4(),
        ..room
    };
    let other = PresenceScope {
        document: uuid::Uuid::new_v4(),
        ..room
    };
    let sidebar = View::Elsewhere {
        document: document.document,
    };
    assert!(pointer_destination_visible(
        false,
        Some(document),
        room,
        sidebar
    ));
    assert!(!pointer_destination_visible(
        false,
        Some(other),
        room,
        sidebar
    ));
    assert!(!pointer_destination_visible(false, None, room, sidebar));
    assert!(pointer_destination_visible(
        true,
        Some(other),
        room,
        sidebar
    ));
    let here = View::Here {
        top: uuid::Uuid::new_v4(),
        offset: 0,
    };
    assert!(pointer_destination_visible(
        false,
        Some(document),
        document,
        here
    ));
    assert!(!pointer_destination_visible(
        false,
        Some(other),
        document,
        here
    ));
    assert!(!pointer_destination_visible(
        false,
        Some(document),
        room,
        View::Away
    ));
}

#[test]
fn sidebar_handoff_keeps_window_identity_across_room_subscriptions() {
    use koru_workspace::testing::{presence_member, presence_snapshot};
    use std::sync::Arc;
    let room = PresenceScope {
        workspace: uuid::Uuid::new_v4(),
        document: uuid::Uuid::new_v4(),
    };
    let document = PresenceScope {
        document: uuid::Uuid::new_v4(),
        ..room
    };
    let state: Arc<koru_workspace::presence::Presence> =
        Arc::new(koru_workspace::presence::PresenceV1::OnlineOnly.into());
    let a = presence_snapshot(
        room,
        vec![(1, 1, presence_member(room, 2, 20, None), state.clone())],
    );
    let b = presence_snapshot(
        document,
        vec![(2, 2, presence_member(document, 2, 20, None), state)],
    );
    assert_ne!(a.peers()[0].key(), b.peers()[0].key());
    assert_eq!(cursor_key(&a.peers()[0]), cursor_key(&b.peers()[0]));
}

#[test]
fn only_sidebar_crossings_in_the_same_document_keep_motion() {
    let scope = PresenceScope {
        workspace: uuid::Uuid::new_v4(),
        document: uuid::Uuid::new_v4(),
    };
    let old = Geometry {
        scope,
        canvas: Rect::new(40., 30., 1000., 700.),
        pane: Rect::new(40., 30., 200., 700.),
        content: (0, 0., 0., 0.),
    };
    let new = Geometry {
        pane: Rect::new(240., 30., 800., 700.),
        ..old
    };
    let sidebar = Pointer::Sidebar {
        navigator: koru_workspace::presence::Navigator::Documents,
        node: None,
        x: 65535,
        y: 32767,
    };
    let content = Pointer::Whitespace {
        before: Some(uuid::Uuid::new_v4()),
        after: None,
        x: 0,
        y: 0,
    };
    assert!(crosses_sidebar(old, new, Some(sidebar), content));
    assert!(crosses_sidebar(new, old, Some(content), sidebar));
    assert!(!crosses_sidebar(old, new, Some(content), content));
    let other = Geometry {
        scope: PresenceScope {
            document: uuid::Uuid::new_v4(),
            ..scope
        },
        ..new
    };
    assert!(!crosses_sidebar(old, other, Some(sidebar), content));
    assert!(!crosses_sidebar(
        old,
        Geometry {
            canvas: Rect::new(40., 30., 500., 700.),
            ..new
        },
        Some(sidebar),
        content
    ));
}

#[test]
fn a_room_handoff_keeps_only_brief_hidden_motion_history() {
    let now = Instant::now();
    let mut cursor = Cursor::default();
    cursor.motion.update(Some((100., 100.)), now, true);
    assert!(cursor.await_handoff(now));
    assert!(!cursor.motion.animating());
    assert!(cursor.await_handoff(now + Duration::from_millis(50)));
    cursor
        .motion
        .handoff((300., 100.), now + Duration::from_millis(50));
    assert_eq!(
        cursor
            .motion
            .update(Some((300., 100.)), now + Duration::from_millis(50), false),
        Some((100., 100.))
    );
    assert!(!cursor.await_handoff(now + Duration::from_millis(251)));
}
