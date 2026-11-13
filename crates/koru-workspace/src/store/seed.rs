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
    management_io: bool,
}

pub(crate) struct SeededCandidate {
    pub(super) version: Option<loro::VersionVector>,
    pub(super) link: std::sync::Arc<dyn super::link::Link>,
}

impl SeededCandidate {
    #[cfg(test)]
    pub(crate) fn for_test(
        link: std::sync::Arc<dyn super::link::Link>,
        accepted: Option<loro::VersionVector>,
    ) -> Self {
        Self {
            version: accepted,
            link,
        }
    }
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
        management_io: bool,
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
            management_io,
        }
    }

    /// Worker-only: read retained bytes, then ask Store to fence their exact
    /// original publication in the same transaction as candidate creation.
    pub fn publish(&self) -> Result<SeededCandidate, String> {
        if !self.management_io {
            return Err("an injected candidate cannot open a production connection".into());
        }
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
        self.connect(Some(version))
    }

    /// Worker-only recovery of an already-listed resource. The retained
    /// source has not been accepted: joining must send it under its original
    /// branch, and only a real acknowledgement can advance its accepted VV.
    pub fn resume_existing(&self) -> Result<SeededCandidate, String> {
        if !self.management_io {
            return Err("an injected candidate cannot open a production connection".into());
        }
        self.client
            .snapshot(self.workspace, self.document)
            .map_err(|e| e.to_string())?;
        self.connect(None)
    }

    fn connect(&self, version: Option<loro::VersionVector>) -> Result<SeededCandidate, String> {
        let client = self.client.clone();
        let factory = std::sync::Arc::new(move || {
            // The retained owning client renews discovery/credentials on an
            // unreachable Store; this runs only on the transport worker.
            let status = client.store().status()?;
            if !status
                .capabilities
                .iter()
                .any(|cap| cap == koru_store_core::local_pending::CAPABILITY)
            {
                return Err(koru_store_core::errors::Error::new(
                    koru_store_core::errors::Code::SharedWorkspaceUnsupported,
                    "the running Store cannot fence the retained publication",
                ));
            }
            Ok(client.clone())
        });
        let link = super::link::ThreadLink::open_with_client_factory(factory)
            .map_err(|e| e.to_string())?;
        Ok(SeededCandidate {
            version,
            link: std::sync::Arc::new(link),
        })
    }
}
