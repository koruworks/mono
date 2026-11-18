// SPDX-License-Identifier: MPL-2.0

//! Adapt the HTTP body to the bounded synchronous backup parser. A broken
//! connection cannot impersonate clean EOF, and there is one detached staging
//! operation regardless of the length of the selected local archive.

use std::io::{self, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::body::{Body, Bytes};
use futures_util::StreamExt;
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout_at};

const CHUNK: usize = 64 * 1024;
const IDLE: Duration = Duration::from_secs(30);
const TOTAL: Duration = koru_store_wire::ATTACHMENT_TRANSFER_LIFETIME;

enum Piece {
    Bytes(Bytes),
    End,
}

struct BodyReader {
    input: mpsc::Receiver<Piece>,
    current: Bytes,
    ended: bool,
    cancelled: Arc<AtomicBool>,
}

impl Read for BodyReader {
    fn read(&mut self, target: &mut [u8]) -> io::Result<usize> {
        if target.is_empty() {
            return Ok(0);
        }
        if self.cancelled.load(Ordering::Acquire) {
            return Err(broken_body());
        }
        while self.current.is_empty() && !self.ended {
            match self.input.blocking_recv() {
                Some(Piece::Bytes(bytes)) => self.current = bytes,
                Some(Piece::End) => self.ended = true,
                None => return Err(broken_body()),
            }
        }
        let read = self.current.len().min(target.len());
        target[..read].copy_from_slice(&self.current.split_to(read));
        Ok(read)
    }
}

fn broken_body() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "workspace backup upload was interrupted",
    )
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

use super::{ApiError, ApiResult, AppState, lock};
use koru_store_core::model::{Timestamp, Workspace};
use koru_store_core::service::DuplicateBundleIndex;
use koru_store_core::{Code, Error, ProfileId};

pub(super) async fn duplicate(
    state: Arc<AppState>,
    owner: ProfileId,
    body: Body,
) -> ApiResult<Workspace> {
    let slot = state
        .backup_import_slot
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            ApiError::new(
                Code::IdempotencyConflict,
                "a workspace backup is already being imported",
            )
        })?;
    let deadline = Instant::now() + TOTAL;
    let cancel = CancelOnDrop(Arc::new(AtomicBool::new(false)));
    let cancelled = cancel.0.clone();
    let (send, input) = mpsc::channel(2);
    let worker = tokio::task::spawn_blocking(move || -> ApiResult<Workspace> {
        let _slot = slot;
        let reader = BodyReader {
            input,
            current: Bytes::new(),
            ended: false,
            cancelled: cancelled.clone(),
        };
        let (stream, index) = koru_store_wire::bundle::stream::Reader::open(reader)?;
        let index = DuplicateBundleIndex::checked(index)?;
        let (attempt, stage) = lock(&state)?.prepare_bundle_duplicate(index, owner)?;
        let time = Timestamp::now();
        let staged = stage.stage(stream, time);
        let mut store = lock(&state)?;
        let result = staged.and_then(|staged| {
            if cancelled.load(Ordering::Acquire) || Instant::now() >= deadline {
                return Err(Error::new(
                    Code::StorageFailed,
                    "the backup import was interrupted",
                ));
            }
            store.finish_bundle_duplicate(&attempt, staged, time)
        });
        match result {
            Ok(workspace) => Ok(workspace),
            Err(error) => {
                store.discard_bundle_duplicate(attempt);
                Err(error.into())
            }
        }
    });

    // Bound both idle and total time. Empty HTTP data frames do not advance
    // the idle clock, and only actual body EOF sends the End marker.
    let mut pieces = body.into_data_stream();
    let mut idle = Instant::now() + IDLE;
    'body: loop {
        let part = timeout_at(deadline.min(idle), pieces.next())
            .await
            .map_err(expired)?;
        let Some(part) = part else {
            let _ = timeout_at(deadline.min(idle), send.send(Piece::End))
                .await
                .map_err(expired)?;
            break;
        };
        let mut bytes = part.map_err(|error| {
            ApiError::new(
                Code::InvalidRequest,
                format!("read workspace backup upload: {error}"),
            )
        })?;
        while !bytes.is_empty() {
            let piece = bytes.split_to(bytes.len().min(CHUNK));
            match timeout_at(deadline.min(idle), send.send(Piece::Bytes(piece)))
                .await
                .map_err(expired)?
            {
                Ok(()) => idle = Instant::now() + IDLE,
                Err(_) => break 'body,
            }
        }
    }
    drop(send);
    let result = timeout_at(deadline, worker)
        .await
        .map_err(expired)?
        .map_err(|error| {
            ApiError::new(
                Code::StorageFailed,
                format!("backup staging worker: {error}"),
            )
        })?;
    drop(cancel);
    result
}

fn expired(_: tokio::time::error::Elapsed) -> ApiError {
    ApiError::new(Code::StorageFailed, "the workspace backup import timed out")
}

#[cfg(test)]
mod tests;
