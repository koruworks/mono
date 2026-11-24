// SPDX-License-Identifier: MPL-2.0

//! Immutable metadata pointing to the exact revision chosen before a seed's
//! first uncertain HTTP attempt. Later captures never replace that choice.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::CandidateSeed;
use crate::store::revisions::{self, RevisionFs, RevisionName, shared};

pub(crate) const NAME: &str = "seed.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Intent {
    format: u32,
    workspace: koru_store_core::ids::WorkspaceId,
    document: koru_store_core::ids::DocumentId,
    publication: koru_store_core::local_pending::LocalPublicationV1,
    source_revision: String,
    version: Vec<u8>,
    kind: String,
    title: String,
    payload_hash: String,
    request_hash: String,
}

#[derive(Debug)]
pub(super) struct Prepared {
    pub intent: Intent,
    pub bytes: Vec<u8>,
    pub version: loro::VersionVector,
    pub owned: Vec<(String, PathBuf)>,
}

impl Intent {
    /// The request a candidate's first send makes, read from the revision it
    /// pins. `payload_hash` is the checksum of that revision's updates.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn first(
        workspace: koru_store_core::ids::WorkspaceId,
        document: koru_store_core::ids::DocumentId,
        publication: koru_store_core::local_pending::LocalPublicationV1,
        revision: RevisionName,
        version: Vec<u8>,
        kind: String,
        title: String,
        payload_hash: String,
    ) -> Self {
        let mut intent = Self {
            format: shared::FORMAT,
            workspace,
            document,
            publication,
            source_revision: revision.dir_name(),
            version,
            kind,
            title,
            payload_hash,
            request_hash: String::new(),
        };
        intent.request_hash = intent.hash_request();
        intent
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let intent: Self =
            serde_json::from_slice(bytes).map_err(|e| format!("invalid seed intent: {e}"))?;
        if intent.format != shared::FORMAT {
            return Err("unsupported seed intent format".into());
        }
        intent.name()?;
        Ok(intent)
    }

    fn name(&self) -> Result<RevisionName, String> {
        RevisionName::parse(&self.source_revision)
            .filter(|name| name.dir_name() == self.source_revision)
            .ok_or_else(|| "the seed source is not a canonical revision name".into())
    }

    pub(super) fn key(&self) -> String {
        format!("local-pending:{}", self.publication.branch_id.to_storage())
    }

    fn hash_request(&self) -> String {
        #[derive(Serialize)]
        struct Request<'a> {
            domain: &'static str,
            workspace: koru_store_core::ids::WorkspaceId,
            candidate: koru_store_core::ids::DocumentId,
            kind: &'a str,
            title: &'a str,
            parent: Option<koru_store_core::ids::DocumentId>,
            index: Option<usize>,
            idempotency_key: String,
            publication: &'a koru_store_core::local_pending::LocalPublicationV1,
            payload_hash: &'a str,
        }
        koru_store_core::checksum(
            &serde_json::to_vec(&Request {
                domain: "koru-local-pending-seed-request-v1",
                workspace: self.workspace,
                candidate: self.document,
                kind: &self.kind,
                title: &self.title,
                parent: None,
                index: None,
                idempotency_key: self.key(),
                publication: &self.publication,
                payload_hash: &self.payload_hash,
            })
            .expect("seed request metadata is plain data"),
        )
    }

    fn source(
        &self,
        fs: &(impl RevisionFs + ?Sized),
        branch: &Path,
        owner: Option<&CandidateSeed>,
        check_payload: bool,
    ) -> Result<(Vec<u8>, loro::VersionVector, shared::Record), String> {
        if owner.is_some_and(|owner| {
            self.workspace != owner.workspace
                || self.document != owner.document
                || self.publication.branch_id != owner.publication.branch_id
                || self.publication.basis.workspace != owner.publication.basis.workspace
                || self.publication.basis.genesis != owner.publication.basis.genesis
        }) || self.publication.basis.workspace != self.workspace
            || branch.file_name().and_then(|name| name.to_str())
                != Some(&self.publication.branch_id.to_storage())
            || branch
                .parent()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
                != Some(&self.document.to_storage())
            || branch
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
                != Some(&self.workspace.to_storage())
            || self.request_hash != self.hash_request()
        {
            return Err("the seed intent does not match its original publication/request".into());
        }
        let name = self.name()?;
        let record = fs
            .read_file(&branch.join(name.record_name()))
            .map_err(|e| e.to_string())?;
        let record =
            shared::Record::decode(&record).ok_or("the seed source record will not decode")?;
        if record.workspace != self.workspace
            || record.registration.document != self.document
            || record.registration.branch_id != self.publication.branch_id
            || record.registration.basis.as_ref().is_some_and(|basis| {
                basis.workspace != self.workspace || basis.genesis != self.publication.basis.genesis
            })
            || record.registration.kind
                != koru_store_core::local_pending::LocalPendingResourceKind::Content
        {
            return Err("the seed source has different or refused provenance".into());
        }
        let version = loro::VersionVector::decode(&self.version).map_err(|e| e.to_string())?;
        if loro::VersionVector::decode(&record.version).map_err(|e| e.to_string())? != version {
            return Err("the seed source record has a different frontier".into());
        }
        if !check_payload {
            // Discovery validates identity metadata without loading every
            // historical snapshot. Sending always takes the full path below.
            return Ok((Vec::new(), version, record));
        }
        let bytes = fs
            .read_file(&branch.join(name.dir_name()).join(revisions::UPDATES))
            .map_err(|e| e.to_string())?;
        if koru_store_core::checksum(&bytes) != self.payload_hash {
            return Err("the seed payload hash does not match its intent".into());
        }
        let source = loro::LoroDoc::new();
        source.import(&bytes).map_err(|e| e.to_string())?;
        if source.oplog_vv() != version {
            return Err("the seed payload has a different frontier".into());
        }
        Ok((bytes, version, record))
    }

    pub(crate) fn title(&self) -> &str {
        &self.title
    }
    pub(crate) fn kind(&self) -> &str {
        &self.kind
    }
    pub(super) fn request_hash(&self) -> &str {
        &self.request_hash
    }
}

fn branch(owner: &CandidateSeed) -> Result<PathBuf, String> {
    if owner.payload.file_name().and_then(|name| name.to_str()) != Some(revisions::UPDATES) {
        return Err("the seed payload is not an immutable revision".into());
    }
    owner
        .payload
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "the seed has no branch directory".into())
}

/// Pin `intent` as its branch's seed request unless one is pinned already:
/// the first request wins, and a later one never replaces it. The source
/// revision is made durable first, then the anchor is published without
/// replacement. Called by the window's first saved revision of a candidate
/// and, for a branch saved before it had one, by the first send.
pub(crate) fn pin(fs: &mut dyn RevisionFs, branch: &Path, intent: &Intent) -> Result<(), String> {
    let anchor = branch.join(NAME);
    match fs.read_file(&anchor) {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    let (_, _, record) = intent.source(fs, branch, None, true)?;
    sync_source(fs, branch, &intent.name()?, &record)?;
    let part = branch.join(format!(
        "seed.{}.part",
        koru_store_core::ids::DocumentId::new().to_storage()
    ));
    fs.write_file(
        &part,
        &serde_json::to_vec_pretty(intent).expect("seed intent is plain data"),
    )
    .map_err(|e| e.to_string())?;
    fs.sync_file(&part).map_err(|e| e.to_string())?;
    match fs.publish(&part, &anchor) {
        Ok(()) => {}
        // Another writer pinned first: its request is the one. The unused
        // part must not stay, or the branch reads as unfinished metadata.
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            fs.remove_file(&part).map_err(|e| e.to_string())?;
        }
        Err(error) => return Err(error.to_string()),
    }
    fs.sync_file(&anchor).map_err(|e| e.to_string())?;
    fs.sync_directory(branch).map_err(|e| e.to_string())
}

fn sync_source(
    fs: &mut dyn RevisionFs,
    branch: &Path,
    name: &RevisionName,
    record: &shared::Record,
) -> Result<(), String> {
    let source_directory = branch.join(name.dir_name());
    fs.sync_file(&source_directory.join(revisions::UPDATES))
        .map_err(|e| e.to_string())?;
    for hash in &record.blobs {
        fs.sync_file(&source_directory.join(format!("{hash}.{}", revisions::BLOB_EXT)))
            .map_err(|e| e.to_string())?;
    }
    fs.sync_directory(&source_directory)
        .map_err(|e| e.to_string())?;
    fs.sync_file(&branch.join(name.record_name()))
        .map_err(|e| e.to_string())?;
    fs.sync_directory(branch).map_err(|e| e.to_string())
}

/// The request to send for `owner`'s branch: the pinned one when it exists,
/// whatever the caller now holds (renewed access, a later capture, a changed
/// title), so an uncertain first send is only ever retried exactly. A branch
/// with nothing pinned pins the caller's request first; a caller that knows
/// no request (the recovery worker's, which has no kind or title) cannot.
pub(super) fn prepare(owner: &CandidateSeed, fs: &mut dyn RevisionFs) -> Result<Prepared, String> {
    let branch = branch(owner)?;
    let anchor = branch.join(NAME);
    let pinned = match fs.read_file(&anchor) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.to_string()),
    };
    if !pinned {
        if owner.kind.is_empty() {
            return Err(
                "the original seed intent is missing; retained work requires explicit recovery"
                    .into(),
            );
        }
        let revision = owner
            .payload
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .and_then(RevisionName::parse)
            .ok_or("the seed source has no revision name")?;
        let bytes = fs.read_file(&owner.payload).map_err(|e| e.to_string())?;
        let intent = Intent::first(
            owner.workspace,
            owner.document,
            owner.publication.clone(),
            revision,
            owner.version.clone(),
            owner.kind.clone(),
            owner.title.clone(),
            koru_store_core::checksum(&bytes),
        );
        pin(fs, &branch, &intent)?;
    }
    let intent = Intent::decode(&fs.read_file(&anchor).map_err(|e| e.to_string())?)?;
    let (bytes, version, source_record) = intent.source(fs, &branch, Some(owner), true)?;
    let name = intent.name()?;
    // A prior attempt may have failed a late flush. Re-establish durability
    // before any HTTP attempt, including when its intent already exists.
    sync_source(fs, &branch, &name, &source_record)?;
    fs.sync_file(&anchor).map_err(|e| e.to_string())?;
    fs.sync_directory(&branch).map_err(|e| e.to_string())?;
    let source_directory = branch.join(name.dir_name());
    Ok(Prepared {
        intent,
        bytes,
        version,
        owned: source_record
            .blobs
            .into_iter()
            .map(|key| {
                let path = source_directory.join(format!("{key}.{}", revisions::BLOB_EXT));
                (key, path)
            })
            .collect(),
    })
}

pub(crate) fn validate_anchor(fs: &(impl RevisionFs + ?Sized), path: &Path) -> Result<(), String> {
    let intent = Intent::decode(&fs.read_file(path).map_err(|e| e.to_string())?)?;
    intent.source(
        fs,
        path.parent()
            .ok_or("the seed intent has no branch directory")?,
        None,
        false,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
