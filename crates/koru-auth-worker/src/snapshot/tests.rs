// SPDX-License-Identifier: MPL-2.0

//! Export and import, in both directions: auth to auth, a unit built the way
//! Store builds one into auth, and auth's export through the codec's own
//! read paths, which are the ones Store wraps.

use koru_auth_core::governance::fixtures::{fact, genesis, grant, member, profile, reference};
use koru_auth_core::governance::pins::PinError;
use koru_auth_core::governance::{Action, FactId, Generation, Role, SignedFact};
use koru_auth_core::repository::ScopeKey;
use koru_auth_sqlite::Repository;
use koru_governance_codec::{check_governance_position, open_own};
use koru_loro_unit::gate::GateError;

use super::*;
use crate::{AuthWorker, Incarnation, Standing};

fn worker() -> AuthWorker<Repository> {
    AuthWorker::start(
        Repository::open_in_memory().unwrap(),
        Incarnation::from_bytes([1; 16]),
    )
    .unwrap()
}

/// The Owner admits members 2 and 3, and member 2 states a name.
fn history(g: &SignedGenesis) -> Vec<SignedFact> {
    let two = fact(g, 1, Generation::Initial, &[], grant(2, Role::Editor));
    let two_id = two.id().unwrap();
    let three = fact(g, 1, Generation::Initial, &[two_id], grant(3, Role::Viewer));
    let name = fact(g, 2, Generation::Granted(two_id), &[two_id], member("Ana"));
    vec![two, three, name]
}

/// The batch that carries `fact`: a Grant travels with the reference it pins.
fn carrying(fact: &SignedFact) -> Batch {
    let references = match &fact.body.action {
        Action::Grant { target, .. } => vec![reference(target.as_uuid().as_u128())],
        _ => vec![],
    };
    Batch {
        references,
        facts: vec![fact.clone()],
    }
}

fn owner() -> Batch {
    Batch {
        references: vec![reference(1)],
        facts: vec![],
    }
}

/// A worker holding workspace 10 with `facts`, accepted one batch at a time
/// in the order given.
fn holding(facts: &[&SignedFact]) -> (AuthWorker<Repository>, SignedGenesis, ScopeKey) {
    let mut worker = worker();
    let g = genesis(10);
    let key = ScopeKey::of(&g).unwrap();
    worker.install(&g, &owner(), ScopeState::Active).unwrap();
    for fact in facts {
        worker.accept(&key, &carrying(fact), None).unwrap();
    }
    (worker, g, key)
}

fn exported(worker: &AuthWorker<Repository>, key: &ScopeKey) -> Exported {
    export(worker.slot(key).unwrap().view().unwrap()).unwrap()
}

/// A unit written the way Store writes one: a fresh unit on the Owner
/// device's peer, then each fact in its own change on a candidate rebuilt
/// from the held snapshot.
fn store_shaped(g: &SignedGenesis, facts: &[SignedFact]) -> GovernanceUnit {
    let mut unit = GovernanceUnit::fresh(g, Some(&reference(1)), 7).unwrap();
    for fact in facts {
        let candidate = GovernanceUnit::decode(&unit.snapshot().unwrap(), g).unwrap();
        candidate.set_peer_id(unit.peer_id()).unwrap();
        candidate.insert_fact(fact).unwrap();
        if let Action::Grant { target, .. } = &fact.body.action {
            candidate
                .insert_reference(&reference(target.as_uuid().as_u128()))
                .unwrap();
        }
        candidate.commit();
        candidate.audit().unwrap();
        candidate.verify_pins().unwrap();
        unit = candidate;
    }
    unit
}

#[test]
fn equal_sets_export_equal_bytes_however_they_arrived() {
    let g = genesis(10);
    let facts = history(&g);
    let (in_order, _, key) = holding(&[&facts[0], &facts[1], &facts[2]]);
    // The name before the second admission: another acceptance order, other
    // revisions, the same set.
    let (other_order, _, _) = holding(&[&facts[0], &facts[2], &facts[1]]);
    // And everything in one batch.
    let mut at_once = worker();
    at_once
        .install(
            &g,
            &Batch {
                references: vec![reference(3), reference(1), reference(2)],
                facts: vec![facts[2].clone(), facts[0].clone(), facts[1].clone()],
            },
            ScopeState::Active,
        )
        .unwrap();
    let first = exported(&in_order, &key);
    assert_eq!(first, exported(&other_order, &key));
    assert_eq!(first, exported(&at_once, &key));
    // Building it again is the same build.
    assert_eq!(first, exported(&in_order, &key));
}

#[test]
fn different_sets_never_share_a_peer_or_a_position() {
    let g = genesis(10);
    let facts = history(&g);
    // Two sets of the same size: one admission each, of different members.
    let three_alone = fact(&g, 1, Generation::Initial, &[], grant(3, Role::Viewer));
    let (with_two, _, key) = holding(&[&facts[0]]);
    let (with_three, _, _) = holding(&[&three_alone]);
    let (a, b) = (exported(&with_two, &key), exported(&with_three, &key));
    assert_ne!(a.peer, b.peer);
    assert_ne!(a.position, b.position);
    // A set and the set it grows into.
    let (grown, _, _) = holding(&[&facts[0], &facts[1]]);
    let c = exported(&grown, &key);
    assert_ne!(a.peer, c.peer);
    assert_ne!(a.position, c.position);
}

#[test]
fn an_export_is_read_by_another_auth_into_the_same_governance() {
    let g = genesis(10);
    let facts = history(&g);
    let (sender, _, key) = holding(&[&facts[0], &facts[1], &facts[2]]);
    let sent = exported(&sender, &key);
    let read = import(&sent.snapshot, &g).unwrap();
    assert_eq!(read.position, sent.position);
    let mut receiver = worker();
    receiver
        .install(&g, &read.batch, ScopeState::Active)
        .unwrap();
    for n in 1..=4 {
        let (theirs, ours) = (
            sender.standing(&key, profile(n)),
            receiver.standing(&key, profile(n)),
        );
        // Revisions are each device's own.
        match (theirs, ours) {
            (
                Standing::Member {
                    role: a,
                    binding: x,
                    ..
                },
                Standing::Member {
                    role: b,
                    binding: y,
                    ..
                },
            ) => assert_eq!((a, x), (b, y)),
            (Standing::NotMember { .. }, Standing::NotMember { .. }) => {}
            other => panic!("member {n}: {other:?}"),
        }
    }
    // And the receiver would send on exactly what it was sent.
    assert_eq!(exported(&receiver, &key), sent);
}

#[test]
fn a_unit_built_the_way_store_builds_one_is_read_into_auth() {
    let g = genesis(10);
    let facts = history(&g);
    let unit = store_shaped(&g, &facts);
    let read = import(&unit.snapshot().unwrap(), &g).unwrap();
    // The position is the sender's cut, whatever peers wrote it.
    assert_eq!(check_governance_position(&unit, read.position), Ok(()));
    assert_eq!(read.batch.facts.len(), 3);
    assert_eq!(read.batch.references.len(), 3);
    let mut receiver = worker();
    let key = ScopeKey::of(&g).unwrap();
    receiver
        .install(&g, &read.batch, ScopeState::Active)
        .unwrap();
    assert!(matches!(
        receiver.standing(&key, profile(2)),
        Standing::Member {
            role: Role::Editor,
            ..
        }
    ));
    assert!(matches!(
        receiver.standing(&key, profile(3)),
        Standing::Member {
            role: Role::Viewer,
            ..
        }
    ));
    // Auth's own export of that set is a different cut of the same facts:
    // another peer, another position. It is never a continuation of the
    // unit it was read from.
    let ours = exported(&receiver, &key);
    assert_ne!(Digest(position_of(&unit.version())), ours.position);
}

#[test]
fn an_export_passes_the_read_paths_store_wraps() {
    let g = genesis(10);
    let facts = history(&g);
    let (sender, _, key) = holding(&[&facts[0], &facts[1], &facts[2]]);
    let sent = exported(&sender, &key);
    // Bytes another device sent: the gate's rebuild, then the whole check.
    let (received, rebuilt) = open_received(&sent.snapshot, &g).unwrap();
    assert_eq!(check_governance_position(&received, sent.position), Ok(()));
    let held: Vec<FactId> = received.facts().unwrap().into_keys().collect();
    let sent_ids: Vec<FactId> = sender
        .slot(&key)
        .unwrap()
        .view()
        .unwrap()
        .facts
        .keys()
        .copied()
        .collect();
    assert_eq!(held, sent_ids);
    assert_eq!(received.references().unwrap().len(), 3);
    // The rebuild a receiver keeps, read back as its own bytes.
    let own = open_own(&rebuilt, &g).unwrap();
    assert_eq!(check_governance_position(&own, sent.position), Ok(()));
}

#[test]
fn a_snapshot_that_does_not_verify_is_refused_before_anything_is_kept() {
    let g = genesis(10);
    // Garbage never reaches a decode.
    assert!(matches!(
        import(b"not a snapshot", &g),
        Err(ReadError::Gate(
            GateError::Undecodable | GateError::Refused(_) | GateError::Incomplete
        ))
    ));
    // A well-formed unit of this governance holding a forged fact.
    let mut forged = fact(&g, 1, Generation::Initial, &[], member("Ada"));
    forged.signature[0] ^= 1;
    let unit = GovernanceUnit::fresh(&g, Some(&reference(1)), 7).unwrap();
    unit.insert_fact(&forged).unwrap();
    unit.commit();
    assert_eq!(
        import(&unit.snapshot().unwrap(), &g).unwrap_err(),
        ReadError::Codec(CodecError::Governance(GovernanceError::Pin(
            PinError::Signature
        )))
    );
    // A valid unit of another governance, offered for this one.
    let other = genesis(20);
    let theirs = GovernanceUnit::fresh(&other, Some(&reference(1)), 7).unwrap();
    assert!(import(&theirs.snapshot().unwrap(), &g).is_err());
}

#[test]
fn a_governance_that_is_not_finalized_is_not_sent() {
    let mut worker = worker();
    let g = genesis(10);
    let key = ScopeKey::of(&g).unwrap();
    worker.install(&g, &owner(), ScopeState::Pending).unwrap();
    assert_eq!(
        export(worker.slot(&key).unwrap().view().unwrap()).unwrap_err(),
        ExportError::NotActive
    );
    worker.set_state(&key, ScopeState::Active).unwrap();
    assert!(export(worker.slot(&key).unwrap().view().unwrap()).is_ok());
}

/// The export of one fixed history, frozen. Two processes printed these
/// values identically before they were written here, so the bytes do not
/// depend on a process's hash seeds, its clock or its start. A change in
/// either the canonical order or what the codec writes shows up here: bump
/// the literals only with a decision that issued snapshots may change.
#[test]
fn a_fixed_history_exports_the_frozen_bytes() {
    let g = genesis(10);
    let facts = history(&g);
    let (sender, _, key) = holding(&[&facts[0], &facts[1], &facts[2]]);
    let sent = exported(&sender, &key);
    assert_eq!(sent.peer, 762_451_759_784_701_844);
    assert_eq!(sent.snapshot.len(), 6114);
    assert_eq!(
        blake3::hash(&sent.snapshot).to_hex().as_str(),
        "e1625fee008decf5ed2ebdaca28176bc12707cc014323103747d7755170246c7"
    );
    assert_eq!(
        blake3::Hash::from_bytes(sent.position.0).to_hex().as_str(),
        "847b4fbd34e47f143c608053a382fc7dff78928bf5ade609d9de4121c435ac57"
    );
}
