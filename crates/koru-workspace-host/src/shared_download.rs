// SPDX-License-Identifier: MPL-2.0

//! Materialize exactly one shared attachment to a user-selected destination.
use koru_store_core::{Code, Error, Result};
use koru_store_wire::{AttachmentDemand, AttachmentScope, AttachmentStatus};
use koru_workspace::store::StoreBlobs;
use std::{
    fs::{self, OpenOptions},
    path::Path,
    time::{Duration, Instant},
};

const WAIT_LIMIT: Duration = Duration::from_secs(180);

pub(crate) fn save(
    blobs: &StoreBlobs,
    scope: &AttachmentScope,
    demand: AttachmentDemand,
    to: &Path,
) -> Result<()> {
    let deadline = Instant::now() + WAIT_LIMIT;
    let mut update = blobs.request_attachment(scope, demand)?;
    let size = loop {
        match update.status {
            AttachmentStatus::Available { size } => break size,
            AttachmentStatus::Queued | AttachmentStatus::Arriving => {
                if Instant::now() >= deadline {
                    return Err(Error::bare(Code::BlobWaitingForPeer));
                }
                update = blobs.wait_attachment_status(scope, update.revision)?;
            }
            AttachmentStatus::LargePicture { .. } => {
                return Err(Error::bare(Code::PayloadTooLarge));
            }
            AttachmentStatus::Unavailable => return Err(Error::bare(Code::BlobNotFound)),
            AttachmentStatus::WorkspaceBudget | AttachmentStatus::FreeSpace => {
                return Err(Error::bare(Code::StorageFailed));
            }
        }
    };
    if size > koru_store_core::ports::BLOB_UPLOAD_BODY_LIMIT {
        return Err(Error::bare(Code::PayloadTooLarge));
    }
    let part = to.with_file_name(format!(".koru-attachment-{}.part", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part)
        .map_err(storage_failed)?;
    let result = (|| {
        if blobs.write_shared_attachment(scope, size, &mut file)? != size {
            return Err(Error::bare(Code::CorruptState));
        }
        file.sync_all().map_err(storage_failed)?;
        drop(file);
        // A local status is not a retained membership permit. Reauthorize
        // the pair once more immediately before publishing the output.
        if blobs.request_attachment(scope, demand)?.status != (AttachmentStatus::Available { size })
        {
            return Err(Error::bare(Code::Forbidden));
        }
        crate::export::replace(&part, to).map_err(storage_failed)
    })();
    if result.is_err() {
        let _ = fs::remove_file(part);
    }
    result
}

fn storage_failed(_: std::io::Error) -> Error {
    Error::bare(Code::StorageFailed)
}
