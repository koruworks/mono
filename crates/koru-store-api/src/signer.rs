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
//! 1. checks, without waiting on anything, that the Store would let this
//!    actor do it now: for a genesis, the **sealed** activation question with
//!    the evidence the Store reads from its own catalog (the creation seal
//!    and current placement); for a fact, that the Store's own projection of
//!    the workspace would apply it (the test `apply_governance_fact` makes);
//!    for a claim proof, that the actor is current here;
//! 2. waits for the device, bounded by the port, on the caller's task, holding
//!    no lock: never on a Store worker turn, never inside the authority fence;
//! 3. verifies the signature with the installed authority before handing it
//!    out, and for a claim proof checks the actor is still current.
//!
//! **A signature must not leave this Store before the commit that uses it
//! has succeeded.** Nothing here commits. The commit re-checks authority
//! inside the fence with evidence read again (the activation path reads the
//! seal and placement again; `apply_governance_fact` replays the projection),
//! so a move, a revocation, a withdrawn binding or a governance change during
//! the wait refuses there — and a signature whose commit refused is valid
//! bytes that no other replica should ever see. A claim proof has no local
//! commit: it leaves the Store by design, which is why its actor is checked
//! again after the wait, and why it is bound to one inviter and one session.

use std::cell::Cell;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use koru_device::collaboration::claim_proof;
use koru_store_core::admission::{Request as AdmissionRequest, Target};
use koru_store_core::collaboration::{
    ActivationBasis, ActivationEvidence, Actor, Authority, FactBody, GenesisBody, SignedFact,
    SignedGenesis,
};
use koru_store_core::{Code, Error, Timestamp, WorkspaceId};

use crate::state::AppState;

/// What a signature is for. Each has exactly one signing input:
/// `SignedGenesis::signing_bytes`, `SignedFact::signing_bytes`, and the
/// claim-proof message `koru_device::collaboration::claim_proof::message`.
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

/// The signature a probe fact carries: never a valid Ed25519 signature of
/// anything, accepted only by [`Probe`] and only for its own candidate.
const PROBE_SIGNATURE: [u8; 64] = [0; 64];

/// The installed authority, unchanged, except in two places, so that
/// `Store::apply_governance_fact` can be asked whether it would apply a fact
/// before the fact is signed: it accepts [`PROBE_SIGNATURE`] as the history
/// check of exactly the candidate (its workspace, actor and signing bytes),
/// and it refuses to enter the fence, recording that the Store got that far.
/// `apply_governance_fact` enters the fence only after the candidate passed
/// the projection (`Outcome::Applied`), and the effect it would run there is
/// the commit, so nothing is written.
struct Probe<'a> {
    inner: &'a (dyn Authority + Send + Sync),
    workspace: WorkspaceId,
    actor: &'a Actor,
    message: &'a [u8],
    candidate_verified: Cell<bool>,
    reached_commit: Cell<bool>,
}

impl Authority for Probe<'_> {
    fn verify_history(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        message: &[u8],
        signature: &[u8],
    ) -> koru_store_core::Result<()> {
        if workspace == self.workspace
            && actor == self.actor
            && message == self.message
            && signature == PROBE_SIGNATURE
        {
            self.candidate_verified.set(true);
            return Ok(());
        }
        self.inner
            .verify_history(workspace, actor, message, signature)
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> koru_store_core::Result<()> {
        self.inner.check_current(workspace, actor)
    }
    fn check_activation(&self, basis: &ActivationBasis) -> koru_store_core::Result<()> {
        self.inner.check_activation(basis)
    }
    fn check_sealed_activation(
        &self,
        basis: &ActivationBasis,
        evidence: &ActivationEvidence,
    ) -> koru_store_core::Result<()> {
        self.inner.check_sealed_activation(basis, evidence)
    }
    fn with_current(
        &self,
        _: WorkspaceId,
        _: &Actor,
        _: &mut dyn FnMut() -> koru_store_core::Result<()>,
    ) -> koru_store_core::Result<()> {
        self.reached_commit.set(true);
        Err(Error::bare(Code::IdempotencyConflict))
    }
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
    /// fact the Store would apply now: before asking the device, it runs
    /// `Store::apply_governance_fact` on the candidate under a [`Probe`] of
    /// the installed authority, which stops at the fence, so the Store's own
    /// projection of that workspace decides — the workspace exists and is
    /// shared, the fact's genesis, dependencies and issuer generation fit,
    /// and the actor's membership and role allow the action. Nothing is
    /// written. The commit (`apply_governance_fact` with the signed fact)
    /// decides again inside the fence; the signature must not leave the
    /// Store before it succeeds.
    pub async fn sign_fact(&self, body: FactBody) -> Result<SignedFact, SigningError> {
        let prepared = self.signing_inputs()?;
        let message = SignedFact::signing_bytes(&body)?;
        prepared
            .authority
            .check_current(body.workspace, &body.actor)?;
        self.would_apply(prepared.authority.as_ref(), &body, &message)?;
        let signature = Self::obtain(
            &prepared,
            SigningPurpose::Fact,
            body.workspace,
            &body.actor,
            message.clone(),
            &message,
        )
        .await?;
        Ok(SignedFact { body, signature })
    }

    /// Whether `apply_governance_fact` would apply `body` now. Refuses with
    /// the Store's own error, or `Forbidden` when the probe never reached
    /// the commit with the candidate verified.
    fn would_apply(
        &self,
        authority: &(dyn Authority + Send + Sync),
        body: &FactBody,
        message: &[u8],
    ) -> Result<(), SigningError> {
        let probe = Probe {
            inner: authority,
            workspace: body.workspace,
            actor: &body.actor,
            message,
            candidate_verified: Cell::new(false),
            reached_commit: Cell::new(false),
        };
        let candidate = SignedFact {
            body: body.clone(),
            signature: PROBE_SIGNATURE.to_vec(),
        };
        let applied =
            self.locked_store()?
                .apply_governance_fact(&candidate, &probe, Timestamp::now());
        match applied {
            Err(_) if probe.reached_commit.get() && probe.candidate_verified.get() => Ok(()),
            Err(error) if !probe.reached_commit.get() => Err(SigningError::Store(error)),
            _ => Err(SigningError::Store(Error::bare(Code::Forbidden))),
        }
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
