// SPDX-License-Identifier: MPL-2.0

//! A shared workspace's ordinary operations on its own device.
//!
//! **Only a caller that states it serves a local client reaches any of this.**
//! The ordinary Store methods refuse a shared workspace (`read_only`) unless
//! they run through [`Store::local_client`], which the app-facing adapters —
//! the sync rooms and the document routes — call and nothing else does. A
//! replication, Cloud, projection or backup reader therefore keeps the old
//! refusal by construction, not by remembering to check.
//!
//! Inside a local-client call, every operation admits the Actor the host's
//! [`LocalMember`](crate::shared_local::LocalMember) supplies against the
//! signed membership: any active member reads, and writers are whoever
//! [`can_write_content`] allows. The write then goes through one repository
//! transaction that rechecks the governance position it was admitted at.
//!
//! **Cost on a keystroke.** Admission reads the workspace's catalog row, its
//! placement Profile row and the governance document's stored position and
//! answers from a projection cached against that position; the governance
//! unit is replayed and projected again only when its position moves. A
//! content update is imported into the live replica like any private update,
//! and refused (with the replica reloaded) if Loro reports anything pending;
//! nothing forks the document.

use super::*;
use crate::collaboration::{
    Actor, Authority, BindingEvidenceId, Generation, ResourceDescriptor, ResourceKind, Role,
    can_write_content,
};
use crate::ports::UpdateOrigin;
use crate::scoped_content::{Carrier, ContentOrigin, Delivery};
use crate::shared_local::{
    LocalAccess, LocalCommit, LocalCommitted, LocalSharing, NewDocument, Refused,
};
use std::sync::Arc;

/// Per-workspace state for a shared workspace. Lives and dies with `Open`,
/// so a reopened workspace starts clean.
#[derive(Default)]
pub(super) struct LocalState {
    publications: BTreeMap<DocumentId, crate::local_pending::LocalPublicationV1>,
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
    /// Generation, role and, in governance format 3, the binding the
    /// membership is pinned to. Pins and the reference map are part of the
    /// governance document, so any change to them moves its stored position
    /// and replaces this cut; verification depends on the unit's bytes alone.
    members: BTreeMap<
        ProfileId,
        (
            Generation,
            Option<crate::collaboration::FactId>,
            Option<Role>,
            Option<BindingEvidenceId>,
        ),
    >,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Access {
    Read,
    Write,
    /// A local client reading this device's own copy: a member's read, or,
    /// the one widening of this admission (W11), the read of a former
    /// member: this same placement Profile, acting from the device its
    /// membership was pinned to, admitted once and since removed or left.
    /// Only the copy readers take it (document list, manifest id, snapshot,
    /// updates since, version). The standing statement, the local read
    /// permit (sync room joins, and the collaborator content paths that take
    /// it as the local admission), blobs, the collaborator identity and
    /// every write keep `Read` or `Write` and keep refusing a former member.
    OwnCopy,
}

/// A member admitted for one call.
#[derive(Clone)]
pub(super) struct Admitted {
    pub(super) actor: Actor,
    pub(super) generation: Generation,
    pub(super) predecessor: Option<crate::collaboration::FactId>,
    /// The role admission found, which `local_sharing` states to the client.
    /// `None` only for a former member's [`Access::OwnCopy`] read.
    role: Option<Role>,
    pub(super) genesis: crate::collaboration::FactId,
    pub(super) governance_version: loro::VersionVector,
    pub(super) authority: Arc<dyn Authority + Send + Sync>,
}

/// A borrow of the Store for a caller that serves a local client of this
/// device. While it lives, shared workspaces admit the local member; when it
/// drops, they refuse again. Only the app-facing adapters take one.
pub struct LocalClient<'a, C: Catalog, B: Backend> {
    store: &'a mut Store<C, B>,
    previous: bool,
    previous_publication: Option<crate::local_pending::LocalPublicationV1>,
}

impl<C: Catalog, B: Backend> std::ops::Deref for LocalClient<'_, C, B> {
    type Target = Store<C, B>;
    fn deref(&self) -> &Store<C, B> {
        self.store
    }
}

impl<C: Catalog, B: Backend> std::ops::DerefMut for LocalClient<'_, C, B> {
    fn deref_mut(&mut self) -> &mut Store<C, B> {
        self.store
    }
}

impl<C: Catalog, B: Backend> Drop for LocalClient<'_, C, B> {
    fn drop(&mut self) {
        self.store.local_caller = self.previous;
        self.store.local_publication = self.previous_publication.take();
    }
}

/// The reads and writes a local client may make in a shared workspace answer
/// this when no member can act: no `LocalMember` installed, or the call did
/// not come through [`Store::local_client`]. The same code every shared
/// workspace answered before this path existed. Closed features answer their
/// typed [`Refused`] instead, with or without a member.
fn no_local_member() -> Error {
    Error::new(
        Code::ReadOnly,
        "no member can act in this shared workspace on this device",
    )
}

fn not_a_writer() -> Error {
    crate::local_pending::authoritative_denial("this member cannot write here")
}

impl<C: Catalog, B: Backend> Store<C, B> {
    /// Refuse a write into `workspace` from anyone once this device's own
    /// member (the placement Profile's acting member) has a membership that
    /// ended. Without a local member installed, or for a member this device
    /// never had, nothing changes: other checks decide.
    pub(super) fn refuse_into_an_ended_copy(
        &self,
        workspace: WorkspaceId,
        projection: &crate::collaboration::GovernanceProjection,
    ) -> Result<()> {
        let Some(local) = self.local_access.as_ref() else {
            return Ok(());
        };
        let Some(row) = self.catalog.workspace(workspace)? else {
            return Ok(());
        };
        let Ok(actor) = local.member.acting(workspace, row.owner) else {
            return Ok(());
        };
        if matches!(projection.members.get(&actor.profile), Some((_, _, None))) {
            return Err(crate::shared_local::no_standing(
                crate::shared_local::NO_LONGER_A_MEMBER,
                crate::shared_local::Standing::NO_LONGER_A_MEMBER,
            ));
        }
        Ok(())
    }
}

impl Admitted {
    pub(super) fn publication_basis(
        &self,
        workspace: WorkspaceId,
    ) -> crate::local_pending::LocalPublicationBasisV1 {
        crate::local_pending::LocalPublicationBasisV1 {
            workspace,
            genesis: self.genesis,
            actor: self.actor.clone(),
            membership: crate::collaboration::Expected {
                generation: self.generation,
                predecessor: self.predecessor,
            },
        }
    }

    /// Whether this admission is a former member's read of their own copy:
    /// admitted through [`Access::OwnCopy`] with no role.
    pub(super) fn is_former_member(&self) -> bool {
        self.role.is_none()
    }
}

impl<C: Catalog, B: Backend> Store<C, B> {
    /// **State that this call serves a local client** — the app's sync rooms,
    /// its document routes. Shared workspaces admit the local member only
    /// through the returned borrow. Never call this from replication, Cloud,
    /// projection, export or any other internal reader.
    ///
    /// Two consequences to know once a host installs the seam:
    ///
    /// - The sync rooms and the document routes admit **any local process**
    ///   that holds a Store session token, or that the gateway forwards, as
    ///   the one member the seam names. The Store cannot tell the app from
    ///   an MCP client or any other local caller; per-caller members need
    ///   the gateway to carry who is calling.
    /// - Koru AI's embedded tools reach the Store through the worker's typed
    ///   commands and `with_store` closures, which never take this borrow, so
    ///   they are refused in a shared workspace for **every** role, reads
    ///   included, until AI grant ceilings exist.
    pub fn local_client(&mut self) -> LocalClient<'_, C, B> {
        let previous = std::mem::replace(&mut self.local_caller, true);
        let previous_publication = self.local_publication.take();
        LocalClient {
            store: self,
            previous,
            previous_publication,
        }
    }

    /// A retained payload keeps its original branch/basis through this borrow.
    pub fn local_client_with_publication(
        &mut self,
        publication: crate::local_pending::LocalPublicationV1,
    ) -> LocalClient<'_, C, B> {
        let previous = std::mem::replace(&mut self.local_caller, true);
        let previous_publication = self.local_publication.replace(publication);
        LocalClient {
            store: self,
            previous,
            previous_publication,
        }
    }

    /// Install who acts for local clients in shared workspaces. Replacing it
    /// drops every cached governance projection.
    pub fn set_local_access(&mut self, access: LocalAccess) {
        self.local_access = Some(access);
        self.local_epoch = self.local_epoch.wrapping_add(1);
        for open in self.open.values_mut() {
            open.local.cut = None;
        }
    }

    /// Install the owner of shared workspaces' governance
    /// ([`crate::collaboration::GovernanceLedger`]). From here on every
    /// governance write asks it first and every load reconciles with it, so
    /// every cached governance projection is dropped.
    pub fn set_governance_ledger(
        &mut self,
        ledger: std::sync::Arc<dyn crate::collaboration::GovernanceLedger>,
    ) {
        self.ledger = Some(ledger);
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
        self.local_publication.is_some() && self.admit_local(workspace, Access::Write).is_ok()
    }

    /// **What a local client is told about a workspace it may read**: `None`
    /// for a private workspace, and for a shared one the identity its
    /// activation receipt holds with the acting member's own standing.
    ///
    /// Admitted exactly as a read is, so a caller that may not read the
    /// workspace — not a local client, no member installed, a non-member, a
    /// removed member — gets that read's refusal and learns neither the
    /// identity nor that the workspace is shared beyond what the refusal
    /// already says. Costs what any shared read costs: the projection is
    /// cached against the governance position.
    pub fn local_sharing(&mut self, workspace: WorkspaceId) -> Result<Option<LocalSharing>> {
        let Some(admitted) = self.ensure_member_open(workspace, Access::Read)? else {
            return Ok(None);
        };
        let receipt = self.open[&workspace]
            .shared
            .as_ref()
            .ok_or_else(no_local_member)?;
        // A `Read` admission always holds a role.
        let role = admitted.role.ok_or_else(no_local_member)?;
        Ok(Some(LocalSharing {
            own_copy_basis: None,
            publication_basis: can_write_content(role)
                .then(|| admitted.publication_basis(workspace)),
            governance: receipt.genesis.body.governance,
            genesis: receipt.genesis_id,
            role,
            may_write: can_write_content(role),
            ended: None,
        }))
    }

    /// **Who the members of `workspace` are now, as the cached admission
    /// holds them**: the local member, their role, and every other current
    /// member with theirs. Admitted exactly as a read is, so only a current
    /// member through a local client is answered. Costs what any shared read
    /// costs: the catalog and placement rows and the governance row's stored
    /// position; the governance unit is replayed and verified again only
    /// when that position moved since the last admission. A private
    /// workspace answers `None`.
    pub fn local_member_roles(
        &mut self,
        workspace: WorkspaceId,
    ) -> Result<Option<crate::shared_local::LocalMembers>> {
        let Some(admitted) = self.ensure_member_open(workspace, Access::Read)? else {
            return Ok(None);
        };
        let role = admitted.role.ok_or_else(no_local_member)?;
        let cut = self.open[&workspace]
            .local
            .cut
            .as_ref()
            .ok_or_else(no_local_member)?;
        let others = cut
            .members
            .iter()
            .filter(|(profile, _)| **profile != admitted.actor.profile)
            .filter_map(|(profile, (_, _, role, _))| Some((*profile, (*role)?)))
            .collect();
        Ok(Some(crate::shared_local::LocalMembers {
            member: admitted.actor.profile,
            role,
            others,
        }))
    }

    /// Device-local list status for an already admitted standing response.
    pub fn local_unavailable_resources(
        &mut self,
        workspace: WorkspaceId,
        genesis: crate::collaboration::FactId,
    ) -> Result<Vec<DocumentId>> {
        let admitted = self.ensure_member_open(workspace, Access::OwnCopy)?;
        if admitted.as_ref().map(|member| member.genesis) != Some(genesis) {
            return Err(no_local_member());
        }
        self.open[&workspace]
            .repo
            .shared_unavailable_resources(genesis)
    }

    /// The titles of `documents` in `workspace`'s listing, each looked up by
    /// id rather than by walking the listing: a document the listing does
    /// not hold is left out, one with no title answers an empty string.
    /// Admitted as a read of this device's own copy is.
    pub fn document_titles(
        &mut self,
        workspace: WorkspaceId,
        documents: &[DocumentId],
    ) -> Result<Vec<(DocumentId, String)>> {
        let shared = self
            .ensure_member_open(workspace, Access::OwnCopy)?
            .is_some();
        if !shared {
            // A private workspace's listing is its index, as `documents` reads it.
            let entries = self.open[&workspace].repo.entries()?;
            return Ok(entries
                .into_iter()
                .filter(|entry| documents.contains(&entry.id))
                .map(|entry| (entry.id, entry.title))
                .collect());
        }
        let manifest = &self.open[&workspace].manifest;
        Ok(documents
            .iter()
            .filter(|document| served_kind(manifest, **document).is_ok())
            .filter_map(|document| Some((*document, manifest.title(*document)?)))
            .collect())
    }

    /// [`Self::local_sharing`], and for a former member reading their own
    /// copy (the [`Access::OwnCopy`] widening) the statement that the
    /// membership ended: how, the role held when it ended, no write
    /// permission and no publication basis. Everyone else is refused exactly
    /// as `local_sharing` refuses them. Only the manifest route asks this.
    pub fn local_sharing_or_ended(
        &mut self,
        workspace: WorkspaceId,
    ) -> Result<Option<LocalSharing>> {
        let Some(admitted) = self.ensure_member_open(workspace, Access::OwnCopy)? else {
            return Ok(None);
        };
        if admitted.role.is_some() {
            return self.local_sharing(workspace);
        }
        let (governance, genesis) = {
            let receipt = self.open[&workspace]
                .shared
                .as_ref()
                .ok_or_else(no_local_member)?;
            (receipt.genesis.body.governance, receipt.genesis_id)
        };
        let ended_by = admitted.predecessor.ok_or_else(no_local_member)?;
        let unit = self.load_governance(workspace, admitted.authority.as_ref())?;
        let (ended, role) = unit
            .ended_membership(ended_by, &admitted.actor)?
            .ok_or_else(no_local_member)?;
        let own_copy_basis = self.own_copy_basis_of(workspace, &admitted)?;
        Ok(Some(LocalSharing {
            own_copy_basis: Some(own_copy_basis),
            publication_basis: None,
            governance,
            genesis,
            role,
            may_write: false,
            ended: Some(ended),
        }))
    }

    /// **Whether `workspace` is a former member's own copy on this device**,
    /// and if so the activation genesis it was admitted under: the same
    /// [`Access::OwnCopy`] admission the copy's reads take (this placement
    /// Profile's acting member, admitted once, membership since ended, on the
    /// device it was pinned to), answered for the Store's own lifecycle — the
    /// Trash step of Remove copy and the purge that follows it.
    ///
    /// `Ok(None)` for a private workspace. For a shared one, a current member
    /// is refused (they must leave first), and so is everyone the copy's
    /// reads refuse: a never-member, another device, no local member
    /// installed. The local-client flag is raised only for this one
    /// admission and restored before returning, so nothing else this call
    /// makes admits anybody.
    pub(super) fn former_copy_genesis(
        &mut self,
        workspace: WorkspaceId,
    ) -> Result<Option<crate::collaboration::FactId>> {
        self.open_workspace_state(workspace, true)?;
        if self.open[&workspace].shared.is_none() {
            if self.open[&workspace].repo.shared_activation()?.is_some() {
                // Activated behind this cached repository: decide on a reopen.
                return Err(Error::bare(Code::ReadOnly));
            }
            return Ok(None);
        }
        let previous = std::mem::replace(&mut self.local_caller, true);
        let admitted = self.admit_local(workspace, Access::OwnCopy);
        self.local_caller = previous;
        let admitted = admitted?;
        if !admitted.is_former_member() {
            return Err(Error::new(
                Code::ReadOnly,
                "you are still a member of this shared workspace; leave it before removing its copy",
            ));
        }
        Ok(Some(admitted.genesis))
    }

    /// **The documents of `workspace` holding work that was never sent**:
    /// each document with at least one Held branch, once. This is the count a
    /// Remove copy confirmation states (Q53). Admitted as the copy's reads
    /// are ([`Access::OwnCopy`]: a member, or a former member on the pinned
    /// device, through a local client); a private workspace answers its own
    /// rows, which no publication ever writes. Status rows only, never bytes.
    pub fn held_branch_documents(&mut self, workspace: WorkspaceId) -> Result<Vec<DocumentId>> {
        self.ensure_member_open(workspace, Access::OwnCopy)?;
        self.open[&workspace].repo.held_local_pending_documents()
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

    /// Whether `workspace` is shared, for an operation a shared workspace
    /// refuses (moving it, archiving it). The open state answers first, then
    /// storage; storage that cannot answer is opened and read, and a
    /// workspace that cannot be read either counts as shared. An answer
    /// nobody could give is never read as "private".
    pub(super) fn shared_for_lifecycle(&mut self, workspace: WorkspaceId) -> Result<bool> {
        Ok(match self.open.get(&workspace) {
            Some(open) => open.shared.is_some(),
            None => match self.backend.inspect_workspace_authority(workspace) {
                Ok(shared) => shared,
                Err(_) => {
                    self.open_workspace_state(workspace, true)?;
                    self.open
                        .get(&workspace)
                        .is_none_or(|open| open.shared.is_some())
                }
            },
        })
    }

    /// A shared workspace keeps its placement Profile: who acts for local
    /// clients is the seam's answer for that placement, and the acting
    /// membership is not yet recorded apart from it (TECHNICAL §4.1: moving
    /// placement must not switch acting identity). A move to the Profile it is
    /// already placed under is not a move and is left to the caller.
    pub(super) fn refuse_shared_move(
        &mut self,
        workspace: WorkspaceId,
        to: ProfileId,
    ) -> Result<()> {
        // An open repository answers from memory; anything else asks the
        // storage. "Not shared" needs positive evidence: when the storage
        // cannot be inspected, the repository is opened and read instead,
        // and if that fails too the move is refused with its error.
        let shared = self.shared_for_lifecycle(workspace)?;
        if shared
            && !self.already_placed_under(
                workspace,
                self.workspace_including_deleted(workspace)?.owner,
                to,
            )?
        {
            return Err(Refused::Move.error());
        }
        Ok(())
    }

    /// Admit the local member for one call on an open shared workspace.
    pub(super) fn admit_local(
        &mut self,
        workspace: WorkspaceId,
        access: Access,
    ) -> Result<Admitted> {
        if !self.local_caller {
            return Err(no_local_member());
        }
        let local = self.local_access.clone().ok_or_else(no_local_member)?;
        // The placement Profile must be a live persona of this device: a
        // removed Profile or the legacy holder has no membership to act with.
        // Who acts is the seam's answer for that placement; a shared
        // workspace cannot be moved to another Profile (`move_workspace`), so
        // a local caller cannot choose a different membership by moving it.
        let placement = self
            .catalog
            .workspace(workspace)?
            .ok_or_else(|| Error::bare(Code::WorkspaceNotFound))?
            .owner;
        if !self
            .catalog
            .profile(placement)?
            .is_some_and(|profile| !profile.is_holder())
        {
            return Err(crate::local_pending::authoritative_denial(
                "the workspace is not placed under a live Profile of this device",
            ));
        }
        let actor = local.member.acting(workspace, placement)?;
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
            // Every caller has already opened this workspace under its own
            // lifecycle rule (`self.open[&workspace]` above would not exist
            // otherwise), so the read does not impose a second, live-only one.
            let projection = self
                .load_governance_opened(workspace, local.authority.as_ref(), true)?
                .project(local.authority.as_ref())?;
            let version = if row_version.is_empty() {
                loro::VersionVector::default()
            } else {
                loro::VersionVector::decode(&row_version)
                    .map_err(|_| Error::bare(Code::CorruptState))?
            };
            let pins = &projection.pins;
            let members = projection
                .members
                .iter()
                .map(|(profile, (generation, predecessor, role))| {
                    (
                        *profile,
                        (
                            *generation,
                            *predecessor,
                            *role,
                            pins.get(profile).map(|(pin, _)| *pin),
                        ),
                    )
                })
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
        let (generation, predecessor, role, pin) =
            cut.members.get(&actor.profile).copied().ok_or_else(|| {
                crate::shared_local::no_standing(
                    crate::shared_local::NOT_A_MEMBER,
                    crate::shared_local::Standing::NOT_A_MEMBER,
                )
            })?;
        let role = match role {
            Some(role) => Some(role),
            // The former member's own copy (W11): admitted once, membership
            // ended (removed or left), on the very device it was pinned to.
            // Governance formats 1 and 2 pin nothing and admit no former
            // member. Every other access refuses as before.
            None if access == Access::OwnCopy && pin == Some(actor.binding) => None,
            None => {
                return Err(crate::shared_local::no_standing(
                    crate::shared_local::NO_LONGER_A_MEMBER,
                    crate::shared_local::Standing::NO_LONGER_A_MEMBER,
                ));
            }
        };
        // Format 3: only the device the membership is pinned to acts as that
        // member. Another device of the same Profile, or this device after an
        // identity reset, is current for the Profile yet is not the pin.
        if pin.is_some_and(|pin| pin != actor.binding) {
            return Err(crate::local_pending::authoritative_denial(
                "this device is not the one the membership is pinned to",
            ));
        }
        if access == Access::Write && !role.is_some_and(can_write_content) {
            return Err(not_a_writer());
        }
        Ok(Admitted {
            actor,
            generation,
            predecessor,
            role,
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
            let result = self.admit_local(workspace, access);
            if access == Access::Write
                && let Err(error) = &result
                && crate::local_pending::states_authoritative_denial(error)
                && let Some(publication) = self.local_publication.clone()
            {
                self.hold_registered_publication(
                    workspace,
                    &publication,
                    crate::local_pending::LocalPendingHoldReason::ObservedDenied,
                )?;
            }
            return result.map(Some);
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
        let publication = self.require_local_publication(
            workspace,
            document,
            if is_manifest {
                crate::local_pending::LocalPendingResourceKind::Manifest
            } else {
                crate::local_pending::LocalPendingResourceKind::Content
            },
        )?;
        if self.open[&workspace]
            .windows
            .get(&document)
            .is_some_and(|window| !window.is_empty())
            && self.open[&workspace]
                .local
                .publications
                .get(&document)
                .is_some_and(|held| held != &publication)
        {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        if is_manifest {
            if self.open[&workspace].manifest.frame_is_known(&bytes) {
                return Ok(());
            }
            let staged = self.open[&workspace].manifest.staged(&bytes)?;
            let added = self.manifest_change(workspace, &staged, None)?;
            refuse_unshared_kind(&self.open[&workspace].manifest, &staged, None)?;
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
            // The header check above is a cheap pre-filter; Loro's own answer
            // decides. Anything parked as pending, or a failed import, means
            // the replica may now hold operations no journal row will carry:
            // refuse, and drop the replica and whatever was queued for it so
            // the next use reloads durable state (the refused-flush path).
            let parked = live.import_reporting_pending(&bytes);
            if !matches!(parked, Ok(false)) {
                open.windows.remove(&document);
                open.documents.remove(&document);
                open.local.queued = None;
                parked?;
                return Err(Error::new(
                    Code::CrdtRejected,
                    "update has missing causal ancestors",
                ));
            }
        }
        let epoch = self.local_epoch;
        let open = self.open.get_mut(&workspace).expect("opened");
        open.local.publications.insert(document, publication);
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
    pub(super) fn manifest_change(
        &self,
        workspace: WorkspaceId,
        staged: &Manifest,
        creating: Option<DocumentId>,
    ) -> Result<BTreeSet<DocumentId>> {
        let (added, bindings) = self.manifest_additions(workspace, staged)?;
        let open = &self.open[&workspace];
        let genesis = open.shared.as_ref().ok_or_else(no_local_member)?.genesis_id;
        for (parent, reading) in bindings {
            if added.contains(&reading) && open.repo.shared_resource_unavailable(genesis, parent)? {
                return Err(unavailable_resource());
            }
        }
        for id in &added {
            if Some(*id) != creating && open.repo.document(*id)?.is_some() {
                return Err(retained_resource());
            }
            if self.catalog.locate(*id)?.is_some() {
                return Err(Error::new(
                    Code::Forbidden,
                    "that resource belongs to another workspace",
                ));
            }
        }
        Ok(added)
    }

    /// Common checks for local and received Manifest changes. Only the peer
    /// ingress transaction may classify a foreign location as unavailable.
    pub(super) fn manifest_additions(
        &self,
        workspace: WorkspaceId,
        staged: &Manifest,
    ) -> Result<(BTreeSet<DocumentId>, BTreeMap<DocumentId, DocumentId>)> {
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
        // No entry disappears: a purge (Empty trash, Delete forever) is not
        // offered in a shared workspace (Q55). Locally it is refused here,
        // whoever sends it; from a collaborator it is refused the same way.
        let listed: BTreeSet<DocumentId> = staged.entries().iter().map(|entry| entry.id).collect();
        if open
            .manifest
            .entries()
            .iter()
            .any(|entry| !listed.contains(&entry.id))
        {
            return Err(Refused::Purge.error());
        }
        // One kind per id, the rule a Join's capture applies: a note link
        // naming a page lists one id as a "page" and as a "note", and from
        // then on the sharer's device refuses to capture the workspace, so
        // nobody new can join it. Refused from a collaborator and locally
        // alike (a local client reaches it through the Manifest room; the app
        // itself attaches notes only to files, which a shared workspace
        // refuses). A Manifest already past it is not made worse, but is not
        // wedged either: its later changes are judged as before.
        if staged.listed_kinds().is_none() && open.manifest.listed_kinds().is_some() {
            return Err(Error::new(
                Code::Forbidden,
                "a document cannot be listed under two kinds",
            ));
        }
        let body = &receipt.genesis.body;
        let bindings = crate::shared_blobs::reading_bindings(staged, |parent| {
            crate::ids::shared_reading_document_id(&body.basis, body.request_id, parent)
        })?;
        let before = open.manifest.resource_ids();
        let added: BTreeSet<DocumentId> =
            staged.resource_ids().difference(&before).copied().collect();
        for id in &added {
            if *id == open.manifest_id || *id == receipt.genesis.body.governance {
                return Err(Error::new(Code::Forbidden, "not a content resource"));
            }
            // A descriptor outlives its entry: an id once named here, then
            // removed, can never name a different resource later.
            if open.local.pending.contains(id)
                || open.repo.resource_descriptor(*id)?.is_some()
                || open
                    .repo
                    .shared_resource_unavailable(receipt.genesis_id, *id)?
            {
                return Err(Error::new(
                    Code::Forbidden,
                    "that resource id was already used in this workspace",
                ));
            }
        }
        Ok((added, bindings))
    }

    /// Commit what is queued for one document of a shared workspace.
    pub(super) fn flush_local(
        &mut self,
        workspace: WorkspaceId,
        document: DocumentId,
        at: Timestamp,
    ) -> Result<Option<u64>> {
        {
            // Nothing queued is nothing to commit, for any caller: Profile
            // open, listing repair, pinning and replacement flush every
            // placed workspace's manifest before inspecting it, and an open
            // shared workspace among them must not fail them.
            let open = &self.open[&workspace];
            if open.position(document).is_none()
                || open.windows.get(&document).is_none_or(|w| w.is_empty())
            {
                return Ok(None);
            }
        }
        if self.local_access.is_none() || !self.local_caller {
            // Real queued work, but no member can act for this caller: the
            // old answer. The window stays for the next local flush.
            return Err(no_local_member());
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
        self.open
            .get_mut(&workspace)
            .expect("opened")
            .local
            .publications
            .remove(&document);
        if is_manifest {
            let open = self.open.get_mut(&workspace).expect("opened");
            open.local.pending.clear();
            let entries = open.manifest.entries();
            let _ = open.repo.reindex(&entries);
            let _ = self.reconcile_document_locations(workspace);
        }
        self.checkpoint_shared(workspace, document, committed.head, at);
        self.record_shared_task_commit(
            workspace,
            document,
            committed.head,
            committed.batch.version_vector.clone(),
        );
        // General projection/events and own-device sync remain closed. Only the
        // task partition receives this wake; rooms relay to members themselves.
        Ok(Some(committed.head))
    }

    fn admit_and_commit(
        &mut self,
        workspace: WorkspaceId,
        document: DocumentId,
        at: Timestamp,
    ) -> Result<Option<crate::lifecycle::CommittedWindow>> {
        let publication = self.open[&workspace]
            .local
            .publications
            .get(&document)
            .cloned();
        let previous = self.local_publication.clone();
        self.local_publication = publication.clone();
        let checked = (|| {
            self.require_local_publication(
                workspace,
                document,
                if self.open[&workspace].is_manifest(document) {
                    crate::local_pending::LocalPendingResourceKind::Manifest
                } else {
                    crate::local_pending::LocalPendingResourceKind::Content
                },
            )?;
            self.admit_local(workspace, Access::Write)
        })();
        self.local_publication = previous;
        let admitted = checked?;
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
        let catalog = &self.catalog;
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
        let publication = open
            .local
            .publications
            .get(&document)
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    Code::Forbidden,
                    "raw shared window has no local publication provenance",
                )
            })?;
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
                publication: Some(&publication),
                kind,
                receipt,
                governance_version: admitted.governance_version.clone(),
                batch,
                descriptors: descriptors.clone(),
                create: None,
                reading: None,
            };
            let added: Vec<DocumentId> = descriptors.iter().map(|d| d.resource).collect();
            let mut recheck = || owned_elsewhere(catalog, workspace, &added);
            commit_admitted(admitted, workspace, repo, &commit, &mut recheck).and_then(|done| match done {
                LocalCommitted::Committed(head) => Ok(head),
                LocalCommitted::Replayed(_) => Err(Error::bare(Code::Internal)),
            })
        })
    }

    /// Take a shared document's derived starting point when the ordinary
    /// checkpoint policy says one is due, so reopening replays only what came
    /// after it. Never on a read (reads write nothing) and never pruning: the
    /// journal and its provenance stay whole. Best effort, like a private
    /// checkpoint: a failure leaves the full replay, never a failed commit.
    pub(super) fn checkpoint_shared(
        &mut self,
        workspace: WorkspaceId,
        document: DocumentId,
        head: u64,
        at: Timestamp,
    ) {
        let policy = self.checkpoints;
        let Some(open) = self.open.get_mut(&workspace) else {
            return;
        };
        let since = open
            .repo
            .document(document)
            .ok()
            .flatten()
            .and_then(|state| state.latest_checkpoint_seq);
        let Ok(journal) = open.repo.journal_since(document, since) else {
            return;
        };
        if !policy.due(head.saturating_sub(since.unwrap_or(0)), journal.bytes) {
            return;
        }
        let Some((version_vector, frontiers)) = open.position(document) else {
            return;
        };
        let snapshot = if open.is_manifest(document) {
            open.manifest.export_snapshot()
        } else {
            match open.documents.get(&document) {
                Some(live) => live.export_snapshot(),
                None => return,
            }
        };
        let Ok(snapshot) = snapshot else {
            return;
        };
        let checkpoint = crate::ports::Checkpoint {
            seq: head,
            checksum: crate::lifecycle::checksum(&snapshot),
            snapshot,
            version_vector,
            frontiers,
            created_at: at,
        };
        if let Err(error) = open.repo.commit_shared_checkpoint(document, &checkpoint) {
            tracing::warn!(
                workspace = %workspace,
                document = %document,
                seq = head,
                error = %error,
                "shared checkpoint failed; the journal remains complete"
            );
        }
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
            // from disk, dropping every queued window here. The sender is told
            // through this call's error (a room acknowledges it as permission
            // denied, the routes answer it). No other client's admitted work
            // can be lost today: every local client acts as the one member the
            // seam names, and every local adapter flushes in the same Store
            // turn as its apply, so no other window is ever queued here when
            // this runs. Per-client acting members, or deferred group commit
            // for shared workspaces, would change that and need a per-window
            // discard instead.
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
        reading: Option<&crate::shared_local::ReadingCommitCheck>,
    ) -> Result<(Vec<u8>, LocalCommitted)> {
        let manifest_id = self.open[&workspace].manifest_id;
        // Queued manifest frames first, so this commit's position never
        // claims bytes the journal does not hold.
        self.flush_local(workspace, manifest_id, at)?;
        let admitted = self.admit_local(workspace, Access::Write)?;
        if reading.is_some_and(|check| admitted.publication_basis(workspace) != check.basis) {
            return Err(Error::bare(Code::Forbidden));
        }
        if let Some(attachment) = create.as_ref().and_then(|new| new.attachment.as_ref())
            && (attachment.actor != admitted.actor
                || attachment.generation != admitted.generation
                || attachment.genesis != admitted.genesis
                || attachment.governance_version != admitted.governance_version)
        {
            return Err(Error::bare(Code::Forbidden));
        }
        let (staged, delta) = {
            let open = &self.open[&workspace];
            let before = open.manifest.version();
            let mut staged = open.manifest.fork()?;
            edit(&mut staged)?;
            let delta = staged.export_updates_since(&before)?;
            (staged, delta)
        };
        let added = self.manifest_change(workspace, &staged, create.as_ref().map(|new| new.id))?;
        // The ordinary local kind gate keeps readings hidden. This internal
        // seed can name only the derived leaf checked above and in the SQL commit.
        let derived_reading = reading.and_then(|_| create.as_ref().map(|new| new.id));
        refuse_unshared_kind(&self.open[&workspace].manifest, &staged, derived_reading)?;
        if let Some(new) = &create
            && !added.contains(&new.id)
        {
            return Err(Error::bare(Code::Internal));
        }
        let origin = local_origin(&admitted, &UpdateOrigin::Store)?;
        let publication = if let Some(new) = &create
            && new.initial.is_some()
            && new.attachment.is_none()
            && reading.is_none()
        {
            Some(self.require_local_publication(
                workspace,
                new.id,
                crate::local_pending::LocalPendingResourceKind::Content,
            )?)
        } else {
            None
        };
        let batch = crate::ports::UpdateBatch {
            document: manifest_id,
            updates: vec![delta.clone()],
            version_vector: staged.version().encode(),
            frontiers: staged.frontiers().encode(),
            received_at: at,
            origins: vec![origin],
        };
        let catalog = &self.catalog;
        let open = self.open.get_mut(&workspace).expect("opened");
        let commit = LocalCommit {
            publication: publication.as_ref(),
            kind: ResourceKind::Manifest,
            receipt: open.shared.as_ref().ok_or_else(no_local_member)?,
            governance_version: admitted.governance_version.clone(),
            batch: &batch,
            descriptors: added
                .iter()
                .map(|resource| content(workspace, *resource, admitted.genesis))
                .collect(),
            create,
            reading,
        };
        let added: Vec<DocumentId> = added.into_iter().collect();
        let mut recheck = || owned_elsewhere(catalog, workspace, &added);
        let done = commit_admitted(&admitted, workspace, &mut open.repo, &commit, &mut recheck)?;
        if let LocalCommitted::Committed(head) = done {
            open.manifest.import(&delta)?;
            let entries = open.manifest.entries();
            open.repo.reindex(&entries)?;
            let _ = self.reconcile_document_locations(workspace);
            self.checkpoint_shared(workspace, manifest_id, head, at);
            self.record_shared_task_commit(
                workspace,
                manifest_id,
                head,
                batch.version_vector.clone(),
            );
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
        attachment: Option<crate::shared_local::NewFileAttachment>,
        at: Timestamp,
    ) -> Result<SeededCreation> {
        if !crate::bootstrap::is_locally_visible_shared_kind(kind) {
            return Err(Refused::DocumentKind.error());
        }
        if attachment.is_none() {
            self.require_local_publication(
                workspace,
                document,
                crate::local_pending::LocalPendingResourceKind::Content,
            )?;
            if LiveDocument::empty(document).import_reporting_pending(&initial_update)? {
                return Err(Error::new(
                    Code::CrdtRejected,
                    "the initial content has missing causal ancestors",
                ));
            }
        } else if kind != "file" {
            return Err(Error::bare(Code::Forbidden));
        }
        if recover_candidate && self.open[&workspace].repo.document(document)?.is_some() {
            if first_update(&self.open[&workspace].repo, document)? != initial_update {
                return Err(Error::new(
                    Code::IdempotencyConflict,
                    "retained seed differs from the original durable content",
                ));
            }
            // A retry of a creation that already landed: content and entry
            // were committed together, so the entry is there too.
            return self.replay_local_seed(workspace, document, kind);
        }
        let mime = attachment.as_ref().map(|file| file.blob.mime.clone());
        let new = NewDocument {
            id: document,
            initial: Some(crate::shared_local::InitialContent {
                bytes: initial_update,
                version_vector: validation.encoded_version(),
                frontiers: validation.encoded_frontiers(),
                origin: local_origin(&admitted, &UpdateOrigin::Store)?,
            }),
            creation: Some(creation),
            attachment,
        };
        let (delta, done) = self.edit_local_manifest(
            workspace,
            at,
            |manifest| {
                let _attributed = attribution.map(|message| manifest.attribute_commits(message));
                match mime.as_deref() {
                    Some(mime) => manifest.add_document_at_with_mime(
                        document,
                        title,
                        kind,
                        Some(mime),
                        parent,
                        index,
                    ),
                    None => manifest.add_document_at(document, title, kind, parent, index),
                }
            },
            Some(new),
            None,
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
pub(super) fn commit_admitted<W: WorkspaceRepo>(
    admitted: &Admitted,
    workspace: WorkspaceId,
    repo: &mut W,
    commit: &LocalCommit<'_>,
    recheck_owners: &mut dyn FnMut() -> Result<()>,
) -> Result<LocalCommitted> {
    if let Some(publication) = commit.publication
        && (publication.basis.workspace != workspace
            || publication.basis.genesis != admitted.genesis
            || publication.basis.actor != admitted.actor
            || publication.basis.membership
                != (crate::collaboration::Expected {
                    generation: admitted.generation,
                    predecessor: admitted.predecessor,
                }))
    {
        repo.hold_local_pending(
            publication.branch_id,
            crate::local_pending::LocalPendingHoldReason::BasisChanged,
        )?;
        return Err(crate::local_pending::authoritative_denial(
            "local publication basis changed",
        ));
    }
    let mut done = None;
    let mut authorized = false;
    let mut lifecycle_denied = false;
    let result = admitted
        .authority
        .with_current(workspace, &admitted.actor, &mut || {
            admitted
                .authority
                .check_current(workspace, &admitted.actor)?;
            authorized = true;
            let mut recheck = || {
                let result = recheck_owners();
                lifecycle_denied |= result
                    .as_ref()
                    .is_err_and(|error| matches!(error.code(), Code::Forbidden | Code::ReadOnly));
                result
            };
            done = Some(repo.commit_shared_local(commit, &mut recheck)?);
            Ok(())
        });
    if let Err(error) = result {
        if (lifecycle_denied
            || (!authorized && crate::local_pending::states_authoritative_denial(&error)))
            && let Some(publication) = commit.publication
        {
            // The content transaction did not commit and its writer has
            // unwound. Persist terminal Hold in a separate transaction before
            // an explicit authority/lifecycle denial escapes.
            repo.hold_local_pending(
                publication.branch_id,
                crate::local_pending::LocalPendingHoldReason::ObservedDenied,
            )?;
        }
        return Err(error);
    }
    done.ok_or_else(|| Error::bare(Code::Internal))
}

/// Ownership by another workspace, read again under this workspace's writer
/// (the repository calls it after taking its write reservation; lock order
/// workspace then catalog, as activation's lifecycle recheck). The location
/// index only knows ids with a physical row somewhere: another workspace's
/// manifest-only entry is not seen as owned.
pub(super) fn owned_elsewhere<C: Catalog>(
    catalog: &C,
    workspace: WorkspaceId,
    resources: &[DocumentId],
) -> Result<()> {
    let row = catalog
        .workspace(workspace)?
        .filter(|row| row.deleted_at.is_none())
        .ok_or_else(|| crate::local_pending::authoritative_denial("workspace is no longer live"))?;
    if !catalog
        .profile(row.owner)?
        .is_some_and(|profile| !profile.is_holder())
    {
        return Err(crate::local_pending::authoritative_denial(
            "placement Profile is no longer live",
        ));
    }
    for resource in resources {
        if catalog
            .locate(*resource)?
            .is_some_and(|owner| owner != workspace)
        {
            return Err(crate::local_pending::authoritative_denial(
                "that resource belongs to another workspace",
            ));
        }
    }
    Ok(())
}

/// The origin every queued update of `admitted` carries: who delivered it and
/// through which local adapter. Opaque bytes, so no claimed author. Only the
/// local adapters carry a member's write here; peer and Cloud delivery into a
/// shared workspace stays closed, with the old refusal.
pub(super) fn local_origin(admitted: &Admitted, origin: &UpdateOrigin) -> Result<UpdateOrigin> {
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

pub(super) fn retained_resource() -> Error {
    Error::new(
        Code::Forbidden,
        "retained bytes cannot be published into a shared workspace",
    )
}

pub(super) fn unavailable_resource() -> Error {
    Error::new(
        Code::VersionUnavailable,
        "This resource is not available on this device.",
    )
}

pub(super) fn content_descriptor<W: WorkspaceRepo>(
    repo: &W,
    document: DocumentId,
    genesis: crate::collaboration::FactId,
) -> Result<()> {
    if repo.shared_resource_unavailable(genesis, document)? {
        return Err(unavailable_resource());
    }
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

/// Every (id, kind) a document list names: each entry, and a file's note.
fn kinds_listed(manifest: &Manifest) -> Vec<(DocumentId, String)> {
    manifest
        .entries()
        .into_iter()
        .flat_map(|entry| {
            std::iter::once((entry.id, entry.kind))
                .chain(entry.note.map(|note| (note, "note".to_owned())))
        })
        .collect()
}

/// **This device never sends a kind outside the shared table** (Q68 phase 2,
/// review notes finding 3). A change made here that lists a document under a
/// kind the shared table does not hold, where the list did not already list
/// it so, is refused before anything is committed. Only on the writer's own
/// device: a peer's list change is never refused for its kind (that would
/// stop every later list change, Q63), and an entry a peer already listed is
/// carried through this device's later changes unchanged.
fn refuse_unshared_kind(
    current: &Manifest,
    staged: &Manifest,
    derived_reading: Option<DocumentId>,
) -> Result<()> {
    let before: BTreeSet<(DocumentId, String)> = kinds_listed(current).into_iter().collect();
    for (id, kind) in kinds_listed(staged) {
        if !crate::bootstrap::is_locally_visible_shared_kind(&kind)
            && !before.contains(&(id, kind.clone()))
            && !(derived_reading == Some(id) && kind == crate::shared_blobs::READING_KIND)
        {
            return Err(Refused::DocumentKind.error());
        }
    }
    Ok(())
}

/// Whether a local client of a shared workspace may be served `document`:
/// only a document the list names under a kind in the shared table. A
/// document of another kind (a Run, a Schedule, a Social post, or a kind a
/// newer build adds) can reach this device through a Join or a peer's list
/// change; it is kept and carried, never opened or listed here, so nothing on
/// this device runs it (Q27). One entry's lookup: this runs on every local
/// read and write of a shared document.
pub(super) fn served_kind(manifest: &Manifest, document: DocumentId) -> Result<()> {
    if manifest
        .kind_of(document)
        .is_some_and(|kind| !crate::bootstrap::is_locally_visible_shared_kind(&kind))
    {
        return Err(Error::new(
            Code::Forbidden,
            "this kind of document is not opened in a shared workspace",
        ));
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
/// refusing one whose causal ancestors it visibly lacks — from the update's
/// own header, proportional to the update. **A pre-filter, not the decision:**
/// a blob can name a dependency its header does not list (one peer's range
/// covering another's), so the caller still refuses when the import itself
/// reports anything pending.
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
/// the materialized Manifest resources. Every listed slot needs its exact
/// descriptor or a local unavailable mark on a Content slot. Marks cannot
/// cover reserved or unlisted IDs. A historical descriptor stays bound to
/// this workspace and genesis and still content, so its id can never be
/// re-described as anything else. Exactly one manifest and one governance
/// descriptor, the activation's own.
pub(super) fn descriptors_cover(
    stored: &[ResourceDescriptor],
    expected: &[ResourceDescriptor],
    unavailable: &[DocumentId],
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
    let unavailable: BTreeSet<_> = unavailable.iter().copied().collect();
    let marked = expected
        .iter()
        .filter(|descriptor| {
            descriptor.kind == ResourceKind::Content
                && unavailable.contains(&descriptor.resource)
                && !by_resource.contains_key(&descriptor.resource)
        })
        .count();
    if marked != unavailable.len() {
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
        && expected.iter().all(|descriptor| {
            unavailable.contains(&descriptor.resource)
                || by_resource.get(&descriptor.resource) == Some(&descriptor)
        })
}
