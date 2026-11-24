// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::{DocumentId, Locale, Timestamp, collaboration::*};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};

// Compatibility tests supply authority only to build durable input. This is
// never a mobile host provider and proves no public admission or identity.
struct Evidence;
impl Authority for Evidence {
    fn verify_history(
        &self,
        _: WorkspaceId,
        _: &Actor,
        _: &[u8],
        _: &[u8],
    ) -> koru_store_core::Result<()> {
        Ok(())
    }
    fn check_current(&self, _: WorkspaceId, _: &Actor) -> koru_store_core::Result<()> {
        Ok(())
    }
    fn check_activation(&self, _: &ActivationBasis) -> koru_store_core::Result<()> {
        Ok(())
    }
    fn with_current(
        &self,
        _: WorkspaceId,
        _: &Actor,
        effect: &mut dyn FnMut() -> koru_store_core::Result<()>,
    ) -> koru_store_core::Result<()> {
        effect()
    }
}

#[test]
fn receipt_changes_inventory_and_refusal_without_erasing_private_siblings() {
    let backend = SqliteBackend::in_memory();
    let mut store = Store::open(SqliteCatalog::in_memory().unwrap(), backend).unwrap();
    let at = Timestamp::from_millis(1000);
    let profile = store
        .create_profile("Owner", None, None, Locale::default(), at)
        .unwrap()
        .id;
    let workspace = store
        .create_workspace(profile, "Shared later", at)
        .unwrap()
        .id;
    let private = store.create_workspace(profile, "Private", at).unwrap().id;
    let written = Timestamp::from_millis(2000);
    let hidden = store
        .create_document(
            workspace,
            "shared-title-canary",
            "page",
            None,
            None,
            written,
        )
        .unwrap()
        .0;
    let visible = store
        .create_document(
            private,
            "private-title-retained",
            "page",
            None,
            None,
            written,
        )
        .unwrap()
        .0;
    assert!(require_private(&store, workspace).is_ok());
    let before = inventory(&mut store, std::path::Path::new("openability-test-root"), 0).unwrap();
    assert!(
        before
            .workspaces
            .iter()
            .all(|row| row.openability == WorkspaceOpenability::PrivateCompatible)
    );
    assert!(
        before
            .documents
            .iter()
            .any(|row| row.id == hidden.to_storage() && row.title == "shared-title-canary")
    );
    assert!(
        before
            .documents
            .iter()
            .any(|row| row.id == visible.to_storage() && row.title == "private-title-retained")
    );
    assert!(
        before
            .workspaces
            .iter()
            .find(|row| row.id == workspace.to_storage())
            .unwrap()
            .modified_at_millis
            >= written.millis()
    );
    let body = store
        .prepare_shared_activation(
            ActivationBasis {
                workspace,
                actor: Actor {
                    profile,
                    device: [2; 16],
                    binding: BindingEvidenceId([3; 32]),
                },
                authority_id: [4; 32],
            },
            [5; 16],
            DocumentId::new(),
            &Evidence,
            at,
        )
        .unwrap();
    store
        .activate_shared_workspace(
            &SignedGenesis {
                body,
                signature: vec![0; 64],
            },
            &Evidence,
            at,
        )
        .unwrap();
    assert_eq!(
        require_private(&store, workspace),
        Err("workspace_update_needed".to_owned())
    );
    assert!(require_private(&store, private).is_ok());
    let after = inventory(&mut store, std::path::Path::new("openability-test-root"), 0).unwrap();
    assert_eq!(
        after
            .workspaces
            .iter()
            .find(|row| row.id == workspace.to_storage())
            .unwrap()
            .openability,
        WorkspaceOpenability::SharedUnsupported
    );
    assert!(
        after
            .documents
            .iter()
            .all(|row| row.workspace_id != workspace.to_storage())
    );
    assert!(
        after
            .documents
            .iter()
            .any(|row| row.id == visible.to_storage() && row.title == "private-title-retained")
    );
    assert_eq!(
        after
            .workspaces
            .iter()
            .find(|row| row.id == workspace.to_storage())
            .unwrap()
            .modified_at_millis,
        at.millis()
    );
    let wire = super::super::protobuf::inventory_value(after);
    assert_eq!(
        wire.workspaces
            .iter()
            .find(|row| row.id == workspace.to_storage())
            .unwrap()
            .openability,
        koru_contract::mobile_proto::MobileWorkspaceOpenability::SharedUnsupported as i32
    );
}

#[test]
fn unknown_workspace_is_unavailable_and_never_becomes_an_empty_private_workspace() {
    let backend = SqliteBackend::in_memory();
    let mut store = Store::open(SqliteCatalog::in_memory().unwrap(), backend).unwrap();
    let missing = WorkspaceId::new();
    assert_eq!(
        WorkspaceOpenability::inspect(&store, missing),
        WorkspaceOpenability::Unavailable
    );
    assert_eq!(
        require_private(&store, missing),
        Err("workspace_unavailable".to_owned())
    );
    assert!(
        inventory(&mut store, std::path::Path::new("openability-test-root"), 0)
            .unwrap()
            .workspaces
            .is_empty()
    );
}
