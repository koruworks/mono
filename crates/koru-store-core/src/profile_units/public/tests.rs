// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::model::{Profile, Timestamp};
use crate::profile_account::ProfileAccountBinding;
use crate::text::Locale;

const PICTURE: &str = "blob:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

/// Every private field a Profile can carry, set to something a coworker must
/// never see.
fn full_profile() -> Profile {
    let mut profile = Profile::new(
        "Work",
        Locale::parse("de-CH").unwrap(),
        Timestamp::from_millis(1_700_000_000_000),
    )
    .unwrap()
    .with_purpose(Some("day job"))
    .with_avatar(Some(PICTURE))
    .with_appearance(Some("🦊"), Some("color:teal"));
    profile.account = Some(
        ProfileAccountBinding::parse_identity_id("10000000-0000-4000-8000-000000000001")
            .unwrap()
            .to_storage(),
    );
    profile
}

/// What Welcome writes: the Profile's fields, then the confirmed person name.
fn welcome(profile: &Profile, person: &str) -> IdentityManifest {
    let identity = IdentityManifest::create(profile).unwrap();
    identity.set_collaboration_display_name(person).unwrap();
    identity
}

fn ready(identity: &IdentityManifest) -> PublicIdentity {
    match identity.public_identity().unwrap() {
        PublicIdentityState::Ready(public) => public,
        PublicIdentityState::NeedsName => panic!("expected a public identity"),
    }
}

fn code(identity: &IdentityManifest) -> Code {
    identity.public_identity().unwrap_err().code()
}

fn legacy(profile: &Profile) -> IdentityManifest {
    let identity = IdentityManifest::create(profile).unwrap();
    identity
        .inner
        .doc
        .get_map("meta")
        .insert("schema_version", 1)
        .unwrap();
    identity.inner.doc.commit();
    IdentityManifest::from_snapshot(&identity.export_snapshot().unwrap()).unwrap()
}

/// Write a stored value past every validating setter, as damaged or
/// future-format bytes would hold it.
fn poke(identity: &IdentityManifest, key: &str, value: impl Into<loro::LoroValue>) {
    identity
        .inner
        .doc
        .get_map("meta")
        .insert(key, value)
        .unwrap();
    identity.inner.doc.commit();
}

#[test]
fn welcome_identity_projects_the_person_name_color_and_public_emoji() {
    let profile = full_profile();
    let identity = welcome(&profile, " Ana ");
    let reference = binding::tests::reference_for(profile.id);
    identity.retain_binding_reference(&reference).unwrap();

    // Exhaustive on purpose: a new field fails to compile here, so widening
    // what a coworker sees is a decision someone has to make in this file.
    let PublicIdentity {
        profile: id,
        display_name,
        color,
        icon,
    } = ready(&identity);
    assert_eq!(id, profile.id);
    assert_eq!(display_name, "Ana");
    assert_eq!(color.as_deref(), Some("color:teal"));
    assert_eq!(icon.as_deref(), Some("🦊"));
}

#[test]
fn no_private_field_reaches_the_complete_value() {
    let full = full_profile();
    // The same participant, color and emoji with every private field different or
    // absent: no picture, no account, another label, purpose,
    // locale and creation time, and no binding references.
    let mut bare = Profile::new(
        "Personal",
        Locale::undetermined(),
        Timestamp::from_millis(1),
    )
    .unwrap()
    .with_appearance(Some("🦊"), Some("color:teal"));
    bare.id = full.id;
    let with_everything = welcome(&full, "Ana");
    let reference = binding::tests::reference_for(full.id);
    with_everything
        .retain_binding_reference(&reference)
        .unwrap();

    assert_eq!(
        with_everything.public_identity().unwrap(),
        welcome(&bare, "Ana").public_identity().unwrap()
    );
    let shown = format!("{:?}", with_everything.public_identity().unwrap());
    // The person name is public to coworkers but still not diagnostic output.
    for private in [PICTURE, "🦊", "Work", "day job", "de-CH", "koru:", "Ana"] {
        assert!(!shown.contains(private), "{private} leaked into {shown}");
    }
    assert!(shown.contains("<redacted>"), "{shown}");
    assert!(shown.contains("color:teal"), "{shown}");
    assert!(shown.contains(&format!("{:?}", full.id)), "{shown}");
}

#[test]
fn a_profile_without_a_person_name_needs_one_and_never_falls_back_to_its_label() {
    let profile = full_profile();
    assert_eq!(profile.name, "Work");
    for identity in [
        legacy(&profile),
        IdentityManifest::create(&profile).unwrap(),
    ] {
        assert_eq!(
            identity.public_identity().unwrap(),
            PublicIdentityState::NeedsName
        );
    }
}

#[test]
fn only_confirming_a_person_name_changes_the_projection() {
    let identity = legacy(&full_profile());
    identity.set_collaboration_display_name("Ana").unwrap();
    let before = identity.public_identity().unwrap();

    identity.set_name("Studio").unwrap();
    identity
        .set_account(
            &ProfileAccountBinding::parse_identity_id("20000000-0000-4000-8000-000000000002")
                .unwrap()
                .to_storage(),
        )
        .unwrap();
    identity.clear_account().unwrap();
    assert_eq!(identity.public_identity().unwrap(), before);

    identity.set_collaboration_display_name("Anita").unwrap();
    assert_eq!(ready(&identity).display_name(), "Anita");
    assert_ne!(identity.public_identity().unwrap(), before);
}

#[test]
fn a_profile_without_a_color_projects_none() {
    let profile = Profile::new("Work", Locale::undetermined(), Timestamp::from_millis(1)).unwrap();
    assert_eq!(ready(&welcome(&profile, "Ana")).color(), None);
}

#[test]
fn the_color_bound_is_four_kibibytes_of_utf8() {
    let identity = welcome(&full_profile(), "Ana");
    for (token, accepted) in [
        ("x".repeat(4096), true),
        ("x".repeat(4097), false),
        // Bytes, not characters: 2048 two-byte characters are exactly the
        // bound, and one more ASCII byte is over it at 2049 characters.
        ("é".repeat(2048), true),
        (format!("{}a", "é".repeat(2048)), false),
    ] {
        identity.set_appearance(None, Some(token.as_str())).unwrap();
        if accepted {
            assert_eq!(ready(&identity).color(), Some(token.as_str()));
        } else {
            assert_eq!(code(&identity), Code::PayloadTooLarge);
        }
    }
}

#[test]
fn an_oversized_color_is_reported_before_a_name_is_asked_for() {
    let identity = IdentityManifest::create(&full_profile()).unwrap();
    identity
        .set_appearance(None, Some("x".repeat(4097).as_str()))
        .unwrap();
    assert_eq!(code(&identity), Code::PayloadTooLarge);
}

#[test]
fn a_shallow_name_only_legacy_unit_is_ready() {
    let original = legacy(&full_profile());
    let bytes = original
        .inner
        .doc
        .export(loro::ExportMode::shallow_snapshot(
            &original.inner.doc.oplog_frontiers(),
        ))
        .unwrap();
    let shallow = IdentityManifest::from_snapshot(&bytes).unwrap();
    assert!(shallow.inner.doc.is_shallow());
    assert_eq!(
        shallow.public_identity().unwrap(),
        PublicIdentityState::NeedsName
    );
    shallow.set_collaboration_display_name("Ana").unwrap();
    let reopened = IdentityManifest::from_snapshot(&shallow.export_snapshot().unwrap()).unwrap();
    // Binding history is unreadable in this unit; the projection never asks.
    let reference = binding::tests::reference_for(reopened.unit().profile());
    assert_eq!(
        reopened
            .binding_reference(reference.id().unwrap())
            .unwrap_err()
            .code(),
        Code::VersionUnavailable
    );
    let public = ready(&reopened);
    assert_eq!(public.display_name(), "Ana");
    assert_eq!(public.color(), Some("color:teal"));
}

#[test]
fn two_profiles_with_one_person_name_stay_two_participants() {
    let first = full_profile();
    let second = full_profile();
    let (a, b) = (
        ready(&welcome(&first, "Ana")),
        ready(&welcome(&second, "Ana")),
    );
    assert_eq!(a.display_name(), b.display_name());
    assert_eq!(a.color(), b.color());
    assert_eq!((a.profile(), b.profile()), (first.id, second.id));
    assert_ne!(a, b);
}

#[test]
fn a_stored_name_that_fails_validation_is_corrupt_not_repaired() {
    let cases: [loro::LoroValue; 5] = [
        " Ana ".into(),
        "".into(),
        "   ".into(),
        "é".repeat(201).into(),
        7_i64.into(),
    ];
    for value in cases {
        let identity = welcome(&full_profile(), "Ana");
        poke(&identity, "collaboration_display_name", value.clone());
        assert_eq!(code(&identity), Code::CorruptState, "{value:?}");
    }
}

#[test]
fn a_future_format_unit_loads_unvalidated_and_is_still_revalidated() {
    let identity = welcome(&full_profile(), "Ana");
    poke(&identity, "schema_version", 99_i64);
    let newer = IdentityManifest::from_snapshot(&identity.export_snapshot().unwrap()).unwrap();
    assert!(newer.is_read_only());
    assert_eq!(ready(&newer).display_name(), "Ana");

    poke(&identity, "collaboration_display_name", " Ana ");
    let padded = IdentityManifest::from_snapshot(&identity.export_snapshot().unwrap()).unwrap();
    assert!(
        padded.is_read_only(),
        "a newer format skips field validation"
    );
    assert_eq!(code(&padded), Code::CorruptState);

    poke(&identity, "collaboration_display_name", "Ana");
    poke(&identity, "color", 3_i64);
    let numeric = IdentityManifest::from_snapshot(&identity.export_snapshot().unwrap()).unwrap();
    assert_eq!(code(&numeric), Code::CorruptState);
}

#[test]
fn public_emoji_never_exposes_an_uploaded_picture_reference() {
    let mut profile = full_profile();
    profile.icon = Some(PICTURE.into());
    assert_eq!(ready(&welcome(&profile, "Ana")).icon(), None);
}
