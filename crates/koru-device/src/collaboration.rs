// SPDX-License-Identifier: MPL-2.0

//! Real signature adapter over host-owned, authenticated Profile/device evidence.
//! The host supplies historical evidence and current authority independently.
//! This adapter never enrolls a collaborator into the same-person trust graph.

use crate::{DevicePublicKey, DeviceSigningKey, SignatureBytes};
use koru_store_core::collaboration::{
    ActivationBasis, Actor, Authority, FactBody, GenesisBody, SignedFact, SignedGenesis,
};
use koru_store_core::{Code, Error, Result, WorkspaceId};

pub mod own_profile;

pub trait TrustedBindings {
    /// Retained authenticated historical key for this exact scoped incarnation.
    /// A current revocation must not erase evidence for earlier signed facts.
    fn historical_key(&self, workspace: WorkspaceId, actor: &Actor) -> Result<DevicePublicKey>;
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()>;
    /// Includes unique initial resource custody; absence of local state and
    /// root placement are explicitly insufficient to establish this authority.
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()>;
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()>;
}

pub struct Verifier<'a> {
    pub bindings: &'a dyn TrustedBindings,
}

impl Authority for Verifier<'_> {
    fn verify_history(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        message: &[u8],
        signature: &[u8],
    ) -> Result<()> {
        let bytes: [u8; 64] = signature
            .try_into()
            .map_err(|_| Error::bare(Code::Forbidden))?;
        if !self
            .bindings
            .historical_key(workspace, actor)?
            .verify_message(message, SignatureBytes::from_bytes(bytes))
        {
            return Err(Error::bare(Code::Forbidden));
        }
        Ok(())
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()> {
        self.bindings.check_current(workspace, actor)
    }
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
        self.bindings.check_activation(basis)
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.bindings.with_current(workspace, actor, effect)
    }
}

pub fn sign_genesis(
    body: GenesisBody,
    key: &DeviceSigningKey,
    authority: &dyn Authority,
) -> Result<SignedGenesis> {
    authority.check_activation(&body.basis)?;
    authority.check_current(body.basis.workspace, &body.basis.actor)?;
    let message = SignedGenesis::signing_bytes(&body)?;
    let signature = key.sign_message(&message).as_bytes().to_vec();
    authority.verify_history(
        body.basis.workspace,
        &body.basis.actor,
        &message,
        &signature,
    )?;
    Ok(SignedGenesis { body, signature })
}

pub fn sign_fact(
    body: FactBody,
    key: &DeviceSigningKey,
    authority: &dyn Authority,
) -> Result<SignedFact> {
    authority.check_current(body.workspace, &body.actor)?;
    let message = SignedFact::signing_bytes(&body)?;
    let signature = key.sign_message(&message).as_bytes().to_vec();
    authority.verify_history(body.workspace, &body.actor, &message, &signature)?;
    Ok(SignedFact { body, signature })
}

#[cfg(test)]
mod tests;
