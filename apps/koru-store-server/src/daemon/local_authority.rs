// SPDX-License-Identifier: MPL-2.0

//! The host-installed local collaboration authority: one fence around every
//! local collaboration effect, revoked by the Agent's own control publication.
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
//! the Agent published for it ([`koru_sync_control::LocalBindingsSnapshot`]),
//! which this Store verifies against the identity its own bridge reported
//! rather than trusting the publication. Every other actor, every other
//! binding, every chain with edges and every account-vouched reference
//! refuses; with nothing published, everything refuses. Nothing here may grow
//! a fallback that permits.
//!
//! **History is as narrow as current authority.**
//! [`TrustedBindings::historical_key`] answers with this device's key only for
//! an actor the published list binds (that Profile, that evidence id, this
//! device), never for any actor that merely names this device.
//! **Activation** needs, besides a current actor, the creation seal this
//! device issued for exactly that workspace.
//!
//! **A change of the binding list is a change of authority**: it drains like
//! a fingerprint change, before the Agent's acknowledgement is written. An
//! unchanged list advances only the sequence. The authorization snapshot
//! never carries bindings, so its own drain-skipping equality (fingerprint and
//! local device) leaves them as they are by construction, and each list is
//! judged by [`LocalAuthority::bindings_replaced`] alone.
//!
//! **The identity is only as fresh as the evidence.** The Agent's fingerprint
//! covers this device's own public key and endpoint, so any fingerprint
//! change clears the installed identity and asks for it again: a device
//! re-keyed under the same id must not keep verifying old-key signatures.
//! Only a sequence-only publication (the peers moved, the evidence did not)
//! keeps it, and one that finds no identity asks again too.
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

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use koru_device::collaboration::TrustedBindings;
use koru_device::collaboration::own_profile::{BindingRoot, OwnProfileAnchor, verify_origin};
use koru_device::{DeviceId, DevicePublicKey};
use koru_store_api::AppState;
use koru_store_api::creation::Composition;
use koru_store_core::admission::Target;
use koru_store_core::admission::workspace::{CurrentEvidence, Standing};
use koru_store_core::collaboration::{ActivationBasis, Actor, BindingEvidenceId};
use koru_store_core::creation::{Context, Mode, Seal};
use koru_store_core::model::Timestamp;
use koru_store_core::profile_units::binding::{BindingReference, DeviceIdentity};
use koru_store_core::{Code, Error, ProfileId, Result, WorkspaceId};
use koru_sync_control::{AuthorizationSnapshot, ControlSessionId, LocalBindingsSnapshot};

/// One binding reference the Agent published for a Profile, decoded once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedBinding {
    pub reference: BindingReference,
    pub evidence: BindingEvidenceId,
}

/// The Agent's latest list of the Profiles this device speaks for. A claim
/// until [`Inputs::bound`] verifies an entry against the installed identity.
pub type Bindings = BTreeMap<ProfileId, PublishedBinding>;

/// Decode a list the `ControlHost` already shape-checked. Should an entry
/// still fail, the whole list is treated as empty: fail closed, never a
/// partial list.
fn decode_bindings(snapshot: &LocalBindingsSnapshot) -> Bindings {
    let mut bindings = Bindings::new();
    for binding in &snapshot.bindings {
        let Ok(reference) = BindingReference::decode(&binding.reference) else {
            return Bindings::new();
        };
        let Ok(evidence) = reference.id() else {
            return Bindings::new();
        };
        if reference.profile() != binding.profile
            || bindings
                .insert(
                    binding.profile,
                    PublishedBinding {
                        reference,
                        evidence,
                    },
                )
                .is_some()
        {
            return Bindings::new();
        }
    }
    bindings
}

/// What one admitted effect was admitted under: the control session, the
/// Agent's latest snapshot for it, and the device identity the bridge
/// confirmed for that snapshot's local device.
#[derive(Clone)]
pub struct Inputs {
    pub session: ControlSessionId,
    pub sequence: u64,
    /// The Agent's authority-evidence fingerprint (control protocol 9). A
    /// local freshness comparison, never signed evidence (Q15).
    pub fingerprint: [u8; 32],
    pub local_device: DeviceId,
    /// Absent until the identity refresher confirms it for this epoch.
    pub identity: Option<DeviceIdentity>,
    /// The refresh epoch this value was published under.
    pub epoch: u64,
    /// The Agent's latest binding list for this session (empty until one).
    pub bindings: Arc<Bindings>,
}

impl Inputs {
    /// The published binding that makes `actor` this device acting for its
    /// Profile as that Profile's origin, if there is one: an installed
    /// identity that is this snapshot's device and the actor's device; a
    /// reference published for `actor.profile` whose evidence id is
    /// `actor.binding`; and that reference verifying, with nothing but itself,
    /// as the zero-edge claim of exactly the installed identity under this
    /// device as the Profile's root. Pure: comparisons and one hash.
    pub fn bound(&self, actor: &Actor) -> Option<&PublishedBinding> {
        let identity = self.identity?;
        if identity.device != actor.device || identity.device != device_bytes(self.local_device) {
            return None;
        }
        let published = self.bindings.get(&actor.profile)?;
        if published.evidence != actor.binding {
            return None;
        }
        let root = BindingRoot::Device(OwnProfileAnchor {
            profile: actor.profile,
            identity,
        });
        let verified = verify_origin(&root, &published.reference).ok()?;
        (verified.profile() == actor.profile
            && verified.actor() == identity
            && verified.evidence() == actor.binding)
            .then_some(published)
    }
}

/// Which device may act for which Profile, and which activation is uniquely
/// authorized. **Pure**: no lock, no I/O, no wait — it runs inside the fence,
/// on the Store worker, holding the Store mutex. No role comparison belongs
/// here either; a role is the governance model's, not this verdict's.
pub trait LocalBindings: Send + Sync {
    fn current(&self, inputs: &Inputs, actor: &Actor) -> bool;
    /// `seal` is the creation seal the Store read from the workspace's root
    /// catalog unit, `None` for a workspace without one.
    fn activation(&self, inputs: &Inputs, basis: &ActivationBasis, seal: Option<&Seal>) -> bool;
}

/// The production verdict (collaboration W1): an actor is current only when
/// [`Inputs::bound`] finds the published zero-edge binding of this device for
/// the actor's Profile, with exactly the actor's evidence id. An activation
/// needs that actor and a workspace whose creation seal verifies, names this
/// workspace, and was issued by exactly the installed identity. Nothing else
/// permits: there is no fallback.
pub struct Published;

impl LocalBindings for Published {
    fn current(&self, inputs: &Inputs, actor: &Actor) -> bool {
        inputs.bound(actor).is_some()
    }
    fn activation(&self, inputs: &Inputs, basis: &ActivationBasis, seal: Option<&Seal>) -> bool {
        let Some(seal) = seal else {
            return false;
        };
        seal.verify().is_ok()
            && seal.allocation.workspace == basis.workspace
            && inputs.identity == Some(seal.allocation.issuer)
            && self.current(inputs, &basis.actor)
    }
}

/// The leaf: the live control session and the inputs published for it. Both
/// change together, so they are one swap.
#[derive(Clone, Default)]
struct Leaf {
    session: Option<ControlSessionId>,
    inputs: Option<Arc<Inputs>>,
}

impl Leaf {
    fn same(&self, other: &Leaf) -> bool {
        self.session == other.session
            && match (&self.inputs, &other.inputs) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }
}

pub struct LocalAuthority {
    /// Cleared first by every revocation; read by every check at any depth.
    active: AtomicBool,
    /// Taken once per effect (read) and by a revocation (write), never nested.
    barrier: RwLock<()>,
    /// Leaf lock: an `Arc` clone or a swap, nothing else.
    inputs: Mutex<Leaf>,
    /// The identity refresh epoch. Bumped after the swap that needs a fresh
    /// identity, so the refresher never wakes to inputs it has already seen.
    refresh: tokio::sync::watch::Sender<u64>,
    bindings: Arc<dyn LocalBindings>,
    /// Bumped after every swap that may give the retention task something to
    /// retain: a new binding list, or a newly installed identity.
    retention: tokio::sync::watch::Sender<u64>,
    /// Set the first time a poisoned lock is observed, so the permanent
    /// refusal is said once rather than on every call.
    poison_reported: AtomicBool,
}

fn refused() -> Error {
    Error::bare(Code::Forbidden)
}

fn device_bytes(device: DeviceId) -> [u8; 16] {
    *device.as_uuid().as_bytes()
}

/// Whether `inputs` are still the ones an identity fetch was made for: the
/// epoch, not the `Arc`, because a sequence-only publication that found an
/// identity swaps the value without changing what the identity is for.
fn fetched_for(inputs: &Inputs, waiting: &Inputs) -> bool {
    inputs.epoch == waiting.epoch
        && inputs.session == waiting.session
        && inputs.local_device == waiting.local_device
        && inputs.identity.is_none()
}

impl LocalAuthority {
    pub fn new(bindings: Arc<dyn LocalBindings>) -> Self {
        Self {
            active: AtomicBool::new(false),
            barrier: RwLock::new(()),
            inputs: Mutex::new(Leaf::default()),
            refresh: tokio::sync::watch::channel(0).0,
            bindings,
            retention: tokio::sync::watch::channel(0).0,
            poison_reported: AtomicBool::new(false),
        }
    }

    /// The device identity installed for the live session, if any. For tests
    /// and the joint bridge test; it authorizes nothing.
    #[cfg(any(test, feature = "test-support"))]
    pub fn identity(&self) -> Option<DeviceIdentity> {
        self.load()?.inputs?.identity
    }

    /// A new control session: everything admitted under the last one drains,
    /// and nothing is admitted until this session's snapshot and identity.
    pub fn begin(&self, session: ControlSessionId) {
        self.replace(|_| Leaf {
            session: Some(session),
            inputs: None,
        });
    }

    /// The control session ended. A session that is not the current one is
    /// ignored, so a late end cannot revoke its successor.
    pub fn end(&self, session: ControlSessionId) {
        if self.load().and_then(|leaf| leaf.session) != Some(session) {
            return;
        }
        self.replace(|leaf| {
            if leaf.session == Some(session) {
                Leaf::default()
            } else {
                leaf.clone()
            }
        });
    }

    /// The Agent's authorization publication for the live session, after the
    /// `ControlHost` validated it and released its mutex. Another session or
    /// a sequence that is not newer is ignored. An unchanged fingerprint and
    /// local device only advance the sequence, with no drain, and keep the
    /// identity; if there is none it is asked for again. Anything else
    /// revokes, clears the identity and asks for it again.
    pub fn authorized(&self, snapshot: &AuthorizationSnapshot) {
        let next_epoch = *self.refresh.borrow() + 1;
        loop {
            let Some(current) = self.load() else {
                return;
            };
            if current.session != Some(snapshot.session_id) {
                return;
            }
            if let Some(inputs) = &current.inputs {
                if snapshot.sequence <= inputs.sequence {
                    return;
                }
                // The binding list is not part of this snapshot, so it is
                // unchanged here by construction (see the module header).
                if inputs.fingerprint == snapshot.evidence_fingerprint
                    && inputs.local_device == snapshot.local_device
                {
                    // No identity yet (a fetch failed, or is still in
                    // flight): this publication is the retry, without a
                    // timer. The new epoch supersedes any fetch in flight.
                    let retry = inputs.identity.is_none();
                    let next = Leaf {
                        session: current.session,
                        inputs: Some(Arc::new(Inputs {
                            sequence: snapshot.sequence,
                            epoch: if retry { next_epoch } else { inputs.epoch },
                            ..(**inputs).clone()
                        })),
                    };
                    // Only the identity refresher can have swapped meanwhile;
                    // then decide again against what it installed.
                    match self.swap_if(&current, next) {
                        Some(true) => {
                            if retry {
                                self.refresh.send_replace(next_epoch);
                            }
                            return;
                        }
                        None => return,
                        Some(false) => continue,
                    }
                }
            }
            break;
        }
        let installed = self.replace(|leaf| {
            if leaf.session != Some(snapshot.session_id) {
                return leaf.clone();
            }
            // The binding list is a separate publication and survives a
            // fingerprint change; it names an identity, and is checked
            // against the fresh one. A device change drops it.
            let bindings = leaf
                .inputs
                .as_ref()
                .filter(|inputs| inputs.local_device == snapshot.local_device)
                .map(|inputs| Arc::clone(&inputs.bindings))
                .unwrap_or_default();
            Leaf {
                session: leaf.session,
                inputs: Some(Arc::new(Inputs {
                    session: snapshot.session_id,
                    sequence: snapshot.sequence,
                    fingerprint: snapshot.evidence_fingerprint,
                    local_device: snapshot.local_device,
                    identity: None,
                    epoch: next_epoch,
                    bindings,
                })),
            }
        });
        // After the swap and outside the write side: the refresher must wake
        // to the inputs that need it, never to the ones they replaced.
        if let Some(inputs) = installed.and_then(|leaf| leaf.inputs)
            && inputs.epoch == next_epoch
        {
            self.refresh.send_replace(next_epoch);
        }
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
            }) if identity.device == device_bytes(waiting.local_device) => identity,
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
        // Cheaply first, so a stale fetch does not even drain; then again
        // under the write side.
        if !self
            .waiting()
            .is_some_and(|now| fetched_for(&now, &waiting))
        {
            return;
        }
        let local = Arc::clone(self);
        let installed = tokio::task::spawn_blocking(move || {
            local.replace(|leaf| match &leaf.inputs {
                Some(inputs) if fetched_for(inputs, &waiting) => Leaf {
                    session: leaf.session,
                    inputs: Some(Arc::new(Inputs {
                        identity: Some(identity),
                        ..(**inputs).clone()
                    })),
                },
                _ => leaf.clone(),
            });
        })
        .await;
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
        let decoded = Arc::new(decode_bindings(snapshot));
        loop {
            let Some(current) = self.load() else {
                return;
            };
            let Some(inputs) = current
                .inputs
                .as_ref()
                .filter(|_| current.session == Some(snapshot.session_id))
            else {
                return;
            };
            if snapshot.sequence <= inputs.sequence {
                return;
            }
            if snapshot.local_device != inputs.local_device || *inputs.bindings != *decoded {
                break;
            }
            let next = Leaf {
                session: current.session,
                inputs: Some(Arc::new(Inputs {
                    sequence: snapshot.sequence,
                    ..(**inputs).clone()
                })),
            };
            match self.swap_if(&current, next) {
                Some(true) | None => return,
                Some(false) => continue,
            }
        }
        self.replace(|leaf| match &leaf.inputs {
            Some(inputs)
                if leaf.session == Some(snapshot.session_id)
                    && snapshot.sequence > inputs.sequence =>
            {
                let bindings = if snapshot.local_device == inputs.local_device {
                    Arc::clone(&decoded)
                } else {
                    Arc::default()
                };
                Leaf {
                    session: leaf.session,
                    inputs: Some(Arc::new(Inputs {
                        sequence: snapshot.sequence,
                        bindings,
                        ..(**inputs).clone()
                    })),
                }
            }
            _ => leaf.clone(),
        });
        self.retention.send_modify(|count| *count += 1);
    }

    /// A binding list the `ControlHost` refused for `session`: nothing it
    /// published stays bound while the Agent is told so. Drains when there
    /// was anything to withdraw; another session is ignored.
    pub fn withdraw_bindings(&self, session: ControlSessionId) {
        let holds = |leaf: &Leaf| {
            leaf.session == Some(session)
                && leaf
                    .inputs
                    .as_ref()
                    .is_some_and(|inputs| !inputs.bindings.is_empty())
        };
        if !self.load().is_some_and(|leaf| holds(&leaf)) {
            return;
        }
        self.replace(|leaf| match &leaf.inputs {
            Some(inputs) if holds(leaf) => Leaf {
                session: leaf.session,
                inputs: Some(Arc::new(Inputs {
                    bindings: Arc::default(),
                    ..(**inputs).clone()
                })),
            },
            _ => leaf.clone(),
        });
    }

    /// The references the retention task may keep: exactly those that bind
    /// this device now, in the live session's inputs.
    fn retainable(&self) -> Vec<BindingReference> {
        let Some(inputs) = self.load().and_then(|leaf| leaf.inputs) else {
            return Vec::new();
        };
        let Some(identity) = inputs.identity else {
            return Vec::new();
        };
        inputs
            .bindings
            .iter()
            .filter(|(profile, published)| {
                inputs
                    .bound(&Actor {
                        profile: **profile,
                        device: identity.device,
                        binding: published.evidence,
                    })
                    .is_some()
            })
            .map(|(_, published)| published.reference.clone())
            .collect()
    }

    /// The inputs of the live session that still need an identity.
    fn waiting(&self) -> Option<Arc<Inputs>> {
        self.load()?
            .inputs
            .filter(|inputs| inputs.identity.is_none())
    }

    /// Refuse first, then drain, then swap. `next` sees the leaf as it is
    /// under the write side and may be asked again if the sequence-only
    /// update swapped meanwhile. A poisoned barrier still drains (the error
    /// carries the acquired guard) but installs nothing, permanently.
    fn replace(&self, next: impl Fn(&Leaf) -> Leaf) -> Option<Leaf> {
        self.active.store(false, Ordering::SeqCst);
        let drained = self.barrier.write();
        let healthy = drained.is_ok();
        if !healthy {
            self.poisoned();
        }
        let installed = loop {
            let Some(current) = self.load() else {
                break None;
            };
            let mut proposed = next(&current);
            if !healthy {
                proposed.inputs = None;
            }
            match self.swap_if(&current, proposed.clone()) {
                Some(true) => break Some(proposed),
                Some(false) => continue,
                None => break None,
            }
        };
        self.active.store(
            healthy && installed.as_ref().is_some_and(|leaf| leaf.inputs.is_some()),
            Ordering::SeqCst,
        );
        drop(drained);
        installed
    }

    /// The one warning a permanently refusing fence gives. Names nothing.
    fn poisoned(&self) {
        if !self.poison_reported.swap(true, Ordering::SeqCst) {
            tracing::warn!(
                "local authority: a fence lock is poisoned; every collaboration effect \
                 refuses until the Store restarts"
            );
        }
    }

    /// An `Arc` clone under the leaf lock. `None` when it is poisoned.
    fn load(&self) -> Option<Leaf> {
        match self.inputs.lock() {
            Ok(leaf) => Some(leaf.clone()),
            Err(_) => {
                self.poisoned();
                None
            }
        }
    }

    /// A swap under the leaf lock if nothing swapped since `expected` was
    /// loaded. `None` when the lock is poisoned.
    fn swap_if(&self, expected: &Leaf, next: Leaf) -> Option<bool> {
        let Ok(mut leaf) = self.inputs.lock() else {
            self.poisoned();
            return None;
        };
        if !leaf.same(expected) {
            return Some(false);
        }
        *leaf = next;
        Some(true)
    }

    /// The read side, once per effect. A poisoned barrier refuses.
    fn admit(&self) -> Result<std::sync::RwLockReadGuard<'_, ()>> {
        self.barrier.read().map_err(|_| {
            self.poisoned();
            refused()
        })
    }

    /// The live inputs, only while the fence is up.
    fn live(&self) -> Option<Arc<Inputs>> {
        if !self.active.load(Ordering::SeqCst) {
            return None;
        }
        self.load()?.inputs
    }

    /// The current check, without the barrier: an installed identity for
    /// exactly this device, and the bindings' verdict on these inputs.
    fn admits(&self, actor: &Actor) -> bool {
        let Some(inputs) = self.live() else {
            return false;
        };
        inputs
            .identity
            .is_some_and(|identity| identity.device == actor.device)
            && self.bindings.current(&inputs, actor)
    }
}

impl TrustedBindings for LocalAuthority {
    /// This device's own key, only for an actor the published list binds:
    /// that Profile, that evidence id, this device ([`Inputs::bound`]). Not
    /// for any other actor that names this device. The leaf only; never the
    /// barrier, because the Store asks inside `with_current`. Not gated on
    /// `active`: history is not current authority, and a drain in progress
    /// must not fail a nested history check of the effect it is waiting for.
    fn historical_key(&self, _: WorkspaceId, actor: &Actor) -> Result<DevicePublicKey> {
        let inputs = self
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
        if self.admits(actor) {
            Ok(())
        } else {
            Err(refused())
        }
    }

    /// Without the seal the Store read: what the policy says of a workspace
    /// without one (production refuses).
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
        self.check_sealed_activation(basis, None)
    }

    fn check_sealed_activation(&self, basis: &ActivationBasis, seal: Option<&Seal>) -> Result<()> {
        match self.live() {
            Some(inputs) if self.bindings.activation(&inputs, basis, seal) => Ok(()),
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
        if !self.admits(actor) {
            return Err(refused());
        }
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

/// The identity refresher: one fetch per epoch, restarted when the epoch
/// moves mid-fetch. Runs for the life of the Store's runtime.
pub async fn refresh(state: Arc<AppState>, local: Arc<LocalAuthority>) {
    let mut epochs = local.refresh.subscribe();
    loop {
        epochs.borrow_and_update();
        tokio::select! {
            () = local.refresh_identity(&state.creation) => {}
            changed = epochs.changed() => {
                if changed.is_err() {
                    return;
                }
                continue;
            }
        }
        if epochs.changed().await.is_err() {
            return;
        }
    }
}

/// Keeps each binding this device is bound by in its Profile's identity unit
/// (`Store::retain_profile_binding_reference`), once: after a new list or a
/// new identity, off the control thread and outside every fence lock, on a
/// blocking task that takes only the Store mutex. Idempotent in the Store;
/// remembered here so a republication does not even ask. A failure is logged
/// and retried on the next change; it never authorizes or deauthorizes
/// anything, because the fence decides from the published list alone.
pub async fn retain(state: Arc<AppState>, local: Arc<LocalAuthority>) {
    let mut changes = local.retention.subscribe();
    let mut retained: BTreeSet<BindingEvidenceId> = BTreeSet::new();
    loop {
        changes.borrow_and_update();
        let pending: Vec<BindingReference> = local
            .retainable()
            .into_iter()
            .filter(|reference| reference.id().is_ok_and(|id| !retained.contains(&id)))
            .collect();
        if !pending.is_empty() {
            let store = Arc::clone(&state);
            let kept = tokio::task::spawn_blocking(move || retain_now(&store, &pending))
                .await
                .unwrap_or_default();
            retained.extend(kept);
        }
        if changes.changed().await.is_err() {
            return;
        }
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
pub(crate) fn install(state: &Arc<AppState>) -> Option<Arc<LocalAuthority>> {
    let local = Arc::new(LocalAuthority::new(Arc::new(Published)));
    if !state.set_collaboration_authority(Arc::new(koru_device::collaboration::Verified(
        Arc::clone(&local),
    ))) {
        tracing::warn!(
            "local authority: a collaboration authority was already installed; no local fence"
        );
        return None;
    }
    tokio::spawn(refresh(Arc::clone(state), Arc::clone(&local)));
    tokio::spawn(retain(Arc::clone(state), Arc::clone(&local)));
    Some(local)
}

#[cfg(test)]
mod tests;
