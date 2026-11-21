// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_projection::model::ListedDocument;
use koru_store_api::routes::search::{SearchService, WorkspaceSearchScope};
use koru_store_core::collaboration::*;
use koru_store_core::{DocumentId, Locale, Result, Timestamp, WorkspaceId};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};

#[derive(Clone)]
struct Evidence {
    workspace: WorkspaceId,
    actor: Actor,
}
fn signature(message: &[u8]) -> Vec<u8> {
    blake3::hash(message).as_bytes().repeat(2)
}
impl Authority for Evidence {
    fn verify_history(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        message: &[u8],
        sig: &[u8],
    ) -> Result<()> {
        self.check_current(workspace, actor)?;
        if signature(message) == sig {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()> {
        if workspace == self.workspace && actor == &self.actor {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
        self.check_current(basis.workspace, &basis.actor)
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.check_current(workspace, actor)?;
        effect()
    }
}
struct Fixture {
    state: Arc<AppState>,
    port: Port,
    genesis: SignedGenesis,
    authority: Evidence,
    private: WorkspaceId,
    shared: WorkspaceId,
}
fn at() -> Timestamp {
    Timestamp::from_millis(1000)
}
fn fixture() -> Fixture {
    let mut store = koru_store_core::service::Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let profile = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap();
    let private = store
        .create_workspace(profile.id, "Private", at())
        .unwrap()
        .id;
    let shared = store
        .create_workspace(profile.id, "Secret-canary", at())
        .unwrap()
        .id;
    let mut index = SearchIndex::in_memory().unwrap();
    for (workspace, title) in [(private, "plan visible"), (shared, "plan secret-canary")] {
        let document = store
            .create_document(workspace, title, "page", None, None, at())
            .unwrap()
            .0;
        index
            .set_listing(
                &workspace.to_storage(),
                if workspace == private {
                    "Private"
                } else {
                    "Secret-canary"
                },
                b"v1",
                &[ListedDocument {
                    document,
                    parent: None,
                    ordinal: 0,
                    title: title.into(),
                    kind: "page".into(),
                    mime: None,
                    trashed_at: None,
                    trashed_by: None,
                }],
            )
            .unwrap();
    }
    index
        .record_query("personally owned query", at().millis())
        .unwrap();
    index.warm_fuzzy_vocabulary().unwrap();
    let actor = Actor {
        profile: profile.id,
        device: [2; 16],
        binding: BindingEvidenceId([3; 32]),
    };
    let authority = Evidence {
        workspace: shared,
        actor: actor.clone(),
    };
    let body = store
        .prepare_shared_activation(
            ActivationBasis {
                workspace: shared,
                actor,
                authority_id: [4; 32],
            },
            [5; 16],
            DocumentId::new(),
            &authority,
            at(),
        )
        .unwrap();
    let genesis = SignedGenesis {
        signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
        body,
    };
    let state = Arc::new(AppState::new(
        store,
        "<memory>".into(),
        "test".into(),
        at().millis(),
    ));
    let port = Port {
        search: Arc::new(Search::new(index, Queue::default(), Sweeps::default())),
        state: Arc::downgrade(&state),
        reader: None,
    };
    Fixture {
        state,
        port,
        genesis,
        authority,
        private,
        shared,
    }
}
fn request(text: &str) -> SearchRequest {
    SearchRequest {
        query: koru_store_wire::search::SearchQuery {
            text: text.into(),
            page_size: 1,
            ..Default::default()
        },
        include_facets: true,
        recent_queries: Some(8),
    }
}

#[test]
fn shared_stale_index_does_not_leak_hits_facets_counts_or_global_query_history() {
    let f = fixture();
    f.state
        .store
        .lock()
        .unwrap()
        .activate_shared_workspace(&f.genesis, &f.authority, at())
        .unwrap();
    let answer = f
        .port
        .search(&WorkspaceSearchScope::AllLocal, &request("plan"))
        .unwrap();
    assert_eq!(answer.page.hits.len(), 1);
    assert_eq!(answer.page.hits[0].workspace, f.private.to_storage());
    assert!(answer.page.next_offset.is_none());
    assert_eq!(
        answer.recent_queries.as_ref().unwrap().len(),
        1,
        "trusted local personal history is separate from protected workspace data"
    );
    assert_eq!(answer.facets.as_ref().unwrap().workspaces.len(), 1);
    let encoded = serde_json::to_string(&answer).unwrap();
    assert!(!encoded.contains("secret-canary"));
    assert!(!encoded.contains(&f.shared.to_storage()));
    let correction = f
        .port
        .search(&WorkspaceSearchScope::AllLocal, &request("secrex-canary"))
        .unwrap();
    assert!(correction.page.hits.is_empty());
    assert!(correction.page.corrected_query.is_none());
    assert_eq!(
        f.port.search.recent_queries(8).unwrap().len(),
        1,
        "personal query history is retained, not deleted or reclassified"
    );
}

#[test]
fn requested_shared_or_unknown_scope_never_becomes_query_everywhere() {
    let f = fixture();
    f.state
        .store
        .lock()
        .unwrap()
        .activate_shared_workspace(&f.genesis, &f.authority, at())
        .unwrap();
    for workspace in [f.shared, WorkspaceId::new()] {
        let answer = f
            .port
            .search(
                &WorkspaceSearchScope::Allowed([workspace].into_iter().collect()),
                &request("plan"),
            )
            .unwrap();
        assert!(answer.page.hits.is_empty());
        assert!(answer.facets.unwrap().workspaces.is_empty());
        assert!(answer.page.next_offset.is_none());
    }
}

#[test]
fn activation_after_query_discards_the_prepared_search_answer() {
    let f = fixture();
    let answer =
        f.port
            .search_before_publication(&WorkspaceSearchScope::AllLocal, &request("plan"), || {
                f.state
                    .store
                    .lock()
                    .unwrap()
                    .activate_shared_workspace(&f.genesis, &f.authority, at())
                    .unwrap();
            });
    assert_eq!(answer.unwrap_err().code(), Code::ReadOnly);
}

#[test]
fn empty_worker_scope_never_manufactures_local_personal_history_access() {
    let f = fixture();
    f.state.set_search_service(Arc::new(f.port.clone()));
    let empty = crate::daemon::search_for_test(&f.state, &request("plan")).unwrap();
    assert!(empty.page.hits.is_empty());
    assert!(empty.recent_queries.is_none());
    let mut scoped = request("plan");
    scoped.query.workspaces = vec![f.private];
    let answer = crate::daemon::search_for_test(&f.state, &scoped).unwrap();
    assert_eq!(answer.page.hits.len(), 1);
    assert!(answer.recent_queries.is_none());
}

#[test]
fn cold_missing_storage_never_becomes_private_or_exposes_stale_index() {
    let name = koru_sqlite::MemoryName::fresh("cold-authority");
    let keeper = SqliteCatalog::in_named_memory(&name).unwrap();
    let (profile, missing, document) = {
        let mut store = koru_store_core::service::Store::open(
            SqliteCatalog::in_named_memory(&name).unwrap(),
            SqliteBackend::in_memory(),
        )
        .unwrap();
        let profile = store
            .create_profile("Owner", None, None, Locale::default(), at())
            .unwrap()
            .id;
        let workspace = store
            .create_workspace(profile, "Lost secret", at())
            .unwrap()
            .id;
        let document = store
            .create_document(workspace, "secret-canary", "page", None, None, at())
            .unwrap()
            .0;
        (profile, workspace, document)
    };
    let mut store = koru_store_core::service::Store::open(
        SqliteCatalog::in_named_memory(&name).unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let private = store.create_workspace(profile, "Private", at()).unwrap().id;
    let visible = store
        .create_document(private, "visible", "page", None, None, at())
        .unwrap()
        .0;
    assert!(store.has_shared_authority(missing).is_err());
    let mut index = SearchIndex::in_memory().unwrap();
    for (workspace, document, title) in [
        (missing, document, "plan secret-canary"),
        (private, visible, "plan visible"),
    ] {
        index
            .set_listing(
                &workspace.to_storage(),
                title,
                b"v1",
                &[ListedDocument {
                    document,
                    parent: None,
                    ordinal: 0,
                    title: title.into(),
                    kind: "page".into(),
                    mime: None,
                    trashed_at: None,
                    trashed_by: None,
                }],
            )
            .unwrap();
    }
    let state = Arc::new(AppState::new(
        store,
        "<memory>".into(),
        "test".into(),
        at().millis(),
    ));
    let port = Port {
        search: Arc::new(Search::new(index, Queue::default(), Sweeps::default())),
        state: Arc::downgrade(&state),
        reader: None,
    };
    let answer = port
        .search(&WorkspaceSearchScope::AllLocal, &request("plan"))
        .unwrap();
    assert_eq!(answer.page.hits.len(), 1);
    assert_eq!(answer.page.hits[0].workspace, private.to_storage());
    assert!(
        !serde_json::to_string(&answer)
            .unwrap()
            .contains("secret-canary")
    );
    let store = state.store.lock().unwrap();
    assert!(
        store.has_shared_authority(missing).is_err(),
        "no implicit database creation on either probe"
    );
    drop(keeper);
}

#[test]
fn named_shared_search_without_current_local_read_authority_is_refused() {
    let f = fixture();
    f.state
        .store
        .lock()
        .unwrap()
        .activate_shared_workspace(&f.genesis, &f.authority, at())
        .unwrap();
    let mut named = request("plan");
    named.query.workspaces = vec![f.shared];
    for grant in [
        WorkspaceSearchScope::AllLocal,
        WorkspaceSearchScope::Allowed([f.shared].into_iter().collect()),
    ] {
        let refused = f.port.search(&grant, &named).unwrap_err();
        assert_eq!(refused.code, Code::ReadOnly);
    }
    // Outside the caller's grant nothing is said about it: no refusal, no hit.
    let answer = f
        .port
        .search(
            &WorkspaceSearchScope::Allowed([f.private].into_iter().collect()),
            &named,
        )
        .unwrap();
    assert!(answer.page.hits.is_empty());
    // The worker's search, whose grant is the named set, answers alike.
    f.state.set_search_service(Arc::new(f.port.clone()));
    let refused = crate::daemon::search_for_test(&f.state, &named).unwrap_err();
    assert_eq!(refused.code, Code::ReadOnly);
    let mut private = request("plan");
    private.query.workspaces = vec![f.private];
    assert_eq!(
        crate::daemon::search_for_test(&f.state, &private)
            .unwrap()
            .page
            .hits
            .len(),
        1
    );
}

impl koru_store_core::shared_local::LocalMember for Evidence {
    fn acting(
        &self,
        workspace: WorkspaceId,
        placement: koru_store_core::ProfileId,
    ) -> Result<Actor> {
        if workspace == self.workspace && placement == self.actor.profile {
            Ok(self.actor.clone())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
}
struct NoReferences;
impl koru_store_core::shared_blobs::ReferenceExtractor for NoReferences {
    fn extract(&self, _: &str, _: loro::LoroDoc) -> Result<Vec<String>> {
        Ok(vec![])
    }
}

#[test]
fn named_shared_search_reads_current_content_and_rechecks_membership() {
    let f = fixture();
    {
        let mut store = f.state.store.lock().unwrap();
        let page = store.documents(f.shared).unwrap()[0].id;
        store
            .create_document(f.shared, "Meeting.pdf", "file", None, None, at())
            .unwrap();
        let mut model = koru_core::WorkspaceDoc::create(
            koru_core::WorkspaceId::from_uuid(f.shared.as_uuid()),
            "Page",
        )
        .unwrap();
        model
            .insert(
                koru_core::Parent::Root,
                koru_core::Node::paragraph("distinctive shared paragraph").unwrap(),
            )
            .unwrap();
        store
            .apply_update(
                f.shared,
                page,
                model.export_snapshot().unwrap(),
                at(),
                koru_store_core::ports::UpdateOrigin::Store,
            )
            .unwrap();
        store.flush(f.shared, page, at()).unwrap();
        let basis = f.genesis.body.basis.clone();
        let mut prep = store
            .begin_sealed_activation(
                basis.clone(),
                [9; 16],
                DocumentId::new(),
                &f.authority,
                at(),
            )
            .unwrap()
            .decode()
            .unwrap();
        while let Some(id) = prep.next_resource() {
            let captured = store
                .capture_sealed_content(&basis, id, &f.authority)
                .unwrap();
            prep.extract(captured, &NoReferences).unwrap();
        }
        let body = prep.signing_body().unwrap();
        let genesis = SignedGenesis {
            signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
            body,
        };
        let sealed = prep.stage(genesis, &f.authority, at()).unwrap();
        store
            .commit_sealed_activation(&sealed, &f.authority)
            .unwrap();
    }
    f.state
        .set_collaboration_authority(Arc::new(f.authority.clone()));
    struct Member {
        evidence: Evidence,
        current: std::sync::atomic::AtomicBool,
    }
    impl koru_store_core::shared_local::LocalMember for Member {
        fn acting(
            &self,
            workspace: WorkspaceId,
            placement: koru_store_core::ProfileId,
        ) -> Result<Actor> {
            if !self.current.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(Error::bare(Code::Forbidden));
            }
            koru_store_core::shared_local::LocalMember::acting(&self.evidence, workspace, placement)
        }
    }
    let member = Arc::new(Member {
        evidence: f.authority.clone(),
        current: std::sync::atomic::AtomicBool::new(true),
    });
    f.state.set_local_member(member.clone());
    let mut named = request("distinctive");
    named.query.workspaces = vec![f.shared];
    let answer = f
        .port
        .search(&WorkspaceSearchScope::AllLocal, &named)
        .unwrap();
    assert_eq!(answer.page.hits.len(), 1);
    assert_eq!(answer.page.hits[0].workspace, f.shared.to_storage());
    assert!(answer.recent_queries.is_none());
    let mut file_query = request("Meeting");
    file_query.query.workspaces = vec![f.shared];
    assert_eq!(
        f.port
            .search(&WorkspaceSearchScope::AllLocal, &file_query)
            .unwrap()
            .page
            .hits
            .len(),
        1
    );
    assert!(
        f.port
            .search(&WorkspaceSearchScope::AllLocal, &request("distinctive"))
            .unwrap()
            .page
            .hits
            .is_empty()
    );
    let error = f
        .port
        .search_before_publication(&WorkspaceSearchScope::AllLocal, &named, || {
            member
                .current
                .store(false, std::sync::atomic::Ordering::SeqCst);
        })
        .unwrap_err();
    assert_eq!(error.code, Code::Forbidden);
}
