// SPDX-License-Identifier: MPL-2.0

//! One collaborator registration shared by several consumers, chosen per
//! session by its first frame.
//!
//! **Why one registration.** The transport owner keeps exactly one
//! collaborator registration and one protocol (`koru/collab/1`): a second
//! registration replaces the first, and every collaborator session goes to
//! the one acceptor. Over the desktop bridge the registration even belongs to
//! the Link. So two consumers on this device (the Store's sessions, and auth's
//! membership session) cannot each listen; they share this one, and a session
//! goes to whichever consumer its first frame names.
//!
//! **What a consumer sees is a [`CollaboratorPort`] like any other**
//! ([`RouterPort`]). It listens, accepts, opens and names its known endpoints
//! exactly as it would on the channel itself:
//!
//! - The registration is held while any consumer listens, and withdrawn when
//!   the last one stops. A registration the owner loses ends every
//!   consumer's listener; each listens again, as it would.
//! - An incoming session is read for its first frame (within
//!   [`FIRST_FRAME_WAIT`], before anyone takes it: the owner's bound for an
//!   untaken session is not the remote's fault), the classifier names a
//!   route, and the session is queued for that route's listener with the
//!   frame put back, so the consumer reads it as the first frame. The
//!   consumer's listener marks it taken, so the owner's admission clock runs
//!   from the consumer's accept, as before. A session whose route has no
//!   listener, whose queue is full, or whose first frame names no route, is
//!   reset.
//! - The known endpoints are the union of every consumer's set.
//! - A consumer dials only while its own listener lives.
//!
//! Nothing here reads past the first frame, and nothing here decides who a
//! remote is: that stays each consumer's, from signed governance.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use koru_device::ReplicationEndpointId;
use tokio::sync::{Semaphore, mpsc, watch};

use super::{
    BoxFuture, CollaboratorAddress, CollaboratorError, CollaboratorListener, CollaboratorPort,
    CollaboratorSession, EdgeCollaboratorPort, INCOMING_QUEUE, MAX_KNOWN_ENDPOINTS,
    collaborator_protocol,
};
use crate::{NetworkEgress, NetworkPrincipal, TransportSession};

/// How long an incoming session may take to send its first frame before it
/// is reset. Well inside the owner's 10-second bound for a session nobody
/// has taken yet; an honest remote sends its first frame as it opens.
pub const FIRST_FRAME_WAIT: Duration = Duration::from_secs(5);

/// Incoming sessions whose first frame is being read at once. More are reset
/// at once: a stranger that opens and says nothing holds one of these until
/// [`FIRST_FRAME_WAIT`], and no more than this many.
pub const READING: usize = INCOMING_QUEUE * 2;

/// How long, and how often, registering waits for a registration the last
/// route just withdrew to be let go.
const RELISTEN_WAIT: Duration = Duration::from_millis(20);
const RELISTEN_ATTEMPTS: usize = 25;

/// Names the route a session's first frame belongs to, or `None` to refuse
/// it. Must be cheap and must not block: it runs once per incoming session.
pub type Classifier = Arc<dyn Fn(&[u8]) -> Option<usize> + Send + Sync>;

/// One shared registration. Cheap to clone; every clone is the same router.
#[derive(Clone)]
pub struct Router {
    shared: Arc<Shared>,
}

struct Shared {
    edge: EdgeCollaboratorPort,
    classify: Classifier,
    reading: Arc<Semaphore>,
    state: Mutex<State>,
    /// Held while the registration is being made, so two consumers that
    /// start at once make it once.
    registering: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct State {
    /// Each route's listener, while it lives: its generation and its queue.
    routes: BTreeMap<usize, (u64, mpsc::Sender<CollaboratorSession>)>,
    /// Each route's known endpoints.
    known: BTreeMap<usize, Vec<ReplicationEndpointId>>,
    /// The registration on the channel, while any route listens.
    registration: Option<Registration>,
    next_generation: u64,
}

/// The channel's registration, owned by the task that accepts from it.
struct Registration {
    id: u64,
    /// Ends every route's listener when the owner loses the registration.
    ended: watch::Sender<bool>,
    pump: tokio::task::JoinHandle<()>,
}

impl Router {
    /// A router over `egress`'s collaborator channel. It registers nothing
    /// until a consumer listens.
    pub fn new(egress: Arc<dyn NetworkEgress>, classify: Classifier) -> Self {
        Self {
            shared: Arc::new(Shared {
                edge: EdgeCollaboratorPort::new(egress),
                classify,
                reading: Arc::new(Semaphore::new(READING)),
                state: Mutex::new(State::default()),
                registering: tokio::sync::Mutex::new(()),
            }),
        }
    }

    /// The consumer port for `route`. Each route has one listener at a time.
    pub fn port(&self, route: usize) -> RouterPort {
        RouterPort {
            router: self.clone(),
            route,
        }
    }

    /// Whether `session` belongs on the collaborator channel at all: another
    /// person's device, on the collaborator protocol. A host forwarding the
    /// owner's sessions sends exactly these to [`Self::deliver`].
    pub fn takes(session: &TransportSession) -> bool {
        matches!(session.principal, NetworkPrincipal::Collaborator { .. })
            && session.protocol == collaborator_protocol()
    }

    /// Hand one session the transport owner delivered.
    pub fn deliver(&self, session: TransportSession) {
        self.shared.edge.deliver(session);
    }

    /// The acceptor a session runtime installs to route collaborator
    /// sessions here.
    pub fn acceptor(&self) -> Arc<dyn Fn(TransportSession) + Send + Sync> {
        self.shared.edge.acceptor()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// The known set on the channel: every route's, merged.
    fn send_known(&self) -> Result<(), CollaboratorError> {
        let mut union: Vec<ReplicationEndpointId> =
            self.lock().known.values().flatten().copied().collect();
        union.sort();
        union.dedup();
        if union.len() > MAX_KNOWN_ENDPOINTS {
            return Err(CollaboratorError::InvalidAddress);
        }
        self.shared.edge.set_known_endpoints(union)
    }

    /// Make the channel's registration if no route holds it, and answer the
    /// signal that ends it.
    async fn register(&self) -> Result<watch::Receiver<bool>, CollaboratorError> {
        let _registering = self.shared.registering.lock().await;
        if let Some(registration) = self.lock().registration.as_ref() {
            return Ok(registration.ended.subscribe());
        }
        // A registration the last route just withdrew is let go when its
        // task ends, which the runtime does shortly: wait for that rather
        // than refuse a consumer that listened again at once.
        let mut attempts = 0;
        let listener = loop {
            match self.shared.edge.listen_marking(false).await {
                Err(CollaboratorError::AlreadyListening) if attempts < RELISTEN_ATTEMPTS => {
                    attempts += 1;
                    tokio::time::sleep(RELISTEN_WAIT).await;
                }
                other => break other?,
            }
        };
        let (ended, receiver) = watch::channel(false);
        let id = {
            let mut state = self.lock();
            state.next_generation += 1;
            state.next_generation
        };
        let pump = tokio::spawn(pump(
            Arc::downgrade(&self.shared),
            listener,
            id,
            ended.clone(),
        ));
        self.lock().registration = Some(Registration { id, ended, pump });
        Ok(receiver)
    }

    /// A route's listener ended: withdraw the registration once no route
    /// listens.
    fn release(&self, route: usize, generation: u64) {
        let registration = {
            let mut state = self.lock();
            if state
                .routes
                .get(&route)
                .is_some_and(|(held, _)| *held == generation)
            {
                state.routes.remove(&route);
            }
            if state.routes.is_empty() {
                state.registration.take()
            } else {
                None
            }
        };
        // Ending the task drops the channel's listener, which withdraws.
        if let Some(registration) = registration {
            registration.pump.abort();
        }
    }
}

/// Accept from the channel and route each session, until the registration
/// is lost or withdrawn.
async fn pump(
    shared: std::sync::Weak<Shared>,
    mut listener: CollaboratorListener,
    id: u64,
    ended: watch::Sender<bool>,
) {
    loop {
        let Ok(session) = listener.accept().await else {
            break;
        };
        let Some(router) = shared.upgrade().map(|shared| Router { shared }) else {
            break;
        };
        // A session beyond the reading bound is dropped, which resets it.
        let Ok(place) = router.shared.reading.clone().try_acquire_owned() else {
            continue;
        };
        tokio::spawn(async move {
            route(&router, session).await;
            drop(place);
        });
    }
    // Lost: every route's listener ends, and the next listen registers
    // again. Withdrawn: nobody is listening for this.
    if let Some(shared) = shared.upgrade() {
        let router = Router { shared };
        let mut state = router.lock();
        if state
            .registration
            .as_ref()
            .is_some_and(|registration| registration.id == id)
        {
            state.registration = None;
        }
    }
    ended.send_replace(true);
}

/// Read `session`'s first frame and queue it for its route. Anything that
/// does not fit is dropped here, which resets it.
async fn route(router: &Router, mut session: CollaboratorSession) {
    let Ok(Ok(Some(first))) = tokio::time::timeout(FIRST_FRAME_WAIT, session.recv_frame()).await
    else {
        return;
    };
    let Some(route) = (router.shared.classify)(&first) else {
        return;
    };
    let sender = router
        .lock()
        .routes
        .get(&route)
        .map(|(_, sender)| sender.clone());
    let Some(sender) = sender else {
        return;
    };
    session.unread(first);
    let _ = sender.try_send(session);
}

/// One consumer's way onto the shared registration.
#[derive(Clone)]
pub struct RouterPort {
    router: Router,
    route: usize,
}

impl RouterPort {
    fn listening(&self) -> bool {
        self.router.lock().routes.contains_key(&self.route)
    }
}

/// Withdraws a route's listener when it is dropped.
struct RouteGuard {
    router: Router,
    route: usize,
    generation: u64,
}

impl Drop for RouteGuard {
    fn drop(&mut self) {
        self.router.release(self.route, self.generation);
    }
}

impl CollaboratorPort for RouterPort {
    fn local_address(&self) -> BoxFuture<'_, Result<CollaboratorAddress, CollaboratorError>> {
        self.router.shared.edge.local_address()
    }

    fn listen(&self) -> BoxFuture<'_, Result<CollaboratorListener, CollaboratorError>> {
        Box::pin(async move {
            let (sender, incoming) = mpsc::channel(INCOMING_QUEUE);
            let generation = {
                let mut state = self.router.lock();
                if state.routes.contains_key(&self.route) {
                    return Err(CollaboratorError::AlreadyListening);
                }
                state.next_generation += 1;
                let generation = state.next_generation;
                // Installed before the registration is made, so it is held
                // for this route from the start.
                state.routes.insert(self.route, (generation, sender));
                generation
            };
            let guard = RouteGuard {
                router: self.router.clone(),
                route: self.route,
                generation,
            };
            let mut ended = self.router.register().await?;
            // A route that registers starts with the merged known set.
            let _ = self.router.send_known();
            Ok(CollaboratorListener::routed(
                incoming,
                Box::pin(async move {
                    let _ = ended.wait_for(|ended| *ended).await;
                }),
                Box::new(guard),
            ))
        })
    }

    fn open(
        &self,
        address: CollaboratorAddress,
    ) -> BoxFuture<'_, Result<CollaboratorSession, CollaboratorError>> {
        Box::pin(async move {
            if !self.listening() {
                return Err(CollaboratorError::Unavailable);
            }
            self.router.shared.edge.open(address).await
        })
    }

    fn set_known_endpoints(
        &self,
        mut endpoints: Vec<ReplicationEndpointId>,
    ) -> Result<(), CollaboratorError> {
        endpoints.sort();
        endpoints.dedup();
        if endpoints.len() > MAX_KNOWN_ENDPOINTS {
            return Err(CollaboratorError::InvalidAddress);
        }
        let previous = self.router.lock().known.insert(self.route, endpoints);
        let sent = self.router.send_known();
        if sent.is_err() {
            // The merged set would not fit: keep what this route had.
            let mut state = self.router.lock();
            match previous {
                Some(previous) => state.known.insert(self.route, previous),
                None => state.known.remove(&self.route),
            };
        }
        sent
    }
}

#[cfg(test)]
mod tests;
