// SPDX-License-Identifier: MPL-2.0

//! A raw candidate retry reads one immutable retained artifact. Its identity,
//! authority and bytes stay fixed while newer local edits remain in the owner.

use super::revisions::RevisionFsFactory;
use koru_store_core::ids::{DocumentId, WorkspaceId};
use koru_store_core::local_pending::LocalPublicationV1;

#[derive(Clone)]
pub(crate) struct CandidateSeed {
    client: koru_api_client::Client,
    workspace: WorkspaceId,
    publication: LocalPublicationV1,
    payload: std::path::PathBuf,
    version: Vec<u8>,
    fs: RevisionFsFactory,
    document: DocumentId,
    kind: String,
    title: String,
}

impl CandidateSeed {
    pub(super) fn new(
        client: koru_api_client::Client,
        workspace: WorkspaceId,
        publication: LocalPublicationV1,
        payload: std::path::PathBuf,
        version: Vec<u8>,
        fs: RevisionFsFactory,
        document: DocumentId,
        kind: String,
        title: String,
    ) -> Self {
        Self {
            client,
            workspace,
            publication,
            payload,
            version,
            fs,
            document,
            kind,
            title,
        }
    }

    /// Worker-only: read retained bytes, then ask Store to fence their exact
    /// original publication in the same transaction as candidate creation.
    pub fn publish(&self) -> Result<loro::VersionVector, String> {
        let bytes = (self.fs)()
            .read_file(&self.payload)
            .map_err(|e| e.to_string())?;
        let version = loro::VersionVector::decode(&self.version).map_err(|e| e.to_string())?;
        let source = loro::LoroDoc::new();
        source.import(&bytes).map_err(|e| e.to_string())?;
        if source.oplog_vv() != version {
            return Err(
                "the retained candidate payload no longer matches its recorded frontier".into(),
            );
        }
        let hash = koru_store_core::checksum(&bytes);
        self.client
            .seed_document_with_candidate_and_publication(
                self.workspace,
                &self.title,
                &self.kind,
                None,
                None,
                self.document,
                &format!("local-pending:{}", self.publication.branch_id.to_storage()),
                &hash,
                bytes,
                Some(self.publication.clone()),
            )
            .map_err(|e| e.to_string())?;
        Ok(version)
    }
}
