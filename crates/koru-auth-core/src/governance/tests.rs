// SPDX-License-Identifier: MPL-2.0

//! Frozen literals of the signed governance encoding. The first three tests
//! moved here unchanged from Store's `collaboration` tests with the encoder
//! they pin; their fixtures are Store's, restated without its unit. Their
//! literals were written against the Store-owned encoder and are never
//! regenerated from this one.

use super::*;
use crate::ProfileId;

// The legacy formats' fixture signature, as Store's model tests make it: a
// deterministic MAC-like stand-in, not production crypto. Ids and signed
// bytes never include a signature.
fn signature(message: &[u8]) -> Vec<u8> {
    blake3::hash(message).as_bytes().repeat(2)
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
fn sealed(mut g: SignedGenesis, invitations: bool) -> SignedGenesis {
    g.body.manifest_version = b"[]".to_vec();
    g.body.initial_attachments = Some(Commitment {
        mode: CutMode::CurrentStateWithTrashV1,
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
        mode: Mode::OneOff,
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
fn absent_member_emoji_preserves_existing_signed_json() {
    let old = br#"{"name":"Ana","color":"teal"}"#;
    let member: MemberProfile = serde_json::from_slice(old).unwrap();
    assert_eq!(member.icon, None);
    assert_eq!(serde_json::to_vec(&member).unwrap(), old);
    let with_icon = MemberProfile {
        icon: Some("🦊".into()),
        ..member
    };
    with_icon.validate().unwrap();
    assert_eq!(
        serde_json::from_slice::<MemberProfile>(&serde_json::to_vec(&with_icon).unwrap()).unwrap(),
        with_icon
    );
}

#[test]
fn legacy_genesis_and_fact_bytes_are_fixed_vectors() {
    // The same frozen fingerprints Store's unit test pins over a held unit.
    let g = genesis();
    let f = fact(
        &g,
        actor(1),
        Generation::Initial,
        &[],
        Action::SetAppearance(appearance("Signed")),
    );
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
    // Full ids round-trip through their storage key, never truncated.
    let id = f.id().unwrap();
    assert_eq!(FactId::parse_key(&id.key()), Some(id));
    assert_eq!(FactId::parse_key(&id.key().to_uppercase()), None);
    assert_eq!(FactId::parse_key(&id.key()[..63]), None);
}

#[test]
fn refusals_name_what_store_maps_to_its_codes() {
    let mut value = appearance("Shared");
    value.icon = Some("🌿".repeat(1024));
    value.color = Some("x".repeat(4096));
    assert_eq!(value.validate(), Ok(()));
    value.icon.as_mut().unwrap().push('x');
    assert_eq!(value.validate(), Err(GovernanceError::TooLarge));
    // A name is confirmed exactly, or refused with the name rule's words.
    assert_eq!(
        appearance(" Padded ").validate(),
        Err(GovernanceError::Invalid)
    );
    assert_eq!(
        appearance("  ").validate(),
        Err(GovernanceError::Name(NameError::Empty("workspace name")))
    );
    let member = |name: &str, icon: Option<&str>| MemberProfile {
        name: name.into(),
        color: None,
        icon: icon.map(str::to_string),
    };
    assert_eq!(
        member("", None).validate(),
        Err(GovernanceError::Name(NameError::Empty("member name")))
    );
    assert_eq!(
        member("Ada", Some("blob:picture")).validate(),
        Err(GovernanceError::Invalid)
    );
    assert_eq!(
        member("Ada", Some(&"x".repeat(4097))).validate(),
        Err(GovernanceError::TooLarge)
    );
    assert_eq!(
        GovernanceError::Name(NameError::TooLong("member name")).to_string(),
        "member name is longer than 200 characters"
    );
    assert_eq!(
        GovernanceError::MissingDependency.to_string(),
        "a fact depends on one this governance unit lacks"
    );
    assert_eq!(
        GovernanceError::Pin(PinError::NotThePin).to_string(),
        PinError::NotThePin.to_string()
    );
    // An open-ended or unfenced invitation is outside its contract.
    for change in [0, 1, 2] {
        let mut open = policy(1);
        match change {
            0 => open.expires_at_ms = i64::MAX,
            1 => open.expires_at_ms = 0,
            _ => open.redeemer.generation = 0,
        }
        assert_eq!(open.digest(), Err(GovernanceError::Invalid));
    }
}

#[test]
fn a_sealed_genesis_signs_only_the_canonical_semantic_manifest_version() {
    assert_eq!(
        decode_semantic_version(b"[[2,1],[11,3]]").unwrap(),
        vec![(2, 1), (11, 3)]
    );
    assert_eq!(
        encode_semantic_version(&[(2, 1), (11, 3)]).unwrap(),
        b"[[2,1],[11,3]]"
    );
    for malformed in [
        &b"[[11,3],[2,1]]"[..],
        b"[[2,1],[2,3]]",
        b"[[2,0]]",
        b"[[2,-1]]",
        b"[ ]",
        b"[[2,1] ]",
        b"{}",
        b"",
    ] {
        assert_eq!(
            decode_semantic_version(malformed),
            Err(GovernanceError::Invalid)
        );
    }
    let mut g = sealed(genesis(), false);
    assert!(SignedGenesis::signing_bytes(&g.body).is_ok());
    g.body.manifest_version = b"[[11,3],[2,1]]".to_vec();
    assert_eq!(
        SignedGenesis::signing_bytes(&g.body),
        Err(GovernanceError::Invalid)
    );
    // The legacy v1 body signs its manifest version as given: Store decodes
    // it as a Loro version vector when it compares, never when it signs.
    let mut legacy = genesis();
    legacy.body.manifest_version = b"not a version".to_vec();
    assert!(SignedGenesis::signing_bytes(&legacy.body).is_ok());
}
