// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::PathKind;
use koru_device::ReplicationEndpointSecret;

pub(super) fn endpoint() -> ReplicationEndpointId {
    ReplicationEndpointSecret::generate().endpoint_id()
}

pub(super) fn principal(endpoint_id: ReplicationEndpointId) -> NetworkPrincipal {
    NetworkPrincipal::Collaborator {
        collaborator: CollaboratorPrincipal { endpoint_id },
    }
}

#[tokio::test]
async fn reserved_frames_wait_outside_publication_and_refuse_finished_or_canceled_slots() {
    let (a, b) = TransportSession::pair(
        principal(endpoint()),
        principal(endpoint()),
        collaborator_protocol(),
        1,
    );
    let a = CollaboratorSession::from_transport(a).unwrap();
    let mut b = CollaboratorSession::from_transport(b).unwrap();
    a.send_frame(b"first").await.unwrap();
    let mut waiting = Box::pin(a.reserve_frame(b"second"));
    assert!(
        std::future::poll_fn(|cx| std::task::Poll::Ready(waiting.as_mut().poll(cx)))
            .await
            .is_pending()
    );
    assert_eq!(b.recv_frame().await.unwrap(), Some(b"first".to_vec()));
    let reserved = waiting.await.unwrap();
    reserved.publish().unwrap();
    assert_eq!(b.recv_frame().await.unwrap(), Some(b"second".to_vec()));
    let reserved = a.reserve_frame(b"after finish").await.unwrap();
    a.finish();
    assert!(reserved.publish().is_err());
    assert_eq!(b.recv_frame().await.unwrap(), None);
    let (c, d) = TransportSession::pair(
        principal(endpoint()),
        principal(endpoint()),
        collaborator_protocol(),
        1,
    );
    let c = CollaboratorSession::from_transport(c).unwrap();
    let _d = CollaboratorSession::from_transport(d).unwrap();
    let reserved = c.reserve_frame(b"after cancel").await.unwrap();
    c.cancel();
    assert!(reserved.publish().is_err());
}

#[test]
fn frames_round_trip_across_any_chunking() {
    let bodies: Vec<Vec<u8>> = vec![vec![1], vec![7; 300], vec![9; MAX_FRAME_BYTES]];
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

/// F10: an empty frame carries nothing and would keep a session alive for
/// free; neither side sends or accepts one.
#[test]
fn an_empty_frame_is_refused_both_ways() {
    assert_eq!(encode_frame(&[]), Err(CollaboratorError::MalformedFrame));
    let mut decoder = FrameDecoder::new();
    assert_eq!(
        decoder.push(&0u32.to_be_bytes()),
        Err(CollaboratorError::MalformedFrame)
    );
}

/// The admit marker is recognised only by the transport owner's decoder, at a
/// frame boundary, and never inside a body — even a body whose last four
/// bytes look like it and that arrives split at that point.
#[test]
fn the_admit_marker_is_only_a_marker_at_a_frame_boundary() {
    let mut body = vec![0x11; 100];
    body.extend_from_slice(&ADMIT_MARKER.to_be_bytes());
    let mut stream = encode_frame(&body).unwrap();
    stream.extend_from_slice(&ADMIT_MARKER.to_be_bytes());
    stream.extend(encode_frame(b"after").unwrap());
    let split = FRAME_HEADER_BYTES + 100;
    let mut owner = FrameDecoder::with_admit_marker();
    let mut items = Vec::new();
    for chunk in [&stream[..split], &stream[split..]] {
        owner.push(chunk).unwrap();
        while let Some(item) = owner.next_item().unwrap() {
            items.push(item);
        }
    }
    assert_eq!(
        items,
        vec![
            Item::Frame(body),
            Item::Admit,
            Item::Frame(b"after".to_vec())
        ]
    );
    // The Store's own decoder (what a remote's bytes meet) refuses it.
    let mut store = FrameDecoder::new();
    assert_eq!(
        store.push(&ADMIT_MARKER.to_be_bytes()),
        Err(CollaboratorError::FrameTooLarge)
    );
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

/// F5: what an invitation code may name. Credentials in a relay URL and
/// addresses nothing should be dialed at are refused; loopback is allowed so
/// two roots on one machine can meet.
#[test]
fn an_address_refuses_credentials_and_undialable_addresses() {
    let check = |relay: Option<&str>, direct: &[&str]| {
        CollaboratorAddress {
            endpoint_id: endpoint(),
            relay_url: relay.map(str::to_owned),
            direct_addresses: direct.iter().map(|a| a.parse().unwrap()).collect(),
        }
        .validate()
    };
    let refused = Err(CollaboratorError::InvalidAddress);
    assert_eq!(check(Some("https://relay.example.invalid/"), &[]), Ok(()));
    assert_eq!(check(Some("http://user:secret@127.0.0.1:9/"), &[]), refused);
    assert_eq!(
        check(Some("https://user@relay.example.invalid"), &[]),
        refused
    );
    assert_eq!(check(Some("relay.example.invalid"), &[]), refused);
    assert_eq!(check(Some("https://"), &[]), refused);
    assert_eq!(check(Some("https://relay example/"), &[]), refused);
    assert_eq!(check(None, &["127.0.0.1:4433", "[::1]:4433"]), Ok(()));
    assert_eq!(check(None, &["192.0.2.1:0"]), refused);
    assert_eq!(check(None, &["0.0.0.0:4433"]), refused);
    assert_eq!(check(None, &["[::]:4433"]), refused);
    assert_eq!(check(None, &["224.0.0.1:4433"]), refused);
    assert_eq!(check(None, &["[ff02::1]:4433"]), refused);
    assert_eq!(check(None, &["255.255.255.255:4433"]), refused);
}

/// G1: every rule is judged on the canonical address, so the IPv4-mapped
/// IPv6 spellings and the other equivalent forms cannot slip past one.
#[test]
fn equivalent_spellings_of_refused_addresses_are_refused_too() {
    let check = |direct: &str| {
        CollaboratorAddress {
            endpoint_id: endpoint(),
            relay_url: None,
            direct_addresses: vec![direct.parse().unwrap()],
        }
        .validate()
    };
    let refused = Err(CollaboratorError::InvalidAddress);
    for spelled in [
        // IPv4-mapped IPv6.
        "[::ffff:0.0.0.0]:4433",
        "[::ffff:224.0.0.1]:4433",
        "[::ffff:255.255.255.255]:4433",
        "[::ffff:0:0]:4433",
        "[::ffff:e000:1]:4433",
        // The deprecated IPv4-compatible form.
        "[::127.0.0.1]:4433",
        "[::1.2.3.4]:4433",
        // This network, beyond 0.0.0.0 itself.
        "0.1.2.3:4433",
        "[::ffff:0.1.2.3]:4433",
        // Port 0 under any spelling.
        "[::ffff:192.0.2.1]:0",
    ] {
        assert_eq!(check(spelled), refused, "{spelled} must be refused");
    }
    assert_eq!(check("[::ffff:192.0.2.1]:4433"), Ok(()));
    assert_eq!(check("[2001:db8::1]:4433"), Ok(()));
}

/// G1: loopback is recognised in every spelling, for the transport owner's
/// published-build gate.
#[test]
fn loopback_is_recognised_in_every_spelling() {
    for spelled in [
        "127.0.0.1:1",
        "127.255.0.9:1",
        "[::1]:1",
        "[::ffff:127.0.0.1]:1",
        "[::ffff:7f00:1]:1",
    ] {
        assert!(is_loopback(&spelled.parse().unwrap()), "{spelled}");
    }
    for spelled in ["192.0.2.1:1", "[::ffff:192.0.2.1]:1", "[2001:db8::1]:1"] {
        assert!(!is_loopback(&spelled.parse().unwrap()), "{spelled}");
    }
}

/// Records every registration and answers opens with whatever principal the
/// test chose, keeping the far halves alive.
pub(super) struct FakeEgress {
    pub(super) listens: Mutex<Vec<(u64, bool)>>,
    refuse_listen: bool,
    pub(super) answer_with: Mutex<Option<NetworkPrincipal>>,
    held: Mutex<Vec<TransportSession>>,
    /// Flipping this ends every registration the fake confirmed.
    pub(super) lost: tokio::sync::watch::Sender<bool>,
    pub(super) known: Mutex<Vec<(u64, Vec<ReplicationEndpointId>)>>,
}

impl Default for FakeEgress {
    fn default() -> Self {
        Self {
            listens: Mutex::default(),
            refuse_listen: false,
            answer_with: Mutex::default(),
            held: Mutex::default(),
            lost: tokio::sync::watch::channel(false).0,
            known: Mutex::default(),
        }
    }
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
    ) -> Pin<Box<dyn Future<Output = Result<u64, EdgeError>> + Send + 'static>> {
        let token = {
            let mut listens = self.listens.lock().unwrap();
            listens.push((owner, listening));
            listens.len() as u64
        };
        let refuse = self.refuse_listen && listening;
        Box::pin(async move {
            if refuse {
                Err(EdgeError::Closed)
            } else {
                Ok(token)
            }
        })
    }

    fn collaborator_registration_ended(
        &self,
        _owner: u64,
        _token: u64,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        let mut lost = self.lost.subscribe();
        Box::pin(async move {
            let _ = lost.wait_for(|lost| *lost).await;
        })
    }

    fn set_known_collaborators(
        &self,
        _owner: u64,
        sequence: u64,
        endpoints: Vec<ReplicationEndpointId>,
    ) {
        self.known.lock().unwrap().push((sequence, endpoints));
    }
}

/// G2: the known set is sent under a rising sequence, again whenever a
/// listener registers, and is bounded and deduplicated.
#[tokio::test]
async fn the_known_set_is_sent_with_rising_sequences_and_again_on_every_registration() {
    let egress = Arc::new(FakeEgress::default());
    let port = EdgeCollaboratorPort::new(egress.clone());
    let a = endpoint();
    let b = endpoint();
    // Before any listener the set is only kept.
    port.set_known_endpoints(vec![a, b, a]).unwrap();
    assert!(egress.known.lock().unwrap().is_empty());

    let listener = port.listen().await.unwrap();
    port.set_known_endpoints(vec![b]).unwrap();
    drop(listener);
    let _again = port.listen().await.unwrap();
    let known = egress.known.lock().unwrap().clone();
    let mut expected_first = vec![a, b];
    expected_first.sort();
    assert_eq!(known.len(), 3, "{known:?}");
    assert_eq!(known[0].1, expected_first);
    assert_eq!(known[1].1, vec![b]);
    assert_eq!(known[2].1, vec![b], "a new registration gets the set again");
    assert!(known.windows(2).all(|pair| pair[0].0 < pair[1].0));

    let too_many: Vec<_> = (0..=MAX_KNOWN_ENDPOINTS).map(|_| endpoint()).collect();
    assert_eq!(
        port.set_known_endpoints(too_many),
        Err(CollaboratorError::InvalidAddress)
    );
}

pub(super) fn incoming(remote: ReplicationEndpointId) -> (TransportSession, TransportSession) {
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

/// F6: cancelling a held session ends it at once; the far side reads an error
/// without the handle being dropped.
#[tokio::test]
async fn cancel_ends_a_held_session_at_once() {
    let (mut remote, store) = incoming(endpoint());
    let session = CollaboratorSession::from_transport(store).unwrap();
    session.cancel();
    let seen = tokio::time::timeout(std::time::Duration::from_secs(1), remote.receive.recv())
        .await
        .expect("the far side learned nothing");
    assert_eq!(seen, Err(EdgeError::Cancelled));
    assert_eq!(
        session.send_frame(b"late").await,
        Err(CollaboratorError::Closed)
    );
    drop(session);
}

/// F3: admitting sends the marker towards the transport owner and nothing
/// else; the owner's decoder sees it, a remote never would.
#[tokio::test]
async fn admit_sends_the_marker_to_the_transport_owner() {
    let (mut owner, store) = incoming(endpoint());
    let session = CollaboratorSession::from_transport(store).unwrap();
    session.send_frame(b"before").await.unwrap();
    session.admit().await.unwrap();
    let mut decoder = FrameDecoder::with_admit_marker();
    let mut items = Vec::new();
    while items.len() < 2 {
        decoder
            .push(&owner.receive.recv().await.unwrap().unwrap())
            .unwrap();
        while let Some(item) = decoder.next_item().unwrap() {
            items.push(item);
        }
    }
    assert_eq!(items, vec![Item::Frame(b"before".to_vec()), Item::Admit]);
    drop(session);
}

/// H1: the listener marks a session taken as it hands it to the Store, so
/// the transport owner starts the admission clock then; the remote's own
/// decoder refuses the marker like any oversized frame.
#[tokio::test]
async fn accept_marks_the_session_taken_for_the_transport_owner() {
    let egress = Arc::new(FakeEgress::default());
    let port = EdgeCollaboratorPort::new(egress);
    let mut listener = port.listen().await.unwrap();
    let (mut owner, store) = incoming(endpoint());
    port.deliver(store);
    let session = listener.accept().await.unwrap();
    session.admit().await.unwrap();
    let mut decoder = FrameDecoder::with_admit_marker();
    let mut items = Vec::new();
    while items.len() < 2 {
        decoder
            .push(&owner.receive.recv().await.unwrap().unwrap())
            .unwrap();
        while let Some(item) = decoder.next_item().unwrap() {
            items.push(item);
        }
    }
    assert_eq!(items, vec![Item::Taken, Item::Admit]);
    let mut remote_view = FrameDecoder::new();
    assert_eq!(
        remote_view.push(&TAKEN_MARKER.to_be_bytes()),
        Err(CollaboratorError::FrameTooLarge)
    );
    drop(session);
}

/// F8: when the owner loses the registration, `accept` says so, and a fresh
/// registration works once the old listener is dropped.
#[tokio::test]
async fn a_lost_registration_ends_accept_with_an_error() {
    let egress = Arc::new(FakeEgress::default());
    let port = EdgeCollaboratorPort::new(egress.clone());
    let mut listener = port.listen().await.unwrap();
    egress.lost.send_replace(true);
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(1), listener.accept())
            .await
            .unwrap()
            .err(),
        Some(CollaboratorError::RegistrationLost)
    );
    assert_eq!(
        listener.accept().await.err(),
        Some(CollaboratorError::RegistrationLost)
    );
    drop(listener);
    egress.lost.send_replace(false);
    let mut again = port.listen().await.unwrap();
    let (_remote, session) = incoming(endpoint());
    port.deliver(session);
    assert!(again.accept().await.is_ok());
}

#[tokio::test]
async fn cancelled_frame_poll_preserves_a_partial_frame() {
    let (a, b) = TransportSession::pair(
        principal(endpoint()),
        principal(endpoint()),
        collaborator_protocol(),
        1,
    );
    let mut b = CollaboratorSession::from_transport(b).unwrap();
    let body = b"split progress frame";
    let framed = encode_frame(body).unwrap();
    let split = FRAME_HEADER_BYTES + 2;
    a.send.send(framed[..split].to_vec()).await.unwrap();
    let mut next = Box::pin(b.recv_frame());
    assert!(
        std::future::poll_fn(|cx| std::task::Poll::Ready(next.as_mut().poll(cx)))
            .await
            .is_pending()
    );
    drop(next);
    a.send.send(framed[split..].to_vec()).await.unwrap();
    assert_eq!(
        b.recv_frame().await.unwrap().as_deref(),
        Some(body.as_slice())
    );
}
