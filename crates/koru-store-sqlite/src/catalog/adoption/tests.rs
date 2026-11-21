// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::admission::workspace::{Closure, Decision, WorkspaceResult};
use koru_store_core::admission::{Digest, Invitation, Mode, Request, Target};
use koru_store_core::adoption::AllocationNonce;
use koru_store_core::adoption::{Consent, Intent};
use koru_store_core::collaboration::{
    Actor, BindingEvidenceId, Disclosure, FactId, Role, effect_digest,
};

struct PromotionReceipt(koru_store_core::adoption::AllocationReceipt);

#[test]
fn supersession_releases_only_its_own_slot_after_successful_retirement_and_never_resurrects() {
    let (mut catalog, promoted, complete, publication) = promoted_fixture();
    let retained = promoted.phase.retained().unwrap();
    let retiring = next(
        &promoted,
        Phase::Retiring {
            allocation: retained.allocation,
            receipt: retained.receipt.unwrap(),
            cut: retained.cut.unwrap(),
        },
    );
    save(&mut catalog, &promoted, &retiring);
    let superseded = next(&retiring, retiring.phase.superseded().unwrap());
    let active = active_key(promoted.intent.consent.workspace);
    let key = job_key(promoted.intent.expected_profile, promoted.intent.id);
    assert!(
        catalog
            .transition_adoption(Some(&retiring), &superseded, &mut || Err(Error::bare(
                Code::StorageFailed
            )))
            .is_err()
    );
    assert_eq!(
        catalog
            .adoption_job(promoted.intent.expected_profile, promoted.intent.id)
            .unwrap(),
        Some(retiring.clone())
    );
    assert_eq!(
        catalog.state(&active).unwrap().as_deref(),
        Some(key.as_str())
    );
    save(&mut catalog, &retiring, &superseded);
    assert!(catalog.state(&active).unwrap().is_none());
    assert_eq!(superseded.result_bytes, promoted.result_bytes);
    let mut intent = promoted.intent.clone();
    intent.id = WorkspaceAdoptionId::new();
    let newer = Job::accepted(intent).unwrap();
    catalog
        .transition_adoption(None, &newer, &mut || Ok(()))
        .unwrap();
    let new_key = job_key(newer.intent.expected_profile, newer.intent.id);
    let mut effects = 0;
    catalog
        .transition_adoption(Some(&retiring), &superseded, &mut || {
            effects += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(effects, 0);
    assert_eq!(
        catalog.state(&active).unwrap().as_deref(),
        Some(new_key.as_str())
    );
    assert!(
        catalog
            .publish_adoption(&promoted, &complete, &publication, &mut || {
                effects += 1;
                Ok(())
            })
            .is_err()
    );
    assert_eq!(effects, 0);
    assert!(catalog.workspaces().unwrap().is_empty());
    assert_eq!(
        catalog.state(&active).unwrap().as_deref(),
        Some(new_key.as_str())
    );
}

#[test]
fn retained_root_unit_blocks_retirement_before_its_owned_callback() {
    let (mut catalog, promoted, _, publication) = promoted_fixture();
    catalog
        .commit_root_catalog_units(
            promoted.intent.scope,
            std::slice::from_ref(publication.unit()),
        )
        .unwrap();
    let owned = promoted.phase.retained().unwrap();
    let retiring = next(
        &promoted,
        Phase::Retiring {
            allocation: owned.allocation,
            receipt: owned.receipt.unwrap(),
            cut: owned.cut.unwrap(),
        },
    );
    let mut moved = false;
    assert_eq!(
        catalog
            .transition_adoption(Some(&promoted), &retiring, &mut || {
                moved = true;
                Ok(())
            })
            .unwrap_err()
            .code(),
        Code::WorkspaceExists
    );
    assert!(!moved);
    assert_eq!(
        catalog
            .adoption_job(promoted.intent.expected_profile, promoted.intent.id)
            .unwrap(),
        Some(promoted)
    );
}

#[test]
fn future_phase_preserves_exact_raw_job_and_active_key_and_runs_no_owned_effect() {
    for tag in ["retiring_v2", "superseded_v2"] {
        let (mut catalog, job) = fixture();
        catalog
            .transition_adoption(None, &job, &mut || Ok(()))
            .unwrap();
        let key = koru_store_core::adoption::job_key(job.intent.expected_profile, job.intent.id);
        let active = koru_store_core::adoption::active_key(job.intent.consent.workspace);
        let mut value = serde_json::to_value(&job).unwrap();
        value["phase"] = serde_json::json!({"phase": tag});
        let raw = serde_json::to_string(&value).unwrap();
        catalog.set_state(&key, &raw).unwrap();
        assert!(
            catalog
                .adoption_job(job.intent.expected_profile, job.intent.id)
                .is_err()
        );
        assert!(
            catalog
                .adoption_jobs(job.intent.expected_profile, None, 32)
                .is_err()
        );
        let mut pending = job.clone();
        pending.revision += 1;
        pending.phase = Phase::AdmissionPending;
        let mut effects = 0;
        assert!(
            catalog
                .transition_adoption(Some(&job), &pending, &mut || {
                    effects += 1;
                    Ok(())
                })
                .is_err()
        );
        let mut other = job.clone();
        other.intent.id = WorkspaceAdoptionId::new();
        assert!(
            catalog
                .transition_adoption(None, &other, &mut || {
                    effects += 1;
                    Ok(())
                })
                .is_err()
        );
        assert_eq!(effects, 0);
        assert_eq!(catalog.state(&key).unwrap().as_deref(), Some(raw.as_str()));
        assert_eq!(
            catalog.state(&active).unwrap().as_deref(),
            Some(key.as_str())
        );
        assert!(catalog.workspaces().unwrap().is_empty());
    }
}
impl koru_store_core::adoption::OwnedPromotion for PromotionReceipt {
    fn receipt(&self) -> &koru_store_core::adoption::AllocationReceipt {
        &self.0
    }
    fn promote(&mut self, _: &Job) -> Result<()> {
        Err(Error::bare(Code::Forbidden))
    }
}

fn promoted_fixture() -> (
    SqliteCatalog,
    Job,
    Job,
    koru_store_core::adoption::Publication,
) {
    use koru_store_core::collaboration::{Action, FactBody, Generation, SignedFact};
    let (catalog, mut job) = fixture();
    let governance = DocumentId::new();
    let manifest = DocumentId::new();
    use koru_store_core::bootstrap::{Entry, Identity, Index};
    use koru_store_core::collaboration::{ResourceDescriptor, ResourceKind};
    let mut entries = vec![Entry {
        identity: Identity::BlobAuthority,
        descriptor: None,
        application_kind: None,
        position: Digest([32; 32]),
    }];
    for (resource, kind) in [
        (manifest, ResourceKind::Manifest),
        (governance, ResourceKind::Governance),
    ] {
        entries.push(Entry {
            identity: Identity::Current { document: resource },
            descriptor: Some(ResourceDescriptor {
                workspace: job.intent.consent.workspace,
                genesis: job.intent.consent.genesis,
                resource,
                kind,
                format: 3,
            }),
            application_kind: None,
            position: Digest([33; 32]),
        });
    }
    entries.sort_by(|a, b| a.identity.cmp(&b.identity));
    let index = Index {
        workspace: job.intent.consent.workspace,
        genesis: job.intent.consent.genesis,
        manifest,
        governance,
        entries,
    }
    .verify()
    .unwrap();
    let cut = index.digest();
    let grant = SignedFact {
        body: FactBody {
            workspace: job.intent.consent.workspace,
            governance,
            genesis: job.intent.consent.genesis,
            actor: job.intent.actor.clone(),
            issuer_generation: Generation::Initial,
            dependencies: Default::default(),
            action: Action::Grant {
                target: job.intent.expected_profile,
                role: job.intent.consent.role,
                expected: None,
                pin: Some(job.intent.actor.binding),
            },
        },
        signature: vec![0; 64],
    };
    let generation = Generation::Granted(grant.id().unwrap());
    let result = result(
        &job,
        Decision::Admitted {
            fact: grant,
            generation,
        },
    );
    job.result_bytes = Some(result.canonical().unwrap());
    job.result_digest = Some(result.digest().unwrap());
    let mut name = koru_store_core::adoption::MemberName {
        body: FactBody {
            workspace: job.intent.consent.workspace,
            governance,
            genesis: job.intent.consent.genesis,
            actor: job.intent.actor.clone(),
            issuer_generation: generation,
            dependencies: Default::default(),
            action: Action::SetMemberProfile(job.intent.member_profile.clone()),
        },
        committed: None,
        acknowledged_cut: Some(cut),
    };
    let name_id = name.fact_id().unwrap();
    name.committed = Some(name_id);
    job.member_name = Some(name);
    job.revision = 10;
    job.phase = Phase::Receiving {
        allocation: AllocationNonce([29; 32]),
        receipt: Digest([30; 32]),
        cut,
    };
    let promotion =
        PromotionReceipt(koru_store_core::adoption::AllocationReceipt::for_job(&job).unwrap());
    let receipt = promotion.0.digest().unwrap();
    job.phase = Phase::Promoted {
        allocation: AllocationNonce([29; 32]),
        receipt,
        cut,
    };
    let complete = next(
        &job,
        Phase::Complete {
            allocation: AllocationNonce([29; 32]),
            receipt,
            cut,
            name: name_id,
        },
    );
    let mut workspace = Workspace::new(
        job.intent.expected_profile,
        "Joined",
        Timestamp::from_millis(1),
    )
    .unwrap();
    workspace.id = job.intent.consent.workspace;
    let root =
        koru_store_core::root_catalog::WorkspaceCatalogUnit::create(workspace.id, 41).unwrap();
    root.set_placement(Some(workspace.owner), job.intent.id.as_uuid())
        .unwrap();
    let publication = koru_store_core::adoption::Publication::new(
        &complete,
        workspace.clone(),
        root.snapshot().unwrap(),
        &index,
        &promotion,
    )
    .unwrap();
    let mut changed = index.index().clone();
    changed
        .entries
        .retain(|entry| entry.identity != Identity::Current { document: manifest });
    assert!(
        changed.verify().is_err(),
        "omitting a required route is structurally incomplete"
    );
    let mut changed = index.index().clone();
    let replacement = DocumentId::new();
    changed.manifest = replacement;
    for entry in &mut changed.entries {
        if entry.identity == (Identity::Current { document: manifest }) {
            entry.identity = Identity::Current {
                document: replacement,
            };
            entry.descriptor.as_mut().unwrap().resource = replacement;
        }
    }
    changed.entries.sort_by(|a, b| a.identity.cmp(&b.identity));
    let changed = changed.verify().unwrap();
    assert!(
        koru_store_core::adoption::Publication::new(
            &complete,
            workspace.clone(),
            root.snapshot().unwrap(),
            &changed,
            &promotion
        )
        .is_err(),
        "a replaced route changes the pinned cut"
    );
    let mut wrong = promotion.0.clone();
    wrong.allocation = AllocationNonce([88; 32]);
    assert!(
        koru_store_core::adoption::Publication::new(
            &complete,
            workspace,
            root.snapshot().unwrap(),
            &index,
            &PromotionReceipt(wrong)
        )
        .is_err(),
        "another promoted allocation cannot authorize this root"
    );
    catalog
        .connection
        .execute(
            "INSERT INTO store_state(key,value) VALUES(?1,?2)",
            params![
                job_key(job.intent.expected_profile, job.intent.id),
                job.canonical().unwrap()
            ],
        )
        .unwrap();
    catalog
        .connection
        .execute(
            "INSERT INTO store_state(key,value) VALUES(?1,?2)",
            params![
                active_key(job.intent.consent.workspace),
                job_key(job.intent.expected_profile, job.intent.id)
            ],
        )
        .unwrap();
    (catalog, job, complete, publication)
}

#[test]
fn complete_job_and_every_route_publish_atomically_and_exact_retry_is_read_only() {
    let (mut catalog, job, complete, publication) = promoted_fixture();
    assert!(
        catalog
            .transition_adoption(Some(&job), &complete, &mut || Ok(()))
            .is_err()
    );
    assert!(
        catalog
            .publish_adoption(&job, &complete, &publication, &mut || Err(Error::bare(
                Code::Forbidden
            )))
            .is_err()
    );
    assert_eq!(
        catalog
            .adoption_job(job.intent.expected_profile, job.intent.id)
            .unwrap(),
        Some(job.clone())
    );
    let count: i64 = catalog
        .connection
        .query_row("SELECT COUNT(*) FROM workspaces", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
    let mut effects = 0;
    catalog
        .publish_adoption(&job, &complete, &publication, &mut || {
            effects += 1;
            Ok(())
        })
        .unwrap();
    catalog
        .publish_adoption(&job, &complete, &publication, &mut || {
            effects += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(effects, 1);
    assert_eq!(
        catalog
            .adoption_job(job.intent.expected_profile, job.intent.id)
            .unwrap(),
        Some(complete)
    );
    let count: i64 = catalog
        .connection
        .query_row(
            "SELECT COUNT(*) FROM document_locations WHERE workspace_id=?1",
            [job.intent.consent.workspace.to_storage()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count as usize, publication.locations().len());
    let count: i64 = catalog
        .connection
        .query_row(
            "SELECT COUNT(*) FROM root_catalog_units WHERE subject_id=?1",
            [job.intent.consent.workspace.to_storage()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn retained_root_without_listing_blocks_join_publication_and_keeps_job() {
    let (mut catalog, job, complete, publication) = promoted_fixture();
    root_catalog::commit_root_catalog_unit(
        &catalog.connection,
        job.intent.scope,
        publication.unit(),
    )
    .unwrap();
    assert_eq!(
        catalog
            .publish_adoption(&job, &complete, &publication, &mut || Ok(()))
            .unwrap_err()
            .code(),
        Code::WorkspaceExists
    );
    assert_eq!(
        catalog
            .adoption_job(job.intent.expected_profile, job.intent.id)
            .unwrap(),
        Some(job)
    );
    let count: i64 = catalog
        .connection
        .query_row("SELECT COUNT(*) FROM document_locations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

/// **After Remove copy has been purged, a fresh Join under the same id is
/// still refused.** What the purge leaves is exactly this: no `workspaces`
/// row, no document routes, and the root unit with the deletion and its
/// purge evidence, kept so a stale replica can never resurrect the
/// workspace. The Join's publication reads any retained root history as the
/// workspace existing, so it answers `workspace_exists` and keeps its job.
/// Letting it through needs the root unit to say that a purged workspace may
/// be joined again under the same id, which the unit cannot express today.
#[test]
fn a_purged_former_copy_still_blocks_a_fresh_join_under_its_id() {
    let (mut catalog, job, complete, publication) = promoted_fixture();
    let workspace = job.intent.consent.workspace;
    let unit = koru_store_core::root_catalog::WorkspaceCatalogUnit::create(workspace, 51).unwrap();
    unit.set_placement(Some(job.intent.expected_profile), uuid::Uuid::new_v4())
        .unwrap();
    let deletion = koru_store_core::ids::DeletionId::new();
    unit.record_deletion(
        deletion,
        &koru_store_core::root_catalog::DeletionRecord::new(1, None),
    )
    .unwrap();
    unit.record_purge(
        deletion,
        &koru_store_core::root_catalog::PurgeRecord { at_ms: 2 },
    )
    .unwrap();
    root_catalog::commit_root_catalog_unit(
        &catalog.connection,
        job.intent.scope,
        &koru_store_core::ports::RootCatalogUnitCommit {
            unit: CatalogUnitRef::Workspace { workspace },
            snapshot: unit.snapshot().unwrap(),
            expected_revision: None,
        },
    )
    .unwrap();
    assert!(catalog.workspace(workspace).unwrap().is_none());
    assert_eq!(
        catalog
            .publish_adoption(&job, &complete, &publication, &mut || Ok(()))
            .unwrap_err()
            .code(),
        Code::WorkspaceExists
    );
    assert_eq!(
        catalog
            .adoption_job(job.intent.expected_profile, job.intent.id)
            .unwrap(),
        Some(job)
    );
}

/// **A former copy in the way.** A workspace row with the Join's id blocks
/// its publication whichever Profile holds it and whether or not it is in the
/// Trash: that is the catalog refusal the Join panel names as the copy being
/// in the way. The Join's job is kept for a later retry.
#[test]
fn a_listed_copy_of_another_profile_in_the_trash_blocks_join_publication() {
    let (mut catalog, job, complete, publication) = promoted_fixture();
    let other = Profile::new(
        "Other persona",
        Locale::parse("en").unwrap(),
        Timestamp::from_millis(1),
    )
    .unwrap();
    catalog.put_profile(&other).unwrap();
    let mut copy = Workspace::new(other.id, "Former copy", Timestamp::from_millis(2)).unwrap();
    copy.id = job.intent.consent.workspace;
    catalog.put_workspace(&copy).unwrap();
    catalog
        .set_workspace_deleted(copy.id, Some(Timestamp::from_millis(3)), &[])
        .unwrap();
    assert_eq!(
        catalog
            .publish_adoption(&job, &complete, &publication, &mut || Ok(()))
            .unwrap_err()
            .code(),
        Code::WorkspaceExists
    );
    assert_eq!(
        catalog
            .adoption_job(job.intent.expected_profile, job.intent.id)
            .unwrap(),
        Some(job)
    );
}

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

// ----------------------------------------------------------------- Rejoin
// A rejoin (Q66) runs beside the copy's own finished Join. Each rule below
// has a test that fails when the rule is undone.

/// The copy's own Join, published Complete, and a rejoin job for the same
/// workspace by the same Profile and actor, stored at `phase_of` (Ready or
/// Promoted) beside it. Answers the catalog, the copy's Join, the rejoin job
/// and the rejoin's Complete.
fn rejoin_fixture(promoted: bool) -> (SqliteCatalog, Job, Job, Job) {
    let (mut catalog, job, complete, publication) = promoted_fixture();
    catalog
        .publish_adoption(&job, &complete, &publication, &mut || Ok(()))
        .unwrap();
    let Phase::Promoted { cut, .. } = job.phase else {
        unreachable!("the fixture is Promoted")
    };
    let mut rejoin = job.clone();
    rejoin.intent.id = WorkspaceAdoptionId::new();
    rejoin.phase = Phase::Receiving {
        allocation: AllocationNonce([61; 32]),
        receipt: Digest([30; 32]),
        cut,
    };
    let receipt = koru_store_core::adoption::AllocationReceipt::for_job(&rejoin)
        .unwrap()
        .digest()
        .unwrap();
    rejoin.phase = if promoted {
        Phase::Promoted {
            allocation: AllocationNonce([61; 32]),
            receipt,
            cut,
        }
    } else {
        Phase::Ready {
            allocation: AllocationNonce([61; 32]),
            receipt,
            cut,
        }
    };
    catalog
        .connection
        .execute(
            "INSERT INTO store_state(key,value) VALUES(?1,?2)",
            params![
                job_key(rejoin.intent.expected_profile, rejoin.intent.id),
                rejoin.canonical().unwrap()
            ],
        )
        .unwrap();
    let name = rejoin.member_name.as_ref().unwrap().committed.unwrap();
    let done = next(
        &rejoin,
        Phase::Complete {
            allocation: AllocationNonce([61; 32]),
            receipt,
            cut,
            name,
        },
    );
    (catalog, complete, rejoin, done)
}

fn slot(catalog: &SqliteCatalog, job: &Job) -> Option<String> {
    catalog
        .connection
        .query_row(
            "SELECT value FROM store_state WHERE key=?1",
            [active_key(job.intent.consent.workspace)],
            |r| r.get(0),
        )
        .optional()
        .unwrap()
}

/// **The active slot keeps naming the copy's own Join through a whole
/// rejoin, its finish included.** The copy is opened through that slot
/// (`open_workspace_storage`); a rejoin job that took it would leave the copy
/// unopenable, in this build and in an older one.
#[test]
fn a_rejoin_runs_beside_the_copys_join_and_never_takes_its_slot() {
    let (mut catalog, custodian, promoted, complete) = rejoin_fixture(true);
    let custodian_key = job_key(custodian.intent.expected_profile, custodian.intent.id);
    assert_eq!(
        slot(&catalog, &custodian).as_deref(),
        Some(custodian_key.as_str())
    );
    catalog
        .finish_rejoin(&promoted, &complete, None, &mut || Ok(()))
        .unwrap();
    assert_eq!(
        catalog
            .adoption_job(complete.intent.expected_profile, complete.intent.id)
            .unwrap(),
        Some(complete.clone())
    );
    assert_eq!(
        slot(&catalog, &custodian).as_deref(),
        Some(custodian_key.as_str())
    );
    // An exact retry is read-only and answers the same.
    catalog
        .finish_rejoin(&promoted, &complete, None, &mut || Ok(()))
        .unwrap();
    // A fresh rejoin (the person rejoins once more later) starts beside the
    // same finished Join, and still never takes the slot.
    let again = Job::accepted(Intent {
        id: WorkspaceAdoptionId::new(),
        ..custodian.intent.clone()
    })
    .unwrap();
    catalog
        .transition_adoption(None, &again, &mut || Ok(()))
        .unwrap();
    assert_eq!(
        slot(&catalog, &custodian).as_deref(),
        Some(custodian_key.as_str())
    );
}

/// **Only one unfinished rejoin per workspace and Profile**: the slot no
/// longer serializes them, so the catalog does.
#[test]
fn a_second_unfinished_rejoin_of_the_same_copy_is_refused() {
    let (mut catalog, custodian, _ready, _) = rejoin_fixture(false);
    let second = Job::accepted(Intent {
        id: WorkspaceAdoptionId::new(),
        ..custodian.intent.clone()
    })
    .unwrap();
    let mut called = false;
    assert_eq!(
        catalog
            .transition_adoption(None, &second, &mut || {
                called = true;
                Ok(())
            })
            .unwrap_err()
            .code(),
        Code::IdempotencyConflict
    );
    assert!(!called);
}

/// **A rejoin needs the copy's finished Join and the copy's Profile.** A
/// slot held by an unfinished Join, or a copy placed under another Profile,
/// is the ordinary conflict, before any effect.
#[test]
fn a_rejoin_needs_the_copys_finished_join_and_its_profile() {
    // The slot names a Join that is not finished.
    let (mut catalog, job, _, _) = promoted_fixture();
    let beside = Job::accepted(Intent {
        id: WorkspaceAdoptionId::new(),
        ..job.intent.clone()
    })
    .unwrap();
    assert_eq!(
        catalog
            .transition_adoption(None, &beside, &mut || Ok(()))
            .unwrap_err()
            .code(),
        Code::IdempotencyConflict
    );
    // The copy is placed under another Profile (and no other rejoin is
    // unfinished, so only the placement can refuse).
    let (mut catalog, job, custodian, publication) = promoted_fixture();
    catalog
        .publish_adoption(&job, &custodian, &publication, &mut || Ok(()))
        .unwrap();
    let own = Job::accepted(Intent {
        id: WorkspaceAdoptionId::new(),
        ..custodian.intent.clone()
    })
    .unwrap();
    catalog
        .transition_adoption(None, &own, &mut || Ok(()))
        .expect("beside the copy of its own Profile, a rejoin starts");
    let cancelled = next(&own, Phase::Cancelled);
    catalog
        .transition_adoption(Some(&own), &cancelled, &mut || Ok(()))
        .unwrap();
    let other = Profile::new(
        "Other persona",
        Locale::parse("en").unwrap(),
        Timestamp::from_millis(1),
    )
    .unwrap();
    catalog.put_profile(&other).unwrap();
    catalog
        .connection
        .execute(
            "UPDATE workspaces SET owner=?1 WHERE id=?2",
            params![
                other.id.to_storage(),
                custodian.intent.consent.workspace.to_storage()
            ],
        )
        .unwrap();
    let beside = Job::accepted(Intent {
        id: WorkspaceAdoptionId::new(),
        ..custodian.intent.clone()
    })
    .unwrap();
    assert_eq!(
        catalog
            .transition_adoption(None, &beside, &mut || Ok(()))
            .unwrap_err()
            .code(),
        Code::IdempotencyConflict
    );
}

/// **A failed rejoin is superseded while the copy's row exists**, and its
/// supersession leaves the slot naming the copy's Join. An ordinary Join
/// may not be superseded over a retained row (that refusal stays).
#[test]
fn a_failed_rejoin_is_superseded_while_the_copy_row_exists() {
    let (mut catalog, custodian, ready, _) = rejoin_fixture(false);
    let superseded = next(&ready, ready.phase.superseded().unwrap());
    catalog
        .transition_adoption(Some(&ready), &superseded, &mut || Ok(()))
        .unwrap();
    assert_eq!(
        catalog
            .adoption_job(ready.intent.expected_profile, ready.intent.id)
            .unwrap(),
        Some(superseded)
    );
    assert_eq!(
        slot(&catalog, &custodian),
        Some(job_key(
            custodian.intent.expected_profile,
            custodian.intent.id
        ))
    );
}

/// **The finish routes only the restore's documents, and none away from
/// another workspace.** Documents are no longer merged at a rejoin, so the
/// only routing its finish writes is a former copy's restore out of the
/// Trash. A document already routed to the copy's own workspace is the
/// copy's; one routed to another workspace refuses the whole finish.
#[test]
fn a_rejoin_finish_restores_routes_of_its_own_workspace_only() {
    use koru_store_core::ports::{RootProjection, RootPublication, RootUnitWrite};
    let (mut catalog, custodian, promoted, complete) = rejoin_fixture(true);
    let workspace = catalog
        .workspace(custodian.intent.consent.workspace)
        .unwrap()
        .unwrap();
    let unit = CatalogUnitRef::Workspace {
        workspace: workspace.id,
    };
    let row = catalog
        .root_catalog_unit(custodian.intent.scope, unit)
        .unwrap()
        .unwrap();
    let write = RootUnitWrite::Durable {
        commit: koru_store_core::ports::RootCatalogUnitCommit {
            unit,
            snapshot: row.snapshot.clone(),
            expected_revision: Some(row.revision),
        },
        clear_overlay: false,
    };
    let own: Vec<DocumentId> = catalog
        .connection
        .prepare("SELECT document_id FROM document_locations WHERE workspace_id=?1")
        .unwrap()
        .query_map([workspace.id.to_storage()], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|id| DocumentId::parse(&id.unwrap()).unwrap())
        .collect();
    assert!(!own.is_empty());
    // A document routed to another workspace.
    let mut elsewhere =
        Workspace::new(workspace.owner, "Elsewhere", Timestamp::from_millis(5)).unwrap();
    elsewhere.id = WorkspaceId::new();
    catalog.put_workspace(&elsewhere).unwrap();
    let foreign = DocumentId::new();
    catalog
        .connection
        .execute(
            "INSERT INTO document_locations(document_id,workspace_id) VALUES(?1,?2)",
            params![foreign.to_storage(), elsewhere.id.to_storage()],
        )
        .unwrap();
    let mut taking = own.clone();
    taking.push(foreign);
    let refused = RootPublication {
        units: vec![(unit, write.clone())],
        projections: vec![RootProjection::WorkspaceRestored {
            workspace: &workspace,
            documents: &taking,
        }],
        state: Vec::new(),
    };
    assert_eq!(
        catalog
            .finish_rejoin(&promoted, &complete, Some(&refused), &mut || Ok(()))
            .unwrap_err()
            .code(),
        Code::IdempotencyConflict
    );
    let routed: String = catalog
        .connection
        .query_row(
            "SELECT workspace_id FROM document_locations WHERE document_id=?1",
            [foreign.to_storage()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        routed,
        elsewhere.id.to_storage(),
        "the other workspace keeps its route"
    );
    assert_eq!(
        catalog
            .adoption_job(promoted.intent.expected_profile, promoted.intent.id)
            .unwrap(),
        Some(promoted.clone())
    );
    // Only the copy's own documents: accepted, in the one transaction.
    let accepted = RootPublication {
        units: vec![(unit, write)],
        projections: vec![RootProjection::WorkspaceRestored {
            workspace: &workspace,
            documents: &own,
        }],
        state: Vec::new(),
    };
    catalog
        .finish_rejoin(&promoted, &complete, Some(&accepted), &mut || Ok(()))
        .unwrap();
    assert_eq!(
        catalog
            .adoption_job(complete.intent.expected_profile, complete.intent.id)
            .unwrap(),
        Some(complete)
    );
}

/// **The rejoin finish is only for a job beside the copy's Join**: the Join
/// that holds the slot (an ordinary Join) cannot complete through it, which
/// would publish nothing.
#[test]
fn an_ordinary_join_cannot_finish_as_a_rejoin() {
    let (mut catalog, job, complete, _) = promoted_fixture();
    assert_eq!(
        catalog
            .finish_rejoin(&job, &complete, None, &mut || Ok(()))
            .unwrap_err()
            .code(),
        Code::IdempotencyConflict
    );
    assert_eq!(
        catalog
            .adoption_job(job.intent.expected_profile, job.intent.id)
            .unwrap(),
        Some(job)
    );
}
