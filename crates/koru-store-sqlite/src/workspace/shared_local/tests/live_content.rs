// SPDX-License-Identifier: MPL-2.0

//! Store roles/current-effect policy under controlled LocalMember/authority,
//! not a claim of actual network proof or received-Viewer placement.
use super::*;
use koru_store_core::scoped_content::{
    AccessFence, Carrier, Ceiling, ContentBatch, Context, Target,
};

fn context(f: &Fixture, profile: ProfileId, grant: FactId) -> Context {
    Context {
        target: Target {
            workspace: f.workspace,
            resource: f.page,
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
fn remote(f: &Fixture) -> loro::LoroDoc {
    let doc = f.source.fork();
    doc.set_peer_id(202).unwrap();
    doc.get_text("text").insert(4, " remote").unwrap();
    doc.commit();
    doc
}
fn stage(
    f: &mut Fixture,
    peer: &Context,
    doc: &loro::LoroDoc,
) -> koru_store_core::service::StagedCollaboratorImport {
    f.store
        .prepare_collaborator_import(
            peer.target,
            peer,
            doc.oplog_vv(),
            ContentBatch {
                frames: vec![doc.export(loro::ExportMode::all_updates()).unwrap()],
                reported_author: None,
            },
            f.keys.as_ref(),
            at(),
        )
        .unwrap()
        .stage()
        .unwrap()
}
fn content_version(f: &Fixture) -> Vec<u8> {
    f.repo().document(f.page).unwrap().unwrap().version_vector
}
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

#[test]
fn viewer_can_request_and_receive_owner_data_but_cannot_forward_content() {
    let mut f = Fixture::format_three();
    let (editor, editor_grant) = f.member(Role::Editor);
    let (viewer, _) = f.member(Role::Viewer);
    let peer = context(&f, editor, editor_grant);
    // The placed Owner can export; this is canonical Store data only.
    let prepared = f
        .store
        .prepare_collaborator_snapshot(peer.target, &peer, f.keys.as_ref())
        .unwrap();
    assert_eq!(prepared.export().unwrap().version, f.source.oplog_vv());
    f.act_as(viewer);
    assert_eq!(
        f.store
            .prepare_collaborator_snapshot(peer.target, &peer, f.keys.as_ref())
            .err()
            .expect("Viewer cannot forward Content")
            .code(),
        Code::Forbidden
    );
    // Denied payload export does not invalidate a permitted read session.
    let have = f
        .store
        .prepare_collaborator_have(peer.target, &peer, f.keys.as_ref())
        .unwrap();
    let mut requested = false;
    f.store
        .publish_collaborator_have(&have, f.keys.as_ref(), &mut || Ok(()), &mut || {
            requested = true;
            Ok(())
        })
        .unwrap();
    assert!(requested);
    let doc = remote(&f);
    let staged = stage(&mut f, &peer, &doc);
    let committed = f
        .store
        .commit_collaborator_import(staged, f.keys.as_ref(), &mut || Ok(()))
        .unwrap();
    assert_eq!(committed.source_version(), &doc.oplog_vv());
    let mut ack = false;
    f.store
        .publish_collaborator_receipt(&committed, f.keys.as_ref(), &mut || Ok(()), &mut || {
            ack = true;
            Ok(())
        })
        .unwrap();
    assert!(ack);
    assert!(f.repo().updates_after(f.page, None).unwrap().iter().any(|row| matches!(&row.origin,
        UpdateOrigin::SharedContentV1 { delivery } if delivery.actor == peer.actor && delivery.generation == peer.generation
            && delivery.carrier == peer.carrier)));
}

#[test]
fn a_peer_viewer_cannot_import_and_either_audience_loss_blocks_staged_writer() {
    let mut f = Fixture::format_three();
    let (viewer, grant) = f.member(Role::Viewer);
    let peer = context(&f, viewer, grant);
    let doc = remote(&f);
    let error = f
        .store
        .prepare_collaborator_import(
            peer.target,
            &peer,
            doc.oplog_vv(),
            ContentBatch {
                frames: vec![doc.export(loro::ExportMode::all_updates()).unwrap()],
                reported_author: None,
            },
            f.keys.as_ref(),
            at(),
        )
        .err()
        .expect("peer Viewer is not a writer");
    assert_eq!(error.code(), Code::Forbidden);
    for local_loss in [false, true] {
        let mut f = Fixture::format_three();
        let (editor, grant) = f.member(Role::Editor);
        let (local, local_grant) = f.member(Role::Viewer);
        let peer = context(&f, editor, grant);
        if local_loss {
            f.act_as(local);
        }
        let doc = remote(&f);
        let staged = stage(&mut f, &peer, &doc);
        let before = content_version(&f);
        if local_loss {
            remove(&mut f, local, local_grant);
        } else {
            remove(&mut f, editor, grant);
        }
        assert_eq!(
            f.store
                .commit_collaborator_import(staged, f.keys.as_ref(), &mut || Ok(()))
                .err()
                .expect("changed audience must refuse old staged bytes")
                .code(),
            Code::IdempotencyConflict
        );
        assert_eq!(content_version(&f), before);
    }
}

#[test]
fn final_control_failure_is_inside_both_writers_and_commits_nothing() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&f, editor, grant);
    let doc = remote(&f);
    let staged = stage(&mut f, &peer, &doc);
    let before = content_version(&f);
    let other_workspace = connect(&f.backend.uri(f.workspace));
    let other_catalog = crate::db::open_named_memory(&f.catalog).unwrap();
    let error = f
        .store
        .commit_collaborator_import(staged, f.keys.as_ref(), &mut || {
            for error in [
                other_workspace
                    .execute("UPDATE loro_documents SET updated_at=updated_at", [])
                    .unwrap_err(),
                other_catalog
                    .execute("UPDATE store_state SET value=value", [])
                    .unwrap_err(),
            ] {
                assert!(matches!(
                    error.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ));
            }
            Err(Error::bare(Code::Forbidden))
        })
        .err()
        .expect("original control was lost");
    assert_eq!(error.code(), Code::Forbidden);
    assert_eq!(content_version(&f), before);
}

#[test]
fn accepted_remote_import_preserves_an_unflushed_local_window_and_have_is_durable_only() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&f, editor, grant);
    let publication = f.publication(f.page).unwrap();
    let local = f.source.fork();
    local.set_peer_id(303).unwrap();
    local.get_text("text").insert(4, " local").unwrap();
    local.commit();
    f.store
        .local_client_with_publication(publication.clone())
        .apply_update(
            f.workspace,
            f.page,
            local.export(loro::ExportMode::all_updates()).unwrap(),
            at(),
            UpdateOrigin::Store,
        )
        .unwrap();
    let have = f
        .store
        .prepare_collaborator_have(peer.target, &peer, f.keys.as_ref())
        .unwrap();
    assert!(!have.version().includes_vv(&local.oplog_vv()));
    let doc = remote(&f);
    let staged = stage(&mut f, &peer, &doc);
    f.store
        .commit_collaborator_import(staged, f.keys.as_ref(), &mut || Ok(()))
        .unwrap();
    f.store
        .local_client_with_publication(publication)
        .flush(f.workspace, f.page, at())
        .unwrap();
    let state = f.repo().document(f.page).unwrap().unwrap();
    let actual = loro::VersionVector::decode(&state.version_vector).unwrap();
    assert!(actual.includes_vv(&doc.oplog_vv()));
    assert!(actual.includes_vv(&local.oplog_vv()));
    let snapshot = f
        .reopen()
        .local_client()
        .snapshot(f.workspace, f.page)
        .unwrap();
    let merged = loro::LoroDoc::new();
    merged.import(&snapshot).unwrap();
    let text = merged.get_text("text").to_string();
    assert!(text.contains("remote") && text.contains("local"), "{text}");
}

struct AfterEffect<'a>(&'a dyn Authority);
impl Authority for AfterEffect<'_> {
    fn verify_history(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        message: &[u8],
        signature: &[u8],
    ) -> Result<()> {
        self.0.verify_history(workspace, actor, message, signature)
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()> {
        self.0.check_current(workspace, actor)
    }
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
        self.0.check_activation(basis)
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.0.with_current(workspace, actor, &mut || {
            effect()?;
            Err(Error::bare(Code::StorageFailed))
        })
    }
}

#[test]
fn durable_but_uncertain_import_returns_no_receipt_and_keeps_cache_and_local_origins_coherent() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&f, editor, grant);
    let publication = f.publication(f.page).unwrap();
    let local = f.source.fork();
    local.set_peer_id(303).unwrap();
    local.get_text("text").insert(4, " local").unwrap();
    local.commit();
    f.store
        .local_client_with_publication(publication.clone())
        .apply_update(
            f.workspace,
            f.page,
            local.export(loro::ExportMode::all_updates()).unwrap(),
            at(),
            UpdateOrigin::Store,
        )
        .unwrap();
    let doc = remote(&f);
    let staged = stage(&mut f, &peer, &doc);
    let keys = f.keys.clone();
    let error = f
        .store
        .commit_collaborator_import(staged, &AfterEffect(keys.as_ref()), &mut || Ok(()))
        .err()
        .expect("outer failure cannot return an ACK receipt");
    assert_eq!(error.code(), Code::StorageFailed);
    let before_flush = f.repo().updates_after(f.page, None).unwrap();
    let remote_row = before_flush
        .iter()
        .find(|row| {
            matches!(&row.origin,
        UpdateOrigin::SharedContentV1 { delivery } if delivery.actor == peer.actor)
        })
        .unwrap();
    let remote_bytes = remote_row.bytes.clone();
    let remote_origin = remote_row.origin.clone();
    f.store
        .local_client_with_publication(publication)
        .flush(f.workspace, f.page, at())
        .unwrap();
    let after = f.repo().updates_after(f.page, None).unwrap();
    let remote_rows: Vec<_> = after
        .iter()
        .filter(|row| {
            matches!(&row.origin,
        UpdateOrigin::SharedContentV1 { delivery } if delivery.actor == peer.actor)
        })
        .collect();
    assert_eq!(remote_rows.len(), 1);
    assert_eq!(remote_rows[0].bytes, remote_bytes);
    assert_eq!(remote_rows[0].origin, remote_origin);
    let state = f.repo().document(f.page).unwrap().unwrap();
    let actual = loro::VersionVector::decode(&state.version_vector).unwrap();
    assert!(actual.includes_vv(&doc.oplog_vv()) && actual.includes_vv(&local.oplog_vv()));
}
