// SPDX-License-Identifier: MPL-2.0

//! Managing members through the real Host, real SQLite, the bounded worker
//! and real device signatures. Every member's binding names this test's one
//! device key, so facts by the Owner (made "on another device") can be
//! signed here and applied the way they would arrive.
use super::*;
use koru_store_wire::{ChangeMember, MemberAction, MemberChangeOutcome, MemberRefusal};

/// The authority a replica installs a unit under: format 3 verifies every
/// signature from the unit itself, so this host vouches for nothing.
struct Replica;
impl Authority for Replica {
    fn verify_history(&self, _: WorkspaceId, _: &Actor, _: &[u8], _: &[u8]) -> Result<()> {
        Err(forbidden())
    }
    fn check_current(&self, _: WorkspaceId, _: &Actor) -> Result<()> {
        Ok(())
    }
    fn check_activation(&self, _: &ActivationBasis) -> Result<()> {
        Ok(())
    }
    fn with_current(
        &self,
        _: WorkspaceId,
        _: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        effect()
    }
}

struct Crew {
    f: Fixture,
    owner: ProfileId,
    admin: ProfileId,
    other_admin: ProfileId,
    editor: ProfileId,
    viewer: ProfileId,
    receipt: ActivationReceipt,
}

fn signed(body: FactBody) -> SignedFact {
    SignedFact {
        signature: key()
            .sign_message(&SignedFact::signing_bytes(&body).unwrap())
            .as_bytes()
            .to_vec(),
        body,
    }
}

/// A shared workspace whose Owner admitted an Admin, a second Admin, an
/// Editor and a Viewer. The local member, the one this device acts as, holds
/// `local`.
async fn crew(local: Role) -> Crew {
    let mut store = Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let device = DeviceId::new();
    let identity = DeviceIdentity {
        device: *device.as_uuid().as_bytes(),
        public_key: *key().public_key().as_bytes(),
        endpoint: [72; 32],
    };
    let mut profile = |name: &str| {
        let id = store
            .create_profile(name, None, None, Locale::default(), at())
            .unwrap()
            .id;
        store
            .set_profile_collaboration_display_name(id, &format!("{name} person"))
            .unwrap();
        id
    };
    let owner = profile("Owner");
    let admin = profile("Admin");
    let other_admin = profile("Other admin");
    let editor = profile("Editor");
    let viewer = profile("Viewer");
    let me = match local {
        Role::Owner => owner,
        Role::Admin => admin,
        Role::Editor => editor,
        Role::Viewer => viewer,
    };
    let workspace = sealed(&mut store, me, identity);
    let reference =
        |profile| BindingReference::device_chain(profile, identity, identity, vec![]).unwrap();
    let owner_actor = Actor {
        profile: owner,
        device: identity.device,
        binding: reference(owner).id().unwrap(),
    };
    let mut preparation = store
        .begin_sealed_activation(
            ActivationBasis {
                workspace,
                actor: owner_actor.clone(),
                authority_id: [79; 32],
            },
            [80; 16],
            DocumentId::new(),
            &Replica,
            at(),
        )
        .unwrap()
        .decode()
        .unwrap();
    preparation.enable_invitations(reference(owner)).unwrap();
    let body = preparation.signing_body().unwrap();
    let genesis = SignedGenesis {
        signature: key()
            .sign_message(&SignedGenesis::signing_bytes(&body).unwrap())
            .as_bytes()
            .to_vec(),
        body,
    };
    let prepared = preparation.stage(genesis, &Replica, at()).unwrap();
    let receipt = store.commit_sealed_activation(&prepared, &Replica).unwrap();
    for (target, role) in [
        (admin, Role::Admin),
        (other_admin, Role::Admin),
        (editor, Role::Editor),
        (viewer, Role::Viewer),
    ] {
        let grant = signed(FactBody {
            workspace,
            governance: receipt.genesis.body.governance,
            genesis: receipt.genesis_id,
            actor: owner_actor.clone(),
            issuer_generation: Generation::Initial,
            dependencies: Default::default(),
            action: Action::Grant {
                target,
                expected: None,
                role,
                pin: Some(reference(target).id().unwrap()),
            },
        });
        store
            .apply_governance_grant(&grant, &reference(target), &Replica, at())
            .unwrap();
    }
    let f = Fixture::start(store, device, identity, me, workspace).await;
    Crew {
        f,
        owner,
        admin,
        other_admin,
        editor,
        viewer,
        receipt,
    }
}

impl Crew {
    async fn change(&self, action: MemberAction) -> Result<koru_store_wire::MemberChanged> {
        tokio::time::timeout(
            BOUND,
            self.f.state.sharing_service().unwrap().change_member(
                self.f.workspace,
                ChangeMember {
                    expected_profile: self.f.profile,
                    action,
                },
            ),
        )
        .await
        .unwrap()
    }
    async fn refused(&self, action: MemberAction) -> MemberRefusal {
        match self.change(action).await.unwrap().outcome {
            MemberChangeOutcome::Refused { reason } => reason,
            other => panic!("{action:?} was not refused: {other:?}"),
        }
    }
    /// The governance unit's facts, read back through verification.
    fn facts(&self) -> usize {
        let authority = self.f.state.collaboration_authority().unwrap();
        self.f
            .state
            .store
            .lock()
            .unwrap()
            .read_shared_governance_unit(self.f.workspace, authority.as_ref())
            .unwrap()
            .1
            .facts()
            .unwrap()
            .len()
    }
    fn role(&self, profile: ProfileId) -> Option<Role> {
        self.f
            .state
            .store
            .lock()
            .unwrap()
            .read_shared_governance(self.f.workspace, &Replica)
            .unwrap()
            .1
            .members
            .get(&profile)
            .and_then(|member| member.2)
    }
    fn signed_facts(&self) -> usize {
        self.f.signer.fact_calls.load(Ordering::SeqCst)
    }
    /// The Owner's removal of `target`, made on the Owner's own device and
    /// arriving here: signed by the Owner's binding, applied as a replica.
    fn removed_elsewhere(&self, target: ProfileId) {
        let mut store = self.f.state.store.lock().unwrap();
        let projection = store
            .read_shared_governance(self.f.workspace, &Replica)
            .unwrap()
            .1;
        let (generation, predecessor, _) = projection.members[&target];
        let owner = self.receipt.genesis.body.basis.actor.clone();
        let removal = signed(FactBody {
            workspace: self.f.workspace,
            governance: self.receipt.genesis.body.governance,
            genesis: self.receipt.genesis_id,
            actor: owner,
            issuer_generation: Generation::Initial,
            dependencies: projection.order.iter().copied().collect(),
            action: Action::Remove {
                target,
                expected: Expected {
                    generation,
                    predecessor,
                },
            },
        });
        store
            .apply_governance_fact(&removal, &Replica, at())
            .unwrap();
    }
    fn writes(&self) -> bool {
        self.f
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .create_document(self.f.workspace, "Write", "page", None, None, at())
            .is_ok()
    }
}

/// The Owner changes the Editor to Viewer and removes the Viewer: each is
/// exactly one signed fact, which the unit verifies on every read, and the
/// members list then shows it. Asking again signs nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_role_change_and_a_removal_are_one_signed_fact_each_and_the_list_shows_them() {
    let c = crew(Role::Owner).await;
    let (facts, signed) = (c.facts(), c.signed_facts());
    let changed = c
        .change(MemberAction::ChangeRole {
            target: c.editor,
            role: MemberRole::Viewer,
        })
        .await
        .unwrap();
    assert_eq!(changed.outcome, MemberChangeOutcome::Applied);
    assert_eq!((c.facts(), c.signed_facts()), (facts + 1, signed + 1));
    let editor = changed
        .sharing
        .members
        .iter()
        .find(|member| member.profile == c.editor)
        .expect("still a member");
    assert_eq!(editor.role, MemberRole::Viewer);

    let removed = c
        .change(MemberAction::Remove { target: c.viewer })
        .await
        .unwrap();
    assert_eq!(removed.outcome, MemberChangeOutcome::Applied);
    assert_eq!((c.facts(), c.signed_facts()), (facts + 2, signed + 2));
    assert!(
        !removed
            .sharing
            .members
            .iter()
            .any(|member| member.profile == c.viewer),
        "the removed member is listed"
    );
    // The same requests again: in effect, nothing signed or written.
    for action in [
        MemberAction::ChangeRole {
            target: c.editor,
            role: MemberRole::Viewer,
        },
        MemberAction::Remove { target: c.viewer },
    ] {
        assert_eq!(
            c.change(action).await.unwrap().outcome,
            MemberChangeOutcome::AlreadyInEffect
        );
    }
    assert_eq!((c.facts(), c.signed_facts()), (facts + 2, signed + 2));
    c.f.stop().await;
}

#[derive(Clone, Copy, Debug)]
enum Who {
    Owner,
    OtherAdmin,
    Editor,
    Stranger,
}
#[derive(Clone, Copy, Debug)]
enum Ask {
    Leave,
    Remove(Who),
    ChangeRole(Who, MemberRole),
}

impl Crew {
    fn who(&self, who: Who) -> ProfileId {
        match who {
            Who::Owner => self.owner,
            Who::OtherAdmin => self.other_admin,
            Who::Editor => self.editor,
            Who::Stranger => ProfileId::from_uuid(uuid::Uuid::from_u128(0x5747)),
        }
    }
    fn action(&self, ask: Ask) -> MemberAction {
        match ask {
            Ask::Leave => MemberAction::Leave,
            Ask::Remove(who) => MemberAction::Remove {
                target: self.who(who),
            },
            Ask::ChangeRole(who, role) => MemberAction::ChangeRole {
                target: self.who(who),
                role,
            },
        }
    }
}

/// The rules hold in the Store, whatever a client offers: each refusal
/// names its rule, nothing is signed and governance is unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forbidden_changes_refuse_in_the_store_with_their_rule_and_change_nothing() {
    use MemberRefusal as R;
    for (local, cases) in [
        (
            Role::Owner,
            vec![
                (Ask::Leave, R::OwnerCannotLeave),
                (Ask::Remove(Who::Stranger), R::TargetNotMember),
                (
                    Ask::ChangeRole(Who::Editor, MemberRole::Owner),
                    R::NotPermitted,
                ),
            ],
        ),
        (
            Role::Admin,
            vec![
                (Ask::Remove(Who::OtherAdmin), R::NotPermitted),
                (Ask::Remove(Who::Owner), R::OwnerProtected),
                (
                    Ask::ChangeRole(Who::OtherAdmin, MemberRole::Editor),
                    R::NotPermitted,
                ),
                (
                    Ask::ChangeRole(Who::Editor, MemberRole::Admin),
                    R::NotPermitted,
                ),
            ],
        ),
        (
            Role::Viewer,
            vec![
                (Ask::Remove(Who::Editor), R::NotPermitted),
                (
                    Ask::ChangeRole(Who::Editor, MemberRole::Viewer),
                    R::NotPermitted,
                ),
            ],
        ),
    ] {
        let c = crew(local).await;
        let everyone = [c.owner, c.admin, c.other_admin, c.editor, c.viewer];
        let (facts, signed) = (c.facts(), c.signed_facts());
        let roles: Vec<_> = everyone.iter().map(|p| c.role(*p)).collect();
        for (ask, want) in cases {
            assert_eq!(c.refused(c.action(ask)).await, want, "{local:?}: {ask:?}");
        }
        assert_eq!((c.facts(), c.signed_facts()), (facts, signed), "{local:?}");
        let after: Vec<_> = everyone.iter().map(|p| c.role(*p)).collect();
        assert_eq!(after, roles, "{local:?}");
        c.f.stop().await;
    }
}

/// An Editor leaves: only that membership ends, this device's next write is
/// refused, and asking again is refused as a non-member, signing nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leaving_ends_only_the_leavers_membership_and_their_writes() {
    let c = crew(Role::Editor).await;
    assert!(c.writes(), "an Editor writes before leaving");
    let others = [c.owner, c.admin, c.other_admin, c.viewer];
    let before: Vec<_> = others.iter().map(|p| c.role(*p)).collect();
    let left = c.change(MemberAction::Leave).await.unwrap();
    assert_eq!(left.outcome, MemberChangeOutcome::Applied);
    assert_eq!(left.sharing.eligibility, Eligibility::NotMember);
    assert_eq!(c.role(c.editor), None);
    let after: Vec<_> = others.iter().map(|p| c.role(*p)).collect();
    assert_eq!(after, before, "someone else's membership changed");
    assert!(!c.writes(), "a member who left still writes");
    let signed = c.signed_facts();
    assert_eq!(
        c.refused(MemberAction::Leave).await,
        MemberRefusal::NotMember
    );
    assert_eq!(c.signed_facts(), signed);
    c.f.stop().await;
}

/// The Owner removes this device's member from the Owner's own device. When
/// that fact is here, whoever wrote it, this device's next write is refused,
/// sharing says not a member, and this member manages nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_made_elsewhere_refuses_this_devices_next_write() {
    let c = crew(Role::Admin).await;
    assert!(c.writes());
    c.removed_elsewhere(c.admin);
    assert!(!c.writes(), "a removed member's write was accepted");
    assert_eq!(c.f.status().await.eligibility, Eligibility::NotMember);
    assert_eq!(
        c.refused(MemberAction::Remove { target: c.viewer }).await,
        MemberRefusal::NotMember
    );
    assert_eq!(c.role(c.viewer), Some(Role::Viewer));
    c.f.stop().await;
}

/// The signer failing (closed, here) leaves nothing applied and returns an
/// error; the retry plans again and applies exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_signer_applies_nothing_and_the_retry_applies_once() {
    let c = crew(Role::Owner).await;
    let facts = c.facts();
    let next = c.f.signer.calls.load(Ordering::SeqCst) + 1;
    c.f.signer.fail_at.store(next, Ordering::SeqCst);
    let action = MemberAction::ChangeRole {
        target: c.viewer,
        role: MemberRole::Editor,
    };
    assert!(
        c.change(action).await.is_err(),
        "a failed signature applied"
    );
    assert_eq!(c.facts(), facts);
    assert_eq!(c.role(c.viewer), Some(Role::Viewer));
    c.f.signer.fail_at.store(0, Ordering::SeqCst);
    assert_eq!(
        c.change(action).await.unwrap().outcome,
        MemberChangeOutcome::Applied
    );
    assert_eq!(c.facts(), facts + 1);
    assert_eq!(
        c.change(action).await.unwrap().outcome,
        MemberChangeOutcome::AlreadyInEffect
    );
    assert_eq!(c.facts(), facts + 1);
    assert_eq!(c.role(c.viewer), Some(Role::Editor));
    c.f.stop().await;
}
