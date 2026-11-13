// SPDX-License-Identifier: MPL-2.0

use koru_store_core::{BlobHash, DocumentId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const SCOPED_BLOB_VERSION_HEADER: &str = "x-koru-scoped-blob";
pub const SCOPED_BLOB_RESOURCE_HEADER: &str = "x-koru-blob-resource";
pub const SCOPED_BLOB_HASH_HEADER: &str = "x-koru-blob-hash";
pub const SCOPED_BLOB_VERSION: &str = "1";
pub const MAX_SHARED_BLOB_PRESENCE_REPLY_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScopedBlobMode {
    Presence,
    Range,
}

/// All absent selects the unchanged legacy GET. A resource selects only the
/// sealed shared-resource read path; partial or unrelated fields are refused.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScopedBlobQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource: Option<DocumentId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<ScopedBlobMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub length: Option<usize>,
}

impl ScopedBlobQuery {
    pub fn presence(resource: DocumentId) -> Self {
        Self {
            resource: Some(resource),
            mode: Some(ScopedBlobMode::Presence),
            ..Self::default()
        }
    }
    pub fn range(resource: DocumentId, offset: u64, length: usize) -> Self {
        Self {
            resource: Some(resource),
            mode: Some(ScopedBlobMode::Range),
            offset: Some(offset),
            length: Some(length),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SharedBlobPresence {
    pub hash: BlobHash,
    pub available: bool,
}
