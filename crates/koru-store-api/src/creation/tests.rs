// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::{
    ProfileId,
    creation::{Intent, MAX_REQUEST_BYTES, Retry, WorkspaceFields},
};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Unavailable(AtomicUsize);
impl CreationIssuer for Unavailable {
    fn context(&self) -> IssuerFuture<'_, DeviceIdentity> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(unavailable()) })
    }
    fn issue(&self, _: Request) -> IssuerFuture<'_, Issued> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(Error::bare(Code::IdempotencyConflict)) })
    }
}

fn request() -> Request {
    Request {
        retry: Retry {
            operation: uuid::Uuid::new_v4(),
            issuer: DeviceIdentity {
                device: [1; 16],
                public_key: [2; 32],
                endpoint: [3; 32],
            },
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
    }
}

#[tokio::test]
async fn required_mode_never_downgrades_for_missing_or_disconnected_provider() {
    let absent = Composition::required(None);
    assert_eq!(
        absent.context().await.unwrap_err().code,
        Code::CreationUnavailable
    );
    let provider = Arc::new(Unavailable(AtomicUsize::new(0)));
    let disconnected = Composition::required(Some(provider));
    assert_eq!(
        disconnected.context().await.unwrap_err().code,
        Code::CreationUnavailable
    );
    assert_eq!(disconnected.mode(), Mode::RequiredIssuer);
    let legacy = Composition::legacy_unsealed();
    assert_eq!(
        legacy.context().await.unwrap(),
        Context {
            mode: Mode::LegacyUnsealed,
            issuer: None
        }
    );
}

#[tokio::test]
async fn oversized_input_never_calls_issuer_and_conflict_remains_distinct() {
    let provider = Arc::new(Unavailable(AtomicUsize::new(0)));
    let composition = Composition::required(Some(provider.clone()));
    let mut oversized = request();
    oversized.intent.workspace.color = Some("x".repeat(MAX_REQUEST_BYTES + 1));
    let error = composition.issue(oversized).await.err().unwrap();
    assert_eq!(error.code, Code::PayloadTooLarge);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    let error = composition.issue(request()).await.err().unwrap();
    assert_eq!(error.code, Code::IdempotencyConflict);
    assert_eq!(provider.0.load(Ordering::SeqCst), 1);
}
