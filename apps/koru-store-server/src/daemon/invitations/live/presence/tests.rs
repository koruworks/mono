// SPDX-License-Identifier: MPL-2.0

use super::super::protocol::Frame;
use super::*;
use koru_store_core::presence::PresenceId;
use koru_store_core::presence::envelope::{LiveObservation, LiveOperation};

/// The document a presence capability statement names: version nibble 0, so
/// no generated document id (v4 or v7) is ever this one. Its last two bytes
/// are the frame kind (12) and the presence version (1).
const CAPABILITY: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x0c, 0x01];

/// The capability statement's exact bytes, and how a build that predates
/// presence reads it: an ordinary Have for a document it does not hold.
#[test]
fn the_capability_statement_is_a_have_an_older_build_ignores() {
    let bytes = capability();
    let encoded = Frame::ResourceHave {
        document: DocumentId::from_uuid(uuid::Uuid::from_bytes(CAPABILITY)),
        version: None,
    }
    .encode()
    .unwrap();
    assert_eq!(bytes, encoded);
    let mut golden = vec![0x01, 0x12, 0x01, 0x08];
    golden.extend_from_slice(&[0; 14]);
    golden.extend_from_slice(&[0x0c, 0x01, 0x02, 0x00, 0x00]);
    assert_eq!(bytes, golden);
    assert_eq!(bytes.len(), 23);
    let Ok(Frame::ResourceHave { document, version }) = Frame::decode(&bytes) else {
        panic!("an older build does not read it as a Have");
    };
    assert_eq!(document.as_uuid().as_bytes(), &CAPABILITY);
    assert!(version.is_none());
    // No generated id is ever this one: version nibble 0.
    assert_eq!(document.as_uuid().get_version_num(), 0);
}

/// Kind 12, exactly: what a build that predates presence refuses (and so
/// why nothing of it goes to a peer that has not said it understands).
#[test]
fn a_kind_12_frame_has_its_frozen_bytes_and_an_older_build_refuses_it() {
    let frame = LiveObservation {
        document: koru_store_core::DocumentId::from_uuid(PresenceId::from_bytes([4; 16])),
        window: PresenceId::from_bytes([5; 16]),
        subscription: PresenceId::from_u128(1),
        operation: LiveOperation::Admit,
    }
    .encode()
    .unwrap();
    let mut golden = vec![0x01, 0x12, 0x01, 0x0c];
    golden.extend_from_slice(&[4; 16]);
    golden.extend_from_slice(&[5; 16]);
    golden.extend_from_slice(&1u128.to_be_bytes());
    golden.push(1);
    golden.extend_from_slice(&[0; 18]);
    assert_eq!(frame, golden);
    assert_eq!(frame.len(), 71);
    assert!(Frame::decode(&frame).is_err());
}
