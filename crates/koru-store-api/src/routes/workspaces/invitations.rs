// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::ids::AdmissionInvitationId;
use koru_store_core::local_read_publication::OwnCopyBasisV1;
use koru_store_wire::{
    CommitInvitation, PrepareInvitation, PreparedInvitation, WorkspaceInvitation,
};
use std::{future::Future, pin::Pin};

pub type InvitationFuture<'a, T> =
    Pin<Box<dyn Future<Output = koru_store_core::Result<T>> + Send + 'a>>;
/// A response is complete only after the original Store permit publishes End.
pub struct AttachmentStream {
    pub size: u64,
    pub pieces: tokio::sync::mpsc::Receiver<koru_store_core::Result<AttachmentStreamPiece>>,
}

pub enum AttachmentStreamPiece {
    Bytes(Vec<u8>),
    End,
}

pub trait InvitationService: Send + Sync {
    fn own_copy_range(
        &self,
        _: koru_store_wire::AttachmentScope,
        _: Option<OwnCopyBasisV1>,
        _: u64,
        _: usize,
    ) -> InvitationFuture<'_, koru_store_core::Result<koru_store_core::shared_blobs::BlobValue>>
    {
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }

    fn own_copy_stream(
        &self,
        _: koru_store_wire::AttachmentScope,
        _: Option<OwnCopyBasisV1>,
    ) -> InvitationFuture<'_, AttachmentStream> {
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }

    fn own_copy_export(
        &self,
        _: WorkspaceId,
        _: Option<OwnCopyBasisV1>,
    ) -> InvitationFuture<'_, AttachmentStream> {
        Box::pin(async { Err(koru_store_core::shared_local::Refused::Export.error()) })
    }

    fn shared_reading(
        &self,
        _: koru_store_wire::AttachmentScope,
    ) -> InvitationFuture<'_, koru_store_wire::readings::SharedReadingAnswer> {
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }

    fn begin_attachment_file(
        &self,
        _: WorkspaceId,
        _: koru_store_core::collaboration::FactId,
        _: koru_store_core::shared_blobs::AttachmentFileIntent,
        _: Option<koru_store_core::local_pending::LocalPublicationBasisV1>,
    ) -> InvitationFuture<'_, koru_store_core::shared_blobs::AttachmentUpload> {
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }

    fn finish_attachment_file(
        &self,
        _: koru_store_core::shared_blobs::VerifiedAttachmentUpload,
    ) -> InvitationFuture<'_, koru_store_wire::CreatedAttachmentFile> {
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }

    fn copy_attachment(&self, _: koru_store_wire::CopyAttachment) -> InvitationFuture<'_, Blob> {
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }

    fn begin_attachment_upload(
        &self,
        _: koru_store_wire::AttachmentTarget,
        _: Option<koru_store_core::local_pending::LocalPublicationBasisV1>,
    ) -> InvitationFuture<'_, koru_store_core::shared_blobs::AttachmentUpload> {
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
    fn finish_attachment_upload(
        &self,
        _: koru_store_core::shared_blobs::VerifiedAttachmentUpload,
        _: String,
        _: Option<String>,
    ) -> InvitationFuture<'_, Blob> {
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }

    fn stream_attachment(
        &self,
        _: koru_store_wire::AttachmentScope,
    ) -> InvitationFuture<'_, AttachmentStream> {
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }

    /// Explicit daemon-owned registration task, after providers and dispatcher.
    fn start_listener(&self) -> Option<tokio::task::JoinHandle<()>> {
        None
    }
    fn stop_listener(&self) {}
    fn request_attachment(
        &self,
        _: koru_store_wire::RequestAttachment,
    ) -> InvitationFuture<'_, koru_store_wire::AttachmentStatusUpdate> {
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
    fn wait_attachment_status(
        &self,
        _: koru_store_wire::WaitAttachmentStatus,
    ) -> InvitationFuture<'_, koru_store_wire::AttachmentStatusUpdate> {
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
    fn wait_attachment_status_batch(
        &self,
        _: Vec<koru_store_wire::WaitAttachmentStatus>,
    ) -> InvitationFuture<'_, Vec<koru_store_wire::AttachmentStatusUpdate>> {
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
    fn prepare(
        &self,
        workspace: WorkspaceId,
        request: PrepareInvitation,
    ) -> InvitationFuture<'_, PreparedInvitation>;
    fn commit(
        &self,
        workspace: WorkspaceId,
        request: CommitInvitation,
    ) -> InvitationFuture<'_, WorkspaceInvitation>;
    fn read(
        &self,
        workspace: WorkspaceId,
        instance: AdmissionInvitationId,
    ) -> InvitationFuture<'_, WorkspaceInvitation>;
    /// How this device's work in `workspace` stands with the other members:
    /// the host owns the live sessions between members, so it is the one
    /// that knows. Only the workspace's current local member is answered; a
    /// host without live sessions refuses.
    fn delivery(
        &self,
        workspace: WorkspaceId,
    ) -> InvitationFuture<'_, koru_store_wire::WorkspaceDelivery> {
        let _ = workspace;
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
    /// Take this device offline in `workspace`, or bring it back: the host
    /// ends its sessions with the workspace's other members and opens none
    /// while it lasts. In memory only. Answered, like [`Self::delivery`],
    /// only to the current local member, with the delivery as it then
    /// stands; a host without live sessions refuses.
    fn set_working_offline(
        &self,
        workspace: WorkspaceId,
        offline: bool,
    ) -> InvitationFuture<'_, koru_store_wire::WorkspaceDelivery> {
        let _ = (workspace, offline);
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
}

pub async fn prepare(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(workspace): Path<WorkspaceId>,
    Json(request): Json<PrepareInvitation>,
) -> ApiResult<Json<PreparedInvitation>> {
    // The sharing scope, which no ordinary token holds: an invitation lets
    // another person in, and a cancellation is the same authority.
    caller.require(Scope::ManageSharing)?;
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.prepare(workspace, request).await?))
}
pub async fn commit(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(workspace): Path<WorkspaceId>,
    Json(request): Json<CommitInvitation>,
) -> ApiResult<Json<WorkspaceInvitation>> {
    caller.require(Scope::ManageSharing)?;
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.commit(workspace, request).await?))
}
pub async fn read(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path((workspace, instance)): Path<(WorkspaceId, AdmissionInvitationId)>,
) -> ApiResult<Json<WorkspaceInvitation>> {
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.read(workspace, instance).await?))
}

#[cfg(test)]
mod tests;

pub async fn request_attachment(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Json(request): Json<koru_store_wire::RequestAttachment>,
) -> ApiResult<Json<koru_store_wire::AttachmentStatusUpdate>> {
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.request_attachment(request).await?))
}

pub async fn wait_attachment_status(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Json(request): Json<koru_store_wire::WaitAttachmentStatus>,
) -> ApiResult<Json<koru_store_wire::AttachmentStatusUpdate>> {
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.wait_attachment_status(request).await?))
}

pub async fn wait_attachment_status_batch(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Json(request): Json<Vec<koru_store_wire::WaitAttachmentStatus>>,
) -> ApiResult<Json<Vec<koru_store_wire::AttachmentStatusUpdate>>> {
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.wait_attachment_status_batch(request).await?))
}

pub async fn stream_attachment(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Json(scope): Json<koru_store_wire::AttachmentScope>,
) -> ApiResult<axum::response::Response> {
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    let stream = service.stream_attachment(scope.clone()).await?;
    attachment_response(stream, &scope)
}

pub(super) fn attachment_response(
    stream: AttachmentStream,
    scope: &koru_store_wire::AttachmentScope,
) -> ApiResult<axum::response::Response> {
    use axum::http::{HeaderValue, header};
    let mut response = axum::response::Response::new(attachment_body(stream.pieces));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    response.headers_mut().insert(
        koru_store_wire::ATTACHMENT_SIZE_HEADER,
        HeaderValue::from_str(&stream.size.to_string()).map_err(|_| Error::bare(Code::Internal))?,
    );
    use koru_store_wire::scoped_blobs::*;
    let expected = [
        (SCOPED_BLOB_VERSION_HEADER, SCOPED_BLOB_VERSION.to_owned()),
        (SCOPED_BLOB_RESOURCE_HEADER, scope.document.to_storage()),
        (SCOPED_BLOB_HASH_HEADER, scope.hash.to_string()),
        (
            koru_store_wire::ATTACHMENT_WORKSPACE_HEADER,
            scope.workspace.to_storage(),
        ),
        (
            koru_store_wire::ATTACHMENT_GENESIS_HEADER,
            scope.genesis.key(),
        ),
    ];
    for (name, value) in expected {
        response.headers_mut().insert(
            name,
            HeaderValue::from_str(&value).map_err(|_| Error::bare(Code::Internal))?,
        );
    }
    Ok(response)
}

pub(super) fn attachment_body(
    pieces: tokio::sync::mpsc::Receiver<koru_store_core::Result<AttachmentStreamPiece>>,
) -> axum::body::Body {
    let stream = futures_util::stream::unfold(Some(pieces), |pieces| async {
        let mut pieces = pieces?;
        match pieces.recv().await {
            Some(Ok(AttachmentStreamPiece::Bytes(bytes))) => {
                Some((Ok(axum::body::Bytes::from(bytes)), Some(pieces)))
            }
            Some(Ok(AttachmentStreamPiece::End)) => None,
            Some(Err(error)) => Some((Err(error), None)),
            None => Some((Err(Error::bare(Code::StorageFailed)), None)),
        }
    });
    // Avoid Content-Length: the HTTP body must require the guarded End, even
    // after the advertised number of bytes has reached the client.
    axum::body::Body::from_stream(stream)
}

fn expected_attachment_basis(
    headers: &axum::http::HeaderMap,
) -> Result<Option<koru_store_core::local_pending::LocalPublicationBasisV1>, Error> {
    let mut values = headers
        .get_all(koru_store_wire::ATTACHMENT_BASIS_HEADER)
        .iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    let bytes = value.as_bytes();
    if bytes.len() > koru_store_wire::MAX_ATTACHMENT_BASIS_HEADER || values.next().is_some() {
        return Err(Error::bare(Code::InvalidRequest));
    }
    serde_json::from_slice(bytes)
        .map(Some)
        .map_err(|_| Error::bare(Code::InvalidRequest))
}

pub async fn upload_attachment(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path((workspace, document)): Path<(WorkspaceId, DocumentId)>,
    headers: axum::http::HeaderMap,
    body: axum::body::Body,
) -> ApiResult<Json<Blob>> {
    caller.require(Scope::EditDocuments)?;
    let genesis = headers
        .get(koru_store_wire::ATTACHMENT_GENESIS_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(koru_store_core::collaboration::FactId::parse_key)
        .ok_or_else(|| Error::bare(Code::InvalidRequest))?;
    let mime = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let filename = headers
        .get("x-koru-filename")
        .and_then(|value| value.to_str().ok())
        .map(super::percent_decode);
    let target = koru_store_wire::AttachmentTarget {
        workspace,
        genesis,
        document,
    };
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    let stage = service
        .begin_attachment_upload(target, expected_attachment_basis(&headers)?)
        .await?;
    let complete = read_attachment_upload(stage, body).await?;
    Ok(Json(
        service
            .finish_attachment_upload(complete, mime, filename)
            .await?,
    ))
}

pub async fn copy_attachment(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Json(request): Json<koru_store_wire::CopyAttachment>,
) -> ApiResult<Json<Blob>> {
    caller.require(Scope::ReadDocuments)?;
    caller.require(Scope::EditDocuments)?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.copy_attachment(request).await?))
}

async fn read_attachment_upload(
    stage: koru_store_core::shared_blobs::AttachmentUpload,
    body: axum::body::Body,
) -> ApiResult<koru_store_core::shared_blobs::VerifiedAttachmentUpload> {
    use koru_store_core::shared_blobs::AttachmentUpload;
    tokio::time::timeout(
        koru_store_wire::ATTACHMENT_TRANSFER_LIFETIME,
        super::receive_upload(
            stage,
            body,
            koru_store_core::ports::BLOB_UPLOAD_BODY_LIMIT,
            AttachmentUpload::write,
            AttachmentUpload::finish,
        ),
    )
    .await
    .map_err(|_| Error::bare(Code::InvalidRequest))?
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachmentFilePlacement {
    parent: Option<DocumentId>,
    index: Option<usize>,
}

pub async fn create_attachment_file(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(workspace): Path<WorkspaceId>,
    Query(placement): Query<AttachmentFilePlacement>,
    headers: axum::http::HeaderMap,
    body: axum::body::Body,
) -> ApiResult<Json<koru_store_wire::CreatedAttachmentFile>> {
    caller.require(Scope::EditDocuments)?;
    let required = |name| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| Error::bare(Code::InvalidRequest))
    };
    let genesis = koru_store_core::collaboration::FactId::parse_key(required(
        koru_store_wire::ATTACHMENT_GENESIS_HEADER,
    )?)
    .ok_or_else(|| Error::bare(Code::InvalidRequest))?;
    let intent = koru_store_core::shared_blobs::AttachmentFileIntent {
        name: super::percent_decode(required("x-koru-filename")?),
        mime: headers
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned(),
        parent: placement.parent,
        index: placement.index,
        idempotency_key: required("idempotency-key")?.to_owned(),
    };
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    let stage = service
        .begin_attachment_file(
            workspace,
            genesis,
            intent,
            expected_attachment_basis(&headers)?,
        )
        .await?;
    let complete = read_attachment_upload(stage, body).await?;
    Ok(Json(service.finish_attachment_file(complete).await?))
}

pub async fn shared_reading(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Json(scope): Json<koru_store_wire::AttachmentScope>,
) -> ApiResult<Json<koru_store_wire::readings::SharedReadingAnswer>> {
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.shared_reading(scope).await?))
}
