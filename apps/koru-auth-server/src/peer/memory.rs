// SPDX-License-Identifier: MPL-2.0

//! An in-memory transport and network for the membership session, for a
//! host's tests (`test-support`) and this crate's own: sessions between
//! endpoints in one process, with no channel underneath.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use super::runtime::Dialer;
use super::{BoxFuture, FrameSender, Transport};

struct Sending(Mutex<Option<mpsc::Sender<Vec<u8>>>>);

impl FrameSender for Sending {
    fn send(&self, frame: Vec<u8>) -> BoxFuture<'_, bool> {
        let sender = self.0.lock().ok().and_then(|sender| sender.clone());
        Box::pin(async move {
            match sender {
                Some(sender) => sender.send(frame).await.is_ok(),
                None => false,
            }
        })
    }
}

/// One side of an in-memory session.
pub struct Memory {
    remote: [u8; 32],
    sending: Arc<Sending>,
    receiving: mpsc::Receiver<Vec<u8>>,
    /// Whether this side admitted the session.
    pub admitted: Arc<AtomicBool>,
}

impl Transport for Memory {
    fn remote_endpoint(&self) -> [u8; 32] {
        self.remote
    }
    fn sender(&self) -> Arc<dyn FrameSender> {
        self.sending.clone()
    }
    fn recv(&mut self) -> BoxFuture<'_, Option<Vec<u8>>> {
        Box::pin(self.receiving.recv())
    }
    fn admit(&self) -> BoxFuture<'_, bool> {
        self.admitted.store(true, Ordering::SeqCst);
        Box::pin(async { true })
    }
    fn cancel(&self) {
        if let Ok(mut sending) = self.sending.0.lock() {
            sending.take();
        }
    }
    fn finish(&self) {
        self.cancel();
    }
}

/// A session between endpoints `a` and `b`: `a`'s side sees `b` as its
/// remote, and the other way round.
pub fn pair(a: [u8; 32], b: [u8; 32]) -> (Memory, Memory) {
    let (to_b, from_a) = mpsc::channel(64);
    let (to_a, from_b) = mpsc::channel(64);
    (
        Memory {
            remote: b,
            sending: Arc::new(Sending(Mutex::new(Some(to_b)))),
            receiving: from_b,
            admitted: Arc::new(AtomicBool::new(false)),
        },
        Memory {
            remote: a,
            sending: Arc::new(Sending(Mutex::new(Some(to_a)))),
            receiving: from_a,
            admitted: Arc::new(AtomicBool::new(false)),
        },
    )
}

/// Every device's inbox, by endpoint: where a dial to that endpoint lands.
#[derive(Default)]
pub struct Network {
    inboxes: Mutex<BTreeMap<[u8; 32], mpsc::Sender<Box<dyn Transport>>>>,
}

impl Network {
    /// A device at `endpoint` joins: its dialer, and the incoming sessions
    /// its runtime answers.
    pub fn join(
        self: &Arc<Self>,
        endpoint: [u8; 32],
    ) -> (Arc<NetworkDialer>, mpsc::Receiver<Box<dyn Transport>>) {
        let (inbox, incoming) = mpsc::channel(8);
        if let Ok(mut inboxes) = self.inboxes.lock() {
            inboxes.insert(endpoint, inbox);
        }
        let dialer = Arc::new(NetworkDialer {
            network: self.clone(),
            me: endpoint,
            opens: AtomicUsize::new(0),
            reachable: AtomicBool::new(true),
        });
        (dialer, incoming)
    }
}

/// One device's dialer onto a [`Network`].
pub struct NetworkDialer {
    network: Arc<Network>,
    me: [u8; 32],
    /// How many dials it made.
    pub opens: AtomicUsize,
    /// Whether its dials reach anyone.
    pub reachable: AtomicBool,
}

impl Dialer for NetworkDialer {
    fn open(&self, endpoint: [u8; 32]) -> BoxFuture<'_, Option<Box<dyn Transport>>> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        let inbox = self
            .reachable
            .load(Ordering::SeqCst)
            .then(|| {
                self.network
                    .inboxes
                    .lock()
                    .ok()
                    .and_then(|inboxes| inboxes.get(&endpoint).cloned())
            })
            .flatten();
        let me = self.me;
        Box::pin(async move {
            let inbox = inbox?;
            let (local, remote) = pair(me, endpoint);
            inbox.send(Box::new(remote)).await.ok()?;
            Some(Box::new(local) as Box<dyn Transport>)
        })
    }
    fn set_known(&self, _: Vec<[u8; 32]>) {}
}
