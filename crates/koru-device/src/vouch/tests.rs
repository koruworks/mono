// SPDX-License-Identifier: MPL-2.0

use ed25519_dalek::{Signer as _, SigningKey, Verifier as _};
use koru_store_core::ProfileId;

use super::*;
use crate::DeviceSigningKey;

/// The brief's inputs: service seed `[0x11; 32]`, statement id sixteen
/// `0x01`, withdrawal id sixteen `0x02`, Profile sixteen `0x03`, device
/// sixteen `0x04`, the device signing public key of seed `[0x22; 32]`,
/// endpoint `[0x33; 32]`, issued and withdrawn at 1,700,000,000,000, reason 1.
///
/// **These literals were produced independently** with Python `cryptography`
/// 42.0.8 (`Ed25519PrivateKey.from_private_bytes`), concatenating the fields
/// from the brief's byte tables and signing the 173- and 201-byte prefixes,
/// not with this crate's codec or signer. The tests below re-derive them with
/// the Rust codec and `ed25519-dalek` and require the same bytes. They are
/// frozen: a change here is a change of the shipped format.
const VOUCH_HEX: &str = "6b6f72753a6465766963652d766f7563683a763100010101010101010101010101010101010303030303030303030303030303030304040404040404040404040404040404a09aa5f47a6759802ff955f8dc2d2a14a5c99d23be97f864127ff9383455a4f033333333333333333333333333333333333333333333333333333333333333330000018bcfe56800d04ab232742bb4ab3a1368bd4615e4e6d0224ab71a016baf8520a332c97787371f3a5c844dd4f11c797dc90cf3f7e547680c75fd984eafbdac73d5d6c58126633bf304509f3174d7ac0c4b88050adcbfc1832ddfd230e2baa2153f5073bb7702";
const WITHDRAWAL_HEX: &str = "6b6f72753a6465766963652d766f7563682d7769746864726177616c3a76310002020202020202020202020202020202010101010101010101010101010101010303030303030303030303030303030304040404040404040404040404040404a09aa5f47a6759802ff955f8dc2d2a14a5c99d23be97f864127ff9383455a4f033333333333333333333333333333333333333333333333333333333333333330000018bcfe5680001d04ab232742bb4ab3a1368bd4615e4e6d0224ab71a016baf8520a332c9778737e87f17084ba2c5f4cd8b3efee26ee148c43d5dcdce303008a9050834da4c50806a59cd2bac7713b51043f32574128cf99a4d5984380223e2934f3f9ef226fa05";
/// Public key of seed `[0x11; 32]` and of seed `[0x22; 32]`, from the same
/// independent run.
const SERVICE_PUBLIC_HEX: &str = "d04ab232742bb4ab3a1368bd4615e4e6d0224ab71a016baf8520a332c9778737";
const DEVICE_PUBLIC_HEX: &str = "a09aa5f47a6759802ff955f8dc2d2a14a5c99d23be97f864127ff9383455a4f0";

/// The vectors' issue and withdrawal time. It is **not** the start of a UTC
/// day (1,700,000,000,000 mod 86,400,000 = 80,000,000), so these are codec
/// vectors, which accept any positive time. Rounding both signed times down to
/// the UTC day is the issuer's contract, held by the hosted service and the
/// public fake, not by the codec or the verifier.
const AT: i64 = 1_700_000_000_000;

fn hex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn service() -> SigningKey {
    SigningKey::from_bytes(&[0x11; 32])
}

fn public(key: &SigningKey) -> [u8; 32] {
    key.verifying_key().to_bytes()
}

fn profile() -> ProfileId {
    ProfileId::from_uuid(uuid::Uuid::from_bytes([0x03; 16]))
}

fn device() -> VouchedDevice {
    VouchedDevice {
        device: [0x04; 16],
        public_key: *DeviceSigningKey::from_secret_bytes([0x22; 32])
            .public_key()
            .as_bytes(),
        endpoint: [0x33; 32],
    }
}

fn vouch_record(key: &SigningKey) -> DeviceVouchV1 {
    DeviceVouchV1 {
        statement_id: DeviceVouchId([0x01; 16]),
        profile: profile(),
        device: device(),
        issued_at_millis: AT,
        signer: public(key),
        signature: [0; 64],
    }
}

fn withdrawal_record(key: &SigningKey) -> DeviceVouchWithdrawalV1 {
    DeviceVouchWithdrawalV1 {
        withdrawal_id: DeviceVouchWithdrawalId([0x02; 16]),
        statement_id: DeviceVouchId([0x01; 16]),
        profile: profile(),
        device: device(),
        withdrawn_at_millis: AT,
        reason: WithdrawalReason::OwnerWithdrew,
        signer: public(key),
        signature: [0; 64],
    }
}

fn sign_vouch(mut record: DeviceVouchV1, key: &SigningKey) -> Vec<u8> {
    record.signature = key.sign(&record.signing_bytes().unwrap()).to_bytes();
    record.encode().unwrap().to_vec()
}

fn sign_withdrawal(mut record: DeviceVouchWithdrawalV1, key: &SigningKey) -> Vec<u8> {
    record.signature = key.sign(&record.signing_bytes().unwrap()).to_bytes();
    record.encode().unwrap().to_vec()
}

/// Re-signs raw bytes whose fields were edited by offset, so a refusal is
/// shown to come from the field rule and not from a broken signature.
fn resign(mut bytes: Vec<u8>, key: &SigningKey) -> Vec<u8> {
    let signed = bytes.len() - 64;
    let signature = key.sign(&bytes[..signed]).to_bytes();
    bytes[signed..].copy_from_slice(&signature);
    bytes
}

fn trusting(keys: &[[u8; 32]]) -> VouchKeys {
    VouchKeys::unchecked(keys, &[])
}

fn keys() -> VouchKeys {
    trusting(&[public(&service())])
}

#[test]
fn frozen_vectors_are_reproduced_exactly_by_the_codec_and_dalek() {
    assert_eq!(to_hex(&public(&service())), SERVICE_PUBLIC_HEX);
    assert_eq!(to_hex(&device().public_key), DEVICE_PUBLIC_HEX);
    let vouch = sign_vouch(vouch_record(&service()), &service());
    assert_eq!(vouch.len(), DEVICE_VOUCH_BYTES);
    assert_eq!(to_hex(&vouch), VOUCH_HEX);
    let withdrawal = sign_withdrawal(withdrawal_record(&service()), &service());
    assert_eq!(withdrawal.len(), DEVICE_VOUCH_WITHDRAWAL_BYTES);
    assert_eq!(to_hex(&withdrawal), WITHDRAWAL_HEX);
}

#[test]
fn frozen_vectors_verify_and_decode_to_the_inputs() {
    let vouch = verify_vouch(&keys(), &hex(VOUCH_HEX)).unwrap();
    assert_eq!(vouch.statement_id(), DeviceVouchId([0x01; 16]));
    assert_eq!(vouch.profile(), profile());
    assert_eq!(vouch.device(), device());
    assert_eq!(vouch.record().issued_at_millis, AT);
    assert_eq!(vouch.record().signer, public(&service()));
    assert_eq!(vouch.bytes().as_slice(), hex(VOUCH_HEX).as_slice());

    let withdrawal = verify_withdrawal(&keys(), &hex(WITHDRAWAL_HEX)).unwrap();
    assert_eq!(
        withdrawal.record().withdrawal_id,
        DeviceVouchWithdrawalId([0x02; 16])
    );
    assert_eq!(withdrawal.statement_id(), vouch.statement_id());
    assert_eq!(withdrawal.reason(), WithdrawalReason::OwnerWithdrew);
    assert_eq!(withdrawal.record().withdrawn_at_millis, AT);
    assert_eq!(
        withdrawal.bytes().as_slice(),
        hex(WITHDRAWAL_HEX).as_slice()
    );
    assert!(vouch.is_withdrawn_by(&withdrawal));
    assert_eq!(
        vouch.verify_withdrawal(&keys(), &hex(WITHDRAWAL_HEX)),
        Ok(withdrawal)
    );
}

#[test]
fn decoded_records_round_trip_to_the_same_bytes() {
    let vouch = verify_vouch(&keys(), &hex(VOUCH_HEX)).unwrap();
    assert_eq!(
        vouch.record().encode().unwrap().as_slice(),
        hex(VOUCH_HEX).as_slice()
    );
    assert_eq!(
        DeviceVouchV1::decode(vouch.bytes()).unwrap(),
        *vouch.record()
    );
    let withdrawal = verify_withdrawal(&keys(), &hex(WITHDRAWAL_HEX)).unwrap();
    assert_eq!(
        withdrawal.record().encode().unwrap().as_slice(),
        hex(WITHDRAWAL_HEX).as_slice()
    );
}

#[test]
fn every_single_byte_change_of_a_statement_is_refused() {
    let keys = keys();
    let original = hex(VOUCH_HEX);
    for index in 0..DEVICE_VOUCH_BYTES {
        for value in 0..=u8::MAX {
            if value == original[index] {
                continue;
            }
            let mut bytes = original.clone();
            bytes[index] = value;
            assert!(
                verify_vouch(&keys, &bytes).is_err(),
                "byte {index} = {value:#04x} accepted"
            );
        }
    }
}

#[test]
fn every_single_byte_change_of_a_withdrawal_is_refused() {
    let keys = keys();
    let original = hex(WITHDRAWAL_HEX);
    for index in 0..DEVICE_VOUCH_WITHDRAWAL_BYTES {
        for value in 0..=u8::MAX {
            if value == original[index] {
                continue;
            }
            let mut bytes = original.clone();
            bytes[index] = value;
            assert!(
                verify_withdrawal(&keys, &bytes).is_err(),
                "byte {index} = {value:#04x} accepted"
            );
        }
    }
}

#[test]
fn short_and_long_input_is_malformed() {
    let vouch = hex(VOUCH_HEX);
    let withdrawal = hex(WITHDRAWAL_HEX);
    for length in 0..vouch.len() {
        assert_eq!(
            verify_vouch(&keys(), &vouch[..length]),
            Err(VouchError::Malformed)
        );
    }
    for length in 0..withdrawal.len() {
        assert_eq!(
            verify_withdrawal(&keys(), &withdrawal[..length]),
            Err(VouchError::Malformed)
        );
    }
    for extra in [[0u8].as_slice(), &[0; 64], &vouch] {
        let long = [vouch.as_slice(), extra].concat();
        assert_eq!(verify_vouch(&keys(), &long), Err(VouchError::Malformed));
        let long = [withdrawal.as_slice(), extra].concat();
        assert_eq!(
            verify_withdrawal(&keys(), &long),
            Err(VouchError::Malformed)
        );
    }
}

#[test]
fn a_withdrawal_offered_as_a_statement_and_the_reverse_are_refused() {
    assert_eq!(
        verify_vouch(&keys(), &hex(WITHDRAWAL_HEX)),
        Err(VouchError::Malformed)
    );
    assert_eq!(
        verify_withdrawal(&keys(), &hex(VOUCH_HEX)),
        Err(VouchError::Malformed)
    );
    // Cut or padded to the other's length and correctly signed, the domain
    // still decides.
    let as_statement = resign(
        hex(WITHDRAWAL_HEX)[..DEVICE_VOUCH_BYTES].to_vec(),
        &service(),
    );
    assert_eq!(
        verify_vouch(&keys(), &as_statement),
        Err(VouchError::Malformed)
    );
    let mut as_withdrawal = hex(VOUCH_HEX);
    as_withdrawal.resize(DEVICE_VOUCH_WITHDRAWAL_BYTES, 1);
    let as_withdrawal = resign(as_withdrawal, &service());
    assert_eq!(
        verify_withdrawal(&keys(), &as_withdrawal),
        Err(VouchError::Malformed)
    );
}

#[test]
fn signed_records_with_nil_ids_are_refused() {
    // Statement id, then Profile and device, each zeroed and re-signed.
    for (offset, length) in [(21, 16), (37, 16), (53, 16)] {
        let mut bytes = hex(VOUCH_HEX);
        bytes[offset..offset + length].fill(0);
        let bytes = resign(bytes, &service());
        assert_eq!(
            verify_vouch(&keys(), &bytes),
            Err(VouchError::Malformed),
            "{offset}"
        );
    }
    // Withdrawal id, statement id, Profile, device.
    for (offset, length) in [(32, 16), (48, 16), (64, 16), (80, 16)] {
        let mut bytes = hex(WITHDRAWAL_HEX);
        bytes[offset..offset + length].fill(0);
        let bytes = resign(bytes, &service());
        assert_eq!(
            verify_withdrawal(&keys(), &bytes),
            Err(VouchError::Malformed),
            "{offset}"
        );
    }
}

#[test]
fn signed_records_with_zero_or_negative_times_are_refused() {
    for time in [0i64, -1, -AT, i64::MIN] {
        let mut bytes = hex(VOUCH_HEX);
        bytes[133..141].copy_from_slice(&time.to_be_bytes());
        let bytes = resign(bytes, &service());
        assert_eq!(
            verify_vouch(&keys(), &bytes),
            Err(VouchError::Malformed),
            "{time}"
        );
        let mut bytes = hex(WITHDRAWAL_HEX);
        bytes[160..168].copy_from_slice(&time.to_be_bytes());
        let bytes = resign(bytes, &service());
        assert_eq!(
            verify_withdrawal(&keys(), &bytes),
            Err(VouchError::Malformed),
            "{time}"
        );
    }
    // The positive edge is accepted, so the rule is "greater than zero".
    let mut bytes = hex(VOUCH_HEX);
    bytes[133..141].copy_from_slice(&1i64.to_be_bytes());
    assert!(verify_vouch(&keys(), &resign(bytes, &service())).is_ok());
}

#[test]
fn signed_withdrawals_with_an_unknown_reason_are_refused() {
    for reason in [0u8, 7, 0x80, 0xff] {
        let mut bytes = hex(WITHDRAWAL_HEX);
        bytes[168] = reason;
        let bytes = resign(bytes, &service());
        assert_eq!(
            verify_withdrawal(&keys(), &bytes),
            Err(VouchError::Malformed),
            "{reason}"
        );
    }
    for reason in 1..=6u8 {
        let mut bytes = hex(WITHDRAWAL_HEX);
        bytes[168] = reason;
        let verified = verify_withdrawal(&keys(), &resign(bytes, &service())).unwrap();
        assert_eq!(verified.reason().as_byte(), reason);
    }
}

#[test]
fn a_signer_outside_the_trusted_set_is_an_unknown_key() {
    let other = SigningKey::from_bytes(&[0x44; 32]);
    let keys = trusting(&[public(&other)]);
    assert_eq!(
        verify_vouch(&keys, &hex(VOUCH_HEX)),
        Err(VouchError::UnknownKey)
    );
    assert_eq!(
        verify_withdrawal(&keys, &hex(WITHDRAWAL_HEX)),
        Err(VouchError::UnknownKey)
    );
    // A record signed by, and naming, an untrusted key.
    let vouch = sign_vouch(vouch_record(&other), &other);
    assert_eq!(
        verify_vouch(&self::keys(), &vouch),
        Err(VouchError::UnknownKey)
    );
    let withdrawal = sign_withdrawal(withdrawal_record(&other), &other);
    assert_eq!(
        verify_withdrawal(&self::keys(), &withdrawal),
        Err(VouchError::UnknownKey)
    );
    // Naming the trusted key while signed by another is a bad signature.
    let mut record = vouch_record(&service());
    record.signature = other.sign(&record.signing_bytes().unwrap()).to_bytes();
    assert_eq!(
        verify_vouch(&self::keys(), &record.encode().unwrap()),
        Err(VouchError::Signature)
    );
}

#[test]
fn a_distrusted_key_loses_its_statements_but_keeps_its_withdrawals() {
    let distrusted = VouchKeys::parse(&format!(
        r#"{{"trusted":[],"distrusted":["{SERVICE_PUBLIC_HEX}"]}}"#
    ))
    .unwrap();
    assert_eq!(
        verify_vouch(&distrusted, &hex(VOUCH_HEX)),
        Err(VouchError::DistrustedKey)
    );
    let withdrawal = verify_withdrawal(&distrusted, &hex(WITHDRAWAL_HEX)).unwrap();
    assert_eq!(withdrawal.statement_id(), DeviceVouchId([0x01; 16]));
    // Listed in both is distrusted.
    // Only reachable without `parse`, which refuses it.
    let both = VouchKeys::unchecked(&[public(&service())], &[public(&service())]);
    assert_eq!(
        verify_vouch(&both, &hex(VOUCH_HEX)),
        Err(VouchError::DistrustedKey)
    );
    assert!(verify_withdrawal(&both, &hex(WITHDRAWAL_HEX)).is_ok());
    // A forgery naming the distrusted key is a bad signature, not proof that
    // the key signed it.
    let mut forged = hex(VOUCH_HEX);
    forged[200] ^= 1;
    assert_eq!(
        verify_vouch(&distrusted, &forged),
        Err(VouchError::Signature)
    );
    let mut forged = hex(WITHDRAWAL_HEX);
    forged[230] ^= 1;
    assert_eq!(
        verify_withdrawal(&distrusted, &forged),
        Err(VouchError::Signature)
    );
}

#[test]
fn with_no_key_configured_nothing_is_accepted() {
    for bytes in [
        hex(VOUCH_HEX),
        hex(WITHDRAWAL_HEX),
        Vec::new(),
        vec![0; DEVICE_VOUCH_BYTES],
        vec![0; DEVICE_VOUCH_WITHDRAWAL_BYTES],
    ] {
        assert_eq!(
            verify_vouch(&VouchKeys::unconfigured(), &bytes),
            Err(VouchError::NoServiceKey)
        );
        assert_eq!(
            verify_withdrawal(&VouchKeys::unconfigured(), &bytes),
            Err(VouchError::NoServiceKey)
        );
    }
    assert_eq!(VouchKeys::parse(""), Ok(VouchKeys::unconfigured()));
    assert!(!VouchKeys::unconfigured().is_configured());
    assert!(keys().is_configured());
}

#[test]
fn verification_is_strict_about_weak_keys() {
    // The identity point is a weak (small-order) key. With R the identity and
    // S zero, plain Ed25519 verification accepts every message under it;
    // `verify_strict` does not. A trust root holding such a key must still
    // refuse, so this is checked with the key placed in the set directly.
    let mut identity = [0u8; 32];
    identity[0] = 1;
    let mut record = vouch_record(&service());
    record.signer = identity;
    record.signature = [0; 64];
    record.signature[0] = 1;
    let message = record.signing_bytes().unwrap();
    let lax = VerifyingKey::from_bytes(&identity).unwrap();
    assert!(
        lax.verify(&message, &Signature::from_bytes(&record.signature))
            .is_ok(),
        "the non-strict check accepts it, so this test discriminates"
    );
    assert_eq!(
        verify_vouch(&trusting(&[identity]), &record.encode().unwrap()),
        Err(VouchError::Signature)
    );
    let mut withdrawal = withdrawal_record(&service());
    withdrawal.signer = identity;
    withdrawal.signature = record.signature;
    assert_eq!(
        verify_withdrawal(&trusting(&[identity]), &withdrawal.encode().unwrap()),
        Err(VouchError::Signature)
    );
}

#[test]
fn a_withdrawal_applies_only_to_its_own_statement_profile_and_device() {
    let vouch = verify_vouch(&keys(), &hex(VOUCH_HEX)).unwrap();
    let mut variants = Vec::new();
    let mut other = withdrawal_record(&service());
    other.statement_id = DeviceVouchId([0x09; 16]);
    variants.push(("statement", other));
    let mut other = withdrawal_record(&service());
    other.profile = ProfileId::from_uuid(uuid::Uuid::from_bytes([0x09; 16]));
    variants.push(("profile", other));
    let mut other = withdrawal_record(&service());
    other.device.device[0] ^= 1;
    variants.push(("device id", other));
    let mut other = withdrawal_record(&service());
    other.device.public_key[0] ^= 1;
    variants.push(("device key", other));
    let mut other = withdrawal_record(&service());
    other.device.endpoint[0] ^= 1;
    variants.push(("endpoint", other));
    for (name, record) in variants {
        let bytes = sign_withdrawal(record, &service());
        let withdrawal = verify_withdrawal(&keys(), &bytes).unwrap();
        assert!(!vouch.is_withdrawn_by(&withdrawal), "{name}");
        assert_eq!(
            vouch.verify_withdrawal(&keys(), &bytes),
            Err(VouchError::Mismatch),
            "{name}"
        );
    }
    // The other withdrawal fields do not decide whether it applies.
    let mut other = withdrawal_record(&service());
    other.withdrawal_id = DeviceVouchWithdrawalId([0x0a; 16]);
    other.reason = WithdrawalReason::DeviceRevoked;
    other.withdrawn_at_millis = 1;
    let withdrawal = verify_withdrawal(&keys(), &sign_withdrawal(other, &service())).unwrap();
    assert!(vouch.is_withdrawn_by(&withdrawal));
}

#[test]
fn a_retired_key_still_verifies_beside_the_current_one() {
    let current = SigningKey::from_bytes(&[0x55; 32]);
    let keys = trusting(&[public(&service()), public(&current)]);
    assert!(verify_vouch(&keys, &hex(VOUCH_HEX)).is_ok());
    let fresh = sign_vouch(vouch_record(&current), &current);
    assert!(verify_vouch(&keys, &fresh).is_ok());
}

fn key_hex(seed: u8) -> String {
    to_hex(&public(&SigningKey::from_bytes(&[seed; 32])))
}

#[test]
fn parse_reads_trusted_and_distrusted_keys() {
    let text = format!(
        r#"{{"trusted":["{}","{}"],"distrusted":["{}"]}}"#,
        key_hex(1),
        key_hex(2),
        key_hex(3)
    );
    let parsed = VouchKeys::parse(&text).unwrap();
    let key = |seed: u8| public(&SigningKey::from_bytes(&[seed; 32]));
    assert_eq!(parsed, VouchKeys::unchecked(&[key(1), key(2)], &[key(3)]));
    let text = format!(r#"{{"trusted":["{}"]}}"#, key_hex(1));
    assert_eq!(
        VouchKeys::parse(&text).unwrap(),
        VouchKeys::unchecked(&[key(1)], &[])
    );
    let text = format!(r#"{{"trusted":[],"distrusted":["{}"]}}"#, key_hex(1));
    assert!(VouchKeys::parse(&text).is_ok());
    // Sixteen in all is the limit, not one fewer.
    let keys: Vec<String> = (1..=16)
        .map(|seed| format!("\"{}\"", key_hex(seed)))
        .collect();
    let text = format!(r#"{{"trusted":[{}]}}"#, keys.join(","));
    assert!(VouchKeys::parse(&text).is_ok());
}

#[test]
fn parse_refuses_malformed_ambiguous_and_oversized_configuration() {
    let good = key_hex(1);
    let mut invalid_point = None;
    for byte in 0..=u8::MAX {
        if VerifyingKey::from_bytes(&[byte; 32]).is_err() {
            invalid_point = Some(to_hex(&[byte; 32]));
            break;
        }
    }
    let invalid_point = invalid_point.expect("some repeated byte is not a curve point");
    let mut weak = [0u8; 32];
    weak[0] = 1;
    let weak = to_hex(&weak);
    let cases: Vec<(String, VouchKeysError)> = vec![
        ("not json".into(), VouchKeysError::Malformed),
        (" ".into(), VouchKeysError::Malformed),
        ("null".into(), VouchKeysError::Malformed),
        (format!(r#"["{good}"]"#), VouchKeysError::Malformed),
        (r#"{"distrusted":[]}"#.into(), VouchKeysError::Malformed),
        (
            format!(r#"{{"trusted":["{good}"],"retired":[]}}"#),
            VouchKeysError::Malformed,
        ),
        (r#"{"trusted":"abc"}"#.into(), VouchKeysError::Malformed),
        (r#"{"trusted":[1]}"#.into(), VouchKeysError::Malformed),
        (
            format!(r#"{{"trusted":["{}"]}}"#, good.to_uppercase()),
            VouchKeysError::InvalidKey,
        ),
        (
            format!(r#"{{"trusted":["{}"]}}"#, &good[..62]),
            VouchKeysError::InvalidKey,
        ),
        (
            format!(r#"{{"trusted":["{good}00"]}}"#),
            VouchKeysError::InvalidKey,
        ),
        (
            format!(r#"{{"trusted":["{}zz"]}}"#, &good[..62]),
            VouchKeysError::InvalidKey,
        ),
        (
            format!(r#"{{"trusted":["{invalid_point}"]}}"#),
            VouchKeysError::InvalidKey,
        ),
        (
            format!(r#"{{"trusted":["{weak}"]}}"#),
            VouchKeysError::InvalidKey,
        ),
        (
            format!(r#"{{"trusted":["{good}","{good}"]}}"#),
            VouchKeysError::Duplicate,
        ),
        (
            format!(
                r#"{{"trusted":["{}"],"distrusted":["{good}","{good}"]}}"#,
                key_hex(2)
            ),
            VouchKeysError::Duplicate,
        ),
        (
            format!(r#"{{"trusted":["{good}"],"distrusted":["{good}"]}}"#),
            VouchKeysError::TrustedAndDistrusted,
        ),
        (r#"{"trusted":[]}"#.into(), VouchKeysError::Empty),
        (
            r#"{"trusted":[],"distrusted":[]}"#.into(),
            VouchKeysError::Empty,
        ),
    ];
    for (text, expected) in cases {
        assert_eq!(VouchKeys::parse(&text), Err(expected), "{text}");
    }
    // Seventeen keys, however they are split between the two lists.
    let keys: Vec<String> = (1..=17)
        .map(|seed| format!("\"{}\"", key_hex(seed)))
        .collect();
    let text = format!(r#"{{"trusted":[{}]}}"#, keys.join(","));
    assert_eq!(VouchKeys::parse(&text), Err(VouchKeysError::TooMany));
    let text = format!(
        r#"{{"trusted":[{}],"distrusted":[{}]}}"#,
        keys[..9].join(","),
        keys[9..].join(",")
    );
    assert_eq!(VouchKeys::parse(&text), Err(VouchKeysError::TooMany));
    // Text longer than the bound is refused before it is parsed.
    let long = format!(
        r#"{{"trusted":["{good}"]}}{}"#,
        " ".repeat(MAX_VOUCH_KEYS_TEXT_BYTES)
    );
    assert_eq!(VouchKeys::parse(&long), Err(VouchKeysError::Malformed));
}

fn trusted_text(key: &[u8; 32]) -> String {
    format!(r#"{{"trusted":["{}"]}}"#, to_hex(key))
}

#[test]
fn parse_refuses_torsioned_and_non_canonical_keys() {
    // A real key plus the point of order two, (0, -1): not small order, so
    // `is_weak` passes it, but it has a torsion component.
    let real = SigningKey::from_bytes(&[0x11; 32]).verifying_key();
    let mut order_two = [0xffu8; 32];
    order_two[0] = 0xec;
    order_two[31] = 0x7f;
    let order_two = VerifyingKey::from_bytes(&order_two).unwrap();
    assert!(order_two.is_weak());
    let torsioned = (real.to_edwards() + order_two.to_edwards())
        .compress()
        .to_bytes();
    let torsioned_key = VerifyingKey::from_bytes(&torsioned).unwrap();
    assert!(
        !torsioned_key.is_weak(),
        "only the torsion check refuses it"
    );
    assert!(!torsioned_key.to_edwards().is_torsion_free());
    assert_eq!(
        VouchKeys::parse(&trusted_text(&torsioned)),
        Err(VouchKeysError::InvalidKey)
    );
    assert!(VouchKeys::parse(&trusted_text(&real.to_bytes())).is_ok());

    // Non-canonical encodings: y + p for a small y still fits in 255 bits and
    // decompresses to the same point as y. Computed independently (Python
    // field arithmetic): every such point with y < 19 is either small order
    // or torsioned, so the canonical check cannot be isolated from the other
    // two by a test; it is checked here as part of the refusal and kept as
    // defence in depth.
    let mut found = 0;
    for y in 0u8..19 {
        for sign in [0u8, 0x80] {
            let mut encoding = [0xffu8; 32];
            encoding[0] = 0xed + y;
            encoding[31] = 0x7f | sign;
            let Ok(key) = VerifyingKey::from_bytes(&encoding) else {
                continue;
            };
            found += 1;
            assert_ne!(key.to_edwards().compress().to_bytes(), encoding);
            assert_eq!(
                VouchKeys::parse(&trusted_text(&encoding)),
                Err(VouchKeysError::InvalidKey),
                "y = p + {y}, sign {sign}"
            );
        }
    }
    assert!(found > 0, "dalek decompresses some non-canonical encodings");
}
