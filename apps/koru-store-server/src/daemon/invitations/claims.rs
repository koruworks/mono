// SPDX-License-Identifier: MPL-2.0

use super::{
    authority::{ClaimSession, Permit},
    *,
};
use crate::daemon::{
    StoreWorkerClient, WorkerCommand, WorkerError, admission as journal, map_admission_error,
    workspace_admission as resource,
};
use std::{future::Future, pin::Pin};

pub(in crate::daemon) fn authenticate(
    state: &Arc<AppState>,
    local: &Arc<LocalAuthority>,
    request: koru_store_core::admission::Request,
    reference: koru_store_core::profile_units::binding::BindingReference,
    secret: &koru_store_core::admission::code::InvitationSecret,
    remote: [u8; 32],
    nonce: [u8; 32],
    signature: &[u8],
    lifetime: Arc<super::authority::Lifetime>,
) -> Result<(
    Arc<ClaimSession>,
    Actor,
    koru_store_core::admission::Coordinator,
)> {
    let Target::Workspace(workspace) = request.invitation.target else {
        return Err(refused());
    };
    let offer = offer(state, local, workspace, request.invitation.instance, secret)?;
    if !koru_store_core::admission::workspace::request_matches(
        &request,
        workspace,
        offer.issued.fact,
        &offer.issued.policy,
    )? {
        return Err(refused());
    }
    let session = ClaimSession::authenticated(
        request.clone(),
        reference.clone(),
        remote,
        offer.endpoint,
        nonce,
        signature,
        lifetime,
    )?;
    Ok((session, offer.custodian, offer.coordinator))
}

pub(in crate::daemon) async fn resolve(
    state: &Arc<AppState>,
    admission: Arc<crate::daemon::first_share::LocalAdmission>,
    client: StoreWorkerClient,
    session: Arc<ClaimSession>,
    custodian: Actor,
    coordinator: koru_store_core::admission::Coordinator,
) -> Result<journal::Resolution> {
    let scoped = Client {
        client,
        session: session.clone(),
        admission,
    };
    let owner = owner(state, scoped.clone(), custodian);
    journal::resolve_via(
        &scoped,
        session.request.clone(),
        session.actor.clone(),
        session.reference.clone(),
        coordinator,
        &owner,
    )
    .await
    .map_err(|_| Error::bare(Code::StorageFailed))?
}

#[cfg(test)]
pub(in crate::daemon) async fn accept(
    state: &Arc<AppState>,
    local: &Arc<LocalAuthority>,
    admission: Arc<crate::daemon::first_share::LocalAdmission>,
    client: StoreWorkerClient,
    request: koru_store_core::admission::Request,
    reference: koru_store_core::profile_units::binding::BindingReference,
    secret: &koru_store_core::admission::code::InvitationSecret,
    remote: [u8; 32],
    nonce: [u8; 32],
    signature: &[u8],
) -> Result<(journal::Resolution, Arc<ClaimSession>)> {
    let (session, custodian, coordinator) = authenticate(
        state,
        local,
        request,
        reference,
        secret,
        remote,
        nonce,
        signature,
        super::authority::Lifetime::new(),
    )?;
    let principal = |endpoint| koru_network_edge::NetworkPrincipal::Collaborator {
        collaborator: koru_network_edge::CollaboratorPrincipal {
            endpoint_id: koru_device::ReplicationEndpointId::from_bytes(endpoint),
        },
    };
    session.retain_fixture_transport(koru_network_edge::TransportSession::pair(
        principal(remote),
        principal(local.member_reference(custodian.profile)?.actor().endpoint),
        koru_network_edge::collaborator::collaborator_protocol(),
        2,
    ))?;
    let resolution = resolve(
        state,
        admission,
        client,
        session.clone(),
        custodian,
        coordinator,
    )
    .await?;
    Ok((resolution, session))
}

pub(in crate::daemon) enum Command {
    Journal(journal::Command),
    Resource(resource::Command),
}
pub(in crate::daemon) enum Reply {
    Journal(journal::Reply),
    Resource(resource::Reply),
}

#[derive(Clone)]
pub(in crate::daemon) struct Client {
    pub client: StoreWorkerClient,
    pub session: Arc<ClaimSession>,
    pub admission: Arc<crate::daemon::first_share::LocalAdmission>,
}

#[derive(Clone)]
pub(in crate::daemon) struct RecoveryClient {
    pub client: StoreWorkerClient,
    pub admission: Arc<crate::daemon::first_share::LocalAdmission>,
    pub workspace: WorkspaceId,
    pub administrator: Actor,
    stop: Option<tokio::sync::watch::Receiver<bool>>,
}
impl RecoveryClient {
    async fn turn(
        &self,
        command: Command,
        actor: Actor,
    ) -> std::result::Result<Result<Reply>, WorkerError> {
        if actor != self.administrator || self.stop.as_ref().is_some_and(|stop| *stop.borrow()) {
            return Ok(Err(refused()));
        }
        let (reply, response) = tokio::sync::oneshot::channel();
        self.client
            .requests
            .try_send(WorkerCommand::InvitationRecovery {
                command,
                administrator: actor,
                workspace: self.workspace,
                admission: self.admission.clone(),
                reply,
            })
            .map_err(map_admission_error)?;
        if let Some(mut stop) = self.stop.clone() {
            tokio::select! {
                result = response => result.map_err(|_| WorkerError::Stopped),
                _ = stop.changed() => Err(WorkerError::Stopped),
            }
        } else {
            response.await.map_err(|_| WorkerError::Stopped)
        }
    }
    pub(in crate::daemon) async fn resource(
        &self,
        command: resource::Command,
        actor: Actor,
    ) -> Result<resource::Reply> {
        match self
            .turn(Command::Resource(command), actor)
            .await
            .map_err(|_| Error::bare(Code::StorageFailed))??
        {
            Reply::Resource(reply) => Ok(reply),
            _ => Err(Error::bare(Code::Internal)),
        }
    }
}
impl journal::JournalPort for RecoveryClient {
    fn journal(
        &self,
        command: journal::Command,
        actor: Actor,
    ) -> Pin<
        Box<
            dyn Future<Output = std::result::Result<Result<journal::Reply>, WorkerError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            match self.turn(Command::Journal(command), actor).await? {
                Ok(Reply::Journal(reply)) => Ok(Ok(reply)),
                Ok(_) => Ok(Err(Error::bare(Code::Internal))),
                Err(error) => Ok(Err(error)),
            }
        })
    }
}

pub(in crate::daemon) fn run_recovery(
    state: &AppState,
    local: &LocalAuthority,
    admission: &crate::daemon::first_share::LocalAdmission,
    workspace: WorkspaceId,
    administrator: Actor,
    command: Command,
) -> Result<Reply> {
    let context = context(state, local, workspace, None, true)?;
    if context.actor != administrator
        || context.projection.owner() != administrator.profile
        || context.designation.is_none()
    {
        return Err(refused());
    }
    let target = Target::Workspace(workspace);
    // Administrative recovery can only inspect/observe/finalize existing
    // results. It cannot reserve a claim, sign a Grant, or activate a fence.
    let allowed = match &command {
        Command::Journal(journal::Command::Recover {
            outcome, expected, ..
        }) => outcome.request.invitation.target == target && expected.target == target,
        Command::Resource(resource::Command::Probe(id)) => *id == workspace,
        Command::Resource(resource::Command::Outbox { workspace: id, .. }) => *id == workspace,
        Command::Resource(resource::Command::Acknowledge(outcome)) => {
            outcome.request.invitation.target == target
        }
        _ => false,
    };
    if !allowed {
        return Err(refused());
    }
    admission.with_owner(workspace, administrator.clone(), || match command {
        Command::Journal(command) => {
            let mut store = state.store.lock().map_err(|_| refused())?;
            Ok(Reply::Journal(journal::run(
                &mut store,
                command,
                &administrator,
                admission,
            )?))
        }
        Command::Resource(command) => Ok(Reply::Resource(resource::run(
            state,
            command,
            &administrator,
        )?)),
    })
}

struct RecoverySigner(Actor);
impl resource::AdmissionSigner for RecoverySigner {
    fn actor(&self) -> Actor {
        self.0.clone()
    }
    fn sign<'a>(
        &'a self,
        _: FactBody,
    ) -> Pin<Box<dyn Future<Output = Result<SignedFact>> + Send + 'a>> {
        Box::pin(async { Err(refused()) })
    }
}
#[cfg(test)]
pub(in crate::daemon) async fn recover_workspace(
    state: &Arc<AppState>,
    local: &Arc<LocalAuthority>,
    admission: Arc<crate::daemon::first_share::LocalAdmission>,
    client: StoreWorkerClient,
    workspace: WorkspaceId,
) -> Result<resource::Drained> {
    recover_workspace_owned(state, local, admission, client, workspace, None).await
}
pub(super) async fn recover_workspace_owned(
    state: &Arc<AppState>,
    local: &Arc<LocalAuthority>,
    admission: Arc<crate::daemon::first_share::LocalAdmission>,
    client: StoreWorkerClient,
    workspace: WorkspaceId,
    stop: Option<tokio::sync::watch::Receiver<bool>>,
) -> Result<resource::Drained> {
    let check_state = state.clone();
    let check_local = local.clone();
    let (actor, coordinator) = tokio::task::spawn_blocking(move || {
        let context = context(&check_state, &check_local, workspace, None, true)?;
        if context.projection.owner() != context.actor.profile || context.designation.is_none() {
            return Err(refused());
        }
        let coordinator = check_state
            .store
            .lock()
            .map_err(|_| refused())?
            .admission_coordinator(Target::Workspace(workspace))?
            .ok_or_else(refused)?;
        Ok((context.actor, coordinator))
    })
    .await
    .map_err(|_| refused())??;
    if stop.as_ref().is_some_and(|stop| *stop.borrow()) {
        return Err(refused());
    }
    let recovery = RecoveryClient {
        client,
        admission,
        workspace,
        administrator: actor.clone(),
        stop,
    };
    let owner =
        resource::WorkspaceOwner::for_recovery(recovery, Arc::new(RecoverySigner(actor.clone())));
    owner
        .drain_outbox(workspace, &actor, &coordinator, 32)
        .await
}
impl Client {
    async fn turn(
        &self,
        command: Command,
        actor: Actor,
    ) -> std::result::Result<Result<Reply>, WorkerError> {
        let (reply, response) = tokio::sync::oneshot::channel();
        self.client
            .requests
            .try_send(WorkerCommand::InvitationClaim {
                command,
                actor,
                session: self.session.clone(),
                admission: self.admission.clone(),
                reply,
            })
            .map_err(map_admission_error)?;
        response.await.map_err(|_| WorkerError::Stopped)
    }
    pub(in crate::daemon) async fn resource(
        &self,
        command: resource::Command,
        actor: Actor,
    ) -> Result<resource::Reply> {
        match self
            .turn(Command::Resource(command), actor)
            .await
            .map_err(|_| Error::bare(Code::StorageFailed))??
        {
            Reply::Resource(reply) => Ok(reply),
            _ => Err(Error::bare(Code::Internal)),
        }
    }
}
impl journal::JournalPort for Client {
    fn journal(
        &self,
        command: journal::Command,
        actor: Actor,
    ) -> Pin<
        Box<
            dyn Future<Output = std::result::Result<Result<journal::Reply>, WorkerError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            match self.turn(Command::Journal(command), actor).await? {
                Ok(Reply::Journal(reply)) => Ok(Ok(reply)),
                Ok(_) => Ok(Err(Error::bare(Code::Internal))),
                Err(error) => Ok(Err(error)),
            }
        })
    }
}

pub(in crate::daemon) fn run(
    state: &AppState,
    local: &LocalAuthority,
    admission: &crate::daemon::first_share::LocalAdmission,
    session: Arc<ClaimSession>,
    command: Command,
    actor: Actor,
) -> Result<Reply> {
    session.check()?;
    let Target::Workspace(workspace) = session.request.invitation.target else {
        return Err(refused());
    };
    let context = context(state, local, workspace, None, true)?;
    if context.projection.owner() != context.actor.profile
        || actor != session.actor && actor != context.actor
    {
        return Err(refused());
    }
    let state_invitation = context
        .projection
        .invitations
        .get(&session.request.invitation.instance)
        .ok_or_else(refused)?;
    let issued = state_invitation
        .issued
        .iter()
        .find(|issued| {
            koru_store_core::admission::workspace::request_matches(
                &session.request,
                workspace,
                issued.fact,
                &issued.policy,
            )
            .unwrap_or(false)
        })
        .ok_or_else(refused)?;
    let permit = Arc::new(Permit {
        session: session.clone(),
        custodian: context.actor,
        issuer: issued.issuer.clone(),
    });
    admission.with_claim(permit, || match command {
        Command::Journal(command) => {
            let mut store = state.store.lock().map_err(|_| refused())?;
            Ok(Reply::Journal(journal::run(
                &mut store, command, &actor, admission,
            )?))
        }
        Command::Resource(command) => Ok(Reply::Resource(resource::run(state, command, &actor)?)),
    })
}

/// The raw signature exists only inside WorkspaceOwner's prepare/commit
/// operation. No factory exposes this signer, no response carries its pending
/// SignedFact, and a failed resource transaction drops it.
struct AgentSigner {
    state: Weak<AppState>,
    actor: Actor,
    reference: koru_store_core::profile_units::binding::BindingReference,
}
impl resource::AdmissionSigner for AgentSigner {
    fn actor(&self) -> Actor {
        self.actor.clone()
    }
    fn sign<'a>(
        &'a self,
        body: FactBody,
    ) -> Pin<Box<dyn Future<Output = Result<SignedFact>> + Send + 'a>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or_else(refused)?;
            let authority = state.collaboration_authority().ok_or_else(refused)?;
            if body.actor != self.actor || !matches!(body.action, Action::Grant { .. }) {
                return Err(refused());
            }
            state
                .store
                .lock()
                .map_err(|_| refused())?
                .check_governance_candidate(&body, Some(&self.reference), authority.as_ref())?;
            let bytes = SignedFact::signing_bytes(&body)?;
            let signature = state
                .record_signer()
                .ok_or_else(refused)?
                .sign(
                    koru_store_api::signer::SigningPurpose::Fact,
                    self.actor.clone(),
                    bytes.clone(),
                )
                .await
                .map_err(|_| Error::bare(Code::StorageFailed))?
                .to_vec();
            authority.verify_history(body.workspace, &self.actor, &bytes, &signature)?;
            Ok(SignedFact { body, signature })
        })
    }
}
pub(super) fn owner(
    state: &Arc<AppState>,
    client: Client,
    actor: Actor,
) -> resource::WorkspaceOwner {
    let signer = Arc::new(AgentSigner {
        state: Arc::downgrade(state),
        actor,
        reference: client.session.reference.clone(),
    });
    resource::WorkspaceOwner::for_claim(client, signer)
}
