// SPDX-License-Identifier: MPL-2.0

//! A shared workspace's ordinary operations on its own device.
//!
//! Every call admits the workspace's placement Profile, as the Actor the
//! host's [`LocalMember`](crate::shared_local::LocalMember) supplies, against
//! the signed membership: any active member reads, and writers are whoever
//! [`can_write_content`] allows. The write then goes through one repository
//! transaction that rechecks the governance position it was admitted at.
//!
//! **Cost on a keystroke.** Admission reads the workspace's catalog row and
//! the governance document's stored position (two indexed rows) and answers
//! from a projection cached against that position; the governance unit is
//! replayed and projected again only when its position moves. A content
//! update is checked for missing causal ancestors from its own header — the
//! update's size, not the document's — and imported into the live replica
//! like any private update; nothing forks the document.

use super::*;
use crate::collaboration::{
    Actor, Authority, Generation, ResourceDescriptor, ResourceKind, Role, can_write_content,
};
use crate::ports::UpdateOrigin;
use crate::scoped_content::{Carrier, ContentOrigin, Delivery};
use crate::shared_local::{LocalAccess, LocalCommit, LocalCommitted, NewDocument, Refused};
use std::sync::Arc;

/// Per-workspace state for a shared workspace. Lives and dies with `Open`,
/// so a reopened workspace starts clean.
#[derive(Default)]
pub(super) struct LocalState {
    cut: Option<GovernanceCut>,
    /// Resources added by manifest updates that are imported and queued but
    /// not yet flushed. The flush that makes the entries durable appends
    /// their descriptors in the same transaction.
    pending: BTreeSet<DocumentId>,
    /// The write admission the queued updates were imported under, so the
    /// flush that follows on the same keystroke need not read placement and
    /// governance again. Its governance position is still compared under the
    /// writer; a mismatch re-admits rather than trusting it.
    queued: Option<(u64, Admitted)>,
}

/// One governance position's projection, as admission needs it.
struct GovernanceCut {
    epoch: u64,
    /// The governance row's stored position, exactly as read: the cache key.
    row_version: Vec<u8>,
    /// The same position decoded: what the commit compares under its writer.
    version: loro::VersionVector,
    members: BTreeMap<ProfileId, (Generation, Option<Role>)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Access {
    Read,
    Write,
}

/// A member admitted for one call.
#[derive(Clone)]
pub(super) struct Admitted {
    actor: Actor,
    generation: Generation,
    genesis: crate::collaboration::FactId,
    governance_version: loro::VersionVector,
    authority: Arc<dyn Authority + Send + Sync>,
}

/// Refused without a member able to act: the code every shared workspace
/// answered before this path existed, so a host that installs nothing sees
/// exactly the old behavior.
fn no_local_member() -> Error {
    Error::new(
        Code::ReadOnly,
        "no member can act in this shared workspace on this device",
    )
}

fn not_a_writer() -> Error {
    Error::new(Code::Forbidden, "this member cannot write here")
}

impl<C: Catalog, B: Backend> Store<C, B> {
    /// Install who acts for local clients in shared workspaces. Replacing it
    /// drops every cached governance projection.
    pub fn set_local_access(&mut self, access: LocalAccess) {
        self.local_access = Some(access);
        self.local_epoch = self.local_epoch.wrapping_add(1);
        for open in self.open.values_mut() {
            open.local.cut = None;
        }
    }

    /// Whether the local member may write `workspace`, for a room to answer
    /// its join with the right permission. A private workspace answers `true`
    /// without any further read; so does a workspace that is not open.
    pub fn local_member_may_write(&mut self, workspace: WorkspaceId) -> bool {
        if !self
            .open
            .get(&workspace)
            .is_some_and(|open| open.shared.is_some())
        {
            return true;
        }
        self.admit_local(workspace, Access::Write).is_ok()
    }

    /// The feature refusal for `workspace`, if `error` is the old shared
    /// refusal. Every other error, and every private workspace, is unchanged.
    pub(super) fn refused_if_shared(
        &self,
        workspace: WorkspaceId,
        refused: Refused,
        error: Error,
    ) -> Error {
        if error.code() == Code::ReadOnly
            && self
                .open
                .get(&workspace)
                .is_some_and(|open| open.shared.is_some())
        {
            refused.error()
        } else {
            error
        }
    }

    /// Admit the local member for one call on an open shared workspace.
    pub(super) fn admit_local(
        &mut self,
        workspace: WorkspaceId,
        access: Access,
    ) -> Result<Admitted> {
        let local = self.local_access.clone().ok_or_else(no_local_member)?;
        // The placement projection: written in the same catalog transaction as
        // the root unit on a move, re-projected when a remote unit lands, and
        // one indexed row. Moving the workspace to another Profile changes the
        // acting member, which then has to be a member itself.
        let placement = self
            .catalog
            .workspace(workspace)?
            .ok_or_else(|| Error::bare(Code::WorkspaceNotFound))?
            .owner;
        let actor = local.member.acting(workspace, placement)?;
        if actor.profile != placement {
            return Err(Error::new(
                Code::Forbidden,
                "the local member is not the workspace's placement Profile",
            ));
        }
        local.authority.check_current(workspace, &actor)?;
        let (genesis, governance) = {
            let receipt = self.open[&workspace]
                .shared
                .as_ref()
                .ok_or_else(no_local_member)?;
            (receipt.genesis_id, receipt.genesis.body.governance)
        };
        let row_version = self.open[&workspace]
            .repo
            .document(governance)?
            .ok_or_else(|| Error::bare(Code::CorruptState))?
            .version_vector;
        let epoch = self.local_epoch;
        let fresh = self.open[&workspace]
            .local
            .cut
            .as_ref()
            .is_some_and(|cut| cut.epoch == epoch && cut.row_version == row_version);
        if !fresh {
            let projection = self
                .load_governance(workspace, local.authority.as_ref())?
                .project(local.authority.as_ref())?;
            let version = if row_version.is_empty() {
                loro::VersionVector::default()
            } else {
                loro::VersionVector::decode(&row_version)
                    .map_err(|_| Error::bare(Code::CorruptState))?
            };
            let members = projection
                .members
                .into_iter()
                .map(|(profile, (generation, _, role))| (profile, (generation, role)))
                .collect();
            self.open.get_mut(&workspace).expect("opened").local.cut = Some(GovernanceCut {
                epoch,
                row_version,
                version,
                members,
            });
        }
        let cut = self.open[&workspace]
            .local
            .cut
            .as_ref()
            .expect("projected above");
        let (generation, role) = cut
            .members
            .get(&actor.profile)
            .copied()
            .ok_or_else(|| Error::new(Code::Forbidden, "not a member of this workspace"))?;
        let role = role.ok_or_else(|| Error::new(Code::Forbidden, "no longer a member"))?;
        if access == Access::Write && !can_write_content(role) {
            return Err(not_a_writer());
        }
        Ok(Admitted {
            actor,
            generation,
            genesis,
            governance_version: cut.version.clone(),
            authority: local.authority,
        })
    }

    /// `ensure_open` for an operation a member may perform. A private
    /// workspace runs exactly `ensure_open`'s checks and answers `None`.
    pub(super) fn ensure_member_open(
        &mut self,
        workspace: WorkspaceId,
        access: Access,
    ) -> Result<Option<Admitted>> {
        self.open_workspace_state(workspace, false)?;
        let open = &self.open[&workspace];
        if open.shared.is_some() {
            return self.admit_local(workspace, access).map(Some);
        }
        if open.repo.shared_activation()?.is_some() {
            // Activated behind this cached repository: refuse until reopened.
            return Err(Error::bare(Code::ReadOnly));
        }
        Ok(None)
    }

    /// One update from a local client to a shared workspace, after admission.
    /// Validated and imported like a private update, then queued for the
    /// shared flush; nothing is durable when this returns.
    pub(super) fn apply_local_update(
        &mut self,
        workspace: WorkspaceId,
        document: DocumentId,
        bytes: Vec<u8>,
        at: Timestamp,
        origin: UpdateOrigin,
        admitted: Admitted,
    ) -> Result<()> {
        let origin = local_origin(&admitted, &origin)?;
        let is_manifest = self.open[&workspace].is_manifest(document);
        if is_manifest {
            if self.open[&workspace].manifest.frame_is_known(&bytes) {
                return Ok(());
            }
            let staged = self.open[&workspace].manifest.staged(&bytes)?;
            let added = self.manifest_change(workspace, &staged, None)?;
            let open = self.open.get_mut(&workspace).expect("opened");
            open.manifest.import(&bytes)?;
            open.local.pending.extend(added);
        } else {
            let open = self.open.get_mut(&workspace).expect("opened");
            content_descriptor(&open.repo, document, admitted.genesis)?;
            let live = open.documents.get_mut(&document).expect("ensured");
            // One header decode answers both "already have it" and "are its
            // ancestors here".
            if complete_update(live.doc(), &bytes)? {
                return Ok(());
            }
            live.import(&bytes)?;
        }
        let epoch = self.local_epoch;
        let open = self.open.get_mut(&workspace).expect("opened");
        open.windows
            .entry(document)
            .or_insert_with(|| CommitWindow::new(document))
            .push_retained(bytes, at, origin, None);
        open.local.queued = match open.local.queued.take() {
            Some((_, earlier)) if earlier.actor != admitted.actor => None,
            _ => Some((epoch, admitted)),
        };
        Ok(())
    }

    /// What a staged manifest adds, after refusing what a shared manifest may
    /// not do: change the workspace's own settings, or name a resource that is
    /// already described, held here as bytes, or owned by another workspace.
    /// `creating` is the one new document row the same commit plants.
    fn manifest_change(
        &self,
        workspace: WorkspaceId,
        staged: &Manifest,
        creating: Option<DocumentId>,
    ) -> Result<BTreeSet<DocumentId>> {
        let open = &self.open[&workspace];
        let receipt = open.shared.as_ref().ok_or_else(no_local_member)?;
        if staged.meta_value() != open.manifest.meta_value() {
            // Name, icon, color and lifecycle belong to governance once shared;
            // the sharing stamp and schema never change after activation.
            return Err(Refused::Appearance.error());
        }
        if !staged.matches_shared(receipt) {
            return Err(Error::bare(Code::Forbidden));
        }
        let before = open.manifest.resource_ids();
        let added: BTreeSet<DocumentId> =
            staged.resource_ids().difference(&before).copied().collect();
        for id in &added {
            if *id == open.manifest_id || *id == receipt.genesis.body.governance {
                return Err(Error::new(Code::Forbidden, "not a content resource"));
            }
            // A descriptor outlives its entry: an id once named here, then
            // removed, can never name a different resource later.
            if open.local.pending.contains(id) || open.repo.resource_descriptor(*id)?.is_some() {
                return Err(Error::new(
                    Code::Forbidden,
                    "that resource id was already used in this workspace",
                ));
            }
            if self.catalog.locate(*id)?.is_some() {
                return Err(Error::new(
                    Code::Forbidden,
                    "that resource belongs to another workspace",
                ));
            }
            if Some(*id) != creating && open.repo.document(*id)?.is_some() {
                // Retained bytes (a document moved away, or an unpublished
                // creation) are not shared by being named.
                return Err(Error::new(
                    Code::Forbidden,
                    "retained bytes cannot be published into a shared workspace",
                ));
            }
        }
        Ok(added)
    }

    /// Commit what is queued for one document of a shared workspace.
    pub(super) fn flush_local(
        &mut self,
        workspace: WorkspaceId,
        document: DocumentId,
        at: Timestamp,
    ) -> Result<Option<u64>> {
        if self.local_access.is_none() {
            // Exactly the old answer while no member can act here.
            return Err(no_local_member());
        }
        {
            let open = &self.open[&workspace];
            if open.position(document).is_none()
                || open.windows.get(&document).is_none_or(|w| w.is_empty())
            {
                return Ok(None);
            }
        }
        let is_manifest = self.open[&workspace].is_manifest(document);
        let epoch = self.local_epoch;
        let cached = match self
            .open
            .get_mut(&workspace)
            .expect("opened")
            .local
            .queued
            .take()
        {
            Some((at_epoch, admitted)) if at_epoch == epoch => Some(admitted),
            _ => None,
        };
        let reused = cached.is_some();
        let mut result = match cached {
            Some(admitted) => self.commit_window(workspace, document, at, &admitted),
            None => self.admit_and_commit(workspace, document, at),
        };
        if reused
            && result
                .as_ref()
                .is_err_and(|e| e.code() == Code::IdempotencyConflict)
        {
            // Governance moved since the update was admitted: decide again at
            // the current position instead of dropping the member's work.
            result = self.admit_and_commit(workspace, document, at);
        }
        let committed = match result {
            Ok(Some(committed)) => committed,
            Ok(None) => return Ok(None),
            Err(error) => {
                self.discard_refused(workspace, document, &error);
                return Err(error);
            }
        };
        if is_manifest {
            let open = self.open.get_mut(&workspace).expect("opened");
            open.local.pending.clear();
            let entries = open.manifest.entries();
            let _ = open.repo.reindex(&entries);
            let _ = self.reconcile_document_locations(workspace);
        }
        // Deliberately no `committed`/`sync_dirty` record: projection workers,
        // events and own-device sync stay closed for shared workspaces, and
        // the room that carried the update relays it to its members itself.
        Ok(Some(committed.head))
    }

    fn admit_and_commit(
        &mut self,
        workspace: WorkspaceId,
        document: DocumentId,
        at: Timestamp,
    ) -> Result<Option<crate::lifecycle::CommittedWindow>> {
        let admitted = self.admit_local(workspace, Access::Write)?;
        self.commit_window(workspace, document, at, &admitted)
    }

    /// One attempt to commit a document's queued window as `admitted`.
    fn commit_window(
        &mut self,
        workspace: WorkspaceId,
        document: DocumentId,
        at: Timestamp,
        admitted: &Admitted,
    ) -> Result<Option<crate::lifecycle::CommittedWindow>> {
        let open = self.open.get_mut(&workspace).expect("opened");
        let is_manifest = open.is_manifest(document);
        let (version_vector, frontiers) = open.position(document).expect("checked above");
        let descriptors: Vec<ResourceDescriptor> = if is_manifest {
            open.local
                .pending
                .iter()
                .map(|resource| content(workspace, *resource, admitted.genesis))
                .collect()
        } else {
            Vec::new()
        };
        let kind = if is_manifest {
            ResourceKind::Manifest
        } else {
            ResourceKind::Content
        };
        let receipt = open.shared.as_ref().ok_or_else(no_local_member)?;
        let window = open.windows.get_mut(&document).expect("checked above");
        let repo = &mut open.repo;
        window.commit(version_vector, frontiers, at, |batch| {
            if !batch.origins.iter().all(|origin| {
                matches!(origin, UpdateOrigin::SharedContentV1 { delivery }
                    if delivery.actor == admitted.actor && delivery.generation == admitted.generation)
            }) {
                return Err(not_a_writer());
            }
            let commit = LocalCommit {
                kind,
                receipt,
                governance_version: admitted.governance_version.clone(),
                batch,
                descriptors: descriptors.clone(),
                create: None,
            };
            commit_admitted(admitted, workspace, repo, &commit).and_then(|done| match done {
                LocalCommitted::Committed(head) => Ok(head),
                LocalCommitted::Replayed(_) => Err(Error::bare(Code::Internal)),
            })
        })
    }

    /// Refused work stays with the client that sent it: a window the member
    /// may no longer commit is dropped, and the live replica that imported it
    /// is reloaded from durable state on next use. Storage failures keep the
    /// window for a retry, as a private flush does.
    fn discard_refused(&mut self, workspace: WorkspaceId, document: DocumentId, error: &Error) {
        if !matches!(
            error.code(),
            Code::Forbidden | Code::ReadOnly | Code::IdempotencyConflict
        ) {
            return;
        }
        let Some(open) = self.open.get_mut(&workspace) else {
            return;
        };
        if open.is_manifest(document) {
            // The manifest cannot be evicted on its own; the workspace reopens
            // from disk. Any other queued window here is this same member's.
            self.open.remove(&workspace);
        } else {
            open.windows.remove(&document);
            open.documents.remove(&document);
        }
    }

    /// One Store-side manifest edit in a shared workspace (create, rename,
    /// trash): made on a copy, checked, committed with the descriptors it
    /// adds and the row it plants, and only then taken by the live manifest.
    /// Returns the delta for the room.
    pub(super) fn edit_local_manifest(
        &mut self,
        workspace: WorkspaceId,
        at: Timestamp,
        edit: impl FnOnce(&mut Manifest) -> Result<()>,
        create: Option<NewDocument>,
    ) -> Result<(Vec<u8>, LocalCommitted)> {
        let manifest_id = self.open[&workspace].manifest_id;
        // Queued manifest frames first, so this commit's position never
        // claims bytes the journal does not hold.
        self.flush_local(workspace, manifest_id, at)?;
        let admitted = self.admit_local(workspace, Access::Write)?;
        let (staged, delta) = {
            let open = &self.open[&workspace];
            let before = open.manifest.version();
            let mut staged = open.manifest.fork()?;
            edit(&mut staged)?;
            let delta = staged.export_updates_since(&before)?;
            (staged, delta)
        };
        let added = self.manifest_change(workspace, &staged, create.as_ref().map(|new| new.id))?;
        if let Some(new) = &create
            && !added.contains(&new.id)
        {
            return Err(Error::bare(Code::Internal));
        }
        let origin = local_origin(&admitted, &UpdateOrigin::Store)?;
        let batch = crate::ports::UpdateBatch {
            document: manifest_id,
            updates: vec![delta.clone()],
            version_vector: staged.version().encode(),
            frontiers: staged.frontiers().encode(),
            received_at: at,
            origins: vec![origin],
        };
        let open = self.open.get_mut(&workspace).expect("opened");
        let commit = LocalCommit {
            kind: ResourceKind::Manifest,
            receipt: open.shared.as_ref().ok_or_else(no_local_member)?,
            governance_version: admitted.governance_version.clone(),
            batch: &batch,
            descriptors: added
                .iter()
                .map(|resource| content(workspace, *resource, admitted.genesis))
                .collect(),
            create,
        };
        let done = commit_admitted(&admitted, workspace, &mut open.repo, &commit)?;
        if matches!(done, LocalCommitted::Committed(_)) {
            open.manifest.import(&delta)?;
            let entries = open.manifest.entries();
            open.repo.reindex(&entries)?;
            let _ = self.reconcile_document_locations(workspace);
        }
        Ok((delta, done))
    }

    /// A seeded creation in a shared workspace: the entry, its descriptor, the
    /// document row, its first update and the idempotency record, in one
    /// transaction.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn create_local_seeded(
        &mut self,
        workspace: WorkspaceId,
        admitted: Admitted,
        title: &str,
        kind: &str,
        parent: Option<DocumentId>,
        index: Option<usize>,
        creation: crate::shared_local::CreationRecord,
        document: DocumentId,
        recover_candidate: bool,
        validation: LiveDocument,
        initial_update: Vec<u8>,
        attribution: Option<&str>,
        at: Timestamp,
    ) -> Result<SeededCreation> {
        if recover_candidate && self.open[&workspace].repo.document(document)?.is_some() {
            // A retry of a creation that already landed: content and entry
            // were committed together, so the entry is there too.
            return self.replay_local_seed(workspace, document, kind);
        }
        let new = NewDocument {
            id: document,
            initial: Some(crate::shared_local::InitialContent {
                bytes: initial_update,
                version_vector: validation.encoded_version(),
                frontiers: validation.encoded_frontiers(),
                origin: local_origin(&admitted, &UpdateOrigin::Store)?,
            }),
            creation: Some(creation),
        };
        let (delta, done) = self.edit_local_manifest(
            workspace,
            at,
            |manifest| {
                let _attributed = attribution.map(|message| manifest.attribute_commits(message));
                manifest.add_document_at(document, title, kind, parent, index)
            },
            Some(new),
        )?;
        match done {
            LocalCommitted::Replayed(seeded) => {
                self.replay_local_seed(workspace, seeded.document, kind)
            }
            LocalCommitted::Committed(_) => {
                let open = self.open.get_mut(&workspace).expect("opened");
                if !open.documents.contains_key(&document) {
                    let live = open_document(&open.repo, document)?.into_value();
                    live.set_peer_id(self.peer_id)?;
                    open.documents.insert(document, live);
                }
                let initial_update = first_update(&open.repo, document)?;
                self.catalog.record_location(document, workspace)?;
                Ok(SeededCreation {
                    document,
                    initial_update,
                    replayed: false,
                    manifest_delta: Some(delta),
                })
            }
        }
    }

    fn replay_local_seed(
        &mut self,
        workspace: WorkspaceId,
        document: DocumentId,
        kind: &str,
    ) -> Result<SeededCreation> {
        let open = &self.open[&workspace];
        let entry = open
            .manifest
            .entries()
            .into_iter()
            .find(|entry| entry.id == document)
            .ok_or_else(|| {
                Error::new(
                    Code::Forbidden,
                    "retained bytes cannot be published into a shared workspace",
                )
            })?;
        if entry.kind != kind {
            return Err(Error::new(
                Code::IdempotencyConflict,
                "the candidate identity belongs to another manifest kind",
            ));
        }
        Ok(SeededCreation {
            document,
            initial_update: first_update(&open.repo, document)?,
            replayed: true,
            manifest_delta: None,
        })
    }
}

/// The admitted commit under the host's current-authority fence: revocation
/// cannot interleave with the transaction that rechecks governance.
fn commit_admitted<W: WorkspaceRepo>(
    admitted: &Admitted,
    workspace: WorkspaceId,
    repo: &mut W,
    commit: &LocalCommit<'_>,
) -> Result<LocalCommitted> {
    let mut done = None;
    admitted
        .authority
        .with_current(workspace, &admitted.actor, &mut || {
            admitted
                .authority
                .check_current(workspace, &admitted.actor)?;
            done = Some(repo.commit_shared_local(commit)?);
            Ok(())
        })?;
    done.ok_or_else(|| Error::bare(Code::Internal))
}

/// The origin every queued update of `admitted` carries: who delivered it and
/// through which local adapter. Opaque bytes, so no claimed author. Only the
/// local adapters carry a member's write here; peer and Cloud delivery into a
/// shared workspace stays closed, with the old refusal.
fn local_origin(admitted: &Admitted, origin: &UpdateOrigin) -> Result<UpdateOrigin> {
    let carrier = match origin {
        UpdateOrigin::Store => Carrier::Store {},
        UpdateOrigin::LocalClient { client_id } => Carrier::LocalClient {
            client_id: *client_id,
        },
        _ => return Err(Error::bare(Code::ReadOnly)),
    };
    Ok(UpdateOrigin::SharedContentV1 {
        delivery: Delivery {
            content_origin: ContentOrigin::Opaque,
            actor: admitted.actor.clone(),
            generation: admitted.generation,
            carrier,
            reported_author: None,
        },
    })
}

fn content(
    workspace: WorkspaceId,
    resource: DocumentId,
    genesis: crate::collaboration::FactId,
) -> ResourceDescriptor {
    ResourceDescriptor {
        workspace,
        resource,
        kind: ResourceKind::Content,
        format: 1,
        genesis,
    }
}

pub(super) fn content_descriptor<W: WorkspaceRepo>(
    repo: &W,
    document: DocumentId,
    genesis: crate::collaboration::FactId,
) -> Result<()> {
    let descriptor = repo
        .resource_descriptor(document)?
        .ok_or_else(|| Error::new(Code::Forbidden, "not a resource of this workspace"))?;
    if descriptor.kind != ResourceKind::Content || descriptor.genesis != genesis {
        return Err(Error::new(Code::Forbidden, "not a content resource"));
    }
    if descriptor.format != 1 {
        return Err(Error::bare(Code::SchemaTooNew));
    }
    Ok(())
}

fn first_update<W: WorkspaceRepo>(repo: &W, document: DocumentId) -> Result<Vec<u8>> {
    repo.updates_after(document, None)?
        .into_iter()
        .find(|update| update.seq == 1)
        .map(|update| update.bytes)
        .ok_or_else(|| Error::bare(Code::CorruptState))
}

/// Whether this replica already holds every operation of an update, after
/// refusing one whose causal ancestors it lacks — from the update's own
/// header: Loro would park such an update, apply nothing, and could later
/// apply it with no journal row behind it. Proportional to the update.
pub(super) fn complete_update(doc: &loro::LoroDoc, bytes: &[u8]) -> Result<bool> {
    let rejected = |detail: &str| Error::new(Code::CrdtRejected, detail.to_owned());
    let meta = loro::LoroDoc::decode_import_blob_meta(bytes, true)
        .map_err(|_| rejected("unreadable update"))?;
    let have = doc.oplog_vv();
    if have.includes_vv(&meta.partial_end_vv) {
        return Ok(true);
    }
    match meta.mode {
        loro::EncodedBlobMode::Updates => {
            let chained = meta
                .partial_start_vv
                .iter()
                .all(|(peer, start)| have.get(peer).copied().unwrap_or(0) >= *start);
            if !chained || !meta.start_frontiers.iter().all(|id| have.includes_id(id)) {
                return Err(rejected("update has missing causal ancestors"));
            }
            Ok(false)
        }
        // A whole snapshot from a client is rare; stage it on a copy.
        loro::EncodedBlobMode::Snapshot => {
            let staged = doc.fork();
            let status = staged
                .import(bytes)
                .map_err(|_| rejected("snapshot rejected"))?;
            if status.pending.is_some() || staged.is_shallow() {
                return Err(rejected("snapshot is incomplete"));
            }
            Ok(false)
        }
        _ => Err(rejected("unsupported update encoding")),
    }
}

/// The open-time descriptor rule. Descriptors are an append-only superset of
/// the manifest's resources: every resource the manifest names has its exact
/// descriptor; a descriptor whose entry has since gone stays, still bound to
/// this workspace and genesis and still content, so its id can never be
/// re-described as anything else. Exactly one manifest and one governance
/// descriptor, the activation's own.
pub(super) fn descriptors_cover(
    stored: &[ResourceDescriptor],
    expected: &[ResourceDescriptor],
    receipt: &crate::collaboration::ActivationReceipt,
) -> bool {
    let body = &receipt.genesis.body;
    let by_resource: BTreeMap<DocumentId, &ResourceDescriptor> = stored
        .iter()
        .map(|descriptor| (descriptor.resource, descriptor))
        .collect();
    if by_resource.len() != stored.len() {
        return false;
    }
    let bound = stored.iter().all(|descriptor| {
        descriptor.workspace == body.basis.workspace
            && descriptor.genesis == receipt.genesis_id
            && match descriptor.kind {
                ResourceKind::Content => {
                    descriptor.format == 1
                        && descriptor.resource != body.manifest
                        && descriptor.resource != body.governance
                }
                ResourceKind::Manifest => descriptor.resource == body.manifest,
                ResourceKind::Governance => descriptor.resource == body.governance,
            }
    });
    let authorities = stored
        .iter()
        .filter(|descriptor| descriptor.kind != ResourceKind::Content)
        .count();
    bound
        && authorities == 2
        && expected
            .iter()
            .all(|descriptor| by_resource.get(&descriptor.resource) == Some(&descriptor))
}
