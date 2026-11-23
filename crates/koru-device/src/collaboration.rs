// SPDX-License-Identifier: MPL-2.0

//! Real signature adapter over host-owned, authenticated Profile/device evidence.
//! The host supplies historical evidence and current authority independently.
//! This adapter never enrolls a collaborator into the same-person trust graph.

use crate::{DevicePublicKey, DeviceSigningKey, SignatureBytes};
use koru_auth_core::WorkspaceId;
use koru_auth_core::governance::{
    ActivationBasis, Actor, FactBody, GenesisBody, SignedFact, SignedGenesis,
};
// The adapter implements Store's host port, whose activation evidence and
// errors are Store's.
use koru_store_core::collaboration::{ActivationEvidence, Authority};
use koru_store_core::{Code, Error, Result};

pub mod claim_proof;
pub mod member_read_proof;
pub mod own_profile;

pub trait TrustedBindings {
    /// Retained authenticated historical key for this exact scoped incarnation.
    /// A current revocation must not erase evidence for earlier signed facts.
    fn historical_key(&self, workspace: WorkspaceId, actor: &Actor) -> Result<DevicePublicKey>;
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()>;
    /// Includes unique initial resource custody; absence of local state and
    /// root placement are explicitly insufficient to establish this authority.
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()>;
    /// `check_activation` with what the Store read about the workspace: its
    /// creation seal and current placement (`Authority::check_sealed_activation`).
    /// The default ignores it; bindings that decide on it override.
    fn check_sealed_activation(
        &self,
        basis: &ActivationBasis,
        _evidence: &ActivationEvidence,
    ) -> Result<()> {
        self.check_activation(basis)
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()>;
}

/// Borrowing adapter, for callers that hold the bindings themselves.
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
        verify_history(self.bindings, workspace, actor, message, signature)
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()> {
        self.bindings.check_current(workspace, actor)
    }
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
        self.bindings.check_activation(basis)
    }
    fn check_sealed_activation(
        &self,
        basis: &ActivationBasis,
        evidence: &ActivationEvidence,
    ) -> Result<()> {
        self.bindings.check_sealed_activation(basis, evidence)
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

/// Owning adapter, for a host that installs the authority once and shares it
/// (`Arc<dyn Authority + Send + Sync>`): [`Verifier`] borrows, so it cannot be
/// stored. Same logic, through the same private function.
pub struct Verified<B: TrustedBindings + Send + Sync>(pub std::sync::Arc<B>);

impl<B: TrustedBindings + Send + Sync> Authority for Verified<B> {
    fn verify_history(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        message: &[u8],
        signature: &[u8],
    ) -> Result<()> {
        verify_history(self.0.as_ref(), workspace, actor, message, signature)
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()> {
        self.0.check_current(workspace, actor)
    }
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
        self.0.check_activation(basis)
    }
    fn check_sealed_activation(
        &self,
        basis: &ActivationBasis,
        evidence: &ActivationEvidence,
    ) -> Result<()> {
        self.0.check_sealed_activation(basis, evidence)
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.0.with_current(workspace, actor, effect)
    }
}

/// The one Ed25519 check both adapters run: the retained historical key for
/// this exact actor must verify these exact bytes. A malformed signature, an
/// unknown actor and a wrong key all refuse alike.
fn verify_history(
    bindings: &dyn TrustedBindings,
    workspace: WorkspaceId,
    actor: &Actor,
    message: &[u8],
    signature: &[u8],
) -> Result<()> {
    let bytes: [u8; 64] = signature
        .try_into()
        .map_err(|_| Error::bare(Code::Forbidden))?;
    if !bindings
        .historical_key(workspace, actor)?
        .verify_message(message, SignatureBytes::from_bytes(bytes))
    {
        return Err(Error::bare(Code::Forbidden));
    }
    Ok(())
}

/// Sign a genesis in-process, asking the **unsealed** activation question
/// (`check_activation`). The host's production policy refuses every
/// activation without the evidence the Store reads, so this refuses under it;
/// it serves authorities that never needed evidence. A host that has the
/// evidence uses [`sign_sealed_genesis`]; the Store obtains production
/// signatures from the Agent, which also asks the sealed question first.
pub fn sign_genesis(
    body: GenesisBody,
    key: &DeviceSigningKey,
    authority: &dyn Authority,
) -> Result<SignedGenesis> {
    authority.check_activation(&body.basis)?;
    sign_checked_genesis(body, key, authority)
}

/// Sign a genesis in-process, asking the **sealed** activation question with
/// what the Store read about the workspace (its creation seal and current
/// placement): the form the production policy can answer yes to, for a
/// workspace this device sealed and placed in the acting Profile.
pub fn sign_sealed_genesis(
    body: GenesisBody,
    evidence: &ActivationEvidence,
    key: &DeviceSigningKey,
    authority: &dyn Authority,
) -> Result<SignedGenesis> {
    authority.check_sealed_activation(&body.basis, evidence)?;
    sign_checked_genesis(body, key, authority)
}

fn sign_checked_genesis(
    body: GenesisBody,
    key: &DeviceSigningKey,
    authority: &dyn Authority,
) -> Result<SignedGenesis> {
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
