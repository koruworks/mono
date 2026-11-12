// SPDX-License-Identifier: MPL-2.0

//! Governance format 3 through the real Store over real in-memory SQLite:
//! history verified from the governance unit alone, pins deciding who acts as
//! a member, member names, and the caps on what a member can add.

use super::*;

/// A host that answers nothing: no key, no current actor. What another
/// member's device knows of this one.
struct NoHost;
impl Authority for NoHost {
    fn verify_history(&self, _: WorkspaceId, _: &Actor, _: &[u8], _: &[u8]) -> Result<()> {
        Err(Error::new(Code::Forbidden, "no host history"))
    }
    fn check_current(&self, _: WorkspaceId, _: &Actor) -> Result<()> {
        Err(Error::bare(Code::Forbidden))
    }
    fn check_activation(&self, _: &ActivationBasis) -> Result<()> {
        Err(Error::bare(Code::Forbidden))
    }
    fn with_current(
        &self,
        _: WorkspaceId,
        _: &Actor,
        _: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        Err(Error::bare(Code::Forbidden))
    }
}

/// The refusal's code, for a call that answers a projection.
fn refused<T>(result: Result<T>) -> Code {
    match result {
        Ok(_) => panic!("accepted"),
        Err(error) => error.code(),
    }
}

impl Fixture {
    /// A fact by `actor` at `generation`.
    fn sign_as(
        &self,
        actor: &Actor,
        generation: Generation,
        deps: &[FactId],
        action: Action,
    ) -> SignedFact {
        let body = FactBody {
            workspace: self.workspace,
            governance: self.genesis.body.governance,
            genesis: self.genesis.id().unwrap(),
            actor: actor.clone(),
            issuer_generation: generation,
            dependencies: deps.iter().copied().collect(),
            action,
        };
        SignedFact {
            signature: signature(&SignedFact::signing_bytes(&body).unwrap()),
            body,
        }
    }
    fn actor_of(&self, profile: ProfileId) -> Actor {
        self.members.0.lock().unwrap()[&profile].clone()
    }
    fn heads(&self) -> Vec<FactId> {
        let facts = self.governance_bytes().facts().unwrap();
        let mut heads: std::collections::BTreeSet<FactId> = facts.keys().copied().collect();
        for fact in facts.values() {
            for dependency in &fact.body.dependencies {
                heads.remove(dependency);
            }
        }
        heads.into_iter().collect()
    }
    /// The governance unit exactly as committed, read from the workspace
    /// database on a connection of its own, and verified by a host that
    /// knows nothing.
    fn governance_bytes(&self) -> Governance {
        let repo = self.repo();
        let receipt = super::super::super::collaboration::activation(&repo.connection)
            .unwrap()
            .unwrap();
        let koru_store_core::ports::Opened::Normal(live) =
            koru_store_core::recovery::open_document(&repo, receipt.genesis.body.governance)
                .unwrap()
        else {
            panic!("governance recovered")
        };
        Governance::from_snapshot(&live.export_snapshot().unwrap(), &receipt, &NoHost).unwrap()
    }
    fn state(&mut self, profile: ProfileId, name: &str) {
        let actor = self.actor_of(profile);
        let projection = self
            .store
            .shared_governance_projection(self.workspace, self.keys.as_ref())
            .unwrap();
        let generation = projection.members[&profile].0;
        let deps = self.heads();
        let fact = self.sign_as(
            &actor,
            generation,
            &deps,
            Action::SetMemberProfile(MemberProfile {
                name: name.into(),
                color: Some(format!("color:{name}")),
            }),
        );
        self.store
            .apply_governance_fact(&fact, self.keys.as_ref(), at())
            .unwrap();
    }
    fn page_write(&mut self) -> Result<()> {
        let frame = self.type_into_page("x");
        self.send_page(frame)
    }
    /// A write from a throwaway copy of the client replica, for one that is
    /// expected to refuse: the replica itself stays at durable state.
    fn refused_write(&mut self) -> Code {
        let copy = self.source.fork();
        copy.set_peer_id(909).unwrap();
        let before = copy.oplog_vv();
        copy.get_text("text").insert(0, "refused").unwrap();
        copy.commit();
        code(self.send_page(copy.export(loro::ExportMode::updates(&before)).unwrap()))
    }
}

#[test]
fn a_device_holding_only_the_governance_bytes_sees_the_same_members() {
    let mut f = Fixture::format_three();
    let (editor, _) = f.member(Role::Editor);
    let (admin, _) = f.member(Role::Admin);
    let owner = f.owner.profile;
    f.state(owner, "Ada");
    f.state(editor, "Grace");
    let here = f
        .store
        .shared_governance_projection(f.workspace, f.keys.as_ref())
        .unwrap();
    let listed = f
        .store
        .shared_workspace_members(f.workspace, f.keys.as_ref())
        .unwrap();
    // Another device: only the committed bytes, a host that knows nobody.
    let elsewhere = f.governance_bytes().project(&NoHost).unwrap();
    assert_eq!(elsewhere.members, here.members);
    assert_eq!(elsewhere.pins, here.pins);
    assert_eq!(elsewhere.profiles, here.profiles);
    assert_eq!(elsewhere.outcomes, here.outcomes);
    assert_eq!(elsewhere.member_views(), listed);
    // A restarted Store whose host refuses everything reads the same.
    let mut cold = f.reopen();
    assert_eq!(
        cold.shared_workspace_members(f.workspace, &NoHost).unwrap(),
        listed
    );
    assert_eq!(listed.len(), 3);
    for view in &listed {
        assert_eq!(view.pin, f.actor_of(view.profile).binding);
        assert_eq!(view.pin_kind, PinKind::Origin);
    }
    let by = |profile| listed.iter().find(|view| view.profile == profile).unwrap();
    assert_eq!(by(owner).role, Role::Owner);
    assert_eq!(by(owner).name.as_deref(), Some("Ada"));
    assert_eq!(by(owner).color.as_deref(), Some("color:Ada"));
    assert_eq!(by(editor).name.as_deref(), Some("Grace"));
    assert_eq!(by(admin).role, Role::Admin);
    assert_eq!(by(admin).name, None);
    // And formats 1 and 2 have no member pins to list.
    let mut legacy = Fixture::new();
    assert_eq!(
        code(
            legacy
                .store
                .shared_workspace_members(legacy.workspace, legacy.keys.as_ref())
        ),
        Code::Forbidden
    );
}

#[test]
fn only_the_pinned_device_acts_and_a_new_pin_replaces_the_cached_cut() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let pinned = f.actor_of(editor);
    f.act_as(editor);
    f.page_write().unwrap();
    // The same Profile on another device: current for the host, and the
    // cached cut for this governance position already exists. Not the pin.
    let second = bound(editor, [9; 16]);
    f.keys.actors.lock().unwrap().push(second.clone());
    f.members.0.lock().unwrap().insert(editor, second.clone());
    let rows = f.rows();
    assert_eq!(f.refused_write(), Code::Forbidden);
    assert_eq!(f.rows(), rows);
    // The Owner removes the member and admits them again on that device: a
    // new generation, a new pin, a new governance position.
    let deps = f.heads();
    let remove = f.sign(
        &deps,
        Action::Remove {
            target: editor,
            expected: Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            },
        },
    );
    let r = remove.id().unwrap();
    f.store
        .apply_governance_fact(&remove, f.keys.as_ref(), at())
        .unwrap();
    let regrant = f.sign(
        &[r],
        Action::Grant {
            target: editor,
            expected: Some(Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(r),
            }),
            role: Role::Editor,
            pin: Some(second.binding),
        },
    );
    f.store
        .apply_governance_grant(&regrant, &reference(editor, [9; 16]), f.keys.as_ref(), at())
        .unwrap();
    // The cut moved with the position: the new device writes, the old
    // device no longer does, though the host still vouches for both.
    f.page_write().unwrap();
    f.members.0.lock().unwrap().insert(editor, pinned.clone());
    assert_eq!(f.refused_write(), Code::Forbidden);
    // The old device's own fact for the new generation refuses outright.
    let forged = f.sign_as(
        &pinned,
        Generation::Granted(regrant.id().unwrap()),
        &[regrant.id().unwrap()],
        Action::SetMemberProfile(MemberProfile {
            name: "Old device".into(),
            color: None,
        }),
    );
    assert!(
        f.store
            .apply_governance_fact(&forged, f.keys.as_ref(), at())
            .is_err()
    );
}

#[test]
fn a_member_cannot_pin_a_squatter_and_nothing_enters_the_map_without_an_applied_grant() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let editor_actor = f.actor_of(editor);
    let before = f.governance_bytes().references().unwrap();
    let rows = f.rows();
    // A newcomer's ProfileId, squatted on a device the Editor controls.
    let newcomer = ProfileId::new();
    let squat = f.sign_as(
        &editor_actor,
        Generation::Granted(grant),
        &f.heads(),
        Action::Grant {
            target: newcomer,
            expected: None,
            role: Role::Editor,
            pin: Some(bound(newcomer, [44; 16]).binding),
        },
    );
    assert_eq!(
        refused(f.store.apply_governance_grant(
            &squat,
            &reference(newcomer, [44; 16]),
            f.keys.as_ref(),
            at()
        )),
        Code::Forbidden
    );
    // The Editor's own Profile on a second device, by the Editor: refused.
    let rebind = f.sign_as(
        &editor_actor,
        Generation::Granted(grant),
        &f.heads(),
        Action::Grant {
            target: editor,
            expected: Some(Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            }),
            role: Role::Editor,
            pin: Some(bound(editor, [45; 16]).binding),
        },
    );
    assert_eq!(
        refused(f.store.apply_governance_grant(
            &rebind,
            &reference(editor, [45; 16]),
            f.keys.as_ref(),
            at()
        )),
        Code::Forbidden
    );
    // A reference that is not the one the Grant pins, even by the Owner.
    let mismatched = f.sign(
        &f.heads(),
        Action::Grant {
            target: newcomer,
            expected: None,
            role: Role::Viewer,
            pin: Some(bound(newcomer, [46; 16]).binding),
        },
    );
    assert!(
        f.store
            .apply_governance_grant(
                &mismatched,
                &reference(newcomer, [47; 16]),
                f.keys.as_ref(),
                at()
            )
            .is_err()
    );
    // And a Grant without its reference.
    assert!(
        f.store
            .apply_governance_fact(&mismatched, f.keys.as_ref(), at())
            .is_err()
    );
    assert_eq!(f.rows(), rows, "nothing was written");
    assert_eq!(f.governance_bytes().references().unwrap(), before);
}

#[test]
fn a_removed_members_name_leaves_the_member_list() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    f.state(editor, "Grace");
    f.state(editor, "Grace Hopper");
    let listed = f
        .store
        .shared_workspace_members(f.workspace, f.keys.as_ref())
        .unwrap();
    assert_eq!(
        listed
            .iter()
            .find(|view| view.profile == editor)
            .unwrap()
            .name
            .as_deref(),
        Some("Grace Hopper")
    );
    let deps = f.heads();
    let remove = f.sign(
        &deps,
        Action::Remove {
            target: editor,
            expected: Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            },
        },
    );
    f.store
        .apply_governance_fact(&remove, f.keys.as_ref(), at())
        .unwrap();
    let listed = f
        .store
        .shared_workspace_members(f.workspace, f.keys.as_ref())
        .unwrap();
    assert!(listed.iter().all(|view| view.profile != editor));
    // Nor can the removed member restate it.
    let actor = f.actor_of(editor);
    let late = f.sign_as(
        &actor,
        Generation::Granted(grant),
        &f.heads(),
        Action::SetMemberProfile(MemberProfile {
            name: "Still here".into(),
            color: None,
        }),
    );
    assert!(
        f.store
            .apply_governance_fact(&late, f.keys.as_ref(), at())
            .is_err()
    );
    // Another member's profile cannot be stated at all: there is no target,
    // and signing as them is not their pin.
    let mut as_owner = f.sign_as(
        &actor,
        Generation::Initial,
        &f.heads(),
        Action::SetMemberProfile(MemberProfile {
            name: "Owner?".into(),
            color: None,
        }),
    );
    as_owner.body.actor.profile = f.owner.profile;
    as_owner.signature = signature(&SignedFact::signing_bytes(&as_owner.body).unwrap());
    assert!(
        f.store
            .apply_governance_fact(&as_owner, f.keys.as_ref(), at())
            .is_err()
    );
}

#[test]
fn a_members_seventeenth_fact_is_over_the_cap_and_changes_nothing() {
    let mut f = Fixture::format_three();
    let (admin, grant) = f.member(Role::Admin);
    let actor = f.actor_of(admin);
    // The Admin's own allowance is sixteen membership facts.
    for _ in 0..Caps::DEFAULT.member_membership {
        let viewer = ProfileId::new();
        let deps = f.heads();
        let fact = f.sign_as(
            &actor,
            Generation::Granted(grant),
            &deps,
            Action::Grant {
                target: viewer,
                expected: None,
                role: Role::Viewer,
                pin: Some(bound(viewer, [3; 16]).binding),
            },
        );
        f.store
            .apply_governance_grant(&fact, &reference(viewer, [3; 16]), f.keys.as_ref(), at())
            .unwrap();
    }
    let before = f
        .store
        .shared_governance_projection(f.workspace, f.keys.as_ref())
        .unwrap();
    let rows = f.rows();
    let viewer = ProfileId::new();
    let deps = f.heads();
    let over = f.sign_as(
        &actor,
        Generation::Granted(grant),
        &deps,
        Action::Grant {
            target: viewer,
            expected: None,
            role: Role::Viewer,
            pin: Some(bound(viewer, [3; 16]).binding),
        },
    );
    assert_eq!(
        refused(f.store.apply_governance_grant(
            &over,
            &reference(viewer, [3; 16]),
            f.keys.as_ref(),
            at()
        )),
        Code::Forbidden
    );
    assert_eq!(f.rows(), rows);
    let after = f
        .store
        .shared_governance_projection(f.workspace, f.keys.as_ref())
        .unwrap();
    assert_eq!(after.members, before.members);
    assert_eq!(after.outcomes, before.outcomes);
    // The Owner, with an allowance of its own, still removes the Admin.
    let deps = f.heads();
    let remove = f.sign(
        &deps,
        Action::Remove {
            target: admin,
            expected: Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            },
        },
    );
    let projection = f
        .store
        .apply_governance_fact(&remove, f.keys.as_ref(), at())
        .unwrap();
    assert_eq!(projection.active_role(admin), None);
}
