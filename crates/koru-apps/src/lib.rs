// SPDX-License-Identifier: MPL-2.0

//! Where a person's Koru apps are kept on this computer.
//!
//! ```text
//! <root>/apps/<profile>/<app>/
//!     koru-app.json        format, revision, version, name, icon, color, times
//!     versions/<version>/  the app's files, never changed once written
//!     lock
//! ```
//!
//! **A save is one step or nothing.** It takes the lock, reads the record
//! again, writes the new files into a version folder of their own, and then
//! puts the new record in place in one step. So the files, the name and the
//! icon change together, and a crash at any point leaves the version before
//! it whole. Windows cannot replace a folder in one step, which is why the
//! folder that changes is never the one in use.
//!
//! **Two numbers, on purpose.** `revision` counts every change to the app,
//! and a save names the one it started from: a save that started from an
//! older one is refused, so two windows cannot overwrite each other.
//! `version` names the folder of files, and moves only when the files do. A
//! new name is a new revision over the same files, so renaming an app does
//! not start it again in every window that shows it.
//!
//! **The record owns the name.** The `manifest.json` in a version folder is
//! written here and is what the script engine reads; nobody else writes one.
//!
//! Apps are of this computer: nothing here is synced.

mod disk;
pub mod guide;
mod sent;
mod store;

pub use disk::{Disk, FsDisk, Held, MemoryDisk, Recycle};
pub use sent::{ICONS, Sent};
pub use store::{AppStore, Change, Draft, Entry, Listed, StoreError, manifest};

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The format this build writes, and the newest it reads.
pub const FORMAT: u64 = 1;
pub const RECORD_FILE: &str = "koru-app.json";
/// One line: the workspace the app was last opened with in a window of its
/// own. Beside the record, and not part of any version.
pub const LAST_WORKSPACE: &str = "last-workspace";
/// What the taskbar's pictures of an app are called: `icon-<look>.ico`.
pub const ICON_PREFIX: &str = "icon-";
/// What the script engine reads in a version's folder. Written here, by
/// nobody else, and never one of an app's own files.
pub const MANIFEST_FILE: &str = "manifest.json";
/// The script an app starts from. Every app has one.
pub const ENTRY: &str = "frond.js";
/// Everything an app's files may add up to. The largest of the twenty trial
/// apps was 6 KB.
pub const MAX_APP_BYTES: usize = 64 * 1024;
pub const MAX_FILES: usize = 64;
/// How many versions are kept behind the one in use: what Undo can reach.
pub const KEPT_VERSIONS: usize = 20;
pub const MAX_NAME_CHARS: usize = 80;

/// What an app may ask of Koru. Every app is given all of it: Koru writes the
/// manifest, and in Part 1 there is nothing an app can change.
///
/// Spelled here and not borrowed from the script engine's crate, which this
/// one must not link. A test in the app, which links both, holds the two
/// lists to each other.
pub const CAPABILITIES: [&str; 4] = [
    "workspace:read",
    "docs:read",
    "host:document_editor",
    "host:tasks_view",
];

/// An app's files by their path in its folder, with `/` between parts:
/// `frond.js`, other scripts, and `locales/<tag>.json`.
pub type Files = BTreeMap<String, Vec<u8>>;

/// The name of an app's folder, which is also what its manifest calls it.
/// It never changes, whatever the app is renamed to.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AppId(String);

impl AppId {
    /// A small letter, then small letters, digits, dots and dashes; 2 to 64
    /// in all. The rule a manifest's `id` is held to, so nothing that is a
    /// path can be one.
    pub fn parse(id: &str) -> Option<Self> {
        let ok = (2..=64).contains(&id.len())
            && id.starts_with(|c: char| c.is_ascii_lowercase())
            && id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-');
        ok.then(|| Self(id.to_owned()))
    }

    /// An id nobody has: `seed` is 32 hex digits the caller drew at random.
    pub fn fresh(seed: u128) -> Self {
        Self(format!("app-{seed:032x}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for AppId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// `koru-app.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AppRecord {
    pub format: u64,
    /// Counts every change. A save names the one it started from.
    pub revision: u64,
    /// Which folder under `versions/` holds the files in use.
    pub version: u64,
    pub name: String,
    /// The name of one of Koru's icons.
    pub icon: String,
    /// `#RRGGBB`.
    pub color: String,
    pub created_ms: u64,
    pub changed_ms: u64,
    /// Whatever else the record holds. A later build may add to format 1
    /// without a new number, and this one must not lose what it added when
    /// it only renames the app.
    #[serde(flatten)]
    pub later: BTreeMap<String, serde_json::Value>,
}

#[cfg(test)]
mod tests;
