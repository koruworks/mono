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
    crew_in(Some(local), SqliteCatalog::in_memory().unwrap()).await
}

/// [`crew`] over `catalog`, so a test can reopen it; with `local` absent the
/// workspace is placed under a sixth Profile that was never admitted.
async fn crew_in(local: Option<Role>, catalog: SqliteCatalog) -> Crew {
    let mut store = Store::open(catalog, SqliteBackend::in_memory()).unwrap();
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
        Some(Role::Owner) => owner,
        Some(Role::Admin) => admin,
        Some(Role::Editor) => editor,
        Some(Role::Viewer) => viewer,
        None => profile("Stranger"),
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
        .change(MemberAction::Remove {
            target: c.viewer,
            tell: true,
        })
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
        MemberAction::Remove {
            target: c.viewer,
            tell: true,
        },
    ] {
        assert_eq!(
            c.change(action).await.unwrap().outcome,
            MemberChangeOutcome::AlreadyInEffect
        );
    }
    assert_eq!((c.facts(), c.signed_facts()), (facts + 2, signed + 2));
    c.f.stop().await;
}

/// An Admin on a device that joined: the activation's admission steps are
/// the sharer's, so this device never reads the share complete. What the
/// Share panel now offers them on their own standing is what the Store
/// serves here: a role change and a removal of an Editor or Viewer apply as
/// one signed fact each, and their own Leave applies. (Invitations, which
/// need this device's admission fence, are not offered to them.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_joined_admin_changes_and_removes_members_and_leaves_without_complete() {
    let c = crew(Role::Admin).await;
    let status = c.f.status().await;
    assert!(
        status.shared && !status.complete && status.pending_attempt.is_none(),
        "a joined device: shared, never complete here, no attempt of its own"
    );
    let facts = c.facts();
    assert_eq!(
        c.change(MemberAction::ChangeRole {
            target: c.editor,
            role: MemberRole::Viewer,
        })
        .await
        .unwrap()
        .outcome,
        MemberChangeOutcome::Applied
    );
    assert_eq!(c.role(c.editor), Some(Role::Viewer));
    assert_eq!(
        c.change(MemberAction::Remove {
            target: c.viewer,
            tell: true,
        })
        .await
        .unwrap()
        .outcome,
        MemberChangeOutcome::Applied
    );
    assert_eq!(c.role(c.viewer), None);
    assert_eq!(
        c.change(MemberAction::Leave).await.unwrap().outcome,
        MemberChangeOutcome::Applied
    );
    assert_eq!(c.facts(), facts + 3);
    c.f.stop().await;
}

/// Whether a removal is told is kept in this device's catalog, for exactly
/// the generation removed, and written before the removal is signed: the
/// Viewer removed without telling is untold, the Editor removed and told is
/// not, and another generation of the Viewer is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_not_to_be_told_is_remembered_on_this_device_for_that_generation() {
    let c = crew(Role::Owner).await;
    let generation = |profile| {
        let authority = c.f.state.collaboration_authority().unwrap();
        let (_, unit) =
            c.f.state
                .store
                .lock()
                .unwrap()
                .read_shared_governance_unit(c.f.workspace, authority.as_ref())
                .unwrap();
        unit.project(authority.as_ref()).unwrap().members[&profile].0
    };
    let untold = |profile, generation| {
        c.f.state
            .store
            .lock()
            .unwrap()
            .removal_untold(c.f.workspace, profile, generation)
    };
    let (viewer, editor) = (generation(c.viewer), generation(c.editor));
    assert!(!untold(c.viewer, viewer));
    let removed = c
        .change(MemberAction::Remove {
            target: c.viewer,
            tell: false,
        })
        .await
        .unwrap();
    assert_eq!(removed.outcome, MemberChangeOutcome::Applied);
    assert!(untold(c.viewer, viewer));
    assert!(!untold(c.viewer, Generation::Granted(FactId([9; 32]))));
    let removed = c
        .change(MemberAction::Remove {
            target: c.editor,
            tell: true,
        })
        .await
        .unwrap();
    assert_eq!(removed.outcome, MemberChangeOutcome::Applied);
    assert!(!untold(c.editor, editor));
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
                tell: true,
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
/// refused, and anything else they ask is refused as a non-member's, signing
/// nothing (asking to leave again is already in effect; see
/// `a_retried_leave_answers_already_in_effect`).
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
        c.refused(MemberAction::Remove {
            target: c.viewer,
            tell: true
        })
        .await,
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
        c.refused(MemberAction::Remove {
            target: c.viewer,
            tell: true
        })
        .await,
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

// ------------------------- a former member's copy, self-targeting, retries

/// The confirmation and the notice promise a read-only copy after Leave.
/// The local copy readers — the document list, the manifest id and a
/// snapshot — answer the former member on the device the membership was
/// pinned to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_former_member_still_reads_their_own_copy() {
    let c = crew(Role::Editor).await;
    assert_eq!(
        c.change(MemberAction::Leave).await.unwrap().outcome,
        MemberChangeOutcome::Applied
    );
    let mut store = c.f.state.store.lock().unwrap();
    let mut client = store.local_client();
    let listed = client.documents(c.f.workspace).map(|d| d.len());
    let manifest = client.manifest_id(c.f.workspace);
    let opened = manifest
        .as_ref()
        .ok()
        .map(|id| client.snapshot(c.f.workspace, *id).map(|b| b.len()));
    drop(client);
    drop(store);
    assert!(
        listed.is_ok() && manifest.is_ok() && opened.is_some_and(|o| o.is_ok()),
        "the read-only copy is unreadable after Leave: list {:?}, manifest {:?}",
        listed.err(),
        manifest.err()
    );
    // And the window may list and open it: the authority read verifies it.
    super::invitation_network::assert_openable(
        &c.f.state,
        c.f.profile,
        c.f.workspace,
        "a former member's copy",
    );
    c.f.stop().await;
}

/// Leave is the only way to act on oneself: giving oneself a role or
/// removing oneself is refused by the rule that would refuse it for anyone
/// of that role, or answers already in effect, and signs nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acting_on_oneself_by_role_or_removal_is_refused_and_signs_nothing() {
    use MemberRefusal as R;
    for (local, cases) in [
        (
            Role::Owner,
            vec![
                (MemberRole::Admin, Some(R::OwnerProtected)),
                (MemberRole::Viewer, Some(R::OwnerProtected)),
                (MemberRole::Unknown, None),
            ],
        ),
        (
            Role::Admin,
            vec![
                (MemberRole::Editor, Some(R::NotPermitted)),
                (MemberRole::Admin, Some(R::NotPermitted)),
                (MemberRole::Unknown, None),
            ],
        ),
        (
            Role::Viewer,
            vec![(MemberRole::Editor, Some(R::NotPermitted))],
        ),
    ] {
        let c = crew(local).await;
        let me = c.f.profile;
        let (facts, signed) = (c.facts(), c.signed_facts());
        for (role, want) in cases {
            let answer = c
                .change(MemberAction::ChangeRole { target: me, role })
                .await;
            match want {
                Some(want) => match answer.unwrap().outcome {
                    MemberChangeOutcome::Refused { reason } => {
                        assert_eq!(reason, want, "{local:?} → self {role:?}")
                    }
                    MemberChangeOutcome::AlreadyInEffect => {}
                    other => panic!("{local:?} gave itself {role:?}: {other:?}"),
                },
                None => assert!(answer.is_err(), "{local:?}: an unknown role was accepted"),
            }
        }
        let removed = c
            .change(MemberAction::Remove {
                target: me,
                tell: true,
            })
            .await
            .unwrap();
        assert!(
            matches!(removed.outcome, MemberChangeOutcome::Refused { .. }),
            "{local:?} removed itself: {:?}",
            removed.outcome
        );
        assert_eq!((c.facts(), c.signed_facts()), (facts, signed), "{local:?}");
        c.f.stop().await;
    }
}

/// A Leave whose reply was lost, asked again, applies once: the retry
/// answers already in effect and signs nothing. A member who was removed by
/// someone else and then asks to leave is still told they are not a member —
/// only their own Leave reads as already done.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retried_leave_answers_already_in_effect() {
    let c = crew(Role::Viewer).await;
    assert_eq!(
        c.change(MemberAction::Leave).await.unwrap().outcome,
        MemberChangeOutcome::Applied
    );
    let (facts, signed) = (c.facts(), c.signed_facts());
    assert_eq!(
        c.change(MemberAction::Leave).await.unwrap().outcome,
        MemberChangeOutcome::AlreadyInEffect,
        "the retry of an applied Leave reads as a refusal"
    );
    assert_eq!((c.facts(), c.signed_facts()), (facts, signed));
    c.f.stop().await;

    let c = crew(Role::Editor).await;
    c.removed_elsewhere(c.editor);
    assert_eq!(
        c.refused(MemberAction::Leave).await,
        MemberRefusal::NotMember
    );
    c.f.stop().await;
}

/// Two windows, or a double click: conflicting changes for one member at
/// once. At most one decides, and neither request reports Applied for a
/// change that is not in effect; two identical removals sign one fact and
/// neither errs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conflicting_changes_at_once_apply_at_most_one() {
    let c = crew(Role::Owner).await;
    let facts = c.facts();
    let (a, b) = tokio::join!(
        c.change(MemberAction::Remove {
            target: c.viewer,
            tell: true
        }),
        c.change(MemberAction::ChangeRole {
            target: c.viewer,
            role: MemberRole::Editor,
        }),
    );
    let applied = |r: &Result<koru_store_wire::MemberChanged>| {
        r.as_ref()
            .is_ok_and(|r| r.outcome == MemberChangeOutcome::Applied)
    };
    let role = c.role(c.viewer);
    if applied(&a) {
        assert_eq!(role, None, "Remove reported applied, viewer is {role:?}");
    }
    if applied(&b) {
        assert_eq!(
            role,
            Some(Role::Editor),
            "ChangeRole reported applied, viewer is {role:?}"
        );
    }
    assert!(c.facts() <= facts + 2);
    // Two identical removals at once: one fact, and neither is an error.
    let c2 = crew(Role::Owner).await;
    let facts = c2.facts();
    let (a, b) = tokio::join!(
        c2.change(MemberAction::Remove {
            target: c2.editor,
            tell: true
        }),
        c2.change(MemberAction::Remove {
            target: c2.editor,
            tell: true
        }),
    );
    assert!(a.is_ok() && b.is_ok(), "a double click errs: {a:?} / {b:?}");
    assert_eq!(c2.facts(), facts + 1);
    c.f.stop().await;
    c2.f.stop().await;
}

/// The standing a refusal states, or `None` when there was no refusal.
fn standing<T>(result: Result<T>) -> Option<String> {
    match result {
        Ok(_) => None,
        Err(error) => Some(error.standing().unwrap_or("(none)").to_owned()),
    }
}

impl Crew {
    /// Every copy reader the former member's widening opens, through the
    /// local client: the document list, the manifest id, and for the manifest
    /// and each document a snapshot, its version and its updates since the
    /// start. Answers how many documents were read.
    fn read_copy(&self) -> Result<usize> {
        let workspace = self.f.workspace;
        let mut store = self.f.state.store.lock().unwrap();
        let mut client = store.local_client();
        let entries = client.documents(workspace)?;
        let manifest = client.manifest_id(workspace)?;
        let start = loro::VersionVector::default();
        for document in std::iter::once(manifest).chain(entries.iter().map(|entry| entry.id)) {
            client.snapshot(workspace, document)?;
            client.version(workspace, document)?;
            client.updates_since(workspace, document, &start)?;
        }
        Ok(entries.len())
    }
}

/// The copy opens again after the Store restarts: the widening reads the
/// governance unit back from storage, not a cut cached from before. The
/// member here was removed by the Owner (the other way a membership ends),
/// and the document they wrote while a member is still in the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_former_members_copy_opens_again_after_a_store_restart() {
    let name = koru_sqlite::MemoryName::fresh("former-member-restart");
    let _keeper = koru_sqlite::open_memory(&name).unwrap();
    let c = crew_in(
        Some(Role::Editor),
        SqliteCatalog::in_named_memory(&name).unwrap(),
    )
    .await;
    assert!(c.writes());
    let before = c.read_copy().unwrap();
    assert!(before >= 1, "the Editor's document is not in the copy");
    c.removed_elsewhere(c.editor);
    assert_eq!(c.read_copy().unwrap(), before);
    let (device, identity, profile, workspace) =
        (c.f.device, c.f.identity, c.f.profile, c.f.workspace);
    let backend = c.f.stop().await.into_backend();
    let store = Store::open(SqliteCatalog::in_named_memory(&name).unwrap(), backend).unwrap();
    let f = Fixture::start(store, device, identity, profile, workspace).await;
    let reopened = Crew { f, ..c };
    assert_eq!(
        reopened.read_copy().unwrap(),
        before,
        "the former member's copy did not open after a restart"
    );
    assert!(
        !reopened.writes(),
        "a restart gave the former member writes"
    );
    reopened.f.stop().await;
}

/// Every local write path still refuses a former member, with the standing
/// that says why: creating (plain and seeded), renaming, trashing, an
/// update, and the room's write permission. A member change is refused as
/// not a member and signs nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_former_member_writes_nothing_into_their_copy() {
    const GONE: Option<&str> = Some(koru_store_core::shared_local::Standing::NO_LONGER_A_MEMBER);
    let c = crew(Role::Editor).await;
    let workspace = c.f.workspace;
    let (document, _) =
        c.f.state
            .store
            .lock()
            .unwrap()
            .local_client()
            .create_document(workspace, "Mine", "page", None, None, at())
            .unwrap();
    assert_eq!(
        c.change(MemberAction::Leave).await.unwrap().outcome,
        MemberChangeOutcome::Applied
    );
    let (facts, signed) = (c.facts(), c.signed_facts());
    {
        let mut store = c.f.state.store.lock().unwrap();
        let mut client = store.local_client();
        let created = standing(client.create_document(workspace, "New", "page", None, None, at()));
        let seeded = standing(client.create_seeded_document_attributed(
            workspace,
            "Seeded",
            "page",
            None,
            None,
            "scope",
            "key",
            "hash",
            None,
            vec![],
            None,
            at(),
        ));
        let renamed = standing(client.rename_document_entry(workspace, document, "Renamed", at()));
        let trashed = standing(client.trash_document_entry(workspace, document, at(), None));
        let updated = standing(client.apply_update(workspace, document, vec![0], at(), None));
        for (what, answer) in [
            ("create", created),
            ("seeded create", seeded),
            ("rename", renamed),
            ("trash", trashed),
            ("update", updated),
        ] {
            assert_eq!(
                answer.as_deref(),
                GONE,
                "{what} was not refused as no longer a member"
            );
        }
        assert!(
            !client.local_member_may_write(workspace),
            "the room offers writes"
        );
    }
    assert_eq!(
        c.refused(MemberAction::ChangeRole {
            target: c.viewer,
            role: MemberRole::Editor,
        })
        .await,
        MemberRefusal::NotMember
    );
    assert_eq!((c.facts(), c.signed_facts()), (facts, signed));
    // Still readable, and the document is unchanged in it.
    assert_eq!(c.read_copy().unwrap(), 1);
    c.f.stop().await;
}

/// Nothing leaves or enters a former member's copy. Each of these refuses
/// with the standing: the standing statement (the manifest route and the
/// publication basis read it); the local read permit, which a sync room join
/// takes and which the collaborator content paths (a peer's have, an
/// incoming import, an outgoing snapshot) each take first as the local
/// member's admission; a shared blob read; and the collaborator identity,
/// which the live session prepares before it serves anyone and from which a
/// peer's read is prepared.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_is_published_or_accepted_for_a_former_members_copy() {
    const GONE: Option<&str> = Some(koru_store_core::shared_local::Standing::NO_LONGER_A_MEMBER);
    let c = crew(Role::Viewer).await;
    let workspace = c.f.workspace;
    assert!(
        c.f.state
            .store
            .lock()
            .unwrap()
            .prepare_collaborator_identity(workspace)
            .is_ok(),
        "a member's identity is the baseline this test removes"
    );
    assert_eq!(
        c.change(MemberAction::Leave).await.unwrap().outcome,
        MemberChangeOutcome::Applied
    );
    let mut store = c.f.state.store.lock().unwrap();
    let mut client = store.local_client();
    let manifest = client.manifest_id(workspace).unwrap();
    assert_eq!(standing(client.local_sharing(workspace)).as_deref(), GONE);
    assert_eq!(
        standing(client.prepare_local_read_publication(workspace, manifest)).as_deref(),
        GONE
    );
    assert_eq!(
        standing(client.prepare_local_shared_blob(
            workspace,
            manifest,
            koru_store_core::BlobHash::from_digest("b3", &"ab".repeat(32)).unwrap(),
            koru_store_core::shared_blobs::BlobRequest::Presence,
        ))
        .as_deref(),
        GONE
    );
    drop(client);
    assert_eq!(
        standing(store.prepare_collaborator_identity(workspace)).as_deref(),
        GONE
    );
    drop(store);
    c.f.stop().await;
}

/// The widening is for a former member only. A Profile this workspace never
/// admitted, acting from this same device, still reads nothing of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_never_member_still_reads_nothing_of_a_shared_workspace() {
    let c = crew_in(None, SqliteCatalog::in_memory().unwrap()).await;
    assert_eq!(
        standing(c.read_copy()).as_deref(),
        Some(koru_store_core::shared_local::Standing::NOT_A_MEMBER)
    );
    let mut store = c.f.state.store.lock().unwrap();
    let mut client = store.local_client();
    assert!(client.manifest_id(c.f.workspace).is_err());
    assert!(client.documents(c.f.workspace).is_err());
    drop(client);
    drop(store);
    c.f.stop().await;
}

/// The widening is for the device's own local client only. The same readers,
/// asked by the Store itself (the replication and collaborator paths call
/// them on the raw Store, not through `local_client`), still refuse a former
/// member's copy while the local client reads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_local_client_reads_a_former_members_copy() {
    let c = crew(Role::Editor).await;
    let workspace = c.f.workspace;
    assert_eq!(
        c.change(MemberAction::Leave).await.unwrap().outcome,
        MemberChangeOutcome::Applied
    );
    assert!(c.read_copy().is_ok(), "the local client reads the copy");
    let mut store = c.f.state.store.lock().unwrap();
    let manifest = store.local_client().manifest_id(workspace).unwrap();
    assert!(store.documents(workspace).is_err(), "raw list");
    assert!(store.manifest_id(workspace).is_err(), "raw manifest id");
    assert!(store.snapshot(workspace, manifest).is_err(), "raw snapshot");
    assert!(store.version(workspace, manifest).is_err(), "raw version");
    assert!(
        store
            .updates_since(workspace, manifest, &loro::VersionVector::default())
            .is_err(),
        "raw updates since"
    );
    drop(store);
    c.f.stop().await;
}

/// The app's sharing probe asks for a member change in a workspace that
/// cannot exist, and reads `forbidden` as a missing scope. That holds only if
/// the host, once the scopes pass, never answers such a request `forbidden`
/// itself: it answers that there is no such workspace, and signs nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_change_in_no_workspace_is_not_found_rather_than_forbidden() {
    let c = crew(Role::Owner).await;
    let (facts, signed) = (c.facts(), c.signed_facts());
    let nobody = WorkspaceId::parse("00000000-0000-4000-8000-000000000000").unwrap();
    let answer = tokio::time::timeout(
        BOUND,
        c.f.state.sharing_service().unwrap().change_member(
            nobody,
            ChangeMember {
                expected_profile: ProfileId::from_uuid(nobody.as_uuid()),
                action: MemberAction::Leave,
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        answer.err().map(|error| error.code()),
        Some(Code::WorkspaceNotFound)
    );
    assert_eq!((c.facts(), c.signed_facts()), (facts, signed));
    c.f.stop().await;
}

/// After Leave, the manifest's sharing statement for this device's member is
/// the ending: left, the role held (Editor), no write permission and no
/// publication basis. A current member's statement carries no ending.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_left_members_statement_says_left_with_the_role_held() {
    use koru_store_core::shared_local::MembershipEnded;
    let c = crew(Role::Editor).await;
    let before =
        c.f.state
            .store
            .lock()
            .unwrap()
            .local_client()
            .local_sharing_or_ended(c.f.workspace)
            .unwrap()
            .unwrap();
    assert_eq!(before.ended, None);
    assert!(before.may_write);
    assert_eq!(
        c.change(MemberAction::Leave).await.unwrap().outcome,
        MemberChangeOutcome::Applied
    );
    let after =
        c.f.state
            .store
            .lock()
            .unwrap()
            .local_client()
            .local_sharing_or_ended(c.f.workspace)
            .unwrap()
            .unwrap();
    assert_eq!(after.ended, Some(MembershipEnded::Left));
    assert_eq!(after.role, Role::Editor);
    assert!(!after.may_write && after.publication_basis.is_none());
    assert_eq!(after.genesis, before.genesis);
    c.f.stop().await;
}

/// **Nothing writes into a former member's copy, whoever sends.** A content
/// delivery from a current member (the Owner) into this device is taken
/// while this device's member is a member; after this member leaves, the
/// same delivery is refused with the standing, and the copy is unchanged.
/// The check is the Store's, at the delivery's own admission, not the room
/// filter's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delivery_into_a_former_members_copy_is_refused() {
    use koru_store_core::scoped_content::{
        AccessFence, Carrier, Ceiling, ContentBatch, Context, Target,
    };
    let c = crew(Role::Editor).await;
    let workspace = c.f.workspace;
    let (document, _) =
        c.f.state
            .store
            .lock()
            .unwrap()
            .local_client()
            .create_document(workspace, "Shared page", "page", None, None, at())
            .unwrap();
    let snapshot =
        c.f.state
            .store
            .lock()
            .unwrap()
            .local_client()
            .snapshot(workspace, document)
            .unwrap();
    let source = loro::LoroDoc::new();
    source.set_peer_id(777).unwrap();
    source.import(&snapshot).unwrap();
    let frame = |text: &str| {
        let before = source.oplog_vv();
        source.get_text("delivered").insert(0, text).unwrap();
        source.commit();
        source.export(loro::ExportMode::updates(&before)).unwrap()
    };
    let target = Target {
        workspace,
        resource: document,
        genesis: c.receipt.genesis_id,
    };
    let context = Context {
        target,
        actor: c.receipt.genesis.body.basis.actor.clone(),
        generation: Generation::Initial,
        ceiling: Ceiling::Write,
        carrier: Carrier::Store {},
        fence: AccessFence::default(),
    };
    // The sender's own authority is the replica's: this device vouches for
    // nobody else's current key.
    let deliver = |bytes: Vec<u8>| {
        c.f.state.store.lock().unwrap().commit_shared_content(
            target,
            &context,
            ContentBatch {
                frames: vec![bytes],
                reported_author: None,
            },
            &Replica,
            at(),
        )
    };
    deliver(frame("while a member ")).expect("a delivery while a member is taken");
    assert_eq!(
        c.change(MemberAction::Leave).await.unwrap().outcome,
        MemberChangeOutcome::Applied
    );
    let before =
        c.f.state
            .store
            .lock()
            .unwrap()
            .local_client()
            .snapshot(workspace, document)
            .unwrap();
    let refused = deliver(frame("after leaving ")).expect_err("a delivery into the copy");
    assert_eq!(
        refused.standing(),
        Some(koru_store_core::shared_local::Standing::NO_LONGER_A_MEMBER)
    );
    let after =
        c.f.state
            .store
            .lock()
            .unwrap()
            .local_client()
            .snapshot(workspace, document)
            .unwrap();
    assert_eq!(before, after, "the former member's copy changed");
    c.f.stop().await;
}

impl Crew {
    /// A rename through the Store's real route, as the app sends one.
    async fn rename(&self, name: &str) -> (axum::http::StatusCode, serde_json::Value) {
        call(
            &self.f.state,
            "PATCH",
            format!("/v1/workspaces/{}", self.f.workspace.to_storage()),
            serde_json::json!({ "name": name }),
        )
        .await
    }
    /// An icon, color and lifecycle body through the real appearance route.
    async fn restyle(
        &self,
        icon: Option<&str>,
        color: Option<&str>,
        pinned: bool,
    ) -> (axum::http::StatusCode, serde_json::Value) {
        call(
            &self.f.state,
            "PATCH",
            format!("/v1/workspaces/{}/appearance", self.f.workspace.to_storage()),
            serde_json::json!({ "icon": icon, "color": color, "pinned": pinned, "archived": false }),
        )
        .await
    }
    /// The appearance governance projects, read back through verification.
    fn appearance(&self) -> Appearance {
        self.f
            .state
            .store
            .lock()
            .unwrap()
            .read_shared_governance(self.f.workspace, &Replica)
            .unwrap()
            .1
            .appearance
    }
    /// The switcher's row: what every list and the window title read.
    fn row(&self) -> koru_store_core::model::Workspace {
        self.f
            .state
            .store
            .lock()
            .unwrap()
            .workspace(self.f.workspace)
            .unwrap()
    }
}

/// The refusal a client tells apart without reading prose: the shared
/// workspace's closed feature, by its token.
fn closed(answer: &(axum::http::StatusCode, serde_json::Value), token: &str) -> bool {
    answer.1["code"] == Code::SharedWorkspaceUnsupported.as_str() && answer.1["message"] == token
}

/// The Owner renames a shared workspace and changes its icon and color from
/// the same routes a private workspace uses. Each is one `SetAppearance`
/// signed by this device; the switcher row follows governance, keeps the
/// rest of the appearance as it was, and stays put through the listing's
/// repair, which reads a manifest whose own name is still the one it was
/// shared under. Asking again signs nothing; moving a pin through the same
/// body stays refused as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_owner_renames_and_restyles_a_shared_workspace_as_one_signed_fact_each() {
    let c = crew(Role::Owner).await;
    let (facts, signed) = (c.facts(), c.signed_facts());
    let renamed = c.rename("  Renamed by the Owner  ").await;
    assert_eq!(renamed.0, axum::http::StatusCode::OK, "{}", renamed.1);
    assert_eq!(renamed.1["name"], "Renamed by the Owner");
    assert_eq!((c.facts(), c.signed_facts()), (facts + 1, signed + 1));
    assert_eq!(
        c.appearance(),
        Appearance {
            name: "Renamed by the Owner".into(),
            icon: None,
            color: None,
        }
    );

    let restyled = c.restyle(Some("\u{1F334}"), Some("purple"), false).await;
    assert_eq!(restyled.0, axum::http::StatusCode::OK, "{}", restyled.1);
    assert_eq!((c.facts(), c.signed_facts()), (facts + 2, signed + 2));
    let want = Appearance {
        name: "Renamed by the Owner".into(),
        icon: Some("\u{1F334}".into()),
        color: Some("purple".into()),
    };
    assert_eq!(c.appearance(), want);
    let row = c.row();
    assert_eq!(
        (row.name.as_str(), row.icon.as_deref(), row.color.as_deref()),
        ("Renamed by the Owner", Some("\u{1F334}"), Some("purple"))
    );

    // The listing is not stale for it, and its repair keeps governance's.
    let authority =
        c.f.state
            .store
            .lock()
            .unwrap()
            .workspace_authority(row.owner)
            .unwrap()
            .into_iter()
            .find(|authority| authority.workspace.id == c.f.workspace)
            .unwrap();
    assert!(!authority.listing_differs, "the listing reads as stale");
    let repaired =
        c.f.state
            .store
            .lock()
            .unwrap()
            .reconcile_workspace_listing(c.f.workspace, at())
            .unwrap();
    assert_eq!(repaired.name, "Renamed by the Owner");
    assert_eq!(repaired.icon.as_deref(), Some("\u{1F334}"));
    assert_eq!(c.row().name, "Renamed by the Owner");

    // Again: already in effect, nothing signed or written.
    assert_eq!(
        c.rename("Renamed by the Owner").await.0,
        axum::http::StatusCode::OK
    );
    assert_eq!(
        c.restyle(Some("\u{1F334}"), Some("purple"), false).await.0,
        axum::http::StatusCode::OK
    );
    assert_eq!((c.facts(), c.signed_facts()), (facts + 2, signed + 2));

    // Pinning is not governance's and stays closed, appearance and all.
    let pinned = c.restyle(Some("\u{2B50}"), Some("purple"), true).await;
    assert!(closed(&pinned, "appearance"), "{}", pinned.1);
    assert_eq!((c.facts(), c.signed_facts()), (facts + 2, signed + 2));
    assert_eq!(c.appearance(), want);
    c.f.stop().await;
}

/// An Admin, an Editor and a Viewer are refused the name, the icon and the
/// color with the shared appearance refusal, whatever the app offered them:
/// nothing is signed, governance and the switcher row are unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anyone_but_the_owner_is_refused_a_shared_workspaces_name_icon_and_color() {
    for local in [Role::Admin, Role::Editor, Role::Viewer] {
        let c = crew(local).await;
        let (facts, signed) = (c.facts(), c.signed_facts());
        let (before, row) = (c.appearance(), c.row());
        let renamed = c.rename("Renamed by someone else").await;
        assert!(closed(&renamed, "appearance"), "{local:?}: {}", renamed.1);
        let restyled = c.restyle(Some("\u{1F334}"), Some("red"), row.pinned).await;
        assert!(closed(&restyled, "appearance"), "{local:?}: {}", restyled.1);
        // The name it already has: still refused, never "in effect".
        let same = c.rename(&row.name).await;
        assert!(closed(&same, "appearance"), "{local:?}: {}", same.1);
        assert_eq!((c.facts(), c.signed_facts()), (facts, signed), "{local:?}");
        assert_eq!(c.appearance(), before, "{local:?}");
        assert_eq!(c.row(), row, "{local:?}");
        c.f.stop().await;
    }
}

/// Q9's bounds hold for the Owner too, before anything is signed: an empty
/// name and one past 200 characters, an icon or color past 4 KiB. An
/// uploaded picture is not a shared icon: blobs do not cross yet. Nor is a
/// name that hides or reorders what every member is shown: a control
/// character, a direction override or isolate, a zero-width character.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_appearance_outside_its_bounds_is_refused_and_signs_nothing() {
    let c = crew(Role::Owner).await;
    let (facts, signed) = (c.facts(), c.signed_facts());
    let before = c.appearance();
    let long = "n".repeat(201);
    for name in [
        "",
        "   ",
        long.as_str(),
        "Bell\u{7}",
        "Line\nbreak",
        "gnp.\u{202E}exe",
        "Left\u{2066}isolated\u{2069}",
        "Zero\u{200B}width",
        "Mark\u{200F}",
        "Bom\u{FEFF}",
    ] {
        let answer = c.rename(name).await;
        assert_eq!(
            answer.1["code"],
            Code::InvalidRequest.as_str(),
            "{name:?}: {}",
            answer.1
        );
    }
    let big = "x".repeat(4097);
    for (icon, color) in [(Some(big.as_str()), None), (None, Some(big.as_str()))] {
        let answer = c.restyle(icon, color, false).await;
        assert_eq!(
            answer.1["code"],
            Code::PayloadTooLarge.as_str(),
            "{}",
            answer.1
        );
    }
    let picture = c.restyle(Some("blob:abc123"), None, false).await;
    assert!(closed(&picture, "blobs"), "{}", picture.1);
    assert_eq!((c.facts(), c.signed_facts()), (facts, signed));
    assert_eq!(c.appearance(), before);
    // 200 characters and 4 KiB exactly are within them.
    let edge = "n".repeat(200);
    assert_eq!(c.rename(&edge).await.0, axum::http::StatusCode::OK);
    let token = "x".repeat(4096);
    assert_eq!(
        c.restyle(Some(&token), Some(&token), false).await.0,
        axum::http::StatusCode::OK
    );
    assert_eq!(c.facts(), facts + 2);
    c.f.stop().await;
}

/// Every ordinary local token holds `manage_workspaces`. Once a workspace is
/// shared, its rename and its icon and color spend the bounded membership
/// record, so they take the sharing scope: without it the Owner's own
/// device refuses before planning or signing anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ordinary_token_cannot_spend_the_membership_record_on_a_rename() {
    use koru_store_core::model::Scope;
    let c = crew(Role::Owner).await;
    let (facts, signed) = (c.facts(), c.signed_facts());
    let ordinary: Vec<Scope> = Scope::ALL
        .iter()
        .copied()
        .filter(|scope| *scope != Scope::ManageSharing)
        .collect();
    let uri = format!("/v1/workspaces/{}", c.f.workspace.to_storage());
    for (uri, body) in [
        (
            uri.clone(),
            serde_json::json!({ "name": "Renamed by a script" }),
        ),
        (
            format!("{uri}/appearance"),
            serde_json::json!({ "icon": "\u{1F334}", "color": null, "pinned": false, "archived": false }),
        ),
    ] {
        let answer = call_as(&c.f.state, &ordinary, "PATCH", uri, body).await;
        assert_eq!(answer.0, axum::http::StatusCode::FORBIDDEN, "{}", answer.1);
        assert_eq!(answer.1["code"], Code::Forbidden.as_str(), "{}", answer.1);
    }
    assert_eq!((c.facts(), c.signed_facts()), (facts, signed));
    assert_eq!(c.row().name, "Shared");
    c.f.stop().await;
}

/// Renames never take the room the record keeps for joins, invitations and
/// role changes: past `APPEARANCE_LIMIT` membership facts this device stops
/// signing them, with the full-record refusal, and signs nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn renames_stop_at_their_share_of_the_membership_record() {
    let c = crew(Role::Owner).await;
    // Fill to one short of the limit with the Owner's renames, made "on
    // another device" and applied as they would arrive.
    let owner = c.receipt.genesis.body.basis.actor.clone();
    let mut last = {
        let projection =
            c.f.state
                .store
                .lock()
                .unwrap()
                .read_shared_governance(c.f.workspace, &Replica)
                .unwrap()
                .1;
        *projection.order.last().unwrap()
    };
    for i in c.facts()..APPEARANCE_LIMIT - 1 {
        let fact = signed(FactBody {
            workspace: c.f.workspace,
            governance: c.receipt.genesis.body.governance,
            genesis: c.receipt.genesis_id,
            actor: owner.clone(),
            issuer_generation: Generation::Initial,
            dependencies: [last].into(),
            action: Action::SetAppearance(Appearance {
                name: format!("Name {i}"),
                icon: None,
                color: None,
            }),
        });
        last = fact.id().unwrap();
        c.f.state
            .store
            .lock()
            .unwrap()
            .apply_governance_fact(&fact, &Replica, at())
            .unwrap();
    }
    assert_eq!(c.facts(), APPEARANCE_LIMIT - 1);
    let signed = c.signed_facts();
    // The last one that fits.
    assert_eq!(
        c.rename("The last rename").await.0,
        axum::http::StatusCode::OK
    );
    assert_eq!(
        (c.facts(), c.signed_facts()),
        (APPEARANCE_LIMIT, signed + 1)
    );
    for answer in [
        c.rename("One too many").await,
        c.restyle(Some("\u{1F334}"), None, false).await,
    ] {
        assert_eq!(
            answer.1["code"],
            Code::PayloadTooLarge.as_str(),
            "{}",
            answer.1
        );
    }
    assert_eq!(
        (c.facts(), c.signed_facts()),
        (APPEARANCE_LIMIT, signed + 1)
    );
    assert_eq!(c.appearance().name, "The last rename");
    c.f.stop().await;
}

/// The desktop uses an Agent-vouched sharing connection for presence refresh.
/// The ordinary reader must not acquire signing authority as a side effect.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authorized_presence_join_refreshes_current_profile_name_and_emoji_and_keeps_membership() {
    use koru_store_api::auth::Caller;
    use koru_store_core::model::Scope;
    use koru_store_core::presence::envelope::{JoinAuth, SourceAllocation};
    use loro_protocol::protocol::{CrdtType, ProtocolMessage};

    for role in [Role::Owner, Role::Viewer] {
        let c = crew(role).await;
        c.f.state
            .sharing_service()
            .unwrap()
            .refresh_member_profile(c.f.workspace, c.f.profile)
            .await
            .unwrap();
        let before = c.facts();
        // The old confirmed alias remains stored. Presence must show the
        // actual Profile name after a rename, including previously saved copies.
        c.f.state
            .store
            .lock()
            .unwrap()
            .rename_profile(c.f.profile, "Claude")
            .unwrap();
        c.f.state
            .store
            .lock()
            .unwrap()
            .set_profile_appearance(c.f.profile, Some("😶‍🌫️"), Some("orange"))
            .unwrap();
        let join = ProtocolMessage::JoinRequest {
            crdt: CrdtType::LoroEphemeralStore,
            room_id: format!("document:{}", c.receipt.genesis.body.manifest),
            auth: JoinAuth {
                window: uuid::Uuid::new_v4(),
                views: true,
                canvas: true,
            }
            .encode()
            .unwrap(),
            version: Vec::new(),
        };
        let mut caller = Caller {
            scopes: vec![Scope::ReadDocuments, Scope::ManageWorkspaces],
            label: "appearance test".into(),
        };
        koru_store_api::presence::refresh_profile_for_join(&c.f.state, &caller, &join).await;
        assert_eq!(c.facts(), before, "ordinary presence does not sign");
        caller.scopes.push(Scope::ManageSharing);
        koru_store_api::presence::refresh_profile_for_join(&c.f.state, &caller, &join).await;
        assert_eq!(c.facts(), before + 1);
        assert_eq!(c.role(c.f.profile), Some(role));
        // The allocation used by the actual avatar renderer contains the
        // appearance, not just an updated private Profile catalog row.
        let (sender, mut frames) = tokio::sync::mpsc::unbounded_channel();
        let who = c.f.state.rooms.next_connection();
        koru_store_api::presence::handle(&c.f.state, &caller, who, &sender, join.clone()).unwrap();
        let frame = frames.try_recv().unwrap();
        let ProtocolMessage::JoinResponseOk {
            extra: Some(extra), ..
        } = loro_protocol::encoding::decode(&frame).unwrap()
        else {
            panic!("presence join refused")
        };
        let member = SourceAllocation::decode(&extra)
            .unwrap()
            .metadata
            .member
            .unwrap();
        assert_eq!(member.name, "Claude");
        assert_eq!(member.icon.as_deref(), Some("😶‍🌫️"));
        assert_eq!(member.color.as_deref(), Some("orange"));
        koru_store_api::presence::refresh_profile_for_join(&c.f.state, &caller, &join).await;
        assert_eq!(
            c.facts(),
            before + 1,
            "rejoining an unchanged profile is idempotent"
        );
        c.f.state.presence.close(who);
        c.f.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn public_profile_edits_keep_the_sharing_scope_requirement() {
    use koru_store_core::model::Scope;
    let c = crew(Role::Viewer).await;
    let uri = format!("/v1/profiles/{}/appearance", c.f.profile);
    let body = serde_json::json!({ "icon": "🦊", "color": "teal" });
    let refused = call_as(
        &c.f.state,
        &[Scope::ManageWorkspaces],
        "PATCH",
        uri.clone(),
        body.clone(),
    )
    .await;
    assert_eq!(refused.0, axum::http::StatusCode::FORBIDDEN);
    let accepted = call_as(
        &c.f.state,
        &[
            Scope::ReadDocuments,
            Scope::ManageWorkspaces,
            Scope::ManageSharing,
        ],
        "PATCH",
        uri,
        body,
    )
    .await;
    assert_eq!(accepted.0, axum::http::StatusCode::OK, "{}", accepted.1);
    let projection =
        c.f.state
            .store
            .lock()
            .unwrap()
            .read_shared_governance(c.f.workspace, &Replica)
            .unwrap()
            .1;
    assert_eq!(
        projection.profiles[&c.f.profile].icon.as_deref(),
        Some("🦊")
    );
    assert_eq!(
        projection.profiles[&c.f.profile].color.as_deref(),
        Some("teal")
    );
    assert_eq!(c.role(c.f.profile), Some(Role::Viewer));
    c.f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn profile_rename_refreshes_the_signed_participant_name() {
    use koru_store_core::model::Scope;
    let c = crew(Role::Viewer).await;
    let uri = format!("/v1/profiles/{}", c.f.profile);
    let body = serde_json::json!({ "name": "Claude" });
    let refused = call_as(
        &c.f.state,
        &[Scope::ManageWorkspaces],
        "PATCH",
        uri.clone(),
        body.clone(),
    )
    .await;
    assert_eq!(refused.0, axum::http::StatusCode::FORBIDDEN);
    let accepted = call_as(
        &c.f.state,
        &[
            Scope::ReadDocuments,
            Scope::ManageWorkspaces,
            Scope::ManageSharing,
        ],
        "PATCH",
        uri,
        body,
    )
    .await;
    assert_eq!(accepted.0, axum::http::StatusCode::OK, "{}", accepted.1);
    let projection =
        c.f.state
            .store
            .lock()
            .unwrap()
            .read_shared_governance(c.f.workspace, &Replica)
            .unwrap()
            .1;
    assert_eq!(projection.profiles[&c.f.profile].name, "Claude");
    assert_eq!(c.role(c.f.profile), Some(Role::Viewer));
    c.f.stop().await;
}
