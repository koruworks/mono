// SPDX-License-Identifier: MPL-2.0

use super::*;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use koru_agent_wire::{FromShell, Request};

const BOUND: Duration = Duration::from_secs(10);

/// What the loop was told, in order: `true` for `ShellArrived`, `false` for
/// `ShellSaid`, with the connection each named.
type Told = Arc<Mutex<Vec<(bool, ConnectionId, Option<u32>)>>>;

fn said_count(told: &Told) -> usize {
    told.lock()
        .unwrap()
        .iter()
        .filter(|(arrived, ..)| !arrived)
        .count()
}

/// **The smoke run's refused grant.** A window's first request is already on
/// the wire when the accept thread adopts its socket — it asks for its
/// first-party grant the moment it is welcomed. The loop must hear that the
/// shell arrived, with its pid, before it hears anything the shell said, or
/// the grant is handled with no pid and refused as unverified.
///
/// Made deterministic rather than lucky: the hand-over (which runs between
/// the adoption and `ShellArrived`) waits for a request to be raised. Reading
/// the socket before `ShellArrived` makes one appear inside that window and
/// the order comes out wrong; reading it after leaves the window empty.
#[test]
fn a_shells_first_request_reaches_the_loop_after_its_arrival_and_pid() {
    let root = tempfile::tempdir().unwrap();
    let endpoint =
        koru_ipc::Endpoint::for_service_root(koru_ipc::AGENT, koru_channel::segment(), root.path())
            .unwrap();
    let listener = Listener::bind(endpoint.clone()).unwrap();
    let shell = std::thread::spawn(move || {
        let mut stream = koru_ipc::connect(&endpoint).unwrap();
        koru_ipc::frame::write_frame(
            &mut stream,
            FRAME_VERSION,
            &FromShell::Request {
                id: 1,
                body: Request::RequestFirstPartyGrant,
            },
        )
        .unwrap();
        // Held open until the test is done reading it.
        stream
    });
    let stream = listener.accept().unwrap();
    let pid = koru_ipc::peer_pid(&stream);
    let _shell = shell.join().unwrap();

    let told: Told = Arc::default();
    let sink = Arc::clone(&told);
    let waker = Waker::new(move |event| match event {
        AgentEvent::ShellArrived { connection, pid } => {
            sink.lock().unwrap().push((true, connection, pid));
        }
        AgentEvent::ShellSaid { connection, .. } => {
            sink.lock().unwrap().push((false, connection, None));
        }
        _ => {}
    });
    let adopted = Mutex::new(Vec::new());
    let id = ConnectionId(8);
    welcome(id, pid, stream, &waker, &|connection| {
        // Between adoption and `ShellArrived`: a request read now would be
        // raised now.
        let started = Instant::now();
        while said_count(&told) == 0 && started.elapsed() < Duration::from_millis(500) {
            std::thread::sleep(Duration::from_millis(5));
        }
        adopted.lock().unwrap().push(connection);
    });

    let started = Instant::now();
    while said_count(&told) == 0 {
        assert!(started.elapsed() < BOUND, "the request was never read");
        std::thread::sleep(Duration::from_millis(5));
    }
    let told = told.lock().unwrap().clone();
    assert_eq!(
        told,
        vec![(true, id, pid), (false, id, None)],
        "the shell's request reached the loop before its arrival and pid"
    );
    assert_eq!(adopted.lock().unwrap().len(), 1);
}
