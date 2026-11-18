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
use koru_store_core::collaboration::{
    ActivationBasis, ActivationEvidence, Actor, BindingEvidenceId,
};
use koru_store_core::creation::{Context, Mode};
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

/// The Agent's latest list of the Profiles this device speaks for. That this
/// device created each Profile is taken from the Agent; [`Inputs::bound`]
/// checks only that an entry is the origin claim of the identity the bridge
/// reported (see the module header).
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
    /// The Agent's latest binding list for this session, judged by it under
    /// this snapshot's evidence. Empty until one arrives, and again after
    /// every revoking snapshot.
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
    /// `actor.binding`; and that reference being, structurally, the zero-edge
    /// claim of exactly the installed identity under this device as the
    /// Profile's root (`verify_origin`; no signature is involved). It does not
    /// establish that this device created the Profile: that is the Agent's
    /// judgement, which the publication carries. Pure: comparisons and one
    /// hash.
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
    /// The `retention` count the retention task last finished a pass for:
    /// its own completion signal.
    retained: tokio::sync::watch::Sender<u64>,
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
            retained: tokio::sync::watch::channel(0).0,
            poison_reported: AtomicBool::new(false),
        }
    }

    /// The device identity installed for the live session, if any. For tests
    /// and the joint bridge test; it authorizes nothing.
    #[cfg(any(test, feature = "test-support"))]
    pub fn identity(&self) -> Option<DeviceIdentity> {
        self.load()?.inputs?.identity
    }

    /// Exact published origin binding for the placement the Store read. No
    /// caller-selected actor and no Store, bridge or network work here.
    pub fn member_reference(&self, placement: ProfileId) -> Result<BindingReference> {
        let inputs = self.live().ok_or_else(refused)?;
        let published = inputs.bindings.get(&placement).ok_or_else(refused)?;
        let actor = Actor {
            profile: placement,
            device: inputs.identity.ok_or_else(refused)?.device,
            binding: published.evidence,
        };
        inputs.bound(&actor).ok_or_else(|| {
            koru_store_core::local_pending::authoritative_denial(
                "published binding does not match the installed identity",
            )
        })?;
        Ok(published.reference.clone())
    }

    /// Recheck hint after identity installation or a binding publication.
    /// The counter is notification only: it is not an authority generation
    /// or proof of readiness, and does not cover every bridge drain/end.
    pub(in crate::daemon) fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.retention.subscribe()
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
                // The evidence the list was judged under did not move, so a
                // sequence-only snapshot keeps it (see the module header).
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
            // The Agent judged the list under the evidence this snapshot
            // replaces (a hosted deletion is in the fingerprint), so it is
            // dropped with the identity; the Agent sends a list after every
            // snapshot. It is remembered, binding nothing, so that re-arming
            // the same list needs no drain beyond this one. A device change
            // forgets it.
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
                    session: snapshot.session_id,
                    sequence: snapshot.sequence,
                    fingerprint: snapshot.evidence_fingerprint,
                    local_device: snapshot.local_device,
                    identity: None,
                    epoch: next_epoch,
                    bindings: Arc::default(),
                    superseded,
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
        let next_epoch = *self.refresh.borrow() + 1;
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
            if snapshot.local_device != inputs.local_device {
                break;
            }
            let unchanged = *inputs.bindings == *decoded;
            // The list the last revoking snapshot dropped, sent again: that
            // snapshot's drain already covered it, and nothing was bound by
            // a list in between.
            let rearmed =
                inputs.bindings.is_empty() && !decoded.is_empty() && *inputs.superseded == *decoded;
            if !unchanged && !rearmed {
                break;
            }
            // A list with no identity present is also the identity retry.
            let retry = inputs.identity.is_none();
            let next = Leaf {
                session: current.session,
                inputs: Some(Arc::new(Inputs {
                    sequence: snapshot.sequence,
                    bindings: Arc::clone(&decoded),
                    superseded: Arc::default(),
                    epoch: if retry { next_epoch } else { inputs.epoch },
                    ..(**inputs).clone()
                })),
            };
            match self.swap_if(&current, next) {
                Some(true) => {
                    if retry {
                        self.refresh.send_replace(next_epoch);
                    }
                    if rearmed {
                        self.retention.send_modify(|count| *count += 1);
                    }
                    return;
                }
                None => return,
                Some(false) => continue,
            }
        }
        let installed = self.replace(|leaf| match &leaf.inputs {
            Some(inputs)
                if leaf.session == Some(snapshot.session_id)
                    && snapshot.sequence > inputs.sequence =>
            {
                let bindings = if snapshot.local_device == inputs.local_device {
                    Arc::clone(&decoded)
                } else {
                    Arc::default()
                };
                let retry = inputs.identity.is_none();
                Leaf {
                    session: leaf.session,
                    inputs: Some(Arc::new(Inputs {
                        sequence: snapshot.sequence,
                        bindings,
                        superseded: Arc::default(),
                        epoch: if retry { next_epoch } else { inputs.epoch },
                        ..(**inputs).clone()
                    })),
                }
            }
            _ => leaf.clone(),
        });
        // After the swap and outside the write side, as `authorized` does.
        if let Some(inputs) = installed.and_then(|leaf| leaf.inputs)
            && inputs.epoch == next_epoch
        {
            self.refresh.send_replace(next_epoch);
        }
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
                    superseded: Arc::default(),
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

    /// Whether a local authority is installed and live right now. When it is
    /// not (between control sessions, before an identity is installed), its
    /// refusals say nothing about membership.
    pub(in crate::daemon) fn is_live(&self) -> bool {
        self.live().is_some()
    }

    /// Identity of the live control evidence, for invalidating status
    /// observations. It grants no permission to use an actor or a key.
    pub(super) fn control_epoch(&self) -> Option<(ControlSessionId, u64)> {
        let inputs = self.live()?;
        Some((inputs.session, inputs.epoch))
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

/// The first wait before the identity refresher retries a missing identity
/// on its own, and the longest: it doubles in between.
const RETRY_FIRST: std::time::Duration = std::time::Duration::from_secs(1);
const RETRY_LONGEST: std::time::Duration = std::time::Duration::from_secs(30);

/// The identity refresher: one fetch per epoch, restarted when the epoch
/// moves mid-fetch, and retried with a bounded backoff (1 s doubling to 30 s)
/// while a session holds inputs that still have no identity. One fetch at a
/// time, outside every fence lock, on the runtime, never from a Store worker
/// turn; the install itself runs on a blocking task. Runs for the life of the
/// Store's runtime.
pub async fn refresh(state: Arc<AppState>, local: Arc<LocalAuthority>) {
    refresh_with_backoff(state, local, RETRY_FIRST, RETRY_LONGEST).await
}

async fn refresh_with_backoff(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    first: std::time::Duration,
    longest: std::time::Duration,
) {
    let mut epochs = local.refresh.subscribe();
    let mut backoff = first;
    loop {
        epochs.borrow_and_update();
        tokio::select! {
            () = local.refresh_identity(&state.creation) => {}
            changed = epochs.changed() => {
                if changed.is_err() {
                    return;
                }
                backoff = first;
                continue;
            }
        }
        if local.waiting().is_some() {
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
    if !state.set_local_member(local.clone()) {
        tracing::warn!("local authority: the local member seam could not be installed");
        return None;
    }
    tokio::spawn(refresh(Arc::clone(state), Arc::clone(&local)));
    tokio::spawn(retain(Arc::clone(state), Arc::clone(&local)));
    Some(local)
}

#[cfg(test)]
mod tests;
