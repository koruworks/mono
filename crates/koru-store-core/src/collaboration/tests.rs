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
    let g = sealed(genesis(), true);
    let grant = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[],
        Action::Grant {
            target: actor(2).profile,
            expected: None,
            role: Role::Admin,
        },
    );
    let gid = grant.id().unwrap();
    // The Admin's grant the Owner's removing device had not seen.
    let concurrent = fact(
        &g,
        actor(2),
        Generation::Granted(gid),
        &[gid],
        Action::Grant {
            target: actor(3).profile,
            expected: None,
            role: Role::Editor,
        },
    );
    let remove = fact(
        &g,
        actor(1),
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
    let regrant = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[rid],
        Action::Grant {
            target: actor(2).profile,
            expected: Some(Expected {
                generation: Generation::Granted(gid),
                predecessor: Some(rid),
            }),
            role: Role::Admin,
        },
    );
    let mut unit = Governance::create(&g, 7, &Evidence).unwrap();
    for f in [&grant, &concurrent] {
        unit = unit.with_fact(f, &Evidence).unwrap();
    }
    assert_eq!(
        unit.project(&Evidence)
            .unwrap()
            .active_role(actor(3).profile),
        Some(Role::Editor)
    );
    for f in [&remove, &regrant] {
        unit = unit.with_fact(f, &Evidence).unwrap();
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
    let mut reverse = Governance::create(&g, 8, &Evidence).unwrap();
    for f in [&regrant, &remove, &concurrent, &grant] {
        reverse = reverse.with_fact(f, &Evidence).unwrap();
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
    let g = sealed(genesis(), true);
    let unit = Governance::create(&g, 7, &Evidence).unwrap();
    let issue = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[],
        Action::Issue(policy(30)),
    );
    let unit = unit.with_fact(&issue, &Evidence).unwrap();
    let reopened =
        Governance::from_snapshot(&unit.snapshot().unwrap(), &receipt(&g), &Evidence).unwrap();
    let projection = reopened.project(&Evidence).unwrap();
    let issued = projection.redeemable(policy(30).instance).unwrap();
    assert_eq!(issued.fact, issue.id().unwrap());
    assert_eq!(issued.issuer, actor(1));
    assert_eq!(issued.policy, policy(30));
    assert_eq!(
        projection.members[&actor(1).profile],
        (Generation::Initial, None, Some(Role::Owner)),
        "policy facts do not advance predecessor or generation"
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
    let g = sealed(genesis(), true);
    let mut unit = Governance::create(&g, 7, &Evidence).unwrap();
    let grant = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[],
        Action::Grant {
            target: actor(2).profile,
            expected: None,
            role: Role::Admin,
        },
    );
    let gid = grant.id().unwrap();
    // An Admin issues an Editor invitation.
    let issue = fact(
        &g,
        actor(2),
        Generation::Granted(gid),
        &[gid],
        Action::Issue(policy(40)),
    );
    let demote = fact(
        &g,
        actor(1),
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
        unit = unit.with_fact(f, &Evidence).unwrap();
    }
    assert_eq!(
        unit.project(&Evidence)
            .unwrap()
            .redeemable(policy(40).instance)
            .unwrap_err(),
        koru_collab_governance::Refusal::NotPermitted
    );
    let promote = fact(
        &g,
        actor(1),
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
    unit = unit.with_fact(&promote, &Evidence).unwrap();
    assert!(
        unit.project(&Evidence)
            .unwrap()
            .redeemable(policy(40).instance)
            .is_ok(),
        "same-generation re-promotion requalifies"
    );
    let mut changed = policy(40);
    changed.mode = crate::admission::Mode::Open;
    let conflict = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[],
        Action::Issue(changed),
    );
    let projection = unit
        .with_fact(&conflict, &Evidence)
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
    let v2 = sealed(genesis(), false);
    let v3 = sealed(genesis(), true);
    for (held, other) in [(&v2, &v3), (&v3, &v2)] {
        let unit = Governance::create(held, 7, &Evidence).unwrap();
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
        },
        Action::SetRole {
            target: actor(2).profile,
            expected: Expected {
                generation: Generation::Initial,
                predecessor: None,
            },
            role: Role::Admin,
        },
        Action::OfferOwnership {
            target: actor(2).profile,
            generation: Generation::Initial,
        },
        Action::AcceptOwnership {
            offer: FactId([7; 32]),
        },
        Action::WithdrawOwnership {
            offer: FactId([7; 32]),
        },
        Action::YieldOwnership,
        Action::ConfirmOwnership {
            acceptance: FactId([7; 32]),
        },
    ]
}

#[test]
fn admin_and_transfer_actions_have_fixed_tagged_encodings() {
    // Regression fingerprints of this codec. The actions are tagged enum
    // variants under the unchanged fact domain, so no earlier fact's bytes
    // move; the legacy and v3 vectors above stay byte-for-byte as they were.
    let sevens = format!("[{}]", ["7"; 32].join(","));
    let expected = [
        r#"{"Grant":{"target":"00000000-0000-0000-0000-000000000002","expected":null,"role":"Admin"}}"#.to_string(),
        r#"{"SetRole":{"target":"00000000-0000-0000-0000-000000000002","expected":{"generation":"Initial","predecessor":null},"role":"Admin"}}"#.to_string(),
        r#"{"OfferOwnership":{"target":"00000000-0000-0000-0000-000000000002","generation":"Initial"}}"#.to_string(),
        format!(r#"{{"AcceptOwnership":{{"offer":{sevens}}}}}"#),
        format!(r#"{{"WithdrawOwnership":{{"offer":{sevens}}}}}"#),
        r#""YieldOwnership""#.to_string(),
        format!(r#"{{"ConfirmOwnership":{{"acceptance":{sevens}}}}}"#),
    ];
    for (action, literal) in format_three_actions().iter().zip(&expected) {
        assert_eq!(&serde_json::to_string(action).unwrap(), literal);
        assert_eq!(&serde_json::from_str::<Action>(literal).unwrap(), action);
        assert!(action.needs_format_three());
    }
    // A full signed body, pinned the same way as the Issue vector.
    let g = sealed(genesis(), true);
    let accept = fact(
        &g,
        actor(2),
        Generation::Initial,
        &[FactId([7; 32])],
        Action::AcceptOwnership {
            offer: FactId([7; 32]),
        },
    );
    let literal = format!(
        "koru:workspace-governance:fact:v1\0{}",
        concat!(
            r#"{"workspace":"00000000-0000-0000-0000-00000000000a","governance":"00000000-0000-0000-0000-00000000000c","genesis":GENESIS,"actor":{"profile":"00000000-0000-0000-0000-000000000002","device":[2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2],"binding":[2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2]},"issuer_generation":"Initial","dependencies":[SEVENS],"action":{"AcceptOwnership":{"offer":SEVENS}}}"#
        )
        .replace(
            "GENESIS",
            &serde_json::to_string(&g.id().unwrap()).unwrap()
        )
        .replace("SEVENS", &sevens)
    );
    assert_eq!(
        SignedFact::signing_bytes(&accept.body).unwrap(),
        literal.as_bytes()
    );
    assert_eq!(
        accept.id().unwrap().key(),
        blake3::hash(literal.as_bytes()).to_hex().to_string()
    );
    let confirm = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[FactId([7; 32])],
        Action::ConfirmOwnership {
            acceptance: FactId([7; 32]),
        },
    );
    let literal = format!(
        "koru:workspace-governance:fact:v1\0{}",
        concat!(
            r#"{"workspace":"00000000-0000-0000-0000-00000000000a","governance":"00000000-0000-0000-0000-00000000000c","genesis":GENESIS,"actor":{"profile":"00000000-0000-0000-0000-000000000001","device":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1],"binding":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1]},"issuer_generation":"Initial","dependencies":[SEVENS],"action":{"ConfirmOwnership":{"acceptance":SEVENS}}}"#
        )
        .replace(
            "GENESIS",
            &serde_json::to_string(&g.id().unwrap()).unwrap()
        )
        .replace("SEVENS", &sevens)
    );
    assert_eq!(
        SignedFact::signing_bytes(&confirm.body).unwrap(),
        literal.as_bytes()
    );
    assert_eq!(
        confirm.id().unwrap().key(),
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

fn grant(g: &SignedGenesis, target: Actor) -> SignedFact {
    fact(
        g,
        actor(1),
        Generation::Initial,
        &[],
        Action::Grant {
            target: target.profile,
            expected: None,
            role: Role::Editor,
        },
    )
}

/// Grant, Offer and Accept for `n`; the Owner's Confirm is left to the test.
fn offered_and_accepted(g: &SignedGenesis, n: u128) -> (Vec<SignedFact>, FactId, FactId) {
    let grant = grant(g, actor(n));
    let gid = grant.id().unwrap();
    let offer = fact(
        g,
        actor(1),
        Generation::Initial,
        &[gid],
        Action::OfferOwnership {
            target: actor(n).profile,
            generation: Generation::Granted(gid),
        },
    );
    let accept = fact(
        g,
        actor(n),
        Generation::Granted(gid),
        &[offer.id().unwrap()],
        Action::AcceptOwnership {
            offer: offer.id().unwrap(),
        },
    );
    let accepted = accept.id().unwrap();
    (vec![grant, offer, accept], gid, accepted)
}

fn confirmation(g: &SignedGenesis, acceptance: FactId) -> SignedFact {
    fact(
        g,
        actor(1),
        Generation::Initial,
        &[acceptance],
        Action::ConfirmOwnership { acceptance },
    )
}

#[test]
fn format_three_transfers_ownership_by_offer_accept_and_confirm_through_the_store_domain() {
    let g = sealed(genesis(), true);
    let (steps, gid, accepted) = offered_and_accepted(&g, 2);
    let mut unit = Governance::create(&g, 7, &Evidence).unwrap();
    for f in &steps {
        unit = unit.with_fact(f, &Evidence).unwrap();
    }
    let projection = unit.project(&Evidence).unwrap();
    assert_eq!(
        projection.owner(),
        Some(actor(1).profile),
        "an acceptance alone moves nothing"
    );
    unit = unit
        .with_fact(&confirmation(&g, accepted), &Evidence)
        .unwrap();
    let reopened =
        Governance::from_snapshot(&unit.snapshot().unwrap(), &receipt(&g), &Evidence).unwrap();
    let projection = reopened.project(&Evidence).unwrap();
    assert_eq!(projection.owner(), Some(actor(2).profile));
    assert_eq!(projection.active_role(actor(1).profile), Some(Role::Admin));
    assert_eq!(projection.dispute, None);
    // The former Owner's backdated rename is outside the transfer line.
    let rename = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[gid],
        Action::SetAppearance(appearance("Backdated")),
    );
    let projection = reopened
        .with_fact(&rename, &Evidence)
        .unwrap()
        .project(&Evidence)
        .unwrap();
    assert_eq!(projection.appearance.name, "Original");
    assert_eq!(
        projection.outcomes[&rename.id().unwrap()],
        Outcome::RejectedAtProjection(koru_collab_governance::Refusal::OutsideRemovalLine)
    );
}

#[test]
fn two_concurrent_confirms_are_a_dispute_in_the_store_projection_until_a_yield() {
    let g = sealed(genesis(), true);
    let mut unit = Governance::create(&g, 7, &Evidence).unwrap();
    // An Admin both rival Confirms saw being granted.
    let admin = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[],
        Action::Grant {
            target: actor(4).profile,
            expected: None,
            role: Role::Admin,
        },
    );
    unit = unit.with_fact(&admin, &Evidence).unwrap();
    let mut confirms = Vec::new();
    let mut generations = Vec::new();
    for n in [2, 3] {
        let (steps, gid, accepted) = offered_and_accepted(&g, n);
        for f in &steps {
            unit = unit.with_fact(f, &Evidence).unwrap();
        }
        let confirm = fact(
            &g,
            actor(1),
            Generation::Initial,
            &[accepted, admin.id().unwrap()],
            Action::ConfirmOwnership {
                acceptance: accepted,
            },
        );
        unit = unit.with_fact(&confirm, &Evidence).unwrap();
        confirms.push(confirm.id().unwrap());
        generations.push(gid);
    }
    // That Admin's Editor invitation keeps working during the dispute;
    // nothing Owner-level does.
    let mut editor_invitation = policy(60);
    editor_invitation.role = Role::Editor;
    let issue = fact(
        &g,
        actor(4),
        Generation::Granted(admin.id().unwrap()),
        &[admin.id().unwrap()],
        Action::Issue(editor_invitation.clone()),
    );
    unit = unit.with_fact(&issue, &Evidence).unwrap();
    let projection = unit.project(&Evidence).unwrap();
    assert_eq!(
        projection.dispute,
        Some([actor(2).profile, actor(3).profile].into())
    );
    assert_eq!(projection.owner(), None, "no acting Owner");
    assert_eq!(projection.active_role(actor(1).profile), Some(Role::Admin));
    assert!(projection.redeemable(editor_invitation.instance).is_ok());
    let yielded = fact(
        &g,
        actor(2),
        Generation::Granted(generations[0]),
        &confirms,
        Action::YieldOwnership,
    );
    let projection = unit
        .with_fact(&yielded, &Evidence)
        .unwrap()
        .project(&Evidence)
        .unwrap();
    assert_eq!(projection.dispute, None);
    assert_eq!(projection.owner(), Some(actor(3).profile));
    assert_eq!(
        projection.active_role(actor(2).profile),
        Some(Role::Editor),
        "yielding never raises a role"
    );
    assert_eq!(projection.active_role(actor(1).profile), Some(Role::Admin));
}

#[test]
fn one_reducer_for_every_format_refuses_a_second_owner() {
    for g in [genesis(), sealed(genesis(), false), sealed(genesis(), true)] {
        let second = fact(
            &g,
            actor(1),
            Generation::Initial,
            &[],
            Action::Grant {
                target: actor(2).profile,
                expected: None,
                role: Role::Owner,
            },
        );
        let projection = Governance::create(&g, 7, &Evidence)
            .unwrap()
            .with_fact(&second, &Evidence)
            .unwrap()
            .project(&Evidence)
            .unwrap();
        assert_eq!(
            projection.outcomes[&second.id().unwrap()],
            Outcome::RejectedAtBasis(koru_collab_governance::Refusal::NotPermitted)
        );
        assert_eq!(projection.owner(), Some(actor(1).profile));
        assert_eq!(projection.active_role(actor(2).profile), None);
    }
}
