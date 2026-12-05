// SPDX-License-Identifier: MPL-2.0

use super::*;
use serde_json::json;

#[test]
fn open_session_cannot_forge_caller_owner_or_admin_fields() {
    for forged in [
        json!({
            "kind": "open_session",
            "protocol_version": PROTOCOL_VERSION,
            "segment": "nightly",
            "client_version": "0.1.0",
            "caller": "bot"
        }),
        json!({
            "kind": "open_session",
            "protocol_version": PROTOCOL_VERSION,
            "segment": "nightly",
            "client_version": "0.1.0",
            "owner": "11111111-1111-4111-8111-111111111111"
        }),
        json!({
            "kind": "open_session",
            "protocol_version": PROTOCOL_VERSION,
            "segment": "nightly",
            "client_version": "0.1.0",
            "scopes": ["bots.manage"]
        }),
        json!({
            "kind": "execute_bot_command",
            "protocol_version": PROTOCOL_VERSION
        }),
    ] {
        assert!(
            serde_json::from_value::<ClientHello>(forged.clone()).is_err(),
            "forged hello must fail closed: {forged}"
        );
    }
}

#[test]
fn incompatible_version_channel_and_bad_control_authority_fail_closed() {
    let err = validate_open_session(PROTOCOL_VERSION + 1, "nightly", "nightly", None).unwrap_err();
    match err {
        WorkerGreeting::Refused {
            code, ours, theirs, ..
        } => {
            assert_eq!(code, "incompatible_protocol");
            assert_eq!(ours, PROTOCOL_VERSION);
            assert_eq!(theirs, PROTOCOL_VERSION + 1);
        }
        other => panic!("expected Refused, got {other:?}"),
    }

    let err = validate_open_session(PROTOCOL_VERSION, "stable", "nightly", None).unwrap_err();
    assert!(matches!(
        err,
        WorkerGreeting::Refused { code, .. } if code == "channel_mismatch"
    ));

    let err = validate_open_session(
        PROTOCOL_VERSION,
        "nightly",
        "nightly",
        Some(&["bots.manage".into()]),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        WorkerGreeting::Refused { code, .. } if code == "invalid_toolsets"
    ));

    let ok = validate_open_session(
        PROTOCOL_VERSION,
        "nightly",
        "nightly",
        Some(&["docs".into(), "bots".into()]),
    )
    .expect("valid narrowing");
    assert!(ok.contains(crate::Toolset::Core));
    assert!(ok.contains(crate::Toolset::Docs));
    assert!(ok.contains(crate::Toolset::Bots));
    assert!(!ok.contains(crate::Toolset::Tasks));

    assert!(validate_control(PROTOCOL_VERSION, "secret-a", "secret-a").is_ok());
    assert!(matches!(
        validate_control(PROTOCOL_VERSION, "secret-b", "secret-a"),
        Err(WorkerGreeting::Refused { code, .. }) if code == "unauthorized"
    ));
    assert!(matches!(
        validate_control(PROTOCOL_VERSION, "", ""),
        Err(WorkerGreeting::Refused { code, .. }) if code == "unauthorized"
    ));
}

#[test]
fn bootstrap_and_control_debug_redact_all_secrets() {
    let bootstrap = WorkerBootstrap {
        launch_id: Uuid::new_v4(),
        segment: "nightly".into(),
        root: PathBuf::from("/secret/user/path"),
        control_authority: "super-secret-control-token".into(),
        bots_service_authority: Some("super-secret-bots-token".into()),
        root_isolated: true,
    };
    let rendered = format!("{bootstrap:?}");
    assert!(!rendered.contains("super-secret-control-token"));
    assert!(!rendered.contains("super-secret-bots-token"));
    assert!(!rendered.contains("/secret/user/path"));

    let control = ClientHello::ControlStop {
        protocol_version: PROTOCOL_VERSION,
        authority: "super-secret-control-token".into(),
    };
    assert!(!format!("{control:?}").contains("super-secret-control-token"));
}

#[test]
fn open_session_roundtrips_display_client_label_and_internal_flag() {
    let hello = ClientHello::OpenSession {
        protocol_version: PROTOCOL_VERSION,
        segment: "nightly".into(),
        client_version: "0.1.0".into(),
        toolsets: None,
        tool_pages: Some(true),
        client_label: Some("CTO".into()),
        internal: false,
    };
    let encoded = serde_json::to_value(&hello).expect("serialize");
    let decoded: ClientHello = serde_json::from_value(encoded).expect("deserialize");
    assert_eq!(decoded, hello);

    // Backwards-compatible default when optional display fields are omitted.
    let minimal: ClientHello = serde_json::from_value(json!({
        "kind": "open_session",
        "protocol_version": PROTOCOL_VERSION,
        "segment": "nightly",
        "client_version": "0.1.0"
    }))
    .expect("minimal OpenSession");
    assert!(matches!(
        minimal,
        ClientHello::OpenSession {
            client_label: None,
            internal: false,
            ..
        }
    ));
}
