// SPDX-License-Identifier: MPL-2.0

//! Receiver for the finite, separately authenticated bootstrap exchange.
//! A captured index is immutable media metadata, never present authority.
use super::super::*;
use super::connection;
use koru_device::collaboration::member_read_proof::Scope;
use koru_network_edge::collaborator::CollaboratorSession;
use koru_store_core::admission::{code::InvitationCode, workspace::Decision};
use koru_store_core::adoption::Job;
use koru_store_core::adoption::{AllocationNonce, MemberName, Phase};
use koru_store_core::bootstrap::{Index, VerifiedIndex};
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
    Frame::decode_for(&bytes, Direction::ToJoiner)
}

/// Reservation may wait; publishing the exact frame may not. Every outbound
/// bootstrap identity/proof/name frame uses the original local actor/job and
/// actual transport fence at this synchronous queue linearization point.
async fn publish(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    job: &Job,
    lifetime: Arc<authority::Lifetime>,
    transport: &CollaboratorSession,
    frame: Frame,
) -> Result<()> {
    let bytes = frame.encode()?;
    let reserved = tokio::time::timeout(IDLE, transport.reserve_frame(&bytes))
        .await
        .map_err(|_| refused())?
        .map_err(|_| refused())?;
    let job = job.clone();
    let control = transport.control();
    tokio::task::spawn_blocking(move || {
        let store = state.store.lock().map_err(|_| refused())?;
        if store
            .adoption_job(job.intent.expected_profile, job.intent.id)?
            .as_ref()
            != Some(&job)
        {
            return Err(conflict());
        }
        let mut reserved = Some(reserved);
        local.with_current(job.intent.consent.workspace, &job.intent.actor, &mut || {
            lifetime.check()?;
            control.check_current().map_err(|_| refused())?;
            reserved
                .take()
                .ok_or_else(refused)?
                .publish()
                .map_err(|_| refused())
        })
    })
    .await
    .map_err(|_| refused())?
}

/// The result is freshly verified by `connection::admit`, including on a
/// consumed invitation retry. The durable Request/result/actor stay exact.
async fn begin(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    job: &Job,
    code: &InvitationCode,
    admitted: &protocol::admitted::Verified,
    lifetime: Arc<authority::Lifetime>,
) -> Result<(CollaboratorSession, VerifiedIndex)> {
    super::require_internal_foreign_governance().map_err(super::at("governance gate"))?;
    connection::exact_code(job, code).map_err(super::at("invitation code"))?;
    if job.result_bytes.as_deref() != Some(admitted.result_bytes()) {
        return Err(conflict());
    }
    let Decision::Admitted { generation, .. } = &admitted.result().decision else {
        return Err(refused());
    };
    let generation = *generation;
    let reference = connection::current_job(state.clone(), local.clone(), job.clone())
        .await
        .map_err(super::at("this device's member reference"))?;
    let mut transport = tokio::time::timeout(protocol::DEADLINE, async {
        let mut transport = connection::open(&state, code)
            .await
            .map_err(super::at("connect to the sharer"))?;
        lifetime.bind_control(transport.control())?;
        publish(
            state.clone(),
            local.clone(),
            job,
            lifetime.clone(),
            &transport,
            Frame::Begin {
                workspace: job.intent.consent.workspace,
                genesis: job.intent.consent.genesis,
                generation,
                reference,
            },
        )
        .await
        .map_err(super::at("send Begin"))?;
        let Frame::Challenge(context) = receive(&mut transport)
            .await
            .map_err(super::at("read the sharer's challenge"))?
        else {
            return Err(super::at("read the sharer's challenge")(refused()));
        };
        if context.workspace != job.intent.consent.workspace
            || context.genesis != job.intent.consent.genesis
            || context.actor != job.intent.actor
            || context.generation != generation
            || context.scope != Scope::Bootstrap
            || context.claimant_endpoint != job.intent.endpoint
            || context.provider_endpoint != job.intent.provider_endpoint
            || context.nonce == [0; 32]
        {
            return Err(super::at("challenge does not match the join")(refused()));
        }
        let signature = state
            .sign_member_read_proof(&context)
            .await
            .map_err(|_| refused())?;
        connection::current_job(state.clone(), local.clone(), job.clone()).await?;
        transport.control().check_current().map_err(|_| refused())?;
        publish(
            state.clone(),
            local.clone(),
            job,
            lifetime.clone(),
            &transport,
            Frame::Proof(signature.try_into().map_err(|_| refused())?),
        )
        .await
        .map_err(super::at("send Proof"))?;
        Ok(transport)
    })
    .await
    .map_err(|_| super::at("handshake deadline")(refused()))??;

    let mut held = None;
    loop {
        let Frame::IndexPage {
            cut,
            manifest,
            governance,
            offset,
            total,
            entries,
        } = receive(&mut transport)
            .await
            .map_err(super::at("read the index"))?
        else {
            return Err(super::at("read the index")(refused()));
        };
        let (expected_cut, expected_total, index) = held.get_or_insert_with(|| {
            (
                cut,
                total,
                Index {
                    workspace: job.intent.consent.workspace,
                    genesis: job.intent.consent.genesis,
                    manifest,
                    governance,
                    entries: Vec::new(),
                },
            )
        });
        if cut != *expected_cut
            || total != *expected_total
            || manifest != index.manifest
            || governance != index.governance
            || manifest != admitted.metadata().receipt.genesis.body.manifest
            || governance != admitted.metadata().receipt.genesis.body.governance
            || offset != index.entries.len() as u64
            || entries.is_empty()
            || offset
                .checked_add(entries.len() as u64)
                .is_none_or(|end| end > total)
            || index
                .entries
                .last()
                .zip(entries.first())
                .is_some_and(|(left, right)| left.identity >= right.identity)
        {
            return Err(super::at("index page does not match")(refused()));
        }
        index
            .entries
            .try_reserve(entries.len())
            .map_err(|_| Error::bare(Code::PayloadTooLarge))?;
        index.entries.extend(entries);
        if index.entries.len() as u64 == total {
            let (cut, _, index) = held.take().ok_or_else(refused)?;
            let verified = tokio::task::spawn_blocking(move || index.verify())
                .await
                .map_err(|_| refused())??;
            if verified.digest() != cut {
                return Err(refused());
            }
            connection::current_job(state, local, job.clone()).await?;
            return Ok((transport, verified));
        }
    }
}

async fn transition(state: Arc<AppState>, old: &Job, mut next: Job) -> Result<Job> {
    next.revision = old.revision.checked_add(1).ok_or_else(conflict)?;
    let old = old.clone();
    tokio::task::spawn_blocking(move || {
        state
            .store
            .lock()
            .map_err(|_| refused())?
            .transition_adoption(Some(&old), &next, &mut || Ok(()))?;
        Ok(next)
    })
    .await
    .map_err(|_| refused())?
}

/// Executes the receipt-owned empty/current-resource path. Unsupported payload
/// kinds refuse without Ready or a catalog listing; they never become omitted
/// resources. The owning worker must retain this future through cancellation
/// cleanup, so its blocking local turns cannot outlive the operation owner.
pub(super) async fn run(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    mut job: Job,
    code: &InvitationCode,
    admitted: protocol::admitted::Verified,
    lifetime: Arc<authority::Lifetime>,
) -> Result<Job> {
    lifetime.check()?;
    let (mut transport, index) = begin(
        state.clone(),
        local.clone(),
        &job,
        code,
        &admitted,
        lifetime.clone(),
    )
    .await?;
    let control = transport.control();
    let check: Arc<dyn Fn() -> Result<()> + Send + Sync> = {
        let local = local.clone();
        let actor = job.intent.actor.clone();
        let workspace = job.intent.consent.workspace;
        let lifetime = lifetime.clone();
        Arc::new(move || {
            lifetime.check()?;
            control.check_current().map_err(|_| refused())?;
            local.check_current(workspace, &actor)
        })
    };
    let index = Arc::new(index);
    let receipt = admitted.metadata().receipt.clone();
    let reuse_ready = matches!(job.phase, Phase::Ready { cut, .. } if cut == index.digest());
    let allocation = if reuse_ready {
        job.phase.allocation().ok_or_else(refused)?
    } else {
        // Every attempt that is not resuming a Ready stage takes a FRESH
        // allocation nonce, so a new `.adoption/<operation>-<nonce>` stage.
        // Nothing reuses or removes the previous one: no cleanup of a stage
        // exists anywhere in the Store (only a workspace's own directory is
        // ever deleted). Every refused or interrupted Join therefore keeps a
        // whole private copy on disk, history included. Removing it belongs
        // to the adoption job's lifecycle: when the job durably moves to a
        // new nonce, is cancelled or superseded, the backend must delete the
        // previous stage directory and its lease, after the journal records
        // that the job no longer owns that nonce.
        let mut nonce = [0; 32];
        rand_core::OsRng
            .try_fill_bytes(&mut nonce)
            .map_err(|_| refused())?;
        if nonce == [0; 32] {
            return Err(refused());
        }
        let allocation = AllocationNonce(nonce);
        let mut next = job.clone();
        next.phase = Phase::Reserved { allocation };
        job = transition(state.clone(), &job, next).await?;
        allocation
    };
    let allocate_state = state.clone();
    let allocate_job = job.clone();
    let stage = Arc::new(Mutex::new(
        tokio::task::spawn_blocking(move || {
            allocate_state
                .store
                .lock()
                .map_err(|_| refused())?
                .allocate_adoption(&allocate_job)
        })
        .await
        .map_err(|_| refused())??,
    ));
    let allocation_receipt = stage.lock().map_err(|_| refused())?.receipt().clone();
    let receipt_digest = allocation_receipt.digest()?;
    if !reuse_ready {
        let mut next = job.clone();
        next.phase = Phase::Allocated {
            allocation,
            receipt: receipt_digest,
        };
        job = transition(state.clone(), &job, next).await?;
        let mut next = job.clone();
        next.phase = Phase::Receiving {
            allocation,
            receipt: receipt_digest,
            cut: index.digest(),
        };
        job = transition(state.clone(), &job, next).await?;
        let retained_stage = stage.clone();
        let retained_index = index.clone();
        let retained_job = job.clone();
        tokio::task::spawn_blocking(move || {
            retained_stage
                .lock()
                .map_err(|_| refused())?
                .retain_index(&retained_job, &retained_index)
        })
        .await
        .map_err(|_| refused())??;
    }

    // Nothing bounds a Join's TOTAL work: each frame only renews its own
    // wait, each resource is bounded on its own (the snapshot gate's peer,
    // change, operation, size and nesting bounds), but a sender can send as
    // many resources as its index lists, every retry takes a fresh stage that
    // stays on disk (see the allocation above), and a hostile inviter can
    // make a joiner retry indefinitely. Bounding it needs a whole-Join budget
    // (resources, received bytes and gate time, checked here per frame), a
    // stage retirement step, and a retry policy that stops on a refusal of
    // the sharer's data instead of offering the same retry.
    for ordinal in 0..index.index().entries.len() as u64 {
        check()?;
        let Frame::Header(header) = receive(&mut transport).await? else {
            return Err(refused());
        };
        if header.ordinal != ordinal {
            return Err(refused());
        }
        let length = header.length;
        let mut receiving = koru_store_core::bootstrap::Receiving::start(&index, header)?;
        let mut bytes = Vec::new();
        let mut received = 0u64;
        while received < length {
            let Frame::Chunk {
                cut,
                ordinal,
                offset,
                bytes: chunk,
            } = receive(&mut transport).await?
            else {
                return Err(refused());
            };
            receiving.chunk(
                cut,
                ordinal,
                offset,
                &chunk,
                protocol::bootstrap::CHUNK_BYTES,
                |chunk| {
                    if reuse_ready {
                        return Ok(());
                    }
                    bytes
                        .try_reserve(chunk.len())
                        .map_err(|_| Error::bare(Code::PayloadTooLarge))?;
                    bytes.extend_from_slice(chunk);
                    Ok(())
                },
            )?;
            received = received
                .checked_add(chunk.len() as u64)
                .ok_or_else(refused)?;
        }
        let complete = receiving.finish()?;
        if reuse_ready {
            // Consume and integrity-check the fresh authorized stream, then
            // independently revalidate the already owned complete resources.
            // Do not overwrite the private name fact whose journal reply may
            // have failed. Cross-cut resource reuse is a separate path.
            continue;
        }
        let write_state = state.clone();
        let write_stage = stage.clone();
        let write_index = index.clone();
        let write_job = job.clone();
        let write_receipt = receipt.clone();
        let write_allocation = allocation_receipt.clone();
        let write_check = check.clone();
        tokio::task::spawn_blocking(move || {
            let authority = write_state.collaboration_authority().ok_or_else(refused)?;
            let prepared = koru_store_core::bootstrap::prepare_resource(
                &write_job,
                &write_allocation,
                &write_index,
                complete,
                bytes,
                &write_receipt,
                authority.as_ref(),
                &crate::daemon::shared_blobs::KoruReferences,
            )
            .map_err(|error| {
                refused_data(
                    write_index
                        .index()
                        .entries
                        .get(ordinal as usize)
                        .map(|entry| &entry.identity),
                    error,
                )
            })?;
            // The Store's global mutex is held across this job check AND the
            // whole `install_resource` transaction below, for every resource.
            // Saved history multiplies those: each version and each marker is
            // its own resource, so a large history holds the Store lock once
            // per row while the joiner's own app waits on the same Store.
            let store = write_state.store.lock().map_err(|_| refused())?;
            if store
                .adoption_job(write_job.intent.expected_profile, write_job.intent.id)?
                .as_ref()
                != Some(&write_job)
            {
                return Err(conflict());
            }
            write_stage
                .lock()
                .map_err(|_| refused())?
                .install_resource(&prepared, &mut || write_check())
        })
        .await
        .map_err(|_| refused())??;
    }
    match receive(&mut transport).await? {
        Frame::Complete { cut, resources }
            if cut == index.digest() && resources == index.index().entries.len() as u64 => {}
        _ => return Err(refused()),
    }
    let seal_state = state.clone();
    let seal_stage = stage.clone();
    let seal_job = job.clone();
    let seal_index = index.clone();
    let seal_receipt = receipt;
    let seal_check = check.clone();
    let installation = Arc::new(
        tokio::task::spawn_blocking(move || {
            let authority = seal_state.collaboration_authority().ok_or_else(refused)?;
            seal_stage
                .lock()
                .map_err(|_| refused())?
                .seal_bootstrap(
                    &seal_job,
                    &seal_index,
                    &seal_receipt,
                    authority.as_ref(),
                    &crate::daemon::shared_blobs::KoruReferences,
                    &mut || seal_check(),
                )
                .map_err(|error| refused_data(None, error))
        })
        .await
        .map_err(|_| refused())??,
    );
    if !reuse_ready {
        let mut next = job.clone();
        next.phase = Phase::Ready {
            allocation,
            receipt: receipt_digest,
            cut: index.digest(),
        };
        job = transition(state.clone(), &job, next).await?;
    }
    #[cfg(test)]
    eprintln!("Join bootstrap: ready resources journaled");
    if job.member_name.is_none() {
        let name_state = state.clone();
        let name_stage = stage.clone();
        let name_job = job.clone();
        let name_installation = installation.clone();
        let body = tokio::task::spawn_blocking(move || {
            let authority = name_state.collaboration_authority().ok_or_else(refused)?;
            koru_store_core::bootstrap::prepare_name_body(
                &name_job,
                &name_installation,
                name_stage.lock().map_err(|_| refused())?.repository(),
                authority.as_ref(),
            )
        })
        .await
        .map_err(|_| refused())??;
        #[cfg(test)]
        eprintln!("Join member name: body prepared");
        let mut next = job.clone();
        next.member_name = Some(MemberName {
            body,
            committed: None,
            acknowledged_cut: None,
        });
        job = transition(state.clone(), &job, next).await?;
        #[cfg(test)]
        eprintln!("Join member name: exact body journaled");
    }
    let (signed_job, fact) = state
        .sign_and_commit_adoption_name(job, installation.clone(), stage.clone(), check.clone())
        .await
        .map_err(|error| match error {
            koru_store_api::signer::SigningError::Store(error) => {
                #[cfg(test)]
                eprintln!("Join staged name signer: {:?}", error.code());
                error
            }
            _ => {
                #[cfg(test)]
                eprintln!("Join staged name signer: unavailable");
                refused()
            }
        })?;
    job = signed_job;
    #[cfg(test)]
    eprintln!("Join member name: stage and journal committed");
    let fact_id = fact.id()?;
    check()?;
    publish(
        state.clone(),
        local.clone(),
        &job,
        lifetime.clone(),
        &transport,
        Frame::NameSubmit(fact),
    )
    .await?;
    #[cfg(test)]
    eprintln!("Join member name: submitted under current local fence");
    match receive(&mut transport).await? {
        Frame::NameCommitted {
            workspace,
            genesis,
            fact,
        } if workspace == job.intent.consent.workspace
            && genesis == job.intent.consent.genesis
            && fact == fact_id => {}
        _ => return Err(refused()),
    }
    #[cfg(test)]
    eprintln!("Join member name: exact A receipt checked");
    check()?;
    tokio::time::timeout(IDLE, connection::finish(&mut transport))
        .await
        .map_err(|_| refused())??;
    let mut next = job.clone();
    next.member_name
        .as_mut()
        .ok_or_else(refused)?
        .acknowledged_cut = Some(index.digest());
    job = transition(state.clone(), &job, next).await?;
    let stage = Arc::try_unwrap(stage)
        .map_err(|_| conflict())?
        .into_inner()
        .map_err(|_| refused())?;
    let promotion = tokio::task::spawn_blocking(move || stage.close())
        .await
        .map_err(|_| refused())??;
    if is_rejoin(state.clone(), &job).await? {
        // The stage is never moved into place: its lease goes, and only its
        // membership record is used (Q66).
        drop(promotion);
        return complete_rejoin(state, job, lifetime).await;
    }
    publish_installation(state, job, installation, promotion, lifetime).await
}

/// Whether `job` rejoins into a copy this device holds (Q66), worked out from
/// stored state.
async fn is_rejoin(state: Arc<AppState>, job: &Job) -> Result<bool> {
    let job = job.clone();
    tokio::task::spawn_blocking(move || {
        Ok(state
            .store
            .lock()
            .map_err(|_| refused())?
            .rejoin_plan(&job)?
            .is_some())
    })
    .await
    .map_err(|_| refused())?
}

/// Test seam: the next rejoin stops after its merge and before the catalog
/// records it, as a crash there would.
#[cfg(test)]
pub(in crate::daemon) static REJOIN_STOP_AFTER_MERGE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// **A rejoin's local end** (Q66), once the job is Ready with the sharer's
/// acknowledgement of the person's name. At Ready the stage is verified
/// again where it lies (its membership record now holds that name), the
/// copy's membership record is rebuilt from it, and the finish records the
/// merge and then Complete, restoring a copy that was in the Trash. At
/// Promoted the merge is already recorded and only the finish remains. The
/// staged documents are never used: the document list, edits made apart and
/// new documents reconcile through the live sessions.
async fn complete_rejoin(
    state: Arc<AppState>,
    job: Job,
    lifetime: Arc<authority::Lifetime>,
) -> Result<Job> {
    let workspace = job.intent.consent.workspace;
    let finish_state = state.clone();
    let complete = tokio::task::spawn_blocking(move || {
        let state = finish_state;
        lifetime.check()?;
        let staged = if matches!(job.phase, Phase::Ready { .. }) {
            let authority = state.collaboration_authority().ok_or_else(refused)?;
            let mut promotion = state
                .store
                .lock()
                .map_err(|_| refused())?
                .recover_adoption_promotion(&job)?;
            let installation = promotion.recover_installation(
                &job,
                authority.as_ref(),
                &crate::daemon::shared_blobs::KoruReferences,
            )?;
            drop(promotion);
            lifetime.check()?;
            state
                .store
                .lock()
                .map_err(|_| refused())?
                .merge_rejoin_membership(&job, &installation)?;
            #[cfg(test)]
            if REJOIN_STOP_AFTER_MERGE.swap(false, std::sync::atomic::Ordering::SeqCst) {
                // A crash between the copy's commit and the catalog step.
                return Err(Error::new(
                    Code::StorageFailed,
                    "test: stopped after the merge",
                ));
            }
            Some(installation.governance().version.clone())
        } else {
            None
        };
        lifetime.check()?;
        let mut store = state.store.lock().map_err(|_| refused())?;
        let complete = store.finish_rejoin(&job, staged.as_ref())?;
        // Remove copy blocked the copy's rooms in this process; the finish
        // made it a member's workspace again (restoring it from the Trash
        // when it was there), so they reopen under the same lock.
        state.reopen_workspace_rooms(&mut store, workspace);
        Ok::<_, Error>(complete)
    })
    .await
    .map_err(|_| refused())??;
    // Open documents of the copy are authorized afresh, now as a member; the
    // live sessions are woken for what each side lacks.
    state.reauthorize_workspace_rooms(workspace);
    state.notify_manifest_change(workspace);
    if let Some(reader) = state.reading_service() {
        reader.shared_parent_changed(workspace, None);
    }
    state.notify_catalog_change();
    cleanup_completed_rejoin(state, complete.clone()).await;
    Ok(complete)
}

pub(super) async fn cleanup_completed_rejoin(state: Arc<AppState>, job: Job) {
    let operation = job.intent.id;
    let cleanup = tokio::task::spawn_blocking(move || {
        let cleanup = state
            .store
            .lock()
            .map_err(|_| refused())?
            .prepare_completed_rejoin_cleanup(&job)?;
        if let Some(cleanup) = cleanup {
            cleanup()?;
        }
        Ok::<_, Error>(())
    })
    .await;
    match cleanup {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(?operation, %error, "completed rejoin stage retained"),
        Err(error) => tracing::warn!(?operation, %error, "completed rejoin cleanup worker failed"),
    }
}

pub(super) fn may_finish_locally(job: &Job) -> bool {
    matches!(job.phase, Phase::Ready { cut, .. } | Phase::Promoted { cut, .. }
        if job.member_name.as_ref().is_some_and(|name| name.committed.is_some() && name.acknowledged_cut == Some(cut)))
}

/// An exact A acknowledgement is already durable. Recheck the owned original
/// index/resources/name and current local actor; never contact A, preview a
/// consumed code, sign again, or reconstruct the cut from mutable latest rows.
pub(super) async fn recover_local(
    state: Arc<AppState>,
    job: Job,
    lifetime: Arc<authority::Lifetime>,
) -> Result<Job> {
    if !may_finish_locally(&job) {
        return Err(refused());
    }
    if is_rejoin(state.clone(), &job).await? {
        return complete_rejoin(state, job, lifetime).await;
    }
    let recover_state = state.clone();
    let recover_job = job.clone();
    let check = lifetime.clone();
    let (promotion, installation) = tokio::task::spawn_blocking(move || {
        check.check()?;
        let authority = recover_state
            .collaboration_authority()
            .ok_or_else(refused)?;
        let mut promotion = recover_state
            .store
            .lock()
            .map_err(|_| refused())?
            .recover_adoption_promotion(&recover_job)?;
        let installation = promotion.recover_installation(
            &recover_job,
            authority.as_ref(),
            &crate::daemon::shared_blobs::KoruReferences,
        )?;
        check.check()?;
        Ok::<_, Error>((promotion, Arc::new(installation)))
    })
    .await
    .map_err(|_| refused())??;
    publish_installation(state, job, installation, promotion, lifetime).await
}

async fn publish_installation(
    state: Arc<AppState>,
    job: Job,
    installation: Arc<koru_store_core::bootstrap::VerifiedInstallation>,
    mut promotion: Box<dyn koru_store_core::adoption::OwnedPromotion>,
    lifetime: Arc<authority::Lifetime>,
) -> Result<Job> {
    if !may_finish_locally(&job) {
        return Err(refused());
    }
    let (allocation, receipt_digest, cut) = match job.phase {
        Phase::Ready {
            allocation,
            receipt,
            cut,
        }
        | Phase::Promoted {
            allocation,
            receipt,
            cut,
        } => (allocation, receipt, cut),
        _ => return Err(refused()),
    };
    let fact_id = job
        .member_name
        .as_ref()
        .and_then(|name| name.committed)
        .ok_or_else(refused)?;
    let publish_state = state;
    tokio::task::spawn_blocking(move || {
        let mut store = publish_state.store.lock().map_err(|_| refused())?;
        let mut promoted = job.clone();
        if matches!(job.phase, Phase::Ready { .. }) {
            promoted.revision += 1;
            promoted.phase = Phase::Promoted {
                allocation,
                receipt: receipt_digest,
                cut,
            };
            store.transition_adoption(Some(&job), &promoted, &mut || {
                lifetime.check()?;
                promotion.promote(&job)
            })?;
        }
        let mut complete = promoted.clone();
        complete.revision += 1;
        complete.phase = Phase::Complete {
            allocation,
            receipt: receipt_digest,
            cut,
            name: fact_id,
        };
        let publication =
            store.prepare_adoption_publication(&complete, &installation, promotion.as_ref())?;
        store.publish_adoption(
            &promoted,
            &complete,
            &publication,
            &installation,
            &mut || lifetime.check(),
        )?;
        Ok(complete)
    })
    .await
    .map_err(|_| refused())?
}

/// Codes pass through unchanged. Only rules that judged what the sharer SENT
/// (the snapshot gate on received bytes, the history rules, the repository's
/// content rules) return `CrdtRejected`, which the Join status reports as
/// `ResourceUnavailable`; this device's own causes (the receipt's job, cut or
/// receipt not matching, a corrupt stage, a Loro panic on this Store's own
/// stage bytes, storage, authority, a local fence) keep their local reason.
/// A refusal of the sharer's data is logged with the resource it was about,
/// so the joiner's log names the document and the limit or rule.
fn refused_data(resource: Option<&koru_store_core::bootstrap::Identity>, error: Error) -> Error {
    if error.code() == Code::CrdtRejected {
        tracing::warn!(resource = ?resource, refusal = %error.message(), "Join refused the sharer's bootstrap data");
        #[cfg(test)]
        if let Ok(mut last) = super::LAST_BOOTSTRAP_REFUSAL.lock() {
            *last = Some(error.message().to_owned());
        }
    }
    #[cfg(test)]
    eprintln!("Join bootstrap: refused: {error}");
    error
}
