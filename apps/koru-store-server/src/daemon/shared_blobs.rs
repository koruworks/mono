// SPDX-License-Identifier: MPL-2.0

//! Internal scoped attachment preparation/publication. No HTTP/P2P/Cloud route
//! installs authority, hydrates bytes, grants later references or uploads here.
use super::{StoreWorkerClient, WorkerCommand, WorkerError, map_admission_error};
use koru_store_core::collaboration::{ActivationBasis, ActivationReceipt, SignedGenesis};
use koru_store_core::scoped_content::{Context, Target};
use koru_store_core::shared_blobs::*;
use koru_store_core::{BlobHash, Code, DocumentId, Error, Result, Timestamp};
use std::sync::Arc;

/// Concrete filesystem adapter: SqliteBlobs implements a seek-based range read.
/// A generic BlobStore wrapper could accidentally call its whole-file default.
pub struct SqliteObjects(koru_store_sqlite::blobs::SqliteBlobs);
impl SqliteObjects {
    pub fn new(objects: koru_store_sqlite::blobs::SqliteBlobs) -> Self {
        Self(objects)
    }
}
impl ObjectReader for SqliteObjects {
    fn has(&self, hash: &BlobHash) -> Result<bool> {
        koru_store_core::ports::BlobStore::has(&self.0, hash)
    }
    fn read_range(&self, hash: &BlobHash, offset: u64, length: usize) -> Result<Vec<u8>> {
        koru_store_core::ports::BlobStore::read_range(&self.0, hash, offset, length)
    }
}

pub(super) mod own_copy;
mod reading;
pub(super) use reading::values as shared_reading_values;

pub struct KoruReferences;
impl ReferenceExtractor for KoruReferences {
    fn extract(&self, kind: &str, doc: loro::LoroDoc) -> Result<Vec<String>> {
        if !koru_store_core::bootstrap::is_shared_kind(kind) {
            return Err(Error::bare(Code::ReadOnly));
        }
        if kind == READING_KIND {
            reading::values(doc)?;
            return Ok(Vec::new());
        }
        let references = if kind == koru_core::explore::KIND_SYSTEM {
            koru_core::system::SystemDoc::audit_attachment_document(doc)
        } else {
            koru_core::schema::WorkspaceDoc::audit_attachment_document(doc)
        }
        .map_err(|_| Error::bare(Code::CorruptState))?;
        // Validate original spellings before the shared parser normalizes hex.
        for hash in &references {
            canonical_hash(hash)?;
        }
        let input = koru_blob_sync::referenced::WalkDocument {
            durable: true,
            trashed: false,
            nodes: references
                .into_iter()
                .map(|blob| koru_blob_sync::referenced::WalkNode {
                    blob: Some(blob),
                    mime: None,
                })
                .collect(),
        };
        let result = koru_blob_sync::referenced::document_references(&input);
        if result.unreadable != 0 {
            return Err(Error::bare(Code::CorruptState));
        }
        let hashes: Vec<_> = result.blobs.into_keys().collect();
        for hash in &hashes {
            canonical_hash(hash)?;
        }
        Ok(hashes)
    }
}

/// **The pictures and files this private workspace could not read after
/// sharing**: what the Share panel counts and offers to fetch while the
/// private read still can.
///
/// The references are the ones sharing would seal: the same captured read
/// and the same [`KoruReferences`] extraction, one document per worker turn
/// with the decode and the extraction between turns, as activation does, so
/// a large workspace never holds the Store for the whole walk. A document
/// whose references cannot be read is counted as unread, not as a failure:
/// the count is advice, and sharing makes its own decision.
///
/// Read-only: nothing is fetched, associated or sealed here.
pub(super) async fn absent_files(
    client: &StoreWorkerClient,
    workspace: koru_store_core::WorkspaceId,
) -> Result<koru_store_wire::SharingAbsentFiles> {
    use std::collections::{BTreeMap, BTreeSet};
    let gone = |_| Error::new(Code::StorageFailed, "store worker unavailable");
    let entries = client
        .with_store_async(move |store| {
            if store.has_shared_authority(workspace)? {
                return Err(koru_store_core::shared_local::Refused::Blobs.error());
            }
            store.documents(workspace)
        })
        .await
        .map_err(gone)??;
    // Every listed document and every file's note, each once, with the kind
    // its references are read by: activation's own list.
    let mut kinds: BTreeMap<DocumentId, String> = BTreeMap::new();
    for entry in entries {
        if let Some(note) = entry.note {
            kinds
                .entry(note)
                .or_insert_with(|| koru_core::explore::KIND_NOTE.to_owned());
        }
        kinds.entry(entry.id).or_insert(entry.kind);
    }
    let mut referenced: BTreeSet<String> = BTreeSet::new();
    let mut unread = 0u32;
    for (document, kind) in kinds {
        let captured = match client
            .with_store_async(move |store| store.capture_private_content(workspace, document))
            .await
            .map_err(gone)?
        {
            Ok(captured) => captured,
            // Shared since the walk began: the question no longer applies.
            Err(error) if error.code() == Code::SharedWorkspaceUnsupported => return Err(error),
            Err(_) => {
                unread += 1;
                continue;
            }
        };
        let hashes = tokio::task::spawn_blocking(move || {
            let (_, doc) = captured.decode()?;
            KoruReferences.extract(&kind, doc)
        })
        .await
        .map_err(|_| Error::bare(Code::Internal))?;
        match hashes {
            Ok(hashes) => referenced.extend(hashes),
            Err(_) => unread += 1,
        }
    }
    let hashes: Vec<BlobHash> = referenced
        .iter()
        .filter_map(|hash| BlobHash::parse(hash).ok())
        .collect();
    let count = u32::try_from(hashes.len()).unwrap_or(u32::MAX);
    // Keep metadata reads bounded per Store turn too. Legacy files are not
    // in the object store used by shared reads, so offer to make them
    // available through the panel's separate private fetch.
    let mut absent = Vec::new();
    for batch in hashes.chunks(32) {
        let batch = batch.to_vec();
        absent.extend(
            client
                .with_store_async(move |store| store.absent_private_blobs(workspace, batch))
                .await
                .map_err(gone)??,
        );
    }
    // Even without any hashes, sharing may have committed during extraction.
    if client
        .with_store_async(move |store| store.has_shared_authority(workspace))
        .await
        .map_err(gone)??
    {
        return Err(koru_store_core::shared_local::Refused::Blobs.error());
    }
    Ok(koru_store_wire::SharingAbsentFiles {
        referenced: count,
        absent,
        unread,
    })
}

pub(super) enum Command {
    Begin {
        basis: ActivationBasis,
        request: [u8; 16],
        governance: DocumentId,
        at: Timestamp,
    },
    Capture {
        basis: ActivationBasis,
        resource: DocumentId,
        reading: Option<DocumentId>,
    },
    InitialSources {
        basis: ActivationBasis,
        hashes: Vec<BlobHash>,
    },
    Stage {
        preparation: ActivationPreparation,
        genesis: SignedGenesis,
        at: Timestamp,
    },
    Activate(Arc<SealedActivation>),
    PrepareRead {
        target: Target,
        context: Context,
        hash: BlobHash,
        request: BlobRequest,
    },
    PublishRead {
        prepared: PreparedBlobPublication,
        publish: Box<dyn FnOnce(BlobValue) -> Result<()> + Send>,
    },
    PrepareLocalRead {
        workspace: koru_store_core::WorkspaceId,
        resource: DocumentId,
        hash: BlobHash,
        request: BlobRequest,
    },
    PublishLocalRead {
        prepared: PreparedLocalBlobPublication,
        publish: Box<dyn FnOnce(Result<BlobValue>) -> Result<()> + Send>,
    },
}
pub(super) enum Reply {
    Start(ActivationStart),
    Source(CapturedDocument, Option<CapturedDocument>),
    InitialSources(InitialAttachmentSources, Arc<dyn ObjectReader>),
    StageWork(ActivationWork),
    Activated(ActivationReceipt),
    Read(BlobWork),
    LocalRead(LocalBlobWork),
    Published,
}

pub struct BlobWork {
    prepared: PreparedBlobRead,
    objects: Arc<dyn ObjectReader>,
}
pub struct LocalBlobWork {
    prepared: PreparedLocalBlobRead,
    objects: Arc<dyn ObjectReader>,
}
impl LocalBlobWork {
    async fn read(self) -> Result<PreparedLocalBlobPublication> {
        tokio::task::spawn_blocking(move || {
            self.prepared.read(self.objects.as_ref(), &KoruReferences)
        })
        .await
        .map_err(|_| Error::bare(Code::Internal))
    }
}
/// Host-owned historical verifier plus immutable input. This work is returned
/// from dispatch before full manifest export/signature staging begins.
pub(super) struct ActivationWork {
    preparation: ActivationPreparation,
    genesis: SignedGenesis,
    at: Timestamp,
    authority: Arc<dyn koru_store_core::collaboration::Authority + Send + Sync>,
}
impl ActivationWork {
    async fn stage(self) -> Result<Arc<SealedActivation>> {
        tokio::task::spawn_blocking(move || {
            self.preparation
                .stage(self.genesis, self.authority.as_ref(), self.at)
                .map(Arc::new)
        })
        .await
        .map_err(|_| Error::bare(Code::Internal))?
    }
}
impl BlobWork {
    /// Object I/O runs on a blocking pool, outside the Store worker and all
    /// authority/SQLite fences. Result bytes stay opaque until final publication.
    pub async fn read(self) -> Result<PreparedBlobPublication> {
        tokio::task::spawn_blocking(move || {
            self.prepared.read(self.objects.as_ref(), &KoruReferences)
        })
        .await
        .map_err(|_| Error::bare(Code::Internal))
    }
}

/// **The Store's sealed activation creates governance format 3 only.** A
/// sealed genesis without the invitation marker would be format 2: it carries
/// no binding references, so its history could only ever be verified through
/// the host's published list, never from the unit. The caller selects format
/// 3 with `ActivationPreparation::enable_invitations` and the Owner's
/// reference.
///
/// What can still create format 1 or 2: only Rust callers of store-core's
/// `Store::activate_shared_workspace` (format 1) or of
/// `ActivationPreparation::stage` without invitations (format 2), and no
/// production code calls either. A stored format 1 or 2 unit, of which none
/// exists on any disk, would still load, verified through the host
/// (`Authority::verify_history`).
fn refuse_legacy_governance_format(
    genesis: &koru_store_core::collaboration::SignedGenesis,
) -> Result<()> {
    if genesis.body.issues_invitations() {
        Ok(())
    } else {
        Err(Error::new(
            Code::Forbidden,
            "sealed activation creates governance format 3 only",
        ))
    }
}

pub(super) fn run(state: &koru_store_api::AppState, command: Command) -> Result<Reply> {
    let authority = state
        .collaboration_authority()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    if let Command::Stage {
        preparation,
        genesis,
        at,
    } = command
    {
        refuse_legacy_governance_format(&genesis)?;
        return Ok(Reply::StageWork(ActivationWork {
            preparation,
            genesis,
            at,
            authority,
        }));
    }
    let mut store = state
        .store
        .lock()
        .map_err(|_| Error::bare(Code::Internal))?;
    Ok(match command {
        Command::Begin {
            basis,
            request,
            governance,
            at,
        } => Reply::Start(store.begin_sealed_activation(
            basis,
            request,
            governance,
            authority.as_ref(),
            at,
        )?),
        Command::Capture {
            basis,
            resource,
            reading,
        } => {
            let parent = store.capture_sealed_content(&basis, resource, authority.as_ref())?;
            let reading = reading
                .map(|id| store.capture_sealed_content(&basis, id, authority.as_ref()))
                .transpose()?;
            Reply::Source(parent, reading)
        }
        Command::InitialSources { basis, hashes } => Reply::InitialSources(
            store.capture_initial_attachment_sources(&basis, &hashes, authority.as_ref())?,
            state
                .shared_blob_objects()
                .ok_or_else(|| Error::bare(Code::Forbidden))?,
        ),
        Command::Activate(prepared) => {
            let workspace = prepared.workspace();
            let was_shared = store.has_shared_authority(workspace)?;
            let receipt = store.commit_sealed_activation(&prepared, authority.as_ref())?;
            if !was_shared {
                // No content or authority statement is relayed. Every prior
                // subscriber must rejoin against the Store's current member
                // checks, including windows holding only a foreign document.
                let mut rooms = vec![koru_store_api::rooms::Room::Manifest(workspace)];
                for document in state.rooms.documents() {
                    if store.locate(document).ok().flatten() == Some(workspace) {
                        rooms.push(koru_store_api::rooms::Room::Document(document));
                    }
                }
                suggest_rejoin(state, &rooms);
            }
            Reply::Activated(receipt)
        }
        Command::PrepareRead {
            target,
            context,
            hash,
            request,
        } => {
            let prepared =
                store.prepare_shared_blob(target, context, hash, request, authority.as_ref())?;
            let objects = state
                .shared_blob_objects()
                .ok_or_else(|| Error::bare(Code::Forbidden))?;
            Reply::Read(BlobWork { prepared, objects })
        }
        Command::PublishRead { prepared, publish } => {
            store.publish_shared_blob(prepared, authority.as_ref(), publish)?;
            Reply::Published
        }
        Command::PrepareLocalRead {
            workspace,
            resource,
            hash,
            request,
        } => {
            let objects = state
                .shared_blob_objects()
                .ok_or_else(|| Error::bare(Code::Forbidden))?;
            let prepared = store
                .local_client()
                .prepare_local_shared_blob(workspace, resource, hash, request)?;
            Reply::LocalRead(LocalBlobWork { prepared, objects })
        }
        Command::PublishLocalRead { prepared, publish } => {
            store.publish_local_shared_blob(prepared, publish)?;
            Reply::Published
        }
        Command::Stage { .. } => unreachable!(),
    })
}

impl koru_store_api::routes::workspaces::scoped_blobs::ScopedBlobService for StoreWorkerClient {
    fn read(
        &self,
        workspace: koru_store_core::WorkspaceId,
        resource: DocumentId,
        hash: BlobHash,
        request: BlobRequest,
    ) -> koru_store_api::routes::workspaces::scoped_blobs::ScopedBlobFuture<'_> {
        Box::pin(async move {
            let work = match self
                .blob_command(Command::PrepareLocalRead {
                    workspace,
                    resource,
                    hash,
                    request,
                })
                .await
                .map_err(|_| Error::new(Code::StorageFailed, "scoped blob worker unavailable"))??
            {
                Reply::LocalRead(work) => work,
                _ => return Err(Error::bare(Code::Internal)),
            };
            let prepared = work.read().await?;
            // Reserve exactly one bounded observation slot before the final
            // worker turn. Never await/send a network body under Store guards.
            let (send, receive) = tokio::sync::oneshot::channel();
            let publish = Box::new(move |observation| {
                send.send(observation)
                    .map_err(|_| Error::new(Code::StorageFailed, "scoped blob response closed"))
            });
            match self
                .blob_command(Command::PublishLocalRead { prepared, publish })
                .await
                .map_err(|_| Error::new(Code::StorageFailed, "scoped blob worker unavailable"))??
            {
                Reply::Published => {}
                _ => return Err(Error::bare(Code::Internal)),
            }
            receive
                .await
                .map_err(|_| Error::new(Code::StorageFailed, "scoped blob response closed"))
        })
    }
}

fn suggest_rejoin(state: &koru_store_api::AppState, rooms: &[koru_store_api::rooms::Room]) {
    use loro_protocol::{
        encoding,
        protocol::{CrdtType, ProtocolMessage, RoomErrorCode},
    };
    for room in rooms {
        let notice = ProtocolMessage::RoomError {
            crdt: CrdtType::Loro,
            room_id: room.to_id(),
            code: RoomErrorCode::RejoinSuggested,
            message: "workspace sharing changed; rejoin to refresh".into(),
        };
        if let Ok(frame) = encoding::encode(&notice) {
            state
                .rooms
                .broadcast(room, koru_store_api::rooms::ConnectionId(u64::MAX), frame);
        }
    }
}

impl StoreWorkerClient {
    async fn blob_command(
        &self,
        command: Command,
    ) -> std::result::Result<Result<Reply>, WorkerError> {
        let (reply, response) = tokio::sync::oneshot::channel();
        self.requests
            .try_send(WorkerCommand::SharedBlobs { command, reply })
            .map_err(map_admission_error)?;
        response.await.map_err(|_| WorkerError::Stopped)
    }
    pub async fn prepare_sealed_activation(
        &self,
        basis: ActivationBasis,
        request: [u8; 16],
        governance: DocumentId,
        at: Timestamp,
    ) -> std::result::Result<Result<ActivationPreparation>, WorkerError> {
        let start = match self
            .blob_command(Command::Begin {
                basis,
                request,
                governance,
                at,
            })
            .await?
        {
            Ok(Reply::Start(start)) => start,
            Err(error) => return Ok(Err(error)),
            _ => return Ok(Err(Error::bare(Code::Internal))),
        };
        let mut preparation = match tokio::task::spawn_blocking(move || start.decode()).await {
            Ok(Ok(value)) => value,
            Ok(Err(error)) => return Ok(Err(error)),
            Err(_) => return Ok(Err(Error::bare(Code::Internal))),
        };
        while let Some(resource) = preparation.next_resource() {
            let (source, private_reading) = match self
                .blob_command(Command::Capture {
                    basis: preparation.basis().clone(),
                    resource,
                    reading: preparation.reading_for(resource),
                })
                .await?
            {
                Ok(Reply::Source(parent, reading)) => (parent, reading),
                Err(error) => return Ok(Err(error)),
                _ => return Ok(Err(Error::bare(Code::Internal))),
            };
            preparation = match tokio::task::spawn_blocking(move || {
                if let Some(private_reading) = private_reading {
                    preparation.extract_with_reading(
                        source,
                        private_reading,
                        &KoruReferences,
                        &reading::KoruReadingSanitizer,
                    )?;
                } else {
                    preparation.extract(source, &KoruReferences)?;
                }
                Ok(preparation)
            })
            .await
            {
                Ok(Ok(value)) => value,
                Ok(Err(error)) => return Ok(Err(error)),
                Err(_) => return Ok(Err(Error::bare(Code::Internal))),
            };
        }
        let hashes = match preparation.initial_hashes() {
            Ok(hashes) => hashes,
            Err(error) => return Ok(Err(error)),
        };
        for batch in hashes.chunks(32) {
            let (sources, objects) = match self
                .blob_command(Command::InitialSources {
                    basis: preparation.basis().clone(),
                    hashes: batch.to_vec(),
                })
                .await?
            {
                Ok(Reply::InitialSources(sources, objects)) => (sources, objects),
                Err(error) => return Ok(Err(error)),
                _ => return Ok(Err(Error::bare(Code::Internal))),
            };
            preparation = match tokio::task::spawn_blocking(move || {
                preparation.verify_initial_sources(sources, objects.as_ref())?;
                Ok(preparation)
            })
            .await
            {
                Ok(Ok(preparation)) => preparation,
                Ok(Err(error)) => return Ok(Err(error)),
                Err(_) => return Ok(Err(Error::bare(Code::Internal))),
            };
        }
        Ok(Ok(preparation))
    }
    pub async fn stage_sealed_activation(
        &self,
        preparation: ActivationPreparation,
        genesis: SignedGenesis,
        at: Timestamp,
    ) -> std::result::Result<Result<Arc<SealedActivation>>, WorkerError> {
        Ok(
            match self
                .blob_command(Command::Stage {
                    preparation,
                    genesis,
                    at,
                })
                .await?
            {
                Ok(Reply::StageWork(work)) => work.stage().await,
                Err(error) => Err(error),
                _ => Err(Error::bare(Code::Internal)),
            },
        )
    }
    pub async fn activate_sealed(
        &self,
        prepared: Arc<SealedActivation>,
    ) -> std::result::Result<Result<ActivationReceipt>, WorkerError> {
        Ok(
            match self.blob_command(Command::Activate(prepared)).await? {
                Ok(Reply::Activated(value)) => Ok(value),
                Err(error) => Err(error),
                _ => Err(Error::bare(Code::Internal)),
            },
        )
    }
    pub async fn prepare_shared_blob(
        &self,
        target: Target,
        context: Context,
        hash: BlobHash,
        request: BlobRequest,
    ) -> std::result::Result<Result<BlobWork>, WorkerError> {
        Ok(
            match self
                .blob_command(Command::PrepareRead {
                    target,
                    context,
                    hash,
                    request,
                })
                .await?
            {
                Ok(Reply::Read(value)) => Ok(value),
                Err(error) => Err(error),
                _ => Err(Error::bare(Code::Internal)),
            },
        )
    }
    pub async fn publish_prepared_blob(
        &self,
        prepared: PreparedBlobPublication,
        publish: impl FnOnce(BlobValue) -> Result<()> + Send + 'static,
    ) -> std::result::Result<Result<()>, WorkerError> {
        Ok(
            match self
                .blob_command(Command::PublishRead {
                    prepared,
                    publish: Box::new(publish),
                })
                .await?
            {
                Ok(Reply::Published) => Ok(()),
                Err(error) => Err(error),
                _ => Err(Error::bare(Code::Internal)),
            },
        )
    }
}

#[cfg(test)]
mod tests;
