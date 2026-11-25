// SPDX-License-Identifier: MPL-2.0

//! The identity bridge, auth's side: which Profiles this device speaks for
//! right now, as the Agent last published it, and the fence every local
//! effect under that identity is admitted through.
//!
//! The Agent holds the device key and the trust journal; it publishes, over
//! its control link, an authorization snapshot (the evidence its list is
//! judged under) and the list itself (one zero-edge binding reference per
//! Profile this device created). **Auth installs that list and answers for
//! it; nothing here asks Store.** A Store worker, a Chat worker or auth's own
//! commands read the same [`Identity`].
//!
//! **What it checks, and what it takes from the Agent.** That this device
//! created a Profile is the Agent's judgement, and the publication is trusted
//! for it. What is checked here is only what this process holds: that a
//! published reference decodes, names its entry's Profile, and is the
//! zero-edge claim of exactly the device identity the host confirmed for the
//! snapshot's device ([`Inputs::bound`]). With nothing published, nothing is
//! bound. Nothing here may grow a fallback that permits.
//!
//! **A list belongs to the control session it arrived in, and to one
//! snapshot's evidence.** A publication of another session is ignored, so a
//! late message from a link that was replaced installs nothing. A sequence
//! that is not newer is ignored. A snapshot whose fingerprint or device
//! changed revokes: it drops the list and the device identity, and nothing is
//! bound again until the Agent's next list (it sends one after every
//! snapshot) and a freshly confirmed identity. A snapshot that only advances
//! the sequence keeps both.
//!
//! **A change of the list is a change of authority.** It drains what was
//! admitted before it installs, and so does every revoking snapshot, session
//! begin and session end. Re-arming with the very list the last revoking
//! snapshot dropped is covered by that snapshot's drain. An unchanged list
//! advances only the sequence.
//!
//! **The fence is two things.** `active` is an atomic any check reads at any
//! depth; the barrier is an `RwLock<()>` taken once per effect on the read
//! side ([`Identity::admit`]) and by every revocation on the write side. A
//! revocation clears `active` first, then waits for the read side to empty,
//! then swaps. It calls nothing while it holds the write side. The leaf lock
//! is held for an `Arc` clone or a swap, never across an effect or a wait.
//! A consumer takes its own locks before `admit`, never after. A poisoned
//! lock refuses, permanently, with one warning.
//!
//! **Nothing here waits on a clock, a disk or a network.** The host fetches
//! the device identity outside every lock and hands it to
//! [`Identity::install_identity`]; the signals a host should raise after a
//! call (wake the identity fetch, tell consumers the list moved) are returned
//! as [`Signals`], so this crate needs no async runtime.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard};

use koru_auth_core::binding::{BindingReference, DeviceIdentity};
use koru_auth_core::governance::Actor;
use koru_auth_core::origin::{OwnProfileAnchor, verify_origin};
use koru_auth_core::{BindingEvidenceId, ProfileId};

/// One control session between the Agent and this process. Opaque: compared
/// whole, never ordered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SessionId(pub [u8; 16]);

/// The Agent's authorization publication: the evidence a binding list is
/// judged under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Authorization {
    pub session: SessionId,
    pub sequence: u64,
    /// The Agent's authority-evidence fingerprint. A local freshness
    /// comparison, never signed evidence.
    pub fingerprint: [u8; 32],
    pub local_device: [u8; 16],
}

/// One binding reference the Agent published for a Profile, decoded once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedBinding {
    pub reference: BindingReference,
    pub evidence: BindingEvidenceId,
}

/// The Agent's latest list of the Profiles this device speaks for.
pub type Bindings = BTreeMap<ProfileId, PublishedBinding>;

/// Decode a published list. Should any entry fail to decode, name another
/// Profile than its entry, or repeat a Profile, the whole list is empty:
/// fail closed, never a partial list.
pub fn decode_bindings<'a>(entries: impl IntoIterator<Item = (ProfileId, &'a [u8])>) -> Bindings {
    let mut bindings = Bindings::new();
    for (profile, bytes) in entries {
        let Ok(reference) = BindingReference::decode(bytes) else {
            return Bindings::new();
        };
        let Ok(evidence) = reference.id() else {
            return Bindings::new();
        };
        if reference.profile() != profile
            || bindings
                .insert(
                    profile,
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

/// The Agent's binding list publication, in the same sequence space as its
/// [`Authorization`]s.
#[derive(Clone, Debug)]
pub struct BindingList {
    pub session: SessionId,
    pub sequence: u64,
    pub local_device: [u8; 16],
    pub bindings: Arc<Bindings>,
}

/// What one admitted effect was admitted under: the control session, the
/// Agent's latest snapshot for it, and the device identity the host confirmed
/// for that snapshot's local device.
#[derive(Clone, Debug)]
pub struct Inputs {
    pub session: SessionId,
    pub sequence: u64,
    pub fingerprint: [u8; 32],
    pub local_device: [u8; 16],
    /// Absent until the host confirms it for this epoch.
    pub identity: Option<DeviceIdentity>,
    /// The identity-fetch epoch this value was published under.
    pub epoch: u64,
    /// The Agent's latest list for this session, judged by it under this
    /// snapshot's evidence. Empty until one arrives, and again after every
    /// revoking snapshot.
    pub bindings: Arc<Bindings>,
    /// The list the last revoking snapshot dropped, kept only to recognize
    /// the Agent re-arming it unchanged (no second drain). It binds nothing.
    pub superseded: Arc<Bindings>,
}

impl Inputs {
    /// The published binding that makes `actor` this device acting for its
    /// Profile as that Profile's origin, if there is one: an installed
    /// identity that is this snapshot's device and the actor's device; a
    /// reference published for `actor.profile` whose evidence id is
    /// `actor.binding`; and that reference being, structurally, the
    /// zero-edge claim of exactly the installed identity. Pure: comparisons
    /// and one hash.
    pub fn bound(&self, actor: &Actor) -> Option<&PublishedBinding> {
        let identity = self.identity?;
        if identity.device != actor.device || identity.device != self.local_device {
            return None;
        }
        let published = self.bindings.get(&actor.profile)?;
        if published.evidence != actor.binding {
            return None;
        }
        let trusted = OwnProfileAnchor {
            profile: actor.profile,
            identity,
        };
        let origin = verify_origin(&trusted, &published.reference).ok()?;
        (published.reference.profile() == actor.profile && origin == identity).then_some(published)
    }

    /// The actor this device is for `profile` under these inputs, if the
    /// published binding for it is bound.
    pub fn acting(&self, profile: ProfileId) -> Option<Actor> {
        let actor = Actor {
            profile,
            device: self.identity?.device,
            binding: self.bindings.get(&profile)?.evidence,
        };
        self.bound(&actor).map(|_| actor)
    }
}

/// Whether `inputs` are still the ones an identity fetch was made for: the
/// epoch, not the `Arc`, because a sequence-only publication that found an
/// identity swaps the value without changing what the identity is for.
pub fn fetched_for(inputs: &Inputs, waiting: &Inputs) -> bool {
    inputs.epoch == waiting.epoch
        && inputs.session == waiting.session
        && inputs.local_device == waiting.local_device
        && inputs.identity.is_none()
}

/// The live control session and the inputs published for it. Both change
/// together, so they are one swap.
#[derive(Clone, Default)]
pub struct Leaf {
    pub session: Option<SessionId>,
    pub inputs: Option<Arc<Inputs>>,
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

/// What the host should do after a publication was applied. Raised by the
/// host after the call returns, so nothing is signalled under a lock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Signals {
    /// The publication is what the state now reflects. `false` when it was
    /// ignored: another session, a sequence that is not newer, no
    /// authorization yet, or a poisoned fence.
    pub applied: bool,
    /// A device identity is needed for this epoch: wake the fetch.
    pub refresh: Option<u64>,
    /// The bound set may have changed: consumers that keep something per
    /// binding should look again.
    pub published: bool,
}

/// Why this device is not acting for a Profile right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denied {
    /// No live session, no confirmed identity, or nothing published for the
    /// Profile. Also the bridge's start and reconnect states: it says nothing
    /// about membership.
    Unavailable,
    /// A list is installed and it positively names another binding for this
    /// Profile than the actor carries.
    NotThisActor,
}

/// Auth's record of the Agent's identity publication, and its fence.
pub struct Identity {
    /// Cleared first by every revocation; read by every check at any depth.
    active: AtomicBool,
    /// Taken once per effect (read) and by a revocation (write), never nested.
    barrier: RwLock<()>,
    /// Leaf lock: an `Arc` clone or a swap, nothing else.
    inputs: Mutex<Leaf>,
    /// The last identity-fetch epoch a host was asked to fetch for.
    epoch: AtomicU64,
    /// Set the first time a poisoned lock is observed, so the permanent
    /// refusal is said once rather than on every call.
    poison_reported: AtomicBool,
}

impl Default for Identity {
    fn default() -> Self {
        Self::new()
    }
}

impl Identity {
    /// Closed: no session, nothing bound.
    pub fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            barrier: RwLock::new(()),
            inputs: Mutex::new(Leaf::default()),
            epoch: AtomicU64::new(0),
            poison_reported: AtomicBool::new(false),
        }
    }

    /// A new control session: everything admitted under the last one drains,
    /// and nothing is admitted until this session's snapshot and identity.
    pub fn begin(&self, session: SessionId) {
        self.replace(|_| Leaf {
            session: Some(session),
            inputs: None,
        });
    }

    /// The control session ended. A session that is not the current one is
    /// ignored, so a late end cannot revoke its successor.
    pub fn end(&self, session: SessionId) {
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

    /// The Agent's authorization publication for the live session. Another
    /// session or a sequence that is not newer is ignored. An unchanged
    /// fingerprint and local device only advance the sequence, with no
    /// drain, and keep the identity; if there is none it is asked for again.
    /// Anything else revokes, clears the identity and the list, and asks for
    /// the identity again.
    pub fn authorized(&self, snapshot: &Authorization) -> Signals {
        let next_epoch = self.epoch.load(Ordering::SeqCst) + 1;
        loop {
            let Some(current) = self.load() else {
                return Signals::default();
            };
            if current.session != Some(snapshot.session) {
                return Signals::default();
            }
            if let Some(inputs) = &current.inputs {
                if snapshot.sequence <= inputs.sequence {
                    return Signals::default();
                }
                // The evidence the list was judged under did not move, so a
                // sequence-only snapshot keeps it.
                if inputs.fingerprint == snapshot.fingerprint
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
                    // Only an identity install can have swapped meanwhile;
                    // then decide again against what it installed.
                    match self.swap_if(&current, next) {
                        Some(true) => {
                            return Signals {
                                applied: true,
                                refresh: retry.then(|| self.asked(next_epoch)),
                                published: false,
                            };
                        }
                        None => return Signals::default(),
                        Some(false) => continue,
                    }
                }
            }
            break;
        }
        let installed = self.replace(|leaf| {
            if leaf.session != Some(snapshot.session) {
                return leaf.clone();
            }
            // The Agent judged the list under the evidence this snapshot
            // replaces, so it is dropped with the identity; the Agent sends
            // a list after every snapshot. It is remembered, binding
            // nothing, so that re-arming the same list needs no drain beyond
            // this one. A device change forgets it.
            let superseded = leaf
                .inputs
                .as_ref()
                .filter(|inputs| inputs.local_device == snapshot.local_device)
                .map(|inputs| {
                    if inputs.bindings.is_empty() {
                        Arc::clone(&inputs.superseded)
                    } else {
                        Arc::clone(&inputs.bindings)
                    }
                })
                .unwrap_or_default();
            Leaf {
                session: leaf.session,
                inputs: Some(Arc::new(Inputs {
                    session: snapshot.session,
                    sequence: snapshot.sequence,
                    fingerprint: snapshot.fingerprint,
                    local_device: snapshot.local_device,
                    identity: None,
                    epoch: next_epoch,
                    bindings: Arc::default(),
                    superseded,
                })),
            }
        });
        // After the swap and outside the write side: the fetch must wake to
        // the inputs that need it, never to the ones they replaced.
        let waiting = installed
            .and_then(|leaf| leaf.inputs)
            .filter(|inputs| inputs.epoch == next_epoch);
        Signals {
            applied: waiting.is_some(),
            refresh: waiting.map(|_| self.asked(next_epoch)),
            published: false,
        }
    }

    /// The inputs of the live session that still need an identity.
    pub fn waiting(&self) -> Option<Arc<Inputs>> {
        self.load()?
            .inputs
            .filter(|inputs| inputs.identity.is_none())
    }

    /// Install the device identity the host confirmed for `waiting`, if the
    /// epoch it was fetched under is still current. The caller has already
    /// checked that `identity` is `waiting.local_device`'s. Drains, so a host
    /// with an async runtime calls it from a blocking task. Answers whether
    /// it installed.
    pub fn install_identity(&self, waiting: &Inputs, identity: DeviceIdentity) -> bool {
        if identity.device != waiting.local_device {
            return false;
        }
        // Cheaply first, so a stale fetch does not even drain; then again
        // under the write side.
        if !self.waiting().is_some_and(|now| fetched_for(&now, waiting)) {
            return false;
        }
        let matched = std::cell::Cell::new(false);
        let installed = self.replace(|leaf| match &leaf.inputs {
            Some(inputs) if fetched_for(inputs, waiting) => {
                matched.set(true);
                Leaf {
                    session: leaf.session,
                    inputs: Some(Arc::new(Inputs {
                        identity: Some(identity),
                        ..(**inputs).clone()
                    })),
                }
            }
            _ => {
                matched.set(false);
                leaf.clone()
            }
        });
        // A poisoned fence installs nothing, whatever matched.
        matched.get()
            && installed
                .and_then(|leaf| leaf.inputs)
                .is_some_and(|inputs| inputs.identity == Some(identity))
    }

    /// The Agent's binding list for the live session. Another session, no
    /// authorization yet, or a sequence that is not newer is ignored. An
    /// unchanged list only advances the sequence, with no drain; any other
    /// list (a Profile added, removed or given another reference) revokes,
    /// drains what was admitted, and installs it. A list for another device
    /// than the snapshot's binds nothing.
    pub fn bindings_replaced(&self, list: &BindingList) -> Signals {
        let decoded = &list.bindings;
        let next_epoch = self.epoch.load(Ordering::SeqCst) + 1;
        loop {
            let Some(current) = self.load() else {
                return Signals::default();
            };
            let Some(inputs) = current
                .inputs
                .as_ref()
                .filter(|_| current.session == Some(list.session))
            else {
                return Signals::default();
            };
            if list.sequence <= inputs.sequence {
                return Signals::default();
            }
            if list.local_device != inputs.local_device {
                break;
            }
            let unchanged = *inputs.bindings == **decoded;
            // The list the last revoking snapshot dropped, sent again: that
            // snapshot's drain already covered it, and nothing was bound by
            // a list in between.
            let rearmed = inputs.bindings.is_empty()
                && !decoded.is_empty()
                && *inputs.superseded == **decoded;
            if !unchanged && !rearmed {
                break;
            }
            // A list with no identity present is also the identity retry.
            let retry = inputs.identity.is_none();
            let next = Leaf {
                session: current.session,
                inputs: Some(Arc::new(Inputs {
                    sequence: list.sequence,
                    bindings: Arc::clone(decoded),
                    superseded: Arc::default(),
                    epoch: if retry { next_epoch } else { inputs.epoch },
                    ..(**inputs).clone()
                })),
            };
            match self.swap_if(&current, next) {
                Some(true) => {
                    return Signals {
                        applied: true,
                        refresh: retry.then(|| self.asked(next_epoch)),
                        published: rearmed,
                    };
                }
                None => return Signals::default(),
                Some(false) => continue,
            }
        }
        let applied = std::cell::Cell::new(false);
        let installed = self.replace(|leaf| match &leaf.inputs {
            Some(inputs)
                if leaf.session == Some(list.session) && list.sequence > inputs.sequence =>
            {
                applied.set(true);
                let bindings = if list.local_device == inputs.local_device {
                    Arc::clone(decoded)
                } else {
                    Arc::default()
                };
                let retry = inputs.identity.is_none();
                Leaf {
                    session: leaf.session,
                    inputs: Some(Arc::new(Inputs {
                        sequence: list.sequence,
                        bindings,
                        superseded: Arc::default(),
                        epoch: if retry { next_epoch } else { inputs.epoch },
                        ..(**inputs).clone()
                    })),
                }
            }
            _ => {
                applied.set(false);
                leaf.clone()
            }
        });
        // After the swap and outside the write side, as `authorized` does.
        let waiting = installed
            .as_ref()
            .and_then(|leaf| leaf.inputs.as_ref())
            .filter(|inputs| inputs.epoch == next_epoch)
            .is_some();
        Signals {
            applied: installed.is_some() && applied.get(),
            refresh: waiting.then(|| self.asked(next_epoch)),
            published: true,
        }
    }

    /// A binding list the host refused for `session`: nothing it published
    /// stays bound while the Agent is told so. Drains when there was
    /// anything to withdraw; another session is ignored.
    pub fn withdraw_bindings(&self, session: SessionId) {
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
                    superseded: Arc::default(),
                    ..(**inputs).clone()
                })),
            },
            _ => leaf.clone(),
        });
    }

    /// The references that bind this device now, in the live session's
    /// inputs: what a consumer may keep per binding.
    pub fn bound_references(&self) -> Vec<BindingReference> {
        let Some(inputs) = self.load().and_then(|leaf| leaf.inputs) else {
            return Vec::new();
        };
        inputs
            .bindings
            .iter()
            .filter(|(profile, _)| inputs.acting(**profile).is_some())
            .map(|(_, published)| published.reference.clone())
            .collect()
    }

    /// The read side, once per effect: while the guard is held no revocation
    /// completes. `None` when the barrier is poisoned. The guard alone
    /// admits nothing: check [`Identity::current`] (or the host's own
    /// verdict on [`Identity::live`]) while holding it.
    pub fn admit(&self) -> Option<RwLockReadGuard<'_, ()>> {
        match self.barrier.read() {
            Ok(guard) => Some(guard),
            Err(_) => {
                self.poisoned();
                None
            }
        }
    }

    /// The live inputs, only while the fence is up.
    pub fn live(&self) -> Option<Arc<Inputs>> {
        if !self.active.load(Ordering::SeqCst) {
            return None;
        }
        self.load()?.inputs
    }

    /// An `Arc` clone under the leaf lock, whether or not the fence is up:
    /// for history checks and diagnostics, never for current authority.
    /// `None` when the lock is poisoned.
    pub fn load(&self) -> Option<Leaf> {
        match self.inputs.lock() {
            Ok(leaf) => Some(leaf.clone()),
            Err(_) => {
                self.poisoned();
                None
            }
        }
    }

    /// Identity of the live control evidence, for invalidating what was
    /// observed under it. It grants nothing.
    pub fn control_epoch(&self) -> Option<(SessionId, u64)> {
        let inputs = self.live()?;
        Some((inputs.session, inputs.epoch))
    }

    /// Whether `actor` is this device acting for its Profile right now: the
    /// production verdict. Without the barrier; an effect holds
    /// [`Identity::admit`]'s guard around it.
    pub fn current(&self, actor: &Actor) -> Result<(), Denied> {
        let inputs = self.live().ok_or(Denied::Unavailable)?;
        let identity = inputs.identity.ok_or(Denied::Unavailable)?;
        if identity.device == actor.device && inputs.bound(actor).is_some() {
            return Ok(());
        }
        // Empty and missing publications are also the bridge's initial and
        // reconnect states. Only a positive installed publication can prove
        // this actor differs.
        if inputs.bindings.contains_key(&actor.profile) {
            Err(Denied::NotThisActor)
        } else {
            Err(Denied::Unavailable)
        }
    }

    /// The exact published origin binding for `profile`, if it binds this
    /// device now.
    pub fn member_reference(&self, profile: ProfileId) -> Result<BindingReference, Denied> {
        let inputs = self.live().ok_or(Denied::Unavailable)?;
        let published = inputs.bindings.get(&profile).ok_or(Denied::Unavailable)?;
        inputs.identity.ok_or(Denied::Unavailable)?;
        inputs.acting(profile).ok_or(Denied::NotThisActor)?;
        Ok(published.reference.clone())
    }

    /// Run `effect` as `actor`, admitted once: the barrier's read side is
    /// held for the whole effect, so a revocation ordered before it refuses
    /// it and one ordered after it waits for it.
    pub fn with_current<T>(&self, actor: &Actor, effect: impl FnOnce() -> T) -> Result<T, Denied> {
        let _admitted = self.admit().ok_or(Denied::Unavailable)?;
        self.current(actor)?;
        Ok(effect())
    }

    /// Record that a host is asked to fetch for `epoch`.
    fn asked(&self, epoch: u64) -> u64 {
        self.epoch.fetch_max(epoch, Ordering::SeqCst);
        epoch
    }

    /// Refuse first, then drain, then swap. `next` sees the leaf as it is
    /// under the write side and may be asked again if a sequence-only update
    /// swapped meanwhile. A poisoned barrier still drains (the error carries
    /// the acquired guard) but installs nothing, permanently.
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
                "auth identity: a fence lock is poisoned; every effect under a local \
                 identity refuses until the process restarts"
            );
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

    /// The fence's own locks, for a host's tests that assert nothing slow
    /// runs under them. Never for product code: taking the write side here
    /// is a revocation nobody ordered.
    #[cfg(any(test, feature = "test-support"))]
    pub fn barrier(&self) -> &RwLock<()> {
        &self.barrier
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn leaf(&self) -> &Mutex<Leaf> {
        &self.inputs
    }

    /// Whether the one poisoned-fence warning has been given.
    #[cfg(any(test, feature = "test-support"))]
    pub fn poison_reported(&self) -> bool {
        self.poison_reported.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests;
