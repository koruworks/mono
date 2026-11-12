// SPDX-License-Identifier: MPL-2.0

use super::caps;
use super::pins::{self, PinKind};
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
    /// Format 3: the pin of every member's generation in `members` (a closed
    /// one included), and what it rests on. Empty for formats 1 and 2.
    pub pins: BTreeMap<ProfileId, (BindingEvidenceId, PinKind)>,
    /// Format 3: each active member's own latest public name and color, from
    /// a member-profile fact signed at the membership generation they hold
    /// now. A member whose membership ended, or who was admitted again and
    /// has not stated one since, has none.
    pub profiles: BTreeMap<ProfileId, MemberProfile>,
}

/// One active member as other members are shown them: role, what the
/// membership is pinned to, and the public name and color the member stated.
#[derive(Clone, PartialEq, Eq)]
pub struct MemberView {
    pub profile: ProfileId,
    pub role: Role,
    pub pin: BindingEvidenceId,
    pub pin_kind: PinKind,
    pub name: Option<String>,
    pub color: Option<String>,
}

// A person's name is not diagnostic output.
impl std::fmt::Debug for MemberView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            profile,
            role,
            pin,
            pin_kind,
            name,
            color,
        } = self;
        f.debug_struct("MemberView")
            .field("profile", profile)
            .field("role", role)
            .field("pin", pin)
            .field("pin_kind", pin_kind)
            .field("name", &name.as_ref().map(|_| format_args!("<redacted>")))
            .field("color", color)
            .finish()
    }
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
    /// still offer its role at this cut. Exact replay never asks this
    /// question.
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
    /// The Owner: the Profile named at genesis, for the life of the workspace.
    pub fn owner(&self) -> ProfileId {
        self.members
            .iter()
            .find(|(_, member)| member.2 == Some(Role::Owner))
            .map(|(profile, _)| *profile)
            .expect("a governance projection always has its Owner")
    }
    /// Format 3: the pin of `profile`'s membership generation, if it has one.
    pub fn pin(&self, profile: ProfileId) -> Option<BindingEvidenceId> {
        self.pins.get(&profile).map(|(pin, _)| *pin)
    }
    /// Every active member, with role, pin and stated name and color, in
    /// Profile order. Format 3 only; formats 1 and 2 have no pins and answer
    /// nothing.
    pub fn member_views(&self) -> Vec<MemberView> {
        self.members
            .iter()
            .filter_map(|(profile, (_, _, role))| {
                let role = (*role)?;
                let (pin, pin_kind) = *self.pins.get(profile)?;
                let stated = self.profiles.get(profile);
                Some(MemberView {
                    profile: *profile,
                    role,
                    pin,
                    pin_kind,
                    name: stated.map(|value| value.name.clone()),
                    color: stated.and_then(|value| value.color.clone()),
                })
            })
            .collect()
    }
}

impl Governance {
    pub fn project(&self, authority: &dyn Authority) -> Result<GovernanceProjection> {
        self.project_with(authority, Caps::DEFAULT)
    }

    /// [`Self::project`] under explicit caps. Every Store path uses
    /// [`Caps::DEFAULT`]; another value exists for measuring and testing.
    pub fn project_with(
        &self,
        authority: &dyn Authority,
        caps: Caps,
    ) -> Result<GovernanceProjection> {
        self.verify(authority)?;
        let genesis = self.genesis()?;
        let facts = self.facts()?;
        let owner = genesis.body.basis.actor.profile;
        let accepted = caps::accepted(caps, owner, &facts);
        // What the membership model sees: accepted facts other than member
        // profiles, each with its dependencies seen through what it does not.
        let membership: BTreeSet<FactId> = accepted
            .iter()
            .copied()
            .filter(|id| !facts[id].body.action.is_member_profile())
            .collect();
        let dependencies: BTreeMap<FactId, BTreeSet<FactId>> = membership
            .iter()
            .map(|id| (*id, caps::model_dependencies(*id, &facts, &membership)))
            .collect();
        let mut profiles = BTreeSet::from([owner]);
        let mut ids: BTreeSet<_> = membership.clone();
        let mut invitations = BTreeSet::new();
        for id in &membership {
            let fact = &facts[id];
            profiles.insert(fact.body.actor.profile);
            ids.extend(&dependencies[id]);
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
                Action::SetAppearance(_) | Action::SetMemberProfile(_) => {}
                Action::Issue(ref policy) => {
                    invitations.insert(policy.instance);
                }
                Action::Cancel { invitation } => {
                    invitations.insert(invitation);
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
        let mut inputs = Vec::new();
        for id in &membership {
            let fact = &facts[id];
            let (target, expectation, action) = match &fact.body.action {
                Action::Grant {
                    target,
                    expected: e,
                    role,
                    ..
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
                Action::SetMemberProfile(_) => unreachable!("never a membership input"),
            };
            inputs.push(model::Fact {
                id: fid(*id),
                issuer: pid(fact.body.actor.profile),
                issuer_generation: generation(fact.body.issuer_generation),
                target: pid(target),
                expected: expectation,
                action,
                dependencies: dependencies[id].iter().copied().map(fid).collect(),
            });
        }
        let result = model::Model::new([(pid(owner), model::Role::Owner)])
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
        let mut appearance = genesis.body.appearance.clone();
        for id in &result.order {
            if result.outcomes[id] == model::Outcome::Applied {
                if let Action::SetAppearance(value) = &facts[&ids[id.0 as usize]].body.action {
                    appearance = value.clone();
                }
            }
        }
        let members: BTreeMap<_, _> = result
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
        let mut outcomes: BTreeMap<FactId, Outcome> = result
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
                        model::Outcome::RejectedAtBasis(reason) => Outcome::RejectedAtBasis(reason),
                        model::Outcome::RejectedAtProjection(reason) => {
                            Outcome::RejectedAtProjection(reason)
                        }
                    },
                )
            })
            .collect();
        for id in facts.keys() {
            if !accepted.contains(id) {
                outcomes.insert(*id, Outcome::OverCap);
            }
        }
        let (pins, stated) = if self.is_pinned() {
            let references = self.references()?;
            let mut pins = BTreeMap::new();
            for (profile, (generation, _, _)) in &members {
                let pin = pins::pin_of(&genesis, &facts, *profile, *generation)?;
                let reference = references.get(&pin).ok_or_else(refusal)?;
                pins.insert(*profile, (pin, PinKind::of(reference)));
            }
            let stated = member_profiles(&facts, &accepted, &members, &mut outcomes);
            (pins, stated)
        } else {
            (BTreeMap::new(), BTreeMap::new())
        };
        Ok(GovernanceProjection {
            appearance,
            members,
            outcomes,
            order: result
                .order
                .into_iter()
                .map(|id| ids[id.0 as usize])
                .collect(),
            invitations: states,
            pins,
            profiles: stated,
        })
    }
}

/// Each active member's own latest member-profile fact, signed at the
/// generation they hold now: the causally latest, and among concurrent ones
/// the greatest fact id. Records every accepted member-profile fact's outcome:
/// applied when its signer holds that generation now, otherwise refused at
/// this projection (revisable, like every projection).
fn member_profiles(
    facts: &BTreeMap<FactId, SignedFact>,
    accepted: &BTreeSet<FactId>,
    members: &BTreeMap<ProfileId, (Generation, Option<FactId>, Option<Role>)>,
    outcomes: &mut BTreeMap<FactId, Outcome>,
) -> BTreeMap<ProfileId, MemberProfile> {
    let mut candidates: BTreeMap<ProfileId, Vec<FactId>> = BTreeMap::new();
    for id in accepted {
        let fact = &facts[id];
        if !fact.body.action.is_member_profile() {
            continue;
        }
        let missing: BTreeSet<_> = fact
            .body
            .dependencies
            .iter()
            .copied()
            .filter(|dependency| !facts.contains_key(dependency))
            .collect();
        let profile = fact.body.actor.profile;
        let outcome = if !missing.is_empty() {
            Outcome::PendingDependencies(missing)
        } else {
            match members.get(&profile) {
                Some((generation, _, Some(_))) if *generation == fact.body.issuer_generation => {
                    candidates.entry(profile).or_default().push(*id);
                    Outcome::Applied
                }
                Some((_, _, Some(_))) => {
                    Outcome::RejectedAtProjection(koru_collab_governance::Refusal::IssuerGeneration)
                }
                _ => Outcome::RejectedAtProjection(koru_collab_governance::Refusal::IssuerInactive),
            }
        };
        outcomes.insert(*id, outcome);
    }
    let mut stated = BTreeMap::new();
    for (profile, ids) in candidates {
        let ancestry: BTreeMap<FactId, BTreeSet<FactId>> =
            ids.iter().map(|id| (*id, ancestors(*id, facts))).collect();
        let latest = ids
            .iter()
            .copied()
            .filter(|id| !ids.iter().any(|other| ancestry[other].contains(id)))
            .max()
            .expect("a member with candidates has a latest one");
        if let Action::SetMemberProfile(value) = &facts[&latest].body.action {
            stated.insert(profile, value.clone());
        }
    }
    stated
}

/// Every fact of this unit in `id`'s causal past.
fn ancestors(id: FactId, facts: &BTreeMap<FactId, SignedFact>) -> BTreeSet<FactId> {
    let mut found = BTreeSet::new();
    let mut stack: Vec<FactId> = facts[&id].body.dependencies.iter().copied().collect();
    while let Some(next) = stack.pop() {
        if let Some(fact) = facts.get(&next) {
            if found.insert(next) {
                stack.extend(fact.body.dependencies.iter().copied());
            }
        }
    }
    found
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
