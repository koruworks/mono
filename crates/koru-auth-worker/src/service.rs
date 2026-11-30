// SPDX-License-Identifier: MPL-2.0

//! One root's auth, as its sibling workers hold it: the membership worker
//! behind a lock and the identity state beside it.
//!
//! [`Auth`] is what a gateway process opens once per root and hands to every
//! worker that needs an authority answer (Store today, Chat next). It runs
//! on its callers' threads: a decision is a short critical section around
//! [`AuthWorker`], which verifies, stores and then shows. Nothing here calls
//! back into a caller, so the only lock order is "the caller's own locks,
//! then auth".
//!
//! **A governance is a set that only grows.** Two holders of one governance
//! converge on the union of what they hold, and every member of that union
//! is a signed value that verified as part of a whole history. So the one
//! write a holder asks for is [`Auth::union`]: make auth hold at least this
//! set, and tell me what auth holds that I do not. A first share is the same
//! request for a governance that stays [`ScopeState::Pending`] until its
//! holder reports the resource side committed.
//!
//! **An admission is decided, then shown.** The one write that is not a
//! union is [`Auth::admit`]: the Store asks it last inside the transaction
//! that records an admission's result, and the process may stop before that
//! transaction commits. So auth verifies the admission and stores it apart
//! from the governance, answering nothing from it, and shows the Grant only
//! when a later union offers it: every Store writer loads (and so offers)
//! its committed copy first. A decision an earlier run left is failed by
//! the first reconcile of a committed copy that lacks it
//! ([`crate::worker`]).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use koru_auth_core::binding::BindingReference;
use koru_auth_core::governance::foreign::{self, ForeignRefusal};
use koru_auth_core::governance::projection::MemberView;
use koru_auth_core::governance::projection::project;
use koru_auth_core::governance::{Actor, FactId, Generation, Role, SignedFact, SignedGenesis};
use koru_auth_core::repository::{Batch, FactRepository, RepositoryError, ScopeKey, ScopeState};
use koru_auth_core::{BindingEvidenceId, ProfileId, WorkspaceId};

use crate::gate::Gate;
use crate::identity::Identity;
use crate::view::{Closed, Incarnation, Slot, Standing, View};
use crate::worker::{AuthWorker, Refusal};

/// How a holder offers a governance to auth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offer {
    /// A first share whose resource side has not committed yet. Stored
    /// pending: it answers no standing and is not sent to anyone. A pending
    /// governance an earlier attempt left for the same workspace under
    /// another genesis is deleted first; a retry under the same genesis
    /// continues it.
    FirstShare,
    /// A governance its holder has committed: stored active, and a pending
    /// one under the same genesis is finalized.
    Committed,
    /// An addition to a governance auth already holds, whatever its state:
    /// nothing is finalized by it, and a governance auth does not hold is
    /// refused as unknown.
    Addition,
}

/// What auth holds that the offered set lacks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Missing {
    pub references: Vec<BindingReference>,
    pub facts: Vec<SignedFact>,
}

impl Missing {
    pub fn is_empty(&self) -> bool {
        self.references.is_empty() && self.facts.is_empty()
    }
}

/// A member of a workspace, as its governance projects it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    /// Profile, role, the binding the membership is pinned to (the only
    /// device whose signatures count for it), and the stated name, color
    /// and icon.
    pub view: MemberView,
    /// The pinned binding's reference, which names the member's device
    /// identity: its device id, signing key and endpoint.
    pub reference: Option<BindingReference>,
}

/// This device's standing in a workspace as one of its own Profiles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalStanding {
    /// A current member, acting from the device the membership is pinned to.
    Member {
        actor_binding: BindingEvidenceId,
        role: Role,
        revision: u64,
    },
    /// A current member whose membership is pinned to another device than
    /// this one, or this device does not speak for the Profile right now.
    NotThisDevice,
    /// The governance is open and the Profile is not a current member.
    NotMember,
    /// No answer now. Never a permission.
    Unavailable,
    /// The stored governance is damaged or does not verify.
    RecoveryRequired,
    /// Nothing live is stored for the workspace.
    Unknown,
}

/// One root's auth. See the module header.
pub struct Auth<R> {
    worker: Mutex<AuthWorker<R>>,
    identity: Arc<Identity>,
    gate: Gate,
    incarnation: Incarnation,
}

impl<R: FactRepository> Auth<R> {
    /// Start over `repository` as a new incarnation: every stored governance
    /// is read, verified and projected before anything is answered.
    pub fn start(repository: R) -> Result<Self, RepositoryError> {
        let incarnation = Incarnation::mint();
        let worker = AuthWorker::start(repository, incarnation)?;
        // Every finalized governance that verified opens at its first
        // generation of this run; everything else stays closed.
        let gate = Gate::new(incarnation);
        for (key, slot) in worker.slots() {
            if let Some(view) = slot.view().filter(|view| view.state == ScopeState::Active) {
                let generation = gate
                    .close(key.workspace)
                    .map_err(|_| RepositoryError::Corrupt)?;
                let _ = gate.open(key.workspace, generation, view.revision);
            }
        }
        Ok(Self {
            worker: Mutex::new(worker),
            identity: Arc::new(Identity::new()),
            gate,
            incarnation,
        })
    }

    /// The publication gate: the ordering between a change of authority and
    /// the effects of the workers that enforce it ([`crate::gate`]).
    pub fn gate(&self) -> &Gate {
        &self.gate
    }

    pub fn incarnation(&self) -> Incarnation {
        self.incarnation
    }

    /// Which Profiles this device speaks for, and the fence local effects
    /// are admitted through.
    pub fn identity(&self) -> &Arc<Identity> {
        &self.identity
    }

    /// Make auth hold at least `references` and `facts` for `genesis`'s
    /// governance, and answer what auth holds that they lack.
    ///
    /// Verify, then store, then show: the union is verified as one whole
    /// history before anything is written, and it is on the disk before any
    /// answer changes. A governance auth does not hold yet is stored as
    /// `offer` says. One that is closed as uncertain is read back first.
    ///
    /// Whenever this changes what the workspace's governance says, the gate
    /// is closed under a new generation **before** the write and opened for
    /// it only after the committed view is in place; a write whose outcome
    /// is uncertain leaves it closed.
    pub fn union(
        &self,
        genesis: &SignedGenesis,
        references: &BTreeMap<BindingEvidenceId, BindingReference>,
        facts: &BTreeMap<FactId, SignedFact>,
        offer: Offer,
    ) -> Result<Missing, Refusal> {
        let key = ScopeKey::of(genesis).map_err(|_| Refusal::Unknown)?;
        let mut worker = self.lock()?;
        if matches!(worker.slot(&key), Some(Slot::Closed(Closed::Uncertain))) {
            worker.reload(&key);
        }
        let held = match worker.slot(&key) {
            Some(Slot::Open(view)) => Some(view.clone()),
            Some(Slot::Closed(closed)) => return Err(Refusal::Closed(*closed)),
            Some(Slot::Retired) => return Err(Refusal::Retired),
            None => None,
        };
        let Some(held) = held else {
            if offer == Offer::Addition {
                return Err(Refusal::Unknown);
            }
            // Another live governance for this workspace: a pending first
            // share that never committed gives way to a new one, and is
            // deleted (it was never current and was sent to nobody).
            // Anything else stands.
            let other = worker
                .live(key.workspace)
                .map(|(_, slot)| slot.view().map(|view| view.state));
            if let Some(state) = other {
                if offer == Offer::FirstShare && state == Some(ScopeState::Pending) {
                    worker.forget(key.workspace)?;
                } else {
                    return Err(Refusal::Conflict);
                }
            }
            let state = match offer {
                Offer::FirstShare => ScopeState::Pending,
                Offer::Committed | Offer::Addition => ScopeState::Active,
            };
            let initial = Batch {
                references: references.values().cloned().collect(),
                facts: facts.values().cloned().collect(),
            };
            let generation = self.close(key.workspace)?;
            let committed = worker.install(genesis, &initial, state)?;
            self.open(&committed.view, generation);
            return Ok(Missing::default());
        };
        let batch = beyond(&held, references, facts);
        // Decided admissions this offer settles: finalized when it holds the
        // Grant, failed when it is the committed copy and an earlier run
        // decided it. Deleted in the same write that stores the batch.
        let settled = worker.settled_by(&key, facts, offer == Offer::Committed);
        let finalizes = offer == Offer::Committed && held.state == ScopeState::Pending;
        if !batch.is_empty() || finalizes {
            let generation = self.close(key.workspace)?;
            let changed = (|| {
                if !batch.is_empty() || !settled.is_empty() {
                    worker.settle(&key, &batch, &settled)?;
                }
                if finalizes {
                    worker.set_state(&key, ScopeState::Active)?;
                }
                Ok(())
            })();
            // What is held now, whether the change landed or was refused
            // with nothing written. Nothing held (uncertain, damaged) leaves
            // the workspace closed.
            if let Some(view) = worker.slot(&key).and_then(Slot::view) {
                self.open(view, generation);
            }
            changed?;
        } else if !settled.is_empty() {
            // Nothing the governance says changes (a failed decision, or a
            // Grant the view already holds), so the gate stays as it is.
            worker.settle(&key, &Batch::default(), &settled)?;
        }
        Ok(Missing {
            references: held
                .references
                .iter()
                .filter(|(id, _)| !references.contains_key(*id))
                .map(|(_, reference)| reference.clone())
                .collect(),
            facts: held
                .facts
                .iter()
                .filter(|(id, _)| !facts.contains_key(*id))
                .map(|(_, fact)| fact.clone())
                .collect(),
        })
    }

    /// Decide an admission into `genesis`'s governance: `references` and
    /// `facts` are the set its holder is about to commit, holding the Grant
    /// `grant`. Verified whole with what auth holds, exactly as a union is,
    /// and then stored apart from the governance: no standing, member,
    /// snapshot, missing value or gate generation changes. The Grant is
    /// shown when a later union offers it (the holder committed), and is
    /// deleted if the holder's committed copy, reconciled by a later run,
    /// lacks it (see the module header).
    ///
    /// A governance auth does not hold, or holds closed or retired, is
    /// refused as a union would refuse it. The same decision again is a
    /// repeat; the same Grant with other values refuses.
    pub fn admit(
        &self,
        genesis: &SignedGenesis,
        references: &BTreeMap<BindingEvidenceId, BindingReference>,
        facts: &BTreeMap<FactId, SignedFact>,
        grant: FactId,
    ) -> Result<(), Refusal> {
        let key = ScopeKey::of(genesis).map_err(|_| Refusal::Unknown)?;
        let mut worker = self.lock()?;
        if matches!(worker.slot(&key), Some(Slot::Closed(Closed::Uncertain))) {
            worker.reload(&key);
        }
        let held = match worker.slot(&key) {
            Some(Slot::Open(view)) => view.clone(),
            Some(Slot::Closed(closed)) => return Err(Refusal::Closed(*closed)),
            Some(Slot::Retired) => return Err(Refusal::Retired),
            None => return Err(Refusal::Unknown),
        };
        worker.admit(&key, &beyond(&held, references, facts), grant)
    }

    /// Take what another member's device sent over an authenticated
    /// session: `references` and `facts` for `genesis`'s governance, from
    /// `peer` at `generation`, judged by the conservative live rule (Q49,
    /// `koru_auth_core::governance::foreign`) against what auth holds, then
    /// stored and shown exactly as a union stores and shows. With `loss`, a
    /// terminal transfer (a removal of this device's member, or the peer's
    /// own Leave), whose other facts are the loss's history; `ends` is the
    /// member the loss must end, which the candidate must show ended.
    ///
    /// Answers whether anything was added: `false` when everything sent is
    /// held already. A refusal writes nothing. A decided admission whose
    /// Grant arrives this way is finalized with it.
    #[allow(clippy::too_many_arguments)]
    pub fn union_foreign(
        &self,
        genesis: &SignedGenesis,
        references: &[BindingReference],
        facts: &[SignedFact],
        peer: &Actor,
        generation: Generation,
        loss: Option<FactId>,
        ends: Option<ProfileId>,
    ) -> Result<bool, Refusal> {
        let key = ScopeKey::of(genesis).map_err(|_| Refusal::Unknown)?;
        let mut worker = self.lock()?;
        if matches!(worker.slot(&key), Some(Slot::Closed(Closed::Uncertain))) {
            worker.reload(&key);
        }
        let held = match worker.slot(&key) {
            Some(Slot::Open(view)) => view.clone(),
            Some(Slot::Closed(closed)) => return Err(Refusal::Closed(*closed)),
            Some(Slot::Retired) => return Err(Refusal::Retired),
            None => return Err(Refusal::Unknown),
        };
        if held.genesis != *genesis {
            return Err(Refusal::Foreign(ForeignRefusal::Invalid));
        }
        let Some(accepted) = foreign::judge(
            genesis,
            &held.references,
            &held.facts,
            references,
            facts,
            peer,
            generation,
            loss,
        )
        .map_err(Refusal::Foreign)?
        else {
            return Ok(false);
        };
        if let Some(target) = ends {
            // The loss must be effective: the member it ends is no longer
            // active in the candidate.
            let mut candidate = held.facts.clone();
            candidate.extend(
                accepted
                    .facts
                    .iter()
                    .filter_map(|fact| fact.id().ok().map(|id| (id, fact.clone()))),
            );
            let mut pins = held.references.clone();
            for reference in &accepted.references {
                if let Ok(id) = reference.id() {
                    pins.insert(id, reference.clone());
                }
            }
            let effective = project(genesis, &candidate, &pins).is_ok_and(|projection| {
                projection
                    .members
                    .get(&target)
                    .is_none_or(|(_, _, role)| role.is_none())
            });
            if !effective {
                return Err(Refusal::Foreign(ForeignRefusal::NotPermitted));
            }
        }
        let offered: BTreeMap<FactId, SignedFact> = accepted
            .facts
            .iter()
            .filter_map(|fact| fact.id().ok().map(|id| (id, fact.clone())))
            .collect();
        let settled = worker.settled_by(&key, &offered, false);
        let batch = Batch {
            references: accepted.references,
            facts: accepted.facts,
        };
        let generation = self.close(key.workspace)?;
        let changed = worker.settle(&key, &batch, &settled).map(|_| ());
        if let Some(view) = worker.slot(&key).and_then(Slot::view) {
            self.open(view, generation);
        }
        changed?;
        Ok(true)
    }

    /// Replace what auth holds for `genesis`'s governance with exactly
    /// `references` and `facts`: a rejoin's rebuilt record, which may lack
    /// what only this device held. Verified whole before anything is
    /// written; the gate closes first and opens for the committed view. A
    /// governance auth does not hold is refused as unknown.
    pub fn rebuild(
        &self,
        genesis: &SignedGenesis,
        references: &BTreeMap<BindingEvidenceId, BindingReference>,
        facts: &BTreeMap<FactId, SignedFact>,
    ) -> Result<(), Refusal> {
        let key = ScopeKey::of(genesis).map_err(|_| Refusal::Unknown)?;
        let mut worker = self.lock()?;
        if matches!(worker.slot(&key), Some(Slot::Closed(Closed::Uncertain))) {
            worker.reload(&key);
        }
        let batch = Batch {
            references: references.values().cloned().collect(),
            facts: facts.values().cloned().collect(),
        };
        let generation = self.close(key.workspace)?;
        let rebuilt = worker.rebuild(&key, &batch);
        if let Some(view) = worker.slot(&key).and_then(Slot::view) {
            self.open(view, generation);
        }
        rebuilt.map(|_| ())
    }

    /// This device no longer holds any copy of `workspace`: close it in the
    /// gate and delete what auth holds for it, so a later join starts from
    /// the sharer's record alone. Nothing held is a repeat.
    pub fn forget(&self, workspace: WorkspaceId) -> Result<(), Refusal> {
        let mut worker = self.lock()?;
        if worker.slots().all(|(key, _)| key.workspace != workspace) {
            return Ok(());
        }
        self.close(workspace)?;
        worker.forget(workspace)
    }

    /// Record that this device's member chose not to tell `profile` about
    /// its removal from `workspace` at `generation`: the membership session
    /// then sends that removal neither on a session at the time nor when the
    /// member next connects. This device's choice only, kept in `auth.db`;
    /// a later removal of a later generation is told unless recorded too.
    pub fn set_untold_removal(
        &self,
        workspace: WorkspaceId,
        profile: ProfileId,
        generation: Generation,
    ) -> Result<(), Refusal> {
        let mut worker = self.lock()?;
        let key = *worker.live(workspace).ok_or(Refusal::Unknown)?.0;
        worker.set_untold(&key, profile, Some(generation))
    }

    /// Clear the choice [`Self::set_untold_removal`] recorded: the removal
    /// is told again. Nothing recorded is a repeat.
    pub fn clear_untold_removal(
        &self,
        workspace: WorkspaceId,
        profile: ProfileId,
    ) -> Result<(), Refusal> {
        let mut worker = self.lock()?;
        let key = *worker.live(workspace).ok_or(Refusal::Unknown)?.0;
        worker.set_untold(&key, profile, None)
    }

    /// The generation of `profile`'s removal from `workspace` this device
    /// chose not to tell, if it did.
    pub fn untold_removal(
        &self,
        workspace: WorkspaceId,
        profile: ProfileId,
    ) -> Result<Option<Generation>, Refusal> {
        let worker = self.lock()?;
        let key = *worker.live(workspace).ok_or(Refusal::Unknown)?.0;
        worker.untold(&key, profile)
    }

    /// The workspaces whose governance is open and finalized now: what a
    /// membership session may be held for.
    pub fn workspaces(&self) -> Vec<WorkspaceId> {
        let Ok(worker) = self.lock() else {
            return Vec::new();
        };
        worker
            .slots()
            .filter_map(|(key, slot)| {
                slot.view()
                    .filter(|view| view.state == ScopeState::Active)
                    .map(|_| key.workspace)
            })
            .collect()
    }

    /// The verified view of `workspace`'s live governance, if one is open.
    pub fn view(&self, workspace: WorkspaceId) -> Option<Arc<View>> {
        let worker = self.lock().ok()?;
        worker.live(workspace)?.1.view().cloned()
    }

    /// `profile`'s standing in `workspace`'s live governance.
    pub fn standing(&self, workspace: WorkspaceId, profile: ProfileId) -> Standing {
        let Ok(worker) = self.lock() else {
            return Standing::Unavailable;
        };
        match worker.live(workspace) {
            Some((key, _)) => worker.standing(key, profile),
            None => Standing::Unknown,
        }
    }

    /// The current members of `workspace`, or `None` when no active
    /// governance is open for it.
    pub fn members(&self, workspace: WorkspaceId) -> Option<Vec<Member>> {
        let view = self.view(workspace)?;
        if view.state != ScopeState::Active {
            return None;
        }
        Some(
            view.projection
                .member_views()
                .into_iter()
                .map(|member| Member {
                    reference: view.references.get(&member.pin).cloned(),
                    view: member,
                })
                .collect(),
        )
    }

    /// This device's standing in `workspace` as `profile`: a current member
    /// whose membership is pinned to the binding this device publishes for
    /// the Profile now. Both halves are read without waiting; an effect that
    /// must not outlive either holds [`Identity::admit`]'s guard around it.
    pub fn local_standing(&self, workspace: WorkspaceId, profile: ProfileId) -> LocalStanding {
        match self.standing(workspace, profile) {
            Standing::Member {
                role,
                binding,
                revision,
            } => {
                let acting = self
                    .identity
                    .live()
                    .and_then(|inputs| inputs.acting(profile));
                match acting {
                    Some(Actor { binding: own, .. }) if own == binding => LocalStanding::Member {
                        actor_binding: binding,
                        role,
                        revision,
                    },
                    _ => LocalStanding::NotThisDevice,
                }
            }
            Standing::NotMember { .. } => LocalStanding::NotMember,
            Standing::Unavailable => LocalStanding::Unavailable,
            Standing::RecoveryRequired => LocalStanding::RecoveryRequired,
            Standing::Unknown => LocalStanding::Unknown,
        }
    }

    /// The worker, for a caller that needs more than one step under one
    /// lock. The closure must not block: no disk of its own, no network, no
    /// other lock.
    pub fn with<T>(&self, step: impl FnOnce(&mut AuthWorker<R>) -> T) -> Result<T, Refusal> {
        Ok(step(&mut *self.lock()?))
    }

    /// Close `workspace` in the gate for a change about to be written.
    fn close(&self, workspace: WorkspaceId) -> Result<u64, Refusal> {
        self.gate
            .close(workspace)
            .map_err(|_| Refusal::Closed(Closed::Uncertain))
    }

    /// Open the gate for `view` at `generation`, if it is finalized: a
    /// pending governance answers nothing and stays closed.
    fn open(&self, view: &View, generation: u64) {
        if view.state == ScopeState::Active {
            let _ = self
                .gate
                .open(view.key.workspace, generation, view.revision);
        }
    }

    /// A poisoned lock means a decision panicked half way: what is held in
    /// memory is not known to match the disk, so everything refuses until
    /// the process restarts and reads it back.
    fn lock(&self) -> Result<MutexGuard<'_, AuthWorker<R>>, Refusal> {
        self.worker
            .lock()
            .map_err(|_| Refusal::Closed(Closed::Uncertain))
    }
}

/// What an offered set holds beyond `held`, by id and value.
fn beyond(
    held: &View,
    references: &BTreeMap<BindingEvidenceId, BindingReference>,
    facts: &BTreeMap<FactId, SignedFact>,
) -> Batch {
    Batch {
        references: references
            .iter()
            .filter(|(id, reference)| held.references.get(*id) != Some(*reference))
            .map(|(_, reference)| reference.clone())
            .collect(),
        facts: facts
            .iter()
            .filter(|(id, fact)| held.facts.get(*id) != Some(*fact))
            .map(|(_, fact)| fact.clone())
            .collect(),
    }
}

#[cfg(test)]
mod tests;
