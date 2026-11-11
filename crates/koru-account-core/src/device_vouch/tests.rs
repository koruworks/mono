// SPDX-License-Identifier: MPL-2.0

use super::*;

fn statement() -> DeviceVouchV1 {
    DeviceVouchV1 {
        statement_id: DeviceVouchId([0x01; 16]),
        profile: ProfileId::parse("30000000-0000-4000-8000-000000000003").unwrap(),
        device: VouchedDevice {
            device: *uuid::Uuid::parse_str("20000000-0000-4000-8000-000000000002")
                .unwrap()
                .as_bytes(),
            public_key: [0x05; 32],
            endpoint: [0x33; 32],
        },
        issued_at_millis: 10,
        signer: [0x06; 32],
        signature: [0x07; 64],
    }
}

fn record() -> DeviceVouchWithdrawalRecord {
    DeviceVouchWithdrawalRecord {
        withdrawal_id: DeviceVouchWithdrawalId([0x02; 16]),
        statement: statement(),
        withdrawn_at_millis: 20,
        reason: WithdrawalReason::DeviceRevoked,
        sealed: None,
    }
}

fn signed() -> DeviceVouchWithdrawalV1 {
    let statement = statement();
    DeviceVouchWithdrawalV1 {
        withdrawal_id: DeviceVouchWithdrawalId([0x02; 16]),
        statement_id: statement.statement_id,
        profile: statement.profile,
        device: statement.device,
        withdrawn_at_millis: 20,
        reason: WithdrawalReason::DeviceRevoked,
        signer: [0x08; 32],
        signature: [0x09; 64],
    }
}

#[test]
fn a_seal_must_be_the_decided_withdrawal_field_for_field() {
    assert!(record().is_sealed_by(&signed()));
    let mut variants = Vec::new();
    let mut other = signed();
    other.withdrawal_id = DeviceVouchWithdrawalId([0x0a; 16]);
    variants.push(other);
    let mut other = signed();
    other.statement_id = DeviceVouchId([0x0a; 16]);
    variants.push(other);
    let mut other = signed();
    other.profile = ProfileId::parse("30000000-0000-4000-8000-00000000000a").unwrap();
    variants.push(other);
    let mut other = signed();
    other.device.endpoint[0] ^= 1;
    variants.push(other);
    let mut other = signed();
    other.withdrawn_at_millis = 21;
    variants.push(other);
    let mut other = signed();
    other.reason = WithdrawalReason::OwnerWithdrew;
    variants.push(other);
    for (index, variant) in variants.iter().enumerate() {
        assert!(!record().is_sealed_by(variant), "{index}");
    }
}

/// A statement signed for real, so the verifier can make the `VerifiedVouch`
/// a commit takes.
fn verified() -> VerifiedVouch {
    let key = koru_device::DeviceSigningKey::from_secret_bytes([0x11; 32]);
    let mut record = statement();
    record.signer = *key.public_key().as_bytes();
    record.signature = *key
        .sign_message(&record.signing_bytes().unwrap())
        .as_bytes();
    let keys = koru_device::vouch::VouchKeys::parse(&format!(
        r#"{{"trusted":["{}"]}}"#,
        key.public_key().to_storage()
    ))
    .unwrap();
    koru_device::vouch::verify_vouch(&keys, &record.encode().unwrap()).unwrap()
}

#[test]
fn the_issue_day_is_the_start_of_the_utc_day() {
    assert_eq!(device_vouch_issue_day(1_700_000_000_000), 1_699_920_000_000);
    assert_eq!(device_vouch_issue_day(1_699_920_000_000), 1_699_920_000_000);
    assert_eq!(
        device_vouch_issue_day(1_699_920_000_000 - 1),
        1_699_833_600_000
    );
    assert_eq!(device_vouch_issue_day(86_400_000), 86_400_000);
}

#[test]
fn the_committed_device_is_the_statement_device() {
    let commit = CommitDeviceVouch {
        caller: DeviceVouchCaller {
            koru_identity_id: "10000000-0000-4000-8000-000000000001".parse().unwrap(),
            authenticated_by: "10000000-0000-4000-8000-000000000009".parse().unwrap(),
            session_id: "10000000-0000-4000-8000-000000000008".parse().unwrap(),
            now_millis: 1,
        },
        statement: verified(),
    };
    assert_eq!(
        commit.device_id(),
        DeviceId::parse("20000000-0000-4000-8000-000000000002").unwrap()
    );
    let debug = format!("{commit:?}");
    assert_eq!(debug, "CommitDeviceVouch(<redacted>)");
    assert_eq!(
        DeviceVouchIssue::Live(statement()).statement(),
        &statement()
    );
    assert_eq!(
        record().cursor(),
        DeviceVouchWithdrawalCursor {
            withdrawn_at_millis: 20,
            withdrawal_id: DeviceVouchWithdrawalId([0x02; 16]),
        }
    );
}
