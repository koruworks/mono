// SPDX-License-Identifier: MPL-2.0

//! Process-local observations used by local room read publication.
//!
//! An observation detects catalog writes; it is not an authority decision.
//! When it changes, the original semantic read basis must be checked by a
//! worker before another frame can be published. Unrelated catalog writes
//! must not turn into a new room admission or relabel already queued bytes.

/// Bound to one concrete catalog connection. Never serialized or sent to a
/// client, and never sufficient without the original verified read basis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CatalogObservation {
    pub incarnation: u64,
    pub data_version: i64,
    pub total_changes: u64,
}

/// Exact repository authority captured by a successful local room read.
/// Content position is deliberately absent: later accepted edits do not
/// change who may read an earlier queued frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepositoryReadBasis {
    pub workspace: crate::WorkspaceId,
    pub document: crate::DocumentId,
    pub shared: Option<SharedReadBasis>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedReadBasis {
    pub genesis: crate::collaboration::FactId,
    pub governance: crate::DocumentId,
    pub governance_version: Vec<u8>,
    pub descriptor: crate::collaboration::ResourceDescriptor,
}

/// Opaque expected former-copy admission captured before deferred UI work.
/// Store compares it with fresh verified standing. The digest grants no access.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct OwnCopyBasisV1([u8; 32]);

impl OwnCopyBasisV1 {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn key(&self) -> String {
        crate::collaboration::FactId(self.0).key()
    }

    pub fn parse_key(text: &str) -> Option<Self> {
        crate::collaboration::FactId::parse_key(text).map(|value| Self(value.0))
    }
}
