// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::collaboration::*;

fn prepared(draft: &InvitationDraft) -> PreparedInvitation {
    let PrepareInvitation::Issue {
        expected_profile,
        instance,
        mode,
        role,
        history,
        trash,
        expires_at_ms,
        secret_digest,
    } = draft.prepare_request()
    else {
        panic!("Issue");
    };
    let policy = InvitationPolicy {
        instance: *instance,
        mode: match mode {
            InvitationMode::OneOff => koru_store_core::admission::Mode::OneOff,
            InvitationMode::Open => koru_store_core::admission::Mode::Open,
        },
        role: match role {
            MemberRole::Admin => Role::Admin,
            MemberRole::Editor => Role::Editor,
            MemberRole::Viewer => Role::Viewer,
            _ => panic!("offered role"),
        },
        disclosure: Disclosure {
            history: *history,
            trash: *trash,
        },
        expires_at_ms: *expires_at_ms,
        secret_digest: *secret_digest,
        redeemer: Designation {
            generation: 1,
            transfer: koru_store_core::ids::AdmissionTransferId::new(),
        },
    };
    PreparedInvitation {
        attempt: CommitInvitation {
            expected_profile: *expected_profile,
            body: FactBody {
                workspace: draft.workspace(),
                governance: koru_store_core::DocumentId::new(),
                genesis: FactId([1; 32]),
                actor: Actor {
                    profile: *expected_profile,
                    device: [2; 16],
                    binding: BindingEvidenceId([3; 32]),
                },
                issuer_generation: Generation::Initial,
                dependencies: Default::default(),
                action: Action::Issue(policy),
            },
        },
        redeemer_available: true,
        redeemer: Some(InvitationRedeemer {
            // RFC 8032 test vector 1 public key: a valid Ed25519 endpoint,
            // unlike an arbitrary repeated-byte identifier.
            endpoint: [
                0xd7, 0x5a, 0x98, 0x01, 0x82, 0xb1, 0x0a, 0xb7, 0xd5, 0x4b, 0xfe, 0xd3, 0xc9, 0x64,
                0x07, 0x3a, 0x0e, 0xe1, 0x72, 0xf3, 0xda, 0xa6, 0x23, 0x25, 0xaf, 0x02, 0x1a, 0x68,
                0xf7, 0x07, 0x51, 0x1a,
            ],
            relay_url: None,
            direct_addresses: vec!["192.0.2.4:4433".parse().unwrap()],
        }),
    }
}

#[test]
fn invitation_draft_releases_code_only_for_exact_committed_intent_and_retains_it() {
    let mut draft = InvitationDraft::new(
        WorkspaceId::new(),
        ProfileId::new(),
        InvitationMode::OneOff,
        MemberRole::Editor,
        koru_store_core::Timestamp::now().millis() + 86400000,
    )
    .unwrap();
    let prepared = prepared(&draft);
    let body = prepared.attempt.body.clone();
    let Action::Issue(policy) = &body.action else {
        panic!("Issue");
    };
    let mut committed = WorkspaceInvitation {
        instance: policy.instance,
        cancelled: false,
        consumed: false,
        conflicted: false,
        definitions: vec![body.clone()],
    };
    assert!(draft.code(&committed).is_err());
    draft.retain_preparation(prepared.clone()).unwrap();
    let code = draft.code(&committed).unwrap();
    let parsed = InvitationCode::parse(&code).unwrap();
    assert_eq!(parsed.workspace(), draft.workspace());
    assert_eq!(parsed.instance(), policy.instance);
    assert!(parsed.secret().matches_digest(
        draft.workspace(),
        policy.instance,
        &policy.secret_digest
    ));
    assert_eq!(draft.code(&committed).unwrap().as_str(), code.as_str());
    let mut changed = prepared.clone();
    if let Action::Issue(policy) = &mut changed.attempt.body.action {
        policy.role = Role::Viewer;
    }
    assert!(draft.retain_preparation(changed).is_err());
    committed.consumed = true;
    assert!(draft.code(&committed).is_err());
    committed.consumed = false;
    committed.cancelled = true;
    assert!(draft.code(&committed).is_err());
    assert_eq!(format!("{draft:?}"), "InvitationDraft(<redacted>)");
    assert!(!format!("{:?}", prepared.redeemer).contains("192.0.2"));
}

#[test]
fn invitation_draft_refuses_substituted_context_and_unavailable_routes() {
    let mut draft = InvitationDraft::new(
        WorkspaceId::new(),
        ProfileId::new(),
        InvitationMode::Open,
        MemberRole::Viewer,
        koru_store_core::Timestamp::now().millis() + 86400000,
    )
    .unwrap();
    let good = prepared(&draft);
    for field in 0..5 {
        let mut changed = good.clone();
        match field {
            0 => changed.attempt.expected_profile = ProfileId::new(),
            1 => changed.attempt.body.workspace = WorkspaceId::new(),
            2 => changed.attempt.body.actor.profile = ProfileId::new(),
            3 => {
                if let Action::Issue(policy) = &mut changed.attempt.body.action {
                    policy.secret_digest[0] ^= 1;
                }
            }
            _ => {
                if let Action::Issue(policy) = &mut changed.attempt.body.action {
                    policy.disclosure.history = false;
                }
            }
        }
        assert!(draft.retain_preparation(changed).is_err());
    }
    let mut unavailable = good;
    unavailable.redeemer_available = false;
    unavailable.redeemer = None;
    let instance = match &unavailable.attempt.body.action {
        Action::Issue(policy) => policy.instance,
        _ => unreachable!(),
    };
    let committed = WorkspaceInvitation {
        instance,
        cancelled: false,
        consumed: false,
        conflicted: false,
        definitions: vec![unavailable.attempt.body.clone()],
    };
    draft.retain_preparation(unavailable).unwrap();
    assert!(draft.code(&committed).is_err());
}
