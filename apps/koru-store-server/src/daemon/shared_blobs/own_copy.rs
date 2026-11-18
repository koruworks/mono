// SPDX-License-Identifier: MPL-2.0

//! Responses from a former member's retained local bytes. Neither rendering
//! nor export creates a peer demand or crosses the network.

use crate::daemon::invitations::attachments::stream::Lifetime;
use koru_store_api::AppState;
use koru_store_api::routes::workspaces::invitations::{AttachmentStream, AttachmentStreamPiece};
use koru_store_core::local_read_publication::OwnCopyBasisV1;
use koru_store_core::scoped_content::Target;
use koru_store_core::service::{OwnCopyBlob, OwnCopyExport, OwnCopyExportPiece};
use koru_store_core::shared_blobs::{BlobValue, ObjectReader};
use koru_store_core::{Code, Error, Result, Timestamp, WorkspaceId};
use koru_store_wire::{ATTACHMENT_TRANSFER_LIFETIME, AttachmentScope};
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    time::Instant,
};

const CHUNK: usize = 256 * 1024;
const IDLE: Duration = Duration::from_secs(30);

fn unavailable() -> Error {
    Error::bare(Code::BlobNotFound)
}

fn target(scope: &AttachmentScope) -> Target {
    Target {
        workspace: scope.workspace,
        resource: scope.document,
        genesis: scope.genesis,
    }
}

struct CancelPreparation(Option<Arc<Lifetime>>);

impl Drop for CancelPreparation {
    fn drop(&mut self) {
        if let Some(lifetime) = &self.0 {
            lifetime.cancel();
        }
    }
}

fn prepare_blob(
    state: &AppState,
    scope: &AttachmentScope,
    expected: Option<&OwnCopyBasisV1>,
) -> Result<OwnCopyBlob> {
    let input = state
        .store
        .lock()
        .map_err(|_| unavailable())?
        .local_client()
        .prepare_own_copy_blob(target(scope), scope.hash.clone(), expected)?;
    input.check(&super::KoruReferences)
}

pub(in crate::daemon) async fn range(
    state: Arc<AppState>,
    scope: AttachmentScope,
    expected: Option<OwnCopyBasisV1>,
    offset: u64,
    length: usize,
) -> Result<Result<BlobValue>> {
    tokio::task::spawn_blocking(move || {
        let blob = prepare_blob(&state, &scope, expected.as_ref())?;
        let objects = state.shared_blob_objects().ok_or_else(unavailable)?;
        let mut observed = Some(blob.read_range(objects.as_ref(), offset, length));
        let mut result = None;
        state
            .store
            .lock()
            .map_err(|_| unavailable())?
            .local_client()
            .publish_own_copy_blob(&blob, &mut || {
                result =
                    Some(
                        observed
                            .take()
                            .ok_or_else(unavailable)?
                            .map(|bytes| BlobValue::Range {
                                hash: scope.hash.clone(),
                                offset,
                                bytes,
                            }),
                    );
                Ok(())
            })?;
        result.ok_or_else(unavailable)
    })
    .await
    .map_err(|_| unavailable())?
}

pub(in crate::daemon) async fn attachment(
    state: Arc<AppState>,
    scope: AttachmentScope,
    expected: Option<OwnCopyBasisV1>,
) -> Result<AttachmentStream> {
    let deadline = Instant::now() + ATTACHMENT_TRANSFER_LIFETIME;
    let captured_state = state.clone();
    let lifetime = Lifetime::new(deadline);
    let mut preparation = CancelPreparation(Some(lifetime.clone()));
    let captured_lifetime = lifetime.clone();
    let (blob, objects) = tokio::time::timeout_at(
        deadline,
        tokio::task::spawn_blocking(move || {
            captured_lifetime.publish(deadline, || ())?;
            let blob = prepare_blob(&captured_state, &scope, expected.as_ref())?;
            let objects = captured_state
                .shared_blob_objects()
                .ok_or_else(unavailable)?;
            if !objects.has(&scope.hash)? {
                return Err(unavailable());
            }
            captured_state
                .store
                .lock()
                .map_err(|_| unavailable())?
                .local_client()
                .publish_own_copy_blob(&blob, &mut || captured_lifetime.publish(deadline, || ()))?;
            Ok::<_, Error>((blob, objects))
        }),
    )
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())??;
    let size = blob.metadata().size;
    preparation.0.take();
    Ok(produce(state, deadline, lifetime, size, move |output| {
        send_blob(output, None, &blob, objects.as_ref())?;
        output.blob_piece(&blob, AttachmentStreamPiece::End)
    }))
}

pub(in crate::daemon) async fn bundle(
    state: Arc<AppState>,
    workspace: WorkspaceId,
    expected: Option<OwnCopyBasisV1>,
) -> Result<AttachmentStream> {
    let deadline = Instant::now() + ATTACHMENT_TRANSFER_LIFETIME;
    let captured_state = state.clone();
    let lifetime = Lifetime::new(deadline);
    let mut preparation = CancelPreparation(Some(lifetime.clone()));
    let captured_lifetime = lifetime.clone();
    let (export, blobs, objects, header, size) = tokio::time::timeout_at(
        deadline,
        tokio::task::spawn_blocking(move || {
            let export = captured_state
                .store
                .lock()
                .map_err(|_| unavailable())?
                .local_client()
                .prepare_own_copy_export(workspace, Timestamp::now(), expected.as_ref())?;
            let objects = captured_state
                .shared_blob_objects()
                .ok_or_else(unavailable)?;
            let blobs = select_export_blobs(
                &captured_state,
                &export,
                objects.as_ref(),
                &captured_lifetime,
                deadline,
            )?;
            let mut manifest = export.bundle().manifest.clone();
            manifest.blobs = blobs
                .iter()
                .map(|blob| {
                    let mut metadata = blob.metadata().clone();
                    metadata.filename = None;
                    metadata.attributes.clear();
                    metadata
                })
                .collect();
            let header = koru_store_wire::bundle::encode_header(&manifest)?;
            let size = total_bundle_size(&export, &header, &blobs)?;
            captured_state
                .store
                .lock()
                .map_err(|_| unavailable())?
                .local_client()
                .publish_own_copy_export(&export, OwnCopyExportPiece::End(&blobs), &mut || {
                    captured_lifetime.publish(deadline, || ())
                })?;
            Ok::<_, Error>((export, blobs, objects, header, size))
        }),
    )
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())??;
    preparation.0.take();
    Ok(produce(state, deadline, lifetime, size, move |output| {
        for chunk in header.chunks(CHUNK) {
            output.bundle_piece(
                &export,
                OwnCopyExportPiece::Snapshot,
                AttachmentStreamPiece::Bytes(chunk.to_vec()),
            )?;
        }
        for (_, bytes) in &export.bundle().snapshots {
            send_snapshot(output, &export, bytes)?;
        }
        for blob in &blobs {
            let length = koru_store_wire::bundle::entry_length(blob.metadata().size)?;
            output.bundle_piece(
                &export,
                OwnCopyExportPiece::Snapshot,
                AttachmentStreamPiece::Bytes(length.to_vec()),
            )?;
            send_blob(output, Some(&export), blob, objects.as_ref())?;
        }
        for (_, bytes) in &export.bundle().history_snapshots {
            send_snapshot(output, &export, bytes)?;
        }
        output.bundle_piece(
            &export,
            OwnCopyExportPiece::End(&blobs),
            AttachmentStreamPiece::End,
        )
    }))
}

fn select_export_blobs(
    state: &AppState,
    export: &OwnCopyExport,
    objects: &dyn ObjectReader,
    lifetime: &Lifetime,
    deadline: Instant,
) -> Result<Vec<OwnCopyBlob>> {
    let mut names = HashSet::new();
    let mut blobs = Vec::new();
    for (target, hash) in export.attachment_references(&super::KoruReferences)? {
        lifetime.publish(deadline, || ())?;
        if names.contains(&hash) {
            continue;
        }
        let prepared = state
            .store
            .lock()
            .map_err(|_| unavailable())?
            .local_client()
            .prepare_own_copy_export_blob(export, target, hash.clone());
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) if matches!(error.code(), Code::Forbidden | Code::BlobNotFound) => continue,
            Err(error) => return Err(error),
        };
        let blob = prepared.check(&super::KoruReferences)?;
        match blob.verify_complete(objects, || lifetime.publish(deadline, || ())) {
            Ok(true) => {
                names.insert(hash);
                blobs.push(blob);
            }
            Ok(false) => {}
            Err(error) if error.code() == Code::BlobNotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(blobs)
}

fn total_bundle_size(export: &OwnCopyExport, header: &[u8], blobs: &[OwnCopyBlob]) -> Result<u64> {
    let lengths = export
        .bundle()
        .snapshots
        .iter()
        .map(|(_, bytes)| bytes.len() as u64)
        .chain(blobs.iter().map(|blob| blob.metadata().size))
        .chain(
            export
                .bundle()
                .history_snapshots
                .iter()
                .map(|(_, bytes)| bytes.len() as u64),
        );
    lengths
        .into_iter()
        .try_fold(header.len() as u64, |size, length| {
            let _ = koru_store_wire::bundle::entry_length(length)?;
            size.checked_add(length + 4)
                .ok_or_else(|| Error::bare(Code::PayloadTooLarge))
        })
}

fn send_snapshot(output: &Output, export: &OwnCopyExport, bytes: &[u8]) -> Result<()> {
    let length = koru_store_wire::bundle::entry_length(bytes.len() as u64)?;
    output.bundle_piece(
        export,
        OwnCopyExportPiece::Snapshot,
        AttachmentStreamPiece::Bytes(length.to_vec()),
    )?;
    for chunk in bytes.chunks(CHUNK) {
        output.bundle_piece(
            export,
            OwnCopyExportPiece::Snapshot,
            AttachmentStreamPiece::Bytes(chunk.to_vec()),
        )?;
    }
    Ok(())
}

fn send_blob(
    output: &Output,
    export: Option<&OwnCopyExport>,
    blob: &OwnCopyBlob,
    objects: &dyn ObjectReader,
) -> Result<()> {
    let size = blob.metadata().size;
    let mut offset = 0;
    let mut digest = blake3::Hasher::new();
    while offset < size {
        output.lifetime.publish(output.deadline, || ())?;
        let length = (size - offset).min(CHUNK as u64) as usize;
        let bytes = blob
            .read_range(objects, offset, length)?
            .ok_or_else(unavailable)?;
        digest.update(&bytes);
        offset += bytes.len() as u64;
        let piece = AttachmentStreamPiece::Bytes(bytes);
        match export {
            Some(export) => {
                output.bundle_piece(export, OwnCopyExportPiece::Attachment(blob), piece)?
            }
            None => output.blob_piece(blob, piece)?,
        }
    }
    if digest.finalize().to_hex().as_str() != blob.metadata().hash.digest() || !blob.eof(objects)? {
        return Err(Error::bare(Code::BlobChecksumMismatch));
    }
    Ok(())
}

struct Output {
    state: Arc<AppState>,
    sender: mpsc::Sender<Result<AttachmentStreamPiece>>,
    runtime: tokio::runtime::Handle,
    deadline: Instant,
    lifetime: Arc<Lifetime>,
    progress: watch::Sender<Instant>,
}

impl Output {
    fn blob_piece(&self, blob: &OwnCopyBlob, piece: AttachmentStreamPiece) -> Result<()> {
        self.piece(piece, |client, slot| {
            client.publish_own_copy_blob(blob, slot)
        })
    }

    fn bundle_piece(
        &self,
        export: &OwnCopyExport,
        basis: OwnCopyExportPiece<'_>,
        piece: AttachmentStreamPiece,
    ) -> Result<()> {
        self.piece(piece, |client, slot| {
            client.publish_own_copy_export(export, basis, slot)
        })
    }

    fn piece(
        &self,
        piece: AttachmentStreamPiece,
        guard: impl FnOnce(&mut crate::WorkerStore, &mut dyn FnMut() -> Result<()>) -> Result<()>,
    ) -> Result<()> {
        let until = (*self.progress.borrow() + IDLE).min(self.deadline);
        let sender = self.sender.clone();
        let slot = self
            .runtime
            .block_on(async move { tokio::time::timeout_at(until, sender.reserve_owned()).await })
            .map_err(|_| unavailable())?
            .map_err(|_| unavailable())?;
        let mut send = Some((slot, piece));
        let mut store = self.state.store.lock().map_err(|_| unavailable())?;
        guard(&mut store.local_client(), &mut || {
            let (slot, piece) = send.take().ok_or_else(unavailable)?;
            self.lifetime.publish(until, || {
                self.progress.send_replace(Instant::now());
                slot.send(Ok(piece));
            })
        })
    }
}

fn produce(
    state: Arc<AppState>,
    deadline: Instant,
    lifetime: Arc<Lifetime>,
    size: u64,
    run: impl FnOnce(&Output) -> Result<()> + Send + 'static,
) -> AttachmentStream {
    let (sender, pieces) = mpsc::channel(2);
    let (progress, observed) = watch::channel(Instant::now());
    let output = Output {
        state,
        sender: sender.clone(),
        runtime: tokio::runtime::Handle::current(),
        deadline,
        lifetime: lifetime.clone(),
        progress,
    };
    let job = tokio::task::spawn_blocking(move || run(&output));
    tokio::spawn(async move {
        let result = tokio::select! {
            _ = sender.closed() => Err(unavailable()),
            _ = idle_after_progress(observed, deadline) => Err(unavailable()),
            outcome = job => outcome.map_err(|_| unavailable()).and_then(|value| value),
        };
        lifetime.cancel();
        if let Err(error) = result {
            let _ = sender.try_send(Err(error));
        }
    });
    AttachmentStream { size, pieces }
}

async fn idle_after_progress(mut progress: watch::Receiver<Instant>, deadline: Instant) {
    loop {
        let last = *progress.borrow_and_update();
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until((last + IDLE).min(deadline)) => {
                if *progress.borrow() <= last || Instant::now() >= deadline { return; }
            }
            changed = progress.changed() => {
                if changed.is_err() {
                    // The worker completed. Let its actual result win.
                    std::future::pending::<()>().await;
                }
            }
        }
    }
}
