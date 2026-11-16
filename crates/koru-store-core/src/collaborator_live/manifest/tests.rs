// SPDX-License-Identifier: MPL-2.0

use super::*;

fn change() -> ManifestChange {
    let doc = loro::LoroDoc::new();
    doc.set_peer_id(7).unwrap();
    doc.get_tree("documents")
        .create(loro::TreeParentId::Root)
        .unwrap();
    doc.commit();
    ManifestChange {
        workspace: WorkspaceId::from_uuid(uuid::Uuid::from_u128(1)),
        genesis: FactId([2; 32]),
        governance_cut: GovernanceCut::from_bytes([4; 32]).unwrap(),
        manifest: DocumentId::from_uuid(uuid::Uuid::from_u128(3)),
        source_version: doc.oplog_vv(),
        updates: doc.export(loro::ExportMode::all_updates()).unwrap(),
    }
}

#[test]
fn the_manifest_payload_is_exactly_the_announced_bytes_and_round_trips() {
    let value = change();
    let bytes = value.encode().unwrap();
    assert_eq!(bytes[0], 4);
    assert_eq!(&bytes[1..17], value.workspace.as_uuid().as_bytes());
    assert_eq!(&bytes[17..49], &value.genesis.0);
    assert_eq!(&bytes[49..81], &value.governance_cut.bytes());
    assert_eq!(&bytes[81..97], value.manifest.as_uuid().as_bytes());
    let vv = version::encode(&value.source_version).unwrap();
    assert_eq!(
        u32::from_be_bytes(bytes[97..101].try_into().unwrap()) as usize,
        vv.len()
    );
    assert_eq!(&bytes[101..101 + vv.len()], vv.as_slice());
    let at = 101 + vv.len();
    assert_eq!(
        u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize,
        value.updates.len()
    );
    assert_eq!(&bytes[at + 4..], value.updates.as_slice());
    let decoded = ManifestChange::decode(&bytes).unwrap();
    assert_eq!(decoded.workspace, value.workspace);
    assert_eq!(decoded.genesis, value.genesis);
    assert_eq!(decoded.governance_cut, value.governance_cut);
    assert_eq!(decoded.manifest, value.manifest);
    assert_eq!(decoded.source_version, value.source_version);
    assert_eq!(decoded.updates, value.updates);
    for end in 0..bytes.len() {
        assert!(ManifestChange::decode(&bytes[..end]).is_err(), "{end}");
    }
    let mut trailing = bytes;
    trailing.push(0);
    assert!(ManifestChange::decode(&trailing).is_err());
}

#[test]
fn a_manifest_payload_is_never_read_as_content_nor_content_as_a_manifest_change() {
    let bytes = change().encode().unwrap();
    assert!(super::super::content::Content::decode(&bytes).is_err());
    let mut tagged_as_content = bytes.clone();
    tagged_as_content[0] = 3;
    assert!(ManifestChange::decode(&tagged_as_content).is_err());
}

#[test]
fn empty_nil_and_oversized_parts_are_refused() {
    let mut value = change();
    value.updates.clear();
    assert!(value.encode().is_err());
    let mut value = change();
    value.manifest = DocumentId::from_uuid(uuid::Uuid::nil());
    assert!(value.encode().is_err());
    let mut value = change();
    value.genesis = FactId([0; 32]);
    assert!(value.encode().is_err());

    let bytes = change().encode().unwrap();
    // A clock length past Live's clock cap.
    let mut bad = bytes.clone();
    bad[97..101].copy_from_slice(&((version::MAX_VERSION_BYTES + 1) as u32).to_be_bytes());
    assert_eq!(
        ManifestChange::decode(&bad).err().unwrap().code(),
        crate::Code::PayloadTooLarge
    );
    // An updates length of zero, or past what is there.
    let vv = u32::from_be_bytes(bytes[97..101].try_into().unwrap()) as usize;
    let at = 101 + vv;
    let mut bad = bytes.clone();
    bad[at..at + 4].copy_from_slice(&0u32.to_be_bytes());
    assert!(ManifestChange::decode(&bad).is_err());
    let mut bad = bytes;
    bad[at..at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(ManifestChange::decode(&bad).is_err());
}
