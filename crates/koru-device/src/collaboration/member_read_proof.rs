// SPDX-License-Identifier: MPL-2.0

//! The member read possession proof, at its old path. It is auth's now
//! ([`koru_auth_core::member_proof`]), so a membership session can use it
//! with no Store or device crate; its bytes, scopes and tests live there.
pub use koru_auth_core::member_proof::{CONTEXT_LEN, Context, DOMAIN, MESSAGE_LEN, Scope};

#[cfg(test)]
mod tests {
    use super::*;
    use koru_auth_core::governance::{Actor, FactId, Generation};
    use koru_auth_core::{BindingEvidenceId, ProfileId, WorkspaceId};

    /// The two proofs a device signs never read as each other.
    #[test]
    fn a_member_read_message_is_not_a_claim_proof() {
        let context = Context {
            workspace: WorkspaceId::parse("00000000-0000-4000-8000-00000000000a").unwrap(),
            genesis: FactId([0x11; 32]),
            actor: Actor {
                profile: ProfileId::parse("00000000-0000-4000-8000-00000000000c").unwrap(),
                device: [0x44; 16],
                binding: BindingEvidenceId([0x55; 32]),
            },
            generation: Generation::Granted(FactId([0x33; 32])),
            claimant_endpoint: [0x66; 32],
            provider_endpoint: [0x88; 32],
            scope: Scope::Bootstrap,
            nonce: [0x77; 32],
        };
        let bytes = context.message().unwrap();
        assert!(crate::collaboration::claim_proof::decode(&bytes).is_err());
    }
}
