// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::pages::deletion::{DecisionId, EventId, Keep};

fn audit(doc: &LoroDoc, accepted: bool) {
    let before = doc.with_state(|state| state.get_all_container_value_flat());
    let version = doc.oplog_vv();
    let result = SystemDoc::audit_attachment_document(doc.clone());
    assert_eq!(
        result.is_ok(),
        accepted,
        "{result:?}; raw state: {before:?}"
    );
    if let Ok(references) = result {
        assert!(references.is_empty());
    }
    assert_eq!(doc.oplog_vv(), version);
    assert_eq!(
        doc.with_state(|state| state.get_all_container_value_flat()),
        before,
        "even registering an absent root would violate purity"
    );
}

fn populated() -> (SystemDoc, ListId, TagId) {
    let mut sys = SystemDoc::create().unwrap();
    let mut definition = AttributeDefinition::custom("user.effort", "Effort", ValueType::Select)
        .with_options(vec!["small".into(), "blob:opaque text".into()]);
    definition.id = "existing arbitrary definition identifier".into();
    sys.define(&definition).unwrap();
    sys.set_default_timezone(Some(&TimeZoneName::parse("Europe/Zurich").unwrap()))
        .unwrap();
    sys.add_dictionary_word("opaque language", "opaque word / blob:x")
        .unwrap();
    let tag = sys.create_tag("Topic", Some("future-color"), 1).unwrap();
    let list = sys
        .create_list_under(None, "blob:not-a-locator", Some("blob:opaque-color"), 1)
        .unwrap()
        .id();
    sys.set_list_order(list, Some(7)).unwrap();
    for page in [PageKey::List(list), PageKey::Bucket(Bucket::Today)] {
        sys.add_page_generation(page, 0).unwrap();
        sys.set_page_override(page, 0, Some("blob:literal-title"))
            .unwrap();
        sys.add_page_generation(page, 1).unwrap();
        sys.set_page_note_shown(page, false).unwrap();
        // These can be foreign or dangling; neither is an authority grant.
        sys.attach_to_page(page, DocumentId::new(), 123).unwrap();
        let event = EventId::new();
        let vv = loro::VersionVector::from_iter([(3, 7), (9, 1)]);
        sys.write_deletion(page, 0, event, &vv, 10).unwrap();
        sys.report_uncovered(page, 0, 3, event, &vv).unwrap();
        sys.write_keep(
            page,
            0,
            event,
            DecisionId::new(),
            &Keep {
                replica: 3,
                covers: vv,
            },
        )
        .unwrap();
        sys.write_recover(page, 0, 3, [event]).unwrap();
    }
    // Normal replacement freezes a localized bucket token as well as text.
    let tomorrow = PageKey::Bucket(
        Bucket::ALL
            .into_iter()
            .find(|value| *value != Bucket::Today)
            .unwrap(),
    );
    sys.add_page_generation(tomorrow, 0).unwrap();
    sys.add_page_generation(tomorrow, 1).unwrap();
    sys.delete_list(list, 99).unwrap();
    (sys, list, tag)
}

#[test]
fn lazy_and_all_normal_writer_families_are_pure_zero_reference_sources() {
    let lazy = SystemDoc::create().unwrap();
    audit(&lazy.doc, true);
    let (sys, _, _) = populated();
    audit(&sys.doc, true);
}

#[test]
fn defaults_dangling_aliases_and_reciprocal_aliases_are_not_normalized() {
    let sys = SystemDoc::create().unwrap();
    // The owner parser validates a timezone name's shape, not its existence.
    sys.doc
        .get_map(C_META)
        .insert(K_DEFAULT_TIMEZONE, "unknown/zone")
        .unwrap();
    let tags = sys.doc.get_map(C_TAGS);
    let a = TagId::new();
    let b = TagId::new();
    let first = tags.ensure_mergeable_map(&a.to_storage()).unwrap();
    first.insert(K_TAG_ALIAS, b.to_storage()).unwrap();
    audit(&sys.doc, true);
    tags.ensure_mergeable_map(&b.to_storage())
        .unwrap()
        .insert(K_TAG_ALIAS, a.to_storage())
        .unwrap();
    sys.doc
        .get_map(C_LISTS)
        .ensure_mergeable_map(&ListId::new().to_storage())
        .unwrap();
    let definition = sys
        .doc
        .get_map(C_DEFINITIONS)
        .ensure_mergeable_map("opaque id")
        .unwrap();
    definition.insert(K_DEF_KEY, "user.minimal").unwrap();
    definition.insert(K_DEF_TYPE, "text").unwrap();
    audit(&sys.doc, true);
}

#[test]
fn concurrent_duplicate_tags_remain_two_raw_records_without_folding() {
    let mut a = SystemDoc::create().unwrap();
    let mut b = SystemDoc::from_snapshot(&a.export_snapshot().unwrap()).unwrap();
    let left = a.create_tag("Same name", None, 1).unwrap();
    let right = b.create_tag("Same name", None, 1).unwrap();
    assert_ne!(left, right);
    a.doc.import(&b.export_all_updates().unwrap()).unwrap();
    let tags = a.doc.get_map(C_TAGS);
    assert_eq!(tags.len(), 2);
    audit(&a.doc, true);
    for id in [left, right] {
        let row = tags.ensure_mergeable_map(&id.to_storage()).unwrap();
        assert!(row.get(K_TAG_ALIAS).is_none());
    }
}

#[test]
fn a_shallow_system_is_not_a_complete_activation_source() {
    let (sys, _, _) = populated();
    let bytes = sys
        .doc
        .export(loro::ExportMode::shallow_snapshot(
            &sys.doc.oplog_frontiers(),
        ))
        .unwrap();
    let shallow = LoroDoc::new();
    shallow.import(&bytes).unwrap();
    assert!(shallow.is_shallow());
    audit(&shallow, false);
}

#[test]
fn ordinary_nested_map_containers_and_empty_children_survive_snapshot_reopen() {
    // Private record readers accept ordinary Map containers as well as the
    // deterministic children current writers use. Exercise both live and
    // decoded state; no arbitrary missing normal reference gets an empty value.
    let sys = SystemDoc::create().unwrap();
    sys.doc
        .get_map(C_TAGS)
        .insert_container(&TagId::new().to_storage(), LoroMap::new())
        .unwrap();
    let list = sys
        .doc
        .get_map(C_LISTS)
        .insert_container(&ListId::new().to_storage(), LoroMap::new())
        .unwrap();
    list.insert_container(K_PAGE_FILES, LoroMap::new()).unwrap();
    sys.doc
        .get_map(C_DICTIONARY)
        .insert_container("opaque", LoroMap::new())
        .unwrap();
    let definition = sys
        .doc
        .get_map(C_DEFINITIONS)
        .insert_container("legacy definition", LoroMap::new())
        .unwrap();
    definition.insert(K_DEF_KEY, "user.legacy").unwrap();
    definition.insert(K_DEF_TYPE, "text").unwrap();
    sys.doc.commit();
    audit(&sys.doc, true);
    let bytes = sys.export_snapshot().unwrap();
    let reopened = LoroDoc::new();
    reopened.import(&bytes).unwrap();
    audit(&reopened, true);
}

#[test]
fn causal_coverage_checks_counter_semantics_without_reencoding_equality() {
    for entries in [vec![], vec![(7, 0)], vec![(9, 2), (3, 1)]] {
        let vv = loro::VersionVector::from_iter(entries);
        assert!(coverage(&LoroValue::Binary(vv.encode().into())).is_ok());
    }
    let negative = loro::VersionVector::from_iter([(7, -1)]);
    assert!(coverage(&LoroValue::Binary(negative.encode().into())).is_err());
}

#[test]
fn canonical_mergeable_markers_are_bound_to_parent_key_and_kind_without_creating_roots() {
    let parent = ContainerID::try_from("cid:root-tags:Map").unwrap();
    let key = "00000000-0000-0000-0000-000000000001".to_owned();
    let marker = loro_common::mergeable_marker(&parent, &key, ContainerType::Map);
    let sys = SystemDoc::create().unwrap();
    sys.doc
        .get_map(C_TAGS)
        .insert(&key, marker.clone())
        .unwrap();
    let child = ContainerID::new_mergeable(&parent, &key, ContainerType::Map);
    let LoroValue::Map(flat) = sys
        .doc
        .with_state(|state| state.get_all_container_value_flat())
    else {
        panic!();
    };
    assert!(
        !flat.contains_key(&child.to_string()),
        "fixture has only the active marker"
    );
    audit(&sys.doc, true);

    for case in 0..4 {
        let sys = SystemDoc::create().unwrap();
        match case {
            0 => {
                sys.doc
                    .get_map(C_TAGS)
                    .insert("00000000-0000-0000-0000-000000000002", marker.clone())
                    .unwrap();
            }
            1 => {
                sys.doc
                    .get_map(C_LISTS)
                    .insert(&key, marker.clone())
                    .unwrap();
            }
            2 => {
                let LoroValue::Binary(bytes) = marker.clone() else {
                    panic!();
                };
                let mut bytes = bytes.unwrap();
                *bytes.last_mut().unwrap() ^= 1;
                sys.doc
                    .get_map(C_TAGS)
                    .insert(&key, LoroValue::Binary(bytes.into()))
                    .unwrap();
            }
            3 => {
                sys.doc
                    .get_map(C_TAGS)
                    .insert(
                        &key,
                        loro_common::mergeable_marker(&parent, &key, ContainerType::Text),
                    )
                    .unwrap();
            }
            _ => unreachable!(),
        }
        audit(&sys.doc, false);
    }
}

#[test]
fn wrong_future_and_colliding_roots_or_markers_refuse_without_mutation() {
    for case in 0..9 {
        let sys = SystemDoc::create().unwrap();
        match case {
            0 => {
                sys.doc.get_map(C_META).delete(K_SYSTEM_SCHEMA).unwrap();
            }
            1 => {
                sys.doc.get_map(C_META).insert(K_SYSTEM_SCHEMA, 2).unwrap();
            }
            2 => {
                sys.doc
                    .get_map(C_META)
                    .insert(K_SYSTEM_SCHEMA, "1")
                    .unwrap();
            }
            3 => {
                sys.doc.get_map(C_META).insert("schema_version", 1).unwrap();
            }
            4 => {
                sys.doc
                    .get_map(C_META)
                    .insert(K_DEFAULT_TIMEZONE, "+02:00")
                    .unwrap();
            }
            5 => {
                sys.doc.get_list(C_META).push("collision").unwrap();
            }
            6 => {
                sys.doc.get_list(C_TAGS).push("wrong type").unwrap();
            }
            7 => {
                sys.doc
                    .get_map("future_root")
                    .insert("blob", "b3:any")
                    .unwrap();
            }
            8 => {
                sys.doc.get_map(C_META).insert("icon", "blob:any").unwrap();
            }
            _ => unreachable!(),
        }
        audit(&sys.doc, false);
    }
}

#[test]
fn every_present_scalar_family_is_checked_including_tombstones() {
    for (root, field) in [
        (C_DEFINITIONS, K_DEF_KEY),
        (C_DEFINITIONS, K_DEF_LABEL),
        (C_DEFINITIONS, K_DEF_TYPE),
        (C_DEFINITIONS, K_DEF_CARDINALITY),
        (C_DEFINITIONS, K_DEF_SCOPE),
        (C_DEFINITIONS, K_DEF_OPTIONS),
        (C_DEFINITIONS, K_DEF_FILTERABLE),
        (C_DEFINITIONS, K_DEF_SORTABLE),
        (C_DEFINITIONS, K_DEF_GROUPABLE),
        (C_TAGS, K_TAG_NAME),
        (C_TAGS, K_TAG_COLOR),
        (C_TAGS, K_TAG_CREATED),
        (C_TAGS, K_TAG_ALIAS),
        (C_LISTS, K_LIST_NAME),
        (C_LISTS, K_LIST_COLOR),
        (C_LISTS, K_LIST_CREATED),
        (C_LISTS, K_LIST_ORDER),
        (C_LISTS, K_LIST_DELETED),
        (C_LISTS, K_PAGE_NOTE),
    ] {
        let (sys, list, tag) = populated();
        let id = match root {
            C_DEFINITIONS => "existing arbitrary definition identifier".into(),
            C_TAGS => tag.to_storage(),
            _ => list.to_storage(),
        };
        sys.doc
            .get_map(root)
            .ensure_mergeable_map(&id)
            .unwrap()
            .insert(field, LoroValue::Null)
            .unwrap();
        audit(&sys.doc, false);
    }
    for root in [C_DEFINITIONS, C_TAGS, C_LISTS, C_PAGES, C_DICTIONARY] {
        let sys = SystemDoc::create().unwrap();
        sys.doc
            .get_map(root)
            .insert("bad row", "silently skipped by private reader")
            .unwrap();
        audit(&sys.doc, false);
    }
}

#[test]
fn every_page_map_and_causal_value_is_checked_even_when_list_is_deleted() {
    for case in 0..17 {
        let (sys, list, _) = populated();
        let row = sys
            .doc
            .get_map(C_LISTS)
            .ensure_mergeable_map(&list.to_storage())
            .unwrap();
        let event = EventId::new().to_string();
        let replica_event = format!("0000000000000003|{event}");
        match case {
            0 => {
                row.ensure_mergeable_map(K_PAGE_GENS)
                    .unwrap()
                    .insert("not-generation", true)
                    .unwrap();
            }
            1 => {
                row.ensure_mergeable_map(K_PAGE_GENS)
                    .unwrap()
                    .insert("2", false)
                    .unwrap();
            }
            2 => {
                row.ensure_mergeable_map(K_PAGE_OVERRIDE)
                    .unwrap()
                    .insert("2", 7)
                    .unwrap();
            }
            3 => {
                row.ensure_mergeable_map(K_PAGE_FROZEN)
                    .unwrap()
                    .insert("2", "title")
                    .unwrap();
            }
            4 => {
                write_frozen(&row, 2, &FrozenTitle::Bucket("future-bucket".into())).unwrap();
            }
            5 => {
                row.ensure_mergeable_map(K_PAGE_FILES)
                    .unwrap()
                    .insert("b3:hash-is-not-a-document", 1)
                    .unwrap();
            }
            6 => {
                row.ensure_mergeable_map(K_PAGE_FILES)
                    .unwrap()
                    .insert(&DocumentId::new().to_storage(), "bad time")
                    .unwrap();
            }
            7 => {
                row.ensure_mergeable_map(K_PAGE_DELETIONS)
                    .unwrap()
                    .ensure_mergeable_map("0")
                    .unwrap()
                    .ensure_mergeable_map(&event)
                    .unwrap()
                    .insert(F_COVERS, "not-vv")
                    .unwrap();
            }
            8 => {
                row.ensure_mergeable_map(K_PAGE_RECOVERS)
                    .unwrap()
                    .ensure_mergeable_map("0")
                    .unwrap()
                    .insert(&replica_event, false)
                    .unwrap();
            }
            9 => {
                row.ensure_mergeable_map(K_PAGE_RECOVERS)
                    .unwrap()
                    .ensure_mergeable_map("0")
                    .unwrap()
                    .insert("bad-event", true)
                    .unwrap();
            }
            10 => {
                row.ensure_mergeable_map(K_PAGE_UNCOVERED)
                    .unwrap()
                    .ensure_mergeable_map("0")
                    .unwrap()
                    .insert(&replica_event, LoroValue::Binary(vec![255].into()))
                    .unwrap();
            }
            11 => {
                row.ensure_mergeable_map(K_PAGE_KEEPS)
                    .unwrap()
                    .ensure_mergeable_map("0")
                    .unwrap()
                    .ensure_mergeable_map(&event)
                    .unwrap()
                    .ensure_mergeable_map(&DecisionId::new().to_string())
                    .unwrap()
                    .insert(F_KEEP_REPLICA, "not-hex")
                    .unwrap();
            }
            12 => {
                row.insert(K_PAGE_FILES, "wrong container").unwrap();
            }
            13 => {
                row.insert("future_blob", "b3:hidden").unwrap();
            }
            14 => {
                sys.doc
                    .get_map(C_DICTIONARY)
                    .ensure_mergeable_map("opaque")
                    .unwrap()
                    .insert("word", false)
                    .unwrap();
            }
            15 => {
                sys.doc
                    .get_map(C_PAGES)
                    .ensure_mergeable_map("future-bucket")
                    .unwrap();
            }
            16 => {
                row.ensure_mergeable_map(K_PAGE_FROZEN)
                    .unwrap()
                    .insert(
                        "2",
                        LoroValue::Map(
                            std::collections::HashMap::from([
                                ("kind".into(), LoroValue::from("future")),
                                ("value".into(), LoroValue::from("x")),
                            ])
                            .into(),
                        ),
                    )
                    .unwrap();
            }
            _ => unreachable!(),
        }
        audit(&sys.doc, false);
    }
}
