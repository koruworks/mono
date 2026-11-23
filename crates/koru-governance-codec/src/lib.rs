// SPDX-License-Identifier: MPL-2.0

//! The permanent guarded Loro snapshot codec for a shared workspace's
//! governance unit, in both directions: building a unit from signed facts
//! and exporting its snapshot, and reading one back through the hostile-input
//! gate and the complete source-history audit, with the check that a unit is
//! the exact cut a bootstrap entry names.
//!
//! - [`governance`]: the governance unit's encoding, its audit, the write
//!   primitives and the read paths for received and own bytes.
//! - [`position`]: the governance cut check.
//!
//! The Loro machinery under it is generic and lives in `koru-loro-unit`: the
//! snapshot gate every received Loro document passes, the staging mechanism
//! every Loro unit uses, and the semantic position. Store's content paths use
//! that crate directly and never this one.
//!
//! **Decoding grants no authority.** A unit that decodes has the governance
//! unit's shape. Its signatures, pins and causal history are verified by the
//! neutral core (`koru_auth_core::governance::history`), which this crate
//! calls rather than copies; whether a verified fact may act now is the
//! membership model's and the host's.
//!
//! The dependency runs codec → `koru-auth-core` and codec → `koru-loro-unit`.
//! No Store, SQLite, async runtime, device, gateway or Chat crate belongs
//! here.

pub mod governance;
pub mod position;

pub use governance::{CodecError, GovernanceUnit, ReadError, Scope, open_own, open_received};
pub use position::{PositionError, check_governance_position};
