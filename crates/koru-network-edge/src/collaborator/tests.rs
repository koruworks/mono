// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::PathKind;
use koru_device::ReplicationEndpointSecret;

fn endpoint() -> ReplicationEndpointId {
    ReplicationEndpointSecret::generate().endpoint_id()
}

fn principal(endpoint_id: ReplicationEndpointId) -> NetworkPrincipal {
    NetworkPrincipal::Collaborator {
        collaborator: CollaboratorPrincipal { endpoint_id },
    }
}

#[test]
fn frames_round_trip_across_any_chunking() {
    let bodies: Vec<Vec<u8>> = vec![Vec::new(), vec![1], vec![7; 300], vec![9; MAX_FRAME_BYTES]];
    let mut stream = Vec::new();
    for body in &bodies {
        stream.extend(encode_frame(body).unwrap());
    }
    for chunk_size in [1, 3, 4, 5, 1000, stream.len()] {
        let mut decoder = FrameDecoder::new();
        let mut decoded = Vec::new();
        for chunk in stream.chunks(chunk_size) {
            decoder.push(chunk).unwrap();
            while let Some(frame) = decoder.next_frame().unwrap() {
                decoded.push(frame);
            }
        }
        assert_eq!(decoded, bodies, "chunk size {chunk_size}");
        assert!(decoder.is_empty());
    }
}

#[test]
fn an_oversized_frame_is_refused_at_its_header() {
    assert_eq!(
        encode_frame(&vec![0; MAX_FRAME_BYTES + 1]),
        Err(CollaboratorError::FrameTooLarge)
    );
    let mut decoder = FrameDecoder::new();
    // Only the header has arrived; the decoder refuses before any body.
    let header = ((MAX_FRAME_BYTES + 1) as u32).to_be_bytes();
    assert_eq!(decoder.push(&header), Err(CollaboratorError::FrameTooLarge));

    // The same check applies to a frame queued behind a good one.
    let mut decoder = FrameDecoder::new();
    let mut stream = encode_frame(b"ok").unwrap();
    stream.extend_from_slice(&u32::MAX.to_be_bytes());
    decoder.push(&stream).unwrap_or(());
    assert_eq!(decoder.next_frame(), Err(CollaboratorError::FrameTooLarge));
}

#[test]
fn principal_and_target_have_one_exact_tagged_shape() {
    let endpoint_id = endpoint();
    let principal = principal(endpoint_id);
    let json = serde_json::to_value(&principal).unwrap();
    assert_eq!(json["kind"], "collaborator");
    assert_eq!(json.as_object().unwrap().len(), 2, "{json}");
    assert_eq!(json["collaborator"].as_object().unwrap().len(), 1, "{json}");
    let decoded: NetworkPrincipal = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(decoded, principal);
    assert!(decoded.device().is_none() && decoded.cloud().is_none());
    assert_eq!(decoded.collaborator().unwrap().endpoint_id, endpoint_id);
    let mut extra = json;
    extra["collaborator"]["relationship_id"] = serde_json::json!("x");
    assert!(serde_json::from_value::<NetworkPrincipal>(extra).is_err());

    let target = NetworkTarget::Collaborator {
        address: CollaboratorAddress {
            endpoint_id,
            relay_url: Some("https://relay.example.invalid".into()),
            direct_addresses: vec!["127.0.0.1:4433".parse().unwrap()],
        },
    };
    let json = serde_json::to_value(&target).unwrap();
    assert_eq!(json["kind"], "collaborator");
    assert_eq!(
        serde_json::from_value::<NetworkTarget>(json.clone()).unwrap(),
        target
    );
    assert!(target.device_id().is_none());
    let mut extra = json;
    extra["address"]["secret"] = serde_json::json!("x");
    assert!(serde_json::from_value::<NetworkTarget>(extra).is_err());
}

#[test]
fn an_address_is_bounded_and_its_routes_never_print() {
    let mut address = CollaboratorAddress::new(endpoint());
    assert!(!address.has_routes());
    assert_eq!(address.validate(), Ok(()));
    address.direct_addresses = vec!["192.0.2.7:51000".parse().unwrap(); MAX_DIRECT_ADDRESSES];
    address.relay_url = Some("https://relay.example.invalid/".into());
    assert_eq!(address.validate(), Ok(()));
    let rendered = format!("{address:?}");
    assert!(!rendered.contains("192.0.2.7"), "{rendered}");
    assert!(!rendered.contains("relay.example"), "{rendered}");

    address
        .direct_addresses
        .push("192.0.2.8:51000".parse().unwrap());
    assert_eq!(address.validate(), Err(CollaboratorError::InvalidAddress));
    address.direct_addresses.truncate(1);
    address.relay_url = Some("x".repeat(MAX_RELAY_URL_BYTES + 1));
    assert_eq!(address.validate(), Err(CollaboratorError::InvalidAddress));
}

/// Records every registration and answers opens with whatever principal the
/// test chose, keeping the far halves alive.
#[derive(Default)]
struct FakeEgress {
    listens: Mutex<Vec<(u64, bool)>>,
    refuse_listen: bool,
    answer_with: Mutex<Option<NetworkPrincipal>>,
    held: Mutex<Vec<TransportSession>>,
}

impl NetworkEgress for FakeEgress {
    fn open(
        &self,
        _target: NetworkTarget,
        protocol: ProtocolToken,
    ) -> Pin<Box<dyn Future<Output = Result<TransportSession, EdgeError>> + Send + '_>> {
        let principal = self.answer_with.lock().unwrap().clone();
        Box::pin(async move {
            let principal = principal.ok_or(EdgeError::Closed)?;
            let (held, mut opened) =
                TransportSession::pair(principal.clone(), principal, protocol, 4);
            opened.path.outbound = true;
            self.held.lock().unwrap().push(held);
            Ok(opened)
        })
    }

    fn listen_collaborators(
        &self,
        owner: u64,
        listening: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), EdgeError>> + Send + 'static>> {
        self.listens.lock().unwrap().push((owner, listening));
        let refuse = self.refuse_listen && listening;
        Box::pin(async move {
            if refuse {
                Err(EdgeError::Closed)
            } else {
                Ok(())
            }
        })
    }
}

fn incoming(remote: ReplicationEndpointId) -> (TransportSession, TransportSession) {
    let (mut remote_half, mut store_half) = TransportSession::pair(
        principal(remote),
        principal(remote),
        collaborator_protocol(),
        4,
    );
    remote_half.path.kind = PathKind::Direct;
    store_half.path.outbound = false;
    (remote_half, store_half)
}

#[tokio::test]
async fn sessions_reach_the_store_only_while_a_listener_lives() {
    let egress = Arc::new(FakeEgress::default());
    let port = EdgeCollaboratorPort::new(egress.clone());

    // No listener: reset at once, nothing queued.
    let (mut remote, session) = incoming(endpoint());
    port.deliver(session);
    assert!(matches!(
        remote.receive.recv().await,
        Err(EdgeError::Reset(_))
    ));
    assert!(egress.listens.lock().unwrap().is_empty());

    let mut listener = port.listen().await.unwrap();
    assert_eq!(egress.listens.lock().unwrap().len(), 1);
    assert!(egress.listens.lock().unwrap()[0].1);
    assert_eq!(
        port.listen().await.err(),
        Some(CollaboratorError::AlreadyListening)
    );

    let remote_id = endpoint();
    let (remote, session) = incoming(remote_id);
    port.deliver(session);
    let mut accepted = listener.accept().await.unwrap();
    assert_eq!(accepted.remote_endpoint(), remote_id);
    assert!(!accepted.is_outbound());
    remote
        .send
        .send(encode_frame(b"hello").unwrap())
        .await
        .unwrap();
    assert_eq!(
        accepted.recv_frame().await.unwrap(),
        Some(b"hello".to_vec())
    );

    // Withdrawing asks the owner and closes the door again.
    drop(listener);
    let listens = egress.listens.lock().unwrap().clone();
    assert_eq!(listens.last().map(|(_, listening)| *listening), Some(false));
    assert_eq!(listens[0].0, listens[1].0, "one owner for both requests");
    let (mut late, session) = incoming(endpoint());
    port.deliver(session);
    assert!(matches!(
        late.receive.recv().await,
        Err(EdgeError::Reset(_))
    ));
    drop(remote);
}

#[tokio::test]
async fn a_device_session_can_never_become_a_collaborator_session() {
    let egress = Arc::new(FakeEgress::default());
    let port = EdgeCollaboratorPort::new(egress);
    let _listener = port.listen().await.unwrap();
    let device: NetworkPrincipal = crate::tests::device_principal().into();
    let (mut remote, session) =
        TransportSession::pair(device.clone(), device, collaborator_protocol(), 4);
    port.deliver(session);
    assert!(matches!(
        remote.receive.recv().await,
        Err(EdgeError::Reset(_))
    ));

    // A collaborator principal on another protocol token is refused too.
    let (mut remote, session) = TransportSession::pair(
        principal(endpoint()),
        principal(endpoint()),
        ProtocolToken::parse("koru/replication/1").unwrap(),
        4,
    );
    port.deliver(session);
    assert!(matches!(
        remote.receive.recv().await,
        Err(EdgeError::Reset(_))
    ));
}

#[tokio::test]
async fn a_refused_registration_leaves_the_port_free() {
    let egress = Arc::new(FakeEgress {
        refuse_listen: true,
        ..FakeEgress::default()
    });
    let port = EdgeCollaboratorPort::new(egress.clone());
    assert_eq!(
        port.listen().await.err(),
        Some(CollaboratorError::Unavailable)
    );
    // The failed attempt withdrew, and a later attempt is not "already listening".
    assert_eq!(
        egress
            .listens
            .lock()
            .unwrap()
            .clone()
            .iter()
            .map(|(_, l)| *l)
            .collect::<Vec<_>>(),
        vec![true, false]
    );
    assert_eq!(
        port.listen().await.err(),
        Some(CollaboratorError::Unavailable)
    );
}

#[tokio::test]
async fn open_requires_a_listener_and_the_dialed_endpoint() {
    let egress = Arc::new(FakeEgress::default());
    let port = EdgeCollaboratorPort::new(egress.clone());
    let wanted = endpoint();
    assert_eq!(
        port.open(CollaboratorAddress::new(wanted)).await.err(),
        Some(CollaboratorError::Unavailable)
    );
    let _listener = port.listen().await.unwrap();

    *egress.answer_with.lock().unwrap() = Some(principal(endpoint()));
    assert_eq!(
        port.open(CollaboratorAddress::new(wanted)).await.err(),
        Some(CollaboratorError::EndpointMismatch)
    );

    *egress.answer_with.lock().unwrap() = Some(principal(wanted));
    let session = port.open(CollaboratorAddress::new(wanted)).await.unwrap();
    assert_eq!(session.remote_endpoint(), wanted);
    assert!(session.is_outbound());

    let mut bad = CollaboratorAddress::new(wanted);
    bad.direct_addresses = vec!["127.0.0.1:1".parse().unwrap(); MAX_DIRECT_ADDRESSES + 1];
    assert_eq!(
        port.open(bad).await.err(),
        Some(CollaboratorError::InvalidAddress)
    );
}

#[tokio::test]
async fn dropping_a_session_resets_the_remote_and_finishing_does_not() {
    let (mut remote, store) = incoming(endpoint());
    let session = CollaboratorSession::from_transport(store).unwrap();
    drop(session);
    assert_eq!(remote.receive.recv().await, Err(EdgeError::Cancelled));

    let (remote, store) = incoming(endpoint());
    let mut session = CollaboratorSession::from_transport(store).unwrap();
    let TransportSession {
        send: remote_send,
        receive: mut remote_receive,
        ..
    } = remote;
    session.send_frame(b"last").await.unwrap();
    session.finish();
    drop(remote_send);
    assert_eq!(session.recv_frame().await.unwrap(), None);
    drop(session);
    assert_eq!(
        remote_receive.recv().await.unwrap(),
        Some(encode_frame(b"last").unwrap())
    );
    assert_eq!(remote_receive.recv().await, Ok(None));
}

#[tokio::test]
async fn a_stream_that_ends_inside_a_frame_is_malformed() {
    let (remote, store) = incoming(endpoint());
    let mut session = CollaboratorSession::from_transport(store).unwrap();
    let mut partial = encode_frame(b"truncated").unwrap();
    partial.truncate(6);
    remote.send.send(partial).await.unwrap();
    drop(remote);
    assert_eq!(
        session.recv_frame().await,
        Err(CollaboratorError::MalformedFrame)
    );
}

#[tokio::test]
async fn an_oversized_incoming_frame_fails_the_read() {
    let (remote, store) = incoming(endpoint());
    let mut session = CollaboratorSession::from_transport(store).unwrap();
    remote
        .send
        .send(((MAX_FRAME_BYTES + 1) as u32).to_be_bytes().to_vec())
        .await
        .unwrap();
    assert_eq!(
        session.recv_frame().await,
        Err(CollaboratorError::FrameTooLarge)
    );
    drop(remote);
}
