// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::{
    admission::Digest,
    collaboration::{FactId, MemberProfile},
};
use koru_store_wire::{InvitationMode, WorkspaceJoinConsent};

const CODE: &str = "koru-invite:v1:bxwtPkpbTG2OfwobLD1OX5qLfG1eT0o7nC0eDyo7TF1af6TJ7hM4XYKnzPEWO2CFqs_0GT5jiK3S9xxBZouw1epKbGPinFIKvvVQexMuxfmVR3auvr57kkIe6mkURtIsAAAAIvLbpw";
fn preview() -> WorkspaceJoinPreview {
    let code = InvitationCode::parse(CODE).unwrap();
    WorkspaceJoinPreview::Ready {
        consent: WorkspaceJoinConsent {
            workspace: code.workspace(),
            genesis: FactId([1; 32]),
            instance: code.instance(),
            policy: FactId([2; 32]),
            policy_digest: Digest([3; 32]),
            inviter: ProfileId::new(),
            role: MemberRole::Viewer,
            mode: InvitationMode::OneOff,
            history: true,
            trash: true,
            expires_at_ms: 100,
        },
        workspace_name: "Shared".into(),
        inviter_name: Some("Inviter".into()),
        inviter_color: None,
        member: Some(MemberProfile {
            name: "Joiner".into(),
            color: None,
        }),
        blocker: None,
    }
}
#[test]
fn name_required_summary_can_be_checked_without_freezing_pre_accept_consent() {
    let mut draft = JoinDraft::new(ProfileId::new(), CODE.into()).unwrap();
    let mut ready = preview();
    if let WorkspaceJoinPreview::Ready {
        member, blocker, ..
    } = &mut ready
    {
        *member = None;
        *blocker = Some(koru_store_wire::WorkspaceJoinProblem::NameRequired);
    }
    draft.check_preview(&ready).unwrap();
    assert!(draft.accept_request().is_none());
    assert!(draft.retain_preview(&ready).is_err());
    let mut ready = preview();
    if let WorkspaceJoinPreview::Ready { consent, .. } = &mut ready {
        consent.role = MemberRole::Editor;
    }
    draft.check_preview(&ready).unwrap();
    assert!(draft.accept_request().is_none());
    let mut wrong = ready.clone();
    if let WorkspaceJoinPreview::Ready { consent, .. } = &mut wrong {
        consent.workspace = WorkspaceId::new();
    }
    assert!(draft.check_preview(&wrong).is_err());
    draft.retain_preview(&ready).unwrap();
    assert!(draft.accept_request().is_some());
}
#[test]
fn exact_consent_and_public_name_are_pinned_before_an_uncertain_accept() {
    let mut draft = JoinDraft::new(ProfileId::new(), CODE.into()).unwrap();
    assert!(draft.accept_request().is_none());
    let preview = preview();
    draft.retain_preview(&preview).unwrap();
    let held = serde_json::to_vec(draft.accept_request().unwrap()).unwrap();
    draft.retain_preview(&preview).unwrap();
    let mut changed = preview.clone();
    if let WorkspaceJoinPreview::Ready {
        member: Some(member),
        ..
    } = &mut changed
    {
        member.name = "Changed".into();
    }
    assert!(draft.retain_preview(&changed).is_err());
    let mut changed = preview.clone();
    if let WorkspaceJoinPreview::Ready { consent, .. } = &mut changed {
        consent.genesis = FactId([9; 32]);
    }
    assert!(draft.retain_preview(&changed).is_err());
    assert_eq!(
        serde_json::to_vec(draft.accept_request().unwrap()).unwrap(),
        held
    );
    assert!(!format!("{draft:?}").contains(CODE));
}
#[test]
fn restart_resumes_operation_without_a_new_request_or_latest_preview() {
    let profile = ProfileId::new();
    let operation = WorkspaceAdoptionId::new();
    let mut draft = JoinDraft::resume(profile, operation, CODE.into()).unwrap();
    assert!(
        matches!(draft.accept_request(),Some(AcceptWorkspaceJoin::Resume {expected_profile,..}) if *expected_profile==profile)
    );
    assert!(draft.retain_preview(&preview()).is_err());
    let status = WorkspaceJoinStatus {
        operation,
        expected_profile: profile,
        target_workspace: draft.workspace,
        invitation_instance: draft.instance,
        state: WorkspaceJoinState::Complete {
            workspace: draft.workspace,
        },
    };
    draft.check_status(&status).unwrap();
    let retained = WorkspaceJoinStatus {
        operation: WorkspaceAdoptionId::new(),
        ..status.clone()
    };
    assert!(
        draft.matches_pasted_invitation(&retained),
        "discovery may offer an explicit old operation"
    );
    assert!(
        draft.check_status(&retained).is_err(),
        "matching code never retargets this attempt"
    );
    assert!(!draft.matches_pasted_invitation(&WorkspaceJoinStatus {
        invitation_instance: koru_store_core::ids::AdmissionInvitationId::new(),
        ..status.clone()
    }));
    assert!(
        draft
            .check_status(&WorkspaceJoinStatus {
                operation: WorkspaceAdoptionId::new(),
                ..status.clone()
            })
            .is_err()
    );
    assert!(
        draft
            .check_status(&WorkspaceJoinStatus {
                expected_profile: ProfileId::new(),
                ..status.clone()
            })
            .is_err()
    );
    assert!(
        draft
            .check_status(&WorkspaceJoinStatus {
                state: WorkspaceJoinState::Complete {
                    workspace: WorkspaceId::new()
                },
                ..status
            })
            .is_err()
    );
}
