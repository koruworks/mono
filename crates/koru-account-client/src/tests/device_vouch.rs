// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_account_session::DeviceVouchKeyRing;
use koru_device::vouch::{
    DeviceVouchId, DeviceVouchV1, DeviceVouchWithdrawalId, VouchKeys, VouchedDevice,
    WithdrawalReason, verify_vouch, verify_withdrawal,
};

const AT: i64 = 1_700_000_000_000;

fn ring() -> DeviceVouchKeyRing {
    DeviceVouchKeyRing::new(
        "vouch".into(),
        [("vouch".into(), SigningKey::from_bytes(&[0x11; 32]))],
    )
    .unwrap()
}

fn trust_root() -> VouchKeys {
    VouchKeys::parse(&ring().trust_root_json()).unwrap()
}

fn profile() -> ProfileId {
    ProfileId::parse("30000000-0000-4000-8000-000000000003").unwrap()
}

fn device_id() -> DeviceId {
    DeviceId::parse("20000000-0000-4000-8000-000000000002").unwrap()
}

fn statement_for(profile: ProfileId, device: DeviceId) -> DeviceVouchV1 {
    ring()
        .sign_vouch(
            DeviceVouchId([0x01; 16]),
            profile,
            VouchedDevice {
                device: device.as_uuid().into_bytes(),
                public_key: [0x05; 32],
                endpoint: [0x33; 32],
            },
            AT,
        )
        .unwrap()
}

fn withdrawal_of(statement: &DeviceVouchV1) -> SignedDeviceVouchWithdrawalV1 {
    SignedDeviceVouchWithdrawalV1::new(
        ring()
            .sign_withdrawal(
                DeviceVouchWithdrawalId([0x02; 16]),
                statement,
                AT + 1,
                WithdrawalReason::OwnerWithdrew,
            )
            .unwrap(),
    )
    .unwrap()
}

fn signed(statement: DeviceVouchV1) -> SignedDeviceVouchV1 {
    SignedDeviceVouchV1::new(statement).unwrap()
}

fn header<'a>(request: &'a HttpRequest, name: &str) -> Option<&'a str> {
    request
        .headers
        .iter()
        .find(|(header, _)| header == name)
        .map(|(_, value)| value.as_str())
}

#[test]
fn issue_posts_an_empty_versioned_body_for_the_profile_and_decodes_the_statement() {
    let statement = statement_for(profile(), device_id());
    let response = DeviceVouchResponseV1 {
        version: Version1,
        statement: signed(statement),
    };
    let transport = FakeTransport::responding(&response);
    let client = AccountClient::with_transport(transport.clone());
    let token = AccessToken("device-session".into());
    let answer = client
        .issue_device_vouch(
            profile(),
            &IssueDeviceVouchRequestV1 { version: Version1 },
            &AccountAuthorization::Bearer(&token),
        )
        .unwrap();
    assert_eq!(answer, response);
    let verified = verify_vouch(&trust_root(), &answer.statement.to_bytes()).unwrap();
    assert_eq!(*verified.record(), statement);
    let requests = transport.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, HttpMethod::Post);
    assert_eq!(
        requests[0].path_and_query,
        "/v1/account/profiles/30000000-0000-4000-8000-000000000003/device-vouch"
    );
    assert_eq!(
        header(&requests[0], "authorization"),
        Some("Bearer device-session")
    );
    assert_eq!(
        header(&requests[0], "content-type"),
        Some("application/json")
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&requests[0].body).unwrap(),
        serde_json::json!({"version": 1})
    );
}

#[test]
fn issue_refuses_a_statement_about_another_profile() {
    let other = ProfileId::parse("30000000-0000-4000-8000-00000000000a").unwrap();
    let transport = FakeTransport::responding(&DeviceVouchResponseV1 {
        version: Version1,
        statement: signed(statement_for(other, device_id())),
    });
    let token = AccessToken("device-session".into());
    assert_eq!(
        AccountClient::with_transport(transport).issue_device_vouch(
            profile(),
            &IssueDeviceVouchRequestV1 { version: Version1 },
            &AccountAuthorization::Bearer(&token),
        ),
        Err(ClientError::InvalidResponse)
    );
}

#[test]
fn listing_gets_the_profile_path_and_refuses_a_foreign_record() {
    let statement = statement_for(profile(), device_id());
    let response = DeviceVouchListResponseV1 {
        version: Version1,
        statements: vec![signed(statement)],
        withdrawals: vec![withdrawal_of(&statement)],
        truncated: false,
    };
    let transport = FakeTransport::responding(&response);
    let token = AccessToken("account-session".into());
    let answer = AccountClient::with_transport(transport.clone())
        .device_vouches(profile(), &AccountAuthorization::Bearer(&token))
        .unwrap();
    assert_eq!(answer, response);
    let withdrawal = verify_withdrawal(&trust_root(), &answer.withdrawals[0].to_bytes()).unwrap();
    assert_eq!(withdrawal.statement_id(), statement.statement_id);
    let requests = transport.requests.lock().unwrap();
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(
        requests[0].path_and_query,
        "/v1/account/profiles/30000000-0000-4000-8000-000000000003/device-vouches"
    );
    assert!(requests[0].body.is_empty());
    assert_eq!(header(&requests[0], "content-type"), None);
    drop(requests);

    let other = ProfileId::parse("30000000-0000-4000-8000-00000000000a").unwrap();
    for response in [
        DeviceVouchListResponseV1 {
            statements: vec![signed(statement_for(other, device_id()))],
            ..response.clone()
        },
        DeviceVouchListResponseV1 {
            withdrawals: vec![withdrawal_of(&statement_for(other, device_id()))],
            ..response.clone()
        },
    ] {
        let transport = FakeTransport::responding(&response);
        assert_eq!(
            AccountClient::with_transport(transport)
                .device_vouches(profile(), &AccountAuthorization::Bearer(&token)),
            Err(ClientError::InvalidResponse)
        );
    }
}

#[test]
fn withdraw_posts_the_statement_id_and_refuses_a_withdrawal_of_anything_else() {
    let statement = statement_for(profile(), device_id());
    let request = WithdrawDeviceVouchRequestV1 {
        version: Version1,
        statement_id: DeviceVouchStatementIdV1::new(statement.statement_id).unwrap(),
    };
    let response = DeviceVouchWithdrawalResponseV1 {
        version: Version1,
        withdrawal: withdrawal_of(&statement),
    };
    let transport = FakeTransport::responding(&response);
    let token = AccessToken("recent".into());
    let answer = AccountClient::with_transport(transport.clone())
        .withdraw_device_vouch(
            profile(),
            device_id(),
            &request,
            &AccountAuthorization::Bearer(&token),
        )
        .unwrap();
    assert_eq!(answer, response);
    let requests = transport.requests.lock().unwrap();
    assert_eq!(requests[0].method, HttpMethod::Post);
    assert_eq!(
        requests[0].path_and_query,
        "/v1/account/profiles/30000000-0000-4000-8000-000000000003/devices/20000000-0000-4000-8000-000000000002/vouch/withdraw"
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&requests[0].body).unwrap(),
        serde_json::json!({"version": 1, "statement_id": "01010101010101010101010101010101"})
    );
    drop(requests);

    let other_device = DeviceId::parse("20000000-0000-4000-8000-00000000000b").unwrap();
    let other_profile = ProfileId::parse("30000000-0000-4000-8000-00000000000a").unwrap();
    let mut other_statement = statement;
    other_statement.statement_id = DeviceVouchId([0x09; 16]);
    for wrong in [
        withdrawal_of(&statement_for(profile(), other_device)),
        withdrawal_of(&statement_for(other_profile, device_id())),
        withdrawal_of(&other_statement),
    ] {
        let transport = FakeTransport::responding(&DeviceVouchWithdrawalResponseV1 {
            version: Version1,
            withdrawal: wrong,
        });
        assert_eq!(
            AccountClient::with_transport(transport).withdraw_device_vouch(
                profile(),
                device_id(),
                &request,
                &AccountAuthorization::Bearer(&token),
            ),
            Err(ClientError::InvalidResponse)
        );
    }
}

#[test]
fn withdraw_from_the_web_account_page_sends_the_csrf_proof() {
    let statement = statement_for(profile(), device_id());
    let transport = FakeTransport::responding(&DeviceVouchWithdrawalResponseV1 {
        version: Version1,
        withdrawal: withdrawal_of(&statement),
    });
    let client = AccountClient::with_transport(transport.clone())
        .with_browser_origin("https://app.example.test".into())
        .unwrap();
    let session = WebSessionToken("web-session".into());
    let csrf = BrowserCsrf::new("csrf-proof".into()).unwrap();
    client
        .withdraw_device_vouch(
            profile(),
            device_id(),
            &WithdrawDeviceVouchRequestV1 {
                version: Version1,
                statement_id: DeviceVouchStatementIdV1::new(statement.statement_id).unwrap(),
            },
            &AccountAuthorization::WebSession {
                session: &session,
                csrf: &csrf,
            },
        )
        .unwrap();
    let requests = transport.requests.lock().unwrap();
    assert_eq!(header(&requests[0], CSRF_HEADER), Some("csrf-proof"));
    assert_eq!(
        header(&requests[0], "origin"),
        Some("https://app.example.test")
    );
}

#[test]
fn revoke_posts_to_the_device_path_and_refuses_another_devices_withdrawal() {
    let statement = statement_for(profile(), device_id());
    let response = RevokeDeviceResponseV1 {
        version: Version1,
        revoked_at_millis: AT + 1,
        withdrawals: vec![withdrawal_of(&statement)],
    };
    let transport = FakeTransport::responding(&response);
    let token = AccessToken("recent".into());
    let answer = AccountClient::with_transport(transport.clone())
        .revoke_device(
            device_id(),
            &RevokeDeviceRequestV1 { version: Version1 },
            &AccountAuthorization::Bearer(&token),
        )
        .unwrap();
    assert_eq!(answer, response);
    let requests = transport.requests.lock().unwrap();
    assert_eq!(requests[0].method, HttpMethod::Post);
    assert_eq!(
        requests[0].path_and_query,
        "/v1/account/devices/20000000-0000-4000-8000-000000000002/revoke"
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&requests[0].body).unwrap(),
        serde_json::json!({"version": 1})
    );
    drop(requests);

    let other_device = DeviceId::parse("20000000-0000-4000-8000-00000000000b").unwrap();
    let transport = FakeTransport::responding(&RevokeDeviceResponseV1 {
        withdrawals: vec![withdrawal_of(&statement_for(profile(), other_device))],
        ..response
    });
    assert_eq!(
        AccountClient::with_transport(transport).revoke_device(
            device_id(),
            &RevokeDeviceRequestV1 { version: Version1 },
            &AccountAuthorization::Bearer(&token),
        ),
        Err(ClientError::InvalidResponse)
    );
}

#[test]
fn refusals_and_malformed_records_surface_as_client_errors() {
    let token = AccessToken("device-session".into());
    let refused = Arc::new(FakeTransport {
        requests: Mutex::new(Vec::new()),
        responses: Mutex::new(VecDeque::from([HttpResponse {
            status: 403,
            body: serde_json::to_vec(&DeveloperErrorV1 {
                retry_after_millis: None,
                code: ErrorCode::parse(ErrorCode::PERMISSION_DENIED).unwrap(),
                message: "device revoked".into(),
            })
            .unwrap(),
        }])),
    });
    assert!(matches!(
        AccountClient::with_transport(refused).issue_device_vouch(
            profile(),
            &IssueDeviceVouchRequestV1 { version: Version1 },
            &AccountAuthorization::Bearer(&token),
        ),
        Err(ClientError::Api { status: 403, code }) if code.as_str() == ErrorCode::PERMISSION_DENIED
    ));
    // A success whose record is not one well-formed statement is invalid.
    let mut bytes = statement_for(profile(), device_id()).encode().unwrap();
    bytes[21..37].fill(0);
    let malformed = Arc::new(FakeTransport {
        requests: Mutex::new(Vec::new()),
        responses: Mutex::new(VecDeque::from([HttpResponse {
            status: 200,
            body: serde_json::to_vec(&serde_json::json!({
                "version": 1,
                "statement": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes),
            }))
            .unwrap(),
        }])),
    });
    assert_eq!(
        AccountClient::with_transport(malformed).issue_device_vouch(
            profile(),
            &IssueDeviceVouchRequestV1 { version: Version1 },
            &AccountAuthorization::Bearer(&token),
        ),
        Err(ClientError::InvalidResponse)
    );
}
