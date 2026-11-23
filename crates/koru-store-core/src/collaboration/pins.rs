// SPDX-License-Identifier: MPL-2.0

//! Governance format 3's pins are the neutral core's
//! (`koru_auth_core::governance::pins`, which documents which references can
//! be a pin and why); the zero-edge origin check they rest on is
//! `koru_auth_core::origin`, the one implementation `koru-device`'s
//! own-Profile resolver uses too. This module keeps their existing Store
//! paths and Store's error for a pin refusal.

use super::*;

pub use koru_auth_core::governance::pins::{
    PinError, PinKind, check_actor_reference, check_offered, check_pin_reference,
};

/// To a Store caller every pin refusal is a refusal; the detail keeps which.
impl From<PinError> for Error {
    fn from(error: PinError) -> Self {
        Error::new(Code::Forbidden, error.to_string())
    }
}
