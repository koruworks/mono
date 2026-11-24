// SPDX-License-Identifier: MPL-2.0

//! Shared pending revisions use the existing immutable writer, in a namespace
//! legacy readers never inspect. The Store owns publication status; these
//! records own the original branch identity and dependency-complete bytes.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use koru_store_core::ids::WorkspaceId;
use koru_store_core::local_pending::LocalPendingRegistration;
use serde::{Deserialize, Serialize};

use super::{RevisionName, RevisionRecord, WriteRevision};

pub const FORMAT: u32 = 2;
pub const DIRECTORY: &str = "outbox-v2";

/// Copy identifiers are portable filename components, never Store hash URIs.
pub(crate) fn valid_blob_copy_key(key: &str) -> bool {
    if key.is_empty()
        || matches!(key, "." | "..")
        || key.ends_with([' ', '.'])
        || key.chars().any(|ch| {
            ch.is_control() || matches!(ch, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
        })
    {
        return false;
    }
    let stem = key.split('.').next().unwrap_or("").to_ascii_uppercase();
    !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
}

/// Page registration information is an adapter detail, not branch authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub key: String,
    pub generation: u64,
    pub state: String,
    pub seen_listed: bool,
}

/// A record is published last, after all of its immutable bytes are present.
/// `registration` is copied unchanged through every later send or recovery;
/// neither an acknowledgement nor a new standing statement rebases its work.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub format: u32,
    pub workspace: WorkspaceId,
    pub registration: LocalPendingRegistration,
    pub version: Vec<u8>,
    pub blobs: Vec<String>,
    pub page: Option<Page>,
}

impl Record {
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let record: Self = serde_json::from_slice(bytes).ok()?;
        (record.format == FORMAT
            && record.blobs.iter().all(|key| valid_blob_copy_key(key))
            && record
                .blobs
                .iter()
                .map(|key| key.to_ascii_lowercase())
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == record.blobs.len()
            && record
                .registration
                .basis
                .as_ref()
                .is_none_or(|basis| basis.workspace == record.workspace))
        .then_some(record)
    }

    pub fn writer(
        &self,
        directory: &Path,
        name: RevisionName,
        part_token: &str,
        updates: Vec<u8>,
        blobs: Vec<(String, Vec<u8>)>,
    ) -> WriteRevision {
        debug_assert_eq!(self.format, FORMAT);
        debug_assert_eq!(
            self.blobs,
            blobs
                .iter()
                .map(|(hash, _)| hash.clone())
                .collect::<Vec<_>>()
        );
        WriteRevision::with_record_bytes(
            directory,
            name,
            part_token,
            updates,
            blobs,
            serde_json::to_vec_pretty(self).expect("a shared revision is plain data"),
            true,
        )
    }
}

impl RevisionRecord for Record {
    fn decode_record(bytes: &[u8]) -> Option<Self> {
        Self::decode(bytes)
    }
    fn blobs(&self) -> &[String] {
        &self.blobs
    }
    fn auxiliary_metadata<F: super::RevisionFs + ?Sized>(
        fs: &F,
        path: &Path,
    ) -> Option<Result<(), String>> {
        (path.file_name().and_then(|name| name.to_str()) == Some(crate::store::seed::intent::NAME))
            .then(|| crate::store::seed::intent::validate_anchor(fs, path))
    }
}

/// A sibling of the legacy outbox, never nested beneath its document roots.
pub fn document_dir(
    root: Option<&Path>,
    workspace: WorkspaceId,
    document: koru_store_core::ids::DocumentId,
) -> Option<PathBuf> {
    let root = match root {
        Some(root) => root.to_owned(),
        None => koru_channel::store_root()?,
    };
    Some(
        root.join(DIRECTORY)
            .join(workspace.to_storage())
            .join(document.to_storage()),
    )
}

/// What an unlisted candidate's first send will ask for, given by the window
/// that owns it. Its first saved revision pins it (`seed.json`).
pub(crate) struct SeedRequest {
    pub publication: koru_store_core::local_pending::LocalPublicationV1,
    pub kind: String,
    pub title: String,
}

/// One exact frontier being preserved by a worker. Dropping the receiver does
/// not cancel the immutable write; callers nevertheless keep this owner until
/// completion so they can truthfully account for an unsaved frontier.
pub struct Capture {
    version: loro::VersionVector,
    answer: Receiver<Result<Preserved, String>>,
}

#[derive(Clone)]
pub struct Preserved {
    pub name: RevisionName,
    pub record: Record,
    pub directory: PathBuf,
}

impl Capture {
    pub(crate) fn start(
        root: Option<PathBuf>,
        name: RevisionName,
        record: Record,
        source: (loro::LoroDoc, loro::Frontiers),
        blob_sources: Vec<(String, PathBuf)>,
        fs_factory: super::RevisionFsFactory,
        waker: crate::store::link::WorkerWaker,
        notice: Option<(crate::store::recovery::Sink, crate::store::StoreSession)>,
        seed: Option<SeedRequest>,
    ) -> Result<Self, String> {
        if record.blobs.iter().any(|key| !valid_blob_copy_key(key))
            || record
                .blobs
                .iter()
                .map(|key| key.to_ascii_lowercase())
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != record.blobs.len()
        {
            return Err("a pending blob copy has an unsafe filename component".into());
        }
        let version = loro::VersionVector::decode(&record.version).map_err(|e| e.to_string())?;
        let expected = version.clone();
        let signal = notice.as_ref().map(|(sink, _)| {
            (
                sink.clone(),
                (record.workspace, record.registration.branch_id),
                name,
            )
        });
        if let Some((sink, key, name)) = &signal {
            sink.capture_started(
                *key,
                *name,
                crate::store::recovery::CaptureMeta {
                    document: record.registration.document,
                    manifest: record.registration.kind
                        == koru_store_core::local_pending::LocalPendingResourceKind::Manifest,
                    observed_held: record.registration.observed_held,
                    version: version.clone(),
                    sources: blob_sources.clone(),
                },
            )?;
        }
        let spawn_failure = signal.clone();
        let (send, answer) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("koru-shared-revision".into())
            .spawn(move || {
                let result: Result<Preserved, String> = (|| {
                    let mut fs = fs_factory();
                    let directory = document_dir(
                        root.as_deref(),
                        record.workspace,
                        record.registration.document,
                    )
                    .ok_or_else(|| "no local application-data directory".to_owned())?
                    .join(record.registration.branch_id.to_storage());
                    let frozen = source.0.fork_at(&source.1).map_err(|e| e.to_string())?;
                    // The complete history is intentional: a retained branch
                    // remains recoverable independently of an accepted base.
                    let updates = frozen
                        .export(loro::ExportMode::all_updates())
                        .map_err(|e| e.to_string())?;
                    if frozen.oplog_vv() != expected {
                        return Err(
                            "the frozen revision does not match its recorded frontier".into()
                        );
                    }
                    if record.blobs
                        != blob_sources
                            .iter()
                            .map(|(hash, _)| hash.clone())
                            .collect::<Vec<_>>()
                    {
                        return Err(
                            "every recorded blob requires its original immutable source".into()
                        );
                    }
                    let blobs = blob_sources
                        .into_iter()
                        .map(|(hash, path)| {
                            fs.read_file(&path)
                                .map(|bytes| (hash, bytes))
                                .map_err(|error| error.to_string())
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    let payload_hash = koru_store_core::checksum(&updates);
                    record
                        .writer(
                            &directory,
                            name,
                            &koru_store_core::ids::DocumentId::new().to_storage(),
                            updates,
                            blobs,
                        )
                        .run(fs.as_mut())
                        .map_err(|e| e.to_string())?;
                    // Pinned before recovery hears of this revision, so a
                    // branch that never reached its first send can still be
                    // created after a restart. The first pin wins.
                    if let Some(seed) = seed {
                        let intent = crate::store::seed::intent::Intent::first(
                            record.workspace,
                            record.registration.document,
                            seed.publication,
                            name,
                            record.version.clone(),
                            seed.kind,
                            seed.title,
                            payload_hash,
                        );
                        crate::store::seed::intent::pin(fs.as_mut(), &directory, &intent)?;
                    }
                    let preserved = Preserved {
                        name,
                        record,
                        directory,
                    };
                    if let Some((sink, template)) = notice {
                        sink.offer(crate::store::recovery::Notice {
                            template,
                            preserved: preserved.clone(),
                        });
                    }
                    Ok(preserved)
                })();
                if let Err(why) = &result
                    && let Some((sink, key, name)) = signal
                {
                    sink.capture_failed(key, name, why.clone());
                }
                let _ = send.send(result);
                if let Some(waker) = waker.get() {
                    waker.wake_worker();
                }
            });
        if let Err(error) = spawned {
            let why = error.to_string();
            if let Some((sink, key, name)) = spawn_failure {
                sink.capture_failed(key, name, why.clone());
            }
            return Err(why);
        }
        Ok(Self { version, answer })
    }

    pub fn version(&self) -> &loro::VersionVector {
        &self.version
    }

    /// `None` means still in flight. No filesystem work occurs on this thread.
    pub fn poll(&self) -> Option<Result<Preserved, String>> {
        match self.answer.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err("the revision worker ended without answering".into()))
            }
        }
    }
}
