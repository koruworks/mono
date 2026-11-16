// SPDX-License-Identifier: MPL-2.0

//! **Following another member's window** (package W16): what the follower's
//! own view should do next, from what this window's presence rooms say about
//! the target. A view matter only: nothing here reads, opens or writes a
//! document, and nothing decides what the follower may read. The host opens
//! a document only through its ordinary navigation, and only one it lists in
//! the same workspace; everything else leaves the follower where they are.
//!
//! **The seam for other views (W17).** A target is followed by what its
//! payload says ([`View`]), turned here into a [`ViewPlace`]: the place in
//! the view's own terms that the follower's view adapter is asked to go to.
//! Another kind of view adds its own arm to the payload and to [`ViewPlace`];
//! a view that cannot be followed says "away" and the follower is told so,
//! never shown where.

use super::{FollowTarget, PresenceScope, View, ViewAnchor, ViewPlace, WindowPresence};
use koru_core::{DocumentId, NodeId};

/// What the follower's view does next.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FollowStep {
    /// Nothing new: the target says nothing more, or the follower is
    /// already where it says.
    Stay,
    /// Move the focused view of the target's document to this place: for a
    /// page, the top of the anchor's row `offset` logical pixels above the
    /// viewport's top. The view's adapter applies it, or ignores a place of
    /// another kind of view.
    Go(ViewPlace),
    /// Go to this document, which the follower's own workspace lists.
    Open(DocumentId),
    /// The target looks somewhere the follower cannot follow: a document the
    /// follower does not have, another workspace, a private view. Nothing
    /// about the place is known here.
    Unreachable,
    /// The target is in none of this window's rooms (it closed the document,
    /// disconnected, or left the workspace).
    Lost,
}

/// The next step for following `target`. `focused` is the room of the
/// follower's focused view, if it shows a shared document; `listed` answers
/// whether the follower's own workspace lists a document of a room's
/// workspace and the follower can read it.
pub fn follow_step(
    owner: &WindowPresence,
    target: FollowTarget,
    focused: Option<PresenceScope>,
    listed: impl Fn(PresenceScope, DocumentId) -> bool,
) -> FollowStep {
    let Some((scope, peer)) = owner.locate(target) else {
        return FollowStep::Lost;
    };
    step_for(scope, peer.state().view, focused, listed)
}

fn step_for(
    scope: PresenceScope,
    view: View,
    focused: Option<PresenceScope>,
    listed: impl Fn(PresenceScope, DocumentId) -> bool,
) -> FollowStep {
    match view {
        View::Here { top, offset } => {
            if focused == Some(scope) {
                FollowStep::Go(ViewPlace::Page(ViewAnchor {
                    node: NodeId::from_uuid(top),
                    offset: offset as f32,
                }))
            } else if listed(scope, DocumentId::from_uuid(scope.document)) {
                FollowStep::Open(DocumentId::from_uuid(scope.document))
            } else {
                FollowStep::Unreachable
            }
        }
        View::Elsewhere { document } => {
            if focused.is_some_and(|focused| {
                focused.workspace == scope.workspace && focused.document == document
            }) {
                // Already there; its room will say where it looks.
                FollowStep::Stay
            } else if listed(scope, DocumentId::from_uuid(document)) {
                FollowStep::Open(DocumentId::from_uuid(document))
            } else {
                FollowStep::Unreachable
            }
        }
        // Until the canvas has its view adapter (W17), a member on one is
        // somewhere this window cannot follow.
        View::Away | View::Canvas { .. } => FollowStep::Unreachable,
        View::Unstated => FollowStep::Stay,
    }
}

#[cfg(test)]
mod tests;
