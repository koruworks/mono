// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::presence::{CanvasCamera, ViewAnchor};
use koru_core::NodeId;
use koru_store_core::presence::PresenceId;

fn scope(workspace: u128, document: u128) -> PresenceScope {
    PresenceScope {
        workspace: PresenceId::from_u128(workspace),
        document: PresenceId::from_u128(document),
    }
}

/// The target's view in the follower's focused document scrolls it; the
/// same view in another of the follower's rooms opens that document first.
#[test]
fn a_view_here_scrolls_or_opens() {
    let here = View::Here {
        top: PresenceId::from_u128(9),
        offset: -12,
    };
    assert_eq!(
        step_for(scope(1, 2), here, Some(scope(1, 2)), |_, _| true),
        FollowStep::Go(ViewPlace::Page(ViewAnchor {
            node: NodeId::from_uuid(PresenceId::from_u128(9)),
            offset: -12.0
        }))
    );
    assert_eq!(
        step_for(scope(1, 2), here, Some(scope(1, 3)), |_, _| true),
        FollowStep::Open(DocumentId::from_uuid(PresenceId::from_u128(2)))
    );
}

/// A document the follower's own workspace does not list (or cannot read)
/// is never opened: the follower stays and is told it cannot follow there.
#[test]
fn a_document_the_follower_does_not_list_is_never_opened() {
    let elsewhere = View::Elsewhere {
        document: PresenceId::from_u128(5),
    };
    let listed = |room: PresenceScope, document: DocumentId| {
        room.workspace == PresenceId::from_u128(1)
            && document != DocumentId::from_uuid(PresenceId::from_u128(5))
    };
    assert_eq!(
        step_for(scope(1, 2), elsewhere, Some(scope(1, 2)), listed),
        FollowStep::Unreachable
    );
    assert_eq!(
        step_for(
            scope(1, 2),
            View::Elsewhere {
                document: PresenceId::from_u128(6)
            },
            Some(scope(1, 2)),
            listed
        ),
        FollowStep::Open(DocumentId::from_uuid(PresenceId::from_u128(6)))
    );
    // A room of a workspace the follower is not on lists nothing.
    assert_eq!(
        step_for(
            scope(7, 2),
            View::Elsewhere {
                document: PresenceId::from_u128(6)
            },
            None,
            listed
        ),
        FollowStep::Unreachable
    );
}

/// "Away" names nothing and moves nothing; a build that says nothing about
/// its view leaves the follower where they are; already being where the
/// target went is no new step.
#[test]
fn away_unstated_and_arrived_stay_put() {
    assert_eq!(
        step_for(scope(1, 2), View::Away, Some(scope(1, 2)), |_, _| true),
        FollowStep::Unreachable
    );
    assert_eq!(
        step_for(scope(1, 2), View::Unstated, Some(scope(1, 2)), |_, _| true),
        FollowStep::Stay
    );
    assert_eq!(
        step_for(
            scope(1, 2),
            View::Elsewhere {
                document: PresenceId::from_u128(3)
            },
            Some(scope(1, 3)),
            |_, _| true
        ),
        FollowStep::Stay
    );
}

/// W17: a canvas camera in the follower's focused room moves its camera, in
/// canvas units and as a zoom factor; in another of its rooms it opens the
/// canvas first; a canvas the follower does not list is never opened.
#[test]
fn a_canvas_view_moves_the_camera_or_opens() {
    let canvas = View::Canvas {
        center_x: -40,
        center_y: 900,
        zoom: 2500,
    };
    assert_eq!(
        step_for(scope(1, 2), canvas, Some(scope(1, 2)), |_, _| true),
        FollowStep::Go(ViewPlace::Canvas(CanvasCamera {
            center_x: -40.0,
            center_y: 900.0,
            zoom: 2.5,
        }))
    );
    assert_eq!(
        step_for(scope(1, 2), canvas, Some(scope(1, 3)), |_, _| true),
        FollowStep::Open(DocumentId::from_uuid(PresenceId::from_u128(2)))
    );
    assert_eq!(
        step_for(scope(1, 2), canvas, None, |_, _| false),
        FollowStep::Unreachable
    );
}
