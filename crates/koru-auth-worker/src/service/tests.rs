// SPDX-License-Identifier: MPL-2.0

//! One root's auth over the real repository in memory: the union a holder of
//! a governance asks for, first shares, decided admissions, and the answers
//! sibling workers read.

use std::collections::{BTreeMap, BTreeSet};

use koru_auth_core::governance::fixtures::{
    fact, genesis, grant, identity, member, profile, reference,
};
use koru_auth_core::governance::{Action, Generation, Role, SignedFact, SignedGenesis};
use koru_auth_sqlite::{MemoryName, Repository};

use super::*;
use crate::identity::{Authorization, BindingList, SessionId, decode_bindings};

type Set = (
    BTreeMap<BindingEvidenceId, BindingReference>,
    BTreeMap<FactId, SignedFact>,
);

fn auth() -> Auth<Repository> {
    Auth::start(Repository::open_in_memory().unwrap()).unwrap()
}

/// The Owner alone: what a first share holds.
fn owner_only() -> Set {
    let owner = reference(1);
    (
        BTreeMap::from([(owner.id().unwrap(), owner)]),
        BTreeMap::new(),
    )
}

/// `set` plus `fact`, with the reference a Grant pins.
fn with(set: &Set, fact: &SignedFact) -> Set {
    let mut next = set.clone();
    if let Action::Grant { target, .. } = &fact.body.action {
        let pinned = reference(target.as_uuid().as_u128());
        next.0.insert(pinned.id().unwrap(), pinned);
    }
    next.1.insert(fact.id().unwrap(), fact.clone());
    next
}

fn admit(g: &SignedGenesis, n: u128, role: Role) -> SignedFact {
    fact(g, 1, Generation::Initial, &[], grant(n, role))
}

fn offered(auth: &Auth<Repository>, g: &SignedGenesis, set: &Set, offer: Offer) -> Missing {
    auth.union(g, &set.0, &set.1, offer).unwrap()
}

#[test]
fn a_first_share_answers_nothing_until_its_holder_committed() {
    let auth = auth();
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    assert_eq!(auth.standing(workspace, profile(1)), Standing::Unknown);
    assert!(offered(&auth, &g, &owner_only(), Offer::FirstShare).is_empty());
    assert_eq!(auth.standing(workspace, profile(1)), Standing::Unavailable);
    assert_eq!(auth.members(workspace), None);
    // The same attempt again changes nothing.
    assert!(offered(&auth, &g, &owner_only(), Offer::FirstShare).is_empty());
    assert_eq!(auth.standing(workspace, profile(1)), Standing::Unavailable);
    // An addition before the commit is reconciled finalizes nothing.
    let early = with(&owner_only(), &admit(&g, 2, Role::Editor));
    assert!(offered(&auth, &g, &early, Offer::Addition).is_empty());
    assert_eq!(auth.standing(workspace, profile(1)), Standing::Unavailable);
    // The holder's commit landed: the same set, offered as committed.
    assert!(offered(&auth, &g, &early, Offer::Committed).is_empty());
    assert!(matches!(
        auth.standing(workspace, profile(1)),
        Standing::Member {
            role: Role::Owner,
            ..
        }
    ));
    assert_eq!(auth.members(workspace).unwrap().len(), 2);
}

#[test]
fn a_first_share_that_never_committed_gives_way_to_the_next_one() {
    let auth = auth();
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    offered(&auth, &g, &owner_only(), Offer::FirstShare);
    // Another attempt for the same workspace, under another genesis: a
    // signed genesis names its governance document, so a new one differs.
    let mut body = g.body.clone();
    body.governance = koru_auth_core::DocumentId::from_uuid(uuid::Uuid::from_u128(77));
    let second = SignedGenesis {
        signature: koru_auth_core::governance::fixtures::sign(
            1,
            &SignedGenesis::signing_bytes(&body).unwrap(),
        ),
        body,
    };
    assert_ne!(second.id().unwrap(), g.id().unwrap());
    assert!(offered(&auth, &second, &owner_only(), Offer::FirstShare).is_empty());
    offered(&auth, &second, &owner_only(), Offer::Committed);
    assert_eq!(
        auth.view(workspace).unwrap().key,
        ScopeKey::of(&second).unwrap()
    );
    // The one it replaced is gone: it cannot displace the committed one.
    assert_eq!(
        auth.union(&g, &owner_only().0, &owner_only().1, Offer::Committed),
        Err(Refusal::Conflict)
    );
    // A committed governance never gives way.
    let mut third_body = g.body.clone();
    third_body.governance = koru_auth_core::DocumentId::from_uuid(uuid::Uuid::from_u128(78));
    let third = SignedGenesis {
        signature: koru_auth_core::governance::fixtures::sign(
            1,
            &SignedGenesis::signing_bytes(&third_body).unwrap(),
        ),
        body: third_body,
    };
    assert_eq!(
        auth.union(&third, &owner_only().0, &owner_only().1, Offer::FirstShare),
        Err(Refusal::Conflict)
    );
}

#[test]
fn a_union_stores_what_is_new_and_answers_what_the_holder_lacks() {
    let auth = auth();
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    let base = owner_only();
    offered(&auth, &g, &base, Offer::Committed);
    let two = admit(&g, 2, Role::Editor);
    let three = admit(&g, 3, Role::Viewer);
    // One holder adds member 2.
    assert!(offered(&auth, &g, &with(&base, &two), Offer::Committed).is_empty());
    // Another, which has not seen that, adds member 3: auth holds both, and
    // tells it what it lacks.
    let missing = offered(&auth, &g, &with(&base, &three), Offer::Committed);
    assert_eq!(missing.facts, vec![two.clone()]);
    assert_eq!(missing.references, vec![reference(2)]);
    assert_eq!(auth.members(workspace).unwrap().len(), 3);
    // An addition is the same union, for a governance auth holds.
    let four = admit(&g, 4, Role::Viewer);
    let known = with(&with(&base, &two), &three);
    assert!(offered(&auth, &g, &with(&known, &four), Offer::Addition).is_empty());
    assert_eq!(auth.members(workspace).unwrap().len(), 4);
    let unknown = genesis(30);
    assert_eq!(
        auth.union(&unknown, &base.0, &base.1, Offer::Addition),
        Err(Refusal::Unknown)
    );
    // A holder with everything is told nothing, and nothing advances.
    let all = with(&known, &four);
    let before = auth.view(workspace).unwrap().revision;
    assert!(offered(&auth, &g, &all, Offer::Committed).is_empty());
    assert_eq!(auth.view(workspace).unwrap().revision, before);
    // A holder with nothing but the Owner is told all of it.
    let missing = offered(&auth, &g, &base, Offer::Committed);
    assert_eq!(missing.facts.len(), 3);
    assert_eq!(missing.references.len(), 3);
}

#[test]
fn the_gate_follows_every_change_and_stays_closed_for_a_pending_share() {
    use crate::gate::{Cut, Installed, Pending};
    let auth = auth();
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    let store = auth.gate().register("store", None).unwrap();
    // A first share: closed, and nothing passes.
    offered(&auth, &g, &owner_only(), Offer::FirstShare);
    let pending = auth.gate().cut(workspace).unwrap().unwrap();
    assert_eq!(pending.revision, None);
    assert!(
        auth.gate()
            .admit(&store, workspace, pending.generation)
            .is_err()
    );
    // Finalized: open at a new generation, at the view's revision.
    offered(&auth, &g, &owner_only(), Offer::Committed);
    let open = auth.gate().cut(workspace).unwrap().unwrap();
    assert!(open.generation > pending.generation);
    assert_eq!(open.revision, Some(auth.view(workspace).unwrap().revision));
    assert_eq!(
        auth.gate().admit(&store, workspace, open.generation),
        Ok(())
    );
    // A change: a new generation, and the consumer is told which.
    let _ = auth.gate().pending(&store).unwrap();
    let set = with(&owner_only(), &admit(&g, 2, Role::Editor));
    offered(&auth, &g, &set, Offer::Committed);
    let changed = auth.gate().cut(workspace).unwrap().unwrap();
    assert_eq!(
        auth.gate().pending(&store).unwrap(),
        Pending::Changes(vec![(workspace, changed.generation)])
    );
    assert!(
        auth.gate()
            .admit(&store, workspace, open.generation)
            .is_err()
    );
    assert!(!auth.gate().enforced(workspace, changed.generation).unwrap());
    auth.gate()
        .acknowledge(&store, workspace, changed.generation, Installed::View)
        .unwrap();
    assert!(auth.gate().enforced(workspace, changed.generation).unwrap());
    // Offering what is already held changes nothing: no new generation.
    offered(&auth, &g, &set, Offer::Committed);
    assert_eq!(auth.gate().cut(workspace).unwrap().unwrap(), changed);
    // A refusal that wrote nothing opens the same view again, at a
    // generation of its own.
    let mut forged = admit(&g, 3, Role::Viewer);
    forged.signature[0] ^= 1;
    let bad = with(&set, &forged);
    assert!(auth.union(&g, &bad.0, &bad.1, Offer::Committed).is_err());
    let after = auth.gate().cut(workspace).unwrap().unwrap();
    assert_eq!(
        after,
        Cut {
            generation: changed.generation + 1,
            revision: changed.revision
        }
    );
}

/// One consumer's whole cycle, in the order identity-access §7 gives it:
/// its fence, then admit, then the final handoff through the gate, and an
/// acknowledgement after draining. A membership change that lands between
/// the admit and the handoff refuses the handoff, and the transfer never
/// runs.
#[test]
fn a_change_between_admit_and_publish_refuses_the_handoff() {
    use crate::gate::{Installed, Pending, Refused};
    let auth = auth();
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    offered(&auth, &g, &owner_only(), Offer::Committed);
    let chat = auth.gate().register("chat", None).unwrap();
    // Registered closed at what is current: it installs the view it reads.
    let first = auth.gate().cut(workspace).unwrap().unwrap();
    auth.gate()
        .acknowledge(&chat, workspace, first.generation, Installed::View)
        .unwrap();
    // An effect admitted and handed off under the same generation.
    assert_eq!(
        auth.gate().admit(&chat, workspace, first.generation),
        Ok(())
    );
    assert_eq!(
        auth.gate().publish(workspace, first.generation, || 1),
        Ok(1)
    );
    // Admitted under the first generation; a member is added before the
    // handoff.
    assert_eq!(
        auth.gate().admit(&chat, workspace, first.generation),
        Ok(())
    );
    let added = with(&owner_only(), &admit(&g, 2, Role::Viewer));
    offered(&auth, &g, &added, Offer::Committed);
    let second = auth.gate().cut(workspace).unwrap().unwrap();
    assert!(second.generation > first.generation);
    assert_eq!(
        auth.gate()
            .publish(workspace, first.generation, || unreachable!()),
        Err::<(), _>(Refused::Stale {
            current: second.generation
        })
    );
    // The consumer is told, drains, installs the new view and acknowledges;
    // then it passes again under the new generation, and the change counts
    // as enforced.
    assert_eq!(
        auth.gate().pending(&chat).unwrap(),
        Pending::Changes(vec![(workspace, second.generation)])
    );
    assert!(!auth.gate().enforced(workspace, second.generation).unwrap());
    auth.gate()
        .acknowledge(&chat, workspace, second.generation, Installed::View)
        .unwrap();
    assert!(auth.gate().enforced(workspace, second.generation).unwrap());
    assert_eq!(
        auth.gate().admit(&chat, workspace, second.generation),
        Ok(())
    );
    assert_eq!(
        auth.gate().publish(workspace, second.generation, || 2),
        Ok(2)
    );
    assert_eq!(auth.members(workspace).unwrap().len(), 2);
}

#[test]
fn a_restart_opens_what_is_finalized_and_forgets_every_consumer() {
    let name = MemoryName::fresh("auth-gate");
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    let first = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    offered(&first, &g, &owner_only(), Offer::Committed);
    let consumer = first.gate().register("store", None).unwrap();
    let second = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    let cut = second.gate().cut(workspace).unwrap().unwrap();
    assert!(cut.revision.is_some());
    // The old registration is not this run's.
    assert_eq!(
        second.gate().admit(&consumer, workspace, cut.generation),
        Err(crate::gate::Refused::Unregistered)
    );
    assert_ne!(second.incarnation(), first.incarnation());
    // A consumer registers again with this run, reads the cut, installs it
    // and passes; nothing it held from the old run counts.
    let again = second.gate().register("store", None).unwrap();
    second
        .gate()
        .acknowledge(
            &again,
            workspace,
            cut.generation,
            crate::gate::Installed::View,
        )
        .unwrap();
    assert_eq!(
        second.gate().admit(&again, workspace, cut.generation),
        Ok(())
    );
    assert_eq!(
        second.gate().publish(workspace, cut.generation, || 3),
        Ok(3)
    );
}

#[test]
fn a_rebuild_holds_exactly_what_it_was_given() {
    let auth = auth();
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    let base = owner_only();
    let two = admit(&g, 2, Role::Editor);
    let three = admit(&g, 3, Role::Viewer);
    // This device's copy held member 3's admission; the sharer's record,
    // which the rejoin rebuilds from, never did.
    offered(
        &auth,
        &g,
        &with(&with(&base, &two), &three),
        Offer::Committed,
    );
    assert_eq!(auth.members(workspace).unwrap().len(), 3);
    let before = auth.gate().cut(workspace).unwrap().unwrap();
    let rebuilt = with(&base, &two);
    auth.rebuild(&g, &rebuilt.0, &rebuilt.1).unwrap();
    assert_eq!(auth.members(workspace).unwrap().len(), 2);
    let after = auth.gate().cut(workspace).unwrap().unwrap();
    assert!(after.generation > before.generation && after.revision.is_some());
    // The dropped admission is not handed back as something the copy lacks.
    assert!(offered(&auth, &g, &rebuilt, Offer::Committed).is_empty());
    // A rebuilt record that does not verify changes nothing.
    let mut forged = admit(&g, 4, Role::Viewer);
    forged.signature[0] ^= 1;
    let bad = with(&rebuilt, &forged);
    assert!(auth.rebuild(&g, &bad.0, &bad.1).is_err());
    assert_eq!(auth.members(workspace).unwrap().len(), 2);
    // Nor does one for a governance auth does not hold.
    let other = genesis(20);
    assert_eq!(
        auth.rebuild(&other, &base.0, &base.1),
        Err(Refusal::Unknown)
    );
}

#[test]
fn a_forgotten_workspace_is_gone_and_can_be_joined_again_from_nothing() {
    let name = MemoryName::fresh("auth-forget");
    let auth = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    let base = owner_only();
    let three = admit(&g, 3, Role::Viewer);
    // This device's copy held an admission the sharer's record never did.
    offered(&auth, &g, &with(&base, &three), Offer::Committed);
    let other = genesis(20);
    offered(&auth, &other, &base, Offer::Committed);
    // The copy is removed from this device.
    auth.forget(workspace).unwrap();
    assert_eq!(auth.standing(workspace, profile(1)), Standing::Unknown);
    assert_eq!(auth.gate().cut(workspace).unwrap().unwrap().revision, None);
    assert!(auth.members(other.body.basis.workspace).is_some());
    // Forgetting again, or something never held, is a repeat.
    auth.forget(workspace).unwrap();
    auth.forget(genesis(30).body.basis.workspace).unwrap();
    // Joined again: the sharer's record is all there is, and nothing stale
    // is handed back as something the new copy lacks.
    let rejoined = with(&base, &admit(&g, 2, Role::Editor));
    assert!(offered(&auth, &g, &rejoined, Offer::Committed).is_empty());
    assert_eq!(auth.view(workspace).unwrap().facts.len(), 1);
    // And it stays gone across a restart.
    auth.forget(workspace).unwrap();
    let restarted = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    assert_eq!(restarted.standing(workspace, profile(1)), Standing::Unknown);
    assert!(restarted.members(other.body.basis.workspace).is_some());
}

#[test]
fn a_union_that_does_not_verify_changes_nothing() {
    let auth = auth();
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    let base = owner_only();
    offered(&auth, &g, &base, Offer::Committed);
    let mut forged = admit(&g, 2, Role::Editor);
    forged.signature[0] ^= 1;
    assert!(matches!(
        auth.union(
            &g,
            &with(&base, &forged).0,
            &with(&base, &forged).1,
            Offer::Committed
        ),
        Err(Refusal::Invalid(_))
    ));
    assert_eq!(auth.members(workspace).unwrap().len(), 1);
    // A governance auth has never seen is verified whole too.
    let other = genesis(20);
    let mut bad = admit(&other, 2, Role::Editor);
    bad.signature[0] ^= 1;
    let set = with(&owner_only(), &bad);
    assert!(
        auth.union(&other, &set.0, &set.1, Offer::Committed)
            .is_err()
    );
    assert_eq!(
        auth.standing(other.body.basis.workspace, profile(1)),
        Standing::Unknown
    );
}

#[test]
fn what_was_committed_is_there_after_a_restart_as_a_new_incarnation() {
    let name = MemoryName::fresh("auth-service");
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    let first = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    let set = with(&owner_only(), &admit(&g, 2, Role::Editor));
    offered(&first, &g, &set, Offer::Committed);
    let second = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    assert_ne!(first.incarnation(), second.incarnation());
    assert!(matches!(
        second.standing(workspace, profile(2)),
        Standing::Member {
            role: Role::Editor,
            ..
        }
    ));
    // The identity state is not stored: the Agent publishes it again.
    assert!(second.identity().live().is_none());
}

#[test]
fn local_standing_needs_the_membership_and_this_device_speaking_for_it() {
    let auth = auth();
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    let named = fact(
        &g,
        2,
        Generation::Granted(admit(&g, 2, Role::Editor).id().unwrap()),
        &[admit(&g, 2, Role::Editor).id().unwrap()],
        member("Ana"),
    );
    let set = with(&with(&owner_only(), &admit(&g, 2, Role::Editor)), &named);
    offered(&auth, &g, &set, Offer::Committed);
    // A member, but this device speaks for nobody yet.
    assert_eq!(
        auth.local_standing(workspace, profile(1)),
        LocalStanding::NotThisDevice
    );
    // The Agent publishes member 1's own binding for this device.
    let session = SessionId([4; 16]);
    let state = auth.identity();
    state.begin(session);
    state.authorized(&Authorization {
        session,
        sequence: 1,
        fingerprint: [1; 32],
        local_device: [1; 16],
    });
    let waiting = state.waiting().unwrap();
    assert!(state.install_identity(&waiting, identity(1)));
    let encoded = reference(1).encode().unwrap();
    state.bindings_replaced(&BindingList {
        session,
        sequence: 2,
        local_device: [1; 16],
        bindings: Arc::new(decode_bindings([(profile(1), encoded.as_slice())])),
    });
    assert!(matches!(
        auth.local_standing(workspace, profile(1)),
        LocalStanding::Member {
            role: Role::Owner,
            ..
        }
    ));
    // Member 2's membership is pinned to another device.
    assert_eq!(
        auth.local_standing(workspace, profile(2)),
        LocalStanding::NotThisDevice
    );
    assert_eq!(
        auth.local_standing(workspace, profile(9)),
        LocalStanding::NotMember
    );
    // The members list carries each member's stated name and device.
    let members = auth.members(workspace).unwrap();
    let ana = members
        .iter()
        .find(|member| member.view.profile == profile(2))
        .unwrap();
    assert_eq!(ana.view.name.as_deref(), Some("Ana"));
    assert_eq!(ana.reference.as_ref().unwrap().actor(), identity(2));
    // The link ends: the membership stands, the device speaks for nobody.
    state.end(session);
    assert_eq!(
        auth.local_standing(workspace, profile(1)),
        LocalStanding::NotThisDevice
    );
}

/// The Grants decided under `g`'s governance and not yet settled.
fn decided(auth: &Auth<Repository>, g: &SignedGenesis) -> BTreeSet<FactId> {
    let key = ScopeKey::of(g).unwrap();
    auth.with(|worker| worker.decided(&key)).unwrap()
}

fn admitted(auth: &Auth<Repository>, g: &SignedGenesis, set: &Set, grant: &SignedFact) {
    auth.admit(g, &set.0, &set.1, grant.id().unwrap()).unwrap();
}

#[test]
fn a_decided_admission_answers_nothing_until_a_union_offers_its_grant() {
    let name = MemoryName::fresh("auth-admission");
    let auth = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    let base = owner_only();
    offered(&auth, &g, &base, Offer::Committed);
    let before = auth.gate().cut(workspace).unwrap().unwrap();
    let two = admit(&g, 2, Role::Editor);
    let set = with(&base, &two);
    admitted(&auth, &g, &set, &two);
    // Nothing answers it: no member, no standing, no gate generation, and
    // no holder is handed it as something its copy lacks.
    assert_eq!(auth.members(workspace).unwrap().len(), 1);
    assert!(matches!(
        auth.standing(workspace, profile(2)),
        Standing::NotMember { .. }
    ));
    assert!(
        !auth
            .view(workspace)
            .unwrap()
            .facts
            .contains_key(&two.id().unwrap())
    );
    assert_eq!(auth.gate().cut(workspace).unwrap().unwrap(), before);
    assert!(offered(&auth, &g, &base, Offer::Committed).is_empty());
    assert_eq!(auth.gate().cut(workspace).unwrap().unwrap(), before);
    // A reconcile in the same run without the Grant fails nothing: the
    // holder's transaction may still be about to commit.
    assert_eq!(decided(&auth, &g), BTreeSet::from([two.id().unwrap()]));
    // The same decision again is a repeat; the same Grant carrying other
    // values is refused.
    admitted(&auth, &g, &set, &two);
    let named = fact(&g, 1, Generation::Initial, &[], member("Owner"));
    let other = with(&set, &named);
    assert_eq!(
        auth.admit(&g, &other.0, &other.1, two.id().unwrap()),
        Err(Refusal::Conflict)
    );
    // The holder committed: its next load offers the Grant, which is then
    // shown, at a new gate generation, and the decision is gone with it.
    assert!(offered(&auth, &g, &set, Offer::Committed).is_empty());
    assert!(matches!(
        auth.standing(workspace, profile(2)),
        Standing::Member {
            role: Role::Editor,
            ..
        }
    ));
    let after = auth.gate().cut(workspace).unwrap().unwrap();
    assert!(after.generation > before.generation);
    assert_eq!(after.revision, Some(auth.view(workspace).unwrap().revision));
    assert!(decided(&auth, &g).is_empty());
    let restarted = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    assert!(decided(&restarted, &g).is_empty());
    assert_eq!(restarted.members(workspace).unwrap().len(), 2);
}

#[test]
fn a_later_run_fails_a_decision_the_committed_copy_lacks_and_finalizes_one_it_holds() {
    let name = MemoryName::fresh("auth-admission-restart");
    // Holds the name, as the file would hold the rows.
    let _keeper = Repository::open_memory(&name).unwrap();
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    let base = owner_only();
    let two = admit(&g, 2, Role::Editor);
    let first = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    offered(&first, &g, &base, Offer::Committed);
    admitted(&first, &g, &with(&base, &two), &two);
    // The process stops before the holder's transaction commits.
    drop(first);
    let second = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    assert_eq!(decided(&second, &g), BTreeSet::from([two.id().unwrap()]));
    assert!(matches!(
        second.standing(workspace, profile(2)),
        Standing::NotMember { .. }
    ));
    // A write that is not the committed copy fails nothing.
    let three = admit(&g, 3, Role::Viewer);
    let held = with(&base, &three);
    offered(&second, &g, &held, Offer::Addition);
    assert_eq!(decided(&second, &g), BTreeSet::from([two.id().unwrap()]));
    // The holder's reconcile of its committed copy, which lacks the Grant:
    // the decision died with the run that made it.
    assert!(offered(&second, &g, &held, Offer::Committed).is_empty());
    assert!(decided(&second, &g).is_empty());
    assert!(matches!(
        second.standing(workspace, profile(2)),
        Standing::NotMember { .. }
    ));
    assert_eq!(second.members(workspace).unwrap().len(), 2);
    // A decision whose transaction did commit, and whose run stopped before
    // anything offered it: the committed copy finalizes it.
    let four = admit(&g, 4, Role::Viewer);
    admitted(&second, &g, &with(&held, &four), &four);
    drop(second);
    let third = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    assert_eq!(decided(&third, &g), BTreeSet::from([four.id().unwrap()]));
    assert!(offered(&third, &g, &with(&held, &four), Offer::Committed).is_empty());
    assert!(decided(&third, &g).is_empty());
    assert_eq!(third.members(workspace).unwrap().len(), 3);
    let fourth = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    assert!(decided(&fourth, &g).is_empty());
    assert_eq!(fourth.members(workspace).unwrap().len(), 3);
}

#[test]
fn a_rebuild_and_a_forget_settle_every_decision() {
    let name = MemoryName::fresh("auth-admission-rebuild");
    // Holds the name, as the file would hold the rows.
    let _keeper = Repository::open_memory(&name).unwrap();
    let auth = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    let base = owner_only();
    offered(&auth, &g, &base, Offer::Committed);
    let two = admit(&g, 2, Role::Editor);
    let three = admit(&g, 3, Role::Viewer);
    admitted(&auth, &g, &with(&base, &two), &two);
    admitted(&auth, &g, &with(&base, &three), &three);
    // A rebuilt record holding member 2's Grant finalizes it; member 3's is
    // not part of the record.
    let rebuilt = with(&base, &two);
    auth.rebuild(&g, &rebuilt.0, &rebuilt.1).unwrap();
    assert!(decided(&auth, &g).is_empty());
    assert_eq!(auth.members(workspace).unwrap().len(), 2);
    // A rebuild that changes nothing still settles what was decided.
    admitted(&auth, &g, &with(&rebuilt, &three), &three);
    auth.rebuild(&g, &rebuilt.0, &rebuilt.1).unwrap();
    assert!(decided(&auth, &g).is_empty());
    assert_eq!(auth.members(workspace).unwrap().len(), 2);
    // Forgotten with the workspace, and gone after a restart.
    admitted(&auth, &g, &with(&rebuilt, &three), &three);
    auth.forget(workspace).unwrap();
    assert!(decided(&auth, &g).is_empty());
    drop(auth);
    let restarted = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    assert_eq!(restarted.standing(workspace, profile(1)), Standing::Unknown);
    offered(&restarted, &g, &base, Offer::Committed);
    assert!(decided(&restarted, &g).is_empty());
    assert_eq!(restarted.members(workspace).unwrap().len(), 1);
}

#[test]
fn a_decision_that_does_not_verify_writes_nothing() {
    let name = MemoryName::fresh("auth-admission-forged");
    // Holds the name, as the file would hold the rows.
    let _keeper = Repository::open_memory(&name).unwrap();
    let auth = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    let base = owner_only();
    offered(&auth, &g, &base, Offer::Committed);
    let before = auth.gate().cut(workspace).unwrap().unwrap();
    let mut forged = admit(&g, 2, Role::Editor);
    forged.signature[0] ^= 1;
    let set = with(&base, &forged);
    assert!(matches!(
        auth.admit(&g, &set.0, &set.1, forged.id().unwrap()),
        Err(Refusal::Invalid(_))
    ));
    // A set that does not hold the Grant it names is not an admission.
    let two = admit(&g, 2, Role::Editor);
    assert!(matches!(
        auth.admit(&g, &base.0, &base.1, two.id().unwrap()),
        Err(Refusal::Invalid(_))
    ));
    // Nor is one into a governance auth does not hold.
    let other = genesis(20);
    let foreign = admit(&other, 2, Role::Editor);
    let foreign_set = with(&owner_only(), &foreign);
    assert_eq!(
        auth.admit(
            &other,
            &foreign_set.0,
            &foreign_set.1,
            foreign.id().unwrap()
        ),
        Err(Refusal::Unknown)
    );
    assert!(decided(&auth, &g).is_empty());
    assert_eq!(auth.gate().cut(workspace).unwrap().unwrap(), before);
    assert_eq!(auth.members(workspace).unwrap().len(), 1);
    drop(auth);
    let restarted = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    assert!(decided(&restarted, &g).is_empty());
}

#[test]
fn a_peers_own_fact_crosses_and_a_third_partys_does_not() {
    use koru_auth_core::governance::fixtures::pinned;
    use koru_auth_core::governance::foreign::ForeignRefusal;
    let auth = auth();
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    let two = admit(&g, 2, Role::Editor);
    offered(&auth, &g, &with(&owner_only(), &two), Offer::Committed);
    let before = auth.gate().cut(workspace).unwrap().unwrap();
    // The Owner's own name, sent by the Owner's device.
    let named = fact(&g, 1, Generation::Initial, &[], member("Owner"));
    assert_eq!(
        auth.union_foreign(
            &g,
            &[],
            std::slice::from_ref(&named),
            &pinned(1),
            Generation::Initial,
            None,
            None
        ),
        Ok(true)
    );
    assert!(
        auth.view(workspace)
            .unwrap()
            .facts
            .contains_key(&named.id().unwrap())
    );
    let after = auth.gate().cut(workspace).unwrap().unwrap();
    assert!(after.generation > before.generation);
    // Again: held, nothing written.
    assert_eq!(
        auth.union_foreign(
            &g,
            &[],
            std::slice::from_ref(&named),
            &pinned(1),
            Generation::Initial,
            None,
            None
        ),
        Ok(false)
    );
    assert_eq!(auth.gate().cut(workspace).unwrap().unwrap(), after);
    // Member 2's name, sent by the Owner's device: a third party's fact.
    let theirs = fact(
        &g,
        2,
        Generation::Granted(two.id().unwrap()),
        &[two.id().unwrap()],
        member("Two"),
    );
    assert_eq!(
        auth.union_foreign(
            &g,
            &[],
            std::slice::from_ref(&theirs),
            &pinned(1),
            Generation::Initial,
            None,
            None
        ),
        Err(Refusal::Foreign(ForeignRefusal::NoCurrentWitness))
    );
    assert!(
        !auth
            .view(workspace)
            .unwrap()
            .facts
            .contains_key(&theirs.id().unwrap())
    );
    // Another governance's genesis is not this one's.
    assert_eq!(
        auth.union_foreign(
            &genesis(20),
            &[],
            std::slice::from_ref(&named),
            &pinned(1),
            Generation::Initial,
            None,
            None
        ),
        Err(Refusal::Unknown)
    );
}

#[test]
fn a_removal_crosses_as_a_terminal_only_when_it_ends_its_member() {
    use koru_auth_core::governance::fixtures::pinned;
    use koru_auth_core::governance::foreign::ForeignRefusal;
    use koru_auth_core::governance::{Action, Expected};
    let auth = auth();
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    let two = admit(&g, 2, Role::Editor);
    offered(&auth, &g, &with(&owner_only(), &two), Offer::Committed);
    let removal = fact(
        &g,
        1,
        Generation::Initial,
        &[two.id().unwrap()],
        Action::Remove {
            target: profile(2),
            expected: Expected {
                generation: Generation::Granted(two.id().unwrap()),
                predecessor: Some(two.id().unwrap()),
            },
        },
    );
    // Claimed to end the Owner, whom it leaves active: refused, nothing kept.
    assert_eq!(
        auth.union_foreign(
            &g,
            &[],
            std::slice::from_ref(&removal),
            &pinned(1),
            Generation::Initial,
            Some(removal.id().unwrap()),
            Some(profile(1))
        ),
        Err(Refusal::Foreign(ForeignRefusal::NotPermitted))
    );
    assert_eq!(auth.members(workspace).unwrap().len(), 2);
    assert_eq!(
        auth.union_foreign(
            &g,
            &[],
            std::slice::from_ref(&removal),
            &pinned(1),
            Generation::Initial,
            Some(removal.id().unwrap()),
            Some(profile(2))
        ),
        Ok(true)
    );
    assert_eq!(auth.members(workspace).unwrap().len(), 1);
}

#[test]
fn an_untold_removal_is_this_devices_choice_and_survives_a_restart() {
    let name = MemoryName::fresh("auth-untold");
    // Holds the name, as the file would hold the rows.
    let _keeper = Repository::open_memory(&name).unwrap();
    let auth = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    let g = genesis(10);
    let workspace = g.body.basis.workspace;
    let two = admit(&g, 2, Role::Editor);
    assert_eq!(
        auth.untold_removal(workspace, profile(2)),
        Err(Refusal::Unknown)
    );
    offered(&auth, &g, &with(&owner_only(), &two), Offer::Committed);
    assert_eq!(auth.workspaces(), vec![workspace]);
    assert_eq!(auth.untold_removal(workspace, profile(2)), Ok(None));
    let removed = Generation::Granted(two.id().unwrap());
    auth.set_untold_removal(workspace, profile(2), removed)
        .unwrap();
    drop(auth);
    let auth = Auth::start(Repository::open_memory(&name).unwrap()).unwrap();
    assert_eq!(
        auth.untold_removal(workspace, profile(2)),
        Ok(Some(removed))
    );
    auth.clear_untold_removal(workspace, profile(2)).unwrap();
    auth.clear_untold_removal(workspace, profile(2)).unwrap();
    assert_eq!(auth.untold_removal(workspace, profile(2)), Ok(None));
    // Forgotten with the workspace.
    auth.set_untold_removal(workspace, profile(2), removed)
        .unwrap();
    auth.forget(workspace).unwrap();
    assert!(auth.workspaces().is_empty());
}
