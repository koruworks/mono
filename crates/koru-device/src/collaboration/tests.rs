// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::collaboration::*;
use koru_store_core::{DocumentId, ProfileId};
use std::cell::Cell;

struct Bindings {
    workspace: WorkspaceId,
    actor: Actor,
    key: DevicePublicKey,
    active: Cell<bool>,
}

#[test]
fn fixed_genesis_ed25519_known_answer() {
    let key = DeviceSigningKey::from_secret_bytes([7; 32]);
    let workspace = WorkspaceId::parse("00000000-0000-0000-0000-00000000000a").unwrap();
    let actor = Actor {
        profile: ProfileId::parse("00000000-0000-0000-0000-000000000001").unwrap(),
        device: [1; 16],
        binding: BindingEvidenceId([1; 32]),
    };
    let bindings = Bindings {
        workspace,
        actor: actor.clone(),
        key: key.public_key(),
        active: Cell::new(true),
    };
    let authority = Verifier {
        bindings: &bindings,
    };
    let body = GenesisBody {
        initial_attachments: None,
        invitations: None,
        basis: ActivationBasis {
            workspace,
            authority_id: [9; 32],
            actor,
        },
        request_id: [8; 16],
        manifest: DocumentId::parse("00000000-0000-0000-0000-00000000000b").unwrap(),
        governance: DocumentId::parse("00000000-0000-0000-0000-00000000000c").unwrap(),
        manifest_version: vec![],
        appearance: Appearance {
            name: "Original".into(),
            icon: None,
            color: None,
        },
    };
    let signed = sign_genesis(body, &key, &authority).unwrap();
    assert_eq!(
        signed.id().unwrap().key(),
        "fcf8f2d7a2a1cda29220fa4255549585b3cfbadf26692ff89765cedb29955867"
    );
    let encoded: String = signed
        .signature
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        encoded,
        "4f1a6cc8cc5c078b3679642db05022dc5cb566611c30e79da2bb37be230838857265a718cab69611f9766c684da3bf31e183a0faa78c8a8a32215b2da404bc0b"
    );
}
impl TrustedBindings for Bindings {
    fn historical_key(&self, workspace: WorkspaceId, actor: &Actor) -> Result<DevicePublicKey> {
        if workspace == self.workspace && actor == &self.actor {
            Ok(self.key)
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()> {
        self.historical_key(workspace, actor)?;
        if self.active.get() {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
        self.check_current(basis.workspace, &basis.actor)
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.check_current(workspace, actor)?;
        effect()
    }
}

#[test]
fn sealed_genesis_v2_has_independent_ed25519_known_answer() {
    // Literal bytes and signature independently produced with Python
    // cryptography Ed25519, seed [7;32], rather than this Rust codec/sign pair.
    let literal = r#"{"basis":{"workspace":"00000000-0000-0000-0000-00000000000a","authority_id":[9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9],"actor":{"profile":"00000000-0000-0000-0000-000000000001","device":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1],"binding":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1]}},"request_id":[8,8,8,8,8,8,8,8,8,8,8,8,8,8,8,8],"manifest":"00000000-0000-0000-0000-00000000000b","governance":"00000000-0000-0000-0000-00000000000c","manifest_version":[91,91,50,44,49,93,44,91,49,49,44,51,93,93],"appearance":{"name":"Original","icon":null,"color":null},"initial_attachments":{"mode":"current_state_with_trash_v1","digest":[17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17],"resources":2,"hashes":1}}"#;
    let body: GenesisBody = serde_json::from_str(literal).unwrap();
    let expected = [
        b"koru:workspace-governance:genesis:v2\0".as_slice(),
        literal.as_bytes(),
    ]
    .concat();
    assert_eq!(SignedGenesis::signing_bytes(&body).unwrap(), expected);
    let key = DeviceSigningKey::from_secret_bytes([7; 32]);
    let bindings = Bindings {
        workspace: body.basis.workspace,
        actor: body.basis.actor.clone(),
        key: key.public_key(),
        active: Cell::new(true),
    };
    let verifier = Verifier {
        bindings: &bindings,
    };
    let signed = sign_genesis(body, &key, &verifier).unwrap();
    let encoded: String = signed
        .signature
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        encoded,
        "2818eddbac8248b6bd892960472db24195c972850f2013a23c43997a9fa5e8378eb7d3cf381f5ec5886550666add68a2dc5804ba43729569698b0c33f7283a06"
    );
    let unit = Governance::create(&signed, 7, &verifier).unwrap();
    unit.verify(&verifier).unwrap();
    for mutation in 0..3 {
        let mut altered = signed.clone();
        match mutation {
            0 => altered.body.initial_attachments = None,
            1 => altered.body.initial_attachments.as_mut().unwrap().digest.0[0] ^= 1,
            _ => altered.body.initial_attachments.as_mut().unwrap().resources += 1,
        }
        assert!(
            Governance::create(&altered, 7, &verifier).is_err(),
            "old signature cannot authorize altered or absent seal"
        );
    }
}

#[test]
fn invitation_genesis_v3_has_independent_ed25519_known_answer() {
    // Literal bytes and signature independently produced with Python
    // cryptography Ed25519, seed [7;32], over the v3 domain and this literal.
    let literal = r#"{"basis":{"workspace":"00000000-0000-0000-0000-00000000000a","authority_id":[9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9],"actor":{"profile":"00000000-0000-0000-0000-000000000001","device":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1],"binding":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1]}},"request_id":[8,8,8,8,8,8,8,8,8,8,8,8,8,8,8,8],"manifest":"00000000-0000-0000-0000-00000000000b","governance":"00000000-0000-0000-0000-00000000000c","manifest_version":[91,91,50,44,49,93,44,91,49,49,44,51,93,93],"appearance":{"name":"Original","icon":null,"color":null},"initial_attachments":{"mode":"current_state_with_trash_v1","digest":[17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17,17],"resources":2,"hashes":1},"invitations":{"version":1}}"#;
    let body: GenesisBody = serde_json::from_str(literal).unwrap();
    assert_eq!(body.governance_format(), 3);
    let expected = [
        b"koru:workspace-governance:genesis:v3\0".as_slice(),
        literal.as_bytes(),
    ]
    .concat();
    assert_eq!(SignedGenesis::signing_bytes(&body).unwrap(), expected);
    let key = DeviceSigningKey::from_secret_bytes([7; 32]);
    let bindings = Bindings {
        workspace: body.basis.workspace,
        actor: body.basis.actor.clone(),
        key: key.public_key(),
        active: Cell::new(true),
    };
    let verifier = Verifier {
        bindings: &bindings,
    };
    let signed = sign_genesis(body, &key, &verifier).unwrap();
    let encoded: String = signed
        .signature
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        encoded,
        "41a6945df1a6e44f27dca684e1d6496377431e2647961df581616fb16d58b76016c66115a391527fa11f1cb9ad6981db58b287a6768f368f759868e2b3698606"
    );
    let unit = Governance::create(&signed, 7, &verifier).unwrap();
    unit.verify(&verifier).unwrap();
    // The v3 signature cannot stand in for the same body without its marker.
    let mut downgraded = signed.clone();
    downgraded.body.invitations = None;
    assert!(Governance::create(&downgraded, 7, &verifier).is_err());
}

/// `Send + Sync` bindings, so they can sit behind the owning adapter.
struct SharedBindings {
    workspace: WorkspaceId,
    actor: Actor,
    key: DevicePublicKey,
    active: std::sync::atomic::AtomicBool,
}
impl TrustedBindings for SharedBindings {
    fn historical_key(&self, workspace: WorkspaceId, actor: &Actor) -> Result<DevicePublicKey> {
        if workspace == self.workspace && actor == &self.actor {
            Ok(self.key)
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()> {
        self.historical_key(workspace, actor)?;
        if self.active.load(std::sync::atomic::Ordering::SeqCst) {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
        self.check_current(basis.workspace, &basis.actor)
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.check_current(workspace, actor)?;
        effect()
    }
}

/// The owning adapter is the borrowing one's logic, not a copy of it: the
/// same independent known-answer signature verifies through both, the same
/// tampered byte refuses through both, and an owned value is storable as the
/// `Arc<dyn Authority + Send + Sync>` a host installs.
#[test]
fn owned_adapter_verifies_exactly_as_the_borrowing_one() {
    let key = DeviceSigningKey::from_secret_bytes([7; 32]);
    let workspace = WorkspaceId::parse("00000000-0000-0000-0000-00000000000a").unwrap();
    let actor = Actor {
        profile: ProfileId::parse("00000000-0000-0000-0000-000000000001").unwrap(),
        device: [1; 16],
        binding: BindingEvidenceId([1; 32]),
    };
    let bindings = std::sync::Arc::new(SharedBindings {
        workspace,
        actor: actor.clone(),
        key: key.public_key(),
        active: std::sync::atomic::AtomicBool::new(true),
    });
    let owned: std::sync::Arc<dyn Authority + Send + Sync> =
        std::sync::Arc::new(Verified(bindings.clone()));
    let borrowed = Verifier {
        bindings: bindings.as_ref(),
    };
    let body = GenesisBody {
        initial_attachments: None,
        invitations: None,
        basis: ActivationBasis {
            workspace,
            authority_id: [9; 32],
            actor: actor.clone(),
        },
        request_id: [8; 16],
        manifest: DocumentId::parse("00000000-0000-0000-0000-00000000000b").unwrap(),
        governance: DocumentId::parse("00000000-0000-0000-0000-00000000000c").unwrap(),
        manifest_version: vec![],
        appearance: Appearance {
            name: "Original".into(),
            icon: None,
            color: None,
        },
    };
    let signed = sign_genesis(body, &key, owned.as_ref()).unwrap();
    // The fixed-genesis known answer above, reached through the owned path.
    assert_eq!(
        signed.id().unwrap().key(),
        "fcf8f2d7a2a1cda29220fa4255549585b3cfbadf26692ff89765cedb29955867"
    );
    let message = SignedGenesis::signing_bytes(&signed.body).unwrap();
    for authority in [owned.as_ref(), &borrowed as &dyn Authority] {
        authority
            .verify_history(workspace, &actor, &message, &signed.signature)
            .unwrap();
        let mut tampered = signed.signature.clone();
        tampered[0] ^= 1;
        assert!(
            authority
                .verify_history(workspace, &actor, &message, &tampered)
                .is_err()
        );
        assert!(
            authority
                .verify_history(workspace, &actor, &message, &signed.signature[..63])
                .is_err()
        );
    }
    bindings
        .active
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(owned.check_current(workspace, &actor).is_err());
    assert!(
        owned
            .with_current(workspace, &actor, &mut || Ok(()))
            .is_err()
    );
    // History is separate from current authority.
    owned
        .verify_history(workspace, &actor, &message, &signed.signature)
        .unwrap();
}

#[test]
fn historical_evidence_survives_revocation_but_current_signing_does_not() {
    let key = DeviceSigningKey::from_secret_bytes([7; 32]);
    let workspace = WorkspaceId::new();
    let actor = Actor {
        profile: ProfileId::new(),
        device: [1; 16],
        binding: BindingEvidenceId([2; 32]),
    };
    let bindings = Bindings {
        workspace,
        actor: actor.clone(),
        key: key.public_key(),
        active: Cell::new(true),
    };
    let verifier = Verifier {
        bindings: &bindings,
    };
    let body = GenesisBody {
        initial_attachments: None,
        invitations: None,
        basis: ActivationBasis {
            workspace,
            actor,
            authority_id: [3; 32],
        },
        request_id: [4; 16],
        manifest: DocumentId::new(),
        governance: DocumentId::new(),
        manifest_version: vec![],
        appearance: Appearance {
            name: "Shared".into(),
            icon: None,
            color: None,
        },
    };
    let genesis = sign_genesis(body.clone(), &key, &verifier).unwrap();
    let unit = Governance::create(&genesis, 7, &verifier).unwrap();
    bindings.active.set(false);
    assert!(unit.verify(&verifier).is_ok());
    assert!(sign_genesis(body.clone(), &key, &verifier).is_err());
    let mut invoked = false;
    assert!(
        verifier
            .with_current(workspace, &body.basis.actor, &mut || {
                invoked = true;
                Ok(())
            })
            .is_err()
    );
    assert!(!invoked);
    bindings.active.set(true);
    let other_key = DeviceSigningKey::from_secret_bytes([8; 32]);
    assert!(sign_genesis(body.clone(), &other_key, &verifier).is_err());
    let mut foreign = body.clone();
    foreign.basis.actor.profile = ProfileId::new();
    assert!(sign_genesis(foreign, &key, &verifier).is_err());
    let mut changed_evidence = body;
    changed_evidence.basis.actor.binding = BindingEvidenceId([9; 32]);
    assert!(sign_genesis(changed_evidence, &key, &verifier).is_err());
}
