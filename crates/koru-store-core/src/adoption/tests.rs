// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::admission::Invitation;
use crate::collaboration::{Action, BindingEvidenceId, FactBody, Generation, SignedFact};

fn accepted() -> Job {
    let profile = ProfileId::new();
    let consent = Consent {
        workspace: WorkspaceId::new(),
        genesis: FactId([1; 32]),
        instance: crate::ids::AdmissionInvitationId::new(),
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
        claimant: profile,
        effect: effect_digest(consent.role, consent.disclosure).unwrap(),
    };
    Job::accepted(Intent {
        id: WorkspaceAdoptionId::new(),
        scope: UserScopeId::new(),
        expected_profile: profile,
        actor: Actor {
            profile,
            device: [4; 16],
            binding: BindingEvidenceId([5; 32]),
        },
        member_profile: crate::collaboration::MemberProfile {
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
    .unwrap()
}

fn advance(old: &Job, phase: Phase) -> Job {
    let mut next = old.clone();
    next.revision += 1;
    next.phase = phase;
    next
}

fn admitted() -> Job {
    let pending = advance(&accepted(), Phase::AdmissionPending);
    let mut job = advance(&pending, Phase::Admitted);
    let fact = SignedFact {
        body: FactBody {
            workspace: job.intent.consent.workspace,
            governance: crate::DocumentId::new(),
            genesis: job.intent.consent.genesis,
            actor: job.intent.actor.clone(),
            issuer_generation: Generation::Initial,
            dependencies: Default::default(),
            action: Action::Grant {
                target: job.intent.expected_profile,
                role: Role::Viewer,
                expected: None,
                pin: Some(job.intent.actor.binding),
            },
        },
        signature: vec![0; 64],
    };
    let result = WorkspaceResult {
        request: job.intent.request.clone(),
        policy: job.intent.consent.policy,
        decision: crate::admission::workspace::Decision::Admitted {
            generation: Generation::Granted(fact.id().unwrap()),
            fact,
        },
        basis: vec![],
        resource_generation: 1,
        resource_transfer: crate::ids::AdmissionTransferId::new(),
        decided_at_ms: 1,
    };
    job.result_bytes = Some(result.canonical().unwrap());
    job.result_digest = Some(result.digest().unwrap());
    job.follows(&pending).unwrap();
    job
}

#[test]
fn retained_request_is_reconstructible_canonical_and_actor_pinned() {
    let job = accepted();
    assert_eq!(Job::decode(&job.canonical().unwrap()).unwrap(), job);
    let mut altered = job.clone();
    altered.intent.request_bytes[0] ^= 1;
    assert!(altered.validate().is_err());
    let mut altered = job.clone();
    altered.intent.expected_profile = ProfileId::new();
    assert!(altered.validate().is_err());
    let mut altered = job.clone();
    altered.intent.consent.disclosure.trash = false;
    assert!(altered.validate().is_err());
    let pending = advance(&job, Phase::AdmissionPending);
    pending.follows(&job).unwrap();
    let mut changed = pending.clone();
    changed.intent.member_profile.name = "Changed after Accept".into();
    assert!(
        changed.follows(&job).is_err(),
        "accepted public name cannot silently change"
    );
    let mut changed = pending.clone();
    changed.intent.secret_digest = [18; 32];
    assert!(
        changed.follows(&job).is_err(),
        "repasted credential cannot replace retained intent"
    );
    for provider in [false, true] {
        let mut changed = pending.clone();
        if provider {
            changed.intent.provider_endpoint = [20; 32];
        } else {
            changed.intent.endpoint = [20; 32];
        }
        assert!(
            changed.follows(&job).is_err(),
            "neither endpoint can switch on exact retry"
        );
    }
    assert!(advance(&job, Phase::Admitted).follows(&job).is_err());
}

#[test]
fn fresh_cut_uses_new_nonce_and_cannot_revive_old_worker() {
    let admitted = admitted();
    let old = AllocationNonce([11; 32]);
    let new = AllocationNonce([12; 32]);
    let reserved = advance(&admitted, Phase::Reserved { allocation: old });
    reserved.follows(&admitted).unwrap();
    let allocated = advance(
        &reserved,
        Phase::Allocated {
            allocation: old,
            receipt: Digest([13; 32]),
        },
    );
    allocated.follows(&reserved).unwrap();
    let receiving = advance(
        &allocated,
        Phase::Receiving {
            allocation: old,
            receipt: Digest([13; 32]),
            cut: Digest([14; 32]),
        },
    );
    receiving.follows(&allocated).unwrap();
    let ready = advance(
        &receiving,
        Phase::Ready {
            allocation: old,
            receipt: Digest([13; 32]),
            cut: Digest([14; 32]),
        },
    );
    ready.follows(&receiving).unwrap();
    for state in [&allocated, &receiving, &ready] {
        let restarted = advance(state, Phase::Reserved { allocation: new });
        restarted.follows(state).unwrap();
        assert!(
            advance(state, Phase::Reserved { allocation: old })
                .follows(state)
                .is_err()
        );
        assert!(
            advance(&restarted, ready.phase.clone())
                .follows(&restarted)
                .is_err()
        );
    }
    let promoted = advance(
        &ready,
        Phase::Promoted {
            allocation: old,
            receipt: Digest([13; 32]),
            cut: Digest([14; 32]),
        },
    );
    promoted.follows(&ready).unwrap();
    assert!(
        advance(&promoted, Phase::Reserved { allocation: new })
            .follows(&promoted)
            .is_err()
    );
    let mut changed = ready.clone();
    changed.result_bytes.as_mut().unwrap().push(0);
    assert!(changed.validate().is_err());
}
