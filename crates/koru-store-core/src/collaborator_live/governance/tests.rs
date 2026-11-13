// SPDX-License-Identifier: MPL-2.0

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
fn immutable_fact_order_is_canonical_and_duplicate_ids_are_not_merged() {
    let value = material();
    let bytes = value.encode().unwrap();
    let mut reversed = value.clone();
    reversed.facts.reverse();
    assert_eq!(bytes, reversed.encode().unwrap());
    let decoded = Material::decode(&bytes).unwrap();
    assert_eq!(decoded.genesis, value.genesis);
    assert_eq!(decoded.encode().unwrap(), bytes);
    reversed.facts.push(reversed.facts[0].clone());
    assert!(reversed.encode().is_err());
}

#[test]
fn trailing_noncanonical_json_and_declared_count_bombs_refuse() {
    let bytes = material().encode().unwrap();
    for end in 0..bytes.len() {
        assert!(Material::decode(&bytes[..end]).is_err(), "{end}");
    }
    let mut bad = bytes.clone();
    bad.push(0);
    assert!(Material::decode(&bad).is_err());
    let len = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
    let mut bad = ((len + 1) as u32).to_be_bytes().to_vec();
    bad.push(b' ');
    bad.extend_from_slice(&bytes[4..]);
    assert!(Material::decode(&bad).is_err());
    let mut bad = bytes;
    bad[4 + len..6 + len].copy_from_slice(&u16::MAX.to_be_bytes());
    assert!(Material::decode(&bad).is_err());
}

#[test]
fn existing_shared_limits_apply_to_whole_material_not_selected_facts() {
    let mut value = material();
    value.facts = vec![value.facts[0].clone(); history::MAX_FACTS + 1];
    assert!(value.encode().is_err());
    let mut value = material();
    value.genesis.signature.clear();
    assert!(value.encode().is_err());
    let mut bytes = material().encode().unwrap();
    bytes.resize(history::MAX_UNIT_BYTES + 1, 0);
    assert!(Material::decode(&bytes).is_err());
}

#[test]
fn dependency_limit_applies_before_fact_id_hashing_in_both_directions() {
    let mut value = material();
    let mut fact = value.facts.remove(0);
    fact.body.dependencies = (1..=history::MAX_DEPENDENCIES + 1)
        .map(|index| FactId(*blake3::hash(&index.to_be_bytes()).as_bytes()))
        .collect();
    value.facts = vec![fact.clone()];
    assert_eq!(value.encode().unwrap_err().code(), Code::PayloadTooLarge);
    value.facts.clear();
    let mut bytes = value.encode().unwrap();
    bytes.truncate(bytes.len() - 2);
    bytes.extend_from_slice(&1u16.to_be_bytes());
    let fact = serde_json::to_vec(&fact).unwrap();
    bytes.extend_from_slice(&(fact.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&fact);
    let error = match Material::decode(&bytes) {
        Ok(_) => panic!("dependency budget must refuse"),
        Err(error) => error,
    };
    assert_eq!(error.code(), Code::PayloadTooLarge);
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
    let cut = GovernanceCut::of_governance(&left).unwrap();
    assert_eq!(cut, GovernanceCut::of_governance(&right).unwrap());
    let raw = Material::from_governance(&left).unwrap().encode().unwrap();
    assert_ne!(cut.bytes(), TransferId::of_payload(&raw).bytes());
    let mut changed = Material::from_governance(&left).unwrap();
    changed.facts[0].signature[0] ^= 1;
    let changed_digest = crate::collaborator_live::digest(
        crate::collaborator_live::CUT_DOMAIN,
        &changed.encode().unwrap(),
    );
    assert_ne!(cut.bytes(), changed_digest);
}
