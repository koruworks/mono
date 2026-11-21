// SPDX-License-Identifier: MPL-2.0

//! What a window says past its selection (W16): where it looks, its pointer,
//! whom it follows. Each guard here fails its test when undone.
use super::*;
use crate::testing::{presence_member, presence_snapshot};
use koru_api_client::sync::presence::PublicationSource;
use std::time::Instant;

fn scope(workspace: u128, document: u128) -> PresenceScope {
    PresenceScope {
        workspace: PresenceId::from_u128(workspace),
        document: PresenceId::from_u128(document),
    }
}

fn owner() -> WindowPresence {
    WindowPresence::new(PresenceId::from_u128(500), Arc::new(|| {}))
}

/// A room this window is allocated in, with a source no Store allocated
/// (nothing is ever sent: the owner has no worker).
fn ready_room(owner: &mut WindowPresence, room: PresenceScope, peers: Arc<DocumentSnapshot>) {
    let source = PublicationSource::fixture(
        koru_store_core::WorkspaceId::from_uuid(room.workspace),
        koru_store_core::DocumentId::from_uuid(room.document),
        owner.window,
    );
    let metadata = presence_member(room, 1, 500, Some(("Ana", None)));
    owner.rooms.insert(
        room,
        Room {
            ready: Some(Ready { source, metadata }),
            snapshot: peers,
            fixture_own: None,
        },
    );
    owner.desired.insert(room);
}

fn look_at(owner: &mut WindowPresence, room: Option<PresenceScope>, disposition: ViewDisposition) {
    owner.focus(1, None, room, Some(7), disposition);
}

/// The latest packet queued for a room, as it would leave now.
fn queued(owner: &WindowPresence, room: PresenceScope) -> Option<Presence> {
    owner.deferred.get(&room)?.latest()?.outgoing()
}

fn published_here(owner: &mut WindowPresence, room: PresenceScope, at: Instant) {
    let source = owner.rooms[&room].ready.as_ref().unwrap().source;
    let privacy = owner.privacy.load(Ordering::Acquire);
    let extras = owner.extras(room);
    let pending = Pending::state(
        source,
        privacy,
        extras.over(PresenceV1::OnlineOnly),
        &owner.lifetimes(),
    );
    owner.published = Some((room, pending, extras));
    owner.last_queued = Some(at);
    owner.deferred.clear();
}

/// A row pointer's `x`, as it left.
fn row_x(pointer: Option<Pointer>) -> Option<i16> {
    match pointer? {
        Pointer::Row { x, .. } => Some(x),
        _ => None,
    }
}

fn pointer(x: f32) -> PointerAt {
    PointerAt::Page {
        node: NodeId::from_uuid(PresenceId::from_u128(42)),
        x,
        y: 3.0,
    }
}

/// Every room but the one looked at is told where the window went: a
/// document of that room's own workspace by its id, anything else as
/// "away", naming nothing. Undo the workspace check in `away_state` and a
/// room of another workspace receives this one's document id.
#[test]
fn rooms_not_looked_at_name_only_a_document_of_their_own_workspace() {
    let mut owner = owner();
    let (looked, same, other) = (scope(1, 2), scope(1, 3), scope(9, 4));
    for room in [looked, same, other] {
        ready_room(&mut owner, room, DocumentSnapshot::empty(room));
    }
    look_at(&mut owner, Some(looked), ViewDisposition::AcceptedDocument);
    assert_eq!(
        queued(&owner, same).unwrap().view,
        View::Elsewhere {
            document: looked.document
        }
    );
    assert_eq!(queued(&owner, other).unwrap().view, View::Away);
    assert!(
        queued(&owner, looked).is_none(),
        "the room looked at waits for its capture"
    );
    // A private view of the same document names nothing anywhere.
    look_at(&mut owner, Some(looked), ViewDisposition::PrivateRecovery);
    for room in [looked, same, other] {
        assert_eq!(queued(&owner, room).unwrap().view, View::Away, "{room:?}");
    }
}

/// A scroll or a pointer move alone goes out at most every
/// `EXTRAS_SPACING`, as the latest one. Remove the hold-back and every move
/// is queued at once.
#[test]
fn extras_alone_are_coalesced_to_ten_a_second() {
    let mut owner = owner();
    let room = scope(1, 2);
    ready_room(&mut owner, room, DocumentSnapshot::empty(room));
    look_at(&mut owner, Some(room), ViewDisposition::AcceptedDocument);
    owner.view = View::Here {
        top: PresenceId::from_u128(42),
        offset: 0,
    };
    let start = Instant::now();
    published_here(&mut owner, room, start);
    owner.set_pointer(Some(room), Some(pointer(1.0)));
    owner.set_pointer(Some(room), Some(pointer(2.0)));
    assert!(queued(&owner, room).is_none(), "held back");
    let due = owner.extras_due.expect("a republish is due");
    assert!(due <= start + EXTRAS_SPACING);
    assert_eq!(owner.maintenance_deadline(), Some(due));
    owner.on_timers(due);
    let sent = queued(&owner, room).unwrap();
    assert_eq!(row_x(sent.pointer), Some(2), "only the latest move");
    // A pointer over another document than the one looked at is no pointer.
    owner.set_pointer(Some(scope(1, 3)), Some(pointer(5.0)));
    assert_eq!(owner.pointer, None);
}

/// Turning the pointer off withdraws it at once, without waiting for the
/// hold-back and without a Clear (the caret stays); and a packet captured
/// before, still queued or repeated by the heartbeat, leaves without it.
/// Undo the send-time check in `Pending::outgoing` and the old pointer goes
/// out after the setting was turned off.
#[test]
fn turning_the_pointer_off_withdraws_it_at_once() {
    let mut owner = owner();
    let room = scope(1, 2);
    ready_room(&mut owner, room, DocumentSnapshot::empty(room));
    look_at(&mut owner, Some(room), ViewDisposition::AcceptedDocument);
    owner.view = View::Here {
        top: PresenceId::from_u128(42),
        offset: 0,
    };
    owner.pointer = Some(Pointer::Row {
        node: PresenceId::from_u128(42),
        x: 1,
        y: 1,
    });
    let now = Instant::now();
    published_here(&mut owner, room, now);
    let before = owner.published.as_ref().unwrap().1.clone();
    assert!(before.outgoing().unwrap().pointer.is_some());
    let privacy = owner.privacy.load(Ordering::Acquire);
    owner.set_pointer_shared(false);
    assert_eq!(owner.privacy.load(Ordering::Acquire), privacy, "no Clear");
    let sent = queued(&owner, room).expect("withdrawn without waiting");
    assert_eq!(sent.pointer, None);
    assert!(matches!(sent.view, View::Here { .. }), "the view stays");
    assert_eq!(
        before.outgoing().unwrap().pointer,
        None,
        "nor the old packet"
    );
    owner.set_pointer(Some(room), Some(pointer(9.0)));
    assert_eq!(owner.extras(room).pointer, None, "off stays off");
}

/// W16 review: the pointer is withdrawn the moment it leaves the page or
/// the window, without waiting for the hold-back, and a packet made before
/// (still queued, or the one the heartbeat repeats) never carries it out
/// again. A pointer that comes back is published as usual. Undo the epoch
/// check in `Pending::outgoing` and the old packet still carries it.
#[test]
fn a_pointer_that_leaves_is_withdrawn_at_once_and_never_repeated() {
    let mut owner = owner();
    let room = scope(1, 2);
    ready_room(&mut owner, room, DocumentSnapshot::empty(room));
    look_at(&mut owner, Some(room), ViewDisposition::AcceptedDocument);
    owner.view = View::Here {
        top: PresenceId::from_u128(42),
        offset: 0,
    };
    owner.set_pointer(Some(room), Some(pointer(1.0)));
    let now = Instant::now();
    published_here(&mut owner, room, now);
    let before = owner.published.as_ref().unwrap().1.clone();
    assert!(before.outgoing().unwrap().pointer.is_some());
    owner.set_pointer(None, None);
    let sent = queued(&owner, room).expect("withdrawn without waiting");
    assert_eq!(sent.pointer, None);
    assert_eq!(
        before.outgoing().unwrap().pointer,
        None,
        "the heartbeat's repeat carries no pointer"
    );
    owner.set_pointer(Some(room), Some(pointer(7.0)));
    owner.on_timers(Instant::now() + EXTRAS_SPACING * 2);
    assert_eq!(
        row_x(queued(&owner, room).unwrap().pointer),
        Some(7),
        "a pointer that came back goes out"
    );
}

/// A window someone follows keeps the room of a document it stops showing
/// for `LINGER`, so the follower reads where it went; with nobody following
/// it lets the room go at once.
#[test]
fn a_followed_window_lingers_where_it_left() {
    let mut owner = owner();
    let (left, went) = (scope(1, 2), scope(1, 3));
    let me = FollowTarget {
        profile: PresenceId::from_u128(1),
        window: owner.window,
    };
    let follower = presence_snapshot(
        left,
        vec![(
            7,
            8,
            presence_member(left, 2, 600, Some(("Ben", None))),
            Arc::new(Presence {
                following: Some(me),
                ..Presence::online()
            }),
        )],
    );
    ready_room(&mut owner, left, follower);
    ready_room(&mut owner, went, DocumentSnapshot::empty(went));
    assert_eq!(owner.own_target(left), Some(me));
    assert_eq!(owner.followers().len(), 1);
    let now = Instant::now();
    let held = owner.with_lingering(HashSet::from([went]), now);
    assert_eq!(held, HashSet::from([left, went]));
    let later = owner.with_lingering(HashSet::from([went]), now + LINGER);
    assert_eq!(later, HashSet::from([went]), "only for a moment");

    let mut alone = self::owner();
    ready_room(&mut alone, left, DocumentSnapshot::empty(left));
    assert_eq!(
        alone.with_lingering(HashSet::from([went]), now),
        HashSet::from([went])
    );
}

/// The follower finds the target by its Profile and window, preferring the
/// room the target says it looks at; another member's window, or the same
/// member's other window, is not the target.
#[test]
fn the_target_is_found_by_profile_and_window() {
    let mut owner = owner();
    let (here, there) = (scope(1, 2), scope(1, 3));
    let target = FollowTarget {
        profile: PresenceId::from_u128(2),
        window: PresenceId::from_u128(600),
    };
    let looking = Arc::new(Presence {
        view: View::Here {
            top: PresenceId::from_u128(42),
            offset: 0,
        },
        ..Presence::online()
    });
    ready_room(
        &mut owner,
        here,
        presence_snapshot(
            here,
            vec![
                (
                    7,
                    8,
                    presence_member(here, 2, 600, None),
                    Arc::new(Presence {
                        view: View::Elsewhere {
                            document: there.document,
                        },
                        ..Presence::online()
                    }),
                ),
                // The same member's other window, looking right here.
                (7, 9, presence_member(here, 2, 601, None), looking.clone()),
            ],
        ),
    );
    ready_room(
        &mut owner,
        there,
        presence_snapshot(
            there,
            vec![(7, 10, presence_member(there, 2, 600, None), looking)],
        ),
    );
    let (room, peer) = owner.locate(target).unwrap();
    assert_eq!(room, there);
    assert_eq!(peer.metadata().window, target.window);
    assert!(
        owner
            .locate(FollowTarget {
                profile: PresenceId::from_u128(3),
                window: target.window
            })
            .is_none()
    );
}

/// REVIEW (adversarial): whom a window follows is "said in every room",
/// rooms of other workspaces included. Ben is a member of workspace 1 only;
/// following him there tells the members of workspace 9, room by room, the
/// Profile id and window id of a person they may not know, and that this
/// member follows him. Neither Store looks at the follow target. Only the
/// rooms of the target's own workspace should carry it.
#[test]
fn review_whom_a_window_follows_stays_in_the_targets_workspace() {
    let mut owner = owner();
    let (looked, other) = (scope(1, 2), scope(9, 4));
    let ben = FollowTarget {
        profile: PresenceId::from_u128(2),
        window: PresenceId::from_u128(600),
    };
    let peers = presence_snapshot(
        looked,
        vec![(
            7,
            8,
            presence_member(looked, 2, 600, Some(("Ben", None))),
            Arc::new(Presence::online()),
        )],
    );
    ready_room(&mut owner, looked, peers);
    ready_room(&mut owner, other, DocumentSnapshot::empty(other));
    look_at(&mut owner, Some(looked), ViewDisposition::AcceptedDocument);
    owner.set_following(Some(ben));
    assert_eq!(
        queued(&owner, other).unwrap().following,
        None,
        "a room of another workspace was told whom this window follows"
    );
}

/// REVIEW (adversarial): the window's Store client changes (another
/// workspace or another Profile in the same window: `replace_owner`), and
/// the new owner keeps saying it follows the old target. Under another
/// Profile that ties the two identities together for everyone in the new
/// Profile's rooms.
#[test]
fn review_a_new_owner_does_not_inherit_whom_the_old_one_followed() {
    let mut owner = owner();
    owner.set_following(Some(FollowTarget {
        profile: PresenceId::from_u128(2),
        window: PresenceId::from_u128(600),
    }));
    owner.replace_owner();
    assert_eq!(
        owner.following, None,
        "the following survived the change of Store client"
    );
}

/// W17: a canvas's camera goes out in whole canvas units and thousandths of
/// zoom, and a value that is not a number never reaches the wire as one.
#[test]
fn a_canvas_camera_is_published_in_canvas_units() {
    assert_eq!(
        wire_view(ViewPlace::Canvas(CanvasCamera {
            center_x: 10.6,
            center_y: -3_000_000.4,
            zoom: 1.25,
        })),
        View::Canvas {
            center_x: 11,
            center_y: -3_000_000,
            zoom: 1250,
        }
    );
    assert_eq!(
        wire_view(ViewPlace::Canvas(CanvasCamera {
            center_x: f64::NAN,
            center_y: f64::INFINITY,
            zoom: f64::NAN,
        })),
        View::Canvas {
            center_x: 0,
            center_y: 0,
            zoom: CANVAS_ZOOM_ONE,
        }
    );
    let View::Canvas { zoom, .. } = wire_view(ViewPlace::Canvas(CanvasCamera {
        center_x: 0.0,
        center_y: 0.0,
        zoom: 0.0,
    })) else {
        unreachable!()
    };
    assert_eq!(zoom, CANVAS_ZOOM_ONE, "a zero zoom is no zoom");
}

/// W17: a pointer over a canvas goes out as a canvas point, only while the
/// window looks at that canvas; a page's pointer never stands beside a
/// canvas view, nor a canvas pointer beside a page. Undo `Pointer::fits` in
/// `extras` and a row pointer leaves beside a camera.
#[test]
fn a_canvas_pointer_goes_only_over_the_canvas() {
    let mut owner = owner();
    let room = scope(1, 2);
    ready_room(&mut owner, room, DocumentSnapshot::empty(room));
    look_at(&mut owner, Some(room), ViewDisposition::AcceptedDocument);
    owner.view = View::Canvas {
        center_x: 0,
        center_y: 0,
        zoom: CANVAS_ZOOM_ONE,
    };
    let start = Instant::now();
    published_here(&mut owner, room, start);
    owner.set_pointer(Some(room), Some(PointerAt::Canvas { x: 10.4, y: -2.6 }));
    assert_eq!(owner.pointer, Some(Pointer::Canvas { x: 10, y: -3 }));
    owner.on_timers(start + EXTRAS_SPACING);
    let sent = queued(&owner, room).expect("the pointer goes out");
    assert_eq!(sent.pointer, Some(Pointer::Canvas { x: 10, y: -3 }));
    assert!(sent.is_canvas());
    // A row pointer beside the camera is none.
    owner.pointer = Some(Pointer::Row {
        node: PresenceId::from_u128(42),
        x: 1,
        y: 1,
    });
    assert_eq!(owner.extras(room).pointer, None);
    // A canvas pointer beside a page is none.
    owner.view = View::Here {
        top: PresenceId::from_u128(42),
        offset: 0,
    };
    owner.pointer = Some(Pointer::Canvas { x: 1, y: 1 });
    assert_eq!(owner.extras(room).pointer, None);
    assert!(
        Extras {
            view: owner.view,
            pointer: owner.pointer,
            following: None,
            navigator: None,
        }
        .over(PresenceV1::OnlineOnly)
        .encode()
        .is_ok()
    );
}

/// W17: a member on a canvas is found there as on a page, before a room
/// that only says where they went.
#[test]
fn a_target_on_a_canvas_is_found_on_it() {
    let mut owner = owner();
    let (canvas, page) = (scope(1, 2), scope(1, 3));
    let on = |room: PresenceScope, view: View| {
        presence_snapshot(
            room,
            vec![(
                7,
                8,
                presence_member(room, 2, 600, None),
                Arc::new(Presence {
                    view,
                    ..Presence::online()
                }),
            )],
        )
    };
    ready_room(
        &mut owner,
        page,
        on(
            page,
            View::Elsewhere {
                document: canvas.document,
            },
        ),
    );
    ready_room(
        &mut owner,
        canvas,
        on(
            canvas,
            View::Canvas {
                center_x: 1,
                center_y: 2,
                zoom: 500,
            },
        ),
    );
    let (found, _) = owner
        .locate(FollowTarget {
            profile: PresenceId::from_u128(2),
            window: PresenceId::from_u128(600),
        })
        .expect("found");
    assert_eq!(found, canvas);
}

#[test]
fn surface_pointer_uses_the_focused_room_and_existing_privacy_controls() {
    let mut owner = owner();
    let room = scope(1, 2);
    ready_room(&mut owner, room, DocumentSnapshot::empty(room));
    look_at(&mut owner, Some(room), ViewDisposition::AcceptedDocument);
    owner.view = View::Here {
        top: PresenceId::from_u128(42),
        offset: 0,
    };
    owner.set_pointer(Some(room), Some(PointerAt::Surface { x: 0.25, y: 0.75 }));
    assert_eq!(owner.pointer, Some(Pointer::Surface { x: 16384, y: 49151 }));
    assert!(owner.extras(room).pointer.is_some());
    owner.set_pointer(
        Some(scope(1, 3)),
        Some(PointerAt::Surface { x: 0.5, y: 0.5 }),
    );
    assert_eq!(owner.pointer, None);
    owner.set_pointer(Some(room), Some(PointerAt::Surface { x: 0.5, y: 0.5 }));
    owner.set_pointer_shared(false);
    assert_eq!(owner.extras(room).pointer, None);
}

#[test]
fn navigator_change_republishes_without_a_document_or_scroll_change() {
    let mut owner = owner();
    let room = scope(1, 2);
    ready_room(&mut owner, room, DocumentSnapshot::empty(room));
    look_at(&mut owner, Some(room), ViewDisposition::AcceptedDocument);
    owner.view = View::Here {
        top: PresenceId::from_u128(42),
        offset: 0,
    };
    let at = Instant::now();
    published_here(&mut owner, room, at - EXTRAS_SPACING);
    owner.set_navigator(Some(Navigator::Tasks));
    assert_eq!(
        queued(&owner, room).unwrap().navigator,
        Some(Navigator::Tasks)
    );
    owner.set_navigator(Some(Navigator::Documents));
    owner.on_timers(at + EXTRAS_SPACING * 2);
    assert_eq!(
        queued(&owner, room).unwrap().navigator,
        Some(Navigator::Documents)
    );
    for view in [
        View::Away,
        View::Unstated,
        View::Elsewhere {
            document: PresenceId::from_u128(3),
        },
    ] {
        owner.view = view;
        assert_eq!(
            owner.extras(room).over(PresenceV1::OnlineOnly).navigator,
            None
        );
    }
    assert_eq!(away_state(scope(1, 3), Some(room), None).navigator, None);
}

#[test]
fn workspace_presence_keeps_follow_target_across_tasks_and_document_navigation() {
    use crate::presence::follow::{FollowStep, follow_step};
    let mut owner = owner();
    let (workspace, old, next) = (scope(1, 100), scope(1, 2), scope(1, 3));
    owner.workspace_room = Some(workspace);
    let target = FollowTarget {
        profile: PresenceId::from_u128(2),
        window: PresenceId::from_u128(600),
    };
    let peers = |room, view| {
        presence_snapshot(
            room,
            vec![(
                7,
                8,
                presence_member(room, 2, 600, None),
                Arc::new(Presence {
                    view,
                    ..Presence::online()
                }),
            )],
        )
    };
    ready_room(
        &mut owner,
        old,
        peers(
            old,
            View::Here {
                top: PresenceId::from_u128(42),
                offset: 0,
            },
        ),
    );
    ready_room(&mut owner, workspace, peers(workspace, View::Away));
    // A Tasks page is not a disconnected person, and an old room must not win.
    assert!(owner.locate(target).is_some());
    assert_eq!(
        follow_step(&owner, target, Some(old), |_, _| true),
        FollowStep::Unreachable
    );
    ready_room(
        &mut owner,
        workspace,
        peers(
            workspace,
            View::Elsewhere {
                document: next.document,
            },
        ),
    );
    assert_eq!(
        follow_step(&owner, target, Some(old), |_, _| true),
        FollowStep::Open(DocumentId::from_uuid(next.document))
    );
    ready_room(
        &mut owner,
        next,
        peers(
            next,
            View::Here {
                top: PresenceId::from_u128(43),
                offset: 10,
            },
        ),
    );
    assert!(matches!(
        follow_step(&owner, target, Some(next), |_, _| true),
        FollowStep::Go(_)
    ));
    // Private/unavailable destinations are not silently opened.
    assert_eq!(
        follow_step(&owner, target, Some(old), |_, _| false),
        FollowStep::Unreachable
    );
}

#[test]
fn changing_document_focus_keeps_workspace_online_after_the_privacy_reset() {
    let mut owner = owner();
    let (workspace, page) = (scope(1, 100), scope(1, 2));
    owner.workspace_room = Some(workspace);
    ready_room(&mut owner, workspace, DocumentSnapshot::empty(workspace));
    ready_room(&mut owner, page, DocumentSnapshot::empty(page));
    look_at(&mut owner, Some(page), ViewDisposition::AcceptedDocument);
    assert_eq!(
        queued(&owner, workspace).unwrap().view,
        View::Elsewhere {
            document: page.document
        }
    );
    owner.deferred.clear();
    look_at(&mut owner, None, ViewDisposition::Unsupported);
    let online = queued(&owner, workspace).expect("workspace remains online");
    assert_eq!(online.view, View::Away);
    assert_eq!(online.selection, PresenceV1::OnlineOnly);
    assert_eq!(online.pointer, None);
    assert_eq!(online.navigator, None);
}

#[test]
fn task_lists_publish_only_in_the_workspace_room_and_retire_on_private_navigation() {
    let mut owner = owner();
    let (workspace, page, foreign) = (scope(1, 100), scope(1, 2), scope(2, 100));
    owner.workspace_room = Some(workspace);
    for room in [workspace, page, foreign] {
        ready_room(&mut owner, room, DocumentSnapshot::empty(room));
    }
    look_at(&mut owner, None, ViewDisposition::Unsupported);
    for list in [PresenceId::from_u128(20), PresenceId::from_u128(21)] {
        owner.focus_task_list(1, workspace, list);
        assert_eq!(
            queued(&owner, workspace).unwrap().view,
            View::TaskList { list }
        );
        for room in [page, foreign] {
            assert_eq!(queued(&owner, room).unwrap().view, View::Away);
        }
        let privacy = owner.privacy.load(Ordering::Acquire);
        owner.focus_task_list(1, workspace, list);
        assert_eq!(
            owner.privacy.load(Ordering::Acquire),
            privacy,
            "settled frames do not reset presence"
        );
    }
    look_at(&mut owner, None, ViewDisposition::Unsupported);
    assert_eq!(queued(&owner, workspace).unwrap().view, View::Away);
    owner.focus_task_list(1, foreign, PresenceId::from_u128(20));
    assert!(owner.task_view.is_none());
    owner.focus_task_list(1, workspace, PresenceId::from_u128(20));
    look_at(&mut owner, None, ViewDisposition::PrivateRecovery);
    assert!(owner.task_view.is_none());
    look_at(&mut owner, Some(page), ViewDisposition::AcceptedDocument);
    assert_eq!(
        queued(&owner, workspace).unwrap().view,
        View::Elsewhere {
            document: page.document
        }
    );
}

#[test]
fn task_list_in_workspace_presence_wins_over_an_old_document_anchor() {
    use crate::presence::follow::{FollowStep, follow_step};
    let mut owner = owner();
    let (workspace, page) = (scope(1, 100), scope(1, 2));
    owner.workspace_room = Some(workspace);
    let target = FollowTarget {
        profile: PresenceId::from_u128(2),
        window: PresenceId::from_u128(600),
    };
    let list = koru_core::ids::ListId::new();
    for (room, view) in [
        (
            page,
            View::Here {
                top: PresenceId::from_u128(42),
                offset: 0,
            },
        ),
        (
            workspace,
            View::TaskList {
                list: list.as_uuid(),
            },
        ),
    ] {
        ready_room(
            &mut owner,
            room,
            presence_snapshot(
                room,
                vec![(
                    7,
                    8,
                    presence_member(room, 2, 600, None),
                    Arc::new(Presence {
                        view,
                        ..Presence::online()
                    }),
                )],
            ),
        );
    }
    assert_eq!(
        follow_step(&owner, target, Some(page), |_, _| panic!(
            "a list is not a document"
        )),
        FollowStep::TaskList {
            room: workspace,
            list
        }
    );
}

#[test]
fn built_in_task_views_replace_each_other_without_document_rooms() {
    let mut owner = owner();
    let (workspace, page) = (scope(1, 100), scope(1, 2));
    owner.workspace_room = Some(workspace);
    for room in [workspace, page] {
        ready_room(&mut owner, room, DocumentSnapshot::empty(room));
    }
    for bucket in [
        super::super::TaskBucket::Today,
        super::super::TaskBucket::Next,
        super::super::TaskBucket::Upcoming,
        super::super::TaskBucket::Later,
        super::super::TaskBucket::Completed,
    ] {
        owner.focus_task_bucket(1, workspace, bucket);
        let state = queued(&owner, workspace).unwrap();
        assert_eq!(state.view, View::TaskBucket { bucket });
        assert_eq!(state.selection, PresenceV1::OnlineOnly);
        assert_eq!(queued(&owner, page).unwrap().view, View::Away);
    }
}

#[test]
fn sidebar_navigation_is_shared_without_private_chat_content() {
    let mut owner = owner();
    let (workspace, page) = (scope(1, 100), scope(1, 2));
    owner.workspace_room = Some(workspace);
    for room in [workspace, page] {
        ready_room(&mut owner, room, DocumentSnapshot::empty(room));
    }
    look_at(&mut owner, None, ViewDisposition::Unsupported);
    for navigator in [Navigator::Chats, Navigator::Documents] {
        owner.set_navigator(Some(navigator));
        let state = queued(&owner, workspace).unwrap();
        assert_eq!(state.view, View::Away);
        assert_eq!(state.navigator, Some(navigator));
        assert_eq!(state.selection, PresenceV1::OnlineOnly);
        assert_eq!(state.pointer, None);
        assert_eq!(queued(&owner, page).unwrap().navigator, None);
    }
    look_at(&mut owner, None, ViewDisposition::PrivateRecovery);
    assert_eq!(queued(&owner, workspace).unwrap().navigator, None);
    look_at(&mut owner, Some(page), ViewDisposition::AcceptedDocument);
    assert_eq!(
        queued(&owner, workspace).unwrap().view,
        View::Elsewhere {
            document: page.document
        }
    );
}

#[test]
fn sidebar_pointer_uses_workspace_room_coalesces_and_withdraws_immediately() {
    let mut owner = owner();
    let workspace = scope(1, 50);
    let document = scope(1, 2);
    ready_room(&mut owner, workspace, DocumentSnapshot::empty(workspace));
    ready_room(&mut owner, document, DocumentSnapshot::empty(document));
    owner.workspace_room = Some(workspace);
    look_at(
        &mut owner,
        Some(document),
        ViewDisposition::AcceptedDocument,
    );
    owner.view = View::Here {
        top: PresenceId::from_u128(42),
        offset: 0,
    };
    let pointer = |x| PointerAt::Sidebar {
        navigator: Navigator::Documents,
        node: None,
        x,
        y: 0.5,
    };
    owner.set_pointer(Some(document), Some(pointer(0.25)));
    assert!(
        owner.pointer.is_none(),
        "sidebar only belongs to the workspace room"
    );
    owner.set_pointer(Some(workspace), Some(pointer(0.25)));
    let first = owner.sidebar_pointer.unwrap();
    assert_eq!(queued(&owner, workspace).unwrap().pointer, Some(first));
    assert!(
        owner.extras(document).pointer.is_none(),
        "never duplicate sidebar motion into a document"
    );
    let now = Instant::now();
    owner.last_sidebar_queued = Some(now);
    owner.set_pointer(Some(workspace), Some(pointer(0.75)));
    assert_eq!(owner.sidebar_pointer, Some(first), "motion coalesces");
    owner.on_timers(now + EXTRAS_SPACING * 2);
    assert_ne!(owner.sidebar_pointer, Some(first));
    owner.set_pointer_shared(false);
    assert_eq!(queued(&owner, workspace).unwrap().pointer, None);
    assert_eq!(owner.sidebar_due, None);
}

#[test]
fn media_and_tasks_keep_the_actual_sidebar_and_never_publish_document_selections() {
    let mut owner = owner();
    let (workspace, page) = (scope(1, 100), scope(1, 2));
    owner.workspace_room = Some(workspace);
    for room in [workspace, page] {
        ready_room(&mut owner, room, DocumentSnapshot::empty(room));
    }
    for node in [None, Some(PresenceId::from_u128(33))] {
        owner.focus_media(1, workspace, page.document, node);
        owner.set_navigator(Some(Navigator::Files));
        let state = queued(&owner, workspace).unwrap();
        assert_eq!(
            state.view,
            View::Media {
                document: page.document,
                node
            }
        );
        assert_eq!(state.navigator, Some(Navigator::Files));
        assert_eq!(state.selection, PresenceV1::OnlineOnly);
        assert_eq!(queued(&owner, page).unwrap().view, View::Away);
    }
    owner.focus_task_bucket(1, workspace, super::super::TaskBucket::Upcoming);
    owner.set_navigator(Some(Navigator::Files));
    assert_eq!(
        queued(&owner, workspace).unwrap().navigator,
        Some(Navigator::Files)
    );
    look_at(&mut owner, None, ViewDisposition::PrivateRecovery);
    assert_eq!(queued(&owner, workspace).unwrap().view, View::Away);
}

#[test]
fn workspace_surface_camera_and_pointer_coalesce_and_clear_at_privacy_boundary() {
    let mut owner = owner();
    let workspace = scope(1, 100);
    owner.workspace_room = Some(workspace);
    ready_room(&mut owner, workspace, DocumentSnapshot::empty(workspace));
    owner.focus_media(1, workspace, PresenceId::from_u128(2), None);
    let camera = SurfaceViewport::Media {
        x: 500_000,
        y: 700_000,
        zoom: 4770,
    };
    owner.set_surface_viewport(Some(camera));
    owner.set_pointer(Some(workspace), Some(PointerAt::Media { x: 0.6, y: 0.7 }));
    owner.on_timers(Instant::now() + EXTRAS_SPACING * 2);
    let state = queued(&owner, workspace).unwrap();
    assert_eq!(state.viewport, Some(camera));
    assert!(matches!(state.pointer, Some(Pointer::Media { .. })));
    assert_eq!(state.selection, PresenceV1::OnlineOnly);
    owner.set_surface_viewport(Some(SurfaceViewport::Media {
        x: 600_000,
        y: 700_000,
        zoom: 4770,
    }));
    owner.set_pointer(None, None);
    assert_eq!(queued(&owner, workspace).unwrap().pointer, None);
    look_at(&mut owner, None, ViewDisposition::PrivateRecovery);
    let state = queued(&owner, workspace).unwrap();
    assert_eq!(state.viewport, None);
    assert_eq!(state.pointer, None);
}

#[test]
fn task_caret_coalesces_and_withdraws_immediately_when_editing_ends() {
    let mut owner = owner();
    let workspace = scope(1, 100);
    owner.workspace_room = Some(workspace);
    ready_room(&mut owner, workspace, DocumentSnapshot::empty(workspace));
    owner.focus_task_bucket(1, workspace, super::super::TaskBucket::Today);
    let first = TaskCaret {
        task: None,
        x: 100_000,
    };
    owner.set_task_caret(Some(first.clone()));
    owner.on_timers(Instant::now() + EXTRAS_SPACING * 2);
    assert_eq!(
        queued(&owner, workspace).unwrap().task_caret,
        Some(first.clone())
    );
    owner.set_task_caret(Some(TaskCaret {
        task: None,
        x: 200_000,
    }));
    assert_eq!(queued(&owner, workspace).unwrap().task_caret, Some(first));
    owner.set_task_caret(None);
    assert!(queued(&owner, workspace).unwrap().task_caret.is_none());
    owner.set_task_caret(Some(TaskCaret {
        task: None,
        x: 300_000,
    }));
    owner.on_timers(Instant::now() + EXTRAS_SPACING * 4);
    assert!(queued(&owner, workspace).unwrap().task_caret.is_some());
    look_at(&mut owner, None, ViewDisposition::PrivateRecovery);
    assert!(queued(&owner, workspace).unwrap().task_caret.is_none());
}
