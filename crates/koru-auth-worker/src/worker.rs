// SPDX-License-Identifier: MPL-2.0

//! The owner of every workspace's governance view.
//!
//! One writer: every method that changes anything takes `&mut self`, so
//! governance changes are serialized by whoever holds the worker. The
//! repository is the only durable state; the views are rebuilt from it at
//! every start and are never written back.
//!
//! **A decided admission is held apart from the view** ([`AuthWorker::admit`]).
//! It is verified with the view and stored as an operation, and nothing that
//! answers (standing, members, snapshots, what a holder lacks) sees it. It
//! settles in one of two ways ([`AuthWorker::settled_by`]): a later write
//! offers its Grant, so the Store committed it, and the write that stores
//! the Grant deletes it; or it was left by an earlier run and the Store's
//! committed copy lacks the Grant, so its Store transaction died with that
//! run. One decided by this run is never failed by a reconcile: its Store
//! transaction may still be about to commit.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use koru_auth_core::governance::foreign::ForeignRefusal;
use koru_auth_core::governance::set::SetError;
use koru_auth_core::governance::{FactId, Generation, GovernanceError, SignedFact, SignedGenesis};
use koru_auth_core::repository::{
    Batch, CommandRecord, FactRepository, NewCommand, Operation, RepositoryError, ScopeKey,
    ScopeState, StoredHistory,
};
use koru_auth_core::{ProfileId, WorkspaceId};

use crate::view::{Closed, Incarnation, Slot, Standing, View};

/// Why the worker did not make a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Nothing is stored under this key.
    Unknown,
    /// The governance is retired: it takes nothing more.
    Retired,
    /// The governance has no view to decide against.
    Closed(Closed),
    /// The candidate is not a valid history. Nothing was written.
    Invalid(SetError),
    /// A known id arrived with different bytes. Nothing was written.
    Conflict,
    /// What another member's device sent is not accepted by the live rule
    /// (Q49, `koru_auth_core::governance::foreign`). Nothing was written.
    Foreign(ForeignRefusal),
    /// The repository refused, or could not answer.
    Repository(RepositoryError),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown => f.write_str("no governance is stored for this workspace"),
            Self::Retired => f.write_str("the governance is retired"),
            Self::Closed(_) => f.write_str("the governance is closed"),
            Self::Invalid(error) => fmt::Display::fmt(error, f),
            Self::Conflict => f.write_str("a held id arrived with different bytes"),
            Self::Foreign(_) => f.write_str("the live rule does not accept what was sent"),
            Self::Repository(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for Refusal {}

/// A change the worker made, or confirmed was already made.
#[derive(Clone, Debug)]
pub struct Committed {
    /// The view after the change. The view from before, unchanged, when
    /// nothing was added.
    pub view: Arc<View>,
    /// Whether a reference or a fact was added.
    pub advanced: bool,
}

pub struct AuthWorker<R> {
    repository: R,
    incarnation: Incarnation,
    slots: BTreeMap<ScopeKey, Slot>,
    /// The admissions decided under each open governance and not yet
    /// settled, by Grant, with the run that decided each. A copy of the
    /// repository's operations, read at start and on every reload.
    decided: BTreeMap<ScopeKey, BTreeMap<FactId, Incarnation>>,
}

impl<R: FactRepository> AuthWorker<R> {
    /// Start over `repository` as `incarnation`: read every stored
    /// governance, and verify and project each live one before opening it.
    /// One that fails is closed and the rest still open. Only a repository
    /// that cannot list its workspaces fails the start.
    ///
    /// The decided admissions of each open governance are read with it.
    /// Every one is an earlier run's now: the first reconcile of the Store's
    /// committed copy that lacks its Grant fails it.
    pub fn start(repository: R, incarnation: Incarnation) -> Result<Self, RepositoryError> {
        let entries = repository.scopes()?;
        let mut worker = Self {
            repository,
            incarnation,
            slots: BTreeMap::new(),
            decided: BTreeMap::new(),
        };
        for entry in entries {
            let slot = if entry.state.is_live() {
                // Listed and then not readable: its row is not what it was.
                worker
                    .read(&entry.key)
                    .unwrap_or(Slot::Closed(Closed::Corrupt))
            } else {
                Slot::Retired
            };
            worker.slots.insert(entry.key, slot);
            worker.read_decided(&entry.key);
        }
        Ok(worker)
    }

    pub fn incarnation(&self) -> Incarnation {
        self.incarnation
    }

    /// What is held for `key`, if anything is stored under it.
    pub fn slot(&self, key: &ScopeKey) -> Option<&Slot> {
        self.slots.get(key)
    }

    /// Everything held, by key.
    pub fn slots(&self) -> impl Iterator<Item = (&ScopeKey, &Slot)> {
        self.slots.iter()
    }

    /// The workspace's live governance: at most one.
    pub fn live(&self, workspace: WorkspaceId) -> Option<(&ScopeKey, &Slot)> {
        self.slots
            .iter()
            .find(|(key, slot)| key.workspace == workspace && !matches!(slot, Slot::Retired))
    }

    /// `profile`'s standing in the governance stored under `key`.
    pub fn standing(&self, key: &ScopeKey, profile: ProfileId) -> Standing {
        match self.slots.get(key) {
            Some(Slot::Open(view)) => view.standing(profile),
            Some(Slot::Closed(Closed::Uncertain)) => Standing::Unavailable,
            Some(Slot::Closed(Closed::Corrupt | Closed::Unverified(_))) => {
                Standing::RecoveryRequired
            }
            Some(Slot::Retired) | None => Standing::Unknown,
        }
    }

    /// Store and open a governance that is not stored yet: its genesis with
    /// the first references and facts, verified as a whole first. For one
    /// already open under the same genesis this is [`Self::accept`] of
    /// `initial`.
    pub fn install(
        &mut self,
        genesis: &SignedGenesis,
        initial: &Batch,
        state: ScopeState,
    ) -> Result<Committed, Refusal> {
        let key = ScopeKey::of(genesis).map_err(invalid)?;
        match self.slots.get(&key) {
            Some(Slot::Open(_)) => return self.accept(&key, initial, None),
            Some(Slot::Closed(closed)) => return Err(Refusal::Closed(*closed)),
            Some(Slot::Retired) => return Err(Refusal::Retired),
            None => {}
        }
        let mut history = StoredHistory {
            key,
            state,
            revision: 0,
            genesis: genesis.clone(),
            references: BTreeMap::new(),
            facts: BTreeMap::new(),
        };
        merge(&mut history, initial)?;
        let view = View::verified(self.incarnation, history).map_err(Refusal::Invalid)?;
        match self.repository.install(genesis, initial, state) {
            Ok(_) => {}
            Err(error) => return Err(self.failed(&key, error)),
        }
        let view = Arc::new(view);
        self.slots.insert(key, Slot::Open(view.clone()));
        Ok(Committed {
            view,
            advanced: true,
        })
    }

    /// Add `batch` to the governance under `key`, and record `command` with
    /// it. The held history plus the batch is verified and projected as one
    /// candidate; only then is the batch written, and only once it is written
    /// does the new view replace the old.
    ///
    /// A batch that adds nothing leaves the view as it is. Who may add what
    /// now is the caller's rule, decided against [`Committed::view`]'s
    /// predecessor before calling this.
    pub fn accept(
        &mut self,
        key: &ScopeKey,
        batch: &Batch,
        command: Option<&NewCommand>,
    ) -> Result<Committed, Refusal> {
        self.write(key, batch, command, &[])
    }

    /// [`Self::accept`] of `batch` with no command, deleting the decided
    /// admissions `settled` in the same write: a finalized Grant is stored
    /// and its operation deleted in one transaction. With nothing to add,
    /// only the operations are deleted and the view stays as it is.
    pub fn settle(
        &mut self,
        key: &ScopeKey,
        batch: &Batch,
        settled: &[FactId],
    ) -> Result<Committed, Refusal> {
        self.write(key, batch, None, settled)
    }

    /// Decide an admission into the governance under `key`: `batch` holds its
    /// Grant `grant` and whatever else the decided set holds beyond the view.
    /// What is held plus `batch` is verified and projected as one candidate,
    /// exactly as [`Self::accept`] does; only then is the decision stored, as
    /// an operation. The view and every answer built from it stay as they
    /// were: the Grant is shown only once a later write offers it
    /// ([`Self::settled_by`]).
    ///
    /// A Grant the view already holds needs no decision; one `batch` does not
    /// hold is not an admission. The same decision again is a repeat.
    pub fn admit(&mut self, key: &ScopeKey, batch: &Batch, grant: FactId) -> Result<(), Refusal> {
        let held = self.open(key)?;
        if held.facts.contains_key(&grant) {
            return Ok(());
        }
        let mut history = StoredHistory {
            key: *key,
            state: held.state,
            revision: held.revision,
            genesis: held.genesis.clone(),
            references: held.references.clone(),
            facts: held.facts.clone(),
        };
        merge(&mut history, batch)?;
        if !history.facts.contains_key(&grant) {
            return Err(invalid(GovernanceError::Invalid));
        }
        View::verified(self.incarnation, history).map_err(Refusal::Invalid)?;
        let operation = Operation {
            grant,
            batch: Batch {
                references: batch
                    .references
                    .iter()
                    .filter(|reference| {
                        reference
                            .id()
                            .map_or(true, |id| !held.references.contains_key(&id))
                    })
                    .cloned()
                    .collect(),
                facts: batch
                    .facts
                    .iter()
                    .filter(|fact| fact.id().map_or(true, |id| !held.facts.contains_key(&id)))
                    .cloned()
                    .collect(),
            },
            incarnation: *self.incarnation.as_bytes(),
        };
        if let Err(error) = self.repository.decide(key, &operation) {
            return Err(self.failed(key, error));
        }
        self.decided
            .entry(*key)
            .or_default()
            .insert(grant, self.incarnation);
        Ok(())
    }

    /// The Grants of the admissions decided under `key` and not yet settled.
    pub fn decided(&self, key: &ScopeKey) -> BTreeSet<FactId> {
        self.decided
            .get(key)
            .map(|decided| decided.keys().copied().collect())
            .unwrap_or_default()
    }

    /// The decided admissions under `key` that a write offering `offered`
    /// settles: each whose Grant `offered` holds, which the Store committed
    /// (every Store writer loads its committed copy first); and, when the
    /// offer is the Store's committed copy itself (`committed`), each an
    /// earlier run left whose Grant `offered` lacks, whose Store transaction
    /// died with that run. One this run decided is never failed here.
    pub fn settled_by(
        &self,
        key: &ScopeKey,
        offered: &BTreeMap<FactId, SignedFact>,
        committed: bool,
    ) -> Vec<FactId> {
        self.decided
            .get(key)
            .map(|decided| {
                decided
                    .iter()
                    .filter(|(grant, run)| {
                        offered.contains_key(grant) || (committed && **run != self.incarnation)
                    })
                    .map(|(grant, _)| *grant)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// One write of `batch`, `command` and the settled operations; see
    /// [`Self::accept`] and [`Self::settle`].
    fn write(
        &mut self,
        key: &ScopeKey,
        batch: &Batch,
        command: Option<&NewCommand>,
        settled: &[FactId],
    ) -> Result<Committed, Refusal> {
        debug_assert!(command.is_none() || settled.is_empty());
        let held = self.open(key)?;
        let mut history = StoredHistory {
            key: *key,
            state: held.state,
            revision: held.revision,
            genesis: held.genesis.clone(),
            references: held.references.clone(),
            facts: held.facts.clone(),
        };
        let adds = merge(&mut history, batch)?;
        let candidate = if adds {
            Some(View::verified(self.incarnation, history).map_err(Refusal::Invalid)?)
        } else {
            None
        };
        if candidate.is_none() && command.is_none() && settled.is_empty() {
            return Ok(Committed {
                view: held,
                advanced: false,
            });
        }
        let written = if settled.is_empty() {
            self.repository.accept(key, batch, command)
        } else {
            self.repository.settle(key, batch, settled)
        };
        let accepted = match written {
            Ok(accepted) => accepted,
            Err(error) => return Err(self.failed(key, error)),
        };
        self.forget_decided(key, settled);
        let Some(mut view) = candidate else {
            return Ok(Committed {
                view: held,
                advanced: false,
            });
        };
        view.revision = accepted.revision;
        let view = Arc::new(view);
        self.slots.insert(*key, Slot::Open(view.clone()));
        Ok(Committed {
            view,
            advanced: true,
        })
    }

    /// Replace the governance under `key` with exactly `batch`: verified as
    /// a whole history, then stored in place of what was held, then shown.
    /// For a rejoin, which rebuilds this device's record from the sharer's
    /// and so may drop what only this device held.
    pub fn rebuild(&mut self, key: &ScopeKey, batch: &Batch) -> Result<Committed, Refusal> {
        let held = self.open(key)?;
        let mut history = StoredHistory {
            key: *key,
            state: held.state,
            revision: held.revision,
            genesis: held.genesis.clone(),
            references: BTreeMap::new(),
            facts: BTreeMap::new(),
        };
        merge(&mut history, batch)?;
        if history.references == held.references && history.facts == held.facts {
            // Nothing to replace. A decided Grant the record holds is held
            // already; one it lacks is not part of it: either way it settles.
            let settled: Vec<FactId> = self.decided(key).into_iter().collect();
            if !settled.is_empty() {
                if let Err(error) = self.repository.settle(key, &Batch::default(), &settled) {
                    return Err(self.failed(key, error));
                }
                self.decided.remove(key);
            }
            return Ok(Committed {
                view: held,
                advanced: false,
            });
        }
        let mut view = View::verified(self.incarnation, history).map_err(Refusal::Invalid)?;
        let accepted = match self.repository.replace(key, batch) {
            Ok(accepted) => accepted,
            Err(error) => return Err(self.failed(key, error)),
        };
        // The replace deleted every decided operation with the old record.
        self.decided.remove(key);
        view.revision = accepted.revision;
        let view = Arc::new(view);
        self.slots.insert(*key, Slot::Open(view.clone()));
        Ok(Committed {
            view,
            advanced: true,
        })
    }

    /// Forget every governance stored for `workspace`, live or retired:
    /// this device no longer holds any copy of it. Deleted from the
    /// repository first; whatever was deleted is no longer held, even when a
    /// later one fails.
    pub fn forget(&mut self, workspace: WorkspaceId) -> Result<(), Refusal> {
        let keys: Vec<ScopeKey> = self
            .slots
            .keys()
            .filter(|key| key.workspace == workspace)
            .copied()
            .collect();
        for key in keys {
            match self.repository.remove(&key) {
                Ok(()) => {
                    self.slots.remove(&key);
                    self.decided.remove(&key);
                }
                Err(error) => return Err(self.failed(&key, error)),
            }
        }
        Ok(())
    }

    /// Record that `command` was refused, so its retry is answered the same
    /// way. Changes no fact and no revision.
    pub fn refuse(&mut self, key: &ScopeKey, command: &NewCommand) -> Result<(), Refusal> {
        self.open(key)?;
        match self
            .repository
            .accept(key, &Batch::default(), Some(command))
        {
            Ok(_) => Ok(()),
            Err(error) => Err(self.failed(key, error)),
        }
    }

    /// Record (`Some`) or clear (`None`) that this device's member chose not
    /// to tell `profile` about its removal at that generation. Only for a
    /// governance that is open.
    pub fn set_untold(
        &mut self,
        key: &ScopeKey,
        profile: ProfileId,
        generation: Option<Generation>,
    ) -> Result<(), Refusal> {
        self.open(key)?;
        match self.repository.set_untold(key, profile, generation) {
            Ok(()) => Ok(()),
            Err(error) => Err(self.failed(key, error)),
        }
    }

    /// The generation of `profile`'s removal this device chose not to tell.
    pub fn untold(
        &self,
        key: &ScopeKey,
        profile: ProfileId,
    ) -> Result<Option<Generation>, Refusal> {
        self.open(key)?;
        match self.repository.untold(key, profile) {
            Ok(generation) => Ok(generation),
            Err(RepositoryError::UnknownScope) => Err(Refusal::Unknown),
            Err(error) => Err(Refusal::Repository(error)),
        }
    }

    /// The first result stored for `retry` under `key`, if any.
    pub fn command(
        &self,
        key: &ScopeKey,
        retry: [u8; 16],
    ) -> Result<Option<CommandRecord>, Refusal> {
        match self.repository.command(key, retry) {
            Ok(record) => Ok(record),
            Err(RepositoryError::UnknownScope) => Err(Refusal::Unknown),
            Err(error) => Err(Refusal::Repository(error)),
        }
    }

    /// Move the governance under `key` to `state`: finalize a pending one, or
    /// retire one. A retired governance keeps its rows and loses its view.
    pub fn set_state(&mut self, key: &ScopeKey, state: ScopeState) -> Result<(), Refusal> {
        let held = self.open(key)?;
        let accepted = match self.repository.set_state(key, state) {
            Ok(accepted) => accepted,
            Err(error) => return Err(self.failed(key, error)),
        };
        let slot = if state == ScopeState::Retired {
            // Retiring deleted its decided operations.
            self.decided.remove(key);
            Slot::Retired
        } else if accepted.advanced {
            // The facts did not change, so neither does what they verify
            // and project to: read back rather than clone the projection.
            self.read(key).unwrap_or(Slot::Closed(Closed::Corrupt))
        } else {
            Slot::Open(held)
        };
        self.slots.insert(*key, slot);
        Ok(())
    }

    /// Read the governance under `key` back from the repository and verify
    /// it again: what settles a workspace closed as [`Closed::Uncertain`].
    /// If nothing is stored under `key` after all (an install that did not
    /// land), nothing is held for it afterwards.
    pub fn reload(&mut self, key: &ScopeKey) -> Option<&Slot> {
        if !self.slots.contains_key(key) {
            return None;
        }
        match self.read(key) {
            Some(slot) => self.slots.insert(*key, slot),
            None => self.slots.remove(key),
        };
        self.read_decided(key);
        self.slots.get(key)
    }

    /// Read the decided admissions under `key` back from the repository, for
    /// a governance that is open; nothing is kept for one that is not. Rows
    /// that do not read close the governance, as damaged rows of its own do.
    fn read_decided(&mut self, key: &ScopeKey) {
        self.decided.remove(key);
        if !matches!(self.slots.get(key), Some(Slot::Open(_))) {
            return;
        }
        match self.repository.operations(key) {
            Ok(operations) if operations.is_empty() => {}
            Ok(operations) => {
                let decided = operations
                    .into_iter()
                    .map(|operation| {
                        (
                            operation.grant,
                            Incarnation::from_bytes(operation.incarnation),
                        )
                    })
                    .collect();
                self.decided.insert(*key, decided);
            }
            Err(RepositoryError::Corrupt) => {
                self.slots.insert(*key, Slot::Closed(Closed::Corrupt));
            }
            Err(_) => {
                self.slots.insert(*key, Slot::Closed(Closed::Uncertain));
            }
        }
    }

    /// Forget the decided admissions `settled` under `key`: their operations
    /// were deleted.
    fn forget_decided(&mut self, key: &ScopeKey, settled: &[FactId]) {
        if let Some(decided) = self.decided.get_mut(key) {
            for grant in settled {
                decided.remove(grant);
            }
            if decided.is_empty() {
                self.decided.remove(key);
            }
        }
    }

    /// The open view under `key`, or why there is none.
    fn open(&self, key: &ScopeKey) -> Result<Arc<View>, Refusal> {
        match self.slots.get(key) {
            Some(Slot::Open(view)) => Ok(view.clone()),
            Some(Slot::Closed(closed)) => Err(Refusal::Closed(*closed)),
            Some(Slot::Retired) => Err(Refusal::Retired),
            None => Err(Refusal::Unknown),
        }
    }

    /// One governance from the repository, verified and projected, as the
    /// slot it earns; `None` if nothing is stored under `key`.
    fn read(&self, key: &ScopeKey) -> Option<Slot> {
        Some(match self.repository.history(key) {
            Ok(Some(history)) if !history.state.is_live() => Slot::Retired,
            Ok(Some(history)) => match View::verified(self.incarnation, history) {
                Ok(view) => Slot::Open(Arc::new(view)),
                Err(error) => Slot::Closed(Closed::Unverified(error)),
            },
            Ok(None) => return None,
            Err(RepositoryError::Corrupt) => Slot::Closed(Closed::Corrupt),
            Err(_) => Slot::Closed(Closed::Uncertain),
        })
    }

    /// A repository error as the refusal the caller sees. A storage failure
    /// leaves what is on the disk unknown, so the workspace closes until it
    /// is read back; damage closes it as damage. Every other error is a
    /// refusal that wrote nothing, and what is held stands.
    fn failed(&mut self, key: &ScopeKey, error: RepositoryError) -> Refusal {
        let closed = match error {
            RepositoryError::Storage { .. } => Some(Closed::Uncertain),
            RepositoryError::Corrupt => Some(Closed::Corrupt),
            _ => None,
        };
        if let Some(closed) = closed {
            self.slots.insert(*key, Slot::Closed(closed));
        }
        match error {
            RepositoryError::Conflict => Refusal::Conflict,
            RepositoryError::Retired => Refusal::Retired,
            RepositoryError::UnknownScope => Refusal::Unknown,
            other => Refusal::Repository(other),
        }
    }
}

fn invalid(error: GovernanceError) -> Refusal {
    Refusal::Invalid(SetError::Governance(error))
}

/// Add `batch` to `history` by id, and answer whether anything was new. An
/// id already held must carry the same value.
fn merge(history: &mut StoredHistory, batch: &Batch) -> Result<bool, Refusal> {
    let mut adds = false;
    for reference in &batch.references {
        let id = reference
            .id()
            .map_err(|_| invalid(GovernanceError::Invalid))?;
        match history.references.get(&id) {
            Some(held) if held == reference => {}
            Some(_) => return Err(Refusal::Conflict),
            None => {
                history.references.insert(id, reference.clone());
                adds = true;
            }
        }
    }
    for fact in &batch.facts {
        let id = fact.id().map_err(invalid)?;
        match history.facts.get(&id) {
            Some(held) if held == fact => {}
            Some(_) => return Err(Refusal::Conflict),
            None => {
                history.facts.insert(id, fact.clone());
                adds = true;
            }
        }
    }
    Ok(adds)
}

#[cfg(test)]
mod tests;
