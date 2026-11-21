// SPDX-License-Identifier: MPL-2.0

//! Remove copy and Export for a former member's own copy, through the routes
//! the app uses: the Trash and its 30-day retention, the restore that brings
//! the copy back with the work it held, the purge that waits for anything
//! still using the id, the count the confirmation states, and the private
//! bundle an export writes. Every refusal a current member, a never-member,
//! another device and a non-local caller must meet is here too.

use super::*;
use koru_store_core::bundle::ImportMode;
use koru_store_core::local_pending::{
    LocalPendingBranchId, LocalPendingHoldReason, LocalPublicationV1,
};
use koru_store_core::service::TRASH_RETENTION_MS;

/// An Editor who registered `branches` pending branches on the page while a
/// member, then was removed by the Owner. Each branch is then held, as the
/// Store does when the removed member's work is refused. The acting member
/// is that Editor from here on.
fn removed_editor_holding(f: &Fixture, branches: usize) -> ProfileId {
    let (editor, grant) = f.member(Role::Editor);
    f.act_as(editor);
    let basis = f
        .store()
        .local_client()
        .local_sharing(f.workspace)
        .unwrap()
        .unwrap()
        .publication_basis
        .expect("an Editor writes");
    let publications: Vec<LocalPublicationV1> = (0..branches)
        .map(|_| {
            let publication = LocalPublicationV1 {
                branch_id: LocalPendingBranchId::new(),
                basis: basis.clone(),
            };
            f.store()
                .local_client()
                .admit_local_pending_room(&publication, Some(f.page), true, true)
                .expect("registered while a member");
            publication
        })
        .collect();
    let remove = f.sign(
        &[grant],
        Action::Remove {
            target: editor,
            expected: Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            },
        },
    );
    f.store()
        .apply_governance_fact(&remove, f.keys.as_ref(), at())
        .unwrap();
    for publication in &publications {
        f.store()
            .local_client()
            .hold_registered_publication(
                f.workspace,
                publication,
                LocalPendingHoldReason::ObservedDenied,
            )
            .unwrap();
    }
    editor
}

fn held(f: &Fixture) -> Vec<DocumentId> {
    f.store()
        .local_client()
        .held_branch_documents(f.workspace)
        .unwrap()
}

/// The shared manifest's own history position, as the repository holds it:
/// a deletion hint written into it would move this.
fn manifest_position(f: &Fixture) -> loro::VersionVector {
    let manifest = f.store().local_client().manifest_id(f.workspace).unwrap();
    let bytes = f
        .store()
        .local_client()
        .snapshot(f.workspace, manifest)
        .unwrap();
    let doc = loro::LoroDoc::new();
    doc.import(&bytes).unwrap();
    doc.oplog_vv()
}

fn deleted_at(f: &Fixture) -> Option<Timestamp> {
    f.store()
        .workspace_including_deleted(f.workspace)
        .unwrap()
        .deleted_at
}

async fn delete_route(f: &Fixture) -> (axum::http::StatusCode, serde_json::Value) {
    status_and_body(
        &f.state,
        "DELETE",
        format!("/v1/workspaces/{}", f.workspace.to_storage()),
        None,
    )
    .await
}

/// The route the gateway's supervised soft delete calls, which is the one
/// the app's Remove copy reaches.
async fn delete_replacing_route(f: &Fixture) -> (axum::http::StatusCode, serde_json::Value) {
    status_and_body(
        &f.state,
        "POST",
        format!(
            "/v1/workspaces/{}/delete-replacing",
            f.workspace.to_storage()
        ),
        Some(serde_json::json!({"name": "unused", "force": true})),
    )
    .await
}

async fn restore_route(f: &Fixture) -> (axum::http::StatusCode, serde_json::Value) {
    status_and_body(
        &f.state,
        "POST",
        format!("/v1/workspaces/{}/restore", f.workspace.to_storage()),
        None,
    )
    .await
}

/// **Remove copy, end to end.** The never-sent count is right (zero, then
/// one document however many branches it holds); the copy goes to the
/// Trash through the ordinary route without the shared manifest being
/// written; nothing is destroyed one millisecond before the retention ends;
/// a restore brings the copy back with its Held branches and content as they
/// were; removed again, the purge after the retention still holds it in the
/// Trash, because nothing can yet say it was removed on this device (Q58),
/// and a restore then brings it back whole once more.
#[tokio::test]
async fn a_former_members_copy_trashes_restores_intact_and_is_never_purged_automatically() {
    let f = Fixture::new();
    let (other, _) = f.member(Role::Viewer);
    f.act_as(other);
    assert_eq!(
        f.store()
            .local_client()
            .held_branch_documents(f.workspace)
            .unwrap(),
        Vec::<DocumentId>::new(),
        "a member with nothing refused counts zero"
    );
    removed_editor_holding(&f, 2);
    assert_eq!(
        held(&f),
        vec![f.page],
        "two Held branches on one document are one document"
    );
    let content = f
        .store()
        .local_client()
        .snapshot(f.workspace, f.page)
        .unwrap();
    let manifest = manifest_position(&f);

    // First through the gateway's route, which is the app's Remove copy.
    let (status, body) = delete_replacing_route(&f).await;
    assert!(status.is_success(), "{status}: {body}");
    let trashed = deleted_at(&f).expect("the copy is in the Trash");
    assert!(
        f.store().workspace(f.workspace).is_err(),
        "a trashed copy leaves the ordinary listing"
    );

    // Not one millisecond early.
    let early = f
        .store()
        .purge_deleted(Timestamp::from_millis(
            trashed.millis() + TRASH_RETENTION_MS - 1,
        ))
        .unwrap();
    assert!(
        early.purged.is_empty() && early.pending.is_empty(),
        "{early:?}"
    );
    assert!(
        !f.store().workspace_rooms(f.workspace).unwrap().is_empty(),
        "the copy's storage is intact before the retention ends"
    );

    let (status, body) = restore_route(&f).await;
    assert!(status.is_success(), "{status}: {body}");
    assert_eq!(deleted_at(&f), None);
    assert_eq!(held(&f), vec![f.page], "the Held branches came back");
    assert_eq!(
        f.store()
            .local_client()
            .snapshot(f.workspace, f.page)
            .unwrap(),
        content,
        "the copy's content came back unchanged"
    );
    assert_eq!(
        manifest_position(&f),
        manifest,
        "the Trash and the restore wrote nothing into the shared manifest"
    );

    // Again, through the plain route this time.
    let (status, body) = delete_route(&f).await;
    assert!(status.is_success(), "{status}: {body}");
    let trashed = deleted_at(&f).expect("the plain route trashed the copy");
    let long_after = Timestamp::from_millis(trashed.millis() + 10 * TRASH_RETENTION_MS);
    // One lock at a time: each guard ends with its own statement.
    let start_up = f.store().purge_deleted(long_after).unwrap();
    let former_only = f.store().purge_deleted_former_copies(long_after).unwrap();
    for outcome in [start_up, former_only] {
        assert!(outcome.purged.is_empty(), "{outcome:?}");
        assert_eq!(
            outcome.held,
            vec![(
                f.workspace,
                koru_store_core::ports::PurgeHold::SharedAuthority
            )],
            "{outcome:?}"
        );
    }
    assert!(
        !f.store().workspace_rooms(f.workspace).unwrap().is_empty(),
        "the copy's storage is intact long after its retention"
    );
    let (status, body) = restore_route(&f).await;
    assert!(status.is_success(), "{status}: {body}");
    assert_eq!(held(&f), vec![f.page], "the Held branches are still there");
    assert_eq!(
        f.store()
            .local_client()
            .snapshot(f.workspace, f.page)
            .unwrap(),
        content
    );
    // The private workspace beside it is untouched.
    assert!(f.store().workspace(f.private).is_ok());
}

/// **A current member's copy cannot be removed.** The Owner, an Editor and a
/// Viewer are refused on both delete routes the app and the gateway use,
/// and the workspace stays live and out of the Trash.
#[tokio::test]
async fn removing_a_current_members_copy_is_refused() {
    let f = Fixture::new();
    let editor = f.member(Role::Editor).0;
    let viewer = f.member(Role::Viewer).0;
    for current in [f.owner.profile, editor, viewer] {
        f.act_as(current);
        let (status, body) = delete_route(&f).await;
        assert!(
            !status.is_success(),
            "{current:?} removed their copy: {body}"
        );
        let (status, body) = status_and_body(
            &f.state,
            "POST",
            format!(
                "/v1/workspaces/{}/delete-replacing",
                f.workspace.to_storage()
            ),
            Some(serde_json::json!({"name": "unused", "force": true})),
        )
        .await;
        assert!(
            !status.is_success(),
            "{current:?} removed their copy through the replacing route: {body}"
        );
        assert_eq!(deleted_at(&f), None);
    }
}

/// **Nobody else removes it either.** A Profile that was never a member, the
/// former member acting from another device, and a caller that is not a
/// local client are each refused; only the former member on the pinned
/// device, through a local client, may.
#[test]
fn another_profile_another_device_and_a_non_local_caller_cannot_remove_the_copy() {
    let f = Fixture::new();
    let editor = removed_editor_holding(&f, 0);

    let stranger = f
        .store()
        .create_profile("Stranger", None, None, Locale::parse("en").unwrap(), at())
        .unwrap()
        .id;
    let actor = bound(stranger, [2; 16]);
    f.keys.actors.lock().unwrap().push(actor.clone());
    f.members.0.lock().unwrap().insert(stranger, actor);
    f.act_as(stranger);
    assert!(
        f.store()
            .local_client()
            .delete_workspace(f.workspace, at())
            .is_err(),
        "a never-member removed someone's copy"
    );

    let elsewhere = bound(editor, [3; 16]);
    f.keys.actors.lock().unwrap().push(elsewhere.clone());
    let pinned = f
        .members
        .0
        .lock()
        .unwrap()
        .insert(editor, elsewhere)
        .unwrap();
    f.act_as(editor);
    assert!(
        f.store()
            .local_client()
            .delete_workspace(f.workspace, at())
            .is_err(),
        "another device of the former member removed the copy"
    );
    f.members.0.lock().unwrap().insert(editor, pinned);

    assert_eq!(
        f.store()
            .delete_workspace(f.workspace, at())
            .unwrap_err()
            .code(),
        Code::ReadOnly,
        "a caller that is not a local client removed the copy"
    );
    assert_eq!(deleted_at(&f), None);
    f.store()
        .local_client()
        .delete_workspace(f.workspace, at())
        .expect("the former member on the pinned device may");
    assert!(deleted_at(&f).is_some());
}

/// An accepted Join of `profile` for the fixture's workspace id, written
/// through the Store's own adoption journal: what a Join in flight leaves.
fn join_in_flight(f: &Fixture, profile: ProfileId) -> koru_store_core::adoption::Job {
    use koru_store_core::admission::{Digest, Invitation, Mode, Request, Target};
    use koru_store_core::adoption::{Consent, Intent, Job};
    let context = f
        .store()
        .prepare_adoption_context(profile, f.workspace)
        .unwrap();
    let consent = Consent {
        workspace: f.workspace,
        genesis: f.genesis.id().unwrap(),
        instance: koru_store_core::ids::AdmissionInvitationId::new(),
        policy: FactId([2; 32]),
        policy_digest: Digest([3; 32]),
        inviter: f.owner.profile,
        role: Role::Viewer,
        mode: Mode::OneOff,
        disclosure: Disclosure {
            history: true,
            trash: true,
        },
        expires_at_ms: i64::MAX,
    };
    let request = Request {
        invitation: Invitation {
            target: Target::Workspace(consent.workspace),
            instance: consent.instance,
            mode: consent.mode,
            policy: Digest(consent.policy.0),
            digest: consent.policy_digest,
            expires_at_ms: consent.expires_at_ms,
        },
        claimant: profile,
        effect: effect_digest(consent.role, consent.disclosure).unwrap(),
    };
    let job = Job::accepted(Intent {
        id: koru_store_core::ids::WorkspaceAdoptionId::new(),
        scope: context.scope(),
        expected_profile: profile,
        actor: context.actor().clone(),
        member_profile: MemberProfile {
            icon: None,
            name: "Joiner".into(),
            color: None,
        },
        endpoint: [6; 32],
        provider_endpoint: [19; 32],
        secret_digest: [17; 32],
        consent,
        request_bytes: request.canonical(),
        request_digest: request.digest(),
        request,
    })
    .unwrap();
    f.store()
        .transition_adoption(None, &job, &mut || Ok(()))
        .unwrap();
    job
}

/// **No purge runs while a Join or a live read holds the workspace, nor
/// after.** With the copy's retention over, a live read of one of its
/// documents (an own-copy room's permit, which a live session's identity
/// also holds) and then a Join in flight for the same workspace id each find
/// the copy held and intact; once both are gone it is still held, because
/// nothing can yet say it was removed on this device (Q58). The in-use
/// refusals behind that check are not reached until it can.
#[tokio::test]
async fn a_purge_never_runs_while_a_join_or_a_live_read_holds_the_workspace() {
    let f = Fixture::new();
    let editor = removed_editor_holding(&f, 1);
    let permit = f
        .store()
        .local_client()
        .prepare_own_copy_read(f.workspace, f.page)
        .unwrap();
    let (status, body) = delete_route(&f).await;
    assert!(status.is_success(), "{status}: {body}");
    let expired = Timestamp::from_millis(deleted_at(&f).unwrap().millis() + TRASH_RETENTION_MS);

    let held_intact = |f: &Fixture, why: &str| {
        let outcome = f.store().purge_deleted(expired).unwrap();
        assert!(outcome.purged.is_empty(), "purged {why}: {outcome:?}");
        assert_eq!(
            outcome.held,
            vec![(
                f.workspace,
                koru_store_core::ports::PurgeHold::SharedAuthority
            )],
            "{why}: {outcome:?}"
        );
        // Read from the storage's own metadata: this fixture's Join belongs
        // to another Profile than the copy's placement, which the ordinary
        // reopen (rightly) treats as inconsistent.
        assert!(
            f.store().is_shared_storage(f.workspace),
            "the copy's storage went {why}"
        );
    };
    held_intact(&f, "under a live read");
    drop(permit);

    let job = join_in_flight(&f, editor);
    held_intact(&f, "under a Join");

    let mut cancelled = job.clone();
    cancelled.revision += 1;
    cancelled.phase = koru_store_core::adoption::Phase::Cancelled;
    f.store()
        .transition_adoption(Some(&job), &cancelled, &mut || Ok(()))
        .unwrap();
    held_intact(&f, "once nothing held it");
}

/// **Export is an ordinary private bundle of the person's own.** A removed
/// Editor's export holds a manifest and the page and nothing else: no
/// governance document, no lineage, no attachments, and a manifest rebuilt
/// without the sharing stamp or any shared history. It names neither the
/// shared workspace's id nor any of its documents' ids. The page is the
/// copy's content. Restored here it is a new private workspace under its
/// own id, beside the copy, which is untouched; restored again it is
/// refused as already here; imported as a duplicate it is another new
/// private workspace. A removed copy in the Trash changes none of that.
#[tokio::test]
async fn a_former_members_export_is_a_private_bundle_under_ids_of_its_own() {
    let f = Fixture::new();
    removed_editor_holding(&f, 1);
    let copy_content = f
        .store()
        .local_client()
        .snapshot(f.workspace, f.page)
        .unwrap();
    let bundle = f
        .store()
        .local_client()
        .export_workspace(f.workspace, at())
        .expect("a former member exports their copy");
    bundle.validate().unwrap();
    let shared_manifest = f.store().local_client().manifest_id(f.workspace).unwrap();
    assert_ne!(
        bundle.manifest.workspace, f.workspace,
        "the shared id was exported"
    );
    assert_eq!(
        bundle.manifest.documents.len(),
        2,
        "only a manifest and the content"
    );
    for document in &bundle.manifest.documents {
        assert!(
            document.id != f.page && document.id != shared_manifest,
            "a shared document id was exported"
        );
        assert_ne!(
            document.kind,
            koru_store_core::model::DocumentKind::Governance,
            "a governance document was exported"
        );
    }
    assert!(
        bundle.manifest.lineage.is_empty(),
        "provenance was exported"
    );
    assert!(bundle.blobs.is_empty() && bundle.manifest.blobs.is_empty());
    let manifest = bundle.manifest_document().expect("a manifest");
    let exported =
        koru_store_core::manifest::Manifest::from_snapshot(bundle.snapshot_of(manifest).unwrap())
            .unwrap();
    assert!(
        !exported.has_shared_history(),
        "the shared history was exported"
    );
    assert_ne!(
        exported.schema_version(),
        Some(koru_store_core::collaboration::SHARED_MANIFEST_FORMAT),
        "the sharing stamp was exported"
    );
    assert_eq!(exported.workspace_id(), Some(bundle.manifest.workspace));
    let page = bundle
        .manifest
        .documents
        .iter()
        .find(|document| document.id != manifest)
        .unwrap()
        .id;
    assert!(exported.contains(page));
    assert_eq!(bundle.snapshot_of(page).unwrap(), copy_content.as_slice());

    let owner = f.store().workspace(f.private).unwrap().owner;
    let restored = f
        .store()
        .import_workspace(&bundle, ImportMode::Restore, owner, at())
        .expect("a Restore lists a new private workspace under the bundle's own id")
        .workspace;
    assert_eq!(restored, bundle.manifest.workspace);
    assert!(
        f.store()
            .local_client()
            .local_sharing(restored)
            .unwrap()
            .is_none(),
        "the restored workspace states a sharing identity"
    );
    assert_eq!(
        f.store()
            .local_client()
            .snapshot(f.workspace, f.page)
            .unwrap(),
        copy_content,
        "the copy changed"
    );
    assert_eq!(
        f.store().locate(f.page).unwrap(),
        Some(f.workspace),
        "the restore took a shared document's route, which a Join would meet"
    );
    assert_eq!(
        f.store()
            .import_workspace(&bundle, ImportMode::Restore, owner, at())
            .unwrap_err()
            .code(),
        Code::WorkspaceExists,
        "restored twice"
    );

    let imported = f
        .store()
        .import_workspace(&bundle, ImportMode::Duplicate, owner, at())
        .expect("a duplicate imports")
        .workspace;
    assert!(
        f.store()
            .local_client()
            .local_sharing(imported)
            .unwrap()
            .is_none(),
        "the imported workspace states a sharing identity"
    );
    let documents = f.store().local_client().documents(imported).unwrap();
    assert_eq!(documents.len(), 1, "{documents:?}");
    // Private through and through: both trash like any private workspace.
    f.store().delete_workspace(imported, at()).unwrap();
    f.store().delete_workspace(restored, at()).unwrap();

    let (status, body) = delete_route(&f).await;
    assert!(status.is_success(), "{status}: {body}");
    assert!(deleted_at(&f).is_some());
}

/// **A current member's export is still refused**, as is a never-member's
/// and a caller that is not a local client; the route answers the same
/// typed refusal it always did for a shared workspace.
#[tokio::test]
async fn a_current_member_a_never_member_and_a_non_local_caller_cannot_export() {
    let f = Fixture::new();
    for current in [f.owner.profile, f.member(Role::Viewer).0] {
        f.act_as(current);
        let refused = f
            .store()
            .local_client()
            .export_workspace(f.workspace, at())
            .unwrap_err();
        assert_eq!(Refused::of(&refused), Some(Refused::Export), "{refused:?}");
        let (status, _) = status_and_body(
            &f.state,
            "POST",
            format!("/v1/workspaces/{}/export", f.workspace.to_storage()),
            None,
        )
        .await;
        assert!(!status.is_success(), "a current member exported");
    }
    let stranger = f
        .store()
        .create_profile("Stranger", None, None, Locale::parse("en").unwrap(), at())
        .unwrap()
        .id;
    let actor = bound(stranger, [2; 16]);
    f.keys.actors.lock().unwrap().push(actor.clone());
    f.members.0.lock().unwrap().insert(stranger, actor);
    f.act_as(stranger);
    assert!(
        f.store()
            .local_client()
            .export_workspace(f.workspace, at())
            .is_err(),
        "a never-member exported"
    );
    removed_editor_holding(&f, 0);
    assert!(
        f.store().export_workspace(f.workspace, at()).is_err(),
        "a caller that is not a local client exported"
    );
    let (status, body) = status_and_body(
        &f.state,
        "POST",
        format!("/v1/workspaces/{}/export", f.workspace.to_storage()),
        None,
    )
    .await;
    // This fixture has no guarded own-copy stream service. Even an entitled
    // former member must not fall back to an unguarded shared bundle.
    assert!(f.state.invitation_service().is_none());
    assert_refused(status, &body, Refused::Export);
}

/// **The daemon's former-copy pass touches former copies and nothing
/// else.** With both a removed copy and a private workspace past their
/// retention, the pass the daemon runs once this device's member can be
/// admitted holds the copy (nothing can say it was removed here) and leaves
/// the private workspace in the Trash for the start-up purge, exactly as
/// before this pass existed.
#[tokio::test]
async fn the_former_copy_pass_considers_only_former_copies() {
    let f = Fixture::new();
    removed_editor_holding(&f, 0);
    let (status, body) = delete_route(&f).await;
    assert!(status.is_success(), "{status}: {body}");
    let trashed = deleted_at(&f).unwrap();
    f.store().delete_workspace(f.private, trashed).unwrap();
    let expired = Timestamp::from_millis(trashed.millis() + TRASH_RETENTION_MS);
    let outcome = f.store().purge_deleted_former_copies(expired).unwrap();
    assert!(outcome.purged.is_empty(), "{outcome:?}");
    assert_eq!(
        outcome.held,
        vec![(
            f.workspace,
            koru_store_core::ports::PurgeHold::SharedAuthority
        )],
        "{outcome:?}"
    );
    assert!(outcome.profiles_purged.is_empty());
    assert!(
        f.store()
            .workspace_including_deleted(f.private)
            .unwrap()
            .deleted_at
            .is_some(),
        "the private workspace was purged by the former-copy pass"
    );
    assert_eq!(
        f.store().purge_deleted(expired).unwrap().purged,
        vec![f.private]
    );
}

// ------------------------------------------------- review: attack tests

/// A Trash fact for the workspace's root unit, authored on another device of
/// the same person and delivered through the root exchange (the path the
/// replication and Cloud adapters use). Returns the deletion's time.
fn deliver_remote_trash(f: &Fixture) -> Timestamp {
    use koru_store_core::root_catalog::{CatalogUnitRef, DeletionRecord, WorkspaceCatalogUnit};
    use koru_store_core::transport::TransportPath;
    let unit = CatalogUnitRef::Workspace {
        workspace: f.workspace,
    };
    let relationship = uuid::Uuid::new_v4();
    let at_ms = 1_000;
    let mut store = f.store();
    // The person paired a second device and chose P2P for this Profile: the
    // root unit of every workspace placed under it travels between them.
    {
        use koru_store_core::transport::{SetTransportMode, TransportMode, TransportSubject};
        let owner = store
            .workspace_including_deleted(f.workspace)
            .unwrap()
            .owner;
        let mut requests = Vec::new();
        for subject in [
            TransportSubject::Profile(owner),
            TransportSubject::Workspace(f.workspace),
        ] {
            requests.push(SetTransportMode {
                subject,
                expected_revision: store.transport_admission(subject).unwrap().revision,
                mode: TransportMode::P2p,
            });
        }
        store.set_transport_modes(&requests).unwrap();
    }
    store.bind_peer_scope(relationship).unwrap();
    let snapshot = store
        .eligible_export_source(unit, TransportPath::Peer)
        .unwrap()
        .expect("the shared workspace's root unit is exportable to a paired device");
    let remote = WorkspaceCatalogUnit::from_snapshot(&snapshot, f.workspace, 4_242).unwrap();
    let before = remote.version();
    remote
        .record_deletion(
            koru_store_core::ids::DeletionId::new(),
            &DeletionRecord::new(at_ms, None),
        )
        .unwrap();
    let update = remote.updates_since(&before).unwrap();
    let staged = store
        .stage_root_unit(relationship, unit, &[update])
        .unwrap();
    store
        .commit_staged_root_unit(relationship, staged, None)
        .unwrap();
    Timestamp::from_millis(at_ms)
}

/// **The residual risk the author names, shown.** The former member never
/// pressed Remove copy on this device. A single (non-batch) Trash fact for
/// the same workspace id arrives from another device of the same person
/// through the root exchange. Nothing distinguishes it from a local Remove
/// copy, so 30 days later the purge re-asks "is this a former member's copy",
/// gets yes, and destroys the copy and its Held branches. The person was
/// never asked here. The purge therefore holds every former copy until it
/// can tell that the copy was removed on this device (Q58).
#[tokio::test]
async fn review_a_remote_trash_fact_never_purges_a_copy_nobody_removed_here() {
    let f = Fixture::new();
    removed_editor_holding(&f, 1);
    let trashed = deliver_remote_trash(&f);
    assert!(
        deleted_at(&f).is_some(),
        "the remote Trash fact landed here"
    );
    let outcome = f
        .store()
        .purge_deleted(Timestamp::from_millis(
            trashed.millis() + TRASH_RETENTION_MS,
        ))
        .unwrap();
    assert!(
        outcome.purged.is_empty(),
        "a copy this device never removed was purged by a Trash fact from elsewhere: {outcome:?}"
    );
}

/// **The same remote Trash fact on a CURRENT member's workspace holds.** The
/// purge re-asks the member question, gets "still a member", and keeps the
/// workspace; the restore (newly allowed for shared storage) brings it back
/// live. Expected to pass: a current member's workspace is never purged this
/// way.
#[tokio::test]
async fn review_a_remote_trash_fact_on_a_current_members_workspace_is_held_and_restorable() {
    let f = Fixture::new();
    let trashed = deliver_remote_trash(&f);
    assert!(deleted_at(&f).is_some());
    let expired = Timestamp::from_millis(trashed.millis() + TRASH_RETENTION_MS);
    let outcome = f.store().purge_deleted(expired).unwrap();
    assert!(outcome.purged.is_empty(), "{outcome:?}");
    assert_eq!(
        outcome.held,
        vec![(
            f.workspace,
            koru_store_core::ports::PurgeHold::SharedAuthority
        )],
        "{outcome:?}"
    );
    let outcome = f.store().purge_deleted_former_copies(expired).unwrap();
    assert!(outcome.purged.is_empty(), "{outcome:?}");
    let (status, body) = restore_route(&f).await;
    assert!(status.is_success(), "{status}: {body}");
    assert_eq!(deleted_at(&f), None);
    assert!(
        f.store()
            .local_client()
            .local_sharing(f.workspace)
            .unwrap()
            .is_some_and(|sharing| sharing.may_write),
        "the Owner's restored workspace is not writable again"
    );
}

/// **A restored former copy stays read-only and unshared for its member.**
/// Restore admits nobody; the copy must come back exactly as a former
/// member's copy: no write, no live session standing, no publication basis.
#[tokio::test]
async fn review_a_restored_former_copy_is_still_read_only() {
    let f = Fixture::new();
    removed_editor_holding(&f, 0);
    let (status, body) = delete_route(&f).await;
    assert!(status.is_success(), "{status}: {body}");
    let (status, body) = restore_route(&f).await;
    assert!(status.is_success(), "{status}: {body}");
    let mut store = f.store();
    let mut client = store.local_client();
    assert!(
        client.local_sharing(f.workspace).is_err(),
        "a restored former copy states a current standing"
    );
    let ended = client
        .local_sharing_or_ended(f.workspace)
        .unwrap()
        .expect("a shared statement");
    assert!(!ended.may_write && ended.publication_basis.is_none());
    assert!(ended.ended.is_some());
    assert!(!client.local_member_may_write(f.workspace));
}

/// **What the private bundle says about other members.** The Owner trashed
/// the page under their own display label while the Editor was a member.
/// The rebuilt private manifest keeps that the page is in the Trash and
/// when, and drops whose label trashed it.
#[tokio::test]
async fn review_the_exported_manifest_carries_no_other_members_label() {
    let f = Fixture::new();
    f.store()
        .local_client()
        .trash_document_entry(f.workspace, f.page, at(), Some("Alice (the Owner)"))
        .expect("the Owner trashes the page");
    removed_editor_holding(&f, 0);
    let bundle = f
        .store()
        .local_client()
        .export_workspace(f.workspace, at())
        .expect("a former member exports their copy");
    // The bundle's own manifest: since the export names ids of its own, the
    // shared manifest's id is not in it.
    let manifest_id = bundle.manifest_document().expect("a manifest");
    let exported = koru_store_core::manifest::Manifest::from_snapshot(
        bundle.snapshot_of(manifest_id).unwrap(),
    )
    .unwrap();
    let labels: Vec<String> = exported
        .entries()
        .into_iter()
        .filter_map(|entry| entry.trashed_by)
        .collect();
    assert!(
        labels.is_empty(),
        "another member's label left in the bundle: {labels:?}"
    );
}

/// **"Restore always refuses" holds only on this device.** The private
/// bundle keeps the shared workspace's id and every shared document id. On
/// any Store that does not hold this copy's root unit (another computer, a
/// reinstall, the person's other device under Local-only) a Restore import
/// succeeds and lists a private workspace under the shared workspace's id,
/// which then blocks a Join of that workspace there. The export therefore
/// names a workspace id and document ids of its own.
#[tokio::test]
async fn review_the_private_bundle_never_restores_under_the_shared_id_elsewhere() {
    let f = Fixture::new();
    removed_editor_holding(&f, 0);
    let bundle = f
        .store()
        .local_client()
        .export_workspace(f.workspace, at())
        .expect("a former member exports their copy");
    let mut elsewhere: KoruStore = Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let owner = elsewhere
        .create_profile("Elsewhere", None, None, Locale::parse("en").unwrap(), at())
        .unwrap()
        .id;
    let restored = elsewhere.import_workspace(&bundle, ImportMode::Restore, owner, at());
    assert!(
        restored.as_ref().is_err() || restored.as_ref().unwrap().workspace != f.workspace,
        "the private bundle restored under the shared workspace's id on another Store"
    );
}

/// **A second DELETE answers as the released route did.** Deleting a
/// workspace that is already in the Trash answers `workspace_not_found`, for
/// a private workspace as before this work and for a former member's copy
/// the same way; the first DELETE of each succeeds.
#[tokio::test]
async fn deleting_a_workspace_already_in_the_trash_answers_not_found() {
    let f = Fixture::new();
    removed_editor_holding(&f, 0);
    for workspace in [f.private, f.workspace] {
        let uri = format!("/v1/workspaces/{}", workspace.to_storage());
        let (status, body) = status_and_body(&f.state, "DELETE", uri.clone(), None).await;
        assert!(status.is_success(), "{status}: {body}");
        let (status, body) = status_and_body(&f.state, "DELETE", uri, None).await;
        assert_eq!(
            status,
            axum::http::StatusCode::NOT_FOUND,
            "a second DELETE of {workspace:?}: {body}"
        );
    }
}

// ------------------------------------------- review round 2: attack tests

/// Every form in which a shared id could be written into a bundle: the
/// canonical storage string and the raw 16 bytes.
fn id_forms(uuid: uuid::Uuid, storage: String) -> Vec<Vec<u8>> {
    vec![
        storage.into_bytes(),
        uuid.to_string().into_bytes(),
        uuid.simple().to_string().into_bytes(),
        uuid.as_bytes().to_vec(),
    ]
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// **Nothing in the bundle names the shared workspace or its documents.**
/// Scans the bundle manifest as serialized and every snapshot it carries
/// (manifest, content, history) for the shared workspace id, the shared
/// manifest id, the governance id and the content document id, in string
/// and raw form.
#[tokio::test]
async fn review2_no_shared_id_anywhere_in_the_bundle() {
    let f = Fixture::new();
    removed_editor_holding(&f, 0);
    let shared_manifest = f.store().local_client().manifest_id(f.workspace).unwrap();
    let bundle = f
        .store()
        .local_client()
        .export_workspace(f.workspace, at())
        .unwrap();
    let mut forms = id_forms(f.workspace.as_uuid(), f.workspace.to_storage());
    for document in [shared_manifest, f.page, f.genesis.body.governance] {
        forms.extend(id_forms(document.as_uuid(), document.to_storage()));
    }
    let mut parts: Vec<(String, Vec<u8>)> = vec![(
        "bundle manifest".into(),
        serde_json::to_vec(&bundle.manifest).unwrap(),
    )];
    for (id, bytes) in &bundle.snapshots {
        parts.push((format!("snapshot {id:?}"), bytes.clone()));
    }
    for (id, bytes) in &bundle.history_snapshots {
        parts.push((format!("history {id:?}"), bytes.clone()));
    }
    for (what, bytes) in &parts {
        for form in &forms {
            assert!(
                !contains(bytes, form),
                "{what} still names a shared id ({} bytes form)",
                form.len()
            );
        }
    }
}

/// **Two exports are two workspaces.** The ids are minted per export, so a
/// Restore of each lists its own private workspace, beside the copy and
/// beside each other; each opens, lists the page and serves its content,
/// and the shared copy's routes are untouched.
#[tokio::test]
async fn review2_two_exports_restore_side_by_side_and_open() {
    let f = Fixture::new();
    removed_editor_holding(&f, 0);
    let content = f
        .store()
        .local_client()
        .snapshot(f.workspace, f.page)
        .unwrap();
    let owner = f.store().workspace(f.private).unwrap().owner;
    let mut restored = Vec::new();
    for _ in 0..2 {
        let bundle = f
            .store()
            .local_client()
            .export_workspace(f.workspace, at())
            .unwrap();
        let workspace = f
            .store()
            .import_workspace(&bundle, ImportMode::Restore, owner, at())
            .expect("a Restore of each export")
            .workspace;
        let manifest = bundle.manifest_document().unwrap();
        let page = bundle
            .manifest
            .documents
            .iter()
            .find(|document| document.id != manifest)
            .unwrap()
            .id;
        let listed: Vec<DocumentId> = f
            .store()
            .documents(workspace)
            .unwrap()
            .into_iter()
            .map(|entry| entry.id)
            .collect();
        assert_eq!(listed, vec![page], "the restored manifest lists the page");
        assert_eq!(f.store().snapshot(workspace, page).unwrap(), content);
        assert_eq!(f.store().locate(page).unwrap(), Some(workspace));
        restored.push((workspace, page));
    }
    assert_ne!(restored[0], restored[1], "two exports shared their ids");
    assert_eq!(f.store().locate(f.page).unwrap(), Some(f.workspace));
}

/// A manifest entry with no document row in a private workspace: what an
/// own-device sync leaves while the manifest has arrived and the bytes of
/// that document have not.
fn listed_without_a_row(f: &Fixture) -> DocumentId {
    let manifest_id = f.store().manifest_id(f.private).unwrap();
    let bytes = f.store().snapshot(f.private, manifest_id).unwrap();
    let mut manifest = koru_store_core::manifest::Manifest::from_snapshot(&bytes).unwrap();
    manifest.set_peer_id(9_191).unwrap();
    let before = manifest.version();
    let ghost = DocumentId::new();
    manifest
        .add_document_at(ghost, "Arriving", "page", None, None)
        .unwrap();
    let delta = manifest.export_updates_since(&before).unwrap();
    let mut store = f.store();
    store
        .apply_update(
            f.private,
            manifest_id,
            delta,
            at(),
            koru_store_core::ports::UpdateOrigin::Store,
        )
        .unwrap();
    store.flush(f.private, manifest_id, at()).unwrap();
    ghost
}

fn joinable(f: &Fixture, room: Room) -> bool {
    let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let who = f.state.rooms.next_connection();
    let joined = f.state.rooms.join(room.clone(), who, sender);
    f.state.rooms.leave(&room, who);
    joined
}

/// **Released path: a private workspace's Trash and restore block and
/// reopen the same rooms.** DELETE blocks every listed document's room
/// (`documents`), restore reopens only rooms of documents with a row here
/// (`workspace_rooms`). A listed document whose bytes have not arrived stays
/// blocked after the restore, so its room refuses every join until the
/// Store restarts. On the base both routes used the listing.
#[tokio::test]
async fn review2_restore_reopens_every_room_the_private_delete_blocked() {
    let f = Fixture::new();
    let ghost = listed_without_a_row(&f);
    assert!(joinable(&f, Room::Document(ghost)), "open before the Trash");
    let uri = format!("/v1/workspaces/{}", f.private.to_storage());
    let (status, body) = status_and_body(&f.state, "DELETE", uri.clone(), None).await;
    assert!(status.is_success(), "{status}: {body}");
    assert!(!joinable(&f, Room::Document(ghost)), "blocked by the Trash");
    let (status, body) = status_and_body(&f.state, "POST", format!("{uri}/restore"), None).await;
    assert!(status.is_success(), "{status}: {body}");
    assert!(
        joinable(&f, Room::Document(f.private_page)),
        "a restored document room stayed blocked"
    );
    assert!(
        joinable(&f, Room::Document(ghost)),
        "a listed document room stayed blocked after the restore"
    );
}

/// **Remove copy still disconnects the copy's own rooms.** The DELETE route
/// lists the former member's copy through the admitted listing, blocks the
/// page room and the manifest room, and the restore reopens both.
#[tokio::test]
async fn review2_remove_copy_blocks_the_copys_rooms_and_restore_reopens_them() {
    let f = Fixture::new();
    removed_editor_holding(&f, 0);
    assert!(joinable(&f, Room::Document(f.page)));
    let (status, body) = delete_route(&f).await;
    assert!(status.is_success(), "{status}: {body}");
    assert!(
        !joinable(&f, Room::Document(f.page)),
        "the page room is open"
    );
    assert!(
        !joinable(&f, Room::Manifest(f.workspace)),
        "the manifest room is open"
    );
    let (status, body) = restore_route(&f).await;
    assert!(status.is_success(), "{status}: {body}");
    assert!(joinable(&f, Room::Document(f.page)));
    assert!(joinable(&f, Room::Manifest(f.workspace)));
}
