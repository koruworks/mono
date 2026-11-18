// SPDX-License-Identifier: MPL-2.0

//! Actual Koru extraction, bounded worker and SQLite. Object bytes are memory
//! only; the trusted binding anchor is an explicit fixture, not a provider.
use super::*;
use koru_store_api::AppState;
use koru_store_core::collaboration::*;
use koru_store_core::ports::{BlobStore, CompletedBlobUpload, PendingBlobUpload, UpdateOrigin};
use koru_store_core::scoped_content::*;
use koru_store_core::service::Backend;
use koru_store_core::{Locale, WorkspaceId};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use std::collections::BTreeMap;
use std::sync::{
    Mutex, RwLock,
    atomic::{AtomicUsize, Ordering},
};
mod local_consumer;

#[derive(Default)]
struct MemoryBlobStore {
    bytes: Mutex<BTreeMap<String, Vec<u8>>>,
    calls: AtomicUsize,
    ranges: Mutex<Vec<(u64, usize)>>,
    failure: AtomicUsize,
    after_observation: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}
impl MemoryBlobStore {
    fn insert(&self, bytes: &[u8]) -> BlobHash {
        let hash = BlobHash::parse(&format!("b3:{}", blake3::hash(bytes).to_hex())).unwrap();
        self.bytes
            .lock()
            .unwrap()
            .insert(hash.to_string(), bytes.to_vec());
        hash
    }
}
impl BlobStore for MemoryBlobStore {
    fn begin(&self) -> Result<Box<dyn PendingBlobUpload>> {
        Err(Error::bare(Code::Forbidden))
    }
    fn get(&self, _: &BlobHash) -> Result<Vec<u8>> {
        panic!("bounded worker must never use whole-file get")
    }
    fn has(&self, hash: &BlobHash) -> Result<bool> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let result = if self.failure.load(Ordering::SeqCst) == 1 {
            Err(Error::bare(Code::StorageFailed))
        } else {
            Ok(self.bytes.lock().unwrap().contains_key(hash.as_str()))
        };
        if let Some(after) = self.after_observation.lock().unwrap().take() {
            after();
        }
        result
    }
    fn read_range(&self, hash: &BlobHash, offset: u64, length: usize) -> Result<Vec<u8>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.failure.load(Ordering::SeqCst) == 2 {
            return Err(Error::bare(Code::StorageFailed));
        }
        self.ranges.lock().unwrap().push((offset, length));
        assert!(length <= MAX_RANGE);
        let held = self.bytes.lock().unwrap();
        let bytes = held
            .get(hash.as_str())
            .ok_or_else(|| Error::bare(Code::BlobNotFound))?;
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(bytes.len());
        let end = start.saturating_add(length).min(bytes.len());
        Ok(bytes[start..end].to_vec())
    }
    fn verify(&self, _: &BlobHash) -> Result<bool> {
        panic!("no implicit full-file verify per range")
    }
    fn release(&self, hash: &BlobHash) -> Result<()> {
        self.bytes.lock().unwrap().remove(hash.as_str());
        Ok(())
    }
    fn quarantine(&self, _: &BlobHash) -> Result<String> {
        Err(Error::bare(Code::Forbidden))
    }
}
impl ObjectReader for MemoryBlobStore {
    fn has(&self, hash: &BlobHash) -> Result<bool> {
        BlobStore::has(self, hash)
    }
    fn read_range(&self, hash: &BlobHash, offset: u64, length: usize) -> Result<Vec<u8>> {
        BlobStore::read_range(self, hash, offset, length)
    }
}

// Private transfer genuinely checks/copies associations through its ordinary
// Store path. Supply memory objects only in this test-owned setup composition,
// then reopen the same held SQLite repositories as the fixed worker Store.
struct SetupObjects(Arc<MemoryBlobStore>);
impl BlobStore for SetupObjects {
    fn begin(&self) -> Result<Box<dyn PendingBlobUpload>> {
        BlobStore::begin(self.0.as_ref())
    }
    fn get(&self, h: &BlobHash) -> Result<Vec<u8>> {
        BlobStore::get(self.0.as_ref(), h)
    }
    fn has(&self, h: &BlobHash) -> Result<bool> {
        BlobStore::has(self.0.as_ref(), h)
    }
    fn read_range(&self, h: &BlobHash, o: u64, n: usize) -> Result<Vec<u8>> {
        BlobStore::read_range(self.0.as_ref(), h, o, n)
    }
    fn verify(&self, h: &BlobHash) -> Result<bool> {
        BlobStore::verify(self.0.as_ref(), h)
    }
    fn release(&self, h: &BlobHash) -> Result<()> {
        BlobStore::release(self.0.as_ref(), h)
    }
    fn quarantine(&self, h: &BlobHash) -> Result<String> {
        BlobStore::quarantine(self.0.as_ref(), h)
    }
}
struct SetupBackend<'a> {
    sql: &'a SqliteBackend,
    objects: Arc<MemoryBlobStore>,
    legacy: Option<(BlobHash, Vec<u8>)>,
}
impl Backend for SetupBackend<'_> {
    type Workspace = koru_store_sqlite::SqliteWorkspace;
    type Blobs = SetupObjects;
    fn open_workspace(&self, id: WorkspaceId) -> Result<Self::Workspace> {
        self.sql.open_workspace(id)
    }
    fn create_workspace(&self, id: WorkspaceId) -> Result<Self::Workspace> {
        self.sql.create_workspace(id)
    }
    fn delete_workspace(&self, _: WorkspaceId) -> Result<()> {
        panic!("no physical delete in fixture")
    }
    fn objects(&self) -> Result<Self::Blobs> {
        Ok(SetupObjects(self.objects.clone()))
    }
    fn promote_legacy_object(
        &self,
        _: WorkspaceId,
        hash: &BlobHash,
    ) -> Result<koru_store_core::ports::LegacyPromotion> {
        use koru_store_core::ports::LegacyPromotion;
        if let Some((candidate, bytes)) = &self.legacy
            && candidate == hash
        {
            assert_eq!(self.objects.insert(bytes), *hash);
            Ok(LegacyPromotion::Installed)
        } else {
            Ok(LegacyPromotion::NoCandidate)
        }
    }
}
struct Evidence {
    workspace: WorkspaceId,
    actor: Actor,
    key: koru_device::DevicePublicKey,
    current: RwLock<bool>,
    /// Further members' devices a test registers.
    members: RwLock<Vec<(Actor, koru_device::DevicePublicKey)>>,
}
impl koru_device::collaboration::TrustedBindings for Evidence {
    fn historical_key(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
    ) -> Result<koru_device::DevicePublicKey> {
        if workspace != self.workspace {
            return Err(Error::bare(Code::Forbidden));
        }
        if actor == &self.actor {
            return Ok(self.key);
        }
        self.members
            .read()
            .unwrap()
            .iter()
            .find(|(member, _)| member == actor)
            .map(|(_, key)| *key)
            .ok_or_else(|| Error::bare(Code::Forbidden))
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()> {
        if !*self.current.read().unwrap() {
            return Err(Error::bare(Code::Forbidden));
        }
        self.historical_key(workspace, actor).map(|_| ())
    }
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
        koru_device::collaboration::TrustedBindings::check_current(
            self,
            basis.workspace,
            &basis.actor,
        )
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let current = self.current.read().unwrap();
        if !*current {
            return Err(Error::bare(Code::Forbidden));
        }
        self.historical_key(workspace, actor)?;
        effect()
    }
}
impl Authority for Evidence {
    fn verify_history(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        message: &[u8],
        signature: &[u8],
    ) -> Result<()> {
        koru_device::collaboration::Verifier { bindings: self }
            .verify_history(workspace, actor, message, signature)
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()> {
        koru_device::collaboration::TrustedBindings::check_current(self, workspace, actor)
    }
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
        koru_device::collaboration::TrustedBindings::check_activation(self, basis)
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        koru_device::collaboration::TrustedBindings::with_current(self, workspace, actor, effect)
    }
}
/// `profile`'s zero-edge origin reference on `device` under `key`: what a
/// governance format 3 membership pins.
fn origin(
    profile: koru_store_core::ProfileId,
    device: [u8; 16],
    key: &koru_device::DeviceSigningKey,
) -> koru_store_core::profile_units::binding::BindingReference {
    let identity = koru_store_core::profile_units::binding::DeviceIdentity {
        device,
        public_key: *key.public_key().as_bytes(),
        endpoint: [device[0]; 32],
    };
    koru_store_core::profile_units::binding::BindingReference::device_chain(
        profile,
        identity,
        identity,
        vec![],
    )
    .unwrap()
}
fn at() -> Timestamp {
    Timestamp::from_millis(1000)
}
struct Fixture {
    state: Arc<AppState>,
    client: StoreWorkerClient,
    worker: tokio::task::JoinHandle<()>,
    objects: Arc<MemoryBlobStore>,
    authority: Arc<Evidence>,
    key: koru_device::DeviceSigningKey,
    /// The Owner's reference, which the format 3 genesis pins.
    owner_reference: koru_store_core::profile_units::binding::BindingReference,
    basis: ActivationBasis,
    document: DocumentId,
    empty: DocumentId,
    trashed: DocumentId,
    note: DocumentId,
    file: DocumentId,
    sibling: WorkspaceId,
    moved: DocumentId,
    hash: BlobHash,
    private_hash: BlobHash,
    page: koru_core::schema::WorkspaceDoc,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.worker.abort();
    }
}
fn write<B: Backend>(
    store: &mut koru_store_core::service::Store<SqliteCatalog, B>,
    workspace: WorkspaceId,
    id: DocumentId,
    doc: &koru_core::schema::WorkspaceDoc,
) {
    store
        .apply_update(
            workspace,
            id,
            doc.doc().export(loro::ExportMode::all_updates()).unwrap(),
            at(),
            UpdateOrigin::Store,
        )
        .unwrap();
    store.flush(workspace, id, at()).unwrap();
}
fn image_page(hash: &BlobHash, bin: bool) -> koru_core::schema::WorkspaceDoc {
    use koru_core::{
        node::{BlobHash as AppHash, Node},
        schema::{Parent, WorkspaceDoc},
    };
    let mut doc = WorkspaceDoc::create(koru_core::ids::WorkspaceId::new(), "Page").unwrap();
    let mut node = Node::image(AppHash(hash.to_string()), "image/png", None, None).unwrap();
    if let koru_core::node::Content::Blob { attrs, .. } = &mut node.content {
        attrs.push(koru_core::node::Attr::new(
            "label",
            koru_core::node::AttrValue::Text("Picture".into()),
        ));
    }
    let id = doc.insert(Parent::Root, node).unwrap();
    if bin {
        doc.trash(id, 1, None).unwrap();
    }
    doc
}
fn fixture() -> Fixture {
    let objects = Arc::new(MemoryBlobStore::default());
    let hash = objects.insert(b"initial attachment");
    let private_hash = objects.insert(b"private retained attachment");
    let catalog_name = koru_sqlite::MemoryName::fresh("shared-blob-worker");
    let catalog = SqliteCatalog::in_named_memory(&catalog_name).unwrap();
    let backend = SqliteBackend::in_memory();
    let mut store = koru_store_core::service::Store::open(
        SqliteCatalog::in_named_memory(&catalog_name).unwrap(),
        SetupBackend {
            sql: &backend,
            objects: objects.clone(),
            legacy: None,
        },
    )
    .unwrap();
    let profile = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap();
    let workspace = store.create_workspace(profile.id, "A", at()).unwrap().id;
    let sibling = store.create_workspace(profile.id, "B", at()).unwrap().id;
    let document = store
        .create_document(workspace, "Page", "page", None, None, at())
        .unwrap()
        .0;
    let empty = store
        .create_document(workspace, "Empty", "page", None, None, at())
        .unwrap()
        .0;
    let trashed = store
        .create_document(workspace, "Trash", "page", None, None, at())
        .unwrap()
        .0;
    let file = store
        .create_document(workspace, "File", "file", None, None, at())
        .unwrap()
        .0;
    let note = store.ensure_file_note(workspace, file, at()).unwrap().id;
    let moved = store
        .create_document(workspace, "Moved private", "page", None, None, at())
        .unwrap()
        .0;
    let page = image_page(&hash, false);
    write(&mut store, workspace, document, &page);
    write(&mut store, workspace, trashed, &image_page(&hash, true));
    write(&mut store, workspace, note, &image_page(&hash, false));
    write(
        &mut store,
        workspace,
        moved,
        &image_page(&private_hash, false),
    );
    for (value, name, size) in [
        (&hash, "initial.png", b"initial attachment".len() as u64),
        (
            &private_hash,
            "secret.txt",
            b"private retained attachment".len() as u64,
        ),
    ] {
        store
            .finish_blob_upload(
                workspace,
                CompletedBlobUpload {
                    hash: value.clone(),
                    size,
                },
                "private/mime",
                Some(name),
                at(),
                Some("private-device"),
            )
            .unwrap();
    }
    store
        .trash_document_entry(workspace, trashed, at(), None)
        .unwrap();
    store
        .transfer_documents(workspace, sibling, moved, None, 0, at())
        .unwrap();
    // The actual move retains source metadata and copies unrelated rows too.
    assert_eq!(
        store
            .blob(workspace, &private_hash)
            .unwrap()
            .filename
            .as_deref(),
        Some("secret.txt")
    );
    assert_eq!(
        store.blob(sibling, &hash).unwrap().filename.as_deref(),
        Some("initial.png")
    );
    drop(store);
    let store = koru_store_core::service::Store::open(catalog, backend).unwrap();
    objects.calls.store(0, Ordering::SeqCst);
    let key = koru_device::DeviceSigningKey::from_secret_bytes([7; 32]);
    let owner_reference = origin(profile.id, [2; 16], &key);
    let actor = Actor {
        profile: profile.id,
        device: [2; 16],
        binding: owner_reference.id().unwrap(),
    };
    let basis = ActivationBasis {
        workspace,
        actor: actor.clone(),
        authority_id: [4; 32],
    };
    let authority = Arc::new(Evidence {
        workspace,
        actor,
        key: key.public_key(),
        current: RwLock::new(true),
        members: RwLock::new(Vec::new()),
    });
    let state = Arc::new(AppState::new(store, "memory".into(), "test".into(), 1));
    assert!(state.set_collaboration_authority(authority.clone()));
    assert!(state.set_shared_blob_objects(objects.clone()));
    let (requests, receiver) = tokio::sync::mpsc::channel(16);
    let client = StoreWorkerClient { requests };
    let worker = tokio::spawn(crate::daemon::dispatch::serve(receiver, state.clone()));
    Fixture {
        state,
        client,
        worker,
        objects,
        authority,
        key,
        owner_reference,
        basis,
        document,
        empty,
        trashed,
        note,
        file,
        sibling,
        moved,
        hash,
        private_hash,
        page,
    }
}
async fn activate(f: &Fixture) -> (ActivationReceipt, Arc<SealedActivation>) {
    let mut preparation = f
        .client
        .prepare_sealed_activation(f.basis.clone(), [5; 16], DocumentId::new(), at())
        .await
        .unwrap()
        .unwrap();
    preparation
        .enable_invitations(f.owner_reference.clone())
        .unwrap();
    let body = preparation.signing_body().unwrap();
    let genesis =
        koru_device::collaboration::sign_genesis(body, &f.key, f.authority.as_ref()).unwrap();
    let staged = f
        .client
        .stage_sealed_activation(preparation, genesis, at())
        .await
        .unwrap()
        .unwrap();
    let receipt = f
        .client
        .activate_sealed(staged.clone())
        .await
        .unwrap()
        .unwrap();
    (receipt, staged)
}
fn context(f: &Fixture, receipt: &ActivationReceipt, resource: DocumentId) -> Context {
    let target = Target {
        workspace: f.basis.workspace,
        resource,
        genesis: receipt.genesis_id,
    };
    Context {
        target,
        actor: f.basis.actor.clone(),
        generation: Generation::Initial,
        ceiling: Ceiling::Read,
        carrier: Carrier::Store {},
        fence: AccessFence::default(),
    }
}
async fn read(
    f: &Fixture,
    context: Context,
    hash: BlobHash,
    request: BlobRequest,
) -> Result<BlobValue> {
    let work = match f
        .client
        .prepare_shared_blob(context.target, context, hash, request)
        .await
        .unwrap()
    {
        Ok(value) => value,
        Err(error) => return Err(error),
    };
    let prepared = work.read().await?;
    let value = Arc::new(Mutex::new(None));
    let output = value.clone();
    f.client
        .publish_prepared_blob(prepared, move |result| {
            *output.lock().unwrap() = Some(result);
            Ok(())
        })
        .await
        .unwrap()?;
    let result = value.lock().unwrap().take().unwrap();
    Ok(result)
}

#[tokio::test]
async fn real_worker_extracts_current_trash_bin_notes_and_reads_only_initial_eligible_hashes() {
    let f = fixture();
    let (receipt, staged) = activate(&f).await;
    assert_eq!(
        receipt
            .genesis
            .body
            .initial_attachments
            .as_ref()
            .unwrap()
            .resources,
        5
    );
    assert_eq!(
        f.client.activate_sealed(staged).await.unwrap().unwrap(),
        receipt
    );
    let size = b"initial attachment".len();
    assert_eq!(
        std::mem::take(&mut *f.objects.ranges.lock().unwrap()),
        [(0, size), (size as u64, 1)],
        "one complete initial verification for all three references",
    );
    for document in [f.document, f.trashed, f.note] {
        assert_eq!(
            read(
                &f,
                context(&f, &receipt, document),
                f.hash.clone(),
                BlobRequest::Range {
                    offset: 2,
                    length: 5
                }
            )
            .await
            .unwrap(),
            BlobValue::Range {
                hash: f.hash.clone(),
                offset: 2,
                bytes: Some(b"itial".to_vec())
            }
        );
    }
    assert!(
        read(
            &f,
            context(&f, &receipt, f.empty),
            f.hash.clone(),
            BlobRequest::Presence
        )
        .await
        .is_err()
    );
    assert!(
        f.objects
            .ranges
            .lock()
            .unwrap()
            .iter()
            .all(|value| *value == (2, 5))
    );
    let store = &mut *f.state.store.lock().unwrap();
    assert_eq!(
        store
            .blob(f.sibling, &f.private_hash)
            .unwrap()
            .filename
            .as_deref(),
        Some("secret.txt")
    );
    assert!(
        store.snapshot(f.sibling, f.moved).is_ok(),
        "unrelated private path remains available"
    );
}

#[test]
fn application_reference_dispatch_is_closed_and_rejects_mislabeled_system_markers() {
    use koru_core::explore::*;
    for kind in [
        KIND_DOCUMENT,
        KIND_FILE,
        KIND_NOTE,
        KIND_CANVAS,
        KIND_TASK_LIST,
    ] {
        assert!(
            KoruReferences
                .extract(kind, loro::LoroDoc::new())
                .unwrap()
                .is_empty()
        );
    }
    for kind in [
        "koru-run",
        "koru-schedule",
        "koru-social-post",
        "koru-social-channel",
        "future",
        "",
    ] {
        assert_eq!(
            KoruReferences
                .extract(kind, loro::LoroDoc::new())
                .unwrap_err()
                .code(),
            Code::ReadOnly
        );
    }
    for version in [1, 2] {
        for kind in [KIND_DOCUMENT, KIND_SYSTEM] {
            // LoroDoc::clone shares state; the consuming node audit adopts its
            // owned input and can register handles. Each route gets its own doc.
            let doc = loro::LoroDoc::new();
            doc.get_map("meta")
                .insert("system_schema_version", version)
                .unwrap();
            assert_eq!(
                KoruReferences.extract(kind, doc).is_ok(),
                kind == KIND_SYSTEM && version == 1
            );
        }
    }
}

/// The Store's shared table (the kinds a Join audits and a local client of a
/// shared workspace is served) is exactly this auditor's dispatch: every kind
/// in it reaches an audit, every kind outside it is refused at sharing.
#[test]
fn the_stores_shared_table_is_the_auditors_dispatch() {
    use koru_core::explore::*;
    use koru_store_core::bootstrap::SHARED_KINDS;
    assert_eq!(
        SHARED_KINDS,
        [
            KIND_SYSTEM,
            KIND_DOCUMENT,
            KIND_FILE,
            KIND_NOTE,
            KIND_CANVAS,
            KIND_TASK_LIST
        ]
    );
    for kind in SHARED_KINDS {
        if let Err(error) = KoruReferences.extract(kind, loro::LoroDoc::new()) {
            assert_ne!(error.code(), Code::ReadOnly, "{kind} is not audited");
        }
    }
    for kind in [
        KIND_RUN,
        KIND_SCHEDULE,
        KIND_SOCIAL_POST,
        KIND_SOCIAL_CHANNEL,
        KIND_READING,
    ] {
        assert!(!koru_store_core::bootstrap::is_shared_kind(kind));
    }
}

#[tokio::test]
async fn populated_system_activates_but_document_links_never_grant_blob_access() {
    use koru_core::{ids::PageKey, system::SystemDoc};
    let f = fixture();
    let mut system = SystemDoc::create().unwrap();
    let list = system
        .create_list_under(None, "Files", Some("blob:literal-color"), 1)
        .unwrap()
        .id();
    let page = PageKey::List(list);
    system.add_page_generation(page, 0).unwrap();
    system
        .set_page_override(page, 0, Some("blob:literal-title"))
        .unwrap();
    system.add_page_generation(page, 1).unwrap();
    system.create_tag("Topic", Some("red"), 1).unwrap();
    system.add_dictionary_word("opaque", "word").unwrap();
    for id in [f.file, f.moved, DocumentId::new()] {
        system
            .attach_to_page(
                page,
                koru_core::ids::DocumentId::parse(&id.to_storage()).unwrap(),
                1,
            )
            .unwrap();
    }
    let system_id = {
        let mut store = f.state.store.lock().unwrap();
        let id = store
            .create_document(
                f.basis.workspace,
                "System",
                koru_core::explore::KIND_SYSTEM,
                None,
                None,
                at(),
            )
            .unwrap()
            .0;
        store
            .apply_update(
                f.basis.workspace,
                id,
                system.export_all_updates().unwrap(),
                at(),
                UpdateOrigin::Store,
            )
            .unwrap();
        store.flush(f.basis.workspace, id, at()).unwrap();
        write(
            &mut *store,
            f.basis.workspace,
            f.file,
            &image_page(&f.hash, false),
        );
        id
    };
    let (receipt, _) = activate(&f).await;
    assert_eq!(
        receipt
            .genesis
            .body
            .initial_attachments
            .as_ref()
            .unwrap()
            .resources,
        6
    );
    let before = f.objects.calls.load(Ordering::SeqCst);
    for (resource, hash) in [
        (system_id, f.hash.clone()),
        (system_id, f.private_hash.clone()),
        (f.file, f.private_hash.clone()),
        (f.moved, f.private_hash.clone()),
    ] {
        assert!(
            read(
                &f,
                context(&f, &receipt, resource),
                hash,
                BlobRequest::Presence
            )
            .await
            .is_err()
        );
    }
    assert_eq!(
        f.objects.calls.load(Ordering::SeqCst),
        before,
        "links confer no object-reader call"
    );
    assert!(
        read(
            &f,
            context(&f, &receipt, f.file),
            f.hash.clone(),
            BlobRequest::Presence
        )
        .await
        .is_ok()
    );
    assert!(
        f.objects.calls.load(Ordering::SeqCst) > before,
        "owned file has its independently extracted grant"
    );
}

fn change_manifest_field(f: &Fixture, document: DocumentId, field: &str, value: &str) {
    let mut store = f.state.store.lock().unwrap();
    let manifest = store.manifest_id(f.basis.workspace).unwrap();
    let doc = loro::LoroDoc::new();
    doc.import(&store.snapshot(f.basis.workspace, manifest).unwrap())
        .unwrap();
    let before = doc.oplog_vv();
    let tree = doc.get_tree("documents");
    let mut found = false;
    for id in tree.children(loro::TreeParentId::Root).unwrap() {
        let meta = tree.get_meta(id).unwrap();
        if matches!(meta.get("doc_id"), Some(loro::ValueOrContainer::Value(loro::LoroValue::String(id))) if id.as_str() == document.to_storage())
        {
            meta.insert(field, value).unwrap();
            found = true;
        }
    }
    assert!(found);
    doc.commit();
    store
        .apply_update(
            f.basis.workspace,
            manifest,
            doc.export(loro::ExportMode::updates(&before)).unwrap(),
            at(),
            UpdateOrigin::Store,
        )
        .unwrap();
    store.flush(f.basis.workspace, manifest, at()).unwrap();
}

fn manifest_head(f: &Fixture) -> loro::VersionVector {
    let mut store = f.state.store.lock().unwrap();
    let manifest = store.manifest_id(f.basis.workspace).unwrap();
    let doc = loro::LoroDoc::new();
    doc.import(&store.snapshot(f.basis.workspace, manifest).unwrap())
        .unwrap();
    doc.oplog_vv()
}

#[tokio::test]
async fn conflicting_note_kind_and_mislabeled_or_future_system_refuse_without_authority_writes() {
    for case in 0..4 {
        let f = fixture();
        if case == 0 {
            change_manifest_field(&f, f.file, "note_doc", &f.document.to_storage());
        } else {
            let mut store = f.state.store.lock().unwrap();
            let kind = if case == 1 { "page" } else { "koru-system" };
            let id = store
                .create_document(f.basis.workspace, "System", kind, None, None, at())
                .unwrap()
                .0;
            let doc = loro::LoroDoc::new();
            doc.get_map("meta")
                .insert("system_schema_version", if case == 2 { 2 } else { 1 })
                .unwrap();
            if case == 3 {
                doc.get_map("future-root")
                    .insert("blob", f.hash.as_str())
                    .unwrap();
            }
            doc.commit();
            store
                .apply_update(
                    f.basis.workspace,
                    id,
                    doc.export(loro::ExportMode::all_updates()).unwrap(),
                    at(),
                    UpdateOrigin::Store,
                )
                .unwrap();
            store.flush(f.basis.workspace, id, at()).unwrap();
        }
        let before = manifest_head(&f);
        assert!(
            f.client
                .prepare_sealed_activation(f.basis.clone(), [5; 16], DocumentId::new(), at())
                .await
                .unwrap()
                .is_err()
        );
        assert_eq!(manifest_head(&f), before);
        assert!(
            !f.state
                .store
                .lock()
                .unwrap()
                .has_shared_authority(f.basis.workspace)
                .unwrap()
        );
        assert_eq!(f.objects.calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn a_manifest_kind_change_after_extraction_invalidates_the_signed_cut() {
    let f = fixture();
    let mut preparation = f
        .client
        .prepare_sealed_activation(f.basis.clone(), [5; 16], DocumentId::new(), at())
        .await
        .unwrap()
        .unwrap();
    preparation
        .enable_invitations(f.owner_reference.clone())
        .unwrap();
    let genesis = koru_device::collaboration::sign_genesis(
        preparation.signing_body().unwrap(),
        &f.key,
        f.authority.as_ref(),
    )
    .unwrap();
    let staged = f
        .client
        .stage_sealed_activation(preparation, genesis, at())
        .await
        .unwrap()
        .unwrap();
    // Both kinds support this document, so only the captured manifest CAS can
    // prevent an old format interpretation from authorizing the changed cut.
    change_manifest_field(&f, f.document, "kind", "canvas");
    let before = manifest_head(&f);
    assert!(f.client.activate_sealed(staged).await.unwrap().is_err());
    assert_eq!(manifest_head(&f), before);
    assert!(
        !f.state
            .store
            .lock()
            .unwrap()
            .has_shared_authority(f.basis.workspace)
            .unwrap()
    );
}

#[tokio::test]
async fn a_system_content_change_after_extraction_invalidates_the_signed_cut() {
    let f = fixture();
    let mut system = koru_core::system::SystemDoc::create().unwrap();
    let id = {
        let mut store = f.state.store.lock().unwrap();
        let id = store
            .create_document(f.basis.workspace, "System", "koru-system", None, None, at())
            .unwrap()
            .0;
        store
            .apply_update(
                f.basis.workspace,
                id,
                system.export_all_updates().unwrap(),
                at(),
                UpdateOrigin::Store,
            )
            .unwrap();
        store.flush(f.basis.workspace, id, at()).unwrap();
        id
    };
    let mut preparation = f
        .client
        .prepare_sealed_activation(f.basis.clone(), [5; 16], DocumentId::new(), at())
        .await
        .unwrap()
        .unwrap();
    preparation
        .enable_invitations(f.owner_reference.clone())
        .unwrap();
    let genesis = koru_device::collaboration::sign_genesis(
        preparation.signing_body().unwrap(),
        &f.key,
        f.authority.as_ref(),
    )
    .unwrap();
    let staged = f
        .client
        .stage_sealed_activation(preparation, genesis, at())
        .await
        .unwrap()
        .unwrap();
    system.add_dictionary_word("en", "later").unwrap();
    {
        let mut store = f.state.store.lock().unwrap();
        store
            .apply_update(
                f.basis.workspace,
                id,
                system.export_all_updates().unwrap(),
                at(),
                UpdateOrigin::Store,
            )
            .unwrap();
        store.flush(f.basis.workspace, id, at()).unwrap();
    }
    let before = manifest_head(&f);
    assert!(f.client.activate_sealed(staged).await.unwrap().is_err());
    assert_eq!(manifest_head(&f), before);
    assert!(
        !f.state
            .store
            .lock()
            .unwrap()
            .has_shared_authority(f.basis.workspace)
            .unwrap()
    );
}

#[tokio::test]
async fn retained_private_hash_cannot_be_laundered_by_new_shared_references_or_legacy_adapters() {
    let mut f = fixture();
    let (receipt, _) = activate(&f).await;
    let before = f.objects.calls.load(Ordering::SeqCst);
    assert!(
        read(
            &f,
            context(&f, &receipt, f.document),
            f.private_hash.clone(),
            BlobRequest::Presence
        )
        .await
        .is_err()
    );
    use koru_core::{
        node::{BlobHash as AppHash, Node},
        schema::Parent,
    };
    f.page
        .insert(
            Parent::Root,
            Node::image(AppHash(f.private_hash.to_string()), "image/png", None, None).unwrap(),
        )
        .unwrap();
    let mut writer = context(&f, &receipt, f.document);
    writer.ceiling = Ceiling::Write;
    f.client
        .commit_shared_content(
            writer.target,
            writer,
            ContentBatch {
                frames: vec![
                    f.page
                        .doc()
                        .export(loro::ExportMode::all_updates())
                        .unwrap(),
                ],
                reported_author: None,
            },
            at(),
        )
        .await
        .unwrap()
        .unwrap();
    for request in [
        BlobRequest::Presence,
        BlobRequest::Range {
            offset: 0,
            length: MAX_RANGE,
        },
    ] {
        assert!(
            read(
                &f,
                context(&f, &receipt, f.document),
                f.private_hash.clone(),
                request
            )
            .await
            .is_err()
        );
    }
    assert_eq!(
        f.objects.calls.load(Ordering::SeqCst),
        before,
        "no has/read/verify for an ineligible hash"
    );
    assert_eq!(
        f.objects.bytes.lock().unwrap()[f.private_hash.as_str()],
        b"private retained attachment"
    );
    let store = &mut *f.state.store.lock().unwrap();
    let w = f.basis.workspace;
    let hash = &f.private_hash;
    assert!(store.blob(w, hash).is_err());
    assert!(store.blob_origin(w, hash).is_err());
    assert!(store.workspace_has_blob(w, hash).is_err());
    assert!(store.read_blob_range(w, hash, 0, 1).is_err());
    assert!(store.verify_blob(w, hash).is_err());
    assert!(store.get_blob(w, hash).is_err());
    assert!(store.repair_blob_association(w, hash).is_err());
    assert!(store.associate_blob(f.sibling, w, hash).is_err());
    assert!(
        store
            .finish_blob_upload(
                w,
                CompletedBlobUpload {
                    hash: hash.clone(),
                    size: 25
                },
                "text/plain",
                Some("forged"),
                at(),
                None
            )
            .is_err()
    );
    assert!(store.begin_blob_upload(w).is_err());
}

#[tokio::test]
async fn revocation_and_adapter_invalidation_after_io_stop_actual_publication() {
    for revoke_actor in [true, false] {
        let f = fixture();
        let (receipt, _) = activate(&f).await;
        let context = context(&f, &receipt, f.document);
        let work = f
            .client
            .prepare_shared_blob(
                context.target,
                context.clone(),
                f.hash.clone(),
                BlobRequest::Range {
                    offset: 0,
                    length: 3,
                },
            )
            .await
            .unwrap()
            .unwrap();
        let prepared = work.read().await.unwrap();
        if revoke_actor {
            *f.authority.current.write().unwrap() = false;
        } else {
            context.fence.invalidate().unwrap();
        }
        let called = Arc::new(AtomicUsize::new(0));
        let output = called.clone();
        assert!(
            f.client
                .publish_prepared_blob(prepared, move |_| {
                    output.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
                .await
                .unwrap()
                .is_err()
        );
        assert_eq!(called.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn object_errors_remain_opaque_until_current_authorized_publication() {
    for failure in [1, 2] {
        for revoke in [0, 1, 2] {
            let f = fixture();
            let (receipt, _) = activate(&f).await;
            let context = context(&f, &receipt, f.document);
            let work = f
                .client
                .prepare_shared_blob(
                    context.target,
                    context.clone(),
                    f.hash.clone(),
                    BlobRequest::Range {
                        offset: 0,
                        length: 3,
                    },
                )
                .await
                .unwrap()
                .unwrap();
            f.objects.failure.store(failure, Ordering::SeqCst);
            // Neither has() nor read_range() diagnosis escapes this work item.
            let prepared = work.read().await.unwrap();
            if revoke == 1 {
                *f.authority.current.write().unwrap() = false;
            }
            if revoke == 2 {
                context.fence.invalidate().unwrap();
            }
            let called = Arc::new(AtomicUsize::new(0));
            let output = called.clone();
            let error = f
                .client
                .publish_prepared_blob(prepared, move |_| {
                    output.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
                .await
                .unwrap()
                .unwrap_err();
            assert_eq!(
                error.code(),
                if revoke == 0 {
                    Code::StorageFailed
                } else {
                    Code::Forbidden
                }
            );
            assert_eq!(called.load(Ordering::SeqCst), 0);
        }
    }
}

#[tokio::test]
async fn absent_eligible_bytes_and_bad_ranges_or_scope_are_distinct_without_widening_access() {
    let f = fixture();
    let (receipt, _) = activate(&f).await;
    let context = context(&f, &receipt, f.document);
    BlobStore::release(f.objects.as_ref(), &f.hash).unwrap();
    assert_eq!(
        read(&f, context.clone(), f.hash.clone(), BlobRequest::Presence)
            .await
            .unwrap(),
        BlobValue::Presence {
            hash: f.hash.clone(),
            available: false
        }
    );
    assert_eq!(
        read(
            &f,
            context.clone(),
            f.hash.clone(),
            BlobRequest::Range {
                offset: 0,
                length: 1
            }
        )
        .await
        .unwrap(),
        BlobValue::Range {
            hash: f.hash.clone(),
            offset: 0,
            bytes: None
        }
    );
    let before = f.objects.calls.load(Ordering::SeqCst);
    for request in [
        BlobRequest::Range {
            offset: 0,
            length: MAX_RANGE + 1,
        },
        BlobRequest::Range {
            offset: u64::MAX,
            length: 1,
        },
    ] {
        assert!(
            f.client
                .prepare_shared_blob(context.target, context.clone(), f.hash.clone(), request)
                .await
                .unwrap()
                .is_err()
        );
    }
    for mutation in 0..7 {
        let mut changed = context.clone();
        match mutation {
            0 => changed.target.genesis.0[0] ^= 1,
            1 => changed.target.workspace = f.sibling,
            2 => changed.generation = Generation::Granted(FactId([7; 32])),
            3 => changed.actor.binding.0[0] ^= 1,
            4 => changed.target.resource = receipt.genesis.body.governance,
            5 => changed.target.resource = receipt.genesis.body.manifest,
            _ => changed.target.resource = f.moved,
        }
        assert!(
            f.client
                .prepare_shared_blob(
                    changed.target,
                    changed,
                    f.hash.clone(),
                    BlobRequest::Presence
                )
                .await
                .unwrap()
                .is_err()
        );
    }
    assert_eq!(f.objects.calls.load(Ordering::SeqCst), before);
}

#[tokio::test]
async fn signed_governance_change_after_object_read_refuses_stale_publication() {
    let f = fixture();
    let (receipt, _) = activate(&f).await;
    let context = context(&f, &receipt, f.document);
    let prepared = f
        .client
        .prepare_shared_blob(
            context.target,
            context.clone(),
            f.hash.clone(),
            BlobRequest::Presence,
        )
        .await
        .unwrap()
        .unwrap()
        .read()
        .await
        .unwrap();
    let body = FactBody {
        workspace: f.basis.workspace,
        governance: receipt.genesis.body.governance,
        genesis: receipt.genesis_id,
        actor: f.basis.actor.clone(),
        issuer_generation: Generation::Initial,
        dependencies: Default::default(),
        action: Action::SetAppearance(Appearance {
            name: "Renamed".into(),
            icon: None,
            color: None,
        }),
    };
    let fact = koru_device::collaboration::sign_fact(body, &f.key, f.authority.as_ref()).unwrap();
    f.state
        .store
        .lock()
        .unwrap()
        .apply_governance_fact(&fact, f.authority.as_ref(), at())
        .unwrap();
    let called = Arc::new(AtomicUsize::new(0));
    let output = called.clone();
    assert!(
        f.client
            .publish_prepared_blob(prepared, move |_| {
                output.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await
            .unwrap()
            .is_err()
    );
    assert_eq!(called.load(Ordering::SeqCst), 0);
    assert!(
        read(&f, context, f.hash.clone(), BlobRequest::Presence)
            .await
            .is_ok(),
        "fresh read uses current governance"
    );
}

#[tokio::test]
async fn role_change_and_leave_after_preparation_stop_publication() {
    let f = fixture();
    let (receipt, _) = activate(&f).await;
    // The reading member is an Editor with its own device: the Owner can
    // neither demote itself nor Leave.
    let member_key = koru_device::DeviceSigningKey::from_secret_bytes([8; 32]);
    let member_profile = koru_store_core::ProfileId::new();
    let member_reference = origin(member_profile, [5; 16], &member_key);
    let member = Actor {
        profile: member_profile,
        device: [5; 16],
        binding: member_reference.id().unwrap(),
    };
    f.authority
        .members
        .write()
        .unwrap()
        .push((member.clone(), member_key.public_key()));
    let owner = f.basis.actor.clone();
    let mut dependencies = std::collections::BTreeSet::new();
    let mut apply = |signer: &Actor,
                     key: &koru_device::DeviceSigningKey,
                     issuer_generation: Generation,
                     action: Action| {
        let fact = koru_device::collaboration::sign_fact(
            FactBody {
                workspace: f.basis.workspace,
                governance: receipt.genesis.body.governance,
                genesis: receipt.genesis_id,
                actor: signer.clone(),
                issuer_generation,
                dependencies: dependencies.clone(),
                action,
            },
            key,
            f.authority.as_ref(),
        )
        .unwrap();
        let mut store = f.state.store.lock().unwrap();
        match &fact.body.action {
            Action::Grant { pin: Some(_), .. } => {
                store.apply_governance_grant(&fact, &member_reference, f.authority.as_ref(), at())
            }
            _ => store.apply_governance_fact(&fact, f.authority.as_ref(), at()),
        }
        .unwrap();
        drop(store);
        dependencies.insert(fact.id().unwrap());
        fact.id().unwrap()
    };
    let grant = apply(
        &owner,
        &f.key,
        Generation::Initial,
        Action::Grant {
            target: member.profile,
            expected: None,
            role: Role::Editor,
            pin: Some(member.binding),
        },
    );
    let generation = Generation::Granted(grant);
    let member_context = || Context {
        actor: member.clone(),
        generation,
        ..context(&f, &receipt, f.document)
    };
    let mut predecessor = Some(grant);
    for leaving in [false, true] {
        let context = member_context();
        let prepared = f
            .client
            .prepare_shared_blob(
                context.target,
                context.clone(),
                f.hash.clone(),
                BlobRequest::Presence,
            )
            .await
            .unwrap()
            .unwrap()
            .read()
            .await
            .unwrap();
        let expected = Expected {
            generation,
            predecessor,
        };
        predecessor = Some(if leaving {
            apply(&member, &member_key, generation, Action::Leave { expected })
        } else {
            apply(
                &owner,
                &f.key,
                Generation::Initial,
                Action::SetRole {
                    target: member.profile,
                    expected,
                    role: Role::Viewer,
                },
            )
        });
        let called = Arc::new(AtomicUsize::new(0));
        let output = called.clone();
        assert!(
            f.client
                .publish_prepared_blob(prepared, move |_| {
                    output.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
                .await
                .unwrap()
                .is_err()
        );
        assert_eq!(called.load(Ordering::SeqCst), 0);
        if !leaving {
            // Policy-only trusted scoped context: Viewer may read after a
            // fresh admission. This does NOT stand in for a local receiver's
            // actual Viewer Profile placement/LocalMember producer.
            assert!(
                read(&f, member_context(), f.hash.clone(), BlobRequest::Presence)
                    .await
                    .is_ok()
            );
        }
    }
    assert!(
        read(&f, member_context(), f.hash.clone(), BlobRequest::Presence)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn malformed_application_content_refuses_before_any_authority_side_effect() {
    for damage in 0..7 {
        let f = fixture();
        let doc = f.page.doc().fork();
        let tree = doc.get_tree("nodes");
        let id = tree.nodes().into_iter().next().unwrap();
        let meta = tree.get_meta(id).unwrap();
        match damage {
            0 => {
                meta.delete("id").unwrap();
            }
            1 => {
                doc.get_map("meta")
                    .insert("schema_version", i64::MAX)
                    .unwrap();
            }
            2 => {
                meta.insert("blob", "b3:ab").unwrap();
            }
            3 => {
                meta.insert("blob", 7).unwrap();
            }
            4 => {
                doc.get_text("nodes").insert(0, "conflicting root").unwrap();
            }
            5 => {
                doc.get_map("meta")
                    .insert("schema_version", "unknown")
                    .unwrap();
            }
            _ => {
                meta.insert("blob", format!("b3:{}", f.hash.digest().to_uppercase()))
                    .unwrap();
            }
        }
        doc.commit();
        {
            let mut store = f.state.store.lock().unwrap();
            store
                .apply_update(
                    f.basis.workspace,
                    f.document,
                    doc.export(loro::ExportMode::all_updates()).unwrap(),
                    at(),
                    UpdateOrigin::Store,
                )
                .unwrap();
            store.flush(f.basis.workspace, f.document, at()).unwrap();
        }
        assert!(
            f.client
                .prepare_sealed_activation(f.basis.clone(), [8; 16], DocumentId::new(), at())
                .await
                .unwrap()
                .is_err(),
            "damage {damage}"
        );
        assert_eq!(f.objects.calls.load(Ordering::SeqCst), 0);
        assert!(
            f.state
                .store
                .lock()
                .unwrap()
                .snapshot(f.basis.workspace, f.document)
                .is_ok(),
            "failed activation leaves private data accessible"
        );
    }
}

#[tokio::test]
#[ignore = "manual real-worker current-state capacity measurement; run alone and sample process memory"]
async fn sealed_worker_preparation_capacity_measurement() {
    use koru_core::{
        node::{BlobHash as AppHash, Node},
        schema::Parent,
    };
    for nodes in [100usize, 5000] {
        let mut f = fixture();
        for index in 0..nodes {
            let hash = format!("b3:{}", blake3::hash(&index.to_le_bytes()).to_hex());
            f.page
                .insert(
                    Parent::Root,
                    Node::image(AppHash(hash), "image/png", None, None).unwrap(),
                )
                .unwrap();
        }
        write(
            &mut f.state.store.lock().unwrap(),
            f.basis.workspace,
            f.document,
            &f.page,
        );
        let start = std::time::Instant::now();
        let mut preparation = f
            .client
            .prepare_sealed_activation(f.basis.clone(), [5; 16], DocumentId::new(), at())
            .await
            .unwrap()
            .unwrap();
        preparation
            .enable_invitations(f.owner_reference.clone())
            .unwrap();
        let prepare = start.elapsed();
        let body = preparation.signing_body().unwrap();
        let hashes = body.initial_attachments.as_ref().unwrap().hashes;
        let signed =
            koru_device::collaboration::sign_genesis(body, &f.key, f.authority.as_ref()).unwrap();
        let start = std::time::Instant::now();
        let staged = f
            .client
            .stage_sealed_activation(preparation, signed, at())
            .await
            .unwrap()
            .unwrap();
        let stage = start.elapsed();
        let start = std::time::Instant::now();
        let receipt = f
            .client
            .activate_sealed(staged.clone())
            .await
            .unwrap()
            .unwrap();
        let activation = start.elapsed();
        let start = std::time::Instant::now();
        assert_eq!(
            f.client.activate_sealed(staged).await.unwrap().unwrap(),
            receipt
        );
        let retry = start.elapsed();
        println!(
            "sealed_worker_capacity nodes={nodes} grants={hashes} prepare_us={} stage_us={} activation_turn_us={} retry_turn_us={}",
            prepare.as_micros(),
            stage.as_micros(),
            activation.as_micros(),
            retry.as_micros()
        );
    }
}

/// The Store's production sealed activation creates governance format 3
/// only: a sealed genesis without the invitation marker (format 2, whose
/// history only the host could verify) is refused before anything is staged,
/// and nothing is written.
#[tokio::test]
async fn sealed_activation_refuses_to_create_a_legacy_governance_format() {
    let f = fixture();
    let preparation = f
        .client
        .prepare_sealed_activation(f.basis.clone(), [5; 16], DocumentId::new(), at())
        .await
        .unwrap()
        .unwrap();
    let body = preparation.signing_body().unwrap();
    assert_eq!(body.governance_format(), SEALED_GOVERNANCE_FORMAT);
    let genesis =
        koru_device::collaboration::sign_genesis(body, &f.key, f.authority.as_ref()).unwrap();
    let refused = f
        .client
        .stage_sealed_activation(preparation, genesis, at())
        .await
        .unwrap()
        .err()
        .expect("format 2 refused");
    assert!(refused.to_string().contains("governance format 3 only"));
    assert!(
        !f.state
            .store
            .lock()
            .unwrap()
            .has_shared_authority(f.basis.workspace)
            .unwrap()
    );
}
