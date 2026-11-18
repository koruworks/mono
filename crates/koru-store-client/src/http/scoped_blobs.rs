// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_wire::scoped_blobs::*;
use std::io::Read;

fn protocol() -> Error {
    Error::new(
        Code::ApiVersionUnsupported,
        "Store did not confirm the exact scoped blob response",
    )
}

pub(super) trait ScopedBody: Read {
    fn scoped_headers(&self) -> &reqwest::header::HeaderMap;
    fn scoped_length(&self) -> Option<u64>;
}
impl ScopedBody for reqwest::blocking::Response {
    fn scoped_headers(&self) -> &reqwest::header::HeaderMap {
        self.headers()
    }
    fn scoped_length(&self) -> Option<u64> {
        self.content_length()
    }
}

pub(super) fn read_scoped_body(
    response: &mut impl ScopedBody,
    resource: DocumentId,
    hash: &BlobHash,
    content_type: &str,
    limit: usize,
) -> Result<Vec<u8>> {
    let headers = response.scoped_headers();
    let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
    if text(SCOPED_BLOB_VERSION_HEADER) != Some(SCOPED_BLOB_VERSION)
        || text(SCOPED_BLOB_RESOURCE_HEADER) != Some(resource.to_storage().as_str())
        || text(SCOPED_BLOB_HASH_HEADER) != Some(hash.as_str())
        || !text("content-type").is_some_and(|value| {
            value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case(content_type)
        })
    {
        return Err(protocol());
    }
    if response
        .scoped_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(Error::bare(Code::PayloadTooLarge));
    }
    // Header validation above precedes even construction of the output Vec.
    // Content-Length is advisory; detect one extra byte on a bounded stream.
    let mut bytes = Vec::new();
    response
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::new(Code::StorageFailed, "scoped blob response interrupted"))?;
    if bytes.len() > limit {
        return Err(Error::bare(Code::PayloadTooLarge));
    }
    Ok(bytes)
}

impl Client {
    /// Queue or upgrade one exact authorized attachment demand.
    pub fn request_attachment(
        &self,
        scope: &koru_store_wire::AttachmentScope,
        demand: koru_store_wire::AttachmentDemand,
    ) -> Result<koru_store_wire::AttachmentStatusUpdate> {
        let body = koru_store_wire::RequestAttachment {
            scope: scope.clone(),
            demand,
        };
        let update: koru_store_wire::AttachmentStatusUpdate =
            self.post("/v1/shared-attachments/request", &body)?;
        if update.scope != *scope {
            return Err(protocol());
        }
        Ok(update)
    }

    /// Wait on a worker for a scoped status change or bounded idle reply.
    pub fn wait_attachment_status(
        &self,
        scope: &koru_store_wire::AttachmentScope,
        after: koru_store_wire::AttachmentRevision,
    ) -> Result<koru_store_wire::AttachmentStatusUpdate> {
        let body = koru_store_wire::WaitAttachmentStatus {
            scope: scope.clone(),
            after,
        };
        let update: koru_store_wire::AttachmentStatusUpdate =
            self.post("/v1/shared-attachments/status", &body)?;
        if update.scope != *scope {
            return Err(protocol());
        }
        Ok(update)
    }

    /// Observe a bounded set of exact pairs in one status wait. Since a
    /// one-pair long poll can take eight seconds, the host must send its
    /// whole visible watch set instead of serializing waits.
    pub fn wait_attachment_status_batch(
        &self,
        watches: &[koru_store_wire::WaitAttachmentStatus],
    ) -> Result<Vec<koru_store_wire::AttachmentStatusUpdate>> {
        use std::collections::HashMap;
        use std::io::Read;
        const MAX_WATCHES: usize = koru_store_wire::MAX_ATTACHMENT_STATUS_BATCH;
        const MAX_REPLY_BYTES: usize = 128 * 1024;
        if watches.is_empty() || watches.len() > MAX_WATCHES {
            return Err(Error::bare(Code::InvalidRequest));
        }
        let expected: HashMap<_, _> = watches
            .iter()
            .map(|watch| (watch.scope.clone(), watch.after))
            .collect();
        if expected.len() != watches.len() {
            return Err(Error::bare(Code::InvalidRequest));
        }
        let response = self.send_with_retry(|discovery| {
            self.http
                .post(format!(
                    "{}/v1/shared-attachments/status-batch",
                    discovery.base_url()
                ))
                .bearer_auth(&discovery.token)
                .json(&watches)
        })?;
        let mut response = self.check(response)?;
        let mut bytes = Vec::new();
        response
            .by_ref()
            .take(MAX_REPLY_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| protocol())?;
        if bytes.len() > MAX_REPLY_BYTES {
            return Err(protocol());
        }
        let updates: Vec<koru_store_wire::AttachmentStatusUpdate> =
            serde_json::from_slice(&bytes).map_err(|_| protocol())?;
        verify_status_batch(expected, &updates)?;
        Ok(updates)
    }

    /// Read only a sealed eligible hash in this exact shared Content resource.
    /// Positive response negotiation fails closed against older Store builds.
    pub fn shared_blob_presence(
        &self,
        workspace: WorkspaceId,
        resource: DocumentId,
        hash: &BlobHash,
    ) -> Result<bool> {
        koru_store_core::shared_blobs::canonical_hash(hash.as_str())?;
        let query = ScopedBlobQuery::presence(resource);
        let response = self.send_with_retry(|discovery| {
            self.http
                .get(format!(
                    "{}/v1/workspaces/{}/blobs/{}",
                    discovery.base_url(),
                    workspace.to_storage(),
                    hash.as_str()
                ))
                .bearer_auth(&discovery.token)
                .query(&query)
        })?;
        let mut response = self.check(response)?;
        let bytes = read_scoped_body(
            &mut response,
            resource,
            hash,
            "application/json",
            MAX_SHARED_BLOB_PRESENCE_REPLY_BYTES,
        )?;
        let value: SharedBlobPresence = serde_json::from_slice(&bytes).map_err(|_| protocol())?;
        if value.hash != *hash {
            return Err(protocol());
        }
        Ok(value.available)
    }

    /// Bounded local range, never hydration, MIME/size metadata or an integrity
    /// claim. A whole-object consumer verifies its final addressed checksum.
    pub fn shared_blob_range(
        &self,
        workspace: WorkspaceId,
        resource: DocumentId,
        hash: &BlobHash,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>> {
        koru_store_core::shared_blobs::canonical_hash(hash.as_str())?;
        if length > koru_store_core::shared_blobs::MAX_RANGE {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        if length == 0 || offset.checked_add(length as u64).is_none() {
            return Err(Error::bare(Code::InvalidRequest));
        }
        let query = ScopedBlobQuery::range(resource, offset, length);
        let response = self.send_with_retry(|discovery| {
            self.http
                .get(format!(
                    "{}/v1/workspaces/{}/blobs/{}",
                    discovery.base_url(),
                    workspace.to_storage(),
                    hash.as_str()
                ))
                .bearer_auth(&discovery.token)
                .query(&query)
        })?;
        let mut response = self.check(response)?;
        read_scoped_body(
            &mut response,
            resource,
            hash,
            "application/octet-stream",
            length,
        )
    }
}

#[cfg(test)]
mod tests;

fn verify_status_batch(
    mut expected: std::collections::HashMap<
        koru_store_wire::AttachmentScope,
        koru_store_wire::AttachmentRevision,
    >,
    updates: &[koru_store_wire::AttachmentStatusUpdate],
) -> Result<()> {
    for update in updates {
        let after = expected.remove(&update.scope).ok_or_else(protocol)?;
        if after.instance == update.revision.instance && update.revision.sequence <= after.sequence
        {
            return Err(protocol());
        }
    }
    Ok(())
}
