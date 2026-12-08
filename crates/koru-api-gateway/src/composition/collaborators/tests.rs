// SPDX-License-Identifier: MPL-2.0

//! Which sessions the gateway keeps for the collaborator channel and which
//! it passes to the Store worker.

use super::*;
use koru_device::ReplicationEndpointSecret;
use koru_network_bridge::wire::Side;
use koru_network_edge::collaborator::collaborator_protocol;
use koru_network_edge::{CollaboratorPrincipal, EdgeError, NetworkPrincipal, ProtocolToken};

fn collaborator() -> NetworkPrincipal {
    NetworkPrincipal::Collaborator {
        collaborator: CollaboratorPrincipal {
            endpoint_id: ReplicationEndpointSecret::generate().endpoint_id(),
        },
    }
}

#[tokio::test]
async fn another_persons_device_goes_to_the_channel_and_nothing_else_does() {
    let (_agent, gateway) = tokio::io::duplex(64 * 1024);
    let link = Link::attach(gateway, Side::Gateway, None).unwrap();
    let router = router(&link);
    // Another person's device on the collaborator protocol: the router's.
    // Nobody listens yet, so the router resets it.
    let (mut remote, session) =
        TransportSession::pair(collaborator(), collaborator(), collaborator_protocol(), 4);
    assert!(route(&router, session).is_none());
    assert!(matches!(
        tokio::time::timeout(std::time::Duration::from_secs(5), remote.receive.recv())
            .await
            .unwrap(),
        Err(EdgeError::Reset(_) | EdgeError::Cancelled)
    ));
    // Any other protocol is handed back for the Store worker, untouched.
    let other = ProtocolToken::parse("koru/peer/6").unwrap();
    let (_remote, session) = TransportSession::pair(collaborator(), collaborator(), other, 4);
    assert!(route(&router, session).is_some());
}

#[test]
fn a_membership_begin_is_auths_and_everything_else_the_stores() {
    let mut begin = koru_auth_server::peer::protocol::BEGIN.to_vec();
    begin.extend_from_slice(&[0; 8]);
    assert_eq!(classify(&begin), Some(AUTH));
    // Live (family 18), attachments (19), bootstrap (version 2, tag 10),
    // invitations (version 1, tags 1..=9).
    for first in [
        [1, 18, 1, 1],
        [1, 19, 1, 1],
        [2, 10, 0, 0],
        [1, 3, 0, 0],
        [1, 1, 0, 0],
    ] {
        assert_eq!(classify(&first), Some(STORE));
    }
    // A kind of session this build does not have (Chat's reserved 21, an
    // older build's bootstrap v1, an unused family, another common version,
    // nothing) goes nowhere, and the router answers it as unknown.
    for first in [
        &[1, 21, 1, 1][..],
        &[1, 10, 1, 1],
        &[1, 11, 1],
        &[1, 0, 1, 1],
        &[2, 18, 1, 1],
        &[1],
        &[],
    ] {
        assert_eq!(classify(first), None);
    }
}
