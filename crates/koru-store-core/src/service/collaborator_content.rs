// SPDX-License-Identifier: MPL-2.0

//! Trusted Live adapter phases. Peer identity comes from the authenticated
//! session Context; the placed actor comes only from the original local read.
//! No ordinary HTTP body constructs these tokens or chooses their carrier.
use super::*;
use crate::collaboration::Authority;
use crate::collaborator_live::version;
use crate::ports::{UpdateBatch, UpdateOrigin};
use crate::scoped_content::{
    Carrier, Ceiling, Commit, ContentBatch, ContentOrigin, Context, Delivery, Snapshot, Target,
};

struct Scope {
    target: Target,
    peer: Context,
    local: LocalReadPublication,
    check: Commit,
}

/// Only accepted durable VV/read-request metadata. This is NOT a content
/// export capability: a Viewer may ask an Owner for data without forwarding it.
pub struct PreparedCollaboratorHave {
    scope: Scope,
    version: loro::VersionVector,
}
impl PreparedCollaboratorHave {
    pub fn version(&self) -> &loro::VersionVector {
        &self.version
    }
}

/// Frozen accepted Store source, not a mixed app replica or pending branch.
pub struct PreparedCollaboratorSnapshot {
    scope: Scope,
    source: loro::LoroDoc,
    frontiers: loro::Frontiers,
}

impl PreparedCollaboratorSnapshot {
    /// Worker-only, outside Store/authority guards. Full Loro snapshot
    /// allocation is not claimed bounded merely by the encoded wire limit.
    pub fn export(&self) -> Result<Snapshot> {
        self.export_since(None)
    }

    /// A peer's extra concurrent clocks are not our operations. Intersect its
    /// actual Have with this frozen source; None requests a full snapshot.
    pub fn export_since(&self, have: Option<&loro::VersionVector>) -> Result<Snapshot> {
        let frozen = self
            .source
            .fork_at(&self.frontiers)
            .map_err(|_| Error::bare(Code::CrdtRejected))?;
        if frozen.is_shallow() || frozen.oplog_vv() != self.scope.check.content_version {
            return Err(Error::bare(Code::CrdtRejected));
        }
        let bytes = match have {
            None => frozen.export(loro::ExportMode::Snapshot),
            Some(have) => {
                version::encode(have)?;
                let known = frozen.oplog_vv().intersection(have);
                frozen.export(loro::ExportMode::updates(&known))
            }
        }
        .map_err(|_| Error::bare(Code::CrdtRejected))?;
        if bytes.len() > crate::scoped_content::MAX_BATCH_BYTES {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        Ok(Snapshot {
            bytes,
            version: self.scope.check.content_version.clone(),
        })
    }
}

pub struct PreparedCollaboratorImport {
    scope: Scope,
    source: loro::LoroDoc,
    frontiers: loro::Frontiers,
    source_version: loro::VersionVector,
    request: ContentBatch,
    at: Timestamp,
    cache_version: loro::VersionVector,
}

pub struct StagedCollaboratorImport {
    scope: Scope,
    source_version: loro::VersionVector,
    cache_version: loro::VersionVector,
    /// What the open document lacks, in causal pieces: imported under the
    /// Store's lock, so never one long insert whole (see `causal_pieces`),
    /// when the open document still holds exactly `cache_version`.
    cache_pieces: Vec<Vec<u8>>,
    /// The same as one export, for an open document that moved meanwhile
    /// (pieces into a document holding concurrent edits are slower than one
    /// import). Empty when `cache_pieces` is already that one export.
    cache_whole: Vec<u8>,
}

/// Exists only after the combined durable commit returned successfully. A
/// transport failure after commit does not authorize deleting its source.
pub struct CommittedCollaboratorImport {
    scope: Scope,
    source_version: loro::VersionVector,
    sequence: u64,
    updates: Vec<Vec<u8>>,
}
impl CommittedCollaboratorImport {
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
    pub fn source_version(&self) -> &loro::VersionVector {
        &self.source_version
    }
    /// What was committed: the bytes Loro computed for what the import
    /// added (empty when everything was already held), for this device's
    /// Rooms. Never the peer's raw bytes. The journal row's bytes, one update
    /// as before the open document took pieces: a window imports what it
    /// always did (its own import of one very long insert is a known limit).
    pub fn updates(&self) -> &[Vec<u8>] {
        &self.updates
    }
}

/// The operations `doc` holds beyond `known` as causal pieces, or, if they
/// cannot be cut, as the one export that was used before pieces.
fn pieces_of(doc: &loro::LoroDoc, known: &loro::VersionVector) -> Result<Vec<Vec<u8>>> {
    match crate::lifecycle::causal_pieces(doc, known) {
        Ok(pieces) => Ok(pieces),
        Err(why) => {
            tracing::warn!(%why, "a received change could not be cut into pieces");
            Ok(vec![
                doc.export(loro::ExportMode::updates(known))
                    .map_err(|_| Error::bare(Code::CrdtRejected))?,
            ])
        }
    }
}

/// The commit's import into the open document: the pieces, or, when local
/// typing reached the open document after staging (pieces into a document
/// holding concurrent edits take Loro's slow concurrent path), the one
/// export. Whether Loro parked anything as pending.
fn import_staged(live: &mut LiveDocument, staged: &StagedCollaboratorImport) -> Result<bool> {
    if staged.cache_whole.is_empty() || live.version() == staged.cache_version {
        live.import_pieces_reporting_pending(&staged.cache_pieces)
    } else {
        live.import_reporting_pending(&staged.cache_whole)
    }
}

impl PreparedCollaboratorImport {
    /// Whether this Store already holds everything the transfer declares:
    /// a duplicate, acknowledged without staging anything.
    pub fn holds_source(&self) -> bool {
        self.scope
            .check
            .content_version
            .includes_vv(&self.source_version)
    }

    /// [`Self::stage_within`] with no content budget: never over it.
    pub fn stage(self) -> Result<StagedCollaboratorImport> {
        match self.stage_within(u64::MAX, &mut 0)? {
            CollaboratorStaging::Staged(staged) => Ok(staged),
            CollaboratorStaging::OverBudget { .. } => Err(Error::bare(Code::Internal)),
        }
    }

    /// Worker-only causal import against the exact accepted captured frontier.
    /// A concurrent Store edit makes final commit retryable, not overwritten.
    /// A change whose frames declare more than `budget` operations to import
    /// is not refused: it comes back as [`CollaboratorStaging::OverBudget`]
    /// with that count, before anything is imported, so the caller can wait
    /// for that much budget. `staged` is set to the operations the gate
    /// imported (or set out to), whatever the outcome, error included: the
    /// work a caller charges for.
    pub fn stage_within(self, budget: u64, staged: &mut u64) -> Result<CollaboratorStaging> {
        let staged_doc = self
            .source
            .fork_at(&self.frontiers)
            .map_err(|_| Error::bare(Code::CrdtRejected))?;
        if staged_doc.is_shallow() || staged_doc.oplog_vv() != self.scope.check.content_version {
            return Err(Error::bare(Code::CrdtRejected));
        }
        let known = staged_doc.oplog_vv();
        // The peer's bytes go through the gate on its own thread; what comes
        // back is the trusted fork with them merged and the bytes Loro
        // computed for what they added. Those, never the raw frames, are
        // committed and handed on.
        let admitted = match crate::bootstrap::admit_received_updates(
            staged_doc,
            self.request.frames,
            budget,
            staged,
        )? {
            crate::bootstrap::Admission::Admitted(admitted) => admitted,
            crate::bootstrap::Admission::OverBudget { ops } => {
                return Ok(CollaboratorStaging::OverBudget { ops });
            }
        };
        let staged = admitted.doc;
        // Nothing past the declared source position, and all of it present.
        let added = staged.oplog_vv();
        if added.iter().any(|(peer, end)| {
            *end > known.get(peer).copied().unwrap_or(0)
                && self.source_version.get(peer).copied().unwrap_or(0) < *end
        }) || !added.includes_vv(&self.source_version)
        {
            return Err(Error::bare(Code::CrdtRejected));
        }
        let frames = if added == known {
            Vec::new()
        } else {
            vec![admitted.updates]
        };
        let delivery = Delivery {
            content_origin: ContentOrigin::Opaque,
            actor: self.scope.peer.actor.clone(),
            generation: self.scope.peer.generation,
            carrier: self.scope.peer.carrier.clone(),
            reported_author: self.request.reported_author,
        };
        delivery.validate()?;
        let mut scope = self.scope;
        scope.check.batch = UpdateBatch {
            document: scope.target.resource,
            origins: vec![UpdateOrigin::SharedContentV1 { delivery }; frames.len()],
            updates: frames,
            version_vector: staged.oplog_vv().encode(),
            frontiers: staged.oplog_frontiers().encode(),
            received_at: self.at,
        };
        // Include accepted ancestors absent from the captured cache, but do
        // not include or replace its unflushed local window. These exports
        // are off Store/authority guards and ordinarily contain just new ops.
        let cached = staged.oplog_vv().intersection(&self.cache_version);
        let whole = || {
            staged
                .export(loro::ExportMode::updates(&cached))
                .map_err(|_| Error::bare(Code::CrdtRejected))
        };
        // Pieces only into an open document holding nothing the merged copy
        // lacks (no unflushed local window): otherwise one export.
        let cache_pieces = if staged.oplog_vv().includes_vv(&self.cache_version) {
            pieces_of(&staged, &cached)?
        } else {
            vec![whole()?]
        };
        let cache_whole = if cache_pieces.len() > 1 {
            whole()?
        } else {
            Vec::new()
        };
        Ok(CollaboratorStaging::Staged(StagedCollaboratorImport {
            scope,
            source_version: self.source_version,
            cache_version: self.cache_version,
            cache_pieces,
            cache_whole,
        }))
    }
}

/// What staging a collaborator's edit came to, short of an error.
pub enum CollaboratorStaging {
    /// Ready to commit.
    Staged(StagedCollaboratorImport),
    /// Within every bound, but its frames declare `ops` operations to
    /// import, more than the budget the caller gave: it waits, and is neither
    /// refused nor malformed. Nothing was imported.
    OverBudget { ops: u64 },
}

impl<C: Catalog, B: Backend> Store<C, B> {
    pub fn prepare_collaborator_have(
        &mut self,
        target: Target,
        peer: &Context,
        authority: &dyn Authority,
    ) -> Result<PreparedCollaboratorHave> {
        peer.check_target(target)?;
        if !matches!(peer.carrier, Carrier::Collaborator { .. }) {
            return Err(Error::bare(Code::Forbidden));
        }
        let local = self
            .local_client()
            .prepare_local_read_publication(target.workspace, target.resource)?;
        if local.actor().is_none() {
            return Err(Error::bare(Code::Forbidden));
        }
        let (descriptor, governance, governance_version) =
            self.scoped_content_basis(target, peer, authority, false)?;
        let document = self.open[&target.workspace]
            .repo
            .document(target.resource)?
            .ok_or_else(|| Error::bare(Code::VersionUnavailable))?;
        let have = if document.version_vector.is_empty() {
            loro::VersionVector::default()
        } else {
            version::decode(&document.version_vector)?
        };
        version::encode(&have)?;
        let check = Commit {
            descriptor,
            governance,
            governance_version,
            content_version: have.clone(),
            batch: UpdateBatch {
                document: target.resource,
                updates: vec![],
                version_vector: have.encode(),
                frontiers: document.frontiers,
                received_at: Timestamp::from_millis(0),
                origins: vec![],
            },
        };
        Ok(PreparedCollaboratorHave {
            scope: Scope {
                target,
                peer: peer.clone(),
                local,
                check,
            },
            version: have,
        })
    }

    fn prepare_collaborator_scope(
        &mut self,
        target: Target,
        peer: &Context,
        authority: &dyn Authority,
        incoming: bool,
    ) -> Result<(Scope, LiveDocument)> {
        peer.check_target(target)?;
        if !matches!(peer.carrier, Carrier::Collaborator { .. }) {
            return Err(Error::bare(Code::Forbidden));
        }
        let local = self
            .local_client()
            .prepare_local_read_publication(target.workspace, target.resource)?;
        let actor = local
            .actor()
            .cloned()
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        let (descriptor, governance, governance_version) =
            self.scoped_content_basis(target, peer, authority, incoming)?;
        if !incoming {
            // Egress requires an actual LOCAL WRITER, not merely a readable
            // Viewer plus a remote reader. This uses the placed original actor.
            let sharing = self
                .local_client()
                .local_sharing(target.workspace)?
                .ok_or_else(|| Error::bare(Code::Forbidden))?;
            let basis = sharing
                .publication_basis
                .ok_or_else(|| Error::bare(Code::Forbidden))?;
            if basis.actor != actor || basis.genesis != target.genesis {
                return Err(Error::bare(Code::Forbidden));
            }
            let writer = Context {
                target,
                actor,
                generation: basis.membership.generation,
                ceiling: Ceiling::Write,
                carrier: Carrier::Store {},
                fence: peer.fence.clone(),
            };
            let (local_descriptor, local_governance, local_version) =
                self.scoped_content_basis(target, &writer, authority, true)?;
            if local_descriptor != descriptor
                || local_governance != governance
                || local_version != governance_version
            {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
        }
        let live = self.load_scoped_content(target)?;
        version::encode(&live.version())?;
        let check = Commit {
            descriptor,
            governance,
            governance_version,
            content_version: live.version(),
            batch: UpdateBatch {
                document: target.resource,
                updates: vec![],
                version_vector: live.version().encode(),
                frontiers: live.encoded_frontiers(),
                received_at: Timestamp::from_millis(0),
                origins: vec![],
            },
        };
        Ok((
            Scope {
                target,
                peer: peer.clone(),
                local,
                check,
            },
            live,
        ))
    }

    pub fn prepare_collaborator_snapshot(
        &mut self,
        target: Target,
        peer: &Context,
        authority: &dyn Authority,
    ) -> Result<PreparedCollaboratorSnapshot> {
        let (scope, live) = self.prepare_collaborator_scope(target, peer, authority, false)?;
        Ok(PreparedCollaboratorSnapshot {
            frontiers: live.doc().state_frontiers(),
            source: live.doc().clone(),
            scope,
        })
    }

    pub fn prepare_collaborator_import(
        &mut self,
        target: Target,
        peer: &Context,
        source_version: loro::VersionVector,
        request: ContentBatch,
        authority: &dyn Authority,
        at: Timestamp,
    ) -> Result<PreparedCollaboratorImport> {
        request.validate()?;
        version::encode(&source_version)?;
        let (scope, live) = self.prepare_collaborator_scope(target, peer, authority, true)?;
        let cache_version = self.open[&target.workspace]
            .documents
            .get(&target.resource)
            .map(LiveDocument::version)
            .unwrap_or_else(|| live.version());
        Ok(PreparedCollaboratorImport {
            frontiers: live.doc().state_frontiers(),
            source: live.doc().clone(),
            scope,
            source_version,
            request,
            at,
            cache_version,
        })
    }

    fn publish_collaborator_scope(
        &mut self,
        scope: &Scope,
        authority: &dyn Authority,
        recheck: &mut dyn FnMut() -> Result<()>,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        scope.peer.fence.with_current(|| {
            authority.with_current(scope.target.workspace, &scope.peer.actor, &mut || {
                authority.check_current(scope.target.workspace, &scope.peer.actor)?;
                self.with_original_local_read(&scope.local, |repo, catalog, local, observation| {
                    repo.publish_collaborator_content(&scope.check, local, &mut || {
                        catalog.publish_local_read(observation, &mut || {
                            recheck()?;
                            authority.check_current(scope.target.workspace, &scope.peer.actor)?;
                            publish()
                        })
                    })
                })
            })
        })
    }

    /// Fill exactly one already-ready output slot after async reservation.
    pub fn publish_collaborator_snapshot(
        &mut self,
        prepared: &PreparedCollaboratorSnapshot,
        authority: &dyn Authority,
        recheck: &mut dyn FnMut() -> Result<()>,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.publish_collaborator_scope(&prepared.scope, authority, recheck, publish)
    }

    /// Only canonical ResourceHave/Unavailable metadata, never Content/Chunk.
    pub fn publish_collaborator_have(
        &mut self,
        prepared: &PreparedCollaboratorHave,
        authority: &dyn Authority,
        recheck: &mut dyn FnMut() -> Result<()>,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.publish_collaborator_scope(&prepared.scope, authority, recheck, publish)
    }

    pub fn commit_collaborator_import(
        &mut self,
        staged: StagedCollaboratorImport,
        authority: &dyn Authority,
        recheck: &mut dyn FnMut() -> Result<()>,
    ) -> Result<CommittedCollaboratorImport> {
        let scope = &staged.scope;
        if let Some(live) = self.open[&scope.target.workspace]
            .documents
            .get(&scope.target.resource)
            && !live.version().includes_vv(&staged.cache_version)
        {
            // A cache replaced while the worker staged needs a new merge;
            // never replace a replica which may own an unflushed local window.
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let mut sequence = None;
        let outcome = scope.peer.fence.with_current(|| {
            authority.with_current(scope.target.workspace, &scope.peer.actor, &mut || {
                authority.check_current(scope.target.workspace, &scope.peer.actor)?;
                sequence = Some(self.with_original_local_read(
                    &scope.local,
                    |repo, catalog, local, observation| {
                        repo.commit_collaborator_content(&scope.check, local, &mut |effect| {
                            catalog.publish_local_read(observation, &mut || {
                                recheck()?;
                                authority
                                    .check_current(scope.target.workspace, &scope.peer.actor)?;
                                effect()
                            })
                        })
                    },
                )?);
                Ok(())
            })
        });
        // A catalog/transport failure can follow the workspace commit. Keep
        // its accepted cache coherent even when no ACK token will be returned.
        let durable = outcome.is_ok() || self.open[&scope.target.workspace].repo
            .document(scope.target.resource)?.is_some_and(|state| {
                let current = if state.version_vector.is_empty() {
                    Some(loro::VersionVector::default())
                } else { loro::VersionVector::decode(&state.version_vector).ok() };
                let accepted = loro::VersionVector::decode(&scope.check.batch.version_vector).ok();
                matches!((current, accepted), (Some(current), Some(accepted)) if current.includes_vv(&accepted))
            });
        if durable
            && let Some(live) = self
                .open
                .get_mut(&scope.target.workspace)
                .and_then(|open| open.documents.get_mut(&scope.target.resource))
            && import_staged(live, &staged)?
        {
            // Durable source remains retained. Do not erase a mixed cache or
            // pretend an ACK after an unexpected causal merge failure.
            return Err(Error::bare(Code::CorruptState));
        }
        outcome?;
        let sequence = sequence.ok_or_else(|| Error::bare(Code::Internal))?;
        if !staged.scope.check.batch.updates.is_empty() {
            self.record_shared_task_commit(
                staged.scope.target.workspace,
                staged.scope.target.resource,
                sequence,
                staged.scope.check.batch.version_vector.clone(),
            );
        }
        Ok(CommittedCollaboratorImport {
            updates: staged.scope.check.batch.updates.clone(),
            scope: staged.scope,
            source_version: staged.source_version,
            sequence,
        })
    }

    /// The content resources of a shared workspace this Store holds: what a
    /// live session offers `ResourceHave` for. Kind 1 only; a managed
    /// Manifest is not content.
    pub fn collaborator_content_resources(
        &mut self,
        workspace: WorkspaceId,
    ) -> Result<Vec<DocumentId>> {
        self.workspace(workspace)?;
        Ok(self.open[&workspace]
            .repo
            .resource_descriptors()?
            .into_iter()
            .filter(|descriptor| {
                descriptor.workspace == workspace
                    && descriptor.kind == crate::collaboration::ResourceKind::Content
                    && descriptor.format == 1
            })
            .map(|descriptor| descriptor.resource)
            .collect())
    }

    /// A Viewer may acknowledge accepted ingress; it still cannot publish
    /// content. The adapter must serialize only its canonical Accepted receipt.
    pub fn publish_collaborator_receipt(
        &mut self,
        committed: &CommittedCollaboratorImport,
        authority: &dyn Authority,
        recheck: &mut dyn FnMut() -> Result<()>,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.publish_collaborator_scope(&committed.scope, authority, recheck, publish)
    }
}
