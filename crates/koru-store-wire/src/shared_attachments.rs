// SPDX-License-Identifier: MPL-2.0

use koru_store_core::{BlobHash, DocumentId, WorkspaceId, collaboration::FactId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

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
    Available { size: u64 },
    Unavailable,
    LargePicture { size: u64 },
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
