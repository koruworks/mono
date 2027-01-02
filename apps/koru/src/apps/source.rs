// SPDX-License-Identifier: MPL-2.0

//! Where the script engine reads one of the person's apps from.
//!
//! **The record is read first, every time.** It names the version in use,
//! and everything else in the same read comes from that version's folder,
//! which nothing changes once it is written. So a read never sees half of
//! one save and half of the next, and a save in another window shows up
//! here as a different folder: the pane notices, and runs the new one.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use koru_apps::{AppId, AppStore, StoreError};
use koru_frond_runtime::{Code, FrondError, FrondSource};

/// How deep a version's folder is walked. The store writes four levels at
/// the most; this is what stops a folder somebody else filled.
const MAX_DEPTH: usize = 6;

pub(super) struct AppSource {
    store: AppStore,
    id: AppId,
    /// Told when the app is looked for and is not there, and told again
    /// when it is.
    gone: Arc<AtomicBool>,
    /// The version folder the last look at the record named.
    at: Mutex<Option<PathBuf>>,
}

fn unreadable(error: impl ToString) -> FrondError {
    FrondError::new(Code::SourceUnreadable, error.to_string())
}

/// The source of `id` in `store`, or one that can read nothing where the
/// window does not know whose apps it shows.
pub(super) fn open(
    store: Option<AppStore>,
    id: AppId,
    gone: Arc<AtomicBool>,
) -> Box<dyn FrondSource> {
    match store {
        Some(store) => Box::new(AppSource::new(store, id, gone)),
        None => Box::new(NoShelf),
    }
}

/// Where an app is read from while nobody has said whose apps these are.
struct NoShelf;

impl FrondSource for NoShelf {
    fn root(&self) -> Result<PathBuf, FrondError> {
        Err(unreadable("the apps of this profile are not open yet"))
    }

    fn list(&self) -> Result<Vec<String>, FrondError> {
        self.root().map(|_| Vec::new())
    }

    fn resolve(&self, _file: &str) -> Result<PathBuf, FrondError> {
        self.root()
    }

    fn read(&self, _resolved: &Path, _limit: usize) -> Result<Vec<u8>, FrondError> {
        self.root().map(|_| Vec::new())
    }
}

impl AppSource {
    fn new(store: AppStore, id: AppId, gone: Arc<AtomicBool>) -> Self {
        Self {
            store,
            id,
            gone,
            at: Mutex::new(None),
        }
    }

    /// The folder `root` last named, or what it names now.
    fn folder(&self) -> Result<PathBuf, FrondError> {
        let known = self.at.lock().ok().and_then(|at| at.clone());
        match known {
            Some(folder) => Ok(folder),
            None => self.root(),
        }
    }

    fn walk(&self, dir: &Path, prefix: &str, depth: usize, out: &mut Vec<String>) -> bool {
        let Ok(entries) = self.store.disk().list(dir) else {
            return false;
        };
        for (name, is_dir) in entries {
            if name.starts_with('.') {
                continue;
            }
            let path = format!("{prefix}{name}");
            if !is_dir {
                out.push(path);
            } else if depth < MAX_DEPTH {
                self.walk(&dir.join(&name), &format!("{path}/"), depth + 1, out);
            }
        }
        true
    }
}

impl FrondSource for AppSource {
    fn root(&self) -> Result<PathBuf, FrondError> {
        let entry = self.store.read(&self.id);
        self.gone
            .store(matches!(entry, Err(StoreError::Missing)), Ordering::Relaxed);
        let entry = entry.map_err(unreadable)?;
        let folder = self.store.version_dir(&self.id, entry.record.version);
        let folder = self.store.disk().canonical(&folder).map_err(unreadable)?;
        if let Ok(mut at) = self.at.lock() {
            *at = Some(folder.clone());
        }
        Ok(folder)
    }

    fn list(&self) -> Result<Vec<String>, FrondError> {
        let mut out = Vec::new();
        if !self.walk(&self.folder()?, "", 0, &mut out) {
            return Err(unreadable("the app's folder could not be read"));
        }
        out.sort();
        Ok(out)
    }

    fn resolve(&self, file: &str) -> Result<PathBuf, FrondError> {
        self.store
            .disk()
            .canonical(&self.folder()?.join(file))
            .map_err(|error| unreadable(format!("{file}: {error}")))
    }

    fn read(&self, resolved: &Path, limit: usize) -> Result<Vec<u8>, FrondError> {
        let mut bytes = self.store.disk().read(resolved).map_err(unreadable)?;
        // One past the limit is how the reader knows there was more.
        bytes.truncate(limit.saturating_add(1));
        Ok(bytes)
    }
}
