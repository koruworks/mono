// SPDX-License-Identifier: MPL-2.0

//! Which of a workspace's files this device holds, asked without reading every
//! file document each time.
//!
//! Learning a file's content hash costs one Store call, and the question is
//! asked whenever the listing moves. A workspace with ten thousand files
//! answered twenty thousand of those calls in three seconds after an import
//! of thirty documents changed the listing twice, and the window waited nine
//! seconds on the Store behind them.
//!
//! So a hash, once read, is remembered for as long as the file is listed, and
//! one sweep runs at a time. A change that arrives during a sweep is owed one
//! more, not one each.

use std::collections::{HashMap, HashSet};

use koru_core::{DocumentId, WorkspaceId};

/// The content hashes already read, for one workspace.
#[derive(Default)]
pub(super) struct Known {
    workspace: Option<WorkspaceId>,
    hashes: HashMap<DocumentId, String>,
}

/// What one sweep did, for the log.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Sweep {
    pub remote: Vec<DocumentId>,
    /// File documents read from the Store, one call each.
    pub read: usize,
    /// Files whose hash was already known.
    pub remembered: usize,
}

impl Known {
    /// Which of `files` are not among `local`, reading only the hashes not
    /// yet known.
    ///
    /// A file whose document cannot be read is reported as held, as before:
    /// being wrong that way costs one honest error on a click, and the other
    /// way paints a placeholder over a file that is there. It is not
    /// remembered, so the next sweep asks again.
    pub(super) fn sweep(
        &mut self,
        workspace: WorkspaceId,
        files: &[DocumentId],
        local: &HashSet<String>,
        mut hash_of: impl FnMut(DocumentId) -> Option<String>,
    ) -> Sweep {
        if self.workspace != Some(workspace) {
            self.workspace = Some(workspace);
            self.hashes.clear();
        }
        let listed: HashSet<DocumentId> = files.iter().copied().collect();
        self.hashes.retain(|id, _| listed.contains(id));
        let mut sweep = Sweep::default();
        for file in files {
            let hash = match self.hashes.get(file) {
                Some(hash) => {
                    sweep.remembered += 1;
                    hash
                }
                None => {
                    sweep.read += 1;
                    let Some(hash) = hash_of(*file) else {
                        continue;
                    };
                    self.hashes.entry(*file).or_insert(hash)
                }
            };
            if !local.contains(hash) {
                sweep.remote.push(*file);
            }
        }
        sweep
    }
}

/// One sweep at a time, and at most one more owed.
#[derive(Default)]
pub(super) struct Turn {
    running: bool,
    owed: bool,
}

impl Turn {
    /// True when a sweep may start now. Otherwise one is owed when the
    /// running sweep ends.
    pub(super) fn begin(&mut self) -> bool {
        if self.running {
            self.owed = true;
            return false;
        }
        self.running = true;
        true
    }

    /// The running sweep ended. True when another is owed.
    pub(super) fn end(&mut self) -> bool {
        self.running = false;
        std::mem::take(&mut self.owed)
    }
}

#[cfg(test)]
mod tests;
