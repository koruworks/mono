// SPDX-License-Identifier: MPL-2.0

use super::*;

pub(crate) fn reference() -> BindingReference {
    BindingReference {
        profile: ProfileId::from_uuid(uuid::Uuid::from_bytes([1; 16])),
        anchor: DeviceIdentity {
            device: [2; 16],
            public_key: [3; 32],
            endpoint: [4; 32],
        },
        actor: DeviceIdentity {
            device: [5; 16],
            public_key: [6; 32],
            endpoint: [7; 32],
        },
        path: vec![EdgeReference {
            forward_kind: GrantKind::Profile,
            reverse_kind: GrantKind::Profile,
            relationship: [8; 16],
            forward_grant: [9; 16],
            reverse_grant: [10; 16],
        }],
    }
}

#[test]
fn fixed_width_canonical_bytes_bind_every_field() {
    let value = reference();
    let mut expected = b"koru:own-profile-binding:v1\0".to_vec();
    for (byte, count) in [
        (1, 16),
        (2, 16),
        (3, 32),
        (4, 32),
        (5, 16),
        (6, 32),
        (7, 32),
        (1, 1),
        (1, 2),
        (8, 16),
        (9, 16),
        (10, 16),
    ] {
        expected.extend(std::iter::repeat_n(byte, count));
    }
    assert_eq!(value.encode().unwrap(), expected);
    assert_eq!(BindingReference::decode(&expected).unwrap(), value);
    assert_eq!(
        BindingReference::from_storage(&value.storage().unwrap()).unwrap(),
        value
    );
    for index in DOMAIN.len()..expected.len() {
        let mut changed = expected.clone();
        changed[index] ^= 1;
        if let Ok(other) = BindingReference::decode(&changed) {
            assert_ne!(other.id().unwrap(), value.id().unwrap(), "byte {index}");
        }
    }
}

#[test]
fn parser_checks_complete_path_bounds_and_lengths_before_allocation() {
    let mut value = reference();
    let edge = value.path[0];
    for count in [63, 64] {
        value.path = vec![edge; count];
        let bytes = value.encode().unwrap();
        assert_eq!(BindingReference::decode(&bytes).unwrap().path.len(), count);
    }
    value.path.push(edge);
    assert!(value.encode().is_err());
    let mut bytes = reference().encode().unwrap();
    for count in [0, 65, 255] {
        bytes[HEADER_BYTES - 1] = count;
        assert!(BindingReference::decode(&bytes).is_err());
    }
    bytes[HEADER_BYTES - 1] = 1;
    bytes.push(0);
    assert!(BindingReference::decode(&bytes).is_err());
    assert!(BindingReference::decode(&bytes[..HEADER_BYTES - 1]).is_err());
    assert!(BindingReference::from_storage(&"f".repeat(MAX_ENCODED_BYTES * 2 + 2)).is_err());
}
