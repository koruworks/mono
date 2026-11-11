// SPDX-License-Identifier: MPL-2.0

//! Executable collaboration governance model, not a signed-fact ingress API.
//!
//! Inputs stand for immutable, content-identified facts whose resource, Profile,
//! device binding and signatures have already been verified. Numeric identities
//! are finite-model symbols, not a wire encoding. See the crate README for the
//! rules, the ordering contract, the finite evidence and the production limits.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Profile(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct FactId(pub u64);

/// Finite-model symbol for one signed invitation instance. Never a bearer
/// token, wire identifier or claim slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Invitation(pub u64);

/// Ordered by authority. A workspace has exactly one Owner, or an ownership
/// dispute naming its claimants.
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
    /// Invitation policy; never advances a member predecessor or generation.
    /// Carries the role the invitation offers; see [`can_offer_role`].
    Issue(Invitation, Role),
    /// Terminal for the instance; judged against the Issue it has seen.
    Cancel(Invitation),
    Grant(Role),
    SetRole(Role),
    Remove,
    Leave,
    /// Transfer step 1: the Owner offers ownership to `target`, a current
    /// member, at the named membership generation.
    OfferOwnership(Generation),
    /// Step 2: the recipient of the named offer accepts. Inert by itself.
    AcceptOwnership(FactId),
    /// Step 3: the Owner confirms the named acceptance, which must be in its
    /// causal closure. Ownership moves when this applies, and only then.
    ConfirmOwnership(FactId),
    /// The Owner withdraws its named offer; meaningful only before a Confirm.
    WithdrawOwnership(FactId),
    /// A claimant in an ownership dispute withdraws its claim.
    YieldOwnership,
}

impl Action {
    /// Actions whose `target` must be the issuer itself and that carry no
    /// target expectation (Leave carries its own).
    fn self_only(&self) -> bool {
        matches!(
            self,
            Action::Leave
                | Action::AcceptOwnership(_)
                | Action::ConfirmOwnership(_)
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
    /// A self-only action names someone else, or carries an expectation.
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
    /// More than one distinct applied definition of one instance.
    InvitationConflict,
    InvitationCancelled,
    /// Issued under authority that an applied fact concurrent with it ended
    /// or reduced (a removal, a demotion, or the issuer's own Confirm).
    OutsideRemovalLine,
    /// Owner-level authority is suspended by an open ownership dispute.
    OwnershipDisputed,
    /// A claim its claimant withdrew with a Yield.
    Yielded,
    /// The named offer or acceptance is not standing for this issuer.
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

/// Two applied Confirms of one tenure, neither in the other's closure, whose
/// recipients each survive the other's world. While it lasts nobody holds the
/// Owner role, Owner-level authority is suspended, everything else continues.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Dispute {
    /// The Owner of the tenure, who signed the rival Confirms.
    pub owner: Profile,
    pub claimants: BTreeSet<Profile>,
    /// The rival Confirms.
    pub claims: BTreeSet<FactId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Projection {
    pub members: Members,
    pub outcomes: BTreeMap<FactId, Outcome>,
    /// The deterministic traversal, including refused facts.
    pub order: Vec<FactId>,
    /// Derived from applied Issue/Cancel facts only.
    pub invitations: BTreeMap<Invitation, InvitationState>,
    /// Offers made by the current Owner, not withdrawn and not yet confirmed.
    pub offers: BTreeMap<FactId, Offer>,
    /// Applied acceptances, by acceptance, naming their offer.
    pub acceptances: BTreeMap<FactId, FactId>,
    /// Applied Confirms; with the Owner it names the current tenure.
    pub transfers: u64,
    pub dispute: Option<Dispute>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InvitationState {
    /// Every applied Issue fact for this instance, with its issuer and that
    /// issuer's membership generation. Both records of a conflict remain.
    pub issued: BTreeMap<FactId, (Profile, Generation, Role)>,
    /// Every applied Cancel. Any one is terminal for the instance.
    pub cancelled: BTreeSet<FactId>,
}

impl Projection {
    /// The Owner, or None while an ownership dispute is open: then nobody is
    /// the acting Owner and [`Projection::dispute`] names the claimants.
    pub fn owner(&self) -> Option<Profile> {
        if self.dispute.is_some() {
            None
        } else {
            owner_of(&self.members)
        }
    }

    /// New-redemption eligibility at this projection's cut. Exact replay of an
    /// already durable result never asks this question again. During a
    /// dispute an invitation keeps working if its issuer may still give the
    /// role without Owner authority.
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
        if self.dispute.is_some() && dispute_suspends(Action::Grant(*offered), None) {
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

/// Who may issue or cancel an invitation, and sign a redeeming Grant within
/// [`can_offer_role`].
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

/// Open product question (Q41, R6): which invitations a member may cancel.
/// Default: one offering a role the canceller may itself offer, so the Owner
/// cancels any and an Admin only Editor and Viewer invitations.
pub fn can_cancel_invitation(canceller: Role, offered: Role) -> bool {
    can_offer_role(canceller, offered)
}

pub fn can_set_appearance(role: Role) -> bool {
    matches!(role, Role::Owner)
}

/// Offer, confirm and withdraw ownership.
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

/// Whether an action on a target holding `target` needs Owner authority:
/// the Owner may take it and an Admin may not.
pub fn needs_owner_authority(action: Action, target: Option<Role>) -> bool {
    permits(Role::Owner, action, target) && !permits(Role::Admin, action, target)
}

/// Open product question (Q41, R4): what an open ownership dispute suspends.
/// Default: exactly the actions that need Owner authority. Admin-level and
/// member-level actions continue and are judged normally.
pub fn dispute_suspends(action: Action, target: Option<Role>) -> bool {
    needs_owner_authority(action, target)
}

/// Open product question: what the former Owner becomes once a Confirm
/// stands, and how its acts are judged during a dispute. Default: Admin.
pub fn former_owner_role() -> Role {
    Role::Admin
}

/// Open product question: whether ownership may be offered to someone who is
/// not a current member. Default: no. Turning it on is fail-closed but not a
/// feature: an acceptance still requires an active member at the offered
/// generation, so such an offer could never be accepted until designed.
pub fn ownership_recipient_must_be_member() -> bool {
    true
}

/// Open product question (Q41, R5): whether "seen by the Owner" means seen by
/// any of the Owner's facts concurrent with a removal, not only by the
/// removing fact. Default: yes.
pub fn owner_sight_spans_devices() -> bool {
    true
}

/// The permission matrix alone, from the issuer's role and the target's role
/// at the time: no generation, predecessor or offer state.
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
        Action::OfferOwnership(_) | Action::ConfirmOwnership(_) | Action::WithdrawOwnership(_) => {
            can_transfer_ownership(role)
        }
        Action::AcceptOwnership(_) | Action::YieldOwnership => true,
    }
}

fn owner_of(members: &Members) -> Option<Profile> {
    let mut owners = members
        .iter()
        .filter(|(_, member)| member.role == Some(Role::Owner))
        .map(|(profile, _)| *profile);
    let owner = owners.next();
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
    issuer_role: Option<Role>,
    /// Owner and applied Confirms at the basis; None while disputed there.
    tenure: Option<(Profile, u64)>,
    /// For a Yield: the claims in the dispute it saw whose recipient it is.
    claims_seen: BTreeSet<FactId>,
    target_role: Option<Role>,
    /// For a removal or demotion: the member and the generation it lowers.
    ends: Option<(Profile, Generation)>,
}

/// One tenure of the settled chain: its Owner and, once it has ended, the
/// standing Confirms that ended it (more than one only if they agree on the
/// recipient).
struct Tenure {
    owner: Profile,
    count: u64,
    confirms: BTreeSet<FactId>,
}

/// The order-independent part of one evaluation: the settled tenure chain,
/// the dispute, which facts carry live Owner authority, and the facts an
/// Owner's removal must be ordered after (R5).
#[derive(Default)]
struct Classified {
    yielded: BTreeSet<FactId>,
    dispute: Option<Dispute>,
    owner_live: BTreeSet<FactId>,
    /// The live facts allowed to order a removal after what they saw (R5),
    /// or to order a raise after the window of a lowering: narrowed to the
    /// ones that apply, until every one that remains does.
    sighted: BTreeSet<FactId>,
    seen_first: BTreeMap<FactId, BTreeSet<FactId>>,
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
            let issuer_role = view
                .members
                .get(&fact.issuer)
                .and_then(|member| member.role);
            let target_role = view
                .members
                .get(&fact.target)
                .and_then(|member| member.role);
            let claims_seen = match (&fact.action, &view.dispute) {
                (Action::YieldOwnership, Some(dispute)) => dispute
                    .claims
                    .iter()
                    .copied()
                    .filter(|claim| recipient_of(*claim, &index) == Some(fact.issuer))
                    .collect(),
                _ => BTreeSet::new(),
            };
            let generation = view
                .members
                .get(&fact.target)
                .map(|member| member.generation);
            let ends = match fact.action {
                Action::Remove => generation.map(|generation| (fact.target, generation)),
                Action::SetRole(role) if target_role.is_some_and(|old| role < old) => {
                    generation.map(|generation| (fact.target, generation))
                }
                _ => None,
            }
            .filter(|_| outcome.is_ok());
            let reducing = match fact.action {
                Action::Remove | Action::Leave | Action::ConfirmOwnership(_) => true,
                Action::SetRole(role) => target_role.is_some_and(|old| role < old),
                _ => false,
            };
            bases.insert(
                id,
                Basis {
                    ancestors,
                    outcome,
                    reducing,
                    issuer_role,
                    tenure: view.owner().map(|owner| (owner, view.transfers)),
                    claims_seen,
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
        let mut classified = self.classify(included, index, bases);
        classified.sighted = classified.owner_live.clone();
        loop {
            constrain(&mut classified, included, index, bases);
            let mut projection = replay(self.initial.clone(), included, index, bases, &classified);
            // Only facts that apply may order others (R2): narrow and replay
            // again until every fact that orders others applies.
            let sighted: BTreeSet<FactId> = classified
                .sighted
                .iter()
                .copied()
                .filter(|id| projection.outcomes.get(id) == Some(&Outcome::Applied))
                .collect();
            if sighted == classified.sighted {
                projection.dispute = classified.dispute;
                return projection;
            }
            classified.sighted = sighted;
        }
    }

    fn classify(
        &self,
        included: &BTreeSet<FactId>,
        index: &BTreeMap<FactId, &Fact>,
        bases: &BTreeMap<FactId, Basis>,
    ) -> Classified {
        let lawful = |id: &FactId| bases[id].outcome.is_ok();
        let mut classified = Classified::default();

        // 1. A Yield withdraws its issuer's claims in the dispute it saw.
        for id in included {
            if matches!(index[id].action, Action::YieldOwnership) && lawful(id) {
                classified
                    .yielded
                    .extend(bases[id].claims_seen.intersection(included));
            }
        }

        // 2. The tenure chain, from the initial Owner. A tenure's Confirms are
        // its Owner's basis-lawful, unyielded Confirms. One recipient moves
        // ownership on. Several recipients are rivals only if each survives
        // as a member in the world where the other's Confirm stands; a
        // rival that does not is not a claim, and if exactly one recipient
        // is credible its Confirm stands. Otherwise: a dispute.
        let mut chain = vec![Tenure {
            owner: owner_of(&self.initial).expect("one initial Owner"),
            count: 0,
            confirms: BTreeSet::new(),
        }];
        loop {
            let (owner, count) = {
                let last = chain.last().expect("chain");
                (last.owner, last.count)
            };
            let mut by_recipient: BTreeMap<Profile, BTreeSet<FactId>> = BTreeMap::new();
            for id in included {
                if matches!(index[id].action, Action::ConfirmOwnership(_))
                    && lawful(id)
                    && !classified.yielded.contains(id)
                    && bases[id].tenure == Some((owner, count))
                {
                    let recipient = recipient_of(*id, index).expect("lawful Confirm");
                    by_recipient.entry(recipient).or_default().insert(*id);
                }
            }
            if by_recipient.is_empty() {
                break;
            }
            let stands = if by_recipient.len() == 1 {
                by_recipient.keys().next().copied()
            } else {
                let credible: Vec<Profile> = by_recipient
                    .keys()
                    .copied()
                    .filter(|recipient| {
                        let generation = offered_generation(
                            *by_recipient[recipient].first().expect("one"),
                            index,
                        );
                        by_recipient
                            .keys()
                            .filter(|other| *other != recipient)
                            .all(|other| {
                                let world = self.world(included, &by_recipient, *other, bases);
                                let projection = self.evaluate(&world, index, bases);
                                projection.members.get(recipient).is_some_and(|member| {
                                    member.role.is_some() && Some(member.generation) == generation
                                })
                            })
                    })
                    .collect();
                if credible.len() == 1 {
                    Some(credible[0])
                } else {
                    let claimants: BTreeSet<Profile> = if credible.is_empty() {
                        by_recipient.keys().copied().collect()
                    } else {
                        credible.into_iter().collect()
                    };
                    let claims = claimants
                        .iter()
                        .flat_map(|recipient| by_recipient[recipient].iter().copied())
                        .collect();
                    classified.dispute = Some(Dispute {
                        owner,
                        claimants,
                        claims,
                    });
                    None
                }
            };
            let Some(recipient) = stands else {
                break;
            };
            chain.last_mut().expect("chain").confirms = by_recipient[&recipient].clone();
            chain.push(Tenure {
                owner: recipient,
                count: count + 1,
                confirms: BTreeSet::new(),
            });
        }

        // 3. Live Owner authority: a fact by the Owner of a tenure of the
        // chain, at that tenure, that the tenure's ending Confirm saw (or the
        // Confirm itself), or any such fact of the current tenure. During a
        // dispute only what a claim saw. Everything else by a former Owner is
        // judged with the role it then holds.
        let current = chain.len() - 1;
        for id in included {
            let basis = &bases[id];
            let Some((owner, count)) = basis.tenure else {
                continue;
            };
            if basis.outcome.is_err()
                || basis.issuer_role != Some(Role::Owner)
                || index[id].issuer != owner
            {
                continue;
            }
            let Some(tenure) = chain.get(count as usize) else {
                continue;
            };
            if tenure.owner != owner {
                continue;
            }
            let seen_by = |confirms: &BTreeSet<FactId>| {
                confirms.contains(id)
                    || confirms
                        .iter()
                        .any(|confirm| bases[confirm].ancestors.contains(id))
            };
            let live = if (count as usize) < current {
                seen_by(&tenure.confirms)
            } else {
                match &classified.dispute {
                    Some(dispute) => seen_by(&dispute.claims),
                    None => true,
                }
            };
            if live {
                classified.owner_live.insert(*id);
            }
        }

        classified
    }

    /// The world in which `kept`'s Confirms are the tenure's only ones: the
    /// other recipients' Confirms and everything after them are absent.
    fn world(
        &self,
        included: &BTreeSet<FactId>,
        by_recipient: &BTreeMap<Profile, BTreeSet<FactId>>,
        kept: Profile,
        bases: &BTreeMap<FactId, Basis>,
    ) -> BTreeSet<FactId> {
        let removed: BTreeSet<FactId> = by_recipient
            .iter()
            .filter(|(recipient, _)| **recipient != kept)
            .flat_map(|(_, confirms)| confirms.iter().copied())
            .collect();
        included
            .iter()
            .copied()
            .filter(|id| !removed.contains(id) && bases[id].ancestors.is_disjoint(&removed))
            .collect()
    }
}

/// Ordering constraints, from live facts that are still sighted (those that
/// apply, once narrowed):
///
/// - R5: a live removal or demotion of a member is ordered after that
///   member's facts which a sighted fact of the same Owner and tenure,
///   concurrent with the removal, has seen;
/// - the line holds whatever comes later: a sighted fact raising a member
///   again (a promotion, or a Confirm making it Owner) is ordered after that
///   member's facts concurrent with the live fact that had lowered it, so
///   those are judged while it is lowered.
fn constrain(
    classified: &mut Classified,
    included: &BTreeSet<FactId>,
    index: &BTreeMap<FactId, &Fact>,
    bases: &BTreeMap<FactId, Basis>,
) {
    let concurrent = |a: &FactId, b: &FactId| {
        a != b && !bases[a].ancestors.contains(b) && !bases[b].ancestors.contains(a)
    };
    let mut seen_first: BTreeMap<FactId, BTreeSet<FactId>> = BTreeMap::new();
    if owner_sight_spans_devices() {
        for id in &classified.owner_live {
            let Some((member, generation)) = bases[id].ends else {
                continue;
            };
            let mut seen = BTreeSet::new();
            for other in &classified.sighted {
                if other == id
                    || index[other].issuer != index[id].issuer
                    || bases[other].tenure != bases[id].tenure
                    || !concurrent(id, other)
                {
                    continue;
                }
                for ancestor in &bases[other].ancestors {
                    let fact = index[ancestor];
                    if fact.issuer == member
                        && fact.issuer_generation == generation
                        && concurrent(id, ancestor)
                    {
                        seen.insert(*ancestor);
                        seen.extend(bases[ancestor].ancestors.iter().copied());
                    }
                }
            }
            seen.retain(|fact| included.contains(fact) && concurrent(id, fact));
            if !seen.is_empty() {
                seen_first.entry(*id).or_default().extend(seen);
            }
        }
    }
    let mut endings: Vec<(FactId, Profile, Generation)> = Vec::new();
    for id in &classified.owner_live {
        if let Some((member, generation)) = bases[id].ends {
            endings.push((*id, member, generation));
        }
        if matches!(index[id].action, Action::ConfirmOwnership(_)) {
            endings.push((*id, index[id].issuer, index[id].issuer_generation));
        }
    }
    for raise in &classified.sighted {
        let raised = match index[raise].action {
            Action::SetRole(role) if bases[raise].target_role.is_some_and(|old| old < role) => {
                Some(index[raise].target)
            }
            Action::ConfirmOwnership(_) => recipient_of(*raise, index),
            _ => None,
        };
        let Some(raised) = raised else {
            continue;
        };
        for (ending, member, generation) in &endings {
            if *member != raised || !bases[raise].ancestors.contains(ending) {
                continue;
            }
            let mut window = BTreeSet::new();
            for id in included {
                let fact = index[id];
                if fact.issuer == *member
                    && fact.issuer_generation == *generation
                    && concurrent(id, ending)
                    && concurrent(id, raise)
                {
                    window.insert(*id);
                    window.extend(
                        bases[id]
                            .ancestors
                            .iter()
                            .copied()
                            .filter(|ancestor| concurrent(ancestor, raise)),
                    );
                }
            }
            if !window.is_empty() {
                seen_first.entry(*raise).or_default().extend(window);
            }
        }
    }
    classified.seen_first = seen_first;
}

/// The recipient of a Confirm, through its acceptance.
fn recipient_of(confirm: FactId, index: &BTreeMap<FactId, &Fact>) -> Option<Profile> {
    let Action::ConfirmOwnership(acceptance) = index.get(&confirm)?.action else {
        return None;
    };
    Some(index.get(&acceptance)?.issuer)
}

/// The recipient generation a Confirm's offer named.
fn offered_generation(confirm: FactId, index: &BTreeMap<FactId, &Fact>) -> Option<Generation> {
    let Action::ConfirmOwnership(acceptance) = index.get(&confirm)?.action else {
        return None;
    };
    let Action::AcceptOwnership(offer) = index.get(&acceptance)?.action else {
        return None;
    };
    let Action::OfferOwnership(generation) = index.get(&offer)?.action else {
        return None;
    };
    Some(generation)
}

/// Replay priority, highest first. A fact refused at its own basis comes
/// last and so never draws its past forward. Then live Owner authority,
/// later tenures before earlier ones and a Confirm first within its tenure;
/// then facts by a member holding management authority at its basis; then
/// the rest. Within a class, reductions first, then stable fact ID.
fn priority(
    id: FactId,
    index: &BTreeMap<FactId, &Fact>,
    bases: &BTreeMap<FactId, Basis>,
    classified: &Classified,
) -> (bool, u8, u64, bool, bool, Reverse<FactId>) {
    let basis = &bases[&id];
    let live = classified.owner_live.contains(&id);
    // A class for ordering only, never an authorization.
    let class = if live {
        2
    } else if basis.issuer_role.is_some_and(can_manage_invitations) {
        1
    } else {
        0
    };
    let count = if live {
        basis.tenure.map_or(0, |tenure| tenure.1)
    } else {
        0
    };
    let confirm = live && matches!(index[&id].action, Action::ConfirmOwnership(_));
    (
        basis.outcome.is_ok(),
        class,
        count,
        confirm,
        basis.reducing,
        Reverse(id),
    )
}

/// The next fact: the highest-priority pending fact, reached through its own
/// pending ancestors (and, for a live removal, the facts it is ordered after),
/// highest priority first, so that a high-priority fact is replayed as early
/// as its past allows.
fn select(
    pending: &BTreeSet<FactId>,
    index: &BTreeMap<FactId, &Fact>,
    bases: &BTreeMap<FactId, Basis>,
    classified: &Classified,
) -> FactId {
    let key = |id: &FactId| priority(*id, index, bases, classified);
    let mut target = *pending.iter().max_by_key(|id| key(id)).expect("pending");
    let mut visited = BTreeSet::from([target]);
    loop {
        let before = |candidate: &FactId| {
            bases[&target].ancestors.contains(candidate)
                || classified
                    .seen_first
                    .get(&target)
                    .is_some_and(|seen| seen.contains(candidate))
        };
        let next = pending
            .iter()
            .filter(|candidate| before(candidate) && !visited.contains(candidate))
            .max_by_key(|id| key(id));
        match next {
            Some(next) => {
                target = *next;
                visited.insert(target);
            }
            None => break,
        }
    }
    if pending
        .iter()
        .any(|candidate| bases[&target].ancestors.contains(candidate))
    {
        // An ordering preference closed a loop: fall back to the
        // highest-priority fact whose own past is complete.
        target = *pending
            .iter()
            .filter(|id| bases[id].ancestors.is_disjoint(pending))
            .max_by_key(|id| key(id))
            .expect("complete acyclic closure has a ready fact");
    }
    target
}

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
        acceptances: BTreeMap::new(),
        transfers: 0,
        dispute: None,
    };
    let concurrent = |a: &FactId, b: &FactId| {
        a != b && !bases[a].ancestors.contains(b) && !bases[b].ancestors.contains(a)
    };
    let claims = classified
        .dispute
        .as_ref()
        .map(|dispute| dispute.claims.clone())
        .unwrap_or_default();
    // Applied facts that lowered a member's authority, for naming refusals.
    let mut lowered: Vec<(FactId, Profile)> = Vec::new();
    let mut replayed_claims = 0;
    let mut pending = included.clone();
    while !pending.is_empty() {
        let id = select(&pending, index, bases, classified);
        pending.remove(&id);
        let fact = index[&id];
        let outcome = if let Err(reason) = bases[&id].outcome {
            Outcome::RejectedAtBasis(reason)
        } else if classified.yielded.contains(&id) {
            Outcome::RejectedAtProjection(Refusal::Yielded)
        } else if claims.contains(&id) {
            // Once every rival Confirm has been replayed (each after its own
            // past, with the Owner still the Owner) the dispute is open: from
            // here on the tenure's Owner is judged with the former-Owner role.
            replayed_claims += 1;
            if replayed_claims == claims.len() {
                let owner = classified.dispute.as_ref().expect("dispute").owner;
                if let Some(member) = result.members.get_mut(&owner) {
                    member.role = Some(former_owner_role());
                    member.predecessor = Some(id);
                    lowered.push((id, owner));
                }
            }
            Outcome::RejectedAtProjection(Refusal::OwnershipDisputed)
        } else if let Action::YieldOwnership = fact.action {
            // Authorized at the basis only; its withdrawal is part of the
            // classification. It changes no membership.
            Outcome::Applied
        } else {
            match check(&result, fact) {
                Ok(()) => {
                    match fact.action {
                        Action::Remove | Action::SetRole(_) if bases[&id].ends.is_some() => {
                            lowered.push((id, fact.target));
                        }
                        Action::ConfirmOwnership(_) => lowered.push((id, fact.issuer)),
                        _ => {}
                    }
                    apply(&mut result, fact);
                    Outcome::Applied
                }
                Err(reason) => {
                    let after_claim = !bases[&id].ancestors.is_disjoint(&claims);
                    let outside = lowered
                        .iter()
                        .any(|(by, member)| *member == fact.issuer && concurrent(by, &id));
                    Outcome::RejectedAtProjection(if after_claim {
                        Refusal::OwnershipDisputed
                    } else if outside {
                        Refusal::OutsideRemovalLine
                    } else {
                        reason
                    })
                }
            }
        };
        result.order.push(id);
        result.outcomes.insert(id, outcome);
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
/// because during replay a disputed tenure simply has no Owner.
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
    let target = members.get(&fact.target);
    let target_role = target.and_then(|member| member.role);
    if let Some(dispute) = &view.dispute {
        // A claimant settles the dispute with a Yield before it can Leave.
        if dispute_suspends(fact.action, target_role)
            || (fact.action == Action::Leave && dispute.claimants.contains(&fact.issuer))
        {
            return Err(Refusal::OwnershipDisputed);
        }
    }
    let allowed = |refusal| {
        if permits(role, fact.action, target_role) {
            Ok(())
        } else {
            Err(refusal)
        }
    };
    match fact.action {
        Action::SetAppearance | Action::Issue(..) => return allowed(Refusal::NotPermitted),
        Action::Cancel(invitation) => {
            allowed(Refusal::NotPermitted)?;
            // R6: judged against the Issues it has seen.
            let issued = view
                .invitations
                .get(&invitation)
                .map(|state| &state.issued)
                .filter(|issued| !issued.is_empty())
                .ok_or(Refusal::InvitationUnknown)?;
            return if issued
                .values()
                .all(|(_, _, offered)| can_cancel_invitation(role, *offered))
            {
                Ok(())
            } else {
                Err(Refusal::NotPermitted)
            };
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
                        && standing.recipient_generation == fact.issuer_generation =>
                {
                    Ok(())
                }
                _ => Err(Refusal::OfferNotStanding),
            };
        }
        Action::ConfirmOwnership(acceptance) => {
            allowed(Refusal::NotPermitted)?;
            let standing = view
                .acceptances
                .get(&acceptance)
                .and_then(|offer| view.offers.get(offer))
                .filter(|standing| {
                    standing.offerer == fact.issuer
                        && standing.offerer_generation == fact.issuer_generation
                })
                .ok_or(Refusal::OfferNotStanding)?;
            return match members.get(&standing.recipient) {
                Some(member)
                    if member.role.is_some()
                        && member.generation == standing.recipient_generation =>
                {
                    Ok(())
                }
                _ => Err(Refusal::TargetInactive),
            };
        }
        Action::Grant(_) | Action::SetRole(_) | Action::Remove | Action::Leave => {}
    }
    match (target, fact.expected) {
        (None, None) => {}
        (Some(member), Some(expected)) if member.generation == expected.generation => {
            // A member's own Leave names only its generation: a concurrent
            // role change never keeps it in.
            if member.predecessor != expected.predecessor && fact.action != Action::Leave {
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
        Action::SetAppearance | Action::YieldOwnership => {}
        Action::Issue(invitation, offered) => {
            result
                .invitations
                .entry(invitation)
                .or_default()
                .issued
                .insert(fact.id, (fact.issuer, fact.issuer_generation, offered));
        }
        Action::Cancel(invitation) => {
            result
                .invitations
                .entry(invitation)
                .or_default()
                .cancelled
                .insert(fact.id);
        }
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
        Action::AcceptOwnership(offer) => {
            result.acceptances.insert(fact.id, offer);
        }
        Action::WithdrawOwnership(offer) => {
            result.offers.remove(&offer);
            result.acceptances.retain(|_, named| *named != offer);
        }
        Action::ConfirmOwnership(acceptance) => {
            let offer = result.offers[&result.acceptances[&acceptance]];
            for (profile, role) in [
                (offer.recipient, Role::Owner),
                (offer.offerer, former_owner_role()),
            ] {
                let member = members.get_mut(&profile).expect("checked member");
                member.role = Some(role);
                member.predecessor = Some(fact.id);
            }
            // Offers and acceptances belong to the tenure that made them.
            result.offers.clear();
            result.acceptances.clear();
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
