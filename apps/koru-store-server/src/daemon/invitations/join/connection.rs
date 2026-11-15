// SPDX-License-Identifier: MPL-2.0

use super::super::*;
use koru_network_edge::collaborator::{CollaboratorAddress, CollaboratorSession};
use koru_store_core::admission::{code::InvitationCode, workspace::WorkspaceResult};
use koru_store_core::adoption::Job;
use koru_store_core::profile_units::binding::BindingReference;
use protocol::{Message, Refusal};
use zeroize::Zeroizing;

pub(super) enum PreviewReply {
    Summary(protocol::Summary),
    Refused(Refusal),
}
pub(super) enum AdmissionReply {
    Admitted(protocol::admitted::Verified),
    Closed {
        result: WorkspaceResult,
        bytes: Vec<u8>,
    },
    /// A transport/eligibility label never closes an uncertain durable job.
    Refused(Refusal),
}
fn address(code: &InvitationCode) -> CollaboratorAddress {
    CollaboratorAddress {
        endpoint_id: koru_device::ReplicationEndpointId::from_bytes(*code.inviter().endpoint_id()),
        relay_url: code.inviter().relay_url().map(str::to_owned),
        direct_addresses: code.inviter().direct_addresses().to_vec(),
    }
}
pub(super) async fn open(state: &AppState, code: &InvitationCode) -> Result<CollaboratorSession> {
    let port = state.collaborator_port().ok_or_else(refused)?;
    let transport = port.open(address(code)).await.map_err(|_error| {
        #[cfg(test)]
        eprintln!("Join open failed: {_error:?}");
        refused()
    })?;
    if !transport.is_outbound()
        || transport.remote_endpoint().as_bytes() != code.inviter().endpoint_id()
    {
        transport.cancel();
        return Err(refused());
    }
    Ok(transport)
}
async fn receive(transport: &mut CollaboratorSession) -> Result<Message> {
    let bytes = Zeroizing::new(
        transport
            .recv_frame()
            .await
            .map_err(|_error| {
                #[cfg(test)]
                eprintln!("Join receive failed: {_error:?}");
                refused()
            })?
            .ok_or_else(|| {
                #[cfg(test)]
                eprintln!("Join receive failed: the provider ended its stream");
                refused()
            })?,
    );
    Message::decode(&bytes)
}
async fn send(transport: &CollaboratorSession, message: Message) -> Result<()> {
    transport
        .send_frame(&message.encode()?)
        .await
        .map_err(|_error| {
            #[cfg(test)]
            eprintln!("Join send failed: {_error:?}");
            refused()
        })
}
pub(super) async fn finish(transport: &mut CollaboratorSession) -> Result<()> {
    transport.finish();
    if transport
        .recv_frame()
        .await
        .map_err(|_error| {
            #[cfg(test)]
            eprintln!("Join finish: the provider did not end cleanly: {_error:?}");
            refused()
        })?
        .is_some()
    {
        return Err(refused());
    }
    Ok(())
}
pub(super) fn exact_code(job: &Job, code: &InvitationCode) -> Result<()> {
    if job.intent.consent.workspace != code.workspace()
        || job.intent.consent.instance != code.instance()
        || job.intent.provider_endpoint != *code.inviter().endpoint_id()
        || job.intent.secret_digest != code.secret().digest(code.workspace(), code.instance())
    {
        return Err(refused());
    }
    Ok(())
}
pub(super) async fn current_job(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    job: Job,
) -> Result<BindingReference> {
    tokio::task::spawn_blocking(move || {
        if state
            .store
            .lock()
            .map_err(|_| refused())?
            .adoption_job(job.intent.expected_profile, job.intent.id)?
            .as_ref()
            != Some(&job)
        {
            return Err(conflict());
        }
        let reference = local.member_reference(job.intent.expected_profile)?;
        check_actor_reference(&reference, &job.intent.actor).map_err(|_| refused())?;
        if reference.actor().endpoint != job.intent.endpoint {
            return Err(refused());
        }
        local.check_current(job.intent.consent.workspace, &job.intent.actor)?;
        Ok(reference)
    })
    .await
    .map_err(|_| refused())?
}

/// Explicit preview performs no durable write and sends no joining name.
/// Caller authenticates/pins its own local Profile before and after this wait.
pub(super) async fn preview(state: Arc<AppState>, code: &InvitationCode) -> Result<PreviewReply> {
    super::require_internal_foreign_governance()?;
    tokio::time::timeout(protocol::DEADLINE, async {
        let mut transport = open(&state, code).await?;
        let secret =
            koru_store_core::admission::code::InvitationSecret::from_bytes(*code.secret().expose())
                .map_err(|_| refused())?;
        send(
            &transport,
            Message::PreviewRequest {
                workspace: code.workspace(),
                instance: code.instance(),
                secret,
            },
        )
        .await?;
        let reply = match receive(&mut transport).await? {
            Message::PreviewSummary(summary) => {
                if summary.workspace != code.workspace() || summary.instance != code.instance() {
                    return Err(refused());
                }
                summary.consent()?;
                PreviewReply::Summary(summary)
            }
            Message::Refused(reason) => PreviewReply::Refused(reason),
            _ => return Err(refused()),
        };
        finish(&mut transport).await?;
        Ok(reply)
    })
    .await
    .map_err(|_| refused())?
}

/// The exact Request is already durable before entry. Resume deliberately does
/// not require another successful preview: a consumed one-off still retains
/// exact successful/closed replay rights. Only verified result bytes may resolve
/// AdmissionPending, never Refused(Expired/Cancelled) or connection failures.
pub(super) async fn admit(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    job: &Job,
    code: &InvitationCode,
) -> Result<AdmissionReply> {
    exact_code(job, code)?;
    super::require_internal_foreign_governance()?;
    tokio::time::timeout(protocol::DEADLINE, async {
        let reference = current_job(state.clone(), local.clone(), job.clone()).await?;
        #[cfg(test)]
        eprintln!("Join admission: local actor/job checked");
        let mut transport = open(&state, code).await?;
        let secret =
            koru_store_core::admission::code::InvitationSecret::from_bytes(*code.secret().expose())
                .map_err(|_| refused())?;
        send(
            &transport,
            Message::BeginClaim {
                request: job.intent.request.clone(),
                reference,
                secret,
            },
        )
        .await?;
        let nonce = match receive(&mut transport).await? {
            Message::Challenge { request, nonce } if request == job.intent.request_digest => nonce,
            Message::Refused(reason) => {
                finish(&mut transport).await?;
                return Ok(AdmissionReply::Refused(reason));
            }
            _ => return Err(refused()),
        };
        #[cfg(test)]
        eprintln!("Join admission: challenge checked");
        let signature = state
            .sign_claim_proof(
                &job.intent.request,
                &job.intent.actor,
                job.intent.provider_endpoint,
                nonce,
            )
            .await
            .map_err(|error| match error {
                koru_store_api::signer::SigningError::Store(error) => error,
                _ => refused(),
            })?;
        #[cfg(test)]
        eprintln!("Join admission: proof signed");
        // A delayed Agent response may not change Profile/binding/operation.
        current_job(state.clone(), local.clone(), job.clone()).await?;
        let signature: [u8; 64] = signature.try_into().map_err(|_| refused())?;
        send(
            &transport,
            Message::ClaimProof {
                request: job.intent.request_digest,
                signature,
            },
        )
        .await?;
        let header = receive(&mut transport).await?;
        #[cfg(test)]
        eprintln!("Join admission: result header received");
        let reply = match header {
            Message::AdmittedHeader {
                total,
                chunks,
                digest,
            } => {
                let mut buffer = protocol::ResultBuffer::new(total, chunks, digest)?;
                for _ in 0..chunks {
                    let Message::AdmittedChunk { index, bytes } = receive(&mut transport).await?
                    else {
                        return Err(refused());
                    };
                    buffer.push(index, &bytes)?;
                }
                finish(&mut transport).await?;
                #[cfg(test)]
                eprintln!("Join admission: admitted transfer finished");
                let check_state = state.clone();
                let expected_job = job.clone();
                tokio::task::spawn_blocking(move || {
                    let bytes = buffer.finish()?;
                    let authority = check_state.collaboration_authority().ok_or_else(refused)?;
                    let verified = protocol::admitted::decode(
                        &bytes,
                        protocol::admitted::Expected {
                            accepted: &expected_job.intent.consent,
                            request: &expected_job.intent.request,
                            actor: &expected_job.intent.actor,
                            claimant_endpoint: &expected_job.intent.endpoint,
                            provider_endpoint: &expected_job.intent.provider_endpoint,
                        },
                        authority.as_ref(),
                    )
                    .map_err(|error| {
                        #[cfg(test)]
                        eprintln!("Join admitted decoder: {:?}", error.code());
                        error
                    })?;
                    Ok::<_, Error>(AdmissionReply::Admitted(verified))
                })
                .await
                .map_err(|_| refused())??
            }
            header @ Message::ClosedResult { chunks, .. } => {
                let mut buffer = protocol::ClosedBuffer::new(&job.intent.request, header)?;
                for _ in 0..chunks {
                    buffer.push(receive(&mut transport).await?)?;
                }
                finish(&mut transport).await?;
                let request = job.intent.request.clone();
                tokio::task::spawn_blocking(move || {
                    let bytes = buffer.finish()?;
                    let result = protocol::verify_closed_bytes(&request, &bytes)?;
                    Ok::<_, Error>(AdmissionReply::Closed { result, bytes })
                })
                .await
                .map_err(|_| refused())??
            }
            Message::Refused(reason) => {
                finish(&mut transport).await?;
                AdmissionReply::Refused(reason)
            }
            _ => return Err(refused()),
        };
        current_job(state, local, job.clone()).await?;
        #[cfg(test)]
        eprintln!("Join admission: final actor/job checked");
        Ok(reply)
    })
    .await
    .map_err(|_| refused())?
}
