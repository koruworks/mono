// SPDX-License-Identifier: MPL-2.0

//! The Store's membership-record signer over the supervised Agent bridge
//! (collaboration W2). Trusted composition only, never installed by an HTTP
//! caller. The Link bounds the wait and the requests in flight; the Agent
//! decides what it signs; the Store verifies what comes back.
use koru_network_bridge::wire::Link;
use koru_network_bridge::wire::signer::{Purpose, Refusal, SignError};
use koru_store_api::signer::{
    RecordSigner, SignerFuture, SigningError, SigningPurpose, SigningRefusal,
};
use koru_store_core::collaboration::Actor;

pub(super) struct BridgeSigner(pub(super) Link);

impl RecordSigner for BridgeSigner {
    fn sign(&self, purpose: SigningPurpose, actor: Actor, input: Vec<u8>) -> SignerFuture<'_> {
        Box::pin(async move {
            let purpose = match purpose {
                SigningPurpose::Genesis => Purpose::Genesis,
                SigningPurpose::Fact => Purpose::Fact,
                SigningPurpose::ClaimProof => Purpose::ClaimProof,
                SigningPurpose::MemberReadProof => Purpose::MemberReadProof,
            };
            self.0
                .sign_record(purpose, &actor, &input)
                .await
                .map_err(error)
        })
    }
}

fn error(error: SignError) -> SigningError {
    match error {
        SignError::Refused(refusal) => SigningError::Refused(match refusal {
            Refusal::Unavailable => SigningRefusal::Unavailable,
            Refusal::Busy => SigningRefusal::Busy,
            Refusal::TooLarge => SigningRefusal::TooLarge,
            Refusal::UnknownPurpose => SigningRefusal::UnknownPurpose,
            Refusal::Malformed => SigningRefusal::Malformed,
            Refusal::WrongPurpose => SigningRefusal::WrongPurpose,
            Refusal::ActorMismatch => SigningRefusal::ActorMismatch,
            Refusal::NotThisDevice => SigningRefusal::NotThisDevice,
            Refusal::NotAnchored => SigningRefusal::NotAnchored,
            Refusal::BindingMismatch => SigningRefusal::BindingMismatch,
            Refusal::NotSealedHere => SigningRefusal::NotSealedHere,
        }),
        SignError::Busy => SigningError::Busy,
        SignError::TimedOut => SigningError::TimedOut,
        SignError::Closed => SigningError::Closed,
        SignError::Unavailable => SigningError::Unavailable,
    }
}

#[cfg(test)]
mod tests;
