// SPDX-License-Identifier: MPL-2.0

//! Writing a Store workspace bundle to a file somebody can keep elsewhere.
//!
//! The Store owns the bundle bytes: manifest, every document snapshot and
//! every blob. The shell owns only the destination picker and the last durable
//! filesystem step. Bytes go through a unique sibling `.part`; only a
//! complete, flushed bundle replaces the chosen path.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// A filename for the export, from the workspace's name and the moment.
pub fn suggested_name(workspace: &str, stamp: &str) -> String {
    let safe: String = workspace
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == ' ' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let safe = safe.trim().trim_matches('-').trim();
    let safe = if safe.chars().any(|c| c.is_alphanumeric()) {
        safe
    } else {
        "workspace"
    };
    format!("{safe} {stamp}.koru")
}

/// Durably write bytes and atomically replace the destination.
pub fn write_bundle(to: &Path, bytes: &[u8]) -> io::Result<()> {
    write_bundle_from(to, |file| file.write_all(bytes))
}

pub(crate) fn write_bundle_from(
    to: &Path,
    fill: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let (stage, mut file) = StagingPath::create(to)?;
    fill(&mut file)?;
    file.sync_all()?;
    drop(file);
    replace(stage.path(), to)
}

/// A unique sibling shared by attachment saves and backup exports.
pub(crate) struct StagingPath(PathBuf);

impl StagingPath {
    pub(crate) fn create(beside: &Path) -> io::Result<(Self, fs::File)> {
        let path = beside.with_file_name(format!(".koru-stage-{}.part", uuid::Uuid::new_v4()));
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok((Self(path), file))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for StagingPath {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(crate) fn replace(from: &Path, to: &Path) -> io::Result<()> {
    publish(from, to, true)
}

pub(crate) fn publish_new(from: &Path, to: &Path) -> io::Result<()> {
    publish(from, to, false)
}

#[cfg(not(windows))]
fn publish(from: &Path, to: &Path, replace: bool) -> io::Result<()> {
    if replace {
        fs::rename(from, to)
    } else {
        fs::hard_link(from, to)
    }
}

#[cfg(windows)]
fn publish(from: &Path, to: &Path, replace: bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    use windows::core::PCWSTR;

    let from: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut flags = MOVEFILE_WRITE_THROUGH;
    if replace {
        flags |= MOVEFILE_REPLACE_EXISTING;
    }
    unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), flags) }
        .map_err(io::Error::other)
}

#[cfg(test)]
mod tests;
