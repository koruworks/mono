// SPDX-License-Identifier: MPL-2.0

//! Frozen literals for the member-profile fact (with and without its optional
//! emoji) and for one complete format 3 projection. Written against the
//! Store-owned implementation before the neutral governance extraction, so a
//! moved encoder or reducer adapter cannot regenerate its own expectations.

use super::*;
use crate::profile_units::binding::evidence_key;
use std::fmt::Write as _;

fn grant(target: u128, role: Role) -> Action {
    Action::Grant {
        target: actor(target).profile,
        expected: None,
        role,
        pin: None,
    }
}

fn member(name: &str, icon: Option<&str>) -> Action {
    Action::SetMemberProfile(MemberProfile {
        name: name.into(),
        color: Some(format!("color:{name}")),
        icon: icon.map(str::to_string),
    })
}

/// Every field of a projection, full ids only, in map order.
pub(super) fn render(p: &GovernanceProjection) -> String {
    let generation = |value: Generation| match value {
        Generation::Initial => "Initial".to_string(),
        Generation::Granted(id) => format!("Granted({})", id.key()),
    };
    let mut out = String::new();
    writeln!(
        out,
        "appearance {:?} {:?} {:?}",
        p.appearance.name, p.appearance.icon, p.appearance.color
    )
    .unwrap();
    for (profile, (held, predecessor, role)) in &p.members {
        writeln!(
            out,
            "member {profile} {} {} {role:?}",
            generation(*held),
            predecessor.map_or("-".to_string(), FactId::key)
        )
        .unwrap();
    }
    for (id, outcome) in &p.outcomes {
        writeln!(out, "outcome {} {outcome:?}", id.key()).unwrap();
    }
    for id in &p.order {
        writeln!(out, "order {}", id.key()).unwrap();
    }
    for (instance, state) in &p.invitations {
        let issued: Vec<_> = state.issued.iter().map(|i| i.fact.key()).collect();
        writeln!(
            out,
            "invitation {instance} {issued:?} cancelled={} redeemable={:?}",
            state.cancelled,
            state.redeemable.map(FactId::key)
        )
        .unwrap();
    }
    for (profile, (pin, kind)) in &p.pins {
        writeln!(out, "pin {profile} {} {kind:?}", evidence_key(*pin)).unwrap();
    }
    for (profile, stated) in &p.profiles {
        writeln!(
            out,
            "profile {profile} {:?} {:?} {:?}",
            stated.name, stated.color, stated.icon
        )
        .unwrap();
    }
    out
}

/// One format 3 history covering an applied Grant, a role change, a refused
/// Grant by a Viewer, member profiles with and without an emoji, a removal
/// that drops the removed member's name, an invitation and an appearance.
pub(super) fn history() -> (SignedGenesis, Vec<SignedFact>) {
    let x = Fx::pinned();
    let a = x.fact(1, Generation::Initial, &[], grant(2, Role::Editor));
    let b = x.fact(
        1,
        Generation::Initial,
        &[a.id().unwrap()],
        grant(3, Role::Viewer),
    );
    let b_id = b.id().unwrap();
    let refused = x.fact(
        3,
        Generation::Granted(b_id),
        &[b_id],
        grant(4, Role::Editor),
    );
    let promote = x.fact(
        1,
        Generation::Initial,
        &[a.id().unwrap(), b_id],
        Action::SetRole {
            target: actor(2).profile,
            expected: Expected {
                generation: Generation::Granted(a.id().unwrap()),
                predecessor: Some(a.id().unwrap()),
            },
            role: Role::Admin,
        },
    );
    let ada = x.fact(
        2,
        Generation::Granted(a.id().unwrap()),
        &[promote.id().unwrap()],
        member("Ada", None),
    );
    let fox = x.fact(
        3,
        Generation::Granted(b_id),
        &[b_id],
        member("Fox", Some("🦊")),
    );
    let remove = x.fact(
        2,
        Generation::Granted(a.id().unwrap()),
        &[promote.id().unwrap(), fox.id().unwrap()],
        Action::Remove {
            target: actor(3).profile,
            expected: Expected {
                generation: Generation::Granted(b_id),
                predecessor: Some(b_id),
            },
        },
    );
    let issue = x.fact(
        1,
        Generation::Initial,
        &[promote.id().unwrap()],
        Action::Issue(policy(30)),
    );
    let look = x.fact(
        1,
        Generation::Initial,
        &[issue.id().unwrap(), remove.id().unwrap()],
        Action::SetAppearance(Appearance {
            name: "Renamed".into(),
            icon: Some("🌿".into()),
            color: None,
        }),
    );
    (
        x.g.clone(),
        vec![a, b, refused, promote, ada, fox, remove, issue, look],
    )
}

#[test]
fn member_profile_fact_bytes_with_and_without_emoji_are_fixed_vectors() {
    let (g, facts) = history();
    assert_eq!(g.id().unwrap().key(), GENESIS);
    let ada = &facts[4];
    let fox = &facts[5];
    // An absent emoji is not encoded: these are the bytes a member-profile
    // fact signed before the optional `icon` field existed.
    let ada_literal = concat!(
        "koru:workspace-governance:fact:v1\0",
        r#"{"workspace":"00000000-0000-0000-0000-00000000000a","governance":"00000000-0000-0000-0000-00000000000c","genesis":GENESIS_BYTES,"actor":{"profile":"00000000-0000-0000-0000-000000000002","device":[2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2],"binding":ADA_BINDING},"issuer_generation":{"Granted":GRANT_BYTES},"dependencies":[PROMOTE_BYTES],"action":{"SetMemberProfile":{"name":"Ada","color":"color:Ada"}}}"#
    );
    let bytes = |id: FactId| serde_json::to_string(&id).unwrap();
    let expected = ada_literal
        .replace("GENESIS_BYTES", &bytes(g.id().unwrap()))
        .replace(
            "ADA_BINDING",
            &serde_json::to_string(&pinned(2).binding).unwrap(),
        )
        .replace("GRANT_BYTES", &bytes(facts[0].id().unwrap()))
        .replace("PROMOTE_BYTES", &bytes(facts[3].id().unwrap()));
    assert_eq!(
        SignedFact::signing_bytes(&ada.body).unwrap(),
        expected.as_bytes()
    );
    assert_eq!(ada.id().unwrap().key(), ADA);
    assert_eq!(
        serde_json::to_string(&fox.body.action).unwrap(),
        r#"{"SetMemberProfile":{"name":"Fox","color":"color:Fox","icon":"🦊"}}"#
    );
    assert_eq!(fox.id().unwrap().key(), FOX);
    // Ed25519 is deterministic: the stored signature is a fixed vector too.
    assert_eq!(
        ada.signature
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
        ADA_SIGNATURE
    );
}

#[test]
fn a_format_three_projection_is_a_fixed_vector() {
    let (g, facts) = history();
    let x = Fx { g };
    let mut unit = x.create(7);
    for fact in &facts {
        unit = x.add(&unit, fact).unwrap();
    }
    assert_eq!(render(&unit.project(&Evidence).unwrap()), PROJECTION);
}

const GENESIS: &str = "531df295346f577ba5f8a3280b69c0976c9eacf4331d8d5260ad612142273d6e";
const ADA: &str = "a358dca34f297deb9008ea0acebd309e51baab52dee5b3c73de7da80790b400f";
const FOX: &str = "92cafb20d584e62222e39581c5ab47e1c110aa6703766437feb8ec64b40c7bf0";
const ADA_SIGNATURE: &str = "37ec868a378373a8c7be20cbb35240faa68bc967700403b0263934b12e30dac4f7aedf1ef800f8561e6865798cf975eb5a41ae316a79cbd5c749daf4f6442002";
pub(super) const PROJECTION: &str = concat!(
    "appearance \"Renamed\" Some(\"🌿\") None\n",
    "member 00000000-0000-0000-0000-000000000001 Initial - Some(Owner)\n",
    "member 00000000-0000-0000-0000-000000000002 Granted(56a4c6e400ef60d51b8d00f58aea20f4d744b805ee25740b7ad389a4b0525a5d) d93db3b196128218ca4ac87c74f938f4c3efa29bd29ceda23937c7c9ee3e7286 Some(Admin)\n",
    "member 00000000-0000-0000-0000-000000000003 Granted(a56aa6986532acf239fac506fb99f31cf473f064df620db32042a5bdbb1bee09) b9eb5a658d1f30fbe03e78bf7245aca21f7f574c21ffbf4fdc1b3be2ec537ac4 None\n",
    "outcome 21ea6ae9a99063c48c572f825649fc2c09e91b91519de7904a15cc2c34106cc2 RejectedAtBasis(NotPermitted)\n",
    "outcome 28dd8f8bccd4190ee3b49aa6df9dd1da66f7445cfc67e0a14df13b77944415a0 Applied\n",
    "outcome 56a4c6e400ef60d51b8d00f58aea20f4d744b805ee25740b7ad389a4b0525a5d Applied\n",
    "outcome 92cafb20d584e62222e39581c5ab47e1c110aa6703766437feb8ec64b40c7bf0 RejectedAtProjection(IssuerInactive)\n",
    "outcome a358dca34f297deb9008ea0acebd309e51baab52dee5b3c73de7da80790b400f Applied\n",
    "outcome a56aa6986532acf239fac506fb99f31cf473f064df620db32042a5bdbb1bee09 Applied\n",
    "outcome b9eb5a658d1f30fbe03e78bf7245aca21f7f574c21ffbf4fdc1b3be2ec537ac4 Applied\n",
    "outcome d93db3b196128218ca4ac87c74f938f4c3efa29bd29ceda23937c7c9ee3e7286 Applied\n",
    "outcome f8e3a9cd3580fe17bfa3af6a7e8f5aa14bf4dd73076110b883b8a84911e2dfff Applied\n",
    "order 56a4c6e400ef60d51b8d00f58aea20f4d744b805ee25740b7ad389a4b0525a5d\n",
    "order a56aa6986532acf239fac506fb99f31cf473f064df620db32042a5bdbb1bee09\n",
    "order 21ea6ae9a99063c48c572f825649fc2c09e91b91519de7904a15cc2c34106cc2\n",
    "order d93db3b196128218ca4ac87c74f938f4c3efa29bd29ceda23937c7c9ee3e7286\n",
    "order b9eb5a658d1f30fbe03e78bf7245aca21f7f574c21ffbf4fdc1b3be2ec537ac4\n",
    "order 28dd8f8bccd4190ee3b49aa6df9dd1da66f7445cfc67e0a14df13b77944415a0\n",
    "order f8e3a9cd3580fe17bfa3af6a7e8f5aa14bf4dd73076110b883b8a84911e2dfff\n",
    "invitation 00000000-0000-0000-0000-00000000001e [\"28dd8f8bccd4190ee3b49aa6df9dd1da66f7445cfc67e0a14df13b77944415a0\"] cancelled=false redeemable=Ok(\"28dd8f8bccd4190ee3b49aa6df9dd1da66f7445cfc67e0a14df13b77944415a0\")\n",
    "pin 00000000-0000-0000-0000-000000000001 62fa965c5bf2102d21084d22590e6e1e2b1b4506046143784eed255ef5ee381c Origin\n",
    "pin 00000000-0000-0000-0000-000000000002 e3f8fa55f71e8c8bc510a36354cce31574ce0eac4cd9e5a7cb0b645868d27401 Origin\n",
    "pin 00000000-0000-0000-0000-000000000003 0e976c9a638a5250fd9e8993dd12ba608f6322885a922affdfe1f2f2d3a8348f Origin\n",
    "profile 00000000-0000-0000-0000-000000000002 \"Ada\" Some(\"color:Ada\") None\n",
);
