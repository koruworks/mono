// SPDX-License-Identifier: MPL-2.0

//! Caller-owned Join intent, retained through uncertain replies. The host owns
//! the durable exact Request; restart resumes its operation, never recreates it.
use koru_store_core::admission::code::{InvitationCode, InvitationCodeText};
use koru_store_core::{
    Code, Error, ProfileId, Result, WorkspaceId,
    ids::{AdmissionInvitationId, WorkspaceAdoptionId},
};
use koru_store_wire::{
    AcceptWorkspaceJoin, MemberRole, PreviewWorkspaceJoin, WorkspaceJoinPreview,
    WorkspaceJoinState, WorkspaceJoinStatus,
};
use zeroize::Zeroizing;

pub struct JoinDraft {
    profile: ProfileId,
    operation: WorkspaceAdoptionId,
    code: InvitationCodeText,
    workspace: WorkspaceId,
    instance: AdmissionInvitationId,
    attempt: Option<AcceptWorkspaceJoin>,
}
impl std::fmt::Debug for JoinDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JoinDraft(<redacted>)")
    }
}
fn invalid() -> Error {
    Error::bare(Code::InvalidRequest)
}
impl JoinDraft {
    pub fn new(profile: ProfileId, pasted: String) -> Result<Self> {
        Self::make(profile, WorkspaceAdoptionId::new(), pasted, false)
    }
    pub fn resume(
        profile: ProfileId,
        operation: WorkspaceAdoptionId,
        pasted: String,
    ) -> Result<Self> {
        Self::make(profile, operation, pasted, true)
    }
    fn make(
        profile: ProfileId,
        operation: WorkspaceAdoptionId,
        pasted: String,
        resume: bool,
    ) -> Result<Self> {
        let code = InvitationCodeText::parse(Zeroizing::new(pasted)).map_err(|_| invalid())?;
        let parsed = InvitationCode::parse(code.as_str()).map_err(|_| invalid())?;
        let workspace = parsed.workspace();
        let instance = parsed.instance();
        let attempt = resume.then(|| AcceptWorkspaceJoin::Resume {
            expected_profile: profile,
            code: code.clone(),
        });
        Ok(Self {
            profile,
            operation,
            code,
            workspace,
            instance,
            attempt,
        })
    }
    pub fn profile(&self) -> ProfileId {
        self.profile
    }
    pub fn operation(&self) -> WorkspaceAdoptionId {
        self.operation
    }
    pub fn preview_request(&self) -> PreviewWorkspaceJoin {
        PreviewWorkspaceJoin {
            expected_profile: self.profile,
            code: self.code.clone(),
        }
    }
    /// Explicit code-first recovery from an unsent discovery draft. Bearer
    /// material stays inside SDK owners; the original draft is unchanged.
    pub fn resume_saved(&self, status: &WorkspaceJoinStatus) -> Result<Self> {
        if self.attempt.is_some()
            || !self.matches_pasted_invitation(status)
            || !matches!(
                status.state,
                WorkspaceJoinState::Pending { .. }
                    | WorkspaceJoinState::NeedsCode { .. }
                    | WorkspaceJoinState::RetryLocal { .. }
            )
        {
            return Err(invalid());
        }
        Ok(Self {
            profile: self.profile,
            operation: status.operation,
            code: self.code.clone(),
            workspace: self.workspace,
            instance: self.instance,
            attempt: Some(AcceptWorkspaceJoin::Resume {
                expected_profile: self.profile,
                code: self.code.clone(),
            }),
        })
    }
    /// Validate a returned remote summary without freezing Start. NameRequired
    /// may still display a verified summary; explicit name confirmation and a
    /// fresh preview must finish before retain_preview at the Accept action.
    pub fn check_preview(&self, preview: &WorkspaceJoinPreview) -> Result<()> {
        let WorkspaceJoinPreview::Ready {
            consent, member, ..
        } = preview
        else {
            return Err(invalid());
        };
        let code = InvitationCode::parse(self.code.as_str()).map_err(|_| invalid())?;
        if consent.workspace != self.workspace
            || consent.instance != code.instance()
            || consent.genesis.0 == [0; 32]
            || consent.policy.0 == [0; 32]
            || consent.policy_digest.0 == [0; 32]
            || consent.expires_at_ms <= 0
            || !consent.history
            || !consent.trash
            || !matches!(
                consent.role,
                MemberRole::Viewer | MemberRole::Editor | MemberRole::Admin
            )
        {
            return Err(invalid());
        }
        if let Some(member) = member {
            member.validate()?;
        }
        Ok(())
    }
    /// No body exists until an explicit ready preview has a confirmed public
    /// member identity. Repeat previews cannot replace a retained attempt.
    pub fn retain_preview(&mut self, preview: &WorkspaceJoinPreview) -> Result<()> {
        self.check_preview(preview)?;
        let WorkspaceJoinPreview::Ready {
            consent,
            member: Some(member),
            blocker: None,
            rejoin,
            ..
        } = preview
        else {
            return Err(invalid());
        };
        if let Some(held) = &self.attempt {
            match held {
                AcceptWorkspaceJoin::Start {
                    consent: old,
                    confirmed_member,
                    ..
                } if old == consent && confirmed_member == member => return Ok(()),
                _ => return Err(Error::bare(Code::IdempotencyConflict)),
            }
        }
        self.attempt = Some(AcceptWorkspaceJoin::Start {
            expected_profile: self.profile,
            code: self.code.clone(),
            consent: consent.clone(),
            confirmed_member: member.clone(),
            // The preview the app displayed said this is a rejoin, and the
            // app shows the rejoin message with it (Q66).
            rejoin: rejoin.is_some(),
        });
        Ok(())
    }
    pub fn accept_request(&self) -> Option<&AcceptWorkspaceJoin> {
        self.attempt.as_ref()
    }
    pub fn check_status(&self, status: &WorkspaceJoinStatus) -> Result<()> {
        if status.operation != self.operation
            || !self.matches_pasted_invitation(status)
            || matches!(status.state,WorkspaceJoinState::Complete {workspace} if workspace!=self.workspace)
        {
            return Err(invalid());
        }
        Ok(())
    }
    /// Read-only discovery match. It never changes this draft's operation or
    /// starts a Resume: the user explicitly selects the retained operation.
    pub fn matches_pasted_invitation(&self, status: &WorkspaceJoinStatus) -> bool {
        status.expected_profile == self.profile
            && status.target_workspace == self.workspace
            && status.invitation_instance == self.instance
    }
}

/// Explicit restart recovery for an already verified local installation. This
/// owner has no invitation code and cannot create an admission request.
#[derive(Debug)]
pub struct LocalJoinResume {
    profile: ProfileId,
    operation: WorkspaceAdoptionId,
    workspace: WorkspaceId,
    instance: AdmissionInvitationId,
    request: AcceptWorkspaceJoin,
}
impl LocalJoinResume {
    pub fn new(profile: ProfileId, status: &WorkspaceJoinStatus) -> Result<Self> {
        if status.expected_profile != profile
            || !status.may_resume_locally
            || !matches!(
                status.state,
                WorkspaceJoinState::Pending { .. } | WorkspaceJoinState::RetryLocal { .. }
            )
        {
            return Err(invalid());
        }
        Ok(Self {
            profile,
            operation: status.operation,
            workspace: status.target_workspace,
            instance: status.invitation_instance,
            request: AcceptWorkspaceJoin::ResumeLocal {
                expected_profile: profile,
            },
        })
    }
    pub fn profile(&self) -> ProfileId {
        self.profile
    }
    pub fn operation(&self) -> WorkspaceAdoptionId {
        self.operation
    }
    pub fn accept_request(&self) -> &AcceptWorkspaceJoin {
        &self.request
    }
    pub fn check_status(&self, status: &WorkspaceJoinStatus) -> Result<()> {
        if status.expected_profile != self.profile
            || status.operation != self.operation
            || status.target_workspace != self.workspace
            || status.invitation_instance != self.instance
            || matches!(status.state, WorkspaceJoinState::Complete { workspace } if workspace != self.workspace)
        {
            return Err(invalid());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
