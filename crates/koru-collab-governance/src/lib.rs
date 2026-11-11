// SPDX-License-Identifier: MPL-2.0

//! Executable collaboration governance model, not a signed-fact ingress API.
//!
//! Inputs stand for immutable, content-identified facts whose resource, Profile,
//! device binding and signatures have already been verified. Numeric identities
//! are finite-model symbols, not a wire encoding. See the crate README for the
//! rules, the ordering contract, the finite evidence and the production limits.

use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Profile(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct FactId(pub u64);

/// Finite-model symbol for one signed invitation instance. Never a bearer
/// token, wire identifier or claim slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Invitation(pub u64);

/// Ordered by authority. A workspace always has exactly one Owner.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Role {
    Viewer,
    Editor,
    Admin,
    Owner,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Generation {
    Initial,
    Granted(FactId),
}

/// A role change preserves generation; removal preserves it in a tombstone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Membership {
    pub generation: Generation,
    pub predecessor: Option<FactId>,
    pub role: Option<Role>,
}

pub type Members = BTreeMap<Profile, Membership>;

/// None means never admitted, not removed. Regrant must name the tombstone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Expected {
    pub generation: Generation,
    pub predecessor: Option<FactId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    /// Owner-only nonmembership action. Payload and appearance projection live
    /// with the production domain; this never advances a member predecessor.
    SetAppearance,
    /// Invitation policy, authorized at the causal basis only; it never
    /// advances a member predecessor or generation. Carries the role the
    /// invitation offers; see [`can_offer_role`].
    Issue(Invitation, Role),
    /// Terminal for the instance. Not a membership change.
    Cancel(Invitation),
    Grant(Role),
    SetRole(Role),
    Remove,
    Leave,
    /// The Owner offers ownership to `target`, a current member, at the named
    /// membership generation. Changes no membership by itself.
    OfferOwnership(Generation),
    /// The recipient of the named offer accepts it. `target` is the issuer.
    /// Changes two memberships: the recipient becomes Owner and the offerer
    /// takes [`former_owner_role`].
    AcceptOwnership(FactId),
    /// The Owner withdraws its named, not yet accepted, offer.
    WithdrawOwnership(FactId),
    /// A claimant in an ownership dispute withdraws its claims.
    YieldOwnership,
}

impl Action {
    /// Leave and Yield are a member's own exits; every other action manages
    /// the workspace and is frozen while ownership is disputed.
    fn manages(&self) -> bool {
        !matches!(self, Action::Leave | Action::YieldOwnership)
    }
    /// Actions whose `target` must be the issuer itself.
    fn self_only(&self) -> bool {
        matches!(
            self,
            Action::Leave
                | Action::AcceptOwnership(_)
                | Action::WithdrawOwnership(_)
                | Action::YieldOwnership
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Fact {
    pub id: FactId,
    pub issuer: Profile,
    pub issuer_generation: Generation,
    pub target: Profile,
    pub expected: Option<Expected>,
    pub action: Action,
    /// A causal frontier; its transitive closure is the fact's observed basis.
    pub dependencies: BTreeSet<FactId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    IssuerGeneration,
    IssuerInactive,
    /// The issuer's role may not take this action on this target or role.
    NotPermitted,
    /// A self-only action (Leave, accept, withdraw, yield) names someone else.
    LeaveOtherMember,
    TargetGeneration,
    TargetPredecessor,
    TargetAlreadyActive,
    TargetInactive,
    /// Nobody grants, promotes to, changes, demotes or removes the Owner.
    OwnerProtected,
    /// The Owner cannot Leave; it transfers ownership first.
    OwnerCannotLeave,
    InvitationUnknown,
    /// More than one distinct basis-authorized definition of one instance.
    InvitationConflict,
    InvitationCancelled,
    /// Issued under authority that a concurrent fact ended: outside that
    /// fact's removal line. Recorded, never applied, whatever its order.
    OutsideRemovalLine,
    /// Ownership is disputed: no management applies and the rival claims wait.
    OwnershipDisputed,
    /// A claim its own claimant withdrew with a Yield.
    Yielded,
    /// The named offer is not standing for this issuer, or its offerer is no
    /// longer the Owner.
    OfferNotStanding,
    /// Ownership is offered only to another current member.
    OfferTarget,
    /// A Yield needs an ownership dispute in which the issuer is a claimant.
    NotClaimant,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    Applied,
    PendingDependencies(BTreeSet<FactId>),
    /// Includes descendants whose basis contains a cycle.
    MalformedCausalCycle,
    RejectedAtBasis(Refusal),
    RejectedAtProjection(Refusal),
}

/// A standing ownership offer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Offer {
    pub offerer: Profile,
    pub offerer_generation: Generation,
    pub recipient: Profile,
    pub recipient_generation: Generation,
}

/// Rival ownership claims that neither causally follows the other. While it
/// lasts the Owner keeps its role, no management applies and Leave does.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Dispute {
    pub claimants: BTreeSet<Profile>,
    /// Rival acceptances, and the offerer's removal of a recipient where that
    /// is what contests an acceptance.
    pub claims: BTreeSet<FactId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Projection {
    pub members: Members,
    pub outcomes: BTreeMap<FactId, Outcome>,
    /// Dependency-ready deterministic traversal, including refused facts.
    pub order: Vec<FactId>,
    /// Derived from applied Issue/Cancel facts only; independent of traversal
    /// order because neither action depends on another policy action.
    pub invitations: BTreeMap<Invitation, InvitationState>,
    /// Offers made by the current Owner, not withdrawn and not yet accepted.
    pub offers: BTreeMap<FactId, Offer>,
    /// Completed transfers; with the Owner it names the current tenure.
    pub transfers: u64,
    pub dispute: Option<Dispute>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InvitationState {
    /// Every basis-authorized Issue fact for this instance, with its issuer and
    /// that issuer's membership generation. Both records of a conflict remain.
    pub issued: BTreeMap<FactId, (Profile, Generation, Role)>,
    /// Every basis-authorized Cancel. Any one is terminal for the instance.
    pub cancelled: BTreeSet<FactId>,
}

impl Projection {
    /// The member holding the Owner role. There is always exactly one; while
    /// ownership is disputed it is the Owner the dispute started from.
    pub fn owner(&self) -> Profile {
        owner_of(&self.members)
    }

    /// New-redemption eligibility at this projection's cut. Exact replay of an
    /// already durable result never asks this question again.
    pub fn redeemable(&self, invitation: Invitation) -> Result<FactId, Refusal> {
        let state = self
            .invitations
            .get(&invitation)
            .ok_or(Refusal::InvitationUnknown)?;
        if !state.cancelled.is_empty() {
            return Err(Refusal::InvitationCancelled);
        }
        let mut issued = state.issued.iter();
        let (fact, (issuer, generation, offered)) =
            issued.next().ok_or(Refusal::InvitationUnknown)?;
        if issued.next().is_some() {
            return Err(Refusal::InvitationConflict);
        }
        // A redeeming Grant is management, which a dispute freezes.
        if self.dispute.is_some() {
            return Err(Refusal::OwnershipDisputed);
        }
        let member = self.members.get(issuer).ok_or(Refusal::IssuerInactive)?;
        if member.generation != *generation {
            return Err(Refusal::IssuerGeneration);
        }
        match member.role {
            None => Err(Refusal::IssuerInactive),
            Some(role) if can_offer_role(role, *offered) => Ok(*fact),
            Some(_) => Err(Refusal::NotPermitted),
        }
    }
}

// ---------------------------------------------------------------------------
// The role rules. Every authorization decision in this crate, and in the Store
// that adopts it, goes through these functions; nothing compares roles inline.
// ---------------------------------------------------------------------------

/// Who may issue or cancel an invitation (at the fact's causal basis), and
/// which role the Store accepts as the device signing a redeeming Grant.
pub fn can_manage_invitations(role: Role) -> bool {
    matches!(role, Role::Owner | Role::Admin)
}

/// Which role a member may give someone else: by invitation, by Grant, or by
/// a role change. The Owner gives Viewer, Editor or Admin; an Admin gives
/// Viewer or Editor; nobody gives Owner, which moves only by transfer.
pub fn can_offer_role(issuer: Role, offered: Role) -> bool {
    match issuer {
        Role::Owner => matches!(offered, Role::Viewer | Role::Editor | Role::Admin),
        Role::Admin => matches!(offered, Role::Viewer | Role::Editor),
        Role::Editor | Role::Viewer => false,
    }
}

/// Whether a member may change or remove someone who holds `target`. A role
/// a member may give is exactly a role it may manage; nobody manages the
/// Owner, and an Admin does not manage another Admin.
pub fn can_manage_member(issuer: Role, target: Role) -> bool {
    can_offer_role(issuer, target)
}

pub fn can_set_appearance(role: Role) -> bool {
    matches!(role, Role::Owner)
}

/// Offer and withdraw ownership.
pub fn can_transfer_ownership(role: Role) -> bool {
    matches!(role, Role::Owner)
}

pub fn can_leave(role: Role) -> bool {
    !matches!(role, Role::Owner)
}

/// Who may write shared content. Not used by the reducer itself; it is here
/// so every role rule lives in one place.
pub fn can_write_content(role: Role) -> bool {
    matches!(role, Role::Editor | Role::Admin | Role::Owner)
}

/// Open product question: what the former Owner becomes after a transfer.
/// Default: Admin.
pub fn former_owner_role() -> Role {
    Role::Admin
}

/// Open product question: what a claimant that yields its rival acceptance
/// becomes. Default: Admin.
pub fn yielded_claimant_role() -> Role {
    Role::Admin
}

/// Open product question: whether ownership may be offered to someone who is
/// not a current member. Default: no. Turning it on is fail-closed but not a
/// feature: an acceptance still requires the recipient to be an active member,
/// so such an offer could never be accepted until that path is designed.
pub fn ownership_recipient_must_be_member() -> bool {
    true
}

/// The permission matrix alone, from the issuer's role and the target's role
/// at the time: no generation, predecessor or offer state. The removal line
/// asks the same question with the role a member keeps after losing authority.
fn permits(role: Role, action: Action, target: Option<Role>) -> bool {
    match action {
        Action::SetAppearance => can_set_appearance(role),
        Action::Issue(_, offered) => can_offer_role(role, offered),
        Action::Cancel(_) => can_manage_invitations(role),
        Action::Grant(offered) => target.is_none() && can_offer_role(role, offered),
        Action::SetRole(offered) => {
            target.is_some_and(|held| can_manage_member(role, held))
                && can_offer_role(role, offered)
        }
        Action::Remove => target.is_some_and(|held| can_manage_member(role, held)),
        Action::Leave => can_leave(role),
        Action::OfferOwnership(_) | Action::WithdrawOwnership(_) => can_transfer_ownership(role),
        Action::AcceptOwnership(_) | Action::YieldOwnership => true,
    }
}

fn owner_of(members: &Members) -> Profile {
    let mut owners = members
        .iter()
        .filter(|(_, member)| member.role == Some(Role::Owner))
        .map(|(profile, _)| *profile);
    let owner = owners.next().expect("a workspace always has an Owner");
    debug_assert!(owners.next().is_none(), "a workspace has one Owner");
    owner
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputError {
    NoInitialOwner,
    SeveralInitialOwners,
    DuplicateInitialProfile(Profile),
    ConflictingFactId(FactId),
}

/// Trusted initial cut with exactly one Owner. This is not an API for minting
/// production genesis.
#[derive(Clone, Debug)]
pub struct Model {
    initial: Members,
}

/// What a fact's own causal basis says about it. Everything here depends only
/// on the fact's ancestors, so it never changes when concurrent facts arrive.
struct Basis {
    ancestors: BTreeSet<FactId>,
    outcome: Result<(), Refusal>,
    reducing: bool,
    /// Owner and completed transfers at the basis: the tenure an acceptance
    /// competes in.
    tenure: (Profile, u64),
    /// For a Yield: the issuer's claims in the dispute it saw.
    own_claims: BTreeSet<FactId>,
    /// For a Yield: whether one of those claims is an acceptance.
    yields_acceptance: bool,
    target_role: Option<Role>,
    /// For a fact that lowers someone's authority: that member, the generation
    /// it held, and the role it keeps (None once removed).
    ends: Option<(Profile, Generation, Option<Role>)>,
}

/// The order-independent classification of one known fact set, computed
/// before replay from causal bases alone.
#[derive(Default)]
struct Classified {
    yielded: BTreeSet<FactId>,
    outside_line: BTreeSet<FactId>,
    disputed: BTreeSet<FactId>,
    dispute: Option<Dispute>,
}

impl Model {
    pub fn new(initial: impl IntoIterator<Item = (Profile, Role)>) -> Result<Self, InputError> {
        let mut members = Members::new();
        for (profile, role) in initial {
            if members
                .insert(
                    profile,
                    Membership {
                        generation: Generation::Initial,
                        predecessor: None,
                        role: Some(role),
                    },
                )
                .is_some()
            {
                return Err(InputError::DuplicateInitialProfile(profile));
            }
        }
        match members
            .values()
            .filter(|member| member.role == Some(Role::Owner))
            .count()
        {
            0 => Err(InputError::NoInitialOwner),
            1 => Ok(Self { initial: members }),
            _ => Err(InputError::SeveralInitialOwners),
        }
    }

    pub fn initial(&self) -> &Members {
        &self.initial
    }

    /// Recompute from the complete known set. Never append to an old projection:
    /// a late branch can change earlier outcomes while keeping the facts intact.
    pub fn project(&self, facts: &[Fact]) -> Result<Projection, InputError> {
        let mut index = BTreeMap::new();
        for fact in facts {
            if let Some(previous) = index.insert(fact.id, fact) {
                if previous != fact {
                    return Err(InputError::ConflictingFactId(fact.id));
                }
            }
        }
        let mut outcomes = BTreeMap::new();
        let mut closures = BTreeMap::new();
        for id in index.keys() {
            let mut ancestors = BTreeSet::new();
            let mut missing = BTreeSet::new();
            let mut active = BTreeSet::new();
            let mut complete = BTreeSet::new();
            let cyclic = collect(
                *id,
                &index,
                &mut ancestors,
                &mut missing,
                &mut active,
                &mut complete,
            );
            if cyclic {
                outcomes.insert(*id, Outcome::MalformedCausalCycle);
            } else if !missing.is_empty() {
                outcomes.insert(*id, Outcome::PendingDependencies(missing));
            } else {
                ancestors.remove(id);
                closures.insert(*id, ancestors);
            }
        }

        // Ancestor count gives a topological order for computing basis metadata.
        // It does NOT determine the actual governance traversal below.
        let mut ids: Vec<_> = closures.keys().copied().collect();
        ids.sort_by_key(|id| (closures[id].len(), *id));
        let mut bases = BTreeMap::new();
        for id in ids {
            let ancestors = closures.remove(&id).expect("known closure");
            let view = self.evaluate(&ancestors, &index, &bases);
            let fact = index[&id];
            let outcome = check(&view, fact);
            let target_role = view
                .members
                .get(&fact.target)
                .and_then(|member| member.role);
            let own_claims: BTreeSet<_> = match (&fact.action, &view.dispute) {
                (Action::YieldOwnership, Some(dispute)) => dispute
                    .claims
                    .iter()
                    .copied()
                    .filter(|claim| index[claim].issuer == fact.issuer)
                    .collect(),
                _ => BTreeSet::new(),
            };
            let yields_acceptance = own_claims
                .iter()
                .any(|claim| matches!(index[claim].action, Action::AcceptOwnership(_)));
            let ends = outcome
                .is_ok()
                .then(|| ending(&view, fact, target_role))
                .flatten();
            let reducing = match fact.action {
                Action::Remove | Action::Leave | Action::AcceptOwnership(_) => true,
                Action::SetRole(role) => target_role.is_some_and(|old| role < old),
                Action::YieldOwnership => {
                    yields_acceptance
                        && view
                            .members
                            .get(&fact.issuer)
                            .and_then(|member| member.role)
                            .is_some_and(|old| yielded_claimant_role() < old)
                }
                Action::Grant(_)
                | Action::SetAppearance
                | Action::Issue(..)
                | Action::Cancel(_)
                | Action::OfferOwnership(_)
                | Action::WithdrawOwnership(_) => false,
            };
            bases.insert(
                id,
                Basis {
                    ancestors,
                    outcome,
                    reducing,
                    tenure: (view.owner(), view.transfers),
                    own_claims,
                    yields_acceptance,
                    target_role,
                    ends,
                },
            );
        }
        let all = bases.keys().copied().collect();
        let mut projection = self.evaluate(&all, &index, &bases);
        projection.outcomes.extend(outcomes);
        Ok(projection)
    }

    /// The projection of a complete, dependency-closed subset whose members
    /// all have a computed basis.
    fn evaluate(
        &self,
        included: &BTreeSet<FactId>,
        index: &BTreeMap<FactId, &Fact>,
        bases: &BTreeMap<FactId, Basis>,
    ) -> Projection {
        let classified = self.classify(included, index, bases);
        let mut projection = replay(self.initial.clone(), included, index, bases, &classified);
        projection.dispute = classified.dispute;
        projection
    }

    /// Order-independent rules, each a function of the fact set and the facts'
    /// causal bases. Layered so that no rule depends on its own result:
    /// yields, then blocked acceptances, then tenures and the dispute, then
    /// the freeze, then the transfer line, then the removal line.
    fn classify(
        &self,
        included: &BTreeSet<FactId>,
        index: &BTreeMap<FactId, &Fact>,
        bases: &BTreeMap<FactId, Basis>,
    ) -> Classified {
        let lawful = |id: &FactId| bases[id].outcome.is_ok();
        let concurrent = |a: &FactId, b: &FactId| {
            a != b && !bases[a].ancestors.contains(b) && !bases[b].ancestors.contains(a)
        };
        let mut classified = Classified::default();

        // 1. A Yield withdraws its issuer's claims in the dispute it saw.
        for id in included {
            if matches!(index[id].action, Action::YieldOwnership) && lawful(id) {
                classified
                    .yielded
                    .extend(bases[id].own_claims.intersection(included));
            }
        }
        let live = |id: &FactId| lawful(id) && !classified.yielded.contains(id);

        // 2. An acceptance loses to a concurrent removal of its recipient by
        // anyone but the offerer, and to the recipient's own concurrent Leave.
        // The offerer's concurrent removal of the recipient is a rival claim.
        let mut rival_removals: BTreeMap<FactId, BTreeSet<FactId>> = BTreeMap::new();
        let mut blocked = BTreeSet::new();
        for id in included {
            let Action::AcceptOwnership(offer) = index[id].action else {
                continue;
            };
            if !live(id) {
                continue;
            }
            let (offerer, offerer_generation, recipient_generation) = offer_terms(index[&offer]);
            let recipient = index[id].issuer;
            for other in included {
                if !live(other) || !concurrent(id, other) {
                    continue;
                }
                let fact = index[other];
                match fact.action {
                    Action::Remove
                        if bases[other].ends == Some((recipient, recipient_generation, None)) =>
                    {
                        if fact.issuer == offerer
                            && fact.issuer_generation == offerer_generation
                            && bases[other].tenure == bases[id].tenure
                        {
                            rival_removals.entry(*id).or_default().insert(*other);
                        } else {
                            blocked.insert(*id);
                        }
                    }
                    Action::Leave
                        if fact.issuer == recipient
                            && fact.issuer_generation == recipient_generation =>
                    {
                        blocked.insert(*id);
                    }
                    _ => {}
                }
            }
        }
        classified.outside_line.extend(&blocked);

        // 3. Tenures: from the initial Owner, each step takes the live
        // acceptances made in that tenure. One recipient moves ownership on;
        // rival recipients, or a recipient and the offerer removing it, are a
        // dispute, and nothing after it is decided.
        let mut tenure = (owner_of(&self.initial), 0);
        let mut completed = BTreeSet::new();
        loop {
            let candidates: BTreeSet<_> = included
                .iter()
                .copied()
                .filter(|id| {
                    matches!(index[id].action, Action::AcceptOwnership(_))
                        && live(id)
                        && !blocked.contains(id)
                        && bases[id].tenure == tenure
                })
                .collect();
            if candidates.is_empty() {
                break;
            }
            let removals: BTreeSet<_> = candidates
                .iter()
                .filter_map(|id| rival_removals.get(id))
                .flatten()
                .copied()
                .collect();
            let mut claimants: BTreeSet<_> = candidates.iter().map(|id| index[id].issuer).collect();
            if !removals.is_empty() {
                claimants.insert(tenure.0);
            }
            if claimants.len() > 1 {
                classified.dispute = Some(Dispute {
                    claimants,
                    claims: candidates.union(&removals).copied().collect(),
                });
                break;
            }
            let recipient = *claimants.first().expect("one claimant");
            completed.extend(candidates);
            tenure = (recipient, tenure.1 + 1);
        }

        // 4. While ownership is disputed, the claims wait and every management
        // fact issued after any of them waits too.
        let claims = classified
            .dispute
            .as_ref()
            .map(|dispute| dispute.claims.clone())
            .unwrap_or_default();
        for id in included {
            if claims.contains(id)
                || (index[id].action.manages() && !bases[id].ancestors.is_disjoint(&claims))
            {
                classified.disputed.insert(*id);
            }
        }

        // 5. The transfer line: the offerer's facts concurrent with an
        // acceptance that need more than the former Owner keeps are void.
        let mut line = BTreeSet::new();
        for id in completed.iter().chain(claims.iter()) {
            let Action::AcceptOwnership(offer) = index[id].action else {
                continue;
            };
            let (offerer, offerer_generation, _) = offer_terms(index[&offer]);
            for other in included {
                let fact = index[other];
                if fact.issuer == offerer
                    && fact.issuer_generation == offerer_generation
                    && concurrent(id, other)
                    && !matches!(
                        fact.action,
                        Action::Leave
                            | Action::YieldOwnership
                            | Action::OfferOwnership(_)
                            | Action::AcceptOwnership(_)
                    )
                    && !claims.contains(other)
                    && !permits(former_owner_role(), fact.action, bases[other].target_role)
                {
                    line.insert(*other);
                }
            }
        }
        classified.outside_line.extend(line);

        // 6. The removal line: a member's facts concurrent with an effective
        // removal or demotion of it, needing more than the role it keeps.
        let mut line = BTreeSet::new();
        for id in included {
            if !matches!(index[id].action, Action::Remove | Action::SetRole(_))
                || !live(id)
                || classified.outside_line.contains(id)
                || classified.disputed.contains(id)
            {
                continue;
            }
            let Some((member, generation, keeps)) = bases[id].ends else {
                continue;
            };
            for other in included {
                let fact = index[other];
                if fact.issuer == member
                    && fact.issuer_generation == generation
                    && concurrent(id, other)
                    && !matches!(
                        fact.action,
                        Action::Leave | Action::YieldOwnership | Action::AcceptOwnership(_)
                    )
                    && !keeps
                        .is_some_and(|role| permits(role, fact.action, bases[other].target_role))
                {
                    line.insert(*other);
                }
            }
        }
        classified.outside_line.extend(line);
        classified
    }
}

/// Offerer, offerer generation and recipient generation of an offer fact.
fn offer_terms(offer: &Fact) -> (Profile, Generation, Generation) {
    let Action::OfferOwnership(recipient_generation) = offer.action else {
        unreachable!("a basis-authorized acceptance names a standing offer")
    };
    (offer.issuer, offer.issuer_generation, recipient_generation)
}

/// The membership a basis-authorized removal or demotion lowers, if any.
/// Leave and Yield are the member's own and draw no line; an acceptance's
/// line over the offerer is drawn from the offer's terms in `classify`.
fn ending(
    view: &Projection,
    fact: &Fact,
    target_role: Option<Role>,
) -> Option<(Profile, Generation, Option<Role>)> {
    let generation = view
        .members
        .get(&fact.target)
        .map(|member| member.generation);
    match fact.action {
        Action::Remove => Some((fact.target, generation?, None)),
        Action::SetRole(role) if target_role.is_some_and(|old| role < old) => {
            Some((fact.target, generation?, Some(role)))
        }
        _ => None,
    }
}

/// Dependency-ready replay, one fact at a time: reductions first, then stable
/// fact ID, re-evaluating the ready set after each fact.
fn replay(
    initial: Members,
    included: &BTreeSet<FactId>,
    index: &BTreeMap<FactId, &Fact>,
    bases: &BTreeMap<FactId, Basis>,
    classified: &Classified,
) -> Projection {
    let mut result = Projection {
        members: initial,
        outcomes: BTreeMap::new(),
        order: Vec::new(),
        invitations: BTreeMap::new(),
        offers: BTreeMap::new(),
        transfers: 0,
        dispute: None,
    };
    let mut remaining = included.clone();
    while !remaining.is_empty() {
        let id = *remaining
            .iter()
            .filter(|id| {
                bases[id]
                    .ancestors
                    .iter()
                    .all(|ancestor| result.outcomes.contains_key(ancestor))
            })
            .min_by_key(|id| (!bases[id].reducing, **id))
            .expect("complete acyclic closure has a ready fact");
        let fact = index[&id];
        let outcome = if let Err(reason) = bases[&id].outcome {
            Outcome::RejectedAtBasis(reason)
        } else if classified.yielded.contains(&id) {
            Outcome::RejectedAtProjection(Refusal::Yielded)
        } else if classified.outside_line.contains(&id) {
            Outcome::RejectedAtProjection(Refusal::OutsideRemovalLine)
        } else if classified.disputed.contains(&id) {
            Outcome::RejectedAtProjection(Refusal::OwnershipDisputed)
        } else if let Action::Issue(invitation, offered) = fact.action {
            // Causal-basis authorization only. Current issuer standing is
            // a redemption question, so a demoted issuer can requalify.
            result
                .invitations
                .entry(invitation)
                .or_default()
                .issued
                .insert(fact.id, (fact.issuer, fact.issuer_generation, offered));
            Outcome::Applied
        } else if let Action::Cancel(invitation) = fact.action {
            result
                .invitations
                .entry(invitation)
                .or_default()
                .cancelled
                .insert(fact.id);
            Outcome::Applied
        } else if let Action::YieldOwnership = fact.action {
            // Authorized at the basis only; its withdrawal is already part of
            // the classification. A yielded recipient takes its new role if
            // it is still an active, non-Owner member of the same generation.
            if bases[&id].yields_acceptance {
                if let Some(member) = result.members.get_mut(&fact.issuer) {
                    if member.generation == fact.issuer_generation
                        && member.role.is_some()
                        && member.role != Some(Role::Owner)
                    {
                        member.role = Some(yielded_claimant_role());
                        member.predecessor = Some(fact.id);
                    }
                }
            }
            Outcome::Applied
        } else if let Err(reason) = check(&result, fact) {
            Outcome::RejectedAtProjection(reason)
        } else {
            apply(&mut result, fact);
            Outcome::Applied
        };
        result.order.push(id);
        result.outcomes.insert(id, outcome);
        remaining.remove(&id);
    }
    result
}

/// Iterative traversal keeps deep malicious dependency chains off the call stack.
fn collect(
    id: FactId,
    index: &BTreeMap<FactId, &Fact>,
    ancestors: &mut BTreeSet<FactId>,
    missing: &mut BTreeSet<FactId>,
    active: &mut BTreeSet<FactId>,
    complete: &mut BTreeSet<FactId>,
) -> bool {
    let mut stack = vec![(id, false)];
    let mut cyclic = false;
    while let Some((id, leaving)) = stack.pop() {
        if leaving {
            active.remove(&id);
            complete.insert(id);
        } else if active.contains(&id) {
            cyclic = true;
        } else if !complete.contains(&id) {
            ancestors.insert(id);
            if let Some(fact) = index.get(&id) {
                active.insert(id);
                stack.push((id, true));
                stack.extend(
                    fact.dependencies
                        .iter()
                        .rev()
                        .map(|dependency| (*dependency, false)),
                );
            } else {
                missing.insert(id);
            }
        }
    }
    cyclic
}

/// Authorization against one view: a fact's causal basis, or the projection
/// while replaying. A basis view carries the dispute; a replay view does not,
/// because the freeze of concurrent facts is decided by the classification.
fn check(view: &Projection, fact: &Fact) -> Result<(), Refusal> {
    let members = &view.members;
    let issuer = members.get(&fact.issuer).ok_or(Refusal::IssuerInactive)?;
    if issuer.generation != fact.issuer_generation {
        return Err(Refusal::IssuerGeneration);
    }
    let role = issuer.role.ok_or(Refusal::IssuerInactive)?;
    if fact.action.self_only()
        && (fact.issuer != fact.target || (fact.action != Action::Leave && fact.expected.is_some()))
    {
        return Err(Refusal::LeaveOtherMember);
    }
    if let Some(dispute) = &view.dispute {
        // A claimant settles the dispute with a Yield before it can Leave.
        if fact.action.manages()
            || (fact.action == Action::Leave && dispute.claimants.contains(&fact.issuer))
        {
            return Err(Refusal::OwnershipDisputed);
        }
    }
    let target = members.get(&fact.target);
    let target_role = target.and_then(|member| member.role);
    let allowed = |refusal| {
        if permits(role, fact.action, target_role) {
            Ok(())
        } else {
            Err(refusal)
        }
    };
    match fact.action {
        Action::SetAppearance | Action::Issue(..) | Action::Cancel(_) => {
            return allowed(Refusal::NotPermitted);
        }
        Action::YieldOwnership => {
            return if view
                .dispute
                .as_ref()
                .is_some_and(|dispute| dispute.claimants.contains(&fact.issuer))
            {
                Ok(())
            } else {
                Err(Refusal::NotClaimant)
            };
        }
        Action::OfferOwnership(generation) => {
            allowed(Refusal::NotPermitted)?;
            if fact.target == fact.issuer || fact.expected.is_some() {
                return Err(Refusal::OfferTarget);
            }
            return match target {
                Some(member) if member.role.is_some() => {
                    if member.generation == generation {
                        Ok(())
                    } else {
                        Err(Refusal::TargetGeneration)
                    }
                }
                _ if ownership_recipient_must_be_member() => Err(Refusal::OfferTarget),
                _ => Ok(()),
            };
        }
        Action::WithdrawOwnership(offer) => {
            allowed(Refusal::NotPermitted)?;
            return match view.offers.get(&offer) {
                Some(standing)
                    if standing.offerer == fact.issuer
                        && standing.offerer_generation == fact.issuer_generation =>
                {
                    Ok(())
                }
                _ => Err(Refusal::OfferNotStanding),
            };
        }
        Action::AcceptOwnership(offer) => {
            return match view.offers.get(&offer) {
                Some(standing)
                    if standing.recipient == fact.issuer
                        && standing.recipient_generation == fact.issuer_generation
                        && owner_of(members) == standing.offerer
                        && members[&standing.offerer].generation == standing.offerer_generation =>
                {
                    Ok(())
                }
                _ => Err(Refusal::OfferNotStanding),
            };
        }
        Action::Grant(_) | Action::SetRole(_) | Action::Remove | Action::Leave => {}
    }
    match (target, fact.expected) {
        (None, None) => {}
        (Some(member), Some(expected)) if member.generation == expected.generation => {
            if member.predecessor != expected.predecessor {
                return Err(Refusal::TargetPredecessor);
            }
        }
        _ => return Err(Refusal::TargetGeneration),
    }
    match fact.action {
        Action::Grant(_) if target_role.is_some() => Err(Refusal::TargetAlreadyActive),
        Action::SetRole(_) | Action::Remove | Action::Leave if target_role.is_none() => {
            Err(Refusal::TargetInactive)
        }
        Action::SetRole(_) | Action::Remove if target_role == Some(Role::Owner) => {
            Err(Refusal::OwnerProtected)
        }
        Action::Leave => allowed(Refusal::OwnerCannotLeave),
        _ => allowed(Refusal::NotPermitted),
    }
}

fn apply(result: &mut Projection, fact: &Fact) {
    let members = &mut result.members;
    match fact.action {
        Action::SetAppearance | Action::Issue(..) | Action::Cancel(_) | Action::YieldOwnership => {}
        Action::OfferOwnership(recipient_generation) => {
            result.offers.insert(
                fact.id,
                Offer {
                    offerer: fact.issuer,
                    offerer_generation: fact.issuer_generation,
                    recipient: fact.target,
                    recipient_generation,
                },
            );
        }
        Action::WithdrawOwnership(offer) => {
            result.offers.remove(&offer);
        }
        Action::AcceptOwnership(offer) => {
            let offer = result.offers[&offer];
            for (profile, role) in [
                (offer.recipient, Role::Owner),
                (offer.offerer, former_owner_role()),
            ] {
                let member = members.get_mut(&profile).expect("checked member");
                member.role = Some(role);
                member.predecessor = Some(fact.id);
            }
            // Offers belong to the tenure that made them.
            result.offers.clear();
            result.transfers += 1;
        }
        Action::Grant(role) => {
            members.insert(
                fact.target,
                Membership {
                    generation: Generation::Granted(fact.id),
                    predecessor: Some(fact.id),
                    role: Some(role),
                },
            );
        }
        Action::SetRole(role) => {
            let member = members.get_mut(&fact.target).expect("checked member");
            member.role = Some(role);
            member.predecessor = Some(fact.id);
        }
        Action::Remove | Action::Leave => {
            let member = members.get_mut(&fact.target).expect("checked member");
            member.role = None;
            member.predecessor = Some(fact.id);
        }
    }
}

#[cfg(test)]
mod tests;
