// SPDX-License-Identifier: MPL-2.0

//! Materialize exactly one shared attachment to a user-selected destination.
use koru_store_core::{Code, Error, Result};
use koru_store_wire::AttachmentScope;
use koru_workspace::store::StoreBlobs;
use std::{
    fs::{self, OpenOptions},
    path::Path,
};

pub(crate) struct Saved {
    pub(crate) mark_available: bool,
}

pub(crate) fn save(blobs: &StoreBlobs, scope: &AttachmentScope, to: &Path) -> Result<Saved> {
    let part = to.with_file_name(format!(".koru-attachment-{}.part", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part)
        .map_err(storage_failed)?;
    let result = (|| {
        // Store owns fetching and streaming under the same captured permit.
        // It verifies the guarded EOF before this staged file may be published.
        blobs.write_shared_attachment(scope, &mut file)?;
        file.sync_all().map_err(storage_failed)?;
        drop(file);
        let mark_available = mark_downloaded(&part).is_ok();
        crate::export::replace(&part, to).map_err(storage_failed)?;
        Ok(Saved { mark_available })
    })();
    if result.is_err() {
        let _ = fs::remove_file(part);
    }
    result
}

fn storage_failed(_: std::io::Error) -> Error {
    Error::bare(Code::StorageFailed)
}

#[cfg(windows)]
pub(crate) fn mark_downloaded(path: &Path) -> std::io::Result<()> {
    let mut stream = path.as_os_str().to_os_string();
    stream.push(":Zone.Identifier");
    std::fs::write(stream, b"[ZoneTransfer]\r\nZoneId=3\r\n")
}

#[cfg(not(windows))]
pub(crate) fn mark_downloaded(_: &Path) -> std::io::Result<()> {
    Ok(())
}
