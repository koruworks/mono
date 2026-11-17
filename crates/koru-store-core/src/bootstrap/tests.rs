// SPDX-License-Identifier: MPL-2.0

use super::*;

fn index() -> Index {
    let workspace = WorkspaceId::new();
    let genesis = FactId([1; 32]);
    let manifest = DocumentId::new();
    let governance = DocumentId::new();
    let descriptor = |resource, kind, format| ResourceDescriptor {
        workspace,
        resource,
        kind,
        format,
        genesis,
    };
    let mut entries = vec![
        Entry {
            identity: Identity::Current { document: manifest },
            descriptor: Some(descriptor(manifest, ResourceKind::Manifest, 3)),
            application_kind: None,
            position: Digest([2; 32]),
        },
        Entry {
            identity: Identity::Current {
                document: governance,
            },
            descriptor: Some(descriptor(governance, ResourceKind::Governance, 3)),
            application_kind: None,
            position: Digest([3; 32]),
        },
        Entry {
            identity: Identity::BlobAuthority,
            descriptor: None,
            application_kind: None,
            position: Digest([4; 32]),
        },
    ];
    entries.sort_by(|a, b| a.identity.cmp(&b.identity));
    Index {
        workspace,
        genesis,
        manifest,
        governance,
        entries,
    }
}
fn header(index: &VerifiedIndex, bytes: &[u8]) -> ResourceHeader {
    ResourceHeader {
        cut: index.digest(),
        ordinal: 0,
        length: bytes.len() as u64,
        digest: Digest(*blake3::hash(bytes).as_bytes()),
    }
}

#[test]
fn duplicate_cross_workspace_history_and_missing_authority_are_refused() {
    let index = index();
    index.validate().unwrap();
    let mut changed = index.clone();
    changed.entries.insert(0, changed.entries[0].clone());
    assert!(changed.validate().is_err());
    let mut changed = index.clone();
    changed.entries[0].descriptor.as_mut().unwrap().workspace = WorkspaceId::new();
    assert!(changed.validate().is_err());
    let mut changed = index.clone();
    changed
        .entries
        .retain(|entry| entry.identity != Identity::BlobAuthority);
    assert!(changed.validate().is_err());
    let mut changed = index.clone();
    changed.entries.push(Entry {
        identity: Identity::HistoryMarker {
            document: index.manifest,
            entry: HistoryEntryId::new(),
        },
        descriptor: changed
            .entries
            .iter()
            .find(|entry| {
                entry.identity
                    == Identity::Current {
                        document: index.manifest,
                    }
            })
            .unwrap()
            .descriptor
            .clone(),
        application_kind: None,
        position: Digest([5; 32]),
    });
    changed.entries.sort_by(|a, b| a.identity.cmp(&b.identity));
    assert!(
        changed.validate().is_err(),
        "history cannot smuggle arbitrary metadata as a content resource"
    );
}

#[test]
fn ranges_are_cut_resource_and_offset_bound_before_sink_and_completion() {
    let index = index().verify().unwrap();
    let bytes = b"complete resource";
    let header = header(&index, bytes);
    let mut receiving = Receiving::start(&index, header.clone()).unwrap();
    let mut held = Vec::new();
    for (cut, ordinal, offset, input) in [
        (Digest([9; 32]), 0, 0, &bytes[..4]),
        (header.cut, 1, 0, &bytes[..4]),
        (header.cut, 0, 1, &bytes[..4]),
        (header.cut, 0, 0, &bytes[..5]),
    ] {
        assert!(
            receiving
                .chunk(cut, ordinal, offset, input, 4, |_| panic!(
                    "invalid range must not reach storage"
                ))
                .is_err()
        );
    }
    for (part, chunk) in bytes.chunks(4).enumerate() {
        receiving
            .chunk(header.cut, 0, (part * 4) as u64, chunk, 4, |chunk| {
                held.extend_from_slice(chunk);
                Ok(())
            })
            .unwrap();
    }
    let complete = receiving.finish().unwrap();
    assert_eq!(complete.header(), &header);
    assert_eq!(held, bytes);
    let incomplete = Receiving::start(&index, header).unwrap();
    assert!(incomplete.finish().is_err());
}

#[test]
fn failed_media_write_poisoned_resource_and_hash_mismatch_cannot_complete() {
    let index = index().verify().unwrap();
    let bytes = b"abcd";
    let header = header(&index, bytes);
    let mut receiving = Receiving::start(&index, header.clone()).unwrap();
    assert!(
        receiving
            .chunk(header.cut, 0, 0, bytes, 4, |_| Err(Error::bare(
                Code::StorageFailed
            )))
            .is_err()
    );
    assert!(
        receiving
            .chunk(header.cut, 0, 0, bytes, 4, |_| panic!(
                "poisoned sink must not be retried"
            ))
            .is_err()
    );
    assert!(receiving.finish().is_err());
    let mut receiving = Receiving::start(&index, header.clone()).unwrap();
    receiving
        .chunk(header.cut, 0, 0, b"abce", 4, |_| Ok(()))
        .unwrap();
    assert!(receiving.finish().is_err());
    let large = ResourceHeader {
        length: crate::ports::BLOB_UPLOAD_BODY_LIMIT + 1,
        ..header
    };
    large.check(&index).unwrap(); // The blob limit is not a whole-document cap.
}

/// **The Join cannot carry bytes** (Q68, phase 2): an index entry naming a
/// blob, as an older build listed every sealed picture and file, does not
/// parse, so an index holding one is refused whole before anything is staged.
#[test]
fn an_index_naming_a_blob_is_refused_whole() {
    let index = index();
    let canonical = index.canonical().unwrap();
    Index::decode(&canonical).unwrap();
    let prefix = b"koru:workspace-bootstrap-index:v1\0";
    let mut value: serde_json::Value =
        serde_json::from_slice(canonical.strip_prefix(&prefix[..]).unwrap()).unwrap();
    let mut blob = value["entries"][0].clone();
    blob["identity"] = serde_json::json!({
        "kind": "blob",
        "hash": format!("b3:{}", blake3::hash(b"picture").to_hex()),
    });
    blob["descriptor"] = serde_json::Value::Null;
    blob["application_kind"] = serde_json::Value::Null;
    assert!(serde_json::from_value::<Entry>(blob.clone()).is_err());
    value["entries"].as_array_mut().unwrap().push(blob);
    let mut forged = prefix.to_vec();
    forged.extend(serde_json::to_vec(&value).unwrap());
    assert_eq!(
        Index::decode(&forged).err().map(|error| error.code()),
        Some(Code::InvalidRequest)
    );
}

/// A Join audits only the kinds in the shared table. Any other kind is
/// installed with no references and never reaches the application auditor,
/// which would refuse it and so stop every Join of the workspace.
#[test]
fn a_join_skips_the_audit_of_a_kind_outside_the_shared_table() {
    struct Audit(std::sync::atomic::AtomicUsize);
    impl crate::shared_blobs::ReferenceExtractor for Audit {
        fn extract(&self, kind: &str, _: loro::LoroDoc) -> Result<Vec<String>> {
            assert!(is_shared_kind(kind), "{kind} reached the auditor");
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(vec![format!("b3:{}", blake3::hash(b"named").to_hex())])
        }
    }
    let audit = Audit(Default::default());
    for kind in [
        "koru-run",
        "koru-schedule",
        "koru-social-post",
        "a-newer-kind",
    ] {
        assert!(
            join_references(&audit, Some(kind), loro::LoroDoc::new())
                .unwrap()
                .is_empty()
        );
    }
    for kind in SHARED_KINDS {
        assert_eq!(
            join_references(&audit, Some(kind), loro::LoroDoc::new())
                .unwrap()
                .len(),
            1
        );
    }
    assert_eq!(
        audit.0.load(std::sync::atomic::Ordering::SeqCst),
        SHARED_KINDS.len()
    );
    assert!(join_references(&audit, None, loro::LoroDoc::new()).is_err());
}
