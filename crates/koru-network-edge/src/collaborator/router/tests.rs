// SPDX-License-Identifier: MPL-2.0

//! Two consumers on one registration: routing by first frame, the
//! registration's life, the merged known set, and each consumer's own dial.

use std::time::Duration;

use super::*;
use crate::collaborator::tests::{FakeEgress, endpoint, incoming, principal};
use crate::collaborator::{FrameDecoder, Item, encode_frame};

/// Route 0 takes frames starting with 1, route 1 those starting with 2.
fn router(egress: &Arc<FakeEgress>) -> Router {
    Router::new(
        egress.clone(),
        Arc::new(|first: &[u8]| match first.first() {
            Some(1) => Some(0),
            Some(2) => Some(1),
            _ => None,
        }),
    )
}

async fn within<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), work)
        .await
        .expect("did not finish in time")
}

/// The registrations the fake saw: `true` to listen, `false` to withdraw.
fn listens(egress: &FakeEgress) -> Vec<bool> {
    egress
        .listens
        .lock()
        .unwrap()
        .iter()
        .map(|(_, listening)| *listening)
        .collect()
}

#[tokio::test]
async fn two_consumers_share_one_registration_and_each_gets_its_own_sessions() {
    let egress = Arc::new(FakeEgress::default());
    let router = router(&egress);
    let mut store = router.port(0).listen().await.unwrap();
    let mut auth = router.port(1).listen().await.unwrap();
    assert_eq!(listens(&egress), vec![true], "one registration for both");
    assert_eq!(
        router.port(0).listen().await.err(),
        Some(CollaboratorError::AlreadyListening)
    );

    let (to_store, session) = incoming(endpoint());
    router.deliver(session);
    to_store
        .send
        .send(encode_frame(&[1, 10]).unwrap())
        .await
        .unwrap();
    to_store
        .send
        .send(encode_frame(&[1, 11]).unwrap())
        .await
        .unwrap();
    let mut taken = within(store.accept()).await.unwrap();
    // The first frame is read again by its consumer, exactly once.
    assert_eq!(taken.recv_frame().await.unwrap(), Some(vec![1, 10]));
    assert_eq!(taken.recv_frame().await.unwrap(), Some(vec![1, 11]));

    let (to_auth, session) = incoming(endpoint());
    router.deliver(session);
    to_auth
        .send
        .send(encode_frame(&[2, 20]).unwrap())
        .await
        .unwrap();
    let mut membership = within(auth.accept()).await.unwrap();
    assert_eq!(membership.recv_frame().await.unwrap(), Some(vec![2, 20]));

    // A first frame no route claims is answered as unknown.
    let (mut stranger, session) = incoming(endpoint());
    router.deliver(session);
    stranger
        .send
        .send(encode_frame(&[9]).unwrap())
        .await
        .unwrap();
    assert_eq!(answer(&mut stranger).await, Some(Refusal::Unknown));
    drop((to_store, to_auth));
}

/// What the router said to `remote` before ending: the session is marked
/// taken, then one refusal frame, then this side's clean end.
async fn answer(remote: &mut TransportSession) -> Option<Refusal> {
    let mut decoder = FrameDecoder::with_admit_marker();
    let mut items = Vec::new();
    loop {
        match within(remote.receive.recv()).await {
            Ok(Some(chunk)) => {
                decoder.push(&chunk).unwrap();
                while let Some(item) = decoder.next_item().unwrap() {
                    items.push(item);
                }
            }
            Ok(None) => break,
            Err(error) => panic!("the answer was reset away: {error:?}"),
        }
    }
    match items.as_slice() {
        [Item::Taken, Item::Frame(frame)] => Refusal::of(frame),
        other => panic!("unexpected answer: {other:?}"),
    }
}

#[tokio::test]
async fn a_session_handed_to_nobody_is_told_why_before_it_ends() {
    let egress = Arc::new(FakeEgress::default());
    let router = router(&egress);
    // Route 1 exists in this build but nothing listens on it: unavailable.
    let _store = router.port(0).listen().await.unwrap();
    let (mut remote, session) = incoming(endpoint());
    router.deliver(session);
    remote
        .send
        .send(encode_frame(&[2, 21]).unwrap())
        .await
        .unwrap();
    assert_eq!(answer(&mut remote).await, Some(Refusal::Unavailable));
    // A first frame no route names: unknown.
    let (mut remote, session) = incoming(endpoint());
    router.deliver(session);
    remote.send.send(encode_frame(&[7]).unwrap()).await.unwrap();
    assert_eq!(answer(&mut remote).await, Some(Refusal::Unknown));
    // The frames are this router's own and no session's.
    for refusal in [Refusal::Unknown, Refusal::Unavailable] {
        assert_eq!(Refusal::of(&refusal.frame()), Some(refusal));
        assert_eq!(refusal.frame()[1], ROUTER_FAMILY);
    }
    assert_eq!(Refusal::of(&[1, 0, 1, 3]), None);
}

#[tokio::test]
async fn the_consumers_accept_marks_a_session_taken_once() {
    let egress = Arc::new(FakeEgress::default());
    let router = router(&egress);
    let mut store = router.port(0).listen().await.unwrap();
    let (mut owner, session) = incoming(endpoint());
    router.deliver(session);
    owner.send.send(encode_frame(&[1]).unwrap()).await.unwrap();
    let taken = within(store.accept()).await.unwrap();
    taken.admit().await.unwrap();
    let mut decoder = FrameDecoder::with_admit_marker();
    let mut items = Vec::new();
    while items.len() < 2 {
        decoder
            .push(&within(owner.receive.recv()).await.unwrap().unwrap())
            .unwrap();
        while let Some(item) = decoder.next_item().unwrap() {
            items.push(item);
        }
    }
    assert_eq!(items, vec![Item::Taken, Item::Admit]);
    drop(taken);
}

#[tokio::test]
async fn the_registration_lives_while_any_consumer_listens() {
    let egress = Arc::new(FakeEgress::default());
    let router = router(&egress);
    let store = router.port(0).listen().await.unwrap();
    let auth = router.port(1).listen().await.unwrap();
    drop(store);
    assert_eq!(listens(&egress), vec![true], "auth still listens");
    // The Store's sessions are answered as unavailable while it does not
    // listen.
    let (mut late, session) = incoming(endpoint());
    router.deliver(session);
    late.send.send(encode_frame(&[1]).unwrap()).await.unwrap();
    assert_eq!(answer(&mut late).await, Some(Refusal::Unavailable));
    // The Store listening again joins the same registration.
    let store = router.port(0).listen().await.unwrap();
    assert_eq!(listens(&egress), vec![true]);
    drop(store);
    drop(auth);
    within(async {
        while listens(&egress) != vec![true, false] {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    // And a consumer that listens at once after registers again.
    let _again = within(router.port(1).listen()).await.unwrap();
    assert_eq!(listens(&egress), vec![true, false, true]);
}

#[tokio::test]
async fn a_lost_registration_ends_every_consumers_listener() {
    let egress = Arc::new(FakeEgress::default());
    let router = router(&egress);
    let mut store = router.port(0).listen().await.unwrap();
    let mut auth = router.port(1).listen().await.unwrap();
    egress.lost.send_replace(true);
    assert_eq!(
        within(store.accept()).await.err(),
        Some(CollaboratorError::RegistrationLost)
    );
    assert_eq!(
        within(auth.accept()).await.err(),
        Some(CollaboratorError::RegistrationLost)
    );
    drop((store, auth));
    egress.lost.send_replace(false);
    let mut store = within(router.port(0).listen()).await.unwrap();
    let (to_store, session) = incoming(endpoint());
    router.deliver(session);
    to_store
        .send
        .send(encode_frame(&[1]).unwrap())
        .await
        .unwrap();
    assert!(within(store.accept()).await.is_ok());
}

#[tokio::test]
async fn the_known_set_is_every_consumers_merged_and_bounded() {
    let egress = Arc::new(FakeEgress::default());
    let router = router(&egress);
    let _store = router.port(0).listen().await.unwrap();
    let (a, b, c) = (endpoint(), endpoint(), endpoint());
    router.port(0).set_known_endpoints(vec![a, b]).unwrap();
    router.port(1).set_known_endpoints(vec![b, c]).unwrap();
    let mut merged = vec![a, b, c];
    merged.sort();
    assert_eq!(
        egress.known.lock().unwrap().last().unwrap().1,
        merged,
        "{merged:?}"
    );
    // A set that would push the union past the bound is refused, and the
    // route keeps the set it had.
    let many: Vec<_> = (0..MAX_KNOWN_ENDPOINTS - 1).map(|_| endpoint()).collect();
    assert_eq!(
        router.port(1).set_known_endpoints(many),
        Err(CollaboratorError::InvalidAddress)
    );
    router.port(0).set_known_endpoints(vec![a]).unwrap();
    let mut expected = vec![a, b, c];
    expected.sort();
    assert_eq!(egress.known.lock().unwrap().last().unwrap().1, expected);
}

#[tokio::test]
async fn a_consumer_dials_only_while_its_own_listener_lives() {
    let egress = Arc::new(FakeEgress::default());
    let router = router(&egress);
    let remote = endpoint();
    *egress.answer_with.lock().unwrap() = Some(principal(remote));
    let _store = router.port(0).listen().await.unwrap();
    assert_eq!(
        router
            .port(1)
            .open(CollaboratorAddress::new(remote))
            .await
            .err(),
        Some(CollaboratorError::Unavailable)
    );
    let opened = router
        .port(0)
        .open(CollaboratorAddress::new(remote))
        .await
        .unwrap();
    assert_eq!(opened.remote_endpoint(), remote);
}

#[test]
fn only_another_persons_device_on_the_collaborator_protocol_is_taken() {
    let (_, collaborator) = incoming(endpoint());
    assert!(Router::takes(&collaborator));
    let device: NetworkPrincipal = crate::tests::device_principal().into();
    let (_, other) = TransportSession::pair(device.clone(), device, collaborator_protocol(), 4);
    assert!(!Router::takes(&other));
}
