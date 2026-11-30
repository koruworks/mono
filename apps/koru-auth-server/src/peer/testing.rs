// SPDX-License-Identifier: MPL-2.0

//! What the membership session's tests run on: an in-memory transport pair,
//! a signer over a test seed, and member devices whose auth holds one shared
//! workspace and whose identity the "Agent" has published. Member `n` signs
//! with seed `n` and pins `koru_auth_core`'s fixture reference `n`; member 1
//! is the Owner.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ed25519_dalek::Signer as _;
use koru_auth_core::BindingEvidenceId;
use koru_auth_core::binding::BindingReference;
use koru_auth_core::governance::fixtures::{fact, genesis, grant, identity, profile, reference};
use koru_auth_core::governance::{FactId, Generation, Role, SignedFact, SignedGenesis};
use koru_auth_worker::Offer;
use koru_auth_worker::identity::{Authorization, BindingList, SessionId, decode_bindings};

use super::{BoxFuture, Context, ProofSigner};
use crate::RootAuth;

/// The governance every test workspace starts from.
pub fn workspace() -> SignedGenesis {
    genesis(10)
}

/// The Owner admits member `n` as `role`.
pub fn admission(g: &SignedGenesis, n: u128, role: Role) -> SignedFact {
    fact(g, 1, Generation::Initial, &[], grant(n, role))
}

/// A governance as the values a union takes.
pub type Set = (
    BTreeMap<BindingEvidenceId, BindingReference>,
    BTreeMap<FactId, SignedFact>,
);

/// The Owner and every member admitted by `facts`, with their pins.
pub fn set(members: &[u128], facts: &[&SignedFact]) -> Set {
    (
        members
            .iter()
            .map(|n| (reference(*n).id().unwrap(), reference(*n)))
            .collect(),
        facts
            .iter()
            .map(|fact| (fact.id().unwrap(), (*fact).clone()))
            .collect(),
    )
}

/// Member `n`'s device: auth in memory holding `held` for `g`, with the
/// Agent having published member `n`'s binding for this device.
pub fn device(n: u128, g: &SignedGenesis, held: &Set) -> Arc<RootAuth> {
    let auth = crate::in_memory();
    auth.union(g, &held.0, &held.1, Offer::Committed).unwrap();
    let session = SessionId([n as u8; 16]);
    let state = auth.identity();
    state.begin(session);
    state.authorized(&Authorization {
        session,
        sequence: 1,
        fingerprint: [n as u8; 32],
        local_device: [n as u8; 16],
    });
    let waiting = state.waiting().unwrap();
    assert!(state.install_identity(&waiting, identity(n)));
    let encoded = reference(n).encode().unwrap();
    state.bindings_replaced(&BindingList {
        session,
        sequence: 2,
        local_device: [n as u8; 16],
        bindings: Arc::new(decode_bindings([(profile(n), encoded.as_slice())])),
    });
    auth
}

/// Member `n`'s device endpoint.
pub fn endpoint(n: u128) -> [u8; 32] {
    identity(n).endpoint
}

/// The device key of member `n`, signing anything it is asked to, and
/// counting what it signed.
pub struct Signer {
    key: ed25519_dalek::SigningKey,
    pub calls: AtomicUsize,
}

impl Signer {
    pub fn of(n: u128) -> Arc<Self> {
        Arc::new(Self {
            key: ed25519_dalek::SigningKey::from_bytes(&[n as u8; 32]),
            calls: AtomicUsize::new(0),
        })
    }
}

impl ProofSigner for Signer {
    fn sign(&self, context: &Context) -> BoxFuture<'_, Option<[u8; 64]>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let signed = context
            .message()
            .ok()
            .map(|message| self.key.sign(&message).to_bytes());
        Box::pin(async move { signed })
    }
}

pub use super::memory::pair;
