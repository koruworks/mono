// SPDX-License-Identifier: MPL-2.0

//! A collaborator's change to the shared Manifest (payload `04`'s Store
//! phases): who may make one, what it may change, and what a new document
//! is on arrival. Store policy under a controlled LocalMember/authority, as
//! `live_content` is; not a claim about the network.
use super::*;
use koru_store_core::model::DocumentEntry;
use koru_store_core::ports::{Catalog, UpdateBatch};
use koru_store_core::scoped_content::{
    AccessFence, Carrier, Ceiling, ContentBatch, Context, Target,
};
use koru_store_core::service::{CommittedManifestImport, ManifestStaging};

fn remove(f: &mut Fixture, profile: ProfileId, grant: FactId) {
    let fact = f.sign(
        &[grant],
        Action::Remove {
            target: profile,
            expected: Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            },
        },
    );
    f.store
        .apply_governance_fact(&fact, f.keys.as_ref(), at())
        .unwrap();
}

fn context(f: &mut Fixture, profile: ProfileId, grant: FactId) -> Context {
    let manifest = f.manifest_id();
    Context {
        target: Target {
            workspace: f.workspace,
            resource: manifest,
            genesis: f.genesis.id().unwrap(),
        },
        actor: bound(profile, [2; 16]),
        generation: Generation::Granted(grant),
        ceiling: Ceiling::Write,
        carrier: Carrier::Collaborator {
            endpoint_id: [2; 32],
        },
        fence: AccessFence::default(),
    }
}

/// The peer's replica of the Manifest: this side's, under its own peer id.
fn peer_replica(f: &mut Fixture) -> Manifest {
    f.manifest_client(909)
}

fn stage(
    f: &mut Fixture,
    peer: &Context,
    replica: &Manifest,
    before: &loro::VersionVector,
) -> Result<koru_store_core::service::StagedManifestImport> {
    let prepared = f.store.prepare_collaborator_manifest_import(
        peer.target,
        peer,
        replica.version(),
        replica.export_updates_since(before).unwrap(),
        f.keys.as_ref(),
    )?;
    match prepared.stage_within(u64::MAX, &mut 0)? {
        ManifestStaging::Staged(staged) => Ok(staged),
        ManifestStaging::OverBudget { .. } => panic!("no budget was given"),
    }
}

/// Prepare, stage and commit the change `replica` holds beyond `before`.
fn receive(
    f: &mut Fixture,
    peer: &Context,
    replica: &Manifest,
    before: &loro::VersionVector,
) -> Result<CommittedManifestImport> {
    let staged = stage(f, peer, replica, before)?;
    f.store
        .commit_collaborator_manifest_import(staged, f.keys.as_ref(), &mut || Ok(()), at())
}

fn manifest_version(f: &mut Fixture) -> Vec<u8> {
    let id = f.manifest_id();
    f.repo().document(id).unwrap().unwrap().version_vector
}

fn listed(f: &mut Fixture) -> Vec<DocumentEntry> {
    f.store.local_client().documents(f.workspace).unwrap()
}

/// The raw Loro meta map of the node naming `id` in `replica`.
fn node_meta(replica: &Manifest, id: DocumentId) -> loro::LoroMap {
    let (doc, _) = replica.pending_source();
    let tree = doc.get_tree("documents");
    tree.nodes()
        .into_iter()
        .filter(|tid| !tree.is_node_deleted(tid).unwrap())
        .map(|tid| tree.get_meta(tid).unwrap())
        .find(|meta| {
            meta.get("doc_id")
                .and_then(|value| value.into_value().ok())
                .is_some_and(|value| value == loro::LoroValue::from(id.to_storage()))
        })
        .expect("a node names it")
}

#[test]
fn an_editors_create_rename_trash_and_restore_cross_and_the_new_document_is_empty() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&mut f, editor, grant);
    let mut replica = peer_replica(&mut f);
    let before = replica.version();
    let created = DocumentId::new();
    replica
        .add_document(created, "Made over there", "page", None)
        .unwrap();
    replica
        .rename_document(f.page, "Renamed over there")
        .unwrap();
    let committed = receive(&mut f, &peer, &replica, &before).unwrap();
    assert_eq!(committed.added(), &[created]);
    assert_eq!(committed.source_version(), &replica.version());

    let entries = listed(&mut f);
    let made = entries.iter().find(|entry| entry.id == created).unwrap();
    assert_eq!(made.title, "Made over there");
    assert_eq!(made.kind, "page");
    assert!(
        entries
            .iter()
            .any(|entry| entry.id == f.page && entry.title == "Renamed over there")
    );
    // Described as this workspace's content, planted as an empty row, and
    // located in this workspace by the catalog (Q56).
    let descriptor = f.descriptor(created).expect("described");
    assert_eq!(descriptor.kind, ResourceKind::Content);
    assert_eq!(descriptor.workspace, f.workspace);
    let row = f.repo().document(created).unwrap().expect("planted");
    assert!(row.version_vector.is_empty());
    assert_eq!(
        crate::SqliteCatalog::in_named_memory(&f.catalog)
            .unwrap()
            .locate(created)
            .unwrap(),
        Some(f.workspace)
    );
    let empty = f
        .store
        .local_client()
        .snapshot(f.workspace, created)
        .unwrap();
    let opened = loro::LoroDoc::new();
    opened.import(&empty).unwrap();
    assert!(opened.oplog_vv().is_empty());
    // The journal row records the delivering peer as a collaborator.
    let manifest = f.manifest_id();
    assert!(
        f.repo()
            .updates_after(manifest, None)
            .unwrap()
            .iter()
            .any(|row| matches!(
                &row.origin,
                UpdateOrigin::SharedContentV1 { delivery }
                    if delivery.actor == peer.actor && delivery.carrier == peer.carrier
            ))
    );

    // The same change again is held; trash and restore cross too.
    let staged = f
        .store
        .prepare_collaborator_manifest_import(
            peer.target,
            &peer,
            replica.version(),
            replica.export_updates_since(&before).unwrap(),
            f.keys.as_ref(),
        )
        .unwrap();
    assert!(staged.holds_source());
    let before = replica.version();
    replica.trash_document(created, at(), None).unwrap();
    receive(&mut f, &peer, &replica, &before).unwrap();
    assert!(
        listed(&mut f)
            .iter()
            .any(|entry| entry.id == created && entry.trashed_at.is_some())
    );
    let before = replica.version();
    replica.restore_document(created).unwrap();
    assert!(
        receive(&mut f, &peer, &replica, &before)
            .unwrap()
            .added()
            .is_empty()
    );
    assert!(
        listed(&mut f)
            .iter()
            .any(|entry| entry.id == created && entry.trashed_at.is_none())
    );

    // Its content follows as an ordinary content transfer.
    let content = loro::LoroDoc::new();
    content.set_peer_id(505).unwrap();
    content.get_text("text").insert(0, "filled in").unwrap();
    content.commit();
    let mut writer = peer.clone();
    writer.target.resource = created;
    let staged = f
        .store
        .prepare_collaborator_import(
            writer.target,
            &writer,
            content.oplog_vv(),
            ContentBatch {
                frames: vec![content.export(loro::ExportMode::all_updates()).unwrap()],
                reported_author: None,
            },
            f.keys.as_ref(),
            at(),
        )
        .unwrap()
        .stage()
        .unwrap();
    f.store
        .commit_collaborator_import(staged, f.keys.as_ref(), &mut || Ok(()))
        .unwrap();

    // And all of it survives a restart.
    let mut reopened = f.reopen();
    let entries = reopened.local_client().documents(f.workspace).unwrap();
    assert!(entries.iter().any(|entry| entry.id == created));
    let filled = reopened
        .local_client()
        .snapshot(f.workspace, created)
        .unwrap();
    let opened = loro::LoroDoc::new();
    opened.import(&filled).unwrap();
    assert_eq!(opened.get_text("text").to_string(), "filled in");
}

#[test]
fn a_viewer_a_removed_member_and_a_stranger_cannot_change_the_manifest() {
    let mut f = Fixture::format_three();
    let (viewer, viewer_grant) = f.member(Role::Viewer);
    let (removed, removed_grant) = f.member(Role::Editor);
    remove(&mut f, removed, removed_grant);
    let stranger = ProfileId::new();
    let before_version = manifest_version(&mut f);
    for (who, peer) in [
        ("a Viewer", context(&mut f, viewer, viewer_grant)),
        ("a removed member", context(&mut f, removed, removed_grant)),
        ("a stranger", context(&mut f, stranger, removed_grant)),
    ] {
        let mut replica = peer_replica(&mut f);
        let before = replica.version();
        replica
            .add_document(DocumentId::new(), "Not allowed", "page", None)
            .unwrap();
        let error = receive(&mut f, &peer, &replica, &before)
            .err()
            .unwrap_or_else(|| panic!("{who}'s change was accepted"));
        assert_eq!(error.code(), Code::Forbidden, "{who}: {error:?}");
    }
    assert_eq!(manifest_version(&mut f), before_version);
}

#[test]
fn a_writer_removed_or_demoted_while_its_change_is_judged_commits_nothing() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&mut f, editor, grant);
    let mut replica = peer_replica(&mut f);
    let before = replica.version();
    let created = DocumentId::new();
    replica.add_document(created, "Late", "page", None).unwrap();
    let staged = stage(&mut f, &peer, &replica, &before).unwrap();
    let version = manifest_version(&mut f);
    remove(&mut f, editor, grant);
    let error = f
        .store
        .commit_collaborator_manifest_import(staged, f.keys.as_ref(), &mut || Ok(()), at())
        .err()
        .expect("a removal during the judgement refuses the change");
    assert!(
        matches!(error.code(), Code::IdempotencyConflict | Code::Forbidden),
        "{error:?}"
    );
    assert_eq!(manifest_version(&mut f), version);
    assert!(f.descriptor(created).is_none());
    assert!(f.repo().document(created).unwrap().is_none());
}

#[test]
fn a_manifest_change_cannot_smuggle_settings_the_sharing_stamp_or_an_authority_id() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&mut f, editor, grant);
    let version = manifest_version(&mut f);

    // The workspace's name, which governance owns once shared.
    let replica = peer_replica(&mut f);
    let before = replica.version();
    replica.set_name("Renamed by a member").unwrap();
    let error = receive(&mut f, &peer, &replica, &before).err().unwrap();
    assert_eq!(Refused::of(&error), Some(Refused::Appearance), "{error:?}");

    // The sharing stamp, which would make every copy read-only.
    let replica = peer_replica(&mut f);
    let before = replica.version();
    let (doc, _) = replica.pending_source();
    doc.get_map("meta")
        .insert("shared_governance", DocumentId::new().to_storage())
        .unwrap();
    doc.commit();
    assert!(receive(&mut f, &peer, &replica, &before).is_err());

    // The governance and Manifest ids, named as documents.
    for reserved in [f.genesis.body.governance, f.manifest_id()] {
        let mut replica = peer_replica(&mut f);
        let before = replica.version();
        replica
            .add_document(reserved, "Authority", "page", None)
            .unwrap();
        let error = receive(&mut f, &peer, &replica, &before).err().unwrap();
        assert_eq!(error.code(), Code::Forbidden, "{error:?}");
    }
    assert_eq!(manifest_version(&mut f), version);
}

#[test]
fn a_manifest_change_cannot_change_a_documents_id_kind_or_type_nor_add_a_second_node() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&mut f, editor, grant);
    let version = manifest_version(&mut f);
    for (what, key, value) in [
        ("its id", "doc_id", DocumentId::new().to_storage()),
        ("its kind", "kind", "canvas".to_owned()),
        ("its type", "mime", "application/octet-stream".to_owned()),
    ] {
        let replica = peer_replica(&mut f);
        let before = replica.version();
        let meta = node_meta(&replica, f.page);
        meta.insert(key, value).unwrap();
        replica.pending_source().0.commit();
        let error = stage(&mut f, &peer, &replica, &before)
            .err()
            .unwrap_or_else(|| panic!("changing {what} was accepted"));
        assert_eq!(error.code(), Code::CorruptState, "{what}: {error:?}");
    }
    // A second node naming the page's id, which would take over its row.
    let replica = peer_replica(&mut f);
    let before = replica.version();
    let (doc, _) = replica.pending_source();
    let tree = doc.get_tree("documents");
    let node = tree.create(loro::TreeParentId::Root).unwrap();
    let meta = tree.get_meta(node).unwrap();
    meta.insert("doc_id", f.page.to_storage()).unwrap();
    meta.insert("title", "Usurper").unwrap();
    meta.insert("kind", "page").unwrap();
    doc.commit();
    let error = stage(&mut f, &peer, &replica, &before).err().unwrap();
    assert_eq!(error.code(), Code::CorruptState, "{error:?}");
    assert_eq!(manifest_version(&mut f), version);
}

#[test]
fn a_manifest_change_cannot_delete_for_good_nor_take_another_workspaces_document() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&mut f, editor, grant);
    let version = manifest_version(&mut f);

    // A purge does not cross (Q55).
    let mut replica = peer_replica(&mut f);
    let before = replica.version();
    replica.remove_document(f.page).unwrap();
    let error = receive(&mut f, &peer, &replica, &before).err().unwrap();
    assert_eq!(error.code(), Code::Forbidden, "{error:?}");
    assert!(listed(&mut f).iter().any(|entry| entry.id == f.page));
    assert_eq!(manifest_version(&mut f), version);

    // An id another workspace on this device holds: not moved by naming it.
    let other = f
        .store
        .create_workspace(f.owner.profile, "Private", at())
        .unwrap()
        .id;
    let foreign = f
        .store
        .local_client()
        .create_document(other, "Elsewhere", "page", None, None, at())
        .unwrap()
        .0;
    let private_bytes = f.store.local_client().snapshot(other, foreign).unwrap();
    let mut replica = peer_replica(&mut f);
    let before = replica.version();
    replica
        .add_document(foreign, "Taken", "page", None)
        .unwrap();
    receive(&mut f, &peer, &replica, &before).unwrap();
    assert!(
        f.repo()
            .shared_resource_unavailable(f.genesis.id().unwrap(), foreign)
            .unwrap()
    );
    assert!(f.descriptor(foreign).is_none());
    assert!(f.repo().document(foreign).unwrap().is_none());
    assert_eq!(f.store.locate(foreign).unwrap(), Some(other));
    assert!(
        f.store
            .local_client()
            .snapshot(f.workspace, foreign)
            .is_err()
    );
    assert_eq!(
        f.store.local_client().snapshot(other, foreign).unwrap(),
        private_bytes
    );
    assert_ne!(manifest_version(&mut f), version);
}

/// What an older build could do before Q55: delete a document of a shared
/// workspace for good. Written straight into the Manifest's journal, as
/// that build's own commit would have, and the Store opened again.
fn purge_as_an_older_build(f: &mut Fixture, document: DocumentId) {
    let mut client = f.manifest_client(990);
    let before = client.version();
    client.remove_document(document).unwrap();
    let manifest = f.manifest_id();
    let mut repo = f.repo();
    let receipt = repo.shared_activation().unwrap().unwrap();
    let governance = repo
        .document(receipt.genesis.body.governance)
        .unwrap()
        .unwrap()
        .version_vector;
    let batch = UpdateBatch {
        document: manifest,
        updates: vec![client.export_updates_since(&before).unwrap()],
        version_vector: client.version().encode(),
        frontiers: client.frontiers().encode(),
        received_at: at(),
        origins: vec![UpdateOrigin::SharedContentV1 {
            delivery: koru_store_core::scoped_content::Delivery {
                content_origin: koru_store_core::scoped_content::ContentOrigin::Opaque,
                actor: f.owner.clone(),
                generation: Generation::Initial,
                carrier: Carrier::Store {},
                reported_author: None,
            },
        }],
    };
    repo.commit_shared_local(
        &koru_store_core::shared_local::LocalCommit {
            publication: None,
            kind: ResourceKind::Manifest,
            receipt: &receipt,
            governance_version: loro::VersionVector::decode(&governance).unwrap(),
            batch: &batch,
            descriptors: vec![],
            create: None,
            reading: None,
        },
        &mut || Ok(()),
    )
    .unwrap();
    f.store = f.reopen();
}

#[test]
fn a_document_deleted_for_good_cannot_come_back_through_a_manifest_change() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let gone = f
        .store
        .local_client()
        .create_document(f.workspace, "Gone", "page", None, None, at())
        .unwrap()
        .0;
    purge_as_an_older_build(&mut f, gone);
    assert!(listed(&mut f).iter().all(|entry| entry.id != gone));
    assert!(f.descriptor(gone).is_some(), "the descriptor outlives it");
    let peer = context(&mut f, editor, grant);
    let version = manifest_version(&mut f);
    let mut replica = peer_replica(&mut f);
    let before = replica.version();
    replica
        .add_document(gone, "Back again", "canvas", None)
        .unwrap();
    let error = receive(&mut f, &peer, &replica, &before).err().unwrap();
    assert_eq!(error.code(), Code::Forbidden, "{error:?}");
    assert!(listed(&mut f).iter().all(|entry| entry.id != gone));
    assert_eq!(manifest_version(&mut f), version);
    // Locally too, whoever sends it.
    let mut client = f.manifest_client(991);
    let before = client.version();
    client
        .add_document(gone, "Back again", "page", None)
        .unwrap();
    assert_eq!(code(f.send_manifest(&client, &before)), Code::Forbidden);
}

#[test]
fn only_a_writer_sends_and_only_what_is_durable_goes_out() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&mut f, editor, grant);
    // A local rename applied but not yet flushed is not exported.
    let mut client = f.manifest_client(992);
    let before = client.version();
    client.rename_document(f.page, "Not yet committed").unwrap();
    let manifest = f.manifest_id();
    let publication = f.publication(manifest).unwrap();
    f.store
        .local_client_with_publication(publication.clone())
        .apply_update(
            f.workspace,
            manifest,
            client.export_updates_since(&before).unwrap(),
            at(),
            UpdateOrigin::Store,
        )
        .unwrap();
    let prepared = f
        .store
        .prepare_collaborator_manifest_snapshot(peer.target, &peer, f.keys.as_ref())
        .unwrap();
    assert!(!prepared.version().includes_vv(&client.version()));
    assert!(prepared.resources().contains(&f.page));
    let exported = prepared
        .export_since(&loro::VersionVector::default())
        .unwrap();
    let seen = Manifest::from_snapshot(&exported.bytes).unwrap();
    assert!(
        seen.entries()
            .iter()
            .all(|entry| entry.title != "Not yet committed")
    );
    // While that window is open, an incoming change waits.
    let mut replica = peer_replica(&mut f);
    let before_peer = replica.version();
    replica
        .add_document(DocumentId::new(), "Waits", "page", None)
        .unwrap();
    assert_eq!(
        stage(&mut f, &peer, &replica, &before_peer)
            .err()
            .expect("a change waits while a local window is open")
            .code(),
        Code::IdempotencyConflict
    );
    f.store
        .local_client_with_publication(publication)
        .flush(f.workspace, manifest, at())
        .unwrap();
    // A Viewer here sends nothing, though it reads.
    let (viewer, _) = f.member(Role::Viewer);
    f.act_as(viewer);
    assert!(
        f.store
            .prepare_collaborator_manifest_have(peer.target, &peer, f.keys.as_ref())
            .is_ok()
    );
    assert_eq!(
        f.store
            .prepare_collaborator_manifest_snapshot(peer.target, &peer, f.keys.as_ref())
            .err()
            .expect("a Viewer cannot send a Manifest change")
            .code(),
        Code::Forbidden
    );
}
