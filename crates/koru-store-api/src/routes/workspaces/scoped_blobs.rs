// SPDX-License-Identifier: MPL-2.0

use crate::{error::ApiError, state::AppState};
use axum::response::{IntoResponse, Response};
use koru_store_core::shared_blobs::{BlobRequest, BlobValue, MAX_RANGE};
use koru_store_core::{BlobHash, Code, DocumentId, Error, Result, WorkspaceId};
use koru_store_wire::scoped_blobs::*;
use koru_store_wire::{ScopedBlobMode, ScopedBlobQuery, SharedBlobPresence};
use std::{future::Future, pin::Pin, sync::Arc};

/// Outer failure is authority/worker admission. Inner result is an object
/// observation already handed to ONE reserved response slot under its final gate.
pub type ScopedBlobFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Result<BlobValue>>> + Send + 'a>>;
pub trait ScopedBlobService: Send + Sync {
    fn read(
        &self,
        workspace: WorkspaceId,
        resource: DocumentId,
        hash: BlobHash,
        request: BlobRequest,
    ) -> ScopedBlobFuture<'_>;
}

fn invalid() -> Error {
    Error::new(Code::InvalidRequest, "invalid scoped blob query")
}

pub(super) fn request(query: ScopedBlobQuery) -> Result<Option<(DocumentId, BlobRequest)>> {
    match (query.resource, query.mode, query.offset, query.length) {
        (None, None, None, None) => Ok(None),
        (Some(resource), Some(ScopedBlobMode::Presence), None, None)
            if !resource.as_uuid().is_nil() =>
        {
            Ok(Some((resource, BlobRequest::Presence)))
        }
        (Some(resource), Some(ScopedBlobMode::Range), Some(offset), Some(length))
            if !resource.as_uuid().is_nil() =>
        {
            if length > MAX_RANGE {
                return Err(Error::bare(Code::PayloadTooLarge));
            }
            if length == 0 || offset.checked_add(length as u64).is_none() {
                return Err(invalid());
            }
            Ok(Some((resource, BlobRequest::Range { offset, length })))
        }
        _ => Err(invalid()),
    }
}

pub(super) async fn read(
    state: &Arc<AppState>,
    workspace: WorkspaceId,
    resource: DocumentId,
    hash: BlobHash,
    request: BlobRequest,
) -> std::result::Result<Response, ApiError> {
    let service = state
        .scoped_blob_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    let observation = service
        .read(workspace, resource, hash.clone(), request)
        .await?;
    // This error was delivered inside the authorized reserved slot. Preserve
    // its code, but never expose an object-medium path or private origin.
    let value =
        observation.map_err(|error| Error::new(error.code(), "scoped blob read unavailable"))?;
    let mut response = match (request, value) {
        (
            BlobRequest::Presence,
            BlobValue::Presence {
                hash: observed,
                available,
            },
        ) if observed == hash => axum::Json(SharedBlobPresence {
            hash: hash.clone(),
            available,
        })
        .into_response(),
        (
            BlobRequest::Range { offset, length },
            BlobValue::Range {
                hash: observed,
                offset: actual,
                bytes,
            },
        ) if observed == hash && actual == offset => {
            let bytes = bytes.ok_or_else(|| Error::bare(Code::BlobNotFound))?;
            if bytes.len() > length {
                return Err(Error::bare(Code::CorruptState).into());
            }
            (
                [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
                bytes,
            )
                .into_response()
        }
        _ => return Err(Error::bare(Code::CorruptState).into()),
    };
    let headers = response.headers_mut();
    headers.insert(
        SCOPED_BLOB_VERSION_HEADER,
        axum::http::HeaderValue::from_static(SCOPED_BLOB_VERSION),
    );
    headers.insert(
        SCOPED_BLOB_RESOURCE_HEADER,
        resource
            .to_storage()
            .parse()
            .map_err(|_| Error::bare(Code::Internal))?,
    );
    headers.insert(
        SCOPED_BLOB_HASH_HEADER,
        hash.as_str()
            .parse()
            .map_err(|_| Error::bare(Code::Internal))?,
    );
    Ok(response)
}

#[cfg(test)]
mod tests;
