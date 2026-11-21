// SPDX-License-Identifier: MPL-2.0

//! A rejoin's membership record (Q66): the incoming record plus what of the
//! copy's own still takes effect on top of it.

use super::*;

fn grant(target: u128, role: Role) -> Action {
    Action::Grant {
        target: actor(target).profile,
        expected: None,
        role,
        pin: None,
    }
}

fn named(name: &str) -> Action {
    Action::SetMemberProfile(MemberProfile {
        icon: None,
        name: name.into(),
        color: None,
    })
}

fn remove(target: u128, generation: Generation, predecessor: FactId) -> Action {
    Action::Remove {
        target: actor(target).profile,
        expected: Expected {
            generation,
            predecessor: Some(predecessor),
        },
    }
}

struct Records {
    x: Fx,
    /// The record every device held: Owner 1, Admin 2, Editor 3, Editor 4.
    base: Governance,
    g2: FactId,
    g3: FactId,
    g4: FactId,
}

fn records() -> Records {
    let x = Fx::pinned();
    let unit = x.create(7);
    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let g2 = admin.id().unwrap();
    let unit = x.add(&unit, &admin).unwrap();
    let editor = x.fact(1, Generation::Initial, &[g2], grant(3, Role::Editor));
    let g3 = editor.id().unwrap();
    let unit = x.add(&unit, &editor).unwrap();
    let person = x.fact(1, Generation::Initial, &[g3], grant(4, Role::Editor));
    let g4 = person.id().unwrap();
    let base = x.add(&unit, &person).unwrap();
    Records {
        x,
        base,
        g2,
        g3,
        g4,
    }
}

/// The Owner's record after removing member 4 (untold) and admitting them
/// again as an Editor pinned to the same device: what the rejoin stages.
fn staged(r: &Records) -> Governance {
    let x = &r.x;
    let removal = x.fact(
        1,
        Generation::Initial,
        &[r.g4],
        remove(4, Generation::Granted(r.g4), r.g4),
    );
    let removed = removal.id().unwrap();
    let unit = x.add(&r.base, &removal).unwrap();
    let regrant = x.fact(
        1,
        Generation::Initial,
        &[removed],
        Action::Grant {
            target: actor(4).profile,
            expected: Some(Expected {
                generation: Generation::Granted(r.g4),
                predecessor: Some(removed),
            }),
            role: Role::Editor,
            pin: Some(pinned(4).binding),
        },
    );
    x.add(&unit, &regrant).unwrap()
}

/// **A removal this device held and the sharer lacked survives the rejoin;
/// the person's own name stated while removed and not told does not.** The
/// Admin removed Editor 3, and that reached member 4's device but not the
/// Owner; member 4, not told of its own removal, stated a new name. Merged
/// with the Owner's record: Editor 3 stays removed here, member 4 is an
/// Editor at the new generation, and the untold-era name is gone.
#[test]
fn a_removal_the_copy_held_survives_and_the_untold_name_is_dropped() {
    let r = records();
    let x = &r.x;
    let removal = x.fact(
        2,
        Generation::Granted(r.g2),
        &[r.g4],
        remove(3, Generation::Granted(r.g3), r.g3),
    );
    let removed_three = removal.id().unwrap();
    let copy = x.add(&r.base, &removal).unwrap();
    let away = x.fact(
        4,
        Generation::Granted(r.g4),
        &[removed_three],
        named("away"),
    );
    let away_id = away.id().unwrap();
    let copy = x.add(&copy, &away).unwrap();
    assert_eq!(
        copy.project(&Evidence)
            .unwrap()
            .active_role(actor(3).profile),
        None
    );

    let incoming = staged(&r);
    assert_eq!(
        incoming
            .project(&Evidence)
            .unwrap()
            .active_role(actor(3).profile),
        Some(Role::Editor),
        "the sharer has not heard of the removal"
    );
    let merged = incoming
        .rejoin_union(&copy, actor(4).profile, &Evidence)
        .unwrap();
    let facts = merged.facts().unwrap();
    assert!(
        facts.contains_key(&removed_three),
        "the Admin's removal was lost"
    );
    assert!(!facts.contains_key(&away_id), "the untold-era name stayed");
    assert!(merged.version().includes_vv(&incoming.version()));
    let projection = merged.project(&Evidence).unwrap();
    assert_eq!(projection.active_role(actor(3).profile), None);
    assert_eq!(projection.active_role(actor(4).profile), Some(Role::Editor));
    assert_eq!(projection.pin(actor(4).profile), Some(pinned(4).binding));
    // Every fact of the incoming record is in the merged one.
    for id in incoming.facts().unwrap().keys() {
        assert!(facts.contains_key(id));
    }
}

/// **What every device drops once it holds both records is dropped here,
/// without refusing.** The Owner removed the Admin concurrently with the
/// Admin's removal of Editor 3: with both, the model takes the Admin's late
/// removal outside its line. The merged record drops it, as the copy itself
/// will once it hears of the Admin's removal, and Editor 3 is a member here
/// as everywhere.
#[test]
fn a_fact_no_device_keeps_with_both_records_is_dropped_without_refusing() {
    let r = records();
    let x = &r.x;
    let late = x.fact(
        2,
        Generation::Granted(r.g2),
        &[r.g4],
        remove(3, Generation::Granted(r.g3), r.g3),
    );
    let late_id = late.id().unwrap();
    let copy = x.add(&r.base, &late).unwrap();
    let incoming = staged(&r);
    let admin_removed = x.fact(
        1,
        Generation::Initial,
        &incoming
            .facts()
            .unwrap()
            .keys()
            .copied()
            .collect::<Vec<_>>(),
        remove(2, Generation::Granted(r.g2), r.g2),
    );
    let incoming = x.add(&incoming, &admin_removed).unwrap();
    let merged = incoming
        .rejoin_union(&copy, actor(4).profile, &Evidence)
        .unwrap();
    let projection = merged.project(&Evidence).unwrap();
    let kept = merged.facts().unwrap().contains_key(&late_id);
    assert!(
        !kept,
        "the Admin's late removal stayed although it takes no effect"
    );
    assert_eq!(projection.active_role(actor(3).profile), Some(Role::Editor));
    assert_eq!(projection.active_role(actor(4).profile), Some(Role::Editor));
}

/// **Records of another workspace, or disagreeing about one fact, refuse.**
#[test]
fn records_that_are_not_the_same_refuse() {
    let r = records();
    let incoming = staged(&r);
    let other = Fx::legacy().create(9);
    assert_eq!(
        incoming
            .rejoin_union(&other, actor(4).profile, &Evidence)
            .err(),
        Some(RejoinRecordRefusal::Mismatched)
    );
}
