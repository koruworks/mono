// SPDX-License-Identifier: MPL-2.0

//! One workspace's verified governance, and what a workspace is without one.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use koru_auth_core::binding::BindingReference;
use koru_auth_core::governance::projection::{GovernanceProjection, project};
use koru_auth_core::governance::set::{SetError, verify_set};
use koru_auth_core::governance::{FactId, Role, SignedFact, SignedGenesis};
use koru_auth_core::repository::{ScopeKey, ScopeState, StoredHistory};
use koru_auth_core::{BindingEvidenceId, ProfileId};

/// One run of the auth worker. Minted at start and compared whole: nothing
/// from an earlier run, a view or anything prepared against one, matches a
/// later run's.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Incarnation([u8; 16]);

impl Incarnation {
    /// A new incarnation, for a worker that is starting.
    pub fn mint() -> Self {
        Self(*uuid::Uuid::new_v4().as_bytes())
    }

    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl fmt::Debug for Incarnation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "incarnation:{:02x}{:02x}", self.0[0], self.0[1])
    }
}

/// A governance that verified, with the membership the model projects from
/// it. Immutable: a change is a new `View` at a later revision.
pub struct View {
    pub incarnation: Incarnation,
    pub key: ScopeKey,
    pub state: ScopeState,
    /// This device's durable revision of the governance the view was built
    /// from. Local: not a clock peers share, and not the signed-fact cut.
    pub revision: u64,
    pub genesis: SignedGenesis,
    pub references: BTreeMap<BindingEvidenceId, BindingReference>,
    pub facts: BTreeMap<FactId, SignedFact>,
    pub projection: GovernanceProjection,
}

impl View {
    /// Verify `history` whole and project it. The only way a `View` is made.
    pub(crate) fn verified(
        incarnation: Incarnation,
        history: StoredHistory,
    ) -> Result<Self, SetError> {
        verify_set(&history.genesis, &history.facts, &history.references)?;
        let projection = project(&history.genesis, &history.facts, &history.references)?;
        Ok(Self {
            incarnation,
            key: history.key,
            state: history.state,
            revision: history.revision,
            genesis: history.genesis,
            references: history.references,
            facts: history.facts,
            projection,
        })
    }

    /// `profile`'s standing in this governance now.
    pub fn standing(&self, profile: ProfileId) -> Standing {
        if self.state != ScopeState::Active {
            return Standing::Unavailable;
        }
        match (
            self.projection.active_role(profile),
            self.projection.pin(profile),
        ) {
            (Some(role), Some(binding)) => Standing::Member {
                role,
                binding,
                revision: self.revision,
            },
            _ => Standing::NotMember {
                revision: self.revision,
            },
        }
    }
}

// Members' names are in the facts: not diagnostic output.
impl fmt::Debug for View {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("View")
            .field("incarnation", &self.incarnation)
            .field("state", &self.state)
            .field("revision", &self.revision)
            .field("facts", &self.facts.len())
            .finish_non_exhaustive()
    }
}

/// Why a stored governance has no view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closed {
    /// Its rows disagree with their keys or do not decode.
    Corrupt,
    /// Its rows are intact and are not a valid history.
    Unverified(SetError),
    /// A read or a write did not complete, so what is on the disk is not
    /// known. Reading it back ([`crate::AuthWorker::reload`]) settles it.
    Uncertain,
}

/// What the worker holds for one stored governance.
#[derive(Clone, Debug)]
pub enum Slot {
    Open(Arc<View>),
    Closed(Closed),
    /// No longer this device's live governance for the workspace. Its rows
    /// are kept and not loaded.
    Retired,
}

impl Slot {
    pub fn view(&self) -> Option<&Arc<View>> {
        match self {
            Self::Open(view) => Some(view),
            Self::Closed(_) | Self::Retired => None,
        }
    }
}

/// One Profile's standing in one workspace's governance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// A current member: its role, and the binding its membership is pinned
    /// to (the only device whose signatures count for it).
    Member {
        role: Role,
        binding: BindingEvidenceId,
        revision: u64,
    },
    /// The governance is open and this Profile is not a current member.
    NotMember { revision: u64 },
    /// No answer now: the governance is not finalized, or what is stored is
    /// uncertain. Never a permission.
    Unavailable,
    /// The stored governance is damaged or does not verify.
    RecoveryRequired,
    /// Nothing live is stored under this key.
    Unknown,
}
