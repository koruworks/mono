// SPDX-License-Identifier: MPL-2.0

//! Test-local embedded port; every used persistence operation reaches real SQL.
use super::*;
use koru_mcp_server::{
    EmbeddedSeedDocument, EmbeddedSeededDocument, EmbeddedStore, LocalBackend, RequestContext,
    ToolError, WorkspaceToolExecutor,
};
use koru_store_core::{
    DocumentId,
    ids::HistoryEntryId,
    model::{Blob, BlobHash, DocumentEntry},
    ports::{HistoryReason, UpdateOrigin},
};
use koru_store_wire::{
    CaptureHistory, HistoryEntry, HistoryPage, HistoryQuery, Status,
    search::{SearchRequest, SearchResponse},
    tasks::{TaskQuery, TaskQueryResponse},
};

struct Port {
    state: Arc<AppState>,
    seeds: AtomicUsize,
    persists: AtomicUsize,
}
fn unused<T>() -> std::result::Result<T, ToolError> {
    Err(ToolError {
        code: "unsupported_fixture_operation".into(),
        message: "unused joint fixture port".into(),
        details: None,
    })
}
impl Port {
    fn store<T>(
        &self,
        operation: impl FnOnce(&mut koru_store_api::KoruStore) -> Result<T>,
    ) -> std::result::Result<T, ToolError> {
        operation(&mut self.state.store.lock().unwrap()).map_err(ToolError::from)
    }
}
impl EmbeddedStore for Port {
    fn workspaces(&self) -> std::result::Result<Vec<Workspace>, ToolError> {
        self.store(|s| s.workspaces())
    }
    fn documents(&self, w: WorkspaceId) -> std::result::Result<Vec<DocumentEntry>, ToolError> {
        self.store(|s| s.documents(w))
    }
    fn search(&self, _: SearchRequest) -> std::result::Result<SearchResponse, ToolError> {
        unused()
    }
    fn query_tasks(&self, _: TaskQuery) -> std::result::Result<TaskQueryResponse, ToolError> {
        unused()
    }
    fn snapshot(&self, w: WorkspaceId, d: DocumentId) -> std::result::Result<Vec<u8>, ToolError> {
        self.store(|s| s.snapshot(w, d))
    }
    fn create_document(
        &self,
        _: WorkspaceId,
        _: String,
        _: String,
        _: Option<&str>,
    ) -> std::result::Result<DocumentId, ToolError> {
        unused()
    }
    fn manifest_id(&self, w: WorkspaceId) -> std::result::Result<DocumentId, ToolError> {
        self.store(|s| s.manifest_id(w))
    }
    fn ensure_file_note(
        &self,
        _: WorkspaceId,
        _: DocumentId,
    ) -> std::result::Result<(DocumentId, bool), ToolError> {
        unused()
    }
    fn seed_document(
        &self,
        r: EmbeddedSeedDocument,
    ) -> std::result::Result<EmbeddedSeededDocument, ToolError> {
        self.seeds.fetch_add(1, Ordering::SeqCst);
        self.store(|s| {
            s.create_seeded_document_attributed(
                r.workspace,
                &r.title,
                &r.kind,
                r.parent,
                r.index,
                "joint-mcp",
                &r.idempotency_key,
                &r.request_hash,
                None,
                r.initial_update,
                r.attribution.as_deref(),
                Timestamp::from_millis(3000),
            )
        })
        .map(|r| EmbeddedSeededDocument {
            id: r.document,
            initial_update: r.initial_update,
            replayed: r.replayed,
        })
    }
    fn persist_update(
        &self,
        w: WorkspaceId,
        d: DocumentId,
        update: Vec<u8>,
    ) -> std::result::Result<(), ToolError> {
        self.persists.fetch_add(1, Ordering::SeqCst);
        self.store(|s| {
            let at = Timestamp::from_millis(4000);
            s.apply_update(w, d, update, at, UpdateOrigin::Store)?;
            s.flush(w, d, at).map(|_| ())
        })
    }
    fn capture_history(
        &self,
        w: WorkspaceId,
        d: DocumentId,
        r: CaptureHistory,
    ) -> std::result::Result<HistoryEntry, ToolError> {
        let reason = HistoryReason::parse(&r.reason).expect("known MCP history reason");
        self.store(|s| {
            s.capture_history(
                w,
                d,
                r.frontiers.as_deref(),
                reason,
                Timestamp::from_millis(4000),
                r.label.as_deref(),
                r.message.as_deref(),
                r.boundary.as_deref(),
            )
            .map(|e| HistoryEntry {
                id: e.id,
                document: e.document,
                version: e.version,
                reason: e.reason.as_str().to_owned(),
                recorded_at: e.recorded_at.millis(),
                label: e.label,
                message: e.message,
                boundary: e.boundary,
                pinned: e.pinned,
            })
        })
    }
    fn history(
        &self,
        _: WorkspaceId,
        _: DocumentId,
        _: HistoryQuery,
    ) -> std::result::Result<HistoryPage, ToolError> {
        unused()
    }
    fn history_snapshot(
        &self,
        w: WorkspaceId,
        id: HistoryEntryId,
    ) -> std::result::Result<Vec<u8>, ToolError> {
        self.store(|s| s.history_version(w, id).map(|v| v.snapshot))
    }
    fn blobs(&self, _: WorkspaceId) -> std::result::Result<Vec<Blob>, ToolError> {
        unused()
    }
    fn get_blob(&self, _: WorkspaceId, _: BlobHash) -> std::result::Result<Vec<u8>, ToolError> {
        unused()
    }
    fn status(&self) -> std::result::Result<Status, ToolError> {
        unused()
    }
}
async fn call(tools: &WorkspaceToolExecutor, tool: &'static str, arguments: Value) -> Value {
    let tools = tools.clone();
    within(tokio::task::spawn_blocking(move || {
        tools
            .invoke(&RequestContext::local(), tool, arguments)
            .unwrap_or_else(|e| panic!("{tool}: {} {}", e.code, e.message))
    }))
    .await
    .unwrap()
}
pub(super) async fn seed_and_edit(state: &Arc<AppState>, workspace: WorkspaceId) {
    let port = Arc::new(Port {
        state: state.clone(),
        seeds: AtomicUsize::new(0),
        persists: AtomicUsize::new(0),
    });
    let tools = WorkspaceToolExecutor::new(Arc::new(LocalBackend::with_embedded(port.clone())));
    let created = call(
        &tools,
        "create_document",
        json!({"workspace_id":workspace,"title":"Seed","idempotency_key":WorkspaceId::new()}),
    )
    .await;
    let document = DocumentId::parse(created["document_id"].as_str().unwrap()).unwrap();
    let edited=call(&tools,"edit_document",json!({"workspace_id":workspace,"document_id":document,"base_revision":created["revision"],"operations":[{"op":"insert","node_id":"proof","parent_id":created["root_node_id"],"kind":"paragraph","text":"Edited after sealed creation"}]})).await;
    assert!(edited["created"]["proof"].is_string(), "{edited}");
    let read = call(
        &tools,
        "read_document",
        json!({"workspace_id":workspace,"document_id":document}),
    )
    .await;
    assert!(
        read.to_string().contains("Edited after sealed creation"),
        "{read}"
    );
    assert_eq!(port.seeds.load(Ordering::SeqCst), 1);
    assert!(port.persists.load(Ordering::SeqCst) > 0);
    assert!(
        !state
            .store
            .lock()
            .unwrap()
            .snapshot(workspace, document)
            .unwrap()
            .is_empty()
    );
}
