// SPDX-License-Identifier: MPL-2.0

//! Local API sessions: the bearer a local caller presents, the principal it
//! resolves to, and the rules that decide which scopes that principal holds.
//!
//! **Auth owns the policy; the host owns the catalog.** Which scope strings
//! exist, which are granted by default and which only a vouched caller may
//! hold are product facts that belong to the routes they gate, so the host
//! hands them in as a [`ScopePolicy`]. This module never names a scope
//! itself and depends on no API crate to learn one.
//!
//! **Resolution is in memory and in process.** A bearer is resolved by its
//! blake3 hash against one table under a std mutex: no worker job, database
//! read or round trip per request. Sessions are ephemeral: a new
//! [`SessionAuthority`] (a restart) knows no earlier bearer, and nothing here
//! persists one.
//!
//! **A session's label is not an identity.** It is the free-form product
//! string the caller chose; it is carried verbatim and never parsed, and in
//! particular it is not a Profile.

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

/// How long a minted bearer lives, from the `now` it was minted at.
pub const SESSION_TTL_MILLIS: i64 = 60 * 60 * 1_000;

/// What a resolved bearer stands for: the label the caller gave itself and
/// the scopes it was granted at mint time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Principal {
    /// The free-form product label the caller chose. Not verified, not a
    /// Profile.
    pub label: String,
    pub scopes: Vec<String>,
}

/// What the host knows about a caller when it mints a bearer.
///
/// `Ordinary` is every local caller. `Vouched` means a trusted host component
/// confirmed at admission who the caller is — for the desktop gateway, the
/// Agent spent a launch grant it had minted for a process it launched
/// itself. Verifying that proof stays with the host; this value is only its
/// outcome.
///
/// It is not a scope and it is not a role. It decides one thing: whether a
/// requested scope in the policy's [`ScopePolicy::vouched`] set can be
/// granted at all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Admission {
    #[default]
    Ordinary,
    Vouched,
}

/// The scope catalog a host hands to auth: plain data, no behavior.
///
/// The sets need not be disjoint, but a scope in [`Self::vouched`] that is
/// also in [`Self::default`], [`Self::always`] or [`Self::requestable`] is no
/// longer vouched-only; the host's catalog tests are what keep them apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScopePolicy {
    /// Granted, in this order, to a caller that names nothing.
    pub default: &'static [&'static str],
    /// A family granted with the defaults to a caller that names nothing,
    /// after them and in this order, and requestable by name.
    pub always: &'static [&'static str],
    /// Granted to any caller that names one.
    pub requestable: &'static [&'static str],
    /// Granted only to a caller that names one *and* was admitted
    /// [`Admission::Vouched`]. Never part of an empty request's grant.
    pub vouched: &'static [&'static str],
}

impl ScopePolicy {
    /// The scopes a session holds for what it asked for.
    ///
    /// - An empty request is a caller that named nothing: it holds
    ///   [`Self::default`] followed by [`Self::always`], whatever its
    ///   admission. A vouched-only permission is never something nobody asked
    ///   for.
    /// - Otherwise naming *filters* rather than adds: the request is kept in
    ///   its own order, duplicates included, and a scope survives if it is
    ///   requestable, in the always-granted family, or vouched-only while the
    ///   caller is vouched. Anything else — unknown, misspelled, or
    ///   vouched-only for an ordinary caller — is dropped silently, and a
    ///   request whose every scope is dropped holds nothing, not the defaults.
    pub fn effective_scopes(&self, requested: &[String], admission: Admission) -> Vec<String> {
        if requested.is_empty() {
            return self
                .default
                .iter()
                .chain(self.always)
                .map(|scope| (*scope).to_owned())
                .collect();
        }
        let vouched = admission == Admission::Vouched;
        requested
            .iter()
            .filter(|scope| {
                let scope = scope.as_str();
                self.requestable.contains(&scope)
                    || self.always.contains(&scope)
                    || (vouched && self.vouched.contains(&scope))
            })
            .cloned()
            .collect()
    }

    /// Whether `scope` is one only a vouched caller can hold. A host asks
    /// this before spending a proof, so it only does so when the answer
    /// would change the grant.
    pub fn is_vouched(&self, scope: &str) -> bool {
        self.vouched.contains(&scope)
    }
}

/// The in-memory table of live bearers, keyed by each bearer's blake3 hash.
///
/// Every method takes the caller's `now` rather than reading a clock. A
/// session resolves while its expiry is strictly after `now`.
#[derive(Debug)]
pub struct SessionAuthority {
    policy: ScopePolicy,
    sessions: Mutex<Sessions>,
}

#[derive(Clone, Debug)]
struct Session {
    principal: Principal,
    expires_at_millis: i64,
}

/// The table and an expiry index over it.
///
/// **The index is what makes a resolve cheap without changing what it
/// answers.** A resolve has always first dropped every session whose expiry
/// is at or before its `now` — so a bearer swept by one resolve stays gone
/// even if a later caller's clock steps back, and a revoke after that sweep
/// finds nothing. Popping the index from its earliest expiry removes exactly
/// that set, in time proportional to what expired rather than to every live
/// session. Mint and revoke still never sweep.
///
/// Invariant: `by_expiry` holds `(expires_at_millis, hash)` for exactly the
/// entries of `by_hash`.
#[derive(Debug, Default)]
struct Sessions {
    by_hash: HashMap<[u8; 32], Session>,
    by_expiry: BTreeSet<(i64, [u8; 32])>,
}

impl Sessions {
    fn insert(&mut self, hash: [u8; 32], session: Session) {
        let expires_at_millis = session.expires_at_millis;
        if let Some(replaced) = self.by_hash.insert(hash, session) {
            self.by_expiry.remove(&(replaced.expires_at_millis, hash));
        }
        self.by_expiry.insert((expires_at_millis, hash));
    }

    fn remove(&mut self, hash: &[u8; 32]) -> bool {
        let Some(session) = self.by_hash.remove(hash) else {
            return false;
        };
        self.by_expiry.remove(&(session.expires_at_millis, *hash));
        true
    }

    /// Drop every session whose expiry is at or before `now_millis`.
    fn sweep(&mut self, now_millis: i64) {
        while let Some(&(expires_at_millis, hash)) = self.by_expiry.first() {
            if expires_at_millis > now_millis {
                break;
            }
            self.by_expiry.pop_first();
            self.by_hash.remove(&hash);
        }
    }
}

impl SessionAuthority {
    /// An empty table that grants scopes by `policy`.
    pub fn new(policy: ScopePolicy) -> Self {
        Self {
            policy,
            sessions: Mutex::new(Sessions::default()),
        }
    }

    /// The catalog this authority grants by.
    pub fn policy(&self) -> &ScopePolicy {
        &self.policy
    }

    /// Mint a bearer for an ordinary caller.
    pub fn mint(
        &self,
        label: impl Into<String>,
        requested_scopes: &[String],
        now_millis: i64,
    ) -> (String, i64) {
        self.mint_admitted(label, requested_scopes, Admission::Ordinary, now_millis)
    }

    /// Mint a bearer: `koru_api_` followed by two simple v4 UUIDs, living
    /// [`SESSION_TTL_MILLIS`] from `now_millis` (saturating), holding the
    /// policy's effective scopes for the request and admission. Returns the
    /// bearer and its expiry.
    ///
    /// # Panics
    ///
    /// If the session table's lock is poisoned — a thread panicked while it
    /// held it. A caller cannot be admitted to a table nobody can trust;
    /// [`Self::resolve`] and [`Self::revoke`] instead refuse.
    pub fn mint_admitted(
        &self,
        label: impl Into<String>,
        requested_scopes: &[String],
        admission: Admission,
        now_millis: i64,
    ) -> (String, i64) {
        let bearer = format!(
            "koru_api_{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let expires_at_millis = now_millis.saturating_add(SESSION_TTL_MILLIS);
        let scopes = self.policy.effective_scopes(requested_scopes, admission);
        // The message is the one the gateway's table always panicked with.
        self.sessions.lock().expect("gateway sessions").insert(
            token_hash(&bearer),
            Session {
                principal: Principal {
                    label: label.into(),
                    scopes,
                },
                expires_at_millis,
            },
        );
        (bearer, expires_at_millis)
    }

    /// The principal `bearer` stands for at `now_millis`, after dropping
    /// every session that has expired by then. `None` for an unknown,
    /// revoked or expired bearer, and when the table's lock is poisoned.
    pub fn resolve(&self, bearer: &str, now_millis: i64) -> Option<Principal> {
        let hash = token_hash(bearer);
        let mut sessions = self.sessions.lock().ok()?;
        sessions.sweep(now_millis);
        sessions
            .by_hash
            .get(&hash)
            .map(|session| session.principal.clone())
    }

    /// Forget `bearer`. `true` when the table still held it — which an
    /// expired bearer no resolve has swept yet still is — and `false` for an
    /// unknown, already revoked or swept bearer, and when the table's lock is
    /// poisoned.
    pub fn revoke(&self, bearer: &str) -> bool {
        let hash = token_hash(bearer);
        self.sessions
            .lock()
            .is_ok_and(|mut sessions| sessions.remove(&hash))
    }
}

fn token_hash(bearer: &str) -> [u8; 32] {
    *blake3::hash(bearer.as_bytes()).as_bytes()
}

#[cfg(test)]
mod tests;
