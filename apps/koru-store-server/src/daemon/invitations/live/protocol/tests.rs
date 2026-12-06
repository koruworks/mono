// SPDX-License-Identifier: MPL-2.0

use super::*;

fn transfer() -> TransferId {
    TransferId::of_payload(b"exact payload")
}
fn cut() -> GovernanceCut {
    GovernanceCut::from_bytes([7; 32]).unwrap()
}

fn roundtrip(frame: Frame) -> Vec<u8> {
    let bytes = frame.encode().unwrap();
    assert_eq!(Frame::decode(&bytes).unwrap().encode().unwrap(), bytes);
    // Chunks have no inner length: a shorter nonempty body is another valid
    // fragment, so truncation is validated by the transfer assembler later.
    let mandatory = if bytes[3] == 6 { 41 } else { bytes.len() };
    for len in 0..mandatory {
        assert!(Frame::decode(&bytes[..len]).is_err());
    }
    let mut trailing = bytes.clone();
    trailing.push(0);
    // Chunk body intentionally consumes the whole remainder; other frames
    // are closed exact-length structures.
    if bytes[3] != 6 {
        assert!(Frame::decode(&trailing).is_err());
    }
    bytes
}

#[test]
fn live_family_is_closed_and_has_frozen_small_vectors() {
    assert_eq!(roundtrip(Frame::Ready), [1, 18, 1, 4]);
    let accepted = roundtrip(Frame::Accepted {
        transfer: transfer(),
    });
    assert_eq!(&accepted[..4], &[1, 18, 1, 9]);
    assert_eq!(accepted.len(), 36);
    let unavailable = roundtrip(Frame::Unavailable {
        reason: UnavailableReason::PayloadRefused,
        transfer: transfer(),
    });
    assert_eq!(&unavailable[..5], &[1, 18, 1, 10, 5]);
    assert_eq!(&unavailable[5..], &transfer().bytes());
    // A transfer is always named: the zero id is not one.
    let mut unnamed = unavailable.clone();
    unnamed[5..].fill(0);
    assert!(Frame::decode(&unnamed).is_err());
    roundtrip(Frame::Proof([3; 64])); // Shape only; not cryptographic acceptance.
    // Kind 11 is presence's own envelope, never a frame of this codec; and
    // nothing past it exists.
    for header in [
        [1, 18, 1, 0],
        [1, 18, 1, 11],
        [1, 18, 1, 12],
        [1, 18, 2, 4],
        [2, 18, 1, 4],
        [1, 17, 1, 4],
    ] {
        assert!(Frame::decode(&header).is_err());
    }
    assert!(Frame::decode(&vec![0; MAX_FRAME + 1]).is_err());
}

#[test]
fn a_governance_have_is_exactly_a_cut() {
    let have = roundtrip(Frame::GovernanceHave { cut: cut() });
    assert_eq!(&have[..4], &[1, 18, 1, 5]);
    assert_eq!(&have[4..], &cut().bytes());
    // A fact list after the cut, as membership's own Have carries, is not
    // part of Live's.
    let mut listed = have.clone();
    listed.extend_from_slice(&1u16.to_be_bytes());
    listed.extend_from_slice(&[1; 32]);
    assert!(Frame::decode(&listed).is_err());
}

#[test]
fn resource_requests_preserve_semantic_clocks_and_snapshot_is_explicit() {
    let document = DocumentId::new();
    let snapshot = roundtrip(Frame::ResourceHave {
        document,
        version: None,
    });
    assert_eq!(snapshot.len(), 23);
    assert_eq!(&snapshot[20..], &[2, 0, 0]);
    let mut clock = loro::VersionVector::default();
    clock.set_end(loro::ID::new(u64::MAX, i32::MAX));
    let bytes = roundtrip(Frame::ResourceHave {
        document,
        version: Some(clock.clone()),
    });
    assert!(
        matches!(Frame::decode(&bytes).unwrap(),Frame::ResourceHave {version:Some(decoded),..} if decoded==clock)
    );
    let header = roundtrip(Frame::ResourceHeader {
        kind: ResourceHeaderKind::Content,
        transfer: transfer(),
        cut: cut(),
        document,
        total: 1,
        frames: 1,
    });
    assert_eq!(header.len(), 91);
    // Kind 2 decodes, so a session can answer it unsupported before
    // assembling anything; any other kind refuses.
    let mut managed = header.clone();
    managed[4] = 2;
    assert!(matches!(
        Frame::decode(&managed).unwrap(),
        Frame::ResourceHeader {
            kind: ResourceHeaderKind::ManagedManifest,
            ..
        }
    ));
    let mut unknown = header;
    unknown[4] = 3;
    assert!(Frame::decode(&unknown).is_err());
    let mut hostile = vec![1, 18, 1, 7];
    hostile.extend_from_slice(document.as_uuid().as_bytes());
    hostile.extend_from_slice(&[1, 0, 10, 255]);
    assert!(Frame::decode(&hostile).is_err());
}

#[test]
fn chunks_obey_outer_frame_budget_without_empty_payloads() {
    let bytes = roundtrip(Frame::Chunk {
        transfer: transfer(),
        offset: 0,
        bytes: vec![1; CHUNK_BYTES],
    });
    assert_eq!(bytes.len(), MAX_FRAME);
    assert!(
        Frame::Chunk {
            transfer: transfer(),
            offset: 0,
            bytes: vec![]
        }
        .encode()
        .is_err()
    );
    assert!(
        Frame::Chunk {
            transfer: transfer(),
            offset: 0,
            bytes: vec![0; CHUNK_BYTES + 1]
        }
        .encode()
        .is_err()
    );
    let mut zero = bytes;
    zero[4..36].fill(0);
    assert!(Frame::decode(&zero).is_err());
}

#[test]
fn maximum_reference_fits_mutual_challenge_and_bootstrap_cannot_cross_scope() {
    use koru_store_core::ProfileId;
    use koru_store_core::collaboration::Actor;
    use koru_store_core::profile_units::binding::{
        DeviceIdentity, EdgeReference, GrantKind, MAX_PATH_EDGES,
    };
    let identity = DeviceIdentity {
        device: [1; 16],
        public_key: [2; 32],
        endpoint: [3; 32],
    };
    let reference = BindingReference::device_chain(
        ProfileId::new(),
        identity,
        identity,
        vec![
            EdgeReference {
                forward_kind: GrantKind::Profile,
                reverse_kind: GrantKind::AllData,
                relationship: [4; 16],
                forward_grant: [5; 16],
                reverse_grant: [6; 16],
            };
            MAX_PATH_EDGES
        ],
    )
    .unwrap();
    assert_eq!(reference.encode().unwrap().len(), MAX_ENCODED_BYTES);
    let initiator = Context {
        workspace: WorkspaceId::new(),
        genesis: FactId([7; 32]),
        actor: Actor {
            profile: reference.profile(),
            device: identity.device,
            binding: reference.id().unwrap(),
        },
        generation: Generation::Initial,
        claimant_endpoint: [8; 32],
        provider_endpoint: identity.endpoint,
        scope: Scope::Live,
        nonce: [9; 32],
    };
    let mut provider = initiator.clone();
    provider.nonce = [10; 32];
    let begin = roundtrip(Frame::Begin {
        workspace: initiator.workspace,
        genesis: initiator.genesis,
        generation: initiator.generation,
        reference: reference.clone(),
        nonce: initiator.nonce,
    });
    assert!(begin.len() < MAX_FRAME);
    let frame = Frame::Challenge {
        initiator: initiator.clone(),
        provider: provider.clone(),
        reference: reference.clone(),
        signature: [11; 64],
    };
    let encoded = roundtrip(frame);
    assert_eq!(
        encoded.len(),
        4 + MESSAGE_LEN * 2 + 2 + MAX_ENCODED_BYTES + 64
    );
    assert!(encoded.len() < MAX_FRAME);
    provider.scope = Scope::Bootstrap;
    assert!(
        Frame::Challenge {
            initiator,
            provider,
            reference,
            signature: [11; 64]
        }
        .encode()
        .is_err()
    );
    // Contexts/signature bytes above are codec shape fixtures only, not a
    // claim that their bindings, signatures or mutual session are authorized.
}
