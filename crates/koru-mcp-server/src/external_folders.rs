// SPDX-License-Identifier: MPL-2.0

//! **Folders on disk that a workspace holds**, read through MCP.
//!
//! A folder added to a workspace (Library → *External folder…*) is visible to
//! agents connected through the local MCP: they list a workspace's folders,
//! list what is in one, search them and read a file. **Read only** — the
//! user's decision of 2026-12-03; nothing here creates, saves, renames or
//! deletes on disk, and the gateway refuses this bridge the scope that would.
//!
//! The bridge reads through the Agent's gateway, the one place that resolves
//! a path inside a folder and refuses one that leaves it, over a connection
//! of its own that names only `directory_roots.read`. The bridge's main
//! connection keeps the scopes it was given by default.
//!
//! Paths are what an agent can write: relative to the folder, `/` between
//! names, `""` for the folder itself. Nothing absolute and no `..` is taken.

use std::path::{Component, Path, PathBuf};

use koru_api_client::Client;
use koru_api_client::directory_roots::{
    DirectoryEntryKind, DirectoryPath, DirectoryRootId, DirectoryRootStatus, DirectorySearchQuery,
    DirectoryTarget, PublicError, READ_SCOPE,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{LocalBackend, StoreWorkspaceId, ToolError, from, workspace};

pub(crate) const LIST_FOLDERS: &str = "list_external_folders";
pub(crate) const LIST_ENTRIES: &str = "list_external_folder";
pub(crate) const READ: &str = "read_external_file";
pub(crate) const SEARCH: &str = "search_external_files";

/// Every tool this module serves, in the order the Files toolset lists them.
pub(crate) const NAMES: [&str; 4] = [LIST_FOLDERS, LIST_ENTRIES, SEARCH, READ];

/// The most bytes one read answers, as `read_file` caps a Koru file.
const READ_CAP: usize = 1024 * 1024;
const SEARCH_DEFAULT: u32 = 50;
const SEARCH_CAP: u32 = 200;

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct FolderRequest {
    pub workspace_id: String,
    /// `folder_id` from `list_external_folders`.
    pub folder_id: String,
    /// Relative to the folder, `/` between names. Absent or empty: the
    /// folder itself.
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadRequest {
    pub workspace_id: String,
    pub folder_id: String,
    /// The file, relative to the folder, `/` between names.
    pub path: String,
    /// Byte offset. Defaults to zero.
    pub offset: Option<usize>,
    /// Number of bytes, capped at 1 MiB per call.
    pub length: Option<usize>,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SearchRequest {
    pub workspace_id: String,
    /// Words to find in names and in the text of files.
    pub query: String,
    /// At most 200. Defaults to 50.
    pub limit: Option<u32>,
}

impl LocalBackend {
    /// Answer one of [`NAMES`].
    pub(crate) fn invoke_external_folders(
        &self,
        tool: &str,
        arguments: Value,
    ) -> Result<Value, ToolError> {
        match tool {
            LIST_FOLDERS => {
                let a: super::WorkspaceRequest = from(arguments)?;
                let ws = workspace(&a.workspace_id)?;
                let folders = self
                    .folders_client(|client| client.directory_roots().list())?
                    .roots
                    .into_iter()
                    .filter(|binding| {
                        binding.root.workspace.as_uuid() == ws.as_uuid()
                            && binding.status == DirectoryRootStatus::Active
                    })
                    .map(|binding| {
                        let path = binding.root.path.to_path_buf().unwrap_or_default();
                        json!({
                            "folder_id": binding.root.id.to_storage(),
                            "name": folder_name(&path),
                            "path": shown(&path),
                        })
                    })
                    .collect::<Vec<_>>();
                Ok(json!({ "folders": folders }))
            }
            LIST_ENTRIES => {
                let a: FolderRequest = from(arguments)?;
                let target = self.target(&a.workspace_id, &a.folder_id, a.path.as_deref())?;
                let listing =
                    self.folders_client(|client| client.directory_roots().entries(&target))?;
                let entries = listing
                    .entries
                    .into_iter()
                    .map(|entry| {
                        json!({
                            "name": entry.name,
                            "path": relative_text(&entry.relative),
                            "kind": kind_name(entry.kind),
                            "bytes": entry.bytes,
                        })
                    })
                    .collect::<Vec<_>>();
                Ok(json!({ "entries": entries }))
            }
            READ => {
                use base64::Engine as _;
                let a: ReadRequest = from(arguments)?;
                let target = self.target(&a.workspace_id, &a.folder_id, Some(&a.path))?;
                let file =
                    self.folders_client(|client| client.directory_roots().read_file(&target))?;
                let bytes = file.bytes;
                let offset = a.offset.unwrap_or(0).min(bytes.len());
                let length = a.length.unwrap_or(READ_CAP).min(READ_CAP);
                let end = offset.saturating_add(length).min(bytes.len());
                let slice = &bytes[offset..end];
                // Text an agent reads as text; anything else as base64, the
                // way `read_file` answers for a Koru file.
                let body = match std::str::from_utf8(slice) {
                    Ok(text) => json!({ "text": text }),
                    Err(_) => json!({
                        "base64": base64::engine::general_purpose::STANDARD.encode(slice)
                    }),
                };
                let mut answer = json!({
                    "folder_id": a.folder_id,
                    "path": relative_text(&target.relative),
                    "offset": offset,
                    "length": end - offset,
                    "total_bytes": bytes.len(),
                    "eof": end == bytes.len(),
                });
                if let (Value::Object(answer), Value::Object(body)) = (&mut answer, body) {
                    answer.extend(body);
                }
                Ok(answer)
            }
            SEARCH => {
                let a: SearchRequest = from(arguments)?;
                let ws = workspace(&a.workspace_id)?;
                let query = DirectorySearchQuery {
                    workspace: ws,
                    query: a.query,
                    offset: 0,
                    limit: a.limit.unwrap_or(SEARCH_DEFAULT).clamp(1, SEARCH_CAP),
                };
                let page = self.folders_client(|client| client.directory_roots().search(&query))?;
                let hits = page
                    .hits
                    .into_iter()
                    .map(|hit| {
                        json!({
                            "folder_id": hit.target.root.to_storage(),
                            "path": relative_text(&hit.target.relative),
                            "name": hit.name,
                            "kind": kind_name(hit.kind),
                            "folder": hit.root_label,
                            "snippet": hit.snippet,
                        })
                    })
                    .collect::<Vec<_>>();
                Ok(json!({ "hits": hits }))
            }
            _ => Err(ToolError::invalid(format!("unknown tool {tool}"))),
        }
    }

    /// `folder_id` and `path` as the gateway names a place, once the folder
    /// is known to be one of `workspace_id`'s: a folder of another workspace
    /// is not reached by naming its id under this one.
    fn target(
        &self,
        workspace_id: &str,
        folder_id: &str,
        path: Option<&str>,
    ) -> Result<DirectoryTarget, ToolError> {
        let ws = workspace(workspace_id)?;
        let root = DirectoryRootId::parse(folder_id)
            .ok_or_else(|| ToolError::invalid("folder_id is not a folder id"))?;
        let relative = relative_path(path.unwrap_or(""))?;
        let held = self
            .folders_client(|client| client.directory_roots().list())?
            .roots
            .into_iter()
            .any(|binding| binding.root.id == root && same_workspace(binding.root.workspace, ws));
        if !held {
            return Err(ToolError::invalid(
                "folder_id is not a folder of this workspace; list_external_folders names them",
            ));
        }
        Ok(DirectoryTarget { root, relative })
    }

    /// Run `call` over the folder connection, dialling it on first use and
    /// once more if the gateway it was made against has gone.
    fn folders_client<T>(
        &self,
        call: impl Fn(&Client) -> Result<T, PublicError>,
    ) -> Result<T, ToolError> {
        if self.embedded.is_some() {
            return Err(ToolError {
                code: "external_folders_unavailable".into(),
                message: "This Koru host has no folders on disk.".into(),
                details: None,
            });
        }
        let client = self.folders_connected()?;
        match call(&client) {
            Err(PublicError::Failure(failure)) if spent(&failure.code) => {
                self.held_folders().take();
                let fresh = self.folders_connected()?;
                call(&fresh).map_err(tool_error)
            }
            Err(PublicError::Transport(_)) => {
                self.held_folders().take();
                let fresh = self.folders_connected()?;
                call(&fresh).map_err(tool_error)
            }
            other => other.map_err(tool_error),
        }
    }

    fn held_folders(&self) -> std::sync::MutexGuard<'_, Option<Client>> {
        self.folders.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn folders_connected(&self) -> Result<Client, ToolError> {
        let mut held = self.held_folders();
        if let Some(client) = held.as_ref() {
            return Ok(client.clone());
        }
        let client = match (&self.dialer, self.root.as_deref()) {
            // A hermetic test's transport answers for every scope it grants.
            (Some(dialer), _) => dialer()?,
            (None, Some(root)) => Client::open_at_with_scopes(&self.segment, root, &[READ_SCOPE])?,
            (None, None) => Client::ensure_with_scopes(&self.segment, &[READ_SCOPE])?,
        };
        *held = Some(client.clone());
        Ok(client)
    }
}

fn same_workspace(
    held: koru_api_client::directory_roots::WorkspaceId,
    asked: StoreWorkspaceId,
) -> bool {
    held.as_uuid() == asked.as_uuid()
}

/// A connection the gateway no longer knows: dial again rather than fail.
fn spent(code: &str) -> bool {
    matches!(code, "unauthenticated" | "gateway_unavailable")
}

fn tool_error(error: PublicError) -> ToolError {
    match error {
        PublicError::Failure(failure) => ToolError {
            code: failure.code,
            message: failure.message,
            details: None,
        },
        PublicError::Transport(error) => ToolError::from(error),
    }
}

/// An agent's path, checked: relative, no `..`, no drive or root.
fn relative_path(text: &str) -> Result<DirectoryPath, ToolError> {
    let mut path = PathBuf::new();
    for part in text.split(['/', '\\']).filter(|part| !part.is_empty()) {
        let piece = Path::new(part);
        let mut components = piece.components();
        match (components.next(), components.next()) {
            (Some(Component::Normal(name)), None) => path.push(name),
            (Some(Component::CurDir), None) => {}
            _ => {
                return Err(ToolError::invalid(
                    "path is relative to the folder: names separated by /, no .. and no drive",
                ));
            }
        }
    }
    Ok(DirectoryPath::from_path(&path))
}

/// A relative path as an agent writes one back: `/` between names.
fn relative_text(path: &DirectoryPath) -> String {
    path.to_path_buf()
        .map(|path| {
            path.components()
                .filter_map(|component| match component {
                    Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default()
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| shown(path))
}

/// The folder's place on disk as a person reads it — no `\\?\` prefix.
fn shown(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
}

fn kind_name(kind: DirectoryEntryKind) -> &'static str {
    match kind {
        DirectoryEntryKind::Directory => "folder",
        DirectoryEntryKind::File => "file",
        DirectoryEntryKind::Link => "link",
    }
}

#[cfg(test)]
mod tests;
