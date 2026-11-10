// SPDX-License-Identifier: MPL-2.0

//! First-party, device-local directory operations. These are not MCP resources.

pub use koru_store_wire::directory_roots::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const READ_SCOPE: &str = "directory_roots.read";
pub const WRITE_SCOPE: &str = "directory_roots.write";
pub const CAPABILITY: &str = "directory-roots";

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct AttachDirectory {
    pub workspace: WorkspaceId,
    pub path: DirectoryPath,
    pub expected_revision: u64,
    pub release_dormant: Option<DirectoryRootId>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ResolveDirectory {
    pub path: DirectoryPath,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedDirectory {
    pub binding: Option<DirectoryRootState>,
    pub relative: DirectoryPath,
    pub is_directory: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct DirectoryTarget {
    pub root: DirectoryRootId,
    pub relative: DirectoryPath,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DirectoryEntryKind {
    Directory,
    File,
    Link,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct DirectoryEntry {
    pub relative: DirectoryPath,
    pub name: String,
    pub kind: DirectoryEntryKind,
    pub bytes: u64,
    /// False means a background read must not hydrate or otherwise fetch it.
    pub locally_available: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct DirectoryListing {
    pub entries: Vec<DirectoryEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct DirectoryFile {
    pub bytes: Vec<u8>,
    pub fingerprint: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct SaveDirectoryFile {
    pub target: DirectoryTarget,
    pub expected_fingerprint: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct CopyDirectoryFile {
    /// New included filename within an active attached root.
    pub target: DirectoryTarget,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct DirectoryWriteResult {
    pub file: DirectoryFile,
    /// Verified recovery bytes retained when cleanup could not finish.
    pub recovery_paths: Vec<DirectoryPath>,
}
