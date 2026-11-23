// SPDX-License-Identifier: MPL-2.0

//! Membership-record signatures from this device's identity key, which the
//! Store never holds (collaboration W2).
//!
//! [`RecordSigner`] is the port: the host installs it once
//! ([`AppState::set_record_signer`]), and on a supervised desktop it reaches
//! the Agent over the private bridge, whose signer decides what it signs.
//! Later slices do not call it directly; they call the operations on
//! [`AppState`], each of which
//!
//! 1. checks, without waiting on anything, that the Store would let this
//!    actor do it now: for a genesis, the **sealed** activation question with
//!    the evidence the Store reads from its own catalog (the creation seal
//!    and current placement); for a fact or a Grant, that the Store's own
//!    apply checks pass on the unsigned candidate
//!    (`Store::check_governance_candidate`: everything
//!    `apply_governance_fact` checks except the signature); for a claim
//!    proof, that the actor is current here;
//! 2. waits for the device, bounded by the port, on the caller's task, holding
//!    no lock: never on a Store worker turn, never inside the authority fence;
//! 3. verifies the signature with the installed authority before handing it
//!    out, and for a claim proof checks the actor is still current.
//!
//! **A fact signature never leaves this Store before its commit succeeds.**
//! `sign_and_commit_fact` and `sign_and_commit_grant` own both steps. The commit re-checks authority
//! inside the fence with evidence read again (the activation path reads the
//! seal and placement again; `apply_governance_fact` and
//! `apply_governance_grant` verify the unit and replay the projection),
//! so a move, a revocation, a withdrawn binding or a governance change during
//! the wait refuses there — and a signature whose commit refused is valid
//! bytes that no other replica should ever see. A claim proof has no local
//! commit: it leaves the Store by design, which is why its actor is checked
//! again after the wait, and why it is bound to one inviter and one session.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use koru_device::collaboration::claim_proof;
use koru_store_core::admission::{Request as AdmissionRequest, Target};
use koru_store_core::collaboration::{
    Actor, Authority, FactBody, GenesisBody, SignedFact, SignedGenesis,
};
use koru_store_core::profile_units::binding::BindingReference;
use koru_store_core::{Code, Error, Timestamp, WorkspaceId};

use crate::state::AppState;
mod adoption;

/// What a signature is for. Each has exactly one signing input:
/// `SignedGenesis::signing_bytes`, `SignedFact::signing_bytes`, and the
/// claim-proof message `koru_device::collaboration::claim_proof::message`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigningPurpose {
    Genesis,
    Fact,
    ClaimProof,
    MemberReadProof,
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
    NotSealedHere,
}

/// How a request for a signature failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SigningError {
    /// The Store's own check refused before anything was sent (the actor is
    /// not current, the activation is not permitted, the fact would not
    /// apply, the input does not encode), or afterwards (the signature did
    /// not verify, the claimant is no longer current).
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

/// A governance value that does not encode is the Store's refusal, with the
/// code and detail the Store maps it to.
impl From<koru_store_core::collaboration::GovernanceError> for SigningError {
    fn from(error: koru_store_core::collaboration::GovernanceError) -> Self {
        Self::Store(error.into())
    }
}

pub type SignerFuture<'a> =
    Pin<Box<dyn Future<Output = Result<[u8; 64], SigningError>> + Send + 'a>>;

/// The device's signer. Implemented by host composition over the supervised
/// Agent bridge. Implementations bound their own wait and their own number of
/// requests in flight; dropping the future cancels the request and frees its
/// place. No method may run under the Store mutex or the authority fence.
///
/// `input` is the purpose's input as the device expects it: the signed bytes
/// for a genesis or a fact; for a claim proof the admission request's
/// canonical bytes, the inviter's endpoint id (32 bytes) and the session
/// binding (32 bytes), from which the device builds what it signs.
pub trait RecordSigner: Send + Sync {
    fn sign(&self, purpose: SigningPurpose, actor: Actor, input: Vec<u8>) -> SignerFuture<'_>;
}

/// The checked inputs of one signing request.
struct Prepared {
    signer: Arc<dyn RecordSigner>,
    authority: Arc<dyn Authority + Send + Sync>,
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

    fn locked_store(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, crate::state::KoruStore>, SigningError> {
        self.store
            .lock()
            .map_err(|_| SigningError::Store(Error::bare(Code::Internal)))
    }

    /// This device's signature over `body`'s genesis signing input. Reads the
    /// workspace's creation seal and placement under the Store mutex, then,
    /// with the mutex released, asks the authority's sealed activation
    /// question with them (the authority's checks take no lock that waits);
    /// the commit (`commit_sealed_activation`, `activate_shared_workspace`)
    /// reads them again inside the fence. The Agent also refuses a workspace
    /// its creation journal never sealed.
    pub async fn sign_genesis(&self, body: GenesisBody) -> Result<SignedGenesis, SigningError> {
        let prepared = self.signing_inputs()?;
        let message = SignedGenesis::signing_bytes(&body)?;
        let evidence = self
            .locked_store()?
            .workspace_activation_evidence(body.basis.workspace)?;
        prepared
            .authority
            .check_sealed_activation(&body.basis, &evidence)?;
        prepared
            .authority
            .check_current(body.basis.workspace, &body.basis.actor)?;
        let signature = Self::obtain(
            &prepared,
            SigningPurpose::Genesis,
            body.basis.workspace,
            &body.basis.actor,
            message.clone(),
            &message,
        )
        .await?;
        Ok(SignedGenesis { body, signature })
    }

    /// This device's signature over `body`'s fact signing input, only for a
    /// fact the Store would apply now. Before the device is asked, the Store
    /// runs its own apply checks on the unsigned candidate
    /// (`Store::check_governance_candidate`): the workspace is shared, the
    /// fact fits its governance unit and format, the actor is current, the
    /// structural rules hold (every dependency present, the generation's Grant
    /// in its causal past, the actor's binding its generation's pin), the
    /// write watermark is not reached, and the membership model applies it —
    /// everything `apply_governance_fact` checks except the signature only the
    /// device can make. After signing, commit rechecks everything, including
    /// current authority inside its fence. A failed commit returns only the
    /// error, never a transferable signed artifact. A format 3 Grant uses
    /// [`Self::sign_and_commit_grant`].
    pub async fn sign_and_commit_fact(&self, body: FactBody) -> Result<SignedFact, SigningError> {
        self.sign_and_commit_checked_fact(body, None).await
    }

    /// Local invitation administration pins current placement, exact prepared
    /// cut and designation across the Agent wait. Redemption Grants use the
    /// admission transaction instead, never this Issue/Cancel-only operation.
    pub async fn sign_and_commit_invitation(
        &self,
        body: FactBody,
        expected_profile: koru_store_core::ProfileId,
    ) -> Result<SignedFact, SigningError> {
        let prepared = self.signing_inputs()?;
        let host = self
            .workspace_admission()
            .ok_or_else(|| SigningError::Store(Error::bare(Code::Forbidden)))?;
        if let Some(fact) = self.locked_store()?.check_local_invitation_candidate(
            &body,
            expected_profile,
            &host,
            prepared.authority.as_ref(),
            Timestamp::from_millis(host.evidence.now_ms()?),
        )? {
            return Ok(fact);
        }
        let message = SignedFact::signing_bytes(&body)?;
        let signature = Self::obtain(
            &prepared,
            SigningPurpose::Fact,
            body.workspace,
            &body.actor,
            message.clone(),
            &message,
        )
        .await?;
        let fact = SignedFact { body, signature };
        let mut store = self.locked_store()?;
        if let Some(held) = store.check_local_invitation_candidate(
            &fact.body,
            expected_profile,
            &host,
            prepared.authority.as_ref(),
            Timestamp::from_millis(host.evidence.now_ms()?),
        )? {
            return Ok(held);
        }
        store.commit_local_invitation(
            &fact,
            expected_profile,
            &host,
            prepared.authority.as_ref(),
            Timestamp::from_millis(host.evidence.now_ms()?),
        )?;
        Ok(fact)
    }

    /// [`Self::sign_and_commit_fact`] for a governance format 3 Grant: `reference` is
    /// the admitted member's binding reference, the one the Grant's `pin`
    /// names, which the Store checks with the candidate (a zero-edge origin
    /// for the Profile the Grant admits). Commits with that same reference
    /// before returning any signed bytes. Invitation redemption must instead
    /// commit its Grant with its result and outbox in the admission transaction.
    pub async fn sign_and_commit_grant(
        &self,
        body: FactBody,
        reference: &BindingReference,
    ) -> Result<SignedFact, SigningError> {
        self.sign_and_commit_checked_fact(body, Some(reference))
            .await
    }

    async fn sign_and_commit_checked_fact(
        &self,
        body: FactBody,
        reference: Option<&BindingReference>,
    ) -> Result<SignedFact, SigningError> {
        let prepared = self.signing_inputs()?;
        let message = SignedFact::signing_bytes(&body)?;
        self.locked_store()?.check_governance_candidate(
            &body,
            reference,
            prepared.authority.as_ref(),
        )?;
        let signature = Self::obtain(
            &prepared,
            SigningPurpose::Fact,
            body.workspace,
            &body.actor,
            message.clone(),
            &message,
        )
        .await?;
        let fact = SignedFact { body, signature };
        // No mutex or authority permit crosses the Agent wait above. The
        // signature stays private until the Store's final recheck and commit.
        let mut store = self.locked_store()?;
        match reference {
            Some(reference) => store.apply_governance_grant(
                &fact,
                reference,
                prepared.authority.as_ref(),
                Timestamp::now(),
            )?,
            None => {
                store.apply_governance_fact(&fact, prepared.authority.as_ref(), Timestamp::now())?
            }
        };
        Ok(fact)
    }

    /// This device's claim proof: its signature that `actor` claims
    /// `request` from the inviting device whose endpoint id is `inviter`, in
    /// the exchange identified by `session` (32 fresh bytes from the inviting
    /// side; never all zeros). The actor's Profile must be the claimant, the
    /// target a Workspace, and the actor current here both before and after
    /// the wait: a proof has no local commit to re-check it.
    pub async fn sign_claim_proof(
        &self,
        request: &AdmissionRequest,
        actor: &Actor,
        inviter: [u8; 32],
        session: [u8; 32],
    ) -> Result<Vec<u8>, SigningError> {
        let Target::Workspace(workspace) = request.invitation.target else {
            return Err(SigningError::Store(Error::bare(Code::InvalidRequest)));
        };
        if request.claimant != actor.profile {
            return Err(SigningError::Store(Error::bare(Code::Forbidden)));
        }
        let message = claim_proof::message(request, actor, &inviter, &session)?;
        let prepared = self.signing_inputs()?;
        prepared.authority.check_current(workspace, actor)?;
        let mut input = request.canonical();
        input.extend_from_slice(&inviter);
        input.extend_from_slice(&session);
        let proof = Self::obtain(
            &prepared,
            SigningPurpose::ClaimProof,
            workspace,
            actor,
            input,
            &message,
        )
        .await?;
        prepared.authority.check_current(workspace, actor)?;
        Ok(proof)
    }

    /// Bootstrap possession proof has no governance mutation. The caller pins
    /// selected Profile and current local binding before/after this wait.
    pub async fn sign_member_read_proof(
        &self,
        context: &koru_device::collaboration::member_read_proof::Context,
    ) -> Result<Vec<u8>, SigningError> {
        let message = context.message()?;
        let prepared = self.signing_inputs()?;
        prepared
            .authority
            .check_current(context.workspace, &context.actor)?;
        let signature = Self::obtain(
            &prepared,
            SigningPurpose::MemberReadProof,
            context.workspace,
            &context.actor,
            message.clone(),
            &message,
        )
        .await?;
        prepared
            .authority
            .check_current(context.workspace, &context.actor)?;
        Ok(signature)
    }

    /// The wait, holding no lock, then the historical check of exactly the
    /// bytes the device was to sign.
    async fn obtain(
        prepared: &Prepared,
        purpose: SigningPurpose,
        workspace: WorkspaceId,
        actor: &Actor,
        input: Vec<u8>,
        signed: &[u8],
    ) -> Result<Vec<u8>, SigningError> {
        let signature = prepared.signer.sign(purpose, actor.clone(), input).await?;
        prepared
            .authority
            .verify_history(workspace, actor, signed, &signature)?;
        Ok(signature.to_vec())
    }
}
