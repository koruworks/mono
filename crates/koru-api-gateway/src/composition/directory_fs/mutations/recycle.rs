// SPDX-License-Identifier: MPL-2.0

//! **Moving one item to the Recycle Bin** (the user, 2026-12-20: "I should be
//! able to delete files too").
//!
//! Windows recycles through the Shell, and the Shell takes a pathname, not a
//! handle: the object this code reviewed cannot itself be the thing it is told
//! to move, and a handle that stops the name being given to another object
//! also stops the Shell moving it (directory-workspaces VERIFICATION, I4). The
//! first delivery left Delete out for that reason. The user then chose to take
//! it as every file manager does (2026-12-20), with what can be done around it:
//!
//! - everything is checked while the name cannot change: the folders above
//!   are held, the item is the reviewed object, and it is one the workspace
//!   includes;
//! - a second handle, one the Shell can move the item past, stays open across
//!   the Shell's work, so afterwards this code knows whether the object it
//!   reviewed is the one now in the Recycle Bin, and says so when it is not;
//! - nothing is ever deleted outright: an item the Shell would remove rather
//!   than recycle is refused before it is touched.
//!
//! Whatever was moved can be restored from the Recycle Bin.

use super::*;

/// The reviewed object is not in the Recycle Bin though the Shell moved
/// something. Nothing is lost: what moved is in the Recycle Bin.
fn unconfirmed() -> DirectoryError {
    DirectoryError::new(
        "recycle_unconfirmed",
        "The item could not be confirmed in the Recycle Bin. Another item may have taken its place and been moved instead; look in the Recycle Bin.",
    )
}

#[cfg(windows)]
fn open_watch(path: &Path) -> DirectoryResult<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES,
    };
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(7) // Read, write and delete: the Shell may move the item.
        .custom_flags(
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
        )
        .open(path)
        .map_err(io_error)
}

/// Whether `path` — where a held object now is — lies in a volume's Recycle
/// Bin: the first folder under the volume, whichever volume it is.
#[cfg(any(windows, test))]
fn in_recycle_bin(path: &Path) -> bool {
    path.components()
        .find_map(|part| match part {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .is_some_and(|first| first.to_string_lossy().eq_ignore_ascii_case("$RECYCLE.BIN"))
}

pub(in super::super) fn recycle(
    root: &DirectoryRoot,
    request: &RecycleDirectoryEntry,
) -> DirectoryResult<DirectoryRecycleResult> {
    if request.target.root != root.id {
        return Err(invalid("The target belongs to another root"));
    }
    let relative = relative_path(&request.target.relative)?;
    if request.expected_identity.is_empty() {
        return Err(invalid("The reviewed item identity is required"));
    }
    #[cfg(not(windows))]
    {
        let _ = relative;
        return Err(unavailable());
    }
    #[cfg(windows)]
    {
        let _writer = writes::WRITER.lock().map_err(|_| {
            DirectoryError::new("filesystem_error", "A prior file operation failed")
        })?;
        let held_parent = parent(root, &relative)?;
        let source = held_parent
            .path
            .join(relative.file_name().expect("validated filename"));
        // While this is open, nothing else can be given the item's name.
        let guard = open_entry(&source, false)?;
        let metadata = guard.metadata().map_err(io_error)?;
        if file_identity(&guard)? != request.expected_identity {
            return Err(changed());
        }
        if linked(&metadata) || !local(&metadata) || (!metadata.is_dir() && !metadata.is_file()) {
            return Err(DirectoryError::new(
                "unsupported_file",
                "Open this item in its app",
            ));
        }
        let canonical = canonical_relative(root, &guard)?;
        let canonical_path = held_path(&guard)?;
        if held_parent
            .rules
            .excluded(&canonical_path, metadata.is_dir())
        {
            return Err(DirectoryError::new(
                "not_found",
                "This item is excluded from the workspace",
            ));
        }
        // The same object, through a handle the Shell can move it past.
        let watch = open_watch(&canonical_path)?;
        if file_identity(&watch)? != request.expected_identity {
            return Err(changed());
        }
        // From here until the Shell has it, the name is not held.
        drop(guard);
        koru_recycle::recycle(&canonical_path).map_err(shell_error)?;
        // Where the reviewed object is now says what was moved.
        if !held_path(&watch).is_ok_and(|now| in_recycle_bin(&now)) {
            return Err(unconfirmed());
        }
        Ok(DirectoryRecycleResult {
            target: DirectoryTarget {
                root: root.id,
                relative: canonical,
            },
            kind: if metadata.is_dir() {
                DirectoryEntryKind::Directory
            } else {
                DirectoryEntryKind::File
            },
        })
    }
}

/// What the Shell's refusal is called here. The words are the ones this
/// module has always said: they are read by whoever asked for the delete.
#[cfg(windows)]
fn shell_error(error: koru_recycle::RecycleError) -> DirectoryError {
    use koru_recycle::RecycleError as E;
    match error {
        E::Missing(detail) => DirectoryError::new("not_found", detail),
        E::Refused => DirectoryError::new(
            "recycle_unavailable",
            "This item cannot be moved to the Recycle Bin from here. It was not deleted.",
        ),
        E::NoAnswer => DirectoryError::new("filesystem_error", "The Recycle Bin did not answer"),
        E::NotMoved | E::Unavailable => DirectoryError::new(
            "filesystem_error",
            "The item could not be moved to the Recycle Bin",
        ),
        E::Shell(detail) => DirectoryError::new("filesystem_error", detail),
    }
}

#[cfg(test)]
#[path = "recycle/tests.rs"]
mod tests;
