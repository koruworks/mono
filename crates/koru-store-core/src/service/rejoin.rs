// SPDX-License-Identifier: MPL-2.0

//! **Rejoining into the copy a person already has** (Q66).
//!
//! A person who left a shared workspace, or was removed from it, keeps their
//! copy on the device they were a member on. A new invitation to the same
//! workspace, accepted on that device by the same Profile, does not make a
//! second workspace: it is a *rejoin* into that copy.
//!
//! The Join runs exactly as any other: admission, the transfer into a private
//! stage, the gate on every received snapshot (Q51), the seal and the
//! sharer's acknowledgement of the person's name. The copy is not touched by
//! any of it. Then **only the membership record** is merged into the copy:
//! the copy's record is rebuilt from the verified incoming one, so the copy
//! itself says that this device's member holds the invited role at the new
//! generation. Everything else the stage holds is discarded. The document
//! list, the person's edits made while away and the documents created
//! meanwhile reconcile through the live sessions that already exist, as
//! they do for any member who was offline.
//!
//! Nothing new is stored. Whether a Join is a rejoin is worked out each time
//! from what the device already records ([`Store::prepare_rejoin`]): the
//! copy's row placed under the Join's Profile, the same activation genesis,
//! the copy's own finished Join holding the workspace's active slot, and this
//! device's member being the copy's own. The rejoin job runs beside that
//! finished Join and never takes its slot, so the copy is opened through it
//! throughout, by this build and by an older one.
//!
//! **The record after a rejoin is the incoming one plus what of the copy's
//! own still takes effect** ([`Governance::rejoin_union`]): a removal or a
//! Leave that reached this device and not yet the sharer is kept, so this
//! device never counts that person a member again; facts that no longer take
//! effect on top of the incoming record (the person's own facts at the
//! generation that ended, such as a name stated while removed and not told)
//! are dropped, since every later fact this device signs depends on the
//! record's heads. Dropped facts are not kept for export: an exported copy
//! carries no membership at all (Remove copy and Export, Q53), and keeping
//! them anywhere else would be a new stored format. An incoming record that
//! would undo a removal, a Leave or a role change this device applied
//! refuses the rejoin.
//!
//! [`Governance::rejoin_union`]: crate::collaboration::Governance::rejoin_union

use super::root_lifecycle::RestorePlan;
use super::*;
use crate::adoption::{Job, Phase, active_key, job_prefix};
use crate::bootstrap::VerifiedInstallation;
use crate::ids::WorkspaceAdoptionId;
use crate::ports::{RootProjection, RootPublication, UpdateBatch, UpdateOrigin};

/// What this device holds under the id an invitation names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RejoinCopy {
    /// Nothing: an ordinary Join.
    None,
    /// A copy this Join may rejoin into.
    Rejoin(RejoinPlan),
    /// A copy is in the way, and this Join may not use it.
    Refused(RejoinRefusal),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RejoinPlan {
    /// The copy is in the Trash (Remove copy). The rejoin's finish restores
    /// it, after the membership record is rebuilt and never before.
    pub trashed: bool,
    /// The copy's own finished Join, which keeps the workspace's slot.
    pub custodian: WorkspaceAdoptionId,
    /// The copy still counts this person a member: a current member, or one
    /// removed without being told. The Join then either closes as already a
    /// member, or completes as a rejoin.
    pub member: bool,
    /// The copy holds typing that was set aside (Held branches) when the
    /// person lost access: it stays on this device, a rejoin sends none of it.
    pub set_aside: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RejoinRefusal {
    /// The copy is placed under another Profile of this device.
    OtherProfile(ProfileId),
    /// The id is a workspace shared again from the start (another activation
    /// genesis), or a private workspace: not this sharing's copy.
    SharedAgain,
    /// The copy was purged: only its root history is left (Q59).
    Removed,
    /// This device's member is not the copy's own (another device identity,
    /// or a membership this device never held).
    NotThisMember,
    /// The copy's storage is not as a joined copy's is.
    Storage,
}

impl RejoinRefusal {
    pub fn error(&self) -> Error {
        match self {
            Self::OtherProfile(_) => Error::new(
                Code::WorkspaceExists,
                "this device's copy of the workspace is in another profile; join from that profile",
            ),
            Self::SharedAgain => Error::new(
                Code::WorkspaceExists,
                "this workspace was shared again since you left; export or remove your old copy first",
            ),
            Self::Removed => Error::new(
                Code::WorkspaceExists,
                "your old copy of this workspace was removed from this device; it cannot be joined again here yet",
            ),
            Self::NotThisMember => Error::new(
                Code::WorkspaceExists,
                "the copy on this device belongs to another membership; it cannot be rejoined here",
            ),
            Self::Storage => Error::new(
                Code::WorkspaceExists,
                "the copy on this device is not stored as a joined copy; it cannot be rejoined",
            ),
        }
    }
}

fn forbidden() -> Error {
    Error::bare(Code::Forbidden)
}

/// Whether `job` is at Ready with the sharer's acknowledgement of the
/// person's name: the point after which only local work remains.
fn acknowledged_ready(job: &Job) -> bool {
    matches!(job.phase, Phase::Ready { cut, .. }
        if job.member_name.as_ref().is_some_and(|name| name.committed.is_some() && name.acknowledged_cut == Some(cut)))
}

impl<C: Catalog, B: Backend> Store<C, B> {
    /// **What this device holds under `workspace`, for a Join by `profile`
    /// of the sharing whose activation genesis is `genesis`.** Read-only:
    /// it writes nothing and admits nobody beyond the one own-copy admission
    /// it asks, with the local-client flag raised for that call alone.
    pub fn prepare_rejoin(
        &mut self,
        profile: ProfileId,
        workspace: WorkspaceId,
        genesis: crate::collaboration::FactId,
    ) -> Result<RejoinCopy> {
        let Some(row) = self.catalog.workspace(workspace)? else {
            // No row: a fresh Join, unless the root kept a purged copy's
            // history, which a Join may never resurrect.
            return Ok(match self.effective_workspace_unit(workspace)? {
                Some(_) => RejoinCopy::Refused(RejoinRefusal::Removed),
                None => RejoinCopy::None,
            });
        };
        if row.owner != profile {
            return Ok(RejoinCopy::Refused(RejoinRefusal::OtherProfile(row.owner)));
        }
        match self.backend.inspect_workspace_retention(workspace) {
            WorkspaceRetentionInspection::Shared => {}
            WorkspaceRetentionInspection::Private => {
                return Ok(RejoinCopy::Refused(RejoinRefusal::SharedAgain));
            }
            WorkspaceRetentionInspection::Missing
            | WorkspaceRetentionInspection::Unavailable(_) => {
                return Ok(RejoinCopy::Refused(RejoinRefusal::Storage));
            }
        }
        // The copy's own finished Join holds the slot: that is how a joined
        // copy is opened, and what the rejoin runs beside.
        let custodian = match self.catalog.state(&active_key(workspace))? {
            Some(key) => key
                .strip_prefix(&job_prefix(profile))
                .and_then(WorkspaceAdoptionId::parse)
                .map(|id| self.catalog.adoption_job(profile, id))
                .transpose()?
                .flatten()
                .filter(|job| {
                    matches!(job.phase, Phase::Complete { .. })
                        && job.intent.consent.workspace == workspace
                }),
            None => None,
        };
        let Some(custodian) = custodian else {
            return Ok(RejoinCopy::Refused(RejoinRefusal::Storage));
        };
        self.open_workspace_state(workspace, true)?;
        let Some(receipt) = self.open[&workspace].shared.as_ref() else {
            return Ok(RejoinCopy::Refused(RejoinRefusal::Storage));
        };
        if receipt.genesis_id != genesis {
            return Ok(RejoinCopy::Refused(RejoinRefusal::SharedAgain));
        }
        // This device's member must be the copy's own: a former member on the
        // device the membership was pinned to, or (a removal they were not
        // told of) a member the copy still counts.
        let previous = std::mem::replace(&mut self.local_caller, true);
        let admitted = self.admit_local(workspace, super::shared_local::Access::OwnCopy);
        self.local_caller = previous;
        let Ok(admitted) = admitted else {
            return Ok(RejoinCopy::Refused(RejoinRefusal::NotThisMember));
        };
        let trashed = self
            .effective_deleted_at(workspace, row.deleted_at)?
            .is_some();
        let set_aside = !self.open[&workspace]
            .repo
            .held_local_pending_documents()?
            .is_empty();
        Ok(RejoinCopy::Rejoin(RejoinPlan {
            trashed,
            custodian: custodian.intent.id,
            member: !admitted.is_former_member(),
            set_aside,
        }))
    }

    /// Whether `job` is a rejoin: its workspace has a copy this Join may
    /// rejoin into. Worked out from stored state every time; nothing marks it.
    pub fn rejoin_plan(&mut self, job: &Job) -> Result<Option<RejoinPlan>> {
        self.adoption_job(job.intent.expected_profile, job.intent.id)?;
        Ok(
            match self.prepare_rejoin(
                job.intent.expected_profile,
                job.intent.consent.workspace,
                job.intent.consent.genesis,
            )? {
                RejoinCopy::Rejoin(plan) if plan.custodian != job.intent.id => Some(plan),
                _ => None,
            },
        )
    }

    /// The position of the copy's membership record.
    fn copy_governance_version(
        &mut self,
        workspace: WorkspaceId,
    ) -> Result<(DocumentId, loro::VersionVector)> {
        self.open_workspace_state(workspace, true)?;
        let open = &self.open[&workspace];
        let governance = open
            .shared
            .as_ref()
            .ok_or_else(forbidden)?
            .genesis
            .body
            .governance;
        let stored = open
            .repo
            .document(governance)?
            .ok_or_else(|| Error::bare(Code::CorruptState))?
            .version_vector;
        let version = if stored.is_empty() {
            loro::VersionVector::default()
        } else {
            loro::VersionVector::decode(&stored).map_err(|_| Error::bare(Code::CorruptState))?
        };
        Ok((governance, version))
    }

    /// Whether the copy's membership record already contains the staged one.
    pub fn rejoin_merged(&mut self, job: &Job, staged: &loro::VersionVector) -> Result<bool> {
        let (_, version) = self.copy_governance_version(job.intent.consent.workspace)?;
        Ok(version.includes_vv(staged))
    }

    /// The routes a restore of the copy would take, each checked: a document
    /// routed to another workspace refuses the rejoin.
    fn rejoin_restore_plan(&mut self, workspace: WorkspaceId) -> Result<Option<RestorePlan>> {
        let row = self.workspace_including_deleted(workspace)?;
        if self
            .effective_deleted_at(workspace, row.deleted_at)?
            .is_none()
        {
            return Ok(None);
        }
        let plan = self.plan_former_copy_restore(workspace, row)?;
        if let RestorePlan::Restore { documents, .. } = &plan {
            for document in documents {
                if self
                    .catalog
                    .locate(*document)?
                    .is_some_and(|owner| owner != workspace)
                {
                    return Err(Error::new(
                        Code::IdempotencyConflict,
                        "a document of the copy is routed to another workspace",
                    ));
                }
            }
        }
        Ok(Some(plan))
    }

    /// **The merge of a rejoin: the copy's membership record rebuilt from the
    /// verified incoming one**, in one transaction in the copy. Only after
    /// the job is Ready with the sharer's acknowledgement, and only after
    /// every check the finish makes has passed: the copy is this Join's
    /// rejoin, its activation is exactly the staged one, the staged record
    /// gives this device's member **exactly the invited role**, and a restore
    /// out of the Trash would route no document away from another workspace.
    ///
    /// A retry finds the record already contained and checks nothing more: a
    /// role changed after the merge must not strand the job.
    pub fn merge_rejoin_membership(
        &mut self,
        job: &Job,
        installation: &VerifiedInstallation,
    ) -> Result<()> {
        self.check_adoption_job_actor(job)?;
        if self
            .adoption_job(job.intent.expected_profile, job.intent.id)?
            .as_ref()
            != Some(job)
        {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        if !acknowledged_ready(job) {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        installation.allocation().check_job(job)?;
        if !matches!(job.phase, Phase::Ready { cut, .. } if cut == installation.index().digest()) {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        if self.rejoin_plan(job)?.is_none() {
            return Err(forbidden());
        }
        let workspace = job.intent.consent.workspace;
        let staged = installation.governance();
        let (governance, version) = self.copy_governance_version(workspace)?;
        if version.includes_vv(&staged.version) {
            return Ok(());
        }
        // Every check before anything is written.
        if self.open[&workspace].shared.as_ref() != Some(installation.receipt())
            || installation.receipt().genesis.body.governance != governance
        {
            return Err(forbidden());
        }
        if staged.role != job.intent.consent.role {
            return Err(forbidden());
        }
        self.rejoin_restore_plan(workspace)?;
        // The record after the rejoin: the staged one, plus every fact the
        // copy held that still takes effect replayed on top of it (a removal
        // or a Leave that reached this device and not yet the sharer), and
        // refused if it would undo what this device holds.
        let local = self.local_access.clone().ok_or_else(forbidden)?;
        let receipt = installation.receipt().clone();
        let incoming = crate::collaboration::Governance::from_snapshot(
            &staged.snapshot,
            &receipt,
            local.authority.as_ref(),
        )?;
        let held = self.load_governance_opened(workspace, local.authority.as_ref(), true)?;
        let merged = incoming
            .rejoin_union(&held, job.intent.expected_profile, local.authority.as_ref())
            .map_err(|refusal| refusal.error())?;
        let projection = merged.project(local.authority.as_ref())?;
        if projection.active_role(job.intent.expected_profile) != Some(job.intent.consent.role)
            || projection.pin(job.intent.expected_profile) != Some(job.intent.actor.binding)
            || !merged.version().includes_vv(&staged.version)
        {
            return Err(forbidden());
        }
        let batch = UpdateBatch {
            document: governance,
            updates: vec![merged.snapshot()?],
            version_vector: merged.version().encode(),
            frontiers: merged.frontiers(),
            received_at: Timestamp::now(),
            origins: vec![UpdateOrigin::Store],
        };
        let actor = job.intent.actor.clone();
        let mut result = Ok(());
        let decision = crate::collaboration::Decision::of(
            self.ledger.as_ref(),
            &merged,
            crate::collaboration::DecisionKind::Rebuild,
        )?;
        let open = self.open.get_mut(&workspace).expect("opened above");
        local.authority.with_current(workspace, &actor, &mut || {
            local.authority.check_current(workspace, &actor)?;
            result = open
                .repo
                .rebuild_governance(&receipt, &batch, &version, &mut || decision.run());
            Ok(())
        })?;
        // Nothing cached of the old record survives: admission, the open
        // documents' standing and the live state are read afresh.
        self.open.remove(&workspace);
        result?;
        tracing::info!(workspace = %workspace, "rejoin: the copy's membership record was rebuilt from the incoming one and what still takes effect of its own");
        // The rebuilt record may name another appearance (the Owner renamed
        // it while this copy was away): the catalog row follows it, as after
        // any governance commit. The record is committed either way; a row
        // left behind is repaired by the next sharing status read.
        if let Err(error) = self.follow_governance_appearance(workspace, &projection.appearance) {
            tracing::warn!(workspace = %workspace, code = error.code().as_str(), "rejoin: the catalog row did not follow the rebuilt record's appearance");
        }
        Ok(())
    }

    /// Grant cleanup only for the durable completed neighboring job. The
    /// first Join still owns the canonical allocation and can never match.
    /// An issued cleanup can only retire the immutable, unique stage receipt.
    pub fn prepare_completed_rejoin_cleanup(
        &self,
        job: &Job,
    ) -> Result<Option<crate::adoption::CompletedRejoinCleanup>> {
        let intent = &job.intent;
        if !matches!(job.phase, Phase::Complete { .. })
            || self
                .adoption_job(intent.expected_profile, intent.id)?
                .as_ref()
                != Some(job)
        {
            return Ok(None);
        }
        let workspace = intent.consent.workspace;
        let Some(original) = self.active_adoption(intent.expected_profile, workspace)? else {
            return Ok(None);
        };
        if original.intent.id == intent.id
            || !matches!(original.phase, Phase::Complete { .. })
            || original.intent.scope != intent.scope
            || original.intent.consent.genesis != intent.consent.genesis
        {
            return Ok(None);
        }
        self.backend.prepare_completed_rejoin_cleanup(job)
    }

    /// **The finish of a rejoin**, after the merge. At Ready it checks only
    /// that the copy's record contains the staged one (`staged`) and records
    /// Promoted ("merged"); from Promoted it records Complete, with the
    /// restore of a copy that was in the Trash in the same catalog
    /// transaction. The workspace's active slot keeps naming the copy's own
    /// Join. Answers the Complete job; an exact retry answers it again.
    pub fn finish_rejoin(
        &mut self,
        job: &Job,
        staged: Option<&loro::VersionVector>,
    ) -> Result<Job> {
        self.check_adoption_job_actor(job)?;
        if self
            .adoption_job(job.intent.expected_profile, job.intent.id)?
            .as_ref()
            != Some(job)
        {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let workspace = job.intent.consent.workspace;
        let promoted = match job.phase {
            Phase::Complete { .. } => return Ok(job.clone()),
            Phase::Ready {
                allocation,
                receipt,
                cut,
            } if acknowledged_ready(job) => {
                let staged = staged.ok_or_else(|| Error::bare(Code::IdempotencyConflict))?;
                if !self.rejoin_merged(job, staged)? {
                    return Err(Error::bare(Code::IdempotencyConflict));
                }
                let mut promoted = job.clone();
                promoted.revision += 1;
                promoted.phase = Phase::Promoted {
                    allocation,
                    receipt,
                    cut,
                };
                self.transition_adoption(Some(job), &promoted, &mut || Ok(()))?;
                promoted
            }
            Phase::Promoted { .. } => job.clone(),
            _ => return Err(Error::bare(Code::IdempotencyConflict)),
        };
        let Phase::Promoted {
            allocation,
            receipt,
            cut,
        } = promoted.phase
        else {
            unreachable!("matched above");
        };
        let name = promoted
            .member_name
            .as_ref()
            .and_then(|name| name.committed)
            .ok_or_else(|| Error::bare(Code::IdempotencyConflict))?;
        let mut complete = promoted.clone();
        complete.revision += 1;
        complete.phase = Phase::Complete {
            allocation,
            receipt,
            cut,
            name,
        };
        let restore = match self.rejoin_restore_plan(workspace)? {
            Some(RestorePlan::Restore {
                projected,
                documents,
                write,
            }) => Some((projected, documents, write)),
            _ => None,
        };
        let restored = restore.is_some();
        let publication = restore
            .as_ref()
            .map(|(projected, documents, write)| RootPublication {
                units: vec![(write.0, write.1.clone())],
                projections: vec![RootProjection::WorkspaceRestored {
                    workspace: projected,
                    documents,
                }],
                state: Vec::new(),
            });
        let local = self.local_access.clone().ok_or_else(forbidden)?;
        let actor = complete.intent.actor.clone();
        let catalog = &mut self.catalog;
        local.authority.with_current(workspace, &actor, &mut || {
            catalog.finish_rejoin(&promoted, &complete, publication.as_ref(), &mut || {
                local.authority.check_current(workspace, &actor)
            })
        })?;
        self.open.remove(&workspace);
        tracing::info!(workspace = %workspace, restored, "rejoin: finished");
        Ok(complete)
    }
}
