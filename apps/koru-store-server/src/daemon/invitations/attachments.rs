// SPDX-License-Identifier: MPL-2.0

//! Attachment frames follow the authenticated scope-2 handshake on a
//! separate collaborator stream. No frame carries file names or inventory.

mod budget;
mod jobs;
pub(in crate::daemon) mod stream;
pub(super) use jobs::{Jobs, STATUS_WAIT, authorize, authorize_with};
pub(super) use stream::open as open_stream;

use koru_store_core::ports::BLOB_UPLOAD_BODY_LIMIT;
use koru_store_core::shared_blobs::canonical_hash;
use koru_store_core::{BlobHash, Code, DocumentId, Error, Result};
use tokio::time::Instant;

/// The first frame has this prefix in place of the ordinary Live prefix.
pub(super) const BEGIN: [u8; 4] = [1, 0x13, 1, 1];
const FAMILY: [u8; 3] = [1, 0x13, 1];
/// Leave room for the frame header under the collaborator transport limit.
pub(super) const CHUNK_LIMIT: usize = 60 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Pair {
    pub document: DocumentId,
    pub hash: BlobHash,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Frame {
    Want(Pair),
    Header {
        pair: Pair,
        transfer: u64,
        size: u64,
    },
    Chunk {
        transfer: u64,
        offset: u64,
        bytes: Vec<u8>,
    },
    Done {
        transfer: u64,
    },
    Unavailable,
    /// Monotonic staged progress. Only verified receipt permits a clean EOF.
    Progress {
        transfer: u64,
        staged: u64,
    },
}

fn invalid() -> Error {
    Error::bare(Code::InvalidRequest)
}

impl Pair {
    fn put(&self, bytes: &mut Vec<u8>) -> Result<()> {
        let hash = canonical_hash(self.hash.as_str())?;
        let digest = blake3::Hash::from_hex(hash.digest()).map_err(|_| invalid())?;
        bytes.extend_from_slice(self.document.as_uuid().as_bytes());
        bytes.extend_from_slice(digest.as_bytes());
        Ok(())
    }

    fn get(bytes: &[u8]) -> Result<Self> {
        let document = DocumentId::from_uuid(uuid::Uuid::from_bytes(fixed(bytes.get(..16))?));
        let digest = blake3::Hash::from_bytes(fixed(bytes.get(16..48))?);
        let hash = BlobHash::from_digest(BlobHash::BLAKE3, digest.to_hex().as_str())?;
        Ok(Self { document, hash })
    }
}

fn fixed<const N: usize>(bytes: Option<&[u8]>) -> Result<[u8; N]> {
    bytes
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(invalid)
}

fn transfer(raw: Option<&[u8]>) -> Result<u64> {
    let id = u64::from_be_bytes(fixed(raw)?);
    if id == 0 {
        return Err(invalid());
    }
    Ok(id)
}

impl Frame {
    pub(super) fn encode(&self) -> Result<Vec<u8>> {
        let mut out = FAMILY.to_vec();
        match self {
            Self::Want(pair) => {
                out.push(2);
                pair.put(&mut out)?;
            }
            Self::Header {
                pair,
                transfer,
                size,
            } => {
                if *transfer == 0 || *size > BLOB_UPLOAD_BODY_LIMIT {
                    return Err(invalid());
                }
                out.push(3);
                pair.put(&mut out)?;
                out.extend_from_slice(&transfer.to_be_bytes());
                out.extend_from_slice(&size.to_be_bytes());
            }
            Self::Chunk {
                transfer,
                offset,
                bytes,
            } => {
                if *transfer == 0 || !valid_chunk(*offset, bytes.len()) {
                    return Err(invalid());
                }
                out.push(4);
                out.extend_from_slice(&transfer.to_be_bytes());
                out.extend_from_slice(&offset.to_be_bytes());
                out.extend_from_slice(bytes);
            }
            Self::Done { transfer } => {
                if *transfer == 0 {
                    return Err(invalid());
                }
                out.push(5);
                out.extend_from_slice(&transfer.to_be_bytes());
            }
            Self::Unavailable => out.push(6),
            Self::Progress { transfer, staged } => {
                if *transfer == 0 || *staged == 0 || *staged >= BLOB_UPLOAD_BODY_LIMIT {
                    return Err(invalid());
                }
                out.push(7);
                out.extend_from_slice(&transfer.to_be_bytes());
                out.extend_from_slice(&staged.to_be_bytes());
            }
        }
        Ok(out)
    }

    pub(super) fn decode(bytes: &[u8]) -> Result<Self> {
        if !bytes.starts_with(&FAMILY) {
            return Err(invalid());
        }
        let (kind, data) = bytes
            .get(3..)
            .and_then(|body| body.split_first())
            .ok_or_else(invalid)?;
        match *kind {
            2 if data.len() == 48 => Ok(Self::Want(Pair::get(data)?)),
            3 if data.len() == 64 => {
                let size = u64::from_be_bytes(fixed(data.get(56..64))?);
                if size > BLOB_UPLOAD_BODY_LIMIT {
                    return Err(invalid());
                }
                Ok(Self::Header {
                    pair: Pair::get(data)?,
                    transfer: transfer(data.get(48..56))?,
                    size,
                })
            }
            4 => {
                let offset = u64::from_be_bytes(fixed(data.get(8..16))?);
                let payload = data.get(16..).ok_or_else(invalid)?;
                if !valid_chunk(offset, payload.len()) {
                    return Err(invalid());
                }
                Ok(Self::Chunk {
                    transfer: transfer(data.get(..8))?,
                    offset,
                    bytes: payload.to_vec(),
                })
            }
            5 if data.len() == 8 => Ok(Self::Done {
                transfer: transfer(Some(data))?,
            }),
            6 if data.is_empty() => Ok(Self::Unavailable),
            7 if data.len() == 16 => {
                let staged = u64::from_be_bytes(fixed(data.get(8..16))?);
                if staged == 0 || staged >= BLOB_UPLOAD_BODY_LIMIT {
                    return Err(invalid());
                }
                Ok(Self::Progress {
                    transfer: transfer(data.get(..8))?,
                    staged,
                })
            }
            _ => Err(invalid()),
        }
    }
}

fn valid_chunk(offset: u64, length: usize) -> bool {
    (1..=CHUNK_LIMIT).contains(&length)
        && offset
            .checked_add(length as u64)
            .is_some_and(|end| end <= BLOB_UPLOAD_BODY_LIMIT)
}

#[cfg(test)]
mod tests;

/// Coalesce a burst while ensuring an arrival slightly inside the previous
/// one-second window still wakes the next round.
#[derive(Default)]
pub(super) struct Pulse {
    last: Option<tokio::time::Instant>,
    pending: bool,
}

impl Pulse {
    pub(super) fn notice(&mut self) {
        self.pending = true;
    }

    pub(super) fn local_notice(
        &mut self,
        workspace: koru_store_core::WorkspaceId,
        event: std::result::Result<
            koru_store_core::WorkspaceId,
            tokio::sync::broadcast::error::RecvError,
        >,
    ) {
        use tokio::sync::broadcast::error::RecvError;
        if matches!(event, Ok(id) if id == workspace) || matches!(event, Err(RecvError::Lagged(_)))
        {
            self.notice();
        }
    }

    pub(super) fn deadline(&self) -> Option<tokio::time::Instant> {
        self.pending.then(|| {
            self.last.map_or_else(tokio::time::Instant::now, |last| {
                last + std::time::Duration::from_secs(1)
            })
        })
    }

    pub(super) fn take_due(&mut self, now: tokio::time::Instant) -> bool {
        if !self.pending
            || self
                .last
                .is_some_and(|last| last + std::time::Duration::from_secs(1) > now)
        {
            return false;
        }
        self.pending = false;
        self.last = Some(now);
        true
    }
}

const TRANSFER: u64 = 1; // one flight per authenticated stream
const IDLE: std::time::Duration = std::time::Duration::from_secs(30);
const TOTAL: std::time::Duration = koru_store_wire::ATTACHMENT_TRANSFER_LIFETIME;
const PACE: std::time::Duration = std::time::Duration::from_millis(5);

#[derive(Clone, Copy)]
enum SendPart {
    Header,
    Chunk { offset: u64, length: usize },
    Done,
}

const PROGRESS_BYTES: u64 = 8 * 1024 * 1024;
const PROGRESS_TIME: std::time::Duration = std::time::Duration::from_secs(20);
const MAX_PROGRESS_BACKLOG: usize = 8;

struct HolderProgress {
    size: u64,
    sent: u64,
    staged: u64,
}

impl HolderProgress {
    fn new(size: u64) -> Self {
        Self {
            size,
            sent: 0,
            staged: 0,
        }
    }

    fn record(&mut self, frame: Frame) -> Result<()> {
        let Frame::Progress {
            transfer: TRANSFER,
            staged,
        } = frame
        else {
            return Err(invalid());
        };
        if staged <= self.staged
            || staged > self.sent
            || staged >= self.size
            || staged % CHUNK_LIMIT as u64 != 0
        {
            return Err(invalid());
        }
        self.staged = staged;
        Ok(())
    }

    // The transport pump receives independently. Consume ready controls
    // between data frames without waiting for, or crediting, one.
    fn drain(
        &mut self,
        transport: &mut koru_network_edge::collaborator::CollaboratorSession,
    ) -> Result<()> {
        for index in 0..=MAX_PROGRESS_BACKLOG {
            let mut receive = std::pin::pin!(transport.recv_frame());
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            let frame = match std::future::Future::poll(receive.as_mut(), &mut context) {
                std::task::Poll::Ready(frame) => frame,
                std::task::Poll::Pending => return Ok(()),
            };
            if index == MAX_PROGRESS_BACKLOG {
                return Err(invalid());
            }
            let bytes = frame.map_err(|_| invalid())?.ok_or_else(invalid)?;
            self.record(Frame::decode(&bytes)?)?;
        }
        Err(invalid())
    }

    async fn finish(
        &mut self,
        transport: &mut koru_network_edge::collaborator::CollaboratorSession,
    ) -> Result<()> {
        for index in 0..=MAX_PROGRESS_BACKLOG {
            let Some(bytes) = transport.recv_frame().await.map_err(|_| invalid())? else {
                return Ok(());
            };
            if index == MAX_PROGRESS_BACKLOG {
                return Err(invalid());
            }
            self.record(Frame::decode(&bytes)?)?;
        }
        Err(invalid())
    }
}

struct ReceiveProgress {
    staged: u64,
    at: Instant,
}

impl ReceiveProgress {
    fn new(at: Instant) -> Self {
        Self { staged: 0, at }
    }

    fn advance(&mut self, staged: u64, size: u64, now: Instant) -> bool {
        // A holder's normal remote-silence timer needs an advancing return
        // path during large transfers. No timer wakes a stalled stage and
        // the complete offset is never acknowledged before durable proof.
        if staged <= self.staged
            || staged >= size
            || (staged - self.staged < PROGRESS_BYTES && now - self.at < PROGRESS_TIME)
        {
            return false;
        }
        self.staged = staged;
        self.at = now;
        true
    }
}

pub(super) async fn serve(
    state: std::sync::Arc<koru_store_api::AppState>,
    mut ready: super::live::session::AttachmentReady,
) -> bool {
    let deadline = Instant::now() + TOTAL;
    let Ok(Ok(mut progress)) =
        tokio::time::timeout_at(deadline, serve_one(&state, &mut ready)).await
    else {
        ready.lifetime.cancel();
        return false;
    };
    ready.transport.finish();
    let tail = (Instant::now() + IDLE).min(deadline);
    if matches!(
        tokio::time::timeout_at(tail, progress.finish(&mut ready.transport)).await,
        Ok(Ok(()))
    ) {
        #[cfg(test)]
        if progress.size >= 100 * 1024 * 1024 {
            eprintln!(
                "Attach holder completed: sent={} last_staged_progress={}",
                progress.sent, progress.staged
            );
        }
        ready.lifetime.close();
        true
    } else {
        ready.lifetime.cancel();
        false
    }
}

async fn serve_one(
    state: &std::sync::Arc<koru_store_api::AppState>,
    ready: &mut super::live::session::AttachmentReady,
) -> Result<HolderProgress> {
    let bytes = tokio::time::timeout(IDLE, ready.transport.recv_frame())
        .await
        .map_err(|_| invalid())?
        .map_err(|_| invalid())?
        .ok_or_else(invalid)?;
    let Frame::Want(pair) = Frame::decode(&bytes)? else {
        return Err(invalid());
    };
    let size = match send_part(state, ready, &pair, SendPart::Header).await {
        Ok(size) => size,
        Err(_) => {
            tokio::time::timeout(
                IDLE,
                ready.send_attachment_control(state, &Frame::Unavailable.encode()?),
            )
            .await
            .map_err(|_| invalid())??;
            return Ok(HolderProgress::new(0));
        }
    };
    let mut progress = HolderProgress::new(size);
    while progress.sent < size {
        let offset = progress.sent;
        let length = (size - offset).min(CHUNK_LIMIT as u64) as usize;
        send_part(state, ready, &pair, SendPart::Chunk { offset, length })
            .await
            .inspect_err(|error| {
                tracing::debug!(offset, size, code=?error.code(), "attachment holder data stopped");
                #[cfg(test)]
                if size >= 100 * 1024 * 1024 {
                    eprintln!(
                        "Attach holder stopped at {offset}/{size}, code={:?}",
                        error.code()
                    );
                }
            })?;
        progress.sent += length as u64;
        progress.drain(&mut ready.transport)?;
        tokio::time::sleep(PACE).await;
    }
    send_part(state, ready, &pair, SendPart::Done).await?;
    Ok(progress)
}

async fn send_part(
    state: &std::sync::Arc<koru_store_api::AppState>,
    ready: &super::live::session::AttachmentReady,
    pair: &Pair,
    part: SendPart,
) -> Result<u64> {
    use koru_store_core::scoped_content::{AccessFence, Carrier, Ceiling, Context, Target};
    use koru_store_core::shared_blobs::{BlobRequest, BlobValue};

    let target = Target {
        workspace: ready.workspace,
        resource: pair.document,
        genesis: ready.genesis,
    };
    let context = Context {
        target,
        actor: ready.read.actor().clone(),
        generation: ready.read.generation(),
        ceiling: Ceiling::Read,
        carrier: Carrier::Collaborator {
            endpoint_id: ready.peer_endpoint,
        },
        fence: AccessFence::default(),
    };
    let request = match part {
        SendPart::Chunk { offset, length } => BlobRequest::Range { offset, length },
        _ => BlobRequest::Presence,
    };
    tokio::time::timeout(IDLE, async {
        loop {
            let state_for_read = state.clone();
            let authority = ready.authority.clone();
            let hash = pair.hash.clone();
            let context = context.clone();
            let prepared = tokio::task::spawn_blocking(move || {
                let objects = state_for_read.shared_blob_objects().ok_or_else(invalid)?;
                let read = {
                    let mut store = state_for_read.store.lock().map_err(|_| invalid())?;
                    store.prepare_shared_blob(target, context, hash, request, authority.as_ref())?
                };
                Ok::<_, Error>(read.read(
                    objects.as_ref(),
                    &crate::daemon::shared_blobs::KoruReferences,
                ))
            })
            .await
            .map_err(|_| invalid())?;
            let prepared = match prepared {
                Err(error) if error.code() == Code::IdempotencyConflict => {
                    tokio::task::yield_now().await;
                    continue;
                }
                result => result?,
            };
            let (size, bytes) = match prepared.encode_attachment_frame(|size, value| {
                let frame = match (part, value) {
                    (
                        SendPart::Header,
                        BlobValue::Presence {
                            available: true, ..
                        },
                    ) => Frame::Header {
                        pair: pair.clone(),
                        transfer: TRANSFER,
                        size,
                    },
                    (
                        SendPart::Chunk { offset, length },
                        BlobValue::Range {
                            offset: actual,
                            bytes: Some(bytes),
                            ..
                        },
                    ) if offset == *actual && bytes.len() == length => Frame::Chunk {
                        transfer: TRANSFER,
                        offset,
                        bytes: bytes.clone(),
                    },
                    (
                        SendPart::Done,
                        BlobValue::Presence {
                            available: true, ..
                        },
                    ) => Frame::Done { transfer: TRANSFER },
                    _ => return Err(Error::bare(Code::Forbidden)),
                };
                Ok((size, frame.encode()?))
            }) {
                Err(error) if error.code() == Code::IdempotencyConflict => {
                    tokio::task::yield_now().await;
                    continue;
                }
                result => result?,
            };
            let reserved = ready
                .transport
                .frame_sender()
                .reserve_frame(&bytes)
                .await
                .map_err(|_| invalid())?;
            let state_for_publish = state.clone();
            let authority = ready.authority.clone();
            let read = ready.read.clone();
            let published = tokio::task::spawn_blocking(move || {
                let mut store = state_for_publish.store.lock().map_err(|_| invalid())?;
                let mut reserved = Some(reserved);
                store.publish_peer_attachment(&read, prepared, authority.as_ref(), &mut || {
                    reserved
                        .take()
                        .ok_or_else(invalid)?
                        .publish()
                        .map_err(|_| invalid())
                })
            })
            .await
            .map_err(|_| invalid())?;
            match published {
                Err(error) if error.code() == Code::IdempotencyConflict => {
                    tokio::task::yield_now().await
                }
                result => return result.map(|()| size),
            }
        }
    })
    .await
    .map_err(|_| invalid())?
}

#[derive(Debug)]
enum FetchError {
    Missing,
    Held(budget::Held),
    Failed(Error),
}

impl From<Error> for FetchError {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

/// One request and one complete response on the authenticated stream.
/// A success finishes sending only after the verified Store transaction.
async fn receive_one(
    state: std::sync::Arc<koru_store_api::AppState>,
    mut ready: super::live::session::AttachmentReady,
    pair: Pair,
    background: bool,
    budget: budget::Budget,
    report: impl Fn(u64, u64) + Send + Sync,
) -> std::result::Result<(bool, u64), FetchError> {
    let deadline = Instant::now() + TOTAL;
    let result = tokio::time::timeout_at(
        deadline,
        receive_transfer(&state, &mut ready, pair, background, budget, report),
    )
    .await;
    match result {
        Ok(Ok(installed)) => {
            ready.transport.finish();
            ready.lifetime.close();
            Ok(installed)
        }
        Ok(Err(FetchError::Missing)) => {
            if matches!(
                tokio::time::timeout_at(deadline, receive_frame(&mut ready)).await,
                Ok(Ok(None))
            ) {
                ready.transport.finish();
                ready.lifetime.close();
                Err(FetchError::Missing)
            } else {
                ready.lifetime.cancel();
                Err(invalid().into())
            }
        }
        Ok(Err(error)) => {
            ready.lifetime.cancel();
            Err(error)
        }
        Err(_) => {
            ready.lifetime.cancel();
            Err(invalid().into())
        }
    }
}

async fn receive_transfer(
    state: &std::sync::Arc<koru_store_api::AppState>,
    ready: &mut super::live::session::AttachmentReady,
    pair: Pair,
    background: bool,
    budget: budget::Budget,
    report: impl Fn(u64, u64) + Send + Sync,
) -> std::result::Result<(bool, u64), FetchError> {
    use koru_store_core::ports::BlobStore;

    tokio::time::timeout(
        IDLE,
        ready.send_attachment_control(state, &Frame::Want(pair.clone()).encode()?),
    )
    .await
    .map_err(|_| invalid())??;
    let header = receive_frame(ready).await?.ok_or_else(invalid)?;
    let (transfer, size) = match header {
        Frame::Header {
            pair: received,
            transfer,
            size,
        } if received == pair => (transfer, size),
        Frame::Unavailable => return Err(FetchError::Missing),
        _ => return Err(invalid().into()),
    };
    let target = koru_store_core::scoped_content::Target {
        workspace: ready.workspace,
        resource: pair.document,
        genesis: ready.genesis,
    };
    let context = attachment_context(ready, target);
    let state_for_stage = state.clone();
    let authority = ready.authority.clone();
    let hash = pair.hash.clone();
    let context_for_stage = context.clone();
    let (mut receive, reservation) = tokio::task::spawn_blocking(move || {
        let (prepared, objects) = {
            let mut store = state_for_stage.store.lock().map_err(|_| invalid())?;
            let prepared = store.prepare_attachment_receive(
                target,
                context_for_stage,
                hash.clone(),
                authority.as_ref(),
            )?;
            (
                prepared,
                store.attachment_receive_objects(target.workspace)?,
            )
        };
        let reservation = budget
            .reserve(
                target.workspace,
                Pair {
                    document: target.resource,
                    hash: hash.clone(),
                },
                size,
                background,
                || {
                    let complete = state_for_stage
                        .store
                        .lock()
                        .map_err(|_| invalid())?
                        .attachment_downloaded_bytes(target.workspace)?;
                    Ok((complete, objects.available_attachment_space()?))
                },
            )
            .map_err(FetchError::Held)?;
        let stage =
            objects.stage_shared_attachment(target.workspace, target.resource, hash, size)?;
        let receive = prepared.start_attachment_receive(
            size,
            stage,
            &crate::daemon::shared_blobs::KoruReferences,
        )?;
        Ok::<_, FetchError>((receive, std::sync::Arc::new(reservation)))
    })
    .await
    .map_err(|_| invalid())??;

    report(0, size);
    let mut progress = ReceiveProgress::new(Instant::now());
    let mut received_bytes = 0;
    loop {
        let next = receive_frame(ready).await.inspect_err(|error| {
            tracing::debug!(received_bytes, size, code=?error.code(), "attachment receiver data stopped");
            #[cfg(test)]
            if size >= 100 * 1024 * 1024 {
                eprintln!("Attach receiver stopped at {received_bytes}/{size}, code={:?}", error.code());
            }
        })?;
        match next.ok_or_else(invalid)? {
            Frame::Chunk {
                transfer: frame_id,
                offset,
                bytes,
            } if frame_id == transfer => {
                let len = bytes.len() as u64;
                receive = tokio::task::spawn_blocking(move || receive.write(offset, &bytes))
                    .await
                    .map_err(|_| invalid())??;
                received_bytes = offset + len;
                reservation.written(received_bytes);
                report(received_bytes, size);
                if progress.advance(received_bytes, size, Instant::now()) {
                    let frame = Frame::Progress {
                        transfer,
                        staged: received_bytes,
                    }
                    .encode()?;
                    tokio::time::timeout(IDLE, ready.send_attachment_control(state, &frame))
                        .await
                        .map_err(|_| invalid())??;
                }
            }
            Frame::Done { transfer: frame_id } if frame_id == transfer => break,
            _ => return Err(invalid().into()),
        }
    }
    if receive_frame(ready).await?.is_some() {
        return Err(invalid().into());
    }
    let receipt = tokio::task::spawn_blocking(move || receive.finish())
        .await
        .map_err(|_| invalid())??;
    let installed = commit_receive(state, ready, pair, context, receipt, reservation).await?;
    Ok((installed, size))
}

async fn receive_frame(ready: &mut super::live::session::AttachmentReady) -> Result<Option<Frame>> {
    tokio::time::timeout(IDLE, ready.transport.recv_frame())
        .await
        .map_err(|_| invalid())?
        .map_err(|_| invalid())?
        .map(|bytes| Frame::decode(&bytes))
        .transpose()
}

fn attachment_context(
    ready: &super::live::session::AttachmentReady,
    target: koru_store_core::scoped_content::Target,
) -> koru_store_core::scoped_content::Context {
    use koru_store_core::scoped_content::{AccessFence, Carrier, Ceiling, Context};
    Context {
        target,
        actor: ready.read.actor().clone(),
        generation: ready.read.generation(),
        ceiling: Ceiling::Read,
        carrier: Carrier::Collaborator {
            endpoint_id: ready.peer_endpoint,
        },
        fence: AccessFence::default(),
    }
}

async fn commit_receive(
    state: &std::sync::Arc<koru_store_api::AppState>,
    ready: &super::live::session::AttachmentReady,
    pair: Pair,
    context: koru_store_core::scoped_content::Context,
    mut receipt: koru_store_core::shared_blobs::ReceivedAttachment,
    reservation: std::sync::Arc<budget::Reservation>,
) -> Result<bool> {
    tokio::time::timeout(IDLE, async {
        loop {
            let host = state.clone();
            let authority = ready.authority.clone();
            let read = ready.read.clone();
            let context = context.clone();
            let hash = pair.hash.clone();
            let reservation = reservation.clone();
            let (answer, held) = tokio::task::spawn_blocking(move || {
                let attempt = || {
                    host.store
                        .lock()
                        .map_err(|_| invalid())?
                        .commit_received_attachment(
                            &read,
                            &receipt,
                            authority.as_ref(),
                            koru_store_core::Timestamp::now(),
                        )
                };
                let result = reservation.publish(attempt);
                if !result
                    .as_ref()
                    .is_err_and(|error| error.code() == Code::IdempotencyConflict)
                {
                    return Ok::<_, Error>((Some(result), receipt));
                }
                let replacement = host
                    .store
                    .lock()
                    .map_err(|_| invalid())?
                    .prepare_attachment_receive(
                        context.target,
                        context,
                        hash,
                        authority.as_ref(),
                    )?;
                replacement.refresh_received_reference(
                    &mut receipt,
                    &crate::daemon::shared_blobs::KoruReferences,
                )?;
                Ok((None, receipt))
            })
            .await
            .map_err(|_| invalid())??;
            if let Some(answer) = answer {
                return answer;
            }
            receipt = held;
            tokio::task::yield_now().await;
        }
    })
    .await
    .map_err(|_| invalid())?
}
