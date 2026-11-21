// SPDX-License-Identifier: MPL-2.0

use crate::daemon::invitations::{LocalAuthority, live::session};
use koru_store_api::AppState;
use koru_store_api::routes::workspaces::invitations::{AttachmentStream, AttachmentStreamPiece};
use koru_store_core::scoped_content::Target;
use koru_store_core::service::LocalReadPublication;
use koru_store_core::shared_blobs::{BlobRequest, BlobValue};
use koru_store_core::{Code, Error, Result};
use koru_store_wire::{
    ATTACHMENT_TRANSFER_LIFETIME, AttachmentDemand, AttachmentScope, AttachmentStatus,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

const STREAM_CHUNK: usize = 256 * 1024;
const IDLE: Duration = Duration::from_secs(30);

pub(in crate::daemon) struct Lifetime {
    deadline: Instant,
    active: Mutex<bool>,
}

impl Lifetime {
    pub(in crate::daemon) fn new(deadline: Instant) -> Arc<Self> {
        Arc::new(Self {
            deadline,
            active: Mutex::new(true),
        })
    }

    pub(in crate::daemon) fn cancel(&self) {
        if let Ok(mut active) = self.active.lock() {
            *active = false;
        }
    }

    pub(in crate::daemon) fn publish(&self, until: Instant, publish: impl FnOnce()) -> Result<()> {
        let active = self.active.lock().map_err(|_| unavailable())?;
        if !*active || Instant::now() >= self.deadline.min(until) {
            return Err(unavailable());
        }
        publish();
        Ok(())
    }
}

fn unavailable() -> Error {
    Error::bare(Code::BlobNotFound)
}

pub(in crate::daemon::invitations) async fn open(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    shared: Arc<session::Shared>,
    scope: AttachmentScope,
) -> Result<AttachmentStream> {
    let deadline = Instant::now() + ATTACHMENT_TRANSFER_LIFETIME;
    let (size, original) =
        tokio::time::timeout_at(deadline, prepare(&state, local, shared, &scope))
            .await
            .map_err(|_| unavailable())??;
    let (sender, pieces) = mpsc::channel(2);
    let lifetime = Lifetime::new(deadline);
    tokio::spawn(async move {
        let result = tokio::select! {
            _ = sender.closed() => Err(unavailable()),
            result = tokio::time::timeout_at(deadline,
                send_parts(&state, &scope, &original, size, &sender, &lifetime)
            ) => result.unwrap_or_else(|_| Err(unavailable())),
        };
        lifetime.cancel();
        if let Err(error) = result {
            let _ = sender.try_send(Err(error));
        }
    });
    Ok(AttachmentStream { size, pieces })
}

async fn prepare(
    state: &Arc<AppState>,
    local: Arc<LocalAuthority>,
    shared: Arc<session::Shared>,
    scope: &AttachmentScope,
) -> Result<(u64, LocalReadPublication)> {
    let (kind, size, original) = super::authorize(state.clone(), scope.clone()).await?;
    if let Some(size) = size {
        return Ok((size, original));
    }
    if shared.working_offline(scope.workspace) {
        return Err(unavailable());
    }
    let demand = if kind == "file" {
        AttachmentDemand::DownloadFile
    } else {
        AttachmentDemand::ShowPicture
    };
    let jobs = &shared.attachment_jobs;
    let mut update = jobs.remember(scope.clone(), demand, Some(original.clone()), true)?;
    jobs.pump(state.clone(), local, shared.clone());
    loop {
        match update.status {
            AttachmentStatus::Queued
            | AttachmentStatus::Arriving
            | AttachmentStatus::Receiving { .. } => {}
            AttachmentStatus::Available { .. } => {
                let size = super::authorize_with(
                    state.clone(),
                    scope.clone(),
                    Some(original.clone()),
                    |_, size, _| size,
                )
                .await?
                .ok_or_else(unavailable)?;
                return Ok((size, original));
            }
            AttachmentStatus::WorkspaceBudget | AttachmentStatus::FreeSpace => {
                return Err(Error::bare(Code::StorageFailed));
            }
            AttachmentStatus::LargePicture { .. } | AttachmentStatus::Unavailable => {
                return Err(unavailable());
            }
        }
        update = tokio::select! {
            biased;
            _ = jobs.until_offline(&shared, scope.workspace) => return Err(unavailable()),
            update = jobs.wait(scope.clone(), update.revision, &original) => update?,
        };
    }
}

async fn send_parts(
    state: &Arc<AppState>,
    scope: &AttachmentScope,
    original: &LocalReadPublication,
    size: u64,
    sender: &mpsc::Sender<Result<AttachmentStreamPiece>>,
    lifetime: &Arc<Lifetime>,
) -> Result<()> {
    let mut offset = 0;
    while offset < size {
        let length = (size - offset).min(STREAM_CHUNK as u64) as usize;
        send_part(
            state,
            scope,
            original,
            BlobRequest::Range { offset, length },
            sender,
            lifetime,
        )
        .await?;
        offset += length as u64;
    }
    // A caller cannot treat a correctly sized prefix as successful. It also
    // needs this final original-current reference and authority publication.
    send_part(
        state,
        scope,
        original,
        BlobRequest::Presence,
        sender,
        lifetime,
    )
    .await
}

async fn send_part(
    state: &Arc<AppState>,
    scope: &AttachmentScope,
    original: &LocalReadPublication,
    request: BlobRequest,
    sender: &mpsc::Sender<Result<AttachmentStreamPiece>>,
    lifetime: &Arc<Lifetime>,
) -> Result<()> {
    let until = (Instant::now() + IDLE).min(lifetime.deadline);
    tokio::time::timeout_at(until, async {
        loop {
            let slot = sender
                .clone()
                .reserve_owned()
                .await
                .map_err(|_| unavailable())?;
            let state = state.clone();
            let target = Target {
                workspace: scope.workspace,
                resource: scope.document,
                genesis: scope.genesis,
            };
            let original = original.clone();
            let hash = scope.hash.clone();
            let lifetime = lifetime.clone();
            let sent = tokio::task::spawn_blocking(move || {
                let objects = state.shared_blob_objects().ok_or_else(unavailable)?;
                let prepared = state
                    .store
                    .lock()
                    .map_err(|_| unavailable())?
                    .local_client()
                    .prepare_original_local_shared_blob(&original, target, hash, request)?;
                let publication = prepared.read(
                    objects.as_ref(),
                    &crate::daemon::shared_blobs::KoruReferences,
                );
                state
                    .store
                    .lock()
                    .map_err(|_| unavailable())?
                    .local_client()
                    .publish_local_shared_blob(publication, |value| {
                        let piece = match (request, value?) {
                            (
                                BlobRequest::Range { offset, length },
                                BlobValue::Range {
                                    offset: actual,
                                    bytes: Some(bytes),
                                    ..
                                },
                            ) if offset == actual && bytes.len() == length => {
                                AttachmentStreamPiece::Bytes(bytes)
                            }
                            (
                                BlobRequest::Presence,
                                BlobValue::Presence {
                                    available: true, ..
                                },
                            ) => AttachmentStreamPiece::End,
                            _ => return Err(unavailable()),
                        };
                        lifetime.publish(until, || {
                            slot.send(Ok(piece));
                        })
                    })
            })
            .await
            .map_err(|_| unavailable())?;
            match sent {
                Err(error) if error.code() == Code::IdempotencyConflict => {
                    tokio::task::yield_now().await;
                }
                result => return result,
            }
        }
    })
    .await
    .map_err(|_| unavailable())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_timed_out_or_cancelled_worker_cannot_publish_a_terminal_piece() {
        let absolute = Instant::now() + Duration::from_secs(60);
        let idle = Instant::now() + Duration::from_secs(30);
        let lifetime = Lifetime {
            deadline: absolute,
            active: Mutex::new(true),
        };
        tokio::time::advance(Duration::from_secs(30)).await;
        let mut published = false;
        assert!(lifetime.publish(idle, || published = true).is_err());
        assert!(!published);
        lifetime.cancel();
        assert!(lifetime.publish(absolute, || published = true).is_err());
        assert!(!published);
    }
}
