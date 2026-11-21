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
            icon: None,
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

#[test]
fn future_phase_is_rejected_by_the_actual_format1_reader_before_validation_or_fallback() {
    for tag in ["retiring_v2", "superseded_v2"] {
        let mut value = serde_json::to_value(admitted()).unwrap();
        value["phase"] = serde_json::json!({"phase": tag});
        let encoded = serde_json::to_string(&value).unwrap();
        let error = serde_json::from_str::<Job>(&encoded).unwrap_err();
        assert!(error.to_string().contains("unknown variant"));
        assert_eq!(
            Job::decode(&encoded).unwrap_err().code(),
            Code::CorruptState
        );
    }
}

#[test]
fn supersession_retains_exact_result_and_allocation_and_cannot_forget_uncertain_admission() {
    assert!(accepted().phase.superseded().is_err());
    assert!(Phase::AdmissionPending.superseded().is_err());
    let admitted = admitted();
    let terminal = advance(&admitted, admitted.phase.superseded().unwrap());
    terminal.follows(&admitted).unwrap();
    assert_eq!(terminal.result_bytes, admitted.result_bytes);
    assert_eq!(
        Job::decode(&terminal.canonical().unwrap()).unwrap(),
        terminal
    );
    assert!(
        advance(
            &terminal,
            Phase::Reserved {
                allocation: AllocationNonce([55; 32])
            }
        )
        .follows(&terminal)
        .is_err()
    );
    let allocation = AllocationNonce([42; 32]);
    let reserved = advance(&admitted, Phase::Reserved { allocation });
    let receipt = AllocationReceipt::for_job(&reserved)
        .unwrap()
        .digest()
        .unwrap();
    let allocated = advance(
        &reserved,
        Phase::Allocated {
            allocation,
            receipt,
        },
    );
    let receiving = advance(
        &allocated,
        Phase::Receiving {
            allocation,
            receipt,
            cut: Digest([43; 32]),
        },
    );
    let terminal = advance(&receiving, receiving.phase.superseded().unwrap());
    terminal.follows(&receiving).unwrap();
    assert_eq!(terminal.phase.retained(), receiving.phase.retained());
    AllocationReceipt::for_job(&receiving)
        .unwrap()
        .check_job(&terminal)
        .unwrap();
    let mut wrong = terminal.clone();
    if let Phase::Superseded {
        retained: Some(owned),
    } = &mut wrong.phase
    {
        owned.allocation = AllocationNonce([44; 32]);
    }
    assert!(wrong.follows(&receiving).is_err());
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
    assert!(
        advance(
            &ready,
            Phase::Promoted {
                allocation: old,
                receipt: Digest([13; 32]),
                cut: Digest([14; 32]),
            }
        )
        .follows(&ready)
        .is_err(),
        "no promotion before durable name and provider acknowledgement"
    );
    let generation = match WorkspaceResult::decode(ready.result_bytes.as_ref().unwrap())
        .unwrap()
        .decision
    {
        crate::admission::workspace::Decision::Admitted { generation, .. } => generation,
        _ => unreachable!(),
    };
    let mut prepared = advance(&ready, ready.phase.clone());
    prepared.member_name = Some(MemberName {
        body: FactBody {
            workspace: ready.intent.consent.workspace,
            governance: crate::DocumentId::new(),
            genesis: ready.intent.consent.genesis,
            actor: ready.intent.actor.clone(),
            issuer_generation: generation,
            dependencies: Default::default(),
            action: Action::SetMemberProfile(ready.intent.member_profile.clone()),
        },
        committed: None,
        acknowledged_cut: None,
    });
    prepared.follows(&ready).unwrap();
    let mut altered = advance(&prepared, prepared.phase.clone());
    altered
        .member_name
        .as_mut()
        .unwrap()
        .body
        .dependencies
        .insert(FactId([91; 32]));
    assert!(
        altered.follows(&prepared).is_err(),
        "retry cannot replace original Agent input"
    );
    let mut committed = advance(&prepared, prepared.phase.clone());
    let fact = committed.member_name.as_ref().unwrap().fact_id().unwrap();
    committed.member_name.as_mut().unwrap().committed = Some(fact);
    committed.follows(&prepared).unwrap();
    assert!(
        advance(
            &committed,
            Phase::Promoted {
                allocation: old,
                receipt: Digest([13; 32]),
                cut: Digest([14; 32]),
            }
        )
        .follows(&committed)
        .is_err(),
        "local durable name is not provider acknowledgement"
    );
    let mut ready = advance(&committed, committed.phase.clone());
    ready.member_name.as_mut().unwrap().acknowledged_cut = Some(Digest([14; 32]));
    ready.follows(&committed).unwrap();
    let promoted = advance(
        &ready,
        Phase::Promoted {
            allocation: old,
            receipt: Digest([13; 32]),
            cut: Digest([14; 32]),
        },
    );
    promoted.follows(&ready).unwrap();
    let retiring = advance(
        &promoted,
        Phase::Retiring {
            allocation: old,
            receipt: Digest([13; 32]),
            cut: Digest([14; 32]),
        },
    );
    retiring.follows(&promoted).unwrap();
    let superseded = advance(&retiring, retiring.phase.superseded().unwrap());
    superseded.follows(&retiring).unwrap();
    assert_eq!(superseded.result_bytes, promoted.result_bytes);
    assert_eq!(superseded.member_name, promoted.member_name);
    assert!(
        advance(&promoted, Phase::Reserved { allocation: new })
            .follows(&promoted)
            .is_err()
    );
    let mut changed = ready.clone();
    changed.result_bytes.as_mut().unwrap().push(0);
    assert!(changed.validate().is_err());
}
