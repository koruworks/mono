// SPDX-License-Identifier: MPL-2.0

//! Real bounded worker and SQLite journal; resource and proof authorities are
//! deliberate fakes. These do not prove resource seat/outbox durability.
use super::*;
use koru_store_api::AppState;
use koru_store_core::collaboration::BindingEvidenceId;
use koru_store_core::ids::{AdmissionInvitationId, AdmissionTransferId, ConversationId};
use koru_store_core::{Locale, ProfileId, Timestamp, WorkspaceId, ports::Catalog};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicUsize, Ordering},
};

struct Evidence {
    invitation: Invitation,
    actors: RwLock<Vec<Actor>>,
    administrator: Actor,
}
impl Authority for Evidence {
    fn verify_request(&self, request: &Request) -> Result<()> {
        if request.invitation == self.invitation && request.effect == Digest([5; 32]) {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn verify_outcome(&self, outcome: &Outcome) -> Result<()> {
        self.verify_request(&outcome.request)?;
        if outcome.result_id == Digest([6; 32]) && outcome.result_digest == Digest([7; 32]) {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn verify_change(&self, change: &Change) -> Result<()> {
        if change.expected().target == self.invitation.target {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn verify_recovery(&self, target: Target, actor: &Actor) -> Result<()> {
        if actor == &self.administrator && target == self.invitation.target {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn with_current(
        &self,
        target: Target,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let current = self.actors.read().unwrap();
        if target != self.invitation.target || !current.contains(actor) {
            return Err(Error::bare(Code::Forbidden));
        }
        effect()
    }
}
struct Fixture {
    client: StoreWorkerClient,
    state: Arc<AppState>,
    evidence: Arc<Evidence>,
    actor: Actor,
    retry: Actor,
    request: Request,
    catalog: SqliteCatalog,
    worker: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.worker.abort();
    }
}
fn fixture(install: bool) -> Fixture {
    let name = koru_sqlite::MemoryName::fresh("admission-worker");
    let catalog = SqliteCatalog::in_named_memory(&name).unwrap();
    let mut store = koru_store_core::service::Store::open(
        SqliteCatalog::in_named_memory(&name).unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let profile = store
        .create_profile(
            "Claimant",
            None,
            None,
            Locale::default(),
            Timestamp::from_millis(1),
        )
        .unwrap()
        .id;
    let actor = Actor {
        profile,
        device: [1; 16],
        binding: BindingEvidenceId([1; 32]),
    };
    let retry = Actor {
        profile,
        device: [2; 16],
        binding: BindingEvidenceId([2; 32]),
    };
    let administrator = Actor {
        profile: ProfileId::new(),
        device: [9; 16],
        binding: BindingEvidenceId([9; 32]),
    };
    let invitation = Invitation {
        // Resource-neutral journal behavior with an opaque resource result: a
        // Workspace outcome is only ever finished from its committed read.
        target: Target::Conversation(ConversationId::new()),
        instance: AdmissionInvitationId::new(),
        mode: Mode::OneOff,
        policy: Digest([3; 32]),
        digest: Digest([4; 32]),
        expires_at_ms: 100,
    };
    let request = Request {
        invitation: invitation.clone(),
        claimant: profile,
        effect: Digest([5; 32]),
    };
    let evidence = Arc::new(Evidence {
        invitation,
        actors: RwLock::new(vec![actor.clone(), retry.clone(), administrator.clone()]),
        administrator,
    });
    let state = Arc::new(AppState::new(store, "memory".into(), "test".into(), 1));
    if install {
        assert!(state.set_admission_authority(evidence.clone()));
    }
    let (requests, receiver) = tokio::sync::mpsc::channel(crate::daemon::WORKER_COMMAND_CAPACITY);
    let client = StoreWorkerClient { requests };
    let worker = tokio::spawn(crate::daemon::dispatch::serve(receiver, state.clone()));
    Fixture {
        client,
        state,
        evidence,
        actor,
        retry,
        request,
        catalog,
        worker,
    }
}
async fn activate(f: &Fixture) -> Coordinator {
    let Reply::Coordinator(inactive) = f
        .client
        .admission(
            Command::Initialize(f.request.invitation.target),
            f.evidence.administrator.clone(),
        )
        .await
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(inactive.status, Status::Inactive);
    let Reply::Coordinator(active) = f
        .client
        .admission(
            Command::Change(Change::Activate {
                expected: inactive,
                generation: 1,
                transfer: AdmissionTransferId::new(),
            }),
            f.evidence.administrator.clone(),
        )
        .await
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    active
}
/// The journal carries the claimant's reference to the resource owner and
/// never reads it; these owners are fakes, so any reference for the actor
/// will do.
fn any_reference(actor: &Actor) -> BindingReference {
    use koru_store_core::profile_units::binding::DeviceIdentity;
    let identity = DeviceIdentity {
        device: actor.device,
        public_key: [7; 32],
        endpoint: [7; 32],
    };
    BindingReference::device_chain(actor.profile, identity, identity, vec![]).unwrap()
}

fn accepted(request: &Request) -> Outcome {
    Outcome {
        request: request.clone(),
        terminal: Terminal::Completed,
        authority_generation: 1,
        decided_at_ms: 99,
        result_id: Digest([6; 32]),
        result_digest: Digest([7; 32]),
    }
}
struct Owner {
    outcome: Option<Outcome>,
    calls: AtomicUsize,
}
impl ResourceOwner for Owner {
    fn admit_or_replay<'a>(
        &'a self,
        _: &'a Request,
        _: &'a Actor,
        _: &'a BindingReference,
        _: &'a Coordinator,
    ) -> Pin<Box<dyn Future<Output = Result<ResourceReply>> + Send + 'a>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(match &self.outcome {
                Some(value) => ResourceReply::Outcome(value.clone()),
                None => ResourceReply::Unknown,
            })
        })
    }
}
struct Paused {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    outcome: Outcome,
    // None models an already durable historical outcome waiting for delivery.
    // Some models a new effect whose final current-binding fence is still due.
    new_effect: Option<Arc<Evidence>>,
    effects: AtomicUsize,
}
impl ResourceOwner for Paused {
    fn admit_or_replay<'a>(
        &'a self,
        _: &'a Request,
        actor: &'a Actor,
        _: &'a BindingReference,
        _: &'a Coordinator,
    ) -> Pin<Box<dyn Future<Output = Result<ResourceReply>> + Send + 'a>> {
        Box::pin(async move {
            self.entered.notify_one();
            self.release.notified().await;
            if let Some(evidence) = &self.new_effect {
                evidence.with_current(
                    self.outcome.request.invitation.target,
                    actor,
                    &mut || {
                        self.effects.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    },
                )?;
            }
            Ok(ResourceReply::Outcome(self.outcome.clone()))
        })
    }
}

#[tokio::test]
async fn missing_host_provider_and_matching_profile_without_binding_refuse_before_mutation() {
    let f = fixture(false);
    assert_eq!(
        f.client
            .admission(
                Command::Initialize(f.request.invitation.target),
                f.actor.clone()
            )
            .await
            .unwrap()
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    assert!(
        f.catalog
            .admission_coordinator(f.request.invitation.target)
            .unwrap()
            .is_none()
    );
    assert!(f.state.set_admission_authority(f.evidence.clone()));
    let expected = activate(&f).await;
    let mut spoof = f.actor.clone();
    spoof.binding = BindingEvidenceId([99; 32]);
    assert_eq!(
        f.client
            .admission(
                Command::Reserve {
                    request: f.request.clone(),
                    expected
                },
                spoof
            )
            .await
            .unwrap()
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    assert!(
        f.catalog
            .admission_read(&f.request.key())
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn current_claimant_is_not_coordinator_administrator() {
    let f = fixture(true);
    assert!(
        f.client
            .admission(
                Command::Initialize(f.request.invitation.target),
                f.actor.clone()
            )
            .await
            .unwrap()
            .is_err()
    );
    assert!(
        f.catalog
            .admission_coordinator(f.request.invitation.target)
            .unwrap()
            .is_none()
    );
    let active = activate(&f).await;
    let transfer = AdmissionTransferId::new();
    let fence = Change::Fence {
        expected: active.clone(),
        transfer,
    };
    assert!(
        f.client
            .admission(Command::Change(fence.clone()), f.actor.clone())
            .await
            .unwrap()
            .is_err()
    );
    assert_eq!(
        f.catalog.admission_coordinator(active.target).unwrap(),
        Some(active)
    );
    let Reply::Coordinator(fenced) = f
        .client
        .admission(Command::Change(fence), f.evidence.administrator.clone())
        .await
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    let change = Change::Activate {
        expected: fenced.clone(),
        generation: 2,
        transfer,
    };
    assert!(
        f.client
            .admission(Command::Change(change.clone()), f.retry.clone())
            .await
            .unwrap()
            .is_err()
    );
    assert_eq!(
        f.catalog.admission_coordinator(fenced.target).unwrap(),
        Some(fenced)
    );
    assert!(
        f.client
            .admission(Command::Change(change), f.evidence.administrator.clone())
            .await
            .unwrap()
            .is_ok()
    );
}

#[tokio::test]
async fn unknown_stays_pending_and_second_verified_device_recovers_exact_expired_result_reference()
{
    let f = fixture(true);
    let expected = activate(&f).await;
    let unknown = Owner {
        outcome: None,
        calls: AtomicUsize::new(0),
    };
    assert!(matches!(
        f.client
            .resolve_admission(
                f.request.clone(),
                f.actor.clone(),
                any_reference(&f.actor),
                expected.clone(),
                &unknown
            )
            .await
            .unwrap()
            .unwrap(),
        Resolution::Pending(_)
    ));
    let owner = Owner {
        outcome: Some(accepted(&f.request)),
        calls: AtomicUsize::new(0),
    };
    let Resolution::Recorded(recorded) = f
        .client
        .resolve_admission(
            f.request.clone(),
            f.retry.clone(),
            any_reference(&f.retry),
            expected.clone(),
            &owner,
        )
        .await
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(recorded.origin, f.actor);
    assert_eq!(recorded.outcome, owner.outcome);
    assert!(matches!(
        f.client
            .resolve_admission(
                f.request.clone(),
                f.actor.clone(),
                any_reference(&f.actor),
                expected,
                &owner
            )
            .await
            .unwrap()
            .unwrap(),
        Resolution::Recorded(_)
    ));
    assert_eq!(
        owner.calls.load(Ordering::SeqCst),
        1,
        "historical journal reference retry does not repeat resource mutation"
    );
    assert!(
        f.request.invitation.expires_at_ms < Timestamp::now().millis(),
        "past expiry is deliberately still recoverable"
    );
}

#[tokio::test]
async fn revocation_before_final_resource_decision_creates_no_new_effect() {
    let f = fixture(true);
    let expected = activate(&f).await;
    let owner = Arc::new(Paused {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
        outcome: accepted(&f.request),
        new_effect: Some(f.evidence.clone()),
        effects: AtomicUsize::new(0),
    });
    let task = {
        let client = f.client.clone();
        let actor = f.actor.clone();
        let request = f.request.clone();
        let owner = owner.clone();
        tokio::spawn(async move {
            client
                .resolve_admission(
                    request,
                    actor.clone(),
                    any_reference(&actor),
                    expected,
                    owner.as_ref(),
                )
                .await
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), owner.entered.notified())
        .await
        .unwrap();
    f.evidence
        .actors
        .write()
        .unwrap()
        .retain(|actor| actor != &f.actor);
    owner.release.notify_one();
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(10), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    assert_eq!(owner.effects.load(Ordering::SeqCst), 0);
    assert!(
        f.catalog
            .admission_read(&f.request.key())
            .unwrap()
            .unwrap()
            .outcome
            .is_none()
    );
}

#[tokio::test]
async fn already_durable_result_wait_releases_worker_and_revocation_requires_admin_reconciliation()
{
    let f = fixture(true);
    let expected = activate(&f).await;
    let owner = Arc::new(Paused {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
        outcome: accepted(&f.request),
        new_effect: None,
        effects: AtomicUsize::new(0),
    });
    let task = {
        let client = f.client.clone();
        let actor = f.actor.clone();
        let request = f.request.clone();
        let expected = expected.clone();
        let owner = owner.clone();
        tokio::spawn(async move {
            client
                .resolve_admission(
                    request,
                    actor.clone(),
                    any_reference(&actor),
                    expected,
                    owner.as_ref(),
                )
                .await
        })
    };
    owner.entered.notified().await;
    let Reply::Claim(Some(pending)) = f
        .client
        .admission(Command::Read(f.request.clone()), f.retry.clone())
        .await
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    assert!(
        pending.outcome.is_none(),
        "worker turn is available during resource wait"
    );
    f.evidence
        .actors
        .write()
        .unwrap()
        .retain(|actor| actor.profile != f.actor.profile);
    owner.release.notify_one();
    assert_eq!(
        task.await.unwrap().unwrap().unwrap_err().code(),
        Code::Forbidden
    );
    assert!(
        f.catalog
            .admission_read(&f.request.key())
            .unwrap()
            .unwrap()
            .outcome
            .is_none()
    );
    let Reply::Claim(Some(recovered)) = f
        .client
        .admission(
            Command::Recover {
                outcome: owner.outcome.clone(),
                expected,
                observation: None,
            },
            f.evidence.administrator.clone(),
        )
        .await
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(recovered.outcome, Some(owner.outcome.clone()));
    assert!(
        f.client
            .admission(Command::Read(f.request.clone()), f.actor.clone())
            .await
            .unwrap()
            .is_err(),
        "historical completion restores no revoked access"
    );
}

#[tokio::test]
async fn coordinator_change_during_resource_wait_refuses_stale_finish_but_preserves_history() {
    let f = fixture(true);
    let expected = activate(&f).await;
    let owner = Arc::new(Paused {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
        outcome: accepted(&f.request),
        new_effect: None,
        effects: AtomicUsize::new(0),
    });
    let task = {
        let client = f.client.clone();
        let actor = f.actor.clone();
        let request = f.request.clone();
        let expected = expected.clone();
        let owner = owner.clone();
        tokio::spawn(async move {
            client
                .resolve_admission(
                    request,
                    actor.clone(),
                    any_reference(&actor),
                    expected,
                    owner.as_ref(),
                )
                .await
        })
    };
    owner.entered.notified().await;
    let transfer = AdmissionTransferId::new();
    let Reply::Coordinator(fenced) = f
        .client
        .admission(
            Command::Change(Change::Fence { expected, transfer }),
            f.evidence.administrator.clone(),
        )
        .await
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    let Reply::Coordinator(next) = f
        .client
        .admission(
            Command::Change(Change::Activate {
                expected: fenced,
                generation: 2,
                transfer,
            }),
            f.evidence.administrator.clone(),
        )
        .await
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    owner.release.notify_one();
    assert_eq!(
        task.await.unwrap().unwrap().unwrap_err().code(),
        Code::IdempotencyConflict
    );
    let Reply::Claim(Some(recovered)) = f
        .client
        .admission(
            Command::Recover {
                outcome: owner.outcome.clone(),
                expected: next,
                observation: None,
            },
            f.evidence.administrator.clone(),
        )
        .await
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(recovered.outcome.unwrap().authority_generation, 1);
}

#[tokio::test]
async fn lost_worker_reply_retains_pending_and_profile_deletion_retains_journal() {
    let f = fixture(true);
    let expected = activate(&f).await;
    let (reply, response) = tokio::sync::oneshot::channel();
    f.client
        .requests
        .try_send(WorkerCommand::Admission {
            command: Command::Reserve {
                request: f.request.clone(),
                expected: expected.clone(),
            },
            actor: f.actor.clone(),
            reply,
        })
        .unwrap();
    drop(response);
    let Reply::Claim(Some(pending)) = f
        .client
        .admission(Command::Read(f.request.clone()), f.retry.clone())
        .await
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    assert!(pending.outcome.is_none());
    {
        let mut store = f.state.store.lock().unwrap();
        let preview = store.profile_deletion_preview(f.actor.profile).unwrap();
        store
            .delete_profile(f.actor.profile, &preview, Timestamp::from_millis(2))
            .unwrap();
    }
    assert_eq!(
        f.catalog.admission_read(&f.request.key()).unwrap(),
        Some(pending)
    );
    assert_eq!(
        f.catalog.admission_coordinator(expected.target).unwrap(),
        Some(expected)
    );
}

#[tokio::test]
async fn forged_or_cross_target_outcomes_and_unprivileged_recovery_do_not_finalize() {
    let f = fixture(true);
    let expected = activate(&f).await;
    f.client
        .admission(
            Command::Reserve {
                request: f.request.clone(),
                expected: expected.clone(),
            },
            f.actor.clone(),
        )
        .await
        .unwrap()
        .unwrap();
    let mut forged = accepted(&f.request);
    forged.result_digest.0[0] ^= 1;
    assert!(
        f.client
            .admission(
                Command::Finish {
                    outcome: forged,
                    expected: expected.clone(),
                    observation: None
                },
                f.actor.clone()
            )
            .await
            .unwrap()
            .is_err()
    );
    let mut changed = accepted(&f.request);
    changed.request.invitation.target = Target::Workspace(WorkspaceId::new());
    assert!(
        f.client
            .admission(
                Command::Recover {
                    outcome: changed,
                    expected: expected.clone(),
                    observation: None
                },
                f.evidence.administrator.clone()
            )
            .await
            .unwrap()
            .is_err()
    );
    assert!(
        f.client
            .admission(
                Command::Recover {
                    outcome: accepted(&f.request),
                    expected,
                    observation: None
                },
                f.retry.clone()
            )
            .await
            .unwrap()
            .is_err()
    );
    assert!(
        f.catalog
            .admission_read(&f.request.key())
            .unwrap()
            .unwrap()
            .outcome
            .is_none()
    );
    assert!(
        f.client
            .admission(
                Command::Pending {
                    target: f.request.invitation.target,
                    after: None,
                    limit: 1
                },
                f.actor.clone()
            )
            .await
            .unwrap()
            .is_err()
    );
}
