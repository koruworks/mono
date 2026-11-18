// SPDX-License-Identifier: MPL-2.0

//! Private local adoption intent and exact retry journal. It records work, not
//! remote authority. No secret/code/route or local creation custody is stored.
use crate::admission::{Digest, Mode, Request, Target, workspace::WorkspaceResult};
use crate::collaboration::{Actor, Disclosure, FactId, Role, effect_digest};
use crate::ids::WorkspaceAdoptionId;
use crate::{Code, Error, ProfileId, Result, UserScopeId, WorkspaceId};
use serde::{Deserialize, Serialize};

pub const FORMAT: u32 = 1;
// JSON's byte-array representation expands bounded metadata; this is not a
// workspace/content cap. It accommodates the existing 4MiB result plus fields.
pub const MAX_JOB_BYTES: usize = 6 * crate::collaboration::MAX_UNIT_BYTES + 64 * 1024;
fn invalid() -> Error {
    Error::bare(Code::InvalidRequest)
}
fn conflict() -> Error {
    Error::bare(Code::IdempotencyConflict)
}

/// Semantic consent pins from the retained preview. Cosmetic display values
/// may change; these permissions/resource identities cannot silently change.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Consent {
    pub workspace: WorkspaceId,
    pub genesis: FactId,
    pub instance: crate::ids::AdmissionInvitationId,
    pub policy: FactId,
    pub policy_digest: Digest,
    pub inviter: ProfileId,
    pub role: Role,
    pub mode: Mode,
    pub disclosure: Disclosure,
    pub expires_at_ms: i64,
}
impl Consent {
    pub fn validate(&self) -> Result<()> {
        if self.workspace.as_uuid().is_nil()
            || self.inviter.as_uuid().is_nil()
            || self.genesis.0 == [0; 32]
            || self.policy.0 == [0; 32]
            || self.policy_digest.0 == [0; 32]
            || self.instance.as_uuid().is_nil()
            || self.expires_at_ms <= 0
            || self.role == Role::Owner
            || !self.disclosure.history
            || !self.disclosure.trash
        {
            return Err(invalid());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    pub id: WorkspaceAdoptionId,
    pub scope: UserScopeId,
    pub expected_profile: ProfileId,
    pub actor: Actor,
    /// Confirmed public name/color selected at Accept. Later local edits do
    /// not silently change the initial signed member-profile publication.
    pub member_profile: crate::collaboration::MemberProfile,
    /// This claimant's endpoint from its published device binding.
    pub endpoint: [u8; 32],
    /// Original codev1 authenticated provider. Route hints may refresh on
    /// repaste; this authority pin cannot change under an existing operation.
    pub provider_endpoint: [u8; 32],
    /// Domain-separated invitation secret digest, never its bearer bytes.
    /// Repasted codes may refresh routes but must match this same credential.
    pub secret_digest: [u8; 32],
    pub consent: Consent,
    pub request: Request,
    /// Persisted before the first admission send. A digest alone cannot
    /// reconstruct the exact request after an uncertain remote result.
    pub request_bytes: Vec<u8>,
    pub request_digest: Digest,
}
impl Intent {
    pub fn validate(&self) -> Result<()> {
        self.consent.validate()?;
        self.member_profile.validate()?;
        if self.actor.profile != self.expected_profile
            || self.request.claimant != self.actor.profile
            || self.request.invitation.target != Target::Workspace(self.consent.workspace)
            || self.request.invitation.instance != self.consent.instance
            || self.request.invitation.policy.0 != self.consent.policy.0
            || self.request.invitation.digest != self.consent.policy_digest
            || self.request.invitation.mode != self.consent.mode
            || self.request.invitation.expires_at_ms != self.consent.expires_at_ms
            || self.request.effect != effect_digest(self.consent.role, self.consent.disclosure)?
            || self.request.canonical() != self.request_bytes
            || self.request.digest() != self.request_digest
            || self.endpoint == [0; 32]
            || self.provider_endpoint == [0; 32]
            || self.secret_digest == [0; 32]
            || self.consent.genesis.0 == [0; 32]
            || !self.consent.disclosure.history
            || !self.consent.disclosure.trash
            || self.consent.role == Role::Owner
        {
            return Err(invalid());
        }
        Ok(())
    }
    pub fn fingerprint(&self) -> Result<Digest> {
        self.validate()?;
        let bytes =
            crate::collaboration::canonical(b"koru:local-workspace-adoption-intent:v1\0", self)?;
        Ok(Digest(*blake3::hash(&bytes).as_bytes()))
    }
}

/// A private allocation nonce is distinct from adoption identity or challenge.
#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct AllocationNonce(pub [u8; 32]);
impl std::fmt::Debug for AllocationNonce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AllocationNonce(<redacted>)")
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedAllocation {
    pub allocation: AllocationNonce,
    pub receipt: Option<Digest>,
    pub cut: Option<Digest>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
pub enum Phase {
    Accepted,
    /// Explicit cancellation before any admission send became possible.
    Cancelled,
    AdmissionPending,
    /// Verified terminal remote decision, never a transport failure.
    Closed {
        reason: crate::admission::workspace::Closure,
    },
    Admitted,
    Reserved {
        allocation: AllocationNonce,
    },
    Allocated {
        allocation: AllocationNonce,
        receipt: Digest,
    },
    Receiving {
        allocation: AllocationNonce,
        receipt: Digest,
        cut: Digest,
    },
    Ready {
        allocation: AllocationNonce,
        receipt: Digest,
        cut: Digest,
    },
    Promoted {
        allocation: AllocationNonce,
        receipt: Digest,
        cut: Digest,
    },
    /// Recoverably return this exact unpublished owned canonical storage to
    /// its private allocation before releasing the per-workspace active key.
    Retiring {
        allocation: AllocationNonce,
        receipt: Digest,
        cut: Digest,
    },
    /// Explicit local supersession, never remote leave or admission closure.
    /// Ownership/result evidence remains retained; no worker may resume it.
    Superseded {
        retained: Option<RetainedAllocation>,
    },
    Complete {
        allocation: AllocationNonce,
        receipt: Digest,
        cut: Digest,
        name: FactId,
    },
}
impl Phase {
    pub fn may_supersede(&self) -> bool {
        matches!(
            self,
            Self::Admitted
                | Self::Reserved { .. }
                | Self::Allocated { .. }
                | Self::Receiving { .. }
                | Self::Ready { .. }
                | Self::Promoted { .. }
                | Self::Retiring { .. }
        )
    }
    pub fn retained(&self) -> Option<RetainedAllocation> {
        let (allocation, receipt, cut) = match self {
            Self::Reserved { allocation } => (*allocation, None, None),
            Self::Allocated {
                allocation,
                receipt,
            } => (*allocation, Some(*receipt), None),
            Self::Receiving {
                allocation,
                receipt,
                cut,
            }
            | Self::Ready {
                allocation,
                receipt,
                cut,
            }
            | Self::Promoted {
                allocation,
                receipt,
                cut,
            }
            | Self::Retiring {
                allocation,
                receipt,
                cut,
            }
            | Self::Complete {
                allocation,
                receipt,
                cut,
                ..
            } => (*allocation, Some(*receipt), Some(*cut)),
            Self::Superseded { retained } => return retained.clone(),
            _ => return None,
        };
        Some(RetainedAllocation {
            allocation,
            receipt,
            cut,
        })
    }
    pub fn superseded(&self) -> Result<Self> {
        if !self.may_supersede() {
            return Err(conflict());
        }
        Ok(Self::Superseded {
            retained: self.retained(),
        })
    }
    pub fn allocation(&self) -> Option<AllocationNonce> {
        match self {
            Self::Accepted
            | Self::Cancelled
            | Self::AdmissionPending
            | Self::Closed { .. }
            | Self::Admitted => None,
            Self::Reserved { allocation }
            | Self::Allocated { allocation, .. }
            | Self::Receiving { allocation, .. }
            | Self::Ready { allocation, .. }
            | Self::Promoted { allocation, .. }
            | Self::Retiring { allocation, .. }
            | Self::Complete { allocation, .. } => Some(*allocation),
            Self::Superseded { retained } => retained.as_ref().map(|owned| owned.allocation),
        }
    }
    fn valid_identifiers(&self) -> bool {
        match self {
            Self::Allocated { receipt, .. } => receipt.0 != [0; 32],
            Self::Receiving { receipt, cut, .. }
            | Self::Ready { receipt, cut, .. }
            | Self::Promoted { receipt, cut, .. }
            | Self::Retiring { receipt, cut, .. } => receipt.0 != [0; 32] && cut.0 != [0; 32],
            Self::Superseded {
                retained: Some(owned),
            } => {
                owned.receipt.is_none_or(|receipt| receipt.0 != [0; 32])
                    && owned
                        .cut
                        .is_none_or(|cut| cut.0 != [0; 32] && owned.receipt.is_some())
            }
            Self::Complete {
                receipt, cut, name, ..
            } => receipt.0 != [0; 32] && cut.0 != [0; 32] && name.0 != [0; 32],
            _ => true,
        }
    }
}

/// Exact own-name input retained before the Agent wait. The signed artifact
/// remains inside the owned stage until committed; this journal retains only
/// its body-derived identity and the exact cut acknowledged by the provider.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemberName {
    pub body: crate::collaboration::FactBody,
    pub committed: Option<FactId>,
    pub acknowledged_cut: Option<Digest>,
}
impl MemberName {
    pub fn fact_id(&self) -> Result<FactId> {
        Ok(FactId(
            *blake3::hash(&crate::collaboration::SignedFact::signing_bytes(
                &self.body,
            )?)
            .as_bytes(),
        ))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub format: u32,
    pub revision: i64,
    pub intent: Intent,
    /// Exact verified canonical result, bound once it exists. No second
    /// payload store/journal is introduced for uncertain admission recovery.
    pub result_bytes: Option<Vec<u8>>,
    pub result_digest: Option<Digest>,
    pub member_name: Option<MemberName>,
    pub phase: Phase,
}
impl Job {
    pub fn accepted(intent: Intent) -> Result<Self> {
        intent.validate()?;
        Ok(Self {
            format: FORMAT,
            revision: 0,
            intent,
            result_bytes: None,
            result_digest: None,
            member_name: None,
            phase: Phase::Accepted,
        })
    }
    pub fn validate(&self) -> Result<()> {
        if self.format != FORMAT {
            return Err(Error::bare(Code::SchemaTooNew));
        }
        self.intent.validate()?;
        if self.revision < 0
            || self.phase.allocation().is_some_and(|n| n.0 == [0; 32])
            || !self.phase.valid_identifiers()
        {
            return Err(invalid());
        }
        if let Some(name) = &self.member_name {
            if name.body.workspace != self.intent.consent.workspace
                || name.body.genesis != self.intent.consent.genesis
                || name.body.actor != self.intent.actor
                || name.body.action
                    != crate::collaboration::Action::SetMemberProfile(
                        self.intent.member_profile.clone(),
                    )
                || name
                    .committed
                    .is_some_and(|id| name.fact_id().ok() != Some(id))
                || name
                    .acknowledged_cut
                    .is_some_and(|cut| cut.0 == [0; 32] || name.committed.is_none())
                || self.result_bytes.is_none()
            {
                return Err(invalid());
            }
            let result = WorkspaceResult::decode(self.result_bytes.as_ref().ok_or_else(invalid)?)?;
            if !matches!(result.decision, crate::admission::workspace::Decision::Admitted { generation, .. } if generation == name.body.issuer_generation)
            {
                return Err(invalid());
            }
        }
        if let Phase::Promoted { cut, .. }
        | Phase::Retiring { cut, .. }
        | Phase::Complete { cut, .. } = self.phase
        {
            if self
                .member_name
                .as_ref()
                .is_none_or(|name| name.committed.is_none() || name.acknowledged_cut != Some(cut))
            {
                return Err(invalid());
            }
        }
        if let Phase::Complete { name, .. } = self.phase {
            if self.member_name.as_ref().and_then(|n| n.committed) != Some(name) {
                return Err(invalid());
            }
        }
        match (&self.result_bytes, self.result_digest) {
            (None, None)
                if matches!(
                    self.phase,
                    Phase::Accepted | Phase::Cancelled | Phase::AdmissionPending
                ) => {}
            (Some(bytes), Some(digest))
                if !matches!(
                    self.phase,
                    Phase::Accepted | Phase::Cancelled | Phase::AdmissionPending
                ) =>
            {
                if bytes.len() > crate::collaboration::MAX_UNIT_BYTES {
                    return Err(invalid());
                }
                let result = WorkspaceResult::decode(bytes)?;
                if result.request != self.intent.request
                    || result.digest()? != digest
                    || result.policy != self.intent.consent.policy
                {
                    return Err(invalid());
                }
                match (&self.phase, &result.decision) {
                    (
                        Phase::Closed { reason },
                        crate::admission::workspace::Decision::Closed { reason: held, .. },
                    ) if reason == held => {}
                    (Phase::Closed { .. }, _)
                    | (_, crate::admission::workspace::Decision::Closed { .. }) => {
                        return Err(invalid());
                    }
                    (_, crate::admission::workspace::Decision::Admitted { fact, .. }) => {
                        let crate::collaboration::Action::Grant {
                            target, role, pin, ..
                        } = &fact.body.action
                        else {
                            return Err(invalid());
                        };
                        if *target != self.intent.expected_profile
                            || *role != self.intent.consent.role
                            || *pin != Some(self.intent.actor.binding)
                            || fact.body.genesis != self.intent.consent.genesis
                        {
                            return Err(invalid());
                        }
                    }
                }
            }
            _ => return Err(invalid()),
        }
        Ok(())
    }
    pub fn canonical(&self) -> Result<String> {
        self.validate()?;
        let value = serde_json::to_string(self).map_err(|_| invalid())?;
        if value.len() > MAX_JOB_BYTES {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        Ok(value)
    }
    pub fn decode(value: &str) -> Result<Self> {
        if value.len() > MAX_JOB_BYTES {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        let job: Self = serde_json::from_str(value).map_err(|_| Error::bare(Code::CorruptState))?;
        if job.canonical()? != value {
            return Err(Error::bare(Code::CorruptState));
        }
        Ok(job)
    }
    /// Persistence validates this in addition to exact SQL compare-and-set.
    pub fn follows(&self, old: &Self) -> Result<()> {
        self.validate()?;
        old.validate()?;
        if self.intent != old.intent
            || self.revision != old.revision.checked_add(1).ok_or_else(conflict)?
            || old.result_bytes.is_some()
                && (self.result_bytes != old.result_bytes
                    || self.result_digest != old.result_digest)
        {
            return Err(conflict());
        }
        let name_progress = match (&old.member_name, &self.member_name) {
            (None, None) => false,
            (None, Some(name)) if name.committed.is_none() && name.acknowledged_cut.is_none() => {
                true
            }
            (Some(a), Some(b)) if a == b => false,
            (Some(a), Some(b))
                if a.body == b.body
                    && a.committed.is_none()
                    && b.committed.is_some()
                    && a.acknowledged_cut == b.acknowledged_cut =>
            {
                true
            }
            (Some(a), Some(b))
                if a.body == b.body
                    && a.committed.is_some()
                    && a.committed == b.committed
                    && matches!(self.phase, Phase::Ready { cut, .. } if b.acknowledged_cut == Some(cut)) =>
            {
                true
            }
            _ => return Err(conflict()),
        };
        if name_progress {
            return if self.phase == old.phase
                && matches!(self.phase, Phase::Receiving { .. } | Phase::Ready { .. })
            {
                Ok(())
            } else {
                Err(conflict())
            };
        }
        if let Phase::Superseded { retained } = &self.phase {
            return if old.phase.may_supersede() && *retained == old.phase.retained() {
                Ok(())
            } else {
                Err(conflict())
            };
        }
        let valid = match (&old.phase, &self.phase) {
            (Phase::Accepted, Phase::Cancelled)
            | (Phase::AdmissionPending, Phase::Closed { .. }) => true,
            (Phase::Accepted, Phase::AdmissionPending)
            | (Phase::AdmissionPending, Phase::Admitted)
            | (Phase::Admitted, Phase::Reserved { .. }) => true,
            (Phase::Reserved { allocation: a }, Phase::Reserved { allocation: b }) => a != b,
            (Phase::Reserved { allocation: a }, Phase::Allocated { allocation: b, .. }) => a == b,
            (
                Phase::Allocated {
                    allocation: a,
                    receipt: x,
                },
                Phase::Receiving {
                    allocation: b,
                    receipt: y,
                    ..
                },
            ) => a == b && x == y,
            (
                Phase::Allocated { .. } | Phase::Receiving { .. } | Phase::Ready { .. },
                Phase::Reserved { .. },
            ) => old.phase.allocation() != self.phase.allocation(),
            (
                Phase::Ready {
                    allocation: a,
                    receipt: x,
                    cut: c,
                }
                | Phase::Promoted {
                    allocation: a,
                    receipt: x,
                    cut: c,
                },
                Phase::Retiring {
                    allocation: b,
                    receipt: y,
                    cut: d,
                },
            ) => a == b && x == y && c == d,
            (
                Phase::Receiving {
                    allocation: a,
                    receipt: x,
                    cut: c,
                },
                Phase::Ready {
                    allocation: b,
                    receipt: y,
                    cut: d,
                },
            )
            | (
                Phase::Ready {
                    allocation: a,
                    receipt: x,
                    cut: c,
                },
                Phase::Promoted {
                    allocation: b,
                    receipt: y,
                    cut: d,
                },
            )
            | (
                Phase::Promoted {
                    allocation: a,
                    receipt: x,
                    cut: c,
                },
                Phase::Complete {
                    allocation: b,
                    receipt: y,
                    cut: d,
                    name: _,
                },
            ) => a == b && x == y && c == d,
            _ => false,
        };
        if valid { Ok(()) } else { Err(conflict()) }
    }
}

pub fn job_prefix(profile: ProfileId) -> String {
    format!("collaboration.adoption.job.{}.", profile.to_storage())
}
pub fn job_key(profile: ProfileId, id: WorkspaceAdoptionId) -> String {
    format!("{}{}", job_prefix(profile), id.to_storage())
}
pub fn active_key(workspace: WorkspaceId) -> String {
    format!(
        "collaboration.adoption.workspace.{}",
        workspace.to_storage()
    )
}

/// The documents a published Join routes to its workspace, sorted: every
/// current resource except the governance record. The catalog routes what
/// the manifest lists (and the manifest itself), exactly what the Store's
/// authority read projects and its listing repair writes; the sharer's own
/// activation never routes the governance record either. Routing it here
/// made every joined copy's listing "differ", so the window refused to open
/// the workspace (smoke run 2).
pub fn routed_documents(index: &crate::bootstrap::VerifiedIndex) -> Vec<crate::DocumentId> {
    let mut routes: Vec<_> = index
        .index()
        .entries
        .iter()
        .filter_map(|entry| match entry.identity {
            crate::bootstrap::Identity::Current { document }
                if entry.descriptor.as_ref().is_none_or(|descriptor| {
                    descriptor.kind != crate::collaboration::ResourceKind::Governance
                }) =>
            {
                Some(document)
            }
            _ => None,
        })
        .collect();
    routes.sort_unstable();
    routes
}

/// Final local listing and all resource routes. Constructed only after the
/// owned stage is promoted; the catalog commits it with the Complete job.
/// No creation custody, admission coordinator or derived lineage is planted.
pub struct Publication {
    workspace: crate::Workspace,
    unit: crate::ports::RootCatalogUnitCommit,
    locations: Vec<crate::DocumentId>,
}
impl Publication {
    pub fn new(
        job: &Job,
        workspace: crate::Workspace,
        snapshot: Vec<u8>,
        index: &crate::bootstrap::VerifiedIndex,
        promotion: &dyn OwnedPromotion,
    ) -> Result<Self> {
        job.validate()?;
        promotion.receipt().check_job(job)?;
        if !matches!(job.phase, Phase::Complete { cut, .. } if cut == index.digest())
            || workspace.id != job.intent.consent.workspace
            || index.index().workspace != workspace.id
            || index.index().genesis != job.intent.consent.genesis
            || workspace.owner != job.intent.expected_profile
            || workspace.deleted_at.is_some()
        {
            return Err(invalid());
        }
        let root =
            crate::root_catalog::WorkspaceCatalogUnit::from_snapshot(&snapshot, workspace.id, 0)?;
        if !root.is_live()
            || !root.compatibility().writable()
            || root.placement()
                != Some(crate::root_catalog::Placement {
                    profile: Some(workspace.owner),
                    move_id: job.intent.id.as_uuid(),
                })
        {
            return Err(invalid());
        }
        let locations = routed_documents(index);
        if locations.is_empty() || locations.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(invalid());
        }
        Ok(Self {
            unit: crate::ports::RootCatalogUnitCommit {
                unit: crate::root_catalog::CatalogUnitRef::Workspace {
                    workspace: workspace.id,
                },
                snapshot,
                expected_revision: None,
            },
            workspace,
            locations,
        })
    }
    pub fn workspace(&self) -> &crate::Workspace {
        &self.workspace
    }
    pub fn unit(&self) -> &crate::ports::RootCatalogUnitCommit {
        &self.unit
    }
    pub fn locations(&self) -> &[crate::DocumentId] {
        &self.locations
    }
}

/// Detached cleanup of the exact staging allocation for a durable rejoin.
pub type CompletedRejoinCleanup = Box<dyn FnOnce() -> Result<()> + Send>;

/// Private backend ownership evidence. This never grants membership or makes
/// an unrecognized directory adoptable. A backend checks its exact bytes under
/// an exclusive allocation lease before returning a stage handle.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllocationReceipt {
    pub format: u32,
    pub operation: WorkspaceAdoptionId,
    pub workspace: WorkspaceId,
    pub scope: UserScopeId,
    pub intent: Digest,
    pub allocation: AllocationNonce,
}
impl AllocationReceipt {
    pub fn for_job(job: &Job) -> Result<Self> {
        job.validate()?;
        let allocation = job.phase.allocation().ok_or_else(invalid)?;
        Ok(Self {
            format: FORMAT,
            operation: job.intent.id,
            workspace: job.intent.consent.workspace,
            scope: job.intent.scope,
            intent: job.intent.fingerprint()?,
            allocation,
        })
    }
    pub fn canonical(&self) -> Result<Vec<u8>> {
        if self.format != FORMAT || self.allocation.0 == [0; 32] || self.intent.0 == [0; 32] {
            return Err(invalid());
        }
        crate::collaboration::canonical(b"koru:local-workspace-allocation:v1\0", self)
    }
    pub fn digest(&self) -> Result<Digest> {
        Ok(Digest(*blake3::hash(&self.canonical()?).as_bytes()))
    }
    pub fn check_job(&self, job: &Job) -> Result<()> {
        if *self != Self::for_job(job)? {
            return Err(conflict());
        }
        let receipt = job.phase.retained().ok_or_else(conflict)?.receipt;
        if receipt.is_some_and(|digest| self.digest().ok() != Some(digest)) {
            return Err(conflict());
        }
        Ok(())
    }
}

/// Only the trusted backend constructs this handle after verifying the exact
/// durable receipt and acquiring its nonblocking exclusive allocation lease.
pub trait OwnedStage<W>: Send {
    fn receipt(&self) -> &AllocationReceipt;
    fn repository(&mut self) -> &mut W;
    fn retain_index(&mut self, _job: &Job, _index: &crate::bootstrap::VerifiedIndex) -> Result<()> {
        Err(Error::bare(Code::SharedWorkspaceUnsupported))
    }
    /// Only a receipt-checked leased stage accepts verified bootstrap bytes;
    /// this is not a generic workspace or local-client write path.
    fn install_resource(
        &mut self,
        _resource: &crate::bootstrap::PreparedResource,
        _recheck: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        Err(Error::bare(Code::SharedWorkspaceUnsupported))
    }
    fn seal_bootstrap(
        &mut self,
        _job: &Job,
        _index: &crate::bootstrap::VerifiedIndex,
        _receipt: &crate::collaboration::ActivationReceipt,
        _authority: &dyn crate::collaboration::Authority,
        _extractor: &dyn crate::shared_blobs::ReferenceExtractor,
        _recheck: &mut dyn FnMut() -> Result<()>,
    ) -> Result<crate::bootstrap::VerifiedInstallation> {
        Err(Error::bare(Code::SharedWorkspaceUnsupported))
    }
    fn commit_member_name(
        &mut self,
        _commit: &crate::bootstrap::PreparedNameCommit,
        _recheck: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        Err(Error::bare(Code::SharedWorkspaceUnsupported))
    }
    /// Checkpoint and close SQLite before promotion. The allocation lease
    /// remains owned by the returned object until it is dropped.
    fn close(self: Box<Self>) -> Result<Box<dyn OwnedPromotion>>;
}

pub trait OwnedPromotion: Send {
    fn receipt(&self) -> &AllocationReceipt;
    /// Reopen only this exact leased allocation and its durable original
    /// index, validate resources/name, then close every child handle again.
    fn recover_installation(
        &mut self,
        _job: &Job,
        _authority: &dyn crate::collaboration::Authority,
        _extractor: &dyn crate::shared_blobs::ReferenceExtractor,
    ) -> Result<crate::bootstrap::VerifiedInstallation> {
        Err(Error::bare(Code::SharedWorkspaceUnsupported))
    }
    /// Call only in Catalog::transition_adoption's exact Ready -> Promoted
    /// callback. No waiting for another worker, Store, Agent or network.
    fn promote(&mut self, ready: &Job) -> Result<()>;
    /// Only an exact Retiring -> Superseded catalog callback may return this
    /// receipt-owned canonical destination to its private allocation, with
    /// no replacement. It must recover a lost rename reply by exact receipt.
    fn retire(&mut self, _retiring: &Job) -> Result<()> {
        Err(Error::bare(Code::SharedWorkspaceUnsupported))
    }
}

#[cfg(test)]
mod tests;
