// SPDX-License-Identifier: MPL-2.0

//! Page interpretation for the common original-branch discovery/delivery
//! worker. This does not import updates, allocate authority or touch disk.

use super::*;
use crate::store::revisions::shared::{FORMAT, Preserved};

pub(crate) struct PageRevision {
    pub page: PageKey,
    pub preserved: Preserved,
}

impl PageRevision {
    pub fn owned_blobs(&self) -> Vec<(String, PathBuf)> {
        let directory = self
            .preserved
            .directory
            .join(self.preserved.name.dir_name());
        self.preserved
            .record
            .blobs
            .iter()
            .map(|hash| {
                (
                    hash.clone(),
                    directory.join(format!("{hash}.{}", crate::store::revisions::BLOB_EXT)),
                )
            })
            .collect()
    }
}

pub(crate) fn classify_shared_revision(preserved: Preserved) -> Result<PageRevision, String> {
    let invalid =
        || "the retained page metadata does not match its original artifact identity".to_owned();
    let record = &preserved.record;
    let metadata = record.page.as_ref().ok_or_else(invalid)?;
    let page = PageKey::parse(&metadata.key).ok_or_else(invalid)?;
    if record.format != FORMAT
        || record.registration.kind
            != koru_store_core::local_pending::LocalPendingResourceKind::Content
        || record
            .registration
            .basis
            .as_ref()
            .is_some_and(|basis| basis.workspace != record.workspace)
        || explore::store_document(page_document_id(
            WorkspaceId::from_uuid(record.workspace.as_uuid()),
            page,
            metadata.generation,
        )) != record.registration.document
        || !matches!(
            metadata.state.as_str(),
            "empty" | "registering" | "loading" | "ready" | "failed"
        )
        || loro::VersionVector::decode(&record.version).is_err()
        || record
            .blobs
            .iter()
            .any(|key| !crate::store::revisions::shared::valid_blob_copy_key(key))
    {
        return Err(invalid());
    }
    let directory = &preserved.directory;
    if directory.file_name().and_then(|name| name.to_str())
        != Some(&record.registration.branch_id.to_storage())
        || directory
            .parent()
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str())
            != Some(&record.registration.document.to_storage())
        || directory
            .parent()
            .and_then(|path| path.parent())
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str())
            != Some(&record.workspace.to_storage())
        || directory
            .parent()
            .and_then(|path| path.parent())
            .and_then(|path| path.parent())
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str())
            != Some(crate::store::revisions::shared::DIRECTORY)
    {
        return Err(invalid());
    }
    Ok(PageRevision { page, preserved })
}

#[cfg(test)]
mod tests;
