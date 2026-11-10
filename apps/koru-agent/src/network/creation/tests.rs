// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_device::{DeviceDescriptorV1, DeviceId, ReplicationEndpointSecret, TrustRepository};
use koru_store_core::{
    ProfileId,
    creation::{Intent, Retry, WorkspaceFields},
};

fn issuer() -> JournalIssuer {
    let key = DeviceSigningKey::from_secret_bytes([17; 32]);
    let endpoint = ReplicationEndpointSecret::from_secret_bytes([18; 32]);
    let mut repository = SqliteTrustRepository::in_memory().unwrap();
    repository
        .initialize(&DeviceDescriptorV1::new(
            DeviceId::new(),
            "Fixture".into(),
            &key,
            endpoint.endpoint_id(),
            1,
        ))
        .unwrap();
    JournalIssuer {
        repository: Mutex::new(repository),
        key,
    }
}

#[test]
fn real_journal_composition_retains_exact_retry_and_refuses_other_incarnation() {
    let issuer = issuer();
    let request = Request {
        retry: Retry {
            operation: uuid::Uuid::new_v4(),
            issuer: issuer.context().unwrap(),
        },
        intent: Intent {
            profile: ProfileId::new(),
            welcome: None,
            workspace: WorkspaceFields {
                name: "Fixture".into(),
                icon: None,
                color: None,
            },
        },
    };
    let seal = issuer.issue(&request).unwrap();
    seal.check_request(&request).unwrap();
    assert_eq!(issuer.issue(&request).unwrap(), seal);
    let mut changed = request.clone();
    changed.intent.workspace.name = "Changed".into();
    assert_eq!(
        issuer.issue(&changed).unwrap_err().code(),
        Code::IdempotencyConflict
    );
    changed = request.clone();
    changed.retry.issuer.endpoint[0] ^= 1;
    assert_eq!(
        issuer.issue(&changed).unwrap_err().code(),
        Code::CreationUnavailable
    );
    assert_eq!(
        super::tests::issuer().issue(&request).unwrap_err().code(),
        Code::CreationUnavailable
    );
    changed = request;
    changed.intent.workspace.color =
        Some("x".repeat(koru_store_core::creation::MAX_REQUEST_BYTES + 1));
    assert_eq!(
        issuer.issue(&changed).unwrap_err().code(),
        Code::PayloadTooLarge
    );
}

#[test]
fn journal_context_does_not_accept_a_different_loaded_key() {
    let mut issuer = issuer();
    issuer.key = DeviceSigningKey::from_secret_bytes([19; 32]);
    assert_eq!(
        issuer.context().unwrap_err().code(),
        Code::CreationUnavailable
    );
}
