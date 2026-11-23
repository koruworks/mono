// SPDX-License-Identifier: MPL-2.0

//! Frozen literals for the governance unit's Loro snapshot codec: the exported
//! bytes of one fixed format 3 history, its semantic position, the bytes the
//! received-snapshot gate rebuilds from it, what decodes from them, and the
//! exact refusal of each hostile shape. Written against the Store-owned codec
//! before the permanent snapshot codec moved out of Store, so the moved
//! encoder, audit, gate and position check cannot regenerate their own
//! expectations.

use super::vectors::{PROJECTION, history, render};
use super::*;
use crate::bootstrap::{
    Entry, Identity, rebuild_received_snapshot, semantic_position, verify_own_governance_snapshot,
};
use crate::profile_units::binding::evidence_key;
use crate::shared_blobs::SemanticVersion;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn digest(bytes: &[u8]) -> String {
    hex(blake3::hash(bytes).as_bytes())
}

/// The vectors' history, written through the Store's own write paths on peer 7.
fn built() -> (SignedGenesis, Governance) {
    let (g, facts) = history();
    let x = Fx { g };
    let mut unit = x.create(7);
    for fact in &facts {
        unit = x.add(&unit, fact).unwrap();
    }
    (x.g, unit)
}

fn entry(g: &SignedGenesis, position: crate::admission::Digest) -> Entry {
    Entry {
        identity: Identity::Current {
            document: g.body.governance,
        },
        descriptor: Some(ResourceDescriptor {
            workspace: g.body.basis.workspace,
            resource: g.body.governance,
            kind: ResourceKind::Governance,
            format: INVITATION_GOVERNANCE_FORMAT,
            genesis: g.id().unwrap(),
        }),
        application_kind: None,
        position,
    }
}

fn refusal<T>(outcome: Result<T>) -> (Code, String) {
    match outcome {
        Ok(_) => panic!("accepted"),
        Err(error) => (error.code(), error.message().to_owned()),
    }
}

fn decoded(bytes: &[u8], g: &SignedGenesis) -> (Code, String) {
    refusal(Governance::from_snapshot(bytes, &receipt(g), &Evidence))
}

#[test]
fn a_format_three_governance_snapshot_is_a_fixed_vector() {
    let (g, unit) = built();
    let snapshot = unit.snapshot().unwrap();
    // Equal facts written in the same order on the same peer export equal
    // bytes: the snapshot itself is the vector, not only what it decodes to.
    assert_eq!(snapshot.len(), SNAPSHOT_LEN);
    assert_eq!(digest(&snapshot), SNAPSHOT_DIGEST);
    assert_eq!(built().1.snapshot().unwrap(), snapshot);
    let version = SemanticVersion::of(&unit.version());
    assert_eq!(
        String::from_utf8(version.bytes().unwrap()).unwrap(),
        VERSION
    );
    assert_eq!(hex(&unit.frontiers()), FRONTIERS);
    assert_eq!(hex(&semantic_position(&version).unwrap().0), POSITION);
    // The gate's rebuild of the same bytes, and what decodes from it.
    let rebuilt = rebuild_received_snapshot(&snapshot).unwrap();
    assert_eq!(digest(&rebuilt), REBUILT_DIGEST);
    let held = Governance::from_snapshot(&rebuilt, &receipt(&g), &Evidence).unwrap();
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
    assert_eq!(render(&held.project(&Evidence).unwrap()), PROJECTION);
    assert_eq!(
        hex(&semantic_position(&SemanticVersion::of(&held.version()))
            .unwrap()
            .0),
        POSITION
    );
}

#[test]
fn a_semantic_version_that_is_not_canonical_has_no_position() {
    // Deserializing does not check the canonical rule; the position does.
    for text in ["[[9,4],[3,2]]", "[[3,2],[3,4]]", "[[3,0]]", "[[3,-1]]"] {
        let version: SemanticVersion = serde_json::from_str(text).unwrap();
        assert_eq!(
            refusal(semantic_position(&version)),
            (Code::InvalidRequest, String::new()),
            "{text}"
        );
    }
    let version: SemanticVersion = serde_json::from_str(VERSION).unwrap();
    assert_eq!(hex(&semantic_position(&version).unwrap().0), POSITION);
}

#[test]
fn a_governance_snapshot_is_read_only_at_its_exact_position() {
    let (g, unit) = built();
    let snapshot = unit.snapshot().unwrap();
    let mut position = [0u8; 32];
    for (slot, pair) in position.iter_mut().zip(POSITION.as_bytes().chunks(2)) {
        *slot = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
    }
    let exact = crate::admission::Digest(position);
    let held =
        verify_own_governance_snapshot(&snapshot, &entry(&g, exact), &receipt(&g), &Evidence)
            .unwrap();
    assert_eq!(held.version(), unit.version());
    // The same unit at any other position is not this cut.
    let mut other = position;
    other[0] ^= 1;
    assert_eq!(
        refusal(verify_own_governance_snapshot(
            &snapshot,
            &entry(&g, crate::admission::Digest(other)),
            &receipt(&g),
            &Evidence
        )),
        (Code::VersionUnavailable, String::new())
    );
    // An earlier cut of the same lineage is not it either.
    let earlier = Fx { g: g.clone() }.create(7).snapshot().unwrap();
    assert_eq!(
        refusal(verify_own_governance_snapshot(
            &earlier,
            &entry(&g, exact),
            &receipt(&g),
            &Evidence
        )),
        (Code::VersionUnavailable, String::new())
    );
}

#[test]
fn hostile_governance_snapshots_refuse_with_fixed_codes() {
    let (g, unit) = built();
    let snapshot = unit.snapshot().unwrap();
    let forbidden = (Code::Forbidden, String::new());
    // Malformed: bytes that are not a Loro snapshot.
    let malformed = b"not a loro snapshot".to_vec();
    assert_eq!(
        decoded(&malformed, &g),
        (Code::CorruptState, "invalid unit snapshot".into())
    );
    assert_eq!(
        refusal(rebuild_received_snapshot(&malformed)),
        (Code::CrdtRejected, String::new())
    );
    // A truncated snapshot: its envelope no longer checks.
    let truncated = snapshot[..snapshot.len() / 2].to_vec();
    assert_eq!(
        decoded(&truncated, &g),
        (Code::CorruptState, "invalid unit snapshot".into())
    );
    assert_eq!(
        refusal(rebuild_received_snapshot(&truncated)),
        (Code::CrdtRejected, String::new())
    );
    // Over the unit's size bound: refused before it is decoded.
    assert_eq!(
        decoded(&vec![0; MAX_UNIT_BYTES + 1], &g),
        (
            Code::PayloadTooLarge,
            "the governance unit exceeds its size bounds".into()
        )
    );
    // Pending history: changes whose causal ancestors are not in the bytes.
    let pending = unit
        .updates_since(&Fx { g: g.clone() }.create(7).version())
        .unwrap();
    assert_eq!(
        decoded(&pending, &g),
        (
            Code::CorruptState,
            "unit snapshot has missing causal ancestors".into()
        )
    );
    assert_eq!(
        refusal(rebuild_received_snapshot(&pending)),
        (Code::CrdtRejected, String::new())
    );
    // A shallow snapshot: no complete history to audit.
    let base = Fx { g: g.clone() }.create(7);
    let shallow = {
        let doc = raw(&unit);
        let start = loro::Frontiers::decode(&base.frontiers()).unwrap();
        doc.export(ExportMode::shallow_snapshot(&start)).unwrap()
    };
    assert_eq!(decoded(&shallow, &g), forbidden);
    assert_eq!(
        refusal(rebuild_received_snapshot(&shallow)),
        (Code::CrdtRejected, String::new())
    );
    // Hidden overwrites of an immutable root, each restored by a later write
    // so the visible map is honest: the gate admits each (they are honest
    // Loro documents), and the unit's complete-history audit refuses each.
    let facts = unit.facts().unwrap();
    let (id, fact) = facts.iter().next().unwrap();
    let references = unit.references().unwrap();
    let (reference_id, reference) = references.iter().next().unwrap();
    for attack in 0..4 {
        let doc = raw(&unit);
        match attack {
            0 => {
                let mut altered = fact.clone();
                altered.signature[0] ^= 1;
                doc.get_map("facts")
                    .insert(&id.key(), serde_json::to_string(&altered).unwrap())
                    .unwrap();
                doc.commit();
                doc.get_map("facts")
                    .insert(&id.key(), serde_json::to_string(fact).unwrap())
                    .unwrap();
            }
            1 => {
                doc.get_map("facts").delete(&id.key()).unwrap();
                doc.commit();
                doc.get_map("facts")
                    .insert(&id.key(), serde_json::to_string(fact).unwrap())
                    .unwrap();
            }
            2 => {
                let key = evidence_key(*reference_id);
                doc.get_map("references").delete(&key).unwrap();
                doc.commit();
                doc.get_map("references")
                    .insert(&key, reference.storage().unwrap())
                    .unwrap();
            }
            _ => {
                doc.get_map("meta")
                    .insert("genesis", serde_json::to_string(&genesis()).unwrap())
                    .unwrap();
                doc.commit();
                doc.get_map("meta")
                    .insert("genesis", serde_json::to_string(&g).unwrap())
                    .unwrap();
            }
        }
        doc.commit();
        let bytes = doc.export(ExportMode::Snapshot).unwrap();
        let rebuilt = rebuild_received_snapshot(&bytes).unwrap();
        assert_eq!(decoded(&rebuilt, &g), forbidden, "attack {attack}");
        assert_eq!(decoded(&bytes, &g), forbidden, "attack {attack}");
    }
    // A fact naming a dependency the unit lacks, correctly signed.
    let doc = raw(&unit);
    let orphan = Fx { g: g.clone() }.fact(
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
    assert_eq!(
        decoded(&doc.export(ExportMode::Snapshot).unwrap(), &g),
        (
            Code::Forbidden,
            "a fact depends on one this governance unit lacks".into()
        )
    );
    // A root the format does not have.
    let doc = raw(&unit);
    doc.get_map("extra").insert("k", "v").unwrap();
    doc.commit();
    assert_eq!(
        decoded(&doc.export(ExportMode::Snapshot).unwrap(), &g),
        forbidden
    );
    // The honest bytes still decode.
    Governance::from_snapshot(&snapshot, &receipt(&g), &Evidence).unwrap();
}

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
