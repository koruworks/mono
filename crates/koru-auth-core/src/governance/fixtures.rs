// SPDX-License-Identifier: MPL-2.0

//! Signed format 3 governance for tests, here and in the crates that hold
//! governance (`test-fixtures`, turned on only by dev-dependencies).
//!
//! Member `n`'s origin device has key seed `n` and device id `[n; 16]`; its
//! zero-edge origin reference is what its memberships pin. The same
//! convention as Store's and the codec's governance tests, so a history
//! built here reads the same there. The keys are test seeds, never secrets.

use ed25519_dalek::Signer as _;

use super::{
    Action, ActivationBasis, Actor, Appearance, Commitment, CutMode, FactBody, FactId, Generation,
    GenesisBody, InvitationRules, MemberProfile, Role, SignedFact, SignedGenesis,
};
use crate::binding::{BindingReference, DeviceIdentity};
use crate::{DocumentId, ProfileId, WorkspaceId};

pub fn profile(n: u128) -> ProfileId {
    ProfileId::from_uuid(uuid::Uuid::from_u128(n))
}

pub fn identity(n: u128) -> DeviceIdentity {
    DeviceIdentity {
        device: [n as u8; 16],
        public_key: ed25519_dalek::SigningKey::from_bytes(&[n as u8; 32])
            .verifying_key()
            .to_bytes(),
        endpoint: [n as u8 ^ 0x5a; 32],
    }
}

/// Member `n`'s zero-edge origin reference.
pub fn reference(n: u128) -> BindingReference {
    BindingReference::device_chain(profile(n), identity(n), identity(n), vec![]).unwrap()
}

/// Member `n` acting from its origin device, under that device's pin.
pub fn pinned(n: u128) -> Actor {
    Actor {
        profile: profile(n),
        device: [n as u8; 16],
        binding: reference(n).id().unwrap(),
    }
}

pub fn sign(seed: u8, message: &[u8]) -> Vec<u8> {
    ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
        .sign(message)
        .to_bytes()
        .to_vec()
}

pub fn appearance(name: &str) -> Appearance {
    Appearance {
        name: name.into(),
        icon: None,
        color: None,
    }
}

/// A sealed invitation-capable genesis for workspace `workspace`, activated
/// and signed by member 1's origin device. Its manifest is document
/// `workspace + 1` and its governance document `workspace + 2`.
pub fn genesis(workspace: u128) -> SignedGenesis {
    let body = GenesisBody {
        initial_attachments: Some(Commitment {
            mode: CutMode::CurrentStateWithTrashV1,
            digest: FactId([5; 32]),
            resources: 0,
            hashes: 0,
        }),
        invitations: Some(InvitationRules::V1),
        basis: ActivationBasis {
            workspace: WorkspaceId::from_uuid(uuid::Uuid::from_u128(workspace)),
            authority_id: [9; 32],
            actor: pinned(1),
        },
        request_id: [8; 16],
        manifest: DocumentId::from_uuid(uuid::Uuid::from_u128(workspace + 1)),
        governance: DocumentId::from_uuid(uuid::Uuid::from_u128(workspace + 2)),
        manifest_version: b"[]".to_vec(),
        appearance: appearance("Original"),
    };
    SignedGenesis {
        signature: sign(1, &SignedGenesis::signing_bytes(&body).unwrap()),
        body,
    }
}

/// A fact of `g`'s governance signed by member `n`'s origin device. A Grant
/// without a pin is given its target's origin pin.
pub fn fact(
    g: &SignedGenesis,
    n: u128,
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
            pin: Some(pinned(target.as_uuid().as_u128()).binding),
        },
        other => other,
    };
    let body = FactBody {
        workspace: g.body.basis.workspace,
        governance: g.body.governance,
        genesis: g.id().unwrap(),
        actor: pinned(n),
        issuer_generation: generation,
        dependencies: dependencies.iter().copied().collect(),
        action,
    };
    SignedFact {
        signature: sign(n as u8, &SignedFact::signing_bytes(&body).unwrap()),
        body,
    }
}

/// Admit member `target` with `role`; [`fact`] adds the target's pin.
pub fn grant(target: u128, role: Role) -> Action {
    Action::Grant {
        target: profile(target),
        expected: None,
        role,
        pin: None,
    }
}

/// A member stating its own name.
pub fn member(name: &str) -> Action {
    Action::SetMemberProfile(MemberProfile {
        name: name.into(),
        color: None,
        icon: None,
    })
}
