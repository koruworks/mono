// SPDX-License-Identifier: MPL-2.0

//! Admission values a signed invitation policy names: the digest every claim
//! and result pins, and whether an invitation admits once or stays open.
//! Store's admission journal (claims, slots, results) keeps its own records
//! and re-exports these same nominal types.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Digest(pub [u8; 32]);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Mode {
    OneOff,
    Open,
}
