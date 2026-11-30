// SPDX-License-Identifier: MPL-2.0

//! The cut of a governance unit. The material codec's own tests are with it
//! in `koru_auth_core::governance::material`.

use super::*;
use crate::collaboration::*;
use crate::{DocumentId, ProfileId, WorkspaceId};

// Codec fixture only: these fixed64byte signatures confer no authority.
fn material() -> Material {
    let actor = Actor {
        profile: ProfileId::from_uuid(uuid::Uuid::from_u128(1)),
        device: [2; 16],
        binding: BindingEvidenceId([3; 32]),
    };
    let genesis = SignedGenesis {
        body: GenesisBody {
            basis: ActivationBasis {
                workspace: WorkspaceId::from_uuid(uuid::Uuid::from_u128(4)),
                actor: actor.clone(),
                authority_id: [5; 32],
            },
            request_id: [6; 16],
            manifest: DocumentId::from_uuid(uuid::Uuid::from_u128(7)),
            governance: DocumentId::from_uuid(uuid::Uuid::from_u128(8)),
            manifest_version: vec![],
            appearance: Appearance {
                name: "codec".into(),
                icon: None,
                color: None,
            },
            initial_attachments: None,
            invitations: None,
        },
        signature: vec![9; 64],
    };
    let fact = |name: &str, signature| SignedFact {
        body: FactBody {
            workspace: genesis.body.basis.workspace,
            governance: genesis.body.governance,
            genesis: genesis.id().unwrap(),
            actor: actor.clone(),
            issuer_generation: Generation::Initial,
            dependencies: Default::default(),
            action: Action::SetAppearance(Appearance {
                name: name.into(),
                icon: None,
                color: None,
            }),
        },
        signature: vec![signature; 64],
    };
    Material {
        facts: vec![fact("one", 10), fact("two", 11)],
        genesis,
        references: vec![],
    }
}

#[test]
fn full_governance_cut_ignores_loro_peer_history_but_covers_signed_material() {
    // Synthetic historical evidence constructs actual typed Governance units;
    // this is not a foreign-session authority or real signer fixture.
    struct Evidence;
    impl Authority for Evidence {
        fn verify_history(&self, _: WorkspaceId, _: &Actor, _: &[u8], _: &[u8]) -> Result<()> {
            Ok(())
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
    let value = material();
    let mut left = Governance::create(&value.genesis, 1, &Evidence).unwrap();
    let mut right = Governance::create(&value.genesis, 2, &Evidence).unwrap();
    for fact in &value.facts {
        left = left.with_fact(fact, &Evidence).unwrap();
    }
    for fact in value.facts.iter().rev() {
        right = right.with_fact(fact, &Evidence).unwrap();
    }
    assert_ne!(left.version(), right.version());
    let cut = cut_of(&left).unwrap();
    assert_eq!(cut, cut_of(&right).unwrap());
    let raw = material_of(&left).unwrap().encode().unwrap();
    assert_ne!(cut.bytes(), TransferId::of_payload(&raw).bytes());
    let mut changed = material_of(&left).unwrap();
    changed.facts[0].signature[0] ^= 1;
    assert_ne!(cut, GovernanceCut::of_material(&changed).unwrap());
}
