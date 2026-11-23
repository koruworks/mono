// SPDX-License-Identifier: MPL-2.0

//! The planners against a projection, without a stored unit. Store's
//! `collaboration::tests::members` covers every role pair through its unit
//! and apply path; these pin the neutral answers themselves.

use super::*;
use crate::governance::projection::project;
use crate::governance::{ActivationBasis, GenesisBody};
use crate::name::NameError;
use crate::{BindingEvidenceId, DocumentId, WorkspaceId};

fn actor(n: u128) -> Actor {
    Actor {
        profile: ProfileId::from_uuid(uuid::Uuid::from_u128(n)),
        device: [n as u8; 16],
        binding: BindingEvidenceId([n as u8; 32]),
    }
}
fn genesis() -> SignedGenesis {
    SignedGenesis {
        body: GenesisBody {
            basis: ActivationBasis {
                workspace: WorkspaceId::from_uuid(uuid::Uuid::from_u128(10)),
                authority_id: [9; 32],
                actor: actor(1),
            },
            request_id: [8; 16],
            manifest: DocumentId::from_uuid(uuid::Uuid::from_u128(11)),
            governance: DocumentId::from_uuid(uuid::Uuid::from_u128(12)),
            manifest_version: vec![],
            appearance: Appearance {
                name: "Original".into(),
                icon: None,
                color: None,
            },
            initial_attachments: None,
            invitations: None,
        },
        signature: vec![0; 64],
    }
}
fn fact(g: &SignedGenesis, n: u128, deps: &[FactId], action: Action) -> SignedFact {
    SignedFact {
        body: FactBody {
            workspace: g.body.basis.workspace,
            governance: g.body.governance,
            genesis: g.id().unwrap(),
            actor: actor(n),
            issuer_generation: Generation::Initial,
            dependencies: deps.iter().copied().collect(),
            action,
        },
        signature: vec![0; 64],
    }
}
fn grant(target: u128, role: Role) -> Action {
    Action::Grant {
        target: actor(target).profile,
        expected: None,
        role,
        pin: None,
    }
}

/// A format 1 workspace: Owner 1, Editor 2, Viewer 3.
fn crew() -> (
    SignedGenesis,
    BTreeMap<FactId, SignedFact>,
    GovernanceProjection,
    FactId,
) {
    let g = genesis();
    let editor = fact(&g, 1, &[], grant(2, Role::Editor));
    let e = editor.id().unwrap();
    let viewer = fact(&g, 1, &[e], grant(3, Role::Viewer));
    let v = viewer.id().unwrap();
    let facts: BTreeMap<_, _> = [(e, editor), (v, viewer)].into();
    let projection = project(&g, &facts, &Default::default()).unwrap();
    (g, facts, projection, v)
}

#[test]
fn a_permitted_change_is_one_body_naming_what_its_basis_reads() {
    let (g, facts, projection, v) = crew();
    let change = MemberChange::Remove {
        target: actor(3).profile,
    };
    let Ok(Ok(MemberPlan::Sign(body))) =
        plan_member_change(&g, &facts, &projection, &actor(1), change)
    else {
        panic!("the Owner removes a Viewer");
    };
    assert_eq!(body.genesis, g.id().unwrap());
    assert_eq!(body.actor, actor(1));
    assert_eq!(body.issuer_generation, Generation::Initial);
    assert_eq!(
        body.action,
        Action::Remove {
            target: actor(3).profile,
            expected: Expected {
                generation: Generation::Granted(v),
                predecessor: Some(v),
            },
        }
    );
    // The target's generation and predecessor, and the one head.
    assert_eq!(body.dependencies, [v].into());
}

#[test]
fn refusals_name_the_rule() {
    let (g, facts, projection, _) = crew();
    let plan = |n: u128, change| plan_member_change(&g, &facts, &projection, &actor(n), change);
    let profile = |n: u128| actor(n).profile;
    assert_eq!(
        plan(
            3,
            MemberChange::SetRole {
                target: profile(2),
                role: Role::Viewer
            }
        ),
        Ok(Err(MemberRefusal::NotPermitted))
    );
    assert_eq!(
        plan(1, MemberChange::Leave),
        Ok(Err(MemberRefusal::OwnerCannotLeave))
    );
    assert_eq!(
        plan(1, MemberChange::Remove { target: profile(9) }),
        Ok(Err(MemberRefusal::TargetNotMember))
    );
    assert_eq!(
        plan(2, MemberChange::Remove { target: profile(1) }),
        Ok(Err(MemberRefusal::OwnerProtected))
    );
    assert_eq!(
        plan(
            1,
            MemberChange::SetRole {
                target: profile(2),
                role: Role::Owner
            }
        ),
        Ok(Err(MemberRefusal::NotPermitted))
    );
    assert_eq!(
        plan(9, MemberChange::Leave),
        Ok(Err(MemberRefusal::NotMember))
    );
    assert_eq!(
        plan(
            1,
            MemberChange::SetRole {
                target: profile(2),
                role: Role::Editor
            }
        ),
        Ok(Ok(MemberPlan::AlreadyInEffect))
    );
    // A member profile is format 3 only.
    let member = MemberProfile {
        name: "Ada".into(),
        color: None,
        icon: None,
    };
    assert_eq!(
        plan_member_profile(&g, &facts, &projection, &actor(2), member),
        Ok(Err(MemberRefusal::NotMember))
    );
}

#[test]
fn only_the_owner_plans_an_appearance_and_names_keep_their_rule() {
    let (g, facts, projection, _) = crew();
    let look = |n: u128, change| plan_appearance(&g, &facts, &projection, &actor(n), change);
    assert_eq!(
        look(2, AppearanceChange::Name("Mine".into())),
        Ok(Err(MemberRefusal::NotPermitted))
    );
    assert_eq!(
        look(1, AppearanceChange::Name(" Original ".into())),
        Ok(Ok(MemberPlan::AlreadyInEffect))
    );
    assert_eq!(
        look(1, AppearanceChange::Name("  ".into())),
        Err(GovernanceError::Name(NameError::Empty("workspace name")))
    );
    let Ok(Ok(MemberPlan::Sign(body))) = look(1, AppearanceChange::Name(" Renamed ".into())) else {
        panic!("the Owner renames");
    };
    assert_eq!(
        body.action,
        Action::SetAppearance(Appearance {
            name: "Renamed".into(),
            icon: None,
            color: None,
        })
    );
    assert_eq!(APPEARANCE_LIMIT, 88);
}
