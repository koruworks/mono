// SPDX-License-Identifier: MPL-2.0

//! The shared Manifest (the workspace's list of documents) across a live
//! session: a document created, renamed, moved, trashed or restored reaches
//! the other member. Payload `04` under a `ResourceHeader` of kind 2, sent
//! and judged in content's place on the session (content's slot, budget and
//! back-off, content's one judging place per device), never membership's.
//!
//! **Who sends what.** Each side states the Manifest's accepted clock in a
//! `ResourceHave` under the Manifest's own id, beside its content Haves. A
//! side whose local member is a current writer sends a peer that stated one
//! what its durable Manifest holds beyond it: when the Have arrives, and
//! whenever the Manifest changes on this device. A peer that never stated a
//! Manifest Have (a build that does not know payload `04`) is never sent one.
//!
//! **What a change brings.** Only the Manifest's change. The receiver
//! derives the documents it introduces and creates them empty (Q56); it
//! then states an empty clock for each, and their content follows as
//! ordinary content transfers, one document at a time, under every bound,
//! budget and "not syncing" record content has. A document that can never
//! cross is still listed, and recorded as not received (Q57).
use super::super::*;
use super::content::{Outgoing, Peer, Prepared, Verdict, frames_of};
use koru_store_core::collaboration::Authority;
use koru_store_core::collaborator_live::GovernanceCut;
use koru_store_core::collaborator_live::manifest::ManifestChange;
use koru_store_core::service::ManifestStaging;
use koru_store_core::{DocumentId, Timestamp};

use super::protocol::{ResourceHeaderKind, UnavailableReason};

fn refused() -> Error {
    Error::bare(Code::Forbidden)
}

/// What this side sends `peer` of the Manifest: its durable position's
/// operations beyond `known`, what the peer holds as far as this side
/// knows. `Ok(None)`: nothing the peer lacks. `Err`: this side's local
/// member may not send (not a current writer), or the peer may not read.
/// Blocking: one Store turn, then the export outside it.
pub(super) fn outgoing(
    state: &std::sync::Weak<AppState>,
    peer: &Peer,
    authority: &dyn Authority,
    manifest: DocumentId,
    cut: GovernanceCut,
    known: &loro::VersionVector,
) -> Result<Option<Outgoing>> {
    peer.fence.with_current(|| Ok(()))?;
    let state = super::session::Turn::take(state).ok_or_else(refused)?;
    let prepared = state
        .store
        .lock()
        .map_err(|_| refused())?
        .prepare_collaborator_manifest_snapshot(
            peer.target(manifest),
            &peer.context(manifest),
            authority,
        )?;
    drop(state);
    if known.includes_vv(prepared.version()) {
        return Ok(None);
    }
    let snapshot = prepared.export_since(known)?;
    let payload = ManifestChange {
        workspace: peer.workspace,
        genesis: peer.genesis,
        governance_cut: cut,
        manifest,
        source_version: snapshot.version.clone(),
        updates: snapshot.bytes,
    }
    .encode()?;
    let (transfer, frames) =
        frames_of(ResourceHeaderKind::ManagedManifest, manifest, cut, &payload)?;
    let resources = prepared.resources().to_vec();
    Ok(Some(Outgoing {
        prepared: Arc::new(Prepared::Manifest(prepared)),
        transfer,
        source: snapshot.version,
        frames,
        resources,
    }))
}

/// Judge and persist a complete Manifest payload, announced for `manifest`
/// at `cut`: [`super::content::judge`]'s phases and answers, with the
/// Manifest's own Store phases. Blocking; the state is held only for the
/// two Store turns, and once `over` is set no further phase starts.
#[allow(clippy::too_many_arguments)]
pub(super) fn judge(
    state: &std::sync::Weak<AppState>,
    peer: &Peer,
    authority: &dyn Authority,
    control: &koru_network_edge::SessionControl,
    over: &std::sync::atomic::AtomicBool,
    manifest: DocumentId,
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
    let Ok(change) = ManifestChange::decode(payload) else {
        return Verdict::Malformed;
    };
    if change.workspace != peer.workspace
        || change.genesis != peer.genesis
        || change.manifest != manifest
        || change.governance_cut != cut
    {
        return Verdict::Malformed;
    }
    let refusal = |error: Error| {
        Verdict::Refused(match error.code() {
            Code::IdempotencyConflict => UnavailableReason::GovernancePending,
            Code::VersionUnavailable => UnavailableReason::MissingAncestors,
            _ => UnavailableReason::PayloadRefused,
        })
    };
    let source = change.source_version.clone();
    let Some(strong) = super::session::Turn::take(state) else {
        return Verdict::Abandoned;
    };
    let prepared = match strong.store.lock() {
        Ok(mut store) => store.prepare_collaborator_manifest_import(
            peer.target(manifest),
            &peer.context(manifest),
            change.source_version,
            change.updates,
            authority,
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
    let staged = match prepared.stage_within(budget, staged) {
        Ok(ManifestStaging::Staged(staged)) => staged,
        Ok(ManifestStaging::OverBudget { ops }) => return Verdict::OverBudget(ops),
        // What no honest device sends (crafted bytes, a document's identity
        // rewritten, a second node for an id, a Loro panic): the session ends.
        Err(error) if error.code() == Code::CorruptState => return Verdict::Malformed,
        // A change past the bounds an honest one can pass.
        Err(error) if error.code() == Code::CrdtRejected => return Verdict::RefusedBound,
        Err(error) => return refusal(error),
    };
    if over.load(Ordering::Acquire) {
        return Verdict::Abandoned;
    }
    let Some(strong) = super::session::Turn::take(state) else {
        return Verdict::Abandoned;
    };
    let committed = match strong.store.lock() {
        Ok(mut store) => store.commit_collaborator_manifest_import(
            staged,
            authority,
            &mut || control.check_current().map_err(|_| refused()),
            Timestamp::now(),
        ),
        Err(_) => return Verdict::Refused(UnavailableReason::Unsupported),
    };
    drop(strong);
    match committed {
        Ok(committed) => Verdict::ManifestCommitted(
            source,
            committed.updates().to_vec(),
            committed.added().to_vec(),
        ),
        Err(error) => refusal(error),
    }
}
