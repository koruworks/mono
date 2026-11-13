// SPDX-License-Identifier: MPL-2.0
use super::*;

fn pair() -> (
    koru_network_edge::TransportSession,
    koru_network_edge::TransportSession,
) {
    let principal = |endpoint| koru_network_edge::NetworkPrincipal::Collaborator {
        collaborator: koru_network_edge::CollaboratorPrincipal {
            endpoint_id: koru_device::ReplicationEndpointId::from_bytes(endpoint),
        },
    };
    koru_network_edge::TransportSession::pair(
        principal([1; 32]),
        principal([2; 32]),
        koru_network_edge::collaborator::collaborator_protocol(),
        1,
    )
}

#[test]
fn original_transport_is_cancelled_before_or_after_binding_and_never_replaced() {
    let (first, _peer) = pair();
    let lifetime = Lifetime::new();
    let original = first.control();
    lifetime.bind_control(original.clone()).unwrap();
    assert!(original.check_current().is_ok());
    let (other, _other_peer) = pair();
    let replacement = other.control();
    assert!(lifetime.bind_control(replacement.clone()).is_err());
    assert!(replacement.check_current().is_err());
    assert!(original.check_current().is_ok());
    lifetime.cancel();
    assert!(original.check_current().is_err());

    let (late, _late_peer) = pair();
    let lifetime = Lifetime::new();
    lifetime.cancel();
    let late = late.control();
    assert!(lifetime.bind_control(late.clone()).is_err());
    assert!(late.check_current().is_err());
}
