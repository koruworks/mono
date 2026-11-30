// SPDX-License-Identifier: MPL-2.0

//! The governance ledger: who decides a shared workspace's membership when
//! it is not the Store.
//!
//! Auth owns each shared workspace's signed governance (identity-access).
//! The Store still keeps a governance unit in the workspace database, but as
//! **its installed copy of what the ledger holds**: every content, manifest
//! and attachment commit compares that copy's position in its own
//! transaction, which is how a membership change and an edit stay ordered
//! with no lock spanning two databases.
//!
//! The copy changes in exactly two ways, and the ledger decides both:
//!
//! - **A write.** Every Store transaction that adds to the copy (a signed
//!   fact, an admission's Grant, a rejoin's merged record, a first share's
//!   genesis) asks the ledger last, after every one of its own preconditions
//!   has passed and immediately before it commits
//!   ([`GovernanceLedger::accept`], [`GovernanceLedger::admit`],
//!   [`GovernanceLedger::begin`], [`GovernanceLedger::rebuild`]). A refusal
//!   there writes nothing. The ledger's acceptance is durable when it
//!   returns, so the order is always ledger first, copy second.
//!
//!   An admission is the one write the ledger holds apart until the copy
//!   shows it committed: its transaction also records the admission's
//!   result, and a member the ledger held without that result (the process
//!   stopped between the two) would be copied into the Store by the next
//!   reconciliation. So the ledger decides the Grant, answers nothing from
//!   it, and takes it when a reconciliation offers it; one a crash left
//!   behind is dropped when the committed copy shows it never landed.
//! - **A reconciliation.** Every time the copy is loaded it is offered to
//!   the ledger ([`GovernanceLedger::reconcile`]). A governance is a set of
//!   signed values that only grows, so the two converge on their union: the
//!   ledger takes what the copy holds that it lacks (a workspace this device
//!   just joined, or shared before auth existed), and answers what it holds
//!   that the copy lacks (a write the ledger accepted whose Store commit
//!   never landed), which the Store then adds to the copy.
//!
//! **A copy that is deleted is forgotten.** Before the Store purges a
//! workspace it tells the ledger ([`GovernanceLedger::forget`]). Otherwise a
//! later join of the same workspace would be handed back facts only the old
//! copy held.
//!
//! **Format 3 only.** A governance of format 1 or 2 carries no pins and
//! verifies through the host; the ledger does not hold those, no production
//! path creates them any more, and they stay the Store's alone.
//!
//! With no ledger installed (the Store's own tests, a Store composed without
//! auth) the Store decides alone, as it did before.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::{BindingEvidenceId, FactId, Governance, SignedFact, SignedGenesis};
use crate::errors::Result;
use crate::profile_units::binding::BindingReference;

/// A governance as values: what a unit holds beside its genesis.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Held {
    pub references: BTreeMap<BindingEvidenceId, BindingReference>,
    pub facts: BTreeMap<FactId, SignedFact>,
}

// Members' names are in the facts: not diagnostic output.
impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Held")
            .field("references", &self.references.len())
            .field("facts", &self.facts.len())
            .finish()
    }
}

/// What the ledger holds that an offered set lacks.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Missing {
    pub references: Vec<BindingReference>,
    pub facts: Vec<SignedFact>,
}

impl std::fmt::Debug for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Missing")
            .field("references", &self.references.len())
            .field("facts", &self.facts.len())
            .finish()
    }
}

impl Missing {
    pub fn is_empty(&self) -> bool {
        self.references.is_empty() && self.facts.is_empty()
    }
}

/// The owner of shared workspaces' governance. Implementations are durable
/// before they return `Ok`, never call back into the Store, and never wait
/// on a network.
pub trait GovernanceLedger: Send + Sync {
    /// A first share is about to commit `genesis` with `held`. The ledger
    /// stores it as not yet finalized; it becomes current when the committed
    /// copy is next reconciled.
    fn begin(&self, genesis: &SignedGenesis, held: &Held) -> Result<()>;

    /// The governance of `genesis` is about to become `held`. After `Ok`
    /// the ledger holds at least `held`.
    fn accept(&self, genesis: &SignedGenesis, held: &Held) -> Result<()>;

    /// An admission is about to commit `held`, which holds its Grant
    /// `grant`. After `Ok` the ledger has decided it, durably, and answers
    /// nothing from it yet: it holds `held` once the committed copy, offered
    /// by a later reconciliation, shows the Grant. If the Store's commit
    /// never lands, the decision is dropped by the first reconciliation
    /// after a restart.
    fn admit(&self, genesis: &SignedGenesis, held: &Held, grant: FactId) -> Result<()>;

    /// A rejoin is about to replace the copy of `genesis`'s governance with
    /// exactly `held`, which may lack what only this device held (a rejoin
    /// rebuilds the record from the sharer's). After `Ok` the ledger holds
    /// exactly `held`.
    fn rebuild(&self, genesis: &SignedGenesis, held: &Held) -> Result<()>;

    /// This device is about to delete its copy of `workspace` for good.
    /// After `Ok` the ledger holds nothing for it, so a later join starts
    /// from the sharer's record alone. Nothing held is a repeat.
    fn forget(&self, workspace: crate::WorkspaceId) -> Result<()>;

    /// The Store's committed copy of `genesis`'s governance holds `held`.
    /// After `Ok` the ledger holds at least `held`, as a finalized
    /// governance; the answer is what it holds beyond that.
    fn reconcile(&self, genesis: &SignedGenesis, held: &Held) -> Result<Missing>;

    /// Record (`Some`) or clear (`None`) that this device's member chose not
    /// to tell `profile` about its removal from `workspace` at that
    /// generation. The ledger keeps the choice, so whoever tells removed
    /// members (the ledger's own membership session) honours it with no
    /// Store running.
    fn set_untold(
        &self,
        workspace: crate::WorkspaceId,
        profile: crate::ProfileId,
        generation: Option<super::Generation>,
    ) -> Result<()>;

    /// The generation of `profile`'s removal from `workspace` this device
    /// chose not to tell, if it did.
    fn untold(
        &self,
        workspace: crate::WorkspaceId,
        profile: crate::ProfileId,
    ) -> Result<Option<super::Generation>>;
}

/// The ledger's decision on one candidate, asked at most once per commit.
/// Empty when no ledger is installed or the candidate is not the ledger's.
pub(crate) struct Decision {
    ask: Option<(Arc<dyn GovernanceLedger>, SignedGenesis, Held)>,
    kind: Kind,
    asked: std::cell::Cell<bool>,
}

/// Which of the ledger's writes a candidate is.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// An addition to a governance the ledger holds.
    Addition,
    /// An admission adding the Grant it names: decided, and shown only once
    /// the committed copy holds it.
    Admission(FactId),
    /// A first share's new governance.
    FirstShare,
    /// A rejoin's rebuilt record.
    Rebuild,
}

impl Decision {
    pub(crate) fn of(
        ledger: Option<&Arc<dyn GovernanceLedger>>,
        candidate: &Governance,
        kind: Kind,
    ) -> Result<Self> {
        let ask = match ledger {
            Some(ledger) if candidate.is_pinned() => {
                Some((ledger.clone(), candidate.genesis()?, candidate.held()?))
            }
            _ => None,
        };
        Ok(Self {
            ask,
            kind,
            asked: std::cell::Cell::new(false),
        })
    }

    /// No question to ask: the candidate is not the ledger's.
    pub(crate) fn none() -> Self {
        Self {
            ask: None,
            kind: Kind::Addition,
            asked: std::cell::Cell::new(false),
        }
    }

    /// Ask the ledger. Called inside the Store's transaction, last.
    pub(crate) fn run(&self) -> Result<()> {
        let Some((ledger, genesis, held)) = &self.ask else {
            return Ok(());
        };
        match self.kind {
            Kind::Addition => ledger.accept(genesis, held)?,
            Kind::Admission(grant) => ledger.admit(genesis, held, grant)?,
            Kind::FirstShare => ledger.begin(genesis, held)?,
            Kind::Rebuild => ledger.rebuild(genesis, held)?,
        }
        self.asked.set(true);
        Ok(())
    }

    /// Whether the ledger accepted: if the Store's commit then failed, the
    /// ledger is ahead of the copy until the next load reconciles them.
    pub(crate) fn accepted(&self) -> bool {
        self.asked.get()
    }
}

impl Governance {
    /// What this unit holds, as values.
    pub fn held(&self) -> Result<Held> {
        Ok(Held {
            references: self.references()?,
            facts: self.facts()?,
        })
    }
}
