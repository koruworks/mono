// SPDX-License-Identifier: MPL-2.0

//! First-share composition. Each worker turn is synchronous; extraction and
//! Agent signing happen between turns, without the Store or authority guard.
use super::local_authority::LocalAuthority;
use super::{StoreWorkerClient, WorkerCommand, WorkerError, map_admission_error};
use koru_device::collaboration::TrustedBindings;
use koru_store_api::{
    AppState,
    routes::workspaces::sharing::{
        AbsentFilesFuture, AppearanceFuture, MemberFuture, SharingFuture, SharingService,
    },
};
use koru_store_core::admission::{self, Change, Coordinator, Outcome, Request, Status, Target};
use koru_store_core::collaboration::*;
use koru_store_core::profile_units::{PublicIdentityState, binding::BindingReference};
use koru_store_core::shared_local::LocalMember;
use koru_store_core::{Code, Error, Result, Timestamp, WorkspaceId};
use koru_store_wire::{
    MemberRole, ShareWorkspace, SharingEligibility as Eligibility, WorkspaceMember,
    WorkspaceSharing,
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, Weak},
};

fn forbidden() -> Error {
    Error::bare(Code::Forbidden)
}
fn worker(error: WorkerError) -> Error {
    Error::new(Code::StorageFailed, error.to_string())
}
/// The Store's answer for a signature it did not get. Its own refusal passes
/// through; anything the device or the port said is one retryable failure to
/// the caller — a person is told only that it did not complete — and the
/// exact reason goes to this Store's log, because every reason reads the same
/// on the wire and a refusal that repeats for ever must be diagnosable.
fn signing(error: koru_store_api::signer::SigningError) -> Error {
    match error {
        koru_store_api::signer::SigningError::Store(error) => error,
        other => {
            tracing::warn!(reason = ?other, "collaboration: the device signer did not sign; nothing was committed");
            Error::new(Code::StorageFailed, "collaboration signer unavailable")
        }
    }
}

/// How a first activation attempt ended short of a commit.
enum NotActivated {
    /// The Agent's creation journal holds no seal its current identity issued
    /// for this workspace (`NotSealedHere`), although the Store's own
    /// evidence says it does: the Agent's identity database was reset or
    /// restored apart from the Store. No retry of this attempt can succeed.
    NotSealedHere,
    Failed(Error),
}

impl From<Error> for NotActivated {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}
/// The wire's spelling of a refusal; each is a rule a person is told.
fn refusal_on_wire(reason: MemberRefusal) -> koru_store_wire::MemberRefusal {
    use koru_store_wire::MemberRefusal as Wire;
    match reason {
        MemberRefusal::NotMember => Wire::NotMember,
        MemberRefusal::NotPermitted => Wire::NotPermitted,
        MemberRefusal::OwnerProtected => Wire::OwnerProtected,
        MemberRefusal::OwnerCannotLeave => Wire::OwnerCannotLeave,
        MemberRefusal::TargetNotMember => Wire::TargetNotMember,
        MemberRefusal::MembershipFull => Wire::MembershipFull,
    }
}
fn role(role: Role) -> MemberRole {
    match role {
        Role::Owner => MemberRole::Owner,
        Role::Admin => MemberRole::Admin,
        Role::Editor => MemberRole::Editor,
        Role::Viewer => MemberRole::Viewer,
    }
}

thread_local! {
    // One synchronous worker turn; final SQL clock callbacks cannot lock.
    static CLAIM_CLOCK: std::cell::RefCell<Option<Arc<super::invitations::authority::ClaimSession>>> = const { std::cell::RefCell::new(None) };
}
/// Only Store-verified immutable Owners may administer local custody. The
/// transition permit is exact and exists only during its worker turn, with
/// separate resource and coordinator slots. No verification method reenters
/// the Store, waits on the worker, signs, or performs I/O.
pub struct LocalAdmission {
    local: Arc<LocalAuthority>,
    owners: Mutex<BTreeMap<WorkspaceId, Actor>>,
    transition: Mutex<Option<(Change, bool)>>,
    claim: Mutex<Option<Arc<super::invitations::authority::Permit>>>,
    #[cfg(test)]
    interruption: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    clock: std::sync::atomic::AtomicI64,
    #[cfg(test)]
    before_admission_effect: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}
impl LocalAdmission {
    pub(in crate::daemon) fn local_authority(&self) -> &LocalAuthority {
        &self.local
    }
    pub(in crate::daemon) fn with_claim<T>(
        &self,
        permit: Arc<super::invitations::authority::Permit>,
        effect: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if CLAIM_CLOCK.with(|clock| clock.borrow().is_some()) {
            return Err(forbidden());
        }
        let clock_session = permit.session.clone();
        {
            let mut held = self.claim.lock().map_err(|_| forbidden())?;
            if held.is_some() {
                return Err(forbidden());
            }
            *held = Some(permit);
        }
        struct Clear<'a>(&'a LocalAdmission);
        impl Drop for Clear<'_> {
            fn drop(&mut self) {
                CLAIM_CLOCK.with(|clock| *clock.borrow_mut() = None);
                if let Ok(mut held) = self.0.claim.lock() {
                    *held = None;
                }
            }
        }
        let _clear = Clear(self);
        CLAIM_CLOCK.with(|clock| *clock.borrow_mut() = Some(clock_session));
        effect()
    }
    fn claim(&self) -> Result<Option<Arc<super::invitations::authority::Permit>>> {
        let permit = self
            .claim
            .lock()
            .map(|held| held.clone())
            .map_err(|_| forbidden())?;
        if let Some(permit) = &permit {
            if !CLAIM_CLOCK.with(|clock| {
                clock
                    .borrow()
                    .as_ref()
                    .is_some_and(|held| Arc::ptr_eq(held, &permit.session))
            }) {
                return Err(forbidden());
            }
        }
        Ok(permit)
    }
    #[cfg(test)]
    fn checkpoint(&self, point: usize) -> Result<()> {
        if self.interruption.load(std::sync::atomic::Ordering::SeqCst) == point {
            Err(Error::new(
                Code::StorageFailed,
                "first-share injected interruption",
            ))
        } else {
            Ok(())
        }
    }
    pub(in crate::daemon) fn with_owner<T>(
        &self,
        workspace: WorkspaceId,
        actor: Actor,
        effect: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        {
            let mut owners = self.owners.lock().map_err(|_| forbidden())?;
            if owners.contains_key(&workspace) {
                return Err(forbidden());
            }
            owners.insert(workspace, actor);
        }
        struct Clear<'a>(&'a LocalAdmission, WorkspaceId);
        impl Drop for Clear<'_> {
            fn drop(&mut self) {
                if let Ok(mut owners) = self.0.owners.lock() {
                    owners.remove(&self.1);
                }
            }
        }
        let _clear = Clear(self, workspace);
        effect()
    }
    fn owner(&self, target: Target, actor: &Actor) -> Result<()> {
        let Target::Workspace(workspace) = target else {
            return Err(forbidden());
        };
        if self.owners.lock().map_err(|_| forbidden())?.get(&workspace) != Some(actor) {
            return Err(forbidden());
        }
        self.local.check_current(workspace, actor)
    }
    fn transition(&self, change: &Change, resource: bool) -> Result<()> {
        if self.transition.lock().map_err(|_| forbidden())?.as_ref()
            == Some(&(change.clone(), resource))
        {
            Ok(())
        } else {
            Err(forbidden())
        }
    }
    fn with_transition<T>(
        &self,
        change: Change,
        resource: bool,
        effect: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        {
            let mut slot = self.transition.lock().map_err(|_| forbidden())?;
            if slot.is_some() {
                return Err(forbidden());
            }
            *slot = Some((change, resource));
        }
        struct Clear<'a>(&'a LocalAdmission);
        impl Drop for Clear<'_> {
            fn drop(&mut self) {
                if let Ok(mut slot) = self.0.transition.lock() {
                    *slot = None;
                }
            }
        }
        let _clear = Clear(self);
        effect()
    }
}
impl admission::Authority for LocalAdmission {
    // Foreign claims have no production ingress until W8 authenticates them.
    fn verify_request(&self, request: &Request) -> Result<()> {
        let permit = self.claim()?.ok_or_else(forbidden)?;
        permit.session.check()?;
        if permit.session.request == *request {
            Ok(())
        } else {
            Err(forbidden())
        }
    }
    fn verify_outcome(&self, _: &Outcome) -> Result<()> {
        Err(forbidden())
    }
    fn verify_observation(
        &self,
        outcome: &Outcome,
        observation: &admission::workspace::Observation,
    ) -> Result<()> {
        #[cfg(test)]
        self.checkpoint(5)?;
        if !observation.matches(outcome) {
            return Err(forbidden());
        }
        if let Some(permit) = self.claim()? {
            if permit.session.request != outcome.request {
                return Err(forbidden());
            }
            return permit.session.check();
        }
        let Target::Workspace(workspace) = outcome.request.invitation.target else {
            return Err(forbidden());
        };
        let owner = self
            .owners
            .lock()
            .map_err(|_| forbidden())?
            .get(&workspace)
            .cloned()
            .ok_or_else(forbidden)?;
        self.owner(outcome.request.invitation.target, &owner)
    }
    fn verify_change(&self, change: &Change) -> Result<()> {
        self.transition(change, false)
    }
    fn verify_resource_change(&self, change: &Change) -> Result<()> {
        self.transition(change, true)
    }
    fn verify_recovery(&self, target: Target, actor: &Actor) -> Result<()> {
        self.owner(target, actor)
    }
    fn with_current(
        &self,
        target: Target,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let Target::Workspace(workspace) = target else {
            return Err(forbidden());
        };
        if let Some(permit) = self.claim()? {
            if permit.session.request.invitation.target != target || permit.session.actor != *actor
            {
                return Err(forbidden());
            }
            return permit.session.with_current(&mut || {
                self.local
                    .with_current(workspace, &permit.custodian, effect)
            });
        }
        self.owner(target, actor)?;
        self.local.with_current(workspace, actor, &mut || {
            self.owner(target, actor)?;
            effect()
        })
    }
}

impl admission::workspace::CurrentEvidence for LocalAdmission {
    fn with_batch(
        &self,
        target: Target,
        actors: &[(admission::workspace::Standing, &Actor)],
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        use admission::workspace::Standing;
        let Some(permit) = self.claim()? else {
            return admission::workspace::CurrentEvidence::with_batch(
                self.local.as_ref(),
                target,
                actors,
                effect,
            );
        };
        if target != permit.session.request.invitation.target || actors.is_empty() {
            return Err(forbidden());
        }
        let mut locals = Vec::new();
        for (standing, actor) in actors {
            match standing {
                Standing::Claimant if **actor == permit.session.actor => {}
                Standing::Issuer if **actor == permit.issuer => {}
                Standing::Signer | Standing::Custodian if **actor == permit.custodian => {
                    locals.push((*standing, *actor));
                }
                _ => return Err(forbidden()),
            }
        }
        // Read/replay fences can list only the claimant. Still fence the local
        // designated custodian, exactly once, alongside that live session.
        if locals.is_empty() {
            locals.push((Standing::Custodian, &permit.custodian));
        }
        permit.session.with_current(&mut || {
            admission::workspace::CurrentEvidence::with_batch(
                self.local.as_ref(),
                target,
                &locals,
                &mut || {
                    #[cfg(test)]
                    if actors
                        .iter()
                        .any(|(standing, _)| *standing == Standing::Signer)
                    {
                        let signal = self
                            .before_admission_effect
                            .lock()
                            .map_err(|_| forbidden())?
                            .take();
                        if let Some(signal) = signal {
                            let _ = signal.send(());
                        }
                    }
                    effect()
                },
            )
        })
    }
    fn now_ms(&self) -> Result<i64> {
        CLAIM_CLOCK.with(|clock| match clock.borrow().as_ref() {
            Some(session) => session.check(),
            None => Ok(()),
        })?;
        #[cfg(test)]
        {
            let now = self.clock.load(std::sync::atomic::Ordering::SeqCst);
            if now != 0 {
                return Ok(now);
            }
        }
        admission::workspace::CurrentEvidence::now_ms(self.local.as_ref())
    }
}

struct Host {
    state: Weak<AppState>,
    client: StoreWorkerClient,
    local: Arc<LocalAuthority>,
    admission: Arc<LocalAdmission>,
    /// One appearance change at a time per workspace, from its plan to its
    /// commit, so two requests never plan on the same heads.
    appearance_turns: AppearanceTurns,
    /// Bounded status observations for exact creation seals the live Agent
    /// proved missing. Issuance can only add fresh IDs in one control epoch.
    unavailable_seals: Mutex<BTreeMap<WorkspaceId, SealRefusal>>,
}

#[derive(PartialEq, Eq)]
struct SealRefusal {
    basis: ActivationBasis,
    control: (koru_sync_control::ControlSessionId, u64),
}

/// Per workspace, the turn an appearance change holds across its Agent wait.
#[derive(Default)]
struct AppearanceTurns(Mutex<BTreeMap<WorkspaceId, Arc<tokio::sync::Mutex<()>>>>);

impl AppearanceTurns {
    fn of(&self, workspace: WorkspaceId) -> Arc<tokio::sync::Mutex<()>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(workspace)
            .or_default()
            .clone()
    }
}
pub(super) enum Command {
    Inspect(WorkspaceId),
    Complete {
        workspace: WorkspaceId,
        attempt: ShareWorkspace,
        actor: Actor,
    },
}
pub(super) struct Inspection {
    status: WorkspaceSharing,
    actor: Option<Actor>,
    reference: Option<BindingReference>,
    receipt: Option<ActivationReceipt>,
    name: Option<MemberProfile>,
    basis: Option<ActivationBasis>,
    dependencies: std::collections::BTreeSet<FactId>,
}
pub(super) enum Reply {
    Inspection(Inspection),
    Complete,
}

pub(super) fn install(
    state: &Arc<AppState>,
    client: StoreWorkerClient,
    local: Arc<LocalAuthority>,
) -> Arc<LocalAdmission> {
    let admission = Arc::new(LocalAdmission {
        local: local.clone(),
        owners: Mutex::new(BTreeMap::new()),
        transition: Mutex::new(None),
        claim: Mutex::new(None),
        #[cfg(test)]
        interruption: std::sync::atomic::AtomicUsize::new(0),
        #[cfg(test)]
        clock: std::sync::atomic::AtomicI64::new(0),
        #[cfg(test)]
        before_admission_effect: Mutex::new(None),
    });
    assert!(state.set_admission_authority(admission.clone()));
    assert!(
        state.set_workspace_admission(Arc::new(admission::workspace::Host {
            evidence: admission.clone(),
            custodian: local.clone(),
        }))
    );
    assert!(state.set_sharing_service(Arc::new(Host {
        state: Arc::downgrade(state),
        client,
        local,
        admission: admission.clone(),
        appearance_turns: AppearanceTurns::default(),
        unavailable_seals: Mutex::default(),
    })));
    admission
}

fn inspect(state: &AppState, local: &LocalAuthority, workspace: WorkspaceId) -> Result<Inspection> {
    let authority = state.collaboration_authority().ok_or_else(forbidden)?;
    let mut store = state
        .store
        .lock()
        .map_err(|_| Error::bare(Code::Internal))?;
    store.workspace(workspace)?;
    let evidence = store.workspace_activation_evidence(workspace)?;
    let shared = store.has_shared_authority(workspace)?;
    let mut result = Inspection {
        status: WorkspaceSharing {
            eligibility: Eligibility::PendingAuthority,
            shared,
            local_profile: None,
            local_role: None,
            may_manage: false,
            complete: false,
            pending_attempt: None,
            members: vec![],
        },
        actor: None,
        reference: None,
        receipt: None,
        name: None,
        basis: None,
        dependencies: Default::default(),
    };
    if state.record_signer().is_none() {
        return Ok(result);
    }
    let Some(placement) = evidence.placement else {
        return Ok(result);
    };
    let reference = match local.member_reference(placement) {
        Ok(value) => value,
        Err(_) => return Ok(result),
    };
    let actor = local.acting(workspace, placement)?;
    authority.check_current(workspace, &actor)?;
    result.status.local_profile = Some(placement);
    result.actor = Some(actor.clone());
    result.reference = Some(reference);
    result.name = match store.profile_public_identity(placement)? {
        PublicIdentityState::Ready(identity) => Some(MemberProfile {
            icon: identity.icon().map(str::to_owned),
            name: identity.display_name().to_owned(),
            color: identity.color().map(str::to_owned),
        }),
        PublicIdentityState::NeedsName => None,
    };
    if shared {
        let (receipt, projection) = store.read_shared_governance(workspace, authority.as_ref())?;
        // The catalog row follows governance after every commit; a crash
        // between the two leaves it behind, and every status read repairs it.
        store.follow_governance_appearance(workspace, &projection.appearance)?;
        let member = projection
            .members
            .get(&actor.profile)
            .and_then(|member| member.2);
        if member.is_none()
            || projection.pins.get(&actor.profile).map(|pin| pin.0) != Some(actor.binding)
        {
            result.status.eligibility = Eligibility::NotMember;
            return Ok(result);
        }
        // Nothing carrying member metadata leaves without a current check.
        authority.with_current(workspace, &actor, &mut || {
            authority.check_current(workspace, &actor)
        })?;
        result.status.local_role = member.map(role);
        result.status.may_manage = member.is_some_and(can_manage_invitations);
        result.status.members = projection
            .member_views()
            .into_iter()
            .map(|member| WorkspaceMember {
                profile: member.profile,
                role: role(member.role),
                display_name: member.name,
                icon: member.icon,
                color: member.color,
            })
            .collect();
        let target = Target::Workspace(workspace);
        let resource = store.admission_fence(workspace)?;
        // Coordinator and resource must agree, not merely each be active.
        let coordinator = store.admission_coordinator(target)?;
        result.status.complete = resource.as_ref().is_some_and(|fence| {
            fence.status == Status::Active && coordinator.as_ref() == Some(fence)
        }) && projection.profiles.contains_key(&actor.profile);
        result.status.eligibility = Eligibility::Shared;
        let transfer = koru_store_core::ids::AdmissionTransferId::from_uuid(
            uuid::Uuid::from_bytes(receipt.genesis.body.request_id),
        );
        let recoverable = [&resource, &coordinator].into_iter().all(|fence| {
            fence.as_ref().is_none_or(|fence| {
                (fence.status == Status::Inactive && fence.generation == 0)
                    || (fence.status == Status::Active
                        && fence.generation == 1
                        && fence.transfer == Some(transfer))
            })
        });
        if !result.status.complete && !recoverable {
            result.status.eligibility = Eligibility::AdmissionRecoveryRequired;
        }
        if !result.status.complete
            && recoverable
            && member == Some(Role::Owner)
            && receipt.genesis.body.basis.actor == actor
        {
            result.status.pending_attempt = Some(ShareWorkspace {
                expected_profile: actor.profile,
                request_id: uuid::Uuid::from_bytes(receipt.genesis.body.request_id),
                governance: receipt.genesis.body.governance,
            });
        }
        result.dependencies = projection.order.iter().copied().collect();
        result.receipt = Some(receipt);
        return Ok(result);
    }
    let Some(seal) = evidence.seal.as_ref() else {
        result.status.eligibility = Eligibility::CreationSealMissing;
        return Ok(result);
    };
    let basis = ActivationBasis {
        workspace,
        actor,
        authority_id: *blake3::hash(&seal.allocation.canonical()?).as_bytes(),
    };
    if authority
        .check_sealed_activation(&basis, &evidence)
        .is_err()
    {
        result.status.eligibility = Eligibility::NotLocalOrigin;
        return Ok(result);
    }
    let entries = store.documents(workspace)?;
    if entries
        .iter()
        .any(|entry| !koru_store_core::bootstrap::is_shared_kind(&entry.kind))
    {
        result.status.eligibility = Eligibility::UnsupportedContent;
        return Ok(result);
    }
    result.status.eligibility = if result.name.is_some() {
        Eligibility::Ready
    } else {
        Eligibility::NeedsName
    };
    result.basis = Some(basis);
    Ok(result)
}

pub(super) fn run(
    state: &AppState,
    local: &LocalAuthority,
    admission: &LocalAdmission,
    command: Command,
) -> Result<Reply> {
    match command {
        Command::Inspect(workspace) => Ok(Reply::Inspection(inspect(state, local, workspace)?)),
        Command::Complete {
            workspace,
            attempt,
            actor,
        } => {
            let current = inspect(state, local, workspace)?;
            let receipt = current.receipt.ok_or_else(forbidden)?;
            if current.actor.as_ref() != Some(&actor)
                || actor.profile != attempt.expected_profile
                || current.status.local_role != Some(MemberRole::Owner)
                || receipt.genesis.body.request_id != *attempt.request_id.as_bytes()
                || receipt.genesis.body.governance != attempt.governance
            {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            let authority = state.collaboration_authority().ok_or_else(forbidden)?;
            let mut store = state
                .store
                .lock()
                .map_err(|_| Error::bare(Code::Internal))?;
            let evidence = store.workspace_activation_evidence(workspace)?;
            if evidence.placement != Some(actor.profile)
                || local.acting(workspace, actor.profile)? != actor
                || store.workspace_admission_custodian(
                    workspace,
                    state.workspace_admission().ok_or_else(forbidden)?.as_ref(),
                )? != actor
            {
                return Err(forbidden());
            }
            admission.with_owner(workspace, actor.clone(), || {
                let target = Target::Workspace(workspace);
                let coordinator = store.initialize_admission(target, &actor, admission)?;
                #[cfg(test)]
                admission.checkpoint(1)?;
                let resource = store.initialize_workspace_admission(
                    workspace,
                    &actor,
                    authority.as_ref(),
                    admission,
                )?;
                #[cfg(test)]
                admission.checkpoint(2)?;
                // Fresh first-share only: restored/handoff authority cannot be
                // resurrected by this path. An interrupted first activation uses
                // its receipt's exact transfer id and generation one.
                let transfer =
                    koru_store_core::ids::AdmissionTransferId::from_uuid(attempt.request_id);
                let activate = |expected: Coordinator| Change::Activate {
                    expected,
                    generation: 1,
                    transfer,
                };
                if resource.status == Status::Inactive && resource.generation == 0 {
                    let change = activate(resource.clone());
                    admission.with_transition(change.clone(), true, || {
                        store.change_workspace_admission(&change, &actor, admission)
                    })?;
                } else if resource.status != Status::Active
                    || resource.generation != 1
                    || resource.transfer != Some(transfer)
                {
                    return Err(forbidden());
                }
                #[cfg(test)]
                admission.checkpoint(3)?;
                if coordinator.status == Status::Inactive && coordinator.generation == 0 {
                    let change = activate(coordinator);
                    admission.with_transition(change.clone(), false, || {
                        store.change_admission(&change, &actor, admission)
                    })?;
                } else if coordinator.status != Status::Active
                    || coordinator.generation != 1
                    || coordinator.transfer != Some(transfer)
                {
                    return Err(forbidden());
                }
                #[cfg(test)]
                admission.checkpoint(4)?;
                Ok(Reply::Complete)
            })
        }
    }
}

impl Host {
    async fn activate(
        &self,
        attempt: &ShareWorkspace,
        context: Inspection,
    ) -> std::result::Result<(), NotActivated> {
        use koru_store_api::signer::{SigningError, SigningRefusal};
        let basis = context.basis.ok_or_else(forbidden)?;
        let workspace = basis.workspace;
        let control = self.local.control_epoch();
        let mut preparation = self
            .client
            .prepare_sealed_activation(
                basis.clone(),
                *attempt.request_id.as_bytes(),
                attempt.governance,
                Timestamp::now(),
            )
            .await
            .map_err(worker)??;
        preparation.enable_invitations(context.reference.ok_or_else(forbidden)?)?;
        let state = self.state.upgrade().ok_or_else(forbidden)?;
        let genesis = match state.sign_genesis(preparation.signing_body()?).await {
            Ok(genesis) => {
                self.unavailable_seals.lock().unwrap().remove(&workspace);
                genesis
            }
            Err(SigningError::Refused(SigningRefusal::NotSealedHere)) => {
                if let Some(control) = control
                    && self.local.control_epoch() == Some(control)
                {
                    let mut refusals = self.unavailable_seals.lock().unwrap();
                    if refusals.len() >= 256 && !refusals.contains_key(&workspace) {
                        refusals.pop_first();
                    }
                    refusals.insert(workspace, SealRefusal { basis, control });
                }
                tracing::warn!(
                    workspace = ?workspace,
                    "first share: the Agent holds no creation seal for this workspace under its current identity; it cannot be shared from this device"
                );
                return Err(NotActivated::NotSealedHere);
            }
            Err(error) => return Err(signing(error).into()),
        };
        let sealed = self
            .client
            .stage_sealed_activation(preparation, genesis, Timestamp::now())
            .await
            .map_err(worker)??;
        self.client
            .activate_sealed(sealed)
            .await
            .map_err(worker)??;
        Ok(())
    }
    async fn command(&self, command: Command) -> Result<Reply> {
        let (reply, response) = tokio::sync::oneshot::channel();
        self.client
            .requests
            .try_send(WorkerCommand::FirstShare {
                command,
                local: self.local.clone(),
                admission: self.admission.clone(),
                reply,
            })
            .map_err(map_admission_error)
            .map_err(worker)?;
        response
            .await
            .map_err(|_| Error::bare(Code::StorageFailed))?
    }
    async fn inspect(&self, workspace: WorkspaceId) -> Result<Inspection> {
        match self.command(Command::Inspect(workspace)).await? {
            Reply::Inspection(mut value) => {
                let mut refusals = self.unavailable_seals.lock().unwrap();
                if let Some(refusal) = refusals.get(&workspace) {
                    if self.local.control_epoch() != Some(refusal.control)
                        || value.receipt.is_some()
                        || value
                            .basis
                            .as_ref()
                            .is_some_and(|basis| basis != &refusal.basis)
                    {
                        refusals.remove(&workspace);
                    } else if value.status.eligibility == Eligibility::Ready
                        && value.basis.as_ref() == Some(&refusal.basis)
                    {
                        value.status.eligibility = Eligibility::NotLocalOrigin;
                    }
                }
                Ok(value)
            }
            _ => Err(Error::bare(Code::Internal)),
        }
    }
    async fn finish(
        &self,
        workspace: WorkspaceId,
        attempt: ShareWorkspace,
        context: Inspection,
    ) -> Result<WorkspaceSharing> {
        let receipt = context.receipt.ok_or_else(forbidden)?;
        let actor = context.actor.ok_or_else(forbidden)?;
        if context.status.local_role != Some(MemberRole::Owner)
            || actor.profile != attempt.expected_profile
            || receipt.genesis.body.basis.actor != actor
            || receipt.genesis.body.request_id != *attempt.request_id.as_bytes()
            || receipt.genesis.body.governance != attempt.governance
        {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        // A completed activation attempt is immutable. Later Profile-name
        // publication belongs to member management, never an exact retry.
        if context.status.complete {
            return Ok(context.status);
        }
        let state = self.state.upgrade().ok_or_else(forbidden)?;
        if context
            .status
            .members
            .iter()
            .find(|member| member.profile == actor.profile)
            .is_none_or(|member| member.display_name.is_none())
        {
            let name = context.name.ok_or_else(forbidden)?;
            let signed = state
                .sign_and_commit_fact(FactBody {
                    workspace,
                    governance: receipt.genesis.body.governance,
                    genesis: receipt.genesis_id,
                    actor: actor.clone(),
                    issuer_generation: Generation::Initial,
                    dependencies: context.dependencies,
                    action: Action::SetMemberProfile(name.clone()),
                })
                .await;
            if let Err(error) = signed {
                // An exact duplicate may have committed this intended name
                // between our inspection and candidate check. Accept only
                // that durable effect under this same actor and receipt.
                let matched = self.inspect(workspace).await.is_ok_and(|current| {
                    current.actor.as_ref() == Some(&actor)
                        && current.receipt.as_ref() == Some(&receipt)
                        && current.status.local_role == Some(MemberRole::Owner)
                        && current.status.members.iter().any(|member| {
                            member.profile == actor.profile
                                && member.display_name.as_ref() == Some(&name.name)
                                && member.color == name.color
                        })
                });
                if !matched {
                    return Err(signing(error));
                }
            }
        }
        self.command(Command::Complete {
            workspace,
            attempt,
            actor,
        })
        .await?;
        let status = self.inspect(workspace).await?.status;
        if !status.complete {
            return Err(Error::new(
                Code::StorageFailed,
                "sharing initialization pending",
            ));
        }
        state.notify_catalog_change();
        if let Some(reader) = state.reading_service() {
            reader.shared_parent_changed(workspace, None);
        }
        Ok(status)
    }
}
impl Host {
    /// Plan against governance as it stands (whichever device wrote it),
    /// sign through the Agent with no Store lock held, and apply through the
    /// governance path, which checks everything again. A refusal is planned
    /// before anything is signed, so nothing is ever half-applied: a failed
    /// signature or commit leaves governance as it was, and a retry plans
    /// again from the current state (a change that did apply is then
    /// already in effect and signs nothing).
    async fn change(
        &self,
        workspace: WorkspaceId,
        change: koru_store_wire::ChangeMember,
    ) -> Result<koru_store_wire::MemberChanged> {
        use koru_store_wire::{MemberAction, MemberChangeOutcome as Outcome};
        let context = self.inspect(workspace).await?;
        let refused = |reason, sharing| {
            Ok(koru_store_wire::MemberChanged {
                outcome: Outcome::Refused { reason },
                sharing,
            })
        };
        let Some(actor) = context.actor.clone() else {
            return refused(koru_store_wire::MemberRefusal::NotMember, context.status);
        };
        if actor.profile != change.expected_profile {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        // A Leave by someone whose membership has ended still goes to the
        // plan: if it ended by their own Leave, the retry is already in
        // effect; any other way, the plan refuses it as not a member.
        if !context.status.shared
            || (context.status.eligibility == Eligibility::NotMember
                && change.action != MemberAction::Leave)
        {
            return refused(koru_store_wire::MemberRefusal::NotMember, context.status);
        }
        // Whether a removal is told to the removed person (kept on this
        // device only, see `untold_removals`).
        let mut tell = true;
        let request = match change.action {
            MemberAction::Leave => MemberChange::Leave,
            MemberAction::Remove { target, tell: told } => {
                tell = told;
                MemberChange::Remove { target }
            }
            MemberAction::ChangeRole { target, role } => MemberChange::SetRole {
                target,
                role: match role {
                    MemberRole::Owner => Role::Owner,
                    MemberRole::Admin => Role::Admin,
                    MemberRole::Editor => Role::Editor,
                    MemberRole::Viewer => Role::Viewer,
                    MemberRole::Unknown => return Err(Error::bare(Code::InvalidRequest)),
                },
            },
        };
        let state = self.state.upgrade().ok_or_else(forbidden)?;
        let authority = state.collaboration_authority().ok_or_else(forbidden)?;
        let plan = state
            .store
            .lock()
            .map_err(|_| Error::bare(Code::Internal))?
            .plan_member_change(workspace, &actor, request, authority.as_ref())?;
        let outcome = match plan {
            Err(reason) => Outcome::Refused {
                reason: refusal_on_wire(reason),
            },
            Ok(MemberPlan::AlreadyInEffect) => Outcome::AlreadyInEffect,
            Ok(MemberPlan::Sign(body)) => {
                // The choice is stored before the removal exists, so no
                // session or Begin ever sees the removal without it.
                if let Action::Remove { target, expected } = &body.action {
                    state
                        .store
                        .lock()
                        .map_err(|_| Error::bare(Code::Internal))?
                        .set_removal_told(workspace, *target, expected.generation, tell)?;
                }
                state.sign_and_commit_fact(body).await.map_err(signing)?;
                Outcome::Applied
            }
        };
        Ok(koru_store_wire::MemberChanged {
            outcome,
            sharing: self.inspect(workspace).await?.status,
        })
    }

    /// The Owner's new name, icon and color, as [`Self::change`] makes a
    /// member change: planned against governance as it stands, signed
    /// through the Agent with no Store lock held, and applied through the
    /// governance path, whose catalog repair every list then shows. A
    /// non-Owner, a former member and a device whose membership is pinned
    /// elsewhere are refused with the shared appearance refusal before
    /// anything is signed; a change already in effect signs nothing.
    async fn appearance(&self, workspace: WorkspaceId, change: AppearanceChange) -> Result<()> {
        use koru_store_core::shared_local::Refused;
        let turn = self.appearance_turns.of(workspace);
        let _turn = turn.lock().await;
        let context = self.inspect(workspace).await?;
        let Some(actor) = context.actor else {
            return Err(Refused::Appearance.error());
        };
        if !context.status.shared || context.status.eligibility == Eligibility::NotMember {
            return Err(Refused::Appearance.error());
        }
        let state = self.state.upgrade().ok_or_else(forbidden)?;
        let authority = state.collaboration_authority().ok_or_else(forbidden)?;
        let plan = state
            .store
            .lock()
            .map_err(|_| Error::bare(Code::Internal))?
            .plan_appearance_change(workspace, &actor, change, authority.as_ref())?;
        match plan {
            Ok(MemberPlan::AlreadyInEffect) => Ok(()),
            Ok(MemberPlan::Sign(body)) => {
                state.sign_and_commit_fact(body).await.map_err(signing)?;
                tracing::info!(
                    target: "koru::collaboration",
                    %workspace,
                    "workspace_change direction=local action=appearance"
                );
                Ok(())
            }
            Err(MemberRefusal::MembershipFull) => Err(Error::new(
                Code::PayloadTooLarge,
                "the membership record is full",
            )),
            Err(_) => Err(Refused::Appearance.error()),
        }
    }
}

impl SharingService for Host {
    fn refresh_member_profile(
        &self,
        workspace: WorkspaceId,
        profile: koru_store_core::ProfileId,
    ) -> AppearanceFuture<'_> {
        Box::pin(async move {
            let turn = self.appearance_turns.of(workspace);
            let _turn = turn.lock().await;
            let context = self.inspect(workspace).await?;
            let actor = context.actor.ok_or_else(forbidden)?;
            if actor.profile != profile {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            // Former copies keep their historical identity; there is no current
            // membership in which to publish a new appearance.
            if context.status.eligibility == Eligibility::NotMember {
                return Ok(());
            }
            let state = self.state.upgrade().ok_or_else(forbidden)?;
            let authority = state.collaboration_authority().ok_or_else(forbidden)?;
            let plan = state
                .store
                .lock()
                .map_err(|_| Error::bare(Code::Internal))?
                .plan_member_profile_refresh(workspace, &actor, authority.as_ref())?;
            match plan {
                Ok(MemberPlan::AlreadyInEffect) => Ok(()),
                Ok(MemberPlan::Sign(body)) => {
                    state.sign_and_commit_fact(body).await.map_err(signing)?;
                    state.presence.refresh_local_profile(workspace, profile);
                    tracing::info!(%workspace, %profile, "signed member appearance refreshed");
                    Ok(())
                }
                Err(MemberRefusal::MembershipFull) => Err(Error::bare(Code::PayloadTooLarge)),
                Err(_) => Err(forbidden()),
            }
        })
    }

    fn set_appearance(
        &self,
        workspace: WorkspaceId,
        change: AppearanceChange,
    ) -> AppearanceFuture<'_> {
        Box::pin(self.appearance(workspace, change))
    }
    fn change_member(
        &self,
        workspace: WorkspaceId,
        change: koru_store_wire::ChangeMember,
    ) -> MemberFuture<'_> {
        Box::pin(self.change(workspace, change))
    }
    fn status(&self, workspace: WorkspaceId) -> SharingFuture<'_> {
        Box::pin(async move {
            let context = self.inspect(workspace).await?;
            Ok(context.status)
        })
    }
    fn absent_files(&self, workspace: WorkspaceId) -> AbsentFilesFuture<'_> {
        Box::pin(super::shared_blobs::absent_files(&self.client, workspace))
    }
    fn share(&self, workspace: WorkspaceId, attempt: ShareWorkspace) -> SharingFuture<'_> {
        Box::pin(async move {
            if attempt.request_id.get_version() != Some(uuid::Version::Random)
                || attempt.request_id.get_variant() != uuid::Variant::RFC4122
                || attempt.governance.as_uuid().get_version() != Some(uuid::Version::Random)
                || attempt.governance.as_uuid().get_variant() != uuid::Variant::RFC4122
            {
                return Err(Error::bare(Code::InvalidRequest));
            }
            let context = self.inspect(workspace).await?;
            if context
                .actor
                .as_ref()
                .is_some_and(|actor| actor.profile != attempt.expected_profile)
            {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            if context.status.shared {
                return self.finish(workspace, attempt, context).await;
            }
            if context.status.eligibility != Eligibility::Ready {
                return Ok(context.status);
            }
            if let Err(error) = self.activate(&attempt, context).await {
                // Another accepted copy of this attempt may have committed
                // while capture/signing was in flight. The durable receipt,
                // never the partial preparation, decides the retry rights.
                let current = self.inspect(workspace).await?;
                if current.receipt.is_some() {
                    return self.finish(workspace, attempt, current).await;
                }
                return match error {
                    // Not "could not be confirmed, retry": no retry can
                    // succeed. Answered as the eligibility the Store's own
                    // check gives a workspace this identity did not create,
                    // which a window already words as "cannot be shared from
                    // this device".
                    NotActivated::NotSealedHere => {
                        let mut status = current.status;
                        status.eligibility = Eligibility::NotLocalOrigin;
                        Ok(status)
                    }
                    NotActivated::Failed(error) => Err(error),
                };
            }
            self.finish(workspace, attempt, self.inspect(workspace).await?)
                .await
        })
    }
}

#[cfg(test)]
mod tests;
