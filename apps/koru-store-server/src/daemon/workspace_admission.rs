// SPDX-License-Identifier: MPL-2.0

//! The workspace-backed [`ResourceOwner`]: typed Store worker commands over
//! the real workspace transaction. Each command is one bounded worker turn;
//! signing, the committed-read probe and coordinator finalization all happen
//! between turns. Conversation targets are refused. No HTTP route, token codec
//! or production authority is installed here. The evidence fence, authority
//! clock and coordinator custodian come from host state; absence refuses.

use super::admission::{Command as JournalCommand, Reply as JournalReply};
use super::admission::{ResourceOwner, ResourceReply};
use super::{StoreWorkerClient, WorkerCommand, WorkerError, map_admission_error};
use koru_store_core::admission::workspace::{
    CommitReply, Observation, OutcomeProbe, ResourceFence,
};
use koru_store_core::admission::{Change, Coordinator, Digest, Outcome, Request, Status, Target};
use koru_store_core::collaboration::{Actor, FactBody, SignedFact};
use koru_store_core::profile_units::binding::BindingReference;
use koru_store_core::service::{AdmissionPreparation, Preflight};
use koru_store_core::{Code, Error, Result, Timestamp, WorkspaceId};
use std::{future::Future, pin::Pin, sync::Arc};

pub enum Command {
    Read(Request),
    Preflight(Request),
    /// `claimant_reference`: the claimant's binding reference, which the
    /// redeeming Grant pins.
    Prepare {
        request: Request,
        claimant_reference: BindingReference,
        signer: Actor,
    },
    /// Bound to the exact active coordinator record the claim was reserved
    /// against; the custodian is the host's own, never named by the caller.
    Commit {
        request: Request,
        claimant_reference: BindingReference,
        signed: Option<SignedFact>,
        coordinator: Coordinator,
    },
    Probe(WorkspaceId),
    Outbox {
        workspace: WorkspaceId,
        after: Option<Digest>,
        limit: u16,
    },
    Acknowledge(Outcome),
    Initialize(WorkspaceId),
    Change(Change),
}

pub enum Reply {
    Outcome(Option<Outcome>),
    Preflight(Preflight),
    Prepared(AdmissionPreparation),
    Committed(CommitReply),
    Probe(OutcomeProbe),
    Outbox(Vec<Outcome>),
    Fence(ResourceFence),
    Done,
}

#[cfg(test)]
thread_local! {
    /// Set while this thread executes a Store worker turn. The committed-read
    /// probe must never run there: it would read beside its own writer.
    pub(super) static IN_WORKER_TURN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn run(
    state: &koru_store_api::AppState,
    command: Command,
    actor: &Actor,
) -> Result<Reply> {
    let collaboration = state
        .collaboration_authority()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    let admission = state
        .admission_authority()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    let host = state
        .workspace_admission()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    let evidence = host.evidence.as_ref();
    let mut store = state
        .store
        .lock()
        .map_err(|_| Error::bare(Code::Internal))?;
    #[cfg(test)]
    IN_WORKER_TURN.set(true);
    #[cfg(test)]
    let _clear = Clear;
    let now = || evidence.now_ms().map(Timestamp::from_millis);
    Ok(match command {
        Command::Read(request) => Reply::Outcome(store.workspace_admission_read(
            &request,
            actor,
            admission.as_ref(),
            evidence,
        )?),
        Command::Preflight(request) => Reply::Preflight(store.workspace_admission_preflight(
            &request,
            actor,
            collaboration.as_ref(),
            admission.as_ref(),
        )?),
        Command::Prepare {
            request,
            claimant_reference,
            signer,
        } => Reply::Prepared(store.workspace_admission_prepare(
            &request,
            actor,
            &claimant_reference,
            &signer,
            collaboration.as_ref(),
            admission.as_ref(),
            evidence,
        )?),
        Command::Commit {
            request,
            claimant_reference,
            signed,
            coordinator,
        } => Reply::Committed(store.workspace_admission_commit(
            &request,
            actor,
            &claimant_reference,
            &coordinator,
            signed.as_ref(),
            now()?,
            collaboration.as_ref(),
            admission.as_ref(),
            &host,
        )?),
        Command::Probe(workspace) => Reply::Probe(store.prepare_admission_probe(workspace)?),
        Command::Outbox {
            workspace,
            after,
            limit,
        } => Reply::Outbox(store.workspace_admission_outbox(
            workspace,
            actor,
            after,
            limit,
            admission.as_ref(),
        )?),
        Command::Acknowledge(outcome) => {
            store.acknowledge_workspace_admission(&outcome, now()?)?;
            Reply::Done
        }
        Command::Initialize(workspace) => Reply::Fence(store.initialize_workspace_admission(
            workspace,
            actor,
            collaboration.as_ref(),
            admission.as_ref(),
        )?),
        Command::Change(change) => {
            Reply::Fence(store.change_workspace_admission(&change, actor, admission.as_ref())?)
        }
    })
}

#[cfg(test)]
struct Clear;
#[cfg(test)]
impl Drop for Clear {
    fn drop(&mut self) {
        IN_WORKER_TURN.set(false);
    }
}

impl StoreWorkerClient {
    /// One bounded worker turn. Cancellation drops reply interest, never an
    /// accepted operation or a durable result. The caller supplies no
    /// evidence, clock or custodian: the worker reads them from host state.
    pub async fn workspace_admission(
        &self,
        command: Command,
        actor: Actor,
    ) -> std::result::Result<Result<Reply>, WorkerError> {
        let (reply, response) = tokio::sync::oneshot::channel();
        self.requests
            .try_send(WorkerCommand::WorkspaceAdmission {
                command,
                actor,
                reply,
            })
            .map_err(map_admission_error)?;
        response.await.map_err(|_| WorkerError::Stopped)
    }
}

/// Existing Agent signing for the redeeming Grant: a currently authorized
/// device, never the claimant. Called outside every Store turn, SQL lock and
/// current-evidence fence. No new keypair is created for it.
pub trait AdmissionSigner: Send + Sync {
    fn actor(&self) -> Actor;
    fn sign<'a>(
        &'a self,
        body: FactBody,
    ) -> Pin<Box<dyn Future<Output = Result<SignedFact>> + Send + 'a>>;
}

/// Host composition of the workspace adapter.
pub struct WorkspaceOwner {
    client: StoreWorkerClient,
    signer: Arc<dyn AdmissionSigner>,
    claim: Option<super::invitations::claims::Client>,
    recovery: Option<super::invitations::claims::RecoveryClient>,
}

/// Stale governance cuts retry preparation this many times, then the claim
/// stays Pending: a moving cut is never success or a terminal refusal. A
/// genuine conflict is never retried.
const ATTEMPTS: usize = 3;

fn worker(error: WorkerError) -> Error {
    Error::new(Code::StorageFailed, error.to_string())
}

/// Run a prepared probe here, outside any Store worker turn, catalog
/// transaction or current-evidence guard; never `block_on` the worker.
fn run_probe(probe: OutcomeProbe, outcome: &Outcome) -> Result<Observation> {
    #[cfg(test)]
    assert!(
        !IN_WORKER_TURN.get(),
        "committed-read probe ran inside a Store worker turn"
    );
    probe.observe(outcome)
}

impl WorkspaceOwner {
    pub fn new(client: StoreWorkerClient, signer: Arc<dyn AdmissionSigner>) -> Self {
        Self {
            client,
            signer,
            claim: None,
            recovery: None,
        }
    }

    pub(in crate::daemon) fn for_claim(
        claim: super::invitations::claims::Client,
        signer: Arc<dyn AdmissionSigner>,
    ) -> Self {
        Self {
            client: claim.client.clone(),
            signer,
            claim: Some(claim),
            recovery: None,
        }
    }

    pub(in crate::daemon) fn for_recovery(
        recovery: super::invitations::claims::RecoveryClient,
        signer: Arc<dyn AdmissionSigner>,
    ) -> Self {
        Self {
            client: recovery.client.clone(),
            signer,
            claim: None,
            recovery: Some(recovery),
        }
    }

    async fn turn(&self, command: Command, actor: &Actor) -> Result<Reply> {
        if let Some(claim) = &self.claim {
            return claim.resource(command, actor.clone()).await;
        }
        if let Some(recovery) = &self.recovery {
            return recovery.resource(command, actor.clone()).await;
        }
        self.client
            .workspace_admission(command, actor.clone())
            .await
            .map_err(worker)?
    }

    async fn journal(&self, command: JournalCommand, actor: Actor) -> Result<JournalReply> {
        use super::admission::JournalPort;
        match &self.recovery {
            Some(recovery) => recovery.journal(command, actor).await.map_err(worker)?,
            None => self
                .client
                .admission(command, actor)
                .await
                .map_err(worker)?,
        }
    }

    /// Before any reservation: an exact claimant already active returns its
    /// generation, and nothing is reserved. Cannot eliminate the race after
    /// Reserve; the resource transaction closes that slot (Q24).
    pub async fn preflight(&self, request: &Request, actor: &Actor) -> Result<Preflight> {
        match self
            .turn(Command::Preflight(request.clone()), actor)
            .await?
        {
            Reply::Preflight(preflight) => Ok(preflight),
            _ => Err(Error::bare(Code::Internal)),
        }
    }

    pub async fn initialize(
        &self,
        workspace: WorkspaceId,
        administrator: &Actor,
    ) -> Result<ResourceFence> {
        match self
            .turn(Command::Initialize(workspace), administrator)
            .await?
        {
            Reply::Fence(fence) => Ok(fence),
            _ => Err(Error::bare(Code::Internal)),
        }
    }

    pub async fn change(&self, change: Change, administrator: &Actor) -> Result<ResourceFence> {
        match self.turn(Command::Change(change), administrator).await? {
            Reply::Fence(fence) => Ok(fence),
            _ => Err(Error::bare(Code::Internal)),
        }
    }

    async fn observation(&self, outcome: &Outcome) -> Result<Observation> {
        let Target::Workspace(workspace) = outcome.request.invitation.target else {
            return Err(Error::bare(Code::Forbidden));
        };
        // Preparation is a worker turn; the read itself runs after it ends.
        let probe = match self
            .turn(Command::Probe(workspace), &self.signer.actor())
            .await?
        {
            Reply::Probe(probe) => probe,
            _ => return Err(Error::bare(Code::Internal)),
        };
        run_probe(probe, outcome)
    }

    /// Administrator outbox recovery, rebuilt from durable rows: each pending
    /// result is observed, recorded through the coordinator's distinct
    /// recovery authority, then acknowledged. A revoked claimant cannot block
    /// it. Bounded pages; a row that cannot finish stays pending.
    pub async fn drain_outbox(
        &self,
        workspace: WorkspaceId,
        administrator: &Actor,
        expected: &Coordinator,
        limit: u16,
    ) -> Result<Drained> {
        let mut drained = Drained::default();
        let mut after = None;
        loop {
            let page = match self
                .turn(
                    Command::Outbox {
                        workspace,
                        after,
                        limit,
                    },
                    administrator,
                )
                .await?
            {
                Reply::Outbox(page) => page,
                _ => return Err(Error::bare(Code::Internal)),
            };
            let full = page.len() == usize::from(limit);
            for outcome in page {
                after = Some(outcome.result_id);
                let recovered = match self.observation(&outcome).await {
                    Ok(observation) => {
                        self.journal(
                            JournalCommand::Recover {
                                outcome: outcome.clone(),
                                expected: expected.clone(),
                                observation: Some(observation),
                            },
                            administrator.clone(),
                        )
                        .await
                    }
                    Err(error) => Err(error),
                };
                match recovered {
                    Ok(JournalReply::Claim(Some(claim)))
                        if claim.outcome.as_ref() == Some(&outcome) =>
                    {
                        self.turn(Command::Acknowledge(outcome), administrator)
                            .await?;
                        drained.delivered += 1;
                    }
                    _ => drained.retained += 1,
                }
            }
            if !full {
                return Ok(drained);
            }
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Drained {
    pub delivered: usize,
    pub retained: usize,
}

impl ResourceOwner for WorkspaceOwner {
    fn before_reserve<'a>(
        &'a self,
        request: &'a Request,
        actor: &'a Actor,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            if !matches!(request.invitation.target, Target::Workspace(_)) {
                return Err(Error::bare(Code::Forbidden));
            }
            // A designation this fence never activated can never be written
            // for, not even as an expiry closure: reserve nothing.
            if self.preflight(request, actor).await?.designation
                == koru_store_core::admission::workspace::DesignationStanding::Unknown
            {
                return Err(Error::new(
                    Code::Forbidden,
                    "the invitation names no authority this resource has activated",
                ));
            }
            Ok(())
        })
    }

    fn admit_or_replay<'a>(
        &'a self,
        request: &'a Request,
        actor: &'a Actor,
        claimant_reference: &'a BindingReference,
        coordinator: &'a Coordinator,
    ) -> Pin<Box<dyn Future<Output = Result<ResourceReply>> + Send + 'a>> {
        Box::pin(async move {
            if !matches!(request.invitation.target, Target::Workspace(_))
                || coordinator.target != request.invitation.target
                || coordinator.status != Status::Active
            {
                return Err(Error::bare(Code::Forbidden));
            }
            let mut last = koru_store_core::admission::workspace::Deferral::StaleCut;
            for _ in 0..ATTEMPTS {
                let prepared = match self
                    .turn(
                        Command::Prepare {
                            request: request.clone(),
                            claimant_reference: claimant_reference.clone(),
                            signer: self.signer.actor(),
                        },
                        actor,
                    )
                    .await?
                {
                    Reply::Prepared(prepared) => prepared,
                    _ => return Err(Error::bare(Code::Internal)),
                };
                let signed = match prepared {
                    AdmissionPreparation::Replay(outcome) => {
                        return Ok(ResourceReply::Outcome(outcome));
                    }
                    AdmissionPreparation::Deferred(reason) => {
                        return Ok(ResourceReply::Deferred(reason));
                    }
                    AdmissionPreparation::Close => None,
                    // Between turns: no Store, SQL or evidence guard is held.
                    AdmissionPreparation::Sign(body) => Some(self.signer.sign(body).await?),
                };
                match self
                    .turn(
                        Command::Commit {
                            request: request.clone(),
                            claimant_reference: claimant_reference.clone(),
                            signed,
                            coordinator: coordinator.clone(),
                        },
                        actor,
                    )
                    .await?
                {
                    Reply::Committed(CommitReply::Outcome(outcome)) => {
                        return Ok(ResourceReply::Outcome(outcome));
                    }
                    // Only a moved cut is worth preparing again.
                    Reply::Committed(CommitReply::Deferred(
                        reason @ koru_store_core::admission::workspace::Deferral::StaleCut,
                    )) => last = reason,
                    Reply::Committed(CommitReply::Deferred(reason)) => {
                        return Ok(ResourceReply::Deferred(reason));
                    }
                    _ => return Err(Error::bare(Code::Internal)),
                }
            }
            Ok(ResourceReply::Deferred(last))
        })
    }

    fn observe<'a>(
        &'a self,
        outcome: &'a Outcome,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Observation>>> + Send + 'a>> {
        Box::pin(async move { self.observation(outcome).await.map(Some) })
    }

    fn delivered<'a>(
        &'a self,
        outcome: &'a Outcome,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            // Best effort: a failure leaves the row for outbox recovery.
            if let Err(error) = self
                .turn(Command::Acknowledge(outcome.clone()), &self.signer.actor())
                .await
            {
                tracing::debug!(code = ?error.code(), "admission outbox stays pending");
            }
        })
    }
}

#[cfg(test)]
mod tests;
