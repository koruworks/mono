// SPDX-License-Identifier: MPL-2.0

//! Auth as the owner of a shared workspace's membership, through the real
//! sharing service: the fixture composes auth as the daemon does (the
//! Store's governance ledger, and the identity state the local authority
//! reads), so every write here is decided by auth before the Store commits
//! it. The adapter's own answers are tested over a second, empty auth fed
//! with the governance a real first share produced.

use std::collections::BTreeSet;

use super::*;
use crate::auth::Ledger;
use koru_auth_server::{LocalStanding, Standing, in_memory};
use koru_store_core::collaboration::{
    FactId, GovernanceLedger, Held, Missing, Role, SignedGenesis,
};

/// The Store's committed copy of the fixture workspace's governance.
fn copy(f: &Fixture) -> (SignedGenesis, Held) {
    let authority = f.state.collaboration_authority().unwrap();
    let (receipt, unit) = f
        .state
        .store
        .lock()
        .unwrap()
        .read_shared_governance_unit(f.workspace, authority.as_ref())
        .unwrap();
    (receipt.genesis, unit.held().unwrap())
}

/// `held` without its facts: what the first share's genesis alone holds.
fn genesis_only(held: &Held) -> Held {
    Held {
        references: held.references.clone(),
        facts: Default::default(),
    }
}

#[tokio::test]
async fn auth_holds_what_the_store_committed_and_answers_without_it() {
    let f = Fixture::new().await;
    assert_eq!(
        f.auth.standing(f.workspace, f.profile),
        Standing::Unknown,
        "nothing is shared yet"
    );
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    let (genesis, held) = copy(&f);
    // The same set, finalized.
    let view = f.auth.view(f.workspace).expect("auth holds the workspace");
    assert_eq!(view.key.genesis, genesis.id().unwrap());
    assert_eq!(view.facts, held.facts);
    assert_eq!(view.references, held.references);
    assert!(!held.facts.is_empty(), "the Owner's name is a fact");
    // Membership and this device's standing, with no Store call.
    assert!(matches!(
        f.auth.standing(f.workspace, f.profile),
        Standing::Member {
            role: Role::Owner,
            ..
        }
    ));
    assert!(matches!(
        f.auth.local_standing(f.workspace, f.profile),
        LocalStanding::Member {
            role: Role::Owner,
            ..
        }
    ));
    // The gate is open at the view's revision.
    let cut = f.auth.gate().cut(f.workspace).unwrap().unwrap();
    assert_eq!(cut.revision, Some(view.revision));
    // The control link ends: the membership stands, this device speaks for
    // nobody, and the Store's own fence says the same.
    let session = f.local.auth().load().unwrap().session.unwrap();
    f.local.auth().end(session);
    assert_eq!(
        f.auth.local_standing(f.workspace, f.profile),
        LocalStanding::NotThisDevice
    );
    assert!(f.local.member_reference(f.profile).is_err());
    f.stop().await;
}

#[tokio::test]
async fn the_ledger_finalizes_a_first_share_only_from_the_committed_copy() {
    let f = Fixture::new().await;
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    let (genesis, held) = copy(&f);
    let workspace = genesis.body.basis.workspace;
    // Another, empty auth, taken through the same steps by hand.
    let auth = in_memory();
    let ledger = Ledger::new(auth.clone());
    // A write to a governance auth does not hold is refused.
    assert_eq!(
        ledger.accept(&genesis, &held).unwrap_err().code(),
        Code::Forbidden
    );
    ledger.begin(&genesis, &genesis_only(&held)).unwrap();
    assert_eq!(auth.standing(workspace, f.profile), Standing::Unavailable);
    // The Owner's name, written before the first load: finalizes nothing.
    ledger.accept(&genesis, &held).unwrap();
    assert_eq!(auth.standing(workspace, f.profile), Standing::Unavailable);
    // The Store loads its committed copy.
    assert!(ledger.reconcile(&genesis, &held).unwrap().is_empty());
    assert!(matches!(
        auth.standing(workspace, f.profile),
        Standing::Member { .. }
    ));
    // A copy that is behind is told what it lacks.
    let missing = ledger.reconcile(&genesis, &genesis_only(&held)).unwrap();
    assert_eq!(missing.facts.len(), held.facts.len());
    assert!(missing.references.is_empty());
    // A rejoin's rebuilt record replaces what was held.
    ledger.rebuild(&genesis, &genesis_only(&held)).unwrap();
    assert!(auth.view(workspace).unwrap().facts.is_empty());
    f.stop().await;
}

#[tokio::test]
async fn a_copy_auth_has_never_seen_is_adopted_and_a_bad_one_is_refused() {
    let f = Fixture::new().await;
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    let (genesis, held) = copy(&f);
    let workspace = genesis.body.basis.workspace;
    // A workspace shared before auth existed, or one this device joined.
    let auth = in_memory();
    let ledger = Ledger::new(auth.clone());
    assert!(ledger.reconcile(&genesis, &held).unwrap().is_empty());
    assert_eq!(auth.members(workspace).unwrap().len(), 1);
    // A set that does not verify changes nothing, in the Store's code.
    let other = in_memory();
    let mut forged = held.clone();
    for fact in forged.facts.values_mut() {
        fact.signature[0] ^= 1;
    }
    assert_eq!(
        Ledger::new(other.clone())
            .reconcile(&genesis, &forged)
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    assert_eq!(other.standing(workspace, f.profile), Standing::Unknown);
    f.stop().await;
}

/// The Store's ledger, which stops right after auth decided an admission:
/// the Store's transaction then rolls back, as it would if the process had
/// died between auth's write and the Store's commit.
struct StopsAfterDeciding(Ledger);

impl GovernanceLedger for StopsAfterDeciding {
    fn begin(&self, genesis: &SignedGenesis, held: &Held) -> Result<()> {
        self.0.begin(genesis, held)
    }
    fn accept(&self, genesis: &SignedGenesis, held: &Held) -> Result<()> {
        self.0.accept(genesis, held)
    }
    fn admit(&self, genesis: &SignedGenesis, held: &Held, grant: FactId) -> Result<()> {
        self.0.admit(genesis, held, grant)?;
        Err(Error::new(Code::StorageFailed, "the process stopped"))
    }
    fn rebuild(&self, genesis: &SignedGenesis, held: &Held) -> Result<()> {
        self.0.rebuild(genesis, held)
    }
    fn forget(&self, workspace: WorkspaceId) -> Result<()> {
        self.0.forget(workspace)
    }
    fn reconcile(&self, genesis: &SignedGenesis, held: &Held) -> Result<Missing> {
        self.0.reconcile(genesis, held)
    }
    fn set_untold(
        &self,
        workspace: WorkspaceId,
        profile: ProfileId,
        generation: Option<koru_store_core::collaboration::Generation>,
    ) -> Result<()> {
        self.0.set_untold(workspace, profile, generation)
    }
    fn untold(
        &self,
        workspace: WorkspaceId,
        profile: ProfileId,
    ) -> Result<Option<koru_store_core::collaboration::Generation>> {
        self.0.untold(workspace, profile)
    }
}

/// A test-owned claim: the request is taken as verified and every actor as
/// current, so the commit itself is what is exercised. Never production
/// ingress.
struct TakenAsVerified;

impl admission::Authority for TakenAsVerified {
    fn verify_request(&self, _: &Request) -> Result<()> {
        Ok(())
    }
    fn verify_outcome(&self, _: &Outcome) -> Result<()> {
        Err(forbidden())
    }
    fn verify_change(&self, _: &Change) -> Result<()> {
        Err(forbidden())
    }
    fn with_current(&self, _: Target, _: &Actor, _: &mut dyn FnMut() -> Result<()>) -> Result<()> {
        Err(forbidden())
    }
}

impl admission::workspace::CurrentEvidence for TakenAsVerified {
    fn with_batch(
        &self,
        _: Target,
        _: &[(admission::workspace::Standing, &Actor)],
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        effect()
    }
    fn now_ms(&self) -> Result<i64> {
        Ok(Timestamp::now().millis())
    }
}

/// The Owner's device stops after auth decided an admission and before the
/// Store committed it. A new auth incarnation over the same `auth.db`, and
/// the Store's next load of its committed copy, leave the claimant **not** a
/// member: no member without an admission result. The same admission then
/// commits, and auth shows the member at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admission_whose_store_commit_died_leaves_no_member_in_auth() {
    use koru_auth_server::core::repository::ScopeKey;
    use koru_store_core::admission::{Digest, Invitation, Mode};
    use koru_store_core::service::AdmissionPreparation;
    let f = Fixture::new().await;
    let attempt = ShareWorkspace::fresh(f.profile);
    f.share(attempt.clone()).await.unwrap();
    let receipt = f.receipt();
    let scope = ScopeKey::of(&receipt.genesis).unwrap();
    let decided = |auth: &koru_auth_server::RootAuth| auth.with(|worker| worker.decided(&scope));
    // This root's auth.db, in memory under a name so a second run can open
    // the same rows.
    let name = koru_auth_server::MemoryName::fresh("store-admission-crash");
    let first = koru_auth_server::in_named_memory(&name).unwrap();
    f.state
        .store
        .lock()
        .unwrap()
        .set_governance_ledger(Arc::new(StopsAfterDeciding(Ledger::new(first.clone()))));
    // An invitation the claimant redeems.
    let owner = f.local.acting(f.workspace, f.profile).unwrap();
    let policy = InvitationPolicy {
        instance: koru_store_core::ids::AdmissionInvitationId::new(),
        mode: Mode::Open,
        role: Role::Viewer,
        disclosure: Disclosure {
            history: true,
            trash: true,
        },
        expires_at_ms: Timestamp::now().millis() + 60_000,
        secret_digest: [78; 32],
        redeemer: Designation {
            generation: 1,
            transfer: koru_store_core::ids::AdmissionTransferId::from_uuid(attempt.request_id),
        },
    };
    let authority = f.state.collaboration_authority().unwrap();
    let (_, projection) = f
        .state
        .store
        .lock()
        .unwrap()
        .read_shared_governance(f.workspace, authority.as_ref())
        .unwrap();
    let issue = f
        .state
        .sign_and_commit_fact(FactBody {
            workspace: f.workspace,
            governance: receipt.genesis.body.governance,
            genesis: receipt.genesis_id,
            actor: owner.clone(),
            issuer_generation: Generation::Initial,
            dependencies: projection.order.into_iter().collect(),
            action: Action::Issue(policy.clone()),
        })
        .await
        .unwrap();
    let claimant = ProfileId::new();
    let remote = DeviceSigningKey::from_secret_bytes([82; 32]);
    let remote_identity = DeviceIdentity {
        device: [83; 16],
        public_key: *remote.public_key().as_bytes(),
        endpoint: [84; 32],
    };
    let reference =
        BindingReference::device_chain(claimant, remote_identity, remote_identity, vec![]).unwrap();
    let actor = Actor {
        profile: claimant,
        device: remote_identity.device,
        binding: reference.id().unwrap(),
    };
    let request = Request {
        invitation: Invitation {
            target: Target::Workspace(f.workspace),
            instance: policy.instance,
            mode: policy.mode,
            policy: Digest(issue.id().unwrap().0),
            digest: policy.digest().unwrap(),
            expires_at_ms: policy.expires_at_ms,
        },
        claimant,
        effect: policy.effect().unwrap(),
    };
    let host = admission::workspace::Host {
        evidence: Arc::new(TakenAsVerified),
        custodian: f.local.clone(),
    };
    // Prepare, sign as the Owner's device, and commit.
    let admit = || {
        let mut store = f.state.store.lock().unwrap();
        let body = match store
            .workspace_admission_prepare(
                &request,
                &actor,
                &reference,
                &owner,
                authority.as_ref(),
                &TakenAsVerified,
                &TakenAsVerified,
            )
            .unwrap()
        {
            AdmissionPreparation::Sign(body) => body,
            other => panic!("expected a body to sign, got {other:?}"),
        };
        let signature = key()
            .sign_message(&SignedFact::signing_bytes(&body).unwrap())
            .as_bytes()
            .to_vec();
        let grant = SignedFact { body, signature };
        let coordinator = store
            .admission_coordinator(Target::Workspace(f.workspace))
            .unwrap()
            .unwrap();
        let committed = store.workspace_admission_commit(
            &request,
            &actor,
            &reference,
            &coordinator,
            Some(&grant),
            Timestamp::now(),
            authority.as_ref(),
            &TakenAsVerified,
            &host,
        );
        (grant.id().unwrap(), committed)
    };
    let (grant, committed) = admit();
    assert_eq!(committed.unwrap_err().code(), Code::StorageFailed);
    // Auth decided it and answers nothing from it; the Store recorded no
    // result for it.
    assert_eq!(decided(&first).unwrap(), BTreeSet::from([grant]));
    assert!(matches!(
        first.standing(f.workspace, claimant),
        Standing::NotMember { .. }
    ));
    assert_eq!(
        f.state
            .store
            .lock()
            .unwrap()
            .workspace_admission_read(&request, &actor, &TakenAsVerified, &TakenAsVerified)
            .unwrap(),
        None
    );
    // The process starts again: a new auth over the same rows, installed as
    // the Store's ledger.
    let second = koru_auth_server::in_named_memory(&name).unwrap();
    assert_ne!(second.incarnation(), first.incarnation());
    f.state
        .store
        .lock()
        .unwrap()
        .set_governance_ledger(Arc::new(Ledger::new(second.clone())));
    drop(first);
    assert_eq!(decided(&second).unwrap(), BTreeSet::from([grant]));
    // The Store's first load reconciles its committed copy, which lacks the
    // Grant: the decision is dropped, and the claimant is not a member in
    // auth or in the Store's copy.
    let (_, copy) = f
        .state
        .store
        .lock()
        .unwrap()
        .read_shared_governance_unit(f.workspace, authority.as_ref())
        .unwrap();
    assert!(!copy.held().unwrap().facts.contains_key(&grant));
    assert!(decided(&second).unwrap().is_empty());
    assert!(matches!(
        second.standing(f.workspace, claimant),
        Standing::NotMember { .. }
    ));
    // The same admission, retried, commits; the load right after the commit
    // offers the Grant, so auth shows the member without waiting for an
    // unrelated load.
    let (retried, committed) = admit();
    assert!(matches!(
        committed.unwrap(),
        admission::workspace::CommitReply::Outcome(_)
    ));
    assert!(matches!(
        second.standing(f.workspace, claimant),
        Standing::Member {
            role: Role::Viewer,
            ..
        }
    ));
    assert!(
        second
            .view(f.workspace)
            .unwrap()
            .facts
            .contains_key(&retried)
    );
    assert!(decided(&second).unwrap().is_empty());
    drop(host);
    drop(authority);
    f.stop().await;
}

#[tokio::test]
async fn with_no_auth_every_shared_write_and_load_refuses() {
    let f = Fixture::new().await;
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    let (genesis, held) = copy(&f);
    let closed = Ledger::closed();
    for result in [
        closed.begin(&genesis, &held),
        closed.accept(&genesis, &held),
        closed.rebuild(&genesis, &held),
        closed.forget(f.workspace),
        closed.reconcile(&genesis, &held).map(|_| ()),
    ] {
        assert_eq!(result.unwrap_err().code(), Code::StorageFailed);
    }
    // Installed in the Store: the shared workspace is unavailable, and a
    // private one is untouched.
    let mut store = f.state.store.lock().unwrap();
    store.set_governance_ledger(Arc::new(Ledger::closed()));
    let authority = f.state.collaboration_authority().unwrap();
    assert_eq!(
        store
            .read_shared_governance_unit(f.workspace, authority.as_ref())
            .map(|_| ())
            .unwrap_err()
            .code(),
        Code::StorageFailed
    );
    let private = store
        .create_workspace(f.profile, "Private", at())
        .unwrap()
        .id;
    store
        .create_document(private, "Page", "page", None, None, at())
        .unwrap();
    drop(store);
    f.stop().await;
}

/// A rename of the fixture workspace, signed by the Owner's device key, over
/// every fact the governance holds: a change as auth would take it from
/// another device.
fn renamed(f: &Fixture, genesis: &SignedGenesis, held: &Held, name: &str) -> SignedFact {
    let body = FactBody {
        workspace: f.workspace,
        governance: genesis.body.governance,
        genesis: genesis.id().unwrap(),
        actor: f.local.acting(f.workspace, f.profile).unwrap(),
        issuer_generation: Generation::Initial,
        dependencies: held.facts.keys().copied().collect(),
        action: Action::SetAppearance(koru_store_core::collaboration::Appearance {
            name: name.into(),
            icon: None,
            color: None,
        }),
    };
    let signature = key()
        .sign_message(&SignedFact::signing_bytes(&body).unwrap())
        .as_bytes()
        .to_vec();
    SignedFact { body, signature }
}

async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let until = tokio::time::Instant::now() + Duration::from_secs(10);
    while !check() {
        assert!(tokio::time::Instant::now() < until, "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A change auth took from elsewhere reaches the Store's copy and catalog
/// through the gate: the Store, a consumer, loads its copy again (which
/// reconciles it) and acknowledges, and only then does the change count as
/// enforced. A stopped Store never holds a change back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_store_follows_auths_gate_and_a_stopped_store_never_blocks_enforcement() {
    use koru_auth_server::Offer;
    let f = Fixture::new().await;
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    let (genesis, held) = copy(&f);
    let workspace = f.workspace;
    let rename = renamed(&f, &genesis, &held, "Renamed elsewhere");
    let mut facts = held.facts.clone();
    facts.insert(rename.id().unwrap(), rename.clone());
    // Taken into auth directly, as auth's membership session takes a change
    // from another member's device: the Store wrote nothing.
    f.auth
        .union(&genesis, &held.references, &facts, Offer::Addition)
        .unwrap();
    let cut = f.auth.gate().cut(workspace).unwrap().unwrap();
    eventually("the Store's copy takes the change", || {
        copy(&f).1.facts.contains_key(&rename.id().unwrap())
    })
    .await;
    eventually("the catalog shows the new name", || {
        f.state
            .store
            .lock()
            .unwrap()
            .workspace(workspace)
            .is_ok_and(|row| row.name == "Renamed elsewhere")
    })
    .await;
    eventually(
        "the change counts as enforced once the Store acknowledged",
        || f.auth.gate().enforced(workspace, cut.generation).unwrap(),
    )
    .await;
    // The Store stops: it deregisters, so the next change is enforced with
    // nobody to wait for.
    let auth = f.auth.clone();
    let (_, now) = copy(&f);
    let again = renamed(&f, &genesis, &now, "Renamed again");
    // A reload the follower started may still hold the state a moment.
    f.stop_with_store_drain(true).await;
    let mut facts = now.facts.clone();
    facts.insert(again.id().unwrap(), again);
    auth.union(&genesis, &now.references, &facts, Offer::Addition)
        .unwrap();
    let cut = auth.gate().cut(workspace).unwrap().unwrap();
    assert!(auth.gate().enforced(workspace, cut.generation).unwrap());
}

/// The device signer of a test device, signing member proofs only.
struct ProofKey(DeviceSigningKey);

impl koru_auth_server::peer::ProofSigner for ProofKey {
    fn sign(
        &self,
        context: &koru_auth_server::peer::Context,
    ) -> koru_auth_server::peer::BoxFuture<'_, Option<[u8; 64]>> {
        let signed = context
            .message()
            .ok()
            .map(|message| *self.0.sign_message(&message).as_bytes());
        Box::pin(async move { signed })
    }
}

fn pace() -> koru_auth_server::peer::runtime::Pace {
    use koru_auth_server::peer::runtime::Pace;
    use koru_auth_server::peer::session::Timing;
    Pace {
        scan: Duration::from_millis(20),
        backoff: [10, 20, 50, 100, 200, 400].map(Duration::from_millis),
        higher_first: Duration::from_millis(50),
        session: Timing {
            idle: Duration::from_millis(200),
            silence: Duration::from_secs(5),
            recheck: Duration::from_millis(10),
            answer: Duration::from_secs(2),
        },
    }
}

/// identity-access P17: a membership change made on device A, through A's
/// Store, reaches device B's auth while B runs no Store at all, over auth's
/// own membership sessions; and B's auth still holds it after a restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_on_one_device_reaches_another_devices_auth_with_no_store_there() {
    use koru_auth_server::identity::{Authorization, BindingList, SessionId, decode_bindings};
    use koru_auth_server::peer::memory::Network;
    use koru_auth_server::peer::runtime::{Host, run};
    use koru_auth_server::{MemoryName, Offer, in_named_memory};
    use koru_store_core::admission::{Digest, Invitation, Mode};
    use koru_store_core::service::AdmissionPreparation;
    let f = Fixture::new().await;
    let attempt = ShareWorkspace::fresh(f.profile);
    f.share(attempt.clone()).await.unwrap();
    let receipt = f.receipt();
    // B, a second person's device, is admitted by A (the Owner's device).
    let owner = f.local.acting(f.workspace, f.profile).unwrap();
    let policy = InvitationPolicy {
        instance: koru_store_core::ids::AdmissionInvitationId::new(),
        mode: Mode::Open,
        role: Role::Editor,
        disclosure: Disclosure {
            history: true,
            trash: true,
        },
        expires_at_ms: Timestamp::now().millis() + 60_000,
        secret_digest: [78; 32],
        redeemer: Designation {
            generation: 1,
            transfer: koru_store_core::ids::AdmissionTransferId::from_uuid(attempt.request_id),
        },
    };
    let authority = f.state.collaboration_authority().unwrap();
    let (_, projection) = f
        .state
        .store
        .lock()
        .unwrap()
        .read_shared_governance(f.workspace, authority.as_ref())
        .unwrap();
    let issue = f
        .state
        .sign_and_commit_fact(FactBody {
            workspace: f.workspace,
            governance: receipt.genesis.body.governance,
            genesis: receipt.genesis_id,
            actor: owner.clone(),
            issuer_generation: Generation::Initial,
            dependencies: projection.order.into_iter().collect(),
            action: Action::Issue(policy.clone()),
        })
        .await
        .unwrap();
    let claimant = ProfileId::new();
    let b_key = DeviceSigningKey::from_secret_bytes([82; 32]);
    let b_identity = DeviceIdentity {
        device: [83; 16],
        public_key: *b_key.public_key().as_bytes(),
        endpoint: [84; 32],
    };
    let reference =
        BindingReference::device_chain(claimant, b_identity, b_identity, vec![]).unwrap();
    let actor = Actor {
        profile: claimant,
        device: b_identity.device,
        binding: reference.id().unwrap(),
    };
    let request = Request {
        invitation: Invitation {
            target: Target::Workspace(f.workspace),
            instance: policy.instance,
            mode: policy.mode,
            policy: Digest(issue.id().unwrap().0),
            digest: policy.digest().unwrap(),
            expires_at_ms: policy.expires_at_ms,
        },
        claimant,
        effect: policy.effect().unwrap(),
    };
    let host = admission::workspace::Host {
        evidence: Arc::new(TakenAsVerified),
        custodian: f.local.clone(),
    };
    {
        let mut store = f.state.store.lock().unwrap();
        let AdmissionPreparation::Sign(body) = store
            .workspace_admission_prepare(
                &request,
                &actor,
                &reference,
                &owner,
                authority.as_ref(),
                &TakenAsVerified,
                &TakenAsVerified,
            )
            .unwrap()
        else {
            panic!("expected a body to sign");
        };
        let signature = key()
            .sign_message(&SignedFact::signing_bytes(&body).unwrap())
            .as_bytes()
            .to_vec();
        let coordinator = store
            .admission_coordinator(Target::Workspace(f.workspace))
            .unwrap()
            .unwrap();
        assert!(matches!(
            store
                .workspace_admission_commit(
                    &request,
                    &actor,
                    &reference,
                    &coordinator,
                    Some(&SignedFact { body, signature }),
                    Timestamp::now(),
                    authority.as_ref(),
                    &TakenAsVerified,
                    &host,
                )
                .unwrap(),
            admission::workspace::CommitReply::Outcome(_)
        ));
    }
    assert!(matches!(
        f.auth.standing(f.workspace, claimant),
        Standing::Member { .. }
    ));
    // B: auth over its own database and nothing else, holding the governance
    // it joined with, and the identity its Agent published.
    let name = MemoryName::fresh("p17-device-b");
    let b = in_named_memory(&name).unwrap();
    let joined = f.auth.view(f.workspace).unwrap();
    b.union(
        &joined.genesis,
        &joined.references,
        &joined.facts,
        Offer::Committed,
    )
    .unwrap();
    let session = SessionId([5; 16]);
    let identity = b.identity();
    identity.begin(session);
    identity.authorized(&Authorization {
        session,
        sequence: 1,
        fingerprint: [5; 32],
        local_device: b_identity.device,
    });
    let waiting = identity.waiting().unwrap();
    assert!(identity.install_identity(&waiting, b_identity));
    let encoded = reference.encode().unwrap();
    identity.bindings_replaced(&BindingList {
        session,
        sequence: 2,
        local_device: b_identity.device,
        bindings: Arc::new(decode_bindings([(claimant, encoded.as_slice())])),
    });
    // Both devices' membership runtimes, on one in-memory network.
    let network = Arc::new(Network::default());
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let mut runtimes = Vec::new();
    for (auth, endpoint, signer) in [
        (f.auth.clone(), f.identity.endpoint, key()),
        (b.clone(), b_identity.endpoint, b_key),
    ] {
        let (dialer, incoming) = network.join(endpoint);
        let (_offline, offline) = tokio::sync::watch::channel(Arc::new(BTreeSet::new()));
        runtimes.push(tokio::spawn(run(
            auth,
            Host {
                dialer,
                signer: Arc::new(ProofKey(signer)),
                offline,
                incoming,
                config: koru_auth_server::peer::Config { internal: true },
                pace: pace(),
            },
            stopped.clone(),
        )));
    }
    // A renames the workspace, through A's Store.
    let (_, now) = copy(&f);
    let renamed = f
        .state
        .sign_and_commit_fact(FactBody {
            workspace: f.workspace,
            governance: receipt.genesis.body.governance,
            genesis: receipt.genesis_id,
            actor: owner.clone(),
            issuer_generation: Generation::Initial,
            dependencies: now.facts.keys().copied().collect(),
            action: Action::SetAppearance(koru_store_core::collaboration::Appearance {
                name: "Renamed on A".into(),
                icon: None,
                color: None,
            }),
        })
        .await
        .unwrap();
    let rename = renamed.id().unwrap();
    eventually("A's rename reaches B's auth", || {
        b.view(f.workspace)
            .is_some_and(|view| view.facts.contains_key(&rename))
    })
    .await;
    stop.send_replace(true);
    for runtime in runtimes {
        tokio::time::timeout(Duration::from_secs(5), runtime)
            .await
            .unwrap()
            .unwrap();
    }
    // B restarts: what its auth took is on its disk.
    let restarted = in_named_memory(&name).unwrap();
    drop(b);
    assert!(
        restarted
            .view(f.workspace)
            .is_some_and(|view| view.facts.contains_key(&rename))
    );
    drop(host);
    drop(authority);
    // A reload the follower started may still hold the state a moment.
    f.stop_with_store_drain(true).await;
}

/// Untold removals live in auth: a choice the catalog still holds from
/// before is copied in once and cleared there, and a new one is written to
/// auth alone. The Store reads it back through auth.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn untold_removals_move_into_auth_once() {
    use koru_store_core::ports::Catalog as _;
    // A named catalog, so the test can write the old key beside the Store.
    let name = koru_sqlite::MemoryName::fresh("untold-copy");
    let mut catalog = SqliteCatalog::in_named_memory(&name).unwrap();
    let store = Store::open(
        SqliteCatalog::in_named_memory(&name).unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let f = Fixture::with_store(store).await;
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    let removed = ProfileId::new();
    let generation = Generation::Granted(FactId([0x4a; 32]));
    let key = format!("collaboration.untold_removal.{}.{removed}", f.workspace);
    catalog.set_state(&key, &"4a".repeat(32)).unwrap();
    let mut store = f.state.store.lock().unwrap();
    assert_eq!(store.copy_untold_removals_to_ledger().unwrap(), 1);
    assert_eq!(catalog.state(&key).unwrap().as_deref(), Some(""));
    assert_eq!(
        f.auth.untold_removal(f.workspace, removed),
        Ok(Some(generation))
    );
    assert!(store.removal_untold(f.workspace, removed, generation));
    // Copied once: nothing more moves.
    assert_eq!(store.copy_untold_removals_to_ledger().unwrap(), 0);
    // Told again, through auth.
    store
        .set_removal_told(f.workspace, removed, generation, true)
        .unwrap();
    assert_eq!(f.auth.untold_removal(f.workspace, removed), Ok(None));
    assert!(!store.removal_untold(f.workspace, removed, generation));
    drop(store);
    f.stop_with_store_drain(true).await;
}
