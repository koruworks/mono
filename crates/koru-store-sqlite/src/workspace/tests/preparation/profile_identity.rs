// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::profile_units::ProfileUnitRef;

#[test]
fn welcome_name_publication_retry_and_confirmation_are_atomic() {
    let (catalog, control) = catalog();
    let backend = FaultBackend::new(None, false);
    let mut store = Store::open(catalog, backend).unwrap();
    let mut request = request();
    request.collaboration_display_name = Some(" Ana ".into());
    control.execute_batch("CREATE TRIGGER fail BEFORE INSERT ON profile_identity_crdts BEGIN SELECT RAISE(ABORT, 'identity fault'); END;").unwrap();
    assert!(store.create_profile_with_workspace(&request, at()).is_err());
    assert_unpublished(&mut store, &control, request.id);
    control.execute_batch("DROP TRIGGER fail;").unwrap();
    let created = store.create_profile_with_workspace(&request, at()).unwrap();
    let retry = store.create_profile_with_workspace(&request, at()).unwrap();
    assert_eq!(created.workspace.id, retry.workspace.id);
    assert_eq!(
        store
            .profile_collaboration_display_name(request.id)
            .unwrap()
            .as_deref(),
        Some("Ana")
    );
    request.collaboration_display_name = Some("Different person".into());
    assert_eq!(
        store
            .create_profile_with_workspace(&request, at())
            .unwrap_err()
            .code(),
        Code::ProfileExists
    );
    let unit = ProfileUnitRef::Identity {
        profile: request.id,
    };
    let before = store.profile_unit_snapshot(unit).unwrap();
    control.execute_batch("CREATE TRIGGER fail BEFORE UPDATE ON profile_identity_crdts BEGIN SELECT RAISE(ABORT, 'identity fault'); END;").unwrap();
    assert!(
        store
            .set_profile_collaboration_display_name(request.id, "Anita")
            .is_err()
    );
    assert_eq!(store.profile_unit_snapshot(unit).unwrap(), before);
    assert_eq!(
        store
            .profile_collaboration_display_name(request.id)
            .unwrap()
            .as_deref(),
        Some("Ana")
    );
    control.execute_batch("DROP TRIGGER fail;").unwrap();
    store
        .set_profile_collaboration_display_name(request.id, "Anita")
        .unwrap();
    let persisted = koru_store_core::profile_units::IdentityManifest::from_snapshot(
        &store.profile_unit_snapshot(unit).unwrap(),
    )
    .unwrap();
    assert_eq!(
        persisted.collaboration_display_name().as_deref(),
        Some("Anita")
    );
    assert_eq!(persisted.profile().unwrap().name, "Owner");
}

#[test]
fn cold_store_keeps_each_profiles_confirmed_name_and_legacy_absence() {
    let name = koru_sqlite::MemoryName::fresh("collaboration-names");
    let keep_alive = koru_sqlite::open_memory(&name).unwrap();
    let backend = FaultBackend::new(None, false);
    let mut store = Store::open(
        SqliteCatalog::in_named_memory(&name).unwrap(),
        backend.clone(),
    )
    .unwrap();
    let mut first = request();
    first.collaboration_display_name = Some("Ana".into());
    let second = request();
    store.create_profile_with_workspace(&first, at()).unwrap();
    store.create_profile_with_workspace(&second, at()).unwrap();
    drop(store);
    let mut store = Store::open(SqliteCatalog::in_named_memory(&name).unwrap(), backend).unwrap();
    assert_eq!(
        store
            .profile_collaboration_display_name(first.id)
            .unwrap()
            .as_deref(),
        Some("Ana")
    );
    assert_eq!(
        store.profile_collaboration_display_name(second.id).unwrap(),
        None
    );
    store
        .set_profile_collaboration_display_name(second.id, "Bo")
        .unwrap();
    assert_eq!(
        store
            .profile_collaboration_display_name(first.id)
            .unwrap()
            .as_deref(),
        Some("Ana")
    );
    assert_eq!(
        store
            .profile_collaboration_display_name(second.id)
            .unwrap()
            .as_deref(),
        Some("Bo")
    );
    drop(keep_alive);
}
