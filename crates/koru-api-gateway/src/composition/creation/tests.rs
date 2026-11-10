// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::creation::Mode;

mod joint;

#[tokio::test]
async fn a_configured_launch_without_a_live_first_handshake_is_required_and_unavailable() {
    let configured = composition(true, None);
    assert_eq!(configured.mode(), Mode::RequiredIssuer);
    assert_eq!(
        configured.context().await.unwrap_err().code(),
        Code::CreationUnavailable
    );
    let unconfigured = composition(false, None);
    assert_eq!(
        unconfigured.context().await.unwrap().mode,
        Mode::LegacyUnsealed
    );
    let (socket, _peer) = tokio::io::duplex(1);
    let link = Link::attach(socket, koru_network_bridge::wire::Side::Gateway, None).unwrap();
    let configured = composition(true, Some(link.clone()));
    link.close();
    assert_eq!(configured.mode(), Mode::RequiredIssuer);
    assert_eq!(
        configured.context().await.unwrap_err().code(),
        Code::CreationUnavailable
    );
}

#[tokio::test]
async fn concrete_permit_binds_every_allocation_field_and_never_survives_observed_close() {
    use koru_store_core::{DocumentId, WorkspaceId};
    let (socket, _peer) = tokio::io::duplex(1);
    let link = Link::attach(socket, koru_network_bridge::wire::Side::Gateway, None).unwrap();
    let allocation = Allocation {
        operation: WorkspaceId::new().as_uuid(),
        issuer: DeviceIdentity {
            device: [1; 16],
            public_key: [2; 32],
            endpoint: [3; 32],
        },
        request_digest: [4; 32],
        workspace: WorkspaceId::new(),
        manifest: DocumentId::new(),
        placement: WorkspaceId::new().as_uuid(),
        created_at_ms: 12,
    };
    let permit = Permit {
        attempt: link.creation_attempt(),
        allocation: allocation.clone(),
    };
    let calls = std::cell::Cell::new(0);
    let mut effect = || {
        calls.set(calls.get() + 1);
        Ok(())
    };
    permit.with_current(&allocation, &mut effect).unwrap();
    for field in 0..9 {
        let mut changed = allocation.clone();
        match field {
            0 => changed.operation = WorkspaceId::new().as_uuid(),
            1 => changed.issuer.device[0] ^= 1,
            2 => changed.issuer.public_key[0] ^= 1,
            3 => changed.issuer.endpoint[0] ^= 1,
            4 => changed.request_digest[0] ^= 1,
            5 => changed.workspace = WorkspaceId::new(),
            6 => changed.manifest = DocumentId::new(),
            7 => changed.placement = WorkspaceId::new().as_uuid(),
            _ => changed.created_at_ms += 1,
        }
        assert_eq!(
            permit
                .with_current(&changed, &mut effect)
                .unwrap_err()
                .code(),
            Code::CreationUnavailable
        );
    }
    assert_eq!(calls.get(), 1);
    link.close();
    assert_eq!(
        permit
            .with_current(&allocation, &mut effect)
            .unwrap_err()
            .code(),
        Code::CreationUnavailable
    );
    assert_eq!(calls.get(), 1);
}
