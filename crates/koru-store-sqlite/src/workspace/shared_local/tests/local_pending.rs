// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::local_pending::*;
use koru_store_core::ports::WorkspaceRepo;

fn publication(f: &mut Fixture) -> LocalPublicationV1 {
    let basis = f
        .store
        .local_client()
        .local_sharing(f.workspace)
        .unwrap()
        .unwrap()
        .publication_basis
        .unwrap();
    let publication = LocalPublicationV1 {
        branch_id: LocalPendingBranchId::new(),
        basis,
    };
    f.store
        .local_client()
        .probe_local_pending(
            f.workspace,
            &[LocalPendingRegistration {
                branch_id: publication.branch_id,
                document: f.page,
                kind: LocalPendingResourceKind::Content,
                basis: Some(publication.basis.clone()),
                observed_held: false,
            }],
            true,
            true,
        )
        .unwrap();
    publication
}

#[test]
fn late_effect_denial_is_durable_even_when_the_exact_original_basis_returns() {
    let mut f = Fixture::format_three();
    let publication = publication(&mut f);
    let frame = f.type_into_page("refused retained text");
    f.store
        .local_client_with_publication(publication.clone())
        .apply_update(
            f.workspace,
            f.page,
            frame.clone(),
            at(),
            UpdateOrigin::Store,
        )
        .unwrap();
    let rows = f.rows();
    // Admission and buffering succeeded. Only the final authority fence denies.
    f.keys.deny_effect.store(true, Ordering::SeqCst);
    assert_eq!(
        code(f.store.local_client().flush(f.workspace, f.page, at())),
        Code::Forbidden
    );
    assert_eq!(f.rows(), rows);
    let held = f
        .repo()
        .local_pending_branch(publication.branch_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        held.status,
        LocalPendingStatus::Held(LocalPendingHoldReason::ObservedDenied)
    );
    f.keys.deny_effect.store(false, Ordering::SeqCst);
    let mut reopened = f.reopen();
    assert_eq!(
        reopened
            .local_client()
            .local_sharing(f.workspace)
            .unwrap()
            .unwrap()
            .publication_basis
            .as_ref(),
        Some(&publication.basis)
    );
    assert_eq!(
        code(
            reopened
                .local_client_with_publication(publication)
                .apply_update(f.workspace, f.page, frame, at(), UpdateOrigin::Store)
        ),
        Code::Forbidden
    );
    assert_eq!(f.rows(), rows);
}

#[test]
fn pending_branch_can_publish_across_acks_but_explicit_hold_stops_the_same_bytes() {
    let mut f = Fixture::format_three();
    let publication = publication(&mut f);
    for text in ["one", "two"] {
        let frame = f.type_into_page(text);
        let mut store = f.store.local_client_with_publication(publication.clone());
        store
            .apply_update(f.workspace, f.page, frame, at(), UpdateOrigin::Store)
            .unwrap();
        store.flush(f.workspace, f.page, at()).unwrap();
    }
    assert_eq!(
        f.repo()
            .local_pending_branch(publication.branch_id)
            .unwrap()
            .unwrap()
            .status,
        LocalPendingStatus::Pending
    );
    let frame = f.type_into_page("held");
    f.store
        .local_client_with_publication(publication.clone())
        .apply_update(f.workspace, f.page, frame, at(), UpdateOrigin::Store)
        .unwrap();
    f.store
        .local_client()
        .hold_registered_publication(
            f.workspace,
            &publication,
            LocalPendingHoldReason::ScopeDenied,
        )
        .unwrap();
    let rows = f.rows();
    assert_eq!(
        code(f.store.local_client().flush(f.workspace, f.page, at())),
        Code::Forbidden
    );
    assert_eq!(f.rows(), rows);
}

#[test]
fn shared_raw_frames_without_provenance_are_refused() {
    let mut f = Fixture::format_three();
    let frame = f.type_into_page("legacy raw bytes");
    let rows = f.rows();
    assert_eq!(
        code(f.store.local_client().apply_update(
            f.workspace,
            f.page,
            frame,
            at(),
            UpdateOrigin::Store
        )),
        Code::Forbidden
    );
    assert_eq!(f.rows(), rows);
}

#[test]
fn unconfirmed_authority_gap_preserves_pending_and_same_original_bytes_can_retry() {
    let mut f = Fixture::format_three();
    let publication = publication(&mut f);
    let frame = f.type_into_page("offline retained work");
    f.store
        .local_client_with_publication(publication.clone())
        .apply_update(
            f.workspace,
            f.page,
            frame.clone(),
            at(),
            UpdateOrigin::Store,
        )
        .unwrap();
    f.keys.current.store(false, Ordering::SeqCst);
    assert_eq!(
        code(f.store.local_client().flush(f.workspace, f.page, at())),
        Code::Forbidden
    );
    assert_eq!(
        f.repo()
            .local_pending_branch(publication.branch_id)
            .unwrap()
            .unwrap()
            .status,
        LocalPendingStatus::Pending
    );
    assert!(
        f.store
            .local_client()
            .probe_local_pending(
                f.workspace,
                &[LocalPendingRegistration {
                    branch_id: publication.branch_id,
                    document: f.page,
                    kind: LocalPendingResourceKind::Content,
                    basis: Some(publication.basis.clone()),
                    observed_held: false,
                }],
                true,
                true
            )
            .is_err()
    );
    f.keys.current.store(true, Ordering::SeqCst);
    let mut reopened = f.reopen();
    let mut store = reopened.local_client_with_publication(publication);
    store
        .apply_update(f.workspace, f.page, frame, at(), UpdateOrigin::Store)
        .unwrap();
    store.flush(f.workspace, f.page, at()).unwrap();
}

#[test]
fn hold_only_fallback_checks_exact_registered_identity_after_current_actor_loss() {
    let mut f = Fixture::format_three();
    let publication = publication(&mut f);
    f.keys.current.store(false, Ordering::SeqCst);
    let mut foreign = publication.clone();
    foreign.basis.workspace = WorkspaceId::new();
    assert_eq!(
        code(f.store.local_client().hold_registered_publication(
            f.workspace,
            &foreign,
            LocalPendingHoldReason::ObservedDenied
        )),
        Code::Forbidden
    );
    let mut foreign = publication.clone();
    foreign.basis.actor.profile = ProfileId::new();
    assert_eq!(
        code(f.store.local_client().hold_registered_publication(
            f.workspace,
            &foreign,
            LocalPendingHoldReason::ObservedDenied
        )),
        Code::Forbidden
    );
    assert_eq!(
        f.repo()
            .local_pending_branch(publication.branch_id)
            .unwrap()
            .unwrap()
            .status,
        LocalPendingStatus::Pending
    );
    f.store
        .local_client()
        .hold_registered_publication(
            f.workspace,
            &publication,
            LocalPendingHoldReason::ObservedDenied,
        )
        .unwrap();
    assert_eq!(
        f.repo()
            .local_pending_branch(publication.branch_id)
            .unwrap()
            .unwrap()
            .status,
        LocalPendingStatus::Held(LocalPendingHoldReason::ObservedDenied)
    );
}
