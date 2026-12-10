// SPDX-License-Identifier: MPL-2.0

//! Caller-owned bearer material. Losing this value loses the code; the Store
//! retains only its digest, and cannot regenerate it after a process restart.
use koru_store_core::admission::code::{InvitationCode, InvitationSecret, InviterAddress};
use koru_store_core::collaboration::{Action, FactBody};
use koru_store_core::ids::AdmissionInvitationId;
use koru_store_core::{Code, Error, ProfileId, Result, WorkspaceId};
use koru_store_wire::{
    CommitInvitation, InvitationMode, InvitationRedeemer, MemberRole, PrepareInvitation,
    PreparedInvitation, WorkspaceInvitation,
};
use rand_core::RngCore;
use zeroize::Zeroizing;

pub struct InvitationDraft {
    workspace: WorkspaceId,
    secret: InvitationSecret,
    intent: PrepareInvitation,
    attempt: Option<CommitInvitation>,
    redeemer: Option<InvitationRedeemer>,
}
impl std::fmt::Debug for InvitationDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InvitationDraft(<redacted>)")
    }
}
fn invalid() -> Error {
    Error::bare(Code::InvalidRequest)
}

impl InvitationDraft {
    pub fn new(
        workspace: WorkspaceId,
        expected_profile: ProfileId,
        mode: InvitationMode,
        role: MemberRole,
        expires_at_ms: i64,
    ) -> Result<Self> {
        if !matches!(
            role,
            MemberRole::Admin | MemberRole::Editor | MemberRole::Viewer
        ) || expires_at_ms <= koru_store_core::Timestamp::now().millis()
        {
            return Err(invalid());
        }
        let mut bytes = Zeroizing::new([0; 32]);
        rand_core::OsRng
            .try_fill_bytes(bytes.as_mut())
            .map_err(|_| Error::bare(Code::StorageFailed))?;
        let secret = InvitationSecret::from_bytes(*bytes).map_err(|_| invalid())?;
        let instance = AdmissionInvitationId::new();
        let intent = PrepareInvitation::Issue {
            expected_profile,
            instance,
            mode,
            role,
            history: true,
            trash: true,
            expires_at_ms,
            secret_digest: secret.digest(workspace, instance),
        };
        Ok(Self {
            workspace,
            secret,
            intent,
            attempt: None,
            redeemer: None,
        })
    }
    pub fn workspace(&self) -> WorkspaceId {
        self.workspace
    }
    pub fn prepare_request(&self) -> &PrepareInvitation {
        &self.intent
    }
    pub fn commit_request(&self) -> Option<&CommitInvitation> {
        self.attempt.as_ref()
    }

    fn matches(&self, body: &FactBody, profile: ProfileId) -> bool {
        let PrepareInvitation::Issue {
            expected_profile,
            instance,
            mode,
            role,
            history,
            trash,
            expires_at_ms,
            secret_digest,
        } = &self.intent
        else {
            return false;
        };
        let Action::Issue(policy) = &body.action else {
            return false;
        };
        let offered = match policy.role {
            koru_store_core::collaboration::Role::Owner => MemberRole::Owner,
            koru_store_core::collaboration::Role::Admin => MemberRole::Admin,
            koru_store_core::collaboration::Role::Editor => MemberRole::Editor,
            koru_store_core::collaboration::Role::Viewer => MemberRole::Viewer,
        };
        body.workspace == self.workspace
            && body.actor.profile == *expected_profile
            && profile == *expected_profile
            && policy.instance == *instance
            && offered == *role
            && policy.disclosure.history == *history
            && policy.disclosure.trash == *trash
            && policy.expires_at_ms == *expires_at_ms
            && policy.secret_digest == *secret_digest
            && matches!(
                (mode, policy.mode),
                (
                    InvitationMode::OneOff,
                    koru_store_core::admission::Mode::OneOff
                ) | (InvitationMode::Open, koru_store_core::admission::Mode::Open)
            )
    }

    /// The first matching preparation pins its complete body. Requerying an
    /// uncertain Issue may refresh routes, but never changes that signed intent.
    pub fn retain_preparation(&mut self, prepared: PreparedInvitation) -> Result<()> {
        if !self.matches(&prepared.attempt.body, prepared.attempt.expected_profile)
            || self.attempt.as_ref().is_some_and(|held| {
                held.body != prepared.attempt.body
                    || held.expected_profile != prepared.attempt.expected_profile
            })
            || prepared.redeemer_available != prepared.redeemer.is_some()
        {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        if let Some(address) = &prepared.redeemer {
            if address.relay_url.is_none() && address.direct_addresses.is_empty() {
                return Err(invalid());
            }
            InviterAddress::new(
                address.endpoint,
                address.relay_url.as_deref(),
                &address.direct_addresses,
            )
            .map_err(|_| invalid())?;
        }
        self.attempt = Some(prepared.attempt);
        self.redeemer = prepared.redeemer;
        Ok(())
    }

    /// Code delivery requires the matching durable Issue and actual designated
    /// route. Never logs, persists, or regenerates the bearer text.
    pub fn code(&self, committed: &WorkspaceInvitation) -> Result<Zeroizing<String>> {
        let attempt = self.attempt.as_ref().ok_or_else(invalid)?;
        let Action::Issue(policy) = &attempt.body.action else {
            return Err(invalid());
        };
        if !self.matches(&attempt.body, attempt.expected_profile)
            || committed.instance != policy.instance
            || committed.cancelled
            || committed.consumed
            || committed.conflicted
            || committed.definitions.as_slice() != [attempt.body.clone()]
            || policy.expires_at_ms <= koru_store_core::Timestamp::now().millis()
        {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let address = self
            .redeemer
            .as_ref()
            .ok_or_else(|| Error::bare(Code::StorageFailed))?;
        let inviter = InviterAddress::new(
            address.endpoint,
            address.relay_url.as_deref(),
            &address.direct_addresses,
        )
        .map_err(|_| invalid())?;
        let secret = InvitationSecret::from_bytes(*self.secret.expose()).map_err(|_| invalid())?;
        InvitationCode::new(self.workspace, policy.instance, secret, inviter)
            .map(|code| code.to_text())
            .map_err(|_| invalid())
    }
}

#[cfg(test)]
mod tests;
