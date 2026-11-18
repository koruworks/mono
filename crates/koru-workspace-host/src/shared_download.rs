// SPDX-License-Identifier: MPL-2.0

//! Materialize exactly one shared attachment to a user-selected destination.
use koru_store_core::{Code, Error, Result};
use koru_store_wire::AttachmentScope;
use koru_workspace::store::StoreBlobs;
use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
};

pub(crate) struct Saved {
    pub(crate) mark_available: bool,
}

pub(crate) struct Staged {
    path: PathBuf,
    pub(crate) size: u64,
}

impl Staged {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn publish(mut self, to: &Path, require_mark: bool) -> Result<Saved> {
        let saved = apply_mark_policy(mark_downloaded(&self.path), require_mark)?;
        crate::export::replace(&self.path, to).map_err(storage_failed)?;
        self.path.clear();
        Ok(saved)
    }

    pub(crate) fn publish_unique(self, directory: &Path, name: &str) -> Result<Saved> {
        let saved = apply_mark_policy(mark_downloaded(&self.path), false)?;
        for _ in 0..8 {
            let to = koru_export::unique_path(directory, name);
            match crate::export::publish_new(&self.path, &to) {
                Ok(()) => {
                    return Ok(saved);
                }
                Err(_) if to.exists() => {}
                Err(error) => return Err(storage_failed(error)),
            }
        }
        Err(Error::bare(Code::StorageFailed))
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(crate) fn stage(blobs: &StoreBlobs, scope: &AttachmentScope, beside: &Path) -> Result<Staged> {
    let part = beside.with_file_name(format!(".koru-attachment-{}.part", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part)
        .map_err(storage_failed)?;
    let result = (|| {
        // Store owns fetching and streaming under the same captured permit.
        // It verifies the guarded EOF before this staged file may be published.
        let size = blobs.write_shared_attachment(scope, &mut file)?;
        file.sync_all().map_err(storage_failed)?;
        Ok(size)
    })();
    drop(file);
    match result {
        Ok(size) => Ok(Staged { path: part, size }),
        Err(error) => {
            let _ = fs::remove_file(part);
            Err(error)
        }
    }
}

pub(crate) fn save(blobs: &StoreBlobs, scope: &AttachmentScope, to: &Path) -> Result<Saved> {
    stage(blobs, scope, to)?.publish(to, false)
}

fn apply_mark_policy(mark: std::io::Result<()>, require_mark: bool) -> Result<Saved> {
    let mark_available = mark.is_ok();
    if require_mark && !mark_available {
        return Err(Error::bare(Code::Forbidden));
    }
    Ok(Saved { mark_available })
}

fn storage_failed(_: std::io::Error) -> Error {
    Error::bare(Code::StorageFailed)
}

#[cfg(windows)]
fn mark_downloaded(path: &Path) -> std::io::Result<()> {
    let mut stream = path.as_os_str().to_os_string();
    stream.push(":Zone.Identifier");
    std::fs::write(stream, b"[ZoneTransfer]\r\nZoneId=3\r\n")
}

#[cfg(not(windows))]
fn mark_downloaded(_: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests;
