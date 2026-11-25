// SPDX-License-Identifier: MPL-2.0

//! The codec against the literals Store froze before the codec left Store
//! (`koru-store-core`'s `collaboration/tests/snapshot_vectors.rs`): the same
//! history, signed with the same keys and written in the same order on the
//! same peer, exports the same bytes, rebuilds to the same bytes through the
//! gate, decodes to the same facts and references at the same position, and
//! each hostile shape refuses before any signature is believed.

use super::*;
use crate::position::{PositionError, check_governance_position};
use ed25519_dalek::Signer as _;
use koru_auth_core::admission::{Digest, Mode};
use koru_auth_core::binding::DeviceIdentity;
use koru_auth_core::governance::{
    Action, ActivationBasis, Appearance, Commitment, CutMode, Designation, Disclosure, Expected,
    FactBody, Generation, GenesisBody, InvitationPolicy, InvitationRules, MemberProfile, Role,
};
use koru_auth_core::{AdmissionInvitationId, AdmissionTransferId, ProfileId};
use koru_loro_unit::gate::{self, GateError};
use koru_loro_unit::position::{position_of, semantic_entries};
use koru_loro_unit::unit_doc::UnitFailure;
use loro::ExportMode;

// ------------------------------------------------- the Store's fixtures
//
// Member n's origin device has key seed n and device id [n; 16]; its
// zero-edge origin reference is what its memberships pin. Exactly the
// fixtures of Store's governance tests, so the literals are the same.

fn profile(n: u128) -> ProfileId {
    ProfileId::from_uuid(uuid::Uuid::from_u128(n))
}

fn identity(n: u128) -> DeviceIdentity {
    DeviceIdentity {
        device: [n as u8; 16],
        public_key: ed25519_dalek::SigningKey::from_bytes(&[n as u8; 32])
            .verifying_key()
            .to_bytes(),
        endpoint: [n as u8 ^ 0x5a; 32],
    }
}

fn reference(n: u128) -> BindingReference {
    BindingReference::device_chain(profile(n), identity(n), identity(n), vec![]).unwrap()
}

fn pinned(n: u128) -> koru_auth_core::governance::Actor {
    koru_auth_core::governance::Actor {
        profile: profile(n),
        device: [n as u8; 16],
        binding: reference(n).id().unwrap(),
    }
}

fn sign(seed: u8, message: &[u8]) -> Vec<u8> {
    ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
        .sign(message)
        .to_bytes()
        .to_vec()
}

fn appearance(name: &str) -> Appearance {
    Appearance {
        name: name.into(),
        icon: None,
        color: None,
    }
}

/// The sealed invitation-capable genesis, activated by member 1's origin.
fn genesis() -> SignedGenesis {
    let body = GenesisBody {
        initial_attachments: Some(Commitment {
            mode: CutMode::CurrentStateWithTrashV1,
            digest: FactId([5; 32]),
            resources: 0,
            hashes: 0,
        }),
        invitations: Some(InvitationRules::V1),
        basis: ActivationBasis {
            workspace: WorkspaceId::from_uuid(uuid::Uuid::from_u128(10)),
            authority_id: [9; 32],
            actor: pinned(1),
        },
        request_id: [8; 16],
        manifest: DocumentId::from_uuid(uuid::Uuid::from_u128(11)),
        governance: DocumentId::from_uuid(uuid::Uuid::from_u128(12)),
        manifest_version: b"[]".to_vec(),
        appearance: appearance("Original"),
    };
    SignedGenesis {
        signature: sign(1, &SignedGenesis::signing_bytes(&body).unwrap()),
        body,
    }
}

/// A format 3 fact by member n. A Grant without a pin is given its target's
/// origin pin.
fn fact(
    g: &SignedGenesis,
    n: u128,
    generation: Generation,
    dependencies: &[FactId],
    action: Action,
) -> SignedFact {
    let action = match action {
        Action::Grant {
            target,
            expected,
            role,
            pin: None,
        } => Action::Grant {
            target,
            expected,
            role,
            pin: Some(pinned(target.as_uuid().as_u128()).binding),
        },
        other => other,
    };
    let body = FactBody {
        workspace: g.body.basis.workspace,
        governance: g.body.governance,
        genesis: g.id().unwrap(),
        actor: pinned(n),
        issuer_generation: generation,
        dependencies: dependencies.iter().copied().collect(),
        action,
    };
    SignedFact {
        signature: sign(n as u8, &SignedFact::signing_bytes(&body).unwrap()),
        body,
    }
}

fn grant(target: u128, role: Role) -> Action {
    Action::Grant {
        target: profile(target),
        expected: None,
        role,
        pin: None,
    }
}

fn member(name: &str, icon: Option<&str>) -> Action {
    Action::SetMemberProfile(MemberProfile {
        name: name.into(),
        color: Some(format!("color:{name}")),
        icon: icon.map(str::to_string),
    })
}

fn policy(instance: u128) -> InvitationPolicy {
    InvitationPolicy {
        instance: AdmissionInvitationId::from_uuid(uuid::Uuid::from_u128(instance)),
        mode: Mode::OneOff,
        role: Role::Editor,
        disclosure: Disclosure {
            history: true,
            trash: false,
        },
        expires_at_ms: 86_400_000,
        secret_digest: [6; 32],
        redeemer: Designation {
            generation: 1,
            transfer: AdmissionTransferId::from_uuid(uuid::Uuid::from_u128(77)),
        },
    }
}

/// Store's vector history: an applied Grant, a role change, a refused Grant
/// by a Viewer, member profiles with and without an emoji, a removal, an
/// invitation and an appearance.
fn history() -> (SignedGenesis, Vec<SignedFact>) {
    let g = genesis();
    let a = fact(&g, 1, Generation::Initial, &[], grant(2, Role::Editor));
    let a_id = a.id().unwrap();
    let b = fact(&g, 1, Generation::Initial, &[a_id], grant(3, Role::Viewer));
    let b_id = b.id().unwrap();
    let refused = fact(
        &g,
        3,
        Generation::Granted(b_id),
        &[b_id],
        grant(4, Role::Editor),
    );
    let promote = fact(
        &g,
        1,
        Generation::Initial,
        &[a_id, b_id],
        Action::SetRole {
            target: profile(2),
            expected: Expected {
                generation: Generation::Granted(a_id),
                predecessor: Some(a_id),
            },
            role: Role::Admin,
        },
    );
    let promote_id = promote.id().unwrap();
    let ada = fact(
        &g,
        2,
        Generation::Granted(a_id),
        &[promote_id],
        member("Ada", None),
    );
    let fox = fact(
        &g,
        3,
        Generation::Granted(b_id),
        &[b_id],
        member("Fox", Some("🦊")),
    );
    let remove = fact(
        &g,
        2,
        Generation::Granted(a_id),
        &[promote_id, fox.id().unwrap()],
        Action::Remove {
            target: profile(3),
            expected: Expected {
                generation: Generation::Granted(b_id),
                predecessor: Some(b_id),
            },
        },
    );
    let issue = fact(
        &g,
        1,
        Generation::Initial,
        &[promote_id],
        Action::Issue(policy(30)),
    );
    let look = fact(
        &g,
        1,
        Generation::Initial,
        &[issue.id().unwrap(), remove.id().unwrap()],
        Action::SetAppearance(Appearance {
            name: "Renamed".into(),
            icon: Some("🌿".into()),
            color: None,
        }),
    );
    (
        g,
        vec![a, b, refused, promote, ada, fox, remove, issue, look],
    )
}

/// What Store's write path does for each fact: a fresh candidate from the
/// held unit's snapshot on the same peer, the fact (and a Grant's
/// reference) in one change, then the audit and the pins.
fn appended(unit: &GovernanceUnit, f: &SignedFact) -> GovernanceUnit {
    let genesis = unit.genesis().unwrap();
    let candidate = GovernanceUnit::decode(&unit.snapshot().unwrap(), &genesis).unwrap();
    candidate.set_peer_id(unit.peer_id()).unwrap();
    candidate.insert_fact(f).unwrap();
    if let Action::Grant { target, .. } = &f.body.action {
        candidate
            .insert_reference(&reference(target.as_uuid().as_u128()))
            .unwrap();
    }
    candidate.commit();
    candidate.audit().unwrap();
    candidate.verify_pins().unwrap();
    candidate
}

fn fresh(g: &SignedGenesis) -> GovernanceUnit {
    GovernanceUnit::fresh(g, Some(&reference(1)), 7).unwrap()
}

fn built() -> (SignedGenesis, GovernanceUnit) {
    let (g, facts) = history();
    let mut unit = fresh(&g);
    for f in &facts {
        unit = appended(&unit, f);
    }
    (g, unit)
}

/// The unit's document reopened on another peer, for writing attacks.
fn raw(unit: &GovernanceUnit) -> LoroDoc {
    let doc = LoroDoc::new();
    doc.import(&unit.snapshot().unwrap()).unwrap();
    doc.set_peer_id(99).unwrap();
    doc
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn digest(bytes: &[u8]) -> String {
    hex(blake3::hash(bytes).as_bytes())
}

fn position() -> Digest {
    let mut position = [0u8; 32];
    for (slot, pair) in position.iter_mut().zip(POSITION.as_bytes().chunks(2)) {
        *slot = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
    }
    Digest(position)
}

// ----------------------------------------------------------------- tests

#[test]
fn the_stores_format_three_snapshot_vector_is_this_codecs() {
    let (g, unit) = built();
    let snapshot = unit.snapshot().unwrap();
    assert_eq!(snapshot.len(), SNAPSHOT_LEN);
    assert_eq!(digest(&snapshot), SNAPSHOT_DIGEST);
    assert_eq!(built().1.snapshot().unwrap(), snapshot);
    assert_eq!(
        serde_json::to_string(&semantic_entries(&unit.version())).unwrap(),
        VERSION
    );
    assert_eq!(hex(&unit.frontiers()), FRONTIERS);
    assert_eq!(hex(&position_of(&unit.version())), POSITION);
    // Received: the gate's rebuild, then the unit verified from itself.
    let (held, rebuilt) = open_received(&snapshot, &g).unwrap();
    assert_eq!(digest(&rebuilt), REBUILT_DIGEST);
    assert_eq!(held.genesis().unwrap(), g);
    let facts: Vec<String> = held.facts().unwrap().keys().map(|id| id.key()).collect();
    assert_eq!(facts.join("\n"), FACTS);
    let references: Vec<String> = held
        .references()
        .unwrap()
        .keys()
        .map(|id| evidence_key(*id))
        .collect();
    assert_eq!(references.join("\n"), REFERENCES);
    assert_eq!(hex(&position_of(&held.version())), POSITION);
    // Own bytes: the own-bytes gate, then the same unit.
    let own = open_own(&snapshot, &g).unwrap();
    assert_eq!(own.version(), unit.version());
    assert_eq!(own.facts().unwrap(), held.facts().unwrap());
}

#[test]
fn a_governance_unit_is_at_its_position_only_at_the_exact_cut() {
    let (g, unit) = built();
    check_governance_position(&unit, position()).unwrap();
    let mut other = position().0;
    other[0] ^= 1;
    assert_eq!(
        check_governance_position(&unit, Digest(other)),
        Err(PositionError::Unavailable)
    );
    assert_eq!(
        check_governance_position(&fresh(&g), position()),
        Err(PositionError::Unavailable)
    );
    // A format 1 unit is never a bootstrap cut, whatever its position.
    let mut legacy = g.clone();
    legacy.body.initial_attachments = None;
    legacy.body.invitations = None;
    legacy.body.manifest_version = vec![];
    let legacy = GovernanceUnit::fresh(&legacy, None, 7).unwrap();
    let at = Digest(position_of(&legacy.version()));
    assert_eq!(
        check_governance_position(&legacy, at),
        Err(PositionError::Unavailable)
    );
}

#[test]
fn hostile_governance_snapshots_refuse_with_fixed_errors() {
    let (g, unit) = built();
    let snapshot = unit.snapshot().unwrap();
    let decoded = |bytes: &[u8]| GovernanceUnit::decode(bytes, &g).err().unwrap();
    let received = |bytes: &[u8]| gate::admit_received(bytes).err().unwrap();
    // Malformed and truncated bytes.
    let malformed = b"not a loro snapshot".to_vec();
    assert_eq!(
        decoded(&malformed),
        CodecError::Unit(UnitFailure::UndecodableSnapshot)
    );
    assert_eq!(received(&malformed), GateError::Undecodable);
    let truncated = snapshot[..snapshot.len() / 2].to_vec();
    assert_eq!(
        decoded(&truncated),
        CodecError::Unit(UnitFailure::UndecodableSnapshot)
    );
    assert_eq!(received(&truncated), GateError::Undecodable);
    assert_eq!(
        open_received(&truncated, &g).err(),
        Some(ReadError::Gate(GateError::Undecodable))
    );
    // Over the size bound: refused before it is decoded.
    assert_eq!(decoded(&vec![0; MAX_UNIT_BYTES + 1]), CodecError::TooLarge);
    // Pending history.
    let pending = unit.updates_since(&fresh(&g).version()).unwrap();
    assert_eq!(
        decoded(&pending),
        CodecError::Unit(UnitFailure::SnapshotMissingAncestors)
    );
    assert_eq!(received(&pending), GateError::Incomplete);
    assert_eq!(gate::read_own(&pending).err(), Some(GateError::Incomplete));
    // Shallow.
    let shallow = raw(&unit)
        .export(ExportMode::shallow_snapshot(
            &loro::Frontiers::decode(&fresh(&g).frontiers()).unwrap(),
        ))
        .unwrap();
    assert_eq!(decoded(&shallow), CodecError::Refused);
    assert_eq!(received(&shallow), GateError::Incomplete);
    // Hidden overwrites, each restored: the gate admits them, the audit
    // refuses them, in both read paths.
    let facts = unit.facts().unwrap();
    let (id, held) = facts.iter().next().unwrap();
    let references = unit.references().unwrap();
    let (reference_id, held_reference) = references.iter().next().unwrap();
    for attack in 0..4 {
        let doc = raw(&unit);
        match attack {
            0 => {
                let mut altered = held.clone();
                altered.signature[0] ^= 1;
                doc.get_map("facts")
                    .insert(&id.key(), serde_json::to_string(&altered).unwrap())
                    .unwrap();
                doc.commit();
                doc.get_map("facts")
                    .insert(&id.key(), serde_json::to_string(held).unwrap())
                    .unwrap();
            }
            1 => {
                doc.get_map("facts").delete(&id.key()).unwrap();
                doc.commit();
                doc.get_map("facts")
                    .insert(&id.key(), serde_json::to_string(held).unwrap())
                    .unwrap();
            }
            2 => {
                let key = evidence_key(*reference_id);
                doc.get_map("references").delete(&key).unwrap();
                doc.commit();
                doc.get_map("references")
                    .insert(&key, held_reference.storage().unwrap())
                    .unwrap();
            }
            _ => {
                let mut other = g.clone();
                other.body.appearance = appearance("Other");
                doc.get_map("meta")
                    .insert("genesis", serde_json::to_string(&other).unwrap())
                    .unwrap();
                doc.commit();
                doc.get_map("meta")
                    .insert("genesis", serde_json::to_string(&g).unwrap())
                    .unwrap();
            }
        }
        doc.commit();
        let bytes = doc.export(ExportMode::Snapshot).unwrap();
        let rebuilt = gate::admit_received(&bytes).unwrap().snapshot;
        assert_eq!(decoded(&rebuilt), CodecError::Refused, "attack {attack}");
        assert_eq!(decoded(&bytes), CodecError::Refused, "attack {attack}");
        assert_eq!(
            open_received(&bytes, &g).err(),
            Some(ReadError::Codec(CodecError::Refused)),
            "attack {attack}"
        );
    }
    // A correctly signed fact naming a dependency the unit lacks: the shape
    // is a unit's, and the neutral history check refuses it.
    let doc = raw(&unit);
    let orphan = fact(
        &g,
        1,
        Generation::Initial,
        &[FactId([3; 32])],
        Action::SetAppearance(appearance("Orphan")),
    );
    doc.get_map("facts")
        .insert(
            &orphan.id().unwrap().key(),
            serde_json::to_string(&orphan).unwrap(),
        )
        .unwrap();
    doc.commit();
    let bytes = doc.export(ExportMode::Snapshot).unwrap();
    let shaped = GovernanceUnit::decode(&bytes, &g).unwrap();
    assert_eq!(
        shaped.verify_pins().err(),
        Some(CodecError::Governance(GovernanceError::MissingDependency))
    );
    assert_eq!(
        GovernanceUnit::open(&bytes, &g).err(),
        Some(CodecError::Governance(GovernanceError::MissingDependency))
    );
    // A root the format does not have.
    let doc = raw(&unit);
    doc.get_map("extra").insert("k", "v").unwrap();
    doc.commit();
    assert_eq!(
        decoded(&doc.export(ExportMode::Snapshot).unwrap()),
        CodecError::Refused
    );
    // Another genesis than the caller's.
    let mut other = g.clone();
    other.body.appearance = appearance("Other");
    other.signature = sign(1, &SignedGenesis::signing_bytes(&other.body).unwrap());
    assert_eq!(
        GovernanceUnit::decode(&snapshot, &other).err(),
        Some(CodecError::Refused)
    );
    // The honest bytes still open.
    GovernanceUnit::open(&snapshot, &g).unwrap();
}

#[test]
fn formats_one_and_two_decode_but_cannot_open_themselves() {
    let mut legacy = genesis();
    legacy.body.initial_attachments = None;
    legacy.body.invitations = None;
    legacy.body.manifest_version = vec![];
    let unit = GovernanceUnit::fresh(&legacy, None, 7).unwrap();
    let snapshot = unit.snapshot().unwrap();
    assert!(
        !GovernanceUnit::decode(&snapshot, &legacy)
            .unwrap()
            .is_pinned()
    );
    assert_eq!(
        GovernanceUnit::open(&snapshot, &legacy).err(),
        Some(CodecError::Governance(GovernanceError::Pin(
            PinError::Unpinned
        )))
    );
    // A format 1 unit cannot carry a format 3 action.
    assert_eq!(
        unit.scope().check_fact(&fact(
            &legacy,
            1,
            Generation::Initial,
            &[],
            member("Ada", None)
        )),
        Err(CodecError::Refused)
    );
}

#[test]
fn staging_pending_or_foreign_frames_leaves_the_held_unit_unchanged() {
    let (g, facts) = history();
    let held = fresh(&g);
    let a = appended(&held, &facts[0]);
    let b = appended(&a, &facts[1]);
    let gap = b.updates_since(&a.version()).unwrap();
    assert!(held.staged_import(&[gap.clone()]).unwrap().is_pending());
    assert!(held.facts().unwrap().is_empty());
    let complete = held
        .staged_import(&[a.updates_since(&held.version()).unwrap(), gap])
        .unwrap()
        .applied()
        .unwrap();
    assert_eq!(complete.facts().unwrap(), b.facts().unwrap());
    complete.verify_pins().unwrap();
    // A whole unit of another workspace refuses on its own scope.
    let mut foreign = g.clone();
    foreign.body.basis.workspace = WorkspaceId::from_uuid(uuid::Uuid::from_u128(99));
    foreign.signature = sign(1, &SignedGenesis::signing_bytes(&foreign.body).unwrap());
    let foreign = fresh(&foreign);
    assert_eq!(
        held.staged_import(&[foreign.snapshot().unwrap()]).err(),
        Some(CodecError::Refused)
    );
    assert!(held.facts().unwrap().is_empty());
}

// Store's frozen literals, character for character.
const SNAPSHOT_LEN: usize = 13_372;
const SNAPSHOT_DIGEST: &str = "c5b4035024f84e54bfdfe9e029d58256cfd8b574f6ee61b40c9a0465182d1cf7";
const REBUILT_DIGEST: &str = "c24e5d6de027fec5ff1c69a1adc47817e99bafbdcc95dcb34f62e3286b5f0c95";
const VERSION: &str = "[[7,17]]";
const FRONTIERS: &str = "010720";
const POSITION: &str = "5752eb32526d3434f39049db6f003f66987f03cffe0f1ad18bee4ad4a0d05c7b";
const FACTS: &str = concat!(
    "21ea6ae9a99063c48c572f825649fc2c09e91b91519de7904a15cc2c34106cc2\n",
    "28dd8f8bccd4190ee3b49aa6df9dd1da66f7445cfc67e0a14df13b77944415a0\n",
    "56a4c6e400ef60d51b8d00f58aea20f4d744b805ee25740b7ad389a4b0525a5d\n",
    "92cafb20d584e62222e39581c5ab47e1c110aa6703766437feb8ec64b40c7bf0\n",
    "a358dca34f297deb9008ea0acebd309e51baab52dee5b3c73de7da80790b400f\n",
    "a56aa6986532acf239fac506fb99f31cf473f064df620db32042a5bdbb1bee09\n",
    "b9eb5a658d1f30fbe03e78bf7245aca21f7f574c21ffbf4fdc1b3be2ec537ac4\n",
    "d93db3b196128218ca4ac87c74f938f4c3efa29bd29ceda23937c7c9ee3e7286\n",
    "f8e3a9cd3580fe17bfa3af6a7e8f5aa14bf4dd73076110b883b8a84911e2dfff",
);
const REFERENCES: &str = concat!(
    "0e976c9a638a5250fd9e8993dd12ba608f6322885a922affdfe1f2f2d3a8348f\n",
    "4fea5523cde0540aebc3ad3046ca51db599fd6d5c6e198664ce1260b960829be\n",
    "62fa965c5bf2102d21084d22590e6e1e2b1b4506046143784eed255ef5ee381c\n",
    "e3f8fa55f71e8c8bc510a36354cce31574ce0eac4cd9e5a7cb0b645868d27401",
);
