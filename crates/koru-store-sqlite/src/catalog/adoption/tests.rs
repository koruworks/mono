// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::admission::workspace::{Closure, Decision, WorkspaceResult};
use koru_store_core::admission::{Digest, Invitation, Mode, Request, Target};
use koru_store_core::adoption::AllocationNonce;
use koru_store_core::adoption::{Consent, Intent};
use koru_store_core::collaboration::{
    Actor, BindingEvidenceId, Disclosure, FactId, Role, effect_digest,
};

fn fixture() -> (SqliteCatalog, Job) {
    let mut catalog = SqliteCatalog::in_memory().unwrap();
    let profile = Profile::new(
        "Joiner",
        Locale::parse("en").unwrap(),
        Timestamp::from_millis(1),
    )
    .unwrap();
    catalog.put_profile(&profile).unwrap();
    let consent = Consent {
        workspace: WorkspaceId::new(),
        genesis: FactId([1; 32]),
        instance: koru_store_core::ids::AdmissionInvitationId::new(),
        policy: FactId([2; 32]),
        policy_digest: Digest([3; 32]),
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
        invitation: Invitation {
            target: Target::Workspace(consent.workspace),
            instance: consent.instance,
            mode: consent.mode,
            policy: Digest(consent.policy.0),
            digest: consent.policy_digest,
            expires_at_ms: 100,
        },
        claimant: profile.id,
        effect: effect_digest(consent.role, consent.disclosure).unwrap(),
    };
    let job = Job::accepted(Intent {
        id: WorkspaceAdoptionId::new(),
        scope: catalog.local_user_scope().unwrap(),
        expected_profile: profile.id,
        actor: Actor {
            profile: profile.id,
            device: [4; 16],
            binding: BindingEvidenceId([5; 32]),
        },
        member_profile: koru_store_core::collaboration::MemberProfile {
            name: "Joiner".into(),
            color: None,
        },
        endpoint: [6; 32],
        provider_endpoint: [19; 32],
        secret_digest: [17; 32],
        consent,
        request_bytes: request.canonical(),
        request_digest: request.digest(),
        request,
    })
    .unwrap();
    (catalog, job)
}

#[test]
fn exact_cas_replays_without_effect_and_stale_worker_has_no_effect() {
    let (mut catalog, job) = fixture();
    let mut effects = 0;
    catalog
        .transition_adoption(None, &job, &mut || {
            effects += 1;
            Ok(())
        })
        .unwrap();
    catalog
        .transition_adoption(None, &job, &mut || {
            effects += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(effects, 1);
    let mut next = job.clone();
    next.revision += 1;
    next.phase = Phase::AdmissionPending;
    catalog
        .transition_adoption(Some(&job), &next, &mut || {
            effects += 1;
            Ok(())
        })
        .unwrap();
    assert!(
        catalog
            .transition_adoption(
                Some(&job),
                &Job {
                    intent: Intent {
                        id: WorkspaceAdoptionId::new(),
                        ..next.intent.clone()
                    },
                    ..next.clone()
                },
                &mut || {
                    effects += 1;
                    Ok(())
                }
            )
            .is_err()
    );
    assert_eq!(effects, 2);
    assert_eq!(
        catalog
            .adoption_job(job.intent.expected_profile, job.intent.id)
            .unwrap(),
        Some(next.clone())
    );
    assert!(
        catalog
            .adoption_job(ProfileId::new(), job.intent.id)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        catalog
            .adoption_jobs(job.intent.expected_profile, None, 10)
            .unwrap(),
        vec![next]
    );
}

#[test]
fn competing_job_and_failed_effect_leave_original_intent_unchanged() {
    let (mut catalog, job) = fixture();
    assert!(
        catalog
            .transition_adoption(None, &job, &mut || Err(Error::bare(Code::StorageFailed)))
            .is_err()
    );
    assert!(
        catalog
            .adoption_job(job.intent.expected_profile, job.intent.id)
            .unwrap()
            .is_none()
    );
    catalog
        .transition_adoption(None, &job, &mut || Ok(()))
        .unwrap();
    let mut other = job.clone();
    other.intent.id = WorkspaceAdoptionId::new();
    let mut called = false;
    assert!(
        catalog
            .transition_adoption(None, &other, &mut || {
                called = true;
                Ok(())
            })
            .is_err()
    );
    assert!(!called);
    assert_eq!(
        catalog
            .adoption_job(job.intent.expected_profile, job.intent.id)
            .unwrap(),
        Some(job)
    );
}

fn result(job: &Job, decision: Decision) -> WorkspaceResult {
    WorkspaceResult {
        request: job.intent.request.clone(),
        decision,
        policy: job.intent.consent.policy,
        basis: vec![],
        resource_generation: 1,
        resource_transfer: koru_store_core::ids::AdmissionTransferId::new(),
        decided_at_ms: 1,
    }
}
fn next(old: &Job, phase: Phase) -> Job {
    let mut job = old.clone();
    job.revision += 1;
    job.phase = phase;
    job
}
fn save(catalog: &mut SqliteCatalog, old: &Job, new: &Job) {
    catalog
        .transition_adoption(Some(old), new, &mut || Ok(()))
        .unwrap();
}

#[test]
fn same_intent_stale_nonce_is_rejected_by_durable_cas_before_effect() {
    use koru_store_core::collaboration::{Action, FactBody, Generation, SignedFact};
    let (mut catalog, accepted) = fixture();
    catalog
        .transition_adoption(None, &accepted, &mut || Ok(()))
        .unwrap();
    let pending = next(&accepted, Phase::AdmissionPending);
    save(&mut catalog, &accepted, &pending);
    let fact = SignedFact {
        body: FactBody {
            workspace: accepted.intent.consent.workspace,
            governance: DocumentId::new(),
            genesis: accepted.intent.consent.genesis,
            actor: accepted.intent.actor.clone(),
            issuer_generation: Generation::Initial,
            dependencies: Default::default(),
            action: Action::Grant {
                target: accepted.intent.expected_profile,
                role: accepted.intent.consent.role,
                expected: None,
                pin: Some(accepted.intent.actor.binding),
            },
        },
        signature: vec![0; 64],
    };
    let result = result(
        &accepted,
        Decision::Admitted {
            generation: Generation::Granted(fact.id().unwrap()),
            fact,
        },
    );
    let mut admitted = next(&pending, Phase::Admitted);
    admitted.result_bytes = Some(result.canonical().unwrap());
    admitted.result_digest = Some(result.digest().unwrap());
    save(&mut catalog, &pending, &admitted);
    let reserved = next(
        &admitted,
        Phase::Reserved {
            allocation: AllocationNonce([21; 32]),
        },
    );
    save(&mut catalog, &admitted, &reserved);
    let newer = next(
        &reserved,
        Phase::Reserved {
            allocation: AllocationNonce([22; 32]),
        },
    );
    save(&mut catalog, &reserved, &newer);
    let stale = next(
        &reserved,
        Phase::Allocated {
            allocation: AllocationNonce([21; 32]),
            receipt: Digest([23; 32]),
        },
    );
    stale.follows(&reserved).unwrap(); // Valid candidate: only the durable CAS can refuse it.
    let mut called = false;
    assert!(
        catalog
            .transition_adoption(Some(&reserved), &stale, &mut || {
                called = true;
                Ok(())
            })
            .is_err()
    );
    assert!(!called);
    assert_eq!(
        catalog
            .adoption_job(accepted.intent.expected_profile, accepted.intent.id)
            .unwrap(),
        Some(newer)
    );
}

#[test]
fn terminal_exact_outcome_releases_only_its_own_active_operation() {
    let (mut catalog, accepted) = fixture();
    catalog
        .transition_adoption(None, &accepted, &mut || Ok(()))
        .unwrap();
    let pending = next(&accepted, Phase::AdmissionPending);
    save(&mut catalog, &accepted, &pending);
    assert!(
        next(&pending, Phase::Cancelled).follows(&pending).is_err(),
        "uncertain send cannot be forgotten"
    );
    let terminal = result(
        &accepted,
        Decision::Closed {
            reason: Closure::Expired,
            membership: None,
        },
    );
    let mut closed = next(
        &pending,
        Phase::Closed {
            reason: Closure::Expired,
        },
    );
    closed.result_bytes = Some(terminal.canonical().unwrap());
    closed.result_digest = Some(terminal.digest().unwrap());
    save(&mut catalog, &pending, &closed);
    let mut fresh = accepted.clone();
    fresh.intent.id = WorkspaceAdoptionId::new();
    fresh.intent.consent.instance = koru_store_core::ids::AdmissionInvitationId::new();
    fresh.intent.request.invitation.instance = fresh.intent.consent.instance;
    fresh.intent.request_bytes = fresh.intent.request.canonical();
    fresh.intent.request_digest = fresh.intent.request.digest();
    catalog
        .transition_adoption(None, &fresh, &mut || Ok(()))
        .unwrap();
    catalog
        .transition_adoption(Some(&pending), &closed, &mut || {
            panic!("terminal replay has no effect")
        })
        .unwrap();
    let mut competing = fresh.clone();
    competing.intent.id = WorkspaceAdoptionId::new();
    assert!(
        catalog
            .transition_adoption(None, &competing, &mut || Ok(()))
            .is_err(),
        "old terminal retry cannot release new job"
    );
    let cancelled = next(&fresh, Phase::Cancelled);
    save(&mut catalog, &fresh, &cancelled);
    catalog
        .transition_adoption(None, &competing, &mut || Ok(()))
        .unwrap();
}

#[test]
fn listing_rejects_a_valid_job_stored_under_the_wrong_cursor_key() {
    let (mut catalog, job) = fixture();
    catalog
        .transition_adoption(None, &job, &mut || Ok(()))
        .unwrap();
    let wrong = job_key(job.intent.expected_profile, WorkspaceAdoptionId::new());
    catalog
        .connection
        .execute(
            "UPDATE store_state SET key=?1 WHERE key=?2",
            params![wrong, job_key(job.intent.expected_profile, job.intent.id)],
        )
        .unwrap();
    assert_eq!(
        catalog
            .adoption_jobs(job.intent.expected_profile, None, 10)
            .unwrap_err()
            .code(),
        Code::CorruptState
    );
}
