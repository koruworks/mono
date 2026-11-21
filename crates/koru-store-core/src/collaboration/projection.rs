// SPDX-License-Identifier: MPL-2.0

use super::history::{self, Past};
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
///
/// **`name` and `color` are exactly as stored, and chosen by the member.**
/// `validate_name` only trims and bounds the length: a name may hold
/// bidirectional overrides, control characters, zero-width or other
/// empty-looking text, or look like another member's name. Display code must
/// neutralize those (isolate the direction, strip or show controls, fall back
/// when nothing visible remains) and never rely on a name to tell members
/// apart; the Profile is the identity. A stated name also stays in the
/// unit's bytes after the membership ends: it is no longer projected, but
/// anyone holding the unit can read it.
#[derive(Clone, PartialEq, Eq)]
pub struct MemberView {
    pub profile: ProfileId,
    pub role: Role,
    pub pin: BindingEvidenceId,
    pub pin_kind: PinKind,
    pub name: Option<String>,
    pub color: Option<String>,
    pub icon: Option<String>,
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
            icon: _,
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
    /// Whether the membership model applied every one of `facts`: what
    /// every write path requires of what it adds, the local one and live
    /// acceptance alike.
    pub fn applied_all(&self, facts: impl IntoIterator<Item = FactId>) -> bool {
        facts
            .into_iter()
            .all(|id| self.outcomes.get(&id) == Some(&Outcome::Applied))
    }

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
                    icon: stated.and_then(|value| value.icon.clone()),
                })
            })
            .collect()
    }
}

impl Governance {
    /// Every fact that verifies goes to the membership model, which alone
    /// decides what applies. The one exception is a member-profile fact, which
    /// the model never sees: a membership fact that depends on one sees its
    /// dependencies through it, so causal order among membership facts is
    /// exactly what it was.
    pub fn project(&self, authority: &dyn Authority) -> Result<GovernanceProjection> {
        self.project_except(authority, None)
    }

    /// [`Self::project`] of a unit holding [`Self::would_apply`]'s trial
    /// candidate `unsigned`, whose signature is not checked.
    pub(super) fn project_except(
        &self,
        authority: &dyn Authority,
        unsigned: Option<FactId>,
    ) -> Result<GovernanceProjection> {
        self.verify_except(authority, unsigned)?;
        let genesis = self.genesis()?;
        let facts = self.facts()?;
        let owner = genesis.body.basis.actor.profile;
        let membership: BTreeSet<FactId> = facts
            .iter()
            .filter(|(_, fact)| !fact.body.action.is_member_profile())
            .map(|(id, _)| *id)
            .collect();
        let dependencies: BTreeMap<FactId, BTreeSet<FactId>> = membership
            .iter()
            .map(|id| (*id, model_dependencies(*id, &facts, &membership)))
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
        let (pins, stated) = if self.is_pinned() {
            let references = self.references()?;
            let mut pins = BTreeMap::new();
            for (profile, (generation, _, _)) in &members {
                let pin = pins::pin_of(&genesis, &facts, *profile, *generation)?;
                let reference = references.get(&pin).ok_or_else(refusal)?;
                pins.insert(*profile, (pin, PinKind::of(reference)));
            }
            let order = history::causal_order(&facts).ok_or_else(refusal)?;
            let past = Past::of(&order, &facts);
            let stated = member_profiles(&facts, &order, &past, &members, &mut outcomes);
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
/// the greatest fact id.
///
/// A fact is applied when its signer holds the generation it names now,
/// otherwise refused at this projection (revisable, like every projection).
/// Generation and pin go together (the pin is the generation's), so a
/// reference squatted for a member's ProfileId never states that member's
/// name, however many facts it signs. There is no per-member allowance: the
/// unit's bound on member-profile facts caps the count, and the latest valid
/// statement wins however many came before.
fn member_profiles(
    facts: &BTreeMap<FactId, SignedFact>,
    order: &[FactId],
    past: &Past,
    members: &BTreeMap<ProfileId, (Generation, Option<FactId>, Option<Role>)>,
    outcomes: &mut BTreeMap<FactId, Outcome>,
) -> BTreeMap<ProfileId, MemberProfile> {
    let mut candidates: BTreeMap<ProfileId, Vec<FactId>> = BTreeMap::new();
    for id in order {
        let fact = &facts[id];
        if !fact.body.action.is_member_profile() {
            continue;
        }
        let profile = fact.body.actor.profile;
        let outcome = match members.get(&profile) {
            Some((generation, _, Some(_))) if *generation == fact.body.issuer_generation => {
                candidates.entry(profile).or_default().push(*id);
                Outcome::Applied
            }
            Some((_, _, Some(_))) => {
                Outcome::RejectedAtProjection(koru_collab_governance::Refusal::IssuerGeneration)
            }
            _ => Outcome::RejectedAtProjection(koru_collab_governance::Refusal::IssuerInactive),
        };
        outcomes.insert(*id, outcome);
    }
    let mut stated = BTreeMap::new();
    for (profile, ids) in candidates {
        let latest = ids
            .iter()
            .copied()
            .filter(|id| !ids.iter().any(|other| past.contains(*other, *id)))
            .max()
            .expect("a member with candidates has a latest one");
        if let Action::SetMemberProfile(value) = &facts[&latest].body.action {
            stated.insert(profile, value.clone());
        }
    }
    stated
}

/// `id`'s dependencies as the model sees them: a member-profile dependency is
/// replaced by its own dependencies, recursively. A dependency absent from the
/// unit (formats 1 and 2 only; format 3 is causally complete) is kept, and the
/// model reports it pending.
fn model_dependencies(
    id: FactId,
    facts: &BTreeMap<FactId, SignedFact>,
    membership: &BTreeSet<FactId>,
) -> BTreeSet<FactId> {
    let mut found = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut stack: Vec<FactId> = facts[&id].body.dependencies.iter().copied().collect();
    while let Some(dependency) = stack.pop() {
        if !seen.insert(dependency) {
            continue;
        }
        match facts.get(&dependency) {
            Some(fact) if !membership.contains(&dependency) => {
                stack.extend(fact.body.dependencies.iter().copied())
            }
            _ => {
                found.insert(dependency);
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
