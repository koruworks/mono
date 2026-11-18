// SPDX-License-Identifier: MPL-2.0

use super::Pair;
use koru_store_core::WorkspaceId;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub(super) const BACKGROUND_LIMIT: u64 = 25 * 1024 * 1024;
const GIB: u64 = 1024 * 1024 * 1024;
const MAX_STAGES: usize = 8;
const MAX_WORKSPACE_STAGES: usize = 2;

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Held {
    Busy,
    Large(u64),
    WorkspaceBudget,
    FreeSpace,
    Storage,
}

struct Stage {
    workspace: WorkspaceId,
    pair: Pair,
    size: u64,
    written: u64,
}

#[derive(Default)]
struct State {
    next: u64,
    stages: HashMap<u64, Stage>,
}

#[derive(Clone)]
pub(super) struct Budget {
    state: Arc<Mutex<State>>,
    per_workspace: u64,
    free_floor: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            state: Default::default(),
            per_workspace: 5 * GIB,
            free_floor: 5 * GIB,
        }
    }
}

/// Remains held through the final Store commit.
pub(super) struct Reservation {
    state: Arc<Mutex<State>>,
    id: u64,
}

impl Budget {
    /// The durable total counts distinct received hashes. Free space already
    /// reflects physical stage bytes, so account for unmaterialized promises.
    pub(super) fn reserve(
        &self,
        workspace: WorkspaceId,
        pair: Pair,
        size: u64,
        background: bool,
        sample: impl FnOnce() -> koru_store_core::Result<(u64, u64)>,
    ) -> Result<Reservation, Held> {
        if background && size > BACKGROUND_LIMIT {
            return Err(Held::Large(size));
        }
        let mut state = self.state.lock().map_err(|_| Held::Busy)?;
        let local = state
            .stages
            .values()
            .filter(|stage| stage.workspace == workspace);
        if state.stages.len() >= MAX_STAGES
            || local.clone().count() >= MAX_WORKSPACE_STAGES
            || local.clone().any(|stage| stage.pair == pair)
        {
            return Err(Held::Busy);
        }
        let (complete, free) = sample().map_err(|_| Held::Storage)?;
        let staged = local
            .map(|stage| stage.size)
            .fold(0u64, u64::saturating_add);
        if complete.saturating_add(staged).saturating_add(size) > self.per_workspace {
            return Err(Held::WorkspaceBudget);
        }
        let promised = state
            .stages
            .values()
            .map(|stage| stage.size - stage.written)
            .fold(0u64, u64::saturating_add);
        if free
            < self
                .free_floor
                .saturating_add(promised)
                .saturating_add(size)
        {
            return Err(Held::FreeSpace);
        }
        let id = state.next.checked_add(1).ok_or(Held::Busy)?;
        state.next = id;
        state.stages.insert(
            id,
            Stage {
                workspace,
                pair,
                size,
                written: 0,
            },
        );
        Ok(Reservation {
            state: self.state.clone(),
            id,
        })
    }
}

impl Reservation {
    /// Sampling and receipt retirement share the same guard. The commit
    /// closure takes Store only after this lock and performs no byte I/O.
    pub(super) fn publish(
        &self,
        commit: impl FnOnce() -> koru_store_core::Result<bool>,
    ) -> koru_store_core::Result<bool> {
        use koru_store_core::{Code, Error};
        let mut state = self.state.lock().map_err(|_| Error::bare(Code::Internal))?;
        if !state.stages.contains_key(&self.id) {
            return Err(Error::bare(Code::Forbidden));
        }
        let inserted = commit()?;
        state.stages.remove(&self.id);
        Ok(inserted)
    }

    /// Call only after the bytes physically reached this reservation's stage.
    pub(super) fn written(&self, offset: u64) {
        if let Ok(mut state) = self.state.lock()
            && let Some(stage) = state.stages.get_mut(&self.id)
        {
            stage.written = stage.written.max(offset.min(stage.size));
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() {
            state.stages.remove(&self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use koru_store_core::{BlobHash, DocumentId};

    fn a_pair() -> Pair {
        Pair {
            document: DocumentId::new(),
            hash: BlobHash::from_digest("b3", blake3::hash(b"same bytes").to_hex().as_str())
                .unwrap(),
        }
    }

    #[test]
    fn admission_cannot_sample_between_receipt_commit_and_stage_retirement() {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::mpsc::channel;

        let budget = Budget {
            per_workspace: 100,
            free_floor: 0,
            ..Budget::default()
        };
        let workspace = WorkspaceId::new();
        let first = budget
            .reserve(workspace, a_pair(), 60, false, || Ok((0, 200)))
            .unwrap();
        let durable = AtomicU64::new(0);
        let (committed, seen) = channel();
        let (resume, stop) = channel();
        std::thread::scope(|threads| {
            let confirmed = &durable;
            threads.spawn(move || {
                first
                    .publish(move || {
                        confirmed.store(60, Ordering::Release);
                        committed.send(()).unwrap();
                        stop.recv().unwrap();
                        Ok(true)
                    })
                    .unwrap()
            });
            seen.recv().unwrap();
            assert!(
                budget.state.try_lock().is_err(),
                "admission must wait through receipt retirement"
            );
            resume.send(()).unwrap();
        });
        let result = budget.reserve(workspace, a_pair(), 41, false, || {
            Ok((durable.load(Ordering::Acquire), 200))
        });
        assert_eq!(result.err(), Some(Held::WorkspaceBudget));
    }

    #[test]
    fn stage_promises_count_even_for_overlapping_hashes_and_across_workspaces() {
        let budget = Budget {
            per_workspace: 100,
            free_floor: 20,
            ..Budget::default()
        };
        let first_pair = a_pair();
        let mut second_pair = first_pair.clone();
        second_pair.document = DocumentId::new();
        let a = WorkspaceId::new();
        let b = WorkspaceId::new();
        let first = budget
            .reserve(a, first_pair.clone(), 40, false, || Ok((10, 120)))
            .unwrap();
        assert_eq!(
            budget
                .reserve(a, first_pair, 1, false, || Ok((10, 120)))
                .err(),
            Some(Held::Busy)
        );
        assert_eq!(
            budget
                .reserve(a, second_pair.clone(), 51, false, || Ok((10, 120)))
                .err(),
            Some(Held::WorkspaceBudget)
        );
        assert_eq!(
            budget
                .reserve(b, second_pair.clone(), 41, false, || Ok((0, 100)))
                .err(),
            Some(Held::FreeSpace)
        );
        first.written(40);
        assert!(
            budget
                .reserve(b, second_pair.clone(), 40, false, || Ok((0, 60)))
                .is_ok()
        );
        drop(first);
        assert!(
            budget
                .reserve(a, second_pair, 51, false, || Ok((10, 120)))
                .is_ok()
        );
    }
}
