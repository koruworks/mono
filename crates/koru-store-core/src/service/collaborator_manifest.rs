// SPDX-License-Identifier: MPL-2.0

//! Trusted Live adapter phases for a shared workspace's **Manifest** (its
//! list of documents: a document created, renamed, moved, trashed or
//! restored), beside [`super::collaborator_content`]'s phases for edits to a
//! document. Peer identity comes from the authenticated session Context; the
//! placed actor comes only from the original local read.
//!
//! **What comes in** is a Manifest change and nothing else. It is judged by
//! the update gate content uses ([`crate::bootstrap::admit_received_updates`]:
//! the change's bounds, the content budget, only Loro's own computed bytes
//! kept), then by the strict reader a Join's capture uses and the rules for
//! the nodes already there ([`Manifest::judge_received`]), then by the rule
//! the local path applies to a shared Manifest change (`manifest_change`:
//! the workspace's own settings and sharing stamp unchanged, no entry
//! removed and no reserved or already described id added). Foreign local
//! ownership records an unavailable disposition; only absent resources
//! without retained rows can be materialized here.
//! The documents it introduces are derived here, never stated by the
//! sender. An empty new document or its local disposition is written in the
//! same transaction as the change:
//! their content follows as ordinary content transfers, under every bound,
//! budget and status those have (Q56, Q57).
//!
//! **Who may send one** is who may send content: the delivering peer a
//! current writer (Owner, Admin, Editor), this device's own member a current
//! reader, both from stored governance, checked again at the commit (Q54).
//! A Viewer, a removed member and a non-member are refused at the prepare.
//!
//! **What goes out** is exported from the Manifest's durable position only,
//! never from a local change not yet committed.
use super::*;
use crate::collaboration::{Authority, ResourceKind};
use crate::collaborator_live::version;
use crate::ports::{UpdateBatch, UpdateOrigin};
use crate::scoped_content::{
    Carrier, Ceiling, Commit, ContentOrigin, Context, Delivery, ManifestCommit, Snapshot, Target,
    UnavailableResourceReason,
};

struct Scope {
    target: Target,
    peer: Context,
    local: LocalReadPublication,
    check: Commit,
}

/// The Manifest's accepted durable position going out: the source, its
/// frozen frontier, and the content resources this side held at that
/// moment. Locally unavailable entries are still in the Manifest but do
/// not have a descriptor to offer.
pub struct PreparedManifestSnapshot {
    scope: Scope,
    source: loro::LoroDoc,
    frontiers: loro::Frontiers,
    resources: Vec<DocumentId>,
}

impl PreparedManifestSnapshot {
    pub fn version(&self) -> &loro::VersionVector {
        &self.scope.check.content_version
    }

    /// The content resources this side held when the export was prepared.
    pub fn resources(&self) -> &[DocumentId] {
        &self.resources
    }

    /// Worker-only, outside Store/authority guards: the durable Manifest's
    /// operations beyond `have` (intersected with what it holds).
    pub fn export_since(&self, have: &loro::VersionVector) -> Result<Snapshot> {
        let frozen = self
            .source
            .fork_at(&self.frontiers)
            .map_err(|_| Error::bare(Code::CrdtRejected))?;
        if frozen.is_shallow() || frozen.oplog_vv() != self.scope.check.content_version {
            return Err(Error::bare(Code::CrdtRejected));
        }
        version::encode(have)?;
        let known = frozen.oplog_vv().intersection(have);
        let bytes = frozen
            .export(loro::ExportMode::updates(&known))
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

/// A received Manifest change, prepared at this side's accepted position.
pub struct PreparedManifestImport {
    scope: Scope,
    source: loro::LoroDoc,
    frontiers: loro::Frontiers,
    source_version: loro::VersionVector,
    updates: Vec<u8>,
}

/// Judged by the gate and the Manifest's own rules; committed next.
pub struct StagedManifestImport {
    scope: Scope,
    source_version: loro::VersionVector,
    candidate: Manifest,
    updates: Vec<u8>,
}

/// What staging a Manifest change came to, short of an error.
pub enum ManifestStaging {
    Staged(StagedManifestImport),
    /// Its operations are past the budget the caller gave: it waits.
    /// Nothing was imported.
    OverBudget {
        ops: u64,
    },
}

/// Exists only after the durable commit returned successfully.
pub struct CommittedManifestImport {
    source_version: loro::VersionVector,
    updates: Vec<Vec<u8>>,
    added: Vec<DocumentId>,
}

impl CommittedManifestImport {
    pub fn source_version(&self) -> &loro::VersionVector {
        &self.source_version
    }
    /// The bytes Loro computed for what the change added, for this device's
    /// Manifest Rooms. Never the peer's raw bytes.
    pub fn updates(&self) -> &[Vec<u8>] {
        &self.updates
    }
    /// The documents the change introduced, each now held here, empty.
    pub fn added(&self) -> &[DocumentId] {
        &self.added
    }
}

impl PreparedManifestImport {
    /// Everything the transfer declares is already held: a duplicate.
    pub fn holds_source(&self) -> bool {
        self.scope
            .check
            .content_version
            .includes_vv(&self.source_version)
    }

    /// Worker-only: the update gate on a fork of the accepted Manifest, then
    /// the Manifest's own rules on what it made. `staged` is set to the
    /// operations the gate imported (or set out to), whatever the outcome,
    /// for the caller to charge. `CorruptState` is what no honest device
    /// sends; `CrdtRejected` a change past the bounds an honest one can
    /// pass; `Forbidden` what this device does not accept.
    pub fn stage_within(self, budget: u64, staged: &mut u64) -> Result<ManifestStaging> {
        let trusted = self
            .source
            .fork_at(&self.frontiers)
            .map_err(|_| Error::bare(Code::CrdtRejected))?;
        if trusted.is_shallow() || trusted.oplog_vv() != self.scope.check.content_version {
            return Err(Error::bare(Code::CrdtRejected));
        }
        let before = trusted.fork();
        let known = trusted.oplog_vv();
        let admitted = match crate::bootstrap::admit_received_updates(
            trusted,
            vec![self.updates],
            budget,
            staged,
        )? {
            crate::bootstrap::Admission::Admitted(admitted) => admitted,
            crate::bootstrap::Admission::OverBudget { ops } => {
                return Ok(ManifestStaging::OverBudget { ops });
            }
        };
        // Nothing past the declared source position, and all of it present.
        let added = admitted.doc.oplog_vv();
        if added.iter().any(|(peer, end)| {
            *end > known.get(peer).copied().unwrap_or(0)
                && self.source_version.get(peer).copied().unwrap_or(0) < *end
        }) || !added.includes_vv(&self.source_version)
        {
            return Err(Error::bare(Code::CrdtRejected));
        }
        let candidate = Manifest::judge_received(&before, admitted.doc)?;
        Ok(ManifestStaging::Staged(StagedManifestImport {
            scope: self.scope,
            source_version: self.source_version,
            candidate,
            updates: admitted.updates,
        }))
    }
}

impl<C: Catalog, B: Backend> Store<C, B> {
    /// The shared Manifest's resource id: the one a live session states a
    /// `ResourceHave` for beside the content resources.
    pub fn collaborator_manifest_resource(&mut self, workspace: WorkspaceId) -> Result<DocumentId> {
        self.workspace(workspace)?;
        let open = &self.open[&workspace];
        if open.shared.is_none() {
            return Err(Error::bare(Code::Forbidden));
        }
        Ok(open.manifest_id)
    }

    /// The scope of one Manifest phase. `peer_writes`: the peer must be a
    /// current writer (a change coming in), else a current reader. `local_writes`:
    /// this device's placed member must be a current writer (a change going
    /// out), else a current reader.
    fn prepare_manifest_scope(
        &mut self,
        target: Target,
        peer: &Context,
        authority: &dyn Authority,
        peer_writes: bool,
        local_writes: bool,
    ) -> Result<(Scope, loro::Frontiers)> {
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
            self.scoped_basis(target, peer, authority, peer_writes, ResourceKind::Manifest)?;
        if local_writes {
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
                self.scoped_basis(target, &writer, authority, true, ResourceKind::Manifest)?;
            if local_descriptor != descriptor
                || local_governance != governance
                || local_version != governance_version
            {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
        }
        let open = &self.open[&target.workspace];
        if !open.is_manifest(target.resource) {
            return Err(Error::bare(Code::Forbidden));
        }
        // The durable position, never the live Manifest's unflushed frames.
        let state = open
            .repo
            .document(target.resource)?
            .ok_or_else(|| Error::bare(Code::VersionUnavailable))?;
        let durable = if state.version_vector.is_empty() {
            loro::VersionVector::default()
        } else {
            version::decode(&state.version_vector)?
        };
        let frontiers = loro::Frontiers::decode(&state.frontiers)
            .map_err(|_| Error::bare(Code::CorruptState))?;
        if !open.manifest.version().includes_vv(&durable) {
            return Err(Error::bare(Code::CorruptState));
        }
        let check = Commit {
            descriptor,
            governance,
            governance_version,
            content_version: durable.clone(),
            batch: UpdateBatch {
                document: target.resource,
                updates: vec![],
                version_vector: durable.encode(),
                frontiers: state.frontiers,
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
            frontiers,
        ))
    }

    /// What this side holds of the Manifest, for a `ResourceHave`: its
    /// accepted durable clock. Only metadata: the peer a current member,
    /// this device's member a current reader.
    pub fn prepare_collaborator_manifest_have(
        &mut self,
        target: Target,
        peer: &Context,
        authority: &dyn Authority,
    ) -> Result<loro::VersionVector> {
        let (scope, _) = self.prepare_manifest_scope(target, peer, authority, false, false)?;
        version::encode(&scope.check.content_version)?;
        Ok(scope.check.content_version)
    }

    /// The Manifest's durable position, to send `peer` what it lacks of it:
    /// this device's member a current writer, the peer a current reader.
    pub fn prepare_collaborator_manifest_snapshot(
        &mut self,
        target: Target,
        peer: &Context,
        authority: &dyn Authority,
    ) -> Result<PreparedManifestSnapshot> {
        let (scope, frontiers) =
            self.prepare_manifest_scope(target, peer, authority, false, true)?;
        let resources = self.collaborator_content_resources(target.workspace)?;
        let (source, _) = self.open[&target.workspace].manifest.pending_source();
        Ok(PreparedManifestSnapshot {
            scope,
            source,
            frontiers,
            resources,
        })
    }

    /// Fill exactly one already-ready output slot for a prepared Manifest
    /// export, under both audiences and the original local read.
    pub fn publish_collaborator_manifest_snapshot(
        &mut self,
        prepared: &PreparedManifestSnapshot,
        authority: &dyn Authority,
        recheck: &mut dyn FnMut() -> Result<()>,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let scope = &prepared.scope;
        scope.peer.fence.with_current(|| {
            authority.with_current(scope.target.workspace, &scope.peer.actor, &mut || {
                authority.check_current(scope.target.workspace, &scope.peer.actor)?;
                self.with_original_local_read(&scope.local, |repo, catalog, local, observation| {
                    repo.publish_collaborator_manifest(&scope.check, local, &mut || {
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

    /// A Manifest change from `peer`, prepared at this side's accepted
    /// position: the peer a current writer, this device's member a current
    /// reader. A Manifest with unflushed local frames waits
    /// (`IdempotencyConflict`).
    pub fn prepare_collaborator_manifest_import(
        &mut self,
        target: Target,
        peer: &Context,
        source_version: loro::VersionVector,
        updates: Vec<u8>,
        authority: &dyn Authority,
    ) -> Result<PreparedManifestImport> {
        if updates.is_empty() || updates.len() > crate::scoped_content::MAX_BATCH_BYTES {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        version::encode(&source_version)?;
        let (scope, frontiers) =
            self.prepare_manifest_scope(target, peer, authority, true, false)?;
        if self.open[&target.workspace].manifest.version() != scope.check.content_version {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let (source, _) = self.open[&target.workspace].manifest.pending_source();
        Ok(PreparedManifestImport {
            scope,
            source,
            frontiers,
            source_version,
            updates,
        })
    }

    /// Commit a judged Manifest change: the rule a shared Manifest change is
    /// held to locally, at the position it was judged at, then the documents
    /// it introduces (each an empty row and its descriptor) and its journal
    /// append in one transaction, under the peer's and this device's
    /// current authority. Then the live Manifest, the listing mirror and the
    /// catalog's document locations follow, as after a local flush.
    pub fn commit_collaborator_manifest_import(
        &mut self,
        staged: StagedManifestImport,
        authority: &dyn Authority,
        recheck: &mut dyn FnMut() -> Result<()>,
        at: Timestamp,
    ) -> Result<CommittedManifestImport> {
        let StagedManifestImport {
            scope,
            source_version,
            candidate,
            updates,
        } = staged;
        let workspace = scope.target.workspace;
        self.workspace(workspace)?;
        let manifest_id = self.open[&workspace].manifest_id;
        if scope.target.resource != manifest_id {
            return Err(Error::bare(Code::Forbidden));
        }
        // Judged at the position the live Manifest still stands at, or not
        // at all: a local change committed meanwhile is judged again.
        if self.open[&workspace].manifest.version() != scope.check.content_version {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let (added, reading_bindings) = self.manifest_additions(workspace, &candidate)?;
        let genesis = scope.target.genesis;
        let mut locations = Vec::with_capacity(added.len());
        let mut unavailable = BTreeMap::new();
        let repo = &self.open[&workspace].repo;
        for id in &added {
            let owner = self.catalog.locate(*id)?;
            if owner == Some(workspace) {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            if owner.is_some() {
                // A move may have left unowned bytes here. Do not open or
                // publish those bytes: only the local mark is installed.
                unavailable.insert(*id, UnavailableResourceReason::LocalIdCollision);
            } else if repo.document(*id)?.is_some() {
                return Err(shared_local::retained_resource());
            }
            locations.push((*id, owner));
        }
        for (parent, reading) in reading_bindings {
            if added.contains(&reading)
                && (unavailable.contains_key(&parent)
                    || repo.shared_resource_unavailable(genesis, parent)?)
            {
                unavailable
                    .entry(reading)
                    .or_insert(UnavailableResourceReason::ParentUnavailable);
            }
        }
        let available = added
            .into_iter()
            .filter(|resource| !unavailable.contains_key(resource))
            .collect::<Vec<_>>();
        let delivery = Delivery {
            content_origin: ContentOrigin::Opaque,
            actor: scope.peer.actor.clone(),
            generation: scope.peer.generation,
            carrier: scope.peer.carrier.clone(),
            reported_author: None,
        };
        delivery.validate()?;
        let check = Commit {
            descriptor: scope.check.descriptor.clone(),
            governance: scope.check.governance,
            governance_version: scope.check.governance_version.clone(),
            content_version: scope.check.content_version.clone(),
            batch: UpdateBatch {
                document: manifest_id,
                updates: vec![updates.clone()],
                version_vector: candidate.version().encode(),
                frontiers: candidate.frontiers().encode(),
                received_at: at,
                origins: vec![UpdateOrigin::SharedContentV1 { delivery }],
            },
        };
        let commit = ManifestCommit {
            check,
            added: available
                .iter()
                .map(|resource| crate::collaboration::ResourceDescriptor {
                    workspace,
                    resource: *resource,
                    kind: ResourceKind::Content,
                    format: 1,
                    genesis,
                })
                .collect(),
            unavailable: unavailable.into_iter().collect(),
        };
        let mut head = None;
        let outcome = scope.peer.fence.with_current(|| {
            authority.with_current(workspace, &scope.peer.actor, &mut || {
                authority.check_current(workspace, &scope.peer.actor)?;
                head = Some(self.with_original_local_read(
                    &scope.local,
                    |repo, catalog, local, observation| {
                        repo.commit_collaborator_manifest(&commit, local, &mut |effect| {
                            catalog.publish_manifest_locations(observation, &locations, &mut || {
                                recheck()?;
                                authority.check_current(workspace, &scope.peer.actor)?;
                                effect()
                            })
                        })
                    },
                )?);
                Ok(())
            })
        });
        // A catalog/transport failure can follow the workspace commit. Keep
        // the live Manifest coherent with what is durable either way.
        let durable = outcome.is_ok()
            || self.open[&workspace]
                .repo
                .document(manifest_id)?
                .is_some_and(|state| {
                    loro::VersionVector::decode(&state.version_vector)
                        .is_ok_and(|current| current.includes_vv(&candidate.version()))
                });
        if durable {
            let open = self.open.get_mut(&workspace).expect("opened");
            open.manifest.import(&updates)?;
            if open.manifest.version() != candidate.version() {
                return Err(Error::bare(Code::CorruptState));
            }
            let entries = open.manifest.entries();
            let _ = open.repo.reindex(&entries);
            let _ = self.reconcile_document_locations(workspace);
        }
        outcome?;
        let head = head.ok_or_else(|| Error::bare(Code::Internal))?;
        self.checkpoint_shared(workspace, manifest_id, head, at);
        self.record_shared_task_commit(workspace, manifest_id, head, candidate.version().encode());
        Ok(CommittedManifestImport {
            source_version,
            updates: vec![updates],
            added: available,
        })
    }
}
