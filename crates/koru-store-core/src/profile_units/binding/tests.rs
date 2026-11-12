// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::profile_units::vouch::{DEVICE_VOUCH_DOMAIN, DeviceVouchId, VouchedDevice};

fn profile() -> ProfileId {
    ProfileId::from_uuid(uuid::Uuid::from_bytes([1; 16]))
}

fn anchor() -> DeviceIdentity {
    DeviceIdentity {
        device: [2; 16],
        public_key: [3; 32],
        endpoint: [4; 32],
    }
}

fn actor() -> DeviceIdentity {
    DeviceIdentity {
        device: [5; 16],
        public_key: [6; 32],
        endpoint: [7; 32],
    }
}

fn edge() -> EdgeReference {
    EdgeReference {
        forward_kind: GrantKind::Profile,
        reverse_kind: GrantKind::Profile,
        relationship: [8; 16],
        forward_grant: [9; 16],
        reverse_grant: [10; 16],
    }
}

/// A kind-1 reference with one edge, the shape other modules' tests retain.
pub(crate) fn reference() -> BindingReference {
    BindingReference {
        profile: profile(),
        actor: actor(),
        basis: BindingBasis::DeviceChain {
            anchor: anchor(),
            path: vec![edge()],
        },
    }
}

/// Kind 1 with zero edges: the origin device itself.
pub(crate) fn origin_reference() -> BindingReference {
    BindingReference {
        profile: profile(),
        actor: anchor(),
        basis: BindingBasis::DeviceChain {
            anchor: anchor(),
            path: vec![],
        },
    }
}

/// Structurally valid, not signed: this crate checks no signature.
fn statement() -> DeviceVouchV1 {
    DeviceVouchV1 {
        statement_id: DeviceVouchId([0x11; 16]),
        profile: profile(),
        device: VouchedDevice {
            device: [5; 16],
            public_key: [6; 32],
            endpoint: [7; 32],
        },
        issued_at_millis: 1_700_000_000_000,
        signer: [0x12; 32],
        signature: [0x13; 64],
    }
}

pub(crate) fn vouched_reference() -> BindingReference {
    BindingReference {
        profile: profile(),
        actor: actor(),
        basis: BindingBasis::AccountVouched {
            statement: statement(),
        },
    }
}

fn pattern(prefix: &[u8], runs: &[(u8, usize)]) -> Vec<u8> {
    let mut bytes = prefix.to_vec();
    for &(byte, count) in runs {
        bytes.extend(std::iter::repeat_n(byte, count));
    }
    bytes
}

/// The three layouts written out field by field from the table in the module
/// documentation, independently of the encoder.
fn expected() -> [(BindingReference, Vec<u8>); 3] {
    let header = |kind: u8, actor: u8| {
        pattern(
            b"koru:own-profile-binding:v2\0",
            &[
                (kind, 1),
                (1, 16),
                (actor, 16),
                (actor + 1, 32),
                (actor + 2, 32),
            ],
        )
    };
    let origin = pattern(&header(1, 2), &[(2, 16), (3, 32), (4, 32), (0, 1)]);
    let chain = pattern(
        &header(1, 5),
        &[
            (2, 16),
            (3, 32),
            (4, 32),
            (1, 1),
            (1, 2),
            (8, 16),
            (9, 16),
            (10, 16),
        ],
    );
    let mut statement = pattern(
        DEVICE_VOUCH_DOMAIN,
        &[(0x11, 16), (1, 16), (5, 16), (6, 32), (7, 32)],
    );
    statement.extend_from_slice(&1_700_000_000_000i64.to_be_bytes());
    let statement = pattern(&statement, &[(0x12, 32), (0x13, 64)]);
    let vouched = [header(2, 5), statement].concat();
    [
        (origin_reference(), origin),
        (reference(), chain),
        (vouched_reference(), vouched),
    ]
}

#[test]
fn each_kind_has_one_fixed_width_encoding() {
    let [(_, origin), (_, chain), (_, vouched)] = expected();
    assert_eq!(origin.len(), CHAIN_BASE_BYTES);
    assert_eq!(origin.len(), 206);
    assert_eq!(chain.len(), 256);
    assert_eq!(vouched.len(), ACCOUNT_VOUCHED_BYTES);
    assert_eq!(vouched.len(), 362);
    for (value, bytes) in expected() {
        assert_eq!(value.encode().unwrap(), bytes);
        assert_eq!(BindingReference::decode(&bytes).unwrap(), value);
        assert_eq!(
            BindingReference::from_storage(&value.storage().unwrap()).unwrap(),
            value
        );
        assert_eq!(
            value.id().unwrap(),
            BindingEvidenceId(*blake3::hash(&bytes).as_bytes())
        );
    }
}

#[test]
fn every_single_byte_change_is_refused_or_names_another_claim() {
    for (value, bytes) in expected() {
        let id = value.id().unwrap();
        for index in 0..bytes.len() {
            for byte in 0..=u8::MAX {
                if byte == bytes[index] {
                    continue;
                }
                let mut changed = bytes.clone();
                changed[index] = byte;
                if let Ok(other) = BindingReference::decode(&changed) {
                    assert_ne!(other, value, "byte {index} = {byte:#04x}");
                    assert_eq!(other.encode().unwrap(), changed, "byte {index}");
                    assert_ne!(other.id().unwrap(), id, "byte {index} = {byte:#04x}");
                }
            }
        }
    }
}

#[test]
fn a_chain_holds_zero_to_sixty_four_edges_and_refuses_more() {
    let mut value = reference();
    for count in [0, 1, 63, 64] {
        value.basis = BindingBasis::DeviceChain {
            anchor: anchor(),
            path: vec![edge(); count],
        };
        let bytes = value.encode().unwrap();
        assert_eq!(bytes.len(), CHAIN_BASE_BYTES + count * EDGE_BYTES);
        assert_eq!(BindingReference::decode(&bytes).unwrap(), value);
    }
    assert_eq!(MAX_ENCODED_BYTES, CHAIN_BASE_BYTES + 64 * EDGE_BYTES);
    value.basis = BindingBasis::DeviceChain {
        anchor: anchor(),
        path: vec![edge(); 65],
    };
    assert_eq!(value.encode(), Err(BindingCodecError::PathTooLong));
    assert_eq!(value.id(), Err(BindingCodecError::PathTooLong));
    // A count over 64 is refused by its value, before the length is looked at,
    // whether or not 65 edges follow.
    let mut bytes = reference().encode().unwrap();
    for count in [65, 255] {
        bytes[CHAIN_BASE_BYTES - 1] = count;
        assert_eq!(
            BindingReference::decode(&bytes),
            Err(BindingCodecError::PathTooLong)
        );
    }
    let mut long = origin_reference().encode().unwrap();
    long[CHAIN_BASE_BYTES - 1] = 65;
    long.extend(std::iter::repeat_n(1, 65 * EDGE_BYTES));
    assert_eq!(
        BindingReference::decode(&long),
        Err(BindingCodecError::Length)
    );
}

#[test]
fn unknown_kinds_truncation_and_trailing_bytes_are_refused() {
    for (_, bytes) in expected() {
        for kind in [0, 3, 0x80, 0xff] {
            let mut changed = bytes.clone();
            changed[DOMAIN.len()] = kind;
            assert_eq!(
                BindingReference::decode(&changed),
                Err(BindingCodecError::Kind)
            );
        }
        for length in 0..bytes.len() {
            let refused = BindingReference::decode(&bytes[..length]).unwrap_err();
            assert_eq!(refused, BindingCodecError::Length, "length {length}");
        }
        for extra in [[0u8].as_slice(), &[1; EDGE_BYTES], &bytes] {
            assert_eq!(
                BindingReference::decode(&[bytes.as_slice(), extra].concat()),
                Err(BindingCodecError::Length)
            );
        }
        let mut domain = bytes.clone();
        domain[26] = b'1';
        assert_eq!(
            BindingReference::decode(&domain),
            Err(BindingCodecError::Domain)
        );
    }
    assert_eq!(
        BindingReference::from_storage(&"f".repeat(MAX_ENCODED_BYTES * 2 + 2)),
        Err(BindingCodecError::Storage)
    );
    let upper = reference().storage().unwrap().to_uppercase();
    assert_eq!(
        BindingReference::from_storage(&upper),
        Err(BindingCodecError::Storage)
    );
    assert_eq!(
        BindingReference::from_storage("0"),
        Err(BindingCodecError::Storage)
    );
}

#[test]
fn a_body_offered_under_the_other_kind_is_refused() {
    // No chain length equals the account-vouched length, so swapping the kind
    // byte alone is refused by length.
    for count in 0..=MAX_PATH_EDGES {
        assert_ne!(CHAIN_BASE_BYTES + count * EDGE_BYTES, ACCOUNT_VOUCHED_BYTES);
    }
    for count in [0, 1, 3, 4, 64] {
        let mut value = reference();
        value.basis = BindingBasis::DeviceChain {
            anchor: anchor(),
            path: vec![edge(); count],
        };
        let mut bytes = value.encode().unwrap();
        bytes[DOMAIN.len()] = 2;
        assert_eq!(
            BindingReference::decode(&bytes),
            Err(BindingCodecError::Length)
        );
    }
    let mut bytes = vouched_reference().encode().unwrap();
    bytes[DOMAIN.len()] = 1;
    assert!(BindingReference::decode(&bytes).is_err());
    // A chain cut or padded to the account-vouched length is not a statement.
    let mut padded = reference().encode().unwrap();
    padded.resize(ACCOUNT_VOUCHED_BYTES, 1);
    padded[DOMAIN.len()] = 2;
    assert_eq!(
        BindingReference::decode(&padded),
        Err(BindingCodecError::Statement(VouchCodecError::Domain))
    );
}

#[test]
fn the_statement_is_carried_whole_and_checked_for_structure_only() {
    let bytes = vouched_reference().encode().unwrap();
    assert_eq!(
        &bytes[HEADER_BYTES..],
        statement().encode().unwrap().as_slice()
    );
    // A nil Profile inside the statement is a structural refusal.
    let mut nil = bytes.clone();
    nil[HEADER_BYTES + 37..HEADER_BYTES + 53].fill(0);
    assert_eq!(
        BindingReference::decode(&nil),
        Err(BindingCodecError::Statement(VouchCodecError::NilId))
    );
    let mut value = vouched_reference();
    value.basis = BindingBasis::AccountVouched {
        statement: DeviceVouchV1 {
            issued_at_millis: 0,
            ..statement()
        },
    };
    assert_eq!(
        value.encode(),
        Err(BindingCodecError::Statement(VouchCodecError::Time))
    );
    // A statement that names another Profile or device decodes: matching it
    // to the binding is the verifier's rule, with the signature.
    let mut other = statement();
    other.profile = ProfileId::from_uuid(uuid::Uuid::from_bytes([0x44; 16]));
    other.device.device = [0x45; 16];
    value.basis = BindingBasis::AccountVouched { statement: other };
    assert_eq!(
        BindingReference::decode(&value.encode().unwrap()).unwrap(),
        value
    );
}

#[test]
fn the_kinds_have_different_evidence_for_the_same_actor_and_profile() {
    let chain = reference();
    let vouched = vouched_reference();
    assert_eq!(chain.actor, vouched.actor);
    assert_eq!(chain.profile, vouched.profile);
    assert_ne!(chain.id().unwrap(), vouched.id().unwrap());
    let mut origin = origin_reference();
    origin.actor = actor();
    origin.basis = BindingBasis::DeviceChain {
        anchor: actor(),
        path: vec![],
    };
    assert_ne!(origin.id().unwrap(), vouched.id().unwrap());
    assert_ne!(origin.id().unwrap(), chain.id().unwrap());
}

#[test]
fn codec_refusals_reach_the_store_as_unavailable_evidence() {
    let error: Error = BindingCodecError::Kind.into();
    assert_eq!(error.code(), Code::VersionUnavailable);
}
