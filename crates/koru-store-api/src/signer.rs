// SPDX-License-Identifier: MPL-2.0

//! Membership-record signatures from this device's identity key, which the
//! Store never holds (collaboration W2).
//!
//! [`RecordSigner`] is the port: the host installs it once
//! ([`AppState::set_record_signer`]), and on a supervised desktop it reaches
//! the Agent over the private bridge, whose signer decides what it signs.
//! Later slices do not call it directly; they call the three operations on
//! [`AppState`], each of which
//!
//! 1. checks, under the Store mutex and without waiting on anything, that the
//!    local authority would let this actor do it now — for a genesis, the
//!    **sealed** activation question with the evidence the Store reads from
//!    its own catalog (the creation seal and current placement), so it can
//!    succeed under the production policy and refuses for every workspace
//!    this device may not activate;
//! 2. releases the mutex and waits for the device, bounded by the port, on
//!    the caller's task: never on a Store worker turn, never inside the
//!    authority fence;
//! 3. verifies the signature with the installed authority's historical check
//!    before handing it out.
//!
//! **Nothing here commits.** The commit that uses a signature re-checks
//! authority inside the fence with evidence read again (the activation path
//! reads the seal and placement again at commit), so a move, a revocation or
//! a withdrawn binding during the wait refuses there.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use koru_store_core::admission::Request as AdmissionRequest;
use koru_store_core::collaboration::{Actor, FactBody, GenesisBody, SignedFact, SignedGenesis};
use koru_store_core::{Code, Error, WorkspaceId};

use crate::state::AppState;

/// What a signature is for. Each has exactly one signing input:
/// `SignedGenesis::signing_bytes`, `SignedFact::signing_bytes`, and the
/// admission request's canonical bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigningPurpose {
    Genesis,
    Fact,
    ClaimProof,
}

/// Why the device did not sign. Mirrors the bridge's closed tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigningRefusal {
    Unavailable,
    Busy,
    TooLarge,
    UnknownPurpose,
    Malformed,
    WrongPurpose,
    ActorMismatch,
    NotThisDevice,
    NotAnchored,
    BindingMismatch,
}

/// How a request for a signature failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SigningError {
    /// The Store's own check refused before anything was sent (the actor is
    /// not current, the activation is not permitted, the input does not
    /// encode), or the returned signature did not verify (`Forbidden`).
    Store(Error),
    /// No signer is installed: an unsupervised or standalone composition.
    NotInstalled,
    /// The device decided not to sign.
    Refused(SigningRefusal),
    /// The port's own bound on requests in flight is full.
    Busy,
    /// No answer within the port's deadline.
    TimedOut,
    /// The connection to the device closed, or closed while waiting.
    Closed,
    /// The port could not carry the request or its answer.
    Unavailable,
}

impl From<Error> for SigningError {
    fn from(error: Error) -> Self {
        Self::Store(error)
    }
}

pub type SignerFuture<'a> =
    Pin<Box<dyn Future<Output = Result<[u8; 64], SigningError>> + Send + 'a>>;

/// The device's signer. Implemented by host composition over the supervised
/// Agent bridge. Implementations bound their own wait and their own number of
/// requests in flight; dropping the future cancels the request and frees its
/// place. No method may run under the Store mutex or the authority fence.
pub trait RecordSigner: Send + Sync {
    fn sign(&self, purpose: SigningPurpose, actor: Actor, message: Vec<u8>) -> SignerFuture<'_>;
}

/// The checked inputs of one signing request, captured under the Store mutex.
struct Prepared {
    signer: Arc<dyn RecordSigner>,
    authority: Arc<dyn koru_store_core::collaboration::Authority + Send + Sync>,
}

impl AppState {
    /// Install the device's signer, once, before anything is served. Returns
    /// whether it was taken.
    pub fn set_record_signer(&self, signer: Arc<dyn RecordSigner>) -> bool {
        self.record_signer.set(signer).is_ok()
    }

    pub fn record_signer(&self) -> Option<Arc<dyn RecordSigner>> {
        self.record_signer.get().cloned()
    }

    fn signing_inputs(&self) -> Result<Prepared, SigningError> {
        let signer = self.record_signer().ok_or(SigningError::NotInstalled)?;
        let authority = self
            .collaboration_authority()
            .ok_or_else(|| SigningError::Store(Error::bare(Code::Forbidden)))?;
        Ok(Prepared { signer, authority })
    }

    /// This device's signature over `body`'s genesis signing input. Asks the
    /// sealed activation question with the seal and placement the Store reads
    /// now; the commit (`commit_sealed_activation`, `activate_shared_workspace`)
    /// reads them again inside the fence.
    pub async fn sign_genesis(&self, body: GenesisBody) -> Result<SignedGenesis, SigningError> {
        let prepared = self.signing_inputs()?;
        let message = SignedGenesis::signing_bytes(&body)?;
        {
            let store = self
                .store
                .lock()
                .map_err(|_| SigningError::Store(Error::bare(Code::Internal)))?;
            let evidence = store.workspace_activation_evidence(body.basis.workspace)?;
            drop(store);
            prepared
                .authority
                .check_sealed_activation(&body.basis, &evidence)?;
            prepared
                .authority
                .check_current(body.basis.workspace, &body.basis.actor)?;
        }
        let signature = Self::obtain(
            &prepared,
            SigningPurpose::Genesis,
            body.basis.workspace,
            &body.basis.actor,
            message,
        )
        .await?;
        Ok(SignedGenesis { body, signature })
    }

    /// This device's signature over `body`'s fact signing input, for a
    /// current actor. The commit (`apply_governance_fact`) re-checks inside
    /// the fence.
    pub async fn sign_fact(&self, body: FactBody) -> Result<SignedFact, SigningError> {
        let prepared = self.signing_inputs()?;
        let message = SignedFact::signing_bytes(&body)?;
        prepared
            .authority
            .check_current(body.workspace, &body.actor)?;
        let signature = Self::obtain(
            &prepared,
            SigningPurpose::Fact,
            body.workspace,
            &body.actor,
            message,
        )
        .await?;
        Ok(SignedFact { body, signature })
    }

    /// This device's claim proof for `request`: its signature over the
    /// request's canonical bytes, made as `actor`, whose Profile must be the
    /// claimant and who must be current here. `workspace` is the request's
    /// Workspace target; a Conversation target is refused.
    pub async fn sign_claim_proof(
        &self,
        request: &AdmissionRequest,
        actor: &Actor,
    ) -> Result<Vec<u8>, SigningError> {
        let koru_store_core::admission::Target::Workspace(workspace) = request.invitation.target
        else {
            return Err(SigningError::Store(Error::bare(Code::InvalidRequest)));
        };
        if request.claimant != actor.profile {
            return Err(SigningError::Store(Error::bare(Code::Forbidden)));
        }
        let prepared = self.signing_inputs()?;
        prepared.authority.check_current(workspace, actor)?;
        Self::obtain(
            &prepared,
            SigningPurpose::ClaimProof,
            workspace,
            actor,
            request.canonical(),
        )
        .await
    }

    /// The wait, outside every lock, then the historical check.
    async fn obtain(
        prepared: &Prepared,
        purpose: SigningPurpose,
        workspace: WorkspaceId,
        actor: &Actor,
        message: Vec<u8>,
    ) -> Result<Vec<u8>, SigningError> {
        let signature = prepared
            .signer
            .sign(purpose, actor.clone(), message.clone())
            .await?;
        prepared
            .authority
            .verify_history(workspace, actor, &message, &signature)?;
        Ok(signature.to_vec())
    }
}
