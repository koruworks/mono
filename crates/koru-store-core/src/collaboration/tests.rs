// SPDX-License-Identifier: MPL-2.0

use super::*;
use loro::{ExportMode, LoroDoc};

// Model tests inject authenticated evidence; real Ed25519 is covered by the
// device adapter. This deterministic MAC-like fixture is not production crypto.
struct Evidence;
fn signature(message: &[u8]) -> Vec<u8> {
    blake3::hash(message).as_bytes().repeat(2)
}
impl Authority for Evidence {
    fn verify_history(&self, _: WorkspaceId, _: &Actor, message: &[u8], sig: &[u8]) -> Result<()> {
        if signature(message) == sig {
            Ok(())
        } else {
            Err(refusal())
        }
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
fn actor(n: u128) -> Actor {
    Actor {
        profile: ProfileId::from_uuid(uuid::Uuid::from_u128(n)),
        device: [n as u8; 16],
        binding: BindingEvidenceId([n as u8; 32]),
    }
}
fn appearance(name: &str) -> Appearance {
    Appearance {
        name: name.into(),
        icon: None,
        color: None,
    }
}
fn genesis() -> SignedGenesis {
    let body = GenesisBody {
        initial_attachments: None,
        invitations: None,
        basis: ActivationBasis {
            workspace: WorkspaceId::from_uuid(uuid::Uuid::from_u128(10)),
            authority_id: [9; 32],
            actor: actor(1),
        },
        request_id: [8; 16],
        manifest: DocumentId::from_uuid(uuid::Uuid::from_u128(11)),
        governance: DocumentId::from_uuid(uuid::Uuid::from_u128(12)),
        manifest_version: vec![],
        appearance: appearance("Original"),
    };
    SignedGenesis {
        signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
        body,
    }
}
fn fact(
    g: &SignedGenesis,
    issuer: Actor,
    generation: Generation,
    dependencies: &[FactId],
    action: Action,
) -> SignedFact {
    let body = FactBody {
        workspace: g.body.basis.workspace,
        governance: g.body.governance,
        genesis: g.id().unwrap(),
        actor: issuer,
        issuer_generation: generation,
        dependencies: dependencies.iter().copied().collect(),
        action,
    };
    SignedFact {
        signature: signature(&SignedFact::signing_bytes(&body).unwrap()),
        body,
    }
}
fn receipt(g: &SignedGenesis) -> ActivationReceipt {
    ActivationReceipt {
        genesis: g.clone(),
        genesis_id: g.id().unwrap(),
    }
}
fn raw(unit: &Governance) -> LoroDoc {
    let doc = LoroDoc::new();
    doc.import(&unit.snapshot().unwrap()).unwrap();
    doc.set_peer_id(99).unwrap();
    doc
}

// ---------------------------------------------------------------------------
// Governance format 3 verifies real Ed25519 from the unit, so its fixtures
// sign with real keys: member n's origin device has key seed n and device id
// [n; 16], and its zero-edge origin reference is what its memberships pin.
// ---------------------------------------------------------------------------

use crate::profile_units::binding::{BindingReference, DeviceIdentity};
use ed25519_dalek::Signer as _;

fn identity_with(n: u128, seed: u8) -> DeviceIdentity {
    DeviceIdentity {
        device: [n as u8; 16],
        public_key: ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
            .verifying_key()
            .to_bytes(),
        endpoint: [seed ^ 0x5a; 32],
    }
}
/// Member n's origin reference on the device with key seed `seed`.
fn reference_with(n: u128, seed: u8) -> BindingReference {
    BindingReference::device_chain(
        actor(n).profile,
        identity_with(n, seed),
        identity_with(n, seed),
        vec![],
    )
    .unwrap()
}
fn reference(n: u128) -> BindingReference {
    reference_with(n, n as u8)
}
/// Member n acting from the device `reference_with(n, seed)` names.
fn pinned_with(n: u128, seed: u8) -> Actor {
    Actor {
        profile: actor(n).profile,
        device: [n as u8; 16],
        binding: reference_with(n, seed).id().unwrap(),
    }
}
fn pinned(n: u128) -> Actor {
    pinned_with(n, n as u8)
}
fn ed_sign(seed: u8, message: &[u8]) -> Vec<u8> {
    ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
        .sign(message)
        .to_bytes()
        .to_vec()
}
fn n_of(profile: ProfileId) -> u128 {
    profile.as_uuid().as_u128()
}
/// The sealed invitation-capable genesis, activated by member 1's origin.
fn pinned_genesis() -> SignedGenesis {
    let mut g = sealed(genesis(), true);
    g.body.basis.actor = pinned(1);
    g.signature = ed_sign(1, &SignedGenesis::signing_bytes(&g.body).unwrap());
    g
}
/// A format 3 fact by member n from the device with key seed `seed`. A Grant
/// without a pin is given its target's origin pin.
fn signed_with(
    g: &SignedGenesis,
    n: u128,
    seed: u8,
    generation: Generation,
    dependencies: &[FactId],
    action: Action,
) -> SignedFact {
    let action = match action {
        Action::Grant {
            target,
            expected,
            role,
            pin: None,
        } => Action::Grant {
            target,
            expected,
            role,
            pin: Some(pinned(n_of(target)).binding),
        },
        other => other,
    };
    let body = FactBody {
        workspace: g.body.basis.workspace,
        governance: g.body.governance,
        genesis: g.id().unwrap(),
        actor: pinned_with(n, seed),
        issuer_generation: generation,
        dependencies: dependencies.iter().copied().collect(),
        action,
    };
    SignedFact {
        signature: ed_sign(seed, &SignedFact::signing_bytes(&body).unwrap()),
        body,
    }
}

/// One fixture over every format: legacy formats sign with the MAC above
/// and verify through the host; format 3 signs with real keys and pins.
struct Fx {
    g: SignedGenesis,
}

impl Fx {
    fn legacy() -> Self {
        Self { g: genesis() }
    }
    fn sealed_legacy() -> Self {
        Self {
            g: sealed(genesis(), false),
        }
    }
    fn pinned() -> Self {
        Self {
            g: pinned_genesis(),
        }
    }
    fn every() -> [Self; 3] {
        [Self::legacy(), Self::sealed_legacy(), Self::pinned()]
    }
    fn three(&self) -> bool {
        self.g.body.issues_invitations()
    }
    fn actor(&self, n: u128) -> Actor {
        if self.three() { pinned(n) } else { actor(n) }
    }
    fn fact(&self, n: u128, generation: Generation, deps: &[FactId], action: Action) -> SignedFact {
        if self.three() {
            signed_with(&self.g, n, n as u8, generation, deps, action)
        } else {
            fact(&self.g, actor(n), generation, deps, action)
        }
    }
    fn create(&self, peer: u64) -> Governance {
        if self.three() {
            Governance::create_pinned(&self.g, &reference(1), peer).unwrap()
        } else {
            Governance::create(&self.g, peer, &Evidence).unwrap()
        }
    }
    fn add(&self, unit: &Governance, f: &SignedFact) -> Result<Governance> {
        match &f.body.action {
            Action::Grant {
                target,
                pin: Some(_),
                ..
            } => unit.with_grant(f, &reference(n_of(*target)), &Evidence),
            _ => unit.with_fact(f, &Evidence),
        }
    }
}

#[test]
fn sealed_governance_format_must_match_the_authenticated_body() {
    let mut g = genesis();
    g.body.manifest_version = b"[]".to_vec();
    g.body.initial_attachments = Some(crate::shared_blobs::Commitment {
        mode: crate::shared_blobs::CutMode::CurrentStateWithTrashV1,
        digest: FactId([5; 32]),
        resources: 0,
        hashes: 0,
    });
    g.signature = signature(&SignedGenesis::signing_bytes(&g.body).unwrap());
    let unit = Governance::create(&g, 7, &Evidence).unwrap();
    Governance::from_snapshot(&unit.snapshot().unwrap(), &receipt(&g), &Evidence).unwrap();
    for version in [1, 3] {
        let doc = raw(&unit);
        doc.get_map("meta")
            .insert("schema_version", version)
            .unwrap();
        doc.commit();
        assert!(
            Governance::from_snapshot(
                &doc.export(ExportMode::Snapshot).unwrap(),
                &receipt(&g),
                &Evidence
            )
            .is_err()
        );
    }
}

#[test]
fn appearance_requires_owner_and_does_not_change_membership_predecessor() {
    let g = genesis();
    let unit = Governance::create(&g, 7, &Evidence).unwrap();
    let grant = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[],
        Action::Grant {
            target: actor(2).profile,
            expected: None,
            role: Role::Editor,
            pin: None,
        },
    );
    let gid = grant.id().unwrap();
    let unit = unit.with_fact(&grant, &Evidence).unwrap();
    let edit = fact(
        &g,
        actor(2),
        Generation::Granted(gid),
        &[gid],
        Action::SetAppearance(appearance("Editor")),
    );
    let unit = unit.with_fact(&edit, &Evidence).unwrap();
    let owner = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[gid],
        Action::SetAppearance(appearance("Owner")),
    );
    let result = unit
        .with_fact(&owner, &Evidence)
        .unwrap()
        .project(&Evidence)
        .unwrap();
    assert_eq!(result.appearance.name, "Owner");
    assert!(matches!(
        result.outcomes[&edit.id().unwrap()],
        Outcome::RejectedAtBasis(_)
    ));
    assert_eq!(
        result.members[&actor(1).profile],
        (Generation::Initial, None, Some(Role::Owner))
    );
    assert_eq!(
        result.members[&actor(2).profile],
        (Generation::Granted(gid), Some(gid), Some(Role::Editor))
    );
}

#[test]
fn late_removal_draws_the_line_and_regrant_keeps_generation() {
    let x = Fx::pinned();
    let grant = x.fact(
        1,
        Generation::Initial,
        &[],
        Action::Grant {
            target: actor(2).profile,
            expected: None,
            role: Role::Admin,
            pin: None,
        },
    );
    let gid = grant.id().unwrap();
    // The Admin's grant the Owner's removing device had not seen.
    let concurrent = x.fact(
        2,
        Generation::Granted(gid),
        &[gid],
        Action::Grant {
            target: actor(3).profile,
            expected: None,
            role: Role::Editor,
            pin: None,
        },
    );
    let remove = x.fact(
        1,
        Generation::Initial,
        &[gid],
        Action::Remove {
            target: actor(2).profile,
            expected: Expected {
                generation: Generation::Granted(gid),
                predecessor: Some(gid),
            },
        },
    );
    let rid = remove.id().unwrap();
    let regrant = x.fact(
        1,
        Generation::Initial,
        &[rid],
        Action::Grant {
            target: actor(2).profile,
            expected: Some(Expected {
                generation: Generation::Granted(gid),
                predecessor: Some(rid),
            }),
            role: Role::Admin,
            pin: None,
        },
    );
    let mut unit = x.create(7);
    for f in [&grant, &concurrent] {
        unit = x.add(&unit, f).unwrap();
    }
    assert_eq!(
        unit.project(&Evidence)
            .unwrap()
            .active_role(actor(3).profile),
        Some(Role::Editor)
    );
    for f in [&remove, &regrant] {
        unit = x.add(&unit, f).unwrap();
    }
    let result = unit.project(&Evidence).unwrap();
    assert_eq!(result.active_role(actor(3).profile), None);
    assert_eq!(
        result.outcomes[&concurrent.id().unwrap()],
        Outcome::RejectedAtProjection(koru_collab_governance::Refusal::OutsideRemovalLine)
    );
    assert_eq!(
        result.members[&actor(2).profile].0,
        Generation::Granted(regrant.id().unwrap())
    );
    // Another arrival order. A fact arrives after its dependencies and the
    // Grant of the generation it names, as Loro delivers it: its signer held
    // them.
    let mut reverse = x.create(8);
    for f in [&grant, &remove, &regrant, &concurrent] {
        reverse = x.add(&reverse, f).unwrap();
    }
    let other = reverse.project(&Evidence).unwrap();
    assert_eq!(other.members, result.members);
    assert_eq!(other.outcomes, result.outcomes);
    assert_eq!(other.appearance, result.appearance);
}

#[test]
fn concurrent_appearance_order_and_causal_removal_are_deterministic() {
    let g = genesis();
    let grant = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[],
        Action::Grant {
            target: actor(2).profile,
            expected: None,
            role: Role::Editor,
            pin: None,
        },
    );
    let gid = grant.id().unwrap();
    // Two of the Owner's devices rename concurrently; an Editor's rename
    // never applies.
    let a = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[gid],
        Action::SetAppearance(appearance("First")),
    );
    let b = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[],
        Action::SetAppearance(appearance("Second")),
    );
    let editor = fact(
        &g,
        actor(2),
        Generation::Granted(gid),
        &[gid],
        Action::SetAppearance(appearance("Editor")),
    );
    let remove = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[a.id().unwrap(), b.id().unwrap(), editor.id().unwrap()],
        Action::Remove {
            target: actor(2).profile,
            expected: Expected {
                generation: Generation::Granted(gid),
                predecessor: Some(gid),
            },
        },
    );
    let expected = if a.id().unwrap() > b.id().unwrap() {
        "First"
    } else {
        "Second"
    };
    for order in [
        [&grant, &a, &b, &editor, &remove],
        [&remove, &editor, &b, &a, &grant],
    ] {
        let mut unit = Governance::create(&g, 7, &Evidence).unwrap();
        for f in order {
            unit = unit.with_fact(f, &Evidence).unwrap();
        }
        assert_eq!(unit.project(&Evidence).unwrap().appearance.name, expected);
    }
}

#[test]
fn unknown_references_round_trip_full_ids_despite_rank_insertion() {
    let g = genesis();
    let missing = [FactId([0; 32]), FactId([255; 32])];
    let pending = fact(
        &g,
        actor(1),
        Generation::Initial,
        &missing,
        Action::SetAppearance(appearance("Pending")),
    );
    let mut unit = Governance::create(&g, 7, &Evidence)
        .unwrap()
        .with_fact(&pending, &Evidence)
        .unwrap();
    for name in ["A", "B", "C"] {
        let f = fact(
            &g,
            actor(1),
            Generation::Initial,
            &[],
            Action::SetAppearance(appearance(name)),
        );
        unit = unit.with_fact(&f, &Evidence).unwrap();
        assert_eq!(
            unit.project(&Evidence).unwrap().outcomes[&pending.id().unwrap()],
            Outcome::PendingDependencies(missing.into_iter().collect())
        );
    }
}

#[test]
fn immutable_history_refuses_hidden_rewrite_delete_and_foreign_headers() {
    let g = genesis();
    let f = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[],
        Action::SetAppearance(appearance("Valid")),
    );
    let unit = Governance::create(&g, 7, &Evidence)
        .unwrap()
        .with_fact(&f, &Evidence)
        .unwrap();
    for attack in 0..3 {
        let doc = raw(&unit);
        if attack == 0 {
            let mut invalid = f.clone();
            invalid.signature[0] ^= 1;
            doc.get_map("facts")
                .insert(
                    &f.id().unwrap().key(),
                    serde_json::to_string(&invalid).unwrap(),
                )
                .unwrap();
            doc.commit();
            doc.get_map("facts")
                .insert(&f.id().unwrap().key(), serde_json::to_string(&f).unwrap())
                .unwrap();
        } else if attack == 1 {
            doc.get_map("facts").delete(&f.id().unwrap().key()).unwrap();
            doc.commit();
            doc.get_map("facts")
                .insert(&f.id().unwrap().key(), serde_json::to_string(&f).unwrap())
                .unwrap();
        } else {
            doc.get_map("meta")
                .insert("workspace_id", WorkspaceId::new().to_storage())
                .unwrap();
            doc.commit();
            doc.get_map("meta")
                .insert("workspace_id", g.body.basis.workspace.to_storage())
                .unwrap();
        }
        doc.commit();
        assert!(
            Governance::from_snapshot(
                &doc.export(ExportMode::Snapshot).unwrap(),
                &receipt(&g),
                &Evidence
            )
            .is_err()
        );
    }
    let doc = raw(&unit);
    doc.get_map("meta").insert("schema_version", 2).unwrap();
    doc.commit();
    assert!(
        Governance::from_snapshot(
            &doc.export(ExportMode::Snapshot).unwrap(),
            &receipt(&g),
            &Evidence
        )
        .is_err()
    );
    assert_eq!(unit.project(&Evidence).unwrap().appearance.name, "Valid");
}

#[test]
fn held_writer_and_signed_bytes_are_stable() {
    let g = genesis();
    let f = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[],
        Action::SetAppearance(appearance("Signed")),
    );
    let unit = Governance::create(&g, 7, &Evidence)
        .unwrap()
        .with_fact(&f, &Evidence)
        .unwrap();
    assert_eq!(unit.version().iter().count(), 1);
    assert!(unit.version().get(&7).is_some());
    // Frozen codec fingerprints cover domain separators, full IDs, enums,
    // struct field order and escaping. Intentional changes need a new version.
    assert_eq!(
        g.id().unwrap().key(),
        "fcf8f2d7a2a1cda29220fa4255549585b3cfbadf26692ff89765cedb29955867"
    );
    assert_eq!(
        f.id().unwrap().key(),
        "3975d9d2f63ffe99af9315025a68eb3bfa4812038604cca0e66a5226defc2f20"
    );
    let expected = concat!(
        "koru:workspace-governance:genesis:v1\0",
        r#"{"basis":{"workspace":"00000000-0000-0000-0000-00000000000a","authority_id":[9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9],"actor":{"profile":"00000000-0000-0000-0000-000000000001","device":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1],"binding":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1]}},"request_id":[8,8,8,8,8,8,8,8,8,8,8,8,8,8,8,8],"manifest":"00000000-0000-0000-0000-00000000000b","governance":"00000000-0000-0000-0000-00000000000c","manifest_version":[],"appearance":{"name":"Original","icon":null,"color":null}}"#
    );
    assert_eq!(
        SignedGenesis::signing_bytes(&g.body).unwrap(),
        expected.as_bytes()
    );
}

#[test]
fn every_authority_field_is_bound_and_shared_appearance_is_bounded() {
    let g = genesis();
    let f = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[],
        Action::SetAppearance(appearance("Signed")),
    );
    for field in 0..10 {
        let mut changed = f.body.clone();
        match field {
            0 => changed.workspace = WorkspaceId::new(),
            1 => changed.governance = DocumentId::new(),
            2 => changed.genesis = FactId([42; 32]),
            3 => changed.actor.profile = actor(9).profile,
            4 => changed.actor.device[0] ^= 1,
            5 => changed.actor.binding.0[0] ^= 1,
            6 => changed.issuer_generation = Generation::Granted(FactId([8; 32])),
            7 => {
                changed.dependencies.insert(FactId([7; 32]));
            }
            8 => changed.action = Action::SetAppearance(appearance("Changed")),
            _ => {
                changed.action = Action::Grant {
                    target: actor(2).profile,
                    expected: None,
                    role: Role::Viewer,
                    pin: None,
                }
            }
        }
        assert!(
            Evidence
                .verify_history(
                    changed.workspace,
                    &changed.actor,
                    &SignedFact::signing_bytes(&changed).unwrap(),
                    &f.signature
                )
                .is_err()
        );
    }
    let mut value = appearance("Shared");
    value.icon = Some("🌿".repeat(1024));
    value.color = Some("x".repeat(4096));
    assert!(value.validate().is_ok());
    value.icon.as_mut().unwrap().push('x');
    assert_eq!(value.validate().unwrap_err().code(), Code::PayloadTooLarge);
}

#[test]
fn staged_pending_and_foreign_snapshots_leave_held_authority_unchanged() {
    let g = genesis();
    let held = Governance::create(&g, 7, &Evidence).unwrap();
    let first = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[],
        Action::SetAppearance(appearance("First")),
    );
    let a = held.with_fact(&first, &Evidence).unwrap();
    let second = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[first.id().unwrap()],
        Action::SetAppearance(appearance("Second")),
    );
    let b = a.with_fact(&second, &Evidence).unwrap();
    let gap = b.updates_since(&a.version()).unwrap();
    assert!(
        held.staged_import(&[gap.clone()], &Evidence)
            .unwrap()
            .is_pending()
    );
    assert!(held.facts().unwrap().is_empty());
    let complete = held
        .staged_import(&[a.updates_since(&held.version()).unwrap(), gap], &Evidence)
        .unwrap()
        .applied()
        .unwrap();
    assert_eq!(
        complete.project(&Evidence).unwrap().appearance.name,
        "Second"
    );
    let mut foreign = g.clone();
    foreign.body.basis.workspace = WorkspaceId::new();
    foreign.signature = signature(&SignedGenesis::signing_bytes(&foreign.body).unwrap());
    let foreign = Governance::create(&foreign, 1, &Evidence).unwrap();
    assert!(
        held.staged_import(&[foreign.snapshot().unwrap()], &Evidence)
            .is_err()
    );
    assert!(held.facts().unwrap().is_empty());
}

fn sealed(mut g: SignedGenesis, invitations: bool) -> SignedGenesis {
    g.body.manifest_version = b"[]".to_vec();
    g.body.initial_attachments = Some(crate::shared_blobs::Commitment {
        mode: crate::shared_blobs::CutMode::CurrentStateWithTrashV1,
        digest: FactId([5; 32]),
        resources: 0,
        hashes: 0,
    });
    g.body.invitations = invitations.then_some(InvitationRules::V1);
    g.signature = signature(&SignedGenesis::signing_bytes(&g.body).unwrap());
    g
}
fn policy(instance: u128) -> InvitationPolicy {
    InvitationPolicy {
        instance: AdmissionInvitationId::from_uuid(uuid::Uuid::from_u128(instance)),
        mode: crate::admission::Mode::OneOff,
        role: Role::Editor,
        disclosure: Disclosure {
            history: true,
            trash: false,
        },
        expires_at_ms: 86_400_000,
        secret_digest: [6; 32],
        redeemer: Designation {
            generation: 1,
            transfer: AdmissionTransferId::from_uuid(uuid::Uuid::from_u128(77)),
        },
    }
}

#[test]
fn invitation_genesis_v3_and_policy_fact_bytes_are_fixed_vectors() {
    let g = sealed(genesis(), true);
    assert_eq!(g.body.governance_format(), INVITATION_GOVERNANCE_FORMAT);
    // Regression fingerprints of this codec; the Ed25519 known answer over
    // the same literal lives with the device adapter. Intentional change
    // needs a new domain version, never an edit here.
    let literal = concat!(
        "koru:workspace-governance:genesis:v3\0",
        r#"{"basis":{"workspace":"00000000-0000-0000-0000-00000000000a","authority_id":[9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9],"actor":{"profile":"00000000-0000-0000-0000-000000000001","device":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1],"binding":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1]}},"request_id":[8,8,8,8,8,8,8,8,8,8,8,8,8,8,8,8],"manifest":"00000000-0000-0000-0000-00000000000b","governance":"00000000-0000-0000-0000-00000000000c","manifest_version":[91,93],"appearance":{"name":"Original","icon":null,"color":null},"initial_attachments":{"mode":"current_state_with_trash_v1","digest":[5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5],"resources":0,"hashes":0},"invitations":{"version":1}}"#
    );
    assert_eq!(
        SignedGenesis::signing_bytes(&g.body).unwrap(),
        literal.as_bytes()
    );
    assert_eq!(
        g.id().unwrap().key(),
        blake3::hash(literal.as_bytes()).to_hex().to_string()
    );
    let issue = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[],
        Action::Issue(policy(30)),
    );
    let fact_literal = format!(
        "koru:workspace-governance:fact:v1\0{}",
        concat!(
            r#"{"workspace":"00000000-0000-0000-0000-00000000000a","governance":"00000000-0000-0000-0000-00000000000c","genesis":GENESIS,"actor":{"profile":"00000000-0000-0000-0000-000000000001","device":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1],"binding":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1]},"issuer_generation":"Initial","dependencies":[],"action":{"Issue":{"instance":"00000000-0000-0000-0000-00000000001e","mode":"OneOff","role":"Editor","disclosure":{"history":true,"trash":false},"expires_at_ms":86400000,"secret_digest":[6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6],"redeemer":{"generation":1,"transfer":"00000000-0000-0000-0000-00000000004d"}}}}"#
        )
        .replace(
            "GENESIS",
            &serde_json::to_string(&g.id().unwrap()).unwrap()
        )
    );
    assert_eq!(
        SignedFact::signing_bytes(&issue.body).unwrap(),
        fact_literal.as_bytes()
    );
    let cancel = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[issue.id().unwrap()],
        Action::Cancel {
            invitation: policy(30).instance,
        },
    );
    let encoded = serde_json::to_string(&cancel.body.action).unwrap();
    assert_eq!(
        encoded,
        r#"{"Cancel":{"invitation":"00000000-0000-0000-0000-00000000001e"}}"#
    );
    // The unchanged legacy vectors keep their exact bytes alongside v3.
    assert_eq!(
        genesis().id().unwrap().key(),
        "fcf8f2d7a2a1cda29220fa4255549585b3cfbadf26692ff89765cedb29955867"
    );
    // v3 needs the seal; an invitation marker alone is not a genesis shape.
    let mut unsealed = genesis();
    unsealed.body.invitations = Some(InvitationRules::V1);
    assert!(SignedGenesis::signing_bytes(&unsealed.body).is_err());
    let mut future = g.body.clone();
    future.invitations = Some(InvitationRules { version: 2 });
    assert!(SignedGenesis::signing_bytes(&future).is_err());
}

#[test]
fn fresh_format_three_round_trips_issue_and_cancel_without_membership_steps() {
    let x = Fx::pinned();
    let g = &x.g;
    let unit = x.create(7);
    let issue = x.fact(1, Generation::Initial, &[], Action::Issue(policy(30)));
    let unit = x.add(&unit, &issue).unwrap();
    let reopened =
        Governance::from_snapshot(&unit.snapshot().unwrap(), &receipt(&g), &Evidence).unwrap();
    let projection = reopened.project(&Evidence).unwrap();
    let issued = projection.redeemable(policy(30).instance).unwrap();
    assert_eq!(issued.fact, issue.id().unwrap());
    assert_eq!(issued.issuer, x.actor(1));
    assert_eq!(issued.policy, policy(30));
    assert_eq!(
        projection.members[&actor(1).profile],
        (Generation::Initial, None, Some(Role::Owner)),
        "policy facts do not advance predecessor or generation"
    );
    let cancel = x.fact(
        1,
        Generation::Initial,
        &[issue.id().unwrap()],
        Action::Cancel {
            invitation: policy(30).instance,
        },
    );
    let projection = reopened
        .with_fact(&cancel, &Evidence)
        .unwrap()
        .project(&Evidence)
        .unwrap();
    assert_eq!(
        projection.redeemable(policy(30).instance).unwrap_err(),
        koru_collab_governance::Refusal::InvitationCancelled
    );
    assert_eq!(
        projection.members[&actor(1).profile],
        (Generation::Initial, None, Some(Role::Owner))
    );
    let mut invalid = policy(31);
    invalid.expires_at_ms = i64::MAX;
    assert!(
        SignedFact::signing_bytes(&FactBody {
            action: Action::Issue(invalid),
            ..issue.body.clone()
        })
        .is_err(),
        "an invitation deadline is finite"
    );
}

#[test]
fn issuer_eligibility_and_conflicts_project_through_the_store_domain() {
    let x = Fx::pinned();
    let mut unit = x.create(7);
    let grant = x.fact(
        1,
        Generation::Initial,
        &[],
        Action::Grant {
            target: actor(2).profile,
            expected: None,
            role: Role::Admin,
            pin: None,
        },
    );
    let gid = grant.id().unwrap();
    // An Admin issues an Editor invitation.
    let issue = x.fact(
        2,
        Generation::Granted(gid),
        &[gid],
        Action::Issue(policy(40)),
    );
    let demote = x.fact(
        1,
        Generation::Initial,
        &[issue.id().unwrap()],
        Action::SetRole {
            target: actor(2).profile,
            expected: Expected {
                generation: Generation::Granted(gid),
                predecessor: Some(gid),
            },
            role: Role::Editor,
        },
    );
    for f in [&grant, &issue, &demote] {
        unit = x.add(&unit, f).unwrap();
    }
    assert_eq!(
        unit.project(&Evidence)
            .unwrap()
            .redeemable(policy(40).instance)
            .unwrap_err(),
        koru_collab_governance::Refusal::NotPermitted
    );
    let promote = x.fact(
        1,
        Generation::Initial,
        &[demote.id().unwrap()],
        Action::SetRole {
            target: actor(2).profile,
            expected: Expected {
                generation: Generation::Granted(gid),
                predecessor: Some(demote.id().unwrap()),
            },
            role: Role::Admin,
        },
    );
    unit = x.add(&unit, &promote).unwrap();
    assert!(
        unit.project(&Evidence)
            .unwrap()
            .redeemable(policy(40).instance)
            .is_ok(),
        "same-generation re-promotion requalifies"
    );
    let mut changed = policy(40);
    changed.mode = crate::admission::Mode::Open;
    let conflict = x.fact(1, Generation::Initial, &[], Action::Issue(changed));
    // The Owner's concurrent definition of the same instance takes
    // precedence over the Admin's.
    unit = x.add(&unit, &conflict).unwrap();
    let projection = unit.project(&Evidence).unwrap();
    assert_eq!(
        projection.redeemable(policy(40).instance).unwrap().fact,
        conflict.id().unwrap()
    );
    assert_eq!(projection.invitations[&policy(40).instance].issued.len(), 1);
    // Two concurrent definitions by the Owner's own devices conflict.
    let mut other = policy(40);
    other.expires_at_ms += 1;
    let second = x.fact(1, Generation::Initial, &[], Action::Issue(other));
    let projection = unit
        .with_fact(&second, &Evidence)
        .unwrap()
        .project(&Evidence)
        .unwrap();
    assert_eq!(
        projection.redeemable(policy(40).instance).unwrap_err(),
        koru_collab_governance::Refusal::InvitationConflict
    );
    assert_eq!(
        projection.invitations[&policy(40).instance].issued.len(),
        2,
        "both signed definitions are retained"
    );
}

#[test]
fn formats_one_and_two_stay_readable_but_cannot_carry_invitation_policy() {
    for g in [genesis(), sealed(genesis(), false)] {
        let unit = Governance::create(&g, 7, &Evidence).unwrap();
        let rename = fact(
            &g,
            actor(1),
            Generation::Initial,
            &[],
            Action::SetAppearance(appearance("Still readable")),
        );
        let unit = unit.with_fact(&rename, &Evidence).unwrap();
        let issue = fact(
            &g,
            actor(1),
            Generation::Initial,
            &[],
            Action::Issue(policy(50)),
        );
        let cancel = fact(
            &g,
            actor(1),
            Generation::Initial,
            &[],
            Action::Cancel {
                invitation: policy(50).instance,
            },
        );
        // Admin and ownership transfer are format 3 only as well.
        let format_three: Vec<_> = format_three_actions()
            .into_iter()
            .map(|action| fact(&g, actor(1), Generation::Initial, &[], action))
            .collect();
        for f in [&issue, &cancel].into_iter().chain(&format_three) {
            assert!(unit.with_fact(f, &Evidence).is_err());
            // Raw history carrying the fact refuses the whole unit.
            let doc = raw(&unit);
            doc.get_map("facts")
                .insert(&f.id().unwrap().key(), serde_json::to_string(f).unwrap())
                .unwrap();
            doc.commit();
            assert!(
                Governance::from_snapshot(
                    &doc.export(ExportMode::Snapshot).unwrap(),
                    &receipt(&g),
                    &Evidence
                )
                .is_err()
            );
        }
        let reopened =
            Governance::from_snapshot(&unit.snapshot().unwrap(), &receipt(&g), &Evidence).unwrap();
        let projection = reopened.project(&Evidence).unwrap();
        assert_eq!(projection.appearance.name, "Still readable");
        assert!(projection.invitations.is_empty());
        assert_ne!(
            g.body.governance_format(),
            INVITATION_GOVERNANCE_FORMAT,
            "never rewritten to the invitation format"
        );
    }
}

#[test]
fn header_rewrite_or_replacement_genesis_cannot_upgrade_or_downgrade_a_unit() {
    let v2 = Fx::sealed_legacy();
    let v3 = Fx::pinned();
    for (fixture, other) in [(&v2, &v3.g), (&v3, &v2.g)] {
        let held = &fixture.g;
        let unit = fixture.create(7);
        for attack in 0..2 {
            let doc = raw(&unit);
            let meta = doc.get_map("meta");
            if attack == 0 {
                meta.insert("schema_version", other.body.governance_format())
                    .unwrap();
            } else {
                meta.insert("genesis", serde_json::to_string(other).unwrap())
                    .unwrap();
            }
            doc.commit();
            let bytes = doc.export(ExportMode::Snapshot).unwrap();
            assert!(Governance::from_snapshot(&bytes, &receipt(held), &Evidence).is_err());
            assert!(Governance::from_snapshot(&bytes, &receipt(other), &Evidence).is_err());
        }
    }
}

/// One of each action that only governance format 3 carries.
fn format_three_actions() -> Vec<Action> {
    vec![
        Action::Grant {
            target: actor(2).profile,
            expected: None,
            role: Role::Admin,
            pin: None,
        },
        Action::SetRole {
            target: actor(2).profile,
            expected: Expected {
                generation: Generation::Initial,
                predecessor: None,
            },
            role: Role::Admin,
        },
        // A Grant's pin and the member-profile fact are format 3 only too.
        Action::Grant {
            target: actor(2).profile,
            expected: None,
            role: Role::Editor,
            pin: Some(BindingEvidenceId([4; 32])),
        },
        Action::SetMemberProfile(MemberProfile {
            icon: None,
            name: "Ada".into(),
            color: None,
        }),
    ]
}

#[test]
fn admin_role_actions_have_fixed_tagged_encodings() {
    // Regression fingerprints of this codec. Admin is a new tagged name under
    // the unchanged fact domain, so no earlier fact's bytes move; the legacy
    // and v3 vectors above stay byte-for-byte as they were.
    let sevens = format!("[{}]", ["7"; 32].join(","));
    let expected = [
        r#"{"Grant":{"target":"00000000-0000-0000-0000-000000000002","expected":null,"role":"Admin"}}"#,
        r#"{"SetRole":{"target":"00000000-0000-0000-0000-000000000002","expected":{"generation":"Initial","predecessor":null},"role":"Admin"}}"#,
    ];
    for (action, literal) in format_three_actions().iter().zip(expected) {
        assert_eq!(serde_json::to_string(action).unwrap(), literal);
        assert_eq!(&serde_json::from_str::<Action>(literal).unwrap(), action);
        assert!(action.needs_format_three());
    }
    // A full signed body, pinned the same way as the Issue vector.
    let g = sealed(genesis(), true);
    let grant = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[FactId([7; 32])],
        format_three_actions()[0].clone(),
    );
    let literal = format!(
        "koru:workspace-governance:fact:v1\0{}",
        concat!(
            r#"{"workspace":"00000000-0000-0000-0000-00000000000a","governance":"00000000-0000-0000-0000-00000000000c","genesis":GENESIS,"actor":{"profile":"00000000-0000-0000-0000-000000000001","device":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1],"binding":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1]},"issuer_generation":"Initial","dependencies":[SEVENS],"action":{"Grant":{"target":"00000000-0000-0000-0000-000000000002","expected":null,"role":"Admin"}}}"#
        )
        .replace(
            "GENESIS",
            &serde_json::to_string(&g.id().unwrap()).unwrap()
        )
        .replace("SEVENS", &sevens)
    );
    assert_eq!(
        SignedFact::signing_bytes(&grant.body).unwrap(),
        literal.as_bytes()
    );
    assert_eq!(
        grant.id().unwrap().key(),
        blake3::hash(literal.as_bytes()).to_hex().to_string()
    );
    // Existing roles keep their names; Admin is a new name, not a renumbering.
    for (role, name) in [
        (Role::Viewer, "\"Viewer\""),
        (Role::Editor, "\"Editor\""),
        (Role::Owner, "\"Owner\""),
        (Role::Admin, "\"Admin\""),
    ] {
        assert_eq!(serde_json::to_string(&role).unwrap(), name);
    }
}

#[test]
fn owner_precedence_projects_through_the_store_domain() {
    // The Owner promotes Editor 3 to Admin; Admin 2, concurrently and naming
    // 3 as an Editor, removes it. The Owner's decision wins.
    let x = Fx::pinned();
    let mut unit = x.create(7);
    let mut grant = |n: u128, role| {
        let f = x.fact(
            1,
            Generation::Initial,
            &[],
            Action::Grant {
                target: actor(n).profile,
                expected: None,
                role,
                pin: None,
            },
        );
        unit = x.add(&unit, &f).unwrap();
        f.id().unwrap()
    };
    let admin = grant(2, Role::Admin);
    let editor = grant(3, Role::Editor);
    let named = Expected {
        generation: Generation::Granted(editor),
        predecessor: Some(editor),
    };
    let promote = x.fact(
        1,
        Generation::Initial,
        &[admin, editor],
        Action::SetRole {
            target: actor(3).profile,
            expected: named,
            role: Role::Admin,
        },
    );
    let remove = x.fact(
        2,
        Generation::Granted(admin),
        &[admin, editor],
        Action::Remove {
            target: actor(3).profile,
            expected: named,
        },
    );
    for f in [&promote, &remove] {
        unit = x.add(&unit, f).unwrap();
    }
    let projection = unit.project(&Evidence).unwrap();
    assert_eq!(projection.active_role(actor(3).profile), Some(Role::Admin));
    assert_ne!(projection.outcomes[&remove.id().unwrap()], Outcome::Applied);
    assert_eq!(projection.owner(), actor(1).profile);
}

#[test]
fn one_reducer_for_every_format_refuses_a_second_owner() {
    for x in Fx::every() {
        let second = x.fact(
            1,
            Generation::Initial,
            &[],
            Action::Grant {
                target: actor(2).profile,
                expected: None,
                role: Role::Owner,
                pin: None,
            },
        );
        let projection = x
            .add(&x.create(7), &second)
            .unwrap()
            .project(&Evidence)
            .unwrap();
        assert_eq!(
            projection.outcomes[&second.id().unwrap()],
            Outcome::RejectedAtBasis(koru_collab_governance::Refusal::NotPermitted)
        );
        assert_eq!(projection.owner(), actor(1).profile);
        assert_eq!(projection.active_role(actor(2).profile), None);
    }
}

mod attacks;
mod bounds;
mod members;
mod pinned;
mod rejoin;
mod terminal;
mod terminal_review;
