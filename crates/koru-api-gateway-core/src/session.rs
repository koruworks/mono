// SPDX-License-Identifier: MPL-2.0

//! The gateway's side of local API sessions: the scope catalog it hands to
//! auth, and the names its callers already use.
//!
//! The session table and the rules that turn a request into scopes are
//! [`koru_auth_core::session`]'s: minting, resolving by the bearer's hash,
//! expiry, revoke, and default/requested/vouched filtering. What stays here
//! is what the gateway knows and auth must not: which scope strings exist
//! and which set each one is in ([`SCOPE_POLICY`]). The edges stay in the
//! crate root and in `koru-api-gateway`: reading the bearer off a request,
//! validating an Agent launch grant (the proof behind
//! [`Admission::Vouched`]), and mapping a principal to a Store caller.

use koru_auth_core::session as auth;

pub use auth::Admission;
/// The principal a gateway bearer stands for. Its `label` is the free-form
/// product string the caller chose — not a Profile, and never parsed.
pub use auth::Principal as GatewayPrincipal;

use crate::{
    CONTROL_SCOPE, EVENTS_READ_SCOPE, MANAGE_WORKSPACES_SCOPE, SETTINGS_READ_SCOPE,
    SETTINGS_WRITE_SCOPE, WORKSPACE_DESTROY_SCOPE, WORKSPACE_MIGRATE_SCOPE,
    WORKSPACE_SHARING_SCOPE,
};

/// Granted to a caller that names nothing, before the process-session family.
const DEFAULT: &[&str] = &[
    "store.read_documents",
    "store.edit_documents",
    "store.read_tasks",
    MANAGE_WORKSPACES_SCOPE,
    "ai.chat",
    EVENTS_READ_SCOPE,
    "events.write",
    // Reading settings is ordinary: a window, a plugin and a script all
    // need to know what the theme is to draw anything at all.
    SETTINGS_READ_SCOPE,
    // Reading what a run produced and registering a result are what a
    // window and an MCP tool do; the family's own permission rows are
    // the second gate (D11, owner-only in M1).
    koru_artifact_api::ArtifactScope::Read.as_str(),
    koru_artifact_api::ArtifactScope::Write.as_str(),
    // Delegating work and reading a run's activity are what a window
    // does; the run's own authority (P1.11) is the second gate.
    koru_delegate_api::DelegateScope::Read.as_str(),
    koru_delegate_api::DelegateScope::Write.as_str(),
];

/// Granted to any caller that names one.
const REQUESTABLE: &[&str] = &[
    "store.read_documents",
    "store.edit_documents",
    "store.read_tasks",
    MANAGE_WORKSPACES_SCOPE,
    "ai.chat",
    "ai.manage_providers",
    "ai.read_usage",
    EVENTS_READ_SCOPE,
    "events.write",
    SETTINGS_READ_SCOPE,
    // Requestable but never default. See SETTINGS_WRITE_SCOPE.
    SETTINGS_WRITE_SCOPE,
    koru_artifact_api::ArtifactScope::Read.as_str(),
    koru_artifact_api::ArtifactScope::Write.as_str(),
    koru_delegate_api::DelegateScope::Read.as_str(),
    koru_delegate_api::DelegateScope::Write.as_str(),
    // Lifecycle control: requestable, never default.
    CONTROL_SCOPE,
];

/// **`workspace.destroy`, `workspace.migrate`, `workspace.sharing` and
/// `bots.manage` are in neither list above, and that is the split.** Every
/// other narrow scope is reachable by naming it; these four are reachable
/// only by naming one *and* having been vouched for. A caller that asks without a grant is
/// admitted without the scope, and an empty request never holds one: a
/// destructive permission is never something nobody asked for.
const VOUCHED: &[&str] = &[
    WORKSPACE_DESTROY_SCOPE,
    WORKSPACE_MIGRATE_SCOPE,
    WORKSPACE_SHARING_SCOPE,
    "bots.manage",
];

/// The gateway's scope catalog, as auth reads it. The process-session family
/// (`koru_session_api::ALL_SCOPES`) is granted with the defaults and is
/// requestable by name.
pub const SCOPE_POLICY: auth::ScopePolicy = auth::ScopePolicy {
    default: DEFAULT,
    always: koru_session_api::ALL_SCOPES,
    requestable: REQUESTABLE,
    vouched: VOUCHED,
};

/// The gateway's session table: auth's, granting by [`SCOPE_POLICY`].
#[derive(Debug)]
pub struct SessionAuthority(auth::SessionAuthority);

impl Default for SessionAuthority {
    fn default() -> Self {
        Self(auth::SessionAuthority::new(SCOPE_POLICY))
    }
}

impl SessionAuthority {
    /// Mint a bearer for an ordinary local caller.
    pub fn mint(
        &self,
        label: impl Into<String>,
        requested_scopes: &[String],
        now_millis: i64,
    ) -> (String, i64) {
        self.0.mint(label, requested_scopes, now_millis)
    }

    /// Mint a bearer for a caller whose admission the host has decided.
    pub fn mint_admitted(
        &self,
        label: impl Into<String>,
        requested_scopes: &[String],
        admission: Admission,
        now_millis: i64,
    ) -> (String, i64) {
        self.0
            .mint_admitted(label, requested_scopes, admission, now_millis)
    }

    pub fn resolve(&self, bearer: &str, now_millis: i64) -> Option<GatewayPrincipal> {
        self.0.resolve(bearer, now_millis)
    }

    pub fn revoke(&self, bearer: &str) -> bool {
        self.0.revoke(bearer)
    }
}

pub(crate) fn effective_scopes(requested: &[String], admission: Admission) -> Vec<String> {
    SCOPE_POLICY.effective_scopes(requested, admission)
}

#[cfg(test)]
mod tests;
