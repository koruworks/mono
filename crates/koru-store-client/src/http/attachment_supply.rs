// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::local_pending::LocalPublicationBasisV1;
use koru_store_wire::{ATTACHMENT_GENESIS_HEADER, ATTACHMENT_TRANSFER_LIFETIME, AttachmentTarget};

impl Client {
    /// Stream bytes as a current Writer of this exact shared document. The
    /// return value arrives after its association and local proof commit.
    pub fn upload_shared_attachment<F>(
        &self,
        target: AttachmentTarget,
        factory: F,
        mime: &str,
        filename: Option<&str>,
    ) -> Result<Blob>
    where
        F: Fn() -> Box<dyn std::io::Read + Send>,
    {
        self.upload_shared_attachment_request(target, factory, mime, filename, None)
    }

    pub fn upload_shared_attachment_with_basis<F>(
        &self,
        target: AttachmentTarget,
        factory: F,
        mime: &str,
        filename: Option<&str>,
        basis: &LocalPublicationBasisV1,
    ) -> Result<Blob>
    where
        F: Fn() -> Box<dyn std::io::Read + Send>,
    {
        self.upload_shared_attachment_request(target, factory, mime, filename, Some(basis))
    }

    fn upload_shared_attachment_request<F>(
        &self,
        target: AttachmentTarget,
        factory: F,
        mime: &str,
        filename: Option<&str>,
        basis: Option<&LocalPublicationBasisV1>,
    ) -> Result<Blob>
    where
        F: Fn() -> Box<dyn std::io::Read + Send>,
    {
        let basis = basis.map(serialize_attachment_basis).transpose()?;
        let filename = filename.map(percent_encode);
        let genesis = target.genesis.key();
        let response =
            self.send_with_retry_policy(RetryPolicy::AuthenticationOnly, |discovery| {
                let mut request = self
                    .http
                    .post(format!(
                        "{}/v1/workspaces/{}/documents/{}/shared-attachments",
                        discovery.base_url(),
                        target.workspace.to_storage(),
                        target.document.to_storage()
                    ))
                    .bearer_auth(&discovery.token)
                    .timeout(ATTACHMENT_TRANSFER_LIFETIME)
                    .header(ATTACHMENT_GENESIS_HEADER, &genesis)
                    .header(reqwest::header::CONTENT_TYPE, mime)
                    .body(reqwest::blocking::Body::new(factory()));
                if let Some(name) = &filename {
                    request = request.header("x-koru-filename", name);
                }
                if let Some(basis) = &basis {
                    request = request.header(koru_store_wire::ATTACHMENT_BASIS_HEADER, basis);
                }
                request
            })?;
        self.decode(response)
    }

    pub fn copy_shared_attachment(
        &self,
        request: &koru_store_wire::CopyAttachment,
    ) -> Result<Blob> {
        let response =
            self.send_with_retry_policy(RetryPolicy::AuthenticationOnly, |discovery| {
                self.http
                    .post(format!(
                        "{}/v1/shared-attachments/copy",
                        discovery.base_url()
                    ))
                    .bearer_auth(&discovery.token)
                    .timeout(ATTACHMENT_TRANSFER_LIFETIME)
                    .json(request)
            })?;
        self.decode(response)
    }

    pub fn create_shared_attachment_file<F>(
        &self,
        workspace: WorkspaceId,
        genesis: koru_store_core::collaboration::FactId,
        intent: &koru_store_core::shared_blobs::AttachmentFileIntent,
        factory: F,
    ) -> Result<koru_store_wire::CreatedAttachmentFile>
    where
        F: Fn() -> Box<dyn std::io::Read + Send>,
    {
        self.create_shared_attachment_file_request(workspace, genesis, intent, factory, None)
    }

    pub fn create_shared_attachment_file_with_basis<F>(
        &self,
        workspace: WorkspaceId,
        genesis: koru_store_core::collaboration::FactId,
        intent: &koru_store_core::shared_blobs::AttachmentFileIntent,
        factory: F,
        basis: &LocalPublicationBasisV1,
    ) -> Result<koru_store_wire::CreatedAttachmentFile>
    where
        F: Fn() -> Box<dyn std::io::Read + Send>,
    {
        self.create_shared_attachment_file_request(workspace, genesis, intent, factory, Some(basis))
    }

    fn create_shared_attachment_file_request<F>(
        &self,
        workspace: WorkspaceId,
        genesis: koru_store_core::collaboration::FactId,
        intent: &koru_store_core::shared_blobs::AttachmentFileIntent,
        factory: F,
        basis: Option<&LocalPublicationBasisV1>,
    ) -> Result<koru_store_wire::CreatedAttachmentFile>
    where
        F: Fn() -> Box<dyn std::io::Read + Send>,
    {
        let basis = basis.map(serialize_attachment_basis).transpose()?;
        let filename = percent_encode(&intent.name);
        let genesis = genesis.key();
        let mut placement = Vec::new();
        if let Some(parent) = intent.parent {
            placement.push(("parent", parent.to_storage()));
        }
        if let Some(index) = intent.index {
            placement.push(("index", index.to_string()));
        }
        let response =
            self.send_with_retry_policy(RetryPolicy::AuthenticationOnly, |discovery| {
                let mut request = self
                    .http
                    .post(format!(
                        "{}/v1/workspaces/{}/shared-files",
                        discovery.base_url(),
                        workspace.to_storage()
                    ))
                    .bearer_auth(&discovery.token)
                    .timeout(ATTACHMENT_TRANSFER_LIFETIME)
                    .header(ATTACHMENT_GENESIS_HEADER, &genesis)
                    .header(reqwest::header::CONTENT_TYPE, &intent.mime)
                    .header("x-koru-filename", &filename)
                    .header("idempotency-key", &intent.idempotency_key)
                    .query(&placement)
                    .body(reqwest::blocking::Body::new(factory()));
                if let Some(basis) = &basis {
                    request = request.header(koru_store_wire::ATTACHMENT_BASIS_HEADER, basis);
                }
                request
            })?;
        self.decode(response)
    }
}

fn serialize_attachment_basis(basis: &LocalPublicationBasisV1) -> Result<String> {
    let basis = serde_json::to_string(basis).map_err(|_| Error::bare(Code::InvalidRequest))?;
    if basis.len() > koru_store_wire::MAX_ATTACHMENT_BASIS_HEADER {
        return Err(Error::bare(Code::InvalidRequest));
    }
    Ok(basis)
}
