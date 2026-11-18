// SPDX-License-Identifier: MPL-2.0

//! Materialize exactly one shared attachment to a user-selected destination.
use crate::export::StagingPath;
use koru_store_core::{Code, Error, Result, local_read_publication::OwnCopyBasisV1};
use koru_store_wire::AttachmentScope;
use koru_workspace::store::StoreBlobs;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttachmentRead {
    Member,
    OwnCopy(OwnCopyBasisV1),
}

impl AttachmentRead {
    pub(crate) fn write(
        self,
        blobs: &StoreBlobs,
        scope: &AttachmentScope,
        output: &mut impl std::io::Write,
    ) -> Result<u64> {
        match self {
            Self::Member => blobs.write_shared_attachment(scope, output),
            Self::OwnCopy(basis) => blobs.write_own_copy_attachment(scope, &basis, output),
        }
    }
}

pub(crate) struct Saved {
    pub(crate) mark_available: bool,
}

pub(crate) struct Staged {
    stage: StagingPath,
    pub(crate) size: u64,
}

impl Staged {
    pub(crate) fn path(&self) -> &Path {
        self.stage.path()
    }

    pub(crate) fn publish(self, to: &Path, require_mark: bool) -> Result<Saved> {
        let saved = apply_mark_policy(mark_downloaded(self.path()), require_mark)?;
        crate::export::replace(self.path(), to).map_err(storage_failed)?;
        Ok(saved)
    }

    pub(crate) fn publish_unique(self, directory: &Path, name: &str) -> Result<Saved> {
        let saved = apply_mark_policy(mark_downloaded(self.path()), false)?;
        for _ in 0..8 {
            let to = koru_export::unique_path(directory, name);
            match crate::export::publish_new(self.path(), &to) {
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

pub(crate) fn stage(
    blobs: &StoreBlobs,
    scope: &AttachmentScope,
    beside: &Path,
    read: AttachmentRead,
) -> Result<Staged> {
    let (stage, mut file) = StagingPath::create(beside).map_err(storage_failed)?;
    // The Store owns its captured read permit and the EOF guard.
    let size = read.write(blobs, scope, &mut file)?;
    file.sync_all().map_err(storage_failed)?;
    drop(file);
    Ok(Staged { stage, size })
}

pub(crate) fn save(
    blobs: &StoreBlobs,
    scope: &AttachmentScope,
    to: &Path,
    read: AttachmentRead,
) -> Result<Saved> {
    stage(blobs, scope, to, read)?.publish(to, false)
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
