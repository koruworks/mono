// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::binding::{DeviceIdentity, EdgeReference, GrantKind};
use crate::governance::{ActivationBasis, Appearance, FactBody, GenesisBody, Role};
use crate::vouch::{DeviceVouchId, DeviceVouchV1, VouchedDevice};
use crate::{DocumentId, WorkspaceId};
use ed25519_dalek::Signer as _;

fn profile(n: u128) -> ProfileId {
    ProfileId::from_uuid(uuid::Uuid::from_u128(n))
}
fn identity(n: u128) -> DeviceIdentity {
    DeviceIdentity {
        device: [n as u8; 16],
        public_key: ed25519_dalek::SigningKey::from_bytes(&[n as u8; 32])
            .verifying_key()
            .to_bytes(),
        endpoint: [n as u8 ^ 0x5a; 32],
    }
}
fn origin(n: u128) -> BindingReference {
    BindingReference::device_chain(profile(n), identity(n), identity(n), vec![]).unwrap()
}
fn linked(n: u128) -> BindingReference {
    BindingReference::device_chain(
        profile(n),
        identity(n + 100),
        identity(n),
        vec![EdgeReference {
            forward_kind: GrantKind::Profile,
            reverse_kind: GrantKind::AllData,
            relationship: [8; 16],
            forward_grant: [9; 16],
            reverse_grant: [10; 16],
        }],
    )
    .unwrap()
}
fn vouched(n: u128) -> BindingReference {
    let actor = identity(n);
    BindingReference::account_vouched(
        profile(n),
        actor,
        DeviceVouchV1 {
            statement_id: DeviceVouchId([0x11; 16]),
            profile: profile(n),
            device: VouchedDevice {
                device: actor.device,
                public_key: actor.public_key,
                endpoint: actor.endpoint,
            },
            issued_at_millis: 1_700_000_000_000,
            signer: [0x12; 32],
            signature: [0x13; 64],
        },
    )
    .unwrap()
}
fn actor(n: u128) -> Actor {
    Actor {
        profile: profile(n),
        device: [n as u8; 16],
        binding: origin(n).id().unwrap(),
    }
}

#[test]
fn only_a_zero_edge_origin_can_be_a_pin() {
    assert_eq!(check_pin_reference(&origin(1)), Ok(()));
    assert_eq!(PinKind::of(&origin(1)), PinKind::Origin);
    assert_eq!(check_pin_reference(&linked(1)), Err(PinError::LinkedDevice));
    assert_eq!(PinKind::of(&linked(1)), PinKind::LinkedDevice);
    assert_eq!(
        check_pin_reference(&vouched(1)),
        Err(PinError::AccountVouched)
    );
    assert_eq!(PinKind::of(&vouched(1)), PinKind::Account);
}

#[test]
fn an_offered_reference_must_be_exactly_the_actors_binding() {
    assert_eq!(check_actor_reference(&origin(1), &actor(1)), Ok(()));
    assert_eq!(
        check_actor_reference(&origin(2), &actor(1)),
        Err(PinError::ProfileMismatch)
    );
    let mut other_pin = actor(1);
    other_pin.binding.0[0] ^= 1;
    assert_eq!(
        check_actor_reference(&origin(1), &other_pin),
        Err(PinError::EvidenceMismatch)
    );
    let mut other_device = actor(1);
    other_device.device[0] ^= 1;
    assert_eq!(
        check_actor_reference(&origin(1), &other_device),
        Err(PinError::DeviceMismatch)
    );
    assert_eq!(
        check_offered(&linked(1), profile(1), linked(1).id().unwrap()),
        Err(PinError::LinkedDevice)
    );
}

#[test]
fn a_signature_counts_only_under_its_generations_pin_in_the_strict_form() {
    let references: References = [(origin(1).id().unwrap(), origin(1))].into();
    let message = b"signed bytes";
    let signature = ed25519_dalek::SigningKey::from_bytes(&[1; 32])
        .sign(message)
        .to_bytes()
        .to_vec();
    let pin = actor(1).binding;
    assert_eq!(
        verify_pinned(&references, &actor(1), pin, message, &signature),
        Ok(())
    );
    assert_eq!(
        verify_pinned(&references, &actor(1), pin, b"other bytes", &signature),
        Err(PinError::Signature)
    );
    assert_eq!(
        verify_pinned(&references, &actor(1), pin, message, &signature[..63]),
        Err(PinError::Signature)
    );
    assert_eq!(
        verify_pinned(
            &references,
            &actor(1),
            BindingEvidenceId([7; 32]),
            message,
            &signature
        ),
        Err(PinError::NotThePin)
    );
    assert_eq!(
        verify_pinned(&References::new(), &actor(1), pin, message, &signature),
        Err(PinError::MissingReference)
    );
}

#[test]
fn a_generation_pin_is_the_genesis_or_the_grant_that_opened_it() {
    let genesis = SignedGenesis {
        body: GenesisBody {
            basis: ActivationBasis {
                workspace: WorkspaceId::from_uuid(uuid::Uuid::from_u128(10)),
                authority_id: [9; 32],
                actor: actor(1),
            },
            request_id: [8; 16],
            manifest: DocumentId::from_uuid(uuid::Uuid::from_u128(11)),
            governance: DocumentId::from_uuid(uuid::Uuid::from_u128(12)),
            manifest_version: vec![],
            appearance: Appearance {
                name: "Original".into(),
                icon: None,
                color: None,
            },
            initial_attachments: None,
            invitations: None,
        },
        signature: vec![],
    };
    let grant = SignedFact {
        body: FactBody {
            workspace: genesis.body.basis.workspace,
            governance: genesis.body.governance,
            genesis: FactId([1; 32]),
            actor: actor(1),
            issuer_generation: Generation::Initial,
            dependencies: Default::default(),
            action: Action::Grant {
                target: profile(2),
                expected: None,
                role: Role::Editor,
                pin: Some(actor(2).binding),
            },
        },
        signature: vec![],
    };
    let id = FactId([3; 32]);
    let facts = BTreeMap::from([(id, grant)]);
    assert_eq!(
        pin_of(&genesis, &facts, profile(1), Generation::Initial),
        Ok(actor(1).binding)
    );
    assert_eq!(
        pin_of(&genesis, &facts, profile(2), Generation::Granted(id)),
        Ok(actor(2).binding)
    );
    for (profile, generation) in [
        (profile(2), Generation::Initial),
        (profile(3), Generation::Granted(id)),
        (profile(2), Generation::Granted(FactId([4; 32]))),
    ] {
        assert_eq!(
            pin_of(&genesis, &facts, profile, generation),
            Err(PinError::UnknownGeneration)
        );
    }
}
