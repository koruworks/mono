// SPDX-License-Identifier: MPL-2.0

//! The port auth's durable governance sits behind: each shared workspace's
//! signed genesis, the binding references its facts are signed under, every
//! accepted signed fact, and the first result of each governance command.
//!
//! **A set of facts, not a log.** There is no operation stream, no journal
//! and no checkpoint. A batch is the complete set of additions one decision
//! accepted; it is stored whole and advances the workspace's revision by one,
//! or it changes nothing.
//!
//! **Storing is not verifying.** An adapter keeps exact canonical bytes and
//! refuses what cannot be the same history (another workspace's fact, a known
//! id with different bytes, a count past the coarse bound). Signatures, pins,
//! causal completeness and the membership model are the caller's, run on the
//! whole candidate before [`FactRepository::accept`] and again on every load
//! ([`crate::governance::history::verify_pinned_history`],
//! [`crate::governance::projection::project`]). Nothing derived from the
//! facts is ever stored.
//!
//! **The revision is local.** It orders this device's durable changes to one
//! workspace's governance. It is not a clock peers share, and it is not the
//! signed-fact cut.
//!
//! **A decided admission is not a fact yet.** An admission is decided by auth
//! inside the Store's transaction and committed by the Store after it. If the
//! process stops in between, auth must not hold a member the Store has no
//! admission result for. So the decision is stored apart, as an
//! [`Operation`] ([`FactRepository::decide`]): its Grant joins the facts only
//! when a later write offers it, which means the Store committed it
//! ([`FactRepository::settle`]), and an operation an earlier run left behind
//! is deleted once the Store's committed copy shows it never landed.

use std::collections::BTreeMap;
use std::fmt;

use crate::binding::BindingReference;
use crate::governance::history::{MAX_FACTS, MAX_MEMBER_PROFILES};
use crate::governance::{
    FactId, Generation, GovernanceError, INVITATION_GOVERNANCE_FORMAT, SignedFact, SignedGenesis,
};
use crate::{BindingEvidenceId, DocumentId, ProfileId, WorkspaceId};

/// The only governance format auth stores (identity-access Q-L).
pub const STORED_FORMAT: i64 = INVITATION_GOVERNANCE_FORMAT;

/// The most facts one workspace's governance may hold: the membership bound
/// plus the member-profile bound. The split between the two is the caller's
/// to check on the candidate; this is the adapter's coarse guard.
pub const MAX_STORED_FACTS: usize = MAX_FACTS + MAX_MEMBER_PROFILES;

/// The most references one workspace's governance may hold: one per Grant
/// and the genesis Owner's.
pub const MAX_STORED_REFERENCES: usize = MAX_FACTS + 1;

/// Which governance a row belongs to. The whole tuple is the identity: the
/// same workspace under another genesis is another governance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ScopeKey {
    pub workspace: WorkspaceId,
    pub governance: DocumentId,
    pub genesis: FactId,
}

impl ScopeKey {
    /// The scope `genesis` defines.
    pub fn of(genesis: &SignedGenesis) -> Result<Self, GovernanceError> {
        Ok(Self {
            workspace: genesis.body.basis.workspace,
            governance: genesis.body.governance,
            genesis: genesis.id()?,
        })
    }

    /// Whether `fact` names this governance in its signed body.
    pub fn holds(&self, fact: &SignedFact) -> bool {
        fact.body.workspace == self.workspace
            && fact.body.governance == self.governance
            && fact.body.genesis == self.genesis
    }
}

/// Whether a stored governance is live. A workspace has at most one that is
/// `Pending` or `Active`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeState {
    /// Decided, but its first share or admission is not finalized: excluded
    /// from standing, peer export and readiness.
    Pending,
    Active,
    /// No longer this device's live governance for the workspace. Its rows
    /// stay, so old signatures remain verifiable. Nothing leaves this state.
    Retired,
}

impl ScopeState {
    pub fn is_live(self) -> bool {
        matches!(self, Self::Pending | Self::Active)
    }
}

/// The additions one decision accepted: complete, already verified by the
/// caller together with what the workspace holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    pub references: Vec<BindingReference>,
    pub facts: Vec<SignedFact>,
}

impl Batch {
    pub fn is_empty(&self) -> bool {
        self.references.is_empty() && self.facts.is_empty()
    }
}

/// One workspace's stored governance, decoded and checked against its keys.
/// Not yet verified: see the module header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredHistory {
    pub key: ScopeKey,
    pub state: ScopeState,
    pub revision: u64,
    pub genesis: SignedGenesis,
    pub references: BTreeMap<BindingEvidenceId, BindingReference>,
    pub facts: BTreeMap<FactId, SignedFact>,
}

/// One stored governance, without its rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScopeEntry {
    pub key: ScopeKey,
    pub state: ScopeState,
    pub revision: u64,
}

/// What a governance command was decided as, the first time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandOutcome {
    Accepted,
    Refused,
}

/// A command's retry identity and first result, to store with the batch it
/// produced. `request` is the digest of the exact request, so the same retry
/// id carrying another request is refused instead of answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewCommand {
    pub retry: [u8; 16],
    pub request: [u8; 32],
    pub outcome: CommandOutcome,
    /// A refusal's stable code. Never a credential, a name or content.
    pub detail: Option<String>,
}

/// A stored command result: [`NewCommand`] and the revision it was decided
/// at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandRecord {
    pub retry: [u8; 16],
    pub request: [u8; 32],
    pub outcome: CommandOutcome,
    pub revision: u64,
    pub detail: Option<String>,
}

/// An admission auth decided and the Store has not yet shown committed. It
/// answers nothing: no standing, no member, no snapshot, nothing a holder is
/// told it lacks. Identified by its Grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operation {
    /// The Grant the admission adds.
    pub grant: FactId,
    /// What the admission adds beyond what auth held when it decided: the
    /// Grant, the reference it pins, and anything else the decided set held
    /// that auth did not. Verified with what auth held before it was stored.
    pub batch: Batch,
    /// The auth run that decided it. One from an earlier run may be a
    /// decision whose Store transaction died with that run.
    pub incarnation: [u8; 16],
}

/// What a write did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Accepted {
    /// The workspace's revision after the write.
    pub revision: u64,
    /// Whether anything was added. `false` is the idempotent repeat: every
    /// row was already there with the same bytes.
    pub advanced: bool,
}

/// Why the repository refused or could not answer. A stage and a kind, never
/// a path, a key or stored bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepositoryError {
    /// No governance is stored under this key.
    UnknownScope,
    /// The workspace already has a live governance under another genesis.
    LiveGovernance,
    /// The governance is retired: it takes nothing more.
    Retired,
    /// Not governance format 3, the only one auth stores.
    UnsupportedFormat,
    /// A value does not encode, or a fact names another governance.
    Invalid,
    /// A known id arrived with different bytes. Nothing was stored.
    Conflict,
    /// The write would pass the coarse bound. Nothing was stored.
    Full,
    /// A state change the lifecycle does not have.
    Transition,
    /// Stored rows disagree with their keys or do not decode. The governance
    /// stays closed; other workspaces are unaffected.
    Corrupt,
    Storage {
        operation: &'static str,
        detail: String,
    },
}

impl fmt::Display for RepositoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownScope => f.write_str("no governance is stored for this workspace"),
            Self::LiveGovernance => {
                f.write_str("the workspace already has a live governance under another genesis")
            }
            Self::Retired => f.write_str("the governance is retired"),
            Self::UnsupportedFormat => f.write_str("only governance format 3 is stored"),
            Self::Invalid => f.write_str("the governance value does not belong here"),
            Self::Conflict => f.write_str("a stored id arrived with different bytes"),
            Self::Full => f.write_str("the governance history is full"),
            Self::Transition => f.write_str("the governance cannot change to that state"),
            Self::Corrupt => f.write_str("the stored governance does not match its keys"),
            Self::Storage { operation, detail } => {
                write!(f, "could not {operation} the auth database: {detail}")
            }
        }
    }
}

impl std::error::Error for RepositoryError {}

/// Auth's durable governance. One writer; every write is one transaction.
pub trait FactRepository {
    /// Store a governance that is not stored yet: its genesis and the first
    /// references and facts, at revision 0. `state` is `Pending` or `Active`.
    ///
    /// Repeating it with the same genesis bytes is [`Self::accept`] of
    /// `initial` and leaves the state alone. Another genesis for a workspace
    /// that has a live governance is [`RepositoryError::LiveGovernance`].
    fn install(
        &mut self,
        genesis: &SignedGenesis,
        initial: &Batch,
        state: ScopeState,
    ) -> Result<Accepted, RepositoryError>;

    /// Store one accepted batch and, with it, the command that produced it.
    /// Everything or nothing: a conflict or a full history stores no row.
    /// The revision advances by one when a reference or a fact was added,
    /// and not at all otherwise.
    fn accept(
        &mut self,
        key: &ScopeKey,
        batch: &Batch,
        command: Option<&NewCommand>,
    ) -> Result<Accepted, RepositoryError>;

    /// Replace every reference and fact stored under `key` with `batch`, in
    /// one transaction, and advance the revision by one. Everything or
    /// nothing.
    ///
    /// The one write that removes a signed value. A rejoin rebuilds this
    /// device's record from the sharer's: what this device held that no
    /// other member ever accepted must not stay among the facts later ones
    /// depend on. The caller has verified `batch` as a whole history.
    ///
    /// Every decided operation under `key` is deleted with it: one whose
    /// Grant `batch` holds is finalized by being stored, and the rest are
    /// not part of the rebuilt record.
    fn replace(&mut self, key: &ScopeKey, batch: &Batch) -> Result<Accepted, RepositoryError>;

    /// Delete everything stored under `key`: the governance row, its
    /// references, facts, commands, decided operations and untold removals,
    /// in one
    /// transaction. Nothing stored under `key` is a repeat. For a device that
    /// no longer holds any copy of the workspace: a later join then starts
    /// from the sharer's record alone.
    fn remove(&mut self, key: &ScopeKey) -> Result<(), RepositoryError>;

    /// `Pending` to `Active` or `Retired`, `Active` to `Retired`; the state
    /// it already has is a repeat. A change advances the revision by one.
    /// Retiring deletes the decided operations: a retired governance takes
    /// nothing more, so none of them can be finalized.
    fn set_state(&mut self, key: &ScopeKey, state: ScopeState)
    -> Result<Accepted, RepositoryError>;

    /// Store `operation` for the governance under `key`, in one transaction.
    /// No reference, fact or revision changes. The caller has verified what
    /// is held plus `operation.batch` as one whole history.
    ///
    /// The same Grant with the same batch is a repeat; a repeat from another
    /// run takes that run's incarnation, since it is now that run's
    /// decision. The same Grant with another batch, or under another
    /// governance, is [`RepositoryError::Conflict`]. A batch that does not
    /// hold its Grant, or holds a fact of another governance, is
    /// [`RepositoryError::Invalid`]. Answers whether a row was written.
    fn decide(&mut self, key: &ScopeKey, operation: &Operation) -> Result<bool, RepositoryError>;

    /// Store `batch` as [`Self::accept`] does, with no command, and delete
    /// the decided operations whose Grants are `settled` under `key`, in the
    /// same transaction. A Grant with no stored operation is a repeat.
    ///
    /// An operation is finalized by a batch that holds its Grant (or by a
    /// governance that already holds it), and failed by an empty batch: its
    /// Store transaction never committed.
    fn settle(
        &mut self,
        key: &ScopeKey,
        batch: &Batch,
        settled: &[FactId],
    ) -> Result<Accepted, RepositoryError>;

    /// The decided operations stored under `key`, in Grant order. Decoded
    /// and checked against their keys as [`Self::history`] checks its rows;
    /// not verified.
    fn operations(&self, key: &ScopeKey) -> Result<Vec<Operation>, RepositoryError>;

    /// Record that this device's member chose not to tell `profile` about
    /// its removal at `generation` (`Some`), or clear the choice (`None`).
    /// One choice per member; a new one replaces it. This device's choice
    /// only: nothing about it is shared. [`Self::remove`] deletes it with the
    /// governance.
    fn set_untold(
        &mut self,
        key: &ScopeKey,
        profile: ProfileId,
        generation: Option<Generation>,
    ) -> Result<(), RepositoryError>;

    /// The generation of `profile`'s removal this device chose not to tell,
    /// if it did.
    fn untold(
        &self,
        key: &ScopeKey,
        profile: ProfileId,
    ) -> Result<Option<Generation>, RepositoryError>;

    /// Every stored governance, live or retired, without its rows.
    fn scopes(&self) -> Result<Vec<ScopeEntry>, RepositoryError>;

    /// One governance's rows, or `None` if nothing is stored under `key`.
    fn history(&self, key: &ScopeKey) -> Result<Option<StoredHistory>, RepositoryError>;

    /// The first result stored for `retry`, if any.
    fn command(
        &self,
        key: &ScopeKey,
        retry: [u8; 16],
    ) -> Result<Option<CommandRecord>, RepositoryError>;
}

#[cfg(test)]
mod tests;
