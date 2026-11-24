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

fn device_of(device: DeviceId) -> VouchedDevice {
    VouchedDevice {
        device: device.as_uuid().into_bytes(),
        public_key: [0x05; 32],
        endpoint: [0x33; 32],
    }
}

/// The calling device's own identity, as the Agent knows it.
fn my_device() -> VouchedDevice {
    device_of(device_id())
}

fn statement_for(profile: ProfileId, device: DeviceId) -> DeviceVouchV1 {
    ring()
        .sign_vouch(DeviceVouchId([0x01; 16]), profile, device_of(device), AT)
        .unwrap()
}

fn withdrawal_at(statement: &DeviceVouchV1, id: u8, at: i64) -> SignedDeviceVouchWithdrawalV1 {
    SignedDeviceVouchWithdrawalV1::new(
        ring()
            .sign_withdrawal(
                DeviceVouchWithdrawalId([id; 16]),
                statement,
                at,
                WithdrawalReason::OwnerWithdrew,
            )
            .unwrap(),
    )
    .unwrap()
}

fn withdrawal_of(statement: &DeviceVouchV1) -> SignedDeviceVouchWithdrawalV1 {
    withdrawal_at(statement, 0x02, AT + 1)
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

fn answering<T: Serialize>(values: &[T]) -> Arc<FakeTransport> {
    Arc::new(FakeTransport {
        requests: Mutex::new(Vec::new()),
        responses: Mutex::new(
            values
                .iter()
                .map(|value| HttpResponse {
                    document_removal: false,
                    status: 200,
                    body: serde_json::to_vec(value).unwrap(),
                })
                .collect(),
        ),
    })
}

fn issue(
    transport: Arc<FakeTransport>,
    device: &VouchedDevice,
) -> Result<DeviceVouchResponseV1, ClientError> {
    let token = AccessToken("device-session".into());
    AccountClient::with_transport(transport).issue_device_vouch(
        profile(),
        device,
        &IssueDeviceVouchRequestV1 { version: Version1 },
        &AccountAuthorization::Bearer(&token),
    )
}

#[test]
fn issue_posts_an_empty_versioned_body_for_the_profile_and_decodes_the_statement() {
    let statement = statement_for(profile(), device_id());
    let response = DeviceVouchResponseV1 {
        version: Version1,
        statement: signed(statement),
    };
    let transport = FakeTransport::responding(&response);
    let answer = issue(transport.clone(), &my_device()).unwrap();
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
fn issue_refuses_a_statement_about_another_profile_or_device() {
    let other = ProfileId::parse("30000000-0000-4000-8000-00000000000a").unwrap();
    let transport = FakeTransport::responding(&DeviceVouchResponseV1 {
        version: Version1,
        statement: signed(statement_for(other, device_id())),
    });
    assert_eq!(
        issue(transport, &my_device()),
        Err(ClientError::InvalidResponse)
    );
    // The caller's own id, signing key and endpoint must all match.
    for field in 0..3 {
        let mut mine = my_device();
        match field {
            0 => mine.device[15] ^= 1,
            1 => mine.public_key[0] ^= 1,
            _ => mine.endpoint[0] ^= 1,
        }
        let transport = FakeTransport::responding(&DeviceVouchResponseV1 {
            version: Version1,
            statement: signed(statement_for(profile(), device_id())),
        });
        assert_eq!(
            issue(transport, &mine),
            Err(ClientError::InvalidResponse),
            "{field}"
        );
    }
}

#[test]
fn listing_walks_every_page_to_the_end() {
    let statement = statement_for(profile(), device_id());
    let mut second_statement = statement_for(profile(), device_id());
    second_statement.statement_id = DeviceVouchId([0x05; 16]);
    let first = withdrawal_at(&statement, 0x02, AT + 1);
    let second = withdrawal_at(&statement, 0x03, AT + 2);
    let third = withdrawal_at(&statement, 0x04, AT + 2);
    // Page one: one statement. Page two: the other statement, then the first
    // withdrawals. Page three: the last withdrawal.
    let pages = [
        DeviceVouchListResponseV1 {
            version: Version1,
            statements: vec![signed(statement)],
            withdrawals: Vec::new(),
            next: DeviceVouchListCursorV1::after_statement(&statement),
        },
        DeviceVouchListResponseV1 {
            version: Version1,
            statements: vec![signed(second_statement)],
            withdrawals: vec![first, second],
            next: DeviceVouchListCursorV1::after_withdrawal(second.record()),
        },
        DeviceVouchListResponseV1 {
            version: Version1,
            statements: Vec::new(),
            withdrawals: vec![third],
            next: None,
        },
    ];
    let transport = answering(&pages);
    let client = AccountClient::with_transport(transport.clone());
    let token = AccessToken("account-session".into());
    let mut statements = Vec::new();
    let mut withdrawals = Vec::new();
    let mut after = None;
    // Bounded, so a regression fails rather than hangs.
    for _ in 0..10 {
        let page = client
            .device_vouches(
                profile(),
                after.as_ref(),
                &AccountAuthorization::Bearer(&token),
            )
            .unwrap();
        statements.extend(page.statements);
        withdrawals.extend(page.withdrawals);
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    assert!(after.is_none(), "the walk ended");
    assert_eq!(
        statements,
        vec![signed(statement), signed(second_statement)]
    );
    assert_eq!(withdrawals, vec![first, second, third]);
    for withdrawal in &withdrawals {
        assert!(verify_withdrawal(&trust_root(), &withdrawal.to_bytes()).is_ok());
    }
    let requests = transport.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].method, HttpMethod::Get);
    let base = "/v1/account/profiles/30000000-0000-4000-8000-000000000003/device-vouches";
    assert_eq!(requests[0].path_and_query, base);
    assert_eq!(
        requests[1].path_and_query,
        format!("{base}?after_kind=statement&after_id=01010101010101010101010101010101")
    );
    assert_eq!(
        requests[2].path_and_query,
        format!("{base}?after_kind=withdrawal&after_id=03030303030303030303030303030303")
    );
    assert!(requests[0].body.is_empty());
    assert_eq!(header(&requests[0], "content-type"), None);
}

#[test]
fn listing_refuses_a_foreign_record_or_a_page_that_does_not_move_forward() {
    let statement = statement_for(profile(), device_id());
    let first = withdrawal_at(&statement, 0x02, AT + 1);
    let second = withdrawal_at(&statement, 0x03, AT + 2);
    let page = DeviceVouchListResponseV1 {
        version: Version1,
        statements: vec![signed(statement)],
        withdrawals: vec![first, second],
        next: None,
    };
    let token = AccessToken("account-session".into());
    let other = ProfileId::parse("30000000-0000-4000-8000-00000000000a").unwrap();
    let cases = [
        (
            None,
            DeviceVouchListResponseV1 {
                statements: vec![signed(statement_for(other, device_id()))],
                ..page.clone()
            },
        ),
        (
            None,
            DeviceVouchListResponseV1 {
                withdrawals: vec![withdrawal_of(&statement_for(other, device_id()))],
                ..page.clone()
            },
        ),
        // The same record twice.
        (
            None,
            DeviceVouchListResponseV1 {
                withdrawals: vec![first, first],
                ..page.clone()
            },
        ),
        // A next cursor that is not the last record carried.
        (
            None,
            DeviceVouchListResponseV1 {
                next: DeviceVouchListCursorV1::after_withdrawal(first.record()),
                ..page.clone()
            },
        ),
        // A next cursor with nothing carried would never end.
        (
            None,
            DeviceVouchListResponseV1 {
                statements: Vec::new(),
                withdrawals: Vec::new(),
                next: DeviceVouchListCursorV1::after_withdrawal(first.record()),
                ..page.clone()
            },
        ),
        // A page that starts with the record it continues after.
        (
            DeviceVouchListCursorV1::after_statement(&statement),
            page.clone(),
        ),
        // Statements after the walk has reached the withdrawals.
        (
            DeviceVouchListCursorV1::after_withdrawal(first.record()),
            DeviceVouchListResponseV1 {
                withdrawals: vec![second],
                ..page.clone()
            },
        ),
        // More records than one page may carry.
        (
            None,
            DeviceVouchListResponseV1 {
                statements: (0..100u8)
                    .map(|index| {
                        let mut each = statement;
                        each.statement_id = DeviceVouchId([index + 1; 16]);
                        signed(each)
                    })
                    .collect(),
                withdrawals: (0..29u8)
                    .map(|index| withdrawal_at(&statement, index + 1, AT + 1))
                    .collect(),
                ..page.clone()
            },
        ),
    ];
    for (index, (after, response)) in cases.into_iter().enumerate() {
        let transport = FakeTransport::responding(&response);
        assert_eq!(
            AccountClient::with_transport(transport).device_vouches(
                profile(),
                after.as_ref(),
                &AccountAuthorization::Bearer(&token)
            ),
            Err(ClientError::InvalidResponse),
            "{index}"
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
        live_statement_id: None,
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
            live_statement_id: None,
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
fn a_stale_withdraw_reports_the_newer_live_statement() {
    let statement = statement_for(profile(), device_id());
    let request = WithdrawDeviceVouchRequestV1 {
        version: Version1,
        statement_id: DeviceVouchStatementIdV1::new(statement.statement_id).unwrap(),
    };
    let token = AccessToken("recent".into());
    let newer = DeviceVouchStatementIdV1::new(DeviceVouchId([0x09; 16])).unwrap();
    let transport = FakeTransport::responding(&DeviceVouchWithdrawalResponseV1 {
        version: Version1,
        withdrawal: withdrawal_of(&statement),
        live_statement_id: Some(newer),
    });
    let answer = AccountClient::with_transport(transport)
        .withdraw_device_vouch(
            profile(),
            device_id(),
            &request,
            &AccountAuthorization::Bearer(&token),
        )
        .unwrap();
    assert_eq!(answer.live_statement_id, Some(newer));
    // The statement just withdrawn cannot still be the live one.
    let transport = FakeTransport::responding(&DeviceVouchWithdrawalResponseV1 {
        version: Version1,
        withdrawal: withdrawal_of(&statement),
        live_statement_id: Some(request.statement_id),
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

#[test]
fn withdraw_from_the_web_account_page_sends_the_csrf_proof() {
    let statement = statement_for(profile(), device_id());
    let transport = FakeTransport::responding(&DeviceVouchWithdrawalResponseV1 {
        version: Version1,
        withdrawal: withdrawal_of(&statement),
        live_statement_id: None,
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
        truncated: true,
        pending_signature: false,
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
    assert!(answer.truncated);
    assert!(!answer.pending_signature);
    // The other flag on its own.
    let pending = RevokeDeviceResponseV1 {
        withdrawals: Vec::new(),
        truncated: false,
        pending_signature: true,
        ..response.clone()
    };
    let answer = AccountClient::with_transport(FakeTransport::responding(&pending))
        .revoke_device(
            device_id(),
            &RevokeDeviceRequestV1 { version: Version1 },
            &AccountAuthorization::Bearer(&token),
        )
        .unwrap();
    assert!(answer.pending_signature);
    assert!(!answer.truncated);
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
    let refused = Arc::new(FakeTransport {
        requests: Mutex::new(Vec::new()),
        responses: Mutex::new(VecDeque::from([HttpResponse {
            document_removal: false,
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
        issue(refused, &my_device()),
        Err(ClientError::Api { status: 403, code }) if code.as_str() == ErrorCode::PERMISSION_DENIED
    ));
    // A success whose record is not one well-formed statement is invalid.
    let mut bytes = statement_for(profile(), device_id()).encode().unwrap();
    bytes[21..37].fill(0);
    let malformed = answering(&[serde_json::json!({
        "version": 1,
        "statement": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes),
    })]);
    assert_eq!(
        issue(malformed, &my_device()),
        Err(ClientError::InvalidResponse)
    );
}
