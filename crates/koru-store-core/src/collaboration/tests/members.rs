// SPDX-License-Identifier: MPL-2.0

//! Planning member changes at the unit: who may change, remove or leave,
//! checked against a table written from the amendment's rules rather than
//! from the model, and every planned fact signed and applied.

use super::*;

const OWNER: u128 = 1;
const ADMIN: u128 = 2;
const EDITOR: u128 = 3;
const VIEWER: u128 = 4;
const OTHER_ADMIN: u128 = 5;
const STRANGER: u128 = 6;

fn grant(target: u128, role: Role) -> Action {
    Action::Grant {
        target: actor(target).profile,
        expected: None,
        role,
        pin: None,
    }
}

/// Owner 1 admits Admin 2, Editor 3, Viewer 4 and Admin 5.
fn crew(x: &Fx) -> Governance {
    let mut unit = x.create(7);
    for (n, role) in [
        (ADMIN, Role::Admin),
        (EDITOR, Role::Editor),
        (VIEWER, Role::Viewer),
        (OTHER_ADMIN, Role::Admin),
    ] {
        let fact = x.fact(OWNER, Generation::Initial, &[], grant(n, role));
        unit = x.add(&unit, &fact).unwrap();
    }
    unit
}

fn role_of(unit: &Governance, n: u128) -> Option<Role> {
    unit.project(&Evidence)
        .unwrap()
        .members
        .get(&actor(n).profile)
        .and_then(|member| member.2)
}

fn sign(body: FactBody, n: u128) -> SignedFact {
    SignedFact {
        signature: ed_sign(n as u8, &SignedFact::signing_bytes(&body).unwrap()),
        body,
    }
}

fn plan(
    unit: &Governance,
    n: u128,
    change: MemberChange,
) -> std::result::Result<MemberPlan, MemberRefusal> {
    unit.plan_member_change(&pinned(n), change, &Evidence)
        .unwrap()
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    SetRole(Role),
    Remove,
}

/// The amendment's rules, written out: the Owner manages Admins, Editors
/// and Viewers and gives any role but Owner; an Admin manages Editors and
/// Viewers and gives only those; Editors and Viewers manage nobody; nobody
/// changes or removes the Owner.
fn table(actor: Role, kind: Kind, target: Role) -> std::result::Result<(), MemberRefusal> {
    if target == Role::Owner {
        return Err(MemberRefusal::OwnerProtected);
    }
    let manages = match actor {
        Role::Owner => true,
        Role::Admin => matches!(target, Role::Editor | Role::Viewer),
        Role::Editor | Role::Viewer => false,
    };
    if !manages {
        return Err(MemberRefusal::NotPermitted);
    }
    if let Kind::SetRole(given) = kind {
        let gives = match actor {
            Role::Owner => given != Role::Owner,
            Role::Admin => matches!(given, Role::Editor | Role::Viewer),
            Role::Editor | Role::Viewer => false,
        };
        if !gives {
            return Err(MemberRefusal::NotPermitted);
        }
    }
    Ok(())
}

/// Every actor role against every target role and action: each refusal is
/// the table's, the unit never changes on a refusal, and each allowed change
/// is exactly one fact that, signed by the actor's own key, applies and is
/// what the projection then shows.
#[test]
fn every_role_change_and_removal_is_planned_or_refused_as_the_rules_say() {
    let x = Fx::pinned();
    let unit = crew(&x);
    let roles = [Role::Owner, Role::Admin, Role::Editor, Role::Viewer];
    let members = [
        (OWNER, Role::Owner),
        (ADMIN, Role::Admin),
        (EDITOR, Role::Editor),
        (VIEWER, Role::Viewer),
    ];
    let mut kinds: Vec<Kind> = roles.iter().map(|role| Kind::SetRole(*role)).collect();
    kinds.push(Kind::Remove);
    let mut applied = 0;
    for (who, actor_role) in members {
        for (target, target_role) in [
            (OWNER, Role::Owner),
            (OTHER_ADMIN, Role::Admin),
            (EDITOR, Role::Editor),
            (VIEWER, Role::Viewer),
        ] {
            for kind in &kinds {
                let change = match kind {
                    Kind::SetRole(role) => MemberChange::SetRole {
                        target: actor(target).profile,
                        role: *role,
                    },
                    Kind::Remove => MemberChange::Remove {
                        target: actor(target).profile,
                    },
                };
                let what = format!("{actor_role:?} {kind:?} on {target_role:?}");
                let before = unit.snapshot().unwrap();
                let got = plan(&unit, who, change);
                assert_eq!(unit.snapshot().unwrap(), before, "{what}: planning wrote");
                match (table(actor_role, *kind, target_role), got) {
                    (Err(want), Err(got)) => assert_eq!(got, want, "{what}"),
                    (Ok(()), Ok(MemberPlan::AlreadyInEffect)) => {
                        assert!(
                            matches!(kind, Kind::SetRole(role) if *role == target_role),
                            "{what}: nothing to do only when the role is held"
                        );
                    }
                    (Ok(()), Ok(MemberPlan::Sign(body))) => {
                        assert_eq!(body.actor, pinned(who), "{what}");
                        let fact = sign(body, who);
                        let after = x.add(&unit, &fact).expect(&what);
                        assert_eq!(
                            after.facts().unwrap().len(),
                            unit.facts().unwrap().len() + 1,
                            "{what}: exactly one fact"
                        );
                        let want = match kind {
                            Kind::SetRole(role) => Some(*role),
                            Kind::Remove => None,
                        };
                        assert_eq!(role_of(&after, target), want, "{what}");
                        applied += 1;
                    }
                    (want, got) => panic!("{what}: wanted {want:?}, planned {got:?}"),
                }
            }
        }
    }
    assert!(applied >= 8, "only {applied} changes applied");
}

#[test]
fn everyone_but_the_owner_leaves_and_leaving_changes_only_the_leaver() {
    let x = Fx::pinned();
    let unit = crew(&x);
    assert_eq!(
        plan(&unit, OWNER, MemberChange::Leave),
        Err(MemberRefusal::OwnerCannotLeave)
    );
    for who in [ADMIN, EDITOR, VIEWER] {
        let Ok(MemberPlan::Sign(body)) = plan(&unit, who, MemberChange::Leave) else {
            panic!("member {who} could not plan Leave");
        };
        let after = x.add(&unit, &sign(body, who)).unwrap();
        assert_eq!(role_of(&after, who), None, "{who} left");
        // The retry of that Leave is the lost reply, not a refusal; anything
        // else the leaver asks is a non-member's.
        assert_eq!(
            plan(&after, who, MemberChange::Leave),
            Ok(MemberPlan::AlreadyInEffect),
            "{who}'s retried Leave"
        );
        assert_eq!(
            plan(
                &after,
                who,
                MemberChange::Remove {
                    target: actor(VIEWER).profile
                }
            ),
            Err(MemberRefusal::NotMember),
            "{who} acted after leaving"
        );
        for other in [OWNER, ADMIN, EDITOR, VIEWER, OTHER_ADMIN] {
            if other != who {
                assert_eq!(role_of(&after, other), role_of(&unit, other), "{other}");
            }
        }
    }
}

/// A member whose membership ended, however the ending arrived, and a
/// stranger, act on nothing; a target who was never a member is named as
/// such; a removal already in effect, and a role already held, plan nothing.
#[test]
fn non_members_act_on_nothing_and_changes_in_effect_plan_nothing() {
    let x = Fx::pinned();
    let unit = crew(&x);
    let editor = actor(EDITOR).profile;
    assert_eq!(
        plan(
            &unit,
            STRANGER,
            MemberChange::Remove {
                target: actor(VIEWER).profile
            }
        ),
        Err(MemberRefusal::NotMember)
    );
    assert_eq!(
        plan(
            &unit,
            OWNER,
            MemberChange::Remove {
                target: actor(STRANGER).profile
            }
        ),
        Err(MemberRefusal::TargetNotMember)
    );
    assert_eq!(
        plan(
            &unit,
            ADMIN,
            MemberChange::SetRole {
                target: editor,
                role: Role::Editor
            }
        ),
        Ok(MemberPlan::AlreadyInEffect)
    );
    // The Owner removes the Editor. The fact could have come from any of the
    // Owner's devices; the plan reads only the unit.
    let Ok(MemberPlan::Sign(body)) = plan(&unit, OWNER, MemberChange::Remove { target: editor })
    else {
        panic!("the Owner could not plan the removal");
    };
    let unit = x.add(&unit, &sign(body, OWNER)).unwrap();
    assert_eq!(
        plan(&unit, EDITOR, MemberChange::Leave),
        Err(MemberRefusal::NotMember)
    );
    assert_eq!(
        plan(
            &unit,
            EDITOR,
            MemberChange::Remove {
                target: actor(VIEWER).profile
            }
        ),
        Err(MemberRefusal::NotMember)
    );
    assert_eq!(
        plan(&unit, OWNER, MemberChange::Remove { target: editor }),
        Ok(MemberPlan::AlreadyInEffect),
        "a retry of an applied removal signs nothing"
    );
    assert_eq!(
        plan(
            &unit,
            OWNER,
            MemberChange::SetRole {
                target: editor,
                role: Role::Viewer
            }
        ),
        Err(MemberRefusal::TargetNotMember)
    );
}

/// At this device's write watermark a change is refused as a full
/// membership record, not as a generic failure, and nothing is signed.
#[test]
fn a_full_membership_record_refuses_by_name() {
    let x = Fx::pinned();
    let unit = crew(&x);
    let viewer_grant = unit
        .project(&Evidence)
        .unwrap()
        .members
        .get(&actor(VIEWER).profile)
        .unwrap()
        .0;
    let Generation::Granted(v) = viewer_grant else {
        panic!("the Viewer was granted");
    };
    let doc = raw(&unit);
    let mut last = v;
    for i in 0..FACT_WATERMARK {
        let junk = x.fact(
            VIEWER,
            Generation::Granted(v),
            &[last],
            Action::SetAppearance(appearance(&format!("junk {i}"))),
        );
        last = junk.id().unwrap();
        doc.get_map("facts")
            .insert(&last.key(), serde_json::to_string(&junk).unwrap())
            .unwrap();
    }
    doc.commit();
    let full = Governance::from_snapshot(
        &doc.export(ExportMode::Snapshot).unwrap(),
        &receipt(&x.g),
        &Evidence,
    )
    .unwrap();
    assert_eq!(
        plan(
            &full,
            OWNER,
            MemberChange::Remove {
                target: actor(VIEWER).profile
            }
        ),
        Err(MemberRefusal::MembershipFull)
    );
}

/// **How a membership ended, and the role held then, read from the unit.**
/// A Leave reads as left with the leaver's role; a removal after a role
/// change reads as removed with the changed role; the fact that ended
/// someone else's membership, or a fact that ends nobody's, reads as
/// nothing for this actor.
#[test]
fn an_ended_membership_names_how_it_ended_and_the_role_held() {
    use crate::shared_local::MembershipEnded;
    let x = Fx::pinned();
    let unit = crew(&x);
    let Ok(MemberPlan::Sign(leave)) = plan(&unit, EDITOR, MemberChange::Leave) else {
        panic!("the Editor could not plan Leave");
    };
    let left = x.add(&unit, &sign(leave, EDITOR)).unwrap();
    let ended_by = left.project(&Evidence).unwrap().members[&actor(EDITOR).profile]
        .1
        .unwrap();
    assert_eq!(
        left.ended_membership(ended_by, &pinned(EDITOR)).unwrap(),
        Some((MembershipEnded::Left, Role::Editor))
    );
    assert_eq!(
        left.ended_membership(ended_by, &pinned(VIEWER)).unwrap(),
        None
    );

    let viewer = actor(VIEWER).profile;
    let Ok(MemberPlan::Sign(promote)) = plan(
        &unit,
        OWNER,
        MemberChange::SetRole {
            target: viewer,
            role: Role::Editor,
        },
    ) else {
        panic!("the Owner could not plan the role change");
    };
    let promoted = x.add(&unit, &sign(promote, OWNER)).unwrap();
    let Ok(MemberPlan::Sign(remove)) =
        plan(&promoted, OWNER, MemberChange::Remove { target: viewer })
    else {
        panic!("the Owner could not plan the removal");
    };
    let removed = x.add(&promoted, &sign(remove, OWNER)).unwrap();
    let ended_by = removed.project(&Evidence).unwrap().members[&viewer]
        .1
        .unwrap();
    assert_eq!(
        removed.ended_membership(ended_by, &pinned(VIEWER)).unwrap(),
        Some((MembershipEnded::Removed, Role::Editor))
    );
    // A Grant ends nobody's membership.
    let granted = unit.project(&Evidence).unwrap().members[&actor(ADMIN).profile]
        .1
        .unwrap();
    assert_eq!(
        removed.ended_membership(granted, &pinned(ADMIN)).unwrap(),
        None
    );
}

fn plan_look(
    unit: &Governance,
    actor: &Actor,
    change: AppearanceChange,
) -> std::result::Result<MemberPlan, MemberRefusal> {
    unit.plan_appearance(actor, change, &Evidence).unwrap()
}

/// The Owner's rename is one fact of the projected appearance with only the
/// name changed; signed by the Owner it applies and is what is projected.
/// The same change again is in effect. Anyone else is refused, and so is
/// the Owner from a device the membership is not pinned to.
#[test]
fn only_the_owner_on_its_pinned_device_plans_an_appearance() {
    let x = Fx::pinned();
    let unit = crew(&x);
    let Ok(MemberPlan::Sign(body)) = plan_look(
        &unit,
        &pinned(OWNER),
        AppearanceChange::Name("  Renamed  ".into()),
    ) else {
        panic!("the Owner's rename was not planned");
    };
    assert_eq!(
        body.action,
        Action::SetAppearance(Appearance {
            name: "Renamed".into(),
            icon: None,
            color: None,
        })
    );
    let unit = x.add(&unit, &sign(body, OWNER)).unwrap();
    assert_eq!(unit.project(&Evidence).unwrap().appearance.name, "Renamed");
    let Ok(MemberPlan::Sign(body)) = plan_look(
        &unit,
        &pinned(OWNER),
        AppearanceChange::Look {
            icon: Some("\u{1F334}".into()),
            color: Some("purple".into()),
        },
    ) else {
        panic!("the Owner's icon and color were not planned");
    };
    // The name is the projected one, not anything the caller held.
    assert_eq!(
        body.action,
        Action::SetAppearance(Appearance {
            name: "Renamed".into(),
            icon: Some("\u{1F334}".into()),
            color: Some("purple".into()),
        })
    );
    assert_eq!(
        plan_look(
            &unit,
            &pinned(OWNER),
            AppearanceChange::Name("Renamed".into())
        ),
        Ok(MemberPlan::AlreadyInEffect)
    );
    for n in [ADMIN, EDITOR, VIEWER] {
        assert_eq!(
            plan_look(&unit, &pinned(n), AppearanceChange::Name("Mine".into())),
            Err(MemberRefusal::NotPermitted),
            "{n}"
        );
    }
    assert_eq!(
        plan_look(
            &unit,
            &pinned(STRANGER),
            AppearanceChange::Name("Mine".into())
        ),
        Err(MemberRefusal::NotMember)
    );
    assert_eq!(
        plan_look(
            &unit,
            &pinned_with(OWNER, 99),
            AppearanceChange::Name("From elsewhere".into())
        ),
        Err(MemberRefusal::NotMember),
        "the Owner from a second device"
    );
    // Bounds, for the Owner, as errors before any plan.
    assert!(
        unit.plan_appearance(
            &pinned(OWNER),
            AppearanceChange::Name("n".repeat(201)),
            &Evidence
        )
        .is_err()
    );
    assert!(
        unit.plan_appearance(
            &pinned(OWNER),
            AppearanceChange::Look {
                icon: Some("x".repeat(4097)),
                color: None,
            },
            &Evidence
        )
        .is_err()
    );
}

/// At `APPEARANCE_LIMIT` membership facts the Owner's device plans no more
/// appearance changes; the record keeps the rest for membership.
#[test]
fn appearance_planning_stops_at_its_share_of_the_record() {
    let x = Fx::pinned();
    let mut unit = crew(&x);
    let mut i = 0;
    while unit.facts().unwrap().len() < APPEARANCE_LIMIT {
        let Ok(MemberPlan::Sign(body)) = plan_look(
            &unit,
            &pinned(OWNER),
            AppearanceChange::Name(format!("Name {i}")),
        ) else {
            panic!("refused at {} facts", unit.facts().unwrap().len());
        };
        unit = x.add(&unit, &sign(body, OWNER)).unwrap();
        i += 1;
    }
    assert_eq!(
        plan_look(
            &unit,
            &pinned(OWNER),
            AppearanceChange::Name("One more".into())
        ),
        Err(MemberRefusal::MembershipFull)
    );
    // A change already in effect is still told so, not refused.
    assert_eq!(
        plan_look(
            &unit,
            &pinned(OWNER),
            AppearanceChange::Name(format!("Name {}", i - 1))
        ),
        Ok(MemberPlan::AlreadyInEffect)
    );
}

/// What a receiving copy accepts is unchanged by the sending rules: an
/// Editor's appearance is refused as not permitted, an Owner's name past
/// 200 characters (signed by a device that skipped the bounds) as invalid,
/// and the Owner's valid change after both is taken and projected.
#[test]
fn a_receiving_copy_judges_appearance_facts_as_before() {
    let x = Fx::pinned();
    let held = crew(&x);
    let editor_grant = held.project(&Evidence).unwrap().members[&actor(EDITOR).profile].0;
    let Generation::Granted(grant) = editor_grant else {
        panic!("the Editor has no Grant");
    };
    let editors = x.fact(
        EDITOR,
        editor_grant,
        &[grant],
        Action::SetAppearance(appearance("The Editor's")),
    );
    assert_eq!(
        held.foreign_candidate(
            &x.g,
            &[],
            &[editors],
            &pinned(EDITOR),
            editor_grant,
            &Evidence
        )
        .err(),
        Some(ForeignRefusal::NotPermitted)
    );
    let long = FactBody {
        workspace: x.g.body.basis.workspace,
        governance: x.g.body.governance,
        genesis: x.g.id().unwrap(),
        actor: pinned(OWNER),
        issuer_generation: Generation::Initial,
        dependencies: Default::default(),
        action: Action::SetAppearance(appearance(&"n".repeat(201))),
    };
    let unchecked = canonical(b"koru:workspace-governance:fact:v1\0", &long).unwrap();
    let long = SignedFact {
        signature: ed_sign(OWNER as u8, &unchecked),
        body: long,
    };
    assert_eq!(
        held.foreign_candidate(
            &x.g,
            &[],
            &[long],
            &pinned(OWNER),
            Generation::Initial,
            &Evidence
        )
        .err(),
        Some(ForeignRefusal::Invalid)
    );
    let valid = x.fact(
        OWNER,
        Generation::Initial,
        &[],
        Action::SetAppearance(appearance("Valid")),
    );
    let candidate = held
        .foreign_candidate(
            &x.g,
            &[],
            &[valid],
            &pinned(OWNER),
            Generation::Initial,
            &Evidence,
        )
        .unwrap()
        .expect("something new");
    assert_eq!(
        candidate.unit.project(&Evidence).unwrap().appearance.name,
        "Valid"
    );
}

#[test]
fn public_appearance_refresh_changes_no_membership_and_is_idempotent() {
    let x = Fx::pinned();
    for who in [OWNER, ADMIN, EDITOR, VIEWER] {
        let unit = crew(&x);
        let before = unit.project(&Evidence).unwrap();
        let member = MemberProfile {
            icon: None,
            name: "Person".into(),
            color: Some("purple".into()),
        };
        let Ok(MemberPlan::Sign(body)) = unit
            .plan_member_profile(&pinned(who), member.clone(), &Evidence)
            .unwrap()
        else {
            panic!("a current member can publish its own appearance");
        };
        let unit = x.add(&unit, &sign(body, who)).unwrap();
        let after = unit.project(&Evidence).unwrap();
        assert_eq!(after.members, before.members);
        assert_eq!(after.pins, before.pins);
        assert_eq!(after.appearance, before.appearance);
        assert_eq!(after.profiles.get(&actor(who).profile), Some(&member));
        assert!(matches!(
            unit.plan_member_profile(&pinned(who), member, &Evidence)
                .unwrap(),
            Ok(MemberPlan::AlreadyInEffect)
        ));
    }
    let unit = crew(&x);
    let member = MemberProfile {
        icon: None,
        name: "Person".into(),
        color: None,
    };
    assert!(matches!(
        unit.plan_member_profile(&pinned(STRANGER), member, &Evidence)
            .unwrap(),
        Err(MemberRefusal::NotMember)
    ));
}

#[test]
fn absent_member_emoji_preserves_existing_signed_json() {
    let old = br#"{"name":"Ana","color":"teal"}"#;
    let member: MemberProfile = serde_json::from_slice(old).unwrap();
    assert_eq!(member.icon, None);
    assert_eq!(serde_json::to_vec(&member).unwrap(), old);
    let with_icon = MemberProfile {
        icon: Some("🦊".into()),
        ..member
    };
    with_icon.validate().unwrap();
    assert_eq!(
        serde_json::from_slice::<MemberProfile>(&serde_json::to_vec(&with_icon).unwrap()).unwrap(),
        with_icon
    );
}
