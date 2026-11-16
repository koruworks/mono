// SPDX-License-Identifier: MPL-2.0

//! Presence on a live session (package W12): this device's windows' carets
//! and selections to the peer, and the peer's to this device's windows,
//! through the Store's presence hub (`koru_store_api::presence`).
//!
//! **The wire.** One frame kind, Live1 kind 12, exactly the frozen
//! `LiveObservation`: `01 12 01 0C | document 16 | window 16 | subscription 16
//! | op 1 | sequence u64 | privacy u64 | length u16 | payload`, big-endian,
//! at most 71 + 16,384 bytes. Op 1 Admit (sequence, privacy and length 0),
//! 2 Update (a `PresenceV1` payload), 3 Clear (a newer privacy, no payload),
//! 4 Retire (no payload). The receiver adds the actor, generation, endpoint
//! and name from the session and its own governance; the frame names none of
//! them, so it cannot speak for another member.
//!
//! **Older peers.** A build without presence decodes kind 12 as malformed,
//! ends the session and bars the pair. So nothing of kind 12 is sent until
//! the peer has shown it understands presence: by sending [`capability`]
//! (a `ResourceHave` naming the reserved document id `00..00 0C 01`, version
//! nibble 0 so no generated id is ever it, which an older build ignores as a
//! Have for a document it does not hold) or a kind-12 frame of its own.
//!
//! **Its own place.** Presence has its own sending slot, paced at
//! `SEND_SPACING`, its own flood limit on receipt, and no Store turn on
//! receipt. It never takes membership's or content's slot, back-off, budget
//! or judging place, and a frame it refuses never ends the session: an
//! ephemeral caret is not worth a membership notice.

use koru_store_api::presence::{LivePublisher, LiveQueue, RemotePresence, SEND_SPACING};
use koru_store_core::collaboration::{Actor, Authority, Generation, MemberProfile};
use koru_store_core::presence::envelope::LIVE_PREFIX;
use koru_store_core::service::CollaboratorIdentity;
use koru_store_core::{DocumentId, WorkspaceId};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

#[cfg(test)]
mod tests;

/// How often the peer's quiet sources are looked at.
const EXPIRY_CHECK: Duration = Duration::from_secs(20);

/// "This side understands presence v1": `ResourceHave` (kind 8) for
/// the reserved id `00..00 0C 01` (frame kind 12, presence version 1),
/// asking for a whole snapshot (mode 2, no clock). 23 bytes:
/// `01 12 01 08 | 00 x14 0C 01 | 02 | 00 00`.
pub(in crate::daemon) fn capability() -> Vec<u8> {
    STATEMENT.to_vec()
}

/// [`capability`]'s bytes; its test checks they are the Have's encoding.
const STATEMENT: [u8; 23] = [
    0x01, 0x12, 0x01, 0x08, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x0c, 0x01, 0x02, 0x00, 0x00,
];

/// One session's presence, beside its publisher (kept apart so the loop can
/// await the publisher while it reads this).
pub(super) struct Session {
    remote: RemotePresence,
    queue: LiveQueue,
    /// The capability statement is still to go out (first, once).
    announce: bool,
    peer_understands: bool,
    next_at: Instant,
    expire_at: Instant,
}

/// The peer's name and color as this side's governance states them.
fn member_of(
    identity: &CollaboratorIdentity,
    profile: koru_store_core::ProfileId,
    authority: &dyn Authority,
) -> Option<MemberProfile> {
    let view = identity
        .governance()
        .project(authority)
        .ok()?
        .member_views()
        .into_iter()
        .find(|view| view.profile == profile)?;
    let member = MemberProfile {
        name: view.name?,
        color: view.color,
    };
    member.validate().ok().map(|_| member)
}

impl Session {
    /// For a session that reached Ready with `peer` at `generation`, at
    /// `endpoint`. The peer's name is read from `identity`'s cut once, off
    /// the async thread.
    pub(super) async fn start(
        state: &std::sync::Weak<koru_store_api::AppState>,
        workspace: WorkspaceId,
        peer: &Actor,
        generation: Generation,
        endpoint: [u8; 32],
        identity: Arc<CollaboratorIdentity>,
    ) -> (Self, Option<LivePublisher>) {
        let (hub, member) = match state.upgrade() {
            Some(state) => {
                let hub = state.presence.clone();
                let authority = state.collaboration_authority();
                let profile = peer.profile;
                let member = match authority {
                    Some(authority) => tokio::task::spawn_blocking(move || {
                        member_of(&identity, profile, authority.as_ref())
                    })
                    .await
                    .ok()
                    .flatten(),
                    None => None,
                };
                (hub, member)
            }
            None => (koru_store_api::presence::Hub::new(), None),
        };
        let publisher = state
            .upgrade()
            .map(|_| LivePublisher::new(hub.clone(), workspace));
        let now = Instant::now();
        (
            Self {
                remote: RemotePresence::new(
                    hub,
                    workspace,
                    peer.clone(),
                    generation,
                    endpoint,
                    member,
                ),
                queue: LiveQueue::default(),
                announce: true,
                peer_understands: false,
                next_at: now,
                expire_at: now + EXPIRY_CHECK,
            },
            publisher,
        )
    }

    /// Frames the publisher produced, for the peer. Only once it understands.
    pub(super) fn queue(
        &mut self,
        frames: Vec<koru_store_core::presence::envelope::LiveObservation>,
        publisher: &mut LivePublisher,
    ) {
        if !self.queue.push(frames) {
            self.queue.clear();
            self.queue.push(publisher.resync());
        }
    }

    /// The next frame to send now, if its time has come.
    pub(super) fn due(&mut self) -> Option<Vec<u8>> {
        let now = Instant::now();
        if now >= self.expire_at {
            self.expire_at = now + EXPIRY_CHECK;
            self.remote.expire(now.into_std());
        }
        if now < self.next_at {
            return None;
        }
        let frame = if self.announce {
            self.announce = false;
            Some(capability())
        } else {
            self.queue.pop()
        }?;
        self.next_at = now + SEND_SPACING;
        Some(frame)
    }

    /// Whether a frame is waiting for its time.
    pub(super) fn waiting(&self) -> bool {
        self.announce || !self.queue.is_empty()
    }

    pub(super) fn send_at(&self) -> Instant {
        self.next_at
    }

    /// A frame from the peer, if it is presence's: `Some(true)` when it was
    /// taken (a valid frame: it renews the session's liveness), `Some(false)`
    /// when it was refused (it changes nothing, and never ends the session),
    /// `None` when it is not presence's. `current` says whether the peer is
    /// still the member this session proved; `holds` whether this side holds
    /// a document presence may name.
    pub(super) fn incoming(
        &mut self,
        bytes: &[u8],
        publisher: Option<&mut LivePublisher>,
        current: impl FnOnce() -> bool,
        holds: impl Fn(DocumentId) -> bool,
    ) -> Option<bool> {
        let statement = bytes == STATEMENT;
        if !statement && bytes.get(..LIVE_PREFIX.len()) != Some(&LIVE_PREFIX[..]) {
            return None;
        }
        if !self.peer_understands {
            self.peer_understands = true;
            if let Some(publisher) = publisher {
                let frames = publisher.enable();
                self.queue(frames, publisher);
            }
        }
        if statement {
            return Some(true);
        }
        if !current() {
            return Some(false);
        }
        match self.remote.receive(bytes, std::time::Instant::now(), holds) {
            Ok(()) => Some(true),
            Err(refused) => {
                tracing::debug!(?refused, "a peer's presence frame was refused");
                Some(false)
            }
        }
    }
}
