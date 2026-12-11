// SPDX-License-Identifier: MPL-2.0
//! Bounded projections shared by inline references and the main chat timeline.

use crate::ChatId;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_REFERENCE_TARGETS: usize = 64;
pub const MAX_REFERENCE_BYTES: usize = 2560;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReferenceTarget {
    Conversation { thread: ChatId },
    RoutineOccurrence { thread: ChatId, occurrence: Uuid },
}

impl ReferenceTarget {
    pub fn thread(self) -> ChatId {
        match self {
            Self::Conversation { thread } | Self::RoutineOccurrence { thread, .. } => thread,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    Pending,
    Linked,
    Unlinked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ReferenceStatus {
    Idle,
    Working,
    NeedsYou,
    Replied,
    Stopped,
    Failed,
    Skipped,
    Missed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Document,
    File,
    Image,
}

/// Keyset cursor for the same document-first order as the primary artifact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ArtifactCursor {
    pub document: bool,
    pub updated_at_ms: i64,
    pub id: Uuid,
}

/// On-demand projection. File names are sanitized labels. Opening the
/// original requires a fresh authorization on the owning thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ThreadArtifact {
    pub id: Uuid,
    pub kind: ArtifactKind,
    pub title: String,
    pub workspace_id: Option<Uuid>,
    pub document_id: Option<Uuid>,
    pub attachment_id: Option<Uuid>,
    pub mime_type: Option<String>,
    pub byte_count: Option<u64>,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReferenceParticipant {
    pub bot_id: Uuid,
    pub name: String,
    pub avatar: Option<u8>,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReferenceOrigin {
    pub entity_kind: String,
    pub workspace_id: Uuid,
    pub document_id: Option<Uuid>,
    pub node_id: Option<Uuid>,
    pub title_snapshot: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReferenceArtifact {
    pub id: Uuid,
    pub kind: ArtifactKind,
    pub title: String,
    pub workspace_id: Option<Uuid>,
    pub document_id: Option<Uuid>,
    pub attachment_id: Option<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReferenceSummary {
    pub target: ReferenceTarget,
    pub status: ReferenceStatus,
    pub duration_ms: Option<u64>,
    pub reply: Option<Uuid>,
    pub artifact_count: u64,
    pub primary_artifact: Option<ReferenceArtifact>,
    pub title: String,
    pub participants: Vec<ReferenceParticipant>,
    pub origin: Option<ReferenceOrigin>,
    pub link_state: Option<LinkState>,
    pub updated_at_ms: i64,
}
