// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::collaboration::Actor;
use crate::local_pending::*;

impl<C: Catalog, B: Backend> Store<C, B> {
    /// Recheck retained room provenance before room resolution can itself
    /// report read loss. Refusal is persisted independently of content.
    pub fn check_local_pending_room(
        &mut self,
        workspace: WorkspaceId,
        document: Option<DocumentId>,
    ) -> Result<()> {
        self.open_workspace_state(workspace, true)?;
        let (document, kind) = match document {
            Some(document) => (document, LocalPendingResourceKind::Content),
            None => (
                self.open[&workspace].manifest_id,
                LocalPendingResourceKind::Manifest,
            ),
        };
        self.require_local_publication(workspace, document, kind)
            .map(|_| ())
    }
    /// Bind the standard Loro room auth to the actual room resource before
    /// any write permission is returned. Empty auth remains a read-only join.
    pub fn admit_local_pending_room(
        &mut self,
        publication: &LocalPublicationV1,
        document: Option<DocumentId>,
        may_read: bool,
        may_write: bool,
    ) -> Result<()> {
        let workspace = publication.basis.workspace;
        self.open_workspace_state(workspace, true)?;
        let (document, kind) = match document {
            Some(document) => (document, LocalPendingResourceKind::Content),
            None => (
                self.open[&workspace].manifest_id,
                LocalPendingResourceKind::Manifest,
            ),
        };
        // Registration retains its original metadata. Room authorization uses
        // current standing, including after regrant or a legacy capture.
        let registration = self.open[&workspace]
            .repo
            .local_pending_branch(publication.branch_id)?
            .map(|row| LocalPendingRegistration {
                branch_id: row.branch_id,
                document: row.document,
                kind: row.kind,
                basis: row.basis,
                observed_held: false,
            })
            .unwrap_or(LocalPendingRegistration {
                branch_id: publication.branch_id,
                document,
                kind,
                basis: Some(publication.basis.clone()),
                observed_held: false,
            });
        if registration.document != document || registration.kind != kind {
            return Err(Error::bare(Code::Forbidden));
        }
        let (_, states, refusal) =
            self.probe_local_pending(workspace, &[registration], may_read, may_write)?;
        if let Some(error) = refusal {
            return Err(error);
        }
        if states
            .first()
            .is_none_or(|state| state.status != LocalPendingStatus::Pending)
        {
            return Err(Error::new(Code::Forbidden, "local pending branch is held"));
        }
        Ok(())
    }

    fn pending_owner(&self, workspace: WorkspaceId) -> Result<Actor> {
        if !self.local_caller {
            return Err(Error::bare(Code::Forbidden));
        }
        let placement = self
            .catalog
            .workspace(workspace)?
            .ok_or_else(|| Error::bare(Code::WorkspaceNotFound))?
            .owner;
        self.local_access
            .as_ref()
            .ok_or_else(|| Error::bare(Code::ReadOnly))?
            .member
            .acting(workspace, placement)
    }

    /// Stop an already registered local branch, including after its member
    /// lost read/binding standing. Exact Store-validated ownership is checked;
    /// this grants no content read or publication and never invents an actor.
    /// As with other local APIs, authenticated local tokens act for one local
    /// member; the random id alone is not an independent credential.
    pub fn hold_registered_publication(
        &mut self,
        workspace: WorkspaceId,
        publication: &LocalPublicationV1,
        why: LocalPendingHoldReason,
    ) -> Result<LocalPendingBranchState> {
        if !self.local_caller {
            return Err(Error::bare(Code::Forbidden));
        }
        self.open_workspace_state(workspace, true)?;
        let repo = &mut self.open.get_mut(&workspace).expect("opened").repo;
        let row = repo
            .local_pending_branch(publication.branch_id)?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        if row.workspace != workspace
            || publication.basis.workspace != workspace
            || row.actor != publication.basis.actor
            || row
                .basis
                .as_ref()
                .is_some_and(|basis| basis.genesis != publication.basis.genesis)
        {
            return Err(Error::bare(Code::Forbidden));
        }
        let held = repo.hold_local_pending(row.branch_id, why)?;
        Ok(LocalPendingBranchState {
            branch_id: held.branch_id,
            status: held.status,
        })
    }

    /// Register immutable capture metadata and evaluate current standing.
    /// Historical holds remain recorded but never override current write access.
    pub fn probe_local_pending(
        &mut self,
        workspace: WorkspaceId,
        registrations: &[LocalPendingRegistration],
        may_read: bool,
        may_write: bool,
    ) -> Result<(
        Option<crate::shared_local::LocalSharing>,
        Vec<LocalPendingBranchState>,
        Option<Error>,
    )> {
        if !self.local_caller || registrations.len() > MAX_PROBE_BRANCHES {
            return Err(Error::bare(Code::InvalidRequest));
        }
        self.open_workspace_state(workspace, true)?;
        if self.open[&workspace].repo.shared_activation()?.is_none() {
            return Ok((
                None,
                Vec::new(),
                (!may_read).then(|| Error::bare(Code::Forbidden)),
            ));
        }
        let owner = self.pending_owner(workspace);
        let standing = if may_read {
            self.local_sharing(workspace)
        } else {
            Err(Error::bare(Code::Forbidden))
        };
        let current = standing
            .as_ref()
            .ok()
            .and_then(|value| value.as_ref())
            .and_then(|value| value.publication_basis.clone());
        let mut states = Vec::with_capacity(registrations.len());
        for registration in registrations {
            if registration.document.as_uuid().is_nil()
                || registration
                    .basis
                    .as_ref()
                    .is_some_and(|basis| basis.workspace != workspace)
            {
                return Err(Error::bare(Code::InvalidRequest));
            }
            if self
                .catalog
                .locate(registration.document)?
                .is_some_and(|owner| owner != workspace)
            {
                return Err(Error::bare(Code::Forbidden));
            }
            let open = self.open.get_mut(&workspace).expect("opened");
            if registration.kind == LocalPendingResourceKind::Manifest
                && registration.document != open.manifest_id
            {
                return Err(Error::bare(Code::InvalidRequest));
            }
            let existing = open.repo.local_pending_branch(registration.branch_id)?;
            let actor = match &existing {
                Some(row) => row.actor.clone(),
                _ => match &owner {
                    Ok(actor) => registration
                        .basis
                        .as_ref()
                        .map(|basis| basis.actor.clone())
                        .unwrap_or_else(|| actor.clone()),
                    Err(error) => return Err(error.clone()),
                },
            };
            if registration
                .basis
                .as_ref()
                .is_some_and(|basis| basis.actor != actor)
            {
                return Err(Error::bare(Code::Forbidden));
            }
            let status = if !may_read || !may_write {
                LocalPendingStatus::Held(LocalPendingHoldReason::ScopeDenied)
            } else if let Err(error) = &owner {
                if states_authoritative_denial(error) {
                    LocalPendingStatus::Held(LocalPendingHoldReason::ObservedDenied)
                } else {
                    return Err(error.clone());
                }
            } else if let Err(error) = &standing {
                if states_authoritative_denial(error) {
                    LocalPendingStatus::Held(LocalPendingHoldReason::ObservedDenied)
                } else {
                    return Err(error.clone());
                }
            } else if current.as_ref().is_none_or(|current| {
                registration.basis.as_ref().is_some_and(|original| {
                    original.workspace != current.workspace || original.genesis != current.genesis
                })
            }) {
                LocalPendingStatus::Held(LocalPendingHoldReason::BasisChanged)
            } else {
                LocalPendingStatus::Pending
            };
            let branch = LocalPendingBranch {
                branch_id: registration.branch_id,
                workspace,
                document: registration.document,
                kind: registration.kind,
                actor,
                basis: registration.basis.clone(),
                // Preserve the existing schema's historical status. It is no
                // longer the permission decision returned by this probe.
                status: if registration.basis.is_none() {
                    LocalPendingStatus::Held(LocalPendingHoldReason::Unprovenanced)
                } else {
                    status
                },
            };
            open.repo.register_local_pending(&branch)?;
            states.push(LocalPendingBranchState {
                branch_id: branch.branch_id,
                status,
            });
        }
        let (mut sharing, mut refusal) = match standing {
            Ok(sharing) => (sharing, None),
            Err(error) => (None, Some(error)),
        };
        if !may_write {
            if let Some(sharing) = &mut sharing {
                sharing.may_write = false;
                sharing.publication_basis = None;
            }
            refusal = Some(Error::bare(Code::Forbidden));
        }
        Ok((sharing, states, refusal))
    }

    pub(super) fn require_local_publication(
        &mut self,
        workspace: WorkspaceId,
        document: DocumentId,
        kind: LocalPendingResourceKind,
    ) -> Result<LocalPublicationV1> {
        let publication = self
            .local_publication
            .clone()
            .ok_or_else(|| authoritative_denial("retained shared payload needs a local branch"))?;
        let row = self.open[&workspace]
            .repo
            .local_pending_branch(publication.branch_id)?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        if row.workspace != workspace
            || publication.basis.workspace != workspace
            || row.document != document
            || row.kind != kind
            || row
                .basis
                .as_ref()
                .is_some_and(|basis| basis.genesis != publication.basis.genesis)
        {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let current = match self.local_sharing(workspace) {
            Ok(Some(sharing)) => sharing.publication_basis,
            Ok(None) => None,
            Err(error) if states_authoritative_denial(&error) => {
                self.hold_registered_publication(
                    workspace,
                    &publication,
                    LocalPendingHoldReason::ObservedDenied,
                )?;
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        let current =
            current.ok_or_else(|| authoritative_denial("current edit access is required"))?;
        if current.workspace != workspace || current.genesis != publication.basis.genesis {
            return Err(authoritative_denial("local publication identity changed"));
        }
        Ok(LocalPublicationV1 {
            branch_id: publication.branch_id,
            basis: current,
        })
    }
}
