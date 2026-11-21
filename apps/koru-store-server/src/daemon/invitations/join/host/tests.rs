// SPDX-License-Identifier: MPL-2.0
use super::*;
use koru_store_core::admission;

fn pending() -> Job {
    let profile = ProfileId::new();
    let consent = Consent {
        workspace: WorkspaceId::new(),
        genesis: FactId([1; 32]),
        instance: AdmissionInvitationId::new(),
        policy: FactId([2; 32]),
        policy_digest: admission::Digest([3; 32]),
        inviter: ProfileId::new(),
        role: Role::Viewer,
        mode: Mode::OneOff,
        disclosure: Disclosure {
            history: true,
            trash: true,
        },
        expires_at_ms: 100,
    };
    let request = Request {
        invitation: admission::Invitation {
            target: Target::Workspace(consent.workspace),
            instance: consent.instance,
            mode: consent.mode,
            policy: admission::Digest(consent.policy.0),
            digest: consent.policy_digest,
            expires_at_ms: consent.expires_at_ms,
        },
        claimant: profile,
        effect: effect_digest(consent.role, consent.disclosure).unwrap(),
    };
    let mut job = Job::accepted(Intent {
        id: WorkspaceAdoptionId::new(),
        scope: koru_store_core::UserScopeId::new(),
        expected_profile: profile,
        actor: Actor {
            profile,
            device: [4; 16],
            binding: BindingEvidenceId([5; 32]),
        },
        member_profile: MemberProfile {
            icon: None,
            name: "Member".into(),
            color: None,
        },
        endpoint: [6; 32],
        provider_endpoint: [7; 32],
        secret_digest: [8; 32],
        consent,
        request_bytes: request.canonical(),
        request_digest: request.digest(),
        request,
    })
    .unwrap();
    job.phase = Phase::AdmissionPending;
    job.revision = 1;
    job
}

#[test]
fn early_refusal_is_a_bounded_retry_explanation_not_a_terminal_result_or_new_request() {
    let job = pending();
    let before = job.canonical().unwrap();
    let queue = Queue::new();
    let work = Work {
        profile: job.intent.expected_profile,
        operation: job.intent.id,
        code: None,
        active: queue.active.clone(),
        outcomes: queue.outcomes.clone(),
    };
    for (reason, expected) in [
        (protocol::Refusal::Expired, WorkspaceJoinProblem::Expired),
        (
            protocol::Refusal::Cancelled,
            WorkspaceJoinProblem::Cancelled,
        ),
        (protocol::Refusal::Consumed, WorkspaceJoinProblem::Consumed),
        (
            protocol::Refusal::Invalid,
            WorkspaceJoinProblem::InvalidCode,
        ),
        (
            protocol::Refusal::Unsupported,
            WorkspaceJoinProblem::UnsupportedPolicy,
        ),
        (
            protocol::Refusal::Pending,
            WorkspaceJoinProblem::RedeemerUnavailable,
        ),
    ] {
        work.record_problem(problem(reason));
        let failure = queue
            .outcomes
            .lock()
            .unwrap()
            .get(&(work.profile, work.operation))
            .copied();
        let status = observe(&job, false, failure);
        assert!(
            matches!(status.state, WorkspaceJoinState::RetryLocal { step: WorkspaceJoinStep::Admission, reason, .. } if reason == expected)
        );
        assert!(!status.may_resume_locally);
        assert_eq!(job.canonical().unwrap(), before);
        assert!(job.result_bytes.is_none());
    }
}

#[test]
fn bounded_queue_deduplicates_saturation_and_drop_releases_only_owned_active_keys() {
    let queue = Queue::new();
    let mut receiver = queue.take().unwrap();
    let profile = ProfileId::new();
    let ids: Vec<_> = (0..9).map(|_| WorkspaceAdoptionId::new()).collect();
    for id in &ids[..8] {
        queue.enqueue(profile, *id, None).unwrap();
    }
    queue.enqueue(profile, ids[0], None).unwrap();
    assert!(queue.enqueue(profile, ids[8], None).is_err());
    assert_eq!(queue.active.lock().unwrap().len(), 8);
    assert!(!queue.active.lock().unwrap().contains(&(profile, ids[8])));
    for _ in 0..8 {
        drop(receiver.try_recv().unwrap());
    }
    assert!(receiver.try_recv().is_err());
    assert!(queue.active.lock().unwrap().is_empty());
}
