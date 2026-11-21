// SPDX-License-Identifier: MPL-2.0

//! A raw candidate retry reads one immutable retained artifact. Its identity,
//! authority and bytes stay fixed while newer local edits remain in the owner.

use super::revisions::RevisionFsFactory;
use koru_store_core::ids::{DocumentId, WorkspaceId};
use koru_store_core::local_pending::LocalPublicationV1;

pub(crate) mod intent;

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
    anchor_required: bool,
}

pub(crate) struct SeededCandidate {
    pub(super) accepted_source: Option<super::presence::AcceptedFrontier>,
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
            accepted_source: None,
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
        anchor_required: bool,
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
            anchor_required,
        }
    }

    /// Worker-only: read retained bytes, then ask Store to fence their exact
    /// original publication in the same transaction as candidate creation.
    pub fn publish(&self) -> Result<SeededCandidate, String> {
        if !self.management_io {
            return Err("an injected candidate cannot open a production connection".into());
        }
        let prepared = intent::prepare(self, (self.fs)().as_mut())?;
        // The anchor can select S1 while the latest capture is S2. Verify
        // S1's own dependencies, never substitute S2's coverage observation.
        super::recovery::coverage::blobs(
            &self.client,
            self.workspace,
            self.document,
            (self.fs)().as_ref(),
            &prepared.owned,
        )?;
        self.client
            .seed_document_with_candidate_and_publication(
                self.workspace,
                prepared.intent.title(),
                prepared.intent.kind(),
                None,
                None,
                self.document,
                &prepared.intent.key(),
                prepared.intent.request_hash(),
                prepared.bytes,
                Some(self.publication.clone()),
            )
            .map_err(|e| e.to_string())?;
        self.connect(Some(prepared.version.clone()), Some(prepared.version))
    }

    /// Worker-only recovery of an already-listed resource. The retained
    /// source has not been accepted: joining must send it under its original
    /// branch, and only a real acknowledgement can advance its accepted VV.
    pub fn resume_existing(&self) -> Result<SeededCandidate, String> {
        Self::resume_retained(
            self.client.clone(),
            self.workspace,
            self.document,
            self.management_io,
        )
    }

    /// Join an existing document whose retained source is already durable.
    pub(super) fn resume_retained(
        client: koru_api_client::Client,
        workspace: WorkspaceId,
        document: DocumentId,
        management_io: bool,
    ) -> Result<SeededCandidate, String> {
        if !management_io {
            return Err("an injected candidate cannot open a production connection".into());
        }
        let snapshot = client
            .snapshot(workspace, document)
            .map_err(|e| e.to_string())?;
        let source = super::presence::snapshot_frontier(workspace, document, &snapshot);
        Self::connect_client(
            client,
            None,
            source.map(|source| source.version),
            workspace,
            document,
        )
    }

    fn connect(
        &self,
        version: Option<loro::VersionVector>,
        source: Option<loro::VersionVector>,
    ) -> Result<SeededCandidate, String> {
        Self::connect_client(
            self.client.clone(),
            version,
            source,
            self.workspace,
            self.document,
        )
    }

    fn connect_client(
        client: koru_api_client::Client,
        version: Option<loro::VersionVector>,
        source: Option<loro::VersionVector>,
        workspace: WorkspaceId,
        document: DocumentId,
    ) -> Result<SeededCandidate, String> {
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
            accepted_source: source.map(|version| super::presence::AcceptedFrontier {
                workspace,
                document,
                version,
            }),
            version,
            link: std::sync::Arc::new(link),
        })
    }
}
