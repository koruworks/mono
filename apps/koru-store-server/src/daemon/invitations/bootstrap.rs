// SPDX-License-Identifier: MPL-2.0

//! Authenticated finite bootstrap provider on the existing collaborator stream.
//! No second listener, current-local authority stand-in or persisted secret.
use super::*;
use koru_device::collaboration::member_read_proof::{Context as ProofContext, Scope};
use koru_network_edge::collaborator::CollaboratorSession;
use koru_store_core::bootstrap::{Identity, ReadResource, ResourceHeader};
use protocol::bootstrap::{Direction, Frame};
use rand_core::RngCore;
use std::sync::Mutex;

const IDLE: std::time::Duration = std::time::Duration::from_secs(25);
async fn receive(transport: &mut CollaboratorSession) -> Result<Frame> {
    let bytes = tokio::time::timeout(IDLE, transport.recv_frame())
        .await
        .map_err(|_| refused())?
        .map_err(|_| refused())?
        .ok_or_else(refused)?;
    Frame::decode_for(&bytes, Direction::ToProvider)
}
async fn send(
    state: Arc<AppState>,
    token: Arc<koru_store_core::service::GovernancePublication>,
    transport: &CollaboratorSession,
    frame: Frame,
    resources: Vec<ReadResource>,
    lifetime: Arc<authority::Lifetime>,
) -> Result<()> {
    let bytes = frame.encode()?;
    let reserved = tokio::time::timeout(IDLE, transport.reserve_frame(&bytes))
        .await
        .map_err(|_| refused())?
        .map_err(|_| refused())?;
    let control = transport.control();
    tokio::task::spawn_blocking(move || {
        let host = state.workspace_admission().ok_or_else(refused)?;
        let authority = state.collaboration_authority().ok_or_else(refused)?;
        let mut store = state.store.lock().map_err(|_| refused())?;
        let mut reserved = Some(reserved);
        lifetime.with_current(&mut || {
            store.publish_bootstrap_response(
                &token,
                &host,
                authority.as_ref(),
                &resources,
                &mut || {
                    lifetime.check()?;
                    control.check_current().map_err(|_| refused())?;
                    reserved
                        .take()
                        .ok_or_else(refused)?
                        .publish()
                        .map_err(|_| refused())
                },
            )
        })
    })
    .await
    .map_err(|_| refused())?
}
fn nonce() -> Result<[u8; 32]> {
    let mut bytes = [0; 32];
    rand_core::OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| refused())?;
    if bytes == [0; 32] {
        return Err(refused());
    }
    Ok(bytes)
}

pub(super) async fn handle(
    state: Arc<AppState>,
    mut transport: CollaboratorSession,
    first: Frame,
    auth_deadline: tokio::time::Instant,
    lifetime: Arc<authority::Lifetime>,
) -> Result<()> {
    join::require_internal_foreign_governance()?;
    let Frame::Begin {
        workspace,
        genesis,
        generation,
        reference,
    } = first
    else {
        return Err(refused());
    };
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
    let (source, receipt, token) = tokio::time::timeout_at(auth_deadline, async {
        // Challenge carries only the requester's already supplied context and
        // the endpoint it dialed. Membership is loaded only after proof.
        let endpoint = state
            .collaborator_port()
            .ok_or_else(refused)?
            .local_address()
            .await
            .map_err(|_| refused())?
            .endpoint_id;
        let context = ProofContext {
            workspace,
            genesis,
            actor: actor.clone(),
            generation,
            claimant_endpoint: *transport.remote_endpoint().as_bytes(),
            provider_endpoint: *endpoint.as_bytes(),
            scope: Scope::Bootstrap,
            nonce: nonce()?,
        };
        transport
            .send_frame(&Frame::Challenge(context.clone()).encode()?)
            .await
            .map_err(|_| refused())?;
        let Frame::Proof(signature) = receive(&mut transport).await? else {
            return Err(refused());
        };
        context.verify(
            &koru_device::DevicePublicKey::from_bytes(reference.actor().public_key),
            &signature,
        )?;
        let check_state = state.clone();
        let check_actor = actor.clone();
        let held = lifetime.clone();
        let control = transport.control();
        tokio::task::spawn_blocking(move || {
            let host = check_state.workspace_admission().ok_or_else(refused)?;
            let authority = check_state.collaboration_authority().ok_or_else(refused)?;
            let mut store = check_state.store.lock().map_err(|_| refused())?;
            let mut output = None;
            held.with_current(&mut || {
                held.check()?;
                control.check_current().map_err(|_| refused())?;
                let prepared = store.prepare_bootstrap_source(
                    workspace,
                    &check_actor,
                    generation,
                    &host,
                    authority.as_ref(),
                )?;
                if prepared.1.genesis_id != genesis {
                    return Err(refused());
                }
                output = Some(prepared);
                Ok(())
            })?;
            output.ok_or_else(refused)
        })
        .await
        .map_err(|_| refused())?
    })
    .await
    .map_err(|_| refused())??;
    transport.admit().await.map_err(|_| refused())?;
    let authority = state.collaboration_authority().ok_or_else(refused)?;
    let capture_receipt = receipt.clone();
    let held = lifetime.clone();
    let (source, cut) = tokio::task::spawn_blocking(move || {
        let mut result = None;
        held.with_current(&mut || {
            let cut = koru_store_core::ports::WorkspaceRepo::capture_bootstrap_cut(
                &source,
                &capture_receipt,
                authority.as_ref(),
                &crate::daemon::shared_blobs::KoruReferences,
            )?;
            result = Some(cut);
            Ok(())
        })?;
        Ok::<_, Error>((source, result.ok_or_else(refused)?))
    })
    .await
    .map_err(|_| refused())??;
    let source = Arc::new(Mutex::new(source));
    let cut = Arc::new(cut);
    let token = Arc::new(token);
    let total = u64::try_from(cut.index.index().entries.len()).map_err(|_| refused())?;
    for (page, entries) in cut.index.index().entries.chunks(16).enumerate() {
        let offset = page.checked_mul(16).ok_or_else(refused)?;
        send(
            state.clone(),
            token.clone(),
            &transport,
            Frame::IndexPage {
                cut: cut.index.digest(),
                manifest: cut.index.index().manifest,
                governance: cut.index.index().governance,
                offset: offset as u64,
                total,
                entries: entries.to_vec(),
            },
            cut.reads(offset, entries.len())?,
            lifetime.clone(),
        )
        .await?;
    }
    for ordinal in 0..cut.index.index().entries.len() {
        let read_source = source.clone();
        let read_cut = cut.clone();
        let read_receipt = receipt.clone();
        let held = lifetime.clone();
        let (header, bytes) = tokio::task::spawn_blocking(move || {
            let source = read_source.lock().map_err(|_| refused())?;
            let mut output = None;
            held.with_current(&mut || {
                output = Some(match read_cut.index.index().entries[ordinal].identity {
                    Identity::Current { .. } => read_cut.current(&*source, ordinal as u64)?,
                    Identity::HistoryVersion { .. } | Identity::HistoryMarker { .. } => {
                        read_cut.history(&*source, ordinal as u64)?
                    }
                    Identity::BlobAuthority => {
                        let bytes = koru_store_core::ports::WorkspaceRepo::initial_attachment_cut(
                            &*source,
                            &read_receipt,
                        )?;
                        (
                            ResourceHeader {
                                cut: read_cut.index.digest(),
                                ordinal: ordinal as u64,
                                length: bytes.len() as u64,
                                digest: koru_store_core::admission::Digest(
                                    *blake3::hash(&bytes).as_bytes(),
                                ),
                            },
                            bytes,
                        )
                    }
                    _ => return Err(Error::bare(Code::SharedWorkspaceUnsupported)),
                });
                Ok(())
            })?;
            output.ok_or_else(refused)
        })
        .await
        .map_err(|_| refused())??;
        send(
            state.clone(),
            token.clone(),
            &transport,
            Frame::Header(header),
            cut.reads(ordinal, 1)?,
            lifetime.clone(),
        )
        .await?;
        for (chunk, bytes) in bytes.chunks(protocol::bootstrap::CHUNK_BYTES).enumerate() {
            let offset = chunk
                .checked_mul(protocol::bootstrap::CHUNK_BYTES)
                .ok_or_else(refused)?;
            send(
                state.clone(),
                token.clone(),
                &transport,
                Frame::Chunk {
                    cut: cut.index.digest(),
                    ordinal: ordinal as u64,
                    offset: offset as u64,
                    bytes: bytes.to_vec(),
                },
                cut.reads(ordinal, 1)?,
                lifetime.clone(),
            )
            .await?;
        }
    }
    send(
        state.clone(),
        token.clone(),
        &transport,
        Frame::Complete {
            cut: cut.index.digest(),
            resources: total,
        },
        vec![],
        lifetime.clone(),
    )
    .await?;
    let Frame::NameSubmit(fact) = receive(&mut transport).await? else {
        return Err(refused());
    };
    join::require_internal_foreign_governance()?;
    let check_state = state.clone();
    let check_token = token.clone();
    let held = lifetime.clone();
    let control = transport.control();
    let fact_id = fact.id()?;
    let post = tokio::task::spawn_blocking(move || {
        let host = check_state.workspace_admission().ok_or_else(refused)?;
        let authority = check_state.collaboration_authority().ok_or_else(refused)?;
        let mut store = check_state.store.lock().map_err(|_| refused())?;
        let mut result = None;
        held.with_current(&mut || {
            result = Some(store.commit_bootstrap_member_profile(
                &check_token,
                &actor,
                generation,
                &fact,
                &host,
                authority.as_ref(),
                &mut || {
                    held.check()?;
                    control.check_current().map_err(|_| refused())
                },
            )?);
            Ok(())
        })?;
        result.ok_or_else(refused)
    })
    .await
    .map_err(|_| refused())??;
    send(
        state,
        Arc::new(post),
        &transport,
        Frame::NameCommitted {
            workspace,
            genesis,
            fact: fact_id,
        },
        vec![],
        lifetime,
    )
    .await?;
    transport.finish();
    if tokio::time::timeout(IDLE, transport.recv_frame())
        .await
        .map_err(|_| refused())?
        .map_err(|_| refused())?
        .is_some()
    {
        return Err(refused());
    }
    Ok(())
}
