// SPDX-License-Identifier: MPL-2.0

use super::*;

fn version() -> DocumentVersion {
    let doc = loro::LoroDoc::new();
    doc.set_peer_id(128).unwrap();
    doc.get_text("text").insert(0, "original history").unwrap();
    doc.commit();
    let snapshot = doc.export(loro::ExportMode::Snapshot).unwrap();
    DocumentVersion {
        id: DocumentVersionId::from_uuid(uuid::Uuid::from_u128(2)),
        document: DocumentId::from_uuid(uuid::Uuid::from_u128(1)),
        version_vector: doc.oplog_vv().encode(),
        frontiers: doc.oplog_frontiers().encode(),
        checksum: crate::lifecycle::checksum(&snapshot),
        snapshot,
        captured_at: Timestamp::from_millis(-1234567),
    }
}

#[test]
fn history_payload_preserves_every_original_row_field_and_rejects_truncation() {
    let value = version();
    let bytes = encode_history_version(&value).unwrap();
    assert_eq!(decode_history_version(&bytes).unwrap(), value);
    assert_eq!(
        encode_history_version(&decode_history_version(&bytes).unwrap()).unwrap(),
        bytes
    );
    for end in 0..bytes.len() {
        assert!(decode_history_version(&bytes[..end]).is_err());
    }
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert!(decode_history_version(&trailing).is_err());
    let mut damaged = bytes;
    *damaged.last_mut().unwrap() ^= 1;
    assert!(decode_history_version(&damaged).is_err());
}

#[test]
fn hostile_clock_counts_lengths_and_snapshot_clock_mismatch_refuse() {
    let value = version();
    let bytes = encode_history_version(&value).unwrap();
    let lengths = DOMAIN.len() + 16 + 16 + 8 + 32;
    for at in [lengths, lengths + 4, lengths + 8] {
        let mut changed = bytes.clone();
        changed[at..at + 4].fill(0xff);
        assert!(decode_history_version(&changed).is_err());
    }
    let clock = lengths + 4 + 4 + 8;
    let mut hostile = bytes.clone();
    hostile[clock] = 127;
    assert!(decode_history_version(&hostile).is_err());
    let frontier = clock + value.version_vector.len();
    let mut hostile = bytes;
    hostile[frontier] = 127;
    assert!(decode_history_version(&hostile).is_err());
    let mut mismatch = value;
    mismatch.frontiers = vec![0];
    assert!(encode_history_version(&mismatch).is_err());
    let mut mismatch = version();
    mismatch.version_vector = vec![0];
    assert!(encode_history_version(&mismatch).is_err());
}

struct NoReferences;
impl crate::shared_blobs::ReferenceExtractor for NoReferences {
    fn extract(&self, _kind: &str, _document: loro::LoroDoc) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
}

fn marker(version: &DocumentVersion) -> HistoryEntry {
    HistoryEntry {
        id: HistoryEntryId::from_uuid(uuid::Uuid::from_u128(3)),
        document: version.document,
        version: version.id,
        reason: HistoryReason::Manual,
        recorded_at: Timestamp::from_millis(4567),
        label: Some("original label".into()),
        message: None,
        boundary: None,
        pinned: false,
    }
}

/// A sender-controlled index for one Content document with one version and
/// one marker, positioned exactly as capture would position them.
fn indexed(version: &DocumentVersion, marker: &HistoryEntry) -> Index {
    let workspace = WorkspaceId::from_uuid(uuid::Uuid::from_u128(10));
    let genesis = FactId([1; 32]);
    let manifest = DocumentId::from_uuid(uuid::Uuid::from_u128(11));
    let governance = DocumentId::from_uuid(uuid::Uuid::from_u128(12));
    let descriptor = |resource, kind, format| {
        Some(ResourceDescriptor {
            workspace,
            resource,
            kind,
            format,
            genesis,
        })
    };
    let content = descriptor(version.document, ResourceKind::Content, 1);
    let kind = Some("document".to_owned());
    let vv = loro::VersionVector::decode(&version.version_vector).unwrap();
    let mut entries = vec![
        Entry {
            identity: Identity::Current { document: manifest },
            descriptor: descriptor(
                manifest,
                ResourceKind::Manifest,
                crate::collaboration::SHARED_MANIFEST_FORMAT,
            ),
            application_kind: None,
            position: Digest([2; 32]),
        },
        Entry {
            identity: Identity::Current {
                document: governance,
            },
            descriptor: descriptor(
                governance,
                ResourceKind::Governance,
                crate::collaboration::INVITATION_GOVERNANCE_FORMAT,
            ),
            application_kind: None,
            position: Digest([3; 32]),
        },
        Entry {
            identity: Identity::Current {
                document: version.document,
            },
            descriptor: content.clone(),
            application_kind: kind.clone(),
            position: Digest([4; 32]),
        },
        Entry {
            identity: Identity::BlobAuthority,
            descriptor: None,
            application_kind: None,
            position: Digest([5; 32]),
        },
        Entry {
            identity: Identity::HistoryVersion {
                document: version.document,
                version: version.id,
            },
            descriptor: content.clone(),
            application_kind: kind.clone(),
            position: semantic_position(&SemanticVersion::of(&vv)).unwrap(),
        },
        Entry {
            identity: Identity::HistoryMarker {
                document: marker.document,
                entry: marker.id,
            },
            descriptor: content,
            application_kind: kind,
            position: Digest(
                *blake3::hash(&super::super::capture::marker_bytes(marker).unwrap()).as_bytes(),
            ),
        },
    ];
    entries.sort_by(|a, b| a.identity.cmp(&b.identity));
    let index = Index {
        workspace,
        genesis,
        manifest,
        governance,
        entries,
    };
    index.validate().unwrap();
    index
}

fn entry<'a>(index: &'a Index, versions: bool) -> &'a Entry {
    index
        .entries
        .iter()
        .find(|entry| match entry.identity {
            Identity::HistoryVersion { .. } => versions,
            Identity::HistoryMarker { .. } => !versions,
            _ => false,
        })
        .unwrap()
}

#[test]
fn hostile_history_payloads_refuse_at_receipt_before_any_stage_write() {
    let value = version();
    let marked = marker(&value);
    let index = indexed(&value, &marked);
    let version_entry = entry(&index, true);
    let marker_entry = entry(&index, false);
    let bytes = encode_history_version(&value).unwrap();
    assert_eq!(
        verify_history_version(&bytes, version_entry, &NoReferences).unwrap(),
        value
    );
    let marker_bytes = super::super::capture::marker_bytes(&marked).unwrap();
    assert_eq!(
        verify_indexed_marker(&marker_bytes, marker_entry, &index).unwrap(),
        marked
    );

    let fixed = DOMAIN.len() + 16 + 16 + 8;
    let clock = fixed + 32 + 4 + 4 + 8;
    // Snapshot that does not match the carried checksum.
    let mut changed = bytes.clone();
    changed[fixed] ^= 1;
    assert!(verify_history_version(&changed, version_entry, &NoReferences).is_err());
    // A well-formed version vector or frontier that the snapshot does not have.
    // The last byte of each is a one-byte zigzag counter; +2 is counter+1.
    for last in [
        clock + value.version_vector.len() - 1,
        clock + value.version_vector.len() + value.frontiers.len() - 1,
    ] {
        let mut changed = bytes.clone();
        assert!(changed[last] < 0x7e && changed[last] % 2 == 0);
        changed[last] += 2;
        assert!(verify_history_version(&changed, version_entry, &NoReferences).is_err());
    }
    // A capture time changed after the index was built is a different payload;
    // the index cannot see it, so the resource header's digest must (below).
    let mut retimed = value.clone();
    retimed.captured_at = Timestamp::from_millis(1);
    let retimed = encode_history_version(&retimed).unwrap();
    assert_ne!(blake3::hash(&retimed), blake3::hash(&bytes));
    // Payload whose ids or document disagree with the index identity.
    for (document, id) in [
        (DocumentId::from_uuid(uuid::Uuid::from_u128(99)), value.id),
        (
            value.document,
            DocumentVersionId::from_uuid(uuid::Uuid::from_u128(99)),
        ),
    ] {
        let mut moved = value.clone();
        moved.document = document;
        moved.id = id;
        let moved = encode_history_version(&moved).unwrap();
        assert!(verify_history_version(&moved, version_entry, &NoReferences).is_err());
    }
    // Index position that is not this snapshot's semantic version.
    let mut wrong = version_entry.clone();
    wrong.position = Digest([7; 32]);
    assert!(verify_history_version(&bytes, &wrong, &NoReferences).is_err());
    // History may never stand in for a non-Content resource.
    let mut wrong = version_entry.clone();
    wrong.descriptor.as_mut().unwrap().kind = ResourceKind::Manifest;
    assert!(verify_history_version(&bytes, &wrong, &NoReferences).is_err());
    // A marker payload is never accepted as a version and vice versa.
    assert!(verify_history_version(&marker_bytes, version_entry, &NoReferences).is_err());
    assert!(verify_indexed_marker(&bytes, marker_entry, &index).is_err());

    // Marker metadata altered after the index bound it: label, capture time,
    // pinning, reason, or the version it names.
    let mut altered = Vec::new();
    let mut changed = marked.clone();
    changed.label = Some("relabelled".into());
    altered.push(changed);
    let mut changed = marked.clone();
    changed.recorded_at = Timestamp::from_millis(4568);
    altered.push(changed);
    let mut changed = marked.clone();
    changed.pinned = true;
    altered.push(changed);
    let mut changed = marked.clone();
    changed.reason = HistoryReason::Checkpoint;
    altered.push(changed);
    let mut changed = marked.clone();
    changed.version = DocumentVersionId::from_uuid(uuid::Uuid::from_u128(98));
    altered.push(changed);
    for changed in altered {
        let changed = super::super::capture::marker_bytes(&changed).unwrap();
        assert!(verify_indexed_marker(&changed, marker_entry, &index).is_err());
    }
    // A marker naming a version the index does not send, even with a
    // self-consistent index position.
    let mut orphan = marked.clone();
    orphan.version = DocumentVersionId::from_uuid(uuid::Uuid::from_u128(97));
    let orphan_bytes = super::super::capture::marker_bytes(&orphan).unwrap();
    let mut orphan_entry = marker_entry.clone();
    orphan_entry.position = Digest(*blake3::hash(&orphan_bytes).as_bytes());
    assert!(verify_history_marker(&orphan_bytes, &orphan_entry).is_ok());
    assert!(verify_indexed_marker(&orphan_bytes, &orphan_entry, &index).is_err());
}

#[test]
fn hostile_index_history_identities_refuse_before_any_resource_is_read() {
    let value = version();
    let marked = marker(&value);
    let index = indexed(&value, &marked);
    let content = entry(&index, true).clone();
    let other = DocumentId::from_uuid(uuid::Uuid::from_u128(20));
    // A second Content document that legitimately exists in this index.
    let mut base = index.clone();
    let mut current = base
        .entries
        .iter()
        .find(|entry| {
            entry.identity
                == Identity::Current {
                    document: value.document,
                }
        })
        .unwrap()
        .clone();
    current.identity = Identity::Current { document: other };
    current.descriptor.as_mut().unwrap().resource = other;
    base.entries.push(current);
    base.entries.sort_by(|a, b| a.identity.cmp(&b.identity));
    base.validate().unwrap();
    let with = |entry: Entry| {
        let mut index = base.clone();
        index.entries.push(entry);
        index.entries.sort_by(|a, b| a.identity.cmp(&b.identity));
        index
    };
    let mut moved = content.clone();
    moved.descriptor.as_mut().unwrap().resource = other;
    // One version id reused under two documents.
    let mut reused = moved.clone();
    reused.identity = Identity::HistoryVersion {
        document: other,
        version: value.id,
    };
    assert!(with(reused).validate().is_err());
    // One marker id reused under two documents.
    let mut reused = moved.clone();
    reused.identity = Identity::HistoryMarker {
        document: other,
        entry: marked.id,
    };
    assert!(with(reused).validate().is_err());
    // A version for a document that is not in the bootstrap.
    let absent = DocumentId::from_uuid(uuid::Uuid::from_u128(21));
    let mut stray = content.clone();
    stray.identity = Identity::HistoryVersion {
        document: absent,
        version: DocumentVersionId::from_uuid(uuid::Uuid::from_u128(22)),
    };
    stray.descriptor.as_mut().unwrap().resource = absent;
    assert!(with(stray).validate().is_err());
    // History for a resource of another workspace, under a known document id.
    let mut foreign = moved.clone();
    foreign.identity = Identity::HistoryVersion {
        document: other,
        version: DocumentVersionId::from_uuid(uuid::Uuid::from_u128(23)),
    };
    assert!(with(foreign.clone()).validate().is_ok());
    foreign.descriptor.as_mut().unwrap().workspace =
        WorkspaceId::from_uuid(uuid::Uuid::from_u128(24));
    assert!(with(foreign).validate().is_err());
    // An exact duplicate identity.
    assert!(with(content).validate().is_err());
}

#[test]
fn versions_always_sort_before_markers_so_replay_inserts_original_ids_first() {
    let version = Identity::HistoryVersion {
        document: DocumentId::from_uuid(uuid::Uuid::from_u128(u128::MAX)),
        version: DocumentVersionId::from_uuid(uuid::Uuid::from_u128(u128::MAX)),
    };
    let marker = Identity::HistoryMarker {
        document: DocumentId::from_uuid(uuid::Uuid::from_u128(0)),
        entry: HistoryEntryId::from_uuid(uuid::Uuid::from_u128(0)),
    };
    assert!(version < marker);
    assert!(
        Identity::Current {
            document: DocumentId::from_uuid(uuid::Uuid::from_u128(u128::MAX))
        } < version
    );
}

#[test]
fn empty_history_and_marker_metadata_roundtrip_without_new_ids_or_times() {
    let doc = loro::LoroDoc::new();
    let mut row = version();
    row.snapshot = doc.export(loro::ExportMode::Snapshot).unwrap();
    row.version_vector = doc.oplog_vv().encode();
    row.frontiers = doc.oplog_frontiers().encode();
    row.checksum = crate::lifecycle::checksum(&row.snapshot);
    assert_eq!(
        decode_history_version(&encode_history_version(&row).unwrap()).unwrap(),
        row
    );
    let marker = HistoryEntry {
        id: HistoryEntryId::from_uuid(uuid::Uuid::from_u128(3)),
        document: row.document,
        version: row.id,
        reason: HistoryReason::Manual,
        recorded_at: Timestamp::from_millis(-99),
        label: Some("saved\nname".into()),
        message: Some("message".into()),
        boundary: None,
        pinned: true,
    };
    let bytes = super::super::capture::marker_bytes(&marker).unwrap();
    assert_eq!(decode_history_marker(&bytes).unwrap(), marker);
    let mut whitespace = bytes.clone();
    whitespace.push(b' ');
    assert!(decode_history_marker(&whitespace).is_err());
    let mut trailing = bytes;
    trailing.extend_from_slice(b"[]");
    assert!(decode_history_marker(&trailing).is_err());
}
