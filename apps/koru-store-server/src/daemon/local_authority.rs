// SPDX-License-Identifier: MPL-2.0

//! The host-installed local collaboration authority: one fence around every
//! local collaboration effect, revoked by the Agent's own control publication.
//!
//! **The state and the fence are auth's** (identity-access P3.3):
//! [`koru_auth_server::Identity`] holds the control session, the Agent's
//! snapshot and binding list, the confirmed device identity, and the barrier
//! every effect is admitted through. This module is the Store's adapter over
//! it, and it only reads it: the control publications and the device
//! identity are written by the one [`crate::identity_feed::IdentityFeed`]
//! the host owns. It answers the Store's `TrustedBindings`,
//! `CurrentEvidence` and `LocalMember` ports in Store's error vocabulary,
//! adds the activation verdict (which needs what the Store read from its own
//! catalog), and runs the Store's retention task. The rules below are
//! enforced there and described here for the Store's reader.
//!
//! **What it decides, and what it does not.** It answers four things from
//! what this process already holds: whether a control session is live,
//! whether the Agent's latest authorization snapshot for it is the one an
//! effect was admitted under, which device this Store runs on (from the
//! supervised bridge's creation context, never from a caller), and whether a
//! signature was made by that device's own key. Whether a device may act for a
//! Profile is a [`LocalBindings`] verdict. The production value [`Published`]
//! (collaboration W1) binds exactly one thing per Profile: **this device, as
//! the origin of a Profile it created**, with the zero-edge binding reference
//! the Agent published for it ([`koru_sync_control::LocalBindingsSnapshot`]).
//! Every other actor, every other binding, every chain with edges and every
//! account-vouched reference refuses; with nothing published, everything
//! refuses. Nothing here may grow a fallback that permits.
//!
//! **What this Store checks, and what it takes from its Agent.** The Store
//! does **not** establish that this device created a Profile: that judgement
//! (a Welcome issuance this identity signed, paired with the Store's own
//! completed creation) is made by the Agent, and the Store **trusts the
//! publication** for it. The Store checks only what it holds itself: that the
//! published reference decodes, names its entry's Profile, is the zero-edge
//! claim of exactly the device identity its own bridge reported (device id,
//! key and endpoint; `verify_origin` on a zero-edge chain is structural, no
//! signature is involved), and that an actor carries exactly that reference's
//! evidence id. The trust boundary is the control endpoint, which is a
//! same-user local IPC socket: any process of this user that can speak control
//! 9 can publish a list. The Store deliberately does not confirm "created
//! here" from the first workspace's seal, because a person who deletes that
//! workspace must not lose their Profile's authority.
//!
//! **History is as narrow as current authority.**
//! [`TrustedBindings::historical_key`] answers with this device's key only for
//! an actor the published list binds (that Profile, that evidence id, this
//! device), never for any actor that merely names this device.
//! **Activation** needs, besides a current actor, the creation seal this
//! device issued for exactly that workspace, and the workspace placed now in
//! the actor's own Profile ([`ActivationEvidence`], which the Store reads from
//! its own catalog, again inside the fence before it commits).
//!
//! **A change of the binding list is a change of authority**: it drains like
//! a fingerprint change, before the Agent's acknowledgement is written. An
//! unchanged list advances only the sequence. **A list is judged under one
//! snapshot's evidence**: every revoking snapshot (fingerprint or device
//! change) drops it with the identity, and nothing is current again until the
//! Agent's next list, which it sends after every snapshot. Re-arming with the
//! very list the snapshot dropped is covered by the snapshot's own drain and
//! installs without another; any other change drains. A sequence-only snapshot
//! keeps the list, because the evidence it was judged under did not move.
//!
//! **The identity is only as fresh as the evidence.** The Agent's fingerprint
//! covers this device's own public key and endpoint, so any fingerprint
//! change clears the installed identity and asks for it again: a device
//! re-keyed under the same id must not keep verifying old-key signatures.
//! Only a sequence-only publication (the peers moved, the evidence did not)
//! keeps it, and one that finds no identity asks again too, as does a binding
//! list that arrives with no identity. While a session holds inputs with no
//! identity, the refresher also retries on its own, with a bounded backoff
//! ([`refresh`]), so a bridge that failed at session start does not leave
//! every Profile without authority until the evidence next changes.
//!
//! **An identity present while effects run** (reconsidered for W1, unchanged):
//! the refresher installs an identity only into inputs that have none, and
//! without one nothing is admitted, so its drain never waits on an effect. A
//! present identity is never replaced in place: it leaves only through a
//! revoking `replace` (a fingerprint or device change, a session's begin or
//! end), which drains first. The published binding must also name exactly
//! that identity, so the bridge's answer and the Agent's publication, two
//! channels, have to agree before anyone is bound.
//!
//! **The fence is two things, as the peer fence is** (STORE.md, "The fence is
//! two things"). `active` is an atomic any check reads at any depth; the
//! `barrier` is an `RwLock<()>` that only [`TrustedBindings::with_current`]
//! and [`CurrentEvidence::with_batch`] take, once each. The Store calls
//! `check_current`, `check_activation` and `verify_history` again *inside*
//! `with_current`, on the worker thread that holds the Store mutex, so a
//! second read there would queue behind a revoking writer that is itself
//! waiting for the first read: the Store would never answer again.
//!
//! Lock order: Store mutex (worker), then `barrier` (read), then the SQL
//! writer inside the effect. A revocation takes `barrier` (write) and then the
//! leaf lock, runs on the control thread after the `ControlHost` mutex is
//! released or on a blocking task for the identity refresher (never a Tokio
//! worker), and calls nothing — no Store, no bridge, no Agent — while it holds
//! the write side. The leaf lock is held for an `Arc` clone or a swap, never
//! across an effect or a wait. A poisoned lock refuses, permanently, with one
//! warning; nothing here ever recovers a poisoned guard.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::identity_feed::IdentityFeed;
use koru_auth_server::Identity;
use koru_auth_server::identity::Denied;
use koru_device::DevicePublicKey;
use koru_device::collaboration::TrustedBindings;
use koru_store_api::AppState;
#[cfg(any(test, feature = "test-support"))]
use koru_store_api::creation::Composition;
use koru_store_core::admission::Target;
use koru_store_core::admission::workspace::{CurrentEvidence, Standing};
use koru_store_core::collaboration::{
    ActivationBasis, ActivationEvidence, Actor, BindingEvidenceId,
};
use koru_store_core::model::Timestamp;
use koru_store_core::profile_units::binding::BindingReference;
#[cfg(any(test, feature = "test-support"))]
use koru_store_core::profile_units::binding::DeviceIdentity;
use koru_store_core::{Code, Error, ProfileId, Result, WorkspaceId};
use koru_sync_control::ControlSessionId;
#[cfg(any(test, feature = "test-support"))]
use koru_sync_control::{AuthorizationSnapshot, LocalBindingsSnapshot};

/// What one admitted effect was admitted under: auth's value
/// ([`koru_auth_server::identity`]).
pub use koru_auth_server::identity::Inputs;

/// Which device may act for which Profile, and which activation is uniquely
/// authorized. **Pure**: no lock, no I/O, no wait — it runs inside the fence,
/// on the Store worker, holding the Store mutex. No role comparison belongs
/// here either; a role is the governance model's, not this verdict's.
pub trait LocalBindings: Send + Sync {
    fn current(&self, inputs: &Inputs, actor: &Actor) -> bool;
    /// `evidence` is what the Store read about the workspace from its own
    /// catalog: its creation seal and current placement.
    fn activation(
        &self,
        inputs: &Inputs,
        basis: &ActivationBasis,
        evidence: &ActivationEvidence,
    ) -> bool;
}

/// The production verdict (collaboration W1): an actor is current only when
/// [`Inputs::bound`] finds the published zero-edge binding of this device for
/// the actor's Profile, with exactly the actor's evidence id. An activation
/// needs that actor, a workspace whose creation seal verifies, names this
/// workspace and was issued by exactly the installed identity, and that
/// workspace placed now in the actor's own Profile: the seal names no
/// Profile and outlives a move, so a seal alone would let a bound Profile
/// activate a workspace another Profile holds. Nothing else permits: there is
/// no fallback.
pub struct Published;

impl LocalBindings for Published {
    fn current(&self, inputs: &Inputs, actor: &Actor) -> bool {
        inputs.bound(actor).is_some()
    }
    fn activation(
        &self,
        inputs: &Inputs,
        basis: &ActivationBasis,
        evidence: &ActivationEvidence,
    ) -> bool {
        let Some(seal) = &evidence.seal else {
            return false;
        };
        evidence.placement == Some(basis.actor.profile)
            && seal.verify().is_ok()
            && seal.allocation.workspace == basis.workspace
            && inputs.identity == Some(seal.allocation.issuer)
            && self.current(inputs, &basis.actor)
    }
}

pub struct LocalAuthority {
    /// The writer of auth's identity state, which this adapter only reads
    /// (`feed.state`) and follows (`feed.retention`). Shared with every other
    /// consumer of the same root's auth (see the module header).
    feed: Arc<IdentityFeed>,
    bindings: Arc<dyn LocalBindings>,
    /// The feed's change count the retention task last finished a pass for:
    /// its own completion signal.
    retained: tokio::sync::watch::Sender<u64>,
}

fn refused() -> Error {
    Error::bare(Code::Forbidden)
}

impl LocalAuthority {
    /// A fence of its own: for a Store composed without an auth worker, and
    /// for tests.
    pub fn new(bindings: Arc<dyn LocalBindings>) -> Self {
        Self::over(Arc::new(Identity::new()), bindings)
    }

    /// The Store's adapter over the identity state auth owns, with a feed of
    /// its own: for a Store with no host above it, and for tests.
    pub fn over(state: Arc<Identity>, bindings: Arc<dyn LocalBindings>) -> Self {
        Self::reading(IdentityFeed::new(state), bindings)
    }

    /// The Store's adapter over the identity state `feed` writes.
    pub fn reading(feed: Arc<IdentityFeed>, bindings: Arc<dyn LocalBindings>) -> Self {
        Self {
            feed,
            bindings,
            retained: tokio::sync::watch::channel(0).0,
        }
    }

    /// Auth's identity state this adapter reads.
    #[cfg(any(test, feature = "test-support"))]
    pub fn auth(&self) -> &Arc<Identity> {
        &self.feed.state
    }

    /// The one writer of that state.
    pub fn feed(&self) -> &Arc<IdentityFeed> {
        &self.feed
    }

    /// The device identity installed for the live session, if any. For tests
    /// and the joint bridge test; it authorizes nothing.
    #[cfg(any(test, feature = "test-support"))]
    pub fn identity(&self) -> Option<DeviceIdentity> {
        self.feed.state.load()?.inputs?.identity
    }

    /// Exact published origin binding for the placement the Store read. No
    /// caller-selected actor and no Store, bridge or network work here.
    pub fn member_reference(&self, placement: ProfileId) -> Result<BindingReference> {
        self.feed
            .state
            .member_reference(placement)
            .map_err(|denied| match denied {
                Denied::Unavailable => refused(),
                Denied::NotThisActor => koru_store_core::local_pending::authoritative_denial(
                    "published binding does not match the installed identity",
                ),
            })
    }

    /// Recheck hint after identity installation or a binding publication.
    /// The counter is notification only: it is not an authority generation
    /// or proof of readiness, and does not cover every bridge drain/end.
    pub(in crate::daemon) fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.feed.changes()
    }

    // The writes are the feed's; tests drive them through the adapter they
    // already hold.
    #[cfg(any(test, feature = "test-support"))]
    pub fn begin(&self, session: ControlSessionId) {
        self.feed.begin(session);
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn end(&self, session: ControlSessionId) {
        self.feed.end(session);
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn authorized(&self, snapshot: &AuthorizationSnapshot) {
        self.feed.authorized(snapshot);
    }
    #[cfg(any(test, feature = "test-support"))]
    pub async fn refresh_identity(self: &Arc<Self>, creation: &Composition) {
        self.feed.refresh_identity(creation).await;
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn bindings_replaced(&self, snapshot: &LocalBindingsSnapshot) {
        self.feed.bindings_replaced(snapshot);
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn withdraw_bindings(&self, session: ControlSessionId) {
        self.feed.withdraw_bindings(session);
    }

    /// The references the retention task may keep: exactly those that bind
    /// this device now, in the live session's inputs.
    fn retainable(&self) -> Vec<BindingReference> {
        self.feed.state.bound_references()
    }

    /// The read side, once per effect. A poisoned barrier refuses.
    fn admit(&self) -> Result<std::sync::RwLockReadGuard<'_, ()>> {
        self.feed.state.admit().ok_or_else(refused)
    }

    /// The live inputs, only while the fence is up.
    fn live(&self) -> Option<Arc<Inputs>> {
        self.feed.state.live()
    }

    /// Whether a local authority is installed and live right now. When it is
    /// not (between control sessions, before an identity is installed), its
    /// refusals say nothing about membership.
    pub(in crate::daemon) fn is_live(&self) -> bool {
        self.live().is_some()
    }

    /// Identity of the live control evidence, for invalidating status
    /// observations. It grants no permission to use an actor or a key.
    pub(super) fn control_epoch(&self) -> Option<(ControlSessionId, u64)> {
        let (session, epoch) = self.feed.state.control_epoch()?;
        Some((
            ControlSessionId::from_uuid(uuid::Uuid::from_bytes(session.0)),
            epoch,
        ))
    }

    /// The current check, without the barrier: an installed identity for
    /// exactly this device, and the bindings' verdict on these inputs.
    fn admits(&self, actor: &Actor) -> bool {
        self.classify_current(actor).is_ok()
    }

    fn classify_current(&self, actor: &Actor) -> Result<()> {
        let inputs = self.live().ok_or_else(refused)?;
        let identity = inputs.identity.ok_or_else(refused)?;
        if identity.device == actor.device && self.bindings.current(&inputs, actor) {
            return Ok(());
        }
        // Empty/missing publications are also the bridge's initial and
        // reconnect states. Only a positive installed publication can prove
        // this actor differs; absence is unconfirmed, never terminal Held.
        if inputs.bindings.contains_key(&actor.profile) {
            Err(koru_store_core::local_pending::authoritative_denial(
                "published binding does not authorize this actor",
            ))
        } else {
            Err(refused())
        }
    }
}

impl koru_store_core::shared_local::LocalMember for LocalAuthority {
    fn acting(&self, _: WorkspaceId, placement: ProfileId) -> Result<Actor> {
        let reference = self.member_reference(placement)?;
        Ok(Actor {
            profile: placement,
            device: reference.actor().device,
            binding: reference.id()?,
        })
    }
}

impl TrustedBindings for LocalAuthority {
    /// This device's own key, only for an actor the published list binds:
    /// that Profile, that evidence id, this device ([`Inputs::bound`]). Not
    /// for any other actor that names this device. The leaf only; never the
    /// barrier, because the Store asks inside `with_current`. Not gated on
    /// `active`: history is not current authority, and a drain in progress
    /// must not fail a nested history check of the effect it is waiting for.
    ///
    /// **Deliberately as narrow as current authority, and not to be widened
    /// here.** This contradicts `own_profile`'s rule that a current
    /// revocation does not invalidate signatures in already accepted history:
    /// history this device signed stops verifying whenever its binding is
    /// absent (before a session's first list, between sessions, after an
    /// identity reset, beyond 64 Profiles). That is accepted: governance
    /// format 3 (road-to-M3 W3) resolves history through binding references
    /// carried in the governance unit itself, not through this device's
    /// published list, and that is where historical verification belongs.
    fn historical_key(&self, _: WorkspaceId, actor: &Actor) -> Result<DevicePublicKey> {
        let inputs = self
            .feed
            .state
            .load()
            .and_then(|leaf| leaf.inputs)
            .ok_or_else(refused)?;
        inputs.bound(actor).ok_or_else(refused)?;
        inputs
            .identity
            .map(|identity| DevicePublicKey::from_bytes(identity.public_key))
            .ok_or_else(refused)
    }

    fn check_current(&self, _: WorkspaceId, actor: &Actor) -> Result<()> {
        self.classify_current(actor)
    }

    /// Without the evidence the Store read: what the policy says of a
    /// workspace with no seal and no placement (production refuses).
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
        self.check_sealed_activation(basis, &ActivationEvidence::default())
    }

    fn check_sealed_activation(
        &self,
        basis: &ActivationBasis,
        evidence: &ActivationEvidence,
    ) -> Result<()> {
        match self.live() {
            Some(inputs) if self.bindings.activation(&inputs, basis, evidence) => Ok(()),
            _ => Err(refused()),
        }
    }

    fn with_current(
        &self,
        _: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let _admitted = self.admit()?;
        self.classify_current(actor)?;
        effect()
    }
}

impl CurrentEvidence for LocalAuthority {
    /// One snapshot for the whole batch: the barrier once, every listed actor
    /// against it, the effect while it is still held. Workspace targets only.
    fn with_batch(
        &self,
        target: Target,
        actors: &[(Standing, &Actor)],
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let _admitted = self.admit()?;
        if !matches!(target, Target::Workspace(_))
            || actors.is_empty()
            || !actors.iter().all(|(_, actor)| self.admits(actor))
        {
            return Err(refused());
        }
        effect()
    }

    /// The local clock, without a lock: it is sampled inside the fence.
    fn now_ms(&self) -> Result<i64> {
        Ok(Timestamp::now().millis())
    }
}

/// The identity refresher over `local`'s feed, with the Store's own
/// creation context: for a Store that owns its feed (no host above it).
pub async fn refresh(state: Arc<AppState>, local: Arc<LocalAuthority>) {
    crate::identity_feed::refresh(Arc::clone(&local.feed), state.creation.clone()).await
}

#[cfg(test)]
async fn refresh_with_backoff(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    first: std::time::Duration,
    longest: std::time::Duration,
) {
    crate::identity_feed::refresh_with_backoff(
        Arc::clone(&local.feed),
        state.creation.clone(),
        first,
        longest,
    )
    .await
}

/// Keeps each binding this device is bound by in its Profile's identity unit
/// (`Store::retain_profile_binding_reference`), once: after a new list or a
/// new identity, off the control thread and outside every fence lock, on a
/// blocking task that takes only the Store mutex. Idempotent in the Store;
/// remembered here so a republication does not even ask. A failure is logged
/// and retried on the next change; it never authorizes or deauthorizes
/// anything, because the fence decides from the published list alone.
pub async fn retain(state: Arc<AppState>, local: Arc<LocalAuthority>) {
    let mut changes = local.feed.retention.subscribe();
    let mut retained: BTreeSet<BindingEvidenceId> = BTreeSet::new();
    loop {
        let change = *changes.borrow_and_update();
        let pending: Vec<BindingReference> = local
            .retainable()
            .into_iter()
            .filter(|reference| reference.id().is_ok_and(|id| !retained.contains(&id)))
            .collect();
        if !pending.is_empty() {
            let store = Arc::clone(&state);
            let kept = tokio::task::spawn_blocking(move || {
                let kept = retain_now(&store, &pending);
                // A new binding list is when this device's member can first
                // be admitted after start-up, so this is when a former
                // member's copy past its Trash retention can be decided. The
                // Store holds every such copy today, until it can tell that
                // the copy was removed on this device (Q58).
                purge_former_copies_now(&store);
                kept
            })
            .await
            .unwrap_or_default();
            retained.extend(kept);
        }
        local.retained.send_replace(change);
        if changes.changed().await.is_err() {
            return;
        }
    }
}

/// One pass of `Store::purge_deleted_former_copies` under the Store mutex,
/// logged and never fatal: a held or pending copy is retried on the next
/// binding change or start, and nothing else is purged here.
fn purge_former_copies_now(state: &AppState) {
    let Ok(mut store) = state.store.lock() else {
        return;
    };
    match store.purge_deleted_former_copies(koru_store_core::model::Timestamp::now()) {
        Ok(outcome) if !outcome.purged.is_empty() || !outcome.pending.is_empty() => {
            tracing::info!(
                purged = outcome.purged.len(),
                held = outcome.held.len(),
                pending = outcome.pending.len(),
                "local authority: former members' copies past their Trash retention"
            );
        }
        Ok(_) => {}
        Err(error) => tracing::info!(
            code = error.code().as_str(),
            "local authority: the former-copy purge pass did not run; retried on the next change"
        ),
    }
}

/// One retention pass under the Store mutex; the evidence ids it kept.
fn retain_now(state: &AppState, pending: &[BindingReference]) -> Vec<BindingEvidenceId> {
    let Ok(mut store) = state.store.lock() else {
        return Vec::new();
    };
    pending
        .iter()
        .filter_map(
            |reference| match store.retain_profile_binding_reference(reference) {
                Ok(id) => Some(id),
                Err(error) => {
                    tracing::info!(
                        code = error.code().as_str(),
                        "local authority: a binding was not retained; retried on the next change"
                    );
                    None
                }
            },
        )
        .collect()
}

/// Production composition: the real fence with the [`Published`] binding
/// policy, installed as the Store's collaboration authority, its identity
/// refresher and its retention task. Workspace admission's host and the
/// admission authority are deliberately not installed: a `Host` custodian
/// and a signer are later slices.
///
/// `None` when another collaboration authority was already installed: then
/// that one governs, no refresher runs, and no fence is handed to sync
/// control to revoke pointlessly.
pub(crate) fn install(
    state: &Arc<AppState>,
    auth: Option<&koru_auth_server::RootAuth>,
    feed: Option<Arc<IdentityFeed>>,
) -> Option<Arc<LocalAuthority>> {
    // The host's feed when it gave one: it runs that feed's refresher. Else
    // over auth's identity state when auth is there, so every worker of this
    // root reads one, or a fence of its own; this Store runs the refresher.
    let hosted = feed.is_some();
    let local = Arc::new(match (feed, auth) {
        (Some(feed), _) => LocalAuthority::reading(feed, Arc::new(Published)),
        (None, Some(auth)) => {
            LocalAuthority::over(Arc::clone(auth.identity()), Arc::new(Published))
        }
        (None, None) => LocalAuthority::new(Arc::new(Published)),
    });
    if !state.set_collaboration_authority(Arc::new(koru_device::collaboration::Verified(
        Arc::clone(&local),
    ))) {
        tracing::warn!(
            "local authority: a collaboration authority was already installed; no local fence"
        );
        return None;
    }
    if !state.set_local_member(local.clone()) {
        tracing::warn!("local authority: the local member seam could not be installed");
        return None;
    }
    if !hosted {
        tokio::spawn(refresh(Arc::clone(state), Arc::clone(&local)));
    }
    tokio::spawn(retain(Arc::clone(state), Arc::clone(&local)));
    Some(local)
}

#[cfg(test)]
mod tests;
