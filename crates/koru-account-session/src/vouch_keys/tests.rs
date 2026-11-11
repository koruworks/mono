// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_device::vouch::{VouchError, VouchKeys, verify_vouch, verify_withdrawal};

/// The frozen vectors of `koru-device`'s vouch tests, for the brief's inputs
/// (service seed `[0x11; 32]`). Copied rather than shared, so the ring is
/// held to the same literal bytes the independent run produced.
const VOUCH_HEX: &str = "6b6f72753a6465766963652d766f7563683a763100010101010101010101010101010101010303030303030303030303030303030304040404040404040404040404040404a09aa5f47a6759802ff955f8dc2d2a14a5c99d23be97f864127ff9383455a4f033333333333333333333333333333333333333333333333333333333333333330000018bcfe56800d04ab232742bb4ab3a1368bd4615e4e6d0224ab71a016baf8520a332c97787371f3a5c844dd4f11c797dc90cf3f7e547680c75fd984eafbdac73d5d6c58126633bf304509f3174d7ac0c4b88050adcbfc1832ddfd230e2baa2153f5073bb7702";
const WITHDRAWAL_HEX: &str = "6b6f72753a6465766963652d766f7563682d7769746864726177616c3a76310002020202020202020202020202020202010101010101010101010101010101010303030303030303030303030303030304040404040404040404040404040404a09aa5f47a6759802ff955f8dc2d2a14a5c99d23be97f864127ff9383455a4f033333333333333333333333333333333333333333333333333333333333333330000018bcfe5680001d04ab232742bb4ab3a1368bd4615e4e6d0224ab71a016baf8520a332c9778737e87f17084ba2c5f4cd8b3efee26ee148c43d5dcdce303008a9050834da4c50806a59cd2bac7713b51043f32574128cf99a4d5984380223e2934f3f9ef226fa05";
const SERVICE_PUBLIC_HEX: &str = "d04ab232742bb4ab3a1368bd4615e4e6d0224ab71a016baf8520a332c9778737";
const AT: i64 = 1_700_000_000_000;

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn trust_root(ring: &DeviceVouchKeyRing) -> VouchKeys {
    VouchKeys::parse(&ring.trust_root_json()).unwrap()
}

fn ring() -> DeviceVouchKeyRing {
    DeviceVouchKeyRing::new("vouch-1".into(), [("vouch-1".into(), key(0x11))]).unwrap()
}

fn profile() -> ProfileId {
    ProfileId::from_uuid(uuid::Uuid::from_bytes([0x03; 16]))
}

fn device() -> VouchedDevice {
    VouchedDevice {
        device: [0x04; 16],
        public_key: *koru_device::DeviceSigningKey::from_secret_bytes([0x22; 32])
            .public_key()
            .as_bytes(),
        endpoint: [0x33; 32],
    }
}

fn statement(ring: &DeviceVouchKeyRing) -> DeviceVouchV1 {
    ring.sign_vouch(DeviceVouchId([0x01; 16]), profile(), device(), AT)
        .unwrap()
}

#[test]
fn ring_output_is_the_frozen_vector_and_verifies() {
    let ring = ring();
    assert_eq!(
        to_hex(&ring.active_public_key().unwrap()),
        SERVICE_PUBLIC_HEX
    );
    let vouch = statement(&ring);
    let vouch_bytes = vouch.encode().unwrap();
    assert_eq!(to_hex(&vouch_bytes), VOUCH_HEX);
    let withdrawal = ring
        .sign_withdrawal(
            DeviceVouchWithdrawalId([0x02; 16]),
            &vouch,
            AT,
            WithdrawalReason::OwnerWithdrew,
        )
        .unwrap();
    let withdrawal_bytes = withdrawal.encode().unwrap();
    assert_eq!(to_hex(&withdrawal_bytes), WITHDRAWAL_HEX);

    // The trust root a build would compile in, written as its text.
    let keys = VouchKeys::parse(&format!(r#"{{"trusted":["{SERVICE_PUBLIC_HEX}"]}}"#)).unwrap();
    assert_eq!(keys, trust_root(&ring));
    assert_eq!(
        ring.trust_root_json(),
        format!(r#"{{"trusted":["{SERVICE_PUBLIC_HEX}"]}}"#)
    );
    let verified = verify_vouch(&keys, &vouch_bytes).unwrap();
    assert_eq!(*verified.record(), vouch);
    let withdrawn = verify_withdrawal(&keys, &withdrawal_bytes).unwrap();
    assert!(verified.is_withdrawn_by(&withdrawn));
}

#[test]
fn signing_is_deterministic_so_a_repeat_is_the_same_bytes() {
    let ring = ring();
    assert_eq!(statement(&ring), statement(&ring));
}

#[test]
fn a_rotated_ring_signs_with_the_active_key_and_lists_every_key() {
    let old = ring();
    let old_statement = statement(&old);
    let rotated = DeviceVouchKeyRing::new(
        "vouch-2".into(),
        [("vouch-1".into(), key(0x11)), ("vouch-2".into(), key(0x12))],
    )
    .unwrap()
    .with_verification_keys([("vouch-0".into(), key(0x10).verifying_key())])
    .unwrap();
    assert_eq!(
        rotated.active_public_key().unwrap(),
        key(0x12).verifying_key().to_bytes()
    );
    assert_eq!(
        rotated.public_keys(),
        [0x10, 0x11, 0x12]
            .map(|seed| key(seed).verifying_key().to_bytes())
            .into()
    );
    assert_eq!(
        rotated.verification_keys().keys().collect::<Vec<_>>(),
        ["vouch-0", "vouch-1", "vouch-2"]
    );
    let keys = trust_root(&rotated);
    // A statement from before the rotation still verifies; new ones name the
    // new key; the new key may withdraw what the old one signed.
    let old_verified = verify_vouch(&keys, &old_statement.encode().unwrap()).unwrap();
    let fresh = statement(&rotated);
    assert_eq!(fresh.signer, key(0x12).verifying_key().to_bytes());
    assert!(verify_vouch(&keys, &fresh.encode().unwrap()).is_ok());
    let withdrawal = rotated
        .sign_withdrawal(
            DeviceVouchWithdrawalId([0x02; 16]),
            &old_statement,
            AT + 1,
            WithdrawalReason::DeviceRevoked,
        )
        .unwrap();
    let withdrawn = verify_withdrawal(&keys, &withdrawal.encode().unwrap()).unwrap();
    assert!(old_verified.is_withdrawn_by(&withdrawn));
    // The old ring alone does not know the new key.
    assert_eq!(
        verify_vouch(&trust_root(&old), &fresh.encode().unwrap()),
        Err(VouchError::UnknownKey)
    );
}

#[test]
fn the_ring_refuses_ambiguous_key_ids_and_shared_public_keys() {
    // Key ids follow the sibling rings: unique, valid, and the active one present.
    assert_eq!(
        DeviceVouchKeyRing::new("a".into(), [("a".into(), key(1)), ("a".into(), key(2))]).err(),
        Some(CryptoError::InvalidInput)
    );
    assert_eq!(
        DeviceVouchKeyRing::new("missing".into(), [("a".into(), key(1))]).err(),
        Some(CryptoError::KeyUnavailable)
    );
    assert_eq!(
        DeviceVouchKeyRing::new("bad id".into(), [("bad id".into(), key(1))]).err(),
        Some(CryptoError::InvalidInput)
    );
    // A vouch names its signer by public key, so one key under two ids is
    // refused, among signing keys and between signing and retired keys.
    assert_eq!(
        DeviceVouchKeyRing::new("a".into(), [("a".into(), key(1)), ("b".into(), key(1))]).err(),
        Some(CryptoError::InvalidInput)
    );
    assert_eq!(
        ring()
            .with_verification_keys([("vouch-0".into(), key(0x11).verifying_key())])
            .err(),
        Some(CryptoError::InvalidInput)
    );
    assert_eq!(
        ring()
            .with_verification_keys([
                ("old-a".into(), key(5).verifying_key()),
                ("old-b".into(), key(5).verifying_key()),
            ])
            .err(),
        Some(CryptoError::InvalidInput)
    );
    // A retired id may not reuse a signing id, nor repeat.
    assert_eq!(
        ring()
            .with_verification_keys([("vouch-1".into(), key(5).verifying_key())])
            .err(),
        Some(CryptoError::InvalidInput)
    );
    assert_eq!(
        ring()
            .with_verification_keys([
                ("old".into(), key(5).verifying_key()),
                ("old".into(), key(6).verifying_key()),
            ])
            .err(),
        Some(CryptoError::InvalidInput)
    );
}

#[test]
fn the_ring_refuses_to_sign_a_record_no_verifier_would_accept() {
    let ring = ring();
    let nil_profile = ProfileId::from_uuid(uuid::Uuid::nil());
    let mut nil_device = device();
    nil_device.device = [0; 16];
    for (statement_id, profile, device, at) in [
        (DeviceVouchId([0; 16]), profile(), device(), AT),
        (DeviceVouchId([1; 16]), nil_profile, device(), AT),
        (DeviceVouchId([1; 16]), profile(), nil_device, AT),
        (DeviceVouchId([1; 16]), profile(), device(), 0),
        (DeviceVouchId([1; 16]), profile(), device(), -1),
    ] {
        assert_eq!(
            ring.sign_vouch(statement_id, profile, device, at),
            Err(CryptoError::InvalidInput)
        );
    }
    let vouch = statement(&ring);
    assert_eq!(
        ring.sign_withdrawal(
            DeviceVouchWithdrawalId([0; 16]),
            &vouch,
            AT,
            WithdrawalReason::OwnerWithdrew
        ),
        Err(CryptoError::InvalidInput)
    );
    assert_eq!(
        ring.sign_withdrawal(
            DeviceVouchWithdrawalId([2; 16]),
            &vouch,
            0,
            WithdrawalReason::OwnerWithdrew
        ),
        Err(CryptoError::InvalidInput)
    );
}
