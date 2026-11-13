// SPDX-License-Identifier: MPL-2.0

//! One finite exchange; preview never waits for a person's consent. Listener
//! ownership is separate so this handler can be reviewed before ingress opens.
use super::*;
use koru_network_edge::collaborator::CollaboratorSession;
use protocol::{Message, Refusal};
use rand_core::RngCore;
use zeroize::Zeroizing;

async fn receive(session: &mut CollaboratorSession) -> Result<Message> {
    let frame = Zeroizing::new(
        session
            .recv_frame()
            .await
            .map_err(|_| refused())?
            .ok_or_else(refused)?,
    );
    Message::decode(&frame)
}
async fn send(session: &CollaboratorSession, message: Message) -> Result<()> {
    session
        .send_frame(&message.encode()?)
        .await
        .map_err(|_| refused())
}
fn nonce() -> Result<[u8; 32]> {
    let mut bytes = [0; 32];
    rand_core::OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| Error::bare(Code::StorageFailed))?;
    if bytes == [0; 32] {
        return Err(Error::bare(Code::StorageFailed));
    }
    Ok(bytes)
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdmittedMetadata {
    pub outcome: koru_store_core::admission::Outcome,
    pub receipt: ActivationReceipt,
}
struct Package {
    bytes: Vec<u8>,
    publication: Arc<koru_store_core::service::GovernancePublication>,
}
struct Cancellation(Option<Arc<authority::ClaimSession>>);
impl Drop for Cancellation {
    fn drop(&mut self) {
        if let Some(session) = &self.0 {
            session.cancel();
        }
    }
}
fn package(
    state: &AppState,
    session: &authority::ClaimSession,
    observed: koru_store_core::admission::workspace::Observation,
) -> Result<Package> {
    let outcome = observed.outcome().clone();
    let Target::Workspace(workspace) = session.request.invitation.target else {
        return Err(refused());
    };
    if outcome.request != session.request
        || outcome.terminal != koru_store_core::admission::Terminal::Completed
    {
        return Err(refused());
    }
    let authority = state.collaboration_authority().ok_or_else(refused)?;
    let host = state.workspace_admission().ok_or_else(refused)?;
    let mut store = state.store.lock().map_err(|_| refused())?;
    let (receipt, governance, publication) = store.prepare_governance_publication(
        workspace,
        &session.actor,
        &host,
        authority.as_ref(),
    )?;
    let metadata =
        serde_json::to_vec(&AdmittedMetadata { outcome, receipt }).map_err(|_| refused())?;
    let length = 8usize
        .checked_add(metadata.len())
        .and_then(|length| length.checked_add(observed.result_bytes().len()))
        .and_then(|length| length.checked_add(governance.len()))
        .ok_or_else(refused)?;
    if metadata.len() > protocol::MAX_FRAME || length > protocol::MAX_RESULT {
        return Err(Error::bare(Code::PayloadTooLarge));
    }
    let mut bytes = Vec::with_capacity(length);
    bytes.extend_from_slice(&(metadata.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&metadata);
    bytes.extend_from_slice(&(observed.result_bytes().len() as u32).to_be_bytes());
    bytes.extend_from_slice(observed.result_bytes());
    bytes.extend_from_slice(&governance);
    Ok(Package {
        bytes,
        publication: Arc::new(publication),
    })
}

pub(in crate::daemon) async fn send_member(
    state: Arc<AppState>,
    session: Arc<authority::ClaimSession>,
    publication: Arc<koru_store_core::service::GovernancePublication>,
    transport: &CollaboratorSession,
    message: Message,
) -> Result<()> {
    let lifetime = session.lifetime();
    send_authorized(
        state,
        Some(session),
        publication,
        transport,
        message,
        lifetime,
    )
    .await
}

async fn send_authorized(
    state: Arc<AppState>,
    session: Option<Arc<authority::ClaimSession>>,
    publication: Arc<koru_store_core::service::GovernancePublication>,
    transport: &CollaboratorSession,
    message: Message,
    lifetime: Arc<authority::Lifetime>,
) -> Result<()> {
    // Backpressure belongs outside Store/session/local/SQL guards, and still
    // consumes the handler's single absolute25s budget.
    let frame = message.encode()?;
    let reserved = transport
        .reserve_frame(&frame)
        .await
        .map_err(|_| refused())?;
    tokio::task::spawn_blocking(move || {
        let host = state.workspace_admission().ok_or_else(refused)?;
        let authority = state.collaboration_authority().ok_or_else(refused)?;
        let mut store = state.store.lock().map_err(|_| refused())?;
        let mut reserved = Some(reserved);
        let mut publish = || {
            store.publish_governance_response(&publication, &host, authority.as_ref(), &mut || {
                lifetime.check()?;
                if let Some(session) = &session {
                    session.check()?;
                }
                reserved
                    .take()
                    .ok_or_else(refused)?
                    .publish()
                    .map_err(|_| refused())
            })
        };
        lifetime.with_current(&mut publish)
    })
    .await
    .map_err(|_| refused())?
}

/// Authentication errors are closed tokens; no secret, route or remote prose
/// enters logs. The absolute deadline is measured once, from listener accept.
pub(in crate::daemon) async fn handle(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    admission: Arc<crate::daemon::first_share::LocalAdmission>,
    client: crate::daemon::StoreWorkerClient,
    mut transport: CollaboratorSession,
    deadline: tokio::time::Instant,
    lifetime: Arc<authority::Lifetime>,
) -> Option<WorkspaceId> {
    struct Lifetime(Arc<authority::Lifetime>);
    impl Drop for Lifetime {
        fn drop(&mut self) {
            self.0.cancel();
        }
    }
    let _lifetime = Lifetime(lifetime.clone());
    let mut authenticated = Cancellation(None);
    let result = tokio::time::timeout_at(deadline, async {
        match receive(&mut transport).await? {
            Message::PreviewRequest {
                workspace,
                instance,
                secret,
            } => {
                let check_state = state.clone();
                let check_local = local.clone();
                let offer = tokio::task::spawn_blocking(move || {
                    offer(&check_state, &check_local, workspace, instance, &secret)
                })
                .await
                .map_err(|_| refused())?;
                match offer {
                    Ok(offer) if offer.cancelled => {
                        send(&transport, Message::Refused(Refusal::Cancelled)).await?
                    }
                    Ok(offer) if Timestamp::now().millis() >= offer.summary.expires_at_ms => {
                        send(&transport, Message::Refused(Refusal::Expired)).await?
                    }
                    Ok(offer) if !offer.eligible => {
                        send(&transport, Message::Refused(Refusal::Unavailable)).await?
                    }
                    Ok(offer) => {
                        send_authorized(
                            state.clone(),
                            None,
                            offer.publication.ok_or_else(refused)?,
                            &transport,
                            Message::PreviewSummary(offer.summary),
                            lifetime.clone(),
                        )
                        .await?
                    }
                    Err(error) if error.code() == Code::BundleFormatUnsupported => {
                        send(&transport, Message::Refused(Refusal::Unsupported)).await?
                    }
                    Err(_) => send(&transport, Message::Refused(Refusal::Invalid)).await?,
                }
            }
            Message::BeginClaim {
                request,
                reference,
                secret,
            } => {
                let Target::Workspace(workspace) = request.invitation.target else {
                    return Err(refused());
                };
                let check_state = state.clone();
                let check_local = local.clone();
                let instance = request.invitation.instance;
                let check_secret = koru_store_core::admission::code::InvitationSecret::from_bytes(
                    *secret.expose(),
                )
                .map_err(|_| refused())?;
                let initial = tokio::task::spawn_blocking(move || {
                    offer(
                        &check_state,
                        &check_local,
                        workspace,
                        instance,
                        &check_secret,
                    )
                })
                .await
                .map_err(|_| refused())??;
                if !koru_store_core::admission::workspace::request_matches(
                    &request,
                    workspace,
                    initial.issued.fact,
                    &initial.issued.policy,
                )? {
                    return Err(refused());
                }
                let actor = Actor {
                    profile: reference.profile(),
                    device: reference.actor().device,
                    binding: reference.id()?,
                };
                check_actor_reference(&reference, &actor).map_err(|_| refused())?;
                koru_store_core::service::check_claimant_endpoint(
                    &reference,
                    transport.remote_endpoint().as_bytes(),
                )?;
                if actor.profile != request.claimant {
                    return Err(refused());
                }
                let nonce = nonce()?;
                send(
                    &transport,
                    Message::Challenge {
                        request: request.digest(),
                        nonce,
                    },
                )
                .await?;
                // Exactly one proof frame consumes this challenge, including a
                // failed attempt. Disconnect/timeout destroys it; no retry loop.
                let Message::ClaimProof {
                    request: digest,
                    signature,
                } = receive(&mut transport).await?
                else {
                    return Err(refused());
                };
                if digest != request.digest() {
                    return Err(refused());
                }
                let check_state = state.clone();
                let check_local = local.clone();
                let remote = *transport.remote_endpoint().as_bytes();
                let claim_lifetime = lifetime.clone();
                let (session, custodian, coordinator) = tokio::task::spawn_blocking(move || {
                    claims::authenticate(
                        &check_state,
                        &check_local,
                        request,
                        reference,
                        &secret,
                        remote,
                        nonce,
                        &signature,
                        claim_lifetime,
                    )
                })
                .await
                .map_err(|_| refused())??;
                authenticated.0 = Some(session.clone());
                let resolution = claims::resolve(
                    &state,
                    admission.clone(),
                    client.clone(),
                    session.clone(),
                    custodian,
                    coordinator,
                )
                .await?;
                if let crate::daemon::admission::Resolution::Recorded(claim) = resolution {
                    let outcome = claim.outcome.ok_or_else(refused)?;
                    if outcome.terminal == koru_store_core::admission::Terminal::Closed {
                        send(&transport, Message::ClosedResult(outcome)).await?;
                    } else {
                        transport.admit().await.map_err(|_| refused())?;
                        let scoped = claims::Client {
                            client: client.clone(),
                            session: session.clone(),
                            admission: admission.clone(),
                        };
                        let probe = match scoped
                            .resource(
                                crate::daemon::workspace_admission::Command::Probe(workspace),
                                session.actor.clone(),
                            )
                            .await?
                        {
                            crate::daemon::workspace_admission::Reply::Probe(probe) => probe,
                            _ => return Err(refused()),
                        };
                        let check_state = state.clone();
                        let check_session = session.clone();
                        let package = tokio::task::spawn_blocking(move || {
                            let observed = probe.observe(&outcome)?;
                            package(&check_state, &check_session, observed)
                        })
                        .await
                        .map_err(|_| refused())??;
                        send_member(
                            state.clone(),
                            session.clone(),
                            package.publication.clone(),
                            &transport,
                            Message::AdmittedHeader {
                                total: package.bytes.len() as u32,
                                chunks: package.bytes.len().div_ceil(protocol::CHUNK_BYTES) as u32,
                                digest: *blake3::hash(&package.bytes).as_bytes(),
                            },
                        )
                        .await?;
                        for (index, bytes) in
                            package.bytes.chunks(protocol::CHUNK_BYTES).enumerate()
                        {
                            send_member(
                                state.clone(),
                                session.clone(),
                                package.publication.clone(),
                                &transport,
                                Message::AdmittedChunk {
                                    index: index as u32,
                                    bytes: bytes.to_vec(),
                                },
                            )
                            .await?;
                        }
                    }
                } else {
                    send(&transport, Message::Refused(Refusal::Pending)).await?;
                }
            }
            _ => return Err(refused()),
        }
        transport.finish();
        if transport
            .recv_frame()
            .await
            .map_err(|_| refused())?
            .is_some()
        {
            return Err(refused());
        }
        Ok::<(), Error>(())
    })
    .await;
    lifetime.cancel();
    let workspace =
        authenticated
            .0
            .as_ref()
            .and_then(|session| match session.request.invitation.target {
                Target::Workspace(workspace) => Some(workspace),
                _ => None,
            });
    if let Some(session) = authenticated.0.take() {
        session.cancel();
        let _ = tokio::task::spawn_blocking(move || session.revoke()).await;
    } else {
        let drained = lifetime.clone();
        let _ = tokio::task::spawn_blocking(move || drained.drain()).await;
    }
    match result {
        Ok(Ok(())) => transport.finish(),
        _ => transport.cancel(),
    }
    workspace
}
