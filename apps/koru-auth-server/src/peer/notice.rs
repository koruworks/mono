// SPDX-License-Identifier: MPL-2.0

//! **A member removed while apart is told when it comes back.**
//!
//! While both are connected, a removal reaches the removed member on the
//! session as a terminal ([`super::session`]). A member whose device was
//! apart at that moment dials the remover later with a Begin the remover's
//! view no longer names. The remover answers it with the same signed
//! removal, and the removed side judges it as it judges a removal on a
//! session.
//!
//! | # | Direction | Frame |
//! | --- | --- | --- |
//! | 1 | opener to answerer | Begin, unchanged |
//! | 2 | answerer to opener | Challenge, unchanged |
//! | 3 | opener to answerer | Proof, unchanged |
//! | 4 | answerer to opener | `Unavailable(authority changed, no transfer)` instead of Ready |
//! | 5 | answerer to opener | the removal as a terminal transfer (header, chunks), at once |
//! | 6 | opener to answerer | `Accepted`, or `Unavailable(reason, transfer)` |
//!
//! **Who is answered so.** A Begin whose member the view does not name is
//! looked up among the removals this side's own member made, at its current
//! generation: a removal of exactly the Profile and generation the Begin
//! names, whose pin at that generation is exactly the reference the Begin
//! carries. Under Q49 only a fact's author sends it, so a member someone else
//! removed is refused, and so is a member this device's member chose not to
//! tell ([`koru_auth_worker::Auth::untold_removal`]). Anyone else is refused
//! before any signature.
//!
//! **What it costs the remover.** One answer per removed member per
//! [`NOTICE_EVERY`], none at all once one was accepted (for the life of the
//! process), and one answer at a time on the whole device. An answer is one
//! signature and a few frames, and waits at most [`ANSWER_WAIT`] for the
//! removed side's answer.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::Duration;

use koru_auth_core::binding::BindingReference;
use koru_auth_core::governance::{Action, FactId, Generation};
use koru_auth_core::repository::FactRepository;
use koru_auth_core::{ProfileId, WorkspaceId};
use koru_auth_worker::{Auth, View};
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio::time::Instant;

use super::exchange;
use super::handshake::{Member, actor_of};
use super::protocol::TerminalMode;

/// The least time between two answers to one removed member.
pub const NOTICE_EVERY: Duration = Duration::from_secs(600);

/// How long the remover waits for the removed side's answer.
pub const ANSWER_WAIT: Duration = Duration::from_secs(10);

/// One removed member: the workspace, the Profile, and the generation that
/// was removed.
pub(super) type Key = (WorkspaceId, ProfileId, Generation);

type Stored = (WorkspaceId, ProfileId, [u8; 33]);

/// Which removed members were answered, when, and which took it. In memory
/// only: a restart may answer each once more.
pub struct Notices {
    answered: Mutex<BTreeMap<Stored, Instant>>,
    accepted: Mutex<BTreeSet<Stored>>,
    one: Semaphore,
}

impl Default for Notices {
    fn default() -> Self {
        Self {
            answered: Mutex::new(BTreeMap::new()),
            accepted: Mutex::new(BTreeSet::new()),
            one: Semaphore::new(1),
        }
    }
}

fn stored((workspace, profile, generation): Key) -> Stored {
    let mut out = [0; 33];
    if let Generation::Granted(id) = generation {
        out[0] = 1;
        out[1..].copy_from_slice(&id.0);
    }
    (workspace, profile, out)
}

impl Notices {
    /// A place to answer `key` now, if its turn has come: none while another
    /// answer runs, within [`NOTICE_EVERY`] of the last, or once one was
    /// accepted. Taking it counts as answering.
    pub(super) fn place(&self, key: Key) -> Option<SemaphorePermit<'_>> {
        let key = stored(key);
        if self.accepted.lock().ok()?.contains(&key) {
            return None;
        }
        let permit = self.one.try_acquire().ok()?;
        let mut answered = self.answered.lock().ok()?;
        let now = Instant::now();
        if answered
            .get(&key)
            .is_some_and(|last| now.duration_since(*last) < NOTICE_EVERY)
        {
            return None;
        }
        answered.insert(key, now);
        Some(permit)
    }

    /// The removed member took its removal: it is never answered again.
    pub(super) fn accepted(&self, key: Key) {
        if let Ok(mut accepted) = self.accepted.lock() {
            accepted.insert(stored(key));
        }
    }

    /// How many answers were accepted, for tests and diagnostics.
    pub fn told(&self) -> usize {
        self.accepted.lock().map(|told| told.len()).unwrap_or(0)
    }
}

/// The removal this side's member made of the member a Begin names, if this
/// device tells it: see the module documentation.
pub(super) fn removal<R: FactRepository>(
    auth: &Auth<R>,
    view: &View,
    own: &Member,
    generation: Generation,
    reference: &BindingReference,
) -> Option<FactId> {
    let actor = actor_of(reference).ok()?;
    let profile = actor.profile;
    // The pin the removed member had at that generation.
    let pinned = match generation {
        Generation::Initial => view.genesis.body.basis.actor == actor,
        Generation::Granted(grant) => matches!(
            view.facts.get(&grant).map(|fact| &fact.body.action),
            Some(Action::Grant { target, pin: Some(pin), .. })
                if *target == profile && *pin == actor.binding
        ),
    };
    if !pinned {
        return None;
    }
    let loss = exchange::loss(
        view,
        TerminalMode::RecipientRemoved,
        &own.actor,
        profile,
        generation,
    )?;
    if view.facts.get(&loss)?.body.issuer_generation != own.generation {
        return None;
    }
    match auth.untold_removal(view.key.workspace, profile) {
        Ok(Some(untold)) if untold == generation => None,
        Ok(_) => Some(loss),
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests;
