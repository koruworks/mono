// SPDX-License-Identifier: MPL-2.0

//! The one gate every bootstrap snapshot passes through, current content or
//! saved version, before any comparison and before it can become or seed a
//! live document; and the gate a collaborator's live edits pass.
//!
//! The gate itself — its bounds, the header checks, the rebuild, the
//! containment of Loro panics — is `koru_loro_unit::gate`, the generic
//! Loro unit crate's, which documents why each check exists. These are its entry points as Store calls them, with Store's
//! policy for what each refusal is to the caller:
//!
//! - [`admit_received`] and [`admit_private_backup`]: a refusal judged on the
//!   sender's bytes is the sender's, `CrdtRejected`, which the Join reports as
//!   the sharer's data being unusable;
//! - [`read_own`]: bytes this Store holds; a refusal is `CorruptState` (or a
//!   bare `VersionUnavailable` for incomplete history);
//! - [`admit_received_updates`]: a change past a bound an honest device can
//!   reach is `CrdtRejected`, anything else no honest device sends is
//!   `CorruptState`, which ends the session.

use super::*;
use koru_loro_unit::gate::{self, GateError};
use loro::LoroDoc;

pub(crate) use koru_loro_unit::gate::{Admission, Admitted, same_entries};
#[cfg(test)]
pub(crate) use koru_loro_unit::gate::{AdmittedUpdates, NON_NORMAL};

/// Bytes another device sent. Returns the rebuilt document and its export.
pub(crate) fn admit_received(bytes: &[u8]) -> Result<Admitted> {
    gate::admit_received(bytes).map_err(sender_refusal)
}

/// A private backup can contain an empty root registered by a local read.
/// That root has no operations to replay. Compare all persisted content and
/// clocks exactly, but treat an unused top-level empty root as absent.
pub(crate) fn admit_private_backup(bytes: &[u8]) -> Result<Admitted> {
    gate::admit_private_backup(bytes).map_err(sender_refusal)
}

/// Bytes this Store holds, for reading and comparing only. Never bytes another
/// device sent: those take [`admit_received`], whose rebuild is what makes a
/// document safe to keep live.
pub(crate) fn read_own(bytes: &[u8]) -> Result<LoroDoc> {
    gate::read_own(bytes).map_err(gate_error)
}

/// Updates another device sent for a document this Store trusts (`trusted`,
/// a fork the caller owns and gets back merged); see the gate's
/// `admit_received_updates` for what it checks, and how `budget` and
/// `staged` charge the work.
pub(crate) fn admit_received_updates(
    trusted: LoroDoc,
    frames: Vec<Vec<u8>>,
    budget: u64,
    staged: &mut u64,
) -> Result<Admission> {
    gate::admit_received_updates(trusted, frames, budget, staged).map_err(update_refusal)
}

/// The Store error a gate refusal is before any entry point's policy: the
/// detail of a named refusal under `CorruptState`, a bare `CorruptState` for
/// bytes Loro cannot read, a bare `VersionUnavailable` for incomplete
/// history and a bare `StorageFailed` when the gate cannot start its thread.
fn gate_error(refusal: GateError) -> Error {
    match refusal {
        GateError::Refused(detail) => Error::new(Code::CorruptState, detail),
        GateError::Undecodable => Error::bare(Code::CorruptState),
        GateError::Incomplete => Error::bare(Code::VersionUnavailable),
        GateError::NoThread => Error::bare(Code::StorageFailed),
    }
}

/// A refusal judged on the sender's bytes is the sender's: `CrdtRejected`,
/// which the Join reports as the sharer's data being unusable.
fn sender_refusal(refusal: GateError) -> Error {
    Error::new(Code::CrdtRejected, gate_error(refusal).message())
}

/// A change past these bounds is one an honest device can send (a very
/// large paste): `CrdtRejected`, a refusal. Anything else the gate refuses
/// (bytes that do not parse, a crafted header, nesting no Koru document
/// has, a Loro panic) no honest device sends: `CorruptState`, which ends
/// the session.
fn update_refusal(refusal: GateError) -> Error {
    let error = gate_error(refusal);
    if gate::honest_oversize(refusal) {
        Error::new(Code::CrdtRejected, error.message())
    } else if error.code() == Code::VersionUnavailable {
        error
    } else {
        Error::new(Code::CorruptState, error.message())
    }
}

#[cfg(test)]
mod tests;
