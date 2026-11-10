// SPDX-License-Identifier: MPL-2.0

//! Atomic Profile and first-workspace creation. The legacy route is unchanged.
use koru_store_core::{Profile, ProfileId, Workspace};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use koru_store_core::creation::Context as WorkspaceCreationContext;

/// Caller-retained composition choice. Legacy pins only mode; it does not
/// claim exact operation idempotency. Required pins the stable issuer and op.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum CreationAttempt {
    LegacyUnsealed,
    RequiredIssuer {
        retry: koru_store_core::creation::Retry,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct FirstWorkspace {
    pub name: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
}

/// `POST /v1/profiles/with-workspace`. Keep `id` through uncertain responses.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CreateProfileWithWorkspace {
    /// Keep this and the complete body across uncertain responses. Omission
    /// retains compatibility but has only fresh-invocation creation semantics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creation: Option<CreationAttempt>,
    pub id: ProfileId,
    pub name: String,
    /// Confirmed person name from Welcome; independent of the Profile label.
    #[serde(default)]
    pub collaboration_display_name: Option<String>,
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default)]
    pub purpose: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    pub workspace: FirstWorkspace,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CreatedProfile {
    pub profile: Profile,
    pub workspace: Workspace,
}

/// Own-Profile management state, not a signed foreign identity projection.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CollaborationDisplayName {
    pub display_name: Option<String>,
}

/// An explicit confirmation; omission/empty text never invents a legacy name.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfirmCollaborationDisplayName {
    pub display_name: String,
}
