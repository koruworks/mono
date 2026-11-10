// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::collaboration::*;
use crate::{ProfileId, WorkspaceId};

fn id(n: u128) -> DocumentId {
    DocumentId::from_uuid(uuid::Uuid::from_u128(n))
}
fn cut() -> InitialCut {
    InitialCut {
        basis: ActivationBasis {
            workspace: WorkspaceId::from_uuid(uuid::Uuid::from_u128(1)),
            authority_id: [2; 32],
            actor: Actor {
                profile: ProfileId::from_uuid(uuid::Uuid::from_u128(3)),
                device: [4; 16],
                binding: BindingEvidenceId([5; 32]),
            },
        },
        request_id: [6; 16],
        manifest: id(7),
        governance: id(8),
        manifest_version: SemanticVersion::of(&VersionVector::from_iter([(11, 3), (2, 1)])),
        resources: vec![
            ResourceCut {
                resource: id(9),
                version: SemanticVersion::of(&VersionVector::from_iter([(8, 2)])),
                hashes: vec![format!("b3:{}", "ab".repeat(32))],
            },
            ResourceCut {
                resource: id(10),
                version: SemanticVersion::of(&VersionVector::default()),
                hashes: vec![],
            },
        ],
    }
}

#[test]
fn pending_checkpoint_bytes_require_their_ancestors_even_when_visible_head_is_empty() {
    use crate::ports::{Checkpoint, StoredUpdate, UpdateOrigin};
    let source = loro::LoroDoc::new();
    source.get_text("body").insert(0, "ancestor").unwrap();
    source.commit();
    let ancestor = source.export(loro::ExportMode::all_updates()).unwrap();
    let before = source.oplog_vv();
    source.get_text("body").insert(0, "descendant").unwrap();
    source.commit();
    let pending = source.export(loro::ExportMode::updates(&before)).unwrap();
    let checkpoint = Checkpoint {
        seq: 0,
        checksum: crate::lifecycle::checksum(&pending),
        snapshot: pending,
        version_vector: VersionVector::default().encode(),
        frontiers: vec![],
        created_at: crate::Timestamp::from_millis(1),
    };
    let mut position = StorageCut {
        resource: id(1),
        kind: crate::DocumentKind::Document,
        version: SemanticVersion::of(&VersionVector::default()),
        checkpoint: Some((0, checkpoint.checksum.clone())),
        journal_head: None,
    };
    assert!(
        CapturedDocument::from_storage(position.clone(), Some(checkpoint.clone()), vec![])
            .decode()
            .is_err()
    );
    position.version = SemanticVersion::of(&source.oplog_vv());
    position.journal_head = Some(1);
    let (_, complete) = CapturedDocument::from_storage(
        position,
        Some(checkpoint),
        vec![StoredUpdate {
            seq: 1,
            bytes: ancestor,
            received_at: crate::Timestamp::from_millis(1),
            origin: UpdateOrigin::Store,
        }],
    )
    .decode()
    .unwrap();
    assert_eq!(complete.oplog_vv(), source.oplog_vv());
}

#[test]
fn canonical_cut_literal_and_independent_blake3_known_answer() {
    // Independently encoded with Python json (compact separators) and hashed
    // using Python blake3 1.0.8. The tool is not a repository dependency.
    let literal = r#"{"basis":{"workspace":"00000000-0000-0000-0000-000000000001","authority_id":[2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2],"actor":{"profile":"00000000-0000-0000-0000-000000000003","device":[4,4,4,4,4,4,4,4,4,4,4,4,4,4,4,4],"binding":[5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5]}},"request_id":[6,6,6,6,6,6,6,6,6,6,6,6,6,6,6,6],"manifest":"00000000-0000-0000-0000-000000000007","governance":"00000000-0000-0000-0000-000000000008","manifest_version":[[2,1],[11,3]],"resources":[{"resource":"00000000-0000-0000-0000-000000000009","version":[[8,2]],"hashes":["b3:abababababababababababababababababababababababababababababababab"]},{"resource":"00000000-0000-0000-0000-00000000000a","version":[],"hashes":[]}]}"#;
    let expected = [
        b"koru:workspace-attachment-cut:current-state-with-trash:v1\0".as_slice(),
        literal.as_bytes(),
    ]
    .concat();
    assert_eq!(cut().canonical().unwrap(), expected);
    assert_eq!(
        cut().commitment().unwrap().digest.key(),
        "544c6acd2b9917d347b1d39c516b9f52ebbc2429e316e85842f63c2eb5a3ff20"
    );
}

#[test]
fn semantic_versions_have_one_stored_representation_independent_of_hashmap_order() {
    let negative = VersionVector::from_iter([(7, -1)]);
    let decoded = VersionVector::decode(&negative.encode()).unwrap();
    assert!(
        SemanticVersion::of(&decoded).bytes().is_err(),
        "negative persisted counters are rejected, not normalized away"
    );
    let left = SemanticVersion::of(&VersionVector::from_iter([(11, 3), (2, 1)]));
    let right = SemanticVersion::of(&VersionVector::from_iter([(2, 1), (11, 3)]));
    assert_eq!(left, right);
    assert_eq!(left.bytes().unwrap(), b"[[2,1],[11,3]]");
    for malformed in [
        b"[[11,3],[2,1]]".as_slice(),
        b"[[2,0]]",
        b"[[2,1],[2,1]]",
        b" [[2,1]]",
        b"[[2,-1]]",
    ] {
        assert!(SemanticVersion::from_bytes(malformed).is_err());
    }
}

#[test]
fn cut_binds_complete_resources_hashes_scope_and_semantic_heads() {
    let original = cut();
    let expected = original.commitment().unwrap();
    assert_eq!((expected.resources, expected.hashes), (2, 1));
    assert!(
        original
            .canonical()
            .unwrap()
            .starts_with(b"koru:workspace-attachment-cut:current-state-with-trash:v1\0")
    );
    for mutation in 0..11 {
        let mut changed = original.clone();
        match mutation {
            0 => changed.basis.workspace = WorkspaceId::new(),
            1 => changed.basis.authority_id[0] ^= 1,
            2 => changed.basis.actor.binding.0[0] ^= 1,
            3 => changed.request_id[0] ^= 1,
            4 => changed.manifest = id(17),
            5 => changed.governance = id(18),
            6 => {
                changed.resources.pop();
            }
            7 => changed.resources[0].hashes.clear(),
            8 => {
                changed.resources[0].version =
                    SemanticVersion::of(&VersionVector::from_iter([(8, 3)]))
            }
            9 => changed.resources[0].resource = id(4),
            10 => changed.manifest_version = SemanticVersion::of(&VersionVector::default()),
            _ => unreachable!(),
        }
        assert_ne!(
            changed.commitment().unwrap(),
            expected,
            "mutation {mutation}"
        );
    }
    let mut reversed = original.clone();
    reversed.resources.reverse();
    assert!(reversed.canonical().is_err());
    let mut duplicate = original.clone();
    duplicate.resources.push(original.resources[1].clone());
    assert!(duplicate.canonical().is_err());
    for invalid in [
        "b3:ab".to_owned(),
        format!("b3:{}", "ab".repeat(33)),
        format!("sha256:{}", "ab".repeat(32)),
        format!("b3:{}", "AB".repeat(32)),
    ] {
        let mut changed = original.clone();
        changed.resources[0].hashes = vec![invalid];
        assert!(changed.canonical().is_err());
    }
}

#[test]
fn explicit_v2_domain_and_canonical_manifest_version_preserve_legacy_absence() {
    let cut = cut();
    let mut body = GenesisBody {
        basis: cut.basis.clone(),
        request_id: cut.request_id,
        manifest: cut.manifest,
        governance: cut.governance,
        manifest_version: cut.manifest_version.bytes().unwrap(),
        appearance: Appearance {
            name: "Shared".into(),
            icon: None,
            color: None,
        },
        initial_attachments: Some(cut.commitment().unwrap()),
        invitations: None,
    };
    assert!(cut.matches(&body).unwrap());
    assert_eq!(body.governance_format(), 2);
    let bytes = SignedGenesis::signing_bytes(&body).unwrap();
    assert!(bytes.starts_with(b"koru:workspace-governance:genesis:v2\0"));
    body.manifest_version = b"[[11,3],[2,1]]".to_vec();
    assert!(SignedGenesis::signing_bytes(&body).is_err());
    body.initial_attachments = None;
    body.manifest_version = vec![];
    assert_eq!(body.governance_format(), 1);
    let bytes = SignedGenesis::signing_bytes(&body).unwrap();
    assert!(bytes.starts_with(b"koru:workspace-governance:genesis:v1\0"));
    assert!(
        !String::from_utf8(bytes)
            .unwrap()
            .contains("initial_attachments")
    );
    assert!(
        BlobRequest::Range {
            offset: 0,
            length: MAX_RANGE + 1
        }
        .validate()
        .is_err()
    );
    assert!(
        BlobRequest::Range {
            offset: u64::MAX,
            length: 1
        }
        .validate()
        .is_err()
    );
}
