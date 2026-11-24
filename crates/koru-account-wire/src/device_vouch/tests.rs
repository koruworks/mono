// SPDX-License-Identifier: MPL-2.0

use koru_account_core::ProfileId;
use koru_device::vouch::{DeviceVouchWithdrawalId, VouchedDevice, WithdrawalReason};

use super::*;
use crate::{Access, Method, RequestLocation, RouteId, route_by_id, route_for};

fn statement() -> DeviceVouchV1 {
    DeviceVouchV1 {
        statement_id: DeviceVouchId([0x01; 16]),
        profile: ProfileId::parse("30000000-0000-4000-8000-000000000003").unwrap(),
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
        withdrawn_at_millis: 1_700_000_000_001,
        reason: WithdrawalReason::DeviceRevoked,
        signer: [0x06; 32],
        signature: [0x07; 64],
    }
}

fn text(bytes: &[u8]) -> serde_json::Value {
    serde_json::Value::String(URL_SAFE_NO_PAD.encode(bytes))
}

#[test]
fn signed_records_travel_as_their_exact_bytes() {
    let signed = SignedDeviceVouchV1::new(statement()).unwrap();
    let value = serde_json::to_value(signed).unwrap();
    assert_eq!(value, text(&statement().encode().unwrap()));
    assert_eq!(value.as_str().unwrap().len(), 316);
    assert_eq!(
        serde_json::from_value::<SignedDeviceVouchV1>(value).unwrap(),
        signed
    );
    assert_eq!(signed.to_bytes(), statement().encode().unwrap());

    let signed = SignedDeviceVouchWithdrawalV1::new(withdrawal()).unwrap();
    let value = serde_json::to_value(signed).unwrap();
    assert_eq!(value, text(&withdrawal().encode().unwrap()));
    assert_eq!(value.as_str().unwrap().len(), 354);
    assert_eq!(
        serde_json::from_value::<SignedDeviceVouchWithdrawalV1>(value).unwrap(),
        signed
    );
}

#[test]
fn only_one_canonical_encoding_of_one_well_formed_record_is_read() {
    let good = URL_SAFE_NO_PAD.encode(statement().encode().unwrap());
    let mut nil = statement().encode().unwrap();
    nil[21..37].fill(0);
    let withdrawal_text = URL_SAFE_NO_PAD.encode(withdrawal().encode().unwrap());
    // 237 bytes is a whole number of 3-byte groups, so there are no spare
    // bits; standard-alphabet characters are not base64url.
    let mut plus = good.clone();
    plus.replace_range(0..1, "+");
    let mut slash = good.clone();
    slash.replace_range(1..2, "/");
    for invalid in [
        String::new(),
        good[..315].to_owned(),
        format!("{good}A"),
        format!("{good}="),
        plus,
        slash,
        URL_SAFE_NO_PAD.encode(nil),
        withdrawal_text.clone(),
        withdrawal_text[..316].to_owned(),
    ] {
        assert!(
            serde_json::from_value::<SignedDeviceVouchV1>(serde_json::Value::String(
                invalid.clone()
            ))
            .is_err(),
            "{invalid}"
        );
    }
    // A withdrawal's text has a final group of two characters; changing the
    // unused low bits of its last one is a second spelling of the same bytes.
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut second_spelling = withdrawal_text.clone().into_bytes();
    let last = second_spelling.last_mut().unwrap();
    let index = ALPHABET.iter().position(|digit| digit == last).unwrap();
    // The last character's low four bits carry nothing; flip the lowest.
    *last = ALPHABET[index ^ 1];
    let second_spelling = String::from_utf8(second_spelling).unwrap();
    assert_ne!(second_spelling, withdrawal_text);
    for invalid in [
        good.clone(),
        format!("{withdrawal_text}="),
        second_spelling,
        withdrawal_text[..353].to_owned(),
    ] {
        assert!(
            serde_json::from_value::<SignedDeviceVouchWithdrawalV1>(serde_json::Value::String(
                invalid.clone()
            ))
            .is_err(),
            "{invalid}"
        );
    }
    let mut bad_reason = withdrawal().encode().unwrap();
    bad_reason[168] = 9;
    assert!(serde_json::from_value::<SignedDeviceVouchWithdrawalV1>(text(&bad_reason)).is_err());
    assert!(serde_json::from_value::<SignedDeviceVouchV1>(serde_json::json!(42)).is_err());
}

#[test]
fn a_record_that_would_not_encode_cannot_be_wrapped() {
    let mut record = statement();
    record.issued_at_millis = 0;
    assert!(SignedDeviceVouchV1::new(record).is_none());
    let mut record = withdrawal();
    record.withdrawal_id = DeviceVouchWithdrawalId([0; 16]);
    assert!(SignedDeviceVouchWithdrawalV1::new(record).is_none());
}

#[test]
fn statement_ids_are_lowercase_hex_and_never_nil() {
    let id = DeviceVouchStatementIdV1::new(DeviceVouchId([0xab; 16])).unwrap();
    assert_eq!(
        serde_json::to_value(id).unwrap(),
        serde_json::json!("abababababababababababababababab")
    );
    assert_eq!(
        serde_json::from_value::<DeviceVouchStatementIdV1>(serde_json::json!(
            "abababababababababababababababab"
        ))
        .unwrap(),
        id
    );
    assert!(DeviceVouchStatementIdV1::new(DeviceVouchId([0; 16])).is_none());
    for invalid in [
        "",
        "00000000000000000000000000000000",
        "ABABABABABABABABABABABABABABABAB",
        "abababababababababababababababa",
        "ababababababababababababababababab",
        "abababababababababababababababzz",
        "30000000-0000-4000-8000-000000000003",
    ] {
        assert!(
            DeviceVouchStatementIdV1::parse(invalid).is_none(),
            "{invalid}"
        );
        assert!(
            serde_json::from_value::<DeviceVouchStatementIdV1>(serde_json::json!(invalid)).is_err(),
            "{invalid}"
        );
    }
}

#[test]
fn the_list_cursor_names_a_record_by_kind_and_id_and_is_strict() {
    let id = DeviceVouchWithdrawalIdV1::new(DeviceVouchWithdrawalId([0x02; 16])).unwrap();
    assert_eq!(id.to_text(), "02020202020202020202020202020202");
    assert_eq!(DeviceVouchWithdrawalIdV1::parse(&id.to_text()), Some(id));
    assert!(DeviceVouchWithdrawalIdV1::new(DeviceVouchWithdrawalId([0; 16])).is_none());
    assert!(DeviceVouchWithdrawalIdV1::parse("00000000000000000000000000000000").is_none());
    let mut nil_id = withdrawal();
    nil_id.withdrawal_id = DeviceVouchWithdrawalId([0; 16]);
    assert!(DeviceVouchListCursorV1::after_withdrawal(&nil_id).is_none());

    let by_statement = DeviceVouchListCursorV1::after_statement(&statement()).unwrap();
    assert_eq!(
        serde_json::to_value(by_statement).unwrap(),
        serde_json::json!({"kind": "statement", "statement_id": "01010101010101010101010101010101"})
    );
    assert_eq!(
        by_statement.query_values(),
        ("statement", "01010101010101010101010101010101".to_owned())
    );
    let by_withdrawal = DeviceVouchListCursorV1::after_withdrawal(&withdrawal()).unwrap();
    assert_eq!(
        serde_json::to_value(by_withdrawal).unwrap(),
        serde_json::json!({"kind": "withdrawal", "withdrawal_id": "02020202020202020202020202020202"})
    );
    assert_eq!(
        by_withdrawal.query_values(),
        ("withdrawal", "02020202020202020202020202020202".to_owned())
    );
    for invalid in [
        serde_json::json!({"kind": "withdrawal"}),
        serde_json::json!({"withdrawal_id": "02020202020202020202020202020202"}),
        serde_json::json!({"kind": "withdrawal", "withdrawal_id": "0202"}),
        serde_json::json!({"kind": "statement", "withdrawal_id": "02020202020202020202020202020202"}),
        serde_json::json!({"kind": "other", "withdrawal_id": "02020202020202020202020202020202"}),
        // A cursor reveals no time.
        serde_json::json!({
            "kind": "withdrawal",
            "withdrawal_id": "02020202020202020202020202020202",
            "withdrawn_at_millis": 1
        }),
    ] {
        assert!(
            serde_json::from_value::<DeviceVouchListCursorV1>(invalid.clone()).is_err(),
            "{invalid}"
        );
    }
}

#[test]
fn requests_and_responses_round_trip_and_are_strict() {
    let statement = SignedDeviceVouchV1::new(statement()).unwrap();
    let withdrawal = SignedDeviceVouchWithdrawalV1::new(withdrawal()).unwrap();
    let id = DeviceVouchStatementIdV1::new(DeviceVouchId([0x01; 16])).unwrap();
    fn round_trip<T>(value: T) -> serde_json::Value
    where
        T: Serialize + serde::de::DeserializeOwned + PartialEq + fmt::Debug,
    {
        let json = serde_json::to_value(&value).unwrap();
        assert_eq!(serde_json::from_value::<T>(json.clone()).unwrap(), value);
        json
    }
    assert_eq!(
        round_trip(IssueDeviceVouchRequestV1 { version: Version1 }),
        serde_json::json!({"version": 1})
    );
    round_trip(DeviceVouchResponseV1 {
        version: Version1,
        statement,
    });
    let cursor = DeviceVouchListCursorV1::after_withdrawal(withdrawal.record()).unwrap();
    let last_page = round_trip(DeviceVouchListResponseV1 {
        version: Version1,
        statements: vec![statement],
        withdrawals: vec![withdrawal],
        next: None,
    });
    // The last page says so explicitly.
    assert_eq!(last_page["next"], serde_json::Value::Null);
    let page = round_trip(DeviceVouchListResponseV1 {
        version: Version1,
        statements: vec![statement],
        withdrawals: vec![withdrawal],
        next: Some(cursor),
    });
    assert_eq!(
        page["next"],
        serde_json::json!({
            "kind": "withdrawal",
            "withdrawal_id": "02020202020202020202020202020202"
        })
    );
    assert_eq!(
        round_trip(WithdrawDeviceVouchRequestV1 {
            version: Version1,
            statement_id: id,
        }),
        serde_json::json!({"version": 1, "statement_id": "01010101010101010101010101010101"})
    );
    let still_live = round_trip(DeviceVouchWithdrawalResponseV1 {
        version: Version1,
        withdrawal,
        live_statement_id: DeviceVouchStatementIdV1::new(DeviceVouchId([0x09; 16])),
    });
    assert_eq!(
        still_live["live_statement_id"],
        serde_json::json!("09090909090909090909090909090909")
    );
    let gone = round_trip(DeviceVouchWithdrawalResponseV1 {
        version: Version1,
        withdrawal,
        live_statement_id: None,
    });
    assert_eq!(gone["live_statement_id"], serde_json::Value::Null);
    assert_eq!(
        round_trip(RevokeDeviceRequestV1 { version: Version1 }),
        serde_json::json!({"version": 1})
    );
    // The two flags travel independently.
    for (truncated, pending_signature) in [(true, false), (false, true), (true, true)] {
        let revoked = round_trip(RevokeDeviceResponseV1 {
            version: Version1,
            revoked_at_millis: 5,
            withdrawals: vec![withdrawal],
            truncated,
            pending_signature,
        });
        assert_eq!(revoked["truncated"], serde_json::json!(truncated));
        assert_eq!(
            revoked["pending_signature"],
            serde_json::json!(pending_signature)
        );
    }
    assert!(
        serde_json::from_value::<RevokeDeviceResponseV1>(serde_json::json!({
            "version": 1, "revoked_at_millis": 5, "withdrawals": [], "truncated": false
        }))
        .is_err(),
        "pending_signature is required"
    );

    // No body may name the account, the device or another Profile, and an
    // unknown version is refused.
    for invalid in [
        serde_json::json!({"version": 2}),
        serde_json::json!({"version": 1, "device_id": "20000000-0000-4000-8000-000000000002"}),
        serde_json::json!({"version": 1, "profile_id": "30000000-0000-4000-8000-000000000003"}),
        serde_json::json!({}),
    ] {
        assert!(serde_json::from_value::<IssueDeviceVouchRequestV1>(invalid.clone()).is_err());
        assert!(serde_json::from_value::<RevokeDeviceRequestV1>(invalid).is_err());
    }
    assert!(
        serde_json::from_value::<WithdrawDeviceVouchRequestV1>(serde_json::json!({
            "version": 1,
            "statement_id": "01010101010101010101010101010101",
            "account_id": "10000000-0000-4000-8000-000000000001"
        }))
        .is_err()
    );
    let mut response = serde_json::to_value(DeviceVouchResponseV1 {
        version: Version1,
        statement,
    })
    .unwrap();
    response["account_id"] = serde_json::json!("leak");
    assert!(serde_json::from_value::<DeviceVouchResponseV1>(response).is_err());
}

#[test]
fn lists_are_bounded_when_read() {
    let statement = SignedDeviceVouchV1::new(statement()).unwrap();
    let withdrawal = SignedDeviceVouchWithdrawalV1::new(withdrawal()).unwrap();
    let at_limit = DeviceVouchListResponseV1 {
        version: Version1,
        statements: vec![statement; MAX_DEVICE_VOUCH_LIST_ENTRIES],
        withdrawals: vec![withdrawal; MAX_DEVICE_VOUCH_LIST_ENTRIES],
        next: DeviceVouchListCursorV1::after_withdrawal(withdrawal.record()),
    };
    let json = serde_json::to_vec(&at_limit).unwrap();
    assert!(json.len() < crate::MAX_RESPONSE_BODY_BYTES);
    assert!(serde_json::from_slice::<DeviceVouchListResponseV1>(&json).is_ok());
    for over in [
        DeviceVouchListResponseV1 {
            statements: vec![statement; MAX_DEVICE_VOUCH_LIST_ENTRIES + 1],
            ..at_limit.clone()
        },
        DeviceVouchListResponseV1 {
            withdrawals: vec![withdrawal; MAX_DEVICE_VOUCH_LIST_ENTRIES + 1],
            ..at_limit.clone()
        },
    ] {
        let json = serde_json::to_value(over).unwrap();
        assert!(serde_json::from_value::<DeviceVouchListResponseV1>(json).is_err());
    }
    let over = RevokeDeviceResponseV1 {
        version: Version1,
        revoked_at_millis: 1,
        withdrawals: vec![withdrawal; MAX_DEVICE_VOUCH_LIST_ENTRIES + 1],
        truncated: true,
        pending_signature: false,
    };
    assert!(
        serde_json::from_value::<RevokeDeviceResponseV1>(serde_json::to_value(over).unwrap())
            .is_err()
    );
}

#[test]
fn debug_output_names_no_profile_device_or_record() {
    let statement = SignedDeviceVouchV1::new(statement()).unwrap();
    let withdrawal = SignedDeviceVouchWithdrawalV1::new(withdrawal()).unwrap();
    let id = DeviceVouchStatementIdV1::new(DeviceVouchId([0x01; 16])).unwrap();
    let outputs = [
        format!(
            "{:?}",
            DeviceVouchListResponseV1 {
                version: Version1,
                statements: vec![statement],
                withdrawals: vec![withdrawal],
                next: DeviceVouchListCursorV1::after_withdrawal(withdrawal.record()),
            }
        ),
        format!(
            "{:?}",
            WithdrawDeviceVouchRequestV1 {
                version: Version1,
                statement_id: id,
            }
        ),
        format!(
            "{:?}",
            RevokeDeviceResponseV1 {
                version: Version1,
                revoked_at_millis: 1,
                withdrawals: vec![withdrawal],
                truncated: false,
                pending_signature: false,
            }
        ),
    ];
    for output in outputs {
        for forbidden in [
            "30000000",
            "0101010101",
            "[4, 4, 4",
            "[1, 1, 1",
            &URL_SAFE_NO_PAD.encode(statement.to_bytes())[..40],
        ] {
            assert!(!output.contains(forbidden), "{output}");
        }
    }
}

#[test]
fn every_route_sits_at_its_id_position_with_a_unique_operation_id() {
    let mut operation_ids = std::collections::BTreeSet::new();
    for (index, route) in crate::ROUTES.iter().enumerate() {
        assert_eq!(route.id as usize, index, "{:?}", route.id);
        assert!(
            operation_ids.insert(route.id.operation_id()),
            "{}",
            route.id.operation_id()
        );
    }
}

#[test]
fn the_four_routes_are_appended_with_their_paths_and_access() {
    let profile = "30000000-0000-4000-8000-000000000003";
    let device = "20000000-0000-4000-8000-000000000002";
    for (id, method, path, access) in [
        (
            RouteId::IssueDeviceVouch,
            Method::Post,
            format!("/v1/account/profiles/{profile}/device-vouch"),
            Access::NativeDeviceSession,
        ),
        (
            RouteId::ListDeviceVouches,
            Method::Get,
            format!("/v1/account/profiles/{profile}/device-vouches"),
            Access::AccountSession,
        ),
        (
            RouteId::WithdrawDeviceVouch,
            Method::Post,
            format!("/v1/account/profiles/{profile}/devices/{device}/vouch/withdraw"),
            Access::RecentAuthentication,
        ),
        (
            RouteId::RevokeDevice,
            Method::Post,
            format!("/v1/account/devices/{device}/revoke"),
            Access::RecentAuthentication,
        ),
    ] {
        let route = route_for(method, &path).unwrap();
        assert_eq!(route.id, id, "{path}");
        assert_eq!(route.access, access, "{path}");
        assert_eq!(route_by_id(id).path, route.path);
        let expected_location = if method == Method::Get {
            RequestLocation::None
        } else {
            RequestLocation::Body
        };
        assert_eq!(route.request_location, expected_location, "{path}");
        assert!(route_for(Method::Put, &path).is_none());
    }
    // Appended after the last route that existed before them: main's browser
    // email start took the next position first, and the published position
    // stays its own (2026-11-24 merge).
    assert_eq!(
        RouteId::IssueDeviceVouch as usize,
        RouteId::EmailBrowserStart as usize + 1
    );
    assert_eq!(RouteId::RevokeDevice as usize, crate::ROUTES.len() - 1);
    for invalid in [
        "/v1/account/profiles//device-vouch".to_owned(),
        format!("/v1/account/profiles/{profile}/device-vouch/extra"),
        format!("/v1/account/profiles/{profile}/devices//vouch/withdraw"),
        "/v1/account/devices//revoke".to_owned(),
    ] {
        assert!(!crate::is_route_path(&invalid), "{invalid}");
    }
}
