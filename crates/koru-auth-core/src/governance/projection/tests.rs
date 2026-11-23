// SPDX-License-Identifier: MPL-2.0

//! The neutral projection and history check over one format 3 history, with
//! the frozen literals Store pins for the same history through its unit
//! (`koru_store_core` `collaboration::tests::vectors`). Those were written
//! against the Store-owned projection before it moved here; they are copied,
//! never regenerated from this implementation.

use super::*;
use crate::admission::Mode;
use crate::binding::{BindingReference, DeviceIdentity, evidence_key};
use crate::governance::history::verify_pinned_history;
use crate::governance::pins::PinError;
use crate::governance::{
    ActivationBasis, Commitment, CutMode, Designation, Disclosure, FactBody, GenesisBody,
    InvitationRules,
};
use crate::{AdmissionTransferId, DocumentId, WorkspaceId};
use ed25519_dalek::Signer as _;
use std::fmt::Write as _;

// Member n's origin device has key seed n and device id [n; 16], and its
// zero-edge origin reference is what its memberships pin: Store's fixture.
fn profile(n: u128) -> ProfileId {
    ProfileId::from_uuid(uuid::Uuid::from_u128(n))
}
fn identity(n: u128) -> DeviceIdentity {
    let seed = n as u8;
    DeviceIdentity {
        device: [seed; 16],
        public_key: ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
            .verifying_key()
            .to_bytes(),
        endpoint: [seed ^ 0x5a; 32],
    }
}
fn reference(n: u128) -> BindingReference {
    BindingReference::device_chain(profile(n), identity(n), identity(n), vec![]).unwrap()
}
fn pinned(n: u128) -> Actor {
    Actor {
        profile: profile(n),
        device: [n as u8; 16],
        binding: reference(n).id().unwrap(),
    }
}
fn ed_sign(n: u128, message: &[u8]) -> Vec<u8> {
    ed25519_dalek::SigningKey::from_bytes(&[n as u8; 32])
        .sign(message)
        .to_bytes()
        .to_vec()
}
fn genesis() -> SignedGenesis {
    let body = GenesisBody {
        basis: ActivationBasis {
            workspace: WorkspaceId::from_uuid(uuid::Uuid::from_u128(10)),
            authority_id: [9; 32],
            actor: pinned(1),
        },
        request_id: [8; 16],
        manifest: DocumentId::from_uuid(uuid::Uuid::from_u128(11)),
        governance: DocumentId::from_uuid(uuid::Uuid::from_u128(12)),
        manifest_version: b"[]".to_vec(),
        appearance: Appearance {
            name: "Original".into(),
            icon: None,
            color: None,
        },
        initial_attachments: Some(Commitment {
            mode: CutMode::CurrentStateWithTrashV1,
            digest: FactId([5; 32]),
            resources: 0,
            hashes: 0,
        }),
        invitations: Some(InvitationRules::V1),
    };
    SignedGenesis {
        signature: ed_sign(1, &SignedGenesis::signing_bytes(&body).unwrap()),
        body,
    }
}
/// A fact by member n from its origin device. A Grant without a pin is
/// given its target's origin pin.
fn signed(
    g: &SignedGenesis,
    n: u128,
    generation: Generation,
    dependencies: &[FactId],
    action: Action,
) -> SignedFact {
    let action = match action {
        Action::Grant {
            target,
            expected,
            role,
            pin: None,
        } => Action::Grant {
            target,
            expected,
            role,
            pin: Some(pinned(target.as_uuid().as_u128()).binding),
        },
        other => other,
    };
    let body = FactBody {
        workspace: g.body.basis.workspace,
        governance: g.body.governance,
        genesis: g.id().unwrap(),
        actor: pinned(n),
        issuer_generation: generation,
        dependencies: dependencies.iter().copied().collect(),
        action,
    };
    SignedFact {
        signature: ed_sign(n, &SignedFact::signing_bytes(&body).unwrap()),
        body,
    }
}
fn grant(target: u128, role: Role) -> Action {
    Action::Grant {
        target: profile(target),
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
fn policy(instance: u128) -> InvitationPolicy {
    InvitationPolicy {
        instance: AdmissionInvitationId::from_uuid(uuid::Uuid::from_u128(instance)),
        mode: Mode::OneOff,
        role: Role::Editor,
        disclosure: Disclosure {
            history: true,
            trash: false,
        },
        expires_at_ms: 86_400_000,
        secret_digest: [6; 32],
        redeemer: Designation {
            generation: 1,
            transfer: AdmissionTransferId::from_uuid(uuid::Uuid::from_u128(77)),
        },
    }
}

/// Store's vector history: an applied Grant, a role change, a refused Grant
/// by a Viewer, member profiles with and without an emoji, a removal that
/// drops the removed member's name, an invitation and an appearance.
fn history() -> (SignedGenesis, Vec<SignedFact>) {
    let g = genesis();
    let a = signed(&g, 1, Generation::Initial, &[], grant(2, Role::Editor));
    let a_id = a.id().unwrap();
    let b = signed(&g, 1, Generation::Initial, &[a_id], grant(3, Role::Viewer));
    let b_id = b.id().unwrap();
    let refused = signed(
        &g,
        3,
        Generation::Granted(b_id),
        &[b_id],
        grant(4, Role::Editor),
    );
    let promote = signed(
        &g,
        1,
        Generation::Initial,
        &[a_id, b_id],
        Action::SetRole {
            target: profile(2),
            expected: Expected {
                generation: Generation::Granted(a_id),
                predecessor: Some(a_id),
            },
            role: Role::Admin,
        },
    );
    let ada = signed(
        &g,
        2,
        Generation::Granted(a_id),
        &[promote.id().unwrap()],
        member("Ada", None),
    );
    let fox = signed(
        &g,
        3,
        Generation::Granted(b_id),
        &[b_id],
        member("Fox", Some("🦊")),
    );
    let remove = signed(
        &g,
        2,
        Generation::Granted(a_id),
        &[promote.id().unwrap(), fox.id().unwrap()],
        Action::Remove {
            target: profile(3),
            expected: Expected {
                generation: Generation::Granted(b_id),
                predecessor: Some(b_id),
            },
        },
    );
    let issue = signed(
        &g,
        1,
        Generation::Initial,
        &[promote.id().unwrap()],
        Action::Issue(policy(30)),
    );
    let look = signed(
        &g,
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
        g,
        vec![a, b, refused, promote, ada, fox, remove, issue, look],
    )
}

fn held(facts: &[SignedFact]) -> BTreeMap<FactId, SignedFact> {
    facts
        .iter()
        .map(|fact| (fact.id().unwrap(), fact.clone()))
        .collect()
}

/// The genesis pins member 1; each Grant pins its target, the refused one
/// included.
fn references() -> References {
    (1..=4)
        .map(|n| (reference(n).id().unwrap(), reference(n)))
        .collect()
}

/// Every field of a projection, full ids only, in map order: Store's render.
fn render(p: &GovernanceProjection) -> String {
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

#[test]
fn the_history_verifies_from_its_own_bytes_and_projects_to_the_frozen_vector() {
    let (g, facts) = history();
    assert_eq!(g.id().unwrap().key(), GENESIS);
    let facts = held(&facts);
    verify_pinned_history(&g, &facts, &references(), None).unwrap();
    let projection = project(&g, &facts, &references()).unwrap();
    assert_eq!(render(&projection), PROJECTION);
    // The member views other members are shown: the removed member is gone,
    // and the name stays the redacted one in diagnostics.
    let views = projection.member_views();
    assert_eq!(
        views.iter().map(|view| view.profile).collect::<Vec<_>>(),
        vec![profile(1), profile(2)]
    );
    assert_eq!(views[1].name.as_deref(), Some("Ada"));
    assert!(format!("{:?}", views[1]).contains("<redacted>"));
    // The color token is shown; the name is not.
    assert!(!format!("{:?}", views[1]).contains("\"Ada\""));
    assert_eq!(projection.owner(), profile(1));
    assert_eq!(projection.active_role(profile(3)), None);
}

#[test]
fn member_profile_fact_bytes_with_and_without_emoji_are_fixed_vectors() {
    let (g, facts) = history();
    let ada = &facts[4];
    let fox = &facts[5];
    let bytes = |id: FactId| serde_json::to_string(&id).unwrap();
    let expected = concat!(
        "koru:workspace-governance:fact:v1\0",
        r#"{"workspace":"00000000-0000-0000-0000-00000000000a","governance":"00000000-0000-0000-0000-00000000000c","genesis":GENESIS_BYTES,"actor":{"profile":"00000000-0000-0000-0000-000000000002","device":[2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2],"binding":ADA_BINDING},"issuer_generation":{"Granted":GRANT_BYTES},"dependencies":[PROMOTE_BYTES],"action":{"SetMemberProfile":{"name":"Ada","color":"color:Ada"}}}"#
    )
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
    assert_eq!(
        ada.signature
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
        ADA_SIGNATURE
    );
}

#[test]
fn a_history_that_breaks_a_structural_rule_or_a_signature_refuses() {
    let (g, facts) = history();
    let held = held(&facts);
    // A dependency the history lacks.
    let mut missing = held.clone();
    missing.remove(&facts[0].id().unwrap());
    assert_eq!(
        verify_pinned_history(&g, &missing, &references(), None),
        Err(GovernanceError::MissingDependency)
    );
    // A map entry no fact pins.
    let mut extra = references();
    extra.insert(reference(9).id().unwrap(), reference(9));
    assert_eq!(
        verify_pinned_history(&g, &held, &extra, None),
        Err(GovernanceError::Pin(PinError::Unpinned))
    );
    // A pinned reference the map lacks.
    let mut short = references();
    short.remove(&reference(4).id().unwrap());
    assert_eq!(
        verify_pinned_history(&g, &held, &short, None),
        Err(GovernanceError::Pin(PinError::MissingReference))
    );
    // A signature its pin's key did not make, unless it is the one trial
    // candidate whose signature is not asked for.
    let mut forged = held.clone();
    let look = facts[8].id().unwrap();
    forged.get_mut(&look).unwrap().signature = vec![0; 64];
    assert_eq!(
        verify_pinned_history(&g, &forged, &references(), None),
        Err(GovernanceError::Pin(PinError::Signature))
    );
    assert_eq!(
        verify_pinned_history(&g, &forged, &references(), Some(look)),
        Ok(())
    );
}

const GENESIS: &str = "531df295346f577ba5f8a3280b69c0976c9eacf4331d8d5260ad612142273d6e";
const ADA: &str = "a358dca34f297deb9008ea0acebd309e51baab52dee5b3c73de7da80790b400f";
const FOX: &str = "92cafb20d584e62222e39581c5ab47e1c110aa6703766437feb8ec64b40c7bf0";
const ADA_SIGNATURE: &str = "37ec868a378373a8c7be20cbb35240faa68bc967700403b0263934b12e30dac4f7aedf1ef800f8561e6865798cf975eb5a41ae316a79cbd5c749daf4f6442002";
const PROJECTION: &str = concat!(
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
