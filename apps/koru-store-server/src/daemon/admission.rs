// SPDX-License-Identifier: MPL-2.0

//! Internal journal orchestration. No invitation route or production adapter
//! uses this yet. Recorded means exact journal reference, never an end-user
//! success acknowledgement or proof of a resource-owned seat/result/outbox.
use super::{StoreWorkerClient, WorkerCommand, WorkerError, map_admission_error};
use koru_store_core::admission::*;
use koru_store_core::collaboration::Actor;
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
    Finish {
        outcome: Outcome,
        expected: Coordinator,
    },
    Recover {
        outcome: Outcome,
        expected: Coordinator,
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
        Command::Finish { outcome, expected } => Reply::Claim(Some(
            store.finish_admission(&outcome, actor, &expected, authority)?,
        )),
        Command::Recover { outcome, expected } => Reply::Claim(Some(
            store.recover_admission(&outcome, actor, &expected, authority)?,
        )),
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
    pub async fn resolve_admission(
        &self,
        request: Request,
        actor: Actor,
        expected: Coordinator,
        owner: &dyn ResourceOwner,
    ) -> std::result::Result<Result<Resolution>, WorkerError> {
        let reserved = match self
            .admission(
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
        let outcome = match owner.admit_or_replay(&request, &actor, &expected).await {
            Ok(ResourceReply::Unknown) => {
                // Recheck the caller after the await; another reconciliation
                // may also have recorded the terminal outcome in the meantime.
                return Ok(match self.admission(Command::Read(request), actor).await? {
                    Ok(Reply::Claim(Some(claim))) if claim.outcome.is_some() => {
                        Ok(Resolution::Recorded(claim))
                    }
                    Ok(Reply::Claim(Some(claim))) => Ok(Resolution::Pending(claim)),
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
        Ok(
            match self
                .admission(Command::Finish { outcome, expected }, actor)
                .await?
            {
                Ok(Reply::Claim(Some(claim))) => Ok(Resolution::Recorded(claim)),
                Ok(_) => Err(Error::bare(Code::Internal)),
                Err(error) => Err(error),
            },
        )
    }
}

#[derive(Debug)]
pub enum Resolution {
    Pending(Claim),
    Recorded(Claim),
}
pub enum ResourceReply {
    Unknown,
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
    fn admit_or_replay<'a>(
        &'a self,
        request: &'a Request,
        actor: &'a Actor,
        coordinator: &'a Coordinator,
    ) -> Pin<Box<dyn Future<Output = Result<ResourceReply>> + Send + 'a>>;
}

#[cfg(test)]
mod tests;
