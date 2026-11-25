// SPDX-License-Identifier: MPL-2.0

//! The owner of every workspace's governance view.
//!
//! One writer: every method that changes anything takes `&mut self`, so
//! governance changes are serialized by whoever holds the worker. The
//! repository is the only durable state; the views are rebuilt from it at
//! every start and are never written back.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use koru_auth_core::governance::set::SetError;
use koru_auth_core::governance::{GovernanceError, SignedGenesis};
use koru_auth_core::repository::{
    Batch, CommandRecord, FactRepository, NewCommand, RepositoryError, ScopeKey, ScopeState,
    StoredHistory,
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
}

impl<R: FactRepository> AuthWorker<R> {
    /// Start over `repository` as `incarnation`: read every stored
    /// governance, and verify and project each live one before opening it.
    /// One that fails is closed and the rest still open. Only a repository
    /// that cannot list its workspaces fails the start.
    pub fn start(repository: R, incarnation: Incarnation) -> Result<Self, RepositoryError> {
        let entries = repository.scopes()?;
        let mut worker = Self {
            repository,
            incarnation,
            slots: BTreeMap::new(),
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
        if candidate.is_none() && command.is_none() {
            return Ok(Committed {
                view: held,
                advanced: false,
            });
        }
        let accepted = match self.repository.accept(key, batch, command) {
            Ok(accepted) => accepted,
            Err(error) => return Err(self.failed(key, error)),
        };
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
        self.slots.get(key)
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
