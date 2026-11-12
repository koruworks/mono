// SPDX-License-Identifier: MPL-2.0

use super::*;

fn identity() -> IdentityManifest {
    IdentityManifest::create(
        &Profile::new("Work", Locale::default(), Timestamp::from_millis(1)).unwrap(),
    )
    .unwrap()
}

#[test]
fn legacy_name_is_absent_until_explicit_confirmation_and_survives_reopen() {
    let identity = identity();
    identity
        .inner
        .doc
        .get_map("meta")
        .insert("schema_version", 1)
        .unwrap();
    identity.inner.doc.commit();
    let legacy = IdentityManifest::from_snapshot(&identity.export_snapshot().unwrap()).unwrap();
    assert_eq!(legacy.collaboration_display_name(), None);
    legacy.set_name("Personal").unwrap();
    legacy.set_appearance(Some("house"), Some("blue")).unwrap();
    assert_eq!(legacy.collaboration_display_name(), None);
    legacy.set_collaboration_display_name(" Ana ").unwrap();
    let reopened = IdentityManifest::from_snapshot(&legacy.export_snapshot().unwrap()).unwrap();
    assert_eq!(
        reopened.collaboration_display_name().as_deref(),
        Some("Ana")
    );
    assert_eq!(reopened.profile().unwrap().name, "Personal");
    assert_eq!(
        integer(&reopened.inner.doc.get_map("meta"), "schema_version"),
        Some(2)
    );
    let version = reopened.version();
    reopened.set_collaboration_display_name("Ana").unwrap();
    assert_eq!(reopened.version(), version);
}

#[test]
fn invalid_confirmation_leaves_history_unchanged_and_unicode_uses_existing_name_rule() {
    let identity = identity();
    let version = identity.version();
    for name in [" ".to_owned(), "é".repeat(201)] {
        assert!(identity.set_collaboration_display_name(&name).is_err());
        assert_eq!(identity.version(), version);
    }
    identity
        .set_collaboration_display_name(&"é".repeat(200))
        .unwrap();
    assert_eq!(
        identity
            .collaboration_display_name()
            .unwrap()
            .chars()
            .count(),
        200
    );
}

#[test]
fn concurrent_own_device_names_converge_without_changing_participant_id() {
    let first = identity();
    first.set_peer_id(1).unwrap();
    let mut second = IdentityManifest::from_snapshot(&first.export_snapshot().unwrap()).unwrap();
    second.set_peer_id(2).unwrap();
    first.set_collaboration_display_name("Ana").unwrap();
    second.set_collaboration_display_name("Anita").unwrap();
    let mut first = first;
    let a = first.export_snapshot().unwrap();
    let b = second.export_snapshot().unwrap();
    first.import_frames(&[b]).unwrap();
    second.import_frames(&[a]).unwrap();
    assert_eq!(
        first.collaboration_display_name(),
        second.collaboration_display_name()
    );
    assert_eq!(first.profile().unwrap().id, second.profile().unwrap().id);
    assert_eq!(first.profile().unwrap().name, "Work");
}

#[test]
fn binding_claims_are_append_only_even_when_bad_history_loses_or_is_restored() {
    let identity = identity();
    let mut reference = binding::tests::reference();
    reference.profile = identity.profile().unwrap().id;
    let evidence = identity.retain_binding_reference(&reference).unwrap();
    let version = identity.version();
    assert_eq!(
        identity.retain_binding_reference(&reference).unwrap(),
        evidence
    );
    assert_eq!(identity.version(), version);
    assert_eq!(identity.binding_reference(evidence).unwrap(), reference);
    let bytes = identity.export_snapshot().unwrap();
    for overwrite in [false, true] {
        let bad = IdentityManifest::from_snapshot(&bytes).unwrap();
        let map = bad.inner.doc.get_map("binding_references");
        let key = binding::evidence_key(evidence);
        if overwrite {
            map.insert(&key, "bad").unwrap();
        } else {
            map.delete(&key).unwrap();
        }
        bad.inner.doc.commit();
        assert!(
            IdentityManifest::from_snapshot(&bad.export_snapshot().unwrap()).is_err(),
            "empty root must not skip deletion audit"
        );
        map.insert(&key, reference.storage().unwrap()).unwrap();
        bad.inner.doc.commit();
        let bad_bytes = bad.export_snapshot().unwrap();
        assert!(IdentityManifest::from_snapshot(&bad_bytes).is_err());
        let mut held = IdentityManifest::from_snapshot(&bytes).unwrap();
        let before = held.version();
        assert!(held.import_frames(&[bad_bytes]).is_err());
        assert_eq!(held.version(), before);
    }
}

#[test]
fn separate_own_device_references_merge_without_retargeting_old_evidence() {
    let first = identity();
    first.set_peer_id(1).unwrap();
    let mut a = binding::tests::reference();
    a.profile = first.profile().unwrap().id;
    let mut second = IdentityManifest::from_snapshot(&first.export_snapshot().unwrap()).unwrap();
    second.set_peer_id(2).unwrap();
    let mut b = a.clone();
    b.actor.device[0] ^= 1;
    let a_id = first.retain_binding_reference(&a).unwrap();
    let b_id = second.retain_binding_reference(&b).unwrap();
    assert_ne!(a_id, b_id);
    let first_bytes = first.export_snapshot().unwrap();
    let second_bytes = second.export_snapshot().unwrap();
    let mut first = first;
    first.import_frames(&[second_bytes]).unwrap();
    second.import_frames(&[first_bytes]).unwrap();
    for merged in [&first, &second] {
        assert_eq!(merged.binding_reference(a_id).unwrap(), a);
        assert_eq!(merged.binding_reference(b_id).unwrap(), b);
    }
    let mut other = a.clone();
    other.profile = ProfileId::new();
    assert!(first.retain_binding_reference(&other).is_err());
}

#[test]
fn origin_device_and_account_vouched_claims_are_retained_and_reopened() {
    let identity = identity();
    let profile = identity.profile().unwrap().id;
    // Retaining checks the binding's own Profile only. The account-vouched
    // fixture's statement still names its original Profile: matching the two
    // is the verifier's rule, so this claim would never verify.
    let mut held = Vec::new();
    for mut reference in [
        binding::tests::origin_reference(),
        binding::tests::vouched_reference(),
    ] {
        reference.profile = profile;
        let id = identity.retain_binding_reference(&reference).unwrap();
        assert_eq!(id, reference.id().unwrap());
        held.push((id, reference));
    }
    let reopened = IdentityManifest::from_snapshot(&identity.export_snapshot().unwrap()).unwrap();
    for (id, reference) in held {
        assert_eq!(reopened.binding_reference(id).unwrap(), reference);
    }
}

#[test]
fn shallow_legacy_name_remains_usable_but_binding_reads_and_promotion_are_refused() {
    let original = identity();
    original
        .inner
        .doc
        .get_map("meta")
        .insert("schema_version", 1)
        .unwrap();
    original.inner.doc.commit();
    let bytes = original
        .inner
        .doc
        .export(loro::ExportMode::shallow_snapshot(
            &original.inner.doc.oplog_frontiers(),
        ))
        .unwrap();
    let shallow = IdentityManifest::from_snapshot(&bytes).unwrap();
    assert!(shallow.inner.doc.is_shallow());
    assert_eq!(shallow.collaboration_display_name(), None);
    shallow.set_collaboration_display_name("Ana").unwrap();
    let mut reference = binding::tests::reference();
    reference.profile = shallow.profile().unwrap().id;
    let version = shallow.version();
    assert!(shallow.retain_binding_reference(&reference).is_err());
    assert!(shallow.binding_reference(reference.id().unwrap()).is_err());
    assert_eq!(shallow.version(), version);
    let reopened = IdentityManifest::from_snapshot(&shallow.export_snapshot().unwrap()).unwrap();
    assert_eq!(
        reopened.collaboration_display_name().as_deref(),
        Some("Ana")
    );

    original.retain_binding_reference(&reference).unwrap();
    let proof_shallow = original
        .inner
        .doc
        .export(loro::ExportMode::shallow_snapshot(
            &original.inner.doc.oplog_frontiers(),
        ))
        .unwrap();
    assert!(IdentityManifest::from_snapshot(&proof_shallow).is_err());
}

#[test]
fn binding_pending_ancestors_and_nested_container_substitutions_are_not_admitted() {
    let source = identity();
    let mut target = IdentityManifest::from_snapshot(&source.export_snapshot().unwrap()).unwrap();
    let mut reference = binding::tests::reference();
    reference.profile = source.profile().unwrap().id;
    source.retain_binding_reference(&reference).unwrap();
    let middle = source.version();
    let ancestor = source.export_snapshot().unwrap();
    reference.actor.device[0] ^= 1;
    source.retain_binding_reference(&reference).unwrap();
    let delta = source.export_updates_since(&middle).unwrap();
    let before = target.version();
    assert!(target.import_frames(&[delta.clone()]).is_err());
    assert_eq!(target.version(), before);
    target.import_frames(&[ancestor, delta]).unwrap();
    assert_eq!(
        target.binding_reference(reference.id().unwrap()).unwrap(),
        reference
    );

    let bad = IdentityManifest::from_snapshot(&target.export_snapshot().unwrap()).unwrap();
    bad.inner
        .doc
        .get_map("binding_references")
        .insert_container("nested", loro::LoroMap::new())
        .unwrap();
    bad.inner.doc.commit();
    assert!(IdentityManifest::from_snapshot(&bad.export_snapshot().unwrap()).is_err());
}
