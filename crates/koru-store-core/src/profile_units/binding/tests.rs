// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::profile_units::vouch::{DeviceVouchId, DeviceVouchV1, VouchCodecError, VouchedDevice};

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

pub(crate) fn reference_for(profile: ProfileId) -> BindingReference {
    BindingReference::device_chain(profile, actor(), anchor(), vec![edge()]).unwrap()
}

/// The same chain to another actor: a different claim with a different id.
pub(crate) fn other_actor(reference: &BindingReference) -> BindingReference {
    let BindingBasis::DeviceChain { anchor, path } = reference.basis() else {
        panic!("a device chain");
    };
    let mut actor = reference.actor();
    actor.device[0] ^= 1;
    BindingReference::device_chain(reference.profile(), actor, *anchor, path.clone()).unwrap()
}

pub(crate) fn origin_for(profile: ProfileId) -> BindingReference {
    BindingReference::device_chain(profile, anchor(), anchor(), vec![]).unwrap()
}

/// Structurally valid, not signed: this crate checks no signature.
fn statement_for(profile: ProfileId, device: DeviceIdentity) -> DeviceVouchV1 {
    DeviceVouchV1 {
        statement_id: DeviceVouchId([0x11; 16]),
        profile,
        device: VouchedDevice {
            device: device.device,
            public_key: device.public_key,
            endpoint: device.endpoint,
        },
        issued_at_millis: 1_700_000_000_000,
        signer: [0x12; 32],
        signature: [0x13; 64],
    }
}

pub(crate) fn vouched_for(profile: ProfileId) -> BindingReference {
    BindingReference::account_vouched(profile, actor(), statement_for(profile, actor())).unwrap()
}

#[test]
fn codec_refusals_reach_the_store_as_unavailable_evidence() {
    for refusal in [
        BindingCodecError::Length,
        BindingCodecError::Domain,
        BindingCodecError::Kind,
        BindingCodecError::PathTooLong,
        BindingCodecError::GrantKind,
        BindingCodecError::Storage,
        BindingCodecError::OriginIsNotActor,
        BindingCodecError::StatementNamesAnother,
        BindingCodecError::Statement(VouchCodecError::Length),
        BindingCodecError::Statement(VouchCodecError::Domain),
        BindingCodecError::Statement(VouchCodecError::NilId),
        BindingCodecError::Statement(VouchCodecError::Time),
        BindingCodecError::Statement(VouchCodecError::Reason),
    ] {
        let error: Error = refusal.into();
        assert_eq!(error.code(), Code::VersionUnavailable);
        assert_eq!(error.message(), refusal.to_string());
    }
    let error: Error = BindingCodecError::Kind.into();
    assert_eq!(error.message(), "binding reference kind is unknown");
}

#[test]
fn store_exports_are_the_neutral_nominal_types() {
    let profile: koru_auth_core::ProfileId = profile();
    let store_profile: crate::ids::ProfileId = profile;
    assert_eq!(store_profile, profile);
    let reference: koru_auth_core::binding::BindingReference = reference_for(profile);
    let store_reference: BindingReference = reference;
    let evidence: koru_auth_core::BindingEvidenceId = store_reference.id().unwrap();
    let store_evidence: crate::collaboration::BindingEvidenceId = evidence;
    assert_eq!(store_evidence, evidence);
    let statement: koru_auth_core::vouch::DeviceVouchV1 = statement_for(profile, actor());
    let store_statement: DeviceVouchV1 = statement;
    assert_eq!(store_statement, statement);
}
