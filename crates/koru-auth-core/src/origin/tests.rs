// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::binding::{EdgeReference, GrantKind};
use crate::vouch::{DeviceVouchId, DeviceVouchV1, VouchedDevice};

fn profile() -> ProfileId {
    ProfileId::from_uuid(uuid::Uuid::from_bytes([1; 16]))
}

fn device(seed: u8) -> DeviceIdentity {
    DeviceIdentity {
        device: [seed; 16],
        public_key: [seed + 1; 32],
        endpoint: [seed + 2; 32],
    }
}

fn origin() -> BindingReference {
    BindingReference::device_chain(profile(), device(2), device(2), vec![]).unwrap()
}

fn linked() -> BindingReference {
    BindingReference::device_chain(
        profile(),
        device(5),
        device(2),
        vec![EdgeReference {
            forward_kind: GrantKind::Profile,
            reverse_kind: GrantKind::Profile,
            relationship: [8; 16],
            forward_grant: [9; 16],
            reverse_grant: [10; 16],
        }],
    )
    .unwrap()
}

fn vouched() -> BindingReference {
    let actor = device(5);
    BindingReference::account_vouched(
        profile(),
        actor,
        DeviceVouchV1 {
            statement_id: DeviceVouchId([0x11; 16]),
            profile: profile(),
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

#[test]
fn the_trusted_origins_own_zero_edge_claim_verifies() {
    let trusted = OwnProfileAnchor {
        profile: profile(),
        identity: device(2),
    };
    assert_eq!(verify_origin(&trusted, &origin()), Ok(device(2)));
    // A pin's anchor is the one the reference names for itself.
    assert_eq!(
        verify_origin(&OwnProfileAnchor::named_by(&origin()), &origin()),
        Ok(device(2))
    );
}

#[test]
fn every_other_shape_or_anchor_refuses_by_name_in_order() {
    let trusted = OwnProfileAnchor {
        profile: profile(),
        identity: device(2),
    };
    assert_eq!(
        verify_origin(&trusted, &vouched()),
        Err(OriginError::AccountVouched)
    );
    assert_eq!(
        verify_origin(&OwnProfileAnchor::named_by(&vouched()), &vouched()),
        Err(OriginError::AccountVouched)
    );
    assert_eq!(
        verify_origin(&trusted, &linked()),
        Err(OriginError::LinkedDevice)
    );
    // The whole identity: another key or endpoint under the same device id
    // is another device, and another Profile is not this origin.
    for other in [
        OwnProfileAnchor {
            profile: ProfileId::from_uuid(uuid::Uuid::from_bytes([9; 16])),
            identity: device(2),
        },
        OwnProfileAnchor {
            profile: profile(),
            identity: DeviceIdentity {
                public_key: [0x77; 32],
                ..device(2)
            },
        },
        OwnProfileAnchor {
            profile: profile(),
            identity: DeviceIdentity {
                endpoint: [0x77; 32],
                ..device(2)
            },
        },
    ] {
        assert_eq!(verify_origin(&other, &origin()), Err(OriginError::Anchor));
    }
}
