// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::ports::{Catalog, RootCatalogUnitCommit, RootUnitWrite};
use koru_store_core::root_catalog::{CatalogUnitRef, WorkspaceCatalogUnit};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invitation_admin_role_removed_during_agent_wait_releases_no_issue() {
    let name = koru_sqlite::MemoryName::fresh("invitation-admin-churn");
    let f = Fixture::with_store(
        Store::open(
            SqliteCatalog::in_named_memory(&name).unwrap(),
            SqliteBackend::in_memory(),
        )
        .unwrap(),
    )
    .await;
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    let admin = f
        .state
        .store
        .lock()
        .unwrap()
        .create_profile("Admin", None, None, Locale::default(), at())
        .unwrap()
        .id;
    f.bind(&[f.profile, admin]).await;
    let reference = BindingReference::device_chain(admin, f.identity, f.identity, vec![]).unwrap();
    let authority = f.state.collaboration_authority().unwrap();
    let (receipt, held) = f
        .state
        .store
        .lock()
        .unwrap()
        .read_shared_governance_unit(f.workspace, authority.as_ref())
        .unwrap();
    let grant_body = FactBody {
        workspace: f.workspace,
        governance: receipt.genesis.body.governance,
        genesis: receipt.genesis_id,
        actor: receipt.genesis.body.basis.actor.clone(),
        issuer_generation: Generation::Initial,
        dependencies: held.facts().unwrap().keys().copied().collect(),
        action: Action::Grant {
            target: admin,
            expected: None,
            role: Role::Admin,
            pin: Some(reference.id().unwrap()),
        },
    };
    let grant = SignedFact {
        signature: key()
            .sign_message(&SignedFact::signing_bytes(&grant_body).unwrap())
            .as_bytes()
            .to_vec(),
        body: grant_body,
    };
    f.state
        .store
        .lock()
        .unwrap()
        .apply_governance_grant(&grant, &reference, authority.as_ref(), at())
        .unwrap();
    // An explicitly installed replica's local placement can be the Admin's
    // Profile even though the immutable genesis Owner is another Profile.
    let mut catalog = SqliteCatalog::in_named_memory(&name).unwrap();
    let scope = catalog.local_user_scope().unwrap();
    let unit_ref = CatalogUnitRef::Workspace {
        workspace: f.workspace,
    };
    let row = catalog.root_catalog_unit(scope, unit_ref).unwrap().unwrap();
    let unit = WorkspaceCatalogUnit::from_snapshot(&row.snapshot, f.workspace, 997).unwrap();
    unit.set_placement(Some(admin), uuid::Uuid::new_v4())
        .unwrap();
    let mut workspace = catalog.workspace(f.workspace).unwrap().unwrap();
    workspace.owner = admin;
    catalog
        .publish_root_unit(
            scope,
            unit_ref,
            RootUnitWrite::Durable {
                commit: RootCatalogUnitCommit {
                    unit: unit_ref,
                    snapshot: unit.snapshot().unwrap(),
                    expected_revision: Some(row.revision),
                },
                clear_overlay: false,
            },
            Some(&workspace),
        )
        .unwrap();
    crate::daemon::invitations::install(
        &f.state,
        f.client.clone(),
        f.local.clone(),
        f.admission.clone(),
    );
    let service = f.state.invitation_service().unwrap();
    let instance = koru_store_core::ids::AdmissionInvitationId::new();
    let prepared = service
        .prepare(
            f.workspace,
            koru_store_wire::PrepareInvitation::Issue {
                expected_profile: admin,
                instance,
                mode: koru_store_wire::InvitationMode::OneOff,
                role: MemberRole::Viewer,
                history: true,
                trash: true,
                expires_at_ms: Timestamp::now().millis() + 86400000,
                secret_digest: [122; 32],
            },
        )
        .await
        .unwrap();
    assert_eq!(prepared.attempt.body.actor.profile, admin);
    assert!(
        !prepared.redeemer_available,
        "Admin issuance must not invent an Owner route"
    );
    let state = f.state.clone();
    let owner = receipt.genesis.body.basis.actor.clone();
    *f.signer.before_return.lock().unwrap() = Some(Box::new(move || {
        let authority = state.collaboration_authority().unwrap();
        let mut store = state.store.lock().unwrap();
        let (_, held) = store
            .read_shared_governance_unit(workspace.id, authority.as_ref())
            .unwrap();
        let projection = held.project(authority.as_ref()).unwrap();
        let member = projection.members.get(&admin).unwrap();
        let body = FactBody {
            workspace: workspace.id,
            governance: receipt.genesis.body.governance,
            genesis: receipt.genesis_id,
            actor: owner,
            issuer_generation: Generation::Initial,
            dependencies: held.facts().unwrap().keys().copied().collect(),
            action: Action::Remove {
                target: admin,
                expected: Expected {
                    generation: member.0,
                    predecessor: member.1,
                },
            },
        };
        let fact = SignedFact {
            signature: key()
                .sign_message(&SignedFact::signing_bytes(&body).unwrap())
                .as_bytes()
                .to_vec(),
            body,
        };
        store
            .apply_governance_fact(&fact, authority.as_ref(), at())
            .unwrap();
    }));
    let before = f.signer.calls.load(Ordering::SeqCst);
    assert!(service.commit(f.workspace, prepared.attempt).await.is_err());
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), before + 1);
    let (_, projection) = f
        .state
        .store
        .lock()
        .unwrap()
        .read_shared_governance(f.workspace, authority.as_ref())
        .unwrap();
    assert_eq!(projection.active_role(admin), None);
    assert!(!projection.invitations.contains_key(&instance));
    drop(service);
    f.stop().await;
}
