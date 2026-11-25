// SPDX-License-Identifier: MPL-2.0

//! The publication gate: the in-memory ordering between a change of
//! authority and the effects of the workers that enforce it.
//!
//! Auth's sibling workers (**consumers**) keep their own state in their own
//! databases, and auth takes no lock of theirs. What orders "this member was
//! removed" against "this effect was let through" is this gate: one short
//! in-memory lock per root, a generation per workspace, and each consumer's
//! own fence.
//!
//! **One workspace, one generation.** Every change of a workspace's
//! governance, and every time its view stops being usable, advances the
//! workspace's generation and closes it. It opens again only when a
//! committed, verified view is installed for exactly that generation.
//!
//! **The order a consumer keeps** (its own fence first, then this gate,
//! never the reverse):
//!
//! 1. It takes its own effect fence, then asks [`Gate::admit`] for the
//!    generation its installed view is at. Closed or another generation
//!    refuses before any of its SQL starts. It releases nothing of the gate:
//!    `admit` holds the gate only for the comparison.
//! 2. Auth closes the workspace **before** it queues the invalidation
//!    ([`Gate::close`]), so no new effect slips in while the consumer's
//!    receiver waits for its write fence. Effects admitted earlier finish
//!    under the consumer's fence.
//! 3. The consumer's receiver takes its write fence, drains, installs the
//!    new view (or a closed state), releases its fence, and then calls
//!    [`Gate::acknowledge`] for the generation it installed.
//! 4. A removal is **enforced** only when it is durable and every registered
//!    consumer has acknowledged its generation ([`Gate::enforced`]). A
//!    consumer that is slow or hung delays that report and nothing else: the
//!    gate has been closed to new effects since step 2, and the member is
//!    shown as removed as soon as the removal is durable. Nothing removes a
//!    consumer from the required set on a timeout.
//!
//! **The final handoff of anything disclosed** goes through
//! [`Gate::publish`]: `try_lock`, compare, and a transfer that must not
//! block, inside the gate. Contention answers [`Refused::Busy`], never a
//! wait. A removal ordered before the transfer refuses it; one ordered
//! after cannot recall it.
//!
//! **Nothing here survives a restart, on purpose.** A new process is a new
//! [`Incarnation`]: every consumer registers again, closed, and no
//! acknowledgement or generation from the old run matches.
//!
//! **Notifications only accelerate.** A consumer's wake callback is called
//! after the gate is released, and a consumer that misses one still cannot
//! get past [`Gate::admit`]. Its queue of invalidations is bounded: when it
//! overflows the consumer is told there was a gap and reads every
//! workspace's current cut again.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};

use koru_auth_core::WorkspaceId;

use crate::view::Incarnation;

/// How many invalidations a consumer may leave unread before it is told to
/// read everything again.
pub const QUEUE_BOUND: usize = 256;

/// A consumer's registration: which consumer, and which run of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Registration {
    slot: u32,
    /// This run of the consumer. A consumer that restarts registers again.
    incarnation: [u8; 16],
    /// The run of auth it registered with.
    auth: Incarnation,
}

/// Where a workspace stands in the gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    pub generation: u64,
    /// The revision of the view installed for this generation, when one is.
    /// `None` is closed: a change is being committed, or no usable view.
    pub revision: Option<u64>,
}

/// Why the gate let nothing through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The gate is held by someone else right now. Retry; nothing waits.
    Busy,
    /// The workspace is closed: a change is in flight or it has no view.
    Closed,
    /// The caller's view is not the current one: read the cut again.
    Stale { current: u64 },
    /// The registration is not one this run of auth gave out, or was ended.
    Unregistered,
    /// The gate's lock is poisoned: nothing passes until the process
    /// restarts.
    Poisoned,
}

/// What a consumer installed for a generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Installed {
    /// The verified view of that generation: the consumer may serve under it.
    View,
    /// A closed state: it serves nothing for this workspace. Enough for a
    /// removal to be enforced, never to resume.
    Closed,
}

/// What a consumer reads from its queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pending {
    /// The workspaces that changed, oldest first, each at the generation it
    /// was closed for.
    Changes(Vec<(WorkspaceId, u64)>),
    /// More changed than the queue holds: read every workspace's cut again.
    Gap,
}

struct Consumer {
    name: &'static str,
    incarnation: [u8; 16],
    /// Highest generation acknowledged per workspace, and what was installed.
    acknowledged: BTreeMap<WorkspaceId, (u64, Installed)>,
    queue: VecDeque<(WorkspaceId, u64)>,
    gap: bool,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

#[derive(Default)]
struct State {
    workspaces: BTreeMap<WorkspaceId, Cut>,
    consumers: BTreeMap<u32, Consumer>,
    next: u32,
}

/// One root's gate. See the module header.
pub struct Gate {
    auth: Incarnation,
    state: Mutex<State>,
}

impl Gate {
    /// A gate for this run of auth: every workspace closed, no consumer.
    pub fn new(auth: Incarnation) -> Self {
        Self {
            auth,
            state: Mutex::new(State::default()),
        }
    }

    /// Register a consumer, closed. It has served nothing yet, so it stands
    /// as closed at every workspace's current generation: a change closed
    /// before it registered does not wait for it, and it serves nothing
    /// there until it installs a view itself. Every change closed from now
    /// on waits for it. `wake` is called, outside the gate, whenever
    /// something is queued for it; it must only signal, never call back into
    /// auth.
    pub fn register(
        &self,
        name: &'static str,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Registration, Refused> {
        let mut state = self.lock()?;
        let slot = state.next;
        state.next += 1;
        let incarnation = *uuid::Uuid::new_v4().as_bytes();
        let acknowledged = state
            .workspaces
            .iter()
            .map(|(workspace, cut)| (*workspace, (cut.generation, Installed::Closed)))
            .collect();
        state.consumers.insert(
            slot,
            Consumer {
                name,
                incarnation,
                acknowledged,
                queue: VecDeque::new(),
                gap: false,
                wake,
            },
        );
        Ok(Registration {
            slot,
            incarnation,
            auth: self.auth,
        })
    }

    /// End a registration. The caller has proved the consumer's effect paths
    /// are closed and drained, or that its worker has stopped: after this,
    /// nothing waits for it.
    pub fn deregister(&self, registration: &Registration) -> Result<(), Refused> {
        let mut state = self.lock()?;
        Self::consumer(&mut state, self.auth, registration)?;
        state.consumers.remove(&registration.slot);
        Ok(())
    }

    /// Where `workspace` stands: what a consumer reads to install a view,
    /// at registration and after every invalidation or gap.
    pub fn cut(&self, workspace: WorkspaceId) -> Result<Option<Cut>, Refused> {
        Ok(self.lock()?.workspaces.get(&workspace).copied())
    }

    /// Every workspace's cut: what a consumer reads after a gap.
    pub fn cuts(&self) -> Result<Vec<(WorkspaceId, Cut)>, Refused> {
        Ok(self
            .lock()?
            .workspaces
            .iter()
            .map(|(workspace, cut)| (*workspace, *cut))
            .collect())
    }

    /// A consumer's check before an effect, called while it holds its own
    /// effect fence: is `workspace` open at exactly `generation`, the one
    /// its installed view is at? Never waits.
    pub fn admit(
        &self,
        registration: &Registration,
        workspace: WorkspaceId,
        generation: u64,
    ) -> Result<(), Refused> {
        let mut state = self.try_lock()?;
        Self::consumer(&mut state, self.auth, registration)?;
        Self::open_at(&state, workspace, generation)
    }

    /// The final handoff of something disclosed under `workspace`'s view at
    /// `generation`: compare, then `transfer` to the already reserved output
    /// slot, inside the gate. `transfer` must not block, wait, or take a
    /// lock. Never waits.
    pub fn publish<T>(
        &self,
        workspace: WorkspaceId,
        generation: u64,
        transfer: impl FnOnce() -> T,
    ) -> Result<T, Refused> {
        let state = self.try_lock()?;
        Self::open_at(&state, workspace, generation)?;
        Ok(transfer())
    }

    /// Auth is about to change `workspace`'s governance, or its view stopped
    /// being usable: close it under a new generation and queue the
    /// invalidation for every consumer. Returns that generation. Consumers
    /// are woken after the gate is released.
    pub fn close(&self, workspace: WorkspaceId) -> Result<u64, Refused> {
        let (generation, wakes) = {
            let mut state = self.lock()?;
            let cut = state.workspaces.entry(workspace).or_insert(Cut {
                generation: 0,
                revision: None,
            });
            cut.generation += 1;
            cut.revision = None;
            let generation = cut.generation;
            let mut wakes = Vec::new();
            for consumer in state.consumers.values_mut() {
                if consumer.queue.len() >= QUEUE_BOUND {
                    consumer.queue.clear();
                    consumer.gap = true;
                } else if !consumer.gap {
                    consumer.queue.push_back((workspace, generation));
                }
                wakes.extend(consumer.wake.clone());
            }
            (generation, wakes)
        };
        for wake in wakes {
            wake();
        }
        Ok(generation)
    }

    /// The view at `revision` was committed and installed for `generation`:
    /// open the workspace, unless it was closed again since. Answers whether
    /// it opened.
    pub fn open(
        &self,
        workspace: WorkspaceId,
        generation: u64,
        revision: u64,
    ) -> Result<bool, Refused> {
        let mut state = self.lock()?;
        match state.workspaces.get_mut(&workspace) {
            Some(cut) if cut.generation == generation => {
                cut.revision = Some(revision);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// What is queued for this consumer, taken.
    pub fn pending(&self, registration: &Registration) -> Result<Pending, Refused> {
        let mut state = self.lock()?;
        let consumer = Self::consumer(&mut state, self.auth, registration)?;
        if std::mem::take(&mut consumer.gap) {
            consumer.queue.clear();
            return Ok(Pending::Gap);
        }
        Ok(Pending::Changes(consumer.queue.drain(..).collect()))
    }

    /// The consumer drained its effects and installed `installed` for
    /// `workspace` at `generation`, and has released its own fence. A
    /// generation the gate never gave out refuses: nothing can acknowledge
    /// what it has not seen.
    pub fn acknowledge(
        &self,
        registration: &Registration,
        workspace: WorkspaceId,
        generation: u64,
        installed: Installed,
    ) -> Result<(), Refused> {
        let mut state = self.lock()?;
        let current = state
            .workspaces
            .get(&workspace)
            .map(|cut| cut.generation)
            .ok_or(Refused::Closed)?;
        if generation > current {
            return Err(Refused::Stale { current });
        }
        let consumer = Self::consumer(&mut state, self.auth, registration)?;
        let held = consumer
            .acknowledged
            .entry(workspace)
            .or_insert((0, installed));
        if generation >= held.0 {
            *held = (generation, installed);
        }
        Ok(())
    }

    /// Whether every registered consumer has acknowledged `workspace` at
    /// `generation` or later. With no consumer registered there is nobody to
    /// wait for.
    pub fn enforced(&self, workspace: WorkspaceId, generation: u64) -> Result<bool, Refused> {
        Ok(self.outstanding(workspace, generation)?.is_empty())
    }

    /// The consumers that have not acknowledged `workspace` at `generation`:
    /// for diagnostics, never for a member row.
    pub fn outstanding(
        &self,
        workspace: WorkspaceId,
        generation: u64,
    ) -> Result<Vec<&'static str>, Refused> {
        Ok(self
            .lock()?
            .consumers
            .values()
            .filter(|consumer| {
                consumer
                    .acknowledged
                    .get(&workspace)
                    .is_none_or(|(acknowledged, _)| *acknowledged < generation)
            })
            .map(|consumer| consumer.name)
            .collect())
    }

    fn open_at(state: &State, workspace: WorkspaceId, generation: u64) -> Result<(), Refused> {
        match state.workspaces.get(&workspace) {
            Some(cut) if cut.generation != generation => Err(Refused::Stale {
                current: cut.generation,
            }),
            Some(Cut {
                revision: Some(_), ..
            }) => Ok(()),
            Some(_) | None => Err(Refused::Closed),
        }
    }

    fn consumer<'a>(
        state: &'a mut State,
        auth: Incarnation,
        registration: &Registration,
    ) -> Result<&'a mut Consumer, Refused> {
        if registration.auth != auth {
            return Err(Refused::Unregistered);
        }
        state
            .consumers
            .get_mut(&registration.slot)
            .filter(|consumer| consumer.incarnation == registration.incarnation)
            .ok_or(Refused::Unregistered)
    }

    fn lock(&self) -> Result<MutexGuard<'_, State>, Refused> {
        self.state.lock().map_err(|_| Refused::Poisoned)
    }

    fn try_lock(&self) -> Result<MutexGuard<'_, State>, Refused> {
        self.state.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => Refused::Busy,
            TryLockError::Poisoned(_) => Refused::Poisoned,
        })
    }
}

#[cfg(test)]
mod tests;
