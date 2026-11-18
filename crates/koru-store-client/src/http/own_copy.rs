// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::local_read_publication::OwnCopyBasisV1;
use koru_store_wire::{
    ATTACHMENT_AUTHORITY_HEADER, ATTACHMENT_GENESIS_HEADER, ATTACHMENT_SIZE_HEADER,
    ATTACHMENT_TRANSFER_LIFETIME, ATTACHMENT_WORKSPACE_HEADER, AttachmentScope, OWN_COPY_AUTHORITY,
    OwnCopyBlobRange,
};
use std::io::{Read, Write};

fn interrupted() -> Error {
    Error::bare(Code::StorageFailed)
}

fn wrong_response() -> Error {
    Error::bare(Code::ApiVersionUnsupported)
}

impl Client {
    /// Bounded, local-only preview of a former member's retained attachment.
    pub fn own_copy_blob_range(
        &self,
        scope: &AttachmentScope,
        basis: &OwnCopyBasisV1,
        offset: u64,
        length: usize,
    ) -> Result<Option<Vec<u8>>> {
        koru_store_core::shared_blobs::canonical_hash(scope.hash.as_str())?;
        koru_store_core::shared_blobs::BlobRequest::Range { offset, length }.validate()?;
        let request = OwnCopyBlobRange {
            scope: scope.clone(),
            offset,
            length,
        };
        let response =
            self.send_with_retry_policy(RetryPolicy::AuthenticationOnly, |discovery| {
                self.http
                    .post(format!(
                        "{}/v1/own-copy/attachment/range",
                        discovery.base_url()
                    ))
                    .bearer_auth(&discovery.token)
                    .header(koru_store_wire::OWN_COPY_BASIS_HEADER, basis.key())
                    .json(&request)
            })?;
        let mut response = match self.check(response) {
            Ok(response) => response,
            Err(error) if error.code() == Code::BlobNotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let headers = response.headers();
        let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
        if text(ATTACHMENT_AUTHORITY_HEADER) != Some(OWN_COPY_AUTHORITY)
            || text(ATTACHMENT_WORKSPACE_HEADER) != Some(scope.workspace.to_storage().as_str())
            || text(ATTACHMENT_GENESIS_HEADER) != Some(scope.genesis.key().as_str())
        {
            return Err(wrong_response());
        }
        super::scoped_blobs::read_scoped_body(
            &mut response,
            scope.document,
            &scope.hash,
            "application/octet-stream",
            length,
        )
        .map(Some)
    }

    pub fn write_own_copy_attachment(
        &self,
        scope: &AttachmentScope,
        basis: &OwnCopyBasisV1,
        target: &mut impl Write,
    ) -> Result<u64> {
        self.write_attachment_from(
            scope,
            target,
            "/v1/own-copy/attachment/stream",
            Some(OWN_COPY_AUTHORITY),
            Some(basis),
        )
    }

    /// Write to a caller-owned staging file. A complete authorized HTTP EOF
    /// and the exact advertised length are required before the caller publishes.
    pub fn write_own_copy_bundle(
        &self,
        workspace: WorkspaceId,
        basis: &OwnCopyBasisV1,
        target: &mut impl Write,
    ) -> Result<()> {
        let response =
            self.send_with_retry_policy(RetryPolicy::AuthenticationOnly, |discovery| {
                self.http
                    .post(format!(
                        "{}/v1/workspaces/{}/export",
                        discovery.base_url(),
                        workspace.to_storage()
                    ))
                    .bearer_auth(&discovery.token)
                    .header(koru_store_wire::OWN_COPY_BASIS_HEADER, basis.key())
                    .timeout(ATTACHMENT_TRANSFER_LIFETIME)
            })?;
        let mut response = self.check(response)?;
        let headers = response.headers();
        let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
        if text(ATTACHMENT_AUTHORITY_HEADER) != Some(OWN_COPY_AUTHORITY)
            || text(ATTACHMENT_WORKSPACE_HEADER) != Some(workspace.to_storage().as_str())
            || text("content-type") != Some("application/octet-stream")
            || headers.contains_key(reqwest::header::CONTENT_LENGTH)
        {
            return Err(wrong_response());
        }
        let size = text(ATTACHMENT_SIZE_HEADER)
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(wrong_response)?;
        write_bundle(&mut response, target, size)
    }
}

fn write_bundle(input: &mut impl Read, output: &mut impl Write, expected: u64) -> Result<()> {
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    let mut magic = [0u8; 4];
    input.read_exact(&mut magic).map_err(|_| interrupted())?;
    if &magic != koru_store_wire::bundle::MAGIC || expected < magic.len() as u64 {
        return Err(wrong_response());
    }
    output.write_all(&magic).map_err(|_| interrupted())?;
    total += magic.len() as u64;
    loop {
        let count = input.read(&mut buffer).map_err(|_| interrupted())?;
        if count == 0 {
            break;
        }
        total = total
            .checked_add(count as u64)
            .filter(|total| *total <= expected)
            .ok_or_else(wrong_response)?;
        output
            .write_all(&buffer[..count])
            .map_err(|_| interrupted())?;
    }
    if total == expected {
        Ok(())
    } else {
        Err(interrupted())
    }
}

#[cfg(test)]
mod tests;
