// SPDX-License-Identifier: MPL-2.0

//! The independent review's attack histories on governance format 3 (review
//! findings F1 to F7), kept as regression tests. Every attacker signs with a
//! key and a reference of its own making. The caps those findings broke are
//! gone; each history now asserts the structural rule that stops it, or that
//! it changes no member, role, pin or name of any honest member.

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
fn grant_pinned(target: u128, role: Role, pin: BindingEvidenceId) -> Action {
    Action::Grant {
        target: actor(target).profile,
        expected: None,
        role,
        pin: Some(pin),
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
/// A junk fact signed by the key seed `seed` as Profile `n` on device [n; 16]
/// under the binding `reference_with(n, seed)`, its id ground below `below`
/// (a few blake3 calls; only the final body is signed).
fn ground(
    x: &Fx,
    n: u128,
    seed: u8,
    generation: Generation,
    deps: &[FactId],
    below: FactId,
    tag: &str,
) -> SignedFact {
    for i in 0u64.. {
        let body = FactBody {
            workspace: x.g.body.basis.workspace,
            governance: x.g.body.governance,
            genesis: x.g.id().unwrap(),
            actor: pinned_with(n, seed),
            issuer_generation: generation,
            dependencies: deps.iter().copied().collect(),
            action: Action::SetAppearance(appearance(&format!("{tag} {i}"))),
        };
        let bytes = SignedFact::signing_bytes(&body).unwrap();
        if FactId(*blake3::hash(&bytes).as_bytes()) < below {
            return SignedFact {
                signature: ed_sign(seed, &bytes),
                body,
            };
        }
    }
    unreachable!()
}
fn min_id(facts: &[&SignedFact]) -> FactId {
    facts.iter().map(|f| f.id().unwrap()).min().unwrap()
}

// ------------------------------------------------------------------ attacks

/// F1. A Viewer pins a reference of its own making for the Owner's ProfileId
/// (a zero-edge origin is a bare claim) and signs 64 backdated facts "as the
/// Owner" under it. A Grant naming the Owner is refused outright, so the unit
/// carrying it never verifies; the honest unit's Owner keeps acting.
#[test]
fn a_viewer_cannot_pin_a_squatter_for_the_owner_or_sign_as_the_owner() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let a = admin.id().unwrap();
    let unit = x.add(&unit, &admin).unwrap();
    let editor = x.fact(2, Generation::Granted(a), &[a], grant(3, Role::Editor));
    let e = editor.id().unwrap();
    let unit = x.add(&unit, &editor).unwrap();
    let viewer = x.fact(1, Generation::Initial, &[e], grant(4, Role::Viewer));
    let v = viewer.id().unwrap();
    let unit = x.add(&unit, &viewer).unwrap();
    let before = unit.project(&Evidence).unwrap();
    assert_eq!(before.active_role(actor(2).profile), Some(Role::Admin));

    // Viewer 4 (seed 4) pins the attacker's key (seed 0xA1) for the Owner.
    let squat = reference_with(1, 0xA1);
    let pin_owner = x.fact(
        4,
        Generation::Granted(v),
        &[v],
        grant_pinned(1, Role::Viewer, squat.id().unwrap()),
    );
    let r = pin_owner.id().unwrap();
    let below = min_id(&[&admin, &editor, &viewer, &pin_owner]);
    let forged: Vec<SignedFact> = (0..64)
        .map(|i| {
            ground(
                &x,
                1,
                0xA1,
                Generation::Granted(r),
                &[],
                below,
                &format!("o{i}"),
            )
        })
        .collect();
    let doc = raw(&unit);
    put(&doc, &pin_owner);
    put_ref(&doc, &squat);
    for f in &forged {
        put(&doc, f);
    }
    assert!(reopen(&doc, &x.g).is_err(), "the relayed unit is refused");
    // The Grant alone is what is refused: it names the Owner.
    let doc = raw(&unit);
    put(&doc, &pin_owner);
    put_ref(&doc, &squat);
    let refused = reopen(&doc, &x.g).err().expect("the Grant is refused");
    assert!(
        refused
            .to_string()
            .contains(&PinError::OwnerTarget.to_string())
    );
    let _ = r;
    let held = unit;
    let after = held.project(&Evidence).unwrap();

    // The Owner's next fact (removing the Viewer) through the write path.
    let oust = x.fact(1, Generation::Initial, &[v], remove(4, v, v));
    let owner_next = held
        .with_fact(&oust, &Evidence)
        .unwrap()
        .project(&Evidence)
        .unwrap()
        .outcomes[&oust.id().unwrap()]
        .clone();

    let mut broken = Vec::new();
    for (n, role) in [(2, Role::Admin), (3, Role::Editor), (4, Role::Viewer)] {
        if after.active_role(actor(n).profile) != Some(role) {
            broken.push(format!(
                "member {n} lost {role:?}: now {:?}",
                after.active_role(actor(n).profile)
            ));
        }
    }
    for (label, id) in [("Owner grant of Admin", a), ("Owner grant of Viewer", v)] {
        if after.outcomes[&id] != Outcome::Applied {
            broken.push(format!("{label}: {:?}", after.outcomes[&id]));
        }
    }
    if owner_next != Outcome::Applied {
        broken.push(format!("the Owner's next removal: {owner_next:?}"));
    }
    assert!(broken.is_empty(), "attack succeeded: {broken:#?}");
}

/// F2. An Admin removes a Viewer. The removed Viewer pins its own key for the
/// Admin's ProfileId (a Grant the model refuses) and signs 15 facts "as the
/// Admin". Backdated before that Grant they fail verification (the generation
/// is not in their past); signed after it they verify and the model refuses
/// every one: the removal stands and the Viewer stays removed.
#[test]
fn a_removed_viewer_signing_as_the_admin_cannot_undo_its_removal() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let a = admin.id().unwrap();
    let unit = x.add(&unit, &admin).unwrap();
    let viewer = x.fact(2, Generation::Granted(a), &[a], grant(4, Role::Viewer));
    let v = viewer.id().unwrap();
    let unit = x.add(&unit, &viewer).unwrap();
    let rm = x.fact(2, Generation::Granted(a), &[v], remove(4, v, v));
    let unit = x.add(&unit, &rm).unwrap();
    assert_eq!(
        unit.project(&Evidence)
            .unwrap()
            .active_role(actor(4).profile),
        None
    );

    let squat = reference_with(2, 0xA2);
    let pin_admin = x.fact(
        4,
        Generation::Granted(v),
        &[v],
        grant_pinned(2, Role::Viewer, squat.id().unwrap()),
    );
    let r = pin_admin.id().unwrap();
    // Backdated: the squat Grant is not in their past.
    let doc = raw(&unit);
    put(&doc, &pin_admin);
    put_ref(&doc, &squat);
    put(
        &doc,
        &ground(
            &x,
            2,
            0xA2,
            Generation::Granted(r),
            &[v],
            rm.id().unwrap(),
            "a",
        ),
    );
    assert!(
        reopen(&doc, &x.g)
            .err()
            .unwrap()
            .to_string()
            .contains(&PinError::GenerationNotInPast.to_string())
    );
    // After it: they verify, and change nothing.
    let doc = raw(&unit);
    put(&doc, &pin_admin);
    put_ref(&doc, &squat);
    for i in 0..15 {
        put(
            &doc,
            &ground(
                &x,
                2,
                0xA2,
                Generation::Granted(r),
                &[r],
                rm.id().unwrap(),
                &format!("a{i}"),
            ),
        );
    }
    let projection = reopen(&doc, &x.g)
        .expect("the relayed unit verifies")
        .project(&Evidence)
        .unwrap();
    assert_eq!(
        (
            projection.outcomes[&rm.id().unwrap()].clone(),
            projection.active_role(actor(4).profile)
        ),
        (Outcome::Applied, None),
        "the removed Viewer is back"
    );
}

/// F3. One Viewer mints four sockpuppet Profiles with Grants the model
/// refuses, and each sockpuppet signs 16 facts under its pin. With no caps
/// they evict nothing: the Admin's applied Grant stays applied and the Admin
/// keeps acting. Backdated before their minting Grant they would not verify.
#[test]
fn sockpuppets_minted_by_refused_grants_never_evict_an_applied_grant() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let a = admin.id().unwrap();
    let unit = x.add(&unit, &admin).unwrap();
    let viewer = x.fact(1, Generation::Initial, &[a], grant(4, Role::Viewer));
    let v = viewer.id().unwrap();
    let unit = x.add(&unit, &viewer).unwrap();
    let editor = x.fact(2, Generation::Granted(a), &[v], grant(3, Role::Editor));
    let e = editor.id().unwrap();
    let unit = x.add(&unit, &editor).unwrap();
    assert_eq!(
        unit.project(&Evidence)
            .unwrap()
            .active_role(actor(3).profile),
        Some(Role::Editor)
    );

    let doc = raw(&unit);
    let below = min_id(&[&admin, &viewer, &editor]);
    for puppet in 60..64u128 {
        let mint = x.fact(4, Generation::Granted(v), &[v], grant(puppet, Role::Editor));
        put(&doc, &mint);
        put_ref(&doc, &reference(puppet));
        for i in 0..16 {
            put(
                &doc,
                &ground(
                    &x,
                    puppet,
                    puppet as u8,
                    Generation::Granted(mint.id().unwrap()),
                    &[mint.id().unwrap()],
                    below,
                    &format!("p{puppet} {i}"),
                ),
            );
        }
    }
    let held = reopen(&doc, &x.g).expect("the relayed unit verifies");
    let projection = held.project(&Evidence).unwrap();
    // The Admin's next act, after seeing every sockpuppet's last fact.
    let facts = held.facts().unwrap();
    let mut heads: std::collections::BTreeSet<FactId> = facts.keys().copied().collect();
    for f in facts.values() {
        for d in &f.body.dependencies {
            heads.remove(d);
        }
    }
    let heads: Vec<FactId> = heads.into_iter().take(MAX_DEPENDENCIES).collect();
    let next = x.fact(2, Generation::Granted(a), &heads, grant(70, Role::Viewer));
    let next_outcome = x
        .add(&held, &next)
        .unwrap()
        .project(&Evidence)
        .unwrap()
        .outcomes[&next.id().unwrap()]
        .clone();
    let mut broken = Vec::new();
    if projection.outcomes[&e] != Outcome::Applied {
        broken.push(format!(
            "Admin's applied Grant of Editor 3: {:?}",
            projection.outcomes[&e]
        ));
    }
    if projection.active_role(actor(3).profile) != Some(Role::Editor) {
        broken.push("Editor 3 is no longer a member".into());
    }
    if next_outcome != Outcome::Applied {
        broken.push(format!("the Admin's next Grant: {next_outcome:?}"));
    }
    assert!(broken.is_empty(), "attack succeeded: {broken:#?}");
}

/// F4. A Viewer pins its own key for Editor 3's ProfileId and signs 16
/// member-profile facts "as Editor 3". They count against the squatter's pin,
/// never Editor 3's, and name a generation Editor 3 does not hold: Editor 3's
/// name stays, and Editor 3 can still state another.
#[test]
fn a_squatter_cannot_spend_or_replace_a_members_name() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let editor = x.fact(1, Generation::Initial, &[], grant(3, Role::Editor));
    let e = editor.id().unwrap();
    let unit = x.add(&unit, &editor).unwrap();
    let viewer = x.fact(1, Generation::Initial, &[e], grant(4, Role::Viewer));
    let v = viewer.id().unwrap();
    let unit = x.add(&unit, &viewer).unwrap();
    let stated = x.fact(
        3,
        Generation::Granted(e),
        &[v],
        Action::SetMemberProfile(MemberProfile {
            name: "Ada".into(),
            color: None,
        }),
    );
    let unit = x.add(&unit, &stated).unwrap();
    assert_eq!(
        unit.project(&Evidence).unwrap().profiles[&actor(3).profile].name,
        "Ada"
    );
    let squat = reference_with(3, 0xA3);
    let pin_editor = x.fact(
        4,
        Generation::Granted(v),
        &[v],
        grant_pinned(3, Role::Viewer, squat.id().unwrap()),
    );
    let r = pin_editor.id().unwrap();
    let doc = raw(&unit);
    put(&doc, &pin_editor);
    put_ref(&doc, &squat);
    let below = stated.id().unwrap();
    let mut squatted = Vec::new();
    for i in 0..MEMBER_PROFILE_ALLOWANCE {
        // Ground member-profile facts as Editor 3 under the squatted pin.
        let mut j = 0u64;
        let f = loop {
            let body = FactBody {
                workspace: x.g.body.basis.workspace,
                governance: x.g.body.governance,
                genesis: x.g.id().unwrap(),
                actor: pinned_with(3, 0xA3),
                issuer_generation: Generation::Granted(r),
                dependencies: [r].into_iter().collect(),
                action: Action::SetMemberProfile(MemberProfile {
                    name: format!("x{i} {j}"),
                    color: None,
                }),
            };
            let bytes = SignedFact::signing_bytes(&body).unwrap();
            if FactId(*blake3::hash(&bytes).as_bytes()) < below {
                break SignedFact {
                    signature: ed_sign(0xA3, &bytes),
                    body,
                };
            }
            j += 1;
        };
        put(&doc, &f);
        squatted.push(f.id().unwrap());
    }
    let held = reopen(&doc, &x.g).expect("the relayed unit verifies");
    let projection = held.project(&Evidence).unwrap();
    assert_eq!(
        projection
            .profiles
            .get(&actor(3).profile)
            .map(|p| p.name.clone()),
        Some("Ada".to_string()),
        "Editor 3's own name was evicted by facts signed with another key: {:?}",
        projection.outcomes[&stated.id().unwrap()]
    );
    let restated = x.fact(
        3,
        Generation::Granted(e),
        &[stated.id().unwrap()],
        Action::SetMemberProfile(MemberProfile {
            name: "Ada Lovelace".into(),
            color: None,
        }),
    );
    let projection = x.add(&held, &restated).unwrap().project(&Evidence).unwrap();
    assert_eq!(projection.profiles[&actor(3).profile].name, "Ada Lovelace");
    // Even having seen all sixteen first (so they come first in the
    // canonical order), Editor 3's own statement counts: the allowance is
    // the squatter pin's, not the ProfileId's.
    let mut seen = squatted.clone();
    seen.push(stated.id().unwrap());
    let after_seeing = x.fact(
        3,
        Generation::Granted(e),
        &seen,
        Action::SetMemberProfile(MemberProfile {
            name: "Countess".into(),
            color: None,
        }),
    );
    let projection = x
        .add(&held, &after_seeing)
        .unwrap()
        .project(&Evidence)
        .unwrap();
    assert_eq!(
        projection.outcomes[&after_seeing.id().unwrap()],
        Outcome::Applied
    );
    assert_eq!(projection.profiles[&actor(3).profile].name, "Countess");
}

/// F5. With the caps, admissions spent the Owner's lifetime allowance. Now
/// 63 admissions signed by the Owner's device leave the Owner able to remove
/// an Admin, as before this slice; the only bound is the unit's size.
#[test]
fn admissions_never_spend_an_owner_allowance() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let a = admin.id().unwrap();
    let doc = raw(&x.add(&unit, &admin).unwrap());
    put_ref(&doc, &reference(2));
    let mut last = a;
    for n in 0..63u128 {
        let g = x.fact(
            1,
            Generation::Initial,
            &[last],
            grant(100 + n, Role::Viewer),
        );
        put(&doc, &g);
        put_ref(&doc, &reference(100 + n));
        last = g.id().unwrap();
    }
    let held = reopen(&doc, &x.g).unwrap();
    let oust = x.fact(1, Generation::Initial, &[last], remove(2, a, a));
    let outcome = held
        .with_fact(&oust, &Evidence)
        .unwrap()
        .project(&Evidence)
        .unwrap()
        .outcomes[&oust.id().unwrap()]
        .clone();
    assert_eq!(
        outcome,
        Outcome::Applied,
        "the Owner cannot remove the Admin"
    );
}

// -------------------------------------------------------------------- held

/// A second encoding of a format 3 Grant (pin as null, pin first, duplicate
/// key, uppercase map spelling) refuses.
#[test]
fn no_second_encoding_of_a_pinned_grant_or_a_map_entry_verifies() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let text = serde_json::to_string(&admin).unwrap();
    let pin = serde_json::to_string(&reference(2).id().unwrap()).unwrap();
    let variants = [
        text.replace(
            r#""role":"Admin","pin":"#,
            r#""role":"Admin","pin":null,"pin":"#,
        ),
        text.replace(
            &format!(r#""expected":null,"role":"Admin","pin":{pin}"#),
            &format!(r#""pin":{pin},"expected":null,"role":"Admin""#),
        ),
        text.replace(r#""workspace":"#, r#" "workspace":"#),
    ];
    for variant in variants {
        assert_ne!(variant, text);
        let doc = raw(&unit);
        doc.get_map("facts")
            .insert(&admin.id().unwrap().key(), variant.as_str())
            .unwrap();
        put_ref(&doc, &reference(2));
        assert!(reopen(&doc, &x.g).is_err(), "accepted: {variant}");
    }
    // A pinless format 3 Grant whose JSON says "pin":null.
    let mut pinless = admin.clone();
    if let Action::Grant { pin, .. } = &mut pinless.body.action {
        *pin = None;
    }
    let doc = raw(&unit);
    doc.get_map("facts")
        .insert(
            &pinless.id().unwrap().key(),
            serde_json::to_string(&pinless)
                .unwrap()
                .replace(r#""role":"Admin""#, r#""role":"Admin","pin":null"#)
                .as_str(),
        )
        .unwrap();
    assert!(reopen(&doc, &x.g).is_err());
    // Map spelling: uppercase key, uppercase value, padded value.
    let r = reference(2);
    let key = evidence_key(r.id().unwrap());
    let value = r.storage().unwrap();
    for (k, val) in [
        (key.to_uppercase(), value.clone()),
        (key.clone(), value.to_uppercase()),
        (key.clone(), format!("{value} ")),
        (format!(" {key}"), value.clone()),
    ] {
        let doc = raw(&unit);
        put(&doc, &admin);
        doc.get_map("references").insert(&k, val.as_str()).unwrap();
        assert!(reopen(&doc, &x.g).is_err());
    }
    // A child container under `references` refuses.
    let doc = raw(&unit);
    doc.get_map("references")
        .insert_container(&key, loro::LoroMap::new())
        .unwrap();
    assert!(reopen(&doc, &x.g).is_err());
}

/// Two devices with the same facts, merged in either order, agree on the
/// accepted set, members, pins and names, including concurrent Grants pinning
/// different references for one Profile and concurrent member profiles.
#[test]
fn concurrent_pinned_grants_converge_and_the_owners_pin_wins() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let a = admin.id().unwrap();
    let unit = x.add(&unit, &admin).unwrap();
    // Owner and Admin concurrently admit member 5 under different devices.
    let by_owner = x.fact(
        1,
        Generation::Initial,
        &[a],
        grant_pinned(5, Role::Editor, pinned_with(5, 51).binding),
    );
    let by_admin = x.fact(
        2,
        Generation::Granted(a),
        &[a],
        grant_pinned(5, Role::Viewer, pinned_with(5, 52).binding),
    );
    // Distinct writer peers (a candidate keeps its unit's peer).
    unit.set_peer_id(31).unwrap();
    let left = unit
        .with_grant(&by_owner, &reference_with(5, 51), &Evidence)
        .unwrap();
    unit.set_peer_id(32).unwrap();
    let right = unit
        .with_grant(&by_admin, &reference_with(5, 52), &Evidence)
        .unwrap();
    let l = raw(&left);
    let rr = raw(&right);
    l.import(&rr.export(ExportMode::Snapshot).unwrap()).unwrap();
    rr.import(&raw(&left).export(ExportMode::Snapshot).unwrap())
        .unwrap();
    let pl = reopen(&l, &x.g).unwrap().project(&Evidence).unwrap();
    let pr = reopen(&rr, &x.g).unwrap().project(&Evidence).unwrap();
    assert_eq!(pl.members, pr.members);
    assert_eq!(pl.outcomes, pr.outcomes);
    assert_eq!(pl.pins, pr.pins);
    // Owner precedence: the Owner's pin wins.
    assert_eq!(pl.pin(actor(5).profile), Some(pinned_with(5, 51).binding));
    // The Admin's pinned reference stays in the map, inert.
    assert_eq!(reopen(&l, &x.g).unwrap().references().unwrap().len(), 4);
}

/// F6, recorded and not fixed here (see `Governance::staged_import`). A
/// member's device writes two different signed facts under the same Loro op
/// ids and sends one to each device. Each unit verifies, their version vectors
/// are equal, and a version-vector exchange transfers nothing: they hold
/// different members. Ingress must exchange fact sets, not version vectors.
#[test]
fn equivocation_under_one_loro_op_id_leaves_equal_versions_with_different_members() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let a = admin.id().unwrap();
    let unit = x.add(&unit, &admin).unwrap();
    let base = unit.version();
    let fork = |n: u128| {
        let f = x.fact(2, Generation::Granted(a), &[a], grant(n, Role::Viewer));
        let d = raw(&unit);
        d.set_peer_id(500).unwrap();
        put(&d, &f);
        put_ref(&d, &reference(n));
        d.commit();
        d.export(ExportMode::updates(&base)).unwrap()
    };
    let (to_left, to_right) = (fork(5), fork(6));
    let left = raw(&unit);
    left.set_peer_id(601).unwrap();
    left.import(&to_left).unwrap();
    let right = raw(&unit);
    right.set_peer_id(602).unwrap();
    right.import(&to_right).unwrap();
    // Sync both ways by version vector, as every Loro exchange does.
    let lr = left.export(ExportMode::updates(&right.oplog_vv())).unwrap();
    let rl = right.export(ExportMode::updates(&left.oplog_vv())).unwrap();
    right.import(&lr).unwrap();
    left.import(&rl).unwrap();
    assert_eq!(left.oplog_vv(), right.oplog_vv());
    let pl = reopen(&left, &x.g).unwrap().project(&Evidence).unwrap();
    let pr = reopen(&right, &x.g).unwrap().project(&Evidence).unwrap();
    assert_ne!(
        (
            pl.active_role(actor(5).profile),
            pl.active_role(actor(6).profile)
        ),
        (
            pr.active_role(actor(5).profile),
            pr.active_role(actor(6).profile)
        ),
        "the limitation this records no longer holds: update the ingress notes"
    );
}

/// What `validate_name` lets a member call themselves: display code must
/// neutralize it (`MemberView`).
#[test]
fn member_names_may_hold_controls_that_display_must_neutralize() {
    for name in [
        "\u{202E}nimdA",
        "A\u{0000}B",
        "line\nbreak",
        "\u{200B}",
        "Аda", // Cyrillic A
    ] {
        let profile = MemberProfile {
            name: name.into(),
            color: Some("\u{202E}".repeat(1)),
        };
        assert!(profile.validate().is_ok(), "{name:?} refused");
    }
}

/// The cost of a unit stuffed with one hostile Admin's junk (refused at its
/// basis, every fact a chain link), plus 63 Owner Grants and 16 Owner names.
/// `KORU_REVIEW_N` sets the junk count, `KORU_REVIEW_WIDTH` how many earlier
/// facts each names. Run in a release build:
/// `cargo test --release -p koru-store-core --lib projection_cost_of_a_stuffed
/// -- --ignored --nocapture`.
#[test]
#[ignore = "measurement; run in release with --ignored --nocapture"]
fn projection_cost_of_a_stuffed_unit() {
    let n: usize = std::env::var("KORU_REVIEW_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(MAX_FACTS - 80);
    let x = Fx::pinned();
    let unit = x.create(7);
    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let a = admin.id().unwrap();
    let doc = raw(&x.add(&unit, &admin).unwrap());
    let started = std::time::Instant::now();
    let width: usize = std::env::var("KORU_REVIEW_WIDTH")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let mut last = a;
    let mut recent: std::collections::VecDeque<FactId> = [a].into();
    for i in 0..n {
        let deps: Vec<FactId> = recent.iter().copied().collect();
        let f = x.fact(
            2,
            Generation::Granted(a),
            &deps,
            Action::SetAppearance(appearance(&format!("junk {i}"))),
        );
        last = f.id().unwrap();
        recent.push_back(last);
        if recent.len() > width {
            recent.pop_front();
        }
        put(&doc, &f);
    }
    // The Owner's 63 facts each observe the junk head and its previous fact.
    let mut owner_last = a;
    for i in 0..63u128 {
        let f = x.fact(
            1,
            Generation::Initial,
            &[owner_last, last],
            grant_pinned(200 + i, Role::Viewer, reference(200 + i).id().unwrap()),
        );
        owner_last = f.id().unwrap();
        put(&doc, &f);
        put_ref(&doc, &reference(200 + i));
    }
    // 16 member-profile statements by the Owner, each observing the head.
    for i in 0..16 {
        let f = x.fact(
            1,
            Generation::Initial,
            &[owner_last, last],
            Action::SetMemberProfile(MemberProfile {
                name: format!("Owner {i}"),
                color: None,
            }),
        );
        put(&doc, &f);
    }
    put_ref(&doc, &reference(2));
    println!("built {} facts in {:?}", n + 80, started.elapsed());
    let started = std::time::Instant::now();
    let held = reopen(&doc, &x.g).unwrap();
    println!("from_snapshot (load + verify): {:?}", started.elapsed());
    let started = std::time::Instant::now();
    held.verify(&Evidence).unwrap();
    let verify = started.elapsed();
    let started = std::time::Instant::now();
    let projection = held.project(&Evidence).unwrap();
    let project = started.elapsed();
    println!(
        "n={n} verify={verify:?} project(incl. verify)={project:?} members={}",
        projection.members.len()
    );
    let snapshot = held.snapshot().unwrap();
    println!("snapshot bytes={}", snapshot.len());
}
