// SPDX-License-Identifier: MPL-2.0

//! Additive P25 sponsorship lifecycle contract; no hosted adapter is installed.
//!
//! These domain values are deliberately not wire DTOs or a persisted format.
//! The existing lifecycle repository owns authentication, current Owner/binding
//! verification, billing facts, reconciliation evidence and the atomic commit.
//! The planner supplies only a lifecycle ceiling, never resource permission.

use koru_store_core::collaboration::{Actor, FactId};
use koru_store_core::{ProfileId, WorkspaceId};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{WorkspaceCloudLifecycleRepository, WorkspaceCloudRecord, WorkspaceCloudState};
use crate::workspace_authorization::WorkspaceAuthentication;
use crate::{KoruIdentityId, PortFuture};

pub const CONFORMANCE_VERSION: u32 = 1;
pub const RECOVERY_MILLIS: i64 = 30 * 24 * 60 * 60 * 1_000;

/// A monotonic, nonzero revision in its owning authority's namespace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Revision(u64);

impl Revision {
    pub fn new(value: u64) -> Result<Self, Error> {
        if value == 0 {
            Err(Error::Invalid)
        } else {
            Ok(Self(value))
        }
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    fn next(self) -> Result<Self, Error> {
        self.0.checked_add(1).map(Self).ok_or(Error::Overflow)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub workspace: WorkspaceId,
    pub genesis: FactId,
    pub incarnation: Uuid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sponsor {
    pub account: KoruIdentityId,
    pub profile: ProfileId,
}

/// Loaded under the billing authority's current fence, never from a request's
/// `entitled` flag. The cutoff is the authoritative effective lapse time (which
/// can precede observation), not the worker's clock at first observation.
/// Revisions are monotonic per account; equal revisions must have equal facts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entitlement {
    pub account: KoruIdentityId,
    pub revision: Revision,
    pub eligible_until_millis: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecoveryWindow {
    pub lapsed_at_millis: i64,
    pub deadline_millis: i64,
}

impl RecoveryWindow {
    fn from_cutoff(cutoff: i64) -> Result<Self, Error> {
        Ok(Self {
            lapsed_at_millis: cutoff,
            deadline_millis: cutoff.checked_add(RECOVERY_MILLIS).ok_or(Error::Overflow)?,
        })
    }

    fn validate(self) -> Result<(), Error> {
        if self == Self::from_cutoff(self.lapsed_at_millis)? {
            Ok(())
        } else {
            Err(Error::Invalid)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Active,
    Recovery(RecoveryWindow),
    /// Initial activation has no previous recovery window. A renewal retains
    /// its original window until reconciliation completes or retirement wins.
    ReconciliationRequired(Option<RecoveryWindow>),
    Retired,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sponsorship {
    pub target: Target,
    pub sponsor: Sponsor,
    pub sponsor_revision: Revision,
    pub entitlement: Entitlement,
    pub phase: Phase,
}

impl Sponsorship {
    fn validate(&self) -> Result<(), Error> {
        if self.entitlement.account != self.sponsor.account {
            return Err(Error::Invalid);
        }
        match self.phase {
            Phase::Recovery(window) | Phase::ReconciliationRequired(Some(window)) => {
                window.validate()
            }
            _ => Ok(()),
        }
    }

    fn materialize_lapse(&mut self, now: i64) -> Result<(), Error> {
        if matches!(
            self.phase,
            Phase::Active | Phase::ReconciliationRequired(None)
        ) && now >= self.entitlement.eligible_until_millis
        {
            self.phase = Phase::Recovery(RecoveryWindow::from_cutoff(
                self.entitlement.eligible_until_millis,
            )?);
        }
        Ok(())
    }

    fn observe_entitlement(&mut self, entitlement: Entitlement, now: i64) -> Result<(), Error> {
        validate_entitlement(self.entitlement, entitlement)?;
        // Detect a gap against the previous cutoff before applying a renewal.
        self.materialize_lapse(now)?;
        self.entitlement = entitlement;
        self.materialize_lapse(now)?;
        match &mut self.phase {
            Phase::Recovery(window) | Phase::ReconciliationRequired(Some(window))
                if entitlement.eligible_until_millis < window.lapsed_at_millis =>
            {
                *window = RecoveryWindow::from_cutoff(entitlement.eligible_until_millis)?;
            }
            _ => {}
        }
        if entitlement.eligible_until_millis > now {
            if let Phase::Recovery(window) = self.phase {
                self.phase = Phase::ReconciliationRequired(Some(window));
            }
        }
        Ok(())
    }
}

/// Compare against the existing workspace authority row in the commit lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Basis {
    pub target: Target,
    pub authorization_version: u64,
    pub cloud_access_epoch: u64,
    pub sponsor_revision: Option<Revision>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// The repository verifies this exact actor as a current Owner and verifies
    /// its account/session link; knowing either ID is not sufficient.
    Accept {
        actor: Actor,
        account: KoruIdentityId,
    },
    /// These three commands are internal lifecycle work, not public endpoints.
    RefreshEntitlement,
    CompleteReconciliation,
    RetireExpired,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub operation_id: Uuid,
    pub expected: Basis,
    pub command: Command,
}

impl Request {
    /// Semantic request identity for the existing operation receipt. Server
    /// observation time and freshly loaded evidence are deliberately excluded.
    pub fn digest(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"koru/cloud/workspace-sponsorship/v1\0");
        hash.update(self.operation_id.as_bytes());
        hash.update(self.expected.target.workspace.as_uuid().as_bytes());
        hash.update(self.expected.target.genesis.0);
        hash.update(self.expected.target.incarnation.as_bytes());
        hash.update(self.expected.authorization_version.to_be_bytes());
        hash.update(self.expected.cloud_access_epoch.to_be_bytes());
        match self.expected.sponsor_revision {
            Some(revision) => {
                hash.update([1]);
                hash.update(revision.get().to_be_bytes());
            }
            None => hash.update([0]),
        }
        match &self.command {
            Command::Accept { actor, account } => {
                hash.update([1]);
                hash.update(actor.profile.as_uuid().as_bytes());
                hash.update(actor.device);
                hash.update(actor.binding.0);
                hash.update(account.as_uuid().as_bytes());
            }
            Command::RefreshEntitlement => hash.update([2]),
            Command::CompleteReconciliation => hash.update([3]),
            Command::RetireExpired => hash.update([4]),
        }
        hash.finalize().into()
    }
}

/// A locator for evidence retained and authenticated by the existing hosted
/// reconciliation owner. Matching fields alone never authenticates this value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReconciliationReceipt {
    pub id: Uuid,
    pub basis: Basis,
    pub entitlement_revision: Revision,
}

/// Repository-internal facts after current authentication and authority checks.
/// There is intentionally no Deserialize implementation or boolean proof field.
/// A Rust constructor is not evidence: adapters must verify sources under the
/// same current fence as the eventual commit. No public service consumes these.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Accepted {
        actor: Actor,
        sponsor: Sponsor,
        entitlement: Entitlement,
    },
    EntitlementObserved(Entitlement),
    Reconciled {
        receipt: ReconciliationReceipt,
        entitlement: Entitlement,
    },
    Retire(Entitlement),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    NotAuthorized,
    Unavailable,
    Missing,
    StaleBasis,
    StaleEntitlement,
    ConflictingEntitlement,
    EntitlementExpired,
    EntitlementActive,
    WrongEffect,
    CloudNotEnabled,
    ReconciliationMismatch,
    RecoveryNotExpired,
    Retired,
    NoChange,
    OperationReplay,
    Overflow,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transition {
    /// Clone of the existing authority row; only authorization/access epochs
    /// and updated_at change. Account ownership and membership never change.
    pub workspace: WorkspaceCloudRecord,
    pub sponsorship: Sponsorship,
}

fn validate_target(workspace: &WorkspaceCloudRecord, target: Target) -> Result<(), Error> {
    if workspace.workspace_id != target.workspace || workspace.incarnation_id != target.incarnation
    {
        return Err(Error::StaleBasis);
    }
    Ok(())
}

fn validate_entitlement(previous: Entitlement, next: Entitlement) -> Result<(), Error> {
    if previous.account != next.account {
        return Err(Error::Invalid);
    }
    if next.revision < previous.revision {
        return Err(Error::StaleEntitlement);
    }
    if next.revision == previous.revision && next != previous {
        return Err(Error::ConflictingEntitlement);
    }
    Ok(())
}

/// Plan while the repository holds a coherent authority/billing fence. The
/// repository must not commit this result after that fence changes. Receipt
/// lookup precedes stale-basis checks for an authenticated exact retry; this
/// function only plans a new operation and never acknowledges durability.
pub fn plan_transition(
    workspace: &WorkspaceCloudRecord,
    current: Option<&Sponsorship>,
    request: &Request,
    effect: Effect,
    now: i64,
) -> Result<Transition, Error> {
    let basis = request.expected;
    validate_target(workspace, basis.target)?;
    if workspace.authorization_version != basis.authorization_version
        || workspace.cloud_access_epoch != basis.cloud_access_epoch
        || current.map(|state| state.sponsor_revision) != basis.sponsor_revision
    {
        return Err(Error::StaleBasis);
    }
    if let Some(state) = current {
        state.validate()?;
        if state.target != basis.target {
            return Err(Error::StaleBasis);
        }
        if state.phase == Phase::Retired {
            return Err(Error::Retired);
        }
    }
    if workspace.state != WorkspaceCloudState::Enabled {
        return Err(Error::CloudNotEnabled);
    }
    let mut next = current.cloned();
    if let Some(state) = &mut next {
        state.materialize_lapse(now)?;
    }
    match (&request.command, effect) {
        (
            Command::Accept { actor, account },
            Effect::Accepted {
                actor: verified_actor,
                sponsor,
                entitlement,
            },
        ) => {
            if actor != &verified_actor
                || actor.profile != sponsor.profile
                || *account != sponsor.account
                || entitlement.account != sponsor.account
            {
                return Err(Error::WrongEffect);
            }
            if entitlement.eligible_until_millis <= now {
                return Err(Error::EntitlementExpired);
            }
            if let Some(state) = &next {
                if state.sponsor.account == sponsor.account {
                    validate_entitlement(state.entitlement, entitlement)?;
                }
            }
            let phase = match next.as_ref().map(|state| state.phase) {
                Some(Phase::Active) => Phase::Active,
                Some(Phase::Recovery(window)) => Phase::ReconciliationRequired(Some(window)),
                Some(phase @ Phase::ReconciliationRequired(_)) => phase,
                _ => Phase::ReconciliationRequired(None),
            };
            next = Some(Sponsorship {
                target: basis.target,
                sponsor,
                sponsor_revision: match current {
                    Some(state) => state.sponsor_revision.next()?,
                    None => Revision::new(1)?,
                },
                entitlement,
                phase,
            });
        }
        (Command::RefreshEntitlement, Effect::EntitlementObserved(entitlement)) => {
            let state = next.as_mut().ok_or(Error::Missing)?;
            state.observe_entitlement(entitlement, now)?;
        }
        (
            Command::CompleteReconciliation,
            Effect::Reconciled {
                receipt,
                entitlement,
            },
        ) => {
            let state = next.as_mut().ok_or(Error::Missing)?;
            state.observe_entitlement(entitlement, now)?;
            if state.entitlement.eligible_until_millis <= now {
                return Err(Error::EntitlementExpired);
            }
            if receipt.basis != basis
                || receipt.entitlement_revision != state.entitlement.revision
                || !matches!(state.phase, Phase::ReconciliationRequired(_))
            {
                return Err(Error::ReconciliationMismatch);
            }
            state.phase = Phase::Active;
        }
        (Command::RetireExpired, Effect::Retire(entitlement)) => {
            let state = next.as_mut().ok_or(Error::Missing)?;
            state.observe_entitlement(entitlement, now)?;
            // A committed eligible renewal/transfer wins retention even while
            // reconciliation is pending. A freshly retried cleanup must honor
            // it, not merely fail an old expected-version comparison.
            if state.entitlement.eligible_until_millis > now {
                return Err(Error::EntitlementActive);
            }
            let window = match state.phase {
                Phase::Recovery(window) | Phase::ReconciliationRequired(Some(window)) => window,
                _ => return Err(Error::RecoveryNotExpired),
            };
            if now < window.deadline_millis {
                return Err(Error::RecoveryNotExpired);
            }
            state.phase = Phase::Retired;
        }
        _ => return Err(Error::WrongEffect),
    }
    let sponsorship = next.ok_or(Error::Missing)?;
    sponsorship.validate()?;
    if current == Some(&sponsorship) {
        return Err(Error::NoChange);
    }
    let mut workspace = workspace.clone();
    workspace.authorization_version = workspace
        .authorization_version
        .checked_add(1)
        .ok_or(Error::Overflow)?;
    workspace.cloud_access_epoch = workspace
        .cloud_access_epoch
        .checked_add(1)
        .ok_or(Error::Overflow)?;
    workspace.updated_at_millis = workspace.updated_at_millis.max(now);
    Ok(Transition {
        workspace,
        sponsorship,
    })
}

/// Maximum Cloud availability; callers must additionally authorize the selected
/// member, target, resource, operation and current fence. Recovery never permits
/// content writes or newly attached bytes, and never changes local/P2P access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    ActiveUntil(i64),
    RetainedRecoveryReadUntil(i64),
    Closed,
}

pub fn availability(
    workspace: &WorkspaceCloudRecord,
    state: &Sponsorship,
    current_entitlement: Entitlement,
    now: i64,
) -> Result<Availability, Error> {
    validate_target(workspace, state.target)?;
    state.validate()?;
    if workspace.state != WorkspaceCloudState::Enabled || state.phase == Phase::Retired {
        return Ok(Availability::Closed);
    }
    let mut state = state.clone();
    state.observe_entitlement(current_entitlement, now)?;
    Ok(match state.phase {
        Phase::Active => Availability::ActiveUntil(state.entitlement.eligible_until_millis),
        Phase::Recovery(window) | Phase::ReconciliationRequired(Some(window))
            if now < window.deadline_millis =>
        {
            Availability::RetainedRecoveryReadUntil(window.deadline_millis)
        }
        _ => Availability::Closed,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitReceipt {
    pub operation_id: Uuid,
    pub request_digest: [u8; 32],
    pub transition: Transition,
}

/// A coherent internal read; the stored projection alone is not current billing
/// evidence. Computing availability from this snapshot never increments epochs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub workspace: WorkspaceCloudRecord,
    pub sponsorship: Sponsorship,
    pub current_entitlement: Entitlement,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Committed(CommitReceipt),
    ExactRetry(CommitReceipt),
}

/// Additional methods on the SAME lifecycle repository, not a new service.
/// No production implementation exists in this slice.
pub trait WorkspaceSponsorshipRepository: WorkspaceCloudLifecycleRepository {
    /// Authenticate current caller and command purpose first. Accept verifies
    /// the exact selected Actor's current Owner/binding and account/session;
    /// internal commands require the existing trusted service authority. Never
    /// union Profiles or use placement/owner_account_id as membership proof.
    /// Resolve the accepted governance genesis independently, including initial
    /// sponsorship; the request's genesis cannot establish Q8 activation proof.
    ///
    /// Under one authority transaction/fence: look up the existing operation
    /// receipt, reject changed digest, return authenticated exact retries, load
    /// coherent billing/reconciliation evidence, plan and atomically persist the
    /// supplemental state, existing authority/access epochs, change and receipt.
    /// Recheck current authority through commit; release/abort on revocation.
    /// A failed/NoChange plan creates no receipt. Ack only after durable commit;
    /// never hold this fence across network/identity/provider waits.
    /// Retain terminal incarnation state and receipts across Profile deletion;
    /// an absent projection must never reinitialize a retired incarnation.
    /// A receipt is historical outcome evidence, never a fresh access permit.
    fn apply_sponsorship<'a>(
        &'a self,
        authentication: &'a WorkspaceAuthentication,
        request: Request,
        now_millis: i64,
    ) -> PortFuture<'a, Result<Outcome, Error>>;

    /// Internal authorized snapshot, not a guest-facing DTO: it contains sponsor
    /// account details. The adapter applies current access and scope checks and
    /// loads current billing under a coherent local authority fence. Unknown
    /// billing refuses; never substitute the stored entitlement as a fallback.
    fn sponsorship_snapshot<'a>(
        &'a self,
        authentication: &'a WorkspaceAuthentication,
        workspace: WorkspaceId,
    ) -> PortFuture<'a, Result<Option<Snapshot>, Error>>;
}

#[cfg(test)]
mod tests;
