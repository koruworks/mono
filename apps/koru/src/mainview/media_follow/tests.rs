// SPDX-License-Identifier: MPL-2.0
use super::*;
use koru_workspace::presence::{
    FollowTarget, Navigator, Presence, View as Destination, WindowPresence,
};
use koru_workspace::testing::{
    presence_member, presence_room, presence_snapshot, share_workspace_presence,
};
use koru_workspace_host::View;
use std::sync::Arc;

#[test]
fn following_a_file_opens_only_an_internal_preview_and_cancels_late_delivery() {
    let (mut view, mut workspace) = crate::mainview::harness::on_document();
    let id = workspace.ws.id().unwrap();
    koru_workspace::testing::share_documents(&mut workspace, id, &[DocumentId::new()]);
    let room = share_workspace_presence(&mut workspace, id, DocumentId::new());
    let file = DocumentId::new();
    View::set_entries(
        &mut view,
        vec![koru_core::explore::ExploreEntry {
            id: file,
            parent: None,
            ordinal: 0,
            title: "Photo.png".into(),
            kind: koru_core::explore::KIND_FILE.into(),
            mime: Some("image/png".into()),
            note: None,
            trashed_at: None,
            trashed_by: None,
        }],
        None,
    );
    let mut owner = WindowPresence::new(uuid::Uuid::new_v4(), Arc::new(|| {}));
    let peer = presence_member(room, 2, 20, Some(("Claude", None)));
    let target = FollowTarget {
        profile: peer.actor.profile.as_uuid(),
        window: peer.window,
    };
    presence_room(
        &mut owner,
        room,
        presence_member(room, 1, 10, Some(("Me", None))),
        presence_snapshot(
            room,
            vec![(
                1,
                1,
                peer,
                Arc::new(Presence {
                    view: Destination::Media {
                        document: file.as_uuid(),
                        node: None,
                    },
                    viewport: Some(koru_workspace::presence::SurfaceViewport::Media {
                        x: 500_000,
                        y: 500_000,
                        zoom: 4000,
                    }),
                    pointer: Some(koru_workspace::presence::Pointer::Media {
                        x: 250_000,
                        y: 750_000,
                    }),
                    navigator: Some(Navigator::Files),
                    ..Presence::online()
                }),
            )],
        ),
    );
    view.follow = Some(super::super::follow::Follow::new(
        target,
        "Claude".into(),
        owner.witness(),
    ));
    view.presence = Some(owner);
    view.refresh_presence(&workspace);
    while View::take_pane_request(&mut view).is_some() {}
    view.drive_follow(&workspace);
    assert_eq!(
        view.explore.navigator_mode(),
        crate::panes::explore::NavigatorMode::Files
    );
    assert_eq!(
        View::take_pane_request(&mut view),
        Some(PaneRequest::PreviewFile(file))
    );
    view.drive_follow(&workspace);
    assert_eq!(
        View::take_pane_request(&mut view),
        None,
        "pending preview is deduplicated"
    );
    let image = Arc::new(
        koru_ui::media_viewer::ViewerImage::from_rgba(image::RgbaImage::new(800, 800), (800, 800))
            .unwrap(),
    );
    assert!(view.receive_file_image(file, "Photo.png".into(), image.clone()));
    assert_eq!(
        view.shared_media_destination(&workspace),
        Some((file, None))
    );
    view.drive_follow(&workspace);
    let (_, _, magnification) = view.shared_viewer().unwrap().shared_camera();
    assert!((magnification - 4.).abs() < 0.01);
    assert!(view.capture_surface_viewport());
    view.close_follow_media(file, None);
    assert!(view.lifted_viewer().is_none());
    assert!(!view.receive_file_image(file, "Photo.png".into(), image));
    view.explore
        .set_unavailable_resources([file].into_iter().collect());
    assert!(!view.apply_follow_media(&workspace, room, file, None));
    assert_eq!(View::take_pane_request(&mut view), None);
    // Closing the leader's viewer and returning to Upcoming must preserve
    // their Files sidebar, even though opening Tasks normally selects Tasks.
    let owner = view.presence.as_mut().unwrap();
    presence_room(
        owner,
        room,
        presence_member(room, 1, 10, Some(("Me", None))),
        presence_snapshot(
            room,
            vec![(
                2,
                2,
                presence_member(room, 2, 20, Some(("Claude", None))),
                Arc::new(Presence {
                    view: Destination::TaskBucket {
                        bucket: koru_workspace::presence::TaskBucket::Upcoming,
                    },
                    navigator: Some(Navigator::Files),
                    ..Presence::online()
                }),
            )],
        ),
    );
    view.drive_follow(&workspace);
    assert_eq!(
        view.focused_task_target(workspace.current()),
        Some(crate::panes::explore::rail::RailTarget::Bucket(
            crate::panes::explore::rail::Bucket::Upcoming
        ))
    );
    assert_eq!(
        view.explore.navigator_mode(),
        crate::panes::explore::NavigatorMode::Files
    );
    view.refresh_presence(&workspace);
    assert!(
        view.capture_surface_viewport(),
        "built-in task queues publish their viewport"
    );
    let pane = view.focused_pane_rect().unwrap();
    let (scope, pointer) = view
        .scoped_pointer_at(pane.x + pane.w * 0.5, pane.y + pane.h * 0.5)
        .unwrap();
    assert_eq!(scope, room);
    assert!(matches!(
        pointer,
        Some(koru_workspace::presence::PointerAt::Surface { .. })
    ));
}
