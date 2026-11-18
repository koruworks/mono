// SPDX-License-Identifier: MPL-2.0

use axum::{
    Json,
    extract::{Extension, State},
    http::{HeaderMap, HeaderValue, header},
    response::Response,
};
use koru_store_core::local_read_publication::OwnCopyBasisV1;
use koru_store_core::model::Scope;
use koru_store_core::shared_blobs::{BlobRequest, BlobValue};
use koru_store_core::{Code, Error, WorkspaceId};
use koru_store_wire::{
    ATTACHMENT_AUTHORITY_HEADER, ATTACHMENT_GENESIS_HEADER, ATTACHMENT_SIZE_HEADER,
    ATTACHMENT_WORKSPACE_HEADER, AttachmentScope, OWN_COPY_AUTHORITY, OwnCopyBlobRange,
};
use std::sync::Arc;

use super::invitations::{AttachmentStream, attachment_body, attachment_response};
use crate::{auth::Caller, error::ApiResult, state::AppState};

pub async fn range(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    headers: HeaderMap,
    Json(request): Json<OwnCopyBlobRange>,
) -> ApiResult<Response> {
    caller.require(Scope::ReadDocuments)?;
    let OwnCopyBlobRange {
        scope,
        offset,
        length,
    } = request;
    BlobRequest::Range { offset, length }.validate()?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    let value = service
        .own_copy_range(
            scope.clone(),
            Some(required_basis(&headers)?),
            offset,
            length,
        )
        .await?
        .map_err(|error| Error::bare(error.code()))?;
    let bytes = match value {
        BlobValue::Range {
            hash,
            offset: actual,
            bytes,
        } if hash == scope.hash && actual == offset => {
            bytes.ok_or_else(|| Error::bare(Code::BlobNotFound))?
        }
        _ => return Err(Error::bare(Code::CorruptState).into()),
    };
    if bytes.len() > length {
        return Err(Error::bare(Code::CorruptState).into());
    }
    let mut response = Response::new(axum::body::Body::from(bytes));
    mark(&mut response, scope.workspace)?;
    use koru_store_wire::scoped_blobs::*;
    let headers = response.headers_mut();
    for (name, value) in [
        (SCOPED_BLOB_VERSION_HEADER, SCOPED_BLOB_VERSION.to_owned()),
        (SCOPED_BLOB_RESOURCE_HEADER, scope.document.to_storage()),
        (SCOPED_BLOB_HASH_HEADER, scope.hash.to_string()),
        (ATTACHMENT_GENESIS_HEADER, scope.genesis.key()),
    ] {
        headers.insert(
            name,
            HeaderValue::from_str(&value).map_err(|_| Error::bare(Code::Internal))?,
        );
    }
    Ok(response)
}

pub async fn stream(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    headers: HeaderMap,
    Json(scope): Json<AttachmentScope>,
) -> ApiResult<Response> {
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    let stream = service
        .own_copy_stream(scope.clone(), Some(required_basis(&headers)?))
        .await?;
    let mut response = attachment_response(stream, &scope)?;
    mark(&mut response, scope.workspace)?;
    Ok(response)
}

pub(crate) fn bundle_response(
    workspace: WorkspaceId,
    stream: AttachmentStream,
) -> ApiResult<Response> {
    let mut response = Response::new(attachment_body(stream.pieces));
    mark(&mut response, workspace)?;
    let size =
        HeaderValue::from_str(&stream.size.to_string()).map_err(|_| Error::bare(Code::Internal))?;
    response.headers_mut().insert(ATTACHMENT_SIZE_HEADER, size);
    Ok(response)
}

fn mark(response: &mut Response, workspace: WorkspaceId) -> ApiResult<()> {
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(
        ATTACHMENT_AUTHORITY_HEADER,
        HeaderValue::from_static(OWN_COPY_AUTHORITY),
    );
    headers.insert(
        ATTACHMENT_WORKSPACE_HEADER,
        HeaderValue::from_str(&workspace.to_storage()).map_err(|_| Error::bare(Code::Internal))?,
    );
    Ok(())
}

fn required_basis(headers: &HeaderMap) -> ApiResult<OwnCopyBasisV1> {
    expected_basis(headers)?.ok_or_else(|| Error::bare(Code::InvalidRequest).into())
}

pub(crate) fn expected_basis(headers: &HeaderMap) -> ApiResult<Option<OwnCopyBasisV1>> {
    let mut values = headers
        .get_all(koru_store_wire::OWN_COPY_BASIS_HEADER)
        .iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    let parsed = value
        .to_str()
        .ok()
        .and_then(OwnCopyBasisV1::parse_key)
        .ok_or_else(|| Error::bare(Code::InvalidRequest))?;
    if values.next().is_some() {
        return Err(Error::bare(Code::InvalidRequest).into());
    }
    Ok(Some(parsed))
}

#[cfg(test)]
mod tests;
