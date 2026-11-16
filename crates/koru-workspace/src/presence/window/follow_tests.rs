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
        Pointer::Canvas { .. } => None,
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
