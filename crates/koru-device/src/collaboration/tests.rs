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
