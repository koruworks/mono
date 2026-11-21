// SPDX-License-Identifier: MPL-2.0

//! Internal content admission, not a public transport or a binding resolver.
//! Contexts are injected by the trusted host, never decoded from a client body.
//! Stored delivery metadata is attribution, never an authorization certificate.

use crate::collaboration::{Actor, FactId, Generation, ResourceDescriptor};
use crate::{Code, DocumentId, Error, ProfileId, Result, WorkspaceId};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, RwLock};

/// Match existing peer/Cloud/fragmented-WS payload limits. This bounds one
/// request, not document size, team size or retained history.
pub const MAX_BATCH_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_BATCH_FRAMES: usize = 512;
pub const MAX_PROVENANCE_BYTES: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ceiling {
    Read,
    Write,
}

/// Revocation serializes with effect/publication. No queue admission is an allow.
/// Invalidation must not be called reentrantly from an effect holding this fence.
#[derive(Clone, Default)]
pub struct AccessFence(Arc<RwLock<bool>>);
impl AccessFence {
    pub fn invalidate(&self) -> Result<()> {
        *self.0.write().map_err(|_| Error::bare(Code::Internal))? = true;
        Ok(())
    }
    pub fn with_current<T>(&self, effect: impl FnOnce() -> Result<T>) -> Result<T> {
        let invalid = self.0.read().map_err(|_| Error::bare(Code::Internal))?;
        if *invalid {
            return Err(Error::bare(Code::Forbidden));
        }
        effect()
    }
}

#[derive(Clone)]
pub struct Context {
    /// Exact scope authenticated by the adapter, not a caller-selected hint.
    pub target: Target,
    pub actor: Actor,
    pub generation: Generation,
    pub ceiling: Ceiling,
    /// Authenticated delivery adapter; payload claims cannot replace it.
    pub carrier: Carrier,
    pub fence: AccessFence,
}

impl Context {
    pub fn check_target(&self, target: Target) -> Result<()> {
        if self.target != target {
            return Err(Error::bare(Code::Forbidden));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub workspace: WorkspaceId,
    pub resource: DocumentId,
    pub genesis: FactId,
}

/// Diagnostic carrier only. Closed and nonrecursive, with no labels or keys
/// supplied as authority. Cloud remains an unsupported ingress in this cut.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Carrier {
    Store {},
    LocalClient {
        client_id: crate::ClientId,
    },
    RemoteDevice {
        relationship_id: [u8; 16],
        device_id: [u8; 16],
        endpoint_id: [u8; 32],
    },
    Collaborator {
        endpoint_id: [u8; 32],
    },
    Cloud {
        logical_replica_id: [u8; 16],
    },
}

/// Optional claim, not proof of who authored any operation in forwarded bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportedAuthor {
    pub profile: ProfileId,
    pub device: Option<[u8; 16]>,
}

/// Opaque bytes establish no original author, including when the carrier is
/// local Store and no reported author was supplied. Semantic authorship needs
/// an actual host-owned semantic command path, which this cut does not expose.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentOrigin {
    Opaque,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delivery {
    pub content_origin: ContentOrigin,
    pub actor: Actor,
    pub generation: Generation,
    pub carrier: Carrier,
    pub reported_author: Option<ReportedAuthor>,
}

impl Delivery {
    pub fn validate(&self) -> Result<()> {
        // The shape is fixed-width; keep the envelope bound explicit for future
        // additions. No unbounded free text can allocate before this check.
        if serde_json::to_vec(self)
            .map_err(|_| Error::bare(Code::InvalidRequest))?
            .len()
            > MAX_PROVENANCE_BYTES
        {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        Ok(())
    }
}

pub struct ContentBatch {
    pub frames: Vec<Vec<u8>>,
    pub reported_author: Option<ReportedAuthor>,
}
impl ContentBatch {
    pub fn validate(&self) -> Result<()> {
        if self.frames.is_empty() {
            return Err(Error::bare(Code::InvalidRequest));
        }
        if self.frames.len() > MAX_BATCH_FRAMES
            || self
                .frames
                .iter()
                .try_fold(0usize, |size, frame| size.checked_add(frame.len()))
                .is_none_or(|size| size > MAX_BATCH_BYTES)
        {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        Ok(())
    }
}

/// Trusted repository input after scoped staging, never a deserializable DTO.
pub struct Commit {
    pub descriptor: ResourceDescriptor,
    pub governance: DocumentId,
    pub governance_version: loro::VersionVector,
    pub content_version: loro::VersionVector,
    pub batch: crate::ports::UpdateBatch,
}

/// Trusted repository input for a collaborator's change to the shared
/// Manifest, after scoped staging, never a deserializable DTO. `check` names
/// the Manifest's own descriptor and both positions the change was judged
/// at (its `content_version` is the Manifest's); `added` are the content
/// usable resources the receiver derives from the change. Each gets its
/// descriptor and an empty document row. Unavailable resources receive
/// only a local disposition in the same transaction as the journal append.
pub struct ManifestCommit {
    pub check: Commit,
    pub added: Vec<ResourceDescriptor>,
    pub unavailable: Vec<(DocumentId, UnavailableResourceReason)>,
}

/// Local disposition only. It is never part of signed Manifest or Join data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnavailableResourceReason {
    LocalIdCollision,
    ParentUnavailable,
}

pub struct Snapshot {
    pub bytes: Vec<u8>,
    pub version: loro::VersionVector,
}

#[cfg(test)]
mod tests;
