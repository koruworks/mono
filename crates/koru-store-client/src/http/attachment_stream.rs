// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::local_read_publication::OwnCopyBasisV1;
use koru_store_wire::scoped_blobs::*;
use koru_store_wire::{
    ATTACHMENT_AUTHORITY_HEADER, ATTACHMENT_GENESIS_HEADER, ATTACHMENT_SIZE_HEADER,
    ATTACHMENT_TRANSFER_LIFETIME, ATTACHMENT_WORKSPACE_HEADER, AttachmentScope,
};
use std::io::{Read, Write};

const BUFFER: usize = 64 * 1024;

fn protocol() -> Error {
    Error::new(
        Code::ApiVersionUnsupported,
        "Store did not confirm the guarded attachment stream",
    )
}

impl Client {
    /// Write to caller-owned staging. Success includes exact scope, complete
    /// checksum and the Store's original-authority end of stream.
    pub fn write_shared_attachment(
        &self,
        scope: &AttachmentScope,
        target: &mut impl Write,
    ) -> Result<u64> {
        self.write_attachment_from(scope, target, "/v1/shared-attachments/stream", None, None)
    }

    pub(super) fn write_attachment_from(
        &self,
        scope: &AttachmentScope,
        target: &mut impl Write,
        route: &str,
        authority: Option<&str>,
        expected: Option<&OwnCopyBasisV1>,
    ) -> Result<u64> {
        koru_store_core::shared_blobs::canonical_hash(scope.hash.as_str())?;
        // An ambiguous pre-header failure may follow an already-authorized
        // fetch. Starting a fresh request would adopt a new membership.
        let response =
            self.send_with_retry_policy(RetryPolicy::AuthenticationOnly, |discovery| {
                let mut request = self
                    .http
                    .post(format!("{}{route}", discovery.base_url()))
                    .bearer_auth(&discovery.token)
                    .timeout(ATTACHMENT_TRANSFER_LIFETIME)
                    .json(scope);
                if let Some(expected) = expected {
                    request =
                        request.header(koru_store_wire::OWN_COPY_BASIS_HEADER, expected.key());
                }
                request
            })?;
        let mut response = self.check(response)?;
        let headers = response.headers();
        let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
        if text(ATTACHMENT_AUTHORITY_HEADER) != authority
            || text("content-type") != Some("application/octet-stream")
            || headers.contains_key(reqwest::header::CONTENT_LENGTH)
            || text(SCOPED_BLOB_VERSION_HEADER) != Some(SCOPED_BLOB_VERSION)
            || text(SCOPED_BLOB_RESOURCE_HEADER) != Some(scope.document.to_storage().as_str())
            || text(SCOPED_BLOB_HASH_HEADER) != Some(scope.hash.as_str())
            || text(ATTACHMENT_WORKSPACE_HEADER) != Some(scope.workspace.to_storage().as_str())
            || text(ATTACHMENT_GENESIS_HEADER) != Some(scope.genesis.key().as_str())
        {
            return Err(protocol());
        }
        let size: u64 = text(ATTACHMENT_SIZE_HEADER)
            .and_then(|value| value.parse().ok())
            .ok_or_else(protocol)?;
        if size > koru_store_core::ports::BLOB_UPLOAD_BODY_LIMIT {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        write_complete(&mut response, target, size, &scope.hash)
    }
}

fn write_complete(
    input: &mut impl Read,
    output: &mut impl Write,
    expected: u64,
    hash: &BlobHash,
) -> Result<u64> {
    let mut bytes = [0; BUFFER];
    let mut written = 0u64;
    let mut digest = blake3::Hasher::new();
    loop {
        let count = input
            .read(&mut bytes)
            .map_err(|_| Error::bare(Code::StorageFailed))?;
        if count == 0 {
            break;
        }
        written = written
            .checked_add(count as u64)
            .filter(|size| *size <= expected)
            .ok_or_else(|| Error::bare(Code::BlobChecksumMismatch))?;
        output
            .write_all(&bytes[..count])
            .map_err(|_| Error::bare(Code::StorageFailed))?;
        digest.update(&bytes[..count]);
    }
    if written != expected || digest.finalize().to_hex().as_str() != hash.digest() {
        return Err(Error::bare(Code::BlobChecksumMismatch));
    }
    Ok(written)
}

#[cfg(test)]
mod tests;
