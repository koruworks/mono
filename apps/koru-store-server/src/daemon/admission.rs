// SPDX-License-Identifier: MPL-2.0

//! Internal journal orchestration. No invitation route or production adapter
//! uses this yet. Recorded means exact journal reference, never an end-user
//! success acknowledgement or proof of a resource-owned seat/result/outbox.
use super::{StoreWorkerClient, WorkerCommand, WorkerError, map_admission_error};
use koru_store_core::admission::*;
use koru_store_core::collaboration::Actor;
use koru_store_core::profile_units::binding::BindingReference;
use koru_store_core::{Code, Error, Result};
use std::{future::Future, pin::Pin};

pub enum Command {
    Initialize(Target),
    Change(Change),
    Read(Request),
    Reserve {
        request: Request,
        expected: Coordinator,
    },
    /// `observation` is the local committed-read observation of the owning
    /// resource, when it supplies one; never serializable caller proof.
    Finish {
        outcome: Outcome,
        expected: Coordinator,
        observation: Option<workspace::Observation>,
    },
    Recover {
        outcome: Outcome,
        expected: Coordinator,
        observation: Option<workspace::Observation>,
    },
    Pending {
        target: Target,
        after: Option<ClaimKey>,
        limit: u16,
    },
}

#[derive(Debug)]
pub enum Reply {
    Coordinator(Coordinator),
    Claim(Option<Claim>),
    Pending(Vec<Claim>),
}

pub(super) fn run(
    store: &mut crate::WorkerStore,
    command: Command,
    actor: &Actor,
    authority: &dyn Authority,
) -> Result<Reply> {
    Ok(match command {
        Command::Initialize(target) => {
            Reply::Coordinator(store.initialize_admission(target, actor, authority)?)
        }
        Command::Change(change) => {
            Reply::Coordinator(store.change_admission(&change, actor, authority)?)
        }
        Command::Read(request) => Reply::Claim(store.read_admission(&request, actor, authority)?),
        Command::Reserve { request, expected } => Reply::Claim(Some(
            store.reserve_admission(&request, actor, &expected, authority)?,
        )),
        Command::Finish {
            outcome,
            expected,
            observation,
        } => Reply::Claim(Some(store.finish_admission(
            &outcome,
            actor,
            &expected,
            observation.as_ref(),
            authority,
        )?)),
        Command::Recover {
            outcome,
            expected,
            observation,
        } => Reply::Claim(Some(store.recover_admission(
            &outcome,
            actor,
            &expected,
            observation.as_ref(),
            authority,
        )?)),
        Command::Pending {
            target,
            after,
            limit,
        } => Reply::Pending(store.pending_admissions(
            target,
            actor,
            after.as_ref(),
            limit,
            authority,
        )?),
    })
}

impl StoreWorkerClient {
    /// Uses the existing bounded queue. Cancellation drops reply interest,
    /// never an accepted operation or a durable logical claim.
    pub async fn admission(
        &self,
        command: Command,
        actor: Actor,
    ) -> std::result::Result<Result<Reply>, WorkerError> {
        let (reply, response) = tokio::sync::oneshot::channel();
        self.requests
            .try_send(WorkerCommand::Admission {
                command,
                actor,
                reply,
            })
            .map_err(map_admission_error)?;
        response.await.map_err(|_| WorkerError::Stopped)
    }

    /// Internal reference-level orchestration. The resource adapter must
    /// implement exact admit-or-replay with its final expiry/current-policy
    /// checks and atomic result/outbox. Unknown never terminalizes the claim.
    /// No Store mutex, worker turn, SQL transaction or authority permit spans
    /// this await. A changed coordinator or revoked caller refuses finalization.
    ///
    /// `claimant_reference` is the claimant's binding reference, carried
    /// beside the request (which names no device): `actor` is the claim it
    /// makes, and the resource pins it in the membership it creates. A
    /// transport that delivered the claim checks first that the endpoint it
    /// authenticated is the reference's
    /// (`koru_store_core::service::check_claimant_endpoint`).
    pub async fn resolve_admission(
        &self,
        request: Request,
        actor: Actor,
        claimant_reference: BindingReference,
        expected: Coordinator,
        owner: &dyn ResourceOwner,
    ) -> std::result::Result<Result<Resolution>, WorkerError> {
        resolve_via(self, request, actor, claimant_reference, expected, owner).await
    }
}

/// The same coordinator orchestration over a host-private authenticated turn
/// port. A session capability changes authority plumbing, never claim rules.
pub(super) trait JournalPort: Send + Sync {
    fn journal(
        &self,
        command: Command,
        actor: Actor,
    ) -> Pin<Box<dyn Future<Output = std::result::Result<Result<Reply>, WorkerError>> + Send + '_>>;
}
impl JournalPort for StoreWorkerClient {
    fn journal(
        &self,
        command: Command,
        actor: Actor,
    ) -> Pin<Box<dyn Future<Output = std::result::Result<Result<Reply>, WorkerError>> + Send + '_>>
    {
        Box::pin(self.admission(command, actor))
    }
}
pub(super) async fn resolve_via(
    port: &dyn JournalPort,
    request: Request,
    actor: Actor,
    claimant_reference: BindingReference,
    expected: Coordinator,
    owner: &dyn ResourceOwner,
) -> std::result::Result<Result<Resolution>, WorkerError> {
    // Resource-owned refusals that must reserve nothing at all.
    if let Err(error) = owner.before_reserve(&request, &actor).await {
        return Ok(Err(error));
    }
    let reserved = match port
        .journal(
            Command::Reserve {
                request: request.clone(),
                expected: expected.clone(),
            },
            actor.clone(),
        )
        .await?
    {
        Ok(Reply::Claim(Some(claim))) => claim,
        Ok(_) => return Ok(Err(Error::bare(Code::Internal))),
        Err(error) => return Ok(Err(error)),
    };
    if reserved.outcome.is_some() {
        return Ok(Ok(Resolution::Recorded(reserved)));
    }
    let outcome = match owner
        .admit_or_replay(&request, &actor, &claimant_reference, &expected)
        .await
    {
        Ok(ResourceReply::Unknown) => {
            // Recheck the caller after the await; another reconciliation
            // may also have recorded the terminal outcome in the meantime.
            return Ok(match port.journal(Command::Read(request), actor).await? {
                Ok(Reply::Claim(Some(claim))) if claim.outcome.is_some() => {
                    Ok(Resolution::Recorded(claim))
                }
                Ok(Reply::Claim(Some(claim))) => Ok(Resolution::Pending(claim)),
                Ok(_) => Err(Error::bare(Code::Internal)),
                Err(error) => Err(error),
            });
        }
        Ok(ResourceReply::Deferred(reason)) => {
            // Typed and non-terminal: the claim stays Pending.
            return Ok(match port.journal(Command::Read(request), actor).await? {
                Ok(Reply::Claim(Some(claim))) if claim.outcome.is_some() => {
                    Ok(Resolution::Recorded(claim))
                }
                Ok(Reply::Claim(Some(claim))) => Ok(Resolution::Deferred { claim, reason }),
                Ok(_) => Err(Error::bare(Code::Internal)),
                Err(error) => Err(error),
            });
        }
        Ok(ResourceReply::Outcome(outcome)) => outcome,
        Err(error) => return Ok(Err(error)),
    };
    if outcome.request != request {
        return Ok(Err(Error::bare(Code::Forbidden)));
    }
    // The resource's committed-read probe runs here: after its worker/SQL
    // turn ended and before the coordinator's finish turn begins.
    let observation = match owner.observe(&outcome).await {
        Ok(observation) => observation,
        Err(error) => return Ok(Err(error)),
    };
    Ok(
        match port
            .journal(
                Command::Finish {
                    outcome: outcome.clone(),
                    expected,
                    observation,
                },
                actor,
            )
            .await?
        {
            Ok(Reply::Claim(Some(claim))) => {
                // Both durable owners now agree; delivery is bookkeeping.
                owner.delivered(&outcome).await;
                Ok(Resolution::Recorded(claim))
            }
            Ok(_) => Err(Error::bare(Code::Internal)),
            Err(error) => Err(error),
        },
    )
}

#[derive(Debug)]
pub enum Resolution {
    Pending(Claim),
    /// Still Pending, for a typed resource-owned reason.
    Deferred {
        claim: Claim,
        reason: workspace::Deferral,
    },
    Recorded(Claim),
}
pub enum ResourceReply {
    Unknown,
    /// Nothing was written; the claim stays Pending for this typed reason.
    Deferred(workspace::Deferral),
    Outcome(Outcome),
}

/// Host-owned resource implementation, never a verifying key supplied in an
/// invitation request. Separate databases commit separately; this future must
/// return only a resource-authenticated durable outcome or Unknown.
/// For a NEW effect, authenticate and fence the exact retry Actor, coordinator,
/// invitation eligibility and resource policy at the final serialized resource
/// transaction. Actor is a claim, not proof; it is deliberately outside the
/// logical key and semantic digest. Historical exact-result lookup can survive
/// the original binding's revocation, but creates no new membership or access.
pub trait ResourceOwner: Send + Sync {
    /// `claimant_reference` is the binding reference behind `actor`, the
    /// claimant: a resource that pins memberships pins it.
    fn admit_or_replay<'a>(
        &'a self,
        request: &'a Request,
        actor: &'a Actor,
        claimant_reference: &'a BindingReference,
        coordinator: &'a Coordinator,
    ) -> Pin<Box<dyn Future<Output = Result<ResourceReply>> + Send + 'a>>;
    /// Refuse before any reservation when no commit could ever close the slot.
    fn before_reserve<'a>(
        &'a self,
        _request: &'a Request,
        _actor: &'a Actor,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
    /// A local committed-read observation of a durable outcome, taken outside
    /// every Store turn. Owners without one leave the host's own verification.
    fn observe<'a>(
        &'a self,
        _outcome: &'a Outcome,
    ) -> Pin<Box<dyn Future<Output = Result<Option<workspace::Observation>>> + Send + 'a>> {
        Box::pin(async { Ok(None) })
    }
    /// The coordinator durably recorded this outcome. Best effort.
    fn delivered<'a>(
        &'a self,
        _outcome: &'a Outcome,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
}

#[cfg(test)]
mod tests;
