// SPDX-License-Identifier: MPL-2.0

//! A deferred close belongs to the exact live window that requested it.
//! Worker completion must neither resurrect a canceled request nor close a
//! replacement window that happens to reuse the same platform id.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Weak};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Work {
    Ready,
    Preserving,
    AskUnsent,
    AskLoss,
}

/// The actual host close gate, evaluated after buffering the current frontier.
pub(super) fn work(unconfirmed: &koru_workspace::Unconfirmed, preserving: bool) -> Work {
    if preserving {
        Work::Preserving
    } else if unconfirmed.is_empty() {
        Work::Ready
    } else if unconfirmed.would_lose_work() {
        Work::AskLoss
    } else {
        Work::AskUnsent
    }
}

pub(super) struct Intent<W> {
    window: Weak<W>,
    pub for_update: bool,
}

impl<W> Intent<W> {
    pub fn matches(&self, window: &Arc<W>) -> bool {
        self.window
            .upgrade()
            .is_some_and(|original| Arc::ptr_eq(&original, window))
    }
}

pub(super) struct PendingCloses<K, W> {
    intents: HashMap<K, Intent<W>>,
}

impl<K, W> Default for PendingCloses<K, W> {
    fn default() -> Self {
        Self {
            intents: HashMap::new(),
        }
    }
}

impl<K: Eq + Hash, W> PendingCloses<K, W> {
    pub fn request(&mut self, id: K, window: &Arc<W>, for_update: bool) {
        self.intents.insert(
            id,
            Intent {
                window: Arc::downgrade(window),
                for_update,
            },
        );
    }
    pub fn cancel(&mut self, id: &K) {
        self.intents.remove(id);
    }
    pub fn is_empty(&self) -> bool {
        self.intents.is_empty()
    }
    pub fn take_all(&mut self) -> std::collections::hash_map::IntoIter<K, Intent<W>> {
        std::mem::take(&mut self.intents).into_iter()
    }
    pub fn take_ready(
        &mut self,
        preserving: bool,
    ) -> Option<std::collections::hash_map::IntoIter<K, Intent<W>>> {
        (!preserving).then(|| self.take_all())
    }
}

#[cfg(test)]
mod tests;
