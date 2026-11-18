// SPDX-License-Identifier: MPL-2.0

use super::*;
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
                request
            })?;
        self.decode(response)
    }
}
