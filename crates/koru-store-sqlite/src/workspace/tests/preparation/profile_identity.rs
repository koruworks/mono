// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::profile_units::{
    IdentityManifest, ProfileUnitRef, PublicIdentity, PublicIdentityState,
};
use koru_store_core::{Profile, ProfileAccountBinding};

const PICTURE: &str = "blob:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

fn ready(state: PublicIdentityState) -> PublicIdentity {
    match state {
        PublicIdentityState::Ready(public) => public,
        PublicIdentityState::NeedsName => panic!("expected a public identity"),
    }
}

/// The projection of a unit holding nothing but `id`, a person name and a
/// color, built outside the Store. Equal to a Store answer means nothing else
/// the Store holds for that Profile reached the complete value.
fn bare_projection(id: ProfileId, person: &str, color: &str) -> PublicIdentityState {
    bare_projection_with_icon(id, person, color, None)
}

fn bare_projection_with_icon(
    id: ProfileId,
    person: &str,
    color: &str,
    icon: Option<&str>,
) -> PublicIdentityState {
    let mut profile = Profile::new(
        "Unrelated label",
        Locale::default(),
        Timestamp::from_millis(1),
    )
    .unwrap()
    .with_appearance(icon, Some(color));
    profile.id = id;
    let identity = IdentityManifest::create(&profile).unwrap();
    identity.set_collaboration_display_name(person).unwrap();
    identity.public_identity().unwrap()
}

/// Replace the stored identity unit underneath a closed Store, as bytes from
/// an older or newer build would sit on disk.
fn rewrite_identity(
    name: &koru_sqlite::MemoryName,
    id: ProfileId,
    edit: impl FnOnce(&loro::LoroDoc) -> Vec<u8>,
) {
    let control = koru_sqlite::open_memory(name).unwrap();
    let held: Vec<u8> = control
        .query_row(
            "SELECT snapshot FROM profile_identity_crdts WHERE profile_id = ?1",
            [id.to_storage()],
            |r| r.get(0),
        )
        .unwrap();
    let doc = loro::LoroDoc::from_snapshot(&held).unwrap();
    let bytes = edit(&doc);
    control
        .execute(
            "UPDATE profile_identity_crdts SET snapshot = ?1 WHERE profile_id = ?2",
            params![bytes, id.to_storage()],
        )
        .unwrap();
}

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

#[test]
fn a_welcome_profile_shows_coworkers_its_current_profile_name_color_and_emoji() {
    let (catalog, _control) = catalog();
    let mut store = Store::open(catalog, FaultBackend::new(None, false)).unwrap();
    let mut request = request();
    request.name = "Work".into();
    request.collaboration_display_name = Some(" Ana ".into());
    request.purpose = Some("day job".into());
    request.avatar = Some(PICTURE.into());
    request.icon = Some("🦊".into());
    request.color = Some("color:teal".into());
    store.create_profile_with_workspace(&request, at()).unwrap();
    store
        .bind_profile_account(
            request.id,
            None,
            ProfileAccountBinding::parse_identity_id("10000000-0000-4000-8000-000000000001")
                .unwrap(),
        )
        .unwrap();
    // Purpose, uploaded picture and account stay private. Name, emoji and
    // color are the visible participant identity.
    let held = store.profile(request.id).unwrap();
    assert_eq!(
        (held.avatar.as_deref(), held.icon.as_deref()),
        (Some(PICTURE), Some("🦊"))
    );

    let state = store.profile_public_identity(request.id).unwrap();
    let public = ready(state.clone());
    assert_eq!(public.profile(), request.id);
    assert_eq!(public.display_name(), "Work");
    assert_eq!(public.color(), Some("color:teal"));
    // The complete value, not a field being missing: equal to a projection of
    // a unit that never held purpose, uploaded picture, account, locale,
    // creation time or the Workspace.
    assert_eq!(
        state,
        bare_projection_with_icon(request.id, "Work", "color:teal", Some("🦊"))
    );
}

#[test]
fn a_profile_with_no_person_name_needs_one_and_never_shows_its_label() {
    let (catalog, _control) = catalog();
    let mut store = Store::open(catalog, FaultBackend::new(None, false)).unwrap();
    let work = store
        .create_profile("Work", Some("work"), None, Locale::default(), at())
        .unwrap();
    store
        .set_profile_appearance(work.id, Some("house"), Some("color:blue"))
        .unwrap();
    assert_eq!(
        store.profile_public_identity(work.id).unwrap(),
        PublicIdentityState::NeedsName
    );

    let mut request = request();
    request.name = "Work".into();
    store.create_profile_with_workspace(&request, at()).unwrap();
    assert_eq!(
        store.profile_public_identity(request.id).unwrap(),
        PublicIdentityState::NeedsName
    );
}

#[test]
fn current_profile_name_replaces_stale_aliases_while_account_stays_private() {
    let (catalog, _control) = catalog();
    let mut store = Store::open(catalog, FaultBackend::new(None, false)).unwrap();
    let work = store
        .create_profile_with_appearance(
            "Work",
            None,
            None,
            None,
            Some("color:green"),
            Locale::default(),
            at(),
        )
        .unwrap();
    store
        .set_profile_collaboration_display_name(work.id, "Ana")
        .unwrap();
    let confirmed = store.profile_public_identity(work.id).unwrap();
    assert_eq!(confirmed, bare_projection(work.id, "Work", "color:green"));

    store.rename_profile(work.id, "Claude").unwrap();
    let renamed = store.profile_public_identity(work.id).unwrap();
    assert_eq!(renamed, bare_projection(work.id, "Claude", "color:green"));
    store
        .bind_profile_account(
            work.id,
            None,
            ProfileAccountBinding::parse_identity_id("20000000-0000-4000-8000-000000000002")
                .unwrap(),
        )
        .unwrap();
    assert_eq!(store.profile_public_identity(work.id).unwrap(), renamed);

    store
        .set_profile_collaboration_display_name(work.id, "Anita")
        .unwrap();
    assert_eq!(
        store.profile_public_identity(work.id).unwrap(),
        bare_projection(work.id, "Claude", "color:green")
    );
}

#[test]
fn a_color_token_over_four_kibibytes_refuses_and_the_bound_itself_is_shown() {
    let (catalog, _control) = catalog();
    let mut store = Store::open(catalog, FaultBackend::new(None, false)).unwrap();
    let mut request = request();
    request.collaboration_display_name = Some("Ana".into());
    store.create_profile_with_workspace(&request, at()).unwrap();

    let over = "x".repeat(4097);
    store
        .set_profile_appearance(request.id, None, Some(over.as_str()))
        .unwrap();
    assert_eq!(
        store
            .profile_public_identity(request.id)
            .unwrap_err()
            .code(),
        Code::PayloadTooLarge
    );
    let bound = "x".repeat(4096);
    store
        .set_profile_appearance(request.id, None, Some(bound.as_str()))
        .unwrap();
    assert_eq!(
        store.profile_public_identity(request.id).unwrap(),
        bare_projection(request.id, &request.name, &bound)
    );
}

#[test]
fn the_holder_is_reserved_and_a_removed_or_unknown_profile_has_no_public_identity() {
    let (mut catalog, _control) = catalog();
    let holder = Profile::holder(Locale::default(), at()).unwrap();
    catalog.put_profile(&holder).unwrap();
    let mut store = Store::open(catalog, FaultBackend::new(None, false)).unwrap();
    assert_eq!(
        store.profile_public_identity(holder.id).unwrap_err().code(),
        Code::ProfileReserved
    );

    let gone = store
        .create_profile("Gone", None, None, Locale::default(), at())
        .unwrap();
    store
        .set_profile_collaboration_display_name(gone.id, "Ana")
        .unwrap();
    assert!(matches!(
        store.profile_public_identity(gone.id).unwrap(),
        PublicIdentityState::Ready(_)
    ));
    let mark = store
        .begin_profile_removal(
            gone.id,
            koru_store_core::profile_removal::RemovalKind::Local,
            at(),
        )
        .unwrap();
    assert_eq!(
        store
            .remove_profile_local(gone.id, Some(mark.attempt), at())
            .unwrap(),
        koru_store_core::ports::LocalProfileRemoval::Removed
    );
    assert_eq!(
        store.profile_public_identity(gone.id).unwrap_err().code(),
        Code::ProfileNotFound
    );
    assert_eq!(
        store
            .profile_public_identity(ProfileId::new())
            .unwrap_err()
            .code(),
        Code::ProfileNotFound
    );
}

#[test]
fn a_shallow_name_only_identity_unit_on_disk_is_ready() {
    let name = koru_sqlite::MemoryName::fresh("public-identity-shallow");
    let _keep_alive = koru_sqlite::open_memory(&name).unwrap();
    let backend = FaultBackend::new(None, false);
    let mut store = Store::open(
        SqliteCatalog::in_named_memory(&name).unwrap(),
        backend.clone(),
    )
    .unwrap();
    let mut request = request();
    request.collaboration_display_name = Some("Ana".into());
    request.color = Some("color:teal".into());
    store.create_profile_with_workspace(&request, at()).unwrap();
    drop(store);
    rewrite_identity(&name, request.id, |doc| {
        doc.export(loro::ExportMode::shallow_snapshot(&doc.oplog_frontiers()))
            .unwrap()
    });

    let mut store = Store::open(SqliteCatalog::in_named_memory(&name).unwrap(), backend).unwrap();
    let unit = ProfileUnitRef::Identity {
        profile: request.id,
    };
    let stored = loro::LoroDoc::from_snapshot(&store.profile_unit_snapshot(unit).unwrap()).unwrap();
    assert!(stored.is_shallow(), "the fixture must really be shallow");
    assert_eq!(
        store.profile_public_identity(request.id).unwrap(),
        bare_projection(request.id, &request.name, "color:teal")
    );
}

#[test]
fn two_profiles_with_the_same_person_name_stay_distinct() {
    let (catalog, _control) = catalog();
    let mut store = Store::open(catalog, FaultBackend::new(None, false)).unwrap();
    let mut first = request();
    first.collaboration_display_name = Some("Ana".into());
    first.color = Some("color:teal".into());
    let mut second = first.clone();
    second.id = ProfileId::new();
    store.create_profile_with_workspace(&first, at()).unwrap();
    store.create_profile_with_workspace(&second, at()).unwrap();
    let a = ready(store.profile_public_identity(first.id).unwrap());
    let b = ready(store.profile_public_identity(second.id).unwrap());
    assert_eq!((a.display_name(), a.color()), (b.display_name(), b.color()));
    assert_eq!((a.profile(), b.profile()), (first.id, second.id));
    assert_ne!(a, b);
}

#[test]
fn a_stored_person_name_that_fails_validation_is_corrupt_not_repaired() {
    let name = koru_sqlite::MemoryName::fresh("public-identity-corrupt");
    let _keep_alive = koru_sqlite::open_memory(&name).unwrap();
    let backend = FaultBackend::new(None, false);
    let mut store = Store::open(
        SqliteCatalog::in_named_memory(&name).unwrap(),
        backend.clone(),
    )
    .unwrap();
    let mut request = request();
    request.collaboration_display_name = Some("Ana".into());
    store.create_profile_with_workspace(&request, at()).unwrap();
    drop(store);
    // A newer format loads read-only without field validation, so the
    // projection's own check is the only one between this value and a
    // coworker.
    rewrite_identity(&name, request.id, |doc| {
        let meta = doc.get_map("meta");
        meta.insert("schema_version", 99_i64).unwrap();
        meta.insert("collaboration_display_name", " Ana ").unwrap();
        doc.commit();
        doc.export(loro::ExportMode::Snapshot).unwrap()
    });

    let mut store = Store::open(SqliteCatalog::in_named_memory(&name).unwrap(), backend).unwrap();
    assert_eq!(
        store
            .profile_public_identity(request.id)
            .unwrap_err()
            .code(),
        Code::CorruptState
    );
}
