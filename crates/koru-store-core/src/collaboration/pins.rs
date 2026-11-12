// SPDX-License-Identifier: MPL-2.0

//! Governance format 3's pins: whose signatures a shared workspace believes.
//!
//! The genesis pins the Owner's binding evidence id (its activating actor's
//! `binding`), and every Grant pins the admitted member's. The pin of the
//! membership generation a fact names is the only binding that fact may be
//! signed under, and the unit's reference map holds the reference each pin
//! names, so any device holding the unit verifies the fact from the unit
//! alone. A second reference for the same Profile — another device, or an
//! account the hosted service attached to a squatted ProfileId — is not the
//! pin, so it never acts as that member; only a Grant the membership model
//! applies can open a generation under another pin.
//!
//! **Which references can be a pin, for now: a zero-edge device chain only**,
//! "this device is the Profile's origin". It is checked exactly as
//! `koru_device::collaboration::own_profile::verify_origin` checks it under a
//! root built from the pinned reference itself: the reference names its own
//! actor as the anchor, so pinning it is trusting that origin. That check
//! lives here rather than in `koru-device` because `koru-device` depends on
//! this crate, and history must verify from the unit with no host in the loop.
//! A device chain with edges and an account-vouched reference refuse
//! ([`PinError::LinkedDevice`], [`PinError::AccountVouched`]): another
//! person's device cannot check the signed records a chain names (the
//! reference holds only their ids), and nothing can yet end an origin device
//! (Q45) or record an account's withdrawal. The pin itself names only an
//! evidence id and the reference says its own kind, so admitting those kinds
//! later changes [`check_pin_reference`] and adds the evidence, not the
//! format; see the crate report for what that later slice must add.

use super::*;
use crate::profile_units::binding::{BindingBasis, BindingReference};

/// Why a reference cannot be a pin, or a signature does not count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinError {
    /// A device chain with edges: its signed relationship and grant records
    /// are not in the reference, so another person's device cannot check it.
    LinkedDevice,
    /// An account-vouched reference: nothing records the account's
    /// withdrawal yet, so a membership cannot rest on it.
    AccountVouched,
    /// The reference speaks for another Profile than the member it pins.
    ProfileMismatch,
    /// The reference's device is not the actor's device.
    DeviceMismatch,
    /// The reference offered is not the one the pin names (its blake3 id
    /// differs).
    EvidenceMismatch,
    /// The actor's binding is not the pin of the membership generation the
    /// fact names.
    NotThePin,
    /// The pin names no reference in the unit's map.
    MissingReference,
    /// The fact names a generation that is not a Grant in this unit for its
    /// actor's Profile, or `Initial` for anyone but the Owner.
    UnknownGeneration,
    /// A format 3 Grant without a pin.
    PinRequired,
    /// A reference offered with a fact that pins nothing, or a map entry that
    /// no fact pins.
    Unpinned,
    /// The pinned reference's key did not sign these bytes.
    Signature,
    /// A Grant whose target is the genesis Owner's Profile: the membership
    /// model never applies one, so it can only be a pin for a squatter.
    OwnerTarget,
    /// The Grant of the generation a fact names is not in that fact's causal
    /// past: its signer could not have held that generation when signing.
    GenerationNotInPast,
}

impl std::fmt::Display for PinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::LinkedDevice => {
                "a linked device's binding cannot be a membership pin: its records are not carried"
            }
            Self::AccountVouched => {
                "an account-vouched binding cannot be a membership pin until withdrawals are recorded"
            }
            Self::ProfileMismatch => "the binding speaks for another Profile",
            Self::DeviceMismatch => "the binding names another device than the actor",
            Self::EvidenceMismatch => "the binding is not the one the pin names",
            Self::NotThePin => "the actor's binding is not the pin of its membership",
            Self::MissingReference => "the pinned binding is not in the governance unit",
            Self::UnknownGeneration => "the fact names a membership generation this unit lacks",
            Self::PinRequired => "a format 3 Grant must pin the admitted member's binding",
            Self::Unpinned => "a binding reference that no fact pins",
            Self::Signature => "the pinned binding's key did not sign this",
            Self::OwnerTarget => "a Grant names the workspace's Owner",
            Self::GenerationNotInPast => {
                "the Grant of the generation a fact names is not in its causal past"
            }
        })
    }
}

impl std::error::Error for PinError {}

/// To a Store caller every pin refusal is a refusal; the detail keeps which.
impl From<PinError> for Error {
    fn from(error: PinError) -> Self {
        Error::new(Code::Forbidden, error.to_string())
    }
}

/// What a membership rests on, as the reference says of itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinKind {
    /// A zero-edge device chain: the device is the Profile's origin. The only
    /// kind a pin can be today.
    Origin,
    /// A device chain with edges. Not admitted yet.
    LinkedDevice,
    /// The Koru account's statement. Not admitted yet.
    Account,
}

impl PinKind {
    pub fn of(reference: &BindingReference) -> Self {
        match reference.basis() {
            BindingBasis::DeviceChain { path, .. } if path.is_empty() => Self::Origin,
            BindingBasis::DeviceChain { .. } => Self::LinkedDevice,
            BindingBasis::AccountVouched { .. } => Self::Account,
        }
    }
}

/// Whether `reference` may be a membership pin. Today exactly a zero-edge
/// device chain, whose anchor the codec already requires to be its actor.
pub fn check_pin_reference(reference: &BindingReference) -> std::result::Result<(), PinError> {
    match reference.basis() {
        // The codec already refuses a zero-edge chain whose anchor is not its
        // actor; repeated here as `verify_origin` repeats it.
        BindingBasis::DeviceChain { anchor, path }
            if path.is_empty() && *anchor == reference.actor() =>
        {
            Ok(())
        }
        BindingBasis::DeviceChain { .. } => Err(PinError::LinkedDevice),
        BindingBasis::AccountVouched { .. } => Err(PinError::AccountVouched),
    }
}

/// `reference` is exactly `actor`'s binding and can be a pin: its id is the
/// actor's `binding`, it speaks for the actor's Profile and names the actor's
/// device. What activation checks of the Owner's reference, and admission of
/// the claimant's.
pub fn check_actor_reference(
    reference: &BindingReference,
    actor: &Actor,
) -> std::result::Result<(), PinError> {
    check_offered(reference, actor.profile, actor.binding)?;
    if reference.actor().device != actor.device {
        return Err(PinError::DeviceMismatch);
    }
    Ok(())
}

/// A reference offered to be pinned for `profile` under evidence id `pin`.
pub(super) fn check_offered(
    reference: &BindingReference,
    profile: ProfileId,
    pin: BindingEvidenceId,
) -> std::result::Result<(), PinError> {
    check_pin_reference(reference)?;
    if reference.profile() != profile {
        return Err(PinError::ProfileMismatch);
    }
    if reference.id().map_err(|_| PinError::EvidenceMismatch)? != pin {
        return Err(PinError::EvidenceMismatch);
    }
    Ok(())
}

/// The pin of the membership generation `generation` for `profile`: the
/// genesis pin for the Owner's initial generation, otherwise the pin on the
/// Grant that opened it. Structural only: whether the Profile really holds
/// that generation at the fact's causal basis is the membership model's
/// question, and a fact naming a generation it does not hold is refused there.
pub(super) fn pin_of(
    genesis: &SignedGenesis,
    facts: &BTreeMap<FactId, SignedFact>,
    profile: ProfileId,
    generation: Generation,
) -> std::result::Result<BindingEvidenceId, PinError> {
    match generation {
        Generation::Initial if profile == genesis.body.basis.actor.profile => {
            Ok(genesis.body.basis.actor.binding)
        }
        Generation::Initial => Err(PinError::UnknownGeneration),
        Generation::Granted(id) => match facts.get(&id).map(|fact| &fact.body.action) {
            Some(Action::Grant {
                target,
                pin: Some(pin),
                ..
            }) if *target == profile => Ok(*pin),
            _ => Err(PinError::UnknownGeneration),
        },
    }
}

/// `actor` signed `message` under the pin `pin`, by the reference the map
/// holds for it. Ed25519 in its strict form: a weak or non-canonical key or
/// signature refuses.
pub(super) fn verify_pinned(
    references: &BTreeMap<BindingEvidenceId, BindingReference>,
    actor: &Actor,
    pin: BindingEvidenceId,
    message: &[u8],
    signature: &[u8],
) -> std::result::Result<(), PinError> {
    if actor.binding != pin {
        return Err(PinError::NotThePin);
    }
    let reference = references.get(&pin).ok_or(PinError::MissingReference)?;
    check_pin_reference(reference)?;
    if reference.profile() != actor.profile {
        return Err(PinError::ProfileMismatch);
    }
    if reference.actor().device != actor.device {
        return Err(PinError::DeviceMismatch);
    }
    let key = ed25519_dalek::VerifyingKey::from_bytes(&reference.actor().public_key)
        .map_err(|_| PinError::Signature)?;
    let signature: [u8; 64] = signature.try_into().map_err(|_| PinError::Signature)?;
    key.verify_strict(message, &ed25519_dalek::Signature::from_bytes(&signature))
        .map_err(|_| PinError::Signature)
}
