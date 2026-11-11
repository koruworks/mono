// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_collab_governance as model;

pub struct GovernanceProjection {
    pub appearance: Appearance,
    pub members: BTreeMap<ProfileId, (Generation, Option<FactId>, Option<Role>)>,
    pub outcomes: BTreeMap<FactId, Outcome>,
    pub order: Vec<FactId>,
    /// Instances with at least one applied Issue or Cancel. Format 1/2
    /// governance can carry none, so this is always empty there.
    pub invitations: BTreeMap<AdmissionInvitationId, InvitationState>,
    /// The claimants while ownership is disputed: two Confirms of one tenure,
    /// neither in the other's closure. Nobody holds the Owner role meanwhile
    /// and Owner-level authority is suspended; Admin-level work continues.
    pub dispute: Option<BTreeSet<ProfileId>>,
}

/// One applied (causal-basis authorized) invitation definition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IssuedInvitation {
    pub fact: FactId,
    pub issuer: Actor,
    pub issuer_generation: Generation,
    pub policy: InvitationPolicy,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InvitationState {
    /// Every applied definition; two or more is a retained conflict.
    pub issued: Vec<IssuedInvitation>,
    pub cancelled: bool,
    /// The reducer's new-redemption answer at this cut, not a durable result.
    pub redeemable: std::result::Result<FactId, koru_collab_governance::Refusal>,
}

impl GovernanceProjection {
    /// The single eligible definition whose issuer's exact generation may
    /// still offer its role at this cut, with no ownership dispute. Exact
    /// replay never asks this question.
    pub fn redeemable(
        &self,
        instance: AdmissionInvitationId,
    ) -> std::result::Result<&IssuedInvitation, koru_collab_governance::Refusal> {
        let state = self
            .invitations
            .get(&instance)
            .ok_or(koru_collab_governance::Refusal::InvitationUnknown)?;
        let fact = state.redeemable?;
        state
            .issued
            .iter()
            .find(|issued| issued.fact == fact)
            .ok_or(koru_collab_governance::Refusal::InvitationUnknown)
    }
    /// Current active role, if any. A tombstone keeps its generation.
    pub fn active_role(&self, profile: ProfileId) -> Option<Role> {
        self.members.get(&profile).and_then(|member| member.2)
    }
    /// The member holding the Owner role: exactly one, or None while
    /// [`GovernanceProjection::dispute`] names the claimants.
    pub fn owner(&self) -> Option<ProfileId> {
        self.members
            .iter()
            .find(|(_, member)| member.2 == Some(Role::Owner))
            .map(|(profile, _)| *profile)
    }
}

impl Governance {
    pub fn project(&self, authority: &dyn Authority) -> Result<GovernanceProjection> {
        self.verify(authority)?;
        let genesis = self.genesis()?;
        let facts = self.facts()?;
        let mut profiles = BTreeSet::from([genesis.body.basis.actor.profile]);
        let mut ids: BTreeSet<_> = facts.keys().copied().collect();
        let mut invitations = BTreeSet::new();
        for fact in facts.values() {
            profiles.insert(fact.body.actor.profile);
            ids.extend(&fact.body.dependencies);
            include_generation(&mut ids, fact.body.issuer_generation);
            match fact.body.action {
                Action::Grant {
                    target, expected, ..
                } => {
                    profiles.insert(target);
                    include_expected(&mut ids, expected);
                }
                Action::SetRole {
                    target, expected, ..
                }
                | Action::Remove { target, expected } => {
                    profiles.insert(target);
                    include_expected(&mut ids, Some(expected));
                }
                Action::Leave { expected } => include_expected(&mut ids, Some(expected)),
                Action::SetAppearance(_) | Action::YieldOwnership => {}
                Action::Issue(ref policy) => {
                    invitations.insert(policy.instance);
                }
                Action::Cancel { invitation } => {
                    invitations.insert(invitation);
                }
                Action::OfferOwnership { target, generation } => {
                    profiles.insert(target);
                    include_generation(&mut ids, generation);
                }
                Action::AcceptOwnership { offer } | Action::WithdrawOwnership { offer } => {
                    ids.insert(offer);
                }
                Action::ConfirmOwnership { acceptance } => {
                    ids.insert(acceptance);
                }
            }
        }
        let invitations: Vec<_> = invitations.into_iter().collect();
        let iid = |id: AdmissionInvitationId| {
            model::Invitation(
                invitations
                    .binary_search(&id)
                    .expect("interned invitation reference") as u64,
            )
        };
        // Lossless, order-preserving local interning. Include every reference,
        // including unknown dependencies; never persist these temporary ranks.
        let profiles: Vec<_> = profiles.into_iter().collect();
        let ids: Vec<_> = ids.into_iter().collect();
        let pid = |profile: ProfileId| {
            model::Profile(profiles.binary_search(&profile).expect("interned profile") as u64)
        };
        let fid = |id: FactId| {
            model::FactId(ids.binary_search(&id).expect("interned fact reference") as u64)
        };
        let generation = |value| match value {
            Generation::Initial => model::Generation::Initial,
            Generation::Granted(id) => model::Generation::Granted(fid(id)),
        };
        let expected = |value: Expected| model::Expected {
            generation: generation(value.generation),
            predecessor: value.predecessor.map(fid),
        };
        let inputs: Vec<_> = facts
            .iter()
            .map(|(id, fact)| {
                let (target, expectation, action) = match &fact.body.action {
                    Action::Grant {
                        target,
                        expected: e,
                        role,
                    } => (
                        *target,
                        e.map(expected),
                        model::Action::Grant(to_role(*role)),
                    ),
                    Action::SetRole {
                        target,
                        expected: e,
                        role,
                    } => (
                        *target,
                        Some(expected(*e)),
                        model::Action::SetRole(to_role(*role)),
                    ),
                    Action::Remove {
                        target,
                        expected: e,
                    } => (*target, Some(expected(*e)), model::Action::Remove),
                    Action::Leave { expected: e } => (
                        fact.body.actor.profile,
                        Some(expected(*e)),
                        model::Action::Leave,
                    ),
                    Action::SetAppearance(_) => {
                        (fact.body.actor.profile, None, model::Action::SetAppearance)
                    }
                    Action::Issue(policy) => (
                        fact.body.actor.profile,
                        None,
                        model::Action::Issue(iid(policy.instance), to_role(policy.role)),
                    ),
                    Action::Cancel { invitation } => (
                        fact.body.actor.profile,
                        None,
                        model::Action::Cancel(iid(*invitation)),
                    ),
                    Action::OfferOwnership {
                        target,
                        generation: g,
                    } => (*target, None, model::Action::OfferOwnership(generation(*g))),
                    Action::AcceptOwnership { offer } => (
                        fact.body.actor.profile,
                        None,
                        model::Action::AcceptOwnership(fid(*offer)),
                    ),
                    Action::WithdrawOwnership { offer } => (
                        fact.body.actor.profile,
                        None,
                        model::Action::WithdrawOwnership(fid(*offer)),
                    ),
                    Action::YieldOwnership => {
                        (fact.body.actor.profile, None, model::Action::YieldOwnership)
                    }
                    Action::ConfirmOwnership { acceptance } => (
                        fact.body.actor.profile,
                        None,
                        model::Action::ConfirmOwnership(fid(*acceptance)),
                    ),
                };
                model::Fact {
                    id: fid(*id),
                    issuer: pid(fact.body.actor.profile),
                    issuer_generation: generation(fact.body.issuer_generation),
                    target: pid(target),
                    expected: expectation,
                    action,
                    dependencies: fact.body.dependencies.iter().copied().map(fid).collect(),
                }
            })
            .collect();
        let result =
            model::Model::new([(pid(genesis.body.basis.actor.profile), model::Role::Owner)])
                .map_err(|_| refusal())?
                .project(&inputs)
                .map_err(|_| refusal())?;
        let mut states = BTreeMap::new();
        for (symbol, state) in &result.invitations {
            let mut issued = Vec::new();
            for fact in state.issued.keys() {
                let signed = &facts[&ids[fact.0 as usize]];
                let Action::Issue(policy) = &signed.body.action else {
                    return Err(refusal());
                };
                issued.push(IssuedInvitation {
                    fact: ids[fact.0 as usize],
                    issuer: signed.body.actor.clone(),
                    issuer_generation: signed.body.issuer_generation,
                    policy: policy.clone(),
                });
            }
            states.insert(
                invitations[symbol.0 as usize],
                InvitationState {
                    issued,
                    cancelled: !state.cancelled.is_empty(),
                    redeemable: result.redeemable(*symbol).map(|fact| ids[fact.0 as usize]),
                },
            );
        }
        let mut appearance = genesis.body.appearance;
        for id in &result.order {
            if result.outcomes[id] == model::Outcome::Applied {
                if let Action::SetAppearance(value) = &facts[&ids[id.0 as usize]].body.action {
                    appearance = value.clone();
                }
            }
        }
        let dispute = result.dispute.as_ref().map(|dispute| {
            dispute
                .claimants
                .iter()
                .map(|profile| profiles[profile.0 as usize])
                .collect()
        });
        let members = result
            .members
            .into_iter()
            .map(|(profile, member)| {
                (
                    profiles[profile.0 as usize],
                    (
                        match member.generation {
                            model::Generation::Initial => Generation::Initial,
                            model::Generation::Granted(id) => {
                                Generation::Granted(ids[id.0 as usize])
                            }
                        },
                        member.predecessor.map(|id| ids[id.0 as usize]),
                        member.role.map(from_role),
                    ),
                )
            })
            .collect();
        Ok(GovernanceProjection {
            appearance,
            members,
            outcomes: result
                .outcomes
                .into_iter()
                .map(|(id, outcome)| {
                    (
                        ids[id.0 as usize],
                        match outcome {
                            model::Outcome::Applied => Outcome::Applied,
                            model::Outcome::PendingDependencies(dependencies) => {
                                Outcome::PendingDependencies(
                                    dependencies
                                        .into_iter()
                                        .map(|id| ids[id.0 as usize])
                                        .collect(),
                                )
                            }
                            model::Outcome::MalformedCausalCycle => Outcome::MalformedCausalCycle,
                            model::Outcome::RejectedAtBasis(reason) => {
                                Outcome::RejectedAtBasis(reason)
                            }
                            model::Outcome::RejectedAtProjection(reason) => {
                                Outcome::RejectedAtProjection(reason)
                            }
                        },
                    )
                })
                .collect(),
            order: result
                .order
                .into_iter()
                .map(|id| ids[id.0 as usize])
                .collect(),
            invitations: states,
            dispute,
        })
    }
}

fn include_generation(ids: &mut BTreeSet<FactId>, generation: Generation) {
    if let Generation::Granted(id) = generation {
        ids.insert(id);
    }
}
fn include_expected(ids: &mut BTreeSet<FactId>, expected: Option<Expected>) {
    if let Some(expected) = expected {
        include_generation(ids, expected.generation);
        ids.extend(expected.predecessor);
    }
}
pub(super) fn to_role(role: Role) -> model::Role {
    match role {
        Role::Owner => model::Role::Owner,
        Role::Admin => model::Role::Admin,
        Role::Editor => model::Role::Editor,
        Role::Viewer => model::Role::Viewer,
    }
}
fn from_role(role: model::Role) -> Role {
    match role {
        model::Role::Owner => Role::Owner,
        model::Role::Admin => Role::Admin,
        model::Role::Editor => Role::Editor,
        model::Role::Viewer => Role::Viewer,
    }
}
