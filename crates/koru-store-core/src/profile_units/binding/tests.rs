// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::profile_units::vouch::{DEVICE_VOUCH_DOMAIN, DeviceVouchId, VouchedDevice};

fn profile() -> ProfileId {
    ProfileId::from_uuid(uuid::Uuid::from_bytes([1; 16]))
}

fn anchor() -> DeviceIdentity {
    DeviceIdentity {
        device: [2; 16],
        public_key: [3; 32],
        endpoint: [4; 32],
    }
}

fn actor() -> DeviceIdentity {
    DeviceIdentity {
        device: [5; 16],
        public_key: [6; 32],
        endpoint: [7; 32],
    }
}

fn edge() -> EdgeReference {
    EdgeReference {
        forward_kind: GrantKind::Profile,
        reverse_kind: GrantKind::Profile,
        relationship: [8; 16],
        forward_grant: [9; 16],
        reverse_grant: [10; 16],
    }
}

fn chain(path: usize) -> BindingReference {
    BindingReference::device_chain(profile(), actor(), anchor(), vec![edge(); path]).unwrap()
}

/// A kind-1 reference with one edge, the shape other modules' tests retain.
pub(crate) fn reference() -> BindingReference {
    reference_for(profile())
}

pub(crate) fn reference_for(profile: ProfileId) -> BindingReference {
    BindingReference::device_chain(profile, actor(), anchor(), vec![edge()]).unwrap()
}

/// The same chain to another actor: a different claim with a different id.
pub(crate) fn other_actor(reference: &BindingReference) -> BindingReference {
    let BindingBasis::DeviceChain { anchor, path } = reference.basis() else {
        panic!("a device chain");
    };
    let mut actor = reference.actor();
    actor.device[0] ^= 1;
    BindingReference::device_chain(reference.profile(), actor, *anchor, path.clone()).unwrap()
}

/// Kind 1 with zero edges: the origin device itself.
pub(crate) fn origin_reference() -> BindingReference {
    origin_for(profile())
}

pub(crate) fn origin_for(profile: ProfileId) -> BindingReference {
    BindingReference::device_chain(profile, anchor(), anchor(), vec![]).unwrap()
}

/// Structurally valid, not signed: this crate checks no signature.
fn statement_for(profile: ProfileId, device: DeviceIdentity) -> DeviceVouchV1 {
    DeviceVouchV1 {
        statement_id: DeviceVouchId([0x11; 16]),
        profile,
        device: VouchedDevice {
            device: device.device,
            public_key: device.public_key,
            endpoint: device.endpoint,
        },
        issued_at_millis: 1_700_000_000_000,
        signer: [0x12; 32],
        signature: [0x13; 64],
    }
}

fn statement() -> DeviceVouchV1 {
    statement_for(profile(), actor())
}

pub(crate) fn vouched_reference() -> BindingReference {
    vouched_for(profile())
}

pub(crate) fn vouched_for(profile: ProfileId) -> BindingReference {
    BindingReference::account_vouched(profile, actor(), statement_for(profile, actor())).unwrap()
}

fn pattern(prefix: &[u8], runs: &[(u8, usize)]) -> Vec<u8> {
    let mut bytes = prefix.to_vec();
    for &(byte, count) in runs {
        bytes.extend(std::iter::repeat_n(byte, count));
    }
    bytes
}

/// The three layouts written out field by field from the table in the module
/// documentation, independently of the encoder.
fn expected() -> [(BindingReference, Vec<u8>); 3] {
    let header = |kind: u8, actor: u8| {
        pattern(
            b"koru:own-profile-binding:v2\0",
            &[
                (kind, 1),
                (1, 16),
                (actor, 16),
                (actor + 1, 32),
                (actor + 2, 32),
            ],
        )
    };
    let origin = pattern(&header(1, 2), &[(2, 16), (3, 32), (4, 32), (0, 1)]);
    let chain = pattern(
        &header(1, 5),
        &[
            (2, 16),
            (3, 32),
            (4, 32),
            (1, 1),
            (1, 2),
            (8, 16),
            (9, 16),
            (10, 16),
        ],
    );
    let mut statement = pattern(
        DEVICE_VOUCH_DOMAIN,
        &[(0x11, 16), (1, 16), (5, 16), (6, 32), (7, 32)],
    );
    statement.extend_from_slice(&1_700_000_000_000i64.to_be_bytes());
    let statement = pattern(&statement, &[(0x12, 32), (0x13, 64)]);
    let vouched = [header(2, 5), statement].concat();
    [
        (origin_reference(), origin),
        (reference(), chain),
        (vouched_reference(), vouched),
    ]
}

/// Byte ranges of the vectors that name a device or a Profile twice: one byte
/// changed in either copy makes the two disagree.
const ACTOR: std::ops::Range<usize> = 45..125;
const ANCHOR: std::ops::Range<usize> = 125..205;
const PROFILE: std::ops::Range<usize> = 29..45;
/// The statement's Profile and device, inside a kind-2 reference.
const STATEMENT_PROFILE: std::ops::Range<usize> = 125 + 37..125 + 53;
const STATEMENT_DEVICE: std::ops::Range<usize> = 125 + 53..125 + 133;

#[test]
fn each_kind_has_one_fixed_width_encoding() {
    let [(_, origin), (_, chain), (_, vouched)] = expected();
    assert_eq!(origin.len(), CHAIN_BASE_BYTES);
    assert_eq!(origin.len(), 206);
    assert_eq!(chain.len(), 256);
    assert_eq!(vouched.len(), ACCOUNT_VOUCHED_BYTES);
    assert_eq!(vouched.len(), 362);
    for (value, bytes) in expected() {
        assert_eq!(value.encode().unwrap(), bytes);
        assert_eq!(BindingReference::decode(&bytes).unwrap(), value);
        assert_eq!(
            BindingReference::from_storage(&value.storage().unwrap()).unwrap(),
            value
        );
        assert_eq!(
            value.id().unwrap(),
            BindingEvidenceId(*blake3::hash(&bytes).as_bytes())
        );
    }
    assert_eq!(origin_reference().kind(), BindingKind::DeviceChain);
    assert_eq!(reference().kind(), BindingKind::DeviceChain);
    assert_eq!(vouched_reference().kind(), BindingKind::AccountVouched);
}

#[test]
fn every_single_byte_change_is_refused_or_names_another_claim() {
    let [origin, chain, vouched] = expected();
    for (kind, (value, bytes)) in [(0, origin), (1, chain), (2, vouched)] {
        let id = value.id().unwrap();
        for index in 0..bytes.len() {
            for byte in 0..=u8::MAX {
                if byte == bytes[index] {
                    continue;
                }
                let mut changed = bytes.clone();
                changed[index] = byte;
                let decoded = BindingReference::decode(&changed);
                // The doubled names refuse for that reason, not another one.
                if kind == 0 && (ACTOR.contains(&index) || ANCHOR.contains(&index)) {
                    assert_eq!(
                        decoded,
                        Err(BindingCodecError::OriginIsNotActor),
                        "byte {index}"
                    );
                }
                if kind == 2
                    && [PROFILE, ACTOR, STATEMENT_PROFILE, STATEMENT_DEVICE]
                        .iter()
                        .any(|range| range.contains(&index))
                {
                    assert_eq!(
                        decoded,
                        Err(BindingCodecError::StatementNamesAnother),
                        "byte {index}"
                    );
                }
                if let Ok(other) = decoded {
                    assert_ne!(other, value, "byte {index} = {byte:#04x}");
                    assert_eq!(other.encode().unwrap(), changed, "byte {index}");
                    assert_ne!(other.id().unwrap(), id, "byte {index} = {byte:#04x}");
                }
            }
        }
    }
}

#[test]
fn a_zero_edge_chain_must_name_its_actor_as_the_origin() {
    // Every one of the 80 bytes counts: device id, signing key, endpoint.
    for other in [
        actor(),
        DeviceIdentity {
            device: [9; 16],
            ..anchor()
        },
        DeviceIdentity {
            public_key: [9; 32],
            ..anchor()
        },
        DeviceIdentity {
            endpoint: [9; 32],
            ..anchor()
        },
    ] {
        assert_eq!(
            BindingReference::device_chain(profile(), other, anchor(), vec![]),
            Err(BindingCodecError::OriginIsNotActor)
        );
        assert_eq!(
            BindingReference::device_chain(profile(), anchor(), other, vec![]),
            Err(BindingCodecError::OriginIsNotActor)
        );
        // With an edge, an anchor that is not the actor is the normal shape.
        assert!(BindingReference::device_chain(profile(), other, anchor(), vec![edge()]).is_ok());
    }
    let mut bytes = origin_reference().encode().unwrap();
    bytes[ACTOR.start] ^= 1;
    assert_eq!(
        BindingReference::decode(&bytes),
        Err(BindingCodecError::OriginIsNotActor)
    );
}

#[test]
fn a_statement_must_name_the_reference_profile_and_actor() {
    let other_profile = ProfileId::from_uuid(uuid::Uuid::from_bytes([0x44; 16]));
    let refused = [
        statement_for(other_profile, actor()),
        statement_for(profile(), anchor()),
        statement_for(
            profile(),
            DeviceIdentity {
                public_key: [9; 32],
                ..actor()
            },
        ),
        statement_for(
            profile(),
            DeviceIdentity {
                endpoint: [9; 32],
                ..actor()
            },
        ),
    ];
    for statement in refused {
        assert_eq!(
            BindingReference::account_vouched(profile(), actor(), statement),
            Err(BindingCodecError::StatementNamesAnother)
        );
    }
    // The outer Profile or actor changed instead of the statement's.
    assert_eq!(
        BindingReference::account_vouched(other_profile, actor(), statement()),
        Err(BindingCodecError::StatementNamesAnother)
    );
    assert_eq!(
        BindingReference::account_vouched(profile(), anchor(), statement()),
        Err(BindingCodecError::StatementNamesAnother)
    );
    // The same refusals from bytes: the outer actor, then the statement's
    // device id.
    for index in [ACTOR.start, STATEMENT_DEVICE.start] {
        let mut bytes = vouched_reference().encode().unwrap();
        bytes[index] ^= 1;
        assert_eq!(
            BindingReference::decode(&bytes),
            Err(BindingCodecError::StatementNamesAnother)
        );
    }
}

#[test]
fn a_chain_holds_zero_to_sixty_four_edges_and_refuses_more() {
    let zero = origin_reference();
    let bytes = zero.encode().unwrap();
    assert_eq!(bytes.len(), CHAIN_BASE_BYTES);
    assert_eq!(BindingReference::decode(&bytes).unwrap(), zero);
    for count in [1, 63, 64] {
        let value = chain(count);
        let bytes = value.encode().unwrap();
        assert_eq!(bytes.len(), CHAIN_BASE_BYTES + count * EDGE_BYTES);
        assert_eq!(BindingReference::decode(&bytes).unwrap(), value);
    }
    assert_eq!(MAX_ENCODED_BYTES, CHAIN_BASE_BYTES + 64 * EDGE_BYTES);
    assert_eq!(
        BindingReference::device_chain(profile(), actor(), anchor(), vec![edge(); 65]),
        Err(BindingCodecError::PathTooLong)
    );
    // A count over 64 is refused by its value, before the length is looked at,
    // whether or not 65 edges follow.
    let mut bytes = reference().encode().unwrap();
    for count in [65, 255] {
        bytes[CHAIN_BASE_BYTES - 1] = count;
        assert_eq!(
            BindingReference::decode(&bytes),
            Err(BindingCodecError::PathTooLong)
        );
    }
    let mut long = origin_reference().encode().unwrap();
    long[CHAIN_BASE_BYTES - 1] = 65;
    long.extend(std::iter::repeat_n(1, 65 * EDGE_BYTES));
    assert_eq!(
        BindingReference::decode(&long),
        Err(BindingCodecError::Length)
    );
}

#[test]
fn unknown_kinds_truncation_and_trailing_bytes_are_refused() {
    for (_, bytes) in expected() {
        for kind in [0, 3, 0x80, 0xff] {
            let mut changed = bytes.clone();
            changed[DOMAIN.len()] = kind;
            assert_eq!(
                BindingReference::decode(&changed),
                Err(BindingCodecError::Kind)
            );
        }
        for length in 0..bytes.len() {
            let refused = BindingReference::decode(&bytes[..length]).unwrap_err();
            assert_eq!(refused, BindingCodecError::Length, "length {length}");
        }
        for extra in [[0u8].as_slice(), &[1; EDGE_BYTES], &bytes] {
            assert_eq!(
                BindingReference::decode(&[bytes.as_slice(), extra].concat()),
                Err(BindingCodecError::Length)
            );
        }
        let mut domain = bytes.clone();
        domain[26] = b'1';
        assert_eq!(
            BindingReference::decode(&domain),
            Err(BindingCodecError::Domain)
        );
    }
    assert_eq!(
        BindingReference::from_storage(&"f".repeat(MAX_ENCODED_BYTES * 2 + 2)),
        Err(BindingCodecError::Storage)
    );
    assert_eq!(
        BindingReference::from_storage("0"),
        Err(BindingCodecError::Storage)
    );
}

#[test]
fn storage_text_has_one_spelling() {
    for (value, _) in expected() {
        let text = value.storage().unwrap();
        for variant in [
            text.to_uppercase(),
            format!("{text} "),
            format!(" {text}"),
            format!("0x{text}"),
            format!("{text}\n"),
            format!("{}é", &text[..text.len() - 2]),
            text[..text.len() - 1].to_string(),
            format!("{text}00"),
            String::new(),
        ] {
            assert!(
                BindingReference::from_storage(&variant).is_err(),
                "accepted {variant:?}"
            );
        }
        // One uppercase digit only.
        let index = text.find(|c: char| c.is_ascii_lowercase()).unwrap();
        let mut one = text.clone().into_bytes();
        one[index] = one[index].to_ascii_uppercase();
        assert!(BindingReference::from_storage(std::str::from_utf8(&one).unwrap()).is_err());
    }
}

#[test]
fn a_body_offered_under_the_other_kind_is_refused() {
    // No chain length equals the account-vouched length, so swapping the kind
    // byte alone is refused by length.
    for count in 0..=MAX_PATH_EDGES {
        assert_ne!(CHAIN_BASE_BYTES + count * EDGE_BYTES, ACCOUNT_VOUCHED_BYTES);
    }
    for value in [origin_reference(), chain(1), chain(3), chain(4), chain(64)] {
        let mut bytes = value.encode().unwrap();
        bytes[DOMAIN.len()] = 2;
        assert_eq!(
            BindingReference::decode(&bytes),
            Err(BindingCodecError::Length)
        );
    }
    let mut bytes = vouched_reference().encode().unwrap();
    bytes[DOMAIN.len()] = 1;
    assert!(BindingReference::decode(&bytes).is_err());
    // A chain cut or padded to the account-vouched length is not a statement.
    let mut padded = reference().encode().unwrap();
    padded.resize(ACCOUNT_VOUCHED_BYTES, 1);
    padded[DOMAIN.len()] = 2;
    assert_eq!(
        BindingReference::decode(&padded),
        Err(BindingCodecError::Statement(VouchCodecError::Domain))
    );
}

#[test]
fn the_statement_is_carried_whole_and_checked_without_its_signature() {
    let bytes = vouched_reference().encode().unwrap();
    assert_eq!(
        &bytes[HEADER_BYTES..],
        statement().encode().unwrap().as_slice()
    );
    // A nil Profile inside the statement is a structural refusal.
    let mut nil = bytes.clone();
    nil[STATEMENT_PROFILE].fill(0);
    assert_eq!(
        BindingReference::decode(&nil),
        Err(BindingCodecError::Statement(VouchCodecError::NilId))
    );
    assert_eq!(
        BindingReference::account_vouched(
            profile(),
            actor(),
            DeviceVouchV1 {
                issued_at_millis: 0,
                ..statement()
            },
        ),
        Err(BindingCodecError::Statement(VouchCodecError::Time))
    );
    // Any signature decodes: checking it is the verifier's.
    let mut signature = bytes.clone();
    *signature.last_mut().unwrap() ^= 1;
    assert!(BindingReference::decode(&signature).is_ok());
}

#[test]
fn the_kinds_have_different_evidence_for_the_same_actor_and_profile() {
    let chain = reference();
    let vouched = vouched_reference();
    assert_eq!(chain.actor(), vouched.actor());
    assert_eq!(chain.profile(), vouched.profile());
    assert_ne!(chain.id().unwrap(), vouched.id().unwrap());
    let origin = BindingReference::device_chain(profile(), actor(), actor(), vec![]).unwrap();
    assert_ne!(origin.id().unwrap(), vouched.id().unwrap());
    assert_ne!(origin.id().unwrap(), chain.id().unwrap());
}

#[test]
fn codec_refusals_reach_the_store_as_unavailable_evidence() {
    let error: Error = BindingCodecError::Kind.into();
    assert_eq!(error.code(), Code::VersionUnavailable);
}

/// xorshift64*, fixed seed: the same inputs on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[test]
fn multi_byte_and_length_mutations_decode_only_canonically() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut seeds: Vec<Vec<u8>> = expected().into_iter().map(|(_, bytes)| bytes).collect();
    seeds.push(chain(MAX_PATH_EDGES).encode().unwrap());
    let mut accepted = 0usize;
    for round in 0..20_000 {
        let mut bytes = seeds[round % seeds.len()].clone();
        for _ in 0..1 + rng.below(8) {
            match rng.below(6) {
                0 if !bytes.is_empty() => {
                    let at = rng.below(bytes.len());
                    bytes.remove(at);
                }
                1 => {
                    let at = rng.below(bytes.len() + 1);
                    bytes.insert(at, rng.next() as u8);
                }
                2 => {
                    // The kind byte and the edge count.
                    let at = [DOMAIN.len(), CHAIN_BASE_BYTES - 1][rng.below(2)];
                    if at < bytes.len() {
                        bytes[at] = rng.next() as u8;
                    }
                }
                3 => {
                    let length = rng.below(MAX_ENCODED_BYTES + 60);
                    bytes.resize(length, rng.next() as u8);
                }
                _ if !bytes.is_empty() => {
                    let at = rng.below(bytes.len());
                    bytes[at] = rng.next() as u8;
                }
                _ => {}
            }
        }
        if let Ok(value) = BindingReference::decode(&bytes) {
            accepted += 1;
            assert_eq!(value.encode().unwrap(), bytes, "round {round}");
            assert_eq!(
                BindingReference::from_storage(&value.storage().unwrap()).unwrap(),
                value
            );
            assert_eq!(
                value.id().unwrap(),
                BindingEvidenceId(*blake3::hash(&bytes).as_bytes())
            );
        }
        // Storage text built from the raw bytes agrees with decode.
        assert_eq!(
            BindingReference::from_storage(&hex(&bytes)).ok(),
            BindingReference::decode(&bytes).ok()
        );
    }
    assert!(accepted > 0);
}

#[test]
fn every_length_after_a_valid_prefix_decodes_only_as_its_exact_layout() {
    for kind in 0u8..=3 {
        for count in [0u8, 1, 63, 64, 65, 128, 255] {
            for length in 0..=MAX_ENCODED_BYTES + 2 {
                let mut bytes = vec![0x5a; length];
                let head = DOMAIN.len().min(length);
                bytes[..head].copy_from_slice(&DOMAIN[..head]);
                if length > DOMAIN.len() {
                    bytes[DOMAIN.len()] = kind;
                }
                if length > CHAIN_BASE_BYTES - 1 {
                    bytes[CHAIN_BASE_BYTES - 1] = count;
                }
                for at in (CHAIN_BASE_BYTES..length).step_by(EDGE_BYTES) {
                    bytes[at] = 1;
                    if at + 1 < length {
                        bytes[at + 1] = 2;
                    }
                }
                if let Ok(value) = BindingReference::decode(&bytes) {
                    assert_eq!(kind, 1);
                    assert_eq!(length, CHAIN_BASE_BYTES + count as usize * EDGE_BYTES);
                    assert_eq!(value.encode().unwrap(), bytes);
                }
            }
        }
    }
}
