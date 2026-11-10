// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_collab_governance as model;

pub struct GovernanceProjection {
    pub appearance: Appearance,
    pub members: BTreeMap<ProfileId, (Generation, Option<FactId>, Option<Role>)>,
    pub outcomes: BTreeMap<FactId, Outcome>,
    pub order: Vec<FactId>,
}

impl Governance {
    pub fn project(&self, authority: &dyn Authority) -> Result<GovernanceProjection> {
        self.verify(authority)?;
        let genesis = self.genesis()?;
        let facts = self.facts()?;
        let mut profiles = BTreeSet::from([genesis.body.basis.actor.profile]);
        let mut ids: BTreeSet<_> = facts.keys().copied().collect();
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
                Action::SetAppearance(_) => {}
            }
        }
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
        let mut appearance = genesis.body.appearance;
        for id in &result.order {
            if result.outcomes[id] == model::Outcome::Applied {
                if let Action::SetAppearance(value) = &facts[&ids[id.0 as usize]].body.action {
                    appearance = value.clone();
                }
            }
        }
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
fn to_role(role: Role) -> model::Role {
    match role {
        Role::Owner => model::Role::Owner,
        Role::Editor => model::Role::Editor,
        Role::Viewer => model::Role::Viewer,
    }
}
fn from_role(role: model::Role) -> Role {
    match role {
        model::Role::Owner => Role::Owner,
        model::Role::Editor => Role::Editor,
        model::Role::Viewer => Role::Viewer,
    }
}
