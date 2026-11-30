// SPDX-License-Identifier: MPL-2.0

//! The one writer of auth's identity state: the Agent's control
//! publications (a session's begin and end, its authorization snapshot, the
//! Profiles this device speaks for) turned into auth's values, and the device
//! identity fetched from the supervised bridge.
//!
//! **One writer, owned by whoever holds the bridge.** Auth's
//! [`koru_auth_server::Identity`] is read by every worker of a root: the
//! Store's local fence ([`crate::local_authority::LocalAuthority`]) and
//! auth's own membership session. It must be written in one place, by the
//! host that receives the Agent's control session and holds the bridge the
//! identity comes from: the gateway, which constructs this feed, runs its
//! refresher ([`refresh`]) and hands it to the Store worker. A Store with no
//! gateway above it makes its own.
//!
//! The rules of each publication are auth's and are described in
//! [`crate::local_authority`]'s header; nothing here decides anything but
//! when to fetch the identity again.

use std::sync::Arc;

use koru_auth_server::Identity;
use koru_auth_server::identity::{
    Authorization, BindingList, Inputs, SessionId, Signals, decode_bindings, fetched_for,
};
use koru_device::DeviceId;
use koru_store_api::creation::Composition;
use koru_store_core::creation::{Context, Mode};
use koru_sync_control::{AuthorizationSnapshot, ControlSessionId, LocalBindingsSnapshot};

/// Auth's name for a control session.
fn session_id(session: ControlSessionId) -> SessionId {
    SessionId(*session.as_uuid().as_bytes())
}

fn device_bytes(device: DeviceId) -> [u8; 16] {
    *device.as_uuid().as_bytes()
}

pub struct IdentityFeed {
    /// Auth's identity state and its fence.
    pub(crate) state: Arc<Identity>,
    /// The identity refresh epoch auth last asked a fetch for. Sent after
    /// the swap that needs a fresh identity, so the refresher never wakes to
    /// inputs it has already seen.
    refresh: tokio::sync::watch::Sender<u64>,
    /// Bumped after every swap that may give a reader something new: a new
    /// binding list, or a newly installed identity.
    pub(crate) retention: tokio::sync::watch::Sender<u64>,
}

impl IdentityFeed {
    pub fn new(state: Arc<Identity>) -> Arc<Self> {
        Arc::new(Self {
            state,
            refresh: tokio::sync::watch::channel(0).0,
            retention: tokio::sync::watch::channel(0).0,
        })
    }

    /// Auth's identity state this feed writes.
    pub fn identity(&self) -> &Arc<Identity> {
        &self.state
    }

    /// Counts identity installations and binding publications: a hint to
    /// recheck, not an authority generation or proof of readiness.
    pub fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.retention.subscribe()
    }

    /// A new control session: everything admitted under the last one drains,
    /// and nothing is admitted until this session's snapshot and identity.
    pub fn begin(&self, session: ControlSessionId) {
        self.state.begin(session_id(session));
    }

    /// The control session ended. A session that is not the current one is
    /// ignored, so a late end cannot revoke its successor.
    pub fn end(&self, session: ControlSessionId) {
        self.state.end(session_id(session));
    }

    /// The Agent's authorization publication for the live session, after the
    /// `ControlHost` validated it and released its mutex. Another session or
    /// a sequence that is not newer is ignored. An unchanged fingerprint and
    /// local device only advance the sequence, with no drain, and keep the
    /// identity; if there is none it is asked for again. Anything else
    /// revokes, clears the identity and asks for it again.
    pub fn authorized(&self, snapshot: &AuthorizationSnapshot) {
        let signals = self.state.authorized(&Authorization {
            session: session_id(snapshot.session_id),
            sequence: snapshot.sequence,
            fingerprint: snapshot.evidence_fingerprint,
            local_device: device_bytes(snapshot.local_device),
        });
        self.raise(signals);
    }

    /// One identity fetch for the inputs currently waiting for one. The
    /// bridge call runs outside every lock; the result installs only if the
    /// epoch it was fetched under is still current and the issuer is this
    /// snapshot's local device. Any error, LegacyUnsealed and a missing
    /// issuer leave the identity absent until the next publication. The swap
    /// itself drains, so it runs on a blocking task, never on a Tokio worker.
    pub async fn refresh_identity(self: &Arc<Self>, creation: &Composition) {
        let Some(waiting) = self.waiting() else {
            return;
        };
        let identity = match creation.context().await {
            Ok(Context {
                mode: Mode::RequiredIssuer,
                issuer: Some(identity),
            }) if identity.device == waiting.local_device => identity,
            Ok(Context {
                mode: Mode::RequiredIssuer,
                issuer: Some(_),
            }) => {
                tracing::warn!("local authority: the bridge names another device; none installed");
                return;
            }
            Ok(_) => {
                tracing::debug!("local authority: no supervised issuer; no identity installed");
                return;
            }
            Err(error) => {
                tracing::info!(
                    code = error.code().as_str(),
                    "local authority: the device identity is unavailable until the next publication"
                );
                return;
            }
        };
        // Cheaply first, so a stale fetch does not even reach a blocking
        // task; auth checks again under the write side.
        if !self
            .waiting()
            .is_some_and(|now| fetched_for(&now, &waiting))
        {
            return;
        }
        let state = Arc::clone(&self.state);
        let installed =
            tokio::task::spawn_blocking(move || state.install_identity(&waiting, identity)).await;
        if installed.is_err() {
            tracing::warn!("local authority: the identity swap did not complete");
        }
        self.retention.send_modify(|count| *count += 1);
    }

    /// The Agent's binding list for the live session, after the
    /// `ControlHost` validated it and released its mutex, and before the
    /// response is written. Another session, no authorization yet, or a
    /// sequence that is not newer is ignored. An unchanged list only advances
    /// the sequence, with no drain; any other list (a Profile added, removed
    /// or given another reference) revokes, drains what was admitted, and
    /// installs it. A list for another device than the snapshot's binds
    /// nothing.
    pub fn bindings_replaced(&self, snapshot: &LocalBindingsSnapshot) {
        let signals = self.state.bindings_replaced(&BindingList {
            session: session_id(snapshot.session_id),
            sequence: snapshot.sequence,
            local_device: device_bytes(snapshot.local_device),
            bindings: Arc::new(decode_bindings(
                snapshot
                    .bindings
                    .iter()
                    .map(|binding| (binding.profile, binding.reference.as_slice())),
            )),
        });
        self.raise(signals);
    }

    /// A binding list the `ControlHost` refused for `session`: nothing it
    /// published stays bound while the Agent is told so. Drains when there
    /// was anything to withdraw; another session is ignored.
    pub fn withdraw_bindings(&self, session: ControlSessionId) {
        self.state.withdraw_bindings(session_id(session));
    }

    /// After a publication was applied and auth released every lock: wake
    /// the identity fetch and the readers, as auth asks.
    fn raise(&self, signals: Signals) {
        if let Some(epoch) = signals.refresh {
            self.refresh.send_replace(epoch);
        }
        if signals.published {
            self.retention.send_modify(|count| *count += 1);
        }
    }

    /// The inputs of the live session that still need an identity.
    pub(crate) fn waiting(&self) -> Option<Arc<Inputs>> {
        self.state.waiting()
    }
}

/// The first wait before the identity refresher retries a missing identity
/// on its own, and the longest: it doubles in between.
const RETRY_FIRST: std::time::Duration = std::time::Duration::from_secs(1);
const RETRY_LONGEST: std::time::Duration = std::time::Duration::from_secs(30);

/// The identity refresher: one fetch per epoch, restarted when the epoch
/// moves mid-fetch, and retried with a bounded backoff (1 s doubling to 30 s)
/// while a session holds inputs that still have no identity. One fetch at a
/// time, outside every fence lock, on the runtime, never from a Store worker
/// turn; the install itself runs on a blocking task. Runs for as long as
/// its host does.
pub async fn refresh(feed: Arc<IdentityFeed>, creation: Composition) {
    refresh_with_backoff(feed, creation, RETRY_FIRST, RETRY_LONGEST).await
}

pub(crate) async fn refresh_with_backoff(
    feed: Arc<IdentityFeed>,
    creation: Composition,
    first: std::time::Duration,
    longest: std::time::Duration,
) {
    let mut epochs = feed.refresh.subscribe();
    let mut backoff = first;
    loop {
        epochs.borrow_and_update();
        tokio::select! {
            () = feed.refresh_identity(&creation) => {}
            changed = epochs.changed() => {
                if changed.is_err() {
                    return;
                }
                backoff = first;
                continue;
            }
        }
        if feed.waiting().is_some() {
            // Still none for a live session: retry after the backoff, or at
            // once when a publication moves the epoch first.
            tokio::select! {
                changed = epochs.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    backoff = first;
                }
                () = tokio::time::sleep(backoff) => {
                    backoff = (backoff * 2).min(longest);
                }
            }
            continue;
        }
        backoff = first;
        if epochs.changed().await.is_err() {
            return;
        }
    }
}
