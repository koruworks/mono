// SPDX-License-Identifier: MPL-2.0

//! Coverage is an observation of actual Store content, never authority.

use super::*;

pub(super) fn complete(bytes: &[u8]) -> Result<loro::LoroDoc, String> {
    let metadata =
        loro::LoroDoc::decode_import_blob_meta(bytes, true).map_err(|e| e.to_string())?;
    let doc = loro::LoroDoc::new();
    let status = doc.import(bytes).map_err(|e| e.to_string())?;
    if status.pending.is_some()
        || doc.is_shallow()
        || !doc.oplog_vv().includes_vv(&metadata.partial_end_vv)
    {
        return Err("retained content has missing causal ancestors".into());
    }
    Ok(doc)
}

pub(super) fn frame_covered(
    accepted: &loro::LoroDoc,
    bytes: &[u8],
    base: Option<&loro::VersionVector>,
) -> Result<bool, String> {
    if accepted.is_shallow() {
        return Err("the accepted Store source is shallow".into());
    }
    let metadata =
        loro::LoroDoc::decode_import_blob_meta(bytes, true).map_err(|e| e.to_string())?;
    let have = accepted.oplog_vv();
    if base.is_some_and(|base| !have.includes_vv(base))
        || !have.includes_vv(&metadata.partial_end_vv)
        || !metadata
            .partial_start_vv
            .iter()
            .all(|(peer, start)| have.get(peer).copied().unwrap_or(0) >= *start)
        || !metadata
            .start_frontiers
            .iter()
            .all(|id| have.includes_id(id))
    {
        return Ok(false);
    }
    let staged = accepted.fork();
    let status = staged.import(bytes).map_err(|e| e.to_string())?;
    Ok(status.pending.is_none() && !staged.is_shallow() && staged.oplog_vv() == have)
}

pub(crate) fn blobs(
    client: &koru_api_client::Client,
    workspace: WorkspaceId,
    fs: &dyn revisions::RevisionFs,
    sources: &[(String, PathBuf)],
) -> Result<(), String> {
    // Legacy shared blob reads are deliberately closed. Their refusal keeps
    // copies retained and uncertain. Positive shared coverage still needs the
    // scoped resource/hash grant and current actor generation; opening this
    // generic route or finding the same bytes elsewhere is not that proof.
    for (key, path) in sources {
        if !shared::valid_blob_copy_key(key) {
            return Err("an owned blob copy has an unsafe filename key".into());
        }
        let (digest, length) = {
            let original = fs
                .read_file(path)
                .map_err(|e| format!("retained blob {key}: {e}"))?;
            (koru_store_core::checksum(&original), original.len())
        };
        // Copy keys are filenames, not addresses. Hash actual bytes and use
        // the exact workspace's Store namespace; never upload on this path.
        let hash = koru_store_core::model::BlobHash::from_digest("b3", &digest)
            .map_err(|e| e.to_string())?;
        let stored = client
            .store()
            .get_blob(workspace, &hash)
            .map_err(|e| format!("Store coverage of retained blob {key} is unconfirmed: {e}"))?;
        if stored.len() != length || koru_store_core::checksum(&stored) != digest {
            return Err(format!(
                "Store coverage of retained blob {key} does not match its original bytes"
            ));
        }
    }
    Ok(())
}

pub(super) fn page(
    client: &koru_api_client::Client,
    fs: &dyn revisions::RevisionFs,
    request: &crate::pages::PageCoverageRequest,
) -> Result<Coverage, String> {
    let bytes = client
        .snapshot(request.workspace, request.document)
        .map_err(|e| e.to_string())?;
    let accepted = complete(&bytes)?;
    if !accepted.oplog_vv().includes_vv(&request.version) {
        return Err("Store has not confirmed this page's current frontier".into());
    }
    blobs(client, request.workspace, fs, &request.owned)?;
    Ok(Coverage {
        document: request.document,
        branch: request.branch_id,
        version: accepted.oplog_vv(),
        sources: request.owned.clone(),
    })
}
