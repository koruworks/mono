// SPDX-License-Identifier: MPL-2.0

//! The auth worker's state: who is a member of each shared workspace, as
//! verified from that workspace's signed governance, and which Profiles this
//! device speaks for right now.
//!
//! - [`gate`]: the publication gate ([`Gate`]): a generation per workspace,
//!   closed before a change is written and opened for the committed view,
//!   which each consumer checks under its own fence and acknowledges after
//!   it drained. What "enforced" means.
//! - [`identity`]: the identity bridge's auth side ([`Identity`]). The Agent
//!   publishes which Profiles this device speaks for; auth installs the list
//!   and fences every local effect made under it. No Store is asked.
//! - [`view`]: one workspace's verified governance ([`View`]), immutable once
//!   built, and what a workspace is when it has none ([`Slot`], [`Closed`]).
//! - [`worker`]: the owner ([`AuthWorker`]). It loads every live governance
//!   from the repository at start, verifies and projects each before opening
//!   it, and afterwards replaces a view only with a candidate that verified
//!   and was committed.
//! - [`service`]: one root's auth as its sibling workers hold it ([`Auth`]):
//!   the worker behind a lock, the identity state and the gate beside it,
//!   and the writes a holder of a governance asks for: the union, a rejoin's
//!   rebuild, and forgetting a workspace this device no longer holds.
//! - [`snapshot`]: governance as the snapshot a joining device is sent, built
//!   from a view and read back into signed values, through the permanent
//!   codec.
//!
//! **The order is always verify, then store, then show.** A candidate that
//! does not verify is never written. A candidate that verified is on the disk
//! before its view replaces the old one. A write whose outcome is uncertain
//! closes that workspace until it is read back; nothing here restores an
//! earlier view on a timeout.
//!
//! **One workspace never closes another.** A governance whose rows are
//! damaged, or do not verify, is closed and reported; the others open.
//!
//! **Every start is a new [`Incarnation`].** A view carries the incarnation
//! and the revision it was built at, so nothing held from an earlier run can
//! be mistaken for current, even where a revision number repeats.
//!
//! What is deliberately not here: a thread. Auth runs on its callers'
//! threads, in short critical sections ([`service`]). Nor is admission
//! policy per writer (who may add what now, the write watermark, the Owner's
//! reserve): that stays with each write path that asks auth, today the
//! Store's. Auth enforces what makes a set a valid history.

pub mod gate;
pub mod identity;
pub mod service;
pub mod snapshot;
pub mod view;
pub mod worker;

pub use gate::Gate;
pub use identity::Identity;
pub use service::{Auth, LocalStanding, Member, Missing, Offer};
pub use view::{Closed, Incarnation, Slot, Standing, View};
pub use worker::{AuthWorker, Committed, Refusal};
