// SPDX-License-Identifier: MPL-2.0

use koru_store_core::{BlobHash, DocumentId, WorkspaceId, collaboration::FactId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const MAX_ATTACHMENT_STATUS_BATCH: usize = 128;
pub const ATTACHMENT_BASIS_HEADER: &str = "x-koru-attachment-basis";
pub const MAX_ATTACHMENT_BASIS_HEADER: usize = 2048;
pub const ATTACHMENT_AUTHORITY_HEADER: &str = "x-koru-attachment-authority";
pub const OWN_COPY_AUTHORITY: &str = "own-copy-v1";
pub const OWN_COPY_BASIS_HEADER: &str = "x-koru-own-copy-basis";
pub const ATTACHMENT_SIZE_HEADER: &str = "x-koru-attachment-size";
pub const ATTACHMENT_WORKSPACE_HEADER: &str = "x-koru-attachment-workspace";
pub const ATTACHMENT_GENESIS_HEADER: &str = "x-koru-attachment-genesis";
pub const ATTACHMENT_TRANSFER_LIFETIME: std::time::Duration =
    std::time::Duration::from_secs(6 * 60 * 60);

/// Exact destination selected before any shared upload bytes are accepted.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttachmentTarget {
    pub workspace: WorkspaceId,
    pub genesis: FactId,
    pub document: DocumentId,
}

impl From<AttachmentTarget> for koru_store_core::scoped_content::Target {
    fn from(target: AttachmentTarget) -> Self {
        Self {
            workspace: target.workspace,
            resource: target.document,
            genesis: target.genesis,
        }
    }
}

/// A bounded read from the local former-member copy.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OwnCopyBlobRange {
    pub scope: AttachmentScope,
    pub offset: u64,
    pub length: usize,
}

/// Exact shared attachment identity, including the signed share generation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttachmentScope {
    pub workspace: WorkspaceId,
    pub genesis: FactId,
    pub document: DocumentId,
    pub hash: BlobHash,
}

impl std::hash::Hash for AttachmentScope {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.workspace.hash(state);
        self.genesis.0.hash(state);
        self.document.hash(state);
        self.hash.hash(state);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentDemand {
    BackgroundPicture,
    ShowPicture,
    DownloadFile,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequestAttachment {
    pub scope: AttachmentScope,
    pub demand: AttachmentDemand,
}

/// Increasing status revision, scoped to one Store instance and exact pair.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttachmentRevision {
    #[schemars(with = "String")]
    pub instance: uuid::Uuid,
    pub sequence: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitAttachmentStatus {
    pub scope: AttachmentScope,
    pub after: AttachmentRevision,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AttachmentStatus {
    Queued,
    Arriving,
    /// Bytes received from the peer; Available still requires verification.
    Receiving {
        received: u64,
        total: u64,
    },
    Available {
        size: u64,
    },
    Unavailable,
    LargePicture {
        size: u64,
    },
    WorkspaceBudget,
    FreeSpace,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttachmentStatusUpdate {
    pub scope: AttachmentScope,
    pub revision: AttachmentRevision,
    pub status: AttachmentStatus,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttachmentCopyEndpoint {
    pub workspace: WorkspaceId,
    pub document: DocumentId,
    /// None only denotes a private workspace; Store verifies the declaration.
    pub genesis: Option<FactId>,
}

impl From<AttachmentCopyEndpoint> for koru_store_core::shared_blobs::AttachmentCopyLocation {
    fn from(endpoint: AttachmentCopyEndpoint) -> Self {
        Self {
            workspace: endpoint.workspace,
            document: endpoint.document,
            genesis: endpoint.genesis,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CopyAttachment {
    pub source: AttachmentCopyEndpoint,
    pub target: AttachmentCopyEndpoint,
    pub hash: BlobHash,
    /// A queued writer intent must match the membership captured when queued.
    #[serde(default)]
    pub expected_target: Option<koru_store_core::local_pending::LocalPublicationBasisV1>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreatedAttachmentFile {
    pub document: DocumentId,
    pub blob: koru_store_core::Blob,
    pub replayed: bool,
}
