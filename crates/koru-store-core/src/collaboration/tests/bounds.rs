// SPDX-License-Identifier: MPL-2.0

//! The second independent review's histories against the structural rules
//! and the size bounds (findings N1 to N6). `held_*` tests assert a defence
//! that held. The N1 to N5 tests assert a **recorded limitation** of the size
//! bounds (see `history`): each names what must exist before governance is
//! accepted from another person's device, and fails, asking for this note to
//! be updated, the day the limitation no longer holds. `measure_*` print
//! costs.

use super::*;
use crate::profile_units::binding::evidence_key;

fn put(doc: &LoroDoc, f: &SignedFact) {
    doc.get_map("facts")
        .insert(&f.id().unwrap().key(), serde_json::to_string(f).unwrap())
        .unwrap();
}
fn put_ref(doc: &LoroDoc, reference: &BindingReference) {
    doc.get_map("references")
        .insert(
            &evidence_key(reference.id().unwrap()),
            reference.storage().unwrap(),
        )
        .unwrap();
}
fn reopen(doc: &LoroDoc, g: &SignedGenesis) -> Result<Governance> {
    doc.commit();
    Governance::from_snapshot(
        &doc.export(ExportMode::Snapshot).unwrap(),
        &receipt(g),
        &Evidence,
    )
}
fn grant(target: u128, role: Role) -> Action {
    Action::Grant {
        target: actor(target).profile,
        expected: None,
        role,
        pin: None,
    }
}
fn remove(target: u128, generation: FactId, predecessor: FactId) -> Action {
    Action::Remove {
        target: actor(target).profile,
        expected: Expected {
            generation: Generation::Granted(generation),
            predecessor: Some(predecessor),
        },
    }
}
fn junk(i: usize) -> Action {
    Action::SetAppearance(appearance(&format!("junk {i}")))
}
fn leave(generation: FactId) -> Action {
    Action::Leave {
        expected: Expected {
            generation: Generation::Granted(generation),
            predecessor: Some(generation),
        },
    }
}
/// `count` junk facts by member `n` at generation `g`, a chain starting from
/// `from`. Returns the facts.
fn junk_chain(
    x: &Fx,
    n: u128,
    g: FactId,
    from: FactId,
    count: usize,
    tag: usize,
) -> Vec<SignedFact> {
    let mut last = from;
    (0..count)
        .map(|i| {
            let f = x.fact(n, Generation::Granted(g), &[last], junk(tag * 100_000 + i));
            last = f.id().unwrap();
            f
        })
        .collect()
}

/// Owner, plus Viewer 4 granted by the Owner. Returns (unit, v).
fn with_viewer(x: &Fx) -> (Governance, FactId) {
    let unit = x.create(7);
    let viewer = x.fact(1, Generation::Initial, &[], grant(4, Role::Viewer));
    let v = viewer.id().unwrap();
    (x.add(&unit, &viewer).unwrap(), v)
}

// ------------------------------------------------------------------ attacks

/// N1, recorded. One Viewer, alone, signs junk the model refuses until the
/// unit holds `FACT_WATERMARK` membership facts, in well under a second. Every
/// Store write path then refuses every membership fact: the Owner cannot
/// remove that Viewer, and the workspace must be copied to change membership.
/// Before governance is accepted from another person's device: an
/// incremental projection, or a per-signer bound enforced at ingress, in place
/// of the unit-wide bounds.
#[test]
fn limit_one_viewer_can_fill_the_unit_so_the_owner_cannot_remove_it() {
    let x = Fx::pinned();
    let (unit, v) = with_viewer(&x);
    let started = std::time::Instant::now();
    let filler = junk_chain(&x, 4, v, v, FACT_WATERMARK - 1, 1);
    let doc = raw(&unit);
    for f in &filler {
        put(&doc, f);
    }
    let held = reopen(&doc, &x.g).expect("the relayed unit verifies");
    println!(
        "N1: {} junk facts signed and verified in {:?}",
        filler.len(),
        started.elapsed()
    );
    let head = filler.last().unwrap().id().unwrap();
    let oust = x.fact(1, Generation::Initial, &[head], remove(4, v, v));
    let result = held.with_fact(&oust, &Evidence);
    let refused = result.err().expect("the limitation no longer holds");
    assert!(refused.to_string().contains(&HistoryFull.to_string()));
    // Content and reads are unaffected: the unit stays valid.
    held.project(&Evidence).unwrap();
}

/// N2, recorded. The same by a member the Owner already removed: its
/// signatures under its closed generation still verify (the Grant is in their
/// past), so after its removal it can still freeze every membership change.
/// Before governance is accepted from another person's device: an
/// incremental projection, or a per-signer bound enforced at ingress, in place
/// of the unit-wide bounds.
#[test]
fn limit_a_removed_member_can_still_freeze_membership_after_its_removal() {
    let x = Fx::pinned();
    let (unit, v) = with_viewer(&x);
    let rm = x.fact(1, Generation::Initial, &[v], remove(4, v, v));
    let r = rm.id().unwrap();
    let unit = x.add(&unit, &rm).unwrap();
    assert_eq!(
        unit.project(&Evidence)
            .unwrap()
            .active_role(actor(4).profile),
        None
    );
    // After its removal, observing it.
    let filler = junk_chain(&x, 4, v, r, FACT_WATERMARK - 2, 2);
    let doc = raw(&unit);
    for f in &filler {
        put(&doc, f);
    }
    let held = reopen(&doc, &x.g).expect("the relayed unit verifies");
    let projection = held.project(&Evidence).unwrap();
    assert_eq!(projection.active_role(actor(4).profile), None);
    let head = filler.last().unwrap().id().unwrap();
    let next = x.fact(1, Generation::Initial, &[head], grant(5, Role::Editor));
    let result = x.add(&held, &next);
    let refused = result.err().expect("the limitation no longer holds");
    assert!(refused.to_string().contains(&HistoryFull.to_string()));
}

/// N3, recorded. A member splits two devices for good. It sends device L 300
/// junk facts and device R 100 other junk facts. Each unit is within the
/// bounds and verifies; their union holds more than `MAX_FACTS` membership
/// facts, so neither can ever import the other, and R's honest Owner writes
/// (R is below the watermark) never reach L.
/// Before governance is accepted from another person's device: an
/// incremental projection, or a per-signer bound enforced at ingress, in place
/// of the unit-wide bounds.
#[test]
fn limit_a_member_can_split_two_devices_so_they_never_merge() {
    let x = Fx::pinned();
    let (unit, v) = with_viewer(&x);
    let to_left = junk_chain(&x, 4, v, v, 300, 3);
    let to_right = junk_chain(&x, 4, v, v, 100, 4);
    let side = |facts: &[SignedFact], peer: u64| {
        let doc = raw(&unit);
        doc.set_peer_id(peer).unwrap();
        for f in facts {
            put(&doc, f);
        }
        let held = reopen(&doc, &x.g).expect("each side verifies");
        held.set_peer_id(peer).unwrap();
        held
    };
    let left = side(&to_left, 601);
    let right = side(&to_right, 602);
    // R's Owner device is below the watermark and keeps admitting people.
    let heads = vec![to_right.last().unwrap().id().unwrap()];
    let admit = x.fact(1, Generation::Initial, &heads, grant(9, Role::Editor));
    let right = x.add(&right, &admit).expect("R still writes");
    let into_left = left.staged_import(&[right.updates_since(&left.version()).unwrap()], &Evidence);
    let into_right =
        right.staged_import(&[left.updates_since(&right.version()).unwrap()], &Evidence);
    for (side, result) in [("L", into_left), ("R", into_right)] {
        let refused = result.err().expect("the limitation no longer holds");
        assert_eq!(refused.code(), Code::PayloadTooLarge, "{side}");
    }
}

/// N4, recorded. Honest devices racing: three Owner/Admin devices, each
/// offline and each below the watermark, add facts until their own watermark.
/// Their union is beyond `MAX_FACTS`: the half watermark protects two writers,
/// not three (n writers from H facts cannot merge once
/// H + n·(192 − H) > 384).
/// Before governance is accepted from another person's device: an
/// incremental projection, or a per-signer bound enforced at ingress, in place
/// of the unit-wide bounds.
#[test]
fn limit_three_honest_writers_racing_to_the_watermark_cannot_merge() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let admins: Vec<SignedFact> = (2..4)
        .map(|n| x.fact(1, Generation::Initial, &[], grant(n, Role::Admin)))
        .collect();
    let doc = raw(&unit);
    for f in &admins {
        put(&doc, f);
        put_ref(
            &doc,
            &reference(n_of(match &f.body.action {
                Action::Grant { target, .. } => *target,
                _ => unreachable!(),
            })),
        );
    }
    let base = reopen(&doc, &x.g).unwrap();
    let held = base.facts().unwrap().len();
    // Grants stop at the reserve's start (the rest is the Owner's removals
    // and members' own Leaves); three writers there still cannot merge.
    let room = RESERVE_LIMIT - held;
    // Each writer adds `room` honest Grants of new members (lawful).
    let writers: [(u128, Generation, u128); 3] = [
        (1, Generation::Initial, 1000),
        (2, Generation::Granted(admins[0].id().unwrap()), 2000),
        (3, Generation::Granted(admins[1].id().unwrap()), 3000),
    ];
    let mut sides = Vec::new();
    for (k, (n, generation, first)) in writers.into_iter().enumerate() {
        let mut side =
            Governance::from_snapshot(&base.snapshot().unwrap(), &receipt(&x.g), &Evidence)
                .unwrap();
        side.set_peer_id(700 + k as u64).unwrap();
        let mut last: Vec<FactId> = admins.iter().map(|f| f.id().unwrap()).collect();
        for i in 0..room as u128 {
            let f = x.fact(n, generation, &last, grant(first + i, Role::Viewer));
            last = vec![f.id().unwrap()];
            side = x.add(&side, &f).expect("below the watermark");
        }
        sides.push(side);
    }
    let merged = sides[0]
        .staged_import(
            &[sides[1].updates_since(&sides[0].version()).unwrap()],
            &Evidence,
        )
        .map(|staged| match staged {
            crate::unit_doc::Staged::Applied(g) => g,
            crate::unit_doc::Staged::Pending => panic!("pending"),
        })
        .expect("two halves fit");
    let all = merged.staged_import(
        &[sides[2].updates_since(&merged.version()).unwrap()],
        &Evidence,
    );
    let refused = all.err().expect("the limitation no longer holds");
    assert_eq!(
        refused.code(),
        Code::PayloadTooLarge,
        "three writers of {room} facts each from {held}"
    );
}

/// N5, recorded. One member fills the member-profile watermark under its own
/// pin: no honest member can state or change a name again through the Store.
/// Before governance is accepted from another person's device: an
/// incremental projection, or a per-signer bound enforced at ingress, in place
/// of the unit-wide bounds.
#[test]
fn limit_one_member_can_fill_member_profiles_so_nobody_can_state_a_name() {
    let x = Fx::pinned();
    let (unit, v) = with_viewer(&x);
    let editor = x.fact(1, Generation::Initial, &[v], grant(3, Role::Editor));
    let e = editor.id().unwrap();
    let unit = x.add(&unit, &editor).unwrap();
    let doc = raw(&unit);
    let mut last = e;
    for i in 0..MEMBER_PROFILE_WATERMARK {
        let f = x.fact(
            4,
            Generation::Granted(v),
            &[last],
            Action::SetMemberProfile(MemberProfile {
                icon: None,
                name: format!("n{i}"),
                color: None,
            }),
        );
        last = f.id().unwrap();
        put(&doc, &f);
    }
    let held = reopen(&doc, &x.g).expect("verifies");
    let named = x.fact(
        3,
        Generation::Granted(e),
        &[last],
        Action::SetMemberProfile(MemberProfile {
            icon: None,
            name: "Ada".into(),
            color: None,
        }),
    );
    let result = held.with_fact(&named, &Evidence);
    let refused = result.err().expect("the limitation no longer holds");
    assert!(refused.to_string().contains(&HistoryFull.to_string()));
}

/// N6. The latest valid statement of a member's name wins however many came
/// before. A Store's write paths take at most `NAMES_PER_MEMBER` statements
/// per member key, and refuse the next with a reason a person can read; it
/// is a rule at acceptance only, so a unit holding more (relayed) still
/// verifies and shows the latest.
#[test]
fn a_members_names_past_the_budget_are_refused_on_write_and_the_latest_shows() {
    let x = Fx::pinned();
    let (unit, v) = with_viewer(&x);
    let doc = raw(&unit);
    let mut held = unit;
    let mut last = v;
    let name = |i: usize, last: FactId| {
        x.fact(
            4,
            Generation::Granted(v),
            &[last],
            Action::SetMemberProfile(MemberProfile {
                icon: None,
                name: format!("Name {i}"),
                color: None,
            }),
        )
    };
    for i in 0..NAMES_PER_MEMBER {
        let f = name(i, last);
        last = f.id().unwrap();
        put(&doc, &f);
        held = x.add(&held, &f).unwrap();
    }
    let shown = held.project(&Evidence).unwrap().profiles[&actor(4).profile]
        .name
        .clone();
    assert_eq!(shown, format!("Name {}", NAMES_PER_MEMBER - 1));
    let next = name(NAMES_PER_MEMBER, last);
    let refused = x.add(&held, &next).err().expect("a name past the budget");
    assert!(
        refused
            .to_string()
            .contains(&format!("at most {NAMES_PER_MEMBER} times")),
        "{refused}"
    );
    // Relayed, past the budget: still verifies, the latest shows.
    put(&doc, &next);
    let relayed = reopen(&doc, &x.g).expect("verifies");
    let shown = relayed.project(&Evidence).unwrap().profiles[&actor(4).profile]
        .name
        .clone();
    assert_eq!(shown, format!("Name {NAMES_PER_MEMBER}"));
}

/// The name budget is per membership: a member re-admitted under the same
/// key (a new generation) states its name again, so old renames never keep
/// a person from rejoining; within one membership the ninth is refused.
#[test]
fn a_re_admitted_members_name_budget_starts_again() {
    let x = Fx::pinned();
    let (_, first) = with_viewer(&x);
    let second = FactId([0x5e; 32]);
    let name = |generation: FactId, i: usize| {
        x.fact(
            4,
            Generation::Granted(generation),
            &[generation],
            Action::SetMemberProfile(MemberProfile {
                icon: None,
                name: format!("Name {i}"),
                color: None,
            }),
        )
    };
    let held: Vec<SignedFact> = (0..NAMES_PER_MEMBER).map(|i| name(first, i)).collect();
    assert!(names_fit(held.iter(), &[&name(second, 0)]));
    assert!(!names_fit(held.iter(), &[&name(first, NAMES_PER_MEMBER)]));
}

// ----------------------------------------------------- the model, every fact

/// What the model now does with a removed Admin's Grant concurrent with the
/// Owner's removal (lawful at its basis): outside the removal line, and its
/// target's facts, lawful at their own basis (the Grant applied in their
/// view), never apply.
#[test]
fn held_a_removed_admins_backdated_grant_and_its_targets_acts_never_apply() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let a = admin.id().unwrap();
    let unit = x.add(&unit, &admin).unwrap();
    let rm = x.fact(1, Generation::Initial, &[a], remove(2, a, a));
    let unit = x.add(&unit, &rm).unwrap();
    // After its removal, Admin 2 backdates: a Grant of 8 depending only on a.
    let mint = x.fact(2, Generation::Granted(a), &[a], grant(8, Role::Editor));
    let m = mint.id().unwrap();
    // 8 then acts at its generation, depending only on the mint.
    let named = x.fact(
        8,
        Generation::Granted(m),
        &[m],
        Action::SetMemberProfile(MemberProfile {
            icon: None,
            name: "Eight".into(),
            color: None,
        }),
    );
    let left = x.fact(8, Generation::Granted(m), &[m], leave(m));
    let doc = raw(&unit);
    put(&doc, &mint);
    put_ref(&doc, &reference(8));
    put(&doc, &named);
    put(&doc, &left);
    let projection = reopen(&doc, &x.g).unwrap().project(&Evidence).unwrap();
    println!(
        "mint {:?} / name {:?} / leave {:?}",
        projection.outcomes[&m],
        projection.outcomes[&named.id().unwrap()],
        projection.outcomes[&left.id().unwrap()]
    );
    assert_ne!(projection.outcomes[&m], Outcome::Applied);
    assert_eq!(projection.active_role(actor(8).profile), None);
    assert!(!projection.profiles.contains_key(&actor(8).profile));
}

/// A generation superseded in a fact's past: member 5 granted (g1) on device
/// 5, removed, regranted (g2) on device 55; device 5 signing after g2 under
/// g1 verifies and the model refuses it; device 55 under g2 applies. Two
/// devices merging in either order agree.
#[test]
fn held_a_superseded_generation_signs_but_never_applies() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let g1f = x.fact(1, Generation::Initial, &[], grant(5, Role::Editor));
    let g1 = g1f.id().unwrap();
    let unit = x.add(&unit, &g1f).unwrap();
    let rm = x.fact(1, Generation::Initial, &[g1], remove(5, g1, g1));
    let r = rm.id().unwrap();
    let unit = x.add(&unit, &rm).unwrap();
    let g2f = x.fact(
        1,
        Generation::Initial,
        &[r],
        Action::Grant {
            target: actor(5).profile,
            expected: Some(Expected {
                generation: Generation::Granted(g1),
                predecessor: Some(r),
            }),
            role: Role::Editor,
            pin: Some(pinned_with(5, 55).binding),
        },
    );
    let g2 = g2f.id().unwrap();
    let unit = unit
        .with_grant(&g2f, &reference_with(5, 55), &Evidence)
        .unwrap();
    let old = signed_with(&x.g, 5, 5, Generation::Granted(g1), &[g2], leave(g1));
    let new = signed_with(
        &x.g,
        5,
        55,
        Generation::Granted(g2),
        &[g2],
        Action::SetMemberProfile(MemberProfile {
            icon: None,
            name: "New".into(),
            color: None,
        }),
    );
    let doc = raw(&unit);
    put(&doc, &old);
    put(&doc, &new);
    let projection = reopen(&doc, &x.g).unwrap().project(&Evidence).unwrap();
    assert_ne!(projection.outcomes[&old.id().unwrap()], Outcome::Applied);
    assert_eq!(projection.active_role(actor(5).profile), Some(Role::Editor));
    assert_eq!(
        projection.pin(actor(5).profile),
        Some(pinned_with(5, 55).binding)
    );
    assert_eq!(projection.profiles[&actor(5).profile].name, "New");
}

/// The remaining substitution: a membership fact depending on a member
/// profile sees its dependencies through it; the causal order the model sees
/// is the order verification checked (the Grant of the generation is still
/// in the past, through the profile).
#[test]
fn held_laundering_a_dependency_through_a_member_profile_changes_nothing() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let a = admin.id().unwrap();
    let unit = x.add(&unit, &admin).unwrap();
    let rm = x.fact(1, Generation::Initial, &[a], remove(2, a, a));
    let r = rm.id().unwrap();
    let unit = x.add(&unit, &rm).unwrap();
    // The removed Admin states a profile observing the removal, then a Grant
    // that depends only on the profile: through it, the removal is in the
    // Grant's past, so the Grant is refused at its basis, not backdated.
    let profile = x.fact(
        2,
        Generation::Granted(a),
        &[r],
        Action::SetMemberProfile(MemberProfile {
            icon: None,
            name: "Two".into(),
            color: None,
        }),
    );
    let p = profile.id().unwrap();
    let mint = x.fact(2, Generation::Granted(a), &[p], grant(8, Role::Editor));
    let doc = raw(&unit);
    put(&doc, &profile);
    put(&doc, &mint);
    put_ref(&doc, &reference(8));
    let projection = reopen(&doc, &x.g).unwrap().project(&Evidence).unwrap();
    assert!(matches!(
        projection.outcomes[&mint.id().unwrap()],
        Outcome::RejectedAtBasis(_)
    ));
}

/// Count before parse: identical re-insertions of one fact under its own key
/// are allowed by the validator and each is parsed. How many fit in 4 MiB, and
/// what they cost to load.
#[test]
#[ignore = "measurement"]
fn measure_identical_reinsertions() {
    // No environment variable: see `projection_cost_of_a_stuffed_unit`.
    let n: u64 = 20_000;
    let x = Fx::pinned();
    let (unit, v) = with_viewer(&x);
    let f = x.fact(4, Generation::Granted(v), &[v], junk(0));
    let key = f.id().unwrap().key();
    let text = serde_json::to_string(&f).unwrap();
    // Loro skips an insert equal to the current value, so each copy is
    // written by its own peer on a fork of the base and imported.
    let doc = raw(&unit);
    let template = raw(&unit);
    let base = template.oplog_vv();
    let built = std::time::Instant::now();
    let mut frames = Vec::new();
    for i in 0..n {
        let fork = template.fork();
        fork.set_peer_id(10_000 + i).unwrap();
        fork.get_map("facts").insert(&key, text.as_str()).unwrap();
        fork.commit();
        frames.push(fork.export(ExportMode::updates(&base)).unwrap());
    }
    doc.import_batch(&frames).unwrap();
    println!("built in {:?}", built.elapsed());
    let bytes = doc.export(ExportMode::Snapshot).unwrap();
    let ops: u64 = doc
        .oplog_vv()
        .iter()
        .map(|(_, counter)| *counter as u64)
        .sum();
    let started = std::time::Instant::now();
    let result = Governance::from_snapshot(&bytes, &receipt(&x.g), &Evidence);
    println!(
        "re-insertions={n} ops={ops} snapshot={} bytes (bound {}) load+verify={:?} ok={}",
        bytes.len(),
        MAX_UNIT_BYTES,
        started.elapsed(),
        result.is_ok()
    );
    if let Ok(held) = result {
        let started = std::time::Instant::now();
        held.project(&Evidence).unwrap();
        println!("project={:?}", started.elapsed());
    }
}

/// Verify and project at the bound, in shapes a non-Owner can make alone.
/// Edit `shape` below: chain | dense | leaves | backdated | issues.
#[test]
#[ignore = "measurement"]
fn measure_shapes_at_the_bound() {
    // No environment variable: see `measure_identical_reinsertions`.
    let shape = String::from("chain");
    let x = Fx::pinned();
    let unit = x.create(7);
    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let a = admin.id().unwrap();
    let doc = raw(&x.add(&unit, &admin).unwrap());
    let mut facts: Vec<SignedFact> = vec![admin.clone()];
    match shape.as_str() {
        // A Viewer-like chain of junk refused at its basis (Admin 2 renames).
        "chain" => facts.extend(junk_chain(&x, 2, a, a, MAX_FACTS - 1, 5)),
        // Each junk fact names up to 64 pseudo-random earlier facts.
        "dense" => {
            let mut ids = vec![a];
            let mut seed: u64 = 0x9E3779B97F4A7C15;
            for i in 0..MAX_FACTS - 1 {
                let mut deps = BTreeSet::new();
                for _ in 0..MAX_DEPENDENCIES.min(ids.len()) {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    deps.insert(ids[(seed % ids.len() as u64) as usize]);
                }
                let deps: Vec<FactId> = deps.into_iter().collect();
                let f = x.fact(2, Generation::Granted(a), &deps, junk(i));
                ids.push(f.id().unwrap());
                facts.push(f);
            }
        }
        // The Admin lawfully admits puppets in a chain; each then leaves.
        "leaves" => {
            let mut last = a;
            let mut grants = Vec::new();
            for i in 0..(MAX_FACTS - 1) / 2 {
                let f = x.fact(
                    2,
                    Generation::Granted(a),
                    &[last],
                    grant(1000 + i as u128, Role::Viewer),
                );
                last = f.id().unwrap();
                grants.push((1000 + i as u128, last));
                facts.push(f);
            }
            for (n, g) in grants {
                let f = x.fact(n, Generation::Granted(g), &[last], leave(g));
                last = f.id().unwrap();
                facts.push(f);
            }
        }
        // The Owner removes the Admin; the removed Admin backdates puppets
        // (lawful at their basis, outside the line), each puppet leaves.
        "backdated" => {
            let rm = x.fact(1, Generation::Initial, &[a], remove(2, a, a));
            facts.push(rm);
            let mut last = a;
            let mut grants = Vec::new();
            for i in 0..(MAX_FACTS - 2) / 2 {
                let f = x.fact(
                    2,
                    Generation::Granted(a),
                    &[last],
                    grant(1000 + i as u128, Role::Viewer),
                );
                last = f.id().unwrap();
                grants.push((1000 + i as u128, last));
                facts.push(f);
            }
            for (n, g) in grants {
                let f = x.fact(n, Generation::Granted(g), &[last], leave(g));
                last = f.id().unwrap();
                facts.push(f);
            }
        }
        // The Admin issues and cancels invitations, a chain.
        "issues" => {
            let mut last = a;
            for i in 0..MAX_FACTS - 1 {
                let action = if i % 2 == 0 {
                    Action::Issue(policy(5000 + i as u128))
                } else {
                    Action::Cancel {
                        invitation: AdmissionInvitationId::from_uuid(uuid::Uuid::from_u128(
                            5000 + i as u128 - 1,
                        )),
                    }
                };
                let f = x.fact(2, Generation::Granted(a), &[last], action);
                last = f.id().unwrap();
                facts.push(f);
            }
        }
        other => panic!("unknown shape {other}"),
    }
    for f in &facts {
        put(&doc, f);
        if let Action::Grant {
            target,
            pin: Some(_),
            ..
        } = &f.body.action
        {
            put_ref(&doc, &reference(n_of(*target)));
        }
    }
    // Member profiles at their bound, 16 per puppet pin where puppets exist.
    let held = reopen(&doc, &x.g).expect("within the bounds");
    let bytes = held.snapshot().unwrap().len();
    let mut verify = Vec::new();
    let mut project = Vec::new();
    for _ in 0..3 {
        let started = std::time::Instant::now();
        held.verify(&Evidence).unwrap();
        verify.push(started.elapsed());
        let started = std::time::Instant::now();
        held.project(&Evidence).unwrap();
        project.push(started.elapsed());
    }
    verify.sort();
    project.sort();
    println!(
        "shape={shape} facts={} bytes={bytes} verify median={:?} project(incl. verify) median={:?} max={:?}",
        facts.len(),
        verify[1],
        project[1],
        project[2]
    );
}
