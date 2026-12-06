// SPDX-License-Identifier: MPL-2.0

//! Presence on a live session (package W12): this device's windows' carets
//! and selections to the peer, and the peer's to this device's windows,
//! through the Store's presence hub (`koru_store_api::presence`).
//!
//! **The wire.** One frame kind, Live1 kind 11, exactly the frozen
//! `LiveObservation`: `01 12 01 0B | document 16 | window 16 | subscription 16
//! | op 1 | sequence u64 | privacy u64 | length u16 | payload`, big-endian,
//! at most 71 + 16,384 bytes. Op 1 Admit (sequence, privacy and length 0),
//! 2 Update (a `Presence` payload), 3 Clear (a newer privacy, no payload),
//! 4 Retire (no payload). The receiver adds the actor, generation, endpoint
//! and name from the session and its own governance; the frame names none of
//! them, so it cannot speak for another member.
//!
//! **Older peers.** A build without presence decodes kind 11 as malformed,
//! ends the session and bars the pair. So nothing of kind 11 is sent until
//! the peer has shown it understands presence: by sending [`capability`]
//! (a `ResourceHave` naming the reserved document id `00..00 0C 01`, version
//! nibble 0 so no generated id is ever it, which an older build ignores as a
//! Have for a document it does not hold) or a kind-11 frame of its own.
//!
//! **Peers without following (W16).** The payload's version 2 adds where a
//! window looks, its mouse pointer and whom it follows. A build before it
//! refuses a version-2 payload whole (the frame is dropped, the session
//! lives), so its carets would freeze. Each side therefore states, before
//! the presence statement, that it reads version 2 ([`view_capability`],
//! the reserved id `00..00 0C 02`); a peer that has not is sent every Update
//! cut to the first rung, which it reads as before. A view naming a document
//! this side does not hold arrives as "away", naming nothing.
//!
//! **Peers without the canvas (W17).** The payload's version 3 adds where a
//! window looks on a canvas (its camera) and a pointer in canvas
//! coordinates. A build of W16 refuses a version-3 payload whole, so each
//! side states, before the view statement, that it reads version 3
//! ([`canvas_capability`], the reserved id `00..00 0C 03`); a peer that has
//! not is sent a member on a canvas as "away", with no pointer, which it
//! reads as before. The camera names no document, so nothing of it is
//! checked against what this side holds; whom the member follows is checked
//! as for every other state.
//!
//! **Its own place.** Presence has its own sending slot, paced at
//! `SEND_SPACING`, its own flood limit on receipt, and no Store turn on
//! receipt. It never takes content's slot, back-off, budget or judging
//! place, and a frame it refuses never ends the session: an ephemeral caret
//! is not worth ending one.

use koru_store_api::presence::{LivePublisher, LiveQueue, RemotePresence, SEND_SPACING};
use koru_store_core::collaboration::{Actor, Authority, Generation, MemberProfile};
use koru_store_core::presence::envelope::LIVE_PREFIX;
use koru_store_core::service::CollaboratorIdentity;
use koru_store_core::{DocumentId, WorkspaceId};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

#[cfg(test)]
mod tests;

/// How often the peer's quiet sources are looked at.
const EXPIRY_CHECK: Duration = Duration::from_secs(20);

/// A frame the session's read fence refused (the governance moved under the
/// session; the next roster replaces its read) is followed up after this
/// long: a statement sent again, presence resynced (W18).
const REFUSED_RETRY: Duration = Duration::from_secs(1);

/// How many times a session follows up a refused frame. A fence that does
/// not come back ends the session through the other slots meanwhile.
const REFUSED_RETRIES: usize = 20;

/// "This side understands presence v1": `ResourceHave` (kind 7) for
/// the reserved id `00..00 0C 01` (presence version 1; the id is a name,
/// fixed when presence was frame kind 12, and no frame kind), asking for a
/// whole snapshot (mode 2, no clock). 23 bytes:
/// `01 12 01 07 | 00 x14 0C 01 | 02 | 00 00`.
pub(in crate::daemon) fn capability() -> Vec<u8> {
    STATEMENT.to_vec()
}

/// [`capability`]'s bytes; its test checks they are the Have's encoding.
const STATEMENT: [u8; 23] = [
    0x01, 0x12, 0x01, 0x07, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x0c, 0x01, 0x02, 0x00, 0x00,
];

/// "This side reads the presence payload's version 2" (where a window is
/// looking, its pointer, whom it follows: package W16). The same Have for
/// the reserved id `00..00 0C 02`. 23 bytes:
/// `01 12 01 07 | 00 x14 0C 02 | 02 | 00 00`.
///
/// Sent **before** [`STATEMENT`], so a peer that reads it knows before it
/// enables presence and its catch-up already goes out whole. A build without
/// it takes it for a Have of a document it does not hold and ignores it, as
/// an older build ignores [`STATEMENT`]; it then sees [`STATEMENT`] and gets
/// the first rung of every Update (`LiveQueue`).
pub(in crate::daemon) fn view_capability() -> Vec<u8> {
    VIEW_STATEMENT.to_vec()
}

/// "This side reads the presence payload's version 3" (a canvas's camera
/// and a pointer over it: package W17). The same Have for the reserved id
/// `00..00 0C 03`. 23 bytes: `01 12 01 07 | 00 x14 0C 03 | 02 | 00 00`.
///
/// Sent **before** [`VIEW_STATEMENT`], for the reason that one goes before
/// [`STATEMENT`]. A build without it (W16 and before) takes it for a Have of
/// a document it does not hold and ignores it.
pub(in crate::daemon) fn canvas_capability() -> Vec<u8> {
    CANVAS_STATEMENT.to_vec()
}

const CANVAS_STATEMENT: [u8; 23] = [
    0x01, 0x12, 0x01, 0x07, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x0c, 0x03, 0x02, 0x00, 0x00,
];

/// The statements a session sends first, as a stack: the canvas statement
/// leaves first, then the view one, then the presence one.
fn statements() -> Vec<Vec<u8>> {
    vec![capability(), view_capability(), canvas_capability()]
}

const VIEW_STATEMENT: [u8; 23] = [
    0x01, 0x12, 0x01, 0x07, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x0c, 0x02, 0x02, 0x00, 0x00,
];

/// One session's presence, beside its publisher (kept apart so the loop can
/// await the publisher while it reads this).
pub(super) struct Session {
    remote: RemotePresence,
    queue: LiveQueue,
    /// The capability statements still to go out (first, once each): the
    /// canvas statement, the view statement, then the presence one.
    announce: Vec<Vec<u8>>,
    peer_understands: bool,
    /// The peer's Profile, for its name and color (W18).
    peer: koru_store_core::ProfileId,
    /// The frame in flight: a statement (its bytes), or presence.
    in_flight: Option<Option<Vec<u8>>>,
    /// Follow-ups of refused frames left on this session.
    retries: usize,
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
        icon: view.icon,
        name: view.name?,
        color: view.color,
    };
    member.validate().ok().map(|_| member)
}

/// The Profiles a follow target may name on this session (W16): this
/// side's own and every other active member of `identity`'s cut. Whom
/// someone follows is told only to that workspace's members, about one of
/// them; anything else is dropped both ways.
fn follow_members(
    identity: &CollaboratorIdentity,
    authority: Option<&dyn Authority>,
) -> HashSet<koru_store_core::presence::PresenceId> {
    let mut members: HashSet<_> = authority
        .and_then(|authority| identity.members(authority).ok())
        .map(|members| members.keys().map(|profile| profile.as_uuid()).collect())
        .unwrap_or_default();
    members.insert(identity.actor.profile.as_uuid());
    members
}

/// The peer's name and color, and the members a follow target may name,
/// read from `identity`'s cut off the async thread.
async fn read_peer(
    state: &koru_store_api::AppState,
    identity: Arc<CollaboratorIdentity>,
    profile: koru_store_core::ProfileId,
) -> (
    Option<MemberProfile>,
    HashSet<koru_store_core::presence::PresenceId>,
) {
    let own = identity.actor.profile.as_uuid();
    let authority = state.collaboration_authority();
    tokio::task::spawn_blocking(move || {
        let authority = authority
            .as_deref()
            .map(|authority| authority as &dyn Authority);
        (
            authority.and_then(|authority| member_of(&identity, profile, authority)),
            follow_members(&identity, authority),
        )
    })
    .await
    .unwrap_or_else(|_| (None, HashSet::from([own])))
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
        let own = identity.actor.profile.as_uuid();
        let (hub, member, members) = match state.upgrade() {
            Some(state) => {
                let hub = state.presence.clone();
                let (member, members) = read_peer(&state, identity, peer.profile).await;
                (hub, member, members)
            }
            None => (
                koru_store_api::presence::Hub::new(),
                None,
                HashSet::from([own]),
            ),
        };
        let members = Arc::new(members);
        let publisher = state
            .upgrade()
            .map(|_| LivePublisher::new(hub.clone(), workspace));
        let now = Instant::now();
        let mut remote =
            RemotePresence::new(hub, workspace, peer.clone(), generation, endpoint, member);
        remote.set_members(members.clone());
        let mut queue = LiveQueue::default();
        queue.set_members(members);
        (
            Self {
                remote,
                queue,
                announce: statements(),
                peer_understands: false,
                peer: peer.profile,
                in_flight: None,
                retries: REFUSED_RETRIES,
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
        let (frame, statement) = match self.announce.pop() {
            Some(statement) => (statement.clone(), Some(statement)),
            None => (self.queue.pop()?, None),
        };
        self.in_flight = Some(statement);
        self.next_at = now + SEND_SPACING;
        Some(frame)
    }

    /// The frame from [`Self::due`] went out (`true`), or the session's read
    /// fence refused it: the governance moved as it was sent, which as a
    /// session starts would cost the peer this side's presence for the
    /// session's life (W18). A refused statement is sent again, a refused
    /// presence frame is followed by a resync the peer accepts (`resync`),
    /// each once the fence may pass and at most [`REFUSED_RETRIES`] times. A
    /// frame of kind 11 still goes only to a peer that stated it understands.
    pub(super) fn sent(&mut self, ok: bool, publisher: Option<&mut LivePublisher>) {
        let Some(in_flight) = self.in_flight.take() else {
            return;
        };
        if ok || self.retries == 0 {
            return;
        }
        self.retries -= 1;
        match in_flight {
            Some(statement) => self.announce.push(statement),
            None => {
                if let Some(publisher) = publisher.filter(|_| self.peer_understands) {
                    self.queue.clear();
                    self.queue.push(publisher.resync());
                }
            }
        }
        self.next_at = Instant::now() + REFUSED_RETRY;
    }

    /// The governance this side holds moved (a fact accepted on this
    /// session or another, a member's name among them): the peer's name and
    /// color, and the members a follow target may name, are read again, and
    /// the peer's carets already shown take the new name (W18).
    pub(super) async fn refresh(
        &mut self,
        state: &std::sync::Weak<koru_store_api::AppState>,
        identity: Arc<CollaboratorIdentity>,
    ) {
        let Some(state) = state.upgrade() else {
            return;
        };
        let (member, members) = read_peer(&state, identity, self.peer).await;
        let members = Arc::new(members);
        self.remote.set_members(members.clone());
        self.queue.set_members(members);
        self.remote.set_member(member);
    }

    /// Whether a frame is waiting for its time.
    pub(super) fn waiting(&self) -> bool {
        !self.announce.is_empty() || !self.queue.is_empty()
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
        let view_statement = bytes == VIEW_STATEMENT;
        let canvas_statement = bytes == CANVAS_STATEMENT;
        let statement = view_statement || canvas_statement || bytes == STATEMENT;
        if !statement && bytes.get(..LIVE_PREFIX.len()) != Some(&LIVE_PREFIX[..]) {
            return None;
        }
        if view_statement {
            self.queue.set_extended(true);
        }
        if canvas_statement {
            self.queue.set_canvas(true);
            // A build that reads the canvas payload reads the view payload
            // too (W17 came after W16). The canvas statement leaves first and
            // enables presence here: without this, the catch-up would go out
            // cut to the caret until the view statement arrived, and for
            // good on a session whose view statement was refused and sent
            // again later (W18).
            self.queue.set_extended(true);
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
            if super::session::once_a_minute("presence_not_current") {
                tracing::info!(target: "koru::collaboration", "a member's presence frame was refused: the member is not current on this session");
            }
            return Some(false);
        }
        match self.remote.receive(bytes, std::time::Instant::now(), holds) {
            Ok(()) => Some(true),
            Err(refused) => {
                // Once a minute at INFO: a member's carets that never show
                // here are read from this line (the kind only, no names).
                if super::session::once_a_minute("presence_refused") {
                    tracing::info!(target: "koru::collaboration", ?refused, "a member's presence frame was refused");
                } else {
                    tracing::debug!(?refused, "a peer's presence frame was refused");
                }
                Some(false)
            }
        }
    }
}
