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
/// were; removed again, the purge after the retention takes the copy, its
/// Held rows and its row, and keeps the root's purge evidence.
#[tokio::test]
async fn a_former_members_copy_trashes_restores_intact_and_purges_only_after_retention() {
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
    let outcome = f
        .store()
        .purge_deleted(Timestamp::from_millis(
            trashed.millis() + TRASH_RETENTION_MS,
        ))
        .unwrap();
    assert_eq!(outcome.purged, vec![f.workspace], "{outcome:?}");
    assert_eq!(
        f.store()
            .workspace_including_deleted(f.workspace)
            .unwrap_err()
            .code(),
        Code::WorkspaceNotFound
    );
    assert!(
        f.store().workspace_rooms(f.workspace).is_err(),
        "the copy's storage is gone"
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

/// **The purge waits for whatever still uses the id.** With the copy's
/// retention over, a Join in flight for the same workspace id keeps it
/// pending, and so does a live read of one of its documents (an own-copy
/// room's permit, which a live session's identity also holds). Nothing is
/// deleted while either holds; once both are gone the next pass purges.
#[tokio::test]
async fn a_purge_waits_while_a_join_or_a_live_read_holds_the_workspace() {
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

    let outcome = f.store().purge_deleted(expired).unwrap();
    assert!(
        outcome.purged.is_empty(),
        "purged under a live read: {outcome:?}"
    );
    assert_eq!(
        outcome.pending,
        vec![(f.workspace, Code::WorkspaceInUse)],
        "{outcome:?}"
    );
    assert!(!f.store().workspace_rooms(f.workspace).unwrap().is_empty());
    drop(permit);

    let job = join_in_flight(&f, editor);
    let outcome = f.store().purge_deleted(expired).unwrap();
    assert!(
        outcome.purged.is_empty(),
        "purged under a Join: {outcome:?}"
    );
    assert_eq!(
        outcome.pending,
        vec![(f.workspace, Code::IdempotencyConflict)],
        "{outcome:?}"
    );
    assert!(!f.store().workspace_rooms(f.workspace).unwrap().is_empty());

    let mut cancelled = job.clone();
    cancelled.revision += 1;
    cancelled.phase = koru_store_core::adoption::Phase::Cancelled;
    f.store()
        .transition_adoption(Some(&job), &cancelled, &mut || Ok(()))
        .unwrap();
    let outcome = f.store().purge_deleted(expired).unwrap();
    assert_eq!(outcome.purged, vec![f.workspace], "{outcome:?}");
}

/// **The purge re-asks the Trash step's question.** A copy whose member
/// standing cannot be confirmed now — here the former member's device is no
/// longer current — is held, not purged, however long ago it expired.
#[tokio::test]
async fn a_purge_that_cannot_confirm_the_former_member_holds_the_copy() {
    let f = Fixture::new();
    removed_editor_holding(&f, 0);
    let (status, body) = delete_route(&f).await;
    assert!(status.is_success(), "{status}: {body}");
    let expired = Timestamp::from_millis(deleted_at(&f).unwrap().millis() + TRASH_RETENTION_MS);
    f.keys.current.store(false, Ordering::SeqCst);
    let outcome = f.store().purge_deleted(expired).unwrap();
    assert_eq!(
        outcome.held,
        vec![(
            f.workspace,
            koru_store_core::ports::PurgeHold::SharedAuthority
        )],
        "{outcome:?}"
    );
    assert!(!f.store().workspace_rooms(f.workspace).unwrap().is_empty());
    f.keys.current.store(true, Ordering::SeqCst);
    let outcome = f.store().purge_deleted(expired).unwrap();
    assert_eq!(outcome.purged, vec![f.workspace], "{outcome:?}");
}

/// **Export is an ordinary private bundle.** A removed Editor's export holds
/// the manifest and the page and nothing else: no governance document, no
/// lineage, no attachments, and a manifest rebuilt without the sharing
/// stamp or any shared history. The page is the copy's content. Imported as
/// a duplicate it is a new private workspace with no membership; restored
/// over the same id it is refused while the copy is here, in the Trash, and
/// after its purge.
#[tokio::test]
async fn a_former_members_export_is_a_private_bundle_that_never_restores_over_the_copy() {
    let f = Fixture::new();
    removed_editor_holding(&f, 1);
    let bundle = f
        .store()
        .local_client()
        .export_workspace(f.workspace, at())
        .expect("a former member exports their copy");
    bundle.validate().unwrap();
    let manifest = f.store().local_client().manifest_id(f.workspace).unwrap();
    let mut ids: Vec<DocumentId> = bundle.manifest.documents.iter().map(|d| d.id).collect();
    ids.sort();
    let mut expected = vec![manifest, f.page];
    expected.sort();
    assert_eq!(ids, expected, "only the manifest and the content");
    assert!(
        !bundle
            .manifest
            .documents
            .iter()
            .any(|d| d.kind == koru_store_core::model::DocumentKind::Governance),
        "a governance document was exported"
    );
    assert!(
        bundle.manifest.lineage.is_empty(),
        "provenance was exported"
    );
    assert!(bundle.blobs.is_empty() && bundle.manifest.blobs.is_empty());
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
    assert_eq!(exported.workspace_id(), Some(f.workspace));
    assert!(exported.contains(f.page));
    assert_eq!(
        bundle.snapshot_of(f.page).unwrap(),
        f.store()
            .local_client()
            .snapshot(f.workspace, f.page)
            .unwrap()
            .as_slice()
    );

    let owner = f.store().workspace(f.private).unwrap().owner;
    let restored = f
        .store()
        .import_workspace(&bundle, ImportMode::Restore, owner, at());
    assert_eq!(restored.unwrap_err().code(), Code::WorkspaceExists);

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
    // Private through and through: it trashes like any private workspace.
    f.store().delete_workspace(imported, at()).unwrap();

    let (status, body) = delete_route(&f).await;
    assert!(status.is_success(), "{status}: {body}");
    assert_eq!(
        f.store()
            .import_workspace(&bundle, ImportMode::Restore, owner, at())
            .unwrap_err()
            .code(),
        Code::WorkspaceExists,
        "restored over a copy in the Trash"
    );
    let expired = Timestamp::from_millis(deleted_at(&f).unwrap().millis() + TRASH_RETENTION_MS);
    // The duplicate trashed above is past its retention too, and goes with it.
    let purged = f.store().purge_deleted(expired).unwrap().purged;
    assert!(purged.contains(&f.workspace), "{purged:?}");
    assert_eq!(
        f.store()
            .import_workspace(&bundle, ImportMode::Restore, owner, at())
            .unwrap_err()
            .code(),
        Code::WorkspaceExists,
        "restored over a purged copy's id"
    );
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
    let (status, _) = status_and_body(
        &f.state,
        "POST",
        format!("/v1/workspaces/{}/export", f.workspace.to_storage()),
        None,
    )
    .await;
    assert!(status.is_success(), "the former member's own export route");
}

/// **The daemon's former-copy pass purges former copies and nothing else.**
/// With both a removed copy and a private workspace past their retention,
/// the pass the daemon runs once this device's member can be admitted takes
/// the copy and leaves the private workspace in the Trash for the start-up
/// purge, exactly as before this pass existed.
#[tokio::test]
async fn the_former_copy_pass_purges_only_former_copies() {
    let f = Fixture::new();
    removed_editor_holding(&f, 0);
    let (status, body) = delete_route(&f).await;
    assert!(status.is_success(), "{status}: {body}");
    let trashed = deleted_at(&f).unwrap();
    f.store().delete_workspace(f.private, trashed).unwrap();
    let expired = Timestamp::from_millis(trashed.millis() + TRASH_RETENTION_MS);
    let outcome = f.store().purge_deleted_former_copies(expired).unwrap();
    assert_eq!(outcome.purged, vec![f.workspace], "{outcome:?}");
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
