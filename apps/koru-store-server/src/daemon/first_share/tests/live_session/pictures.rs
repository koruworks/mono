// SPDX-License-Identifier: MPL-2.0

//! **Joining and rejoining a workspace that holds pictures and files** (Q68,
//! phase 2), between two real Stores as the rest of this file. The Join
//! carries the signed list of pictures and files sealed at sharing and no
//! bytes: every document installs, the list installs exactly as the sharer
//! holds it, nothing is granted for a picture named after sharing, and no
//! blob row or object reaches the joiner. Explicit like its neighbours:
//! disposable roots on disk and loopback sockets.

use super::rejoin::{rejoin, removed_untold};
use super::*;
use koru_store_core::BlobHash;
use std::collections::BTreeSet;

/// A page in `workspace` whose one block is a picture of `hash`, written
/// before the workspace is shared (the private path).
fn page_with_picture(
    store: &mut crate::WorkerStore,
    workspace: WorkspaceId,
    title: &str,
    hash: &BlobHash,
) -> DocumentId {
    let document = store
        .local_client()
        .create_document(
            workspace,
            title,
            koru_core::explore::KIND_DOCUMENT,
            None,
            None,
            at(),
        )
        .unwrap()
        .0;
    let empty = store.local_client().snapshot(workspace, document).unwrap();
    let mut content = koru_core::schema::WorkspaceDoc::from_snapshot(&empty).unwrap();
    let before = content.doc().oplog_vv();
    content
        .insert(
            koru_core::schema::Parent::Root,
            koru_core::node::Node::image(
                koru_core::node::BlobHash(hash.to_string()),
                "image/png",
                None,
                None,
            )
            .unwrap(),
        )
        .unwrap();
    store
        .apply_update(
            workspace,
            document,
            content.export_updates_since(&before).unwrap(),
            at(),
            koru_store_core::ports::UpdateOrigin::Store,
        )
        .unwrap();
    store.flush(workspace, document, at()).unwrap();
    document
}

/// A file as its own document, the shape the file import writes (a File
/// node as the root, its id the document's), before the workspace is shared.
fn file_document(
    store: &mut crate::WorkerStore,
    workspace: WorkspaceId,
    name: &str,
    hash: &BlobHash,
) -> DocumentId {
    let document = store
        .local_client()
        .create_document(
            workspace,
            name,
            koru_core::explore::KIND_FILE,
            None,
            None,
            at(),
        )
        .unwrap()
        .0;
    let empty = store.local_client().snapshot(workspace, document).unwrap();
    let mut content = koru_core::schema::WorkspaceDoc::from_snapshot(&empty).unwrap();
    let before = content.doc().oplog_vv();
    let mut root = koru_core::node::Node::file(
        name,
        koru_core::node::BlobHash(hash.to_string()),
        "application/pdf",
    )
    .unwrap();
    root.id = koru_core::ids::NodeId::from_uuid(document.as_uuid());
    content
        .insert(koru_core::schema::Parent::Root, root)
        .unwrap();
    store
        .apply_update(
            workspace,
            document,
            content.export_updates_since(&before).unwrap(),
            at(),
            koru_store_core::ports::UpdateOrigin::Store,
        )
        .unwrap();
    store.flush(workspace, document, at()).unwrap();
    document
}

/// `node` pastes a picture of `hash` into `document` of its shared
/// workspace, as a picture row copied from a Koru page goes in: ordinary
/// content, with no attachment check.
fn paste_picture(node: &LiveNode, workspace: WorkspaceId, document: DocumentId, hash: &BlobHash) {
    let current = node
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .snapshot(workspace, document)
        .unwrap();
    let mut content = koru_core::schema::WorkspaceDoc::from_snapshot(&current).unwrap();
    let before = content.doc().oplog_vv();
    content
        .insert(
            koru_core::schema::Parent::Root,
            koru_core::node::Node::image(
                koru_core::node::BlobHash(hash.to_string()),
                "image/png",
                None,
                None,
            )
            .unwrap(),
        )
        .unwrap();
    local_edit(
        node,
        workspace,
        document,
        content.export_updates_since(&before).unwrap(),
        true,
    )
    .unwrap();
    node.fixture.state.notify_document_change(document);
}

/// The eligibility rows `root`'s copy of `workspace` holds: (document, hash).
fn grants(root: &std::path::Path, workspace: WorkspaceId) -> BTreeSet<(String, String)> {
    let connection = rusqlite::Connection::open_with_flags(
        SqliteBackend::new(root).workspace_db(workspace),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let mut statement = connection
        .prepare("SELECT resource_id, hash FROM shared_attachment_grants")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(|row| row.unwrap())
        .collect()
}

/// How many blob rows `root`'s copy of `workspace` holds.
fn blob_rows(root: &std::path::Path, workspace: WorkspaceId) -> i64 {
    rusqlite::Connection::open_with_flags(
        SqliteBackend::new(root).workspace_db(workspace),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
    .query_row("SELECT count(*) FROM blobs", [], |row| row.get(0))
    .unwrap()
}

fn holds_object(root: &std::path::Path, hash: &BlobHash) -> bool {
    koru_store_core::ports::BlobStore::has(&SqliteBackend::new(root).objects(), hash).unwrap()
}

/// What `b` must hold after a Join or a rejoin of `a`'s workspace: every
/// document, each naming its picture or file; exactly the sealed list `a`
/// holds; no bytes, no blob row, no row for the pasted private picture.
fn assert_joined_without_bytes(
    a_root: &std::path::Path,
    b: &LiveNode,
    b_root: &std::path::Path,
    workspace: WorkspaceId,
    named: &[(DocumentId, &BlobHash)],
    pasted: &BlobHash,
    which: &str,
) {
    crate::daemon::first_share::tests::invitation_network::assert_openable(
        &b.fixture.state,
        b.profile(),
        workspace,
        which,
    );
    for (document, hash) in named {
        let (_, value) = document_of(b, workspace, *document);
        assert!(
            value.contains(hash.digest()),
            "{which}: {document} does not name its picture or file"
        );
    }
    let sealed = grants(a_root, workspace);
    assert_eq!(
        sealed,
        named
            .iter()
            .map(|(document, hash)| (document.to_storage(), hash.as_str().to_owned()))
            .collect::<BTreeSet<_>>(),
        "{which}: the sharer's sealed list"
    );
    assert_eq!(
        grants(b_root, workspace),
        sealed,
        "{which}: the signed list installed"
    );
    assert!(
        !sealed.iter().any(|(_, hash)| hash == pasted.as_str()),
        "{which}: a picture named after sharing was granted"
    );
    assert_eq!(
        blob_rows(b_root, workspace),
        0,
        "{which}: the Join wrote a blob row"
    );
    for hash in named.iter().map(|(_, hash)| *hash).chain([pasted]) {
        assert!(
            !holds_object(b_root, hash),
            "{which}: bytes of {hash} reached the joiner"
        );
    }
}

/// **A workspace holding pictures and a file is joined, and rejoined, with
/// none of their bytes.** Before sharing, A's workspace holds a page with a
/// picture whose bytes A has, a page with a picture whose bytes A does not
/// have, and a PDF as its own document. After sharing, A pastes into the
/// first page a picture whose bytes sit in another, private workspace of A's
/// (the Q11 vector: a fingerprint written into a shared page). B joins: every
/// document installs naming its picture or file, the signed list installs
/// exactly as A holds it, the pasted picture is granted nowhere, and B holds
/// no blob row and no bytes. B is then removed without being told and
/// rejoins into its copy: the same holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Join and rejoin gate: pictures and files"]
async fn join_and_rejoin_carry_pictures_and_files_as_references_with_no_bytes() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = LiveNode::create(root_a.path(), 81).await;
    let b = LiveNode::create(root_b.path(), 82).await;
    let workspace = a.fixture.workspace;
    let absent = BlobHash::parse(&format!(
        "b3:{}",
        blake3::hash(b"a picture that was never on this computer").to_hex()
    ))
    .unwrap();
    let (held_page, held, absent_page, file, file_hash, private) = {
        let mut store = a.fixture.state.store.lock().unwrap();
        let held = store
            .put_blob(workspace, b"held picture", "image/png", None, at(), None)
            .unwrap()
            .hash;
        let file_hash = store
            .put_blob(
                workspace,
                b"%PDF-1.7 a report",
                "application/pdf",
                Some("report.pdf"),
                at(),
                None,
            )
            .unwrap()
            .hash;
        let other = store
            .create_workspace(a.profile(), "Private", at())
            .unwrap()
            .id;
        let private = store
            .put_blob(other, b"a private picture", "image/png", None, at(), None)
            .unwrap()
            .hash;
        let held_page = page_with_picture(&mut store, workspace, "Held picture", &held);
        let absent_page = page_with_picture(&mut store, workspace, "Absent picture", &absent);
        let file = file_document(&mut store, workspace, "report.pdf", &file_hash);
        (held_page, held, absent_page, file, file_hash, private)
    };
    assert!(holds_object(root_a.path(), &held) && !holds_object(root_a.path(), &absent));
    a.fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    paste_picture(&a, workspace, held_page, &private);
    let named = [
        (held_page, &held),
        (absent_page, &absent),
        (file, &file_hash),
    ];

    join(&a, &b, MemberRole::Editor).await;
    assert_joined_without_bytes(
        root_a.path(),
        &b,
        root_b.path(),
        workspace,
        &named,
        &private,
        "the joined copy",
    );
    let (_, page) = document_of(&b, workspace, held_page);
    assert!(
        page.contains(private.digest()),
        "the page as the sharer wrote it, pasted picture included"
    );

    removed_untold(&a, &b).await;
    rejoin(&a, &b, MemberRole::Editor).await;
    assert_joined_without_bytes(
        root_a.path(),
        &b,
        root_b.path(),
        workspace,
        &named,
        &private,
        "the rejoined copy",
    );
    b.stop().await;
    a.stop().await;
}

/// A signed seal is not evidence that the joiner's preexisting bytes came
/// from this workspace, even if an ordinary association also exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable native Join gate for hostile attachment provenance"]
async fn a_joined_seal_cannot_launder_a_locally_cached_private_picture() {
    use koru_store_core::shared_blobs::BlobRequest;

    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = LiveNode::create(root_a.path(), 81).await;
    let b = LiveNode::create(root_b.path(), 82).await;
    let workspace = a.fixture.workspace;
    let private = b
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .put_blob(
            b.fixture.workspace,
            b"private",
            "image/png",
            None,
            at(),
            None,
        )
        .unwrap();
    let document = page_with_picture(
        &mut a.fixture.state.store.lock().unwrap(),
        workspace,
        "Peer-selected fingerprint",
        &private.hash,
    );
    assert!(!holds_object(root_a.path(), &private.hash));
    assert!(holds_object(root_b.path(), &private.hash));
    a.fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    join(&a, &b, MemberRole::Viewer).await;
    assert!(
        grants(root_b.path(), workspace)
            .contains(&(document.to_storage(), private.hash.to_string()))
    );

    // Simulate retained association metadata. The signed seal and matching
    // root object are already present, but neither can mint local proof.
    rusqlite::Connection::open_with_flags(
        SqliteBackend::new(root_b.path()).workspace_db(workspace),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .unwrap()
    .execute(
        "INSERT INTO blobs (hash, size, mime, created_at) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![
            private.hash.as_str(),
            private.size,
            private.mime,
            at().millis()
        ],
    )
    .unwrap();
    let read_refused = |node: &LiveNode| {
        let mut store = node.fixture.state.store.lock().unwrap();
        let mut local = store.local_client();
        local
            .snapshot(workspace, document)
            .expect("the joined page is readable");
        local
            .prepare_local_shared_blob(
                workspace,
                document,
                private.hash.clone(),
                BlobRequest::Presence,
            )
            .err()
            .unwrap()
            .code()
    };
    assert_eq!(read_refused(&b), Code::Forbidden);
    let persona = b.persona.clone();
    b.stop().await;
    let b = LiveNode::reopen(root_b.path(), persona).await;
    assert_eq!(read_refused(&b), Code::Forbidden);
    assert!(holds_object(root_b.path(), &private.hash));
    b.stop().await;
    a.stop().await;
}

/// What a Live session vouches for while it lasts: the one authenticated
/// peer, in the one workspace (the session's own `PeerAuthority`, without
/// its transport fence, since the change is handed to the Store directly).
struct SessionPeer {
    workspace: WorkspaceId,
    actor: Actor,
}
impl koru_store_core::collaboration::Authority for SessionPeer {
    fn verify_history(&self, _: WorkspaceId, _: &Actor, _: &[u8], _: &[u8]) -> Result<()> {
        Err(Error::bare(Code::Forbidden))
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()> {
        if workspace != self.workspace || *actor != self.actor {
            return Err(Error::bare(Code::Forbidden));
        }
        Ok(())
    }
    fn check_activation(&self, _: &koru_store_core::collaboration::ActivationBasis) -> Result<()> {
        Err(Error::bare(Code::Forbidden))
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

/// **Documents of kinds this build does not run cross a Join and stay inert
/// on the joiner** (Q27; review notes finding 3). B, an Editor, lists a Run,
/// a Schedule, a Social post and a kind from a newer build; A accepts the
/// change, as it accepts any list change already sent, and keeps them. C
/// then joins: the Join completes, C installs every one of them and grants
/// nothing for them, and no local client on C is told they exist or can
/// open one, so neither the scheduler nor the publisher on C finds them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable three-native-Store Join gate: unknown kinds"]
async fn a_join_installs_kinds_it_does_not_run_and_they_stay_inert() {
    let roots = [
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    ];
    let a = LiveNode::create(roots[0].path(), 81).await;
    let b = LiveNode::create(roots[1].path(), 82).await;
    let c = LiveNode::create(roots[2].path(), 83).await;
    let workspace = a.fixture.workspace;
    a.fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .create_document(workspace, "Supported page", "page", None, None, at())
        .unwrap();
    a.fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    join(&a, &b, MemberRole::Editor).await;

    // B's list change, judged by A's Store exactly as A's live session does.
    let manifest = manifest_id_of(&a, workspace);
    let (receipt, governance) = unit_of(&a, workspace);
    let generation = {
        let authority = a.fixture.state.collaboration_authority().unwrap();
        governance.project(authority.as_ref()).unwrap().members[&b.profile()].0
    };
    let authority = SessionPeer {
        workspace,
        actor: actor_of_persona(&b.persona),
    };
    let peer = koru_store_core::scoped_content::Context {
        target: koru_store_core::scoped_content::Target {
            workspace,
            resource: manifest,
            genesis: receipt.genesis_id,
        },
        actor: actor_of_persona(&b.persona),
        generation,
        ceiling: koru_store_core::scoped_content::Ceiling::Write,
        carrier: koru_store_core::scoped_content::Carrier::Collaborator {
            endpoint_id: b.endpoint(),
        },
        fence: Default::default(),
    };
    let mut replica = Manifest::from_snapshot(
        &b.fixture
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .snapshot(workspace, manifest)
            .unwrap(),
    )
    .unwrap();
    replica
        .accept_sharing(receipt.genesis.body.governance, receipt.genesis_id)
        .unwrap();
    replica.set_peer_id(4242).unwrap();
    let before = replica.version();
    let odd: Vec<(DocumentId, &str)> = [
        koru_core::explore::KIND_RUN,
        koru_core::explore::KIND_SCHEDULE,
        koru_core::explore::KIND_SOCIAL_POST,
        "koru-a-kind-from-a-newer-build",
    ]
    .into_iter()
    .map(|kind| (DocumentId::new(), kind))
    .collect();
    for (id, kind) in &odd {
        replica
            .add_document(*id, "made over there", kind, None)
            .unwrap();
    }
    {
        let mut store = a.fixture.state.store.lock().unwrap();
        let mut ops = 0;
        let staged = store
            .prepare_collaborator_manifest_import(
                peer.target,
                &peer,
                replica.version(),
                replica.export_updates_since(&before).unwrap(),
                &authority,
            )
            .unwrap()
            .stage_within(u64::MAX, &mut ops)
            .unwrap();
        let koru_store_core::service::ManifestStaging::Staged(staged) = staged else {
            panic!("no budget was given");
        };
        store
            .commit_collaborator_manifest_import(staged, &authority, &mut || Ok(()), at())
            .expect("a list change already sent is never refused for its kind");
    }

    join(&a, &c, MemberRole::Viewer).await;
    crate::daemon::first_share::tests::invitation_network::assert_openable(
        &c.fixture.state,
        c.profile(),
        workspace,
        "the joined copy",
    );
    let held = Manifest::from_snapshot(
        &c.fixture
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .snapshot(workspace, manifest)
            .unwrap(),
    )
    .unwrap();
    let listed: BTreeSet<DocumentId> = listed_on(&c, workspace)
        .into_iter()
        .map(|entry| entry.id)
        .collect();
    let repo = {
        use koru_store_core::service::Backend;
        SqliteBackend::new(roots[2].path())
            .prepare_bootstrap_source(workspace)
            .unwrap()
    };
    for (id, kind) in &odd {
        assert_eq!(
            held.kind_of(*id).as_deref(),
            Some(*kind),
            "{kind} not carried"
        );
        assert!(
            koru_store_core::ports::WorkspaceRepo::document(&repo, *id)
                .unwrap()
                .is_some(),
            "{kind} was not installed"
        );
        assert!(!listed.contains(id), "{kind} was listed to a local client");
        let refused = c
            .fixture
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .snapshot(workspace, *id)
            .unwrap_err();
        assert_eq!(refused.code(), Code::Forbidden, "{kind} was served");
    }
    assert!(
        grants(roots[2].path(), workspace).is_empty(),
        "a kind this build does not run was granted something"
    );
    let leave = body_by(
        &c,
        &c.persona,
        workspace,
        Action::Leave {
            expected: expected_of(&c, workspace, c.profile()),
        },
    );
    c.fixture.state.sign_and_commit_fact(leave).await.unwrap();
    let bundle = c
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .export_workspace(workspace, at())
        .expect("a former member can export a copy with peer-listed kinds");
    bundle.validate().unwrap();
    let exported = Manifest::from_snapshot(
        bundle
            .snapshot_of(bundle.manifest_document().unwrap())
            .unwrap(),
    )
    .unwrap();
    let entries = exported.entries();
    assert!(
        entries.iter().any(|entry| entry.title == "Supported page"),
        "the supported page was exported"
    );
    assert!(
        entries
            .iter()
            .all(|entry| koru_store_core::bootstrap::is_shared_kind(&entry.kind))
    );
    c.stop().await;
    b.stop().await;
    a.stop().await;
}

/// Three independent Store roots over native loopback. The only serving
/// member for C is the Viewer that previously received the complete object.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable three-native-Store attachment forwarding gate"]
async fn shared_attachment_viewer_relays_complete_file_with_owner_offline() {
    use koru_store_wire::{
        AttachmentDemand, AttachmentScope, AttachmentStatus, RequestAttachment,
        WaitAttachmentStatus,
    };

    let roots = [
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    ];
    let a = LiveNode::create(roots[0].path(), 81).await;
    let b = LiveNode::create(roots[1].path(), 82).await;
    let c = LiveNode::create(roots[2].path(), 83).await;
    let workspace = a.fixture.workspace;
    let bytes: Vec<u8> = (0..180_000).map(|index| (index % 251) as u8).collect();
    let (document, hash) = {
        let mut store = a.fixture.state.store.lock().unwrap();
        let hash = store
            .put_blob(
                workspace,
                &bytes,
                "application/pdf",
                Some("shared.pdf"),
                at(),
                None,
            )
            .unwrap()
            .hash;
        let document = file_document(&mut store, workspace, "shared.pdf", &hash);
        (document, hash)
    };
    a.fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    join(&a, &b, MemberRole::Viewer).await;
    join(&a, &c, MemberRole::Viewer).await;
    let (receipt, _) = unit_of(&a, workspace);
    let scope = AttachmentScope {
        workspace,
        genesis: receipt.genesis_id,
        document,
        hash: hash.clone(),
    };

    a.host
        .start_live(workspace, b.profile(), b.address().await)
        .unwrap();
    one_session(&a, &b).await;
    tokio::time::timeout(BOUND, async {
        loop {
            let (_, known) = unit_of(&b, workspace);
            let authority = b.fixture.state.collaboration_authority().unwrap();
            if known
                .project(authority.as_ref())
                .unwrap()
                .members
                .contains_key(&c.profile())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("B should receive the Owner's grant for C before opening B-C Live");
    eventually(|| b.host.has_attachment_holder(workspace, a.profile())).await;
    assert!(!holds_object(roots[1].path(), &hash));
    assert!(!holds_object(roots[2].path(), &hash));

    async fn download(node: &LiveNode, scope: AttachmentScope, expected: u64) {
        let service = node.fixture.state.invitation_service().unwrap();
        let mut update = service
            .request_attachment(RequestAttachment {
                scope: scope.clone(),
                demand: AttachmentDemand::DownloadFile,
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if let AttachmentStatus::Available { size } = update.status {
                    assert_eq!(size, expected);
                    return;
                }
                assert!(!matches!(
                    update.status,
                    AttachmentStatus::FreeSpace | AttachmentStatus::WorkspaceBudget
                ));
                update = service
                    .wait_attachment_status(WaitAttachmentStatus {
                        scope: scope.clone(),
                        after: update.revision,
                    })
                    .await
                    .unwrap();
            }
        })
        .await
        .expect("attachment did not complete");
    }

    download(&b, scope.clone(), bytes.len() as u64).await;
    assert_eq!(blob_rows(roots[1].path(), workspace), 1);
    assert!(holds_object(roots[1].path(), &hash));

    // A full resupply also announces when B already holds the immutable
    // proof but its object is gone. C has only a Live link to B.
    let b_objects = SqliteBackend::new(roots[1].path()).objects();
    std::fs::remove_file(b_objects.objects_dir().join(hash.file_name())).unwrap();
    b.host
        .start_live(workspace, c.profile(), c.address().await)
        .unwrap();
    eventually(|| c.host.has_attachment_holder(workspace, b.profile())).await;
    assert!(!c.host.has_attachment_holder(workspace, a.profile()));
    let service = c.fixture.state.invitation_service().unwrap();
    let mut update = service
        .request_attachment(RequestAttachment {
            scope: scope.clone(),
            demand: AttachmentDemand::DownloadFile,
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        while update.status != AttachmentStatus::Unavailable {
            update = service
                .wait_attachment_status(WaitAttachmentStatus {
                    scope: scope.clone(),
                    after: update.revision,
                })
                .await
                .unwrap();
        }
    })
    .await
    .expect("C should find the holder without its object");
    assert!(!holds_object(roots[2].path(), &hash));

    download(&b, scope.clone(), bytes.len() as u64).await;
    tokio::time::timeout(Duration::from_secs(60), async {
        while update.status
            != (AttachmentStatus::Available {
                size: bytes.len() as u64,
            })
        {
            let mut watches: Vec<_> = (1..koru_store_wire::MAX_ATTACHMENT_STATUS_BATCH)
                .map(|ordinal| {
                    let mut unknown = scope.clone();
                    unknown.document =
                        DocumentId::from_uuid(uuid::Uuid::from_u128(ordinal as u128));
                    WaitAttachmentStatus {
                        scope: unknown,
                        after: update.revision,
                    }
                })
                .collect();
            watches.push(WaitAttachmentStatus {
                scope: scope.clone(),
                after: update.revision,
            });
            let mut changes = service.wait_attachment_status_batch(watches).await.unwrap();
            if let Some(changed) = changes.pop() {
                assert_eq!(changed.scope, scope);
                assert!(changes.is_empty());
                update = changed;
            }
        }
    })
    .await
    .expect("C should retry on B's availability hint without another request");

    drop(service);
    a.stop().await;
    one_session(&b, &c).await;
    let objects = SqliteBackend::new(roots[2].path()).objects();
    std::fs::remove_file(objects.objects_dir().join(hash.file_name())).unwrap();
    use koru_store_api::routes::workspaces::invitations::AttachmentStreamPiece;
    let service = c.fixture.state.invitation_service().unwrap();
    let mut stream = service.stream_attachment(scope).await.unwrap();
    assert_eq!(stream.size, bytes.len() as u64);
    let mut exported = Vec::new();
    loop {
        match stream
            .pieces
            .recv()
            .await
            .expect("the guarded end")
            .unwrap()
        {
            AttachmentStreamPiece::Bytes(next) => exported.extend(next),
            AttachmentStreamPiece::End => break,
        }
    }
    assert_eq!(exported, bytes);
    drop(service);
    assert_eq!(blob_rows(roots[2].path(), workspace), 1);
    assert_eq!(
        koru_store_core::ports::BlobStore::get(&objects, &hash).unwrap(),
        bytes
    );

    c.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store attachment corruption gate"]
async fn shared_attachment_corrupt_holder_cannot_install_receiver_bytes_or_proof() {
    use koru_store_wire::{
        AttachmentDemand, AttachmentScope, AttachmentStatus, RequestAttachment,
        WaitAttachmentStatus,
    };

    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = LiveNode::create(root_a.path(), 81).await;
    let b = LiveNode::create(root_b.path(), 82).await;
    let workspace = a.fixture.workspace;
    let original = vec![0x6a; 140_000];
    let (document, hash) = {
        let mut store = a.fixture.state.store.lock().unwrap();
        let hash = store
            .put_blob(workspace, &original, "application/pdf", None, at(), None)
            .unwrap()
            .hash;
        (
            file_document(&mut store, workspace, "corrupt.pdf", &hash),
            hash,
        )
    };
    a.fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    join(&a, &b, MemberRole::Viewer).await;
    let (receipt, _) = unit_of(&a, workspace);

    // Corrupt A's formerly verified object in the disposable fixture. Its
    // stored receipt and exact-length range reads still describe the same
    // pair. Only B's complete on-receive hash detects the change.
    let objects = SqliteBackend::new(root_a.path()).objects();
    std::fs::write(
        objects.objects_dir().join(hash.file_name()),
        vec![0x5a; original.len()],
    )
    .unwrap();
    a.host
        .start_live(workspace, b.profile(), b.address().await)
        .unwrap();
    one_session(&a, &b).await;
    eventually(|| b.host.has_attachment_holder(workspace, a.profile())).await;
    let service = b.fixture.state.invitation_service().unwrap();
    let scope = AttachmentScope {
        workspace,
        genesis: receipt.genesis_id,
        document,
        hash: hash.clone(),
    };
    let mut update = service
        .request_attachment(RequestAttachment {
            scope: scope.clone(),
            demand: AttachmentDemand::DownloadFile,
        })
        .await
        .unwrap();
    assert_eq!(update.status, AttachmentStatus::Queued);
    tokio::time::timeout(Duration::from_secs(60), async {
        while update.status != AttachmentStatus::Unavailable {
            assert!(matches!(
                update.status,
                AttachmentStatus::Queued
                    | AttachmentStatus::Arriving
                    | AttachmentStatus::Receiving { .. }
            ));
            update = service
                .wait_attachment_status(WaitAttachmentStatus {
                    scope: scope.clone(),
                    after: update.revision,
                })
                .await
                .unwrap();
        }
    })
    .await
    .expect("corrupt transfer never became unavailable");
    assert!(!holds_object(root_b.path(), &hash));
    assert_eq!(blob_rows(root_b.path(), workspace), 0);
    let mut store = b.fixture.state.store.lock().unwrap();
    assert!(
        store
            .local_client()
            .prepare_local_shared_blob(
                workspace,
                document,
                hash,
                koru_store_core::shared_blobs::BlobRequest::Presence,
            )
            .is_err()
    );
    drop(store);

    b.stop().await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable native membership fixture for receipt publication"]
async fn shared_attachment_cancel_after_admission_prevents_receipt_publication() {
    use koru_store_core::collaboration::{ActivationBasis, Authority};
    use koru_store_core::ports::BlobStore;
    use koru_store_core::scoped_content::{Carrier, Ceiling, Context, Target};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Expiring(SessionPeer, AtomicUsize);
    impl Authority for Expiring {
        fn verify_history(
            &self,
            scope: WorkspaceId,
            actor: &Actor,
            data: &[u8],
            sig: &[u8],
        ) -> Result<()> {
            self.0.verify_history(scope, actor, data, sig)
        }
        fn check_current(&self, scope: WorkspaceId, actor: &Actor) -> Result<()> {
            self.0.check_current(scope, actor)?;
            // Refuse only the check inside the repository/catalog reservation.
            if self.1.fetch_add(1, Ordering::SeqCst) >= 2 {
                return Err(Error::bare(Code::Forbidden));
            }
            Ok(())
        }
        fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
            self.0.check_activation(basis)
        }
        fn with_current(
            &self,
            scope: WorkspaceId,
            actor: &Actor,
            effect: &mut dyn FnMut() -> Result<()>,
        ) -> Result<()> {
            self.check_current(scope, actor)?;
            effect()
        }
    }

    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = LiveNode::create(root_a.path(), 81).await;
    let b = LiveNode::create(root_b.path(), 82).await;
    let workspace = a.fixture.workspace;
    let bytes = b"verified transfer";
    let hash = BlobHash::from_digest("b3", blake3::hash(bytes).to_hex().as_str()).unwrap();
    let document = page_with_picture(
        &mut a.fixture.state.store.lock().unwrap(),
        workspace,
        "Missing picture",
        &hash,
    );
    a.fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    join(&a, &b, MemberRole::Viewer).await;
    let (activation, governance) = unit_of(&a, workspace);
    let authority = a.fixture.state.collaboration_authority().unwrap();
    let generation = governance.project(authority.as_ref()).unwrap().members[&b.profile()].0;
    let peer = SessionPeer {
        workspace,
        actor: actor_of_persona(&b.persona),
    };
    let target = Target {
        workspace,
        genesis: activation.genesis_id,
        resource: document,
    };
    let (read, prepared) = {
        let mut store = a.fixture.state.store.lock().unwrap();
        let local = std::sync::Arc::new(store.prepare_collaborator_identity(workspace).unwrap());
        let read = store
            .prepare_collaborator_read(local, peer.actor.clone(), generation, &peer)
            .unwrap();
        let context = Context {
            target,
            actor: peer.actor.clone(),
            generation,
            ceiling: Ceiling::Read,
            carrier: Carrier::Collaborator {
                endpoint_id: b.endpoint(),
            },
            fence: Default::default(),
        };
        let prepared = store
            .prepare_attachment_receive(target, context, hash.clone(), &peer)
            .unwrap();
        (read, prepared)
    };
    let objects = SqliteBackend::new(root_a.path()).objects();
    let stage = objects
        .stage_shared_attachment(workspace, document, hash.clone(), bytes.len() as u64)
        .unwrap();
    let receipt = prepared
        .start_attachment_receive(
            bytes.len() as u64,
            stage,
            &crate::daemon::shared_blobs::KoruReferences,
        )
        .unwrap()
        .write(0, bytes)
        .unwrap()
        .finish()
        .unwrap();
    let expiring = Expiring(peer, AtomicUsize::new(0));
    let refused = a
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .commit_received_attachment(&read, &receipt, &expiring, at())
        .unwrap_err();
    assert_eq!(refused.code(), Code::Forbidden);
    assert_eq!(expiring.1.load(Ordering::SeqCst), 3);
    assert_eq!(blob_rows(root_a.path(), workspace), 0);
    assert!(
        a.fixture
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .prepare_local_shared_blob(
                workspace,
                document,
                hash,
                koru_store_core::shared_blobs::BlobRequest::Presence,
            )
            .is_err()
    );

    b.stop().await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable native Join/rejoin gate: standalone reading history"]
async fn reading_activation_bootstrap_and_rejoin_exclude_all_obsolete_words() {
    use koru_core::{
        node::Node,
        schema::{Parent, WorkspaceDoc},
    };
    use koru_read::{GENERATION, PageText, ReaderId, ReadingDoc};
    use koru_store_core::{
        bootstrap::Identity,
        ports::{HistoryReason, UpdateOrigin, WorkspaceRepo},
        service::Backend,
    };
    let roots = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let a = LiveNode::create(roots[0].path(), 81).await;
    let b = LiveNode::create(roots[1].path(), 82).await;
    let workspace = a.fixture.workspace;
    let current = BlobHash::parse(&format!("b3:{}", "ab".repeat(32))).unwrap();
    let retired = BlobHash::parse(&format!("b3:{}", "cd".repeat(32))).unwrap();
    let (parent, sibling, old) = {
        let mut store = a.fixture.state.store.lock().unwrap();
        let parent = page_with_picture(&mut store, workspace, "Picture", &current);
        let sibling = page_with_picture(
            &mut store,
            workspace,
            "Same picture on another page",
            &current,
        );
        let bytes = store.local_client().snapshot(workspace, parent).unwrap();
        let mut doc = WorkspaceDoc::from_snapshot(&bytes).unwrap();
        let before = doc.doc().oplog_vv();
        let gone = doc
            .insert(
                Parent::Root,
                Node::image(
                    koru_core::node::BlobHash(retired.to_string()),
                    "image/png",
                    None,
                    None,
                )
                .unwrap(),
            )
            .unwrap();
        store
            .apply_update(
                workspace,
                parent,
                doc.export_updates_since(&before).unwrap(),
                at(),
                UpdateOrigin::Store,
            )
            .unwrap();
        store.flush(workspace, parent, at()).unwrap();
        let before_delete = doc.doc().oplog_vv();
        doc.delete(gone).unwrap();
        store
            .apply_update(
                workspace,
                parent,
                doc.export_updates_since(&before_delete).unwrap(),
                at(),
                UpdateOrigin::Store,
            )
            .unwrap();
        store.flush(workspace, parent, at()).unwrap();

        let old = store.ensure_reading(workspace, parent, at()).unwrap().id;
        let read = ReadingDoc::new();
        let before_read = read.doc().oplog_vv();
        for (hash, generation, words) in [
            (&retired, GENERATION, "retired-image-sentinel"),
            (&current, GENERATION, "old-generation-sentinel"),
            (&current, GENERATION + 1, "current-transcription"),
        ] {
            read.begin(hash.as_str(), &ReaderId::text(), generation)
                .unwrap();
            read.put_pages(
                hash.as_str(),
                generation,
                &[(1, &PageText::new(words))],
                Some(1),
            )
            .unwrap();
        }
        store
            .apply_update(
                workspace,
                old,
                read.export_updates_since(&before_read).unwrap(),
                at(),
                UpdateOrigin::Store,
            )
            .unwrap();
        store.flush(workspace, old, at()).unwrap();
        for document in [parent, old] {
            store
                .capture_history(
                    workspace,
                    document,
                    None,
                    HistoryReason::Manual,
                    at(),
                    None,
                    None,
                    None,
                )
                .unwrap();
        }
        (parent, sibling, old)
    };
    let status = a
        .fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    assert!(status.shared, "share was refused: {:?}", status.eligibility);
    let (receipt, _) = unit_of(&a, workspace);
    let reading = koru_store_core::ids::shared_reading_document_id(
        &receipt.genesis.body.basis,
        receipt.genesis.body.request_id,
        parent,
    );
    let verify_joined = || {
        let repo = SqliteBackend::new(roots[1].path())
            .prepare_bootstrap_source(workspace)
            .unwrap();
        assert!(repo.document(old).unwrap().is_none());
        let (_, doc) = repo
            .capture_activation_document(reading)
            .unwrap()
            .decode()
            .unwrap();
        let history = format!(
            "{:?}",
            doc.export_json_updates(&loro::VersionVector::default(), &doc.oplog_vv())
        );
        assert!(history.contains("current-transcription"));
        assert!(!history.contains("retired-image-sentinel"));
        assert!(!history.contains("old-generation-sentinel"));
        let reading = ReadingDoc::from_doc(doc);
        assert!(reading.reading(retired.as_str()).is_none());
        assert_eq!(
            reading.reading(current.as_str()).unwrap().generation,
            GENERATION + 1
        );
    };
    let authority = a.fixture.state.collaboration_authority().unwrap();
    let repo = SqliteBackend::new(roots[0].path())
        .prepare_bootstrap_source(workspace)
        .unwrap();
    let cut = repo
        .capture_bootstrap_cut(
            &receipt,
            authority.as_ref(),
            &crate::daemon::shared_blobs::KoruReferences,
        )
        .unwrap();
    assert!(repo.document(old).unwrap().is_some());
    assert_eq!(repo.history_entries(old, None, 10).unwrap().len(), 1);
    assert!(cut.index.index().entries.iter().any(|entry| {
        matches!(entry.identity, Identity::HistoryMarker { document, .. } if document == parent)
    }));
    assert!(
        cut.index
            .index()
            .entries
            .iter()
            .all(|entry| match entry.identity {
                Identity::Current { document } => document != old,
                Identity::HistoryMarker { document, .. }
                | Identity::HistoryVersion { document, .. } =>
                    document != old && document != reading,
                Identity::BlobAuthority => true,
            })
    );
    drop(cut);
    drop(repo);
    drop(authority);
    join(&a, &b, MemberRole::Viewer).await;
    verify_joined();
    let viewer = b.fixture.state.invitation_service().unwrap();
    let scope = koru_store_wire::AttachmentScope {
        workspace,
        genesis: receipt.genesis_id,
        document: parent,
        hash: current.clone(),
    };
    assert!(!holds_object(roots[1].path(), &current));
    let answer = viewer.shared_reading(scope.clone()).await.unwrap();
    assert!(answer.member_supplied);
    assert_eq!(
        answer.reading.unwrap().pages[0].text,
        "current-transcription"
    );
    let absent = viewer
        .shared_reading(koru_store_wire::AttachmentScope {
            document: sibling,
            ..scope.clone()
        })
        .await
        .unwrap();
    assert!(!absent.member_supplied);
    assert!(absent.reading.is_none());
    let retired = viewer
        .shared_reading(koru_store_wire::AttachmentScope {
            hash: retired.clone(),
            ..scope
        })
        .await;
    assert_eq!(retired.unwrap_err().code(), Code::Forbidden);
    drop(viewer);
    removed_untold(&a, &b).await;
    rejoin(&a, &b, MemberRole::Editor).await;
    verify_joined();
    b.stop().await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable native late-attachment and Work Offline gate"]
async fn shared_attachment_late_writer_supply_reaches_an_offline_view_without_reopening() {
    use koru_store_wire::{
        AttachmentDemand, AttachmentScope, AttachmentStatus, AttachmentTarget, RequestAttachment,
        WaitAttachmentStatus,
    };

    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = LiveNode::create(root_a.path(), 81).await;
    let b = LiveNode::create(root_b.path(), 82).await;
    let workspace = a.fixture.workspace;
    let document = a
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .create_document(workspace, "Pictures", "page", None, None, at())
        .unwrap()
        .0;
    a.fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    join(&a, &b, MemberRole::Viewer).await;
    let genesis = unit_of(&a, workspace).0.genesis_id;
    let target = AttachmentTarget {
        workspace,
        genesis,
        document,
    };
    let writer = a.fixture.state.invitation_service().unwrap();
    let viewer = b.fixture.state.invitation_service().unwrap();
    assert_eq!(
        viewer
            .begin_attachment_upload(target, None)
            .await
            .err()
            .unwrap()
            .code(),
        Code::Forbidden
    );
    assert!(grants(root_a.path(), workspace).is_empty());

    a.host
        .start_live(workspace, b.profile(), b.address().await)
        .unwrap();
    one_session(&a, &b).await;
    let bytes = b"picture supplied later";
    let hash = BlobHash::from_digest("b3", blake3::hash(bytes).to_hex().as_str()).unwrap();
    // A typed reference without any local proof remains unavailable.
    paste_picture(&a, workspace, document, &hash);
    eventually(|| {
        document_of(&b, workspace, document)
            .1
            .contains(hash.digest())
    })
    .await;
    viewer.set_working_offline(workspace, true).await.unwrap();
    eventually(|| b.held().is_empty() && a.held().is_empty()).await;
    let scope = AttachmentScope {
        workspace,
        genesis,
        document,
        hash: hash.clone(),
    };
    let mut status = viewer
        .request_attachment(RequestAttachment {
            scope: scope.clone(),
            demand: AttachmentDemand::BackgroundPicture,
        })
        .await
        .unwrap();
    assert_eq!(status.status, AttachmentStatus::Unavailable);

    let upload = writer.begin_attachment_upload(target, None).await.unwrap();
    let complete = upload.write(bytes).unwrap().finish().unwrap();
    assert_eq!(
        writer
            .finish_attachment_upload(complete, "image/png".into(), None)
            .await
            .unwrap()
            .hash,
        hash
    );
    assert!(
        grants(root_a.path(), workspace).is_empty(),
        "the signed initial cut did not change"
    );
    assert!(!holds_object(root_b.path(), &hash));

    viewer.set_working_offline(workspace, false).await.unwrap();
    b.settle(2).await;
    a.host
        .start_live(workspace, b.profile(), b.address().await)
        .unwrap();
    one_session(&a, &b).await;
    eventually(|| b.host.has_attachment_holder(workspace, a.profile())).await;
    tokio::time::timeout(Duration::from_secs(60), async {
        while status.status
            != (AttachmentStatus::Available {
                size: bytes.len() as u64,
            })
        {
            let updates = viewer
                .wait_attachment_status_batch(vec![WaitAttachmentStatus {
                    scope: scope.clone(),
                    after: status.revision,
                }])
                .await
                .unwrap();
            if let Some(update) = updates.into_iter().next() {
                status = update;
            }
        }
    })
    .await
    .expect("ready members should retry the existing dormant visible request");
    assert!(holds_object(root_b.path(), &hash));
    assert_eq!(blob_rows(root_b.path(), workspace), 1);

    drop(viewer);
    drop(writer);
    b.stop().await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable native standalone file and late-Viewer Join gate"]
async fn shared_attachment_new_file_is_created_with_its_proof_and_reaches_a_late_viewer() {
    use koru_read::{GENERATION, PageText, ReaderId, ReadingDoc};
    use koru_store_api::routes::workspaces::invitations::AttachmentStreamPiece;
    use koru_store_core::{scoped_content::Target, shared_blobs::AttachmentFileIntent};
    use koru_store_wire::{AttachmentCopyEndpoint, AttachmentScope, CopyAttachment};

    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = LiveNode::create(root_a.path(), 81).await;
    let b = LiveNode::create(root_b.path(), 82).await;
    let workspace = a.fixture.workspace;
    a.fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    let genesis = unit_of(&a, workspace).0.genesis_id;
    let writer = a.fixture.state.invitation_service().unwrap();
    let intent = || AttachmentFileIntent {
        name: "report.pdf".into(),
        mime: "application/pdf".into(),
        parent: None,
        index: None,
        idempotency_key: "one native file".into(),
    };
    let bytes = b"%PDF-1.7 some opaque file contents";
    let upload = writer
        .begin_attachment_file(workspace, genesis, intent(), None)
        .await
        .unwrap();
    let created = writer
        .finish_attachment_file(upload.write(bytes).unwrap().finish().unwrap())
        .await
        .unwrap();
    assert!(!created.replayed);
    assert_eq!(blob_rows(root_a.path(), workspace), 1);
    assert!(grants(root_a.path(), workspace).is_empty());

    let unread = b"file whose transfer remains incomplete";
    let source = writer
        .begin_attachment_file(
            workspace,
            genesis,
            AttachmentFileIntent {
                name: "Incomplete.bin".into(),
                mime: "application/octet-stream".into(),
                idempotency_key: "an incomplete file for former export".into(),
                ..intent()
            },
            None,
        )
        .await
        .unwrap();
    let incomplete = writer
        .finish_attachment_file(source.write(unread).unwrap().finish().unwrap())
        .await
        .unwrap();

    join(&a, &b, MemberRole::Viewer).await;
    let viewer = b.fixture.state.invitation_service().unwrap();
    a.host
        .start_live(workspace, b.profile(), b.address().await)
        .unwrap();
    one_session(&a, &b).await;
    eventually(|| b.host.has_attachment_holder(workspace, a.profile())).await;
    // Exercise both stale-read cuts against a real, derived hidden leaf.
    let target = Target {
        workspace,
        resource: created.document,
        genesis,
    };
    let objects = a.fixture.state.shared_blob_objects().unwrap();
    let basis = a
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .local_sharing(workspace)
        .unwrap()
        .unwrap()
        .publication_basis
        .unwrap();
    let read = || {
        let captured = a
            .fixture
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .prepare_shared_reading(target, created.blob.hash.clone())
            .unwrap();
        captured
            .decode(&crate::daemon::shared_blobs::KoruReferences)
            .unwrap()
    };
    let (missing, doc) = read();
    assert!(doc.is_none());
    let scoped = AttachmentScope {
        workspace,
        genesis,
        document: created.document,
        hash: created.blob.hash.clone(),
    };
    assert!(writer.own_copy_export(workspace, None).await.is_err());
    assert!(
        viewer
            .own_copy_range(scoped.clone(), None, 0, 4)
            .await
            .is_err()
    );
    let requests = crate::readings::run_shared_reading_stub(&a.fixture.state, scoped.clone());
    assert!(
        matches!(requests.as_slice(), [koru_read::Request::Read { mime, .. }] if mime == "application/pdf")
    );
    let answer = writer.shared_reading(scoped.clone()).await.unwrap();
    assert!(answer.member_supplied);
    assert_eq!(answer.reading.unwrap().pages[0].text, "scoped worker words");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(answer) = viewer.shared_reading(scoped.clone()).await
                && answer.member_supplied
                && answer.reading.is_some_and(|reading| {
                    reading
                        .pages
                        .iter()
                        .any(|p| p.text == "scoped worker words")
                })
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the connected Viewer should receive the first hidden OCR leaf");
    assert!(
        !holds_object(root_b.path(), &scoped.hash),
        "words arrive independently of the file"
    );

    assert!(
        a.fixture
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .publish_shared_reading(missing, || panic!("the leaf was created after capture"))
            .is_err()
    );

    let (changed, doc) = read();
    assert!(doc.is_some());
    let prepared = a
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .prepare_shared_reading_job(target, created.blob.hash.clone(), &basis)
        .unwrap();
    let (input, _, leaf) = prepared
        .decode(&crate::daemon::shared_blobs::KoruReferences, |_, _| {
            Ok("application/pdf".into())
        })
        .unwrap();
    let mut job = input.verify(objects.as_ref()).unwrap();
    let doc = ReadingDoc::from_doc(leaf.unwrap());
    let before = doc.doc().oplog_vv();
    doc.put_pages(
        created.blob.hash.as_str(),
        GENERATION,
        &[(2, &PageText::new("next scoped batch"))],
        Some(2),
    )
    .unwrap();
    a.fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .commit_shared_reading_job(
            &mut job,
            doc.export_updates_since(&before).unwrap(),
            doc.doc().oplog_vv().encode(),
            doc.doc().oplog_frontiers().encode(),
            at(),
        )
        .unwrap();
    assert!(
        a.fixture
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .publish_shared_reading(changed, || panic!("the leaf changed after decode"))
            .is_err()
    );

    let shared = AttachmentCopyEndpoint {
        workspace,
        document: created.document,
        genesis: Some(genesis),
    };
    let private = {
        let mut store = b.fixture.state.store.lock().unwrap();
        let workspace = b.fixture.workspace;
        let document = page_with_picture(
            &mut store,
            workspace,
            "Private destination",
            &created.blob.hash,
        );
        AttachmentCopyEndpoint {
            workspace,
            document,
            genesis: None,
        }
    };
    let listed = b
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .documents(workspace)
        .unwrap();
    let entry = listed
        .iter()
        .find(|entry| entry.id == created.document)
        .unwrap();
    assert_eq!(entry.mime.as_deref(), Some("application/pdf"));
    assert_eq!(
        viewer
            .begin_attachment_file(workspace, genesis, intent(), None)
            .await
            .err()
            .unwrap()
            .code(),
        Code::Forbidden
    );
    let snapshot = b
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .snapshot(workspace, created.document)
        .unwrap();
    let content = koru_core::schema::WorkspaceDoc::from_snapshot(&snapshot).unwrap();
    let node = content
        .read(koru_core::ids::NodeId::from_uuid(
            created.document.as_uuid(),
        ))
        .unwrap();
    assert_eq!(node.kind, koru_core::node::Kind::File);
    assert_eq!(blob_rows(root_b.path(), workspace), 0);

    let scope = AttachmentScope {
        workspace,
        genesis,
        document: created.document,
        hash: created.blob.hash.clone(),
    };
    let mut stream = viewer.stream_attachment(scope).await.unwrap();
    let mut received = Vec::new();
    loop {
        match stream.pieces.recv().await.unwrap().unwrap() {
            AttachmentStreamPiece::Bytes(bytes) => received.extend(bytes),
            AttachmentStreamPiece::End => break,
        }
    }
    assert_eq!(received, bytes);
    assert_eq!(blob_rows(root_b.path(), workspace), 1);
    assert!(crate::readings::run_shared_reading_stub(&b.fixture.state, scoped.clone()).is_empty());
    let request = CopyAttachment {
        source: shared,
        target: private,
        hash: created.blob.hash.clone(),
        expected_target: None,
    };
    assert_eq!(
        viewer.copy_attachment(request).await.unwrap().hash,
        created.blob.hash
    );
    let reverse = CopyAttachment {
        source: private,
        target: shared,
        hash: created.blob.hash.clone(),
        expected_target: None,
    };
    assert_eq!(
        viewer.copy_attachment(reverse).await.unwrap_err().code(),
        Code::Forbidden
    );
    // The same local bytes do not grant OCR for another parent, and an
    // admitted job cannot write its initial leaf after demotion.
    set_role(&a, b.profile(), Role::Editor).await;
    let local_basis = || {
        b.fixture
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .local_sharing(workspace)
            .unwrap()
            .unwrap()
            .publication_basis
    };
    eventually(|| local_basis().is_some()).await;
    let editor = local_basis().unwrap();
    let sibling = b
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .create_document(workspace, "Unproven sibling", "page", None, None, at())
        .unwrap()
        .0;
    paste_picture(&b, workspace, sibling, &created.blob.hash);
    let denied = b
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .prepare_shared_reading_job(
            Target {
                resource: sibling,
                ..target
            },
            created.blob.hash.clone(),
            &editor,
        )
        .unwrap()
        .decode(&crate::daemon::shared_blobs::KoruReferences, |_, _| {
            Ok("image/png".into())
        });
    assert_eq!(denied.err().unwrap().code(), Code::BlobNotFound);

    let new_file = viewer
        .begin_attachment_file(
            workspace,
            genesis,
            AttachmentFileIntent {
                idempotency_key: "late editor job".into(),
                ..intent()
            },
            Some(editor.clone()),
        )
        .await
        .unwrap();
    let new_file = viewer
        .finish_attachment_file(
            new_file
                .write(b"independent file")
                .unwrap()
                .finish()
                .unwrap(),
        )
        .await
        .unwrap();
    let original = b
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .prepare_shared_reading_job(
            Target {
                resource: new_file.document,
                ..target
            },
            new_file.blob.hash.clone(),
            &editor,
        )
        .unwrap();
    let (input, _, no_leaf) = original
        .decode(&crate::daemon::shared_blobs::KoruReferences, |_, _| {
            Ok("application/pdf".into())
        })
        .unwrap();
    assert!(no_leaf.is_none());
    let mut late = input
        .verify(b.fixture.state.shared_blob_objects().unwrap().as_ref())
        .unwrap();
    // Leave bytes in the backend-owned writer stage without completing it.
    // The retained File remains named after removal, with no local proof.
    eventually(|| {
        b.fixture
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .snapshot(workspace, incomplete.document)
            .is_ok()
    })
    .await;
    let stage = viewer
        .begin_attachment_upload(
            koru_store_wire::AttachmentTarget {
                workspace,
                genesis,
                document: incomplete.document,
            },
            Some(editor.clone()),
        )
        .await
        .unwrap();
    let incomplete_stage = stage.write(&unread[..8]).unwrap();
    assert!(!holds_object(root_b.path(), &incomplete.blob.hash));

    set_role(&a, b.profile(), Role::Viewer).await;
    eventually(|| local_basis().is_none()).await;
    let late_doc = ReadingDoc::new();
    let zero = late_doc.doc().oplog_vv();
    late_doc
        .begin(new_file.blob.hash.as_str(), &ReaderId::text(), GENERATION)
        .unwrap();
    assert!(
        b.fixture
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .commit_shared_reading_job(
                &mut late,
                late_doc.export_updates_since(&zero).unwrap(),
                late_doc.doc().oplog_vv().encode(),
                late_doc.doc().oplog_frontiers().encode(),
                at()
            )
            .is_err()
    );
    assert!(!late.has_leaf());

    remove(&a, b.profile()).await;
    let own_basis = || {
        b.fixture
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .local_sharing_or_ended(workspace)
            .ok()
            .flatten()
            .and_then(|standing| standing.own_copy_basis)
    };
    eventually(|| own_basis().is_some()).await;
    let first_ended = own_basis().unwrap();
    assert!(viewer.stream_attachment(scoped.clone()).await.is_err());
    let range = viewer
        .own_copy_range(scoped.clone(), Some(first_ended), 0, 4)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(range, koru_store_core::shared_blobs::BlobValue::Range { bytes: Some(found), .. } if found == &bytes[..4])
    );
    let retained = viewer
        .own_copy_stream(scoped.clone(), Some(first_ended))
        .await
        .unwrap();
    assert_eq!(retained.size, bytes.len() as u64);
    assert_eq!(collect_own_copy_body(retained).await, bytes);
    let missing = AttachmentScope {
        document: incomplete.document,
        hash: incomplete.blob.hash.clone(),
        ..scoped.clone()
    };
    assert!(
        viewer
            .own_copy_stream(missing, Some(first_ended))
            .await
            .is_err()
    );
    let archive = collect_own_copy_body(
        viewer
            .own_copy_export(workspace, Some(first_ended))
            .await
            .unwrap(),
    )
    .await;
    let archive = koru_store_wire::bundle::decode(&archive).unwrap();
    assert_ne!(archive.manifest.workspace, workspace);
    assert!(
        archive
            .manifest
            .blobs
            .iter()
            .all(|blob| blob.filename.is_none() && blob.attributes.is_empty())
    );
    assert!(
        archive
            .blobs
            .iter()
            .any(|(hash, payload)| *hash == created.blob.hash && payload == bytes)
    );
    assert!(
        !archive
            .blobs
            .iter()
            .any(|(hash, _)| *hash == incomplete.blob.hash)
    );
    assert!(!holds_object(root_b.path(), &incomplete.blob.hash));
    let manifest = archive
        .manifest
        .documents
        .iter()
        .find(|entry| entry.kind == koru_store_core::model::DocumentKind::Manifest)
        .unwrap()
        .id;
    let manifest =
        koru_store_core::manifest::Manifest::from_snapshot(archive.snapshot_of(manifest).unwrap())
            .unwrap();
    assert!(
        manifest
            .entries()
            .iter()
            .any(|entry| entry.title == "Incomplete.bin")
    );
    assert!(
        manifest
            .entries()
            .iter()
            .all(|entry| entry.kind != koru_store_core::shared_blobs::READING_KIND)
    );
    drop(incomplete_stage);

    let (captured_blob, captured_archive) = {
        let mut store = b.fixture.state.store.lock().unwrap();
        let mut client = store.local_client();
        let blob = client
            .prepare_own_copy_blob(target, created.blob.hash.clone(), Some(&first_ended))
            .unwrap();
        (
            blob,
            client
                .prepare_own_copy_export(workspace, at(), Some(&first_ended))
                .unwrap(),
        )
    };
    let captured_blob = captured_blob
        .check(&crate::daemon::shared_blobs::KoruReferences)
        .unwrap();
    rejoin(&a, &b, MemberRole::Viewer).await;
    {
        let mut store = b.fixture.state.store.lock().unwrap();
        let mut client = store.local_client();
        assert!(
            client
                .publish_own_copy_blob(&captured_blob, &mut || panic!(
                    "old copy stream cannot publish after rejoin"
                ))
                .is_err()
        );
        assert!(
            client
                .publish_own_copy_export(
                    &captured_archive,
                    koru_store_core::service::OwnCopyExportPiece::End(&[]),
                    &mut || panic!("old copy export cannot publish after rejoin"),
                )
                .is_err()
        );
    }
    a.host
        .start_live(workspace, b.profile(), b.address().await)
        .unwrap();
    one_session(&a, &b).await;
    remove(&a, b.profile()).await;
    eventually(|| own_basis().is_some()).await;
    let second_ended = own_basis().unwrap();
    assert_ne!(first_ended, second_ended);
    assert!(
        viewer
            .own_copy_export(workspace, Some(first_ended))
            .await
            .is_err()
    );
    assert!(
        viewer
            .own_copy_range(scoped, Some(first_ended), 0, 4)
            .await
            .is_err()
    );
    drop(writer);
    drop(viewer);
    b.stop().await;
    a.stop().await;
}

async fn collect_own_copy_body(
    mut stream: koru_store_api::routes::workspaces::invitations::AttachmentStream,
) -> Vec<u8> {
    use koru_store_api::routes::workspaces::invitations::AttachmentStreamPiece;
    let mut bytes = Vec::new();
    loop {
        match stream
            .pieces
            .recv()
            .await
            .expect("former copy must publish End")
            .unwrap()
        {
            AttachmentStreamPiece::Bytes(chunk) => bytes.extend(chunk),
            AttachmentStreamPiece::End => {
                assert_eq!(bytes.len() as u64, stream.size);
                return bytes;
            }
        }
    }
}
