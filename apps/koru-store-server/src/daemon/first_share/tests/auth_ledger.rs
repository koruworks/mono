// SPDX-License-Identifier: MPL-2.0

//! Auth as the owner of a shared workspace's membership, through the real
//! sharing service: the fixture composes auth as the daemon does (the
//! Store's governance ledger, and the identity state the local authority
//! reads), so every write here is decided by auth before the Store commits
//! it. The adapter's own answers are tested over a second, empty auth fed
//! with the governance a real first share produced.

use super::*;
use crate::auth::{Ledger, in_memory};
use koru_auth_worker::{LocalStanding, Standing};
use koru_store_core::collaboration::{GovernanceLedger, Held, Role, SignedGenesis};

/// The Store's committed copy of the fixture workspace's governance.
fn copy(f: &Fixture) -> (SignedGenesis, Held) {
    let authority = f.state.collaboration_authority().unwrap();
    let (receipt, unit) = f
        .state
        .store
        .lock()
        .unwrap()
        .read_shared_governance_unit(f.workspace, authority.as_ref())
        .unwrap();
    (receipt.genesis, unit.held().unwrap())
}

/// `held` without its facts: what the first share's genesis alone holds.
fn genesis_only(held: &Held) -> Held {
    Held {
        references: held.references.clone(),
        facts: Default::default(),
    }
}

#[tokio::test]
async fn auth_holds_what_the_store_committed_and_answers_without_it() {
    let f = Fixture::new().await;
    assert_eq!(
        f.auth.standing(f.workspace, f.profile),
        Standing::Unknown,
        "nothing is shared yet"
    );
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    let (genesis, held) = copy(&f);
    // The same set, finalized.
    let view = f.auth.view(f.workspace).expect("auth holds the workspace");
    assert_eq!(view.key.genesis, genesis.id().unwrap());
    assert_eq!(view.facts, held.facts);
    assert_eq!(view.references, held.references);
    assert!(!held.facts.is_empty(), "the Owner's name is a fact");
    // Membership and this device's standing, with no Store call.
    assert!(matches!(
        f.auth.standing(f.workspace, f.profile),
        Standing::Member {
            role: Role::Owner,
            ..
        }
    ));
    assert!(matches!(
        f.auth.local_standing(f.workspace, f.profile),
        LocalStanding::Member {
            role: Role::Owner,
            ..
        }
    ));
    // The gate is open at the view's revision.
    let cut = f.auth.gate().cut(f.workspace).unwrap().unwrap();
    assert_eq!(cut.revision, Some(view.revision));
    // The control link ends: the membership stands, this device speaks for
    // nobody, and the Store's own fence says the same.
    let session = f.local.auth().load().unwrap().session.unwrap();
    f.local.auth().end(session);
    assert_eq!(
        f.auth.local_standing(f.workspace, f.profile),
        LocalStanding::NotThisDevice
    );
    assert!(f.local.member_reference(f.profile).is_err());
    f.stop().await;
}

#[tokio::test]
async fn the_ledger_finalizes_a_first_share_only_from_the_committed_copy() {
    let f = Fixture::new().await;
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    let (genesis, held) = copy(&f);
    let workspace = genesis.body.basis.workspace;
    // Another, empty auth, taken through the same steps by hand.
    let auth = in_memory();
    let ledger = Ledger::new(auth.clone());
    // A write to a governance auth does not hold is refused.
    assert_eq!(
        ledger.accept(&genesis, &held).unwrap_err().code(),
        Code::Forbidden
    );
    ledger.begin(&genesis, &genesis_only(&held)).unwrap();
    assert_eq!(auth.standing(workspace, f.profile), Standing::Unavailable);
    // The Owner's name, written before the first load: finalizes nothing.
    ledger.accept(&genesis, &held).unwrap();
    assert_eq!(auth.standing(workspace, f.profile), Standing::Unavailable);
    // The Store loads its committed copy.
    assert!(ledger.reconcile(&genesis, &held).unwrap().is_empty());
    assert!(matches!(
        auth.standing(workspace, f.profile),
        Standing::Member { .. }
    ));
    // A copy that is behind is told what it lacks.
    let missing = ledger.reconcile(&genesis, &genesis_only(&held)).unwrap();
    assert_eq!(missing.facts.len(), held.facts.len());
    assert!(missing.references.is_empty());
    // A rejoin's rebuilt record replaces what was held.
    ledger.rebuild(&genesis, &genesis_only(&held)).unwrap();
    assert!(auth.view(workspace).unwrap().facts.is_empty());
    f.stop().await;
}

#[tokio::test]
async fn a_copy_auth_has_never_seen_is_adopted_and_a_bad_one_is_refused() {
    let f = Fixture::new().await;
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    let (genesis, held) = copy(&f);
    let workspace = genesis.body.basis.workspace;
    // A workspace shared before auth existed, or one this device joined.
    let auth = in_memory();
    let ledger = Ledger::new(auth.clone());
    assert!(ledger.reconcile(&genesis, &held).unwrap().is_empty());
    assert_eq!(auth.members(workspace).unwrap().len(), 1);
    // A set that does not verify changes nothing, in the Store's code.
    let other = in_memory();
    let mut forged = held.clone();
    for fact in forged.facts.values_mut() {
        fact.signature[0] ^= 1;
    }
    assert_eq!(
        Ledger::new(other.clone())
            .reconcile(&genesis, &forged)
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    assert_eq!(other.standing(workspace, f.profile), Standing::Unknown);
    f.stop().await;
}

#[tokio::test]
async fn with_no_auth_every_shared_write_and_load_refuses() {
    let f = Fixture::new().await;
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    let (genesis, held) = copy(&f);
    let closed = Ledger::closed();
    for result in [
        closed.begin(&genesis, &held),
        closed.accept(&genesis, &held),
        closed.rebuild(&genesis, &held),
        closed.forget(f.workspace),
        closed.reconcile(&genesis, &held).map(|_| ()),
    ] {
        assert_eq!(result.unwrap_err().code(), Code::StorageFailed);
    }
    // Installed in the Store: the shared workspace is unavailable, and a
    // private one is untouched.
    let mut store = f.state.store.lock().unwrap();
    store.set_governance_ledger(Arc::new(Ledger::closed()));
    let authority = f.state.collaboration_authority().unwrap();
    assert_eq!(
        store
            .read_shared_governance_unit(f.workspace, authority.as_ref())
            .map(|_| ())
            .unwrap_err()
            .code(),
        Code::StorageFailed
    );
    let private = store
        .create_workspace(f.profile, "Private", at())
        .unwrap()
        .id;
    store
        .create_document(private, "Page", "page", None, None, at())
        .unwrap();
    drop(store);
    f.stop().await;
}
