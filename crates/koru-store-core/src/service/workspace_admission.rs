// SPDX-License-Identifier: MPL-2.0

//! Workspace-owned admission effects for one bounded Store worker turn each.
//! Signing happens between `workspace_admission_prepare` and
//! `workspace_admission_commit`, outside every Store turn, SQL lock and
//! current-evidence fence. Commit re-derives every decision input from the
//! durable governance cut rather than trusting the round-tripped preparation.

use super::*;
use crate::admission::workspace::{
    AdmissionCommit, CommitReply, Committed, CurrentEvidence, Deferral, DesignationStanding, Host,
    OutcomeProbe, Plan, ResourceFence, Standing, WorkspaceResult, request_matches,
};
use crate::admission::{self, Change, Coordinator, Digest, Outcome, Request, Status, Target};
use crate::collaboration::*;
use crate::profile_units::binding::BindingReference;

/// Secret-authorized one-off slot observation, never claimant metadata.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvitationPreviewAvailability {
    Available,
    Pending,
    Consumed,
}

/// **The check the network slice owes, and where it goes.** A claim that
/// arrives over a network names the claimant's binding reference, and the
/// device that admits the claimant pins it. Before
/// [`Store::workspace_admission_prepare`] runs for such a claim, the endpoint
/// the transport authenticated for the claimant must equal the reference's
/// own endpoint; otherwise anyone who learned a reference could be admitted
/// under it in its owner's place. Nothing carries a claim over a network yet,
/// so nothing calls this.
pub fn check_claimant_endpoint(
    claimant_reference: &BindingReference,
    authenticated_endpoint: &[u8; 32],
) -> Result<()> {
    if claimant_reference.actor().endpoint != *authenticated_endpoint {
        return Err(Error::new(
            Code::Forbidden,
            "the claim did not come from the claimant's own endpoint",
        ));
    }
    Ok(())
}

/// What the worker answers before any signature exists.
#[derive(Debug)]
pub enum AdmissionPreparation {
    /// The slot already holds an immutable result: return it, unchanged.
    Replay(Outcome),
    /// Ask a current authorized device to sign exactly this body, then commit.
    Sign(FactBody),
    /// Expired, cancelled or AlreadyMember: commit a closure, no signature.
    Close,
    /// Nothing to sign or write now; the claim stays Pending.
    Deferred(Deferral),
}

/// Read-only answers before any reservation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Preflight {
    /// The exact claimant's active membership generation, if any.
    pub member: Option<Generation>,
    /// How this fence sees the invitation's designation. Unknown means no
    /// commit could ever write for it, so nothing may be reserved.
    pub designation: DesignationStanding,
}

/// Every input of the final decision, derived from one governance cut.
struct Assessment {
    workspace: WorkspaceId,
    governance: DocumentId,
    held: Governance,
    basis: loro::VersionVector,
    issued: IssuedInvitation,
    standing: DesignationStanding,
    kind: Kind,
}

enum Kind {
    Close(admission::workspace::Closure, Option<Generation>),
    Admit {
        signer_generation: Generation,
        expected: Option<Expected>,
        dependencies: BTreeSet<FactId>,
    },
}

fn workspace_of(request: &Request) -> Result<WorkspaceId> {
    match request.invitation.target {
        Target::Workspace(workspace) => Ok(workspace),
        // The workspace adapter never admits into another resource kind.
        Target::Conversation(_) => Err(admission::refused()),
    }
}

/// Both projections must name the same live local Profile. Used again under
/// the resource writer, without borrowing the Store or waiting on its worker.
pub(super) fn custodian_placement(
    catalog: &impl Catalog,
    workspace: WorkspaceId,
    peer: u64,
) -> Result<ProfileId> {
    let row = catalog
        .workspace(workspace)?
        .ok_or_else(admission::refused)?;
    let scope = catalog.local_user_scope()?;
    let address = crate::root_catalog::CatalogUnitRef::Workspace { workspace };
    let unit = super::root_move::effective_unit::<crate::root_catalog::WorkspaceCatalogUnit>(
        address,
        catalog.root_catalog_unit(scope, address)?.as_ref(),
        catalog.root_catalog_overlay(scope, address)?.as_ref(),
        peer,
    )?
    .ok_or_else(admission::refused)?;
    if row.deleted_at.is_some()
        || !unit.is_live()
        || !unit.compatibility().writable()
        || unit.placement().and_then(|placement| placement.profile) != Some(row.owner)
        || catalog.profile_catalog_state(row.owner)? != Some(ProfileCatalogState::Active)
        || !catalog
            .profile(row.owner)?
            .is_some_and(|profile| !profile.is_holder())
    {
        return Err(admission::refused());
    }
    Ok(row.owner)
}

impl<C: Catalog, B: Backend> Store<C, B> {
    /// Final local invitation transaction. The Agent-facing owner retains the
    /// signature privately until this succeeds. Reuses governance staging and
    /// append/CAS, with exact placement/designation/expiry under the writer.
    pub fn commit_local_invitation(
        &mut self,
        fact: &SignedFact,
        expected_profile: ProfileId,
        host: &Host,
        authority: &dyn Authority,
        at: Timestamp,
    ) -> Result<()> {
        if self
            .check_local_invitation_candidate(&fact.body, expected_profile, host, authority, at)?
            .is_some()
        {
            return Ok(());
        }
        let workspace = fact.body.workspace;
        let held = self.load_governance(workspace, authority)?;
        let expected = held.version();
        if fact.body.dependencies != held.facts()?.keys().copied().collect() {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let candidate = held.with_fact(fact, authority)?;
        if candidate.project(authority)?.outcomes.get(&fact.id()?)
            != Some(&crate::collaboration::Outcome::Applied)
        {
            return Err(admission::refused());
        }
        let batch = super::collaboration::authority_batch(
            fact.body.governance,
            candidate.updates_since(&expected)?,
            candidate.version().encode(),
            candidate.frontiers(),
            at,
        );
        let current = self
            .admission_fence(workspace)?
            .ok_or_else(admission::refused)?;
        if current.status != Status::Active
            || self.admission_coordinator(current.target)?.as_ref() != Some(&current)
        {
            return Err(admission::refused());
        }
        let expires = match &fact.body.action {
            Action::Issue(policy)
                if current.generation == policy.redeemer.generation
                    && current.transfer == Some(policy.redeemer.transfer) =>
            {
                Some(policy.expires_at_ms)
            }
            Action::Cancel { .. } => None,
            _ => return Err(admission::refused()),
        };
        let decision = crate::collaboration::Decision::of(
            self.ledger.as_ref(),
            &candidate,
            crate::collaboration::DecisionKind::Addition,
        )?;
        let catalog = &self.catalog;
        let peer = self.peer_id;
        let repo = &mut self
            .open
            .get_mut(&workspace)
            .ok_or_else(admission::refused)?
            .repo;
        authority.with_current(workspace, &fact.body.actor, &mut || {
            authority.check_current(workspace, &fact.body.actor)?;
            repo.commit_invitation_fact(
                &batch,
                &expected,
                &current,
                expires,
                &mut || host.evidence.now_ms(),
                &mut || {
                    super::collaboration::activation_lifecycle(catalog, workspace, peer)?;
                    let placement = custodian_placement(catalog, workspace, peer)?;
                    if placement != expected_profile
                        || host.custodian.acting(workspace, placement)? != fact.body.actor
                        || catalog.admission_coordinator(current.target)?.as_ref() != Some(&current)
                    {
                        return Err(admission::refused());
                    }
                    Ok(())
                },
                &mut || decision.run(),
            )?;
            Ok(())
        })
    }

    /// Bearer-authorized minimal preview only, bound to the host's exact
    /// verified summary cut. Does not admit the claimant or authorize a full
    /// governance response. Publication rechecks cut, expiry and both fences.
    pub fn prepare_invitation_preview_publication(
        &mut self,
        workspace: WorkspaceId,
        instance: crate::ids::AdmissionInvitationId,
        secret: &crate::admission::code::InvitationSecret,
        expected: &loro::VersionVector,
        host: &Host,
        authority: &dyn Authority,
    ) -> Result<(super::GovernancePublication, InvitationPreviewAvailability)> {
        let custodian = self.workspace_admission_custodian(workspace, host)?;
        let (receipt, held) = self.read_shared_governance_unit(workspace, authority)?;
        if held.version() != *expected {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let projection = held.project(authority)?;
        let issued = projection
            .redeemable(instance)
            .map_err(|_| admission::refused())?;
        if projection.owner() != custodian.profile
            || projection.pin(custodian.profile) != Some(custodian.binding)
            || !secret.matches_digest(workspace, instance, &issued.policy.secret_digest)
            || !issued.policy.disclosure.history
            || !issued.policy.disclosure.trash
            || host.evidence.now_ms()? >= issued.policy.expires_at_ms
        {
            return Err(admission::refused());
        }
        let mut token = self.governance_publication(
            workspace,
            &receipt,
            &held,
            custodian,
            Some(issued.policy.expires_at_ms),
        )?;
        if token.admission.generation != issued.policy.redeemer.generation
            || token.admission.transfer != Some(issued.policy.redeemer.transfer)
        {
            return Err(admission::refused());
        }
        let availability = if issued.policy.mode == admission::Mode::OneOff {
            let key = admission::ClaimKey {
                target: admission::Target::Workspace(workspace),
                invitation: instance,
                slot: admission::Slot::OneOff,
            };
            let observed = self.catalog.admission_read(&key)?;
            let availability = if let Some(claim) = &observed {
                if claim.origin.profile != claim.request.claimant
                    || !request_matches(&claim.request, workspace, issued.fact, &issued.policy)?
                {
                    return Err(admission::refused());
                }
                if let Some(outcome) = &claim.outcome {
                    outcome.validate()?;
                    if outcome.request != claim.request {
                        return Err(admission::refused());
                    }
                    InvitationPreviewAvailability::Consumed
                } else {
                    InvitationPreviewAvailability::Pending
                }
            } else {
                InvitationPreviewAvailability::Available
            };
            token.preview_slot = Some((key, observed));
            availability
        } else {
            InvitationPreviewAvailability::Available
        };
        Ok((token, availability))
    }

    /// Whether a one-off invitation on `workspace` already has a completed
    /// admission claim in the local catalog.
    pub fn is_one_off_invitation_consumed(
        &self,
        workspace: WorkspaceId,
        instance: crate::ids::AdmissionInvitationId,
    ) -> Result<bool> {
        let key = admission::ClaimKey {
            target: admission::Target::Workspace(workspace),
            invitation: instance,
            slot: admission::Slot::OneOff,
        };
        Ok(self
            .catalog
            .admission_read(&key)?
            .is_some_and(|claim| claim.outcome.is_some()))
    }

    /// Local Issue/Cancel fence, used before signing and again immediately
    /// before commit under the same Store serialization. A retained exact body
    /// is replay without a second key request. Caller Profile only compares;
    /// actual authority always comes from placement and the installed member.
    pub fn check_local_invitation_candidate(
        &mut self,
        body: &FactBody,
        expected_profile: ProfileId,
        host: &Host,
        authority: &dyn Authority,
        now: Timestamp,
    ) -> Result<Option<SignedFact>> {
        let actor = self.workspace_admission_custodian(body.workspace, host)?;
        if actor != body.actor
            || actor.profile != expected_profile
            || !body.action.is_invitation_policy()
        {
            return Err(admission::refused());
        }
        authority.check_current(body.workspace, &actor)?;
        let (receipt, held) = self.read_shared_governance_unit(body.workspace, authority)?;
        let projection = held.project(authority)?;
        if body.genesis != receipt.genesis_id
            || body.governance != receipt.genesis.body.governance
            || projection.pin(actor.profile) != Some(actor.binding)
            || !projection
                .active_role(actor.profile)
                .is_some_and(can_manage_invitations)
            || projection
                .members
                .get(&actor.profile)
                .map(|member| member.0)
                != Some(body.issuer_generation)
        {
            return Err(admission::refused());
        }
        let facts = held.facts()?;
        if let Action::Issue(policy) = &body.action {
            if !policy.disclosure.history || !policy.disclosure.trash {
                return Err(Error::bare(Code::BundleFormatUnsupported));
            }
        }
        let id = SignedFact {
            body: body.clone(),
            signature: Vec::new(),
        }
        .id()?;
        if let Some(fact) = facts.get(&id) {
            if fact.body != *body {
                return Err(admission::refused());
            }
            return Ok(Some(fact.clone()));
        }
        if body.dependencies != facts.keys().copied().collect() {
            return Err(admission::refused());
        }
        match &body.action {
            Action::Issue(policy) => {
                let resource = self
                    .admission_fence(body.workspace)?
                    .ok_or_else(admission::refused)?;
                if resource.status != Status::Active
                    || self
                        .admission_coordinator(Target::Workspace(body.workspace))?
                        .as_ref()
                        != Some(&resource)
                    || resource.generation != policy.redeemer.generation
                    || resource.transfer != Some(policy.redeemer.transfer)
                    || policy.expires_at_ms <= now.millis()
                    || policy.secret_digest == [0; 32]
                    || policy.instance.as_uuid().is_nil()
                    || projection.invitations.contains_key(&policy.instance)
                {
                    return Err(admission::refused());
                }
            }
            Action::Cancel { invitation } if projection.invitations.contains_key(invitation) => {}
            _ => return Err(admission::refused()),
        }
        held.would_apply(body, None, authority)?;
        Ok(None)
    }

    /// Current local custody from the host's existing local-member seam,
    /// bound to the live, writable root and its catalog placement.
    pub fn workspace_admission_custodian(
        &self,
        workspace: WorkspaceId,
        host: &Host,
    ) -> Result<Actor> {
        let placement = custodian_placement(&self.catalog, workspace, self.peer_id)?;
        host.custodian.acting(workspace, placement)
    }
    fn invitation_governance(
        &mut self,
        workspace: WorkspaceId,
        authority: &dyn Authority,
    ) -> Result<(Governance, ActivationReceipt)> {
        self.workspace(workspace)?;
        let held = self.load_governance(workspace, authority)?;
        let receipt = self.open[&workspace]
            .shared
            .clone()
            .ok_or_else(admission::refused)?;
        // Formats 1 and 2 are readable but can never issue or redeem.
        if !receipt.genesis.body.issues_invitations() {
            return Err(admission::refused());
        }
        Ok((held, receipt))
    }

    fn admission_repo(&mut self, workspace: WorkspaceId) -> Result<&mut B::Workspace> {
        self.open_workspace_state(workspace, false)?;
        Ok(&mut self.open.get_mut(&workspace).expect("opened").repo)
    }

    /// Exact retained result for the caller's logical slot, read under the
    /// current claimant's fence. Historical replay needs neither a current
    /// issuer nor an unexpired invitation, but a revoked device cannot read.
    pub fn workspace_admission_read(
        &mut self,
        request: &Request,
        claimant: &Actor,
        admission_authority: &dyn admission::Authority,
        evidence: &dyn CurrentEvidence,
    ) -> Result<Option<Outcome>> {
        let workspace = workspace_of(request)?;
        if request.claimant != claimant.profile {
            return Err(admission::refused());
        }
        admission_authority.verify_request(request)?;
        self.workspace(workspace)?;
        let repo = self.admission_repo(workspace)?;
        let mut found = None;
        evidence.with_batch(
            request.invitation.target,
            &[(Standing::Claimant, claimant)],
            &mut || {
                found = Some(repo.admission_result(&request.key())?);
                Ok(())
            },
        )?;
        match found.flatten() {
            None => Ok(None),
            Some(result) if result.request == *request => Ok(Some(result.outcome()?)),
            Some(_) => Err(Error::bare(Code::IdempotencyConflict)),
        }
    }

    /// Read-only preflight before any reservation: is the exact claimant
    /// already an active member at the current cut?
    pub fn workspace_admission_preflight(
        &mut self,
        request: &Request,
        claimant: &Actor,
        authority: &dyn Authority,
        admission_authority: &dyn admission::Authority,
    ) -> Result<Preflight> {
        let workspace = workspace_of(request)?;
        if request.claimant != claimant.profile {
            return Err(admission::refused());
        }
        admission_authority.verify_request(request)?;
        let (held, _) = self.invitation_governance(workspace, authority)?;
        let projection = held.project(authority)?;
        let member = projection
            .members
            .get(&claimant.profile)
            .filter(|member| member.2.is_some())
            .map(|member| member.0);
        // The exact retained definition this request names, and how this
        // fence's own history sees its designation. Unknown can never write,
        // not even an expiry closure, so it must refuse before Reserve.
        let state = projection
            .invitations
            .get(&request.invitation.instance)
            .ok_or_else(admission::refused)?;
        let mut matching = Vec::new();
        for issued in &state.issued {
            if request_matches(request, workspace, issued.fact, &issued.policy)? {
                matching.push(issued.policy.redeemer);
            }
        }
        let [designation] = matching.as_slice() else {
            return Err(admission::refused());
        };
        let designation = self
            .admission_repo(workspace)?
            .admission_designation(designation)?;
        Ok(Preflight {
            member,
            designation,
        })
    }

    fn assess(
        &mut self,
        request: &Request,
        signer: Option<&Actor>,
        now_ms: i64,
        authority: &dyn Authority,
    ) -> Result<Assessment> {
        use admission::workspace::Closure;
        let workspace = workspace_of(request)?;
        let (held, receipt) = self.invitation_governance(workspace, authority)?;
        let projection = held.project(authority)?;
        let state = projection
            .invitations
            .get(&request.invitation.instance)
            .ok_or_else(admission::refused)?;
        // The request must name exactly one retained signed definition.
        let mut matching = Vec::new();
        for issued in &state.issued {
            if request_matches(request, workspace, issued.fact, &issued.policy)? {
                matching.push(issued.clone());
            }
        }
        let [issued] = matching.as_slice() else {
            return Err(admission::refused());
        };
        let issued = issued.clone();
        let member = projection.members.get(&request.claimant).copied();
        // Cancellation, then expiry, are decided before AlreadyMember.
        let kind = if state.cancelled {
            Kind::Close(Closure::Cancelled, None)
        } else if now_ms >= request.invitation.expires_at_ms {
            Kind::Close(Closure::Expired, None)
        } else {
            // Issuer standing and conflicts refuse and stay Pending; they are
            // never terminal closures.
            let eligible = projection
                .redeemable(request.invitation.instance)
                .map_err(|_| admission::refused())?;
            if eligible.fact != issued.fact {
                return Err(admission::refused());
            }
            match (member, signer) {
                (Some((generation, _, Some(_))), _) => {
                    Kind::Close(Closure::AlreadyMember, Some(generation))
                }
                (_, None) => Kind::Admit {
                    signer_generation: Generation::Initial,
                    expected: None,
                    dependencies: BTreeSet::new(),
                },
                (_, Some(signer)) => {
                    // A current member that may give the offered role (an
                    // Owner, or an Admin for Editor and Viewer), never the
                    // claimant; the reducer enforces the same rule on the Grant.
                    let (signer_generation, _, signer_role) = projection
                        .members
                        .get(&signer.profile)
                        .copied()
                        .ok_or_else(admission::refused)?;
                    if signer.profile == request.claimant
                        || !signer_role.is_some_and(|role| {
                            crate::collaboration::can_offer_role(role, issued.policy.role)
                        })
                    {
                        return Err(admission::refused());
                    }
                    // Causal heads: the Grant observes the whole held cut,
                    // within `MAX_DEPENDENCIES`. What the Grant's own basis
                    // check reads is always named: the signer's generation
                    // Grant and, for a regrant, the closed generation and the
                    // fact that closed it. The rest are heads, applied ones
                    // first (then by id), so junk that many concurrent refused
                    // facts make cannot crowd out what the Grant observes.
                    let expected = member.map(|(generation, predecessor, _)| Expected {
                        generation,
                        predecessor,
                    });
                    let granted = |generation: Generation| match generation {
                        Generation::Granted(id) => Some(id),
                        Generation::Initial => None,
                    };
                    let required = granted(signer_generation)
                        .into_iter()
                        .chain(expected.and_then(|expected| granted(expected.generation)))
                        .chain(expected.and_then(|expected| expected.predecessor));
                    let facts = held.facts()?;
                    let mut heads: BTreeSet<_> = facts.keys().copied().collect();
                    for fact in facts.values() {
                        for dependency in &fact.body.dependencies {
                            heads.remove(dependency);
                        }
                    }
                    let mut heads: Vec<_> = heads.into_iter().collect();
                    heads.sort_by_key(|id| {
                        (
                            projection.outcomes.get(id)
                                != Some(&crate::collaboration::Outcome::Applied),
                            *id,
                        )
                    });
                    let dependencies = bounded_dependencies(required, heads);
                    Kind::Admit {
                        signer_generation,
                        // A removed member's regrant names its exact closed
                        // generation and predecessor from this same cut.
                        expected,
                        dependencies,
                    }
                }
            }
        };
        // The designation is judged from the fence's own retained history.
        let standing = self
            .admission_repo(workspace)?
            .admission_designation(&issued.policy.redeemer)?;
        if standing == DesignationStanding::Unknown {
            return Err(admission::refused());
        }
        Ok(Assessment {
            workspace,
            governance: receipt.genesis.body.governance,
            basis: held.version(),
            held,
            issued,
            standing,
            kind,
        })
    }

    /// The redeeming Grant pins the claimant's binding: `claimant.binding`,
    /// the evidence id of the reference that travels beside the request.
    fn grant_body(
        assessment: &Assessment,
        request: &Request,
        claimant: &Actor,
        signer: &Actor,
    ) -> Result<Option<FactBody>> {
        let Kind::Admit {
            signer_generation,
            expected,
            dependencies,
        } = &assessment.kind
        else {
            return Ok(None);
        };
        let genesis = assessment.held.genesis()?;
        Ok(Some(FactBody {
            workspace: assessment.workspace,
            governance: assessment.governance,
            genesis: genesis.id()?,
            actor: signer.clone(),
            issuer_generation: *signer_generation,
            dependencies: dependencies.clone(),
            action: Action::Grant {
                target: request.claimant,
                expected: *expected,
                role: assessment.issued.policy.role,
                pin: Some(claimant.binding),
            },
        }))
    }

    /// First the exact retained result; otherwise the body to sign or a
    /// closure to commit. No signature is requested inside this turn.
    ///
    /// `claimant_reference` is the claimant's binding reference. It travels
    /// beside the request, never inside it: the request deliberately names no
    /// device, so another device of the claimant can recover the same claim.
    /// It must be exactly `claimant`'s binding and a zero-edge origin; the
    /// Grant pins it and the governance unit carries it. Whoever carries the
    /// claim over a network must first have checked the endpoint it
    /// authenticated against it ([`check_claimant_endpoint`]).
    ///
    /// **A reference is a self-claim (recorded, review F7).** A zero-edge
    /// origin can be made by anyone, for any ProfileId, under their own key.
    /// So whoever holds an invitation can be admitted under a coworker's
    /// visible ProfileId, pinned to their own device; the pin then stops only
    /// a second binding for that membership afterwards. Nothing here can tell
    /// that the device really originated the Profile.
    #[allow(clippy::too_many_arguments)]
    pub fn workspace_admission_prepare(
        &mut self,
        request: &Request,
        claimant: &Actor,
        claimant_reference: &BindingReference,
        signer: &Actor,
        authority: &dyn Authority,
        admission_authority: &dyn admission::Authority,
        evidence: &dyn CurrentEvidence,
    ) -> Result<AdmissionPreparation> {
        check_actor_reference(claimant_reference, claimant)?;
        if let Some(outcome) =
            self.workspace_admission_read(request, claimant, admission_authority, evidence)?
        {
            return Ok(AdmissionPreparation::Replay(outcome));
        }
        let now = evidence.now_ms()?;
        let assessment = self.assess(request, Some(signer), now, authority)?;
        Ok(
            match Self::grant_body(&assessment, request, claimant, signer)? {
                // No signature for an admission this resource cannot write now.
                Some(_) if assessment.standing == DesignationStanding::Superseded => {
                    AdmissionPreparation::Deferred(Deferral::SupersededDesignation)
                }
                Some(body) => AdmissionPreparation::Sign(body),
                None => AdmissionPreparation::Close,
            },
        )
    }

    /// The owning transaction. Proof walks, replay and projection happen here,
    /// before the single batch fence; inside it only the bounded SQL runs.
    /// The custodian and evidence come from the host, and the commit is bound
    /// to the exact active coordinator record the caller reserved against.
    #[allow(clippy::too_many_arguments)]
    pub fn workspace_admission_commit(
        &mut self,
        request: &Request,
        claimant: &Actor,
        claimant_reference: &BindingReference,
        coordinator: &Coordinator,
        signed: Option<&SignedFact>,
        at: Timestamp,
        authority: &dyn Authority,
        admission_authority: &dyn admission::Authority,
        host: &Host,
    ) -> Result<CommitReply> {
        let workspace = workspace_of(request)?;
        if request.claimant != claimant.profile {
            return Err(admission::refused());
        }
        check_actor_reference(claimant_reference, claimant)?;
        admission_authority.verify_request(request)?;
        if coordinator.target != request.invitation.target
            || coordinator.status != Status::Active
            || self
                .catalog
                .admission_coordinator(coordinator.target)?
                .as_ref()
                != Some(coordinator)
        {
            return Err(admission::refused());
        }
        let placement = custodian_placement(&self.catalog, workspace, self.peer_id)?;
        let custodian = host.custodian.acting(workspace, placement)?;
        let evidence = host.evidence.as_ref();
        let signer = signed.map(|fact| &fact.body.actor);
        let now = evidence.now_ms()?;
        let assessment = self.assess(request, signer, now, authority)?;
        // The ledger's decision on the Grant, when this commit admits.
        let mut grant_decision = None;
        let plan = match (
            Self::grant_body(&assessment, request, claimant, signer.unwrap_or(claimant))?,
            signed,
        ) {
            (Some(body), Some(fact)) => {
                if fact.body != body {
                    // Equal causal heads mean the same fact set, so the cut
                    // did not move: the signer signed something else, which
                    // is refused outright. Only a moved cut retries.
                    if fact.body.dependencies == body.dependencies {
                        return Err(Error::new(
                            Code::Forbidden,
                            "the signed admission differs from the prepared one",
                        ));
                    }
                    return Ok(CommitReply::Deferred(Deferral::StaleCut));
                }
                let candidate = assessment
                    .held
                    .with_grant(fact, claimant_reference, authority)?;
                let id = fact.id()?;
                let projection = candidate.project(authority)?;
                if projection.outcomes.get(&id) != Some(&crate::collaboration::Outcome::Applied)
                    || projection
                        .members
                        .get(&request.claimant)
                        .map(|member| member.0)
                        != Some(Generation::Granted(id))
                {
                    return Err(admission::refused());
                }
                // Decided, not yet shown: the ledger takes the Grant only
                // once a load of the committed copy offers it, so a process
                // that stops before this transaction commits leaves no
                // member without an admission result.
                grant_decision = Some(crate::collaboration::Decision::of(
                    self.ledger.as_ref(),
                    &candidate,
                    crate::collaboration::DecisionKind::Admission(id),
                )?);
                Plan::Admit {
                    fact: fact.clone(),
                    batch: super::collaboration::authority_batch(
                        assessment.governance,
                        candidate.updates_since(&assessment.basis)?,
                        candidate.version().encode(),
                        candidate.frontiers(),
                        at,
                    ),
                }
            }
            (None, None) => match assessment.kind {
                Kind::Close(reason, membership) => Plan::Close(reason, membership),
                Kind::Admit { .. } => return Ok(CommitReply::Deferred(Deferral::StaleCut)),
            },
            // A fresh admission without a signature, or a signature for a
            // decision that is now a closure: prepare again.
            _ => return Ok(CommitReply::Deferred(Deferral::StaleCut)),
        };
        let commit = AdmissionCommit {
            request: request.clone(),
            policy: assessment.issued.fact,
            designation: assessment.issued.policy.redeemer,
            governance: assessment.governance,
            basis: assessment.basis.clone(),
            plan,
        };
        let issuer = assessment.issued.issuer.clone();
        let mut actors = vec![
            (Standing::Claimant, claimant),
            (Standing::Custodian, &custodian),
        ];
        if let Plan::Admit { fact, .. } = &commit.plan {
            actors.push((Standing::Signer, &fact.body.actor));
            actors.push((Standing::Issuer, &issuer));
        }
        self.open_workspace_state(workspace, false)?;
        let peer = self.peer_id;
        let catalog = &self.catalog;
        let repo = &mut self.open.get_mut(&workspace).expect("opened").repo;
        let mut committed = None;
        evidence.with_batch(request.invitation.target, &actors, &mut || {
            committed = Some(repo.commit_admission(
                &commit,
                &mut || evidence.now_ms(),
                // Fresh lifecycle under the workspace writer, as activation:
                // a workspace deleted or moved to Trash meanwhile writes nothing.
                &mut || {
                    super::collaboration::activation_lifecycle(catalog, workspace, peer)?;
                    if custodian_placement(catalog, workspace, peer)? != placement
                        || host.custodian.acting(workspace, placement)? != custodian
                    {
                        return Err(admission::refused());
                    }
                    Ok(())
                },
                &mut || {
                    grant_decision
                        .as_ref()
                        .map_or(Ok(()), |decision| decision.run())
                },
            )?);
            Ok(())
        })?;
        match committed.ok_or_else(admission::refused)? {
            Committed::New(result) => {
                // The live governance view reloads from the committed rows; a
                // cached open state must not outlive the membership change.
                // Subscriber invalidation is not wired here (see the report).
                self.open.remove(&workspace);
                // The ledger decided the Grant without showing it; loading
                // the committed copy now offers it, so the new member is
                // current there at once rather than at the next unrelated
                // load. The admission has committed either way: a load that
                // fails here is the next load's to repeat.
                if grant_decision.is_some() && self.ledger.is_some() {
                    if let Err(error) = self.load_governance(workspace, authority) {
                        tracing::warn!(
                            workspace = %workspace,
                            code = ?error.code(),
                            "admission: the committed copy was not reconciled with the ledger"
                        );
                    }
                }
                Ok(CommitReply::Outcome(result.outcome()?))
            }
            Committed::Existing(result) => Ok(CommitReply::Outcome(result.outcome()?)),
            Committed::Deferred(reason) => Ok(CommitReply::Deferred(reason)),
        }
    }

    /// Prepared in this turn, run outside it: an existing-only committed
    /// reader for one workspace. It opens no writer and migrates nothing.
    /// The only constructor of a probe: this Store's own Backend reader.
    pub fn prepare_admission_probe(&mut self, workspace: WorkspaceId) -> Result<OutcomeProbe> {
        self.workspace(workspace)?;
        Ok(OutcomeProbe::new(
            workspace,
            self.backend.prepare_admission_reader(workspace)?,
        ))
    }

    /// Bounded page of durable undelivered outcomes, for administrator
    /// recovery. Reconstructed from rows, never from in-memory callbacks.
    pub fn workspace_admission_outbox(
        &mut self,
        workspace: WorkspaceId,
        administrator: &Actor,
        after: Option<Digest>,
        limit: u16,
        admission_authority: &dyn admission::Authority,
    ) -> Result<Vec<Outcome>> {
        let target = Target::Workspace(workspace);
        self.workspace(workspace)?;
        let repo = self.admission_repo(workspace)?;
        let mut page = None;
        admission_authority.with_current(target, administrator, &mut || {
            admission_authority.verify_recovery(target, administrator)?;
            page = Some(repo.admission_outbox(after, limit)?);
            Ok(())
        })?;
        page.ok_or_else(admission::refused)?
            .iter()
            .map(WorkspaceResult::outcome)
            .collect()
    }

    /// Mark delivery only once the catalog durably holds this exact terminal
    /// outcome. The retained result is never removed.
    pub fn acknowledge_workspace_admission(
        &mut self,
        outcome: &Outcome,
        at: Timestamp,
    ) -> Result<()> {
        let workspace = workspace_of(&outcome.request)?;
        let recorded = self.catalog.admission_read(&outcome.request.key())?;
        if recorded.and_then(|claim| claim.outcome).as_ref() != Some(outcome) {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        self.workspace(workspace)?;
        self.admission_repo(workspace)?
            .acknowledge_admission(outcome.result_id, at.millis())
    }

    pub fn admission_fence(&mut self, workspace: WorkspaceId) -> Result<Option<ResourceFence>> {
        self.workspace(workspace)?;
        self.admission_repo(workspace)?.admission_fence()
    }

    /// Create the inactive fence for fresh invitation-capable governance. It
    /// grants nothing; activation is a separately authorized transition.
    pub fn initialize_workspace_admission(
        &mut self,
        workspace: WorkspaceId,
        administrator: &Actor,
        authority: &dyn Authority,
        admission_authority: &dyn admission::Authority,
    ) -> Result<ResourceFence> {
        let target = Target::Workspace(workspace);
        self.invitation_governance(workspace, authority)?;
        let repo = self.admission_repo(workspace)?;
        let mut result = None;
        admission_authority.with_current(target, administrator, &mut || {
            admission_authority.verify_recovery(target, administrator)?;
            result = Some(repo.initialize_admission_fence(target)?);
            Ok(())
        })?;
        result.ok_or_else(admission::refused)
    }

    /// Fence or activate the resource authority. Coordinator generation alone
    /// cannot do this: the trusted host must verify this exact transition.
    pub fn change_workspace_admission(
        &mut self,
        change: &Change,
        administrator: &Actor,
        admission_authority: &dyn admission::Authority,
    ) -> Result<ResourceFence> {
        let workspace = match change.expected().target {
            Target::Workspace(workspace) => workspace,
            Target::Conversation(_) => return Err(admission::refused()),
        };
        // The resource fence's own canonical domain: a transition verified
        // for the catalog coordinator does not authorize this record.
        admission_authority.verify_resource_change(change)?;
        self.workspace(workspace)?;
        let repo = self.admission_repo(workspace)?;
        let mut result = None;
        admission_authority.with_current(change.expected().target, administrator, &mut || {
            admission_authority.verify_recovery(change.expected().target, administrator)?;
            admission_authority.verify_resource_change(change)?;
            result = Some(repo.change_admission_fence(change)?);
            Ok(())
        })?;
        result.ok_or_else(admission::refused)
    }
}
