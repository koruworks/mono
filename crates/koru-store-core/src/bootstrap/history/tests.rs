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
        pinned: true,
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
    changed.pinned = !marked.pinned;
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
    assert_eq!(
        verify_indexed_marker(&orphan_bytes, &orphan_entry, &index)
            .unwrap_err()
            .message(),
        UNINDEXED_VERSION
    );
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

fn varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// The one-id frontier of `version()` (peer 128) respelled two ways Loro's
/// decoder accepts: the id listed twice, and the peer as a padded varint.
fn respelled_frontiers(value: &DocumentVersion) -> Vec<Vec<u8>> {
    let frontiers = loro::Frontiers::decode(&value.frontiers).unwrap();
    let ids = frontiers.iter().collect::<Vec<_>>();
    assert_eq!(ids.len(), 1);
    let id = ids[0];
    let mut twice = Vec::new();
    varint(&mut twice, 2);
    for _ in 0..2 {
        varint(&mut twice, id.peer);
        varint(&mut twice, (id.counter as u64) << 1);
    }
    let mut padded_peer = Vec::new();
    varint(&mut padded_peer, 1);
    // peer 128 is [0x80, 0x01]; [0x80, 0x81, 0x00] is the same value.
    assert_eq!(id.peer, 128);
    padded_peer.extend_from_slice(&[0x80, 0x81, 0x00]);
    varint(&mut padded_peer, (id.counter as u64) << 1);
    for respelled in [&twice, &padded_peer] {
        assert_eq!(loro::Frontiers::decode(respelled).unwrap().len(), 1);
    }
    vec![twice, padded_peer]
}

/// Review W9, item 1 and 2. Before the canonical rule a frontier listing its id
/// twice panicked inside Loro's `Frontiers::eq`, and a padded peer installed a
/// second row for one state. Each spelling is now refused, without a panic,
/// through the receiver's real path for a version resource.
#[test]
fn respelled_frontier_and_clock_bytes_are_refused_without_panicking() {
    let value = version();
    for frontiers in respelled_frontiers(&value) {
        assert_ne!(frontiers, value.frontiers);
        let forged_id = DocumentVersionId::from_uuid(uuid::Uuid::from_u128(77));
        let mut index = indexed(&value, &marker(&value));
        for entry in &mut index.entries {
            if let Identity::HistoryVersion { version, .. } = &mut entry.identity {
                *version = forged_id;
            }
        }
        index.entries.sort_by(|a, b| a.identity.cmp(&b.identity));
        let entry = entry(&index, true).clone();
        let mut bytes = encode_history_version(&value).unwrap();
        let id_at = DOMAIN.len() + 16;
        bytes[id_at..id_at + 16].copy_from_slice(forged_id.as_uuid().as_bytes());
        let lengths = DOMAIN.len() + 16 + 16 + 8 + 32;
        bytes[lengths + 4..lengths + 8].copy_from_slice(&(frontiers.len() as u32).to_be_bytes());
        let f_at = lengths + 16 + value.version_vector.len();
        bytes.splice(
            f_at..f_at + value.frontiers.len(),
            frontiers.iter().copied(),
        );
        let outcome = std::panic::catch_unwind(|| {
            verify_history_version(&bytes, &entry, &NoReferences).map(|_| ())
        });
        let error = outcome
            .expect("a sender-chosen frontier must not panic")
            .unwrap_err();
        assert_eq!(error.message(), CLOCK_SPELLING, "{frontiers:?}");
        // The same row is refused by the sender's encoder and by the shared
        // check the SQLite install and the seal call.
        let mut forged = value.clone();
        forged.frontiers = frontiers.clone();
        assert_eq!(
            encode_history_version(&forged).unwrap_err().message(),
            CLOCK_SPELLING
        );
        assert_eq!(
            check_history_clocks(&value.version_vector, &frontiers)
                .unwrap_err()
                .message(),
            CLOCK_SPELLING
        );
    }
    // A version vector padded with stale duplicates of its own peer: serde's
    // map keeps the last value, so the decoded clock alone would still match.
    let vv = loro::VersionVector::decode(&value.version_vector).unwrap();
    let (peer, counter) = vv.iter().next().map(|(p, c)| (*p, *c)).unwrap();
    let mut padded = Vec::new();
    varint(&mut padded, 3);
    for c in [0i32, 1, counter] {
        varint(&mut padded, peer);
        varint(&mut padded, (c as u64) << 1);
    }
    assert_eq!(loro::VersionVector::decode(&padded).unwrap(), vv);
    let mut forged = value.clone();
    forged.version_vector = padded;
    assert_eq!(
        encode_history_version(&forged).unwrap_err().message(),
        CLOCK_SPELLING
    );
    // A padded counter or a padded count is refused the same way.
    let mut counter_padded = value.version_vector.clone();
    let last = counter_padded.pop().unwrap();
    counter_padded.extend_from_slice(&[last | 0x80, 0]);
    let mut count_padded = vec![0x81, 0];
    count_padded.extend_from_slice(&value.version_vector[1..]);
    for vv in [counter_padded, count_padded] {
        assert_eq!(
            check_history_clocks(&vv, &value.frontiers)
                .unwrap_err()
                .message(),
            CLOCK_SPELLING
        );
    }
    // Honest clocks of several peers pass, in whatever order Loro wrote the
    // version vector; a frontier out of Loro's sorted order does not.
    let doc = loro::LoroDoc::new();
    for peer in [3u64, 1, 200, 2] {
        let other = loro::LoroDoc::new();
        other.set_peer_id(peer).unwrap();
        other.get_text("t").insert(0, "x").unwrap();
        other.commit();
        doc.import(&other.export(loro::ExportMode::Snapshot).unwrap())
            .unwrap();
    }
    let frontiers = doc.oplog_frontiers().encode();
    check_history_clocks(&doc.oplog_vv().encode(), &frontiers).unwrap();
    let ids = doc.oplog_frontiers().iter().collect::<Vec<_>>();
    let mut unsorted = Vec::new();
    varint(&mut unsorted, ids.len() as u64);
    let mut sorted = ids.clone();
    sorted.sort();
    for id in sorted.iter().rev() {
        varint(&mut unsorted, id.peer);
        varint(&mut unsorted, (id.counter as u64) << 1);
    }
    assert_eq!(
        loro::Frontiers::decode(&unsorted).unwrap(),
        doc.oplog_frontiers()
    );
    assert_eq!(
        check_history_clocks(&doc.oplog_vv().encode(), &unsorted)
            .unwrap_err()
            .message(),
        CLOCK_SPELLING
    );
}

#[test]
fn reserved_and_foreign_peers_in_a_hostile_clock_refuse_cleanly() {
    let value = version();
    for peer in [u64::MAX, u64::MAX - 1, 0] {
        let mut clock = Vec::new();
        varint(&mut clock, 1);
        varint(&mut clock, peer);
        varint(&mut clock, 2);
        crate::collaborator_live::version::preflight_raw_clock(&clock).unwrap();
        for vv_side in [true, false] {
            let mut forged = value.clone();
            if vv_side {
                forged.version_vector = clock.clone();
            } else {
                forged.frontiers = clock.clone();
            }
            assert_eq!(
                encode_history_version(&forged).unwrap_err().code(),
                Code::CrdtRejected
            );
            // The same row through the receiver's decoder, bytes built by hand.
            let mut honest = encode_history_version(&value).unwrap();
            let lengths = DOMAIN.len() + 16 + 16 + 8 + 32;
            let clock_at = lengths + 16;
            let tail =
                honest.split_off(clock_at + value.version_vector.len() + value.frontiers.len());
            let (new_vv, new_f) = if vv_side {
                (clock.clone(), value.frontiers.clone())
            } else {
                (value.version_vector.clone(), clock.clone())
            };
            let mut rebuilt = honest[..lengths].to_vec();
            rebuilt.extend_from_slice(&(new_vv.len() as u32).to_be_bytes());
            rebuilt.extend_from_slice(&(new_f.len() as u32).to_be_bytes());
            rebuilt.extend_from_slice(&honest[lengths + 8..clock_at]);
            rebuilt.extend_from_slice(&new_vv);
            rebuilt.extend_from_slice(&new_f);
            rebuilt.extend_from_slice(&tail);
            assert!(decode_history_version(&rebuilt).is_err());
        }
    }
}

/// Review W9, item 3. `pinned` must be what the reason implies (every Store
/// write derives it, nothing updates it). Label, message and times have NO
/// local bound or validity rule (Store, API and UI write any text and any
/// caller time; only the HTTP routes' 2 MiB body limit applies), so a large
/// or bidirectional-control label and an extreme time stay accepted: refusing
/// them could refuse an honest workspace.
#[test]
fn marker_pinned_must_match_its_reason_while_label_text_and_times_stay_unbounded() {
    let value = version();
    for reason in [
        HistoryReason::Manual,
        HistoryReason::AutomaticActive,
        HistoryReason::AutomaticIdle,
        HistoryReason::McpBefore,
        HistoryReason::McpAfter,
        HistoryReason::RestoreBefore,
        HistoryReason::RestoreAfter,
        HistoryReason::Checkpoint,
    ] {
        for pinned in [true, false] {
            let mut marked = marker(&value);
            marked.reason = reason;
            marked.pinned = pinned;
            marked.recorded_at = Timestamp::from_millis(i64::MAX);
            marked.label = Some("L".repeat(4 << 20));
            marked.message = Some("\u{202e}\u{0}".repeat(1000));
            let bytes = super::super::capture::marker_bytes(&marked).unwrap();
            // The codec itself is only a codec.
            assert_eq!(decode_history_marker(&bytes).unwrap(), marked);
            let mut index = indexed(&value, &marked);
            index.entries.sort_by(|a, b| a.identity.cmp(&b.identity));
            let entry = entry(&index, false).clone();
            let outcome = verify_indexed_marker(&bytes, &entry, &index);
            if pinned == reason.pinned() {
                assert_eq!(outcome.unwrap(), marked);
            } else {
                assert_eq!(outcome.unwrap_err().message(), PINNED, "{reason:?}");
            }
        }
    }
}

/// Review W9, item 3, at the seal: each indexed version must be named by an
/// installed marker whose recorded time is the version's capture time.
#[test]
fn seal_requires_each_version_named_by_a_marker_recorded_at_its_capture_time() {
    let value = version();
    let marked = marker(&value);
    let index = indexed(&value, &marked);
    let key = (value.document, value.id);
    let captured = BTreeMap::from([(key, marked.recorded_at)]);
    let times = |at: &[i64]| {
        BTreeMap::from([(
            key,
            at.iter()
                .map(|at| Timestamp::from_millis(*at))
                .collect::<std::collections::BTreeSet<_>>(),
        )])
    };
    check_version_references(&index, &captured, &times(&[4567])).unwrap();
    // A later marker naming a reused version keeps the original one.
    check_version_references(&index, &captured, &times(&[4567, 9999])).unwrap();
    assert_eq!(
        check_version_references(&index, &captured, &BTreeMap::new())
            .unwrap_err()
            .message(),
        UNNAMED_VERSION
    );
    for at in [[i64::MIN], [i64::MAX], [4568]] {
        assert_eq!(
            check_version_references(&index, &captured, &times(&at))
                .unwrap_err()
                .message(),
            CAPTURE_TIME
        );
    }
}

/// The seal re-imports every saved version, each a whole snapshot, after the
/// sender's last frame and before the joiner's name submission, which the
/// sender waits for for at most 25 s. Measurement only.
#[test]
#[ignore = "measurement: per-version cost of the seal's snapshot import"]
fn seal_cost_per_saved_version_of_a_working_document() {
    use std::time::Instant;
    let doc = loro::LoroDoc::new();
    doc.set_peer_id(9).unwrap();
    let text = doc.get_text("text");
    let mut checkpoints = Vec::new();
    // A document typed over time: 40 checkpoints, 2,000 small edits apart.
    for step in 0..40 {
        for i in 0..2_000 {
            let len = text.len_unicode();
            text.insert(len, if i % 50 == 0 { "\n" } else { "word " })
                .unwrap();
            if i % 7 == 0 && len > 10 {
                text.delete(len / 2, 3).unwrap();
            }
            doc.commit();
        }
        let snapshot = doc.export(loro::ExportMode::Snapshot).unwrap();
        checkpoints.push(DocumentVersion {
            id: DocumentVersionId::new(),
            document: DocumentId::from_uuid(uuid::Uuid::from_u128(1)),
            version_vector: doc.oplog_vv().encode(),
            frontiers: doc.oplog_frontiers().encode(),
            checksum: crate::lifecycle::checksum(&snapshot),
            snapshot,
            captured_at: Timestamp::from_millis(step),
        });
    }
    let total: usize = checkpoints.iter().map(|v| v.snapshot.len()).sum();
    for received in [false, true] {
        let started = Instant::now();
        for version in &checkpoints {
            if received {
                received_clocks(version).map(|_| ()).unwrap();
            } else {
                own_clocks(version).map(|_| ()).unwrap();
            }
        }
        let elapsed = started.elapsed();
        eprintln!(
            "40 saved versions, {total} snapshot bytes: {} took {elapsed:?}, {:?} per version",
            if received {
                "received (rebuild)"
            } else {
                "own (read)"
            },
            elapsed / 40
        );
    }
}

/// Review W9, item 4. Receive and seal call `verify_indexed_marker` once per
/// marker. It was a linear scan of the index (quadratic overall: about 9 s at
/// 128k markers, 37 s at 256k); it is now a binary search. 128x the history
/// must cost far less than 128x squared.
#[test]
#[ignore = "measurement: marker reference check against history size"]
fn marker_reference_check_is_near_linear_in_history_size() {
    use std::time::Instant;
    let value = version();
    let base = indexed(&value, &marker(&value));
    let owner = base
        .entries
        .iter()
        .find(|entry| {
            matches!(entry.identity, Identity::Current { document } if document == value.document)
        })
        .unwrap()
        .clone();
    let mut rows = Vec::new();
    for n in [2_000u128, 32_000, 256_000] {
        let mut index = base.clone();
        index.entries.retain(|entry| {
            !matches!(
                entry.identity,
                Identity::HistoryVersion { .. } | Identity::HistoryMarker { .. }
            )
        });
        let mut markers = Vec::new();
        for i in 0..n {
            let version = DocumentVersionId::from_uuid(uuid::Uuid::from_u128(1_000_000 + i));
            let mut entry = owner.clone();
            entry.identity = Identity::HistoryVersion {
                document: value.document,
                version,
            };
            entry.position = Digest([9; 32]);
            index.entries.push(entry);
            let mut marked = marker(&value);
            marked.id = HistoryEntryId::from_uuid(uuid::Uuid::from_u128(5_000_000 + i));
            marked.version = version;
            let bytes = super::super::capture::marker_bytes(&marked).unwrap();
            let mut entry = owner.clone();
            entry.identity = Identity::HistoryMarker {
                document: value.document,
                entry: marked.id,
            };
            entry.position = Digest(*blake3::hash(&bytes).as_bytes());
            index.entries.push(entry.clone());
            markers.push((bytes, entry));
        }
        index.entries.sort_by(|a, b| a.identity.cmp(&b.identity));
        let started = Instant::now();
        index.validate().unwrap();
        let validate = started.elapsed();
        let started = Instant::now();
        for (bytes, entry) in &markers {
            verify_indexed_marker(bytes, entry, &index).unwrap();
        }
        let check = started.elapsed();
        eprintln!(
            "versions={n} markers={n}: Index::validate {validate:?}; verify_indexed_marker x{n} {check:?}"
        );
        rows.push((n, check));
    }
    let (_, small) = rows[0];
    let (_, large) = rows[2];
    assert!(large < small * 1_000, "{rows:?}");
}

/// The bytes a sender frames, built without encode_history_version.
fn raw_payload(value: &DocumentVersion) -> Vec<u8> {
    let mut out = DOMAIN.to_vec();
    out.extend_from_slice(value.document.as_uuid().as_bytes());
    out.extend_from_slice(value.id.as_uuid().as_bytes());
    out.extend_from_slice(&value.captured_at.millis().to_be_bytes());
    out.extend_from_slice(blake3::hash(&value.snapshot).as_bytes());
    out.extend_from_slice(&(value.version_vector.len() as u32).to_be_bytes());
    out.extend_from_slice(&(value.frontiers.len() as u32).to_be_bytes());
    out.extend_from_slice(&(value.snapshot.len() as u64).to_be_bytes());
    out.extend_from_slice(&value.version_vector);
    out.extend_from_slice(&value.frontiers);
    out.extend_from_slice(&value.snapshot);
    out
}

/// Review W9b, item 1. A well-formed, checksum-valid snapshot whose oplog
/// header entry `fr` lists its one id twice, with the version's own clocks in
/// Loro's canonical spelling. It used to reach `unreachable!()` in clocks()
/// at receive, at the seal and in the sender's encoder; each now refuses it.
#[test]
fn a_saved_version_with_a_non_normal_snapshot_header_is_refused_without_panicking() {
    use super::super::snapshot::crafted::{CRAFTED, CRAFTED_FR, CRAFTED_VV};
    check_history_clocks(&CRAFTED_VV, &CRAFTED_FR).unwrap();
    let mut value = version();
    assert_eq!(value.version_vector, CRAFTED_VV);
    assert_eq!(value.frontiers, CRAFTED_FR);
    value.snapshot = CRAFTED.to_vec();
    value.checksum = crate::lifecycle::checksum(&value.snapshot);
    let index = indexed(&value, &marker(&value));
    let entry = entry(&index, true).clone();
    let bytes = raw_payload(&value);
    let receive = std::panic::catch_unwind(|| {
        verify_history_version(&bytes, &entry, &NoReferences).map(|_| ())
    });
    let seal = std::panic::catch_unwind(|| validate_own_version(&value, &entry, &NoReferences));
    let sender = std::panic::catch_unwind(|| encode_history_version(&value).map(|_| ()));
    for (path, outcome) in [("receive", receive), ("seal", seal), ("sender", sender)] {
        let error = outcome
            .unwrap_or_else(|_| panic!("{path} panicked"))
            .unwrap_err();
        assert_eq!(
            error.message(),
            super::super::snapshot::NON_NORMAL,
            "{path}"
        );
    }
}

/// Review W9b, item 2, on the current-content path: the sender's current
/// snapshot becomes the joiner's live document, so it is refused before it
/// can be installed.
#[test]
fn a_current_snapshot_with_a_non_normal_header_is_refused_before_install() {
    use super::super::snapshot::crafted::CRAFTED;
    let value = version();
    let index = indexed(&value, &marker(&value));
    let mut current = index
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
    let vv = loro::VersionVector::decode(&value.version_vector).unwrap();
    current.position = semantic_position(&SemanticVersion::of(&vv)).unwrap();
    let received = received_current(&CRAFTED, &current, ResourceKind::Content)
        .err()
        .unwrap();
    assert_eq!(received.code(), Code::CrdtRejected);
    assert_eq!(received.message(), super::super::snapshot::NON_NORMAL);
    let own = own_current(&CRAFTED, &current, ResourceKind::Content)
        .err()
        .unwrap();
    assert_eq!(own.code(), Code::CorruptState);
    assert_eq!(own.message(), super::super::snapshot::NON_NORMAL);
    // The honest document of the same clocks passes and is rebuilt.
    let admitted = received_current(&value.snapshot, &current, ResourceKind::Content).unwrap();
    assert_eq!(
        admitted.doc.get_text("text").to_string(),
        "original history"
    );
}

/// Review W9b: honest clocks of many peers, at the varint and sign edges, of
/// an older fork and after a checkout, all pass the canonical rule.
#[test]
fn honest_clocks_of_many_peers_pass_the_canonical_rule() {
    let empty = loro::LoroDoc::new();
    check_history_clocks(
        &empty.oplog_vv().encode(),
        &empty.oplog_frontiers().encode(),
    )
    .unwrap();
    let mut peers = vec![
        0u64,
        1,
        127,
        128,
        16_383,
        16_384,
        1 << 35,
        1 << 62,
        1 << 63,
        (1 << 63) + 5,
        u64::MAX - 1,
    ];
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    for _ in 0..300 {
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        peers.push(x % (u64::MAX - 1));
    }
    let merged = loro::LoroDoc::new();
    merged.set_peer_id(77).unwrap();
    merged.get_text("t").insert(0, "base").unwrap();
    merged.commit();
    let base = merged.export(loro::ExportMode::Snapshot).unwrap();
    let mut middle = None;
    for (i, peer) in peers.iter().enumerate() {
        let branch = loro::LoroDoc::new();
        branch.import(&base).unwrap();
        branch.set_peer_id(*peer).unwrap();
        branch.get_text("t").insert(0, "x").unwrap();
        branch.commit();
        merged
            .import(&branch.export(loro::ExportMode::all_updates()).unwrap())
            .unwrap();
        if i == 150 {
            middle = Some(merged.oplog_frontiers());
        }
    }
    let vv = merged.oplog_vv().encode();
    let fr = merged.oplog_frontiers().encode();
    assert!(merged.oplog_frontiers().len() > 300);
    check_history_clocks(&vv, &fr).unwrap();
    // What Store::capture_history stores for an older frontier: fork_at.
    let fork = merged.fork_at(&middle.unwrap()).unwrap();
    check_history_clocks(&fork.oplog_vv().encode(), &fork.oplog_frontiers().encode()).unwrap();
    // After a checkout the oplog clocks are unchanged and still canonical.
    merged.checkout(&fork.oplog_frontiers()).unwrap();
    check_history_clocks(
        &merged.oplog_vv().encode(),
        &merged.oplog_frontiers().encode(),
    )
    .unwrap();
    // Two orderings of one vector both pass: its order is free by design.
    let two = loro::VersionVector::decode(&vv).unwrap();
    let pairs: Vec<(u64, i32)> = two.iter().map(|(p, c)| (*p, *c)).take(2).collect();
    for order in [[0usize, 1], [1, 0]] {
        let mut spelled = Vec::new();
        varint(&mut spelled, 2);
        for i in order {
            varint(&mut spelled, pairs[i].0);
            varint(&mut spelled, (pairs[i].1 as u64) << 1);
        }
        check_history_clocks(&spelled, &[0]).unwrap();
    }
}

/// Review W9b, items 2 and 3: every non-canonical spelling, and canonical
/// clocks that are not exactly the snapshot's (including a version vector
/// padded with a zero-counter peer, which Loro's own equality accepts), is
/// refused cleanly by the receiver's decoder.
#[test]
fn non_canonical_and_zero_padded_clock_spellings_refuse_without_panicking() {
    let value = version();
    let mut spellings: Vec<(Vec<u8>, Vec<u8>, &str, &str)> = Vec::new();
    for peer in [0u64, 127, 128, 1 << 35, 1 << 62] {
        let mut overlong = Vec::new();
        varint(&mut overlong, peer);
        *overlong.last_mut().unwrap() |= 0x80;
        overlong.push(0);
        let mut f = vec![1u8];
        f.extend_from_slice(&overlong);
        f.push(0);
        spellings.push((
            value.version_vector.clone(),
            f,
            "overlong peer",
            CLOCK_SPELLING,
        ));
    }
    for (fr, what) in [
        (vec![0x81, 0x00, 128, 1, 30], "overlong count"),
        (vec![1, 128, 1, 0x9e, 0x00], "overlong counter"),
        (vec![2, 5, 0, 5, 2], "equal frontier peers"),
        (vec![2, 6, 0, 5, 0], "descending frontier peers"),
        (vec![1, 128, 1, 30, 0], "trailing byte"),
    ] {
        spellings.push((value.version_vector.clone(), fr, what, CLOCK_SPELLING));
    }
    spellings.push((
        vec![2, 128, 1, 32, 128, 1, 32],
        value.frontiers.clone(),
        "vv peer twice",
        CLOCK_SPELLING,
    ));
    spellings.push((vec![0], value.frontiers.clone(), "empty vv", CLOCK_MISMATCH));
    spellings.push((
        value.version_vector.clone(),
        vec![0],
        "empty frontier",
        CLOCK_MISMATCH,
    ));
    spellings.push((
        vec![2, 128, 1, 32, 9, 0],
        value.frontiers.clone(),
        "vv entry with counter zero",
        CLOCK_MISMATCH,
    ));
    spellings.push((
        value.version_vector.clone(),
        vec![2, 5, 0, 128, 1, 30],
        "two-id frontier",
        CLOCK_MISMATCH,
    ));
    let count = spellings.len();
    for (vv, fr, what, reason) in spellings {
        let mut forged = value.clone();
        forged.version_vector = vv;
        forged.frontiers = fr;
        let outcome =
            std::panic::catch_unwind(|| decode_history_version(&raw_payload(&forged)).map(|_| ()));
        let error = outcome
            .unwrap_or_else(|_| panic!("{what} panicked"))
            .unwrap_err();
        assert_eq!(error.message(), reason, "{what}");
    }
    assert!(count > 10);
}
