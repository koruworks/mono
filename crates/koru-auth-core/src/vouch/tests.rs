// SPDX-License-Identifier: MPL-2.0

use super::*;

fn statement() -> DeviceVouchV1 {
    DeviceVouchV1 {
        statement_id: DeviceVouchId([0x01; 16]),
        profile: ProfileId::from_uuid(uuid::Uuid::from_bytes([0x03; 16])),
        device: VouchedDevice {
            device: [0x04; 16],
            public_key: [0x05; 32],
            endpoint: [0x33; 32],
        },
        issued_at_millis: 1_700_000_000_000,
        signer: [0x06; 32],
        signature: [0x07; 64],
    }
}

fn withdrawal() -> DeviceVouchWithdrawalV1 {
    let statement = statement();
    DeviceVouchWithdrawalV1 {
        withdrawal_id: DeviceVouchWithdrawalId([0x02; 16]),
        statement_id: statement.statement_id,
        profile: statement.profile,
        device: statement.device,
        withdrawn_at_millis: 1_700_000_000_000,
        reason: WithdrawalReason::OwnerWithdrew,
        signer: [0x06; 32],
        signature: [0x07; 64],
    }
}

/// The layout written out by hand from the brief's table, offset by offset,
/// rather than through the encoder it checks.
fn statement_by_table() -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"koru:device-vouch:v1\0"); // 0, 21
    bytes.extend_from_slice(&[0x01; 16]); // 21, 16 statement
    bytes.extend_from_slice(&[0x03; 16]); // 37, 16 Profile
    bytes.extend_from_slice(&[0x04; 16]); // 53, 16 device
    bytes.extend_from_slice(&[0x05; 32]); // 69, 32 device key
    bytes.extend_from_slice(&[0x33; 32]); // 101, 32 endpoint
    bytes.extend_from_slice(&1_700_000_000_000i64.to_be_bytes()); // 133, 8
    bytes.extend_from_slice(&[0x06; 32]); // 141, 32 signer
    bytes.extend_from_slice(&[0x07; 64]); // 173, 64 signature
    bytes
}

fn withdrawal_by_table() -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"koru:device-vouch-withdrawal:v1\0"); // 0, 32
    bytes.extend_from_slice(&[0x02; 16]); // 32, 16 withdrawal
    bytes.extend_from_slice(&[0x01; 16]); // 48, 16 statement
    bytes.extend_from_slice(&[0x03; 16]); // 64, 16 Profile
    bytes.extend_from_slice(&[0x04; 16]); // 80, device id
    bytes.extend_from_slice(&[0x05; 32]); //     device key
    bytes.extend_from_slice(&[0x33; 32]); //     endpoint
    bytes.extend_from_slice(&1_700_000_000_000i64.to_be_bytes()); // 160, 8
    bytes.push(1); // 168, 1 reason
    bytes.extend_from_slice(&[0x06; 32]); // 169, 32 signer
    bytes.extend_from_slice(&[0x07; 64]); // 201, 64 signature
    bytes
}

#[test]
fn sizes_and_domains_are_the_frozen_ones() {
    assert_eq!(DEVICE_VOUCH_DOMAIN.len(), 21);
    assert_eq!(DEVICE_VOUCH_WITHDRAWAL_DOMAIN.len(), 32);
    assert_eq!(DEVICE_VOUCH_BYTES, 237);
    assert_eq!(DEVICE_VOUCH_WITHDRAWAL_BYTES, 265);
    assert_eq!(DEVICE_VOUCH_SIGNING_BYTES, 173);
    assert_eq!(DEVICE_VOUCH_WITHDRAWAL_SIGNING_BYTES, 201);
    assert_eq!(statement_by_table().len(), DEVICE_VOUCH_BYTES);
    assert_eq!(withdrawal_by_table().len(), DEVICE_VOUCH_WITHDRAWAL_BYTES);
}

#[test]
fn statement_encodes_exactly_the_table_and_round_trips() {
    let record = statement();
    let encoded = record.encode().unwrap();
    assert_eq!(encoded.as_slice(), statement_by_table().as_slice());
    assert_eq!(
        record.signing_bytes().unwrap().as_slice(),
        &statement_by_table()[..173]
    );
    assert_eq!(DeviceVouchV1::decode(&encoded).unwrap(), record);
}

#[test]
fn withdrawal_encodes_exactly_the_table_and_round_trips() {
    let record = withdrawal();
    let encoded = record.encode().unwrap();
    assert_eq!(encoded.as_slice(), withdrawal_by_table().as_slice());
    assert_eq!(
        record.signing_bytes().unwrap().as_slice(),
        &withdrawal_by_table()[..201]
    );
    assert_eq!(DeviceVouchWithdrawalV1::decode(&encoded).unwrap(), record);
}

#[test]
fn signing_bytes_do_not_depend_on_the_signature() {
    let mut record = statement();
    let before = record.signing_bytes().unwrap();
    record.signature = [0xee; 64];
    assert_eq!(record.signing_bytes().unwrap(), before);
    let mut record = withdrawal();
    let before = record.signing_bytes().unwrap();
    record.signature = [0xee; 64];
    assert_eq!(record.signing_bytes().unwrap(), before);
}

#[test]
fn every_length_but_the_exact_one_is_refused() {
    let statement = statement_by_table();
    let withdrawal = withdrawal_by_table();
    for length in 0..=300 {
        let mut bytes = statement.clone();
        bytes.resize(length, 0x07);
        if length != DEVICE_VOUCH_BYTES {
            assert_eq!(
                DeviceVouchV1::decode(&bytes),
                Err(VouchCodecError::Length),
                "{length}"
            );
        }
        let mut bytes = withdrawal.clone();
        bytes.resize(length, 0x07);
        if length != DEVICE_VOUCH_WITHDRAWAL_BYTES {
            assert_eq!(
                DeviceVouchWithdrawalV1::decode(&bytes),
                Err(VouchCodecError::Length),
                "{length}"
            );
        }
    }
}

#[test]
fn one_record_cannot_be_read_as_the_other() {
    assert_eq!(
        DeviceVouchV1::decode(&withdrawal_by_table()),
        Err(VouchCodecError::Length)
    );
    assert_eq!(
        DeviceVouchWithdrawalV1::decode(&statement_by_table()),
        Err(VouchCodecError::Length)
    );
    // Even at the other's length, the domain decides.
    let mut padded = withdrawal_by_table();
    padded.truncate(DEVICE_VOUCH_BYTES);
    assert_eq!(DeviceVouchV1::decode(&padded), Err(VouchCodecError::Domain));
    let mut padded = statement_by_table();
    padded.resize(DEVICE_VOUCH_WITHDRAWAL_BYTES, 0);
    assert_eq!(
        DeviceVouchWithdrawalV1::decode(&padded),
        Err(VouchCodecError::Domain)
    );
}

#[test]
fn every_domain_byte_is_checked() {
    for index in 0..21 {
        let mut bytes = statement_by_table();
        bytes[index] ^= 0x20;
        assert_eq!(
            DeviceVouchV1::decode(&bytes),
            Err(VouchCodecError::Domain),
            "{index}"
        );
    }
    for index in 0..32 {
        let mut bytes = withdrawal_by_table();
        bytes[index] ^= 0x20;
        assert_eq!(
            DeviceVouchWithdrawalV1::decode(&bytes),
            Err(VouchCodecError::Domain),
            "{index}"
        );
    }
}

#[test]
fn nil_ids_are_refused_by_decode_encode_and_signing() {
    // (offset, length) of each id in the statement: statement, Profile, device.
    for (offset, length) in [(21, 16), (37, 16), (53, 16)] {
        let mut bytes = statement_by_table();
        bytes[offset..offset + length].fill(0);
        assert_eq!(
            DeviceVouchV1::decode(&bytes),
            Err(VouchCodecError::NilId),
            "{offset}"
        );
    }
    // Withdrawal, statement, Profile, device.
    for (offset, length) in [(32, 16), (48, 16), (64, 16), (80, 16)] {
        let mut bytes = withdrawal_by_table();
        bytes[offset..offset + length].fill(0);
        assert_eq!(
            DeviceVouchWithdrawalV1::decode(&bytes),
            Err(VouchCodecError::NilId),
            "{offset}"
        );
    }
    let mut record = statement();
    record.statement_id = DeviceVouchId([0; 16]);
    assert_eq!(record.encode(), Err(VouchCodecError::NilId));
    assert_eq!(record.signing_bytes(), Err(VouchCodecError::NilId));
    let mut record = withdrawal();
    record.withdrawal_id = DeviceVouchWithdrawalId([0; 16]);
    assert_eq!(record.encode(), Err(VouchCodecError::NilId));
    assert_eq!(record.signing_bytes(), Err(VouchCodecError::NilId));
    // A single non-zero byte is enough: only all-zero is nil.
    let mut bytes = statement_by_table();
    bytes[21..37].fill(0);
    bytes[36] = 1;
    assert!(DeviceVouchV1::decode(&bytes).is_ok());
}

#[test]
fn zero_and_negative_times_are_refused() {
    for time in [0i64, -1, i64::MIN] {
        let mut bytes = statement_by_table();
        bytes[133..141].copy_from_slice(&time.to_be_bytes());
        assert_eq!(
            DeviceVouchV1::decode(&bytes),
            Err(VouchCodecError::Time),
            "{time}"
        );
        let mut bytes = withdrawal_by_table();
        bytes[160..168].copy_from_slice(&time.to_be_bytes());
        assert_eq!(
            DeviceVouchWithdrawalV1::decode(&bytes),
            Err(VouchCodecError::Time),
            "{time}"
        );
        let mut record = statement();
        record.issued_at_millis = time;
        assert_eq!(record.encode(), Err(VouchCodecError::Time));
        let mut record = withdrawal();
        record.withdrawn_at_millis = time;
        assert_eq!(record.encode(), Err(VouchCodecError::Time));
    }
    let mut bytes = statement_by_table();
    bytes[133..141].copy_from_slice(&1i64.to_be_bytes());
    assert_eq!(DeviceVouchV1::decode(&bytes).unwrap().issued_at_millis, 1);
    bytes[133..141].copy_from_slice(&i64::MAX.to_be_bytes());
    assert_eq!(
        DeviceVouchV1::decode(&bytes).unwrap().issued_at_millis,
        i64::MAX
    );
}

#[test]
fn only_the_six_reasons_decode() {
    for byte in 0..=u8::MAX {
        let mut bytes = withdrawal_by_table();
        bytes[168] = byte;
        let decoded = DeviceVouchWithdrawalV1::decode(&bytes);
        match byte {
            1..=6 => {
                let reason = decoded.unwrap().reason;
                assert_eq!(reason.as_byte(), byte);
                assert_eq!(WithdrawalReason::from_byte(byte), Ok(reason));
            }
            _ => assert_eq!(decoded, Err(VouchCodecError::Reason), "{byte}"),
        }
    }
    for (reason, byte) in [
        (WithdrawalReason::OwnerWithdrew, 1),
        (WithdrawalReason::DeviceRevoked, 2),
        (WithdrawalReason::ProfileDeleted, 3),
        (WithdrawalReason::ProfileLeftCloud, 4),
        (WithdrawalReason::AccountErased, 5),
        (WithdrawalReason::KeyDistrusted, 6),
    ] {
        assert_eq!(reason.as_byte(), byte);
    }
}

#[test]
fn a_withdrawal_names_only_its_own_statement_profile_and_device() {
    let statement = statement();
    let withdrawal = withdrawal();
    assert!(withdrawal.names(&statement));
    let mut other = withdrawal;
    other.statement_id = DeviceVouchId([0x09; 16]);
    assert!(!other.names(&statement));
    let mut other = withdrawal;
    other.profile = ProfileId::from_uuid(uuid::Uuid::from_bytes([0x09; 16]));
    assert!(!other.names(&statement));
    for field in 0..3 {
        let mut other = withdrawal;
        match field {
            0 => other.device.device[15] ^= 1,
            1 => other.device.public_key[0] ^= 1,
            _ => other.device.endpoint[31] ^= 1,
        }
        assert!(!other.names(&statement), "{field}");
    }
}
