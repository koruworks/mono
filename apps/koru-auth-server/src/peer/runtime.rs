// SPDX-License-Identifier: MPL-2.0

//! The membership sessions of one root: who to dial, when, and what each
//! session becomes ([`run`]).
//!
//! **The roster is auth's.** For every workspace whose governance is open
//! and finalized ([`koru_auth_worker::Auth::workspaces`]) and not held
//! offline, and that this device has a member of, every other current member
//! is a pair to hold a session with, at the endpoint its pinned reference
//! names. Nothing here reads a Store.
//!
//! **Dialing, as the Live session dials.** A pair with no session and none
//! being dialed is dialed once it is past its back-off: the n-th failure
//! waits the n-th entry of [`Pace::backoff`], then the last. The side with
//! the higher endpoint waits [`Pace::higher_first`] before its first dial, so
//! the two sides of a pair rarely open at once. A membership that ended, or a
//! removal this side was told, waits the longest back-off, and then the
//! roster decides. At most [`DIALS`] dials run at once.
//!
//! **One session per pair.** When two sessions for the same pair are both
//! established (both sides dialed at once), each side keeps the one opened by
//! the lower endpoint, so both keep the same one.
//!
//! **Incoming sessions** come from the host; at most [`INCOMING`] answer at
//! once, the rest are dropped. A member removed while apart is answered with
//! its removal ([`super::notice`]).
//!
//! **Offline workspaces** are the host's to say ([`Offline`]): none is
//! dialed, and the sessions of one that goes offline end.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use koru_auth_core::repository::FactRepository;
use koru_auth_core::{ProfileId, WorkspaceId};
use koru_auth_worker::Auth;
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use super::handshake::{self, Answered, Established, member_of, own};
use super::notice::Notices;
use super::session::{self, Ended, Timing};
use super::{BoxFuture, Config, Failure, ProofSigner, Transport};

/// Dials in flight at once.
pub const DIALS: usize = 8;

/// Incoming sessions answering at once.
pub const INCOMING: usize = 4;

/// Signatures in flight at once, both directions together: one, leaving the
/// device signer's other places to the Store and the Owner's own actions.
pub const SIGNING: usize = 1;

/// The host's way to reach another member's device: a session to the
/// endpoint, which the transport authenticates, or `None`. And the endpoints
/// the roster names, which a host may treat as known.
pub trait Dialer: Send + Sync {
    fn open(&self, endpoint: [u8; 32]) -> BoxFuture<'_, Option<Box<dyn Transport>>>;
    fn set_known(&self, endpoints: Vec<[u8; 32]>);
}

/// The workspaces held offline now, as the host says them. A host with no
/// such setting passes a channel that never changes from empty.
pub type Offline = watch::Receiver<Arc<BTreeSet<WorkspaceId>>>;

/// The pace of the runtime itself.
#[derive(Clone, Copy, Debug)]
pub struct Pace {
    /// How often the roster is read again.
    pub scan: Duration,
    /// The wait before dialing a pair again: the n-th failure waits the n-th
    /// entry, then the last.
    pub backoff: [Duration; 6],
    /// The higher endpoint's wait before its first dial of a pair.
    pub higher_first: Duration,
    /// A held session's pace.
    pub session: Timing,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            scan: Duration::from_secs(1),
            backoff: [1, 2, 5, 10, 30, 60].map(Duration::from_secs),
            higher_first: Duration::from_secs(3),
            session: Timing::default(),
        }
    }
}

/// One pair: the workspace and the other member's Profile.
type Key = (WorkspaceId, ProfileId);

/// Everything a run needs from its host.
pub struct Host {
    pub dialer: Arc<dyn Dialer>,
    pub signer: Arc<dyn ProofSigner>,
    pub offline: Offline,
    pub incoming: mpsc::Receiver<Box<dyn Transport>>,
    pub config: Config,
    pub pace: Pace,
}

struct Held {
    /// The endpoint of the side that opened it.
    opener: [u8; 32],
    serial: u64,
    stop: watch::Sender<bool>,
}

/// What a dial or an answer came to.
enum Outcome {
    Dialed(Key, Result<Established, Failure>),
    Answered(Result<Answered, Failure>),
}

/// Hold this root's membership sessions until `stop` turns true. See the
/// module documentation.
pub async fn run<R: FactRepository + Send + 'static>(
    auth: Arc<Auth<R>>,
    mut host: Host,
    mut stop: watch::Receiver<bool>,
) {
    let places = Arc::new(Semaphore::new(SIGNING));
    let answering = Arc::new(Semaphore::new(INCOMING));
    let notices = Arc::new(Notices::default());
    let mut work: JoinSet<Outcome> = JoinSet::new();
    let mut sessions: JoinSet<(Key, u64, Ended)> = JoinSet::new();
    let mut held: BTreeMap<Key, Held> = BTreeMap::new();
    let mut dialing: BTreeSet<Key> = BTreeSet::new();
    // Each pair's failures so far, when it may be dialed next, and when it
    // was first seen (for the higher endpoint's first wait).
    let mut backoff: BTreeMap<Key, (usize, Instant)> = BTreeMap::new();
    let mut seen: BTreeMap<Key, Instant> = BTreeMap::new();
    let mut serial = 0u64;
    let mut scan = tokio::time::interval(host.pace.scan);
    scan.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut known: Vec<[u8; 32]> = Vec::new();
    loop {
        tokio::select! {
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() {
                    break;
                }
            }
            incoming = host.incoming.recv() => {
                let Some(transport) = incoming else { break };
                // Past the bound it is dropped, which ends it.
                let Ok(place) = answering.clone().try_acquire_owned() else { continue };
                let (auth, signer, places, notices) =
                    (auth.clone(), host.signer.clone(), places.clone(), notices.clone());
                let config = host.config;
                work.spawn(async move {
                    let answered = handshake::respond(
                        &auth, signer.as_ref(), &places, config, transport, Some(&notices),
                    )
                    .await;
                    drop(place);
                    Outcome::Answered(answered)
                });
            }
            _ = scan.tick() => {
                let offline = host.offline.borrow().clone();
                // Sessions of a workspace now offline end.
                for (key, session) in &held {
                    if offline.contains(&key.0) {
                        session.stop.send_replace(true);
                    }
                }
                let (wanted, endpoints) = roster(&auth, &offline);
                if endpoints != known {
                    host.dialer.set_known(endpoints.clone());
                    known = endpoints;
                }
                let now = Instant::now();
                for want in wanted {
                    let key = (want.workspace, want.peer);
                    let first = *seen.entry(key).or_insert(now);
                    if held.contains_key(&key)
                        || dialing.contains(&key)
                        || dialing.len() >= DIALS
                        || backoff.get(&key).is_some_and(|(_, next)| now < *next)
                        || (want.higher
                            && !backoff.contains_key(&key)
                            && now.duration_since(first) < host.pace.higher_first)
                    {
                        continue;
                    }
                    dialing.insert(key);
                    let (auth, dialer, signer, places) =
                        (auth.clone(), host.dialer.clone(), host.signer.clone(), places.clone());
                    let config = host.config;
                    work.spawn(async move {
                        let opened = match dialer.open(want.endpoint).await {
                            Some(transport) => handshake::open(
                                &auth, signer.as_ref(), &places, config, transport, key.0, key.1,
                            )
                            .await,
                            None => Err(Failure::Closed),
                        };
                        Outcome::Dialed(key, opened)
                    });
                }
                // A pair the roster no longer names forgets its history.
                seen.retain(|key, _| held.contains_key(key) || dialing.contains(key) || backoff.contains_key(key) || roster_names(&auth, key));
            }
            Some(done) = work.join_next(), if !work.is_empty() => {
                let Ok(outcome) = done else { continue };
                let established = match outcome {
                    Outcome::Dialed(key, opened) => {
                        dialing.remove(&key);
                        match opened {
                            Ok(established) => Some(established),
                            Err(failure) => {
                                let longest = matches!(failure, Failure::Removed);
                                failed(&mut backoff, key, &host.pace, longest);
                                None
                            }
                        }
                    }
                    Outcome::Answered(Ok(Answered::Established(established))) => Some(established),
                    Outcome::Answered(_) => None,
                };
                let Some(established) = established else { continue };
                let key = (established.workspace, established.peer.actor.profile);
                // Nothing is held for a workspace offline now; dropping the
                // session ends it.
                if host.offline.borrow().contains(&key.0) {
                    continue;
                }
                let opener = if established.opener {
                    established.own_endpoint
                } else {
                    established.peer.reference.actor().endpoint
                };
                // One session per pair: the one the lower endpoint opened.
                if let Some(current) = held.get(&key) {
                    if current.opener <= opener {
                        continue;
                    }
                    current.stop.send_replace(true);
                }
                serial += 1;
                let (stop_session, stopped) = watch::channel(false);
                held.insert(key, Held { opener, serial, stop: stop_session });
                backoff.remove(&key);
                let (auth, timing, this) = (auth.clone(), host.pace.session, serial);
                sessions.spawn(async move {
                    (key, this, session::hold(auth, established, timing, stopped).await)
                });
            }
            Some(ended) = sessions.join_next(), if !sessions.is_empty() => {
                let Ok((key, this, ended)) = ended else { continue };
                if held.get(&key).is_some_and(|current| current.serial == this) {
                    held.remove(&key);
                    failed(&mut backoff, key, &host.pace, ended == Ended::MembershipOver);
                }
            }
        }
    }
    for session in held.values() {
        session.stop.send_replace(true);
    }
    work.abort_all();
    while sessions.join_next().await.is_some() {}
}

/// A dial or a session ended: the pair waits its next back-off, or the
/// longest one.
fn failed(backoff: &mut BTreeMap<Key, (usize, Instant)>, key: Key, pace: &Pace, longest: bool) {
    let last = pace.backoff.len() - 1;
    let entry = backoff.entry(key).or_insert((0, Instant::now()));
    let step = if longest { last } else { entry.0.min(last) };
    entry.0 = (step + 1).min(last);
    entry.1 = Instant::now() + pace.backoff[step];
}

/// One pair the roster names.
struct Want {
    workspace: WorkspaceId,
    peer: ProfileId,
    endpoint: [u8; 32],
    /// Whether this side's endpoint is the higher of the two.
    higher: bool,
}

/// Every pair the roster names now, and the endpoints they are at.
fn roster<R: FactRepository>(
    auth: &Auth<R>,
    offline: &BTreeSet<WorkspaceId>,
) -> (Vec<Want>, Vec<[u8; 32]>) {
    let mut wanted = Vec::new();
    let mut endpoints = BTreeSet::new();
    for workspace in auth.workspaces() {
        if offline.contains(&workspace) {
            continue;
        }
        let Some((own, view)) = own(auth, workspace) else {
            continue;
        };
        for member in view.projection.member_views() {
            if member.profile == own.member.actor.profile {
                continue;
            }
            let Some(peer) = member_of(&view, member.profile) else {
                continue;
            };
            let endpoint = peer.reference.actor().endpoint;
            if endpoint == own.endpoint {
                continue;
            }
            endpoints.insert(endpoint);
            wanted.push(Want {
                workspace,
                peer: member.profile,
                endpoint,
                higher: own.endpoint > endpoint,
            });
        }
    }
    (wanted, endpoints.into_iter().collect())
}

/// Whether the roster still names `key`.
fn roster_names<R: FactRepository>(auth: &Auth<R>, (workspace, peer): &Key) -> bool {
    own(auth, *workspace).is_some_and(|(_, view)| member_of(&view, *peer).is_some())
}

#[cfg(test)]
mod tests;
