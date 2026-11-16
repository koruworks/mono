// SPDX-License-Identifier: MPL-2.0

//! Edits to documents both sides already hold, across a live session: the
//! payload, the two audiences and the Store phases. The session owns the
//! transport, the slots and the timing; nothing here holds a fence or the
//! Store mutex across an await.
//!
//! **Who sends what.** Each side sends a `ResourceHave` for every content
//! resource of the workspace it holds, after Ready and after every new cut:
//! the clock of its accepted copy (or a request for a whole snapshot when the
//! clock does not fit a frame). A side whose local member is a current writer
//! sends a peer, for a document, the operations its accepted copy holds
//! beyond the clock the peer last stated or acknowledged: when that
//! `ResourceHave` arrives, and whenever a local or an accepted change wakes
//! the session. Content is not bound to its author: a writer forwards what
//! it accepted to its other peers, attributed to itself as the delivering
//! Actor (the receiver checks the delivering peer is a current writer). A
//! change accepted from a peer is never sent back to it, because the clock it
//! declared is merged into what this side knows the peer holds before the
//! change is handed on. Clocks only grow, so this ends.
//!
//! **What reaches a live document.** Only the bytes the update gate computed
//! (`admit_received_updates`): the peer's raw bytes never reach the Store or
//! a Room.
use super::super::*;
use super::session::PeerAuthority;
use crate::daemon::local_authority::LocalAuthority;
use koru_device::collaboration::TrustedBindings;
use koru_store_core::collaboration::{
    ActivationBasis, ActivationEvidence, Actor, Authority, FactId, Generation,
};
use koru_store_core::collaborator_live::content::{Content, ExportMode};
use koru_store_core::collaborator_live::{GovernanceCut, TransferId};
use koru_store_core::scoped_content::{
    AccessFence, Carrier, Ceiling, ContentBatch, Context, MAX_BATCH_FRAMES, Target,
};
use koru_store_core::service::{
    CollaboratorStaging, CommittedCollaboratorImport, PreparedCollaboratorSnapshot,
};
use koru_store_core::{DocumentId, Timestamp};

use super::protocol::{CHUNK_BYTES, Frame, ResourceHeaderKind, UnavailableReason};

fn refused() -> Error {
    Error::bare(Code::Forbidden)
}

/// The two audiences' authority for one session: the peer through the
/// session's exact-peer capability, this device's placed local member
/// through the local authority. Each Actor only through its own; neither
/// stands in for the other, and no other Actor is vouched for.
pub(super) struct ContentAuthority {
    pub(super) peer: Arc<PeerAuthority>,
    pub(super) peer_actor: Actor,
    pub(super) local: Arc<LocalAuthority>,
    pub(super) local_actor: Actor,
}

impl Authority for ContentAuthority {
    fn verify_history(&self, _: WorkspaceId, _: &Actor, _: &[u8], _: &[u8]) -> Result<()> {
        Err(refused())
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()> {
        if *actor == self.peer_actor {
            self.peer.check_current(workspace, actor)
        } else if *actor == self.local_actor {
            TrustedBindings::check_current(self.local.as_ref(), workspace, actor)
        } else {
            Err(refused())
        }
    }
    fn check_activation(&self, _: &ActivationBasis) -> Result<()> {
        Err(refused())
    }
    fn check_sealed_activation(&self, _: &ActivationBasis, _: &ActivationEvidence) -> Result<()> {
        Err(refused())
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        if *actor == self.peer_actor {
            self.peer.with_current(workspace, actor, effect)
        } else if *actor == self.local_actor {
            TrustedBindings::with_current(self.local.as_ref(), workspace, actor, effect)
        } else {
            Err(refused())
        }
    }
}

/// Who the session is with, for the Store's scoped phases. The ceiling is
/// only a cap: the peer's role comes from the stored governance each phase
/// reads, never from this session's record.
#[derive(Clone)]
pub(super) struct Peer {
    pub(super) workspace: WorkspaceId,
    pub(super) genesis: FactId,
    pub(super) actor: Actor,
    pub(super) generation: Generation,
    pub(super) endpoint: [u8; 32],
    pub(super) fence: AccessFence,
}

impl Peer {
    pub(super) fn target(&self, document: DocumentId) -> Target {
        Target {
            workspace: self.workspace,
            resource: document,
            genesis: self.genesis,
        }
    }
    pub(super) fn context(&self, document: DocumentId) -> Context {
        Context {
            target: self.target(document),
            actor: self.actor.clone(),
            generation: self.generation,
            ceiling: Ceiling::Write,
            carrier: Carrier::Collaborator {
                endpoint_id: self.endpoint,
            },
            fence: self.fence.clone(),
        }
    }
}

/// Between two Store turns one thread takes back to back (see the scan).
const TURN_GAP: std::time::Duration = std::time::Duration::from_millis(1);

/// This side's `ResourceHave` for every content resource of the workspace it
/// holds and may read with this peer (or, with `only`, for those documents
/// alone): each document's accepted clock, or a request for a whole snapshot
/// when the clock does not fit a frame. A whole listing states the shared
/// Manifest's clock first, under the Manifest's own id: a build that sends
/// Manifest changes (payload `04`) sends one only to a peer that stated it,
/// and a build that does not know them keeps no Have for an id it does not
/// hold, so it is never sent one. One Store turn per document, a moment
/// apart. Blocking.
///
/// The state is taken for each turn only, and not at all once the session is
/// over (its access fence invalidated): a listing left running by a session
/// that ended stops at its next turn and keeps nothing alive.
pub(super) fn haves(
    state: &std::sync::Weak<AppState>,
    peer: &Peer,
    authority: &dyn Authority,
    manifest: Option<DocumentId>,
    only: Option<Vec<DocumentId>>,
) -> Vec<(DocumentId, Vec<u8>)> {
    let current = || {
        peer.fence
            .with_current(|| Ok(()))
            .ok()
            .and_then(|()| super::session::Turn::take(state))
    };
    let Some(strong) = current() else {
        return Vec::new();
    };
    let documents = match only {
        Some(only) => only,
        None => match strong.store.lock() {
            Ok(mut store) => manifest
                .into_iter()
                .chain(
                    store
                        .collaborator_content_resources(peer.workspace)
                        .unwrap_or_default(),
                )
                .collect(),
            Err(_) => return Vec::new(),
        },
    };
    drop(strong);
    let mut out = Vec::new();
    for document in documents {
        std::thread::sleep(TURN_GAP);
        let Some(strong) = current() else {
            break;
        };
        let version = {
            let Ok(mut store) = strong.store.lock() else {
                break;
            };
            let version = if Some(document) == manifest {
                store.prepare_collaborator_manifest_have(
                    peer.target(document),
                    &peer.context(document),
                    authority,
                )
            } else {
                store
                    .prepare_collaborator_have(
                        peer.target(document),
                        &peer.context(document),
                        authority,
                    )
                    .map(|prepared| prepared.version().clone())
            };
            match version {
                Ok(version) => version,
                Err(_) => continue,
            }
        };
        let frame = Frame::ResourceHave {
            document,
            version: Some(version),
        }
        .encode()
        .or_else(|_| {
            Frame::ResourceHave {
                document,
                version: None,
            }
            .encode()
        });
        if let Ok(frame) = frame {
            out.push((document, frame));
        }
    }
    out
}

/// What an outgoing transfer was prepared from: a document's accepted
/// content, or the shared Manifest's accepted durable position.
pub(super) enum Prepared {
    Content(PreparedCollaboratorSnapshot),
    Manifest(koru_store_core::service::PreparedManifestSnapshot),
}

/// One outgoing content (or Manifest) transfer, ready to publish frame by
/// frame.
pub(super) struct Outgoing {
    pub(super) prepared: Arc<Prepared>,
    pub(super) transfer: TransferId,
    pub(super) source: loro::VersionVector,
    pub(super) frames: Vec<Vec<u8>>,
    /// A Manifest change: the content resources this side held when it was
    /// prepared, which the peer holds too once it accepts. Empty for content.
    pub(super) resources: Vec<DocumentId>,
}

/// A payload split into its header and chunk frames.
pub(super) fn frames_of(
    kind: ResourceHeaderKind,
    document: DocumentId,
    cut: GovernanceCut,
    payload: &[u8],
) -> Result<(TransferId, Vec<Vec<u8>>)> {
    let transfer = TransferId::of_payload(payload);
    let count = payload.len().div_ceil(CHUNK_BYTES);
    if count == 0 || count > MAX_BATCH_FRAMES {
        return Err(Error::bare(Code::PayloadTooLarge));
    }
    let mut frames = vec![
        Frame::ResourceHeader {
            kind,
            transfer,
            cut,
            document,
            total: u32::try_from(payload.len()).map_err(|_| refused())?,
            frames: u16::try_from(count).map_err(|_| refused())?,
        }
        .encode()?,
    ];
    for (index, chunk) in payload.chunks(CHUNK_BYTES).enumerate() {
        frames.push(
            Frame::Chunk {
                transfer,
                offset: u32::try_from(index * CHUNK_BYTES).map_err(|_| refused())?,
                bytes: chunk.to_vec(),
            }
            .encode()?,
        );
    }
    Ok((transfer, frames))
}

/// What this side sends `peer` for `document`: its accepted copy's
/// operations beyond `known` (what the peer holds as far as this side
/// knows), or a whole snapshot when the peer asked for one (`known` is
/// `None`). `Ok(None)`: nothing the peer lacks. `Err`: this side's local
/// member may not send (not a current writer), or the peer may not read.
/// Blocking: one Store turn, then the export outside it. The state is taken
/// only for the Store turns, and not at all once the session is over.
pub(super) fn outgoing(
    state: &std::sync::Weak<AppState>,
    peer: &Peer,
    authority: &dyn Authority,
    document: DocumentId,
    cut: GovernanceCut,
    known: Option<&loro::VersionVector>,
) -> Result<Option<Outgoing>> {
    #[cfg(test)]
    let started = std::time::Instant::now();
    peer.fence.with_current(|| Ok(()))?;
    let state = super::session::Turn::take(state).ok_or_else(refused)?;
    // First the accepted clock alone (no document loaded): a peer that holds
    // it already, the usual case after this side accepted the peer's own
    // change, costs one short Store turn, not an export.
    if let Some(known) = known {
        let version = state
            .store
            .lock()
            .map_err(|_| refused())?
            .prepare_collaborator_have(peer.target(document), &peer.context(document), authority)?
            .version()
            .clone();
        if known.includes_vv(&version) {
            return Ok(None);
        }
    }
    let prepared = state
        .store
        .lock()
        .map_err(|_| refused())?
        .prepare_collaborator_snapshot(peer.target(document), &peer.context(document), authority)?;
    drop(state);
    #[cfg(test)]
    let prepared_in = started.elapsed();
    let snapshot = prepared.export_since(known)?;
    #[cfg(test)]
    eprintln!(
        "content timing: send prepare {prepared_in:?}, export {:?} ({} bytes)",
        started.elapsed() - prepared_in,
        snapshot.bytes.len()
    );
    if known.is_some_and(|known| known.includes_vv(&snapshot.version)) {
        return Ok(None);
    }
    let payload = Content {
        mode: if known.is_some() {
            ExportMode::Updates
        } else {
            ExportMode::Snapshot
        },
        workspace: peer.workspace,
        genesis: peer.genesis,
        resource: document,
        governance_cut: cut,
        source_version: snapshot.version.clone(),
        reported_author: None,
        updates: vec![snapshot.bytes],
    }
    .encode()?;
    let (transfer, frames) = frames_of(ResourceHeaderKind::Content, document, cut, &payload)?;
    Ok(Some(Outgoing {
        prepared: Arc::new(Prepared::Content(prepared)),
        transfer,
        source: snapshot.version,
        frames,
        resources: Vec::new(),
    }))
}

/// What a complete incoming content transfer came to.
pub(super) enum Verdict {
    /// Something an honest device never sends: the session ends.
    Malformed,
    /// Not accepted, and why.
    Refused(UnavailableReason),
    /// Refused for a bound an honest change can pass (a very large paste):
    /// recorded as not syncing.
    RefusedBound,
    /// The peer is not a writer here yet, while its Have names facts this
    /// side lacks: answered pending, at the cost of a refusal's back-off.
    PendingForRole,
    /// The peer is not a writer here (or this side's member not a reader):
    /// refused, and the headers that follow inside the back-off are refused
    /// the same way rather than told to wait.
    RefusedForRole,
    /// Its frames declare this many operations, past the peer's content
    /// budget: answered pending, lands when the budget allows; no back-off,
    /// never counted as misbehaviour. Nothing was imported.
    OverBudget(u64),
    /// The session that asked for this judgement is over: nothing more was
    /// done, and nobody is waiting for an answer.
    Abandoned,
    /// Everything it declares was already held.
    Held(loro::VersionVector),
    /// Committed: the declared source, and the bytes Loro computed for what
    /// it added (for this device's Rooms).
    Committed(loro::VersionVector, Vec<Vec<u8>>),
    /// A Manifest change committed: as `Committed`, and the documents it
    /// introduced, each now held here, empty.
    ManifestCommitted(loro::VersionVector, Vec<Vec<u8>>, Vec<DocumentId>),
}

/// Judge and persist a complete content payload, announced for `document`
/// at `cut`. Blocking: the update gate runs on its own thread inside the
/// staging, outside every Store turn; the prepare and the commit are one
/// Store turn each, the commit comparing the stored governance and content
/// positions.
///
/// **A judgement does not outlive its session's claim on the Store.** The
/// state is held only for the two Store turns, never across the staging,
/// which for a worst-shaped paste takes seconds: a Store that stops, or a
/// session that ends, meanwhile is not kept alive by it. Once `over` is set
/// (the session ended) no further phase starts: no staging, no commit. What
/// cannot be stopped is a staging already running: Loro's import has no way
/// to be cancelled, so it runs to its end on the gate's thread, holding only
/// the scratch copies, and its result is dropped.
#[allow(clippy::too_many_arguments)]
pub(super) fn judge(
    state: &std::sync::Weak<AppState>,
    peer: &Peer,
    authority: &dyn Authority,
    control: &koru_network_edge::SessionControl,
    over: &std::sync::atomic::AtomicBool,
    document: DocumentId,
    cut: GovernanceCut,
    peer_ahead: bool,
    budget: u64,
    staged: &mut u64,
    payload: &[u8],
) -> Verdict {
    use std::sync::atomic::Ordering;
    if over.load(Ordering::Acquire) {
        return Verdict::Abandoned;
    }
    // Whatever an honest sender's header and payload say alike.
    let Ok(content) = Content::decode(payload) else {
        return Verdict::Malformed;
    };
    if content.workspace != peer.workspace
        || content.genesis != peer.genesis
        || content.resource != document
        || content.governance_cut != cut
    {
        return Verdict::Malformed;
    }
    // The declared cut is information: each side judges by the governance
    // it holds. Governance first survives as this: a peer not a writer here
    // while its Have shows facts this side lacks waits for them.
    let refusal = |error: Error| {
        Verdict::Refused(match error.code() {
            Code::IdempotencyConflict => UnavailableReason::GovernancePending,
            Code::VersionUnavailable => UnavailableReason::MissingAncestors,
            _ => UnavailableReason::PayloadRefused,
        })
    };
    let source = content.source_version.clone();
    let Some(strong) = super::session::Turn::take(state) else {
        return Verdict::Abandoned;
    };
    let prepared = match strong.store.lock() {
        Ok(mut store) => store.prepare_collaborator_import(
            peer.target(document),
            &peer.context(document),
            content.source_version,
            ContentBatch {
                frames: content.updates,
                reported_author: content.reported_author,
            },
            authority,
            Timestamp::now(),
        ),
        Err(_) => return Verdict::Refused(UnavailableReason::Unsupported),
    };
    drop(strong);
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(error) if error.code() == Code::Forbidden && peer_ahead => {
            return Verdict::PendingForRole;
        }
        Err(error) if error.code() == Code::Forbidden => return Verdict::RefusedForRole,
        Err(error) => return refusal(error),
    };
    if prepared.holds_source() {
        return Verdict::Held(source);
    }
    if over.load(Ordering::Acquire) {
        return Verdict::Abandoned;
    }
    #[cfg(test)]
    let started = std::time::Instant::now();
    let staged = match prepared.stage_within(budget, staged) {
        Ok(CollaboratorStaging::Staged(staged)) => staged,
        Ok(CollaboratorStaging::OverBudget { ops }) => return Verdict::OverBudget(ops),
        // What no honest device sends (crafted or unparsable bytes, nesting
        // no Koru document has, a Loro panic): the session ends.
        Err(error) if error.code() == Code::CorruptState => return Verdict::Malformed,
        // A change past the bounds an honest one can pass.
        Err(error) if error.code() == Code::CrdtRejected => return Verdict::RefusedBound,
        Err(error) => return refusal(error),
    };
    #[cfg(test)]
    let staged_in = started.elapsed();
    // The session may have ended during the staging: nothing is committed for
    // it, and a Store that stopped meanwhile is not brought back.
    if over.load(Ordering::Acquire) {
        return Verdict::Abandoned;
    }
    let Some(strong) = super::session::Turn::take(state) else {
        return Verdict::Abandoned;
    };
    let committed: Result<CommittedCollaboratorImport> = match strong.store.lock() {
        Ok(mut store) => store.commit_collaborator_import(staged, authority, &mut || {
            control.check_current().map_err(|_| refused())
        }),
        Err(_) => return Verdict::Refused(UnavailableReason::Unsupported),
    };
    drop(strong);
    #[cfg(test)]
    eprintln!(
        "content timing: judge stage {staged_in:?}, commit {:?}",
        started.elapsed() - staged_in
    );
    match committed {
        Ok(committed) => Verdict::Committed(source, committed.updates().to_vec()),
        Err(error) => refusal(error),
    }
}

/// One frame of an outgoing content transfer: reserve the slot with nothing
/// held, then publish in one Store turn through the egress audiences (this
/// device's placed local member a current writer, the peer a current
/// reader, at the position the transfer was prepared at) and the session.
pub(super) async fn publish(
    state: &Arc<AppState>,
    prepared: &Arc<Prepared>,
    authority: &Arc<ContentAuthority>,
    sender: &koru_network_edge::collaborator::CollaboratorSender,
    control: &koru_network_edge::SessionControl,
    frame: &[u8],
) -> Result<()> {
    let reserved = sender.reserve_frame(frame).await.map_err(|_| refused())?;
    let (state, prepared, authority, control) = (
        Arc::downgrade(state),
        prepared.clone(),
        authority.clone(),
        control.clone(),
    );
    // The state is taken when the job runs, and not at all once the session
    // is over: a frame left queued by a session that ended keeps nothing alive.
    tokio::task::spawn_blocking(move || {
        control.check_current().map_err(|_| refused())?;
        let state = super::session::Turn::take(&state).ok_or_else(refused)?;
        let mut store = state.store.lock().map_err(|_| refused())?;
        let mut reserved = Some(reserved);
        let mut recheck = || control.check_current().map_err(|_| refused());
        let mut fill = || {
            reserved
                .take()
                .ok_or_else(refused)?
                .publish()
                .map_err(|_| refused())
        };
        match prepared.as_ref() {
            Prepared::Content(prepared) => store.publish_collaborator_snapshot(
                prepared,
                authority.as_ref(),
                &mut recheck,
                &mut fill,
            ),
            Prepared::Manifest(prepared) => store.publish_collaborator_manifest_snapshot(
                prepared,
                authority.as_ref(),
                &mut recheck,
                &mut fill,
            ),
        }
    })
    .await
    .map_err(|_| refused())?
}
