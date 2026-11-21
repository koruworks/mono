// SPDX-License-Identifier: MPL-2.0

//! Accepted replica provenance for positions, not read or write authority.
use super::{StoreDocumentId, StoreSession, StoreWorkspaceId};
use koru_core::WorkspaceDoc;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[cfg(test)]
mod tests;

/// Evidence tied to the resource that actually returned the snapshot/seed.
/// It never changes durable-ACK or retained-artifact cleanup semantics.
pub(super) struct AcceptedFrontier {
    pub(super) workspace: StoreWorkspaceId,
    pub(super) document: StoreDocumentId,
    pub(super) version: loro::VersionVector,
}

/// A captured accepted location remains attached to its original replica.
/// This lease is not authorization; the transport must also own current read.
/// It is current while the editor exists (`live`) and its replica may still
/// vouch for positions (`position`, retired by a writer's hold).
#[derive(Clone)]
pub(crate) struct ReplicaLease {
    workspace: StoreWorkspaceId,
    document: StoreDocumentId,
    live: Arc<AtomicBool>,
    position: Arc<AtomicBool>,
}
impl ReplicaLease {
    pub(crate) fn is_current_for(
        &self,
        workspace: StoreWorkspaceId,
        document: StoreDocumentId,
    ) -> bool {
        self.workspace == workspace
            && self.document == document
            && self.live.load(Ordering::Acquire)
            && self.position.load(Ordering::Acquire)
    }
}

/// Borrowing the actual document prevents using the source proof to derive
/// positions after a local mutation. Only the already captured packet's lease
/// may outlive that borrow, and a restore/drop retires it.
pub(crate) struct AcceptedReplica<'a> {
    document: &'a WorkspaceDoc,
    lease: ReplicaLease,
}
impl AcceptedReplica<'_> {
    pub(crate) fn document(&self) -> &WorkspaceDoc {
        self.document
    }
    pub(crate) fn lease(&self) -> ReplicaLease {
        self.lease.clone()
    }
}

impl StoreSession {
    pub(crate) fn accepted_replica<'a>(
        &self,
        doc: &'a WorkspaceDoc,
    ) -> Option<AcceptedReplica<'a>> {
        if !self.live.load(Ordering::Acquire)
            || !self.position.load(Ordering::Acquire)
            || self.source_replica != Some(doc.peer_id())
            || StoreWorkspaceId::from_uuid(doc.id()?.as_uuid()) != self.workspace
            || StoreDocumentId::from_uuid(doc.own_document_id()?.as_uuid()) != self.document
            || !self.accepted_source.as_ref()?.includes_vv(&doc.version())
            || self.pending.as_ref().is_some_and(|pending| {
                pending.recovered
                    && (pending.is_held()
                        || pending.status != Some(koru_api_client::LocalPendingStatus::Pending))
            })
        {
            return None;
        }
        Some(AcceptedReplica {
            document: doc,
            lease: ReplicaLease {
                workspace: self.workspace,
                document: self.document,
                live: self.live.clone(),
                position: self.position.clone(),
            },
        })
    }

    pub(super) fn accept_source_frontier(&mut self, source: AcceptedFrontier) {
        if source.workspace != self.workspace || source.document != self.document {
            return;
        }
        if !self.position.load(Ordering::Acquire)
            && self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.auth().is_some())
        {
            // Accepted content under renewed write access gets a fresh lease.
            // Packets captured before denial keep their retired token.
            self.position = Arc::new(AtomicBool::new(true));
            if let Some(pending) = &mut self.pending {
                pending.bind_position(self.position.clone(), true);
            }
        }
        self.presence_epoch = self.presence_epoch.wrapping_add(1);
        self.accepted_source
            .get_or_insert_with(loro::VersionVector::default)
            .merge(&source.version);
    }

    /// Existing snapshot-install/replay and Pending capture paths own the
    /// replica; merely asking a query never binds or replaces that identity.
    pub(super) fn bind_source_replica<T: super::Synced + ?Sized>(&mut self, doc: &T) {
        if self.source_replica.is_none() {
            self.source_replica = Some(doc.peer_id());
            self.presence_epoch = self.presence_epoch.wrapping_add(1);
        }
    }

    /// A cheap stamp of everything `accepted_replica` reads apart from the
    /// document: equal stamps (with equal document inputs) mean an equal
    /// answer. Reading it does no vector work.
    pub(crate) fn presence_stamp(&self) -> u64 {
        (self.presence_epoch << 2)
            | (u64::from(self.live.load(Ordering::Acquire)) << 1)
            | u64::from(self.position.load(Ordering::Acquire))
    }

    /// Header-only work. A caller supplies only actual Store-returned bytes;
    /// the document's ordinary import path still validates their contents.
    pub(super) fn accept_source_frame(&mut self, bytes: &[u8]) {
        if let Some(source) = snapshot_frontier(self.workspace, self.document, bytes) {
            self.accept_source_frontier(source);
        }
    }

    /// Called only at the existing trusted snapshot installation seam.
    /// `writable`: see `accept_restored`.
    pub(crate) fn accept_restored_snapshot<T: super::Synced + ?Sized>(
        &mut self,
        snapshot: &T,
        writable: bool,
    ) {
        self.accept_restored(writable);
        self.bind_source_replica(snapshot);
        self.accept_source_frontier(AcceptedFrontier {
            workspace: self.workspace,
            document: self.document,
            version: snapshot.version(),
        });
    }
}

pub(super) fn snapshot_frontier(
    workspace: StoreWorkspaceId,
    document: StoreDocumentId,
    bytes: &[u8],
) -> Option<AcceptedFrontier> {
    let meta = loro::LoroDoc::decode_import_blob_meta(bytes, false).ok()?;
    Some(AcceptedFrontier {
        workspace,
        document,
        version: meta.partial_end_vv,
    })
}
